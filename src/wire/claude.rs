//! Claude Code wiring: `~/.claude/settings.json`.
//!
//! connect writes:
//!   env.ANTHROPIC_BASE_URL        -> http://127.0.0.1:<port>  (the gateway)
//!   env.ENABLE_TOOL_SEARCH        -> "true" (only when the user has not set it)
//!   env.CLAUDE_CODE_AUTO_COMPACT_WINDOW -> "200000" (only with --lean / lean on)
//!   statusLine                    -> shrinkgate statusline (opt-in)
//!   hooks.SessionStart            -> `shrinkgate serve --ensure`
//!
//! Every key's previous value is recorded; uninstall restores it while the
//! file still holds what we wrote.

use serde_json::{json, Value};
use std::path::PathBuf;

use crate::config::Config;
use crate::wire::{
    apply_recovery, ensure_bin, ensure_engine, legacy_snapshot, lookup, lookup_mut,
    manual_recovery, now_iso, read_json_file, recovery_file, set_path, wire_state_file,
};

const BASE_URL_KEY: &str = "env.ANTHROPIC_BASE_URL";
const TOOL_SEARCH_KEY: &str = "env.ENABLE_TOOL_SEARCH";
const LEAN_KEY: &str = "env.CLAUDE_CODE_AUTO_COMPACT_WINDOW";
pub const LEAN_WINDOW: &str = "200000";

fn settings_path() -> PathBuf {
    crate::paths::claude_dir().join("settings.json")
}

fn is_our_url(v: &str, ours: &str) -> bool {
    v == ours
}

fn refuse(msg: &str) -> anyhow::Error {
    anyhow::anyhow!("{msg} Nothing was changed.")
}

