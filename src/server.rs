//! Loopback-only, bypass-only provider bindings for the foreground preview.

use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::{Body, Incoming};
use hyper::header::{ALLOW, CONTENT_TYPE};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, Uri};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;

use crate::config::{Api, PreviewConfig};
use crate::store::{usage_from_json, Journal, Record};
use crate::upstream::{
    forward_resp_headers, full, hyper_stream, make_client, preview_headers, BoxBody, TapBody,
    UpstreamClient,
};

const MAX_BODY: usize = 16 << 20;
const MAX_RESP: usize = 64 << 20;
pub const READINESS_PROTOCOL: u64 = 3;

struct AppState {
    cfg: PreviewConfig,
    clt: UpstreamClient,
    journal: Journal,
    build_sha256: String,
    connections_rejected: AtomicU64,
}

pub async fn run(cfg: PreviewConfig, quiet: bool) -> anyhow::Result<()> {
    anyhow::ensure!(
        !cfg.profiles.is_empty(),
        "configure at least one [profiles.<name>] binding in a separate preview config"
    );
    let build_sha256 = crate::wire::executable_sha256()?;
    let addr = SocketAddr::from(([127, 0, 0, 1], cfg.port));
    let listener = TcpListener::bind(addr).await?;
    if !quiet {
        println!(
            "ShrinkGate {} listening on http://{addr} (bypass, Ctrl+C to stop)",
            env!("CARGO_PKG_VERSION")
        );
    }
    let state = Arc::new(AppState {
        cfg,
        clt: make_client(),
        journal: Journal::new(crate::paths::state_dir())?,
        build_sha256,
        connections_rejected: AtomicU64::new(0),
    });
    serve(listener, state).await
}

async fn serve(listener: TcpListener, state: Arc<AppState>) -> anyhow::Result<()> {
    let sig = shutdown_signal();
    tokio::pin!(sig);
    let slots = Arc::new(Semaphore::new(16));
    let (stop, _) = watch::channel(false);
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut sig => break,
            Some(_) = connections.join_next(), if !connections.is_empty() => {},
            accepted = listener.accept() => {
                let (sock, _) = accepted?;
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    state.connections_rejected.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                let st = state.clone();
                let mut stopped = stop.subscribe();
                connections.spawn(async move {
                    let _permit = permit;
                    let svc = service_fn(move |req| handle(req, st.clone()));
                    let mut builder = hyper::server::conn::http1::Builder::new();
                    builder.timer(hyper_util::rt::TokioTimer::new()).header_read_timeout(Duration::from_secs(15));
                    let connection = builder.serve_connection(TokioIo::new(sock), svc);
                    tokio::pin!(connection);
                    tokio::select! {
                        _ = &mut connection => {},
                        _ = stopped.changed() => {
                            connection.as_mut().graceful_shutdown();
                            let _ = connection.await;
                        }
                    }
                });
            }
        }
    }
    let _ = stop.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while connections.join_next().await.is_some() {}
    })
    .await;
    connections.abort_all();
    while connections.join_next().await.is_some() {}
    if tokio::time::timeout(Duration::from_secs(5), state.journal.flush())
        .await
        .is_err()
    {
        eprintln!("shrinkgate: journal flush timed out; pending metadata may be lost");
    }
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

async fn handle(
    req: Request<Incoming>,
    st: Arc<AppState>,
) -> Result<Response<BoxBody>, std::convert::Infallible> {
    use futures_util::FutureExt;
    let result = std::panic::AssertUnwindSafe(route(req, st))
        .catch_unwind()
        .await;
    Ok(match result {
        Ok(Ok(response)) => response,
        Ok(Err((status, message))) => error_json(status, message),
        Err(_) => error_json(500, "internal gateway panic (isolated)"),
    })
}

type Error = (u16, &'static str);

fn json_response(status: u16, body: Value) -> Response<BoxBody> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .body(full(serde_json::to_vec(&body).unwrap().into()))
        .unwrap()
}

