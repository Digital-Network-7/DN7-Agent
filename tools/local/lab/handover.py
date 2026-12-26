"""Two separate, authorized Relay processes and one time-driven Agent on loopback."""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

from e2e import (
    CheckFailed, LOOPBACK, ORIGIN, Owner, check, line, pair,
    process, unused_port, verify_device, wait_http,
)
from routes import eventually, notice, probe, routed, slots

LEAD = 48 * 60 * 60
WINDOW = 20
FIRST = 19092
SECOND = 19093


def profile(directory):
    return json.loads((directory / "routes.json").read_text())


def update(directory, **fields):
    cfg = profile(directory)
    cfg.update(fields)
    (directory / "routes.json").write_text(json.dumps(cfg))


def provision(issuer, base):
    primary = base / "primary"
    alternate = base / "alternate"
    for root in (primary, alternate):
        subprocess.run(
            [issuer, root, "--routes"], check=True, stdout=subprocess.DEVNULL, timeout=10,
        )
    other = profile(alternate / "server-routes")
    other_id = other["relay_id"]
    local = primary / "agent"
    peer = local / other_id
    peer.mkdir(mode=0o700)
    # Copy only the standby profile. No other Agent credential changes hands.
    for name in ("peer.der", "peer.key", "standby.der", "standby-ca.der", "routes.json"):
        shutil.copy2(alternate / "agent" / name, peer / name)
    new_control = f"{LOOPBACK}:18447"
    new_standby = f"{LOOPBACK}:17447"
    update(peer, standby=new_standby)
    update(local, placement=True, alternates=[other_id])
    route_dir = primary / "server-routes"
    child = route_dir / other_id
    shutil.copytree(alternate / "server-routes", child)
    approval = other["peers"][0]
    approval["installation_id"] = profile(route_dir)["peers"][0]["installation_id"]
    update(child, region="overseas", peers=[approval], control=new_control, standby=new_standby)
    update(alternate / "relay-routes", control=new_control, standby=new_standby,
           admin=f"{LOOPBACK}:{SECOND}")
    # Set an actual deadline, without changing any machine's wall clock.
    switch = int(time.time()) + WINDOW
    update(route_dir, region="overseas", alternates=[other_id], expires_at=switch + LEAD)
    return primary, alternate, switch


def missed_window(args, run_agent, old_args, next_args, primary, port, agent):
    with process(args) as authority:
        wait_http(authority, port)
        owner, outsider = Owner(port), Owner(port)
        identity = pair(agent, primary / "agent", owner, outsider)
        with process(old_args) as old:
            wait_http(old, FIRST)
            eventually((authority, old), lambda: probe("/readyz")[0] == 200, "initial node")
            with process(run_agent, notices=True) as device:
                notice(device, {"Registered.", "Standby ready."})
                check(slots() == 1 and routed(owner, identity, True), "first standby")
    # Move only the test node's configured retirement earlier. The device
    # has no live connection or cached warning and never observes the lead.
    update(primary / "server-routes", expires_at=int(time.time()) - 1)
    with process(args) as authority:
        wait_http(authority, port)
        with process(run_agent, notices=True) as device:
            for expected in ("Registered.", "Standby replacement needs attention.",
                             "Standby unavailable."):
                check(line(device.stderr, "retired device") == expected, "retirement notice order")
            check(routed(owner, identity, False), "retired slot still usable")
            verify_device(owner, identity, True)
            print("Offline retirement raised a warning without granting a route.", flush=True)
            with process(next_args) as successor:
                wait_http(successor, SECOND)
                children = (authority, device, successor)
                eventually(children, lambda: probe("/readyz", SECOND)[0] == 200, "successor")
                deadline = time.monotonic() + 40
                for expected in ("Standby placement restored.", "Standby ready."):
                    while True:
                        event = line(device.stderr, "offline recovery", deadline - time.monotonic())
                        if event == "Heartbeat acknowledged.":
                            continue
                        if expected == "Standby placement restored." and event == "Standby unavailable.":
                            continue
                        check(event == expected, "incorrect recovery sequence")
                        break
                eventually(children, lambda: slots(SECOND) == 1 and routed(owner, identity, True),
                           "successor proofs")
                verify_device(owner, identity, True)
                print("A later successor restored the same device after both proofs.", flush=True)


