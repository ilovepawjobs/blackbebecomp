import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
import re

FRAME = re.compile(r"frame notes: (\d+) lines of frame (\d+) written to ")
DRAW = re.compile(r"^(?:(skipped) )?(?:(indirect) )?(mesh draw|draw|dispatch) pipeline (0x[\da-f]+) (.*?): (.*)$")
PROBE = re.compile(r"^probe (0x[\da-f]+) (\S+) format (\d+) mip (\d+): .*?nonzero (\d+) of (\d+); nan/inf (\d+); .*?written-this-frame (true|false)(.*)$")
STAGES = re.compile(r"\b(gs|ps|vs) code ([0-9a-f]{16})\b")
PSO = re.compile(r"\bpipeline (0x[\da-f]+) (?:translated \(above\)|\([^)]*\) is not drawn:)")
SLOT = re.compile(r"(targets|depth|may-write) \[([^\]]*)\]")
ADDR = re.compile(r"^(0x[\da-f]+)(?: |$)")


def fnv64(data):
    h = 0xcbf29ce484222325
    for byte in data:
        h = ((h ^ byte) * 0x100000001b3) & 0xffffffffffffffff
    return f"{h:016x}"


def reason(detail):
    if "translated and compiled on a helper thread" in detail or "retry at frame" in detail:
        return "translation_pending"
    if "PC pipeline is being made on a helper thread" in detail:
        return "host_pso_pending"
    if "PC refused" in detail:
        return "host_pso_refused"
    if "could not be resolved" in detail or detail.startswith("bind "):
        return "binding_failed"
    if "indirect arguments" in detail:
        return "indirect_args_failed"
    if re.match(r"^\+0x[\da-f]+ ", detail) or "not translated" in detail:
        return "shader_failed"
    return "other_skip"


def layouts(header):
    return {
        label: [m[1] for v in group.split(", ") if (m := ADDR.match(v))]
        for label, group in SLOT.findall(header)
    }


def read_frame(number, lines):
    events, probes = [], {}
    for line in lines:
        if m := DRAW.match(line):
            skipped, indirect, kind, pso, header, detail = m.groups()
            events.append({
                "kind": ("indirect " if indirect else "") + kind,
                "pso": pso,
                "outcome": reason(detail) if skipped else "recorded",
                "resources": layouts(header),
                **({"detail": detail.rstrip()} if skipped else {}),
            })
        elif m := PROBE.match(line):
            addr, shape, fmt, mip, nonzero, sampled, nan, written, labels = m.groups()
            if mip != "0":
                continue
            step = re.search(r"step (\d+) from the shown buffer", labels)
            probes[addr] = {
                "shape": shape, "format": int(fmt), "nonzero_samples": int(nonzero),
                "samples": int(sampled), "nonfinite": int(nan), "written_this_frame": written == "true",
                "shown": "; shown" in labels, "steps_from_shown": int(step[1]) if step else None,
            }
    return {
        "frame": number, "events": events, "probes": probes,
        "outcomes": dict(Counter(e["outcome"] for e in events)),
    }


def collect_corpus(root):
    by_stages = defaultdict(list)
    if root is None:
        return None, by_stages
    if not root.is_dir():
        raise ValueError(f"Corpus directory does not exist: {root}")
    ids = []
    for gs in sorted(root.glob("*_gs_isa.bin")):
        stem = gs.name.removesuffix("_gs_isa.bin")
        if (root / f"{stem}_vs_isa.bin").exists() or not (root / f"{stem}_sg_packet.bin").is_file():
            continue
        ps = root / f"{stem}_ps_isa.bin"
        key = (fnv64(gs.read_bytes()), fnv64(ps.read_bytes()) if ps.is_file() else None)
        by_stages[key].append(stem)
        ids.append(stem)
    return ids, by_stages


def read_corpus_report(lines, ids):
    results = {}
    valid = {"translation_failed", "link_failed", "linked", "compile_failed", "compiled"}
    for i, line in enumerate(lines, 1):
        fields = line.rstrip("\n").split("\t", 2)
        if len(fields) != 3 or fields[1] not in valid or fields[0] in results:
            raise ValueError(f"Invalid mesh report row {i}")
        case, status, detail = fields
        results[case] = {"status": status, "detail": detail}
    missing, extra = set(ids) - results.keys(), results.keys() - set(ids)
    if missing or extra:
        raise ValueError(f"Mesh report/corpus ID mismatch: {len(missing)} missing, {len(extra)} unexpected")
    return results


