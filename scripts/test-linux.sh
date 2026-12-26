#!/bin/sh
# Native Linux only. Keep the loopback TLS lab out of the diagnostic binary.
set -eu
cd "$(dirname "$0")/.."
case "${1:-}" in
    x86_64-unknown-linux-musl|aarch64-unknown-linux-musl) target=$1 ;;
    *) echo "expected an AMD64 or ARM64 Linux musl target" >&2; exit 2 ;;
esac
if [ "$#" != 1 ] || [ "$(uname -s)" != Linux ] || [ "$(uname -m)-unknown-linux-musl" != "$target" ]; then
    echo "run on a Linux host matching $target" >&2
    exit 2
fi

sh scripts/core.sh check
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
cargo clippy --frozen -p dn7-agent --all-targets --target "$target" -- -D warnings
cargo build --frozen --release --target "$target" -p dn7-agent --bin dn7-agent
binary="${CARGO_TARGET_DIR:-target}/$target/release/dn7-agent"
python3 -B scripts/test_linux_elf.py
python3 -B scripts/test_linux_runtime.py
python3 -B scripts/check_linux_elf.py "$target" "$binary"
readelf --wide --file-header --program-headers --dynamic "$binary"
checksum=$(sha256sum "$binary")

# Run all four commands with only PATH=/nonexistent and a per-command deadline.
python3 -B scripts/check_linux_runtime.py "$target" "$binary" "${checksum%% *}"
cargo test --frozen --release --target "$target" -p dn7-agent
printf '%s\n' "$checksum" | sha256sum --check -
git diff --exit-code -- Cargo.lock core.lock
