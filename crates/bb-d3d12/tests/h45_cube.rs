
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const ARR_LZ: [u32; 25] = [
    0xBE850380,
    0xF40C0202, 0xFA000000,
    0xF4080402, 0xFA000020,
    0xD5470005, 0x040A0903,
    0xD5450006, 0x040A0903,
    0xD5460007, 0x040A0903,
    0xD5440003, 0x040A0903,
    0x7E004700,
    0xD5AA0105, 0x00000105,
    0x58140700, 0x41000000,
    0x5A100B06, 0x3FC00000,
    0x5A120B07, 0x3FC00000,
    0xF09C0F18, 0x00820008,
    0xBF810000,
];

const N: u32 = 8;
const CUBES: u32 = 2;
const SET: u32 = 4096;

unsafe fn buffer(dev: &ID3D12Device, width: u64, flags: D3D12_RESOURCE_FLAGS, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let h = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: width, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }.expect("buffer");
    r.unwrap()
}

fn barrier(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: unsafe { std::mem::transmute_copy(r) }, Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: before, StateAfter: after }) },
        ..Default::default()
    }
}

fn translated() -> (String, String, String) {
    let bytes: Vec<u8> = ARR_LZ.iter().flat_map(|w| w.to_le_bytes()).collect();
    let ins = bb_shader::decode::decode(&bytes).expect("decode");
    bb_shader::translate::h45::cube_force(true);
    let t = bb_shader::translate::translate_compute(&ins, 0x10 << 1 | 1 << 7, [64, 1, 1]).unwrap_or_else(|e| panic!("the translator stops: {}", e.0));
    assert!(t.resources.iter().any(|r| matches!(r, bb_shader::translate::Resource::TableTexture { dim: 3, .. })), "{:?}", t.resources);
    let h = t.hlsl(0);
    assert!(h.contains("TextureCubeArray<float4> r"), "the texture is not declared a cube array:\n{h}");
    let lines: Vec<&str> = h.lines().collect();
    let first = lines.iter().position(|l| l.contains("float3 q")).expect("the first V_CUBE line");
    let last = lines.iter().rposition(|l| l.contains("= asuint(c")).expect("the sample's last write");
    let body: String = lines[first..=last].iter().map(|l| format!("{l}\n")).collect();
    let at = body.find(".SampleLevel(").expect("the sample");
    let tex: String = body[..at].chars().rev().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().chars().rev().collect();
    let smp: String = body[at + ".SampleLevel(".len()..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
    (body, tex, smp)
}

const CENTRE: &str = "float3 centre(uint f, uint i, uint j) {\n    float2 p = (float2(i, j) + 0.5f) / 4.0f - 1.0f;\n    return f == 0u ? float3(1.0f, -p.y, -p.x) : f == 1u ? float3(-1.0f, -p.y, p.x) : f == 2u ? float3(p.x, 1.0f, p.y) : f == 3u ? float3(p.x, -1.0f, -p.y) : f == 4u ? float3(p.x, -p.y, 1.0f) : float3(-p.x, -p.y, -1.0f);\n}\n";

#[test]
fn cube_sample_reads_the_pcs_texel() {
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    let (body, tex, smp) = translated();
    println!("the translator's lines:\n{body}");
    let hlsl = format!(
        "RWByteAddressBuffer o : register(u0);\nTextureCubeArray<float4> {tex} : register(t0);\nTextureCube<float4> ref0 : register(t1);\nTextureCube<float4> ref1 : register(t2);\nSamplerState {smp} : register(s0);\n\
         uint pack(float4 c) {{ return uint(c.x * 255.0f + 0.5f) | (uint(c.y * 255.0f + 0.5f) << 8) | (uint(c.z * 255.0f + 0.5f) << 16); }}\n{CENTRE}\
         [numthreads(64, 1, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) {{\n    uint n = id.x;\n    uint m = n % {SET}u;\n    float3 d;\n    uint cube = (m / 3u) & 1u;\n\
         if (n < {SET}u) {{\n        // Set 1: directions of every length and sign.\n        d = float3((float((m * 7u) % 31u) - 15.0f) * 0.337f + 0.013f, (float((m * 13u) % 29u) - 14.0f) * 0.291f + 0.007f, (float((m * 5u) % 23u) - 11.0f) * 0.353f + 0.003f);\n    }} else {{\n        // Set 2: through the centre of texel (i, j) of face f, at lengths 0.3 .. 1.5.\n        d = centre((m >> 6) % 6u, m & 7u, (m >> 3) & 7u) * (0.3f + 0.2f * float(m % 7u));\n        cube = (m / 384u) & 1u;\n    }}\n\
         // The cube's number with a fraction (the code rounds it to the nearest).\n    float slice = float(cube) + 0.25f * (float(m % 3u) - 1.0f);\n\
         uint v0 = asuint(slice), v1 = 0u, v2 = asuint(d.z), v3 = asuint(d.x), v4 = asuint(d.y), v5 = 0u, v6 = 0u, v7 = 0u, v8 = 0u, v9 = 0u, v10 = 0u;\n\
         {body}\
         float4 pc = cube == 0u ? ref0.SampleLevel({smp}, d, 0.0f) : ref1.SampleLevel({smp}, d, 0.0f);\n\
         o.Store4(n * 16u, uint4(pack(float4(asfloat(v0), asfloat(v1), asfloat(v2), asfloat(v3))), pack(pc), 0u, 0u));\n}}\n"
    );
    let dxil = match bb_d3d12::dxc::compile(&hlsl, "cs_6_6") {
        Ok(d) => d,
        Err(e) => panic!("the shader did not compile: {e}\n{hlsl}"),
    };
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return;
        }
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let range = D3D12_DESCRIPTOR_RANGE1 { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV, NumDescriptors: 3, BaseShaderRegister: 0, RegisterSpace: 0, Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE, OffsetInDescriptorsFromTableStart: 0 };
        let params = [
            D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: &range } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
            D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 0, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC { Filter: D3D12_FILTER_MIN_MAG_MIP_POINT, AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, MaxLOD: 1000.0, ShaderRegister: 0, RegisterSpace: 0, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL, ..Default::default() };
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 2, pParameters: params.as_ptr(), NumStaticSamplers: 1, pStaticSamplers: &sampler, Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE } },
        };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).expect("root signature");
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).unwrap();
        let pd = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr() as *const _, BytecodeLength: dxil.len() }, ..Default::default() };
        let pso: windows::core::Result<ID3D12PipelineState> = dev.CreateComputePipelineState(&pd);
        drop(std::mem::ManuallyDrop::into_inner(pd.pRootSignature));
        let pso = pso.expect("the PC refused the pipeline");

        let slices = 6 * CUBES;
        let td = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: N as u64, Height: N, DepthOrArraySize: slices as u16, MipLevels: 1, Format: DXGI_FORMAT_R8G8B8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default() };
        let mut texture: Option<ID3D12Resource> = None;
        dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &td, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut texture).expect("texture");
        let texture = texture.unwrap();
        let up = buffer(&dev, slices as u64 * 2048, D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut p = std::ptr::null_mut();
        up.Map(0, None, Some(&mut p)).unwrap();
        let bytes = std::slice::from_raw_parts_mut(p as *mut u8, slices as usize * 2048);
        for s in 0..slices {
            for y in 0..N {
                for x in 0..N {
                    let at = (s * 2048 + y * 256 + x * 4) as usize;
                    bytes[at..at + 4].copy_from_slice(&texel(s, x, y));
                }
            }
        }
        up.Unmap(0, None);

        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 3, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }).unwrap();
        let step = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let h0 = heap.GetCPUDescriptorHandleForHeapStart();
        let array = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, First2DArrayFace: 0, NumCubes: CUBES, ResourceMinLODClamp: 0.0 } },
        };
        dev.CreateShaderResourceView(&texture, Some(&array), h0);
        let cube0 = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURECUBE,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { TextureCube: D3D12_TEXCUBE_SRV { MostDetailedMip: 0, MipLevels: 1, ResourceMinLODClamp: 0.0 } },
        };
        dev.CreateShaderResourceView(&texture, Some(&cube0), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h0.ptr + step });
        let td1 = D3D12_RESOURCE_DESC { DepthOrArraySize: 6, ..td };
        let mut second: Option<ID3D12Resource> = None;
        dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &td1, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut second).expect("texture");
        let second = second.unwrap();
        dev.CreateShaderResourceView(&second, Some(&cube0), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h0.ptr + 2 * step });

        let threads = 2 * SET;
        let out_bytes = threads as u64 * 16;
        let dst = buffer(&dev, out_bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let back = buffer(&dev, out_bytes, D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        for s in 0..slices {
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&up),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: s as u64 * 2048, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: N, Height: N, Depth: 1, RowPitch: 256 } } },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&texture), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s } };
            list.CopyTextureRegion(&to, 0, 0, 0, &src, None);
            if s >= 6 {
                let to = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&second), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s - 6 } };
                list.CopyTextureRegion(&to, 0, 0, 0, &src, None);
            }
        }
        list.ResourceBarrier(&[barrier(&texture, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE), barrier(&second, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&root);
        list.SetPipelineState(&pso);
        list.SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
        list.SetComputeRootUnorderedAccessView(1, dst.GetGPUVirtualAddress());
        list.Dispatch(threads / 64, 1, 1);
        list.ResourceBarrier(&[barrier(&dst, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyResource(&back, &dst);
        list.Close().unwrap();
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        assert!(dev.GetDeviceRemovedReason().is_ok(), "the device was removed");
        let mut p = std::ptr::null_mut();
        back.Map(0, None, Some(&mut p)).unwrap();
        let out: Vec<[u32; 4]> = (0..threads as usize).map(|i| (p as *const [u32; 4]).add(i).read()).collect();
        back.Unmap(0, None);

        let mut same = 0u32;
        let mut edge = 0u32;
        let mut seen = std::collections::BTreeSet::new();
        for (n, e) in out.iter().enumerate().take(SET as usize) {
            let m = n as u32;
            let mut a = [(((m * 7) % 31) as f32 - 15.0) * 0.337 + 0.013, (((m * 13) % 29) as f32 - 14.0) * 0.291 + 0.007, (((m * 5) % 23) as f32 - 11.0) * 0.353 + 0.003].map(f32::abs);
            a.sort_by(|x, y| y.partial_cmp(x).unwrap());
            let tie = (a[0] - a[1]) <= a[0] * 1e-6;
            if e[0] == e[1] {
                same += 1;
            } else {
                println!("set 1, thread {n}: translated {:06x}, the PC's cube sample {:06x}; the direction's two largest components {} and {}{}", e[0], e[1], a[0], a[1], if tie { " (an edge of the cube)" } else { "" });
                edge += tie as u32;
            }
            seen.insert(e[1]);
        }
        let faces: std::collections::BTreeSet<u32> = seen.iter().map(|t| (t & 0xFF) / 16).collect();
        println!("set 1: {same} of {SET} directions read the texel the PC's own TextureCube.SampleLevel reads, {edge} more lie on an edge of the cube (the code's face, the texel across the edge); {} different texels on {} slices were read", seen.len(), faces.len());
        let (mut right, mut pc_right) = (0, 0);
        for m in 0..SET {
            let e = out[(SET + m) as usize];
            let (f, i, j, cube) = ((m >> 6) % 6, m & 7, (m >> 3) & 7, (m / 384) & 1);
            let t = texel(cube * 6 + f, i, j);
            let want = t[0] as u32 | (t[1] as u32) << 8 | (t[2] as u32) << 16;
            right += (e[0] == want) as u32;
            pc_right += (e[1] == want) as u32;
            if e[0] != want && right + 8 > m {
                println!("set 2, cube {cube} face {f} texel ({i}, {j}): translated {:06x}, the PC's cube sample {:06x}, made for {want:06x}", e[0], e[1]);
            }
        }
        println!("set 2: {right} of {SET} translated samples read the texel (cube, face, column, row) their direction was made for; the PC's own cube sample does in {pc_right}");
        assert!(faces.len() == 12, "set 1 did not reach every face of both cubes");
        assert!(same + edge == SET && edge <= 4, "a translated cube sample read another texel than the PC's own cube sample");
        assert!(right == SET && pc_right == SET, "a cube sample read another texel than the one its direction was made for");
    }
}

fn texel(s: u32, x: u32, y: u32) -> [u8; 4] {
    [(s * 16 + 3) as u8, (x * 16 + 5) as u8, (y * 16 + 7) as u8, 255]
}
