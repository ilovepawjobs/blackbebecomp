# Graphics reference generation

This tool compiles the included procedural vertex, pixel and mesh shaders with the platform `xdxc.exe`, then calls the original `AcoOfflineSerializePipelineStateXEx`. It saves native GPU ISA, stage metadata and PSO packets. It also exports a corpus in the format consumed by `bb-shader`'s existing batch translator.

The current matrix contains 160 PSOs: all 16 color write masks for VS/PS and mesh/PS, plus all 16 masks independently applied to each of eight render targets. It exercises both measured packet layouts. It does not reconstruct title HLSL, replace title shaders, or establish rendered correctness.

## Generate

The tested environment is Linux, MinGW-w64 and Proton. `--compiler` points to the platform shader compiler, and `--include` to its matching graphics headers. Use a dedicated test compatibility directory, and an empty output directory outside the checkout.

```sh
python3 tools/graphics-reference/generate.py \
  --compiler /path/to/platform/bin/xdxc.exe \
  --include /path/to/platform/include \
  --proton '/path/to/Proton/proton' \
  --prefix /path/to/test-compatdata \
  --steam /path/to/SteamLibrary \
  --output /path/to/graphics-reference
```

Use `--vertex`, `--pixel` and `--mesh` to supply HLSL files for another shader class; omitted stages use the included fixtures. Entry points and profiles remain `main`, `vs_6_0`, `ps_6_0` and `ms_6_5`. The vertex/pixel and mesh/pixel pairs must each have compatible embedded root signatures. Supply matching stages when changing resource bindings. The serializer reports incompatible signatures as a failure.

The helper uses the host `d3d12.dll` versioned root-signature deserializer to obtain each compiled vertex/mesh signature's exact version 1.1 description. It keeps those descriptions alive through serialization. This preserves descriptor tables, range flags and offsets rather than constructing an empty layout.

The tool snapshots each primary HLSL input in the output directory and compiles that snapshot, adding the original source directory as an include search path. `manifest.json` records stage input paths and snapshot hashes, every case, compiler command, source hash, compiler header hash, compiler/DLL hash and generated binary hash. Included files are not snapshotted or hashed; keep any external include dependencies alongside your reference inputs. The tool fails if compilation, root deserialization or native serialization fails. Generated outputs and compiler files are not checked in.

Graphics ACGS cooking and graphics PSO serialization are separate operations. For the tested compiler, standalone ACGS contains cooked NIR; the serializer links stages and produces the executable ISA. This tool obtains ISA from the documented serializer output rather than interpreting ACGS as compute ACCC or as raw instructions.

## Compare the production decoder

Build the current Windows unit tests:

```sh
cargo test -p bb-d3d12 --target x86_64-pc-windows-gnu --lib --no-run
```

Run the emitted `bb_d3d12-*.exe` through the dedicated Proton prefix with `BLACKBEBE_GRAPHICS_REFERENCE` set to the Windows path of the output's `aco-pso` basename and `BLACKBEBE_DXC_DIR` set to the host DXC directory:

```text
bb_d3d12-<hash>.exe serialized_ --include-ignored --nocapture
```

The tests compare all 1,280 target masks against native inputs and feed the native VS/PS and mesh/PS packets, ISA and metadata through deserialization, translation and DXC compilation. They do not launch the title or render an image.

`wave_lanes` also provides `translated_native_mesh_outputs_match_source` with the same fixture basename and DXC environment. It executes the translated mesh body as a compute shader, captures its vertex positions and packed primitive indices, and compares them with the original fixture HLSL. `translated_mesh_narrow_lds_preserves_packed_values` separately checks concurrent packed LDS writes and signed/unsigned loads. This instrumentation checks instruction results without claiming a mesh draw or title rendering. The native mesh fixture exercises `DS_WRITE_B8`, `DS_WRITE_B16` and `DS_READ_U8`; the packed LDS test also covers signed byte loads and signed/unsigned halfword loads.

## Batch translation

