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
