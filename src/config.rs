//! Foreground provider bindings and the legacy configuration used by recovery.

use anyhow::{bail, ensure, Context};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Api {
    Messages,
    Chat,
    Responses,
}

impl Api {
    pub fn name(self) -> &'static str {
        match self {
            Self::Messages => "messages",
            Self::Chat => "chat",
            Self::Responses => "responses",
        }
    }
}

#[derive(Debug)]
pub struct Binding {
    pub id: String,
    pub api: Api,
    pub origin: String,
    pub upstream_prefix: String,
    pub shrink: bool,
}

impl Binding {
    fn new(api: Api, origin: String, upstream_prefix: String, shrink: bool) -> Self {
        let policy = match api {
            Api::Messages => "anthropic-key-v1",
            Api::Chat | Api::Responses => "bearer-v1",
        };
        let input = format!(
            "shrinkgate-route-v1\n{}\n{origin}\n{upstream_prefix}\n{policy}\n",
            api.name()
        );
        let hash = ring::digest::digest(&ring::digest::SHA256, input.as_bytes());
        Self {
            id: crate::store::hex_digest(hash.as_ref()),
            api,
            origin,
            upstream_prefix,
            shrink,
        }
    }

    fn parse(table: &dyn toml_edit::TableLike) -> anyhow::Result<Self> {
        for (key, _) in table.iter() {
            ensure!(
                matches!(key, "api" | "origin" | "upstream_prefix" | "shrink"),
                "unrecognized provider binding field"
            );
        }
        let api = match table.get("api").and_then(toml_edit::Item::as_str) {
            Some("messages") => Api::Messages,
            Some("chat") => Api::Chat,
            Some("responses") => Api::Responses,
            _ => bail!("profile api must be messages, chat or responses"),
        };
        let origin = table
            .get("origin")
            .and_then(toml_edit::Item::as_str)
            .context("profile origin must be an HTTPS URL")?;
        let origin = normalize_origin(origin).context("invalid profile origin")?;
        let prefix = match table.get("upstream_prefix") {
            Some(item) => item.as_str().context("upstream_prefix must be a string")?,
            None => "",
        };
        ensure!(
            prefix.is_empty()
                || prefix.strip_prefix('/').is_some_and(|segments| {
                    segments.split('/').all(|segment| {
                        !segment.is_empty()
                            && !matches!(segment, "." | "..")
                            && segment
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
                    })
                }),
            "invalid upstream_prefix"
        );
        let shrink = match table.get("shrink") {
            Some(item) => item.as_bool().context("profile shrink must be a boolean")?,
            None => false,
        };
        Ok(Self::new(api, origin, prefix.into(), shrink))
    }

    // Tests exercise request handling against disposable loopback peers.
    #[cfg(test)]
    pub fn fixture(api: Api, port: u16, upstream_prefix: &str, shrink: bool) -> Self {
        Self::new(
            api,
            format!("http://127.0.0.1:{port}"),
            upstream_prefix.into(),
            shrink,
        )
    }
}

fn normalize_origin(origin: &str) -> Option<String> {
    let (scheme, rest) = origin.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (host, port.parse::<u16>().ok()?)
        }
        Some(_) => return None,
        None => (authority, 443),
    };
    if port == 0
        || host.len() > 253
        || host.split('.').all(|label| {
            label.bytes().all(|b| b.is_ascii_digit())
                || label
                    .strip_prefix("0x")
                    .or_else(|| label.strip_prefix("0X"))
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        || !host
            .rsplit('.')
            .next()?
            .bytes()
            .any(|b| b.is_ascii_alphabetic())
        || !host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return None;
    }
    let host = host.to_ascii_lowercase();
    Some(if port == 443 {
        format!("https://{host}")
    } else {
        format!("https://{host}:{port}")
    })
}

#[derive(Debug)]
pub struct PreviewConfig {
    pub port: u16,
    pub profiles: BTreeMap<String, Binding>,
}

impl PreviewConfig {
    pub fn load(port: Option<u16>) -> anyhow::Result<Self> {
        let text = crate::wire::read_optional(&crate::paths::config_file())?.unwrap_or_default();
        let mut cfg = Self::parse(&text)?;
        if let Some(port) = port {
            cfg.port = port;
        }
        Ok(cfg)
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let doc = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|_| anyhow::anyhow!("invalid preview configuration TOML"))?;
        let mut cfg = Self {
            port: 18794,
            profiles: BTreeMap::new(),
        };
        let mut ids = HashSet::new();
        for (key, item) in doc.iter() {
            match key {
                "port" => cfg.port = item.as_integer().and_then(|p| u16::try_from(p).ok())
                    .filter(|p| *p != 0).context("port must be between 1 and 65535")?,
                "profiles" => {
                    let profiles = item.as_table_like().context("profiles must be a table")?;
                    for (name, profile) in profiles.iter() {
                        ensure!(valid_profile_name(name), "invalid profile name");
                        let table = profile.as_table_like().context("profile must be a table")?;
                        let binding = Binding::parse(table).with_context(|| format!("profile {name}"))?;
                        ensure!(ids.insert(binding.id.clone()), "duplicate provider binding");
                        cfg.profiles.insert(name.into(), binding);
                    }
                }
                "default_upstream" => bail!("legacy routing is unsupported; create a separate preview config with [profiles.<name>]"),
                key if key.starts_with("upstream_") => bail!("legacy routing is unsupported; create a separate preview config with [profiles.<name>]"),
                _ => bail!("unrecognized preview configuration key; use a separate preview config"),
            }
        }
        Ok(cfg)
    }

    pub fn profile(&self, name: &str) -> anyhow::Result<&Binding> {
        ensure!(valid_profile_name(name), "invalid profile name");
        self.profiles.get(name).context("unknown preview profile")
    }

    pub fn profile_url(&self, binding: &Binding) -> String {
        format!("http://127.0.0.1:{}/p/{}", self.port, binding.id)
    }
}

fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricts_origins_to_https_dns_authorities() {
        for origin in [
            "http://api.example.test",
            "https://api.example.test//",
            "https://api.example.test/path",
            "https://api.example.test?",
            "https://api.example.test#fragment",
            "https://api.example.test.",
            "https://login@api.example.test",
            "https://api.example.test:0",
            "https://api.example.test:65536",
            "https://api.example.test:+443",
            "https://127.0.0.1",
            "https://0x7f000001",
            "https://[::1]",
            "https://exämple.test",
        ] {
            assert!(normalize_origin(origin).is_none(), "accepted {origin}");
        }
        assert_eq!(
            normalize_origin("https://API.EXAMPLE.TEST:8443/").as_deref(),
            Some("https://api.example.test:8443")
        );
    }

    #[test]
    fn binding_id_tracks_the_destination_and_api_but_not_the_shrink_choice() {
        let config = |api: &str, origin: &str, prefix: &str, extra: &str| {
            PreviewConfig::parse(&format!(
                "[profiles.work]\napi = '{api}'\norigin = '{origin}'\nupstream_prefix = '{prefix}'\n{extra}"
            ))
        };
        let normal = config("responses", "https://api.example.test", "/gateway", "").unwrap();
        let normal = normal.profile("work").unwrap();
        assert!(!normal.shrink);
        let alternate = config(
            "responses",
            "https://API.EXAMPLE.TEST:443/",
            "/gateway",
            "shrink = true",
        )
        .unwrap();
        let alternate = alternate.profile("work").unwrap();
        assert!(alternate.shrink);
        assert_eq!(normal.id, alternate.id);
        for (api, host, prefix) in [
            ("chat", "api.example.test", "/gateway"),
            ("messages", "api.example.test", "/gateway"),
            ("responses", "other.example.test", "/gateway"),
            ("responses", "api.example.test", "/other"),
        ] {
            let changed = config(api, &format!("https://{host}"), prefix, "").unwrap();
            assert_ne!(normal.id, changed.profile("work").unwrap().id);
        }
        for prefix in ["/", "bare", "/a//b", "/a/../b", "/.", "/a/", "/a%2Fb", "/é"] {
            assert!(
                config("responses", "https://api.example.test", prefix, "").is_err(),
                "accepted {prefix}"
            );
        }
        assert!(config(
            "responses",
            "https://api.example.test",
            "",
            "key = 'fixture'"
        )
        .is_err());
        assert!(config(
            "responses",
            "https://api.example.test",
            "",
            "[profiles.also]\napi = 'responses'\norigin = 'https://API.EXAMPLE.TEST:443/'"
        )
        .is_err());
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub port: u16,
    pub shrink: bool,
    /// Blocks smaller than this many bytes are never stubbed.
    pub min_block_bytes: usize,
    /// The N most recent messages of a conversation are never stubbed.
    pub keep_last_messages: usize,
    /// Also stub identical *assistant* text blocks (off: assistant text is cheap
    /// and carries continuity; tool results are where the bulk is).
    pub allow_assistant_text: bool,
    /// Opt in to deduplicating user instructions; tool outputs only by default.
    pub allow_user_text: bool,
    // Upstream bases. Anthropic/Meta without a path suffix (the client path is
    // appended verbatim); OpenAI likewise (`/v1/...` comes from the request).
    pub upstream_anthropic: String,
    pub upstream_openai: String,
    pub upstream_meta: String,
    /// OpenCode Zen inference endpoint (opencode-native models).
    pub upstream_opencode: String,
    /// Codex ChatGPT-login backend (responses API). The leading `/v1` of the
    /// request path is stripped when routing here.
    pub upstream_chatgpt: String,
    /// Default for OpenAI-format routes and unrecognized paths. Messages use Anthropic unless explicitly overridden.
    pub default_upstream: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            port: 18793,
            shrink: true,
            min_block_bytes: 600,
            keep_last_messages: 2,
            allow_assistant_text: false,
            allow_user_text: false,
            upstream_anthropic: "https://api.anthropic.com".into(),
            upstream_openai: "https://api.openai.com".into(),
            upstream_meta: "https://api.meta.ai".into(),
            upstream_opencode: "https://opencode.ai/inference/openai".into(),
            upstream_chatgpt: "https://chatgpt.com/backend-api/codex".into(),
            default_upstream: "openai".into(),
        }
    }
}

