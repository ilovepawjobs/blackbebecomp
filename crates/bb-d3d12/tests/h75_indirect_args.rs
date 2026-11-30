
use bb_d3d12::draw::{INDIRECT_WORK_MAX, IndirectPlan, IndirectSource, check_indirect_args, draw_start_pair, pc_command_signature, record_constants_patch};
use bb_d3d12::signature::{DRAW, DRAW_INDEXED, IndirectKind, indirect_kind};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const VS: &str = r#"
cbuffer c : register(b0) { uint4 row0; uint4 row1; };
RWByteAddressBuffer o : register(u0);
float4 main(uint v : SV_VertexID, uint i : SV_InstanceID) : SV_Position {
    bool kept = row0.x == 11 && row1.z == 15;
    o.Store(((v + 16 * i) & 63) * 4, kept ? 1 + row1.x * 1000 + row1.y : 0xDEAD);
    return float4(0, 0, 0, 1);
}
"#;

#[test]
fn argument_checks() {
    use IndirectKind::*;
    for (kind, w) in [(DrawIndexed, vec![6u32, 2, 0, 5, 3]), (Draw, vec![3, 1, 7, 2]), (DrawIndexed, vec![64, 1 << 20, 0, 0, 0]), (Draw, vec![0, u32::MAX, 0, 0]), (Mesh, vec![65_535, 1, 1]), (Mesh, vec![70_000, 0, 1]), (Dispatch, vec![u32::MAX, u32::MAX, u32::MAX])] {
        let mut v = w.clone();
        assert_eq!(check_indirect_args(kind, &mut v), None, "{kind:?} {w:?}");
        assert_eq!(v, w);
    }
    assert_eq!(64u64 << 20, INDIRECT_WORK_MAX);
    for (kind, w) in [
        (DrawIndexed, vec![0x3f80_0000u32, 0x3f4a_3f50, 0, 0, 0]),
        (Draw, vec![0xbf80_002a, 0x3ee3_873a, 0xbd4c_cd10, 0x3f4a_30e7]),
        (DrawIndexed, vec![65, 1 << 20, 3, 4, 5]),
        (Mesh, vec![65_536, 1, 1]),
        (Mesh, vec![4, 2, 1]),
    ] {
        let mut v = w.clone();
        let why = check_indirect_args(kind, &mut v);
        assert!(why.is_some(), "{kind:?} {w:?}");
        assert_eq!(v[0], 0);
        assert_eq!(v[1..], w[1..]);
        eprintln!("{kind:?} {w:?}: {}", why.unwrap());
    }
}

unsafe fn buffer(dev: &ID3D12Device, width: u64, heap: D3D12_HEAP_TYPE, flags: D3D12_RESOURCE_FLAGS) -> ID3D12Resource {
    let h = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: width, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() };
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
    kind: IndirectKind,
    stride: u32,
    words: [u32; 5],
    want: (usize, u32),
}

const CASES: &[Case] = &[
    Case { name: "indexed 6 x 2", kind: IndirectKind::DrawIndexed, stride: 20, words: [6, 2, 0, 5, 3], want: (12, 1 + 5 * 1000 + 3) },
    Case { name: "draw 3 x 1", kind: IndirectKind::Draw, stride: 16, words: [3, 1, 7, 2, 0], want: (3, 1 + 7 * 1000 + 2) },
    Case { name: "indexed garbage", kind: IndirectKind::DrawIndexed, stride: 20, words: [0x3f80_0000, 0x3f4a_3f50, 0, 6, 1], want: (0, 0) },
    Case { name: "draw garbage", kind: IndirectKind::Draw, stride: 16, words: [0xbf80_002a, 0x3ee3_873a, 0, 4, 0], want: (0, 0) },
    Case { name: "indexed 4 x 3", kind: IndirectKind::DrawIndexed, stride: 20, words: [4, 3, 0, 9, 1], want: (12, 1 + 9 * 1000 + 1) },
    Case { name: "draw 2 x 4", kind: IndirectKind::Draw, stride: 16, words: [2, 4, 0, 6, 0], want: (8, 1 + 6) },
];

