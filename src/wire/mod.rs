//! Agent wiring: point coding agents at the local gateway, record what was
//! changed, restore it on uninstall. Mirrors the stateful-restore design of
//! the original connector (previous values recorded, restored only while the
//! file still holds what we wrote).

pub mod claude;
pub mod codex;
pub mod muse;
pub mod opencode;
pub mod service;
pub mod systemd;

use serde_json::Value;
use std::path::{Path, PathBuf};

use crate::config::Config;

pub fn wire_state_file(agent: &str) -> PathBuf {
    crate::paths::state_dir().join(format!("wire-{agent}.json"))
}

pub fn read_json_file(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Atomically replace private data, with permissions set before any bytes are written.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("path has no parent"))?;
    anyhow::ensure!(
        !std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()),
        "refusing to replace symlink {}; manage this file manually",
        path.display()
    );
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn write_json_private(path: &Path, v: &Value) -> anyhow::Result<()> {
    atomic_write(path, (serde_json::to_string_pretty(v)? + "\n").as_bytes())
}

/// Serialize CLI changes across processes, including recovery state updates.
pub fn config_lock() -> anyhow::Result<std::fs::File> {
    let dir = crate::paths::state_dir();
    let path = dir.join("config.lock");
    check_recovery_path(&path)?;
    std::fs::create_dir_all(&dir)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)?;
    fs2::FileExt::try_lock_exclusive(&file)
        .map_err(|_| anyhow::anyhow!("another ShrinkGate configuration command is running"))?;
    Ok(file)
}

fn check_recovery_path(path: &Path) -> anyhow::Result<()> {
    for component in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        match std::fs::symlink_metadata(component) {
            Ok(m) if (component == path && m.is_file()) || (component != path && m.is_dir()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => anyhow::bail!(
                "cannot use {}: expected a regular file without symlinks",
                path.display()
            ),
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn open_pinned_parent(parent: &Path) -> anyhow::Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    const O_DIRECTORY: i32 = 0o200000;
    const O_NOFOLLOW: i32 = 0o400000;
    for component in parent.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        let meta = std::fs::symlink_metadata(component)?;
        anyhow::ensure!(
            meta.is_dir(),
            "cannot use {}: expected a directory without symlinks",
            parent.display()
        );
    }
    let dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_DIRECTORY | O_NOFOLLOW)
        .open(parent)?;
    let dir_meta = dir.metadata()?;
    let path_meta = std::fs::symlink_metadata(parent)?;
    anyhow::ensure!(
        dir_meta.is_dir()
            && path_meta.is_dir()
            && dir_meta.dev() == path_meta.dev()
            && dir_meta.ino() == path_meta.ino(),
        "cannot use {}: parent directory changed",
        parent.display()
    );
    Ok(dir)
}

#[cfg(target_os = "linux")]
fn read_pinned_leaf_nofollow(leaf: &Path) -> anyhow::Result<Option<(String, u64, u64)>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    const O_NOFOLLOW: i32 = 0o400000;
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(leaf)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.is_file(),
        "cannot use {}: expected a regular file",
        leaf.display()
    );
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(Some((text, meta.dev(), meta.ino())))
}

pub fn recovery_file(path: &Path) -> anyhow::Result<Option<String>> {
    check_recovery_path(path)?;
    #[cfg(target_os = "linux")]
    {
        let Some(parent) = path.parent() else {
            anyhow::bail!("cannot read {}", path.display());
        };
        let Some(name) = path.file_name() else {
            anyhow::bail!("cannot read {}", path.display());
        };
        let dir = match open_pinned_parent(parent) {
            Ok(dir) => dir,
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(None);
            }
            Err(_) => anyhow::bail!("cannot read {}", path.display()),
        };
        let leaf = PathBuf::from(format!(
            "/proc/self/fd/{}",
            std::os::unix::io::AsRawFd::as_raw_fd(&dir)
        ))
        .join(name);
        read_pinned_leaf_nofollow(&leaf)
            .map(|opt| opt.map(|(text, _, _)| text))
            .map_err(|_| anyhow::anyhow!("cannot read {}", path.display()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        read_optional(path).map_err(|_| anyhow::anyhow!("cannot read {}", path.display()))
    }
}

pub fn manual_recovery(path: &Path, issue: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{}: {issue}. For direct use, disable the ShrinkGate endpoint override in the client or start a direct session; keep the snapshot.",
        path.display()
    )
}

