<p align="center">
  <a href="https://github.com/Digital-Network-7"><img src="https://raw.githubusercontent.com/Digital-Network-7/.github/main/profile/assets/DN7.svg" alt="DN7" width="72" height="72"></a>
</p>
<h1 align="center">DN7 Agent</h1>
<p align="center">
  <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a>
</p>

DN7 Agent is an optional Rust program for Linux devices on private networks. The loopback client can register with DN7 Server and wait on a specifically assigned DN7 Relay. It listens on no ports.

## Current scope

The [Linux build and compatibility guide](docs/linux.md) covers static AMD64 and ARM64 builds of the `dn7-agent` diagnostics. No installer, service, update channel or signed release is available yet.

The [coordinator](src/coordinator.rs) handles enrollment and routing decisions in memory. The [Agent V1 client](src/protocol.rs) encodes enrollment, registration and heartbeat requests and validates replies from Server. The separate [loopback integration client](tools/local/README.md) pairs with a local DN7 Server, registers over mutual TLS and receives live revocations. It also supports an explicitly enabled, separately authenticated standby connection. Production credential delivery, non-loopback operation, per-session authorization, remote shells and file transfer remain outside the current scope.

## Agent V1

1. Start [enrollment](src/protocol/enrollment.rs) on one authenticated Server connection. Show the owner the full device name, pairing ID and short code. The code requests a preview. Only an explicit owner confirmation can produce the matching binding. Expiration uses both a monotonic limit and the Server timestamp.
2. Authenticate a separate installation credential before sending a [registration](src/protocol/control.rs). Keep one local handle per connection. A delayed message cannot update a later connection. A busy reply sets a minimum retry delay. Other refusals and revocation stop automatic retries.
3. Send at most one outstanding heartbeat. Omit host metrics when disabled or unavailable. Only a matching receipt extends liveness. Heartbeats provide no authority to connect to a Relay.

