# Offline Agent updates and recovery

English · [简体中文](updates.zh-CN.md)

The [update library](../src/update.rs) has no built-in signing key, download source, executable launcher or service integration. No production channel is enabled. A trusted owner must provide the public key for exactly one channel, independently of the package. Keep stable and test keys separate. The [tests](../src/update/tests.rs) use synthetic signatures and inert bytes.

## Package V1

The bounded frame contains a four-byte big-endian manifest length, the exact UTF-8 JSON object (1–4096 bytes starting with `{`), two 64-byte Ed25519 signatures in order, then one static Linux ELF (at most 32 MiB). No path, command, key or unsigned trailer is accepted. A future transport must enforce `MAX_PACKAGE_BYTES` while reading and run verification outside the heartbeat loop.

1. Verify the manifest signature over the ASCII prefix `DN7-Agent manifest V1`, one zero byte and the exact JSON bytes.
2. Verify the image signature over `DN7-Agent image V1`, one zero byte, the raw SHA-256 of that JSON, the eight-byte big-endian image length and the raw SHA-256 of the image.
3. Match the [signed fields](../src/update/manifest.rs) against product `dn7-agent`, channel `stable` or `test`, native Linux musl target, Agent, Route, Placement and storage format V1. Compare the declared byte count and lowercase SHA-256. Inspect the ELF machine, entry point, interpreter and dynamic imports.

Agent V1 requires three canonical decimal version components in the range 0–65535. A new build must exceed the current and highest attempted build numbers, with no version regression. A build-only upgrade is valid.

## Time

`issued_at` is inclusive and `expires_at` exclusive. Both use Core UTC timestamps with milliseconds and the interval is at most 31 days. New admissions require independently trusted UTC observed in this process within five minutes. Its monotonic projection and the current wall clock must agree within two seconds and both lie within the signed interval. Defer updates when time is unreliable. A package timestamp or an unverified local clock cannot serve as that reference.

Activation checks the full 30-second interval twice, including immediately before publishing the trial. Both clock projections must stay strictly before expiry, and the reference may be at most five minutes old at the deadline. A failed precondition consumes no build number. Refresh the independent reference or obtain a package with enough validity before retrying. Publication time counts toward the trial. Selection and confirmation still check the actual clocks.

## Private storage

The trusted supervisor supplies a dedicated empty directory below a trusted parent for [`Slots::provision`](../src/update/storage.rs), with an already healthy, signed baseline. Never point the store at identities, user data or service configuration. The directory must belong to the effective user with mode 0700. Only one update owner can hold the directory lock. Files use fixed names and mode 0600. Symbolic links, hard links and unrelated files at provisioning are refused.

Staging requires the candidate size plus 4 MiB free. Writes use an exclusive temporary file, file sync, same-directory rename and directory sync. Staging leaves the confirmed selection untouched. Reopening authenticates the confirmed package even after its release window closes. Missing or damaged state requires operator recovery and cannot trigger automatic setup. The state checksum detects damage. Defending against replacement of the entire directory by its owner requires an independent trusted record of the highest accepted build.

The locked directory reserves `release-tmp` solely for interrupted writes. Before checking space for a retry, the supervisor removes only this private, single-link regular file within the package size limit, syncs the directory and measures available space again. If an earlier attempt completed the rename, a byte-for-byte match against the freshly authenticated package allows reuse with no new copy. The 4 MiB reserve still applies.

When A and B are the previous and current confirmed packages, C stays in the existing staging file throughout its trial. Budget for all three files. A failed or interrupted trial still selects B and allows one authorized rollback to A. Only after confirmation can the state commit C as current and B as previous. During that transition the owner authenticates the exact committed C in staging or in A's retired slot. Restart is read-only. The next staging operation completes the move before it reuses the name. The optional transition field is omitted from settled ledgers. Finish or recover a transition with a compatible supervisor before changing supervisor versions.

## Trial and recovery

The [supervisor API](../src/update/storage/trial.rs) returns verified bytes. It does not launch a candidate, monitor a service or issue credentials. A future independent supervisor must perform these steps.

1. Open the store and validate the selected installation, identity and authorization. Check for untracked operations before calling `confirm_idle`. The [admission gate](../src/update/storage/gate.rs) starts closed. Hold a guard from `admission().enter()` for every session and transfer through cleanup and any uncertain writes. Keep heartbeat processing independent.
2. Stage on a dedicated worker. A failed reservation for a bounded file buffer aborts the read. `activate` checks the expected release, storage, time and both packages again. An atomic check only closes admission when there are zero guards. A concurrent session either wins admission or immediately receives a busy result. No session waits on update storage.
3. Keep the returned trial ticket private. Use `selected` for the authenticated candidate bytes. Independently check the actual process, build, configuration and local responsiveness. Submit observations to `observe` and wake it by the 30-second deadline even if no event arrives. Never accept the candidate's own success report. Two ready observations of the same process at least five seconds apart can confirm it. A readiness gap restarts that interval. Peer reachability alone does not decide local health.
4. On failure, timeout, process change or invalid time, recover the confirmed package. After supervisor restart, a pending trial has no live ticket and immediately selects the verified baseline, even offline. An uncertain commit requires a fresh open before determining its result. An authorized `rollback` can select the verified previous package once while idle. Recovery preserves the highest attempted build and the highest confirmed version.
5. If the newly confirmed process fails before admission reopens, an authorized supervisor can call `rollback` directly, including after reopening the store. Admission stays closed. An active trial or work guard prevents rollback. Outstanding guards retain the directory lock even after their owner exits the store. Old admission handles cannot start new work. Recheck the selected installation and current authorization before reopening admission. A restored image must never restore revoked credentials, sessions or stale permissions.

The [tests](../src/update/tests/storage/trial.rs) inject interrupted writes, reopen real temporary stores and race admission against switching. Hardware power loss, process supervision and integration with real identity checks still require isolated system tests.
