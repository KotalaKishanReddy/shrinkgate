# Configuration and operations

## Configuration

For a preview trial, use a separate config directory, state directory and unused loopback port. Set `XDG_CONFIG_HOME` and `XDG_STATE_HOME` for the preview gateway commands only. Put this example in `$XDG_CONFIG_HOME/shrinkgate/config.toml`:

```toml
port = 18794

[profiles.work]
api = "responses"
origin = "https://api.example.test"
upstream_prefix = "/gateway"
shrink = false
```

Use `messages`, `chat` or `responses` for `api` and the intended provider's HTTPS DNS origin. The prefix is optional. The preview preserves request bodies regardless of the stored `shrink` value. Legacy routing keys are refused; keep the old configuration intact.

Run `shrinkgate serve` in the foreground. From a second shell with the same preview directories, run `shrinkgate env --profile work` and `shrinkgate doctor --profile work` using the same executable. Doctor sends a credential-free probe and verifies the exact executable digest, binding and bypass mode. Restart and repeat preflight after changes. If preflight fails, or the disposable client removes the binding path, stay direct.

If you override the configured port with `--port` or `SHRINKGATE_PORT`, use the same override for all three commands.

## Limits and shutdown

| Control | Compiled default |
| --- | --- |
| Concurrent HTTP connections | 16 |
| Request body | 16 MiB, enforced while reading |
| Buffered non-streaming response | 64 MiB, enforced while reading |
| Upstream connection timeout | 10 seconds |
| Incoming request headers | 15 seconds |
| Request body, upstream response headers, non-streaming response body | 120 seconds each |
| Graceful shutdown drain | Up to 10 seconds |
| Usage journals | Approximately 8 MiB each, one previous file retained |

SSE responses stream incrementally with no fixed lifetime limit. Accounting requires a protocol completion marker (`message_stop`, `response.completed` or `[DONE]`). API error events, incomplete streams and transport failures do not earn estimated reduction credit; response bytes and HTTP status are forwarded unchanged. A stalled stream can occupy a connection slot. Serve runs in the foreground; Ctrl+C or SIGTERM drains connections.

## Safe connection and recovery

Managed `connect`, `serve --ensure`, `lean on` and `uninstall --purge` refuse before making any changes. To roll back a manual trial, restore and verify direct operation in the disposable client. Stop the candidate from its launching session and confirm both process exit and listener closure before considering that address free. Never reuse it for an older catch-all version.

`uninstall <agent>` and `lean off` recover only settings verified against a legacy snapshot. They can be retried after a successful restore, and work even if the gateway TOML is invalid. Snapshots, journals, binaries, services and running engines stay in place. If a setting is unresolved, switch the client back to its direct endpoint manually. A Claude snapshot that records a missing or `null` prior value cannot prove which it was; recovery leaves that setting untouched. To use Muse directly, start a new session without sourcing the old helper or passing its base-URL override.

## Statistics

`stats --json` separates estimated candidate-byte reductions from provider-reported usage. It does not calculate billed savings. Failed/cancelled forwarded requests do not earn reduction credit. Their observed provider usage is included in `provider_usage` totals and separately in its `failed_or_cancelled` group; cancellation does not imply zero billed usage. Historical stream records cannot be reclassified retroactively without their original events. Retained journals do not include every rejected HTTP request or upstream connection failure.

One disk worker consumes a bounded queue of 256 metadata records. When the queue is full or closed, new records are dropped while API traffic continues; power-of-two warnings go to stderr and `/healthz` reports `journal_dropped_records`. The counter resets on daemon restart; summaries can be incomplete after overflow. Shutdown allows up to five additional seconds to flush the journal after the connection drain.

Journals contain metadata, never prompt bodies or auth headers: timestamps, route, a derived session fingerprint, status, latency, estimates and provider usage. The fingerprint is pseudonymous, not guaranteed anonymous. Totals cover retained history, not lifetime usage. Day boundaries are UTC.

## Docker

```sh
docker run --rm --network host \
  -v shrinkgate-state:/data \
  ghcr.io/kotalakishanreddy/shrinkgate:latest
```

Published images track tagged releases, not `main`. The hardened Dockerfile on `main` runs as an unprivileged user; this must not be assumed for older published tags. Use a dedicated volume. Docker Desktop needs supported/enabled host networking; native binaries are preferable otherwise. Never expose the loopback gateway publicly.

See [SECURITY.md](../SECURITY.md) for the threat model, TLS roots and credential handling. See [COMPATIBILITY.md](COMPATIBILITY.md) for an optional corporate build-CA secret; runtime proxy/private-CA settings are not automatically configured.
