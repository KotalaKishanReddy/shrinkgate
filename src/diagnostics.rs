//! Local-only diagnostics; never sends provider credentials or prompts.
use crate::{config::PreviewConfig, paths, store, wire};

pub fn stats(json: bool) {
    let summary = store::summary(&paths::state_dir());
    if json {
        println!("{}", summary);
    } else {
        println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    }
}

pub async fn doctor(cfg: &PreviewConfig, profile: &str) -> anyhow::Result<i32> {
    let binding = cfg.profile(profile)?;
    anyhow::ensure!(
        wire::preview_ready(cfg.port, binding).await,
        "preview preflight failed for {profile}; verify the foreground process, exact executable and provider binding before connecting"
    );
    println!(
        "Preview preflight OK for {profile}: {} (bypass)",
        cfg.profile_url(binding)
    );
    Ok(0)
}
