
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const W: u32 = 64;
const H: u32 = 16;
const K: u32 = 4;

fn value(x: u32, y: u32, k: u32) -> u64 {
    let i = (k * H + y) * W + x;
    let h = i.wrapping_mul(0x9E37_79B9) ^ (i >> 3);
    let hi = (h >> 7) % 3 + 0x3F00_0000;
    let lo = h.wrapping_mul(0x85EB_CA6B) & 0x3FFF_FFFF;
    (hi as u64) << 32 | lo as u64
}

const VALUE_HLSL: &str = "uint64_t value(uint x, uint y, uint k) { uint i = (k * 16u + y) * 64u + x; uint h = (i * 0x9E3779B9u) ^ (i >> 3); uint hi = (h >> 7) % 3u + 0x3F000000u; uint lo = (h * 0x85EBCA6Bu) & 0x3FFFFFFFu; return (uint64_t(hi) << 32) | uint64_t(lo); }\n";

unsafe fn messages(dev: &ID3D12Device) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        if let Ok(q) = dev.cast::<ID3D12InfoQueue>() {
            for i in 0..q.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = q.GetMessage(i, None, &mut len);
                let mut buf = vec![0u8; len];
                let m = buf.as_mut_ptr() as *mut D3D12_MESSAGE;
                if q.GetMessage(i, Some(m), &mut len).is_ok() && (*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                    out.push(std::ffi::CStr::from_ptr((*m).pDescription as *const std::ffi::c_char).to_string_lossy().replace(['\r', '\n'], " "));
                }
            }
            q.ClearStoredMessages();
        }
    }
    out
}

unsafe fn buffer(dev: &ID3D12Device, width: u64, flags: D3D12_RESOURCE_FLAGS, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let h = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: width, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }.expect("buffer");
    r.unwrap()
}

fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: unsafe { std::mem::transmute_copy(r) }, Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: before, StateAfter: after }) },
        ..Default::default()
    }
}

fn uav_barrier(r: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: unsafe { std::mem::transmute_copy(r) } }) },
        ..Default::default()
    }
}

struct Rig {
    dev: ID3D12Device,
    queue: ID3D12CommandQueue,
    root: ID3D12RootSignature,
    heap: ID3D12DescriptorHeap,
}

unsafe fn make_rig(dev: ID3D12Device) -> Rig {
    unsafe {
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 0, pParameters: std::ptr::null(), NumStaticSamplers: 0, pStaticSamplers: std::ptr::null(), Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED } },
        };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).unwrap();
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 3, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }).unwrap();
        Rig { dev, queue, root, heap }
    }
}

unsafe fn pipeline(rig: &Rig, hlsl: &str) -> ID3D12PipelineState {
    let dxil = bb_d3d12::dxc::compile(hlsl, "cs_6_6").unwrap_or_else(|e| panic!("the shader did not compile: {e}\n{hlsl}"));
    let pd = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(rig.root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr() as *const _, BytecodeLength: dxil.len() }, ..Default::default() };
    let pso: windows::core::Result<ID3D12PipelineState> = unsafe { rig.dev.CreateComputePipelineState(&pd) };
    drop(std::mem::ManuallyDrop::into_inner(pd.pRootSignature));
    pso.expect("pipeline")
}

unsafe fn texture(dev: &ID3D12Device, format: DXGI_FORMAT, castable: bool) -> ID3D12Resource {
    unsafe {
        let dev10: ID3D12Device10 = dev.cast().expect("ID3D12Device10");
        let desc = D3D12_RESOURCE_DESC1 { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: W as u64, Height: H, DepthOrArraySize: 1, MipLevels: 1, Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN, Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..Default::default() };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut tex: Option<ID3D12Resource> = None;
        let cast = [DXGI_FORMAT_R32G32_UINT];
        dev10.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None::<&ID3D12ProtectedResourceSession>, if castable { Some(&cast[..]) } else { None }, &mut tex).expect("CreateCommittedResource3");
        tex.unwrap()
    }
}