pub async fn connect(
    cfg: &Config,
    force: bool,
    lean: bool,
    statusline: bool,
    no_service: bool,
    dry_run: bool,
) -> anyhow::Result<()> {
    let ours = cfg.engine_url();
    let bin = crate::paths::bin_install_path();
    let path = settings_path();
    let old_state = crate::wire::read_state("claude")?;
    let mut settings = match crate::wire::read_optional(&path)? {
        Some(text) => serde_json::from_str::<Value>(&text)
            .map_err(|_| refuse("settings.json is not valid JSON"))?,
        None => json!({}),
    };
    if !settings.is_object()
        || settings.get("env").is_some_and(|v| !v.is_object())
        || settings.get("hooks").is_some_and(|v| !v.is_object())
        || lookup(&settings, "hooks.SessionStart").is_some_and(|v| !v.is_array())
    {
        return Err(refuse(
            "settings, env and hooks must be objects; SessionStart must be an array",
        ));
    }
    if old_state
        .as_ref()
        .is_some_and(|s| s.pointer("/written/env.ANTHROPIC_BASE_URL").is_some())
    {
        let old = old_state.as_ref().unwrap();
        if old["written"]
            .as_object()
            .is_some_and(|w| w.iter().all(|(k, v)| lookup(&settings, k) == Some(v)))
        {
            println!("claude: already connected; original backup preserved. Uninstall before changing options.");
            return Ok(());
        }
        return Err(refuse(
            "saved Claude settings differ; uninstall or resolve the backup before reconnecting",
        ));
    }

    let base_now = lookup(&settings, BASE_URL_KEY)
        .and_then(Value::as_str)
        .unwrap_or("");
    if !base_now.is_empty()
        && !is_our_url(base_now, &ours)
        && base_now != "https://api.anthropic.com"
        && !force
    {
        return Err(refuse(&format!(
            "ANTHROPIC_BASE_URL already points at {base_now}, another gateway. \
                 Remove it, or add --force to replace it (uninstall restores the old value)."
        )));
    }
    if lookup(&settings, "env.ANTHROPIC_CUSTOM_HEADERS")
        .and_then(Value::as_str)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
        && !force
    {
        return Err(refuse(
            "ANTHROPIC_CUSTOM_HEADERS is already set. Remove it, or add --force. ",
        ));
    }

    // Record previous values for everything we are about to write.
    let mut written = old_state
        .as_ref()
        .and_then(|s| s["written"].as_object())
        .cloned()
        .unwrap_or_default();
    let mut previous = old_state
        .as_ref()
        .and_then(|s| s["previous"].as_object())
        .cloned()
        .unwrap_or_default();
    {
        let mut record = |key: &str, value: Value| {
            previous
                .entry(key.to_string())
                .or_insert_with(|| lookup(&settings, key).cloned().unwrap_or(Value::Null));
            written.insert(key.to_string(), value);
        };
        record(BASE_URL_KEY, Value::String(ours.clone()));
        if lookup(&settings, TOOL_SEARCH_KEY).is_none() {
            record(TOOL_SEARCH_KEY, Value::String("true".into()));
        }
        if lean && lookup(&settings, LEAN_KEY).is_none() {
            record(LEAN_KEY, Value::String(LEAN_WINDOW.into()));
        }
        if statusline {
            record(
                "statusLine",
                json!({"type": "command", "command": format!("{} statusline", crate::wire::command_path(&bin))}),
            );
        }
    }

    // SessionStart hook.
    let hook_entry = json!({"hooks": [{"type": "command", "command": format!("{} serve --ensure", crate::wire::command_path(&bin))}]});
    let hook_existed = lookup(&settings, "hooks").is_some();
    let session_start_existed = lookup(&settings, "hooks.SessionStart").is_some();
    let entry_json = serde_json::to_string(&hook_entry)?;
    let mut session_start = lookup(&settings, "hooks.SessionStart")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let hook_added = !session_start.iter().any(|e| {
        serde_json::to_string(e)
            .map(|s| s == entry_json)
            .unwrap_or(false)
    });
    if hook_added {
        session_start.push(hook_entry.clone());
    }

    // Apply.
    set_path(&mut settings, BASE_URL_KEY, Value::String(ours.clone()));
    if let Some(v) = written.get(TOOL_SEARCH_KEY) {
        set_path(&mut settings, TOOL_SEARCH_KEY, v.clone());
    }
    if let Some(v) = written.get(LEAN_KEY) {
        set_path(&mut settings, LEAN_KEY, v.clone());
    }
    if let Some(v) = written.get("statusLine") {
        set_path(&mut settings, "statusLine", v.clone());
    }
    set_path(
        &mut settings,
        "hooks.SessionStart",
        Value::Array(session_start),
    );

    // Persist state first, then settings (mirrors the original's ordering).
    let lean_managed = written.contains_key(LEAN_KEY);
    let state = json!({
        "version": 1,
        "connected_at": now_iso(),
        "engine_url": ours,
        "written": Value::Object(written),
        "previous": Value::Object(previous),
        "hook": {
            "existed": hook_existed,
            "session_start_existed": session_start_existed,
            "entry": hook_entry,
            "added": hook_added,
        },
        "lean": lean_managed,
        "statusline": statusline,
        "service": !no_service,
        "bin": bin.display().to_string(),
    });
    let written = serde_json::to_string_pretty(&settings)? + "\n";
    if dry_run {
        crate::wire::preview(&path, &written);
        return Ok(());
    }
    let bin = ensure_bin()?;
    let service_used = !no_service && crate::wire::systemd::install(&bin);
    if !ensure_engine(cfg).await? {
        return Err(refuse("the ShrinkGate engine did not start"));
    }
    crate::wire::persist_connection("claude", &path, &written, &state)?;

    println!(
        "Connected. Claude Code now sends its requests through ShrinkGate on this computer ({}).",
        ours
    );
    if !service_used && !no_service {
        println!("systemd user service unavailable; the SessionStart hook keeps the engine running instead.");
    }
    if lean {
        println!("Keep sessions lean: auto-compact window capped at {LEAN_WINDOW} tokens.");
    }
    println!("Start a new Claude Code session to use the connection.");
    Ok(())
}

