
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const W: u32 = 16;
const H: u32 = 8;

const T_GRID: [u32; 17] = [
    0x7e060d03,
    0x36020081,
    0x2c000081,
    0x7e040c03,
    0x7e0802f2,
    0x7e020d01,
    0x7e000d00,
    0x06020701,
    0x7e060280,
    0x06040102,
    0x10020208,
    0x10040409,
    0x0602020a,
    0x0604040b,
    0xf80008cf, 0x04030201,
    0xbf810000,
];

const PS: &str = "float4 main(float4 pos : SV_Position) : SV_Target { return float4(pos.x, pos.y, 0.0, 7.0); }\n";

const RAW_VS: &str = "float4 main(uint v : SV_VertexID, uint i : SV_InstanceID) : SV_Position {\n    float2 c = float2(v & 1u, v >> 1u);\n    return float4((float2(i, 0.0) + c) * float2(2.0 / 16.0, -2.0 / 8.0) + float2(-1.0, 1.0), 0.0, 1.0);\n}\n";

struct Rig {
    dev: ID3D12Device,
    queue: ID3D12CommandQueue,
    root: ID3D12RootSignature,
}

fn rig() -> Option<Rig> {
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return None;
        }
        let dev = dev?;
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).ok()?;
        let params = [D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 99, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL }];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: params.as_ptr(), NumStaticSamplers: 0, pStaticSamplers: std::ptr::null(), Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE } },
        };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).ok()?;
        let blob = blob?;
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).ok()?;
        Some(Rig { dev, queue, root })
    }
}

unsafe fn buffer(dev: &ID3D12Device, width: u64, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let h = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: width, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }.expect("buffer");
    r.unwrap()
}

fn draw(rig: &Rig, vs: &str, constants: &[u32], indexed: bool, instances: u32, start_instance: u32) -> Vec<(u32, u32)> {
    let vs = bb_d3d12::dxc::compile(vs, "vs_6_6").unwrap_or_else(|e| panic!("the vertex shader compiles: {e}\n{vs}"));
    let ps = bb_d3d12::dxc::compile(PS, "ps_6_6").expect("the pixel shader compiles");
    let code = |b: &Vec<u8>| D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr() as *const _, BytecodeLength: b.len() };
    let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
    formats[0] = DXGI_FORMAT_R32G32B32A32_FLOAT;
    let mut blend = D3D12_BLEND_DESC::default();
    blend.RenderTarget[0].RenderTargetWriteMask = 0xF;
    let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(rig.root.clone())),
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
    unsafe {
        let pso: windows::core::Result<ID3D12PipelineState> = rig.dev.CreateGraphicsPipelineState(&desc);
        drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
        let pso = pso.expect("the PC makes the pipeline");
        let td = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: W as u64, Height: H, DepthOrArraySize: 1, MipLevels: 1, Format: DXGI_FORMAT_R32G32B32A32_FLOAT, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default() };
        let mut target: Option<ID3D12Resource> = None;
        rig.dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &td, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut target).unwrap();
        let target = target.unwrap();
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        rig.dev.GetCopyableFootprints(&td, 0, 1, 0, Some(&mut fp), None, None, Some(&mut total));
        let back = buffer(&rig.dev, total, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let cb = buffer(&rig.dev, 512, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut p = std::ptr::null_mut();
        cb.Map(0, None, Some(&mut p)).unwrap();
        std::ptr::write_bytes(p as *mut u8, 0, 512);
        assert!(constants.len() * 4 <= 256);
        std::ptr::copy_nonoverlapping(constants.as_ptr() as *const u8, p as *mut u8, constants.len() * 4);
        std::ptr::copy_nonoverlapping([0u16, 1, 2, 3].as_ptr() as *const u8, (p as *mut u8).add(256), 8);
        cb.Unmap(0, None);
        let heap: ID3D12DescriptorHeap = rig.dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() }).unwrap();
        let rtv = heap.GetCPUDescriptorHandleForHeapStart();
        rig.dev.CreateRenderTargetView(&target, None, rtv);
        let alloc: ID3D12CommandAllocator = rig.dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = rig.dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        list.SetGraphicsRootSignature(&rig.root);
        list.SetPipelineState(&pso);
        list.SetGraphicsRootConstantBufferView(0, cb.GetGPUVirtualAddress());
        list.OMSetRenderTargets(1, Some(&rtv), false, None);
        list.ClearRenderTargetView(rtv, &[0.0; 4], None);
        list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: W as f32, Height: H as f32, MinDepth: 0.0, MaxDepth: 1.0 }]);
        list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: W as i32, bottom: H as i32 }]);
        list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        if indexed {
            list.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW { BufferLocation: cb.GetGPUVirtualAddress() + 256, SizeInBytes: 8, Format: DXGI_FORMAT_R16_UINT }));
            list.DrawIndexedInstanced(4, instances, 0, 0, start_instance);
        } else {
            list.DrawInstanced(4, instances, 0, start_instance);
        }
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::transmute_copy(&target), Subresource: 0, StateBefore: D3D12_RESOURCE_STATE_RENDER_TARGET, StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE }) },
        }]);
        let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&target), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
        let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&back), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp } };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        list.Close().expect("the list closes");
        rig.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = rig.dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        rig.queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        let mut p = std::ptr::null_mut();
        back.Map(0, None, Some(&mut p)).unwrap();
        let mut out = Vec::new();
        for y in 0..H {
            let row = (p as *const u8).add(fp.Offset as usize + y as usize * fp.Footprint.RowPitch as usize) as *const [f32; 4];
            for x in 0..W {
                if row.add(x as usize).read_unaligned()[3] == 7.0 {
                    out.push((x, y));
                }
            }
        }
        back.Unmap(0, None);
        out
    }
}