#[test]
fn title_draw_signatures_from_the_ring_run_checked() {
    assert_eq!(indirect_kind(16, &[[DRAW, 0, 0, 0]]), Ok(IndirectKind::Draw));
    assert_eq!(indirect_kind(20, &[[DRAW_INDEXED, 0, 0, 0]]), Ok(IndirectKind::DrawIndexed));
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
        let root_view = |t: D3D12_ROOT_PARAMETER_TYPE, reg: u32| D3D12_ROOT_PARAMETER { ParameterType: t, Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: reg, RegisterSpace: 0 } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL };
        let params = [root_view(D3D12_ROOT_PARAMETER_TYPE_CBV, 0), root_view(D3D12_ROOT_PARAMETER_TYPE_UAV, 0)];
        let rs_desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: params.len() as u32, pParameters: params.as_ptr(), ..Default::default() };
        let mut blob = None;
        D3D12SerializeRootSignature(&rs_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).unwrap();
        let vs = compile(VS, "vs_6_6").expect("compile vs");
        let mut gdesc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr() as *const _, BytecodeLength: vs.len() },
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT,
            NumRenderTargets: 0,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        gdesc.DepthStencilState.DepthEnable = false.into();
        let draw_pso: ID3D12PipelineState = dev.CreateGraphicsPipelineState(&gdesc).expect("graphics pipeline");
        drop(std::mem::ManuallyDrop::into_inner(gdesc.pRootSignature));
        let ring = buffer(&dev, 8192, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE);
        let mut p = std::ptr::null_mut();
        ring.Map(0, None, Some(&mut p)).unwrap();
        let p = p as *mut u8;
        let block: [u32; 8] = [11, 12, 13, 14, 0xAAAA, 0xBBBB, 15, 16];
        let ibuf = buffer(&dev, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE);
        let mut q = std::ptr::null_mut();
        ibuf.Map(0, None, Some(&mut q)).unwrap();
        std::ptr::copy_nonoverlapping([0u16, 1, 2, 3, 4, 5].as_ptr(), q as *mut u16, 6);
        let patch = buffer(&dev, 65536, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE);
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let l: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        let mut outs = Vec::new();
        let mut refused = Vec::new();
        for (k, c) in CASES.iter().enumerate() {
            let k = k as u64;
            std::ptr::copy_nonoverlapping(block.as_ptr(), p.add(256 * (1 + k as usize)) as *mut u32, 8);
            let at = 4096 + 256 * k;
            let n = (c.kind.arg_bytes() / 4) as usize;
            let w = std::slice::from_raw_parts_mut(p.add(at as usize) as *mut u32, n);
            w.copy_from_slice(&c.words[..n]);
            refused.push(check_indirect_args(c.kind, w).is_some());
            let out = buffer(&dev, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let plan = IndirectPlan { signature: pc_command_signature(&dev, c.kind, c.stride).expect("signature"), max: 1, args: IndirectSource { resource: ring.clone(), offset: at, transition: false, va: 0, from: "ring" }, count: None };
            l.SetGraphicsRootSignature(&root);
            l.SetPipelineState(&draw_pso);
            let place = 256 * k;
            record_constants_patch(&l, &patch, &ring, &[(256 * (1 + k), place, 32, 16)], &plan.args, draw_start_pair(c.kind).unwrap());
            l.SetGraphicsRootConstantBufferView(0, patch.GetGPUVirtualAddress() + place);
            l.SetGraphicsRootUnorderedAccessView(1, out.GetGPUVirtualAddress());
            l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_POINTLIST);
            l.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW { BufferLocation: ibuf.GetGPUVirtualAddress(), SizeInBytes: 12, Format: DXGI_FORMAT_R16_UINT }));
            l.RSSetViewports(&[D3D12_VIEWPORT { Width: 1.0, Height: 1.0, MaxDepth: 1.0, ..Default::default() }]);
            l.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: 1, bottom: 1 }]);
            l.OMSetRenderTargets(0, None, false, None);
            l.ResourceBarrier(&[transition(&out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            plan.call(&l);
            l.ResourceBarrier(&[transition(&patch, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER, D3D12_RESOURCE_STATE_COMMON), transition(&out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)]);
            outs.push(out);
        }
        let back = buffer(&dev, 256 * CASES.len() as u64, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE);
        for (k, out) in outs.iter().enumerate() {
            l.CopyBufferRegion(&back, 256 * k as u64, out, 0, 256);
        }
        l.Close().expect("close");
        queue.ExecuteCommandLists(&[Some(l.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        dev.GetDeviceRemovedReason().expect("device removed");
        let mut r = std::ptr::null_mut();
        back.Map(0, None, Some(&mut r)).unwrap();
        let mut failures = Vec::new();
        for (k, c) in CASES.iter().enumerate() {
            let got = std::slice::from_raw_parts((r as *const u32).add(64 * k), 64);
            let written: Vec<(usize, u32)> = got.iter().copied().enumerate().filter(|(_, v)| *v != 0).collect();
            let ok = written.len() == c.want.0 && written.iter().all(|(_, v)| *v == c.want.1) && refused[k] == (c.want.0 == 0);
            eprintln!("{:<16} refused {:<5} {} slots written, values {:?}: {}", c.name, refused[k], written.len(), written.iter().map(|w| w.1).collect::<std::collections::BTreeSet<_>>(), if ok { "as expected" } else { "WRONG" });
            if !ok {
                failures.push(c.name);
            }
        }
        let messages = debug_messages(&dev, debug);
        for m in &messages {
            eprintln!("debug layer: {m}");
        }
        assert!(failures.is_empty(), "{failures:?}");
        assert!(messages.is_empty(), "{} debug layer messages", messages.len());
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
