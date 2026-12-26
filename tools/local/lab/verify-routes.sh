#!/bin/sh
# Offline, repository-pinned three-process standby verification.
set -eu
agent=$(cd "$(dirname "$0")/../../.." && pwd -P)
case "$#" in
    0) set -- "$agent/../DN7-Server" "$agent/../DN7-Relay" ;;
    2) ;;
    *) echo "usage: sh tools/local/lab/verify-routes.sh [DN7-Server DN7-Relay]" >&2; exit 2 ;;
esac
server=$(cd "$1" && pwd -P)
relay=$(cd "$2" && pwd -P)
server_commit=5d2a35e6ce976b32fa82821b19a2754705fc384e25dcd38a8d30a17c83d21f5f
relay_commit=2ea70fdd54b00f40d682f13bdd3b3af89bc49aa05870dfbc203952663d49d706
cache=${DN7_ROUTE_TARGET_DIR:-"$agent/target/route-lab"}
case "$cache" in
    /*) ;;
    *) echo "DN7_ROUTE_TARGET_DIR must be an absolute path" >&2; exit 2 ;;
esac

unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR
export GIT_NO_REPLACE_OBJECTS=1 GIT_OPTIONAL_LOCKS=0 GIT_NO_LAZY_FETCH=1 CARGO_NET_OFFLINE=true
verified=$(cd "$agent" && sh scripts/core.sh verified-path)
work=$(mktemp -d "${TMPDIR:-/tmp}/dn7-route-build.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' INT TERM HUP

# Extract only the published, reviewed revisions. Never switch user branches,
# include uncommitted changes, or resolve a missing object over the network.
prepare_source() (
    source_dir=$1
    commit=$2
    destination=$3
    core_name=$4
    git -C "$source_dir" cat-file -e "$commit^{commit}" ||
        { echo "Required local revision is missing: $commit" >&2; exit 1; }
    mkdir -p "$destination/.deps"
    git -C "$source_dir" archive --format=tar -o "$destination/source.tar" "$commit"
    tar -xf "$destination/source.tar" -C "$destination"
    cp -R "$agent/$verified" "$destination/.deps/$core_name"
    # Reproduce the historical Server and Relay pair from the immutable
    # route baseline in this private copy. Never change the active checkout.
    baseline=$(sed -n 's/^route_commit=//p' "$agent/core.lock")
    git -C "$destination/.deps/$core_name" checkout --quiet --detach "$baseline"
    cd "$destination"
    sh scripts/core.sh check
)
prepare_source "$server" "$server_commit" "$work/server" DN7-Core-route-v1
prepare_source "$relay" "$relay_commit" "$work/relay" DN7-Core-da2a7755dfe4

(cd "$work/server" && cargo build --frozen --target-dir "$cache/server" --bin dn7-server)
(cd "$work/relay" && cargo build --frozen --target-dir "$cache/relay" -p dn7-relay --bin dn7-relay)
(cd "$agent" && cargo build --frozen --target-dir "$cache/agent" -p dn7-agent-local --bins --examples)
python3 -B "$agent/tools/local/lab/routes.py" \
    --server "$cache/server/debug/dn7-server" \
    --relay "$cache/relay/debug/dn7-relay" \
    --agent "$cache/agent/debug/dn7-agent-local" \
    --issuer "$cache/agent/debug/examples/provision"
