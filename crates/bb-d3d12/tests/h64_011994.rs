
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    depth: f32,
    mask: u32,
    water: f32,
    half: [f32; 2],
    far: f32,
    t: [f32; 3],
    i: [f32; 3],
    f: [f32; 3],
    g: [f32; 3],
    k: [f32; 2],
}

const W: u32 = 16;

fn scene(x: u32, y: u32) -> [f32; 4] {
    [(x as f32 + 0.5) / 16.0, (y as f32 + 0.5) / 16.0, 0.5 + 0.0625 * x as f32, 0.25 + 0.03125 * y as f32]
}

fn expected(c: &Case, x: u32, y: u32) -> [f32; 4] {
    let s = scene(x, y);
    let lin = 1.0 / (1.0 - c.depth);
    let masked = (c.mask >> (y & 15)) & 1 != 0;
    let (ins, t) = if masked && lin < 1.0 / (1.0 - c.water) {
        ([0.0f32; 3], [1.0f32; 3])
    } else {
        let near = |d: f32| (d - lin).abs() / d.max(f32::from_bits(0x3727c5ac)) < 0.25 && c.depth > 0.0;
        if near(c.half[0]) || near(c.half[1]) {
            ([c.k[0] * c.i[0] * c.k[1], c.k[0] * c.i[1] * c.k[1], c.k[0] * c.i[2] * c.k[1]], c.t)
        } else {
            let f = [c.k[1] * c.f[0], c.k[1] * c.f[1], c.k[1] * c.f[2]];
            ([c.k[0] * f[0] * c.k[1], c.k[0] * f[1] * c.k[1], c.k[0] * f[2] * c.k[1]], c.g)
        }
    };
    let lum = ins[0] * f32::from_bits(0x3e59999a) + ins[2] * f32::from_bits(0x3d93a92a) + ins[1] * f32::from_bits(0x3f372474);
    [ins[0] + s[0] * t[0], ins[1] + s[1] * t[1], ins[2] + s[2] * t[2], lum + s[3] * t[0].max(t[1]).max(t[2])]
}

fn translated() -> Option<String> {
    let dir = std::path::PathBuf::from(std::env::var_os("BLACKBEBE_CORPUS")?);
    let code = std::fs::read(dir.join("011994_cs_isa.bin")).ok()?;
    let packet: Vec<u32> = std::fs::read(dir.join("011994_sc_packet.bin")).ok()?.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let nt = [packet[3] & 0xFFFF, packet[3] >> 16, packet[4] & 0xFFFF];
    assert_eq!(nt, [8, 8, 1]);
    let ins = bb_shader::decode::decode(&code).expect("decode");
    let t = bb_shader::translate::with_code(&code, || bb_shader::translate::translate_compute_wave(&ins, packet[6], nt, packet[4] & 0x10_0000 != 0, false)).unwrap_or_else(|e| panic!("011994 stops: {}", e.0));
    Some(t.hlsl(0))
}

unsafe fn committed(dev: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut r) }.expect("resource");
    r.unwrap()
}

fn buffer_desc(width: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: width, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() }
}

fn barrier(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: unsafe { std::mem::transmute_copy(r) }, Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: before, StateAfter: after }) },
        ..Default::default()
    }
}

unsafe fn root_sig(dev: &ID3D12Device, params: &[D3D12_ROOT_PARAMETER1]) -> ID3D12RootSignature {
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: params.len() as u32, pParameters: params.as_ptr(), NumStaticSamplers: 0, pStaticSamplers: std::ptr::null(), Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED },
        },
    };
    let mut blob = None;
    unsafe {
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).expect("root signature");
        let blob = blob.unwrap();
        dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).unwrap()
    }
}

unsafe fn pipeline(dev: &ID3D12Device, root: &ID3D12RootSignature, dxil: &[u8]) -> ID3D12PipelineState {
    let pd = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr() as *const _, BytecodeLength: dxil.len() }, ..Default::default() };
    let pso: windows::core::Result<ID3D12PipelineState> = unsafe { dev.CreateComputePipelineState(&pd) };
    drop(std::mem::ManuallyDrop::into_inner(pd.pRootSignature));
    pso.expect("the PC refused the pipeline")
}

