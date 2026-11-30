
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const VS: &str = "float4 main(uint v : SV_VertexID) : SV_Position { return float4(float2((v << 1u) & 2u, v & 2u) * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0); }\n";
const PS: &str = "struct O { float4 t0 : SV_Target0; float4 t1 : SV_Target1; };\nO main() { O o; o.t0 = float4(0.125, 0.25, 0.375, 0.5); o.t1 = float4(0.5, 0.25, 0.75, 0.125); return o; }\n";
const CLEAR: [f32; 4] = [0.5, 1.0, 0.25, 2.0];

fn draw(blend: D3D12_BLEND_DESC) -> Option<Result<[f32; 4], String>> {
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return None;
        }
        let dev = dev?;
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).ok()?;
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 0, pParameters: std::ptr::null(), NumStaticSamplers: 0, pStaticSamplers: std::ptr::null(), Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE } },
        };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).ok()?;
        let blob = blob?;
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).ok()?;
        let vs = bb_d3d12::dxc::compile(VS, "vs_6_6").expect("the vertex shader compiles");
        let ps = bb_d3d12::dxc::compile(PS, "ps_6_6").expect("the pixel shader compiles");
        let code = |b: &Vec<u8>| D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr() as *const _, BytecodeLength: b.len() };
        let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
        formats[0] = DXGI_FORMAT_R32G32B32A32_FLOAT;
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
        let pso = match pso {
            Ok(p) => p,
            Err(e) => return Some(Err(format!("{e}"))),
        };
        let td = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 4, Height: 4, DepthOrArraySize: 1, MipLevels: 1, Format: DXGI_FORMAT_R32G32B32A32_FLOAT, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default() };
        let mut target: Option<ID3D12Resource> = None;
        dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &td, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut target).unwrap();
        let target = target.unwrap();
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        dev.GetCopyableFootprints(&td, 0, 1, 0, Some(&mut fp), None, None, Some(&mut total));
        let bd = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: total, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
        let mut back: Option<ID3D12Resource> = None;
        dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &bd, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back).unwrap();
        let back = back.unwrap();
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() }).unwrap();
        let rtv = heap.GetCPUDescriptorHandleForHeapStart();
        dev.CreateRenderTargetView(&target, None, rtv);
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        list.SetGraphicsRootSignature(&root);
        list.SetPipelineState(&pso);
        list.OMSetRenderTargets(1, Some(&rtv), false, None);
        list.ClearRenderTargetView(rtv, &CLEAR, None);
        list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 4.0, Height: 4.0, MinDepth: 0.0, MaxDepth: 1.0 }]);
        list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: 4, bottom: 4 }]);
        list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        list.DrawInstanced(3, 1, 0, 0);
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::transmute_copy(&target), Subresource: 0, StateBefore: D3D12_RESOURCE_STATE_RENDER_TARGET, StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE }) },
        }]);
        let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&target), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
        let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&back), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp } };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        list.Close().expect("the list closes");
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        let mut p = std::ptr::null_mut();
        back.Map(0, None, Some(&mut p)).unwrap();
        let px = ((p as *const u8).add(fp.Offset as usize + fp.Footprint.RowPitch as usize) as *const [f32; 4]).add(1).read_unaligned();
        back.Unmap(0, None);
        Some(Ok(px))
    }
}

fn title_blend(dest: D3D12_BLEND, dest_alpha: D3D12_BLEND, slots: usize) -> D3D12_BLEND_DESC {
    let mut b = D3D12_BLEND_DESC { AlphaToCoverageEnable: false.into(), IndependentBlendEnable: true.into(), ..Default::default() };
    for rt in b.RenderTarget.iter_mut() {
        rt.LogicOp = D3D12_LOGIC_OP_NOOP;
        rt.RenderTargetWriteMask = 0xF;
        rt.SrcBlend = D3D12_BLEND_ONE;
        rt.DestBlend = D3D12_BLEND_ZERO;
        rt.BlendOp = D3D12_BLEND_OP_ADD;
        rt.SrcBlendAlpha = D3D12_BLEND_ONE;
        rt.DestBlendAlpha = D3D12_BLEND_ZERO;
        rt.BlendOpAlpha = D3D12_BLEND_OP_ADD;
    }
    for rt in b.RenderTarget.iter_mut().take(slots) {
        rt.BlendEnable = true.into();
        rt.SrcBlend = D3D12_BLEND_ONE;
        rt.DestBlend = dest;
        rt.BlendOp = D3D12_BLEND_OP_ADD;
        rt.SrcBlendAlpha = D3D12_BLEND_ONE;
        rt.DestBlendAlpha = dest_alpha;
        rt.BlendOpAlpha = D3D12_BLEND_OP_ADD;
        rt.LogicOp = D3D12_LOGIC_OP_NOOP;
        rt.RenderTargetWriteMask = 0xF;
    }
    b
}

#[test]
fn second_colour_scales_the_destination() {
    let Some(r) = draw(title_blend(D3D12_BLEND_SRC1_COLOR, D3D12_BLEND_SRC1_ALPHA, 1)) else { return };
    let px = r.unwrap_or_else(|e| panic!("the PC refuses the pipeline: {e}"));
    let (c0, c1) = ([0.125f32, 0.25, 0.375, 0.5], [0.5f32, 0.25, 0.75, 0.125]);
    let want = [c0[0] + c1[0] * CLEAR[0], c0[1] + c1[1] * CLEAR[1], c0[2] + c1[2] * CLEAR[2], c0[3] + c1[3] * CLEAR[3]];
    println!("SRC1_COLOR / SRC1_ALPHA: {px:?}, wanted {want:?}");
    assert_eq!(px, want);
}

#[test]
fn inverse_second_colour_scales_the_destination() {
    let Some(r) = draw(title_blend(D3D12_BLEND_INV_SRC1_COLOR, D3D12_BLEND_INV_SRC1_ALPHA, 1)) else { return };
    let px = r.unwrap_or_else(|e| panic!("the PC refuses the pipeline: {e}"));
    let (c0, c1) = ([0.125f32, 0.25, 0.375, 0.5], [0.5f32, 0.25, 0.75, 0.125]);
    let want = [c0[0] + (1.0 - c1[0]) * CLEAR[0], c0[1] + (1.0 - c1[1]) * CLEAR[1], c0[2] + (1.0 - c1[2]) * CLEAR[2], c0[3] + (1.0 - c1[3]) * CLEAR[3]];
    println!("INV_SRC1_COLOR / INV_SRC1_ALPHA: {px:?}, wanted {want:?}");
    assert_eq!(px, want);
}

#[test]
fn the_pc_refuses_the_second_colour_in_other_slots() {
    let Some(r) = draw(title_blend(D3D12_BLEND_SRC1_COLOR, D3D12_BLEND_SRC1_ALPHA, 8)) else { return };
    println!("all eight slots: {r:?}");
    assert!(r.is_err());
    let Some(r) = draw(title_blend(D3D12_BLEND_SRC1_COLOR, D3D12_BLEND_SRC1_ALPHA, 2)) else { return };
    println!("two slots: {r:?}");
    assert!(r.is_err());
}
