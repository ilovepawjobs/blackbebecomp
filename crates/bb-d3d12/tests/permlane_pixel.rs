use bb_shader::decode::decode;
use bb_shader::translate::{translate_exports_wave, Stage};
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

fn words_bytes(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn make_root(dev: &ID3D12Device) -> ID3D12RootSignature {
    let param = D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 4 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: &param, ..Default::default() },
        },
    };
    let mut blob = None;
    unsafe { D3D12SerializeVersionedRootSignature(&desc, &mut blob, None) }.unwrap();
    let blob = blob.unwrap();
    unsafe { dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())) }.unwrap()
}

#[test]
fn pixel_permlane_variants_translate_compile_and_match_reference_on_gpu() {
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    for (op, flags, masked) in [
        (0xd7770000u32, 0u32, false),
        (0xd7780000, 0, false),
        (0xd7780000, 0, true),
        (0xd7780000, 1 << 12, true),
        (0xd7780000, 1 << 11, true),
        (0xd7780001, 0, false),
    ] {
        let mut w = vec![0x7e020285, 0x7e000289];
        if masked {
            w.extend([0x7d840281, 0xbe823c6a]);
        }
        w.extend([op | flags, 0x02010101]);
        if masked {
            w.push(0xbefe0302);
        }
        w.extend([0xf800080f, 0x00000000, 0xbf810000]);
        let ins = decode(&words_bytes(&w)).unwrap();
        let hlsl = translate_exports_wave(Stage::Pixel, &ins, &[], None, Some(true)).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        bb_d3d12::dxc::compile(&hlsl, "ps_6_6").unwrap_or_else(|e| panic!("{e}\n{hlsl}"));
    }

    let vs_hlsl = r#"
struct VSOut { float4 pos : SV_Position; };
VSOut main(uint id : SV_VertexID) {
    VSOut o;
    float2 p = float2((id == 1u) ? 3.0f : -1.0f, (id == 2u) ? 3.0f : -1.0f);
    o.pos = float4(p, 0.0f, 1.0f);
    return o;
}
"#;
    let ps_hlsl = r#"
cbuffer C : register(b0) { uint s1; uint s2; uint mask; uint mode; };
struct VSOut { float4 pos : SV_Position; };
uint4 main(VSOut inp) : SV_Target0 {
    uint pll = WaveGetLaneIndex();
    uint r = pll & 15u;
    uint sel = ((r < 8u ? (s1 >> (r * 4u)) : (s2 >> ((r - 8u) * 4u)))) & 15u;
    uint src_same = (pll & ~15u) | sel;
    uint src_x = ((pll & ~15u) ^ 16u) | sel;
    uint v_src = 0x100u + pll;
    bool bb_ex = ((mask >> (pll & 31u)) & 1u) != 0u;

    uint same_val = WaveReadLaneAt(v_src, src_same);
    uint x_val = WaveReadLaneAt(v_src, src_x);
    uint pe = WaveReadLaneAt(bb_ex ? 1u : 0u, src_x);

    uint out_fi0_bc0 = 0x9000u + pll;
    if (bb_ex && pe != 0u) out_fi0_bc0 = x_val;

    uint out_fi0_bc1 = 0x9000u + pll;
    if (bb_ex) out_fi0_bc1 = pe != 0u ? x_val : 0u;

    uint out_fi1 = 0x9000u + pll;
    if (bb_ex) out_fi1 = x_val;

    return uint4(pll, same_val, mode == 0u ? out_fi0_bc0 : (mode == 1u ? out_fi0_bc1 : out_fi1), x_val);
}
"#;
    let vs_dxil = bb_d3d12::dxc::compile(vs_hlsl, "vs_6_6").unwrap();
    let ps_dxil = bb_d3d12::dxc::compile(ps_hlsl, "ps_6_6").unwrap();

    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).expect("device");
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let root = make_root(&dev);

        let rtv_heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: 1,
            ..Default::default()
        }).unwrap();

        let rt_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 8,
            Height: 8,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R32G32B32A32_UINT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut rt: Option<ID3D12Resource> = None;
        dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &rt_desc, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut rt).unwrap();
        let rt = rt.unwrap();
        dev.CreateRenderTargetView(&rt, None, rtv_heap.GetCPUDescriptorHandleForHeapStart());

        let rb_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 256 * 8,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut rb: Option<ID3D12Resource> = None;
        dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &rb_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut rb).unwrap();
        let rb = rb.unwrap();

        let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs_dxil.as_ptr().cast(), BytecodeLength: vs_dxil.len() },
            PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps_dxil.as_ptr().cast(), BytecodeLength: ps_dxil.len() },
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, ..Default::default() },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        pso_desc.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        pso_desc.RTVFormats[0] = DXGI_FORMAT_R32G32B32A32_UINT;
        let pso: ID3D12PipelineState = dev.CreateGraphicsPipelineState(&pso_desc).unwrap();
        drop(std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature));

        let s1: u32 = 0x1032_5476;
        let s2: u32 = 0x98BA_DCFE;
        let mask: u32 = 0xA55A_3C96;

        for mode in 0..3u32 {
            let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso).unwrap();
            list.SetGraphicsRootSignature(&root);
            list.SetGraphicsRoot32BitConstants(0, 4, [s1, s2, mask, mode].as_ptr().cast(), 0);
            let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            let vp = D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 8.0, Height: 8.0, MinDepth: 0.0, MaxDepth: 1.0 };
            let sc = windows::Win32::Foundation::RECT { left: 0, top: 0, right: 8, bottom: 8 };
            list.RSSetViewports(&[vp]);
            list.RSSetScissorRects(&[sc]);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.DrawInstanced(3, 1, 0, 0);

            let b1 = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(Some(rt.clone())),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_RENDER_TARGET,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
                ..Default::default()
            };
            let mut barriers = [b1];
            list.ResourceBarrier(&barriers);
            std::mem::ManuallyDrop::drop(&mut (*barriers[0].Anonymous.Transition).pResource);

            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(rt.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(rb.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32G32B32A32_UINT, Width: 8, Height: 8, Depth: 1, RowPitch: 256 },
                    },
                },
            };
            list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
            drop(std::mem::ManuallyDrop::into_inner(src_loc.pResource));
            drop(std::mem::ManuallyDrop::into_inner(dst_loc.pResource));

            let b2 = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(Some(rt.clone())),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                        StateAfter: D3D12_RESOURCE_STATE_RENDER_TARGET,
                    }),
                },
                ..Default::default()
            };
            let mut barriers = [b2];
            list.ResourceBarrier(&barriers);
            std::mem::ManuallyDrop::drop(&mut (*barriers[0].Anonymous.Transition).pResource);

            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.into())]);
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }

            let mut p = std::ptr::null_mut();
            rb.Map(0, None, Some(&mut p)).unwrap();
            let mut seen_lanes = 0u32;
            for y in 0..8usize {
                let row = std::slice::from_raw_parts((p as *const u8).add(y * 256) as *const [u32; 4], 8);
                for &[pll, same_got, masked_got, x_got] in row {
                    assert!(pll < 32, "unexpected lane {pll}");
                    seen_lanes |= 1u32 << pll;
                    let r = pll & 15;
                    let sel = (if r < 8 { s1 >> (r * 4) } else { s2 >> ((r - 8) * 4) }) & 15;
                    let src_same = (pll & !15) | sel;
                    let src_x = ((pll & !15) ^ 16) | sel;
                    let exp_same = 0x100 + src_same;
                    let exp_x = 0x100 + src_x;
                    let dst_active = ((mask >> pll) & 1) != 0;
                    let src_active = ((mask >> src_x) & 1) != 0;
                    let exp_masked = match mode {
                        0 => if dst_active && src_active { exp_x } else { 0x9000 + pll },
                        1 => if dst_active { if src_active { exp_x } else { 0 } } else { 0x9000 + pll },
                        _ => if dst_active { exp_x } else { 0x9000 + pll },
                    };
                    assert_eq!(same_got, exp_same, "mode {mode} lane {pll} same");
                    assert_eq!(x_got, exp_x, "mode {mode} lane {pll} x");
                    assert_eq!(masked_got, exp_masked, "mode {mode} lane {pll} masked");
                }
            }
            rb.Unmap(0, None);
            assert_eq!(seen_lanes, u32::MAX, "mode {mode}: expected all 32 lanes covered");
        }
    }
}
