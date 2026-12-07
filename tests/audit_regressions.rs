mod common;
use common::Harness;
use serde_json::{json, Value};

#[test]
fn lean_on_refuses_with_and_without_force_before_creating_state() {
    let h = Harness::new();
    for args in [&["lean", "on"][..], &["lean", "on", "--force"][..]] {
        assert!(!h.run(args).status.success());
    }
    assert!(!h.path("claude/settings.json").exists());
    assert!(!h.path("state/shrinkgate").exists());
}

#[test]
fn preexisting_identical_hook_survives_legacy_uninstall() {
    let h = Harness::new();
    let bin = h.path(if cfg!(windows) {
        ".local/bin/shrinkgate.exe"
    } else {
        ".local/bin/shrinkgate"
    });
    let command = if cfg!(unix) {
        format!("'{}' serve --ensure", bin.display())
    } else {
        format!("\"{}\" serve --ensure", bin.display())
    };
    let original = json!({"env":{"ANTHROPIC_BASE_URL":"https://api.anthropic.com"},"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":command}]}]},"custom":42});
    let base = format!("http://127.0.0.1:{}", h.port);
    let mut wired = original.clone();
    wired["env"]["ANTHROPIC_BASE_URL"] = json!(base);
    h.write("claude/settings.json", wired.to_string());
    h.write(
        "state/shrinkgate/wire-claude.json",
        json!({
            "version": 1,
            "written": {"env.ANTHROPIC_BASE_URL": base},
            "previous": {"env.ANTHROPIC_BASE_URL": original["env"]["ANTHROPIC_BASE_URL"]},
            "hook": {"added": false, "entry": original["hooks"]["SessionStart"][0]}
        })
        .to_string(),
    );
    h.ok(&["uninstall", "claude"]);
    let restored: Value =
        serde_json::from_slice(&std::fs::read(h.path("claude/settings.json")).unwrap()).unwrap();
    assert_eq!(restored, original);
}

