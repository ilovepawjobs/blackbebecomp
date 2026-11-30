use bb_shader::decode::decode;
use bb_shader::translate::{translate_compute, Resource};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const HEAP_BASE: u32 = 0x1000_0000;
const POOL_FIRST: u32 = 16;
const POOL_SLOTS: u32 = 16;
const NULL_SRV: u32 = 32;
const NULL_UAV: u32 = 33;
const PAGE_TABLE: u32 = 34;
const META_TABLE: u32 = 35;
const OUT_UAV: u32 = 37;
const HEAP_TOTAL: u32 = 40;

unsafe fn make_buf(dev: &ID3D12Device, heap: D3D12_HEAP_TYPE, bytes: u64, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if heap == D3D12_HEAP_TYPE_DEFAULT { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    };
    let mut res = None;
    unsafe { dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut res) }.unwrap();
    res.unwrap()
}

unsafe fn write_upload(res: &ID3D12Resource, data: &[u8]) {
    let mut p = std::ptr::null_mut();
    unsafe {
        res.Map(0, None, Some(&mut p)).unwrap();
        std::ptr::copy_nonoverlapping(data.as_ptr(), p as *mut u8, data.len());
        res.Unmap(0, None);
    }
}

unsafe fn raw_srv(dev: &ID3D12Device, res: Option<&ID3D12Resource>, first_dword: u64, dwords: u32, h: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: first_dword, NumElements: dwords, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
    };
    unsafe { dev.CreateShaderResourceView(res, Some(&desc), h) };
}

unsafe fn raw_uav(dev: &ID3D12Device, res: Option<&ID3D12Resource>, first_dword: u64, dwords: u32, h: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: first_dword, NumElements: dwords, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } },
    };
    unsafe { dev.CreateUnorderedAccessView(res, None, Some(&desc), h) };
}

fn words_bytes(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn make_root(dev: &ID3D12Device) -> ID3D12RootSignature {
    let param = D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
        Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 99, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: 1,
                pParameters: &param,
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                ..Default::default()
            },
        },
    };
    let mut blob = None;
    unsafe { D3D12SerializeVersionedRootSignature(&desc, &mut blob, None) }.unwrap();
    let blob = blob.unwrap();
    unsafe { dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())) }.unwrap()
}

