
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const CS: &str = r#"
cbuffer C : register(b0) { uint lanes; uint passes; };
[numthreads(32, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    ByteAddressBuffer r13 = ResourceDescriptorHeap[0];
    RWByteAddressBuffer o = ResourceDescriptorHeap[1];
    float v42 = float(id.x) * 0.5, v40 = 1.25, v10 = 2.0, v61 = 0, v60 = 0, v66 = 0;
    uint s10 = 0u;
    uint guard = 0u;
    bool ex = id.x < lanes;
    [loop] for (;;) {
        if (++guard > passes) { break; }
        uint s13 = (s10 << 4u) + 1216u;
        uint s41 = (s10 << 4u) + 1308u;
        uint s60 = r13.Load((s13 + 0u) & 2047u);
        uint s61 = r13.Load((s13 + 4u) & 2047u);
        uint s62 = r13.Load((s13 + 8u) & 2047u);
        uint s63 = r13.Load((s13 + 12u) & 2047u);
        s41 = r13.Load(s41 & 2047u);
        s10 = s10 + 1u;
        if (ex) {
            v61 = mad(asfloat(s63), v42, asfloat(s60));
            v60 = mad(asfloat(s63), v40, asfloat(s61));
            v66 = mad(asfloat(s41), v10, asfloat(s62));
        }
        uint count = r13.Load(1836u);
        bool inside = abs(v61) < 1e30 && abs(v60) < 1e30 && abs(v66) < 1e30;
        // count 0: s10 < 0xFFFFFFFF is always true, as with the title's (r13[1836] - 1).
        ex = ex && inside && (s10 < count - 1u);
        if (!ex) break;
    }
    o.Store(id.x * 4u, asuint(v61 + v60 + v66) + s10);
}
"#;

#[test]
#[ignore]
fn one_wave_of_a_guard_cut_loop() {
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return;
        }
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let freq = queue.GetTimestampFrequency().unwrap() as f64;
        let params = [D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 2 } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL }];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC { Version: D3D_ROOT_SIGNATURE_VERSION_1_1, Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: params.as_ptr(), Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED, ..Default::default() } } };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).unwrap();
        let cs = bb_d3d12::dxc::compile(CS, "cs_6_6").expect("the shader compiles");
        let pso: ID3D12PipelineState = dev.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: cs.as_ptr() as *const _, BytecodeLength: cs.len() }, ..Default::default() }).unwrap();
        let buf = |w: u64, t: D3D12_HEAP_TYPE, s: D3D12_RESOURCE_STATES, f: D3D12_RESOURCE_FLAGS| {
            let d = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: w, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: f, ..Default::default() };
            let mut r: Option<ID3D12Resource> = None;
            dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: t, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &d, s, None, &mut r).unwrap();
            r.unwrap()
        };
        let data = buf(4096, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE);
        let mut p = std::ptr::null_mut();
        data.Map(0, None, Some(&mut p)).unwrap();
        std::ptr::write_bytes(p as *mut u8, 0, 4096);
        data.Unmap(0, None);
        let out = buf(4096, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 2, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }).unwrap();
        let step = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let at = |k: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + k * step };
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_SRV_DIMENSION_BUFFER, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 1024, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } } };
        dev.CreateShaderResourceView(&data, Some(&srv), at(0));
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER, Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 1024, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } } };
        dev.CreateUnorderedAccessView(&out, None, Some(&uav), at(1));
        let qh: ID3D12QueryHeap = {
            let mut q: Option<ID3D12QueryHeap> = None;
            dev.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 }, &mut q).unwrap();
            q.unwrap()
        };
        let back = buf(16, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let mut value = 0;
        let mut time = |lanes: u32, passes: u32| -> f64 {
            let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            list.SetComputeRoot32BitConstants(0, 2, [lanes, passes].as_ptr() as *const _, 0);
            list.EndQuery(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            list.Dispatch(1, 1, 1);
            list.EndQuery(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            list.ResolveQueryData(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &back, 0);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            value += 1;
            queue.Signal(&fence, value).unwrap();
            fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default()).unwrap();
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).unwrap();
            let t = std::slice::from_raw_parts(p as *const u64, 2);
            let ms = (t[1] - t[0]) as f64 / freq * 1000.0;
            back.Unmap(0, None);
            ms
        };
        time(32, 16);
        let short = time(32, 1);
        let one = time(1, 65_536);
        let all = time(32, 65_536);
        println!("one wave, 65,536 passes: 1 lane looping {one:.2} ms, 32 lanes {all:.2} ms (1 pass: {short:.3} ms); device removed reason: {:?}", dev.GetDeviceRemovedReason());
        assert!(dev.GetDeviceRemovedReason().is_ok());
    }
}
