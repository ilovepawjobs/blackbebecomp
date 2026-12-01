import struct
import tempfile
import unittest
import zlib
from pathlib import Path

from embedded_shader_lookup import extract, failed_hashes, fnv, scan


def fixture(isa, compressed):
    f = bytearray(176 + len(isa))
    f[:4] = b"FSSM"
    for i in range(12):
        struct.pack_into("<Q", f, 24 + i * 8, 0xDEADBEEFDEADBEEF)
    struct.pack_into("<Q", f, 24 + 11 * 8, 104)
    struct.pack_into("<QQ", f, 120, 160, len(isa))
    f[176:] = isa
    part = bytes(f)
    if compressed:
        part = struct.pack("<4sIIIII", b"XBCH", 3, 0, 0, len(f), 0) + zlib.compress(f)
    dxil = bytearray(48)
    dxil[24:28] = b"XDAT"
    struct.pack_into("<I", dxil, 28, 1)
    struct.pack_into("<III", dxil, 36, 13 if compressed else 12, 48, len(part))
    full = bytearray(44)
    full[:4] = b"DXBC"
    struct.pack_into("<IIII", full, 20, 1, len(full) + len(dxil) + len(part), 1, 36)
    struct.pack_into("<4sI", full, 36, b"DXIL", len(dxil) + len(part))
    return full + dxil + part


class LookupTests(unittest.TestCase):
    def test_scans_and_extracts_container_and_stage(self):
        for compressed in False, True:
            with self.subTest(compressed=compressed), tempfile.TemporaryDirectory() as tmp:
                d = Path(tmp)
                isa = bytes.fromhex("000081bf")
                c = fixture(isa, compressed)
                p = d / "input.dll"
                p.write_bytes(b"DXBC invalid header" + c + b"DXBC truncated")
                rows = list(scan(p, {fnv(c), fnv(isa)}))
                self.assertEqual([r["kind"] for r in rows], ["DXBC", "FSSM_ISA"])
                self.assertEqual(rows[1]["slot"], 11)
                for row in rows:
                    extract(row, d)
                    extract(row, d)
                self.assertEqual((d / f"{fnv(isa):016x}.isa").read_bytes(), isa)
                self.assertEqual((d / f"{fnv(c):016x}.dxbc").read_bytes(), c)

    def test_log_hashes_only_include_refusals(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "game.log"
            p.write_text("a (ps code 0123456789abcdef, gs code fedcba9876543210) is not drawn: fail\n"
                         "translated (code 1234567890abcdef)\n"
                         "a (code 0000000000001234) is not run: fail\n")
            self.assertEqual(failed_hashes(p), {0x0123456789ABCDEF, 0xFEDCBA9876543210, 0x1234})


if __name__ == "__main__":
    unittest.main()