def run(server, relay, agent, issuer, base, offline=False):
    for fixed in (18444, 18446, 18447, 17446, 17447, FIRST, SECOND):
        unused_port(fixed)
    port = unused_port()
    primary, alternate, switch = provision(issuer, base)
    state = base / "state"
    state.mkdir(mode=0o700)
    args = [
        server, "--data-dir", state, "--listen", f"{LOOPBACK}:{port}", "--origin", ORIGIN,
        "--agent-dir", primary / "server", "--routes-dir", primary / "server-routes",
    ]
    old_args = [relay, "--local-routes", primary / "relay-routes"]
    next_args = [relay, "--local-routes", alternate / "relay-routes"]
    run_agent = [agent, "run", primary / "agent", "--routes"]
    if offline:
        return missed_window(args, run_agent, old_args, next_args, primary, port, agent)
    with process(args) as authority:
        wait_http(authority, port)
        owner, outsider = Owner(port), Owner(port)
        identity = pair(agent, primary / "agent", owner, outsider)
        with process(old_args) as old:
            wait_http(old, FIRST)
            eventually((authority, old), lambda: probe("/readyz")[0] == 200, "first node")
            with process(run_agent, notices=True) as device:
                notice(device, {"Registered.", "Standby ready."})
                check(slots() == 1 and routed(owner, identity, True), "initial placement")
                with process(next_args) as successor:
                    wait_http(successor, SECOND)
                    children = (authority, old, device, successor)
                    eventually(children, lambda: probe("/readyz", SECOND)[0] == 200,
                               "second node registration")
                    check(time.time() < switch - 1, "fixture must start before handover")
                    while time.time() < switch - 0.25:
                        check(slots() == 1 and slots(SECOND) == 0, "premature handover")
                        time.sleep(0.1)
                    print("The first Relay retained the only standby until the 48-hour boundary.",
                          flush=True)
                    # The old socket closes before a new grant is redeemed.
                    deadline = time.monotonic() + 6
                    for expected in ("Standby unavailable.", "Standby ready."):
                        while True:
                            event = line(device.stderr, "scheduled handover", deadline - time.monotonic())
                            if event == "Heartbeat acknowledged.":
                                continue
                            check(event == expected, "control generation or cutover order")
                            check(time.time() >= switch, "early schedule transition")
                            break
                    eventually(children, lambda: slots() == 0 and slots(SECOND) == 1 and
                               routed(owner, identity, True), "single confirmed successor", 4)
                    verify_device(owner, identity, True)
                    print("A new approved standby completed both proofs without device registration.",
                          flush=True)
                    old.terminate()
                    old.wait(timeout=5)
                    check(slots(SECOND) == 1 and routed(owner, identity, True),
                          "retiring the former Relay affected the new one")
                    # A new boot must query Server again and stay with the published successor.
                    device.terminate()
                    device.wait(timeout=5)
                    eventually((authority, successor), lambda: slots(SECOND) == 0, "old boot ended")
                    with process(run_agent, notices=True) as reconnected:
                        notice(reconnected, {"Registered.", "Standby ready."})
                        check(slots(SECOND) == 1 and routed(owner, identity, True),
                              "lost placement after boot")
                        verify_device(owner, identity, True)
                    print("Former Relay loss and Agent restart preserved the confirmed binding.",
                          flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--relay", type=Path, required=True)
    parser.add_argument("--agent", type=Path, default=Path("target/debug/dn7-agent-local"))
    parser.add_argument("--issuer", type=Path, default=Path("target/debug/examples/provision"))
    parser.add_argument("--offline-retirement", action="store_true",
                        help="restart after a missed retirement window, then add an approved successor")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="dn7-handover-") as root:
        run(options.server.resolve(), options.relay.resolve(), options.agent.resolve(),
            options.issuer.resolve(), Path(root), options.offline_retirement)


if __name__ == "__main__":
    try:
        main()
    except CheckFailed as exc:
        print(f"Handover failed at {exc}", file=sys.stderr)
        sys.exit(1)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        print(f"Handover failed with {type(exc).__name__}", file=sys.stderr)
        sys.exit(1)
