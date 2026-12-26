# Linux diagnostics and compatibility

English · [简体中文](linux.zh-CN.md)

The current `dn7-agent` is a development diagnostic executable. Run `--help`, `--version`, `version` or [`inspect`](../README.md#local-host-check) without credentials. It starts no service and makes no network request. It requires no Rust or Python installation at runtime. Delete a disposable diagnostic build to remove it. There is no system installation to undo.

The separate [loopback client](../tools/local/README.md) exercises registration, mutual TLS and standby on an isolated host. Its Rustls and AWS-LC dependencies belong to that test path. Never deploy it as the device agent or reuse its test identities.

## Native checks

| Linux host | Rust target | Standard CI runner |
| --- | --- | --- |
| AMD64 | `x86_64-unknown-linux-musl` | `ubuntu-24.04` |
| ARM64 | `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` |

The [CI workflow](../.github/workflows/ci.yml) runs the native jobs on public repositories after dependency and workspace checks. Use an isolated Linux host of the matching architecture with the [build prerequisites](../README.md#build-and-test), Python 3.8 or newer, GNU binutils and `sha256sum`. The loopback tests also need a native build toolchain for AWS-LC and ring.

```sh
target="$(uname -m)-unknown-linux-musl"
sh scripts/core.sh prepare
rustup target add "$target"
cargo fetch --locked
cargo test --frozen -p dn7-agent-local
sh scripts/test-linux.sh "$target"
```

The loopback tests use the host toolchain. The [musl check](../scripts/test-linux.sh) builds only the main package with the pinned Rust toolchain and its bundled linker. It [checks the executable](../scripts/check_linux_elf.py) for the requested ELF64 machine, an executable entry point, no interpreter and no required dynamic libraries. A static PIE may have relocation metadata. The check runs each command with an empty search path, runs the package tests against musl and compares the executable's SHA-256 before and after testing. CI does not sign, upload or publish these builds.

## Linux test matrix

Both targets have passed cross-link and file checks. Each row below needs a native run with the exact build under test. “CI” identifies a configured job whose result must be checked for each revision. “Pending” means no native evidence has been recorded here.

| Linux userspace | AMD64 | ARM64 |
| --- | --- | --- |
| Ubuntu 24.04 | CI | CI |
| Debian | Pending | Pending |
| Alpine Linux | Pending | Pending |
| CentOS Linux | Pending | Pending |
| CentOS Stream | Pending | Pending |
| Rocky Linux | Pending | Pending |
| AlmaLinux | Pending | Pending |
| RHEL | Pending | Pending |
| Fedora | Pending | Pending |
| Arch Linux | Pending | Pending |
| openSUSE | Pending | Pending |
| openEuler | Pending | Pending |
| Alibaba Cloud Linux | Pending | Pending |
| Other cloud images, minimal or restricted environments | Pending | Pending |

### Recheck the same binary

Use one trusted diagnostic build per CPU architecture. In each disposable Linux environment, make the ELF and the two `check_linux_*.py` scripts available read-only. Set `target`, `binary` and `sha256` from the original build record. Use its digest even when the file has been copied. A checksum alone cannot authenticate an unknown executable.

```sh
python3 -B scripts/check_linux_runtime.py "$target" "$binary" "$sha256" --expect-os ubuntu:24.04
```

Replace the example with the exact `ID:VERSION_ID` from `/etc/os-release` or its `/usr/lib` fallback. Use just `ID` when the version is absent. For `ID=centos`, `NAME` distinguishes `centos` from `centos-stream`. Omitting `--expect-os` records the detected system. The [runtime check](../scripts/check_linux_runtime.py) compares the Linux host CPU, ELF and digest, runs `--help`, `--version`, `version` and `inspect` with only `PATH=/nonexistent` and a 15-second limit per command, validates the results and rechecks the digest. Its JSON contains only the target, userspace, numeric kernel version, software version, build number and SHA-256.

Run `python3 -B scripts/test_linux_runtime.py` on Linux or macOS with Python 3.8+ to check attribution and failure handling with synthetic data. Count a result toward the matrix only after native execution. Record the precise image or host, kernel and privilege restrictions separately. Containers share their host kernel. Test glibc and musl userspaces, older kernels and restricted hosts separately before declaring support. The current CI jobs require no additional distribution images.

## What still needs verification

The [offline update library](updates.md) verifies signed packages and manages two slots, idle admission, trial health decisions and recovery. The diagnostics and loopback client never invoke it.

- `inspect` needs readable `/proc/meminfo` with `MemAvailable`, `/proc/net/dev` and root filesystem statistics. Missing CPU counters or unavailable interface indexes omit only the affected measurements. See [sampling behavior](../README.md#local-host-check). A production client still needs Linux tests for DNS, TLS, certificate validation, reconnection and standby.
- Installation, downloads, independent process supervision and automatic updates on a device are pending. Keep service management separate from device credentials. Validate recovery on an isolated Linux host with a candidate that cannot start, power loss, failed writes, offline peers and revocation. Never restore stale authorization.
