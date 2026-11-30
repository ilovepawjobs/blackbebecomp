
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const N: u32 = 64;

const VS: &str = "struct VsOut { float4 pos : SV_Position; float4 a0 : A0; nointerpolation float4 f0 : F0; float4 a1 : A1; nointerpolation float4 f1 : F1; };
VsOut main(uint v : SV_VertexID) {
    float2 c = float2((v << 1u) & 2u, v & 2u) * float2(2.0, -2.0) + float2(-1.0, 1.0);
    VsOut o;
    o.pos = float4(c, 0.0, 1.0);
    o.a0 = 0.0; o.f0 = 0.0; o.f1 = 0.0;
    o.a1 = float4(0.0, 0.0, 0.0, (c.x + 1.0) * 0.5 * 64.0 - 31.0);
    return o;
}\n";

fn words() -> Vec<u32> {
    vec![
        0xC8640700, 0xC8650701, 0x7E320F19,
        0x7E020280,
        0x8747FF0B, 0x0000FFFF,
        0x9048900B,
        0xD485004A, 0x00023280,
        0xBF094748,
        0x854980C1,
        0x87494A49,
        0xBE8C037E,
        0xBEC93C49,
        0xBF880009,
        0xD761007F, 0x00010048,
        0xBF820001,
        0x80478147,
        0x4A020281,
        0xD760000D, 0x0001017F,
        0xBF000D47,
        0xBF84FFFA,
        0xBEFE030C,
        0x7E000D19,
        0x7E020D01,
        0x7E040280, 0x7E060280,
        0xF800180F, 0x03020100,
        0xBF810000,
        0xBF800000,
    ]
}

fn undo(h: &str) -> String {
    let mut out = String::new();
    for l in h.split_inclusive('\n') {
        let t = l.trim_start();
        if t.starts_with("uint bb_h68") {
            continue;
        }
        match (l.find("if (("), l.find(") || bb_h68_")) {
            (Some(a), Some(b)) => out.push_str(&format!("{}if ({}) {{\n", &l[..a], &l[a + 5..b])),
            _ => out.push_str(l),
        }
    }
    out
}

struct Run {
    px: Vec<(f32, f32)>,
    cut: u32,
    ms: f64,
}