impl Config {
    pub fn load_for_recovery() -> anyhow::Result<Self> {
        match PreviewConfig::load(None) {
            Ok(preview) if crate::paths::config_file().exists() => Ok(Self {
                port: preview.port,
                ..Self::default()
            }),
            _ => Self::load(),
        }
    }

    /// Identifies the effective configuration without exposing upstream URLs.
    pub fn fingerprint(&self) -> String {
        crate::store::fingerprint(&[b"shrinkgate/config/v2", format!("{self:?}").as_bytes()])
    }

    pub fn load() -> anyhow::Result<Self> {
        let mut cfg = Self::default();
        let file = crate::paths::config_file();
        if let Some(text) = crate::wire::read_optional(&file)? {
            let doc = text.parse::<toml_edit::DocumentMut>()?;
            {
                for (key, item) in doc.iter() {
                    match key {
                        "port" => anyhow::ensure!(
                            item.as_integer().is_some_and(|v| (1..=65535).contains(&v)),
                            "port must be between 1 and 65535"
                        ),
                        "min_block_bytes" | "keep_last_messages" => anyhow::ensure!(
                            item.as_integer()
                                .is_some_and(|v| (0..=16777216).contains(&v)),
                            "{key} must be a nonnegative integer <= 16777216"
                        ),
                        "max_sessions" => {} // deprecated: shrink is now stateless
                        "shrink" | "allow_assistant_text" | "allow_user_text" => {
                            anyhow::ensure!(item.is_bool(), "{key} must be a boolean")
                        }
                        "default_upstream" => anyhow::ensure!(
                            item.as_str().is_some_and(|s| [
                                "anthropic",
                                "openai",
                                "meta",
                                "opencode"
                            ]
                            .contains(&s)),
                            "invalid default_upstream"
                        ),
                        key if key.starts_with("upstream_") => {
                            let url = item
                                .as_str()
                                .ok_or_else(|| anyhow::anyhow!("{key} must be a URL string"))?;
                            let uri: hyper::Uri = url.parse()?;
                            let local =
                                matches!(uri.host(), Some("127.0.0.1" | "localhost" | "[::1]"));
                            anyhow::ensure!(
                                uri.scheme_str() == Some("https")
                                    || (uri.scheme_str() == Some("http") && local),
                                "{key} requires HTTPS (HTTP is only allowed on loopback)"
                            );
                            anyhow::ensure!(
                                uri.host().is_some() && uri.query().is_none() && !url.contains('@'),
                                "invalid upstream base URL"
                            );
                            anyhow::ensure!(
                                [
                                    "upstream_anthropic",
                                    "upstream_openai",
                                    "upstream_meta",
                                    "upstream_opencode",
                                    "upstream_chatgpt"
                                ]
                                .contains(&key),
                                "unknown configuration key {key}"
                            );
                        }
                        _ => anyhow::bail!("unknown configuration key {key}"),
                    }
                }
                cfg.port = doc
                    .get("port")
                    .and_then(|i| i.as_integer())
                    .and_then(|v| u16::try_from(v).ok())
                    .unwrap_or(cfg.port);
                cfg.shrink = doc
                    .get("shrink")
                    .and_then(|i| i.as_bool())
                    .unwrap_or(cfg.shrink);
                cfg.min_block_bytes = doc
                    .get("min_block_bytes")
                    .and_then(|i| i.as_integer())
                    .map(|v| v.max(0) as usize)
                    .unwrap_or(cfg.min_block_bytes);
                cfg.keep_last_messages = doc
                    .get("keep_last_messages")
                    .and_then(|i| i.as_integer())
                    .map(|v| v.max(0) as usize)
                    .unwrap_or(cfg.keep_last_messages);
                cfg.allow_assistant_text = doc
                    .get("allow_assistant_text")
                    .and_then(|i| i.as_bool())
                    .unwrap_or(cfg.allow_assistant_text);
                cfg.allow_user_text = doc
                    .get("allow_user_text")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                for (key, field) in [
                    ("upstream_anthropic", &mut cfg.upstream_anthropic),
                    ("upstream_openai", &mut cfg.upstream_openai),
                    ("upstream_meta", &mut cfg.upstream_meta),
                    ("upstream_opencode", &mut cfg.upstream_opencode),
                    ("upstream_chatgpt", &mut cfg.upstream_chatgpt),
                ] {
                    if let Some(s) = doc.get(key).and_then(|i| i.as_str()) {
                        if !s.trim().is_empty() {
                            *field = s.trim().to_string();
                        }
                    }
                }
                if let Some(s) = doc.get("default_upstream").and_then(|i| i.as_str()) {
                    if ["anthropic", "openai", "meta", "opencode"].contains(&s.trim()) {
                        cfg.default_upstream = s.trim().to_string();
                    }
                }
            }
        }
        Ok(cfg)
    }

    pub fn engine_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}
