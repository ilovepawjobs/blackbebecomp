
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const W: u32 = 64;
const H: u32 = 16;

fn decode_999e5(v: u32) -> [f32; 4] {
    let e = (v >> 27) as i32;
    let s = 2f64.powi(e - 15 - 9);
    [((v & 0x1FF) as f64 * s) as f32, (((v >> 9) & 0x1FF) as f64 * s) as f32, (((v >> 18) & 0x1FF) as f64 * s) as f32, 1.0]
}

fn decode_1010102(v: u32) -> [f32; 4] {
    [(v & 0x3FF) as f32 / 1023.0, ((v >> 10) & 0x3FF) as f32 / 1023.0, ((v >> 20) & 0x3FF) as f32 / 1023.0, (v >> 30) as f32 / 3.0]
}

fn pattern(x: u32, y: u32) -> u32 {
    let i = y * W + x;
    i.wrapping_mul(0x9E37_79B9) ^ (i << 27) ^ (y << 5)
}

const PATTERN_HLSL: &str = "uint pattern(uint x, uint y) { uint i = y * 64u + x; return (i * 0x9E3779B9u) ^ (i << 27) ^ (y << 5); }\n";

struct Rig {
    dev: ID3D12Device,
    queue: ID3D12CommandQueue,
    root: ID3D12RootSignature,
    heap: ID3D12DescriptorHeap,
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

unsafe fn pipeline(rig: &Rig, hlsl: &str) -> ID3D12PipelineState {
    let dxil = bb_d3d12::dxc::compile(hlsl, "cs_6_6").unwrap_or_else(|e| panic!("the shader did not compile: {e}\n{hlsl}"));
    let pd = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(rig.root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr() as *const _, BytecodeLength: dxil.len() }, ..Default::default() };
    let pso: windows::core::Result<ID3D12PipelineState> = unsafe { rig.dev.CreateComputePipelineState(&pd) };
    drop(std::mem::ManuallyDrop::into_inner(pd.pRootSignature));
    pso.expect("pipeline")
}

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

#[allow(clippy::too_many_arguments)]
unsafe fn case(rig: &Rig, resource_format: DXGI_FORMAT, castable: &[DXGI_FORMAT], write_format: DXGI_FORMAT, write_uint: bool, decode: fn(u32) -> [f32; 4], read_format: DXGI_FORMAT, read_uint: bool) -> Result<Vec<[u32; 4]>, String> {
    unsafe {
        let dev10: ID3D12Device10 = rig.dev.cast().map_err(|e| format!("no ID3D12Device10: {e}"))?;
        let desc = D3D12_RESOURCE_DESC1 { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: W as u64, Height: H, DepthOrArraySize: 1, MipLevels: 1, Format: resource_format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN, Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..Default::default() };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut tex: Option<ID3D12Resource> = None;
        let cast = if castable.is_empty() { None } else { Some(castable) };
        dev10.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None::<&ID3D12ProtectedResourceSession>, cast, &mut tex).map_err(|e| format!("CreateCommittedResource3: {e}"))?;
        let tex = tex.ok_or("no resource")?;
        exercise(rig, &tex, write_format, write_uint, decode, read_format, read_uint)
    }
}

