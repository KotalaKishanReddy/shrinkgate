use std::{
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Output},
    time::{Duration, Instant},
};

pub struct Harness {
    pub dir: tempfile::TempDir,
    pub port: u16,
    child: Option<Child>,
    pub socket: Option<std::net::TcpListener>,
}
impl Harness {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        std::fs::create_dir_all(dir.path().join("config/shrinkgate")).unwrap();
        std::fs::write(
            dir.path().join("config/shrinkgate/config.toml"),
            format!("port = {port}\n[profiles.work]\napi = 'responses'\norigin = 'https://api.example.test'\n"),
        )
        .unwrap();
        Self {
            dir,
            port,
            child: None,
            socket: Some(socket),
        }
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    pub fn command(&self) -> Command {
        self.command_for(Path::new(env!("CARGO_BIN_EXE_shrinkgate")))
    }
    pub fn command_for(&self, binary: &Path) -> Command {
        let mut c = Command::new(binary);
        c.env("USERPROFILE", self.dir.path())
            .env("HOME", self.dir.path())
            .env_remove("SHRINKGATE_PORT")
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("CLAUDE_CONFIG_DIR", self.path("claude"))
            .env("CODEX_HOME", self.path("codex"));
        c
    }
    pub fn write(&self, path: &str, contents: impl AsRef<[u8]>) {
        let path = self.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
    #[allow(dead_code)] // Only recovery tests use legacy snapshots.
    pub fn legacy_codex_written(&self) -> String {
        format!(
            "# --- ShrinkGate local engine ---\nmodel_provider = \"shrinkgate_local\"\n\n[model_providers.shrinkgate_local]\nname = \"ShrinkGate (local engine)\"\nbase_url = \"http://127.0.0.1:{}/v1\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n# --- end ShrinkGate local engine ---\n",
            self.port
        )
    }
    #[allow(dead_code)] // Only recovery tests use legacy snapshots.
    pub fn legacy_opencode_written(&self) -> String {
        let base = format!("http://127.0.0.1:{}/v1", self.port);
        serde_json::to_string_pretty(&serde_json::json!({
            "$schema": "https://opencode.ai/config.json",
            "provider": {
                "shrinkgate": {
                    "npm": "@ai-sdk/anthropic",
                    "name": "ShrinkGate (Anthropic)",
                    "options": { "baseURL": base, "apiKey": "{env:ANTHROPIC_API_KEY}" },
                    "models": { "claude-sonnet-4-5": { "name": "Claude Sonnet 4.5" } }
                },
                "shrinkgate-openai": {
                    "npm": "@ai-sdk/openai",
                    "name": "ShrinkGate (OpenAI Responses)",
                    "options": { "baseURL": base, "apiKey": "{env:OPENAI_API_KEY}" },
                    "models": { "gpt-5": { "name": "GPT-5" } }
                },
                "shrinkgate-meta": {
                    "npm": "@ai-sdk/openai",
                    "name": "ShrinkGate (Meta Muse)",
                    "options": { "baseURL": base, "apiKey": "{env:MODEL_API_KEY}" },
                    "models": { "muse-spark-1.3": { "name": "Muse Spark 1.3" } }
                },
                "shrinkgate-opencode": {
                    "npm": "@ai-sdk/openai",
                    "name": "ShrinkGate (OpenCode Zen)",
                    "options": { "baseURL": base, "apiKey": "{env:OPENCODE_API_KEY}" },
                    "models": { "beam-free": { "name": "Beam Free (via ShrinkGate)" } }
                }
            }
        }))
        .unwrap()
            + "\n"
    }
    #[allow(dead_code)] // Only recovery tests use legacy snapshots.
    pub fn seed_legacy_codex(&self, original: &str, written: &str) {
        self.write("codex/config.toml", written);
        self.write(
            "state/shrinkgate/wire-codex.json",
            serde_json::json!({"version": 1, "original": original, "written": written}).to_string(),
        );
    }
    pub fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }
    pub fn ok(&self, args: &[&str]) -> Output {
        let o = self.run(args);
        assert!(
            o.status.success(),
            "{:?}: {}",
            args,
            String::from_utf8_lossy(&o.stderr)
        );
        o
    }
    pub fn start(&mut self) {
        self.start_with(&[]);
    }
    pub fn start_with(&mut self, args: &[&str]) {
        drop(self.socket.take());
        self.child = Some(
            self.command()
                .args(["serve", "--quiet"])
                .args(args)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let timeout = Duration::from_millis(250);
        loop {
            if let Ok(mut socket) = TcpStream::connect_timeout(&addr, timeout) {
                socket.set_read_timeout(Some(timeout)).unwrap();
                let request =
                    format!("GET /healthz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
                let mut status = String::new();
                if socket.write_all(request.as_bytes()).is_ok()
                    && BufReader::new(socket).read_line(&mut status).is_ok()
                    && status.starts_with("HTTP/1.1 200 ")
                {
                    return;
                }
            }
            assert!(
                self.child.as_mut().unwrap().try_wait().unwrap().is_none(),
                "engine exited during startup"
            );
            assert!(Instant::now() < deadline, "engine did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)] // Used by the foreground lifecycle regression test.
    pub fn terminate_foreground(&mut self) {
        let child = self.child.as_mut().unwrap();
        assert!(Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap()
            .success());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                self.child.take();
                return;
            }
            assert!(Instant::now() < deadline, "foreground engine did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.stop();
    }
}
