#!/usr/bin/env python3
import argparse
import json
import mmap
import re
import struct
import zlib
from pathlib import Path

MAX_CONTAINER = 16 << 20
MAX_STAGE = 8 << 20
DEAD = 0xDEADBEEFDEADBEEF


def u32(data, at):
    return struct.unpack_from("<I", data, at)[0]


def u64(data, at):
    return struct.unpack_from("<Q", data, at)[0]


def span(data, at, size):
    if at < 0 or size < 0 or at + size > len(data):
        raise ValueError("range outside record")
    return data[at:at + size]


def shader_payloads(container):
    count = u32(container, 28)
    if not 0 < count <= 64 or 32 + 4 * count > len(container):
        return
    for i in range(count):
        off = u32(container, 32 + i * 4)
        if off < 32 + 4 * count or off + 8 > len(container):
            return
        if container[off:off + 4] != b"DXIL":
            continue
        p = span(container, off + 8, u32(container, off + 4))
        if p[24:28] != b"XDAT":
            continue
        count = u32(p, 28)
        if not 0 < count <= 64 or 36 + 12 * count > len(p):
            return
        for n in range(count):
            kind, offset, size = struct.unpack_from("<III", p, 36 + 12 * n)
            if kind not in (12, 13):
                continue
            f = span(p, offset, size)
            if kind == 13:
                if f[:4] != b"XBCH" or u32(f, 4) != 3:
                    continue
                raw = u32(f, 16)
                if not 0 < raw <= MAX_STAGE:
                    continue
                stream = zlib.decompressobj()
                f = stream.decompress(f[24:], raw + 1)
                if len(f) != raw or not stream.eof:
                    continue
            if f[:4] != b"FSSM" or len(f) < 120:
                continue
            for slot in range(12):
                at = u64(f, 24 + slot * 8)
                if at == DEAD or at < 104 or at + 32 > len(f):
                    continue
                off, size = struct.unpack_from("<QQ", f, at + 16)
                if 0 < size <= MAX_STAGE and size % 4 == 0:
                    yield slot, span(f, off + 16, size)


def fnv(data):
    h = 0xCBF29CE484222325
    for b in data:
        h = ((h ^ b) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def scan(path, wanted):
    with path.open("rb") as f:
        if path.stat().st_size == 0:
            return
        with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
            pos = 0
            while (at := data.find(b"DXBC", pos)) >= 0:
                pos = at + 4
                if at + 32 > len(data):
                    break
                version, size, count = struct.unpack_from("<III", data, at + 20)
                if version != 1 or not 0 < count <= 64 or not 32 + 4 * count <= size <= MAX_CONTAINER or at + size > len(data):
                    continue
                c = data[at:at + size]
                full = fnv(c)
                if full in wanted:
                    yield {"file": str(path), "offset": at, "size": size, "kind": "DXBC", "hash": f"{full:016x}"}
                try:
                    for slot, isa in shader_payloads(c):
                        h = fnv(isa)
                        if h in wanted:
                            yield {"file": str(path), "offset": at, "size": len(isa), "kind": "FSSM_ISA", "slot": slot, "hash": f"{h:016x}"}
                except (ValueError, struct.error, zlib.error):
                    continue


def failed_hashes(path):
    with path.open(encoding="utf-8", errors="replace") as log:
        return {
            int(h, 16)
            for line in log if " is not run:" in line or " is not drawn:" in line
            for h in re.findall(r"\bcode ([0-9a-f]{16})\b", line, re.I)
        }


def extract(record, directory):
    path = Path(record["file"])
    with path.open("rb") as f:
        f.seek(record["offset"])
        header = f.read(32)
        f.seek(record["offset"])
        container = f.read(u32(header, 24))
    if record["kind"] == "DXBC":
        content = container
        suffix = ".dxbc"
    else:
        content = next(isa for slot, isa in shader_payloads(container)
                       if slot == record["slot"] and fnv(isa) == int(record["hash"], 16))
        suffix = ".isa"
    if len(content) != record["size"] or f"{fnv(content):016x}" != record["hash"]:
        raise ValueError(f"source changed: {path}")
    destination = directory / (record["hash"] + suffix)
    try:
        with destination.open("xb") as f:
            f.write(content)
    except FileExistsError:
        if destination.read_bytes() != content:
            raise


def main():
    parser = argparse.ArgumentParser(description="Find known FNV-1a shader hashes in embedded DXBC containers and Xbox FSSM stages.")
    parser.add_argument("--hash", action="append", default=[], type=lambda s: int(s, 16))
    parser.add_argument("--log", action="append", default=[], type=Path)
    parser.add_argument("--extract-dir", type=Path)
    parser.add_argument("files", nargs="+", type=Path)
    args = parser.parse_args()
    if not args.hash and not args.log:
        parser.error("supply --hash or --log")
    wanted = set(args.hash)
    for path in args.log:
        wanted.update(failed_hashes(path))
    if args.extract_dir:
        args.extract_dir.mkdir(parents=True, exist_ok=True)
    for path in args.files:
        for record in scan(path, wanted):
            if args.extract_dir:
                extract(record, args.extract_dir)
            print(json.dumps(record), flush=True)


if __name__ == "__main__":
    main()
