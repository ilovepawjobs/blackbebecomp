import argparse
import hashlib
import json
import mmap
import struct
import tempfile
import zlib
from pathlib import Path

from embedded_shader_lookup import failed_hashes, fnv


def expand(data, output, limit=1 << 30):
    position = 0
    written = 0
    chunks = 0
    digest = hashlib.sha256()
    while position < len(data):
        source = data[position:position + 131072]
        stream = zlib.decompressobj()
        block = stream.decompress(source, 65537)
        if not stream.eof or stream.unconsumed_tail or not 0 < len(block) <= 65536:
            raise ValueError(f"invalid compressed chunk at {position:#x}")
        end = position + len(source) - len(stream.unused_data)
        following = (end + 15) & ~15
        if following > len(data) or any(data[end:following]):
            raise ValueError(f"invalid chunk padding at {end:#x}")
        if following < len(data) and len(block) != 65536:
            raise ValueError("short nonfinal compressed chunk")
        written += len(block)
        if written > limit:
            raise ValueError("expanded cache exceeds size limit")
        output.write(block)
        digest.update(block)
        chunks += 1
        position = following
    return {"chunks": chunks, "bytes": written, "sha256": digest.hexdigest()}


class Cache:
    def __init__(self, data):
        self.data = data
        if len(data) < 128 or struct.unpack_from("<I", data)[0] != 0x09005350:
            raise ValueError("unsupported pipeline cache header")
        counts = struct.unpack_from("<6I", data, 80)
        self.counts = dict(zip(("graphics", "compute", "metadata_spans", "isa_spans", "metadata_bytes", "isa_bytes"), counts))
        graphics, compute, metadata, isa, metadata_bytes, isa_bytes = counts
        self.compute = 128 + graphics * 112
        self.metadata = self.compute + compute * 24
        self.isa = self.metadata + metadata * 8
        self.metadata_base = self.isa + isa * 8
        self.isa_base = self.metadata_base + metadata_bytes
        if self.isa_base + isa_bytes != len(data):
            raise ValueError("pipeline cache region sizes do not match file")
        for table, count, size in ((self.metadata, metadata, metadata_bytes), (self.isa, isa, isa_bytes)):
            for index in range(count):
                offset, length = struct.unpack_from("<II", data, table + 8 * index)
                if offset + length > size:
                    raise ValueError(f"blob span {index} exceeds its pool")
        for index in range(compute):
            fields = struct.unpack_from("<4I", data, self.compute + 24 * index + 8)
            for field, count in zip(fields, (metadata, metadata, isa, metadata)):
                if field != 0xFFFFFFFF and field >= count:
                    raise ValueError(f"compute record {index} has an invalid blob index")

    def blob(self, index, isa=False):
        if index == 0xFFFFFFFF:
            return b"", None
        table, base = (self.isa, self.isa_base) if isa else (self.metadata, self.metadata_base)
        count = self.counts["isa_spans" if isa else "metadata_spans"]
        if not 0 <= index < count:
            raise ValueError("blob index outside table")
        offset, size = struct.unpack_from("<II", self.data, table + 8 * index)
        return self.data[base + offset:base + offset + size], base + offset

    def records(self, wanted=None):
        for index in range(self.counts["compute"]):
            identity, packet, metadata, isa, shader_metadata = struct.unpack_from("<Q4I", self.data, self.compute + index * 24)
            code, at = self.blob(isa, True)
            value = fnv(code)
            if wanted is not None and value not in wanted:
                continue
            row = {"record": index, "stored_identity": f"{identity:016x}", "hash": f"{value:016x}", "isa_at": at, "isa_bytes": len(code), "sha256": hashlib.sha256(code).hexdigest(), "indices": [packet, metadata, isa, shader_metadata]}
            for name, field in (("packet", packet), ("pso_meta", metadata), ("shader_meta", shader_metadata)):
                content, _ = self.blob(field)
                row[name + "_bytes"] = len(content)
            yield row

    def extract(self, row, directory):
        packet, metadata, isa, shader_metadata = row["indices"]
        code, _ = self.blob(isa, True)
        if f"{fnv(code):016x}" != row["hash"] or hashlib.sha256(code).hexdigest() != row["sha256"]:
            raise ValueError("shader identity does not match cache")
        for suffix, content in (("isa", code), ("packet", self.blob(packet)[0]), ("pso_meta", self.blob(metadata)[0]), ("shader_meta", self.blob(shader_metadata)[0])):
            path = directory / (row["hash"] + "." + suffix)
            try:
                with path.open("xb") as output:
                    output.write(content)
            except FileExistsError:
                if path.read_bytes() != content:
                    raise ValueError(f"different bytes already exist: {path}")


def main():
    parser = argparse.ArgumentParser(description="Resolve compute shader hashes through a version-9 pipeline cache's span tables.")
    parser.add_argument("file", type=Path)
    parser.add_argument("--offset", type=lambda value: int(value, 0))
    parser.add_argument("--length", type=lambda value: int(value, 0))
    parser.add_argument("--hash", action="append", default=[], type=lambda value: int(value, 16))
    parser.add_argument("--log", action="append", default=[], type=Path)
    parser.add_argument("--all", action="store_true")
    parser.add_argument("--extract-dir", type=Path)
    args = parser.parse_args()
    if (args.offset is None) != (args.length is None):
        parser.error("--offset and --length must be supplied together for compressed input")
    wanted = set(args.hash)
    for path in args.log:
        wanted.update(failed_hashes(path))
    if not wanted and not args.all:
        parser.error("supply --hash, --log or --all")
    if args.extract_dir:
        args.extract_dir.mkdir(parents=True, exist_ok=True)
    with args.file.open("rb") as source, tempfile.TemporaryFile() as temporary:
        if source.seek(0, 2) == 0:
            parser.error("empty input")
        with mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ) as data:
            compressed = None
            if args.offset is not None:
                if args.offset < 0 or args.length <= 0 or args.offset + args.length > len(data):
                    parser.error("compressed span is outside input")
                view = memoryview(data)[args.offset:args.offset + args.length]
                try:
                    compressed = expand(view, temporary)
                finally:
                    view.release()
                temporary.flush()
                decoded = mmap.mmap(temporary.fileno(), 0, access=mmap.ACCESS_READ)
            else:
                decoded = data
            try:
                cache = Cache(decoded)
                rows = list(cache.records(None if args.all else wanted))
                if args.extract_dir:
                    for row in rows:
                        cache.extract(row, args.extract_dir)
                found = {int(row["hash"], 16) for row in rows}
                print(json.dumps({"file": str(args.file), "compressed": compressed, "counts": cache.counts, "records": rows, "missing": [f"{value:016x}" for value in sorted(wanted - found)]}, indent=2))
            finally:
                if decoded is not data:
                    decoded.close()


if __name__ == "__main__":
    main()
