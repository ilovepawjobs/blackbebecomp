use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

unsafe fn resource(dev: &ID3D12Device, heap: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let mut result = None;
    unsafe { dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut result) }.unwrap();
    result.unwrap()
}

fn buffer(bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() }
}

fn translated(dim: u32, nsa: bool, g16: bool, clamp: bool) -> String {
    let gradients: u32 = [1, 2, 3, 3, 1, 2][dim as usize];
    let grad_words = 2 * if g16 { gradients.div_ceil(2) } else { gradients };
    let mut words = vec![0xBE850380, 0xF40C0202, 0xFA000000, 0xF4080402, 0xFA000020];
    let op = if clamp { 0xF08C0F00 } else { 0xF0880F00 } | g16 as u32;
    if nsa && g16 {
        words.extend([op | dim << 3 | 2, 0x00820403, 0x01020004]);
    } else if nsa {
        words.extend([op | dim << 3 | 4, 0x00820405, 0x00040306, 0x00000102]);
    } else {
        words.extend([op | dim << 3, 0x00820414]);
    }
    words.push(0xBF810000);
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let code = bb_shader::decode::decode(&bytes).unwrap();
    let t = bb_shader::translate::translate_compute(&code, 0x10 << 1 | 1 << 7, [48 * gradients, 1, 1]).unwrap();
    let ty = ["1D", "2D", "3D", "Cube", "1DArray", "2DArray"][dim as usize];
    let mut h = t.hlsl(0);
    let constants = h.find("cbuffer BbDraw").unwrap();
    let end = constants + h[constants..].find('\n').unwrap();
    h.replace_range(constants..end, "static uint4 bb_index[1], bb_strides[1], bb_user_data[4]; static uint bb_base_vertex, bb_base_instance;");
    let old = format!("Texture{ty}<float4> r0 = ResourceDescriptorHeap[bb_index[0][0]];");
    assert!(h.contains(&old), "{h}");
    h = h.replace(&old, &format!("Texture{ty}<float4> r0 = tex;"));
    let old = "SamplerState r1 = SamplerDescriptorHeap[bb_index[0][1]];";
    assert!(h.contains(old), "{h}");
    h = h.replace(old, "SamplerState r1 = samp;");
    let body = [1, 2, 3, 3, 2, 3][dim as usize];
    let slots: Vec<u32> = if nsa && g16 { vec![3, 4, 0, 2, 1] } else if nsa { vec![5, 6, 3, 4, 0, 2, 1] } else { (20..20 + grad_words + body + 1).collect() };
    let mut init = String::from("float lods[4] = {0.0f, 1.0f, 2.25f, 3.5f}; float clamps[6] = {-2.0f, 0.0f, 1.0f, 1.5f, 2.75f, 5.0f};\n");
    let component = |k: u32| format!("(bb_gidx / 24u == {k}u ? exp2(lods[(bb_gidx % 24u) / 6u]) / {}.0f : 0.0f)", [16, 8, 4][(k % gradients) as usize]);
    for direction in 0..2 {
        if g16 {
            for word in 0..gradients.div_ceil(2) {
                let halves: Vec<String> = (0..2).map(|part| {
                    let k = word * 2 + part;
                    if k < gradients { format!("f32tof16({})", component(direction * gradients + k)) } else { "0x7E00u".into() }
                }).collect();
                init.push_str(&format!("v{} = ({} & 0xFFFFu) | ({} << 16);\n", slots[(direction * gradients.div_ceil(2) + word) as usize], halves[0], halves[1]));
            }
        } else {
            for k in 0..gradients {
                init.push_str(&format!("v{} = asuint({});\n", slots[(direction * gradients + k) as usize], component(direction * gradients + k)));
            }
        }
    }
    for k in 0..body {
        let value = if matches!(dim, 4 | 5) && k == body - 1 { "float(bb_gidx & 1u)" } else { "0.5f" };
        init.push_str(&format!("v{} = asuint({value});\n", slots[(grad_words + k) as usize]));
    }
    if clamp {
        init.push_str(&format!("v{} = asuint(clamps[bb_gidx % 6u]);\n", slots.last().unwrap()));
    }
    let call = h.find("float4 c20 =").unwrap();
    h.insert_str(call, &init);
    let end = h.rfind('}').unwrap();
    format!("Texture{ty}<float4> tex : register(t0); SamplerState samp : register(s0); RWByteAddressBuffer output : register(u0);\n{}output.Store4(bb_gidx * 16u, uint4(v4, v5, v6, v7));\n}}", &h[..end])
}

