//! ShrinkGate — a local context-shrinking gateway for coding agents.
//!
//! Rebuilt from scratch for Linux after studying the public (Apache-2.0)
//! connector of ContextShrink Code: a local engine on 127.0.0.1 that coding
//! agents address as their model API, trimming content they resend every turn
//! before forwarding to the real upstream with the agent's own auth.

mod benchmark;
mod config;
mod demo;
mod diagnostics;
mod paths;
mod server;
mod shrink;
mod statusline;
mod store;
mod upstream;
// Legacy writers are unreachable in the foreground preview; recovery still uses this module.
#[allow(dead_code)]
mod wire;

use clap::{Args, Parser, Subcommand};
use config::{Api, Config, PreviewConfig};

#[derive(Parser)]
#[command(
    name = "shrinkgate",
    version,
    about = "Local context-shrinking gateway for coding agents (Claude Code, Codex, OpenCode, Muse Code, ...)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args)]
struct ListenerPort {
    #[arg(long, env = "SHRINKGATE_PORT", value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the bypass-only preview gateway in the foreground.
    Serve {
        #[command(flatten)]
        listener: ListenerPort,
        /// Legacy SessionStart hook flag; managed launch is disabled in this preview.
        #[arg(long)]
        ensure: bool,
        #[arg(long)]
        quiet: bool,
        /// Compatibility flag; the foreground preview always bypasses rewriting.
        #[arg(long = "no-shrink")]
        no_shrink: bool,
    },
    /// Managed client wiring is disabled in this preview.
    Connect {
        /// claude | codex | opencode | muse
        agent: String,
        /// Legacy dry-run flag; managed wiring still refuses.
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        force: bool,
        /// Claude Code: cap the auto-compact window at 200k tokens.
        #[arg(long)]
        lean: bool,
        /// Claude Code: wire the statusline (savings per day).
        #[arg(long)]
        statusline: bool,
        #[arg(long = "no-service")]
        no_service: bool,
        /// Codex: use an env-var API key instead of the ChatGPT login.
        #[arg(long)]
        env_key: Option<String>,
    },
    /// Show connection status, engine health and savings.
    Status { agent: Option<String> },
    /// Verify the running build and a specific preview provider binding.
    Doctor {
        #[command(flatten)]
        listener: ListenerPort,
        #[arg(long)]
        profile: String,
    },
    /// Local estimated reductions and provider-reported usage (never a billing guarantee).
    Stats {
        #[arg(long)]
        json: bool,
    },
    /// Undo a connect: restore the agent's original settings.
    Uninstall {
        agent: String,
        /// Legacy flag; purge is disabled in the preview.
        #[arg(long)]
        purge: bool,
    },
    /// Claude Code auto-compact window: recover with off, or inspect status.
    Lean {
        action: String,
        #[arg(long)]
        force: bool,
    },
    /// Print both base URLs for a specific preview provider binding.
    Env {
        #[command(flatten)]
        listener: ListenerPort,
        #[arg(long)]
        profile: String,
    },
    /// Print the resolved configuration and paths.
    Config {
        #[command(flatten)]
        listener: ListenerPort,
    },
    /// One line for Claude Code's statusline: savings today.
    Statusline,
    /// Demonstrate local transforms on a synthetic fixture (no network).
    Demo,
    /// Benchmark local transformations on synthetic fixtures or one private request JSON.
    Benchmark {
        #[arg(long, requires = "api")]
        input: Option<std::path::PathBuf>,
        #[arg(long, value_enum, requires = "input")]
        api: Option<Api>,
        #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u16).range(1..=10000))]
        iterations: u16,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    match run(cli.cmd).await {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("shrinkgate: {error:#}");
            std::process::exit(1);
        }
    }
}