[Enrollment tests](tests/enrollment.rs) use the upstream [Core fixtures](https://github.com/Digital-Network-7/DN7-Core/tree/b3310a670f03ea0d3e3880190c32f097838a3177526867d751cb9a85af41bfd3/contracts/agent/v1). [Control tests](tests/control.rs) run the actual Agent and Server protocol state machines against each other in memory.

## Optional standby

With [route V1](https://github.com/Digital-Network-7/DN7-Core/tree/da2a7755dfe41e9ff8b3ecaaab4f2d6018ce80e47526023ae3501bd47d46d83e/contracts/route/v1) enabled on both sides, the [Agent route client](src/protocol/control/routes.rs) requests a new assignment on its registered Server connection. It verifies the configured Relay, instance, peer and loopback address before a single outbound dial. A device can be online without a usable route. Only Server can mark it ready after both proofs. The standby link then exchanges only WebSocket control frames.

[Deterministic tests](tests/routes.rs) cover stale generations, misbinding, expiry and simultaneous heartbeat and lease traffic. The [three-process exercise](tools/local/README.md#verify-standby) checks two real clients, independent renewals, selective revocation and loss of each service with disposable local material.

### Scheduled standby

If the standby drops or is revoked during a placement read, Agent keeps the original request ID and timeout. A usable reply updates the revision history and triggers one fresh read before the next allocation. A missing or unusable target follows the usual retry delay. The assignment backoff and Server retry minimum still apply.

A registered Agent can opt into [placement V1](https://github.com/Digital-Network-7/DN7-Core/tree/c4cedec89ec1b681db1669b82f848b64cf39d2a493cec149c220996aa72e95e7/contracts/placement/v1). It reads Server time and a device-scoped revision before allocation, at Beijing midnight and at the 48-hour handover boundary. Reconnects start with a fresh read. A missing successor raises a warning. The device refuses stale plans and cannot dial an unapproved peer. A new binding still needs both route proofs. If the offer names the expected Relay but its instance, peer or endpoint has changed, the scheduled client releases that offer without dialing and requests a fresh plan with backoff. Control heartbeats continue. The warning persists until a locally approved assignment is confirmed. Replacement credentials still require separate provisioning. See the [loopback exercise](tools/local/README.md#scheduled-placement).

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

Byte totals and bit rates are decimal strings. The Linux collector checks the interface indexes before and after reading the counters. Changed names or indexes, unavailable or ambiguous indexes, and counter resets suppress both rates while retaining the current byte totals. Names and indexes stay local. A replacement reusing both the name and index between reads may go undetected. This diagnostic output excludes interface names, carries no credentials and is unsuitable for account billing.

Live sampling reads the root filesystem before CPU counters. `elapsed_ms` measures the interval between CPU snapshots. Network rates use the time between network counter reads. Live sampling omits CPU use if either observation lacks a valid aggregate `/proc/stat` line, the counters reset or no ticks elapsed. CPU reporting resumes after two comparable observations. The fixture parser `Sample::from_proc` still validates every supplied source. Agent V1 requires memory, root filesystem and network totals. If any required source fails, `inspect` exits with code 1 without printing raw input. The loopback client sends the heartbeat without metrics, discards the baseline and resumes reporting after two valid observations.

The [fixture suite](tests/metrics.rs) covers resets, clock boundaries, input size limits and overflow. The [Linux CLI test](tests/cli.rs) separately exercises the host's actual procfs and root filesystem.

## Build and test

`dn7-agent --help` and `-h` list the diagnostic commands. `--version` keeps its original output. The version for both packages and the Agent V1 registration comes from `workspace.package.version` in [Cargo.toml](Cargo.toml). `dn7-agent version` also prints the independent build number from [BUILD](BUILD). Zero denotes development. Reserve increasing positive numbers for published builds. A number alone does not authorize distribution or installation.

Use Git with SHA-256 repository support and [rustup](https://rustup.rs/). The development toolchain is pinned in [rust-toolchain.toml](rust-toolchain.toml). Rust 1.96.0 is the minimum supported version.

Run these commands once from the repository root with network access. The [Core lock](core.lock) pins the original annotated terminal tag and the Agent, route and placement V1 revisions. A separate checkout under `.deps/DN7-Core-c4cedec89ec1` preserves earlier checkouts. The [build script](build.rs) verifies their ancestry, unchanged terminal and Agent contracts and a clean tree.

```sh
sh scripts/core.sh prepare
cargo fetch --locked
```

Use the local cache for repeatable checks.

```sh
sh scripts/core.sh check
cargo check --workspace --all-targets --frozen
cargo test --workspace --frozen
cargo clippy --workspace --all-targets --frozen -- -D warnings
```

## Connection lifecycle

1. A new installation needs explicit account confirmation. Revoke the old installation when replacing it. Only a confirmed binding can request Server registration.
2. Each start creates a fresh boot ID. Authenticate to Server before any Relay connection. If Server is unreachable, back off and retry Server. Discard all prior standby grants.
3. Use the assignment for this installation, boot, control connection and route generation. A standby permit can start one connection. Both Relay and Server must confirm it before the route is ready.
4. An authenticated heartbeat keeps Server presence alive. Renew the assignment separately before expiry. Drain, loss of either link and revocation stop new work. Each session still needs its own authorization and SSH authentication.

[Lifecycle tests](tests/coordinator.rs) exercise reordered callbacks, renewal deadlines, restart, failover and revocation on a deterministic clock. Network adapters must enforce peer identity and credential expiry before delivering events. They must close invalidated sockets, wake by the next deadline and recheck eligibility before I/O. The current policy uses a 10 second response window, three missed Server intervals (normally 90 seconds) and a refresh request halfway through the route lifetime.

## Related projects

[DN7 Server](https://github.com/Digital-Network-7/DN7-Server) · [DN7 Relay](https://github.com/Digital-Network-7/DN7-Relay) · [DN7 Core](https://github.com/Digital-Network-7/DN7-Core) · [DN7 Web App](https://github.com/Digital-Network-7/DN7-WebApp)

[All DN7 projects](https://github.com/Digital-Network-7) · [Questions and suggestions](https://github.com/Digital-Network-7/DN7-Agent/issues)
