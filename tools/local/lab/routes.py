"""Actual Agent, Server and Relay on loopback. No SSH, public endpoints or stored accounts."""

import argparse
import http.client
import json
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time

from e2e import (
    CheckFailed, LOOPBACK, ORIGIN, Owner, check, line, pair, process,
    unused_port, verify_device, wait_http,
)


def probe(path, port=19092):
    conn = http.client.HTTPConnection(LOOPBACK, port, timeout=2)
    try:
        conn.request("GET", path)
        reply = conn.getresponse()
        body = reply.read(8193)
        check(len(body) <= 8192, "Relay response bound")
        return reply.status, body.decode("ascii")
    finally:
        conn.close()


def slots(port=19092):
    status, raw = probe("/metrics", port)
    check(status == 200, "Relay metrics")
    values = dict(row.split() for row in raw.splitlines() if row.startswith("dn7_"))
    check(values["dn7_control_connected"] == "1", "Relay control lost")
    check(values["dn7_draining"] == "0", "unexpected Relay drain")
    return int(values["dn7_standby_slots_used"])


def routes(owner):
    status, result, _ = owner.request("agent/routes")
    check(status == 200 and set(result) == {"items"}, "owner-only route inventory")
    return result["items"]


def routed(owner, binding, ready):
    return routes(owner) == [dict(binding, ready=ready)]


def eventually(children, test, label, seconds=15):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        check(all(p.poll() is None for p in children), label + " process exit")
        if test():
            return
        time.sleep(0.1)
    raise CheckFailed(label)


def notice(child, expected, seconds=20, *, steady=False):
    until = time.monotonic() + seconds
    while expected:
        value = line(child.stderr, "Agent status", until - time.monotonic())
        if value in expected:
            expected.remove(value)
            continue
        if steady:
            check(value in {"Heartbeat acknowledged.", "Standby lease refreshed."},
                  "standby interrupted between renewals")
            continue
        check(value in {
            "Standby unavailable.", "Standby ready.", "Standby lease refreshed.",
            "Registered.", "Waiting to retry Server.", "Heartbeat acknowledged.",
        }, "unexpected Agent status")


def offline(agent, directory):
    # An actual TCP listener catches even an attempted TLS handshake. Server is
    # down, but the paired device and complete local trust bundle are present.
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sentinel:
        sentinel.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sentinel.bind((LOOPBACK, 17446))
        sentinel.listen(1)
        sentinel.settimeout(2)
        with process([agent, "run", directory, "--routes"], notices=True) as child:
            notice(child, {"Waiting to retry Server."})
            try:
                unexpected, _ = sentinel.accept()
            except socket.timeout:
                check(child.poll() is None, "Server retry stopped")
            else:
                unexpected.close()
                raise CheckFailed("standby dial without Server")
    print("A retained binding with no Server made zero standby attempts.", flush=True)


