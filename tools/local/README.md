# Agent, Server and Relay loopback integration

**English** · [简体中文](README.zh-CN.md) · [Agent](../../README.md)

This separate Unix test client uses two outbound TLS 1.3 WebSocket paths to `127.0.0.1:18444` for enrollment and registration. It runs in the foreground and listens on no ports. It supports owner-confirmed enrollment, device registration, optional Linux measurements and live revocation. An optional local standby uses its own trust root, client identity and signed-in device generation. Remote shells, file transfer and production credentials remain outside this tool.

## Verify both processes

Use a local build of DN7 Server that supports `--agent-dir` and the [Agent V1 contract](https://github.com/Digital-Network-7/DN7-Core/tree/b3310a670f03ea0d3e3880190c32f097838a3177526867d751cb9a85af41bfd3/contracts/agent/v1). Prepare the [Agent dependencies](../../README.md#build-and-test) first. Run from the Agent repository root.

```sh
cargo build --frozen -p dn7-agent-local --bins --examples
cargo test --workspace --frozen
python3 -B tools/local/lab/e2e.py --server ../DN7-Server/target/debug/dn7-server
```

The [Python 3.9+ test](lab/e2e.py) needs an unused port 18444 and an ephemeral local HTTP port. It starts a separate Server with a temporary database, creates two disposable accounts and sends the operator comparison through a private pipe. It checks the full pairing ID and name before approval, denies confirmation by a different account, rejects replay, registers with a separate device certificate and waits one real 30-second heartbeat. It verifies the other account cannot revoke the installation, then tests owner revocation and a blocked device restart. It stops its own processes and removes only its temporary directory. On Linux it also expects the reported metrics to appear in the authenticated inventory.

The [Rust transport tests](src/tests.rs) use ephemeral loopback ports and independently generated credentials. They exercise Server approval and presence state machines, connection loss policy, certificate separation, malformed frames and local file protection. The ordinary workspace CI runs these tests without requiring DN7 Server.

## Verify standby

Use the verified [Server revision](https://github.com/Digital-Network-7/DN7-Server/commit/5d2a35e6ce976b32fa82821b19a2754705fc384e25dcd38a8d30a17c83d21f5f) and [Relay revision](https://github.com/Digital-Network-7/DN7-Relay/commit/2ea70fdd54b00f40d682f13bdd3b3af89bc49aa05870dfbc203952663d49d706) in local sibling repositories. Prepare the Agent Core checkout and cache each project's locked dependencies first. Use a regular user and keep loopback ports 18444, 18446, 17446, 19092 and one temporary HTTP port available.

```sh
sh tools/local/lab/verify-routes.sh
```

The [offline runner](lab/verify-routes.sh) extracts both exact commits into a private temporary directory, verifies the prepared Core revision against all three projects, builds with frozen lockfiles and starts the exercise below. It does not depend on the current branch or modify another checkout. Pass the two local source directories as positional arguments when they are outside the standard sibling layout. Set `DN7_ROUTE_TARGET_DIR` to an absolute private cache path for read-only source trees.

To test another combination of already-built binaries without the revision check, run the Python harness directly.

```sh
python3 -B tools/local/lab/routes.py \
  --server ../DN7-Server/target/debug/dn7-server \
  --relay ../DN7-Relay/target/debug/dn7-relay
```

The [standby exercise](lab/routes.py) creates two distinct installations and three disposable accounts. It checks presence while Relay is absent, admission when Relay appears, the two owner-only readiness records and aggregate slot count, heartbeat and lease acknowledgements, cross-account rejection and selective revocation. The remaining device must stay ready beyond the initial 60-second lease. Stopping Relay ends standby while preserving device registration. Restarting the remaining Agent without Server must yield zero TCP connections to a local standby sentinel. The test removes its private directory and stops its own processes.

To exercise this flow manually, add `--second --routes` to the provisioning command in the next section, `--routes-dir "$LAB/fixture/server-routes"` to Server and `--routes` to the Agent run command. Start Relay in another terminal with `../DN7-Relay/target/debug/dn7-relay --local-routes "$LAB/fixture/relay-routes"`. Relay claims the instance once. Provision new material for another run. Without the Agent flag, existing device control operates independently of standby, even if files are present.

The [route protocol](https://github.com/Digital-Network-7/DN7-Core/tree/da2a7755dfe41e9ff8b3ecaaab4f2d6018ce80e47526023ae3501bd47d46d83e/contracts/route/v1) binds each grant to the live installation, boot, control identities and Relay generation. The client rejects other endpoints, expired permits, stale replies and mismatched certificates. It checks each role's public key, label and credential period, enforces both monotonic and UTC deadlines and drops pending dials with the Server connection. A route failure requires a new allocation from Server. The standby socket cannot carry terminal traffic or choose an SSH target.

## Scheduled placement

With scheduled placement, each provisioned standby uses its own certificate window. At registration the client excludes any profile with an inactive CA, peer or pinned leaf and reports a generic certificate warning. If none qualify it still registers, sends heartbeats, samples when enabled and honors revocation. No excluded endpoint can receive a ticket or start a dial. After replacing local trust files, restart the lab client to load them.

Malformed configuration, reused keys, wrong roles, mismatched private keys and non-loopback destinations still fail closed. Legacy explicit single-endpoint operation keeps its original credential lifetime bound. This check does not add dynamic trust distribution or grant forwarding.

Upgrade Server to [placement support](https://github.com/Digital-Network-7/DN7-Server/commit/13e9f55e4179590da8329356c87307b49198895c591edf3b9646c311b374266f) or later first. The historical lab above remains compatible. Use the current local binaries to exercise one scheduled device alongside a legacy one.

```sh
python3 -B tools/local/lab/routes.py --placement \
  --server ../DN7-Server/target/debug/dn7-server \
  --relay ../DN7-Relay/target/debug/dn7-relay
```

Set `"placement": true` in the Agent's private `routes.json` and retain `--routes`. Omit this field only for a legacy control authority. The Agent queries Server before dialing. A null plan keeps registration alive and retries with jitter. Unknown node IDs cannot supply endpoints. Replies must match the exact request, device and control generation within ten seconds. The process retains its highest accepted binding revision through reconnects. After a restart it obtains a new authenticated observation from Server's durable record.

The optional `alternates` array lists other approved Relay UUIDs. Each maps to a private child directory named exactly after the UUID, containing its own `routes.json`, `standby-ca.der`, `standby.der`, `peer.der` and `peer.key`. Child profiles cannot nest more profiles. Use distinct keys, identities and loopback endpoints across profiles. The limit of 99 applies to provisioned Relay profiles, independently of device or network counts. Preprovisioning never selects a node or authorizes a session. The current test client handles standby proofs only.

### Two-Relay handover

Use [Server with multiple standby listeners](https://github.com/Digital-Network-7/DN7-Server/commit/7a512bcddcf07c3b55a16dac2f98df97327f4188439c38fc6e139dd01f99311d) and two instances of the local Relay binary. The [handover exercise](lab/handover.py) creates disposable credentials and starts four real processes. It sets the first node's expiry to 48 hours plus approximately 20 seconds from startup. Checkpoints cover the old slot, scheduled switch, two-sided proof, former node shutdown and fresh device registration. The test needs unused loopback ports 18444, 18446–18447, 17446–17447 and 19092–19093. Run it separately from other local labs.

```sh
python3 -B tools/local/lab/handover.py \
  --server ../DN7-Server/target/debug/dn7-server \
  --relay ../DN7-Relay/target/debug/dn7-relay
```

Run the same command with `--offline-retirement` to stop the device before the warning window, retire its old node while disconnected and bring the registered device back without a replacement. Its warning must survive an unavailable observation. The next approved node clears the placement warning, and readiness requires separate route proofs. No host clock is modified.

## Private network notices

Run [network.py](lab/network.py) with current local builds of all three programs. It uses only generated accounts, certificates and a disposable database. Reserve loopback ports 18444, 18446, 18448, 17446 and 19092. The fixture issues an independent identity with `--routes --networks` and verifies initial receipts, a downgrade while the receiver is offline, reconnect, renewal and selective revocation. The separate standby remains active until the installation is revoked. No encrypted data tunnel is established.

```sh
python3 -B tools/local/lab/network.py \
  --server ../DN7-Server/target/debug/dn7-server \
  --relay ../DN7-Relay/target/debug/dn7-relay
```

## Manual integration

Use a new path in a private temporary directory. The example below assumes the two repositories are siblings and the owner interface is served from `http://localhost:5173`. Run the Server and Agent commands in separate terminals with the same value of `LAB`.

```sh
LAB="$(mktemp -d)"
target/debug/examples/provision "$LAB/fixture"
mkdir -m 700 "$LAB/data"
../DN7-Server/target/debug/dn7-server --data-dir "$LAB/data" \
  --origin http://localhost:5173 --listen 127.0.0.1:18700 \
  --agent-dir "$LAB/fixture/server"
```

```sh
target/debug/dn7-agent-local pair "$LAB/fixture/agent" "Test Linux host"
target/debug/dn7-agent-local run "$LAB/fixture/agent"
```

1. The [provisioning example](examples/provision.rs) requires a new directory. Add `--second` to generate an independent `agent2/` for replacement tests. Keys remain in their role directories. The temporary CA key exists only in the issuing process. The lab configuration expires after six hours.
2. Pairing displays the name, full pairing ID, short code and deadline only on an operator terminal. Compare the full name and ID in the authenticated owner preview. Never paste codes into logs. The `--operator-pipe` option is for the isolated test harness only. The Server must bind the two client certificates to the same pre-provisioned installation.
3. On confirmation, the client atomically creates private binding metadata. It never saves the short code or an account credential. On an uncertain result, check the owner inventory before trying again. A device with an existing binding cannot be silently replaced.
4. The foreground client starts with registration on each boot. Add `--metrics` to `run` on Linux to include observations. By default, heartbeats omit measurements. The local transport accepts heartbeat periods from 1 to 300 seconds. The client retries transient outages with backoff, honors Server busy intervals and stops on a terminal refusal. Only a revocation for the current authenticated connection writes `retired` and prevents reopening this installation. If a connection ends before notification, Server still enforces revocation on the next registration. Check the owner inventory after a refusal.
5. Ctrl+C and SIGTERM stop `run` normally. An interrupted `pair`, timeout or failed write exits with a nonzero status. Server may already have accepted the owner's confirmation. Check the owner inventory and local binding before retrying. The lab requires a successful exit, a matching installation and confirmed binding in `binding.json`, and no `retired` marker. Keep the temporary directory private until the local exercise is over. It contains private keys and an account database. Provision fresh material for each new exercise.

The process permits one active host read across reconnects. Standby renewals and timer checks preserve the current read and its original 500 ms deadline. The initial baseline has the same budget. The client sends a heartbeat without measurements when a read is busy, fails or times out. It discards late results and resumes reporting after two timely observations on the same control connection. Shutdown does not wait for the sampling thread. A blocked kernel read can keep its permit until it returns or the process exits.

Only temporary role credentials belong here. The private directories must be owned by the current user with mode 0700. Regular files must have mode 0600 and a single link. Never reuse a test CA or certificate on a real host.