fn error_json(status: u16, message: &'static str) -> Response<BoxBody> {
    json_response(
        status,
        json!({"error": {"type": "shrinkgate_error", "message": message}}),
    )
}

fn method_error(method: &Method) -> Response<BoxBody> {
    let mut response = error_json(405, "method not allowed");
    response
        .headers_mut()
        .insert(ALLOW, method.as_str().parse().unwrap());
    response
}

fn health(st: &AppState, binding: Option<&str>) -> Response<BoxBody> {
    json_response(
        200,
        json!({
            "ok": true,
            "engine": "shrinkgate",
            "version": env!("CARGO_PKG_VERSION"),
            "port": st.cfg.port,
            "health_protocol": READINESS_PROTOCOL,
            "build_sha256": st.build_sha256,
            "binding_id": binding,
            "mode": "bypass",
            "shrink": false,
            "tls_negotiated": "unknown",
            "journal_dropped_records": st.journal.dropped(),
            "journal_write_failures": st.journal.write_failures(),
            "connections_rejected": st.connections_rejected.load(Ordering::Relaxed),
        }),
    )
}

fn readiness(
    req: &Request<Incoming>,
    st: &AppState,
    binding: Option<&str>,
) -> Result<Response<BoxBody>, Error> {
    if req.method() != Method::GET {
        return Ok(method_error(&Method::GET));
    }
    if req.uri().query().is_some()
        || !req.body().is_end_stream()
        || crate::upstream::probe_has_credentials(req.headers())
    {
        return Err((
            400,
            "readiness probes must not carry credentials, a body or a query",
        ));
    }
    Ok(health(st, binding))
}

async fn route(req: Request<Incoming>, st: Arc<AppState>) -> Result<Response<BoxBody>, Error> {
    if req.headers().contains_key("origin") {
        return Err((403, "browser-origin requests are not allowed"));
    }
    let mut hosts = req.headers().get_all("host").iter();
    let host = hosts.next().and_then(|value| value.to_str().ok());
    let port = st.cfg.port;
    if hosts.next().is_some()
        || (host != Some(&format!("127.0.0.1:{port}"))
            && host != Some(&format!("localhost:{port}")))
    {
        return Err((403, "Host must match the local gateway address"));
    }
    let uri = req.uri();
    let not_found = (404, "unknown provider binding or route");
    if uri.scheme().is_some() || uri.authority().is_some() {
        return Err(not_found);
    }
    let path = uri.path();
    if path == "/healthz" {
        return readiness(&req, &st, None);
    }
    let tail = path.strip_prefix("/p/").ok_or(not_found)?;
    let slash = tail.find('/').ok_or(not_found)?;
    let (id, path) = tail.split_at(slash);
    let binding = st
        .cfg
        .profiles
        .values()
        .find(|binding| binding.id == id)
        .ok_or(not_found)?;
    if path == "/_ready" {
        return readiness(&req, &st, Some(id));
    }
    let (method, route) = match (binding.api, path) {
        (Api::Messages, "/v1/messages") => (Method::POST, "messages"),
        (Api::Messages, "/v1/messages/count_tokens") => (Method::POST, "count_tokens"),
        (Api::Chat, "/v1/chat/completions") => (Method::POST, "chat"),
        (Api::Responses, "/v1/responses") => (Method::POST, "responses"),
        (Api::Chat | Api::Responses, "/v1/models") => (Method::GET, "models"),
        _ => return Err(not_found),
    };
    if req.method() != method {
        return Ok(method_error(&method));
    }
    let headers = preview_headers(req.headers(), binding.api)?;
    if req
        .headers()
        .get_all("content-encoding")
        .iter()
        .any(|v| v != "identity")
    {
        return Err((415, "compressed request bodies are not supported"));
    }

    let mut destination = format!("{}{}{path}", binding.origin, binding.upstream_prefix);
    if let Some(query) = uri.query() {
        destination.push('?');
        destination.push_str(query);
    }
    let destination = destination
        .parse::<Uri>()
        .map_err(|_| (502, "invalid upstream destination"))?;
    let started = Instant::now();
    let body = read_body(req.into_body(), MAX_BODY, true).await?;
    let body_len = body.len();
    let session_key = match binding.api {
        Api::Messages => crate::shrink::anthropic::session_key,
        Api::Chat => crate::shrink::openai::session_key,
        Api::Responses => crate::shrink::responses::session_key,
    };
    let session = serde_json::from_slice(&body)
        .as_ref()
        .map_or_else(|_| String::new(), session_key);
    let mut outbound = Request::new(full(body));
    *outbound.method_mut() = method;
    *outbound.uri_mut() = destination;
    *outbound.headers_mut() = headers;
    let record = Record {
        route,
        session,
        est_orig_bytes: body_len,
        est_sent_bytes: body_len,
        saved_bytes: 0,
        blocks_stubbed: 0,
        status: 502,
        ms: 0,
        usage: None,
        stream_outcome: None,
    };
    forward(st, outbound, record, started).await
}