pub fn parse_json_no_duplicates(text: &str) -> anyhow::Result<Value> {
    let value: Value = serde_json::from_str(text)?;
    check_no_duplicate_keys(text).map_err(|_| anyhow::anyhow!("duplicate JSON object key"))?;
    Ok(value)
}

fn check_no_duplicate_keys(text: &str) -> Result<(), ()> {
    struct Scanner<'a> {
        src: &'a str,
        bytes: &'a [u8],
        pos: usize,
    }
    impl<'a> Scanner<'a> {
        fn skip_ws(&mut self) {
            while let Some(&b) = self.bytes.get(self.pos) {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }
        fn scan_string(&mut self) -> Result<String, ()> {
            let start = self.pos;
            if self.bytes.get(self.pos) != Some(&b'"') {
                return Err(());
            }
            self.pos += 1;
            while let Some(&b) = self.bytes.get(self.pos) {
                self.pos += 1;
                if b == b'\\' {
                    self.pos += 1;
                } else if b == b'"' {
                    return serde_json::from_str::<String>(&self.src[start..self.pos])
                        .map_err(|_| ());
                }
            }
            Err(())
        }
        fn scan_value(&mut self) -> Result<(), ()> {
            self.skip_ws();
            match self.bytes.get(self.pos).copied() {
                Some(b'"') => {
                    self.scan_string()?;
                    Ok(())
                }
                Some(b'{') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.bytes.get(self.pos) == Some(&b'}') {
                        self.pos += 1;
                        return Ok(());
                    }
                    let mut keys = std::collections::HashSet::new();
                    loop {
                        self.skip_ws();
                        let key = self.scan_string()?;
                        if !keys.insert(key) {
                            return Err(());
                        }
                        self.skip_ws();
                        if self.bytes.get(self.pos) != Some(&b':') {
                            return Err(());
                        }
                        self.pos += 1;
                        self.scan_value()?;
                        self.skip_ws();
                        match self.bytes.get(self.pos) {
                            Some(&b',') => self.pos += 1,
                            Some(&b'}') => {
                                self.pos += 1;
                                return Ok(());
                            }
                            _ => return Err(()),
                        }
                    }
                }
                Some(b'[') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.bytes.get(self.pos) == Some(&b']') {
                        self.pos += 1;
                        return Ok(());
                    }
                    loop {
                        self.scan_value()?;
                        self.skip_ws();
                        match self.bytes.get(self.pos) {
                            Some(&b',') => self.pos += 1,
                            Some(&b']') => {
                                self.pos += 1;
                                return Ok(());
                            }
                            _ => return Err(()),
                        }
                    }
                }
                Some(_) => {
                    while let Some(&b) = self.bytes.get(self.pos) {
                        if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                            break;
                        }
                        self.pos += 1;
                    }
                    Ok(())
                }
                None => Err(()),
            }
        }
    }
    let mut scanner = Scanner {
        src: text,
        bytes: text.as_bytes(),
        pos: 0,
    };
    scanner.scan_value()
}

pub fn legacy_snapshot(agent: &str) -> anyhow::Result<Option<Value>> {
    let path = wire_state_file(agent);
    let Some(text) = recovery_file(&path)
        .map_err(|_| manual_recovery(&path, "snapshot is unreadable or unsafe"))?
    else {
        return Ok(None);
    };
    let state: Value = parse_json_no_duplicates(&text)
        .map_err(|_| manual_recovery(&path, "invalid legacy snapshot"))?;
    anyhow::ensure!(
        state.get("version").and_then(Value::as_u64) == Some(1),
        manual_recovery(&path, "unsupported recovery snapshot version")
    );
    Ok(Some(state))
}

fn recovery_target(path: &Path) -> anyhow::Result<Option<String>> {
    recovery_file(path).map_err(|_| manual_recovery(path, "settings are unreadable or unsafe"))
}

