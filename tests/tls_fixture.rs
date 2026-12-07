#![cfg(target_os = "linux")]

mod common;
use common::Harness;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Peer(Child);

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn production_connector_rejects_a_local_untrusted_certificate() {
    let mut h = Harness::new();
    let key = h.path("key.pem");
    let cert = h.path("cert.pem");
    h.write("openssl.cnf", "[req]\ndistinguished_name=dn\n[dn]\n");
    let generated = Command::new("openssl")
        .env("OPENSSL_CONF", h.path("openssl.cnf"))
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
            "-keyout",
        ])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .expect("openssl is required for the Linux TLS fixture");
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    drop(socket);
    let mut peer = Peer(
        Command::new("openssl")
            .env("OPENSSL_CONF", h.path("openssl.cnf"))
            .args([
                "s_server",
                "-www",
                "-state",
                "-accept",
                &addr.to_string(),
                "-key",
            ])
            .arg(key)
            .arg("-cert")
            .arg(cert)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(addr).is_err() {
        assert!(peer.0.try_wait().unwrap().is_none(), "TLS peer exited");
        assert!(Instant::now() < deadline, "TLS fixture did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    h.write(
        "config/shrinkgate/config.toml",
        format!(
            "port = {}\n[profiles.work]\napi = 'responses'\norigin = 'https://localhost:{}'\n",
            h.port,
            addr.port()
        ),
    );
    h.start();
    h.ok(&["doctor", "--profile", "work"]);
    let env = h.ok(&["env", "--profile", "work"]);
    let env = String::from_utf8(env.stdout).unwrap();
    let (_, base) = env
        .lines()
        .find(|line| line.ends_with("/v1"))
        .unwrap()
        .split_once(": ")
        .unwrap();
    let path = base
        .strip_prefix(&format!("http://127.0.0.1:{}", h.port))
        .unwrap();
    let mut client = TcpStream::connect(("127.0.0.1", h.port)).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(client, "POST {path}/responses?value=dummy-query HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer dummy-secret\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{{}}", h.port).unwrap();
    let mut reply = String::new();
    client.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 502 "), "{reply}");
    assert!(!reply.contains("dummy-query"));
    assert!(!reply.contains("dummy-secret"));
    peer.0.kill().unwrap();
    peer.0.wait().unwrap();
    let mut log = String::new();
    peer.0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut log)
        .unwrap();
    assert!(log.to_ascii_lowercase().contains("unknown ca"), "{log}");
}
