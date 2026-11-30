use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

unsafe fn buffer(device: &ID3D12Device, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 1024, Height: 1, DepthOrArraySize: 1, MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if heap == D3D12_HEAP_TYPE_DEFAULT { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    };
    let mut resource = None;
    unsafe { device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut resource) }.unwrap();
    resource.unwrap()
}

struct Rig {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    root: ID3D12RootSignature,
    heap: ID3D12DescriptorHeap,
    output: ID3D12Resource,
    readback: ID3D12Resource,
}

impl Rig {
    unsafe fn new() -> Self {
        unsafe {
            let mut device = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("carry tests need a device");
            let device: ID3D12Device = device.unwrap();
            let queue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            let range = D3D12_DESCRIPTOR_RANGE1 { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV, NumDescriptors: 1, OffsetInDescriptorsFromTableStart: 0, ..Default::default() };
            let parameter = D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: &range } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            };
            let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
                Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
                Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: &parameter, ..Default::default() } },
            };
            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let root = device.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())).unwrap();
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }).unwrap();
            let output = buffer(&device, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let readback = buffer(&device, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { NumElements: 256, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() } },
            };
            device.CreateUnorderedAccessView(&output, None, Some(&view), heap.GetCPUDescriptorHandleForHeapStart());
            Self { device, queue, root, heap, output, readback }
        }
    }

    unsafe fn execute(&self, source: &str) -> Vec<[u32; 4]> {
        unsafe {
            bb_d3d12::dxc::WAIT_FULLY.with(|wait| wait.set(true));
            let dxil = bb_d3d12::dxc::compile(source, "cs_6_6").unwrap_or_else(|e| panic!("{e}\n{source}"));
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(self.root.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr().cast(), BytecodeLength: dxil.len() },
                ..Default::default()
            };
            let pipeline: ID3D12PipelineState = self.device.CreateComputePipelineState(&desc).unwrap();
            drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pipeline).unwrap();
            list.SetComputeRootSignature(&self.root);
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootDescriptorTable(0, self.heap.GetGPUDescriptorHandleForHeapStart());
            list.Dispatch(1, 1, 1);
            for (before, after, copy) in [(D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE, true), (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, false)] {
                let barrier = D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(Some(self.output.clone())), Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: before, StateAfter: after,
                    }) },
                    ..Default::default()
                };
                let mut barriers = [barrier];
                list.ResourceBarrier(&barriers);
                std::mem::ManuallyDrop::drop(&mut (*barriers[0].Anonymous.Transition).pResource);
                if copy {
                    list.CopyResource(&self.readback, &self.output);
                }
            }
            list.Close().unwrap();
            self.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            self.queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            let mut pointer = std::ptr::null_mut();
            self.readback.Map(0, None, Some(&mut pointer)).unwrap();
            let values = std::slice::from_raw_parts(pointer.cast::<[u32; 4]>(), 64).to_vec();
            self.readback.Unmap(0, None);
            values
        }
    }
}

