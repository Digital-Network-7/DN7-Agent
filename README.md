<p align="center">
  <a href="https://github.com/Digital-Network-7"><img src="https://raw.githubusercontent.com/Digital-Network-7/.github/main/profile/assets/DN7.svg" alt="DN7" width="72" height="72"></a>
</p>
<h1 align="center">DN7 Agent</h1>
<p align="center">
  <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a>
</p>

DN7 Agent is an optional Rust program for Linux devices on private networks. Once the network integration is ready, a paired device will be able to join a DN7 Relay without opening an inbound SSH port on the router.

## Current scope

The [coordinator](src/coordinator.rs) handles device enrollment and routing decisions in memory. It has no network adapter, credential store or forwarding service. Pairing, authenticated Server and Relay transports, session authorization and SSH access still require integration.

## Local host check

On Linux, run the inspection command after [preparing the dependencies](#build-and-test).

```sh
cargo run --frozen --release -- inspect
```

It reads two snapshots about one second apart and writes a single JSON object to standard output. It requires read access to procfs and the root filesystem. No account, root privilege, daemon or network connection is required. Other operating systems return an unsupported-host error.

| Field | Measurement |
| --- | --- |
| `elapsed_ms` | Actual elapsed whole milliseconds from the monotonic clock |
| `cpu_busy_bp` | Aggregate CPU use in basis points. 10,000 means 100%. Idle and I/O wait count as non-busy. Guest ticks are counted once |
| `memory` | Total and available RAM from `MemTotal` and `MemAvailable` |
| `root_filesystem` | Total, used and unprivileged available bytes on `/`. Reserved free blocks explain any difference |
| `network` | Cumulative bytes and observed bits per second across interfaces other than `lo`. Virtual interfaces can count the same traffic more than once |

Byte totals and bit rates are decimal strings. Changes in interface membership or decreases in counters omit the affected rates. Missing CPU ticks omit CPU use. An unreadable or malformed source fails the sample without printing raw input. This diagnostic output excludes interface names, carries no credentials and is unsuitable for account billing.

The [fixture suite](tests/metrics.rs) covers resets, clock boundaries, input size limits and overflow. The [Linux CLI test](tests/cli.rs) separately exercises the host's actual procfs and root filesystem.

## Build and test

Use Git with SHA-256 repository support and [rustup](https://rustup.rs/). The development toolchain is pinned in [rust-toolchain.toml](rust-toolchain.toml). Rust 1.96.0 is the minimum supported version.

Run these commands once from the repository root with network access. The [Core lock](core.lock) pins DN7 Core by its annotated tag and full commit identifier. The [build script](build.rs) verifies this checkout locally on subsequent changes.

```sh
sh scripts/core.sh prepare
cargo fetch --locked
```

Use the local cache for repeatable checks.

```sh
sh scripts/core.sh check
cargo check --all-targets --frozen
cargo test --frozen
cargo clippy --all-targets --frozen -- -D warnings
```

## Connection lifecycle

1. A new installation needs explicit account confirmation. Revoke the old installation when replacing it. Only a confirmed binding can request Server registration.
2. Each start creates a fresh boot ID. Authenticate to Server before any Relay connection. If Server is unreachable, back off and retry Server. Discard all prior standby grants.
3. Use the assignment for this installation, boot, control connection and route generation. A standby permit can start one connection. Both Relay and Server must confirm it before the route is ready.
4. An authenticated heartbeat keeps Server presence alive. Renew the assignment separately before expiry. Drain, loss of either link and revocation stop new work. Each session still needs its own authorization and SSH authentication.

[Lifecycle tests](tests/coordinator.rs) exercise reordered callbacks, renewal deadlines, restart, failover and revocation on a deterministic clock. Network adapters must enforce peer identity and credential expiry before delivering events. They must close invalidated sockets, wake by the next deadline and recheck eligibility before I/O. The current policy uses a 10 second response window, 90 seconds of control inactivity and a refresh request halfway through the route lifetime.

## Related projects

[DN7 Server](https://github.com/Digital-Network-7/DN7-Server) · [DN7 Relay](https://github.com/Digital-Network-7/DN7-Relay) · [DN7 Core](https://github.com/Digital-Network-7/DN7-Core) · [DN7 Web App](https://github.com/Digital-Network-7/DN7-WebApp)

[All DN7 projects](https://github.com/Digital-Network-7) · [Questions and suggestions](https://github.com/Digital-Network-7/DN7-Agent/issues)