pub fn status(cfg: &Config) -> String {
    let path = settings_path();
    let state = read_json_file(&wire_state_file("claude"));
    let mut lines = Vec::new();
    let current_settings = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
    match &current_settings {
        Some(settings) => {
            let base = lookup(settings, BASE_URL_KEY)
                .and_then(Value::as_str)
                .unwrap_or("");
            match &state {
                Some(st)
                    if st
                        .get("written")
                        .and_then(|w| w.get(BASE_URL_KEY))
                        .is_some()
                        && lookup(settings, BASE_URL_KEY)
                            == st.get("written").and_then(|w| w.get(BASE_URL_KEY)) =>
                {
                    lines.push("claude: connected through the recorded ShrinkGate route".into());
                }
                Some(st)
                    if st
                        .get("written")
                        .and_then(|w| w.get(BASE_URL_KEY))
                        .is_none() =>
                {
                    lines.push("claude: routing not managed (lean settings/recovery only)".into())
                }
                Some(_) => {
                    lines.push("claude: settings.json no longer matches what ShrinkGate wrote. Run `shrinkgate uninstall claude` to restore.".into());
                }
                None if !base.is_empty() && is_our_url(base, &cfg.engine_url()) => {
                    lines.push(
                        "claude: loopback ANTHROPIC_BASE_URL is not managed by ShrinkGate".into(),
                    );
                }
                None if !base.is_empty() => {
                    lines.push("claude: external ANTHROPIC_BASE_URL is configured".into());
                }
                None => lines.push("claude: not connected (no ANTHROPIC_BASE_URL)".into()),
            }
        }
        None => lines.push(format!("claude: no settings file at {path:?}")),
    }
    if let (Some(settings), Some(st)) = (&current_settings, &state) {
        let written = st.get("written");
        if st.get("lean").and_then(Value::as_bool).unwrap_or(false)
            && written
                .and_then(|w| w.get(LEAN_KEY))
                .is_some_and(|v| lookup(settings, LEAN_KEY) == Some(v))
        {
            lines.push(format!(
                "claude: keep sessions lean on (auto-compact window {LEAN_WINDOW})"
            ));
        }
        if st
            .get("statusline")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && written
                .and_then(|w| w.get("statusLine"))
                .is_some_and(|v| lookup(settings, "statusLine") == Some(v))
        {
            lines.push("claude: statusline wired".into());
        }
    }
    lines.join("\n")
}

pub fn recover(lean_only: bool) -> anyhow::Result<()> {
    let Some(state) = legacy_snapshot("claude")? else {
        println!("No legacy Claude snapshot; settings kept.");
        return Ok(());
    };
    let path = settings_path();
    let snapshot_path = wire_state_file("claude");
    let (Some(written), Some(previous)) =
        (state["written"].as_object(), state["previous"].as_object())
    else {
        return Err(manual_recovery(
            &snapshot_path,
            "invalid Claude recovery maps",
        ));
    };
    if lean_only && !written.contains_key(LEAN_KEY) {
        return Ok(());
    }
    let raw = recovery_file(&path)
        .ok()
        .flatten()
        .ok_or_else(|| manual_recovery(&path, "settings are missing, unreadable or unsafe"))?;
    let before = crate::wire::parse_json_no_duplicates(&raw)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| manual_recovery(&path, "expected a JSON settings object"))?;
    let mut restored = before.clone();
    let mut unresolved = Vec::new();
    if !lean_only
        && written.keys().any(|key| {
            !matches!(
                key.as_str(),
                BASE_URL_KEY | TOOL_SEARCH_KEY | LEAN_KEY | "statusLine"
            )
        })
    {
        unresolved.push("unrecognized setting in snapshot");
    }
    for key in [BASE_URL_KEY, TOOL_SEARCH_KEY, LEAN_KEY, "statusLine"] {
        if lean_only && key != LEAN_KEY {
            continue;
        }
        let Some(managed) = written.get(key) else {
            continue;
        };
        let valid_managed = match key {
            BASE_URL_KEY => managed
                .as_str()
                .and_then(|url| url.strip_prefix("http://127.0.0.1:"))
                .and_then(|port| port.parse::<u16>().ok())
                .is_some_and(|port| port != 0),
            TOOL_SEARCH_KEY => managed == "true",
            LEAN_KEY => managed == LEAN_WINDOW,
            "statusLine" => managed.as_object().is_some_and(|obj| {
                obj.len() == 2
                    && obj.get("type").and_then(Value::as_str) == Some("command")
                    && obj
                        .get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|cmd| is_shrinkgate_command(cmd, " statusline"))
            }),
            _ => unreachable!(),
        };
        let original = previous.get(key).filter(|value| !value.is_null());
        match (lookup(&before, key), original) {
            (current, Some(old)) if valid_managed && current == Some(old) => {}
            (current, Some(old)) if valid_managed && current == Some(managed) => {
                set_path(&mut restored, key, old.clone());
            }
            _ => unresolved.push(key),
        }
    }
    if !lean_only && !recover_hook(&mut restored, state.get("hook")) {
        unresolved.push("hooks.SessionStart");
    }
    if restored != before {
        anyhow::ensure!(
            legacy_snapshot("claude")?.as_ref() == Some(&state),
            manual_recovery(&snapshot_path, "snapshot changed during recovery")
        );
        apply_recovery(
            &path,
            &raw,
            Some(&(serde_json::to_string_pretty(&restored)? + "\n")),
        )?;
    }
    anyhow::ensure!(
        unresolved.is_empty(),
        manual_recovery(
            &path,
            &format!("unresolved Claude settings: {}", unresolved.join(", "))
        )
    );
    if lean_only {
        println!("Claude compact-window recovery verified; snapshot kept.");
    }
    Ok(())
}

