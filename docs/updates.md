# Offline release verification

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
