use std::mem::ManuallyDrop;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const LANES: usize = 64;
const CASES: [([f32; 2], f32, [i32; 2], [f32; 8]); 8] = [
    ([0.25, 0.25], 0.0, [2, -1], [22.0, 23.0, 13.0, 12.0, 14.0, 15.0, 5.0, 4.0]),
    ([0.625, 0.625], 1.0, [-2, 1], [133.0, 134.0, 124.0, 123.0, 0.0, 0.0, 132.0, 131.0]),
    ([0.0, 0.0], 0.0, [1, 1], [0.0, 1.0, 0.0, 0.0, 11.0, 12.0, 2.0, 1.0]),
    ([1.0, 1.0], 1.0, [-1, -1], [0.0, 0.0, 0.0, 134.0, 133.0, 134.0, 124.0, 123.0]),
    ([0.75, 0.75], 2.0, [-1, -1], [0.0, 0.0, 0.0, 212.0, 211.0, 212.0, 202.0, 201.0]),
    ([0.25, 0.25], 0.499, [-1, 0], [111.0, 112.0, 102.0, 101.0, 0.0, 111.0, 101.0, 0.0]),
    ([f32::from_bits(0.1875f32.to_bits() - 1), 0.1875], 0.0, [-2, 2], [22.0, 23.0, 13.0, 12.0, 0.0, 41.0, 31.0, 0.0]),
    ([0.375, 0.375], 99.0, [1, 0], [211.0, 212.0, 202.0, 201.0, 212.0, 0.0, 0.0, 202.0]),
];

fn translated() -> String {
    let words: [u32; 14] = [
        0xbe8a0304, 0xbe8b0380, 0xf40c0805, 0xfa000040,
        0xb01c01b6, 0x921d9682, 0xbe9e04ff, 0x18500000,
        0xf1100108, 0x00e80413, 0xf150010a, 0x00e80801, 0x00151413, 0xbf810000,
    ];
    let bytes = words.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let code = bb_shader::decode::decode(&bytes).unwrap();
    let t = bb_shader::translate::translate_compute_wave(&code, 0x90, [LANES as u32, 1, 1], false, false).unwrap();
    assert_eq!(t.resources, [bb_shader::translate::Resource::TableTextureGather { user: 0, offset: 64, index: None }]);
    let cases = CASES.iter().map(|(uv, lod, off, _)| {
        let packed = off[0] as u32 & 63 | (off[1] as u32 & 63) << 8;
        format!("uint4({}u, {}u, {}u, {packed}u)", uv[0].to_bits(), uv[1].to_bits(), lod.to_bits())
    }).collect::<Vec<_>>().join(", ");
    let mut h = t.hlsl(0);
    h.insert_str(h.find("float4 g32out").unwrap(), &format!("uint4 cases[8] = {{{cases}}};\nuint4 datum = cases[bb_gidx & 7u]; v19 = datum.x; v20 = datum.y; v21 = datum.z; v1 = datum.w;\n"));
    h.insert_str(h.rfind('}').unwrap(), "output.Store4(bb_gidx * 32u, uint4(v4, v5, v6, v7));\noutput.Store4(bb_gidx * 32u + 16u, uint4(v8, v9, v10, v11));\n");
    format!("RWByteAddressBuffer output : register(u0);\n{h}")
}

fn resource(dev: &ID3D12Device, heap: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let mut out = None;
    unsafe { dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut out) }.unwrap();
    out.unwrap()
}

fn buffer(bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() }
}

fn transition(list: &ID3D12GraphicsCommandList, res: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) {
    let mut barriers = [D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: ManuallyDrop::new(Some(res.clone())), Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: before, StateAfter: after }) }, ..Default::default() }];
    unsafe {
        list.ResourceBarrier(&barriers);
        ManuallyDrop::drop(&mut (*barriers[0].Anonymous.Transition).pResource);
    }
}