async fn read_body(body: Incoming, limit: usize, request: bool) -> Result<Bytes, Error> {
    tokio::time::timeout(
        Duration::from_secs(120),
        Limited::new(body, limit).collect(),
    )
    .await
    .map_err(|_| (if request { 408 } else { 504 }, "body read timed out"))?
    .map(|body| body.to_bytes())
    .map_err(|_| {
        (
            if request { 413 } else { 502 },
            "body exceeded limit or could not be read",
        )
    })
}

async fn forward(
    st: Arc<AppState>,
    request: Request<BoxBody>,
    mut record: Record,
    started: Instant,
) -> Result<Response<BoxBody>, Error> {
    let result = tokio::time::timeout(Duration::from_secs(120), st.clt.request(request)).await;
    let result = match result {
        Ok(Ok(response)) if !response.status().is_redirection() => Ok(response),
        Ok(Ok(_)) => Err((502, "upstream redirects are not supported")),
        Ok(Err(_)) => Err((502, "could not reach the upstream API")),
        Err(_) => Err((504, "upstream response timed out")),
    };
    let (parts, body) = match result {
        Ok(response) => response.into_parts(),
        Err(error) => {
            record.status = error.0;
            record.ms = started.elapsed().as_millis();
            st.journal.submit(record);
            return Err(error);
        }
    };
    let status = parts.status.as_u16();
    let headers = forward_resp_headers(&parts.headers);
    let is_sse = parts
        .headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("event-stream"));
    let body = if is_sse {
        let on_end = Box::new(move |usage, outcome: crate::upstream::StreamOutcome| {
            record.status = outcome.journal_status(status);
            record.ms = started.elapsed().as_millis();
            record.usage = usage;
            record.stream_outcome = Some(outcome.as_str());
            st.journal.submit(record);
        });
        BoxBody::new(TapBody::new(
            hyper_stream(body.into_data_stream()),
            Arc::new(Mutex::new(None)),
            on_end,
        ))
    } else {
        let result = read_body(body, MAX_RESP, false).await;
        record.status = result.as_ref().map_or_else(|e| e.0, |_| status);
        record.ms = started.elapsed().as_millis();
        record.usage = result.as_ref().ok().and_then(|bytes| {
            let value = serde_json::from_slice(bytes).ok()?;
            usage_from_json(&value)
        });
        st.journal.submit(record);
        full(result?)
    };
    let mut response = Response::new(body);
    *response.status_mut() = parts.status;
    *response.headers_mut() = headers;
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Binding;
    use hyper::HeaderMap;

    type Requests = Arc<Mutex<Vec<(String, HeaderMap, Bytes)>>>;
    const STREAM: &[u8] =
        b"data: {\"usage\":{\"input_tokens\":123,\"output_tokens\":7}}\n\ndata: [DONE]\n\n";
    const STREAM_ERROR: &[u8] = b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":123}}}\n\nevent: error\ndata: {\"type\":\"error\"}\n\n";

    async fn peer() -> (u16, Requests, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests: Requests = Arc::default();
        let seen = requests.clone();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let seen = seen.clone();
                let service = service_fn(move |req: Request<Incoming>| {
                    let seen = seen.clone();
                    async move {
                        let (parts, body) = req.into_parts();
                        let path = parts.uri.path_and_query().unwrap().as_str().to_owned();
                        let query = parts.uri.query();
                        let body = body.collect().await.unwrap().to_bytes();
                        seen.lock().unwrap().push((path, parts.headers, body));
                        let response = if query == Some("case=redirect") {
                            Response::builder()
                                .status(307)
                                .header("location", "https://elsewhere.example.test/")
                                .body(full(Bytes::new()))
                        } else {
                            Response::builder()
                                .header(CONTENT_TYPE, "text/event-stream")
                                .body(full(Bytes::from_static(if query == Some("case=error") {
                                    STREAM_ERROR
                                } else {
                                    STREAM
                                })))
                        };
                        Ok::<_, std::convert::Infallible>(response.unwrap())
                    }
                });
                tokio::spawn(async move {
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(socket), service)
                        .await;
                });
            }
        });
        (port, requests, task)
    }

    #[tokio::test]
    async fn bound_routes_keep_destinations_headers_bodies_and_streams_separate() {
        let (first, first_requests, first_task) = peer().await;
        let (second, second_requests, second_task) = peer().await;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let cfg = PreviewConfig {
            port,
            profiles: [
                (
                    "responses".into(),
                    Binding::fixture(Api::Responses, first, "/gateway", true),
                ),
                (
                    "chat".into(),
                    Binding::fixture(Api::Chat, first, "/chat", false),
                ),
                (
                    "messages".into(),
                    Binding::fixture(Api::Messages, second, "", true),
                ),
            ]
            .into(),
        };
        let bases =
            ["responses", "chat", "messages"].map(|name| cfg.profile_url(&cfg.profiles[name]));
        let st = Arc::new(AppState {
            cfg,
            clt: make_client(),
            journal: Journal::new(dir.path().to_path_buf()).unwrap(),
            build_sha256: "fixture".into(),
            connections_rejected: AtomicU64::new(0),
        });
        let engine = tokio::spawn(serve(listener, st.clone()));
        let client = make_client();
        let bytes = Bytes::from_static(b"{ \"model\": \"fixture\", \"input\": [] }\n");
        for (index, route, query, method, status) in [
            (0, "/v1/responses", "x=a%2Fb&x=2", "POST", 200),
            (1, "/v1/chat/completions", "x=1", "POST", 200),
            (1, "/v1/models", "", "GET", 200),
            (2, "/v1/messages/count_tokens", "x=1", "POST", 200),
            (2, "/v1/messages", "case=error", "POST", 200),
            (0, "/v1/responses", "case=redirect", "POST", 502),
            (0, "/v1/chat/completions", "x=1", "POST", 404),
            (2, "/v1/%6dessages", "x=1", "POST", 404),
        ] {
            let mut req = Request::builder()
                .method(method)
                .uri(format!("{}{route}?{query}", bases[index]))
                .header("content-type", "application/json")
                .header("accept", "text/event-stream")
                .header("cookie", "fixture-cookie")
                .header("proxy-authorization", "fixture-proxy")
                .header("x-arbitrary", "fixture-extra");
            req = if index == 2 {
                req.header("x-api-key", "fixture-messages")
                    .header("anthropic-version", "2023-06-01")
                    .header("anthropic-beta", "one,two")
            } else {
                req.header("authorization", "Bearer eyJ-fixture-openai")
            };
            let body = if method == "GET" {
                Bytes::new()
            } else {
                bytes.clone()
            };
            let reply = client.request(req.body(full(body)).unwrap()).await.unwrap();
            assert_eq!(reply.status(), status, "{route} {query}");
            assert!(!reply.headers().contains_key("location"));
            let body = reply.into_body().collect().await.unwrap().to_bytes();
            if status == 200 {
                assert_eq!(
                    body.as_ref(),
                    if query == "case=error" {
                        STREAM_ERROR
                    } else {
                        STREAM
                    }
                );
            }
        }
        {
            let openai = first_requests.lock().unwrap();
            let messages = second_requests.lock().unwrap();
            assert_eq!(
                openai.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                [
                    "/gateway/v1/responses?x=a%2Fb&x=2",
                    "/chat/v1/chat/completions?x=1",
                    "/chat/v1/models?",
                    "/gateway/v1/responses?case=redirect",
                ]
            );
            assert_eq!(
                messages.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
                ["/v1/messages/count_tokens?x=1", "/v1/messages?case=error",]
            );
            for (path, headers, received) in openai.iter().chain(messages.iter()) {
                for name in ["cookie", "proxy-authorization", "x-arbitrary"] {
                    assert!(!headers.contains_key(name));
                }
                assert_eq!(headers["content-type"], "application/json");
                assert_eq!(headers["accept"], "text/event-stream");
                if path == "/chat/v1/models?" {
                    assert!(received.is_empty());
                } else {
                    assert_eq!(received, &bytes);
                }
            }
            assert!(openai.iter().all(|(_, headers, _)| {
                headers["authorization"] == "Bearer eyJ-fixture-openai"
                    && headers["host"] == format!("127.0.0.1:{first}")
                    && !headers.contains_key("x-api-key")
            }));
            assert!(messages.iter().all(|(_, headers, _)| {
                headers["x-api-key"] == "fixture-messages"
                    && headers["host"] == format!("127.0.0.1:{second}")
                    && headers["anthropic-version"] == "2023-06-01"
                    && headers["anthropic-beta"] == "one,two"
                    && !headers.contains_key("authorization")
            }));
        }
        st.journal.flush().await;
        let report = crate::store::summary(dir.path());
        assert_eq!(report["estimated_saved_tokens"], 0);
        assert_eq!(
            report["provider_usage"]["failed_or_cancelled"]["input_tokens"],
            123
        );
        engine.abort();
        first_task.abort();
        second_task.abort();
    }

    #[tokio::test]
    async fn capacity_limit_rejects_excess_connections_and_admits_after_slot_release() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let cfg = PreviewConfig {
            port,
            profiles: [(
                "work".into(),
                Binding::fixture(Api::Responses, 1, "", false),
            )]
            .into(),
        };
        let st = Arc::new(AppState {
            cfg,
            clt: make_client(),
            journal: Journal::new(dir.path().to_path_buf()).unwrap(),
            build_sha256: "fixture".into(),
            connections_rejected: AtomicU64::new(0),
        });
        let engine = tokio::spawn(serve(listener, st.clone()));

        // Occupy all 16 connection slots with idle keep-alive TCP connections.
        let mut held = Vec::with_capacity(16);
        for _ in 0..16 {
            let s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            held.push(s);
        }
        // Give the accept loop a moment to acquire all 16 permits.
        tokio::time::sleep(Duration::from_millis(50)).await;

        // A 17th connection is accepted and dropped without touching upstream.
        let _excess = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while st.connections_rejected.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(st.connections_rejected.load(Ordering::Relaxed) >= 1);

        // Release one slot and verify a /healthz request succeeds within 1s.
        held.pop();
        let client = make_client();
        let resp = client
            .request(
                Request::builder()
                    .method(Method::GET)
                    .uri(format!("http://127.0.0.1:{port}/healthz"))
                    .header("host", format!("127.0.0.1:{port}"))
                    .body(full(Bytes::new()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let health_json: Value = serde_json::from_slice(&body).unwrap();
        assert!(health_json["connections_rejected"].as_u64().unwrap() >= 1);
        engine.abort();
    }
}
