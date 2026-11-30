import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def windows_path(path):
    return "Z:" + str(path.resolve()).replace("/", "\\")


def main():
    parser = argparse.ArgumentParser(description="Generate native graphics reference fixtures")
    parser.add_argument("--compiler", type=Path, required=True)
    parser.add_argument("--include", type=Path, required=True)
    parser.add_argument("--proton", type=Path, required=True)
    parser.add_argument("--prefix", type=Path, required=True)
    parser.add_argument("--steam", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--cxx", default="x86_64-w64-mingw32-g++")
    for stage in ["vertex", "pixel", "mesh"]:
        parser.add_argument(f"--{stage}", type=Path)
    args = parser.parse_args()
    source = Path(__file__).resolve().parent
    shaders = {stage: (getattr(args, stage) or source / f"{stage}.hlsl").resolve() for stage in ["vertex", "pixel", "mesh"]}
    output = args.output.resolve()
    include = args.include.resolve()
    compiler = args.compiler.resolve()
    binaries = compiler.parent
    library = binaries / "aco_xbox.dll"
    headers = [include / name for name in ["aco_xbox.h", "d3d12_xs.h", "d3dx12_xs.h"]]
    for path in [compiler, library, *headers, args.proton, *shaders.values()]:
        if not path.is_file():
            parser.error(f"missing required file: {path}")
    if output.exists() and any(output.iterdir()):
        parser.error("output directory must be empty")
    output.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env.update(
        STEAM_COMPAT_DATA_PATH=str(args.prefix.resolve()),
        STEAM_COMPAT_CLIENT_INSTALL_PATH=str(args.steam.resolve()),
        WINEDEBUG="-all",
        WINEPATH=windows_path(binaries),
    )
    commands = []

    def run(name, command):
        commands.append(command)
        with (output / f"{name}.log").open("w") as log:
            subprocess.run(command, env=env, stdout=log, stderr=subprocess.STDOUT, check=True)

    executable = output / "generate.exe"
    run("build", [args.cxx, "-std=c++17", "-static", "-O2", "-I", str(include), str(source / "generate.cpp"), "-o", str(executable)])
    prefix = [str(args.proton.resolve()), "runinprefix"]
    for stage, profile in [("vertex", "vs_6_0"), ("pixel", "ps_6_0"), ("mesh", "ms_6_5")]:
        shutil.copy2(shaders[stage], output / f"{stage}.hlsl")
        run(stage, prefix + [str(compiler), "-T", profile, "-E", "main", "-noprecompile", "-requireacoprecompile", "-I", windows_path(shaders[stage].parent), "-Fo", windows_path(output / f"{stage}.dxbc"), windows_path(output / f"{stage}.hlsl")])
    run("serialize", prefix + [str(executable), windows_path(library), windows_path(output / "vertex.dxbc"), windows_path(output / "pixel.dxbc"), windows_path(output / "mesh.dxbc"), windows_path(output)])
    for path in output.glob("aco-pso-mask15.*.bin"):
        shutil.copy2(path, output / path.name.replace("aco-pso-mask15.", "aco-pso.", 1))
    corpus = output / "corpus"
    corpus.mkdir()
    cases = []
    for kind in ["vertex", "mesh", "independent"]:
        for target in range(8 if kind == "independent" else 1):
            for mask in range(16):
                base = f"aco-pso-rt{target}" if kind == "independent" else "aco-pso-mesh" if kind == "mesh" else "aco-pso"
                base += f"-mask{mask}"
                packet = output / f"{base}.packet.bin"
                if not packet.is_file():
                    raise RuntimeError(f"serializer omitted {packet.name}")
                corpus_id = f"native{len(cases):03}"
                for part, suffix in [("packet", "sg_packet"), ("packet.meta", "sg_meta"), *[(stage, f"{stage}_isa") for stage in ["vs", "ps", "gs", "es", "hs", "ls", "fs"]], *[(f"{stage}.meta", f"{stage}_isameta") for stage in ["vs", "ps", "gs", "es", "hs", "ls", "fs"]]]:
                    path = output / f"{base}.{part}.bin"
                    if path.is_file():
                        shutil.copy2(path, corpus / f"{corpus_id}_{suffix}.bin")
                cases.append({"base": base, "kind": kind, "corpus_id": corpus_id, "masks": [mask if kind != "independent" or k == target else 0 for k in range(8)]})
    manifest = {
        "scope": "Native serialized state and ISA fixtures; no rendered output or title validation",
        "cases": cases,
        "commands": commands,
        "inputs": {stage: {"path": str(path), "sha256": digest(output / f"{stage}.hlsl")} for stage, path in shaders.items()},
        "tools": {str(p): digest(p) for p in [compiler, library, *headers]},
        "sources": {p.name: digest(p) for p in sorted(source.iterdir()) if p.is_file() and p.suffix in [".py", ".cpp", ".hlsl"]},
        "outputs": {str(p.relative_to(output)): digest(p) for p in sorted(output.rglob("*")) if p.is_file() and p.suffix in [".bin", ".dxbc", ".exe"]},
    }
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"Generated {len(cases)} native PSO cases in {output}")
    print(f"BLACKBEBE_GRAPHICS_REFERENCE={windows_path(output / 'aco-pso')}")


if __name__ == "__main__":
    main()