#[test]
fn doctor_fails_when_the_running_listener_has_a_stale_binding() {
    use std::io::{Read, Write};
    let mut h = Harness::new();
    let write = |h: &Harness, origin| {
        h.write(
            "config/shrinkgate/config.toml",
            format!(
                "port = {}\n[profiles.work]\napi = 'responses'\norigin = 'https://{origin}'\n",
                h.port
            ),
        );
    };
    write(&h, "api.example.test");
    h.start();
    h.ok(&["doctor", "--profile", "work"]);
    let env = String::from_utf8(h.ok(&["env", "--profile", "work"]).stdout).unwrap();
    let old_path = env
        .lines()
        .find_map(|line| {
            let (_, path) = line.split_once(&format!("http://127.0.0.1:{}", h.port))?;
            path.ends_with("/v1").then_some(path)
        })
        .unwrap();
    write(&h, "different.example.test");
    assert!(!h.run(&["doctor", "--profile", "work"]).status.success());
    h.stop();
    h.start();
    h.ok(&["doctor", "--profile", "work"]);
    let mut socket = std::net::TcpStream::connect(("127.0.0.1", h.port)).unwrap();
    socket
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    write!(socket, "POST {old_path}/responses HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n", h.port).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 404 "), "{response}");
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_refuses_different_executable_bytes_with_the_same_version() {
    use std::io::Write;
    let mut h = Harness::new();
    h.write("config/shrinkgate/config.toml", format!(
        "port = {}\n[profiles.work]\napi = 'chat'\norigin = 'https://api.example.test'\nshrink = true\n", h.port
    ));
    h.start();
    h.ok(&["doctor", "--profile", "work"]);
    let different = h.path("different-shrinkgate");
    std::fs::copy(env!("CARGO_BIN_EXE_shrinkgate"), &different).unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&different)
        .unwrap()
        .write_all(b"different build bytes")
        .unwrap();
    let mut command = h.command_for(&different);
    let old_version = h.ok(&["--version"]).stdout;
    let new_version = h.command_for(&different).arg("--version").output().unwrap();
    assert!(new_version.status.success());
    assert_eq!(new_version.stdout, old_version);
    let result = command
        .args(["doctor", "--profile", "work"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("preflight failed"));
}

#[test]
fn legacy_listener_config_is_rejected_without_rewriting_it() {
    let h = Harness::new();
    let raw = format!("port = {}\ndefault_upstream = 'meta'\n", h.port);
    h.write("config/shrinkgate/config.toml", &raw);
    let result = h.run(&["serve"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("separate preview config"));
    assert_eq!(
        std::fs::read_to_string(h.path("config/shrinkgate/config.toml")).unwrap(),
        raw
    );
    assert!(!h.path("state/shrinkgate").exists());
}

#[test]
fn lean_only_state_does_not_claim_claude_is_connected() {
    let mut h = Harness::new();
    h.start();
    h.write(
        "claude/settings.json",
        r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000"}}"#,
    );
    h.write("state/shrinkgate/wire-claude.json", r#"{"version":1,"written":{"env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000"},"previous":{"env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"123456"},"lean":true}"#);
    let status = h.ok(&["status", "claude"]);
    let text = String::from_utf8_lossy(&status.stdout);
    assert!(text.contains("routing not managed"));
    assert!(!text.contains("claude: connected"));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn service_path(h: &Harness) -> std::path::PathBuf {
    h.path(if cfg!(target_os = "linux") {
        "config/systemd/user/shrinkgate.service"
    } else {
        "Library/LaunchAgents/com.shrinkgate.engine.plist"
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn fake_service_manager(h: &Harness) -> std::process::Command {
    use std::os::unix::fs::PermissionsExt;
    let directory = h.path("fake-bin");
    std::fs::create_dir_all(&directory).unwrap();
    let script = directory.join(if cfg!(target_os = "linux") {
        "systemctl"
    } else {
        "launchctl"
    });
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$SHRINKGATE_TEST_SERVICE_CALLS\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = h.command();
    let mut directories = vec![directory];
    directories.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    command.env("PATH", std::env::join_paths(directories).unwrap());
    command.env("SHRINKGATE_TEST_SERVICE_CALLS", h.path("service-calls"));
    command
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn unmanaged_service_is_never_overwritten_or_deleted() {
    let mut h = Harness::new();
    h.start();
    let path = service_path(&h);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = "[Unit]\nDescription=user-owned service\n";
    std::fs::write(&path, original).unwrap();
    assert!(!fake_service_manager(&h)
        .args(["connect", "claude"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!h.path("service-calls").exists());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    h.ok(&["uninstall", "claude"]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    assert!(!h.path("state/shrinkgate/wire-service.json").exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn seed_legacy_service(h: &Harness, current: &str) {
    let path = service_path(h);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, current).unwrap();
    h.write(
        "state/shrinkgate/wire-service.json",
        json!({
            "path": path, "written": "legacy managed service", "original": null
        })
        .to_string(),
    );
    let written = h.legacy_codex_written();
    h.seed_legacy_codex("model = 'original'\n", &written);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn managed_service_drift_is_preserved_on_legacy_uninstall() {
    let h = Harness::new();
    seed_legacy_service(&h, "edited after connect");
    h.ok(&["uninstall", "codex"]);
    assert_eq!(
        std::fs::read_to_string(service_path(&h)).unwrap(),
        "edited after connect"
    );
    assert!(h.path("state/shrinkgate/wire-service.json").exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn settings_recovery_leaves_the_owned_service_and_running_engine_alone() {
    let mut h = Harness::new();
    seed_legacy_service(&h, "legacy managed service");
    h.start();
    assert!(fake_service_manager(&h)
        .args(["uninstall", "codex"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!h.path("service-calls").exists());
    assert_eq!(
        std::fs::read_to_string(service_path(&h)).unwrap(),
        "legacy managed service"
    );
    assert!(h.path("state/shrinkgate/wire-service.json").exists());
    h.ok(&["doctor", "--profile", "work"]);
}

#[test]
fn claude_recovers_proven_keys_and_hook_without_touching_ambiguous_or_external_state() {
    let h = Harness::new();
    let settings = "claude/settings.json";
    let snapshot = "state/shrinkgate/wire-claude.json";
    let owned = json!({"hooks":[{"type":"command","command":"'/home/fixture/.local/bin/shrinkgate' serve --ensure"}]});
    let foreign = json!({"hooks":[{"type":"command","command":"other-tool"}]});
    h.write(settings, json!({"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:18793","ENABLE_TOOL_SEARCH":"true","CLAUDE_CODE_AUTO_COMPACT_WINDOW":"130000","CUSTOM":"keep"},"hooks":{"SessionStart":[owned,foreign]},"statusLine":{"type":"command","command":"external"}}).to_string());
    let saved = json!({"version":1,"written":{
        "env.ANTHROPIC_BASE_URL":"http://127.0.0.1:18793",
        "env.ENABLE_TOOL_SEARCH":"true",
        "env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000",
        "statusLine":{"type":"command","command":"shrinkgate statusline"}
    },"previous":{
        "env.ANTHROPIC_BASE_URL":"https://direct.example.test",
        "env.ENABLE_TOOL_SEARCH":null,
        "env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"123456",
        "statusLine":{"type":"command","command":"dummy-original-secret"}
    },"hook":{"added":true,"entry":owned}})
    .to_string();
    h.write(snapshot, &saved);
    h.write("state/shrinkgate/usage.jsonl", "legacy journal\n");
    for _ in 0..2 {
        let output = h.run(&["uninstall", "claude"]);
        assert!(!output.status.success());
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(message.contains("settings.json") && message.contains("ENABLE_TOOL_SEARCH"));
        assert!(!message.contains("dummy-original-secret"));
        let now: Value =
            serde_json::from_str(&std::fs::read_to_string(h.path(settings)).unwrap()).unwrap();
        assert_eq!(
            now,
            json!({"env":{"ANTHROPIC_BASE_URL":"https://direct.example.test","ENABLE_TOOL_SEARCH":"true","CLAUDE_CODE_AUTO_COMPACT_WINDOW":"130000","CUSTOM":"keep"},"hooks":{"SessionStart":[foreign]},"statusLine":{"type":"command","command":"external"}})
        );
        assert_eq!(std::fs::read_to_string(h.path(snapshot)).unwrap(), saved);
        assert_eq!(
            std::fs::read(h.path("state/shrinkgate/usage.jsonl")).unwrap(),
            b"legacy journal\n"
        );
    }
}

#[test]
fn claude_keeps_duplicate_changed_or_unproven_hooks_and_unknown_keys() {
    let h = Harness::new();
    let managed = json!({"hooks":[{"type":"command","command":"'/home/fixture/.local/bin/shrinkgate' serve --ensure"}]});
    let changed = json!({"matcher":"new","hooks":[{"type":"command","command":"'/home/fixture/.local/bin/shrinkgate' serve --ensure"}]});
    let lost_ensure = json!({"hooks":[{"type":"command","command":"'/home/fixture/.local/bin/shrinkgate' serve"}]});
    let settings = "claude/settings.json";
    let snapshot = "state/shrinkgate/wire-claude.json";
    for (entries, hook) in [
        (
            json!([managed, managed]),
            json!({"added":true,"entry":managed}),
        ),
        (json!([changed]), json!({"added":true,"entry":managed})),
        (json!([lost_ensure]), json!({"added":true,"entry":managed})),
        (
            json!([managed]),
            json!({"existed":true,"session_start_existed":true,"entry":managed}),
        ),
    ] {
        let live = json!({"hooks":{"SessionStart":entries},"unrelated":"keep"}).to_string();
        h.write(settings, &live);
        h.write(snapshot, json!({"version":1,"written":{"unrelated":"keep"},"previous":{"unrelated":"replacement"},"hook":hook}).to_string());
        let output = h.run(&["uninstall", "claude"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("hooks.SessionStart"));
        assert_eq!(std::fs::read_to_string(h.path(settings)).unwrap(), live);
    }

    // An unrelated command that merely mentions shrinkgate, serve, and --ensure must not block
    // removal of the exact owned entry.
    let unrelated_mention =
        json!({"hooks":[{"type":"command","command":"echo shrinkgate serve --ensure"}]});
    h.write(
        settings,
        json!({"hooks":{"SessionStart":[managed, unrelated_mention]}}).to_string(),
    );
    h.write(
        snapshot,
        json!({"version":1,"written":{},"previous":{},"hook":{"added":true,"entry":managed}})
            .to_string(),
    );
    h.ok(&["uninstall", "claude"]);
    let now: Value =
        serde_json::from_str(&std::fs::read_to_string(h.path(settings)).unwrap()).unwrap();
    assert_eq!(now, json!({"hooks":{"SessionStart":[unrelated_mention]}}));
}

#[test]
fn claude_rejects_duplicate_json_keys_non_shrinkgate_statusline_and_stale_status_flags() {
    let h = Harness::new();
    let settings = "claude/settings.json";
    let snapshot = "state/shrinkgate/wire-claude.json";

    // Duplicate keys in settings.json must be rejected without rewriting unrelated members.
    let dup_settings =
        r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000"},"custom":"one","custom":"two"}"#;
    h.write(settings, dup_settings);
    h.write(
        snapshot,
        json!({"version":1,"written":{"env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000"},"previous":{"env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"150000"}})
            .to_string(),
    );
    let out = h.run(&["lean", "off"]);
    assert!(!out.status.success());
    assert_eq!(
        std::fs::read_to_string(h.path(settings)).unwrap(),
        dup_settings
    );

    // Duplicate keys in snapshot must also be rejected.
    h.write(
        settings,
        r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000"}}"#,
    );
    let dup_snap = r#"{"version":1,"version":1,"written":{"env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000"},"previous":{"env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"150000"}}"#;
    h.write(snapshot, dup_snap);
    assert!(!h.run(&["lean", "off"]).status.success());

    // Non-ShrinkGate statusLine command in `written` must not be restored.
    h.write(
        settings,
        json!({"statusLine":{"type":"command","command":"other-tool statusline"}}).to_string(),
    );
    h.write(
        snapshot,
        json!({"version":1,"written":{"statusLine":{"type":"command","command":"other-tool statusline"}},"previous":{"statusLine":{"type":"command","command":"prev"}}})
            .to_string(),
    );
    assert!(!h.run(&["uninstall", "claude"]).status.success());

    // After lean off, status must not claim lean or statusline are still active.
    h.write(
        settings,
        json!({"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000"}}).to_string(),
    );
    h.write(
        snapshot,
        json!({
            "version": 1,
            "lean": true,
            "statusline": true,
            "written": {"env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000"},
            "previous": {"env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"150000"}
        })
        .to_string(),
    );
    h.ok(&["lean", "off"]);
    let status = String::from_utf8(h.ok(&["status"]).stdout).unwrap();
    assert!(!status.contains("keep sessions lean on"));
    assert!(!status.contains("statusline wired"));
}

#[test]
fn original_legacy_hook_can_be_recovered_and_retried_when_proven_new() {
    let h = Harness::new();
    let hook = json!({"hooks":[{"type":"command","command":"'/home/fixture/.local/bin/shrinkgate' serve --ensure"}]});
    let path = "claude/settings.json";
    h.write(
        path,
        json!({"hooks":{"SessionStart":[hook]},"other":true}).to_string(),
    );
    h.write(
        "state/shrinkgate/wire-claude.json",
        json!({
            "version": 1, "written": {}, "previous": {},
            "hook": {"session_start_existed":false,"existed":false,"entry":hook}
        })
        .to_string(),
    );
    for _ in 0..2 {
        h.ok(&["uninstall", "claude"]);
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(h.path(path)).unwrap()).unwrap();
        assert_eq!(settings, json!({"hooks":{"SessionStart":[]},"other":true}));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn foreground_preview_can_exit_on_its_own_session_signal_and_close_listener() {
    let mut h = Harness::new();
    h.start();
    h.ok(&["doctor", "--profile", "work"]);
    h.terminate_foreground();
    assert!(std::net::TcpStream::connect(("127.0.0.1", h.port)).is_err());
}