#[test]
fn translated_gradient_clamp_selects_mips() {
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).expect("sampling test needs a device");
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let ranges = [
            D3D12_DESCRIPTOR_RANGE1 { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV, NumDescriptors: 1, OffsetInDescriptorsFromTableStart: 0, ..Default::default() },
            D3D12_DESCRIPTOR_RANGE1 { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV, NumDescriptors: 1, OffsetInDescriptorsFromTableStart: 1, ..Default::default() },
        ];
        let param = D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL };
        let sampler = D3D12_STATIC_SAMPLER_DESC { Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR, AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP, MaxAnisotropy: 1, ComparisonFunc: D3D12_COMPARISON_FUNC_ALWAYS, MinLOD: 0.0, MaxLOD: 4.0, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL, ..Default::default() };
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC { Version: D3D_ROOT_SIGNATURE_VERSION_1_1, Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: &param, NumStaticSamplers: 1, pStaticSamplers: &sampler, ..Default::default() } } };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())).unwrap();
        for (dim, nsa, g16, clamp) in [(0, false), (1, false), (2, false), (4, false), (5, false), (1, true)].into_iter().flat_map(|(dim, nsa)| [(dim, nsa, false, false), (dim, nsa, false, true), (dim, nsa, true, false), (dim, nsa, true, true)]) {
            let lanes = 48 * [1, 2, 3, 3, 1, 2][dim as usize];
            let h = translated(dim, nsa, g16, clamp);
            bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
            let dxil = bb_d3d12::dxc::compile(&h, "cs_6_6").unwrap_or_else(|e| panic!("{e}\n{h}"));
            let pd = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr().cast(), BytecodeLength: dxil.len() }, ..Default::default() };
            let pso: ID3D12PipelineState = dev.CreateComputePipelineState(&pd).unwrap();
            drop(std::mem::ManuallyDrop::into_inner(pd.pRootSignature));
            let array = matches!(dim, 4 | 5);
            let tex_desc = D3D12_RESOURCE_DESC { Dimension: if matches!(dim, 0 | 4) { D3D12_RESOURCE_DIMENSION_TEXTURE1D } else if dim == 2 { D3D12_RESOURCE_DIMENSION_TEXTURE3D } else { D3D12_RESOURCE_DIMENSION_TEXTURE2D }, Width: 16, Height: if matches!(dim, 0 | 4) { 1 } else { 8 }, DepthOrArraySize: if dim == 2 { 4 } else if array { 2 } else { 1 }, MipLevels: 5, Format: DXGI_FORMAT_R32G32B32A32_FLOAT, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default() };
            let tex = resource(&dev, D3D12_HEAP_TYPE_DEFAULT, &tex_desc, D3D12_RESOURCE_STATE_COPY_DEST);
            let n = if array { 10 } else { 5 };
            let mut fp = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
            let mut rows = vec![0; n];
            let mut total = 0;
            dev.GetCopyableFootprints(&tex_desc, 0, n as u32, 0, Some(fp.as_mut_ptr()), Some(rows.as_mut_ptr()), None, Some(&mut total));
            let upload = resource(&dev, D3D12_HEAP_TYPE_UPLOAD, &buffer(total, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut ptr = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut ptr)).unwrap();
            for (s, f) in fp.iter().enumerate() {
                let mip = (s % 5) as f32;
                let slice = (s / 5) as f32;
                for z in 0..f.Footprint.Depth {
                    for y in 0..rows[s] {
                        for x in 0..f.Footprint.Width {
                            let offset = f.Offset as usize + ((z * rows[s] + y) * f.Footprint.RowPitch + x * 16) as usize;
                            (ptr.cast::<u8>().add(offset).cast::<[f32; 4]>()).write([mip, 10.0 * mip + slice, 100.0 + mip, 1.0]);
                        }
                    }
                }
            }
            upload.Unmap(0, None);
            let dst = resource(&dev, D3D12_HEAP_TYPE_DEFAULT, &buffer(lanes * 16, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let back = resource(&dev, D3D12_HEAP_TYPE_READBACK, &buffer(lanes * 16, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 2, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }).unwrap();
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            dev.CreateShaderResourceView(&tex, None, cpu);
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER, Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { NumElements: (lanes * 4) as u32, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() } } };
            dev.CreateUnorderedAccessView(&dst, None, Some(&uav), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize });
            let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            for (s, f) in fp.iter().enumerate() {
                let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::ManuallyDrop::new(Some(upload.clone())), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *f } };
                let target = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::ManuallyDrop::new(Some(tex.clone())), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s as u32 } };
                list.CopyTextureRegion(&target, 0, 0, 0, &src, None);
                drop(std::mem::ManuallyDrop::into_inner(src.pResource));
                drop(std::mem::ManuallyDrop::into_inner(target.pResource));
            }
            let transition = |r: &ID3D12Resource, before, after| D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::ManuallyDrop::new(Some(r.clone())), Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: before, StateAfter: after }) }, ..Default::default() };
            let barrier = transition(&tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            list.ResourceBarrier(std::slice::from_ref(&barrier));
            drop(std::mem::ManuallyDrop::into_inner(std::mem::ManuallyDrop::into_inner(barrier.Anonymous.Transition).pResource));
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
            list.Dispatch(1, 1, 1);
            let barrier = transition(&dst, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
            list.ResourceBarrier(std::slice::from_ref(&barrier));
            drop(std::mem::ManuallyDrop::into_inner(std::mem::ManuallyDrop::into_inner(barrier.Anonymous.Transition).pResource));
            list.CopyResource(&back, &dst);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            let mut ptr = std::ptr::null_mut();
            back.Map(0, None, Some(&mut ptr)).unwrap();
            let values = std::slice::from_raw_parts(ptr.cast::<[f32; 4]>(), lanes as usize).to_vec();
            back.Unmap(0, None);
            for (lane, value) in values.iter().enumerate() {
                let lod = [0.0f32, 1.0, 2.25, 3.5][(lane % 24) / 6];
                let minimum = if clamp { [-2.0f32, 0.0, 1.0, 1.5, 2.75, 5.0][lane % 6] } else { 0.0 };
                let mip = lod.max(minimum).clamp(0.0, 4.0);
                let slice = if array { (lane & 1) as f32 } else { 0.0 };
                let expected = [mip, 10.0 * mip + slice, 100.0 + mip, 1.0];
                for k in 0..4 {
                    assert!((value[k] - expected[k]).abs() < 0.08, "dim {dim} nsa {nsa} g16 {g16} clamp {clamp} lane {lane}: {value:?} expected {expected:?}");
                }
            }
            println!("dimension {dim}, NSA {nsa}, G16 {g16}, clamp {clamp}: {lanes} gradient/mip cases passed");
        }
    }
}