def report(log, notes, corpus=None):
    counts = {}
    codes = defaultdict(set)
    for line in log:
        if m := FRAME.search(line):
            counts[int(m[2])] = int(m[1])
        if m := PSO.search(line):
            stages = dict(STAGES.findall(line))
            if "gs" in stages and "vs" not in stages:
                codes[m[1]].add((stages["gs"], stages.get("ps")))
    ids, by_stages = collect_corpus(corpus)
    frames, pipelines, missing, mismatched = [], {}, [], []
    for number, expected in sorted(counts.items()):
        path = notes / f"frame-notes-{number}.txt"
        if not path.is_file():
            missing.append(number)
            continue
        lines = path.read_text(errors="replace").splitlines()
        if len(lines) != expected:
            mismatched.append({"frame": number, "expected_lines": expected, "found_lines": len(lines)})
            continue
        frame = read_frame(number, lines)
        for event in frame["events"]:
            if not event["kind"].endswith("mesh draw"):
                continue
            pso = event["pso"]
            keys = sorted(codes[pso], key=lambda k: (k[0], k[1] or ""))
            matches = sorted({case for k in keys for case in by_stages.get(k, [])})
            row = pipelines.setdefault(pso, {
                "stage_hashes": [{"gs": g, "ps": p} for g, p in keys],
                "corpus_candidates": matches,
                "unique_stage_match": len(keys) == len(matches) == 1,
                "outcomes": Counter(), "frames": set(),
            })
            row["outcomes"][event["outcome"]] += 1
            row["frames"].add(number)
        frames.append(frame)
    for row in pipelines.values():
        row["frames"] = sorted(row["frames"])
    return {
        "frames": frames, "mesh_pipelines": pipelines, "corpus_ids": ids,
        "missing_frames": missing, "mismatched_frames": mismatched,
    }


def main():
    parser = argparse.ArgumentParser(description="Correlate mesh pipeline stage hashes and first-use skips with frame readbacks.")
    parser.add_argument("--log", required=True, type=Path)
    parser.add_argument("--notes", required=True, type=Path)
    parser.add_argument("--corpus", type=Path)
    parser.add_argument("--expect-mesh", type=int)
    parser.add_argument("--mesh-report", type=Path)
    parser.add_argument("--require-compiled", action="store_true")
    args = parser.parse_args()
    if args.expect_mesh is not None and (args.corpus is None or args.expect_mesh <= 0):
        parser.error("--expect-mesh needs --corpus and a positive case count")
    if args.mesh_report is not None and args.corpus is None:
        parser.error("--mesh-report needs --corpus")
    if args.require_compiled and args.mesh_report is None:
        parser.error("--require-compiled needs --mesh-report")
    if not args.notes.is_dir():
        parser.error(f"Frame notes directory does not exist: {args.notes}")
    try:
        with args.log.open(errors="replace") as log:
            result = report(log, args.notes, args.corpus)
        if args.mesh_report is not None:
            with args.mesh_report.open() as rows:
                cases = read_corpus_report(rows, result["corpus_ids"])
            result["corpus_cases"] = cases
            result["corpus_outcomes"] = dict(Counter(c["status"] for c in cases.values()))
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2, sort_keys=True))
    if args.expect_mesh is not None and len(result["corpus_ids"]) != args.expect_mesh:
        parser.exit(1, f"Expected {args.expect_mesh} mesh cases, found {len(result['corpus_ids'])}\n")
    if args.require_compiled and (
        not result["corpus_ids"] or result["corpus_outcomes"].get("compiled", 0) != len(result["corpus_ids"])
    ):
        parser.exit(1, "Not all mesh cases compiled; inspect corpus_outcomes and corpus_cases\n")
    if not result["frames"] or result["missing_frames"] or result["mismatched_frames"]:
        parser.exit(1, "Missing or inconsistent frame notes; check that notes and log came from the same run\n")


if __name__ == "__main__":
    main()