unsafe fn exercise(rig: &Rig, tex: &ID3D12Resource, write_format: DXGI_FORMAT, write_uint: bool, decode: fn(u32) -> [f32; 4], read_format: DXGI_FORMAT, read_uint: bool) -> Result<Vec<[u32; 4]>, String> {
    unsafe {
        let tex = tex.clone();
        let inc = rig.dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = rig.heap.GetCPUDescriptorHandleForHeapStart();
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: write_format, ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D, ..Default::default() };
        rig.dev.CreateUnorderedAccessView(&tex, None, Some(&uav), cpu);
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: read_format, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } } };
        rig.dev.CreateShaderResourceView(&tex, Some(&srv), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + inc });
        if rig.dev.GetDeviceRemovedReason().is_err() {
            return Err(format!("the device was removed making the views: {:?}", rig.dev.GetDeviceRemovedReason()));
        }
        let n = (W * H) as usize;
        let table = buffer(&rig.dev, (n * 16) as u64, D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let mut p = std::ptr::null_mut();
        table.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
        for y in 0..H {
            for x in 0..W {
                let f = decode(pattern(x, y));
                let at = (p as *mut f32).add(((y * W + x) * 4) as usize);
                for (k, v) in f.iter().enumerate() {
                    at.add(k).write(*v);
                }
            }
        }
        table.Unmap(0, None);
        let write = if write_uint {
            format!("RWTexture2D<uint> u : register(u0);\n{PATTERN_HLSL}[numthreads(8, 8, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) {{ u[id.xy] = pattern(id.x, id.y); }}\n")
        } else {
            "RWTexture2D<float4> u : register(u0);\nByteAddressBuffer t : register(t1);\n[numthreads(8, 8, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) { u[id.xy] = asfloat(t.Load4((id.y * 64u + id.x) * 16u)); }\n".to_string()
        };
        let read = if read_uint {
            "Texture2D<uint> s : register(t0);\nRWByteAddressBuffer o : register(u1);\n[numthreads(8, 8, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) { o.Store4((id.y * 64u + id.x) * 16u, uint4(s.Load(int3(id.xy, 0)), 0u, 0u, 0u)); }\n"
        } else {
            "Texture2D<float4> s : register(t0);\nRWByteAddressBuffer o : register(u1);\n[numthreads(8, 8, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) { o.Store4((id.y * 64u + id.x) * 16u, asuint(s.Load(int3(id.xy, 0)))); }\n"
        };
        let (pw, pr) = (pipeline(rig, &write), pipeline(rig, read));
        let out = buffer(&rig.dev, (n * 16) as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
        let back = buffer(&rig.dev, (n * 16) as u64, D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let alloc: ID3D12CommandAllocator = rig.dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
        let list: ID3D12GraphicsCommandList = rig.dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;
        list.SetDescriptorHeaps(&[Some(rig.heap.clone())]);
        list.SetComputeRootSignature(&rig.root);
        let gpu = rig.heap.GetGPUDescriptorHandleForHeapStart();
        list.SetComputeRootDescriptorTable(0, gpu);
        list.SetComputeRootUnorderedAccessView(1, out.GetGPUVirtualAddress());
        list.SetComputeRootShaderResourceView(2, table.GetGPUVirtualAddress());
        list.ResourceBarrier(&[transition(&tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
        list.SetPipelineState(&pw);
        list.Dispatch(W / 8, H / 8, 1);
        list.ResourceBarrier(&[transition(&tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)]);
        list.ResourceBarrier(&[transition(&tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
        list.SetPipelineState(&pr);
        list.Dispatch(W / 8, H / 8, 1);
        list.ResourceBarrier(&[transition(&tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON), transition(&out, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyResource(&back, &out);
        list.Close().map_err(|e| format!("Close: {e}"))?;
        rig.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().map_err(|e| e.to_string())?)]);
        let fence: ID3D12Fence = rig.dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
        rig.queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).map_err(|e| e.to_string())?;
        if rig.dev.GetDeviceRemovedReason().is_err() {
            return Err(format!("the device was removed running the case: {:?}", rig.dev.GetDeviceRemovedReason()));
        }
        let mut p = std::ptr::null_mut();
        back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
        let v: Vec<[u32; 4]> = (0..n).map(|i| (p as *const [u32; 4]).add(i).read()).collect();
        back.Unmap(0, None);
        Ok(v)
    }
}

fn compare(name: &str, got: &[[u32; 4]], expect: impl Fn(u32, u32) -> [u32; 4], channels: usize) -> usize {
    let mut bad = 0;
    for y in 0..H {
        for x in 0..W {
            let g = got[(y * W + x) as usize];
            let e = expect(x, y);
            if g[..channels] != e[..channels] {
                bad += 1;
                if bad <= 4 {
                    println!("  {name}: texel ({x},{y}) bits {:#010x}: read {:x?}, expected {:x?}", pattern(x, y), &g[..channels], &e[..channels]);
                }
            }
        }
    }
    println!("RESULT {name}: {bad} of {} texels differ", W * H);
    bad
}

fn bits(f: [f32; 4]) -> [u32; 4] {
    [f[0].to_bits(), f[1].to_bits(), f[2].to_bits(), f[3].to_bits()]
}

unsafe fn make_rig(dev: ID3D12Device) -> Rig {
    unsafe {
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let ranges = [
            D3D12_DESCRIPTOR_RANGE1 { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV, NumDescriptors: 1, BaseShaderRegister: 0, RegisterSpace: 0, Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE, OffsetInDescriptorsFromTableStart: 0 },
            D3D12_DESCRIPTOR_RANGE1 { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV, NumDescriptors: 1, BaseShaderRegister: 0, RegisterSpace: 0, Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE, OffsetInDescriptorsFromTableStart: 1 },
        ];
        let params = [
            D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
            D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 1, RegisterSpace: 0, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
            D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 1, RegisterSpace: 0, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL },
        ];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 3, pParameters: params.as_ptr(), NumStaticSamplers: 0, pStaticSamplers: std::ptr::null(), Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE } },
        };
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).unwrap();
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 2, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }).unwrap();
        Rig { dev, queue, root, heap }
    }
}

