#!/bin/sh
# Exercise local lock failures on a disposable copy. No repository edits or network.
set -eu
cd "$(dirname "$0")/.."
sh scripts/core.sh check
work=$(mktemp -d "${TMPDIR:-/tmp}/dn7-agent-core.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/scripts" "$work/.deps"
cp scripts/core.sh "$work/scripts/"
cp core.lock Cargo.toml "$work/"
mkdir -p "$work/tools/local"
cp tools/local/Cargo.toml "$work/tools/local/"
core=$(sed -n 's@^dn7-protocol = { path = "\(\.deps/DN7-Core-[a-f0-9]*\)/crates/dn7-protocol" }$@\1@p' Cargo.toml)
cp -R "$core" "$work/.deps/"
cd "$work"
must_refuse() {
    if sh scripts/core.sh check >/dev/null 2>&1; then
        echo "accepted invalid dependency state: $1" >&2
        exit 1
    fi
}
sh scripts/core.sh check
cp Cargo.toml initial.toml
sed '/^dn7-policy =/s/DN7-Core-[a-f0-9]*/DN7-Core-000000000001/' initial.toml >Cargo.toml
must_refuse "mixed Core paths"
cp initial.toml Cargo.toml
cp tools/local/Cargo.toml tool.toml
sed '/^dn7-types =/s/DN7-Core-[a-f0-9]*/DN7-Core-000000000001/' tool.toml >tools/local/Cargo.toml
must_refuse "mixed tool paths"
cp tool.toml tools/local/Cargo.toml
cp core.lock initial.lock
printf 'extra_field=1\n' >>core.lock
must_refuse "unexpected lock metadata"
sed 's/^agent_commit=.*/agent_commit=abc/' initial.lock >core.lock
must_refuse "abbreviated commit"
base=$(sed -n 's/^commit=//p' initial.lock)
sed "s/^agent_commit=.*/agent_commit=$base/" initial.lock >core.lock
must_refuse "baseline without Agent V1"
sed 's/^route_commit=.*/route_commit=abc/' initial.lock >core.lock
must_refuse "abbreviated route revision"
agent=$(sed -n 's/^agent_commit=//p' initial.lock)
sed "s/^route_commit=.*/route_commit=$agent/" initial.lock >core.lock
must_refuse "Agent baseline without standby routes"
sed 's/^route_protocol=.*/route_protocol=V2/' initial.lock >core.lock
must_refuse "foreign protocol version"
sed "s/^policy_commit=.*/policy_commit=$agent/" initial.lock >core.lock
must_refuse "policy missing on the Agent baseline"
cp initial.lock core.lock
git -C "$core" update-index --assume-unchanged README.md
must_refuse "hidden changes"
git -C "$core" update-index --no-assume-unchanged README.md
sh scripts/core.sh check
printf 'untracked\n' > "$core/test.extra"
must_refuse "unexpected local file"