pub fn apply_recovery(path: &Path, before: &str, restored: Option<&str>) -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::io::Write;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::os::unix::io::AsRawFd;

        let parent = path
            .parent()
            .ok_or_else(|| manual_recovery(path, "settings are unreadable or unsafe"))?;
        let name = path
            .file_name()
            .ok_or_else(|| manual_recovery(path, "settings are unreadable or unsafe"))?;
        let dir = open_pinned_parent(parent)
            .map_err(|_| manual_recovery(path, "settings are unreadable or unsafe"))?;
        let dir_fd_path = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        let leaf = dir_fd_path.join(name);
        let (cur, dev, ino) = read_pinned_leaf_nofollow(&leaf)
            .map_err(|_| manual_recovery(path, "settings are unreadable or unsafe"))?
            .ok_or_else(|| manual_recovery(path, "settings changed during recovery"))?;
        anyhow::ensure!(
            cur == before,
            manual_recovery(path, "settings changed during recovery")
        );

        match restored {
            Some(text) => {
                let mut tmp = tempfile::NamedTempFile::new_in(&dir_fd_path)
                    .map_err(|_| manual_recovery(path, "could not write and sync settings"))?;
                tmp.as_file()
                    .set_permissions(std::fs::Permissions::from_mode(0o600))
                    .map_err(|_| manual_recovery(path, "could not write and sync settings"))?;
                tmp.write_all(text.as_bytes())
                    .map_err(|_| manual_recovery(path, "could not write and sync settings"))?;
                tmp.as_file()
                    .sync_all()
                    .map_err(|_| manual_recovery(path, "could not write and sync settings"))?;
                let (recheck, rdev, rino) = read_pinned_leaf_nofollow(&leaf)
                    .map_err(|_| manual_recovery(path, "settings are unreadable or unsafe"))?
                    .ok_or_else(|| manual_recovery(path, "settings changed during recovery"))?;
                anyhow::ensure!(
                    rdev == dev && rino == ino && recheck == before,
                    manual_recovery(path, "settings changed during recovery")
                );
                tmp.persist(&leaf)
                    .map_err(|_| manual_recovery(path, "could not write and sync settings"))?;
                dir.sync_all()
                    .map_err(|_| manual_recovery(path, "could not write and sync settings"))?;
                let verified = read_pinned_leaf_nofollow(&leaf)
                    .map_err(|_| manual_recovery(path, "restored settings could not be verified"))?
                    .map(|(s, _, _)| s);
                anyhow::ensure!(
                    verified.as_deref() == Some(text),
                    manual_recovery(path, "restored settings could not be verified")
                );
                Ok(())
            }
            None => {
                let meta = std::fs::symlink_metadata(&leaf)
                    .map_err(|_| manual_recovery(path, "settings are unreadable or unsafe"))?;
                let (recheck, rdev, rino) = read_pinned_leaf_nofollow(&leaf)
                    .map_err(|_| manual_recovery(path, "settings are unreadable or unsafe"))?
                    .ok_or_else(|| manual_recovery(path, "settings changed during recovery"))?;
                anyhow::ensure!(
                    meta.is_file()
                        && meta.dev() == dev
                        && meta.ino() == ino
                        && rdev == dev
                        && rino == ino
                        && recheck == before,
                    manual_recovery(path, "settings changed during recovery")
                );
                std::fs::remove_file(&leaf)
                    .map_err(|_| manual_recovery(path, "could not write and sync settings"))?;
                dir.sync_all()
                    .map_err(|_| manual_recovery(path, "could not write and sync settings"))?;
                let verified = read_pinned_leaf_nofollow(&leaf).map_err(|_| {
                    manual_recovery(path, "restored settings could not be verified")
                })?;
                anyhow::ensure!(
                    verified.is_none(),
                    manual_recovery(path, "restored settings could not be verified")
                );
                Ok(())
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        anyhow::ensure!(
            recovery_target(path)?.as_deref() == Some(before),
            manual_recovery(path, "settings changed during recovery")
        );
        let result = match restored {
            Some(text) => atomic_write(path, text.as_bytes()),
            None => (|| -> anyhow::Result<()> {
                std::fs::remove_file(path)?;
                #[cfg(unix)]
                std::fs::File::open(path.parent().unwrap())?.sync_all()?;
                Ok(())
            })(),
        };
        result.map_err(|_| manual_recovery(path, "could not write and sync settings"))?;
        anyhow::ensure!(
            recovery_target(path)?.as_deref() == restored,
            manual_recovery(path, "restored settings could not be verified")
        );
        Ok(())
    }
}

