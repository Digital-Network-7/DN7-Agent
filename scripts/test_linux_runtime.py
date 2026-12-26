"""Offline checks for matrix attribution. No fixture is run as a program."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import check_linux_runtime as runtime
from test_linux_elf import AMD64, ARM64, image


def sample():
    return {
        "elapsed_ms": 1001,
        "memory": {"total_bytes": "1024", "available_bytes": "128"},
        "root_filesystem": {"total_bytes": "128", "used_bytes": "80", "available_bytes": "32"},
        "network": {"received_bytes": "0", "sent_bytes": "12345678901234567890"},
    }


class Metadata(unittest.TestCase):
    def test_use_vendor_file_only_when_local_metadata_is_absent(self):
        with patch.object(Path, "read_text", autospec=True) as read:
            read.side_effect = [FileNotFoundError(), 'ID=arch']
            self.assertEqual(runtime.userspace(), "arch")
            self.assertEqual([item.args[0] for item in read.call_args_list],
                             [Path("/etc/os-release"), Path("/usr/lib/os-release")])
            read.side_effect = PermissionError()
            with self.assertRaises(PermissionError):
                runtime.userspace()


class Matrix(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.binary = Path(work.name).resolve() / "dn7-agent"
        self.outputs = {
            "--help": b"Usage: dn7-agent inspect | version | --version | --help\n",
            "--version": b"dn7-agent 1.2.3\n",
            "version": b"dn7-agent 1.2.3 (build 7)\n",
            "inspect": json.dumps(sample()).encode(),
        }
        self.host = self.replace(os, "uname")
        self.release = self.replace(runtime, "release_text")
        self.execute = self.replace(subprocess, "run", side_effect=self.invoke)
        self.configure(AMD64, image(), 'ID=ubuntu\nVERSION_ID="24.04"\nID_LIKE=debian')

    def replace(self, module, name, **options):
        change = patch.object(module, name, **options)
        self.addCleanup(change.stop)
        return change.start()

    def configure(self, target, data, release):
        self.host.return_value = os.uname_result((
            "Linux", "private-name", "6.8.0-private", "", target.split("-")[0]))
        self.release.return_value = release
        self.binary.write_bytes(data)
        self.digest = hashlib.sha256(data).hexdigest()

    def invoke(self, args, **options):
        self.assertEqual(Path(args[0]), self.binary)
        self.assertEqual(options["env"], {"PATH": "/nonexistent"})
        self.assertEqual(options["stdin"], subprocess.DEVNULL)
        self.assertTrue(0 < options["timeout"] <= 15)
        self.assertFalse(options.get("shell"))
        return subprocess.CompletedProcess(args, 0, self.outputs[args[1]], b"")

    def test_native_matrix_records_only_the_matching_build_and_host(self):
        for target, cpu in [(AMD64, 62), (ARM64, 183)]:
            for userspace, release in [
                ("ubuntu:24.04", 'ID=ubuntu\nVERSION_ID="24.04"'),
                ("debian:12", "ID=debian\nVERSION_ID=12"),
                ("alpine:3.22.0", "ID=alpine\nVERSION_ID='3.22.0'"),
                ("centos:7", 'NAME="CentOS Linux"\nID=centos\nVERSION_ID=7'),
                ("centos-stream:9", 'NAME="CentOS Stream"\nID=centos\nVERSION_ID=9'),
                ("rocky:9.5", 'ID="rocky"\nVERSION_ID="9.5"\nID_LIKE="rhel centos fedora"'),
                ("almalinux:9.5", "ID=almalinux\nVERSION_ID=9.5"),
                ("rhel:9.5", "ID=rhel\nVERSION_ID=9.5"),
                ("fedora:41", "ID=fedora\nVERSION_ID=41"),
                ("arch", "ID=arch"),
                ("opensuse-leap:15.6", "ID=opensuse-leap\nVERSION_ID=15.6"),
                ("openEuler:22.03", 'ID="openEuler"\nVERSION_ID="22.03"'),
                ("alinux:3", 'ID=alinux\nVERSION_ID="3"'),
            ]:
                with self.subTest(target=target, userspace=userspace):
                    self.configure(target, image(machine=cpu), release)
                    self.execute.reset_mock()
                    result = runtime.check(target, self.binary, self.digest, userspace)
                    self.assertEqual(result, {
                        "target": target, "userspace": userspace, "kernel": "6.8.0",
                        "sha256": self.digest, "version": "1.2.3", "build": 7,
                    })
                    self.assertCountEqual(
                        [call.args[0][1] for call in self.execute.call_args_list], self.outputs)

    def test_wrong_host_identity_or_image_fails_before_execution(self):
        for wrong in ["ubuntu:22.04", "debian:24.04", "ubuntu", "Ubuntu:24.04"]:
            with self.assertRaises(ValueError):
                runtime.check(AMD64, self.binary, self.digest, wrong)
        with self.assertRaises(ValueError):
            runtime.check(ARM64, self.binary, self.digest)
        with self.assertRaises(ValueError):
            runtime.check(AMD64, self.binary, "0" * 64)
        self.release.return_value = 'NAME="CentOS Stream"\nID=centos\nVERSION_ID=8'
        with self.assertRaises(ValueError):
            runtime.check(AMD64, self.binary, self.digest, "centos:8")
        for bad in [image(machine=183), image(extra=3), image(extra=2, tags=(1, 0))]:
            self.configure(AMD64, bad, "ID=arch")
            with self.assertRaises(ValueError):
                runtime.check(AMD64, self.binary, self.digest)
        for release in ["", "ID_LIKE=ubuntu", "ID=arch\nID=ubuntu", "ID=centos",
                        'ID="$(hostname)"', "ID=arch\nVERSION_ID=1/2"]:
            self.configure(AMD64, image(), release)
            with self.assertRaises(ValueError):
                runtime.check(AMD64, self.binary, self.digest)
        self.host.return_value = os.uname_result(("Darwin", "", "25.0.0", "", "x86_64"))
        self.release.return_value = "ID=arch"
        with self.assertRaises(ValueError):
            runtime.check(AMD64, self.binary, self.digest)
        self.execute.assert_not_called()

    def test_invalid_report_is_rejected_during_the_smoke_run(self):
        for data in (b"", b"[]", b"{}", b"hello", b" " * 16_385 + json.dumps(sample()).encode()):
            self.outputs["inspect"] = data
            with self.assertRaises(ValueError):
                runtime.check(AMD64, self.binary, self.digest)

    def test_exit_errors_timeout_mutation_and_inconsistent_versions_fail(self):
        for exit_code, error in [(1, b""), (0, b"secret")]:
            self.execute.side_effect = lambda *a, **kw: subprocess.CompletedProcess(
                [], exit_code, self.outputs["--help"], error)
            with self.assertRaises(ValueError):
                runtime.check(AMD64, self.binary, self.digest)
        self.execute.side_effect = subprocess.TimeoutExpired([], 15)
        with self.assertRaises(subprocess.TimeoutExpired):
            runtime.check(AMD64, self.binary, self.digest)
        self.execute.side_effect = self.invoke
        self.outputs["version"] = b"dn7-agent 1.2.4 (build 7)\n"
        with self.assertRaises(ValueError):
            runtime.check(AMD64, self.binary, self.digest)
        self.outputs["version"] = b"dn7-agent 1.2.3 (build 7)\n"

        def mutate(*args, **kwargs):
            self.binary.write_bytes(b"changed")
            return self.invoke(*args, **kwargs)

        self.execute.side_effect = mutate
        with self.assertRaises(ValueError):
            runtime.check(AMD64, self.binary, self.digest)

    def test_optional_counters_can_be_missing_but_required_values_must_be_valid(self):
        report = sample()
        report["cpu_busy_bp"] = 10_000
        report["network"]["receive_bps"] = "0"
        runtime.validate_report(report)
        for key, value in [
            ("elapsed_ms", 999), ("cpu_busy_bp", True), ("cpu_busy_bp", 10001),
            ("network", {}), ("network", {**report["network"], "sent_bytes": 5}),
            ("network", {**report["network"], "receive_bps": str(2**64)}),
            ("memory", {"total_bytes": "1", "available_bytes": "2"}),
            ("root_filesystem", {**report["root_filesystem"], "used_bytes": "127"}),
        ]:
            with self.subTest(field=key), self.assertRaises(ValueError):
                runtime.validate_report({**report, key: value})


if __name__ == "__main__":
    unittest.main()
