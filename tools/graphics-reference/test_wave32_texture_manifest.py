import struct
import tempfile
from pathlib import Path
import unittest

from wave32_texture_manifest import SHADERS, analyze, verify_capture


FIRST, SECOND = SHADERS


def data(*values):
    records = bytearray(len(values) * 144)
    for i, raw in enumerate(values):
        struct.pack_into("<I", records, i * 144 + 140, raw)
    return struct.pack("<I", len(values)), bytes(records)


SNAPSHOT = {"snapshot_kind": "synthetic", "dispatch_key": "test fixture"}


def evidence(records):
    return {**SNAPSHOT, "b327_known": [[0, 4]], "b64_known": [[0, len(records)]] if records else []}


class Wave32TextureManifest(unittest.TestCase):
    def manifest(self, shader, *values):
        count, records = data(*values)
        return analyze(shader, len(values), count, records, evidence(records), 0x800000, 32)

    def test_extracts_wrapping_slot_ids_and_counts_duplicates(self):
        rows = self.manifest(FIRST, 0xF8000009, 0xA0000000, 9)
        self.assertEqual(rows["slots"], [{"guest_slot": 0, "occurrences": 1}, {"guest_slot": 9, "occurrences": 2}])
        self.assertEqual(rows["duplicate_records"], 1)
        self.assertEqual(rows["records"][0]["guest_descriptor_address"], 0x800120)
        self.assertEqual(rows["records"][2]["b64_byte"], 428)
        self.assertEqual([x["duplicate"] for x in rows["records"]], [False, False, True])
        self.assertFalse(rows["descriptor_formats_verified"])
        self.assertFalse(rows["dispatch_observed"])

    def test_handles_both_exact_variants_and_zero_count(self):
        first, second = self.manifest(FIRST), self.manifest(SECOND)
        self.assertEqual(first["records"], [])
        self.assertEqual(second["slots"], [])
        self.assertEqual([r["resource"] for r in first["runtime_resources"]], [42, 50])
        self.assertEqual([r["resource"] for r in second["runtime_resources"]], [38, 44])

    def test_unknown_zero_or_truncated_records_are_not_in_heap_zero(self):
        count, records = data(0, 0)
        for coverage, expected in (
            ({**SNAPSHOT, "b327_known": [[0, 3]], "b64_known": [[0, 288]]}, "b327 has unknown"),
            ({**SNAPSHOT, "b327_known": [[0, 4]], "b64_known": [[0, 140], [144, 288]]}, "b64 has unknown"),
            ({**SNAPSHOT, "b327_known": [[0, 4]], "b64_known": [[0, 288], [140, 144]]}, "unordered"),
        ):
            with self.assertRaisesRegex(ValueError, expected):
                analyze(FIRST, 2, count, records, coverage, 0x800000, 32)
        with self.assertRaisesRegex(ValueError, "b64 has unknown"):
            analyze(FIRST, 2, count, records[:-1], evidence(records[:-1]), 0x800000, 32)

    def test_adjacent_known_ranges_are_accepted(self):
        count, records = data(7)
        coverage = {**SNAPSHOT, "b327_known": [[0, 2], [2, 4]], "b64_known": [[0, 140], [140, 144]]}
        self.assertEqual(analyze(FIRST, 1, count, records, coverage, 0x800000, 8)["slots"][0]["guest_slot"], 7)

    def test_mismatch_and_out_of_heap_are_refused(self):
        count, records = data(32)
        with self.assertRaisesRegex(ValueError, "disagrees"):
            analyze(FIRST, 0, count, records, evidence(records), 0x800000, 32)
        with self.assertRaisesRegex(ValueError, "record 0 .* selects 32"):
            analyze(FIRST, 1, count, records, evidence(records), 0x800000, 32)
        with self.assertRaisesRegex(ValueError, "32-bit extent"):
            analyze(FIRST, 1, count, records, evidence(records), 0xffffffe0, 2)
        with self.assertRaisesRegex(ValueError, "supported range"):
            analyze(FIRST, 65_537, count, records, evidence(records), 0x800000, 32)

    def test_refuses_unordered_or_unidentified_snapshot(self):
        count, records = data(2)
        for override in ({"snapshot_kind": "unsynchronized-gpu"}, {"dispatch_key": ""}, {"snapshot_kind": "recording-time-guess"}):
            with self.assertRaisesRegex(ValueError, "snapshot"):
                analyze(FIRST, 1, count, records, {**evidence(records), **override}, 0x800000, 32)

    def test_refuses_unmatched_reference_capture(self):
        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory)
            (p / "p001_cs.isa").write_bytes(b"not the verified ISA")
            with self.assertRaisesRegex(ValueError, "does not match"):
                verify_capture(p, FIRST)


if __name__ == "__main__":
    unittest.main()