def exercise(server, relay, agent, issuer, work, placement=False):
    for fixed in (18444, 18446, 17446, 19092):
        unused_port(fixed)
    port = unused_port()
    material = work / "fixture"
    subprocess.run(
        [issuer, material, "--second", "--routes"],
        check=True, stdout=subprocess.DEVNULL, timeout=10,
    )
    if placement:
        # One legacy device and one scheduled device share the same Relay.
        # Only the scheduled device must signal the missing replacement.
        for directory, key, value in (
            ("agent2", "placement", True),
            ("server-routes", "expires_at", int(time.time()) + 600),
        ):
            path = material / directory / "routes.json"
            config = json.loads(path.read_text())
            config[key] = value
            path.write_text(json.dumps(config))
    state = work / "database"
    state.mkdir(mode=0o700)
    server_args = [
        server, "--data-dir", state, "--listen", f"{LOOPBACK}:{port}",
        "--origin", ORIGIN, "--agent-dir", material / "server",
        "--routes-dir", material / "server-routes",
    ]
    relay_args = [relay, "--local-routes", material / "relay-routes"]
    run_a = [agent, "run", material / "agent", "--routes"]
    run_b = [agent, "run", material / "agent2", "--routes"]
    with process(server_args) as authority:
        wait_http(authority, port)
        a, b, outsider = Owner(port), Owner(port), Owner(port)
        first = pair(agent, material / "agent", a, outsider)
        second = pair(agent, material / "agent2", b, outsider)
        check(routed(a, first, False) and routed(b, second, False), "inactive inventory")
        check(routes(outsider) == [], "unrelated account observed a binding")
        with process(run_a, notices=True) as device_a, process(run_b, notices=True) as device_b:
            for child in (device_a, device_b):
                notice(child, {"Registered.", "Standby unavailable."})
            verify_device(a, first, True)
            verify_device(b, second, True)
            check(routed(a, first, False) and routed(b, second, False), "false readiness")
            print("Two paired devices are online without an available Relay.", flush=True)
            with process(relay_args) as node:
                wait_http(node, 19092)
                children = (authority, device_a, device_b, node)
                eventually(children, lambda: probe("/readyz")[0] == 200, "Relay registration")
                eventually(
                    children, lambda: routed(a, first, True) and routed(b, second, True),
                    "both signed standby confirmations", 45,
                )
                notice(device_a, {"Standby ready."})
                expected = {"Standby ready."}
                if placement:
                    expected.add("Standby replacement needs attention.")
                notice(device_b, expected)
                if placement:
                    print("Only the scheduled device signalled the retirement window.", flush=True)
                ready_at = time.monotonic()
                check(slots() == 2 and routes(outsider) == [], "two isolated standby slots")
                print("Both live Server proofs match the two Relay slots.", flush=True)
                for child in (device_a, device_b):
                    notice(child, {"Standby lease refreshed.", "Heartbeat acknowledged."}, 45, steady=True)
                action = ("revoke", "agent.revoke", first, "agent.revoke_confirmed")
                b.operation(*action, reject=True)
                check(routed(a, first, True), "cross-account revoke")
                check(a.operation(*action) == first, "owner revocation")
                check(device_a.wait(timeout=10) != 0, "revoked Agent kept running")
                check((material / "agent" / "retired").exists(), "revocation not persisted")
                eventually(
                    (authority, device_b, node),
                    lambda: routes(a) == [] and slots() == 1 and routed(b, second, True),
                    "selective immediate standby revocation",
                )
                print("Heartbeat, lease refresh and selective revocation passed.", flush=True)
                # A single successful handshake cannot survive this interval.
                # New registrations, readiness transitions or retries fail the check.
                notice(device_b, {"Standby lease refreshed."}, 45, steady=True)
                until = ready_at + 62
                while time.monotonic() < until:
                    check(routed(b, second, True) and slots() == 1, "uninterrupted renewal")
                    time.sleep(0.25)
                verify_device(b, second, True)
                print("The second device retained readiness beyond the original 60 s lease.", flush=True)
            eventually(
                (authority, device_b), lambda: routed(b, second, False),
                "route survived Relay termination",
            )
            verify_device(b, second, True)
            print("Relay loss withdrew standby and preserved device registration.", flush=True)
    offline(agent, material / "agent2")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--relay", type=Path, required=True)
    parser.add_argument("--agent", type=Path, default=Path("target/debug/dn7-agent-local"))
    parser.add_argument("--issuer", type=Path, default=Path("target/debug/examples/provision"))
    parser.add_argument("--placement", action="store_true",
                        help="mix a placement-aware Agent with a legacy Agent")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="dn7-standby-") as work:
        exercise(
            args.server.resolve(), args.relay.resolve(),
            args.agent.resolve(), args.issuer.resolve(), Path(work), args.placement,
        )


if __name__ == "__main__":
    try:
        main()
    except CheckFailed as exc:
        print(f"Standby integration failed at {exc}", file=sys.stderr)
        sys.exit(1)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        print(f"Standby integration failed with {type(exc).__name__}", file=sys.stderr)
        sys.exit(1)
