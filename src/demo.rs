//! Local demonstration of the transform, independent of foreground bypass.

use crate::{benchmark::fixture, config::Config, shrink::anthropic, store::est_tokens};

pub fn run() -> anyhow::Result<()> {
    let text = "validation-payload: compiler diagnostic at src/example.rs:42\n".repeat(64);
    let changed = text.replace(":42", ":43");
    let cfg = Config {
        shrink: true,
        ..Config::default()
    };
    let mut total_saved = 0;
    println!("ShrinkGate offline transform demo (no gateway or provider calls)");
    for (outputs, expected) in [
        (vec![text.clone()], 0),
        (vec![text.clone(), text.clone()], 1),
        (vec![text.clone(), text, changed], 1),
    ] {
        let mut request = fixture("anthropic", &outputs);
        let stat = anthropic::transform(&mut request, &cfg);
        anyhow::ensure!(
            stat.blocks_stubbed == expected,
            "unexpected duplicate count"
        );
        let saved = est_tokens(stat.saved_bytes);
        total_saved += saved;
        println!(
            "turn {}: {} blocks stubbed, {saved} estimated tokens saved",
            outputs.len(),
            stat.blocks_stubbed
        );
    }
    println!("Total estimated savings: {total_saved} tokens (synthetic fixture).");
    Ok(())
}
