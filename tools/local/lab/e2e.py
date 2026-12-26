"""Exercise two real binaries using only disposable accounts and loopback sockets."""

import argparse
import contextlib
import http.client
import json
import os
from pathlib import Path
import secrets
import select
import socket
import subprocess
import sys
import tempfile
import time
import uuid


ORIGIN = "http://localhost:5173"
LOOPBACK = "127.0.0.1"


class CheckFailed(Exception):
    """Only fixed diagnostic strings may be printed."""


def check(condition, label):
    if not condition:
        raise CheckFailed(label)


def unused_port(port=0):
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        # Match the Rust TCP listeners on fixed ports. An earlier test may
        # have finished while its last connection is still in TIME_WAIT.
        # listen() also checks exclusivity when bind() alone would succeed.
        if port:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind((LOOPBACK, port))
        sock.listen(1)
        return sock.getsockname()[1]


@contextlib.contextmanager
def process(args, *, operator=False, notices=False):
    child = subprocess.Popen(
        args,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE if operator else subprocess.DEVNULL,
        stderr=subprocess.PIPE if notices else subprocess.DEVNULL,
        bufsize=0,
    )
    try:
        yield child
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=5)
        for stream in (child.stdout, child.stderr):
            if stream is not None:
                stream.close()


def line(stream, label, seconds=10):
    deadline = time.monotonic() + seconds
    data = bytearray()
    while len(data) < 4096:
        remaining = deadline - time.monotonic()
        check(remaining > 0 and select.select([stream], [], [], remaining)[0], label)
        value = os.read(stream.fileno(), 1)
        check(value, label)
        if value == b"\n":
            return data.decode("utf-8")
        data.extend(value)
    raise CheckFailed(label)


class Owner:
    def __init__(self, port):
        self.port = port
        self.headers = {"Origin": ORIGIN, "Content-Type": "application/json"}
        status, data, cookie = self.request(
            "auth/register",
            {
                "email": f"lab-{uuid.uuid4()}@example.invalid",
                "password": secrets.token_urlsafe(30),
            },
        )
        check(status == 201 and cookie and data.get("csrf_token"), "test registration")
        self.headers.update(
            {"Cookie": cookie.split(";", 1)[0], "X-CSRF-Token": data["csrf_token"]}
        )

    def request(self, path, payload=None, *, method=None, revision=None):
        conn = http.client.HTTPConnection(LOOPBACK, self.port, timeout=5)
        try:
            body = None if payload is None else json.dumps(payload)
            headers = self.headers.copy()
            if revision is not None:
                headers["If-Match"] = f'"{revision}"'
            verb = method or ("GET" if body is None else "POST")
            conn.request(verb, "/api/v1/" + path, body, headers)
            response = conn.getresponse()
            data = json.loads(response.read(65537))
            return response.status, data, response.getheader("Set-Cookie")
        finally:
            conn.close()

    def operation(self, path, kind, payload, result, *, reject=False):
        request_id = str(uuid.uuid4())
        status, data, _ = self.request(
            "agent/" + path,
            {"v": 1, "type": kind, "request_id": request_id, "payload": payload},
        )
        if reject:
            check(status in (403, 409), "expected rejection of " + kind)
            result = "owner.error"
        else:
            check(200 <= status < 300, f"{kind} HTTP {status}")
        check(
            data.get("v") == 1
            and data.get("type") == result
            and data.get("request_id") == request_id,
            "owner reply correlation for " + kind,
        )
        return data["payload"]

    def devices(self):
        status, result, _ = self.request("agent/devices")
        check(status == 200 and result.get("enabled") is True, "list Agent devices")
        return result["items"]


