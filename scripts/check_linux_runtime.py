"""Check one trusted, already built diagnostic ELF on a matching Linux host."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

from check_linux_elf import MACHINES, verify


def release_text():
    try:
        return Path("/etc/os-release").read_text(encoding="utf-8")
    except FileNotFoundError:
        return Path("/usr/lib/os-release").read_text(encoding="utf-8")


def userspace():
    # Never source a shell file or infer an exact distribution from ID_LIKE.
    fields = {}
    for line in release_text().splitlines():
        key, _, value = line.partition("=")
        if key not in {"ID", "NAME", "VERSION_ID"}:
            continue
        if key in fields:
            raise ValueError("duplicate os-release field")
        if len(value) >= 2 and value[0] in "\"'" and value[-1] == value[0]:
            value = value[1:-1]
        fields[key] = value
    system = fields.get("ID", "")
    if system == "centos":
        system = {"CentOS Linux": "centos", "CentOS Stream": "centos-stream"}.get(
            fields.get("NAME"), "")
    parts = [system]
    if "VERSION_ID" in fields:
        parts.append(fields["VERSION_ID"])
    if not all(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}", item) for item in parts):
        raise ValueError("missing or ambiguous Linux userspace identity")
    return ":".join(parts)


def counter(value):
    if not isinstance(value, str) or not re.fullmatch(r"0|[1-9][0-9]{0,19}", value):
        raise ValueError("expected a decimal counter string")
    number = int(value)
    if number >= 2**64:
        raise ValueError("counter out of range")
    return number


def validate_report(report):
    if not isinstance(report, dict):
        raise ValueError("missing host report")
    elapsed = report.get("elapsed_ms")
    cpu = report.get("cpu_busy_bp", 0)
    if type(elapsed) is not int or not 1000 <= elapsed <= 15_000:
        raise ValueError("invalid sampling interval")
    if type(cpu) is not int or not 0 <= cpu <= 10_000:
        raise ValueError("invalid CPU observation")
    for key in ("memory", "root_filesystem", "network"):
        if not isinstance(report.get(key), dict):
            raise ValueError(f"missing {key} observations")
    for key in ("memory", "root_filesystem"):
        block = report[key]
        total = counter(block.get("total_bytes"))
        available = counter(block.get("available_bytes"))
        used = counter(block.get("used_bytes")) if key == "root_filesystem" else 0
        if not total or used + available > total:
            raise ValueError(f"invalid {key} capacity")
    network = report["network"]
    for key in ("received_bytes", "sent_bytes"):
        counter(network.get(key))
    for key in ("receive_bps", "send_bps"):
        if key in network:
            counter(network[key])


def command(binary, flag):
    process = subprocess.run(
        [binary, flag], env={"PATH": "/nonexistent"}, stdin=subprocess.DEVNULL,
        capture_output=True, timeout=15,
    )
    if process.returncode or process.stderr or not 0 < len(process.stdout) <= 16_384:
        raise ValueError(f"unexpected diagnostic result for {flag}")
    return process.stdout.decode("utf-8")


def check(target, binary, digest, expected=None):
    host = os.uname()
    if (host.sysname != "Linux" or target not in MACHINES
            or target != f"{host.machine}-unknown-linux-musl"):
        raise ValueError("expected native Linux host matching the target")
    kernel = re.match(r"[0-9]+\.[0-9]+(?:\.[0-9]+)?", host.release)
    system = userspace()
    if not kernel or (expected is not None and expected != system):
        raise ValueError("unknown kernel or unexpected distribution/version")
    binary = binary.resolve(strict=True)
    image = binary.read_bytes()
    if hashlib.sha256(image).hexdigest() != digest:
        raise ValueError("unexpected SHA-256 before execution")
    verify(target, image)

    help_text = command(binary, "--help")
    short = command(binary, "--version")
    full = command(binary, "version")
    match = re.fullmatch(
        r"dn7-agent ([0-9]+\.[0-9]+\.[0-9]+[a-zA-Z0-9.+-]*) \(build ([0-9]+)\)\n", full)
    if (not match or short != f"dn7-agent {match[1]}\n"
            or not all(part in help_text for part in ("dn7-agent", "inspect", "version"))):
        raise ValueError("inconsistent diagnostic identity")
    build = counter(match[2])
    validate_report(json.loads(command(binary, "inspect")))
    if hashlib.sha256(binary.read_bytes()).hexdigest() != digest:
        raise ValueError("SHA-256 changed during execution")
    return {
        "target": target, "userspace": system, "kernel": kernel[0],
        "version": match[1], "build": build, "sha256": digest,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=MACHINES)
    parser.add_argument("binary", type=Path)
    parser.add_argument("sha256", help="expected hash from this architecture's trusted build")
    parser.add_argument("--expect-os", help="exact ID:VERSION_ID, or ID if no version is present")
    args = parser.parse_args()
    try:
        print(json.dumps(check(args.target, args.binary, args.sha256, args.expect_os)))
    except (ValueError, OSError, subprocess.TimeoutExpired) as error:
        parser.error(str(error))
