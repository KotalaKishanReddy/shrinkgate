mod common;
use common::Harness;

#[test]
fn profile_env_uses_the_canonical_binding_vector() {
    let h = Harness::new();
    std::fs::write(
        h.path("config/shrinkgate/config.toml"),
        format!(
            "port = {}\n[profiles.work]\napi = 'responses'\norigin = 'https://API.EXAMPLE.TEST:443/'\nupstream_prefix = '/gateway'\nshrink = true\n",
            h.port
        ),
    )
    .unwrap();
    let output = h.ok(&["env", "--profile", "work"]);
    let base = format!(
        "http://127.0.0.1:{}/p/9a5b67643e7f2451cc557c70bdb7463d2f96dd31e156a9fc6642209b43e24eca",
        h.port
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.lines().any(|line| line.ends_with(&base)));
    assert!(text.contains(&format!("{base}/v1")));
    assert!(!h.run(&["env"]).status.success());
    assert!(!h.run(&["env", "--profile", "unknown"]).status.success());
}

#[test]
fn listener_env_and_doctor_share_the_port_override() {
    let mut h = Harness::new();
    h.write(
        "config/shrinkgate/config.toml",
        "port = 9\n[profiles.work]\napi = 'responses'\norigin = 'https://api.example.test'\n",
    );
    let port = h.port.to_string();
    h.start_with(&["--port", &port]);
    let env = h
        .command()
        .env("SHRINKGATE_PORT", &port)
        .args(["env", "--profile", "work"])
        .output()
        .unwrap();
    assert!(env.status.success());
    assert!(String::from_utf8(env.stdout)
        .unwrap()
        .contains(&format!("127.0.0.1:{port}/p/")));
    h.ok(&["doctor", "--profile", "work", "--port", &port]);
}

#[test]
fn managed_connect_and_legacy_start_hook_refuse_without_creating_state() {
    let mut h = Harness::new();
    drop(h.socket.take());
    for agent in ["claude", "codex", "opencode", "muse"] {
        for args in [
            vec!["connect", agent],
            vec!["connect", agent, "--dry-run"],
            vec!["connect", agent, "--force"],
            vec!["connect", agent, "--force", "--dry-run"],
        ] {
            assert!(!h.run(&args).status.success(), "{args:?}");
        }
    }
    assert!(!h.run(&["serve", "--ensure"]).status.success());
    assert!(!h.path("state/shrinkgate").exists());
    assert!(!h.path(".local/bin").exists());
    assert!(std::net::TcpListener::bind(("127.0.0.1", h.port)).is_ok());
}

#[test]
fn preview_refuses_unknown_paths_methods_and_credentials_locally() {
    use std::io::{Read, Write};
    let mut h = Harness::new();
    std::fs::write(
        h.path("config/shrinkgate/config.toml"),
        format!(
            "port = {}\n[profiles.work]\napi = 'responses'\norigin = 'https://api.example.test'\nupstream_prefix = '/gateway'\n",
            h.port
        ),
    )
    .unwrap();
    h.start();
    let base = "/p/9a5b67643e7f2451cc557c70bdb7463d2f96dd31e156a9fc6642209b43e24eca";
    for (method, path, headers, status) in [
        ("GET", "/__cs/health".into(), "", 404),
        ("GET", "/p/stale/_ready".into(), "", 404),
        ("POST", format!("{base}/v1/responses"), "", 401),
        ("GET", format!("{base}/v1/responses"), "", 405),
        (
            "GET",
            format!("{base}/_ready"),
            "Authorization: Bearer dummy\r\n",
            400,
        ),
        (
            "POST",
            format!("{base}/v1/responses"),
            "Authorization: Bearer dummy\r\nx-api-key: dummy\r\n",
            400,
        ),
    ] {
        let mut socket = std::net::TcpStream::connect(("127.0.0.1", h.port)).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n{headers}\r\n",
            h.port
        );
        socket.write_all(request.as_bytes()).unwrap();
        let mut reply = String::new();
        socket
            .read_to_string(&mut reply)
            .unwrap_or_else(|e| panic!("{method} {path}: {e}; partial reply: {reply:?}"));
        assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")), "{reply}");
        if status == 405 {
            assert!(reply.to_ascii_lowercase().contains("\r\nallow: post\r\n"));
        }
    }
    h.ok(&["doctor", "--profile", "work"]);
}

