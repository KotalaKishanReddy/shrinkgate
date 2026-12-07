<div align="center">

# ShrinkGate

**Provider-bound local gateway for coding agents — Linux x86-64 foreground preview.**

[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-ea6344?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org) [![CI](https://github.com/KotalaKishanReddy/shrinkgate/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/KotalaKishanReddy/shrinkgate/actions/workflows/ci.yml) [![Platform](https://img.shields.io/badge/platform-Linux%20x86--64%20preview-blue?style=flat-square)](docs/COMPATIBILITY.md) [![License](https://img.shields.io/badge/license-Apache--2.0-2ea44f?style=flat-square)](LICENSE)

[Quick start](#quick-start) · [How it works](#how-it-works) · [Verification](#verification) · [CLI](#cli-reference) · [Security](SECURITY.md)

<img src="docs/banner.svg" alt="Less repetition. More room to build. Earlier duplicate outputs become hash stubs; the latest identical copy stays verbatim." width="100%">

</div>

> [!IMPORTANT]
> **Linux x86-64 foreground preview (bypass-only):** This preview forwards accepted request bodies unchanged (`shrink = false`), binds each local endpoint to one explicit provider profile, and refuses managed `connect`, `lean on`, `uninstall --purge`, and `serve --ensure` before touching agent settings or services. macOS, Windows, container, crates.io, and opt-in request shrinking remain deferred.

| Explicit bindings | Bypass-first safety | Local & recoverable |
| :--- | :--- | :--- |
| One local `/p/<binding-id>` URL maps to one API family, HTTPS origin, and auth policy. | Request bytes are preserved verbatim in preview; WebPKI TLS verification is never weakened. | No telemetry or prompt logging. Legacy `v1` snapshots can be safely recovered without gateway TOML. |

## Quick start

### 1. Build or extract into a fresh directory

From source (Rust `1.85.0+`):

```sh
cargo build --locked --release
./target/release/shrinkgate --version
./target/release/shrinkgate demo
```

Or from a staged/promoted Linux archive (`shrinkgate-v<version>-x86_64-linux.tar.gz`), verify `SHA256SUMS` and extract into a **new, isolated directory** (do not overwrite an existing managed installation):

```sh
sha256sum -c SHA256SUMS
mkdir -p ~/shrinkgate-preview
tar -xzf shrinkgate-v<version>-x86_64-linux.tar.gz -C ~/shrinkgate-preview
~/shrinkgate-preview/shrinkgate --version
```

### 2. Configure an isolated preview profile

Use a separate config and state directory (`XDG_CONFIG_HOME`, `XDG_STATE_HOME`) so any existing setup stays untouched:

```toml
# $XDG_CONFIG_HOME/shrinkgate/config.toml
port = 18793

[profiles.work]
api = "responses" # "responses" | "chat" | "messages"
origin = "https://api.example.test"
upstream_prefix = ""
shrink = false
```

### 3. Start, verify, and point a disposable session

```sh
shrinkgate serve
```

In a second terminal, verify the running executable digest, binding ID, and bypass mode before sending any credential:

```sh
shrinkgate doctor --profile work
shrinkgate env --profile work
```

Point a disposable API-key client session at the printed `http://127.0.0.1:<port>/p/<binding-id>` URL. Clients that strip `/p/<binding-id>` or require account sign-in should stay direct. Stop the foreground gateway with `Ctrl+C` or `SIGTERM` when done.

## How it works

```text
Disposable client ──► 127.0.0.1:<port>/p/<binding-id>/... ──► Verified HTTPS origin
  (owns API key)        validates binding & route;             (one bound provider)
                        preserves body bytes in preview
```

- **No implicit routing:** Requests without a valid `/p/<binding-id>` prefix, or with mismatched Host/Origin headers, fail locally (`403`/`404`).
- **Offline transform fixture:** `shrinkgate demo` and `shrinkgate benchmark` run local synthetic deduplication fixtures (earlier duplicate tool outputs replaced by hash stubs while keeping the latest copy verbatim). Live preview forwarding keeps `shrink = false`.
- **Operational accounting:** Local journals (`usage.jsonl`, rotated at 8 MiB to `usage.previous.jsonl`) record status, latency, stream outcome, and observed provider usage without storing prompts or credentials. Count-only (`/v1/messages/count_tokens`) and `/v1/models` calls earn no inference credit; missing usage stays `null`, never `0`.

## Verification

| Surface | Status | Scope & boundary |
| :--- | :--- | :--- |
| Rust `1.85.0` locked suite | Passing | Unit, CLI, audit regression, capacity-limit, and untrusted-TLS rejection tests (`cargo test --locked`) |
| Loopback preview soak | Passing | Mixed-profile readiness, 16-slot capacity rejection, RSS tracking, and clean `SIGTERM` shutdown (`scripts/soak.py`) |
| Exact-byte staging & promotion | Configured | Non-publishing `stage.yml` (`workflow_dispatch`) + environment-gated `promote.yml` for `x86_64-unknown-linux-gnu` |
| Live provider / billed savings | Not claimed | Requires owner-authorized live baseline and metered trials ([compatibility gates](docs/COMPATIBILITY.md)) |

See [OPERATIONS.md](docs/OPERATIONS.md), [VALIDATION.md](docs/VALIDATION.md), and [BENCHMARKS.md](docs/BENCHMARKS.md) for route limits, recovery rules, and benchmark methodology.

## CLI reference

| Command | Purpose |
| :--- | :--- |
| `serve [--port N] [--quiet]` | Run the foreground loopback gateway (`Ctrl+C` / `SIGTERM` graceful drain) |
| `env --profile <name> [--port N]` | Print the canonical `/p/<binding-id>` base URLs for a configured profile |
| `doctor --profile <name> [--port N]` | Credential-free preflight checking executable SHA-256, binding, and bypass mode |
| `uninstall <agent>` | Settings-only recovery from verified legacy `v1` snapshots (`claude`, `codex`, `opencode`, `muse`) |
| `lean off \| status` | Recover or inspect the legacy Claude auto-compact window setting |
| `status` / `stats [--json]` | Inspect wiring state and retained journal summary |
| `config` | Print resolved preview configuration |
| `demo` / `benchmark` | Run offline synthetic deduplication demo and latency/size benchmarks |
| `connect` / `lean on` / `serve --ensure` / `--purge` | Refused before any file write, service action, or process launch in this preview |

## Local by design

ShrinkGate listens only on `127.0.0.1` for single-user workstation use, adds no telemetry, and never logs request bodies or API keys. Legacy recovery snapshots can contain pre-existing user settings; ShrinkGate keeps them private (`0600`) and redacts values from diagnostics.

<sub>Apache-2.0 · [CHANGELOG](CHANGELOG.md) · [SECURITY](SECURITY.md) · Not affiliated with Anthropic, OpenAI, Meta, or Context Shrink LLC.</sub>