unsafe fn exercise(rig: &Rig, tex: &ID3D12Resource) -> Vec<(u32, u32)> {
    unsafe {
        let inc = rig.dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = rig.heap.GetCPUDescriptorHandleForHeapStart();
        let at = |k: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k * inc };
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R32G32_UINT, ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D, ..Default::default() };
        rig.dev.CreateUnorderedAccessView(tex, None, Some(&uav), at(0));
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R32G32_FLOAT, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } } };
        rig.dev.CreateShaderResourceView(tex, Some(&srv), at(1));
        let n = (W * H) as usize;
        let out = buffer(&rig.dev, (n * 8) as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
        let raw = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER, Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: (n * 2) as u32, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } } };
        rig.dev.CreateUnorderedAccessView(&out, None, Some(&raw), at(2));
        let clear = pipeline(rig, "[numthreads(8, 8, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) { RWTexture2D<uint2> u = ResourceDescriptorHeap[0]; u[id.xy] = uint2(0u, 0u); }\n");
        let max = pipeline(rig, &format!("{VALUE_HLSL}[numthreads(8, 8, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) {{ RWTexture2D<uint64_t> u = ResourceDescriptorHeap[0]; uint x = id.x, y = id.y % 16u, k = id.y / 16u; uint64_t o = 0; InterlockedMax(u[uint2(x, y)], value(x, y, k), o); }}\n"));
        let read = pipeline(rig, "[numthreads(8, 8, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) { Texture2D<float2> s = ResourceDescriptorHeap[1]; RWByteAddressBuffer o = ResourceDescriptorHeap[2]; o.Store2((id.y * 64u + id.x) * 8u, asuint(s.Load(int3(id.xy, 0)))); }\n");
        let back = buffer(&rig.dev, (n * 8) as u64, D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let alloc: ID3D12CommandAllocator = rig.dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = rig.dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        list.SetDescriptorHeaps(&[Some(rig.heap.clone())]);
        list.SetComputeRootSignature(&rig.root);
        list.ResourceBarrier(&[transition(tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS), transition(&out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.SetPipelineState(&clear);
        list.Dispatch(W / 8, H / 8, 1);
        list.ResourceBarrier(&[uav_barrier(tex)]);
        list.SetPipelineState(&max);
        list.Dispatch(W / 8, H * K / 8, 1);
        list.ResourceBarrier(&[transition(tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
        list.SetPipelineState(&read);
        list.Dispatch(W / 8, H / 8, 1);
        list.ResourceBarrier(&[transition(tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON), transition(&out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyResource(&back, &out);
        list.Close().unwrap();
        rig.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = rig.dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        rig.queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        assert!(rig.dev.GetDeviceRemovedReason().is_ok(), "device removed: {:?}", rig.dev.GetDeviceRemovedReason());
        let mut p = std::ptr::null_mut();
        back.Map(0, None, Some(&mut p)).unwrap();
        let v: Vec<(u32, u32)> = (0..n).map(|i| { let t = (p as *const [u32; 2]).add(i).read(); (t[0], t[1]) }).collect();
        back.Unmap(0, None);
        v
    }
}

fn compare(name: &str, got: &[(u32, u32)]) -> usize {
    let mut bad = 0;
    let mut split = 0;
    for y in 0..H {
        for x in 0..W {
            let m = (0..K).map(|k| value(x, y, k)).max().unwrap();
            let halves = ((0..K).map(|k| value(x, y, k) as u32).max().unwrap(), (0..K).map(|k| (value(x, y, k) >> 32) as u32).max().unwrap());
            if halves != (m as u32, (m >> 32) as u32) {
                split += 1;
            }
            let g = got[(y * W + x) as usize];
            if g != (m as u32, (m >> 32) as u32) {
                bad += 1;
                if bad <= 4 {
                    println!("  {name}: texel ({x},{y}): read {:08x}:{:08x}, expected {:016x}", g.1, g.0, m);
                }
            }
        }
    }
    println!("RESULT {name}: {bad} of {} texels differ (a per-half 32-bit maximum would differ in {split})", W * H);
    assert!(split > 0, "the values do not tell 64-bit from per-half maxima");
    bad
}

#[test]
fn atomic_view_rule() {
    use bb_d3d12::draw::atomic_view;
    assert_eq!(atomic_view(16, 0, true), Ok(true));
    assert_eq!(atomic_view(16, 17, true), Ok(false));
    assert_eq!(atomic_view(16, 16, true), Ok(true));
    assert_eq!(atomic_view(15, 18, true), Ok(true));
    assert_eq!(atomic_view(17, 0, true), Ok(false));
    assert!(atomic_view(10, 0, true).is_err());
    assert!(atomic_view(16, 10, true).is_err());
    assert_eq!(atomic_view(42, 0, false), Ok(false));
    assert_eq!(atomic_view(43, 42, false), Ok(false));
    assert_eq!(atomic_view(62, 42, false), Err("a 32-bit image atomic on DXGI format 62 (view format 42) is not written yet".into()));
    assert!(atomic_view(16, 0, false).is_err());
}

#[test]
fn atomic64_through_castable_r32g32() {
    unsafe {
        let mut dbg: Option<ID3D12Debug> = None;
        let debug = std::env::var_os("H76_NO_DEBUG").is_none() && D3D12GetDebugInterface(&mut dbg).is_ok();
        if let (true, Some(d)) = (debug, dbg.as_ref()) {
            d.EnableDebugLayer();
        }
        let params: bb_d3d12::device::CreateParameters = std::mem::zeroed();
        if bb_d3d12::device::D3D12XboxCreateDevice(std::ptr::null_mut(), &params, std::ptr::null(), std::ptr::null_mut()) != 0 {
            println!("skipped: no device");
            return;
        }
        let device = bb_d3d12::device::device().unwrap();
        let dev = bb_d3d12::device::state(device).pc.clone();
        bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
        let info_queue = dev.cast::<ID3D12InfoQueue>().is_ok();
        let mut o9 = D3D12_FEATURE_DATA_D3D12_OPTIONS9::default();
        let q9 = dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS9, &mut o9 as *mut _ as *mut _, std::mem::size_of_val(&o9) as u32);
        let mut o11 = D3D12_FEATURE_DATA_D3D12_OPTIONS11::default();
        let q11 = dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS11, &mut o11 as *mut _ as *mut _, std::mem::size_of_val(&o11) as u32);
        println!("RESULT debug layer {debug} (info queue {info_queue}); OPTIONS9 {q9:?}: AtomicInt64OnTypedResourceSupported {}; OPTIONS11 {q11:?}: AtomicInt64OnDescriptorHeapResourceSupported {}", o9.AtomicInt64OnTypedResourceSupported.as_bool(), o11.AtomicInt64OnDescriptorHeapResourceSupported.as_bool());
        assert!(o9.AtomicInt64OnTypedResourceSupported.as_bool() && o11.AtomicInt64OnDescriptorHeapResourceSupported.as_bool(), "this card has no 64-bit typed atomics through the descriptor heap");
        let rig = make_rig(dev.clone());
        let _ = messages(&dev);

        let tex = texture(&dev, DXGI_FORMAT_R32G32_FLOAT, true);
        let v = exercise(&rig, &tex);
        let m1 = messages(&dev);
        println!("RESULT castable R32G32_FLOAT texture: debug-layer messages {}", m1.len());
        for m in &m1 {
            println!("  message: {}", m.chars().take(300).collect::<String>());
        }
        let bad1 = compare("castable R32G32_FLOAT, uint64 InterlockedMax via R32G32_UINT, read as R32G32_FLOAT", &v);

        use bb_d3d12::resource::{ResourceDesc1, create_placed_resource_x1, pc_resource, r32g32_uint_view_ok};
        let d = ResourceDesc1 { dimension: 3, width: W as u64, height: H, depth_or_array_size: 1, mip_levels: 1, format: 16, sample_count: 1, flags: 0x4, ..Default::default() };
        let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
        assert_eq!(create_placed_resource_x1(device, 0x7_4000_0000, &d, 0, std::ptr::null(), &bb_d3d12::slots::IID_D3D12_RESOURCE, &mut out), 0);
        let pc = pc_resource(out as *mut bb_d3d12::object::Header).expect("a PC resource");
        let ok = r32g32_uint_view_ok(&pc);
        println!("RESULT layer: title R32G32_FLOAT texture with unordered access -> PC format {} flags {:#x}, R32G32_UINT view allowed {ok}", pc.GetDesc().Format.0, pc.GetDesc().Flags.0);
        let v = exercise(&rig, &pc);
        let m2 = messages(&dev);
        println!("RESULT layer texture: debug-layer messages {}", m2.len());
        for m in &m2 {
            println!("  message: {}", m.chars().take(300).collect::<String>());
        }
        let bad2 = compare("layer texture, uint64 InterlockedMax via R32G32_UINT, read as R32G32_FLOAT", &v);
        let d = ResourceDesc1 { flags: 0, ..d };
        assert_eq!(create_placed_resource_x1(device, 0x7_4100_0000, &d, 0, std::ptr::null(), &bb_d3d12::slots::IID_D3D12_RESOURCE, &mut out), 0);
        let plain_layer = pc_resource(out as *mut bb_d3d12::object::Header).expect("a PC resource");
        assert!(!r32g32_uint_view_ok(&plain_layer));

        let plain = texture(&dev, DXGI_FORMAT_R32G32_FLOAT, false);
        let inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let scratch: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE, NodeMask: 0 }).unwrap();
        let _ = inc;
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R32G32_UINT, ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D, ..Default::default() };
        dev.CreateUnorderedAccessView(&plain, None, Some(&uav), scratch.GetCPUDescriptorHandleForHeapStart());
        let control = messages(&dev);
        println!("RESULT control (R32G32_UINT view of an R32G32_FLOAT texture NOT castable): debug-layer messages {}", control.len());
        for m in &control {
            println!("  message: {}", m.chars().take(300).collect::<String>());
        }

        assert!(ok);
        assert_eq!((bad1, bad2), (0, 0));
        if debug && info_queue {
            assert!(m1.is_empty() && m2.is_empty(), "debug-layer messages on the castable cases");
            assert!(!control.is_empty(), "the debug layer did not flag the control: the quiet cases prove nothing about validation");
        }
    }
}
