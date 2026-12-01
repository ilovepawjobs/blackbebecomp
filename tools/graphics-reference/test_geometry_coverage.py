from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from geometry_coverage import collect_corpus, fnv64, read_corpus_report, read_frame, report


class GeometryCoverageTests(unittest.TestCase):
    def test_hash_and_corpus_selection(self):
        self.assertEqual(fnv64(b"hello"), "a430d84680aabd0b")
        with TemporaryDirectory() as path:
            root = Path(path)
            for name in (
                "001_gs_isa.bin", "001_sg_packet.bin", "002_gs_isa.bin",
                "002_vs_isa.bin", "002_sg_packet.bin", "003_gs_isa.bin",
            ):
                (root / name).write_bytes(b"hello")
            cases, keys = collect_corpus(root)
            self.assertEqual(cases, ["001"])
            self.assertEqual(keys[(fnv64(b"hello"), None)], ["001"])

    def test_corpus_report_requires_exact_coverage(self):
        rows = ["001\tcompiled\t\n", "002\ttranslation_failed\tunknown opcode\n"]
        self.assertEqual(read_corpus_report(rows, ["001", "002"])["002"]["status"], "translation_failed")
        with self.assertRaisesRegex(ValueError, "ID mismatch"):
            read_corpus_report(rows, ["001", "003"])
        with self.assertRaisesRegex(ValueError, "Invalid mesh report row"):
            read_corpus_report(rows + rows[:1], ["001", "002"])

    def test_recorded_draw_does_not_claim_output(self):
        frame = read_frame(42, [
            "mesh draw pipeline 0x10 targets [] depth [0x30]: ",
            "skipped indirect mesh draw pipeline 0x20 targets [0x40 va 0xa]"
            " depth [0x30] may-write [0x50 va 0xb]: its PC pipeline is being made on a helper thread",
            "probe 0x30 16x16x1 format 19 mip 0: 64 texels; min (0) max (0); nonzero 0 of 64;"
            " nan/inf 0; centre (0); written-this-frame true; named 1 times; step 1 from the shown buffer",
        ])
        self.assertEqual(frame["outcomes"], {"recorded": 1, "host_pso_pending": 1})
        self.assertEqual(frame["events"][1]["resources"], {"targets": ["0x40"], "depth": ["0x30"], "may-write": ["0x50"]})
        self.assertEqual(frame["probes"]["0x30"]["nonzero_samples"], 0)
        self.assertEqual(frame["probes"]["0x30"]["steps_from_shown"], 1)

    def test_only_matching_run_files_and_unambiguous_hashes(self):
        with TemporaryDirectory() as path:
            root = Path(path)
            (root / "frame-notes-42.txt").write_text("mesh draw pipeline 0x10 targets [] depth []: \n")
            (root / "frame-notes-43.txt").touch()
            (root / "frame-notes-999.txt").write_text("mesh draw pipeline 0x99 targets []: \n")
            for case in ("001", "002"):
                (root / f"{case}_gs_isa.bin").write_bytes(b"hello")
                (root / f"{case}_sg_packet.bin").touch()
            log = [
                "d3d12: pipeline 0x10 translated (above) (gs code a430d84680aabd0b)",
                "d3d12: frame notes: 1 lines of frame 42 written to X",
                "d3d12: frame notes: 1 lines of frame 43 written to X",
                "d3d12: frame notes: 1 lines of frame 44 written to X",
            ]
            result = report(log, root, root)
            self.assertEqual([frame["frame"] for frame in result["frames"]], [42])
            self.assertEqual(result["missing_frames"], [44])
            self.assertEqual(result["mismatched_frames"][0]["frame"], 43)
            self.assertEqual(result["mesh_pipelines"]["0x10"]["corpus_candidates"], ["001", "002"])
            self.assertFalse(result["mesh_pipelines"]["0x10"]["unique_stage_match"])


if __name__ == "__main__":
    unittest.main()