fn translated(start_instance: u32) -> (String, Vec<u32>) {
    let bytes: Vec<u8> = T_GRID.iter().flat_map(|w| w.to_le_bytes()).collect();
    let ins = bb_shader::decode::decode(&bytes).unwrap();
    let t = bb_shader::translate::translate_exports(bb_shader::translate::Stage::Vertex, &ins, &[], None).unwrap_or_else(|e| panic!("{}", e.0));
    let (rr, ur) = t.table_rows();
    let (res_n, user_n) = (rr as usize * 4, ur as usize * 4);
    let mut c = vec![0u32; 2 * res_n + user_n + 4];
    for (k, f) in [2.0 / W as f32, -2.0 / H as f32, -1.0, 1.0].iter().enumerate() {
        c[2 * res_n + k] = f.to_bits();
    }
    c[2 * res_n + user_n] = 0;
    c[2 * res_n + user_n + 1] = start_instance;
    (t.hlsl(0), c)
}

#[test]
fn the_pcs_instance_id_does_not_include_the_start_instance() {
    let Some(rig) = rig() else { return };
    for indexed in [false, true] {
        for (n, start) in [(5u32, 0u32), (5, 3), (16, 9), (1, 7)] {
            let want: Vec<(u32, u32)> = (0..n).map(|x| (x, 0)).collect();
            assert_eq!(draw(&rig, RAW_VS, &[0; 4], indexed, n, start), want, "indexed {indexed}: {n} instances from start instance {start}");
        }
    }
}

#[test]
fn each_instance_lands_where_the_console_puts_it() {
    let Some(rig) = rig() else { return };
    let (hlsl, _) = translated(0);
    assert!(hlsl.contains("uint bb_instance : SV_InstanceID") && hlsl.contains("    v3 = bb_instance;\n") && hlsl.contains("    s3 = bb_start_instance;\n"), "{hlsl}");
    for indexed in [false, true] {
        for (n, start) in [(1u32, 0u32), (5, 0), (5, 3), (16, 7), (3, 1)] {
            let (hlsl, c) = translated(start);
            let want: Vec<(u32, u32)> = (0..n).map(|x| (x, start)).collect();
            assert_eq!(draw(&rig, &hlsl, &c, indexed, n, start), want, "indexed {indexed}: {n} instances from start instance {start}");
        }
    }
    let (hlsl, c) = translated(0);
    assert_eq!(draw(&rig, &hlsl, &c, false, 5, 3), (0..5).map(|x| (x, 0)).collect::<Vec<_>>());
}
