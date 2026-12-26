"""Loopback only. No tunnels, membership grants or external services."""

import argparse
from contextlib import closing
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time

from e2e import (
    CheckFailed, LOOPBACK, ORIGIN, Owner, check, pair, process,
    unused_port, verify_device, wait_http,
)
from routes import eventually, probe, routed


def membership(db, agent_id, *, expired=False):
    # Generated test data only. Never accept an externally provided data path.
    now = int(time.time())
    with db:
        updated = db.execute(
            """UPDATE accounts SET plan='pro',membership_revision=membership_revision+1,
            membership_started_at=?,membership_ends_at=?
            WHERE id=(SELECT owner_id FROM agent_bindings WHERE agent_id=?)""",
            (now - 100, now - 1 if expired else now + 7200, agent_id),
        )
        check(updated.rowcount == 1, "seed test subscription")


def read(owner, path="networks"):
    status, data, _ = owner.request(path)
    check(status == 200 and data.get("forwarding") is False, "configuration-only view")
    return data


def change(owner, path, body, *, method="PUT", expected=200):
    version = read(owner)["revision"]
    status, data, _ = owner.request(path, body, method=method, revision=version)
    check(status == expected, "versioned owner request")
    if status == 200:
        check(data["forwarding"] is False, "unexpected grant")
    return data


def delivery(db, key):
    return db.execute(
        "SELECT revision,acknowledged FROM network_deliveries WHERE network_id=?", (key,),
    ).fetchone()


def exercise(owner, outsider, binding, carrier, children, db):
    membership(db, binding["agent_id"])
    entries = []
    request = dict(binding, requested=True, confirm=True)
    for name in ("kept", "extra"):
        snapshot = change(owner, "networks", {"name": name, "region": "mainland"}, method="POST")
        key = snapshot["items"][-1]["id"]
        path = f"networks/{key}/requests"
        entries.append((key, path))
        check(outsider.request(path)[0] == 404, "owner isolation")
        change(owner, path, request)
        check(read(owner, path)["items"][0]["delivery"] == "pending", "offline notice")
    (first, kept), (second, extra) = entries

    def applied(path):
        data = read(owner, path)
        return len(data["items"]) == 1 and data["items"][0]["delivery"] == "acknowledged"

    with process(carrier) as worker:
        eventually((*children, worker), lambda: applied(kept) and applied(extra), "initial receipts")
        previous = delivery(db, first)
        old = delivery(db, second)
        check(previous[0] == previous[1] and old[0] == old[1], "durable receipts")
    check(routed(owner, binding, True), "standby depends on notice process")
    print("Independent mTLS receiver acknowledged both pending networks.", flush=True)

    # No owner access or notice process during expiry. The authority's timer
    # must commit the downgrade and the new head together.
    membership(db, binding["agent_id"], expired=True)
    eventually(children, lambda: delivery(db, second) == (old[0] + 1, old[1]),
               "background expiry")
    check(delivery(db, first) == previous, "unaffected network changed")
    check([item["state"] for item in read(owner)["items"]] == ["eligible", "frozen_limit"],
          "selective freeze")
    with process(carrier) as worker:
        live = (*children, worker)
        eventually(live, lambda: applied(extra), "freeze on reconnect")
        check(delivery(db, second) == (old[0] + 1,) * 2, "freeze receipt version")
        membership(db, binding["agent_id"])
        eventually(live, lambda: delivery(db, second) == (old[0] + 2,) * 2,
                   "recheck after renewal")
        check(all(item["state"] == "eligible" for item in read(owner)["items"]), "renewal")
        check(delivery(db, first) == previous, "unrelated receipt replaced")
        change(owner, extra, dict(request, requested=False))
        eventually(live, lambda: delivery(db, second) is None, "withdraw second")
        check(not read(owner, extra)["items"] and applied(kept), "per-network removal")
        verify_device(owner, binding, True)
        check(routed(owner, binding, True), "invalidation affected standby")
        owner.operation("revoke", "agent.revoke", binding, "agent.revoke_confirmed")
        eventually((children[0], children[1], worker), lambda: delivery(db, first) is None,
                   "credential retirement withdrawal")
        check(not read(owner, kept)["items"], "revoked installation still requested")
    print("Offline freeze, renewal, withdrawal and device revocation passed without a grant.",
          flush=True)


def reject_mixed_identity(relay, material):
    mixed = material / "invalid"
    shutil.copytree(material / "relay-network", mixed)
    for name in ("instance.key", "instance.der"):
        shutil.copy2(material / "relay-routes" / name, mixed / name)
    with process([relay, "--local-networks", mixed]) as child:
        check(child.wait(timeout=4) != 0, "standby identity accepted as network role")
    # A reissued configuration cannot change an authenticated instance label.
    wrong = material / "wrong"
    shutil.copytree(material / "relay-network", wrong)
    file = wrong / "network.json"
    cfg = json.loads(file.read_text())
    cfg["carrier"]["instance_id"] = cfg["carrier"]["relay_id"]
    file.write_text(json.dumps(cfg))
    with process([relay, "--local-networks", wrong]) as child:
        check(child.wait(timeout=4) != 0, "unexpected instance accepted")


def run(server, relay, agent, issuer, root):
    for fixed in (18444, 18446, 18448, 17446, 19092):
        unused_port(fixed)
    port = unused_port()
    material = root / "material"
    subprocess.run([issuer, material, "--routes", "--networks"], check=True,
                   stdout=subprocess.DEVNULL, timeout=10)
    reject_mixed_identity(relay, material)
    data = root / "state"
    data.mkdir(mode=0o700)
    command = [
        server, "--data-dir", data, "--listen", f"{LOOPBACK}:{port}", "--origin", ORIGIN,
        "--agent-dir", material / "server", "--routes-dir", material / "server-routes",
    ]
    with process(command) as authority:
        wait_http(authority, port)
        owner, outsider = Owner(port), Owner(port)
        binding = pair(agent, material / "agent", owner, outsider)
        with process([relay, "--local-routes", material / "relay-routes"]) as node:
            wait_http(node, 19092)
            eventually((authority, node), lambda: probe("/readyz")[0] == 200, "standby startup")
            with process([agent, "run", material / "agent", "--routes"]) as device:
                children = (authority, node, device)
                eventually(children, lambda: routed(owner, binding, True), "authenticated standby")
                with closing(sqlite3.connect(data / "control.sqlite3")) as db:
                    exercise(owner, outsider, binding,
                             [relay, "--local-networks", material / "relay-network"], children, db)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--relay", type=Path, required=True)
    parser.add_argument("--agent", type=Path, default=Path("target/debug/dn7-agent-local"))
    parser.add_argument("--issuer", type=Path, default=Path("target/debug/examples/provision"))
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="dn7-networks-") as root:
        run(options.server.resolve(), options.relay.resolve(), options.agent.resolve(),
            options.issuer.resolve(), Path(root))


if __name__ == "__main__":
    try:
        main()
    except CheckFailed as exc:
        print(f"Network check failed at {exc}", file=sys.stderr)
        sys.exit(1)
    except (OSError, ValueError, KeyError, TypeError, sqlite3.Error, subprocess.SubprocessError) as exc:
        print(f"Network check failed with {type(exc).__name__}", file=sys.stderr)
        sys.exit(1)