const FILL: &str = "cbuffer C : register(b0) { uint idx; uint kind; uint pat; uint pad; float4 a; float4 b; };\n\
[numthreads(4, 4, 4)]\nvoid main(uint3 id : SV_DispatchThreadID) {\n\
    float4 v = a;\n\
    if (pat == 1u) v = float4((id.x + 0.5f) / 16.0f, (id.y + 0.5f) / 16.0f, 0.5f + 0.0625f * id.x, 0.25f + 0.03125f * id.y);\n\
    if (pat == 2u) v = (id.x & 1u) == 0u ? a : b;\n\
    if (kind == 0u) { RWTexture2D<float4> t = ResourceDescriptorHeap[idx]; if (id.z == 0u) t[id.xy] = v; }\n\
    else if (kind == 1u) { RWTexture2DArray<float4> t = ResourceDescriptorHeap[idx]; t[id] = v; }\n\
    else { RWTexture3D<float4> t = ResourceDescriptorHeap[idx]; t[id] = v; }\n}\n";

const TEXTURES: [(u32, u32, u32, u32, u32, bool); 13] = [(0, 0, 16, 16, 1, false), (4, 0, 1, 1, 1, false), (5, 0, 16, 16, 1, false), (6, 0, 8, 8, 1, true), (8, 1, 64, 64, 1, false), (10, 0, 8, 8, 1, false), (12, 0, 8, 8, 1, true), (14, 2, 4, 4, 4, true), (15, 2, 4, 4, 4, true), (17, 0, 16, 16, 1, true), (20, 0, 1, 1, 1, false), (21, 0, 16, 16, 1, true), (22, 0, 16, 16, 1, true)];
const BUFFERS: [u32; 8] = [1, 2, 3, 9, 13, 16, 18, 19];
const BASE: u32 = 16;
const FILL_BASE: u32 = 48;