#[test]
fn translated_wave32_carry_masks_preserve_arithmetic_and_exec() {
    let inputs = [0u32, 1, 2, 0x7FFFFFFF, 0x80000000, 0xFFFFFFFD, 0xFFFFFFFE, 0xFFFFFFFF];
    let values = inputs.iter().map(|x| format!("{x}u")).collect::<Vec<_>>().join(", ");
    let rig = unsafe { Rig::new() };
    for op in [783u32, 784, 793, 296, 297, 298] {
        for (chained, intersect) in [false, true].into_iter().flat_map(|chained| [false, true].map(move |intersect| (chained, intersect))) {
            let mut words = vec![
                0x7e0202ff, 0x11223344, 0x7e0402ff, 0x55667788, 0x7e0802ff, 0x13579BDF,
                0x36060081, 0x7d840680, 0x7e1002a0, 0x7da21100,
                0xd4000000 | op << 16 | 107 << 8 | 4, 257 | 258 << 9 | 106 << 18,
            ];
            if chained {
                words.extend([0xd4000000 | op << 16 | 107 << 8 | 4, 257 | 258 << 9 | 107 << 18]);
            }
            words.push(0xbefe03c1);
            if intersect {
                words.push(0x876b6a6b);
            }
            words.extend([
                0xbe8a036b,
                0xd5010005, 128 | 129 << 9 | 107 << 18,
                0xd5010006, 128 | 129 << 9 | 10 << 18,
                0xd5010007, 128 | 129 << 9 | 106 << 18,
                0xbf810000,
            ]);
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let code = bb_shader::decode::decode(&bytes).unwrap();
            let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], true, false).unwrap();
            let h = t.hlsl(0);
            for text in ["v1 = 287454020u;", "v2 = 1432778632u;", "v8 = 32u;"] {
                assert!(h.contains(text), "missing fixture input {text}");
            }
            for limit in [0u32, 1, 16, 31, 32, 33, 63, 64] {
                let h = h.replace("v1 = 287454020u;", &format!("uint inputs_a[8] = {{{values}}}; v1 = inputs_a[bb_gidx & 7u];"))
                    .replace("v2 = 1432778632u;", &format!("uint inputs_b[8] = {{{values}}}; v2 = inputs_b[bb_gidx >> 3];"))
                    .replace("v8 = 32u;", &format!("v8 = {limit}u;"));
                let end = h.rfind('}').unwrap();
                let h = format!("RWByteAddressBuffer output : register(u0);\n{}output.Store4(bb_gidx * 16u, uint4(v4, v5, v6, v7));\n}}", &h[..end]);
                let actual = unsafe { rig.execute(&h) };
                for (lane, actual) in actual.iter().enumerate() {
                    let a = inputs[lane & 7];
                    let b = inputs[lane >> 3];
                    let ci = matches!(op, 296..=298);
                    let add = matches!(op, 783 | 296);
                    let reverse = matches!(op, 793 | 298);
                    let (p, q) = if reverse { (b, a) } else { (a, b) };
                    let calculate = |carry: u64| {
                        if add {
                            let sum = u64::from(p) + u64::from(q) + carry;
                            (sum as u32, (sum >> 32 != 0) as u32)
                        } else {
                            (p.wrapping_sub(q).wrapping_sub(carry as u32), (u64::from(q) + carry > u64::from(p)) as u32)
                        }
                    };
                    let carry_in = (lane & 1 == 0) as u32;
                    let first = calculate(u64::from(ci as u32 * carry_in));
                    let (result, carry) = if chained { calculate(u64::from(ci as u32 * first.1)) } else { first };
                    let carry = if intersect { carry & carry_in } else { carry };
                    let expected = if (lane as u32) < limit { [result, carry, carry, carry_in] } else { [0x13579BDF, 0, 0, carry_in] };
                    assert_eq!(*actual, expected, "op {op}, chained {chained}, intersect {intersect}, limit {limit}, lane {lane}, inputs {a:#x}/{b:#x}");
                }
            }
        }
    }
}

#[test]
fn translated_constant_carry_bits_preserve_lane_order() {
    let inputs = [0u32, 1, 2, 0x7FFFFFFF, 0x80000000, 0xFFFFFFFD, 0xFFFFFFFE, 0xFFFFFFFF];
    let values = inputs.iter().map(|x| format!("{x}u")).collect::<Vec<_>>().join(", ");
    let rig = unsafe { Rig::new() };
    for mask in [0u32, 1, 0x80000000, 0xAAAAAAAA, 0xFC000000, u32::MAX] {
        for op in [296u32, 297, 298] {
            let words = [
                0x7e0202ff, 0x11223344, 0x7e0402ff, 0x55667788, 0x7e0802ff, 0x13579BDF,
                0xbeeb03ff, mask, 0x7e1002a0, 0x7da21100,
                0xd4000000 | op << 16 | 107 << 8 | 4, 257 | 258 << 9 | 107 << 18,
                0xbefe03c1, 0xd5010005, 128 | 129 << 9 | 107 << 18, 0xbf810000,
            ];
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let code = bb_shader::decode::decode(&bytes).unwrap();
            let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], true, false).unwrap();
            let h = t.hlsl(0);
            for limit in [0u32, 32, 33, 64] {
                let h = h.replace("v1 = 287454020u;", &format!("uint inputs_a[8] = {{{values}}}; v1 = inputs_a[bb_gidx & 7u];"))
                    .replace("v2 = 1432778632u;", &format!("uint inputs_b[8] = {{{values}}}; v2 = inputs_b[bb_gidx >> 3];"))
                    .replace("v8 = 32u;", &format!("v8 = {limit}u;"));
                let end = h.rfind('}').unwrap();
                let h = format!("RWByteAddressBuffer output : register(u0);\n{}output.Store4(bb_gidx * 16u, uint4(v4, v5, 0u, 0u));\n}}", &h[..end]);
                let actual = unsafe { rig.execute(&h) };
                for (lane, actual) in actual.iter().enumerate() {
                    let a = inputs[lane & 7];
                    let b = inputs[lane >> 3];
                    let (p, q) = if op == 298 { (b, a) } else { (a, b) };
                    let carry_in = (mask >> (lane & 31)) & 1;
                    let (result, carry) = if op == 296 {
                        let sum = u64::from(p) + u64::from(q) + u64::from(carry_in);
                        (sum as u32, (sum >> 32 != 0) as u32)
                    } else {
                        (p.wrapping_sub(q).wrapping_sub(carry_in), (u64::from(q) + u64::from(carry_in) > u64::from(p)) as u32)
                    };
                    let expected = if (lane as u32) < limit { [result, carry, 0, 0] } else { [0x13579BDF, 0, 0, 0] };
                    assert_eq!(*actual, expected, "mask {mask:#x}, op {op}, limit {limit}, lane {lane}");
                }
            }
        }
    }
}