fn draw(ps: &str, user: u32) -> Option<Run> {
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return None;
        }
        let dev = dev?;
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).ok()?;
        let freq = queue.GetTimestampFrequency().unwrap() as f64;
        let params = [D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 1, RegisterSpace: 99, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL }];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC { Version: D3D_ROOT_SIGNATURE_VERSION_1_1, Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: params.as_ptr(), Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED, ..Default::default() } } };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).ok()?;
        let blob = blob?;
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).ok()?;
        let vs = bb_d3d12::dxc::compile(VS, "vs_6_6").expect("the vertex shader compiles");
        let ps = bb_d3d12::dxc::compile(ps, "ps_6_6").expect("the pixel shader compiles");
        let code = |b: &Vec<u8>| D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr() as *const _, BytecodeLength: b.len() };
        let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
        formats[0] = DXGI_FORMAT_R32G32B32A32_FLOAT;
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0].RenderTargetWriteMask = 0xF;
        blend.RenderTarget[0].SrcBlend = D3D12_BLEND_ONE;
        blend.RenderTarget[0].DestBlend = D3D12_BLEND_ZERO;
        blend.RenderTarget[0].BlendOp = D3D12_BLEND_OP_ADD;
        blend.RenderTarget[0].SrcBlendAlpha = D3D12_BLEND_ONE;
        blend.RenderTarget[0].DestBlendAlpha = D3D12_BLEND_ZERO;
        blend.RenderTarget[0].BlendOpAlpha = D3D12_BLEND_OP_ADD;
        blend.RenderTarget[0].LogicOp = D3D12_LOGIC_OP_NOOP;
        let pd = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            VS: code(&vs),
            PS: code(&ps),
            BlendState: blend,
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            RTVFormats: formats,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let pso: windows::core::Result<ID3D12PipelineState> = dev.CreateGraphicsPipelineState(&pd);
        drop(std::mem::ManuallyDrop::into_inner(pd.pRootSignature));
        let pso = pso.expect("the pipeline");
        let buf = |w: u64, t: D3D12_HEAP_TYPE, s: D3D12_RESOURCE_STATES, f: D3D12_RESOURCE_FLAGS| {
            let d = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: w, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: f, ..Default::default() };
            let mut r: Option<ID3D12Resource> = None;
            dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: t, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &d, s, None, &mut r).unwrap();
            r.unwrap()
        };
        let cb = buf(4096, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE);
        let mut p = std::ptr::null_mut();
        cb.Map(0, None, Some(&mut p)).unwrap();
        std::ptr::write_bytes(p as *mut u8, 0, 4096);
        (p as *mut u32).add(11).write(user);
        cb.Unmap(0, None);
        let cuts = buf(4096, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let zeros = buf(4096, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE);
        zeros.Map(0, None, Some(&mut p)).unwrap();
        std::ptr::write_bytes(p as *mut u8, 0, 4096);
        zeros.Unmap(0, None);
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 16, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }).unwrap();
        let step = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER, Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 1024, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } } };
        dev.CreateUnorderedAccessView(&cuts, None, Some(&uav), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + 15 * step });
        let td = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: N as u64, Height: N, DepthOrArraySize: 1, MipLevels: 1, Format: DXGI_FORMAT_R32G32B32A32_FLOAT, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default() };
        let mut target: Option<ID3D12Resource> = None;
        dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &td, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut target).unwrap();
        let target = target.unwrap();
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        dev.GetCopyableFootprints(&td, 0, 1, 0, Some(&mut fp), None, None, Some(&mut total));
        let back = buf(total, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
        let cuts_back = buf(4096, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
        let times = buf(16, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
        let qh: ID3D12QueryHeap = {
            let mut q: Option<ID3D12QueryHeap> = None;
            dev.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 }, &mut q).unwrap();
            q.unwrap()
        };
        let rtvs: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() }).unwrap();
        let rtv = rtvs.GetCPUDescriptorHandleForHeapStart();
        dev.CreateRenderTargetView(&target, None, rtv);
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        let barrier = |r: &ID3D12Resource, a: D3D12_RESOURCE_STATES, b: D3D12_RESOURCE_STATES| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::transmute_copy(r), Subresource: 0, StateBefore: a, StateAfter: b }) },
        };
        list.CopyBufferRegion(&cuts, 0, &zeros, 0, 4096);
        list.ResourceBarrier(&[barrier(&cuts, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetGraphicsRootSignature(&root);
        list.SetPipelineState(&pso);
        list.SetGraphicsRootConstantBufferView(0, cb.GetGPUVirtualAddress());
        list.OMSetRenderTargets(1, Some(&rtv), false, None);
        list.ClearRenderTargetView(rtv, &[0.0; 4], None);
        list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: N as f32, Height: N as f32, MinDepth: 0.0, MaxDepth: 1.0 }]);
        list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: N as i32, bottom: N as i32 }]);
        list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        list.EndQuery(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 0);
        list.DrawInstanced(3, 1, 0, 0);
        list.EndQuery(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 1);
        list.ResolveQueryData(&qh, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &times, 0);
        list.ResourceBarrier(&[barrier(&target, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE), barrier(&cuts, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&target), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
        let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&back), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp } };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        list.CopyBufferRegion(&cuts_back, 0, &cuts, 0, 4096);
        list.Close().expect("the list closes");
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        assert!(dev.GetDeviceRemovedReason().is_ok(), "device removed");
        let mut px = Vec::new();
        back.Map(0, None, Some(&mut p)).unwrap();
        for y in 0..N {
            for x in 0..N {
                let v = ((p as *const u8).add(fp.Offset as usize + (y * fp.Footprint.RowPitch) as usize) as *const [f32; 4]).add(x as usize).read_unaligned();
                px.push((v[0], v[1]));
            }
        }
        back.Unmap(0, None);
        cuts_back.Map(0, None, Some(&mut p)).unwrap();
        let cut = (p as *const u32).read();
        cuts_back.Unmap(0, None);
        times.Map(0, None, Some(&mut p)).unwrap();
        let t = std::slice::from_raw_parts(p as *const u64, 2);
        let ms = (t[1] - t[0]) as f64 / freq * 1000.0;
        times.Unmap(0, None);
        Some(Run { px, cut, ms })
    }
}

#[test]
fn the_light_loop_ends_as_on_the_console() {
    let bytes: Vec<u8> = words().iter().flat_map(|w| w.to_le_bytes()).collect();
    let ins = bb_shader::decode::decode(&bytes).unwrap();
    let ex = bb_shader::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) };
    let after = bb_shader::translate::translate_exports_wave(bb_shader::translate::Stage::Pixel, &ins, &[(11, 0)], Some(ex), Some(true)).unwrap().hlsl(2);
    assert!(after.contains("|| bb_h68_"), "the rule is not in the translation:\n{after}");
    let before = undo(&after);
    assert!(before.contains("bb_guard_") && !before.contains("bb_h68"));
    for (name, user, lanes_on) in [("first word 2, last 6", 2u32 | (6 << 16), 5.0f32), ("first word 0xFFFF, last 0 (skipped by the console)", 0xFFFF, 0.0)] {
        let mut runs = Vec::new();
        for (which, ps) in [("before", &before), ("after", &after)] {
            let Some(r) = draw(ps, user) else { return };
            let mut wrong = 0;
            for y in 0..N {
                for x in 0..N {
                    let (v25, passes) = r.px[(y * N + x) as usize];
                    let want = if x >= 32 { lanes_on } else { 0.0 };
                    assert_eq!(v25 != 0.0, x >= 32, "pixel ({x}, {y}): v25 {v25}");
                    if passes != want {
                        wrong += 1;
                    }
                }
            }
            println!("{name}: {which} the rule: {:.3} ms of GPU, threads cut by the loop guard {}, pixels unlike the console {wrong}", r.ms, r.cut);
            assert_eq!(wrong, 0, "{name} {which}");
            runs.push(r);
        }
        if lanes_on == 0.0 {
            assert!(runs[0].cut > 0, "before the rule the skipped loop should be cut by its guard");
        } else {
            assert_eq!(runs[0].cut, 0);
        }
        assert_eq!(runs[1].cut, 0, "{name}: after the rule no thread is cut");
    }
}