#[test]
fn translated_explicit_gathers_read_ordered_texels_at_the_requested_view_mip() {
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).expect("gather readback needs a D3D12 device");
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let parameters = [
            D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 99, Num32BitValues: 14 } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
            D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 0, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
        ];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC { Version: D3D_ROOT_SIGNATURE_VERSION_1_1, Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 2, pParameters: parameters.as_ptr(), Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED, ..Default::default() } } };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())).unwrap();
        bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
        let hlsl = translated();
        let dxil = bb_d3d12::dxc::compile(&hlsl, "cs_6_6").unwrap_or_else(|e| panic!("{e}\n{hlsl}"));
        let pd = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr().cast(), BytecodeLength: dxil.len() }, ..Default::default() };
        let pso: ID3D12PipelineState = dev.CreateComputePipelineState(&pd).unwrap();
        drop(ManuallyDrop::into_inner(pd.pRootSignature));

        let tex_desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 8, Height: 8, DepthOrArraySize: 1, MipLevels: 3, Format: DXGI_FORMAT_R32G32B32A32_FLOAT, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default() };
        let tex = resource(&dev, D3D12_HEAP_TYPE_DEFAULT, &tex_desc, D3D12_RESOURCE_STATE_COPY_DEST);
        let mut footprints = [D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); 3];
        let mut total = 0;
        dev.GetCopyableFootprints(&tex_desc, 0, 3, 0, Some(footprints.as_mut_ptr()), None, None, Some(&mut total));
        let upload = resource(&dev, D3D12_HEAP_TYPE_UPLOAD, &buffer(total, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut ptr = std::ptr::null_mut();
        upload.Map(0, None, Some(&mut ptr)).unwrap();
        for (mip, f) in footprints.iter().enumerate() {
            for y in 0..f.Footprint.Height {
                for x in 0..f.Footprint.Width {
                    let red = (100 * mip as u32 + 10 * y + x + 1) as f32;
                    let off = f.Offset as usize + (y * f.Footprint.RowPitch + x * 16) as usize;
                    ptr.cast::<u8>().add(off).cast::<[f32; 4]>().write([red, red + 1000.0, -red, 1.0]);
                }
            }
        }
        upload.Unmap(0, None);
        let size = (LANES * 32) as u64;
        let dst = resource(&dev, D3D12_HEAP_TYPE_DEFAULT, &buffer(size * 3, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let back = resource(&dev, D3D12_HEAP_TYPE_READBACK, &buffer(size * 3, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COPY_DEST);
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 3, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }).unwrap();
        let cpu = heap.GetCPUDescriptorHandleForHeapStart();
        let increment = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        for base in [0u32, 1] {
            let srv = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: tex_desc.Format, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: base, MipLevels: 3 - base, PlaneSlice: 0, ResourceMinLODClamp: 0.0 } } };
            dev.CreateShaderResourceView(&tex, Some(&srv), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + increment * (base as usize + 1) });
        }

        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso).unwrap();
        for (mip, f) in footprints.iter().enumerate() {
            let src = D3D12_TEXTURE_COPY_LOCATION { pResource: ManuallyDrop::new(Some(upload.clone())), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *f } };
            let target = D3D12_TEXTURE_COPY_LOCATION { pResource: ManuallyDrop::new(Some(tex.clone())), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: mip as u32 } };
            list.CopyTextureRegion(&target, 0, 0, 0, &src, None);
            drop(ManuallyDrop::into_inner(src.pResource));
            drop(ManuallyDrop::into_inner(target.pResource));
        }
        transition(&list, &tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&root);
        for (dispatch, (srv, view_min)) in [(1u32, 0u32), (1, 384), (2, 0)].into_iter().enumerate() {
            let mut constants = [0u32; 14];
            constants[0] = srv;
            constants[4] = view_min;
            list.SetComputeRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(1, dst.GetGPUVirtualAddress() + size * dispatch as u64);
            list.Dispatch(1, 1, 1);
        }
        transition(&list, &dst, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
        list.CopyResource(&back, &dst);
        list.Close().unwrap();
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        let mut ptr = std::ptr::null_mut();
        back.Map(0, None, Some(&mut ptr)).unwrap();
        let values = std::slice::from_raw_parts(ptr.cast::<[f32; 8]>(), LANES * 3).to_vec();
        back.Unmap(0, None);

        for lane in 0..LANES {
            assert_eq!(values[lane], CASES[lane & 7].3, "base view lane {lane}");
        }
        for lane in (0..LANES).step_by(8) {
            assert_eq!(values[LANES + lane], [211.0, 212.0, 202.0, 201.0, 0.0, 0.0, 0.0, 0.0], "texture minimum 1.5 lane {lane}");
            assert_eq!(values[2 * LANES + lane], [111.0, 112.0, 102.0, 101.0, 103.0, 104.0, 0.0, 0.0], "base mip one, relative LOD zero lane {lane}");
            assert_eq!(values[2 * LANES + lane + 1], [211.0, 212.0, 202.0, 201.0, 0.0, 0.0, 0.0, 0.0], "base mip one, relative LOD one lane {}", lane + 1);
        }
        println!("88 lane results matched across the base view, Q4.8 texture minimum, and nonzero base mip");
    }
}
