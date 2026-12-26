"""Check the linked Agent without executing it or relying on section names."""
import argparse
import hashlib
from pathlib import Path
import struct


MACHINES = {"x86_64-unknown-linux-musl": 62, "aarch64-unknown-linux-musl": 183}
HEADER = struct.Struct("<16sHHIQQQIHHHHHH")
SEGMENT = struct.Struct("<IIQQQQQQ")
DYNAMIC = struct.Struct("<QQ")
PT_LOAD, PT_DYNAMIC, PT_INTERP = 1, 2, 3
DT_NULL, DT_NEEDED = 0, 1


def verify(target, image):
    if len(image) < HEADER.size:
        raise ValueError("truncated ELF header")
    ident, kind, machine, version, entry, start, _, _, size, step, count, *_ = HEADER.unpack_from(image)
    if ident[:7] != b"\x7fELF\x02\x01\x01" or version != 1 or size != HEADER.size:
        raise ValueError("expected little-endian ELF64")
    if kind not in (2, 3) or machine != MACHINES[target] or not entry:
        raise ValueError(f"expected executable or PIE for {target}")
    end = start + count * step
    if step != SEGMENT.size or start < size or end > len(image) or not 0 < count < 65535:
        raise ValueError("invalid program headers")

    executable = False
    for pos in range(start, end, step):
        tag, flags, offset, addr, _, length, mem, _ = SEGMENT.unpack_from(image, pos)
        if offset + length > len(image):
            raise ValueError("truncated ELF segment")
        if tag == PT_INTERP:
            raise ValueError("external ELF interpreter (PT_INTERP)")
        if tag == PT_LOAD:
            if length > mem:
                raise ValueError("invalid load segment")
            if flags & 1 and addr <= entry < addr + length:
                executable = True
        if tag == PT_DYNAMIC:
            # A static PIE can contain relocation metadata without any imports.
            if length % DYNAMIC.size:
                raise ValueError("truncated dynamic entry")
            for index in range(offset, offset + length, DYNAMIC.size):
                key, _ = DYNAMIC.unpack_from(image, index)
                if key == DT_NEEDED:
                    raise ValueError("dynamic library dependency (DT_NEEDED)")
                if key == DT_NULL:
                    break
            else:
                raise ValueError("unterminated dynamic table")
    if not executable:
        raise ValueError("entry point outside executable file data")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=MACHINES)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    data = args.binary.read_bytes()
    try:
        verify(args.target, data)
    except ValueError as error:
        parser.error(str(error))
    print(f"{args.target} static ELF64, {len(data)} bytes, SHA-256 {hashlib.sha256(data).hexdigest()}")