Point `BLACKBEBE_CORPUS` at the generated `corpus` directory. Set `BLACKBEBE_CORPUS_COMPILE=1`, `BLACKBEBE_CORPUS_FAILS` to a report filename, and `BLACKBEBE_CORPUS_OUTPUT` to a directory for translated HLSL/DXIL. Run `bb-shader`'s `tests::corpus` with `--ignored --exact --nocapture` in the established DXC test environment.

The corpus harness reports translation and compilation failures without making the test process fail. Inspect its summary and failure report; an exit code of zero does not establish coverage. `manifest.json` maps every corpus ID back to its native pipeline inputs. Add further shader classes only with corresponding native compiler evidence and tests.

## Track geometry coverage

Run the mesh-only shader test with a directory of captured graphics packets and a matching output report:

```sh
BLACKBEBE_CORPUS=/path/to/corpus \
BLACKBEBE_MESH_EXPECT=366 \
BLACKBEBE_MESH_REPORT=/path/to/mesh.tsv \
cargo test -p bb-shader --lib tests::corpus_mesh -- --ignored --exact --nocapture
```

Set the expected count to the size of the corpus under test, not the number of scene objects. To compile every linked case, also set `BLACKBEBE_CORPUS_COMPILE=1` and point `BLACKBEBE_DXC_EXE` to the host DXC executable. The TSV distinguishes translation failures, shader-link failures, linked but uncompiled cases, DXC failures and compiled cases.

```sh
python3 tools/graphics-reference/geometry_coverage.py \
  --log /path/to/title.log --notes /path/to/frame-notes \
  --corpus /path/to/corpus --expect-mesh 366 --mesh-report /path/to/mesh.tsv \
  --require-compiled > geometry-coverage.json
```

For runtime-only analysis, omit the corpus arguments and compile gate. Use the log and note files from the same run in a dedicated notes directory. The report checks which frames the log names and their line counts; it cannot detect every cross-run mixup. It lists host PSO skips and recorded draw calls, associates stage hashes with candidate corpus IDs, and reports texture probes separately. It does not infer a GPU submission or per-object correctness from a recorded draw or a nonzero probe.

## Reference contracts

- [D3D12CreateVersionedRootSignatureDeserializer](https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-d3d12createversionedrootsignaturedeserializer): accepts a compiled shader containing a root signature; the interface owns the returned description memory.
- `aco_xbox.h`: ACO initialization, compile options and `AcoOfflineSerializePipelineStateXEx`.
- `d3d12_xs.h`: serialized stage/output structures, Xbox MS stream type 24, and color write bits.
- `d3dx12_xs.h`: pointer-aligned pipeline stream subobjects.
- Microsoft's `Graphics/HlslCompile/MyAcoCompiler` sample: offline graphics serialization followed by runtime deserialization of separate packets, ISA and metadata.
- `D3D12_RENDER_TARGET_BLEND_DESC`: the write mask controls writable color components. Its Markdown enum page displays `ALL=0`, while the SDK header defines the OR of RGBA bits (15); native output agrees with the header.
- AMD PAL `CB_TARGET_MASK`: eight four-bit target enables. Native comparisons locate this field at packet dword 51 for VS/PS and dword 72 for the measured mesh layout.

## Find original failing shaders without running the title

Pass the exact game log and only the binaries or archives to search. The scanner
matches full DXBC container hashes and Xbox FSSM stage hashes. It prints JSONL
with the file offset and size; optional extraction verifies the hash again and
will not overwrite a different existing file.

```sh
python3 tools/graphics-reference/embedded_shader_lookup.py \
  --log /path/to/title.log --extract-dir /path/to/local/replay \
  /path/to/game/*.dll /path/to/game/game_scarlett_master.exe \
  /path/to/game/shaders.rpf
```

This searches for byte-visible DXBC records, including zlib-compressed FSSM
inside those records. It does not decompress or interpret outer game archive
entries. A miss does not establish that the shader is absent from the archives.
Keep extracted shader containers local and out of Git.
