import io
import struct
import tempfile
import unittest
import zlib
from pathlib import Path

from embedded_shader_lookup import fnv
from pipeline_cache import Cache, expand


def fixture(graphics=0):
    packet = struct.pack("<7I", 0x4005CF00, 0x6C090102, 0, 0x10020, 0x100001, 0, 0)
    metadata = b"pipeline metadata"
    shader_metadata = b"shader metadata"
    code = bytes.fromhex("000081bf")
    blobs = packet + metadata + shader_metadata
    header = bytearray(128)
    struct.pack_into("<I", header, 0, 0x09005350)
    struct.pack_into("<6I", header, 80, graphics, 1, 3, 1, len(blobs), len(code))
    row = struct.pack("<Q4I", 0x1234, 0, 1, 0, 2)
    spans = struct.pack("<6I", 0, len(packet), len(packet), len(metadata), len(packet) + len(metadata), len(shader_metadata))
    return bytes(header) + bytes(graphics * 112) + row + spans + struct.pack("<2I", 0, len(code)) + blobs + code


def compressed(data):
    output = bytearray()
    for offset in range(0, len(data), 65536):
        output.extend(zlib.compress(data[offset:offset + 65536]))
        output.extend(bytes((-len(output)) % 16))
    return bytes(output)


class CacheTests(unittest.TestCase):
    def test_compressed_multichunk_cache_resolves_original_payloads(self):
        data = fixture(600)
        output = io.BytesIO()
        summary = expand(compressed(data), output)
        self.assertEqual(summary["chunks"], 2)
        self.assertEqual(output.getvalue(), data)
        cache = Cache(data)
        rows = list(cache.records({fnv(bytes.fromhex("000081bf"))}))
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["stored_identity"], "0000000000001234")
        self.assertEqual(rows[0]["indices"], [0, 1, 0, 2])
        self.assertEqual(list(cache.records({0})), [])
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary)
            cache.extract(rows[0], path)
            cache.extract(rows[0], path)
            stem = rows[0]["hash"]
            self.assertEqual((path / (stem + ".isa")).read_bytes(), bytes.fromhex("000081bf"))
            self.assertEqual((path / (stem + ".packet")).read_bytes(), cache.blob(0)[0])
            self.assertEqual((path / (stem + ".pso_meta")).read_bytes(), b"pipeline metadata")
            self.assertEqual((path / (stem + ".shader_meta")).read_bytes(), b"shader metadata")
            (path / (stem + ".isa")).write_bytes(b"changed")
            with self.assertRaises(ValueError):
                cache.extract(rows[0], path)

    def test_rejects_malformed_regions_spans_and_record_indices(self):
        data = fixture()
        for offset, value in ((0, 0), (80, 1), (88, 0xFFFFFFFF), (128 + 8, 3), (128 + 16, 1), (152, 0xFFFFFFFF)):
            with self.subTest(offset=offset):
                changed = bytearray(data)
                struct.pack_into("<I", changed, offset, value)
                with self.assertRaises(ValueError):
                    Cache(changed)
        with self.assertRaises(ValueError):
            Cache(data[:-1])

    def test_null_indices_follow_empty_span_contract(self):
        data = bytearray(fixture())
        struct.pack_into("<4I", data, 136, *(0xFFFFFFFF,) * 4)
        cache = Cache(data)
        row, = cache.records()
        self.assertIsNone(row["isa_at"])
        self.assertEqual(row["packet_bytes"], 0)
        self.assertEqual(row["isa_bytes"], 0)

    def test_rejects_truncation_padding_short_chunks_and_expansion_overflow(self):
        block = compressed(fixture())
        cases = (block[:-16], block + b"\x00", compressed(b"first") + compressed(b"second"), compressed(bytes(65537)))
        for data in cases:
            with self.subTest(size=len(data)), self.assertRaises((ValueError, zlib.error)):
                expand(data, io.BytesIO(), limit=65536)
        changed = bytearray(compressed(bytes(100)))
        changed[-1] = 1
        with self.assertRaises(ValueError):
            expand(changed, io.BytesIO())


if __name__ == "__main__":
    unittest.main()