#[test]
fn managed_connect_leaves_existing_files_unchanged() {
    let h = Harness::new();
    h.write(".local/bin/shrinkgate", "existing binary");
    h.write("config/systemd/user/shrinkgate.service", "existing unit");
    for (agent, path, original) in [
        ("codex", "codex/config.toml", "model = \"test-model\"\n"),
        (
            "opencode",
            "config/opencode/opencode.json",
            "{\"model\":\"existing/model\"}",
        ),
        (
            "claude",
            "claude/settings.json",
            "{\"env\":{\"CUSTOM\":\"keep\"}}",
        ),
        ("muse", "config/shrinkgate/muse.env", "existing helper"),
    ] {
        h.write(path, original);
        assert!(!h.run(&["connect", agent]).status.success());
        assert_eq!(std::fs::read_to_string(h.path(path)).unwrap(), original);
    }
    assert!(!h.path("state/shrinkgate").exists());
    assert_eq!(
        std::fs::read(h.path(".local/bin/shrinkgate")).unwrap(),
        b"existing binary"
    );
    assert_eq!(
        std::fs::read(h.path("config/systemd/user/shrinkgate.service")).unwrap(),
        b"existing unit"
    );
}

#[test]
fn lean_off_does_not_disconnect_claude_and_refuses_invalid_json() {
    let h = Harness::new();
    h.write(
        "claude/settings.json",
        format!(
            r#"{{"env":{{"ANTHROPIC_BASE_URL":"http://127.0.0.1:{}","CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000"}}}}"#,
            h.port
        ),
    );
    h.write("state/shrinkgate/wire-claude.json", r#"{"version":1,"written":{"env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"200000"},"previous":{"env.CLAUDE_CODE_AUTO_COMPACT_WINDOW":"123456"}}"#);
    h.ok(&["lean", "off"]);
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(h.path("claude/settings.json")).unwrap()).unwrap();
    assert_eq!(
        v["env"]["ANTHROPIC_BASE_URL"],
        format!("http://127.0.0.1:{}", h.port)
    );
    assert_eq!(v["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "123456");
    std::fs::write(h.path("claude/settings.json"), "{invalid").unwrap();
    assert!(!h.run(&["lean", "off"]).status.success());
    assert_eq!(
        std::fs::read_to_string(h.path("claude/settings.json")).unwrap(),
        "{invalid"
    );
}

#[test]
fn malformed_configuration_and_provider_shapes_fail_safely() {
    let h = Harness::new();
    std::fs::create_dir_all(h.path("config/opencode")).unwrap();
    std::fs::write(h.path("config/opencode/opencode.json"), "{\"provider\":[]}").unwrap();
    assert!(!h
        .run(&["connect", "opencode", "--dry-run"])
        .status
        .success());
    for text in [
        "port = 0",
        "shrink = 42",
        "port =",
        "upstream_openai = 'http://example.com'",
        "typo = 1",
    ] {
        std::fs::write(h.path("config/shrinkgate/config.toml"), text).unwrap();
        assert!(!h.run(&["config"]).status.success(), "accepted {text}");
    }
}

#[test]
fn doctor_rejects_a_random_http_service_and_stats_are_json() {
    let mut h = Harness::new();
    h.write(
        "config/shrinkgate/config.toml",
        format!(
            "port = {}\n[profiles.work]\napi = 'responses'\norigin = 'https://api.example.test'",
            h.port
        ),
    );
    let listener = h.socket.take().unwrap();
    let worker = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut socket, _) = listener.accept().unwrap();
        let mut b = [0; 4096];
        let _ = socket.read(&mut b);
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
    });
    assert!(!h.run(&["doctor", "--profile", "work"]).status.success());
    worker.join().unwrap();
    let stats: serde_json::Value =
        serde_json::from_slice(&h.ok(&["stats", "--json"]).stdout).unwrap();
    assert_eq!(stats["requests"], 0);
}