pub fn recover_whole_file(
    agent: &str,
    path: &Path,
    valid_written: impl Fn(&str) -> bool,
    valid_original: impl Fn(&str) -> bool,
) -> anyhow::Result<()> {
    let Some(state) = legacy_snapshot(agent)? else {
        println!("No legacy {agent} snapshot; settings kept.");
        return Ok(());
    };
    let snapshot_path = wire_state_file(agent);
    let written = state
        .get("written")
        .and_then(Value::as_str)
        .filter(|text| valid_written(text))
        .ok_or_else(|| manual_recovery(&snapshot_path, "invalid managed settings in snapshot"))?;
    let original = match state.get("original") {
        Some(Value::Null) => None,
        Some(Value::String(text)) if valid_original(text) => Some(text.as_str()),
        _ => {
            return Err(manual_recovery(
                &snapshot_path,
                "missing or invalid original settings",
            ))
        }
    };
    let current = recovery_target(path)?;
    if current.as_deref() == original {
        return Ok(());
    }
    anyhow::ensure!(
        current.as_deref() == Some(written),
        manual_recovery(path, "settings differ from the legacy snapshot")
    );
    anyhow::ensure!(
        legacy_snapshot(agent)?.as_ref() == Some(&state),
        manual_recovery(&snapshot_path, "snapshot changed during recovery")
    );
    apply_recovery(path, written, original)
}

pub fn read_optional(path: &Path) -> anyhow::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn read_state(agent: &str) -> anyhow::Result<Option<Value>> {
    let Some(text) = read_optional(&wire_state_file(agent))? else {
        return Ok(None);
    };
    let v: Value = serde_json::from_str(&text)?;
    anyhow::ensure!(
        v.is_object(),
        "invalid {agent} recovery state: expected an object"
    );
    if agent == "claude" {
        anyhow::ensure!(
            v["written"].is_object() && v["previous"].is_object(),
            "invalid Claude recovery maps; state retained"
        );
    } else {
        anyhow::ensure!(
            v["written"].is_string() && (v["original"].is_null() || v["original"].is_string()),
            "invalid {agent} recovery snapshot; state retained"
        );
    }
    Ok(Some(v))
}

/// Keep the first recovery snapshot; never overwrite it on reconnect.
pub fn already_connected(agent: &str, path: &Path) -> anyhow::Result<bool> {
    if let Some(state) = read_state(agent)? {
        let current = read_optional(path)?;
        if current.as_deref() == state.get("written").and_then(Value::as_str) {
            println!("{agent}: already connected; original backup preserved. Uninstall before changing options.");
            return Ok(true);
        }
        anyhow::bail!("{agent}: recovery state exists but settings changed; uninstall or resolve the saved backup before reconnecting");
    }
    Ok(false)
}

pub fn persist_connection(
    agent: &str,
    path: &Path,
    written: &str,
    state: &Value,
) -> anyhow::Result<()> {
    let state_path = wire_state_file(agent);
    let previous_state = read_optional(&state_path)?;
    write_json_private(&state_path, state)?;
    if let Err(error) = atomic_write(path, written.as_bytes()) {
        match previous_state {
            Some(s) => atomic_write(&state_path, s.as_bytes())?,
            None => std::fs::remove_file(&state_path)?,
        }
        return Err(error);
    }
    Ok(())
}

pub fn preview(path: &Path, written: &str) {
    println!(
        "Dry run: proposed contents of {}\n{}",
        path.display(),
        written
    );
    println!("No configuration, service, or binary was changed.");
}