unsafe fn run(dev: &ID3D12Device, queue: &ID3D12CommandQueue, main: &ID3D12PipelineState, main_root: &ID3D12RootSignature, fill: &ID3D12PipelineState, fill_root: &ID3D12RootSignature, c: &Case) -> Vec<[f32; 4]> {
    unsafe {
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 64, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }).unwrap();
        let samplers: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, NumDescriptors: 2, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }).unwrap();
        let step = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let sstep = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER) as usize;
        let at = |k: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + k as usize * step };
        for (n, filter) in [D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_FILTER_MIN_MAG_MIP_POINT].into_iter().enumerate() {
            let sd = D3D12_SAMPLER_DESC { Filter: filter, AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, MaxLOD: 1000.0, ..Default::default() };
            dev.CreateSampler(&sd, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: samplers.GetCPUDescriptorHandleForHeapStart().ptr + n * sstep });
        }
        let cut = committed(dev, &buffer_desc(256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let raw_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER, Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 64, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } } };
        dev.CreateUnorderedAccessView(&cut, None, Some(&raw_uav), at(15));

        let mut data: std::collections::HashMap<u32, Vec<(u32, f32)>> = std::collections::HashMap::new();
        data.insert(1, vec![(76, 1.0 / 16.0), (80, 1.0 / 16.0), (8, 1.0), (12, 0.0), (56, c.far)]);
        data.insert(2, vec![(424, 1.0), (428, 0.0), (432, 0.125), (436, 0.125), (1264, 0.25), (1268, 0.5), (1280, 1.0), (1284, 0.1), (1288, 0.0), (2332, 10.0), (2944, 0.0)]);
        data.insert(3, vec![(900, f32::from_bits(1)), (904, f32::from_bits(1)), (1520, f32::from_bits(3))]);
        data.insert(9, vec![(200, 0.5)]);
        data.insert(13, vec![(576, 100.0), (592, 1.0), (596, 1.0)]);
        data.insert(16, vec![(0, c.k[0]), (4, c.k[1])]);
        let mut keep = Vec::new();
        for r in BUFFERS {
            let b = committed(dev, &buffer_desc(4096, D3D12_RESOURCE_FLAG_NONE), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            b.Map(0, None, Some(&mut p)).unwrap();
            let words = std::slice::from_raw_parts_mut(p as *mut u32, 1024);
            words.fill(0);
            for (off, v) in data.get(&r).cloned().unwrap_or_default() {
                words[off as usize / 4] = v.to_bits();
            }
            b.Unmap(0, None);
            let sd = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_SRV_DIMENSION_BUFFER, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 1024, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } } };
            dev.CreateShaderResourceView(&b, Some(&sd), at(BASE + r));
            keep.push(b);
        }

        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        list.SetDescriptorHeaps(&[Some(heap.clone()), Some(samplers.clone())]);
        list.SetComputeRootSignature(fill_root);
        list.SetPipelineState(fill);
        let mut textures = Vec::new();
        for (r, kind, w, h, d, four) in TEXTURES {
            let format = if four { DXGI_FORMAT_R32G32B32A32_FLOAT } else { DXGI_FORMAT_R32_FLOAT };
            let dim = if kind == 2 { D3D12_RESOURCE_DIMENSION_TEXTURE3D } else { D3D12_RESOURCE_DIMENSION_TEXTURE2D };
            let td = D3D12_RESOURCE_DESC { Dimension: dim, Width: w as u64, Height: h, DepthOrArraySize: d as u16, MipLevels: 1, Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..Default::default() };
            let t = committed(dev, &td, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let (uv_dim, sv_dim) = match kind {
                0 => (D3D12_UAV_DIMENSION_TEXTURE2D, D3D12_SRV_DIMENSION_TEXTURE2D),
                1 => (D3D12_UAV_DIMENSION_TEXTURE2DARRAY, D3D12_SRV_DIMENSION_TEXTURE2DARRAY),
                _ => (D3D12_UAV_DIMENSION_TEXTURE3D, D3D12_SRV_DIMENSION_TEXTURE3D),
            };
            let ua = match kind {
                0 => D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
                1 => D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2DArray: D3D12_TEX2D_ARRAY_UAV { MipSlice: 0, FirstArraySlice: 0, ArraySize: d, PlaneSlice: 0 } },
                _ => D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture3D: D3D12_TEX3D_UAV { MipSlice: 0, FirstWSlice: 0, WSize: d } },
            };
            let ud = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: format, ViewDimension: uv_dim, Anonymous: ua };
            let sa = match kind {
                0 => D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, PlaneSlice: 0, ResourceMinLODClamp: 0.0 } },
                1 => D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, FirstArraySlice: 0, ArraySize: d, PlaneSlice: 0, ResourceMinLODClamp: 0.0 } },
                _ => D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture3D: D3D12_TEX3D_SRV { MostDetailedMip: 0, MipLevels: 1, ResourceMinLODClamp: 0.0 } },
            };
            let sd = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: format, ViewDimension: sv_dim, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: sa };
            if r == 22 {
                dev.CreateUnorderedAccessView(&t, None, Some(&ud), at(BASE + r));
            } else {
                dev.CreateShaderResourceView(&t, Some(&sd), at(BASE + r));
                dev.CreateUnorderedAccessView(&t, None, Some(&ud), at(FILL_BASE + (textures.len() as u32)));
                let v3 = |v: [f32; 3], a: f32| [v[0], v[1], v[2], a];
                let (pat, a, b) = match r {
                    0 => (0u32, [c.depth; 4], [0.0; 4]),
                    4 | 20 => (0, [f32::from_bits(c.mask); 4], [0.0; 4]),
                    5 => (0, [c.water; 4], [0.0; 4]),
                    6 => (0, v3(c.t, 0.0), [0.0; 4]),
                    8 => (0, [0.3; 4], [0.0; 4]),
                    10 => (2, [c.half[0]; 4], [c.half[1]; 4]),
                    12 => (0, v3(c.i, 0.0), [0.0; 4]),
                    14 => (0, v3(c.f, 0.0), [0.0; 4]),
                    15 => (0, v3(c.g, 0.0), [0.0; 4]),
                    17 => (0, [0.0, 0.0, 1.0, 1.0], [0.0; 4]),
                    _ => (1, [0.0; 4], [0.0; 4]),
                };
                let mut consts = [FILL_BASE + textures.len() as u32, kind, pat, 0u32, 0, 0, 0, 0, 0, 0, 0, 0];
                for n in 0..4 {
                    consts[4 + n] = a[n].to_bits();
                    consts[8 + n] = b[n].to_bits();
                }
                list.SetComputeRoot32BitConstants(0, 12, consts.as_ptr() as *const _, 0);
                list.Dispatch(16, 16, 1);
                list.ResourceBarrier(&[barrier(&t, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
            }
            textures.push((r, t));
        }

        let cb = committed(dev, &buffer_desc(256, D3D12_RESOURCE_FLAG_NONE), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut p = std::ptr::null_mut();
        cb.Map(0, None, Some(&mut p)).unwrap();
        let words = std::slice::from_raw_parts_mut(p as *mut u32, 64);
        words.fill(0);
        for r in 0..23u32 {
            words[r as usize] = match r {
                7 => 0,
                11 => 1,
                _ => BASE + r,
            };
        }
        cb.Unmap(0, None);
        list.SetComputeRootSignature(main_root);
        list.SetPipelineState(main);
        list.SetComputeRootConstantBufferView(0, cb.GetGPUVirtualAddress());
        list.Dispatch(W / 8, W / 8, 1);
        let out = &textures.iter().find(|(r, _)| *r == 22).unwrap().1;
        list.ResourceBarrier(&[barrier(out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        let back = committed(dev, &buffer_desc((W * 256) as u64, D3D12_RESOURCE_FLAG_NONE), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&back),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32G32B32A32_FLOAT, Width: W, Height: W, Depth: 1, RowPitch: 256 } } },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(out), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        list.Close().unwrap();
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        if let Err(e) = dev.GetDeviceRemovedReason() {
            panic!("the device was removed: {e}");
        }
        let mut p = std::ptr::null_mut();
        back.Map(0, None, Some(&mut p)).unwrap();
        let px: Vec<[f32; 4]> = (0..(W * W) as usize).map(|i| (p as *const [f32; 4]).add(i).read()).collect();
        back.Unmap(0, None);
        drop((keep, cut));
        px
    }
}

const BASE_CASE: Case = Case { name: "", depth: 0.5, mask: 0, water: 0.9, half: [2.0, 2.0], far: 1.0e9, t: [0.5, 0.25, 0.75], i: [0.25, 0.5, 1.0], f: [0.125, 0.25, 0.5], g: [0.5, 0.75, 0.25], k: [2.0, 0.5] };

#[test]
fn translation_of_011994_gives_the_consoles_pixels() {
    let Some(hlsl) = translated() else {
        println!("skipped: BLACKBEBE_CORPUS (the folder with 011994_cs_isa.bin) not set");
        return;
    };
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    let dxil = bb_d3d12::dxc::compile(&hlsl, "cs_6_6").unwrap_or_else(|e| panic!("011994 does not compile: {e}"));
    let fill_dxil = bb_d3d12::dxc::compile(FILL, "cs_6_6").expect("the fill shader");
    let cases = [
        Case { name: "B: every bilateral tap valid", ..BASE_CASE },
        Case { name: "C+D: no half-resolution tap valid, froxels", half: [100.0, 100.0], ..BASE_CASE },
        Case { name: "A+B: masked pixels in front of the second depth on even rows", mask: 0x3F80_5555, ..BASE_CASE },
        Case { name: "B+C: valid taps in even half-resolution columns only (the 9-tap loop, lanes leaving at different passes)", half: [2.0, 100.0], ..BASE_CASE },
        Case { name: "sky + D: depth 0 (the ray-sphere branch), no tap valid", depth: 0.0, half: [100.0, 100.0], ..BASE_CASE },
        Case { name: "run 98 frame 2939's inputs: half-resolution fog never written (0), r16 = 0", t: [0.0; 3], i: [0.0; 3], k: [0.0, 0.0], ..BASE_CASE },
    ];
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return;
        }
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let cbv = [D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 99, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL }];
        let main_root = root_sig(&dev, &cbv);
        let consts = [D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 12 } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL }];
        let fill_root = root_sig(&dev, &consts);
        let main = pipeline(&dev, &main_root, &dxil);
        let fill = pipeline(&dev, &fill_root, &fill_dxil);
        let swapped = hlsl.replace("r21.Load(int3(uint2(v0, v1), 0))", "r21.Load(int3(uint2(v1, v0), 0))");
        assert_ne!(swapped, hlsl, "the scene read is not where the control expects it");
        let swapped = pipeline(&dev, &main_root, &bb_d3d12::dxc::compile(&swapped, "cs_6_6").expect("the control compiles"));
        let px = run(&dev, &queue, &swapped, &main_root, &fill, &fill_root, &cases[0]);
        let off = (0..W * W).filter(|&n| px[n as usize] != expected(&cases[0], n % W, n / W)).count();
        println!("control (scene read at the swapped pixel): {off} of {} pixels differ", W * W);
        assert!(off > 0, "the comparison does not see a thread reading another pixel");
        let mut all = true;
        for c in &cases {
            let px = run(&dev, &queue, &main, &main_root, &fill, &fill_root, c);
            let mut bad = 0;
            let mut first = None;
            for y in 0..W {
                for x in 0..W {
                    let (got, want) = (px[(y * W + x) as usize], expected(c, x, y));
                    let off = (0..4).any(|n| !((got[n] - want[n]).abs() <= 1.0e-5 * want[n].abs().max(1.0)));
                    if off {
                        bad += 1;
                        first.get_or_insert((x, y, got, want));
                    }
                }
            }
            let mean: f32 = px.iter().map(|p| (p[0] + p[1] + p[2]) / 3.0).sum::<f32>() / px.len() as f32;
            println!("{}: {} of {} pixels differ from the console's; mean rgb {mean:.4}; pixel (3, 5) {:?}{}", c.name, bad, W * W, px[(5 * W + 3) as usize], first.map(|(x, y, g, w)| format!("; first difference at ({x}, {y}): got {g:?}, console {w:?}")).unwrap_or_default());
            all &= bad == 0;
        }
        assert!(all, "the translation of 011994 gives other pixels than the console's");
    }
}

