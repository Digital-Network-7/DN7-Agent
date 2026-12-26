# Linux diagnostics and compatibility

English · [简体中文](linux.zh-CN.md)

The current `dn7-agent` is a development diagnostic executable. Run `--help`, `--version`, `version` or [`inspect`](../README.md#local-host-check) without credentials. It starts no service and makes no network request. It requires no Rust or Python installation at runtime. Delete a disposable diagnostic build to remove it. There is no system installation to undo.

The separate [loopback client](../tools/local/README.md) exercises registration, mutual TLS and standby on an isolated host. Its Rustls and AWS-LC dependencies belong to that test path. Never deploy it as the device agent or reuse its test identities.

## Native checks

| Linux host | Rust target | Standard CI runner |
| --- | --- | --- |
| AMD64 | `x86_64-unknown-linux-musl` | `ubuntu-24.04` |
| ARM64 | `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` |

The [CI workflow](../.github/workflows/ci.yml) runs the native jobs on public repositories after dependency and workspace checks. Use an isolated Linux host of the matching architecture with the [build prerequisites](../README.md#build-and-test), Python 3, GNU binutils and `sha256sum`. The loopback tests also need a native build toolchain for AWS-LC and ring.

```sh
target="$(uname -m)-unknown-linux-musl"
sh scripts/core.sh prepare
rustup target add "$target"
cargo fetch --locked
cargo test --frozen -p dn7-agent-local
sh scripts/test-linux.sh "$target"
```

The loopback tests use the host toolchain. The [musl check](../scripts/test-linux.sh) builds only the main package with the pinned Rust toolchain and its bundled linker. It [checks the executable](../scripts/check_linux_elf.py) for the requested ELF64 machine, an executable entry point, no interpreter and no required dynamic libraries. A static PIE may have relocation metadata. The check runs each command with an empty search path, runs the package tests against musl and compares the executable's SHA-256 before and after testing. CI does not sign, upload or publish these builds.

## What still needs verification

The [offline release verifier](updates.md) is a library component under test. The diagnostics and loopback client never invoke it.

- Both targets have been cross-linked and inspected. Confirm native execution in CI for each revision. Static linkage alone establishes no distribution or minimum kernel support. Test Debian, Ubuntu, CentOS and Stream, Rocky, AlmaLinux, RHEL, Fedora, Alpine, Arch, openSUSE and domestic and cloud images, including restricted containers.
- `inspect` needs readable `/proc/meminfo` with `MemAvailable`, `/proc/net/dev` and root filesystem statistics. Missing CPU counters or unavailable interface indexes omit only the affected measurements. See [sampling behavior](../README.md#local-host-check). A production client still needs Linux tests for DNS, TLS, certificate validation, reconnection and standby.
- Installation, automatic updates and rollback are pending. Keep service management separate from device credentials. Verify the signed manifest and binary for the channel, architecture, build and compatible protocol before running any downloaded code. Preserve a verified prior binary and durable recovery state before switching. The recovery path must work even when the new binary cannot start. Test power loss, failed writes, offline peers and revocation without restoring stale authority.