#[test]
fn one_texture_two_formats() {
    unsafe {
        let mut dbg: Option<ID3D12Debug> = None;
        let debug = std::env::var_os("H67_NO_DEBUG").is_none() && D3D12GetDebugInterface(&mut dbg).is_ok();
        if let (true, Some(d)) = (debug, dbg.as_ref()) {
            d.EnableDebugLayer();
        }
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return;
        }
        let dev = dev.unwrap();
        bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
        let mut o12 = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        let q = dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, &mut o12 as *mut _ as *mut _, std::mem::size_of_val(&o12) as u32);
        println!("RESULT debug layer {debug}; OPTIONS12 query {q:?}: RelaxedFormatCastingSupported {}, EnhancedBarriersSupported {}", o12.RelaxedFormatCastingSupported.as_bool(), o12.EnhancedBarriersSupported.as_bool());
        for f in [DXGI_FORMAT_R9G9B9E5_SHAREDEXP, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R32_UINT] {
            let mut s = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: f, ..Default::default() };
            let _ = dev.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, &mut s as *mut _ as *mut _, std::mem::size_of_val(&s) as u32);
            println!("RESULT format {}: support1 {:#x} support2 {:#x} (typed UAV {}, UAV typed store {})", f.0, s.Support1.0, s.Support2.0, s.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0, s.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0);
        }
        let rig = make_rig(dev);
        let _ = messages(&rig.dev);

        let (r32, e5, r10) = (DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R9G9B9E5_SHAREDEXP, DXGI_FORMAT_R10G10B10A2_UNORM);
        let mut failed = Vec::new();
        let mut run = |name: &str, res: DXGI_FORMAT, cast: &[DXGI_FORMAT], wf: DXGI_FORMAT, wu: bool, dec: fn(u32) -> [f32; 4], rf: DXGI_FORMAT, ru: bool, expect: &dyn Fn(u32, u32) -> [u32; 4], channels: usize, must: bool| {
            let r = case(&rig, res, cast, wf, wu, dec, rf, ru);
            let msgs = messages(&rig.dev);
            println!("RESULT {name}: debug-layer messages {}", msgs.len());
            for m in &msgs {
                println!("  message: {}", m.chars().take(400).collect::<String>());
            }
            match r {
                Ok(v) => {
                    if compare(name, &v, expect, channels) != 0 && must {
                        failed.push(name.to_string());
                    }
                }
                Err(e) => {
                    println!("RESULT {name}: not run: {e}");
                    if must {
                        failed.push(name.to_string());
                    }
                }
            }
        };
        run("R32_UINT resource, castable R9G9B9E5: write uint, read R9G9B9E5", r32, &[e5], r32, true, decode_999e5, e5, false, &|x, y| bits(decode_999e5(pattern(x, y))), 3, true);
        run("R9G9B9E5 resource, castable R32_UINT: write uint, read R9G9B9E5", e5, &[r32], r32, true, decode_999e5, e5, false, &|x, y| bits(decode_999e5(pattern(x, y))), 3, false);
        run("R10G10B10A2 resource, castable R32_UINT: write uint, read R10G10B10A2", r10, &[r32], r32, true, decode_1010102, r10, false, &|x, y| bits(decode_1010102(pattern(x, y))), 4, true);
        run("R32_UINT resource, castable R10G10B10A2: write uint, read R10G10B10A2", r32, &[r10], r32, true, decode_1010102, r10, false, &|x, y| bits(decode_1010102(pattern(x, y))), 4, true);
        run("R10G10B10A2 resource, castable R32_UINT: write UNORM floats, read uint", r10, &[r32], r10, false, decode_1010102, r32, true, &|x, y| [pattern(x, y), 0, 0, 0], 1, true);
        run("R10G10B10A2 resource, NO castable list: write uint, read R10G10B10A2", r10, &[], r32, true, decode_1010102, r10, false, &|x, y| bits(decode_1010102(pattern(x, y))), 4, false);
        run("R9G9B9E5 resource, NO castable list: write uint, read R9G9B9E5", e5, &[], r32, true, decode_999e5, e5, false, &|x, y| bits(decode_999e5(pattern(x, y))), 3, false);
        run("debug-layer control: R16_UINT UAV of an R32_UINT texture", r32, &[], DXGI_FORMAT_R16_UINT, true, decode_999e5, r32, true, &|x, y| [pattern(x, y) & 0xFFFF, 0, 0, 0], 1, false);
        assert!(failed.is_empty(), "cases failed: {failed:?}");
    }
}

