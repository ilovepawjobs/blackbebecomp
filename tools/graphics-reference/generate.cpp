#include "aco_xbox.h"
#include <cstdio>
#include <d3d12.h>
#include <d3dcommon.h>
#include <filesystem>
#include <fstream>
#include <stdexcept>
#include <string>
#include <vector>
#include <windows.h>
struct D3D12XBOX_SERIALIZE_SHADER {
  ID3DBlob *pGpuInstructions;
  ID3DBlob *pMetaData;
};
struct D3D12XBOX_SERIALIZE_GRAPHICS_PIPELINE_STATE {
  ID3DBlob *pPacket;
  ID3DBlob *pMetaData;
  D3D12XBOX_SERIALIZE_SHADER PS, VS, GS, ES, HS, LS, FS;
};
static_assert(sizeof(D3D12XBOX_SERIALIZE_GRAPHICS_PIPELINE_STATE) == 128);
template <D3D12_PIPELINE_STATE_SUBOBJECT_TYPE Kind, typename T>
struct alignas(void *) Sub {
  D3D12_PIPELINE_STATE_SUBOBJECT_TYPE type = Kind;
  T data{};
};
struct Stream {
  Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, D3D12_SHADER_BYTECODE> vs;
  Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, D3D12_SHADER_BYTECODE> ps;
  Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
      D3D12_PRIMITIVE_TOPOLOGY_TYPE>
      topology;
  Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, D3D12_RASTERIZER_DESC>
      rasterizer;
  Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, D3D12_BLEND_DESC> blend;
  Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
      D3D12_DEPTH_STENCIL_DESC>
      depth;
  Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, DXGI_FORMAT>
      dsv;
  Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
      D3D12_RT_FORMAT_ARRAY>
      rtv;
  Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, UINT> mask;
  Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, DXGI_SAMPLE_DESC> sample;
};
std::vector<char> read(const char *path) {
  std::ifstream f(path, std::ios::binary | std::ios::ate);
  if (!f)
    return {};
  std::vector<char> b((size_t)f.tellg());
  f.seekg(0);
  f.read(b.data(), b.size());
  return b;
}
std::string outputBase;
std::filesystem::path outputDirectory;
void save(const char *name, ID3DBlob *b) {
  if (!b)
    return;
  auto path = outputDirectory / (outputBase + "." + name + ".bin");
  std::ofstream f(path, std::ios::binary);
  f.write(static_cast<const char *>(b->GetBufferPointer()), b->GetBufferSize());
  b->Release();
  if (!f)
    throw std::runtime_error("cannot write " + path.string());
}
int main(int argc, char **argv) {
  if (argc != 6) {
    std::fprintf(stderr, "usage: generate.exe ACO_DLL VERTEX_DXBC PIXEL_DXBC "
                         "MESH_DXBC OUTPUT_DIRECTORY\n");
    return 1;
  }
  outputDirectory = argv[5];
  std::filesystem::create_directories(outputDirectory);
  auto dll = LoadLibraryA(argv[1]);
  if (!dll) {
    std::fprintf(stderr, "LoadLibrary: %lu\n", GetLastError());
    return 2;
  }
  auto init = reinterpret_cast<decltype(&AcoOfflineInit)>(
      GetProcAddress(dll, "AcoOfflineInit"));
  auto shutdown = reinterpret_cast<decltype(&AcoOfflineShutdown)>(
      GetProcAddress(dll, "AcoOfflineShutdown"));
  auto serialize =
      reinterpret_cast<decltype(&AcoOfflineSerializePipelineStateXEx)>(
          GetProcAddress(dll, "AcoOfflineSerializePipelineStateXEx"));
  if (!init || !shutdown || !serialize)
    return 3;
  auto vs = read(argv[2]), ps = read(argv[3]), ms = read(argv[4]);
  if (vs.empty() || ps.empty() || ms.empty())
    return 4;
  auto d3d = LoadLibraryA("d3d12.dll");
  auto deserialize = d3d ? reinterpret_cast<decltype(&D3D12CreateVersionedRootSignatureDeserializer)>(
                              GetProcAddress(d3d, "D3D12CreateVersionedRootSignatureDeserializer"))
                        : nullptr;
  if (!deserialize) {
    std::fprintf(stderr, "root signature deserializer unavailable\n");
    return 7;
  }
  ID3D12VersionedRootSignatureDeserializer *roots[2]{};
  const D3D12_VERSIONED_ROOT_SIGNATURE_DESC *descriptions[2]{};
  for (unsigned k = 0; k < 2; ++k) {
    const auto &shader = k == 0 ? vs : ms;
    auto result = deserialize(shader.data(), shader.size(),
                              __uuidof(ID3D12VersionedRootSignatureDeserializer),
                              reinterpret_cast<void **>(&roots[k]));
    if (SUCCEEDED(result))
      result = roots[k]->GetRootSignatureDescAtVersion(
          D3D_ROOT_SIGNATURE_VERSION_1_1, &descriptions[k]);
    if (FAILED(result)) {
      std::fprintf(stderr, "%s root signature: %08lx\n", k == 0 ? "vertex" : "mesh", result);
      return 8;
    }
  }
  auto hr = init();
  if (hr < 0) {
    std::fprintf(stderr, "AcoOfflineInit: %08lx\n", hr);
    return 5;
  }
  for (unsigned mode = 0; mode < 3; ++mode) {
    for (unsigned target = 0; target < (mode == 2 ? 8u : 1u); ++target) {
      for (unsigned mask = 0; mask < 16; ++mask) {
        const bool mesh = mode == 1;
        Stream s{};
        s.vs.data = {vs.data(), vs.size()};
        if (mesh) {
          s.vs.type = static_cast<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE>(24);
          s.vs.data = {ms.data(), ms.size()};
        }
        s.ps.data = {ps.data(), ps.size()};
        s.topology.data = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        s.rasterizer.data.FillMode = D3D12_FILL_MODE_SOLID;
        s.rasterizer.data.CullMode = D3D12_CULL_MODE_NONE;
        s.rasterizer.data.DepthClipEnable = TRUE;
        s.blend.data.IndependentBlendEnable = mode == 2;
        for (unsigned i = 0; i < 8; ++i) {
          auto &b = s.blend.data.RenderTarget[i];
          b.SrcBlend = D3D12_BLEND_ONE;
          b.DestBlend = D3D12_BLEND_ZERO;
          b.BlendOp = D3D12_BLEND_OP_ADD;
          b.SrcBlendAlpha = D3D12_BLEND_ONE;
          b.DestBlendAlpha = D3D12_BLEND_ZERO;
          b.BlendOpAlpha = D3D12_BLEND_OP_ADD;
          b.LogicOp = D3D12_LOGIC_OP_NOOP;
          b.RenderTargetWriteMask =
              static_cast<UINT8>(mode == 2 ? (i == target ? mask : 0) : mask);
          s.rtv.data.RTFormats[i] = DXGI_FORMAT_R8G8B8A8_UNORM;
        }
        s.depth.data.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
        s.depth.data.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        s.depth.data.StencilReadMask = 0xff;
        s.depth.data.StencilWriteMask = 0xff;
        s.depth.data.FrontFace = {D3D12_STENCIL_OP_KEEP, D3D12_STENCIL_OP_KEEP,
                                  D3D12_STENCIL_OP_KEEP,
                                  D3D12_COMPARISON_FUNC_ALWAYS};
        s.depth.data.BackFace = s.depth.data.FrontFace;
        s.rtv.data.NumRenderTargets = mode == 2 ? 8 : 1;
        s.mask.data = UINT_MAX;
        s.sample.data = {1, 0};
        const auto &root = descriptions[mesh ? 1 : 0]->Desc_1_1;
        D3D12_PIPELINE_STATE_STREAM_DESC desc{sizeof(s), &s};
        D3D12XBOX_SERIALIZE_GRAPHICS_PIPELINE_STATE out{};
        aco_compile_options options = ACO_COMPILE_OPTIONS_DEFAULT;
        outputBase = mode == 2 ? "aco-pso-rt" + std::to_string(target)
                     : mesh    ? "aco-pso-mesh"
                               : "aco-pso";
        outputBase += "-mask" + std::to_string(mask);
        hr = serialize(&desc, &root, &out, nullptr, "graphics_reference",
                       &options);
        if (hr < 0) {
          std::fprintf(stderr, "%s serialize: %08lx\n", outputBase.c_str(), hr);
          shutdown();
          return 6;
        }
        save("packet", out.pPacket);
        save("packet.meta", out.pMetaData);
        save("vs", out.VS.pGpuInstructions);
        save("vs.meta", out.VS.pMetaData);
        save("ps", out.PS.pGpuInstructions);
        save("ps.meta", out.PS.pMetaData);
        save("gs", out.GS.pGpuInstructions);
        save("gs.meta", out.GS.pMetaData);
        save("es", out.ES.pGpuInstructions);
        save("es.meta", out.ES.pMetaData);
        save("hs", out.HS.pGpuInstructions);
        save("hs.meta", out.HS.pMetaData);
        save("ls", out.LS.pGpuInstructions);
        save("ls.meta", out.LS.pMetaData);
        save("fs", out.FS.pGpuInstructions);
        save("fs.meta", out.FS.pMetaData);
        std::printf("%s\n", outputBase.c_str());
        std::fflush(stdout);
      }
    }
  }
  shutdown();
  for (auto root : roots)
    root->Release();
  FreeLibrary(d3d);
  FreeLibrary(dll);
  return 0;
}