#[test]
fn changed_settings_and_corrupt_recovery_are_preserved() {
    let h = Harness::new();
    h.seed_legacy_codex(
        "model = 'original'\n",
        "model_provider = 'shrinkgate_local'\n",
    );
    let state = h.path("state/shrinkgate/wire-codex.json");
    let backup = std::fs::read(&state).unwrap();
    std::fs::write(h.path("codex/config.toml"), "model = 'edited'\n").unwrap();
    assert!(!h
        .run(&["connect", "codex", "--no-service"])
        .status
        .success());
    assert!(!h.run(&["uninstall", "codex"]).status.success());
    assert_eq!(std::fs::read(&state).unwrap(), backup);
    std::fs::write(&state, "[]").unwrap();
    assert!(!h.run(&["uninstall", "codex"]).status.success());
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "[]");
}

#[cfg(unix)]
#[test]
fn symlinked_agent_config_is_not_replaced_and_recovery_rolls_back() {
    let h = Harness::new();
    let written = h.legacy_codex_written();
    h.seed_legacy_codex("model = 'original'\n", &written);
    std::fs::rename(h.path("codex/config.toml"), h.path("real.toml")).unwrap();
    std::os::unix::fs::symlink(h.path("real.toml"), h.path("codex/config.toml")).unwrap();
    assert!(!h.run(&["uninstall", "codex"]).status.success());
    assert!(std::fs::symlink_metadata(h.path("codex/config.toml"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(h.path("state/shrinkgate/wire-codex.json").exists());
    assert_eq!(
        std::fs::read_to_string(h.path("real.toml")).unwrap(),
        written
    );

    // Symlinked target-parent directory must also be refused without touching the target.
    let h_parent = Harness::new();
    let written_parent = h_parent.legacy_codex_written();
    h_parent.write("real-codex/config.toml", &written_parent);
    h_parent.write(
        "state/shrinkgate/wire-codex.json",
        serde_json::json!({"version": 1, "original": "model = 'original'\n", "written": written_parent})
            .to_string(),
    );
    std::os::unix::fs::symlink(h_parent.path("real-codex"), h_parent.path("codex")).unwrap();
    assert!(!h_parent.run(&["uninstall", "codex"]).status.success());
    assert_eq!(
        std::fs::read_to_string(h_parent.path("real-codex/config.toml")).unwrap(),
        written_parent
    );

    // Symlinked snapshot file must also be refused without touching the target.
    let h_snap = Harness::new();
    let written_snap = h_snap.legacy_codex_written();
    h_snap.write("codex/config.toml", &written_snap);
    h_snap.write(
        "real-snapshot.json",
        serde_json::json!({"version": 1, "original": "model = 'original'\n", "written": written_snap})
            .to_string(),
    );
    std::fs::create_dir_all(h_snap.path("state/shrinkgate")).unwrap();
    std::os::unix::fs::symlink(
        h_snap.path("real-snapshot.json"),
        h_snap.path("state/shrinkgate/wire-codex.json"),
    )
    .unwrap();
    assert!(!h_snap.run(&["uninstall", "codex"]).status.success());
    assert_eq!(
        std::fs::read_to_string(h_snap.path("codex/config.toml")).unwrap(),
        written_snap
    );
}

#[test]
fn purge_refuses_before_touching_settings_or_state() {
    let h = Harness::new();
    h.seed_legacy_codex(
        "model = 'original'\n",
        "model_provider = 'shrinkgate_local'\n",
    );
    h.write(".local/bin/shrinkgate", "simulated prior binary");
    assert!(!h.run(&["uninstall", "claude", "--purge"]).status.success());
    assert!(h.path("state/shrinkgate/wire-codex.json").exists());
    assert!(!h.run(&["uninstall", "codex", "--purge"]).status.success());
    assert_eq!(
        std::fs::read(h.path("codex/config.toml")).unwrap(),
        b"model_provider = 'shrinkgate_local'\n"
    );
    assert!(h.path("state/shrinkgate/wire-codex.json").exists());
    assert!(!h.path("state/shrinkgate/config.lock").exists());
    assert!(
        h.path(".local/bin/shrinkgate").exists() || h.path(".local/bin/shrinkgate.exe").exists()
    );
}

#[test]
fn whole_file_recovery_retries_and_keeps_snapshot_and_journal_without_gateway_config() {
    let h = Harness::new();
    h.write("config/shrinkgate/config.toml", "invalid = [");
    h.write("state/shrinkgate/usage.jsonl", "legacy journal\n");
    let written = h.legacy_codex_written();
    h.seed_legacy_codex("model = 'dummy-original'\n", &written);
    let snapshot = "state/shrinkgate/wire-codex.json";
    let before = std::fs::read(h.path(snapshot)).unwrap();
    for _ in 0..2 {
        let output = h.ok(&["uninstall", "codex"]);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("dummy-original"));
        assert_eq!(std::fs::read(h.path(snapshot)).unwrap(), before);
        assert_eq!(
            std::fs::read(h.path("state/shrinkgate/usage.jsonl")).unwrap(),
            b"legacy journal\n"
        );
        assert_eq!(
            std::fs::read(h.path("codex/config.toml")).unwrap(),
            b"model = 'dummy-original'\n"
        );
    }

    // Ordinary TOML without ShrinkGate writer markers/provider must not be accepted as `written`.
    let bogus = Harness::new();
    bogus.seed_legacy_codex("model = 'dummy-original'\n", "model = 'ordinary'\n");
    assert!(!bogus.run(&["uninstall", "codex"]).status.success());
    assert_eq!(
        std::fs::read_to_string(bogus.path("codex/config.toml")).unwrap(),
        "model = 'ordinary'\n"
    );
}

#[test]
fn opencode_requires_an_explicit_legacy_original() {
    let h = Harness::new();
    let cfg = "config/opencode/opencode.json";
    let snapshot = "state/shrinkgate/wire-opencode.json";
    let written = h.legacy_opencode_written();
    h.write(cfg, &written);
    for state in [
        serde_json::json!({"version": 1, "written": written}),
        serde_json::json!({"version": 2, "written": written, "original": null}),
        serde_json::json!({"version": 1, "written": r#"{"model":"ordinary"}"#, "original": null}),
    ] {
        h.write(snapshot, state.to_string());
        assert!(!h.run(&["uninstall", "opencode"]).status.success());
        if state["written"] == written {
            assert_eq!(std::fs::read_to_string(h.path(cfg)).unwrap(), written);
        }
        assert_eq!(
            std::fs::read_to_string(h.path(snapshot)).unwrap(),
            state.to_string()
        );
    }
    let state = serde_json::json!({"version": 1, "written": written, "original": null}).to_string();
    h.write(snapshot, &state);
    for _ in 0..2 {
        h.ok(&["uninstall", "opencode"]);
        assert!(!h.path(cfg).exists());
        assert_eq!(std::fs::read_to_string(h.path(snapshot)).unwrap(), state);
    }
}

#[test]
fn unrecorded_muse_helper_survives_matching_marker() {
    let h = Harness::new();
    let path = "config/shrinkgate/muse.env";
    let helper = "# ShrinkGate helper for Muse Code (best-effort).\nexport SHRINKGATE_ENGINE=http://127.0.0.1:18793\n";
    h.write(path, helper);
    let output = h.run(&["uninstall", "muse"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("without sourcing"));
    assert_eq!(std::fs::read_to_string(h.path(path)).unwrap(), helper);
}

#[test]
fn recovery_keeps_unreadable_target_and_redacts_malformed_record_values() {
    let h = Harness::new();
    let snapshot = "state/shrinkgate/wire-codex.json";
    h.seed_legacy_codex("model = 'before'\n", "model = 'after'\n");
    h.write("codex/config.toml", [0xff, 0xfe]);
    assert!(!h.run(&["uninstall", "codex"]).status.success());
    assert_eq!(
        std::fs::read(h.path("codex/config.toml")).unwrap(),
        [0xff, 0xfe]
    );
    let corrupt = r#"{"version":1,"written":"dummy-secret-in-broken-toml = [","original":null}"#;
    h.write(snapshot, corrupt);
    let output = h.run(&["uninstall", "codex"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("wire-codex.json"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("dummy-secret"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("dummy-secret"));
    assert_eq!(std::fs::read_to_string(h.path(snapshot)).unwrap(), corrupt);
}