fn run_shader(hlsl: &str, dev: &ID3D12Device, queue: &ID3D12CommandQueue, root: &ID3D12RootSignature, heap: &ID3D12DescriptorHeap, cbv: &ID3D12Resource, targets: &[(&ID3D12Resource, &ID3D12Resource)]) {
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    let dxil = bb_d3d12::dxc::compile(hlsl, "cs_6_6").unwrap_or_else(|e| panic!("{e}\n{hlsl}"));
    unsafe {
        let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr().cast(), BytecodeLength: dxil.len() },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = dev.CreateComputePipelineState(&pso_desc).unwrap();
        drop(std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature));
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, &pso).unwrap();
        list.SetComputeRootSignature(root);
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootConstantBufferView(0, cbv.GetGPUVirtualAddress());
        list.Dispatch(1, 1, 1);
        for &(src, dst) in targets {
            let b1 = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(Some(src.clone())),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
                ..Default::default()
            };
            let mut barriers = [b1];
            list.ResourceBarrier(&barriers);
            std::mem::ManuallyDrop::drop(&mut (*barriers[0].Anonymous.Transition).pResource);
            list.CopyResource(dst, src);
            let b2 = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(Some(src.clone())),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                        StateAfter: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    }),
                },
                ..Default::default()
            };
            let mut barriers = [b2];
            list.ResourceBarrier(&barriers);
            std::mem::ManuallyDrop::drop(&mut (*barriers[0].Anonymous.Transition).pResource);
        }
        list.Close().unwrap();
        queue.ExecuteCommandLists(&[Some(list.into())]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Signal(&fence, 1).unwrap();
        while fence.GetCompletedValue() < 1 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

unsafe fn read_u32s(res: &ID3D12Resource, count: usize) -> Vec<u32> {
    let mut p = std::ptr::null_mut();
    let mut out = vec![0u32; count];
    unsafe {
        res.Map(0, None, Some(&mut p)).unwrap();
        std::ptr::copy_nonoverlapping(p as *const u32, out.as_mut_ptr(), count);
        res.Unmap(0, None);
    }
    out
}

#[test]
fn dynamic_typed_loads_and_stores_match_per_slot_metadata_on_gpu() {
    let load_isa = [
        0x7E32_0500,
        0x801E_1905,
        0x801F_FD80,
        0xF408_0F0F, 0xFA00_0000,
        0xBF8C_C07F,
        0x7E02_0080,
        0xE00C_2000, 0x800F_0100,
        0xBF8C_0F70,
        0xBF81_0000,
    ];
    let load_ins = decode(&words_bytes(&load_isa)).unwrap();
    let load_tr = translate_compute(&load_ins, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
    assert!(load_tr.resources.iter().any(|r| r.is_dynamic() && matches!(r, Resource::TableTyped { .. })), "{:?}", load_tr.resources);
    let load_hlsl = load_tr.hlsl(0);
    assert!(load_hlsl.contains("bb_meta(") && load_hlsl.contains("bb_rsize("), "{load_hlsl}");

    let store_isa = [
        0x7E32_0500,
        0x801E_1905,
        0x801F_FD80,
        0xF408_0F0F, 0xFA00_0000,
        0xBF8C_C07F,
        0x7E02_0081,
        0xE01C_2000, 0x800F_0100,
        0xBF8C_0F70,
        0xBF81_0000,
    ];
    let store_ins = decode(&words_bytes(&store_isa)).unwrap();
    let store_tr = translate_compute(&store_ins, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
    assert!(store_tr.resources.iter().any(|r| r.is_dynamic() && matches!(r, Resource::TableRwTyped { .. })), "{:?}", store_tr.resources);

    let rwbuf_isa = [
        0x7E32_0500,
        0x801E_1905,
        0x801F_FD80,
        0xF408_0F0F, 0xFA00_0000,
        0xBF8C_C07F,
        0x7E02_0081,
        0xE070_1000, 0x800F_0100,
        0xBF8C_0F70,
        0xBF81_0000,
    ];
    let rwbuf_ins = decode(&words_bytes(&rwbuf_isa)).unwrap();
    let rwbuf_tr = translate_compute(&rwbuf_ins, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
    assert!(rwbuf_tr.resources.iter().any(|r| r.is_dynamic() && matches!(r, Resource::TableRwBuffer { .. })), "{:?}", rwbuf_tr.resources);
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    bb_d3d12::dxc::compile(&load_hlsl, "cs_6_6").unwrap_or_else(|e| panic!("{e}\n{load_hlsl}"));
    let store_hlsl = store_tr.hlsl(0);
    bb_d3d12::dxc::compile(&store_hlsl, "cs_6_6").unwrap_or_else(|e| panic!("{e}\n{store_hlsl}"));
    let rwbuf_hlsl = rwbuf_tr.hlsl(0);
    bb_d3d12::dxc::compile(&rwbuf_hlsl, "cs_6_6").unwrap_or_else(|e| panic!("{e}\n{rwbuf_hlsl}"));

    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).expect("device");
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let root = make_root(&dev);
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: HEAP_TOTAL,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        }).unwrap();
        let stride_h = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        let handle = |idx: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + (idx * stride_h) as usize };

        raw_srv(&dev, None, 0, 1, handle(NULL_SRV));
        raw_uav(&dev, None, 0, 1, handle(NULL_UAV));

        let pt = make_buf(&dev, D3D12_HEAP_TYPE_UPLOAD, 256, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut pt_data = [u32::MAX; 64];
        pt_data[0] = POOL_FIRST;
        write_upload(&pt, &words_bytes(&pt_data));
        raw_srv(&dev, Some(&pt), 0, 64, handle(PAGE_TABLE));

        let src_f32 = make_buf(&dev, D3D12_HEAP_TYPE_UPLOAD, 256, D3D12_RESOURCE_STATE_GENERIC_READ);
        write_upload(&src_f32, &words_bytes(&[1.0f32.to_bits(), 2.0f32.to_bits(), 3.0f32.to_bits(), 4.0f32.to_bits()]));
        raw_srv(&dev, Some(&src_f32), 0, 64, handle(POOL_FIRST + 0));

        let src_r16 = make_buf(&dev, D3D12_HEAP_TYPE_UPLOAD, 256, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut r16_bytes = vec![0u8; 64];
        r16_bytes[6..8].copy_from_slice(&0x1234u16.to_le_bytes());
        r16_bytes[8..10].copy_from_slice(&0x5678u16.to_le_bytes());
        r16_bytes[10..12].copy_from_slice(&0x9ABCu16.to_le_bytes());
        write_upload(&src_r16, &r16_bytes);
        raw_srv(&dev, Some(&src_r16), 0, 16, handle(POOL_FIRST + 1));

        let src_r8 = make_buf(&dev, D3D12_HEAP_TYPE_UPLOAD, 256, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut r8_bytes = vec![0u8; 64];
        r8_bytes[3] = 0xAA;
        r8_bytes[4] = 0xBB;
        write_upload(&src_r8, &r8_bytes);
        raw_srv(&dev, Some(&src_r8), 0, 16, handle(POOL_FIRST + 2));

        let dst_u16 = make_buf(&dev, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let rb_u16 = make_buf(&dev, D3D12_HEAP_TYPE_READBACK, 256, D3D12_RESOURCE_STATE_COPY_DEST);
        raw_uav(&dev, Some(&dst_u16), 0, 64, handle(POOL_FIRST + 4));

        let dst_u8 = make_buf(&dev, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let rb_u8 = make_buf(&dev, D3D12_HEAP_TYPE_READBACK, 256, D3D12_RESOURCE_STATE_COPY_DEST);
        raw_uav(&dev, Some(&dst_u8), 0, 64, handle(POOL_FIRST + 5));

        let dst_raw = make_buf(&dev, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let rb_raw = make_buf(&dev, D3D12_HEAP_TYPE_READBACK, 256, D3D12_RESOURCE_STATE_COPY_DEST);
        raw_uav(&dev, Some(&dst_raw), 0, 64, handle(POOL_FIRST + 6));

        let out_buf = make_buf(&dev, D3D12_HEAP_TYPE_DEFAULT, 512, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let rb_out = make_buf(&dev, D3D12_HEAP_TYPE_READBACK, 512, D3D12_RESOURCE_STATE_COPY_DEST);
        raw_uav(&dev, Some(&out_buf), 0, 128, handle(OUT_UAV));

        let meta = make_buf(&dev, D3D12_HEAP_TYPE_UPLOAD, 512, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut meta_words = vec![0u32; 128];
        meta_words[0] = POOL_FIRST;
        meta_words[1] = POOL_SLOTS;
        let set_meta = |mw: &mut [u32], q: usize, word: u32, size: u32| {
            mw[4 + q * 2] = word;
            mw[4 + q * 2 + 1] = size;
        };
        set_meta(&mut meta_words, 0, 16 | (2 << 16), 16);
        set_meta(&mut meta_words, 1, 2 | (57 << 16) | (6 << 24), 4);
        set_meta(&mut meta_words, 2, 1 | (62 << 16) | (3 << 24), 2);
        set_meta(&mut meta_words, 4, 2 | (57 << 16) | (2 << 24), 8);
        set_meta(&mut meta_words, 5, 1 | (62 << 16) | (1 << 24), 4);
        set_meta(&mut meta_words, 6, 4 | (4 << 24), 32);
        write_upload(&meta, &words_bytes(&meta_words));
        raw_srv(&dev, Some(&meta), 0, 128, handle(META_TABLE));

        let cbv = make_buf(&dev, D3D12_HEAP_TYPE_UPLOAD, 256, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut cbv_words = [0u32; 64];
        cbv_words[0] = NULL_SRV;
        cbv_words[1] = OUT_UAV;
        cbv_words[8] = HEAP_BASE;
        cbv_words[16] = HEAP_BASE;
        cbv_words[17] = 2048;
        cbv_words[18] = 0;
        cbv_words[19] = PAGE_TABLE;
        cbv_words[20] = 0;
        cbv_words[21] = 0;
        cbv_words[22] = 0;
        cbv_words[23] = META_TABLE;
        write_upload(&cbv, &words_bytes(&cbv_words));

        let nonunif_hlsl = r#"
cbuffer BbDraw : register(b0, space99) { uint4 bb_index[1]; uint4 bb_strides[1]; uint4 bb_user_data[1]; uint bb_base_vertex; uint bb_base_instance; uint4 bb_heap[2]; };
uint bb_slot(uint lo, uint hi, uint t, uint none) { uint4 m = bb_heap[t]; uint o = lo - m.x; uint sh = t == 0u ? 5u : 4u; if (hi != 0u || lo < m.x || (o >> sh) >= m.y) return none; if (t != 0u) return m.z + (o >> 4); ByteAddressBuffer pt = ResourceDescriptorHeap[m.w]; uint b = pt.Load((o >> 16) << 2); return b == 0xFFFFFFFFu ? none : b + ((o & 0xFFFFu) >> 5); }
uint bb_meta(uint s) { ByteAddressBuffer mt = ResourceDescriptorHeap[bb_heap[1].w]; uint first = mt.Load(0); uint count = mt.Load(4); uint q = s - first; if (s < first || q >= count) return 0u; return mt.Load(16u + (q << 3)); }
uint bb_meta_size(uint s) { ByteAddressBuffer mt = ResourceDescriptorHeap[bb_heap[1].w]; uint first = mt.Load(0); uint count = mt.Load(4); uint q = s - first; if (s < first || q >= count) return 0u; return mt.Load(20u + (q << 3)); }
uint bb_bits(ByteAddressBuffer b, uint a, uint n) { uint w = b.Load(a & ~3u) >> ((a & 3u) * 8u); if (n < 32u && (a & 3u) * 8u + n > 32u) w |= b.Load((a & ~3u) + 4u) << (32u - (a & 3u) * 8u); return n == 32u ? w : (w & ((1u << n) - 1u)); }
uint4 bb_typed(ByteAddressBuffer b, uint a, uint f) {
    switch (f) {
    case 2u: return uint4(bb_bits(b, a + 0u, 32u), bb_bits(b, a + 4u, 32u), bb_bits(b, a + 8u, 32u), bb_bits(b, a + 12u, 32u));
    case 57u: return uint4(bb_bits(b, a + 0u, 16u), 0u, 0u, 1u);
    case 62u: return uint4(bb_bits(b, a + 0u, 8u), 0u, 0u, 1u);
    default: return uint4(0u, 0u, 0u, 0u);
    }
}
void bb_store16(RWByteAddressBuffer b, uint a, uint v) { uint s = (a & 2u) * 8u, m = 0xFFFFu << s, o = b.Load(a & ~3u); [loop] for (;;) { uint p; b.InterlockedCompareExchange(a & ~3u, o, (o & ~m) | ((v << s) & m), p); if (p == o) break; o = p; } }
void bb_store8(RWByteAddressBuffer b, uint a, uint v) { uint s = (a & 3u) * 8u, m = 0xFFu << s, o = b.Load(a & ~3u); [loop] for (;;) { uint p; b.InterlockedCompareExchange(a & ~3u, o, (o & ~m) | ((v << s) & m), p); if (p == o) break; o = p; } }
void bb_typed_store(RWByteAddressBuffer b, uint a, uint f, uint4 v, uint n, bool d16) {
    switch (f) {
    case 57u: { bb_store16(b, a, min(v.x, 0xFFFFu)); return; }
    case 62u: { bb_store8(b, a, min(v.x, 0xFFu)); return; }
    default: return;
    }
}
[numthreads(8, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    uint lane = tid.x;
    uint desc_idx = (lane == 0u) ? 0u : (lane <= 3u ? 1u : (lane <= 5u ? 2u : (lane == 6u ? 15u : 9999u)));
    uint elem = (lane == 0u) ? 0u : (lane <= 3u ? (lane - 1u) : (lane <= 5u ? (lane - 4u) : 0u));
    uint slot = bb_slot(bb_heap[0].x + desc_idx * 32u, 0u, 0u, bb_index[0].x);
    uint w = bb_meta(slot);
    uint sz = bb_meta_size(slot);
    uint a = elem * (w & 0xFFFFu);
    ByteAddressBuffer b = ResourceDescriptorHeap[NonUniformResourceIndex(slot)];
    uint4 r = (a < sz) ? bb_typed(b, a + (w >> 24), (w >> 16) & 0xFFu) : uint4(0u, 0u, 0u, 0u);
    RWByteAddressBuffer outb = ResourceDescriptorHeap[bb_index[0].y];
    outb.Store4(lane * 16u, r);

    uint w_desc = (lane < 5u) ? 4u : (lane < 7u ? 5u : 6u);
    uint w_elem = (lane < 5u) ? lane : (lane < 7u ? (lane - 5u) : 0u);
    uint w_slot = bb_slot(bb_heap[0].x + w_desc * 32u, 0u, 0u, 33u);
    uint ww = bb_meta(w_slot);
    uint wsz = bb_meta_size(w_slot);
    uint wa = w_elem * (ww & 0xFFFFu);
    RWByteAddressBuffer wb = ResourceDescriptorHeap[NonUniformResourceIndex(w_slot)];
    if (w_desc < 6u) {
        if (wa < wsz) bb_typed_store(wb, wa + (ww >> 24), (ww >> 16) & 0xFFu, uint4(0x100u + lane, 0u, 0u, 0u), 1u, false);
    } else {
        wb.Store(wa + (ww >> 24), 0xDEADBEEFu);
    }
}
"#;
        run_shader(nonunif_hlsl, &dev, &queue, &root, &heap, &cbv, &[(&out_buf, &rb_out), (&dst_u16, &rb_u16), (&dst_u8, &rb_u8), (&dst_raw, &rb_raw)]);
        let got = read_u32s(&rb_out, 32);
        assert_eq!(&got[0..4], &[1.0f32.to_bits(), 2.0f32.to_bits(), 3.0f32.to_bits(), 4.0f32.to_bits()]);
        assert_eq!(&got[4..8], &[0x1234, 0, 0, 1]);
        assert_eq!(&got[8..12], &[0x5678, 0, 0, 1]);
        assert_eq!(&got[12..16], &[0, 0, 0, 0]);
        assert_eq!(&got[16..20], &[0xAA, 0, 0, 1]);
        assert_eq!(&got[20..24], &[0xBB, 0, 0, 1]);
        assert_eq!(&got[24..28], &[0, 0, 0, 0]);
        assert_eq!(&got[28..32], &[0, 0, 0, 0]);

        let u16_got = read_u32s(&rb_u16, 4);
        assert_eq!(u16_got[0], 0x0100_0000);
        assert_eq!(u16_got[1], 0x0102_0101);
        assert_eq!(u16_got[2], 0x0000_0103);
        assert_eq!(u16_got[3], 0);

        let u8_got = read_u32s(&rb_u8, 2);
        assert_eq!(u8_got[0], 0x00FF_FF00);
        assert_eq!(u8_got[1], 0);

        let raw_got = read_u32s(&rb_raw, 4);
        assert_eq!(raw_got[0], 0);
        assert_eq!(raw_got[1], 0xDEAD_BEEF);
    }
}
