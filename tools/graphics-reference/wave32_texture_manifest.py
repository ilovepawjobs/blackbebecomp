import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import struct
import sys

SHARED_ROOT = "bf9e06141fe408c50674dfc07c1f62e5c80736001a1e31c3142f54b7d3eb8125"
SHADERS = {
    "638ccd2b73a7fe4e": (
        "p001", "23f31b2c0285a52eafa50e383b9840c7c5e1d4baa383bd962e98b130dff25384",
        "1638f6de336a754860906d5edeb9ebfeff3ac24fcccd49df85cc7ffa4d340828",
        ((42, 0x2ac8, 0x2ae0), (50, 0x3728, 0x3750)),
    ),
    "c705008f4d97fa69": (
        "p002", "aa88e06a5c03ad8895e51aab29b582e80792b6765d13301044be9862ad1a96e8",
        "d05191f7e9ef632125d8ae69273ea1a903473a85a633e8208092f3350f558007",
        ((38, 0x226c, 0x2284), (44, 0x2ef4, 0x2f1c)),
    ),
}
RECORD_BYTES = 144
SELECTOR_BYTE = 140
VIEW_BYTES = 32
SLOT_MASK = (1 << 27) - 1
MAX_RECORDS = 65_536


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read_bounded(path, limit):
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError(f"{path} exceeds {limit} bytes")
    return data


def verify_capture(path, shader):
    stem, isa, packet, _ = SHADERS[shader]
    for suffix, expected, limit in (
        ("cs.isa", isa, 32_768), ("packet.bin", packet, 28), ("rootsig.bin", SHARED_ROOT, 8192),
    ):
        src = path / f"{stem}_{suffix}"
        if sha(read_bounded(src, limit)) != expected:
            raise ValueError(f"{src} does not match the proven shader capture")


def require_known(known, size, wanted, label):
    if not isinstance(known, list):
        raise ValueError(f"{label} coverage ranges are missing")
    previous, first_gap = 0, None
    for span in known:
        if not isinstance(span, list) or len(span) != 2 or any(type(v) is not int for v in span):
            raise ValueError(f"{label} coverage range is not a two-integer byte interval")
        start, stop = span
        if not previous <= start < stop <= size:
            raise ValueError(f"{label} coverage is unordered, overlapping, or outside captured bytes")
        if first_gap is None and start != previous:
            first_gap = previous
        previous = stop
    end = previous if first_gap is None else first_gap
    if end < wanted:
        raise ValueError(f"{label} has unknown bytes at {end}; need a fully known prefix of {wanted} bytes")


def analyze(shader, count, count_bytes, records, coverage, heap_base, heap_slots):
    if shader not in SHADERS:
        raise ValueError("unverified shader")
    if type(count) is not int or not 0 <= count <= MAX_RECORDS:
        raise ValueError(f"record count exceeds the supported range 0..{MAX_RECORDS}")
    if not isinstance(coverage, dict) or set(coverage) != {"b327_known", "b64_known", "snapshot_kind", "dispatch_key"}:
        raise ValueError("coverage must provide byte intervals and one snapshot_kind/dispatch_key")
    source = coverage["snapshot_kind"]
    dispatch = coverage["dispatch_key"]
    if source not in ("cpu-immutable", "queue-ordered-gpu", "synthetic"):
        raise ValueError("snapshot kind is not a verified capture method")
    if not isinstance(dispatch, str) or not dispatch.strip():
        raise ValueError("snapshot must identify the dispatch or synthetic fixture")
    require_known(coverage["b327_known"], len(count_bytes), 4, "b327")
    if struct.unpack_from("<I", count_bytes)[0] != count:
        raise ValueError("explicit count disagrees with captured b327 dword 0")
    require_known(coverage["b64_known"], len(records), count * RECORD_BYTES, "b64")
    if (type(heap_base) is not int or type(heap_slots) is not int
            or not 0 < heap_base < 1 << 32 or heap_base % VIEW_BYTES
            or not 1 <= heap_slots <= SLOT_MASK + 1 or heap_base + heap_slots * VIEW_BYTES > 1 << 32):
        raise ValueError("invalid guest heap base, alignment, or 32-bit extent")
    hits = Counter()
    rows = []
    for i in range(count):
        byte = i * RECORD_BYTES + SELECTOR_BYTE
        raw, = struct.unpack_from("<I", records, byte)
        slot = raw & SLOT_MASK
        if slot >= heap_slots:
            raise ValueError(f"b64 record {i} (byte {byte}) selects {slot}, outside the {heap_slots}-slot heap")
        rows.append({
            "record_index": i, "b64_byte": byte, "selector_raw": raw, "guest_slot": slot,
            "guest_descriptor_address": heap_base + VIEW_BYTES * slot, "duplicate": hits[slot] > 0,
        })
        hits[slot] += 1
    return {
        "shader": shader, "count": count, "heap_base": heap_base, "heap_slots": heap_slots,
        "scope": "possible_slots_for_the_two_runtime_texture_loops_only",
        "texture_view_required": "Texture2D<float4>",
        "descriptor_formats_verified": False,
        "dispatch_observed": False,
        "snapshot_kind": source, "dispatch_key": dispatch,
        "runtime_resources": [
            {"resource": res, "descriptor_isa_offset": load, "sample_isa_offset": sample}
            for res, load, sample in SHADERS[shader][3]
        ],
        "slots": [{"guest_slot": slot, "occurrences": hits[slot]} for slot in sorted(hits)],
        "duplicate_records": count - len(hits),
        "input_sha256": {"b327": sha(count_bytes), "b64": sha(records)},
        "records": rows,
    }


def main():
    parser = argparse.ArgumentParser(description="Extract the two Wave32 loops' candidate Texture2D slots from verified capture bytes.")
    parser.add_argument("--shader", required=True, choices=SHADERS)
    parser.add_argument("--shader-capture", required=True, type=Path)
    parser.add_argument("--count", required=True, type=lambda s: int(s, 0))
    parser.add_argument("--count-cbv", required=True, type=Path)
    parser.add_argument("--record-cbv", required=True, type=Path)
    parser.add_argument("--coverage", required=True, type=Path)
    parser.add_argument("--heap-base", required=True, type=lambda s: int(s, 0))
    parser.add_argument("--heap-slots", required=True, type=lambda s: int(s, 0))
    args = parser.parse_args()
    try:
        verify_capture(args.shader_capture, args.shader)
        count = read_bounded(args.count_cbv, 65_536)
        records = read_bounded(args.record_cbv, MAX_RECORDS * RECORD_BYTES)
        coverage = json.loads(read_bounded(args.coverage, 1 << 20))
        result = analyze(args.shader, args.count, count, records, coverage, args.heap_base, args.heap_slots)
        print(json.dumps(result, indent=2))
    except (OSError, ValueError) as error:
        print(f"wave32 texture manifest refused: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
