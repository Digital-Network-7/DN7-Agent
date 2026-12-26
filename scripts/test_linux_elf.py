"""Small in-memory fixtures. None of these images is ever executed."""
import struct
import unittest

from check_linux_elf import verify


AMD64 = "x86_64-unknown-linux-musl"
ARM64 = "aarch64-unknown-linux-musl"


def image(machine=62, kind=2, extra=0, tags=()):
    # One executable PT_LOAD covering the file and one optional segment.
    body = b"".join(struct.pack("<QQ", tag, 0) for tag in tags)
    header = struct.pack(
        "<16sHHIQQQIHHHHHH", b"\x7fELF\x02\x01\x01", kind, machine,
        1, 0x400000, 64, 0, 0, 64, 56, 2, 0, 0, 0,
    )
    size = 176 + len(body)
    load = struct.pack("<IIQQQQQQ", 1, 5, 0, 0x400000, 0, size, size, 4096)
    other = struct.pack("<IIQQQQQQ", extra, 4, 176, 0, 0, len(body), len(body), 8)
    return header + load + other + body


class LinuxElf(unittest.TestCase):
    def test_static_and_static_pie(self):
        verify(AMD64, image())
        verify(ARM64, image(machine=183, kind=3, extra=2, tags=(7, 8, 0)))

    def test_entry_must_point_into_executable_file_data(self):
        for offset, field, value in ((24, "<Q", 0), (24, "<Q", 0x400100), (68, "<I", 4)):
            raw = bytearray(image())
            struct.pack_into(field, raw, offset, value)
            with self.assertRaises(ValueError):
                verify(AMD64, raw)

    def test_reject_wrong_machine_headers_and_dependencies(self):
        for bad in (
            image(machine=183), image(kind=1), image()[:20], image()[:-1],
            image().replace(b"ELF", b"BAD"), image()[:4] + b"\x01" + image()[5:],
            image()[:5] + b"\x02" + image()[6:],
            image(extra=3),                           # PT_INTERP
            image(extra=2, tags=(7, 1, 0)),          # DT_NEEDED
            image(extra=2, tags=(7,)),               # Missing DT_NULL
            image(extra=2, tags=(7, 0))[:-1],
        ):
            with self.subTest(header=bad[:24]):
                with self.assertRaises(ValueError):
                    verify(AMD64, bad)


if __name__ == "__main__":
    unittest.main()
