
use bb_d3d12::draw::{INDIRECT_DISPATCH_READ, IndirectPlan, IndirectSource, pc_command_signature, record_indirect};
use bb_d3d12::signature::{DISPATCH, DISPATCH_SINGLE, IndirectKind, indirect_kind};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const WRITER: &str = r#"
RWByteAddressBuffer counter : register(u0);
RWByteAddressBuffer args : register(u1);
cbuffer c : register(b0) { uint4 a0; uint4 a1; };
[numthreads(1, 1, 1)]
void main() {
    // Command 0 (x y z) and the count at byte 12, command 1 at byte 16 (stride 16).
    args.Store4(0, a0);
    args.Store4(16, a1);
}
"#;

const COUNTER: &str = r#"
RWByteAddressBuffer counter : register(u0);
RWByteAddressBuffer args : register(u1);
cbuffer c : register(b0) { uint4 a0; uint4 a1; };
[numthreads(4, 1, 1)]
void main(uint3 g : SV_GroupID, uint t : SV_GroupIndex) {
    if (t != 0) return;
    uint old;
    counter.InterlockedAdd(0, 1, old);
    counter.InterlockedMax(4, g.x + 1, old);
    counter.InterlockedMax(8, g.y + 1, old);
    counter.InterlockedMax(12, g.z + 1, old);
}
"#;

unsafe fn buffer(dev: &ID3D12Device, heap: D3D12_HEAP_TYPE, flags: D3D12_RESOURCE_FLAGS) -> ID3D12Resource {
    let h = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() };
    let state = match heap {
        D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_HEAP_TYPE_READBACK => D3D12_RESOURCE_STATE_COPY_DEST,
        _ => D3D12_RESOURCE_STATE_COMMON,
    };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }.expect("buffer");
    r.unwrap()
}

fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    bb_d3d12::present::barrier(r, before, after)
}

struct Case {
    name: &'static str,
    a0: [u32; 4],
    a1: [u32; 4],
    stride: u32,
    max: u32,
    count: bool,
    upload: bool,
    want: (u32, [u32; 3]),
}

const CASES: &[Case] = &[
    Case { name: "3x2x4 groups", a0: [3, 2, 4, 0], a1: [0; 4], stride: 12, max: 1, count: false, upload: false, want: (24, [3, 2, 4]) },
    Case { name: "0 groups in x", a0: [0, 5, 5, 0], a1: [0; 4], stride: 12, max: 1, count: false, upload: false, want: (0, [0, 0, 0]) },
    Case { name: "count 0", a0: [5, 1, 1, 0], a1: [0; 4], stride: 16, max: 1, count: true, upload: false, want: (0, [0, 0, 0]) },
    Case { name: "count 1", a0: [5, 1, 1, 1], a1: [9, 9, 9, 0], stride: 16, max: 2, count: true, upload: false, want: (5, [5, 1, 1]) },
    Case { name: "count 2 of 2", a0: [5, 1, 1, 2], a1: [2, 3, 1, 0], stride: 16, max: 2, count: true, upload: false, want: (11, [5, 3, 1]) },
    Case { name: "count 7 cut to max 2", a0: [1, 1, 1, 7], a1: [1, 1, 2, 0], stride: 16, max: 2, count: true, upload: false, want: (3, [1, 1, 2]) },
    Case { name: "1000 groups", a0: [1000, 1, 1, 0], a1: [0; 4], stride: 12, max: 1, count: false, upload: false, want: (1000, [1000, 1, 1]) },
    Case { name: "upload 7x1x1", a0: [7, 1, 1, 0], a1: [0; 4], stride: 12, max: 1, count: false, upload: true, want: (7, [7, 1, 1]) },
    Case { name: "upload count 1 of 2", a0: [2, 2, 1, 1], a1: [4, 4, 4, 0], stride: 16, max: 2, count: true, upload: true, want: (4, [2, 2, 1]) },
];

