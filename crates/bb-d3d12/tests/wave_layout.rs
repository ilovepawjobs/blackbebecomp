
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

unsafe fn buffer(dev: &ID3D12Device, width: u64, flags: D3D12_RESOURCE_FLAGS, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let h = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: width, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }.expect("buffer");
    r.unwrap()
}

unsafe fn layout(dev: &ID3D12Device, queue: &ID3D12CommandQueue, shape: (u32, u32, u32), groups: u32) -> Option<Vec<[u32; 4]>> {
    let (x, y, z) = shape;
    let threads = x * y * z;
    let hlsl = format!(
        "RWByteAddressBuffer o : register(u0);\n[WaveSize(32)] [numthreads({x}, {y}, {z})] void main(uint bb_gidx : SV_GroupIndex, uint3 g : SV_GroupID) {{\n    uint lane = WaveGetLaneIndex();\n    bool ok = WaveActiveAllTrue(lane == (bb_gidx & 31u)) && WaveActiveCountBits(true) == min(32u, {threads}u - (bb_gidx & ~31u));\n    uint a = (g.x * {threads}u + bb_gidx) * 16u;\n    o.Store4(a, uint4(lane, ok ? 1u : 0u, WaveActiveCountBits(true), WaveReadLaneFirst(bb_gidx)));\n}}\n"
    );
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    let dxil = match bb_d3d12::dxc::compile(&hlsl, "cs_6_6") {
        Ok(d) => d,
        Err(e) => {
            println!("the shader did not compile: {e}");
            return None;
        }
    };
    unsafe {
        let params = [D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 0, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL }];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: params.as_ptr(), NumStaticSamplers: 0, pStaticSamplers: std::ptr::null(), Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE } },
        };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).ok()?;
        let blob = blob?;
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).ok()?;
        let pd = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr() as *const _, BytecodeLength: dxil.len() }, ..Default::default() };
        let pso: windows::core::Result<ID3D12PipelineState> = dev.CreateComputePipelineState(&pd);
        drop(std::mem::ManuallyDrop::into_inner(pd.pRootSignature));
        let pso = match pso {
            Ok(p) => p,
            Err(e) => {
                println!("the PC refused the pipeline: {e}");
                return None;
            }
        };
        let bytes = (groups * threads * 16) as u64;
        let dst = buffer(dev, bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let back = buffer(dev, bytes, D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).ok()?;
        list.SetComputeRootSignature(&root);
        list.SetPipelineState(&pso);
        list.SetComputeRootUnorderedAccessView(0, dst.GetGPUVirtualAddress());
        list.Dispatch(groups, 1, 1);
        let to_copy = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::transmute_copy(&dst), Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS, StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE }) },
            ..Default::default()
        };
        list.ResourceBarrier(&[to_copy]);
        list.CopyResource(&back, &dst);
        list.Close().ok()?;
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().ok()?)]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
        queue.Signal(&fence, 1).ok()?;
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).ok()?;
        let mut p = std::ptr::null_mut();
        back.Map(0, None, Some(&mut p)).ok()?;
        let n = (groups * threads) as usize;
        let out: Vec<[u32; 4]> = (0..n).map(|i| (p as *const [u32; 4]).add(i).read()).collect();
        back.Unmap(0, None);
        Some(out)
    }
}

#[test]
fn wave32_groups_on_this_card() {
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return;
        }
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        for shape in [(8, 8, 1), (32, 1, 1), (64, 1, 1), (16, 16, 1), (8, 4, 1), (4, 4, 1), (48, 1, 1)] {
            let Some(t) = layout(&dev, &queue, shape, 3) else { continue };
            let threads = (shape.0 * shape.1 * shape.2) as usize;
            let ok = t.iter().filter(|e| e[1] == 1).count();
            let in_order = t.iter().enumerate().filter(|(i, e)| e[0] == (*i % threads) as u32 % 32).count();
            let first: Vec<String> = t.iter().take(threads.min(40)).map(|e| format!("{}", e[0])).collect();
            println!("numthreads {shape:?}: {} threads in 3 groups; the translator's check holds for {ok}; PC lane == SV_GroupIndex % 32 for {in_order}; wave sizes seen {:?}; lanes of the first threads: {}", t.len(), { let mut s: Vec<u32> = t.iter().map(|e| e[2]).collect(); s.sort(); s.dedup(); s }, first.join(" "));
        }
    }
}
