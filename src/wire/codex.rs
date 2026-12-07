//! Codex wiring: a managed provider block in `~/.codex/config.toml` pointing
//! the Responses API at the local engine. ChatGPT sign-in is kept
//! (`requires_openai_auth = true`), or an env key via `--env-key`.

use serde_json::json;
use toml_edit::{value, DocumentMut, Item, Table};

use crate::config::Config;
use crate::paths;
use crate::wire::{ensure_bin, ensure_engine, now_iso, read_json_file, wire_state_file};

pub const PROVIDER_ID: &str = "shrinkgate_local";
const START: &str = "# --- ShrinkGate local engine ---";
const END: &str = "# --- end ShrinkGate local engine ---";

fn refuse(msg: &str) -> anyhow::Error {
    anyhow::anyhow!("{msg} No settings were changed.")
}

fn config_path() -> std::path::PathBuf {
    paths::codex_dir().join("config.toml")
}

pub async fn connect(
    cfg: &Config,
    force: bool,
    env_key: Option<String>,
    dry_run: bool,
    no_service: bool,
) -> anyhow::Result<()> {
    let path = config_path();
    if crate::wire::already_connected("codex", &path)? {
        return Ok(());
    }
    let original = crate::wire::read_optional(&path)?;
    let text = original.clone().unwrap_or_default();
    let mut doc = text
        .parse::<DocumentMut>()
        .map_err(|_| refuse("config.toml is not valid TOML"))?;

    if let Some(mp) = doc.get("model_provider").and_then(|i| i.as_str()) {
        if mp != "openai" && mp != PROVIDER_ID && !force {
            return Err(refuse(&format!(
                "model_provider is already \"{mp}\" (another provider manages Codex). Disconnect it first, or add --force."
            )));
        }
    }
    if doc.get("openai_base_url").is_some() {
        return Err(refuse(
            "openai_base_url is set; existing proxy routing needs to be resolved first.",
        ));
    }
    if doc.contains_key("profile") || doc.contains_key("profiles") {
        return Err(refuse(
            "profiles are present; resolve profile routing first.",
        ));
    }

    if doc.get("model_providers").is_some_and(|v| !v.is_table()) {
        return Err(refuse("model_providers must be a TOML table"));
    }
    if env_key
        .as_ref()
        .is_some_and(|k| k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    {
        return Err(refuse("env-key must be an environment variable name"));
    }
    doc["model_provider"] = value(PROVIDER_ID);
    if doc.get("model_providers").is_none() {
        doc["model_providers"] = Item::Table(Table::new());
    }
    let mut t = Table::new();
    t["name"] = value("ShrinkGate (local engine)");
    t["base_url"] = value(format!("{}/v1", cfg.engine_url()));
    t["wire_api"] = value("responses");
    match &env_key {
        Some(k) => {
            t["env_key"] = value(k.clone());
        }
        None => {
            t["requires_openai_auth"] = value(true);
        }
    }
    doc["model_providers"][PROVIDER_ID] = Item::Table(t);
    let written = format!("{START}\n{doc}{END}\n");

    if dry_run {
        crate::wire::preview(&path, &written);
        return Ok(());
    }
    let bin = ensure_bin()?;
    if !no_service {
        crate::wire::systemd::install(&bin);
    }
    if !ensure_engine(cfg).await? {
        return Err(refuse("the ShrinkGate engine did not start"));
    }
    crate::wire::persist_connection(
        "codex",
        &path,
        &written,
        &json!({
            "version": 1,
            "connected_at": now_iso(),
            "engine_url": cfg.engine_url(),
            "original": original,
            "written": written,
            "env_key": env_key,
        }),
    )?;

    println!(
        "Connected. Codex now sends its Responses-API requests through ShrinkGate ({}).",
        cfg.engine_url()
    );
    if env_key.is_none() {
        println!(
            "Your ChatGPT sign-in is unchanged; ShrinkGate forwards it to the ChatGPT backend."
        );
    } else {
        println!("Set the key environment variable before launching codex.");
    }
    println!("Start a new codex session to use the connection.");
    Ok(())
}

pub fn status() -> String {
    let path = config_path();
    let Some(state) = read_json_file(&wire_state_file("codex")) else {
        return "codex: not connected".into();
    };
    match std::fs::read_to_string(&path) {
        Ok(cur) if cur == state.get("written").and_then(|v| v.as_str()).unwrap_or("") => {
            "codex: connected through the recorded ShrinkGate route".into()
        }
        Ok(_) => {
            "codex: config.toml changed since connect; run `shrinkgate uninstall codex` to restore"
                .into()
        }
        Err(_) => "codex: config.toml missing".into(),
    }
}

fn is_local_engine_url(url: &str, suffix: &str) -> bool {
    url.strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.strip_suffix(suffix))
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|port| port != 0)
}

fn is_valid_written(text: &str) -> bool {
    if !text.starts_with(&format!("{START}\n")) || !text.ends_with(&format!("{END}\n")) {
        return false;
    }
    let Ok(doc) = text.parse::<DocumentMut>() else {
        return false;
    };
    if doc.get("model_provider").and_then(|i| i.as_str()) != Some(PROVIDER_ID) {
        return false;
    }
    let Some(provider) = doc
        .get("model_providers")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get(PROVIDER_ID))
        .and_then(|v| v.as_table())
    else {
        return false;
    };
    let auth_ok = provider
        .get("requires_openai_auth")
        .and_then(|i| i.as_bool())
        == Some(true)
        || provider
            .get("env_key")
            .and_then(|i| i.as_str())
            .is_some_and(|k| !k.is_empty());
    provider.get("name").and_then(|i| i.as_str()) == Some("ShrinkGate (local engine)")
        && provider.get("wire_api").and_then(|i| i.as_str()) == Some("responses")
        && provider
            .get("base_url")
            .and_then(|i| i.as_str())
            .is_some_and(|u| is_local_engine_url(u, "/v1"))
        && auth_ok
}

pub fn uninstall() -> anyhow::Result<()> {
    crate::wire::recover_whole_file("codex", &config_path(), is_valid_written, |text| {
        text.parse::<DocumentMut>().is_ok()
    })
}