#[test]
fn layer_cast_group() {
    if !std::env::var_os("BLACKBEBE_CAST_GROUPS").is_some_and(|v| v == "1") {
        println!("skipped: cast groups are off by default; run with BLACKBEBE_CAST_GROUPS=1");
        return;
    }
    use bb_d3d12::resource::{ResourceDesc1, create_placed_resource_x1, pc_resource};
    unsafe {
        let params: bb_d3d12::device::CreateParameters = std::mem::zeroed();
        if bb_d3d12::device::D3D12XboxCreateDevice(std::ptr::null_mut(), &params, std::ptr::null(), std::ptr::null_mut()) != 0 {
            println!("skipped: no device");
            return;
        }
        let device = bb_d3d12::device::device().unwrap();
        let dev = bb_d3d12::device::state(device).pc.clone();
        bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
        let place = |va: u64, format: u32, flags: u32| -> *mut bb_d3d12::object::Header {
            let d = ResourceDesc1 { dimension: 3, width: W as u64, height: H, depth_or_array_size: 1, mip_levels: 1, format, sample_count: 1, flags, ..Default::default() };
            let mut out: *mut std::ffi::c_void = std::ptr::null_mut();
            assert_eq!(create_placed_resource_x1(device, va, &d, 0, std::ptr::null(), &bb_d3d12::slots::IID_D3D12_RESOURCE, &mut out), 0);
            out as *mut bb_d3d12::object::Header
        };
        let (inscatter, writer) = (place(0x7_1000_0000, 67, 0), place(0x7_1000_0000, 42, 0x4));
        let (trans, trans_u) = (place(0x7_2000_0000, 24, 0x4), place(0x7_2000_0000, 42, 0x4));
        let lone = place(0x7_3000_0000, 67, 0);
        let raw = |r: &ID3D12Resource| r.as_raw() as usize;
        let (a, b) = (pc_resource(writer).unwrap(), pc_resource(inscatter).unwrap());
        let (c, d) = (pc_resource(trans).unwrap(), pc_resource(trans_u).unwrap());
        let l = pc_resource(lone).unwrap();
        println!("RESULT layer: inscatter {:#x} / writer {:#x} (format {}, flags {:#x}); transmittance {:#x} / its R32_UINT {:#x} (format {}, flags {:#x}); lone R9G9B9E5 {:#x} (flags {:#x}); cast members {}", raw(&b), raw(&a), a.GetDesc().Format.0, a.GetDesc().Flags.0, raw(&c), raw(&d), c.GetDesc().Format.0, c.GetDesc().Flags.0, raw(&l), l.GetDesc().Flags.0, bb_d3d12::resource::CAST_MEMBERS.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(raw(&a), raw(&b), "the inscatter and its writer's resource are one PC resource");
        assert_eq!(raw(&c), raw(&d), "the transmittance and its R32_UINT resource are one PC resource");
        assert!(a.GetDesc().Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0);
        assert!(l.GetDesc().Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 && raw(&l) != raw(&a));
        let rig = make_rig(dev);
        let mut bad = 0;
        let v = exercise(&rig, &a, DXGI_FORMAT_R32_UINT, true, decode_999e5, DXGI_FORMAT_R9G9B9E5_SHAREDEXP, false).expect("inscatter case");
        bad += compare("layer: R32_UINT writes read through R9G9B9E5", &v, |x, y| bits(decode_999e5(pattern(x, y))), 3);
        let v = exercise(&rig, &c, DXGI_FORMAT_R32_UINT, true, decode_1010102, DXGI_FORMAT_R10G10B10A2_UNORM, false).expect("transmittance case");
        bad += compare("layer: R32_UINT writes read through R10G10B10A2", &v, |x, y| bits(decode_1010102(pattern(x, y))), 4);
        assert_eq!(bad, 0);
    }
}