#[test]
fn indirect_dispatch_runs_the_written_groups() {
    assert_eq!(indirect_kind(12, &[[DISPATCH, 0, 0, 0]]), Ok(IndirectKind::Dispatch));
    assert_eq!(indirect_kind(12, &[[DISPATCH_SINGLE, 0, 0, 0]]), Ok(IndirectKind::Dispatch));
    unsafe {
        let mut dbg: Option<ID3D12Debug> = None;
        let debug = D3D12GetDebugInterface(&mut dbg).is_ok() && dbg.is_some();
        if let Some(d) = &dbg {
            d.EnableDebugLayer();
        }
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            eprintln!("no D3D12 device: skipped");
            return;
        }
        let dev = dev.unwrap();
        eprintln!("debug layer: {}", if debug { "on" } else { "not on this PC" });
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let params = [
            D3D12_ROOT_PARAMETER { ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV, Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
            D3D12_ROOT_PARAMETER { ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV, Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 1, RegisterSpace: 0 } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
            D3D12_ROOT_PARAMETER { ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, Anonymous: D3D12_ROOT_PARAMETER_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 8 } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
        ];
        let rs_desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: params.len() as u32, pParameters: params.as_ptr(), ..Default::default() };
        let mut blob = None;
        D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).unwrap();
        let pso = |src: &str| -> ID3D12PipelineState {
            let dxil = compile(src, "cs_6_6").expect("compile");
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr() as *const _, BytecodeLength: dxil.len() }, ..Default::default() };
            let p = dev.CreateComputePipelineState(&desc).expect("pipeline");
            drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
            p
        };
        let (writer, counter_pso) = (pso(WRITER), pso(COUNTER));
        let mut failures = Vec::new();
        for c in CASES {
            let args = buffer(&dev, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let counter = buffer(&dev, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let up = buffer(&dev, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE);
            let back = buffer(&dev, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE);
            let mut p = std::ptr::null_mut();
            up.Map(0, None, Some(&mut p)).unwrap();
            let words: Vec<u32> = c.a0.iter().chain(c.a1.iter()).copied().collect();
            std::ptr::copy_nonoverlapping(words.as_ptr(), p as *mut u32, 8);
            let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let l: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            l.SetComputeRootSignature(&root);
            l.SetComputeRootUnorderedAccessView(0, counter.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(1, args.GetGPUVirtualAddress());
            l.SetComputeRoot32BitConstants(2, 8, words.as_ptr() as *const _, 0);
            if !c.upload {
                l.ResourceBarrier(&[transition(&args, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                l.SetPipelineState(&writer);
                l.Dispatch(1, 1, 1);
                l.ResourceBarrier(&[transition(&args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)]);
            }
            l.ResourceBarrier(&[transition(&counter, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            l.SetPipelineState(&counter_pso);
            let src = |offset: u64| if c.upload { IndirectSource { resource: up.clone(), offset, transition: false, va: 0, from: "upload" } } else { IndirectSource { resource: args.clone(), offset, transition: true, va: 0, from: "gpu" } };
            let plan = IndirectPlan {
                signature: pc_command_signature(&dev, IndirectKind::Dispatch, c.stride).expect("signature"),
                max: c.max,
                args: src(0),
                count: c.count.then(|| src(12)),
            };
            record_indirect(&l, &plan, INDIRECT_DISPATCH_READ);
            l.ResourceBarrier(&[transition(&counter, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            l.CopyBufferRegion(&back, 0, &counter, 0, 16);
            l.ResourceBarrier(&[transition(&counter, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
            l.Close().expect("close");
            queue.ExecuteCommandLists(&[Some(l.cast::<ID3D12CommandList>().unwrap())]);
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            dev.GetDeviceRemovedReason().expect("device removed");
            let mut q = std::ptr::null_mut();
            back.Map(0, None, Some(&mut q)).unwrap();
            let got = std::slice::from_raw_parts(q as *const u32, 4).to_vec();
            let got = (got[0], [got[1], got[2], got[3]]);
            let ok = got == c.want;
            eprintln!("{:<22} groups {:>5} largest id+1 {:?}: {}", c.name, got.0, got.1, if ok { "as written" } else { "WRONG" });
            if !ok {
                failures.push(format!("{}: got {got:?}, want {:?}", c.name, c.want));
            }
        }
        let messages = debug_messages(&dev, debug);
        for m in &messages {
            eprintln!("debug layer: {m}");
        }
        assert!(failures.is_empty(), "{failures:?}");
        assert!(messages.is_empty(), "{} debug layer messages", messages.len());
        if debug {
            let args = buffer(&dev, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let l: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            l.SetComputeRootSignature(&root);
            l.SetPipelineState(&counter_pso);
            l.ResourceBarrier(&[transition(&args, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            let plan = IndirectPlan { signature: pc_command_signature(&dev, IndirectKind::Dispatch, 12).unwrap(), max: 1, args: IndirectSource { resource: args.clone(), offset: 0, transition: false, va: 0, from: "control" }, count: None };
            record_indirect(&l, &plan, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
            l.ResourceBarrier(&[transition(&args, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)]);
            let _ = l.Close();
            let control = debug_messages(&dev, debug);
            eprintln!("negative control: {} debug layer messages (first: {})", control.len(), control.first().map_or("", |s| s.as_str()).chars().take(200).collect::<String>());
            assert!(!control.is_empty(), "the debug layer did not see an argument buffer in the wrong state");
        }
    }
}

unsafe fn debug_messages(dev: &ID3D12Device, debug: bool) -> Vec<String> {
    let mut messages = Vec::new();
    if !debug {
        return messages;
    }
    unsafe {
        if let Ok(q) = dev.cast::<ID3D12InfoQueue>() {
            for i in 0..q.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = q.GetMessage(i, None, &mut len);
                let mut buf = vec![0u64; len.div_ceil(8)];
                let m = buf.as_mut_ptr() as *mut D3D12_MESSAGE;
                if q.GetMessage(i, Some(m), &mut len).is_ok() && (*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                    messages.push(format!("id {}: {}", (*m).ID.0, std::ffi::CStr::from_ptr((*m).pDescription as *const std::ffi::c_char).to_string_lossy()));
                }
            }
        }
    }
    messages
}

fn compile(src: &str, profile: &str) -> Result<Vec<u8>, String> {
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    bb_d3d12::dxc::compile(src, profile)
}