#[test]
fn derivative_quads_hold_the_consoles_threads() {
    use bb_shader::translate::h64;
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return;
        }
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
        let range = D3D12_DESCRIPTOR_RANGE1 { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV, NumDescriptors: 1, BaseShaderRegister: 0, RegisterSpace: 0, Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE, OffsetInDescriptorsFromTableStart: 0 };
        let params = [
            D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: &range } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
            D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 0, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC { Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR, AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, MaxLOD: 1000.0, ShaderRegister: 0, RegisterSpace: 0, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL, ..Default::default() };
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 2, pParameters: params.as_ptr(), NumStaticSamplers: 1, pStaticSamplers: &sampler, Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE } },
        };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).expect("root signature");
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).unwrap();
        let td = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 64, Height: 64, DepthOrArraySize: 1, MipLevels: 7, Format: DXGI_FORMAT_R8G8B8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default() };
        let tex = committed(&dev, &td, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }).unwrap();
        let sd = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 7, PlaneSlice: 0, ResourceMinLODClamp: 0.0 } } };
        dev.CreateShaderResourceView(&tex, Some(&sd), heap.GetCPUDescriptorHandleForHeapStart());
        let mut all = true;
        for n in [[8u32, 8, 1], [8, 4, 1], [4, 4, 2], [4, 8, 1], [16, 16, 1], [4, 4, 4], [2, 16, 1]] {
            let [x, y, z] = n;
            let t = x * y * z;
            let groups = 3u32;
            for remap in [true, false] {
                let (params, lines) = if remap {
                    h64::entry("r0.Sample(", n).expect("the rule takes the shape")
                } else {
                    ("uint3 bb_gid : SV_GroupID, uint3 bb_tid : SV_GroupThreadID, uint bb_gidx : SV_GroupIndex".into(), String::new())
                };
                let hlsl = format!(
                    "RWByteAddressBuffer o : register(u0);\nTexture2D<float4> tex : register(t0);\nSamplerState s : register(s0);\n[WaveSize(32)]\n[numthreads({x}, {y}, {z})]\nvoid main({params}) {{\n{lines}    uint g = bb_gidx;\n    uint q = g >> 2;\n    float2 px = float2(float((g & 1u) + 2u * (q % {hx}u)), float(((g >> 1) & 1u) + 2u * (q / {hx}u)));\n    float lod = tex.CalculateLevelOfDetailUnclamped(s, (px + 0.5f) * (4.0f / 64.0f));\n    uint at = (bb_gid.x * {t}u + g) * 32u;\n    o.Store4(at, uint4(g, QuadReadLaneAt(g, 0u), QuadReadLaneAt(g, 1u), QuadReadLaneAt(g, 2u)));\n    o.Store4(at + 16u, uint4(QuadReadLaneAt(g, 3u), asuint(lod), all(bb_tid == uint3(g % {x}u, (g / {x}u) % {y}u, g / {xy}u)) ? 1u : 0u, 0u));\n}}\n",
                    hx = x / 2,
                    xy = x * y
                );
                let dxil = bb_d3d12::dxc::compile(&hlsl, "cs_6_6").unwrap_or_else(|e| panic!("{e}\n{hlsl}"));
                let pd = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr() as *const _, BytecodeLength: dxil.len() }, ..Default::default() };
                let pso: ID3D12PipelineState = dev.CreateComputePipelineState(&pd).expect("pipeline");
                drop(std::mem::ManuallyDrop::into_inner(pd.pRootSignature));
                let bytes = (groups * t * 32) as u64;
                let dst = committed(&dev, &buffer_desc(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                let back = committed(&dev, &buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&root);
                list.SetPipelineState(&pso);
                list.SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
                list.SetComputeRootUnorderedAccessView(1, dst.GetGPUVirtualAddress());
                list.Dispatch(groups, 1, 1);
                list.ResourceBarrier(&[barrier(&dst, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyResource(&back, &dst);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
                let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                queue.Signal(&fence, 1).unwrap();
                fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
                let mut p = std::ptr::null_mut();
                back.Map(0, None, Some(&mut p)).unwrap();
                let w = std::slice::from_raw_parts(p as *const u32, (bytes / 4) as usize).to_vec();
                back.Unmap(0, None);
                let (mut quads, mut lods, mut ids) = (0u32, 0u32, 0u32);
                for i in 0..(groups * t) as usize {
                    let e = &w[i * 8..i * 8 + 8];
                    let g = e[0];
                    quads += (0..4u32).all(|k| e[1 + k as usize] == (g & !3) | k) as u32;
                    lods += ((f32::from_bits(e[5]) - 2.0).abs() < 1.0e-3) as u32;
                    ids += e[6];
                }
                let total = groups * t;
                println!("numthreads {n:?} {}: PC quads holding console threads 4q..4q+3 in order {quads} of {total}; level of detail 2 (the console's quad) in {lods}; bb_tid g's own in {ids}", if remap { "with H64's order" } else { "PC order (before)" });
                if remap {
                    all &= quads == total && lods == total && ids == total;
                }
            }
        }
        assert!(all, "a PC quad does not hold the console's threads with H64's order");
    }
}