def wait_http(server, port):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        check(server.poll() is None, "Server startup failed")
        try:
            with socket.create_connection((LOOPBACK, port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.05)
    raise CheckFailed("Server startup deadline")


def pair(agent, directory, owner, other):
    name = "DN7 local test 设备"
    args = [agent, "pair", directory, name, "--operator-pipe"]
    with process(args, operator=True) as child:
        shown = json.loads(line(child.stdout, "local pairing prompt"))
        check(shown["device_name"] == name and len(shown["code"]) == 8, "pairing prompt")
        preview = owner.operation(
            "pairing/preview", "pairing.preview", {"code": shown["code"]}, "pairing.previewed"
        )
        check(
            shown["pairing_id"] == preview["pairing_id"]
            and preview["device_name"] == name
            and "code" not in preview
            and "replace" not in preview,
            "compare operator preview",
        )
        confirmation = {
            "pairing_id": shown["pairing_id"],
            "preview_id": preview["preview_id"],
            "confirm": True,
        }
        args = ("pairing/confirm", "pairing.confirm", confirmation, "pairing.confirmed")
        other.operation(*args, reject=True)
        check(owner.devices() == [] and other.devices() == [], "unconfirmed enrollment visible")
        confirmed = owner.operation(*args)
        check(confirmed["pairing_id"] == shown["pairing_id"], "confirmed pairing ID")
        check(child.wait(timeout=10) == 0, "pair command completion")
        local = json.loads((directory / "local.json").read_bytes())
        saved = json.loads((directory / "binding.json").read_bytes())
        check(
            saved == {"installation_id": local["installation_id"], "binding": confirmed["binding"]}
            and not (directory / "retired").exists(),
            "durable Agent binding",
        )
        owner.operation(*args, reject=True)
        return confirmed["binding"]


def verify_device(owner, binding, online, expect_metrics=False):
    items = owner.devices()
    check(len(items) == 1, "one device")
    item = items[0]
    check(all(item.get(k) == v for k, v in binding.items()), "device identity")
    check(item.get("online") is online, "device presence")
    check(("metrics" in item) == expect_metrics, "metrics visibility")


def exercise(server_path, agent, issuer, work):
    unused_port(18444)
    port = unused_port()
    fixture = work / "fixture"
    subprocess.run([issuer, fixture], check=True, stdout=subprocess.DEVNULL, timeout=10)
    directory = fixture / "agent"
    data = work / "data"
    data.mkdir(mode=0o700)
    args = [
        server_path, "--data-dir", data, "--listen", f"{LOOPBACK}:{port}",
        "--origin", ORIGIN, "--agent-dir", fixture / "server",
    ]
    with process(args) as server:
        wait_http(server, port)
        owner, other = Owner(port), Owner(port)
        check(owner.devices() == [], "initial inventory")
        with process([agent, "run", directory]) as missing:
            check(missing.wait(timeout=5) != 0, "unpaired credentials accepted")
        binding = pair(agent, directory, owner, other)
        verify_device(owner, binding, False)
        check(other.devices() == [], "owner separation")
        print("Owner confirmation, account isolation and replay checks passed.", flush=True)
        metrics = sys.platform.startswith("linux")
        command = [agent, "run", directory] + (["--metrics"] if metrics else [])
        with process(command, notices=True) as live:
            check(line(live.stderr, "registration") == "Registered.", "registration notice")
            verify_device(owner, binding, True)
            check(
                line(live.stderr, "heartbeat", 45) == "Heartbeat acknowledged.",
                "heartbeat notice",
            )
            verify_device(owner, binding, True, metrics)
            action = ("revoke", "agent.revoke", binding, "agent.revoke_confirmed")
            other.operation(*action, reject=True)
            verify_device(owner, binding, True, metrics)
            check(owner.operation(*action) == binding, "revoke reply")
            check(live.wait(timeout=10) != 0 and (directory / "retired").exists(), "live revoke")
        check(owner.devices() == [], "revoked binding retained")
        with process(command) as stale:
            check(stale.wait(timeout=5) != 0, "retired Agent restart")
    print("Registration, heartbeat, owner revocation and restart checks passed.", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--agent", type=Path, default=Path("target/debug/dn7-agent-local"))
    parser.add_argument("--issuer", type=Path, default=Path("target/debug/examples/provision"))
    paths = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="dn7-agent-process-") as work:
        exercise(paths.server.resolve(), paths.agent.resolve(), paths.issuer.resolve(), Path(work))


if __name__ == "__main__":
    try:
        main()
    except CheckFailed as exc:
        print(f"Local integration failed at {exc}", file=sys.stderr)
        sys.exit(1)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        print(f"Local integration failed with {type(exc).__name__}", file=sys.stderr)
        sys.exit(1)