async fn run(cmd: Cmd) -> anyhow::Result<i32> {
    let code = match cmd {
        Cmd::Serve { ensure: true, .. } | Cmd::Connect { .. } => {
            anyhow::bail!("managed setup and launch are disabled in the Linux preview; use a disposable manual profile")
        }
        Cmd::Serve {
            listener, quiet, ..
        } => {
            server::run(PreviewConfig::load(listener.port)?, quiet).await?;
            0
        }
        Cmd::Status { agent } => {
            let cfg = Config::load_for_recovery()?;
            print_status(&cfg, agent.as_deref()).await;
            0
        }
        Cmd::Doctor { listener, profile } => {
            diagnostics::doctor(&PreviewConfig::load(listener.port)?, &profile).await?
        }
        Cmd::Stats { json } => {
            diagnostics::stats(json);
            0
        }
        Cmd::Uninstall { purge: true, .. } => {
            anyhow::bail!("purge is disabled in the Linux preview; nothing was changed")
        }
        Cmd::Uninstall { agent, .. } => {
            uninstall_agent(&agent)?;
            println!("Settings recovery finished; snapshots, journals, services, binaries and running engines were left in place.");
            0
        }
        Cmd::Lean { action, .. } => match action.as_str() {
            "on" => anyhow::bail!("lean on is disabled in the Linux preview; nothing was changed"),
            "off" => {
                let _lock = wire::config_lock()?;
                wire::claude::recover(true)?;
                0
            }
            "status" => {
                wire::claude::lean_status();
                0
            }
            _ => anyhow::bail!("unknown lean action; use off or status"),
        },
        Cmd::Env { listener, profile } => {
            let cfg = PreviewConfig::load(listener.port)?;
            let url = cfg.profile_url(cfg.profile(&profile)?);
            println!("Base URL (client expects /v1): {url}/v1");
            println!("Base URL (client appends /v1): {url}");
            0
        }
        Cmd::Config { listener } => {
            print_config(&PreviewConfig::load(listener.port)?);
            0
        }
        Cmd::Statusline => {
            println!("{}", statusline::run());
            0
        }
        Cmd::Benchmark {
            input,
            api,
            iterations,
        } => match benchmark::run(input, api, iterations as usize) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("benchmark: {e:#}");
                1
            }
        },
        Cmd::Demo => match demo::run() {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("shrinkgate demo: {e:#}");
                1
            }
        },
    };
    Ok(code)
}

fn uninstall_agent(agent: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        matches!(agent, "claude" | "codex" | "opencode" | "muse"),
        "unknown agent; use claude, codex, opencode or muse"
    );
    let _lock = wire::config_lock()?;
    match agent {
        "claude" => wire::claude::recover(false),
        "codex" => wire::codex::uninstall(),
        "opencode" => wire::opencode::uninstall(),
        "muse" => wire::muse::uninstall(),
        _ => unreachable!(),
    }
}

async fn print_status(cfg: &Config, agent: Option<&str>) {
    let info = wire::engine_info(cfg.port).await;
    let healthy = info.as_ref().is_some_and(wire::preview_build_matches);
    println!(
        "engine: {} at {}",
        if healthy {
            "running (preview build matches)"
        } else if info.is_some() {
            "running (build mismatch)"
        } else {
            "NOT running"
        },
        cfg.engine_url()
    );
    if let Some(ref active) = info {
        println!(
            "active engine: shrink={}, journal dropped metadata={}",
            active["shrink"], active["journal_dropped_records"]
        );
    }
    let (today_s, today_n, all_s, all_n) = store::totals(&paths::state_dir());
    println!("estimated reductions (UTC): −{today_s} tok today ({today_n} req) · −{all_s} est. tok retained ({all_n} req)");
    match agent {
        Some("claude") => println!("{}", wire::claude::status(cfg)),
        Some("codex") => println!("{}", wire::codex::status()),
        Some("opencode") => println!("{}", wire::opencode::status()),
        Some("muse") => println!("{}", wire::muse::status()),
        Some(other) => println!("unknown agent {other:?}"),
        None => {
            println!("{}", wire::claude::status(cfg));
            println!("{}", wire::codex::status());
            println!("{}", wire::opencode::status());
            println!("{}", wire::muse::status());
            if wire::service::installed() {
                println!(
                    "service: {} installed (starts at login)",
                    wire::service::description()
                );
            } else {
                println!("service: not installed (SessionStart hook / detached fallback)");
            }
        }
    }
}

fn print_config(cfg: &PreviewConfig) {
    println!("config file: {}", paths::config_file().display());
    println!("state dir:   {}", paths::state_dir().display());
    println!("port:                {}", cfg.port);
    for (name, binding) in &cfg.profiles {
        println!(
            "profile {name}: {} (stored shrink: {}; bypass)",
            binding.api.name(),
            binding.shrink
        );
    }
}