fn is_shrinkgate_command(cmd: &str, suffix: &str) -> bool {
    let Some(exe_part) = cmd.strip_suffix(suffix) else {
        return false;
    };
    let trimmed = exe_part.trim();
    let unquoted = if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    matches!(
        unquoted.rsplit(['/', '\\']).next(),
        Some("shrinkgate" | "shrinkgate.exe")
    )
}

fn hook_commands(entry: &Value) -> impl Iterator<Item = &str> {
    entry["hooks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|hook| hook["command"].as_str())
}

fn recover_hook(settings: &mut Value, hook: Option<&Value>) -> bool {
    let Some(hook) = hook else { return true };
    match hook.get("added") {
        Some(Value::Bool(false)) => return true,
        Some(Value::Bool(true)) => {}
        None if hook["session_start_existed"] == false => {}
        _ => return false,
    }
    let entry = &hook["entry"];
    let Some(command) = hook_commands(entry).next() else {
        return false;
    };
    if !is_shrinkgate_command(command, " serve --ensure")
        || *entry != json!({"hooks":[{"type":"command","command":command}]})
    {
        return false;
    }
    let Some(executable_invocation) = command.strip_suffix(" serve --ensure") else {
        return false;
    };
    if settings
        .get("hooks")
        .is_some_and(|value| !value.is_object())
    {
        return false;
    }
    let Some(session_start) = lookup_mut(settings, "hooks.SessionStart") else {
        return true;
    };
    let Some(entries) = session_start.as_array_mut() else {
        return false;
    };
    let exact_matches = entries
        .iter()
        .enumerate()
        .filter(|(_, current)| *current == entry)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    let has_recognizable_edit = entries.iter().any(|current| {
        current != entry
            && hook_commands(current).any(|cur| {
                cur == executable_invocation
                    || cur.starts_with(&format!("{executable_invocation} "))
            })
    });
    if has_recognizable_edit {
        return false;
    }
    match exact_matches.as_slice() {
        [] => true,
        [index] => {
            entries.remove(*index);
            true
        }
        _ => false,
    }
}

pub fn lean_status() {
    let configured = read_json_file(&settings_path())
        .is_some_and(|settings| lookup(&settings, LEAN_KEY).is_some());
    println!(
        "lean: {}",
        if configured {
            "custom window configured"
        } else {
            "no custom window found"
        }
    );
}