/// Copies the running binary to `~/.local/bin/shrinkgate` so hooks and the
/// systemd unit have a stable path.
pub fn ensure_bin() -> anyhow::Result<PathBuf> {
    let dst = crate::paths::bin_install_path();
    let src = std::env::current_exe()?;
    if src.canonicalize().ok() != dst.canonicalize().ok() {
        let bytes = std::fs::read(&src)?;
        if std::fs::read(&dst).ok().as_deref() != Some(&bytes) {
            atomic_write(&dst, &bytes)?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(dst)
}

pub fn command_path(path: &Path) -> String {
    #[cfg(unix)]
    {
        format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
    }
    #[cfg(not(unix))]
    {
        format!("\"{}\"", path.display())
    }
}

/// Read bounded health metadata. Configuration/version checks are explicit.
pub async fn engine_info(port: u16) -> Option<Value> {
    probe_engine(port, "/healthz").await
}

async fn probe_engine(port: u16, path: &str) -> Option<Value> {
    let probe = async {
        use http_body_util::BodyExt;
        let req = hyper::Request::builder()
            .uri(format!("http://127.0.0.1:{port}{path}"))
            .body(crate::upstream::full(bytes::Bytes::new()))
            .ok()?;
        let resp = crate::upstream::make_client().request(req).await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = http_body_util::Limited::new(resp.into_body(), 4096)
            .collect()
            .await
            .ok()?
            .to_bytes();
        let v: Value = serde_json::from_slice(&bytes).ok()?;
        if v["engine"] == "shrinkgate" && v["ok"] == true && v["port"] == port {
            Some(v)
        } else {
            None
        }
    };
    tokio::time::timeout(std::time::Duration::from_millis(700), probe)
        .await
        .ok()
        .flatten()
}

pub fn executable_sha256() -> anyhow::Result<String> {
    use std::io::Read;
    // On Linux this opens the executed inode even if the pathname was replaced.
    #[cfg(target_os = "linux")]
    let mut file = std::fs::File::open("/proc/self/exe")?;
    #[cfg(not(target_os = "linux"))]
    let mut file = std::fs::File::open(std::env::current_exe()?)?;
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0; 64 * 1024];
    loop {
        let len = file.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        digest.update(&buffer[..len]);
    }
    Ok(crate::store::hex_digest(digest.finish().as_ref()))
}

pub fn preview_build_matches(info: &Value) -> bool {
    info["health_protocol"] == crate::server::READINESS_PROTOCOL
        && info["mode"] == "bypass"
        && info["shrink"] == false
        && executable_sha256().is_ok_and(|sha| info["build_sha256"] == sha)
}

pub async fn preview_ready(port: u16, binding: &crate::config::Binding) -> bool {
    probe_engine(port, &format!("/p/{}/_ready", binding.id))
        .await
        .is_some_and(|info| info["binding_id"] == binding.id && preview_build_matches(&info))
}

pub fn health_matches(info: &Value, cfg: &Config) -> bool {
    info["version"] == env!("CARGO_PKG_VERSION")
        && info["health_protocol"] == 2
        && info["config_fingerprint"] == cfg.fingerprint()
}

pub async fn engine_matches(cfg: &Config) -> bool {
    engine_info(cfg.port)
        .await
        .is_some_and(|v| health_matches(&v, cfg))
}

/// Inspect managed configuration rather than parsing human-readable status text.
pub fn wiring_issues() -> Vec<String> {
    let mut issues = Vec::new();
    for (agent, path) in [
        ("claude", crate::paths::claude_dir().join("settings.json")),
        ("codex", crate::paths::codex_dir().join("config.toml")),
        ("opencode", crate::paths::opencode_config()),
    ] {
        let check = (|| -> anyhow::Result<()> {
            let state = read_state(agent)?;
            let current = read_optional(&path)?;
            if let Some(ref text) = current {
                if agent == "codex" {
                    text.parse::<toml_edit::DocumentMut>()?;
                } else {
                    anyhow::ensure!(
                        serde_json::from_str::<Value>(text)?.is_object(),
                        "settings must be an object"
                    );
                }
            }
            if let Some(state) = state {
                if agent == "claude" {
                    let doc: Value = serde_json::from_str(current.as_deref().unwrap_or("{}"))?;
                    for (key, value) in state["written"].as_object().unwrap() {
                        anyhow::ensure!(
                            lookup(&doc, key) == Some(value),
                            "managed setting {key} changed or is missing"
                        );
                    }
                    if state.pointer("/hook/added").and_then(Value::as_bool) == Some(true) {
                        anyhow::ensure!(
                            lookup(&doc, "hooks.SessionStart")
                                .and_then(Value::as_array)
                                .is_some_and(|entries| entries.contains(&state["hook"]["entry"])),
                            "managed SessionStart hook changed or is missing"
                        );
                    }
                } else {
                    anyhow::ensure!(
                        current.as_deref() == state["written"].as_str(),
                        "managed configuration changed or is missing"
                    );
                }
            }
            Ok(())
        })();
        if let Err(e) = check {
            issues.push(format!("{agent}: {e}"));
        }
    }
    issues
}

/// Starts the engine if it is not already answering. Tries the systemd user
/// unit first, then spawns a detached `serve` as a fallback.
pub async fn ensure_engine(cfg: &Config) -> anyhow::Result<bool> {
    if let Some(info) = engine_info(cfg.port).await {
        anyhow::ensure!(health_matches(&info, cfg), "an engine is running with a different configuration/version; stop and restart it before connecting");
        return Ok(true);
    }
    if !systemd::start() {
        spawn_detached_serve(cfg);
    }
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if engine_matches(cfg).await {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(unix)]
pub fn spawn_detached_serve(cfg: &Config) {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let _ = std::process::Command::new(exe)
        .args(["serve", "--quiet", "--port", &cfg.port.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn();
}

#[cfg(windows)]
pub fn spawn_detached_serve(cfg: &Config) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    const DETACHED_PROCESS: u32 = 0x00000008;
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let _ = std::process::Command::new(exe)
        .args(["serve", "--quiet", "--port", &cfg.port.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .spawn();
}

#[cfg(not(any(unix, windows)))]
pub fn spawn_detached_serve(cfg: &Config) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let _ = std::process::Command::new(exe)
        .args(["serve", "--quiet", "--port", &cfg.port.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// `shrinkgate serve --ensure` command line used by Claude Code's SessionStart
/// hook: exits immediately when healthy, otherwise starts the engine.
pub async fn ensure_command(cfg: &Config) -> i32 {
    match ensure_engine(cfg).await {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            eprintln!("shrinkgate ensure: {e:#}");
            1
        }
    }
}

/// Dotted-path get/set/remove on a settings JSON document.
/// `env.ANTHROPIC_BASE_URL`, `statusLine`, `hooks.SessionStart`, ...
fn split_path(key: &str) -> Vec<String> {
    key.split('.').map(|s| s.to_string()).collect()
}

pub fn lookup<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    let mut cur = doc;
    for part in split_path(key) {
        cur = cur.get(&part)?;
    }
    Some(cur)
}

fn lookup_mut<'a>(doc: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    let mut cur = doc;
    for part in split_path(key) {
        cur = cur.get_mut(&part)?;
    }
    Some(cur)
}

pub(crate) fn set_path(doc: &mut Value, key: &str, value: Value) {
    let parts = split_path(key);
    let mut cur = doc;
    for (i, part) in parts.iter().enumerate() {
        if i == parts.len() - 1 {
            if !cur.is_object() {
                *cur = Value::Object(serde_json::Map::new());
            }
            cur.as_object_mut().unwrap().insert(part.clone(), value);
            return;
        }
        if !cur.is_object() {
            *cur = Value::Object(serde_json::Map::new());
        }
        cur = cur
            .as_object_mut()
            .unwrap()
            .entry(part.clone())
            .or_insert(Value::Object(serde_json::Map::new()));
    }
}

pub(crate) fn remove_path(doc: &mut Value, key: &str) -> bool {
    let parts = split_path(key);
    let mut cur = doc;
    for (i, part) in parts.iter().enumerate() {
        if i == parts.len() - 1 {
            return cur
                .as_object_mut()
                .map(|o| o.remove(part).is_some())
                .unwrap_or(false);
        }
        match cur.get_mut(part) {
            Some(next) => cur = next,
            None => return false,
        }
    }
    false
}

/// Restores every key in `state.written` that still holds our value.
/// Returns the list of leftovers (keys the user changed since connect).
pub fn restore_written(settings: &mut Value, state: &Value) -> Vec<String> {
    let mut leftovers = Vec::new();
    let Some(written) = state.get("written").and_then(Value::as_object) else {
        return leftovers;
    };
    let previous = state.get("previous").cloned().unwrap_or(Value::Null);
    for (key, our_value) in written {
        let ours_now = lookup(settings, key);
        if ours_now != Some(our_value) {
            leftovers.push(key.clone());
            continue;
        }
        match previous.get(key) {
            Some(Value::Null) | None => {
                remove_path(settings, key);
            }
            Some(old) => set_path(settings, key, old.clone()),
        }
    }
    leftovers
}

/// True when no agent wiring state files remain (safe to remove the service).
pub fn no_other_wires(except: Option<&str>) -> bool {
    if except != Some("muse") && crate::paths::config_dir().join("muse.env").exists() {
        return false;
    }
    for agent in ["claude", "codex", "opencode"] {
        if Some(agent) == except {
            continue;
        }
        if wire_state_file(agent).exists() {
            return false;
        }
    }
    true
}

pub fn now_iso() -> String {
    let (y, m, d) = crate::store::utc_ymd(crate::store::now_ms());
    format!("{y:04}-{m:02}-{d:02}T00:00:00Z")
}
