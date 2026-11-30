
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

unsafe fn run(hlsl: &str, groups: u32) -> Option<Vec<u32>> {
    let mut dev: Option<ID3D12Device> = None;
    if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev) }.is_err() {
        println!("skipped: no device");
        return None;
    }
    let dev = dev?;
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    let dxil = bb_d3d12::dxc::compile(hlsl, "cs_6_6").unwrap_or_else(|e| panic!("the shader did not compile: {e}\n{hlsl}"));
    unsafe {
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).ok()?;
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
        let pso = pso.expect("pipeline");
        let n = (groups * 64) as usize;
        let bytes = (n * 4) as u64;
        let dst = buffer(&dev, bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let back = buffer(&dev, bytes, D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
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
        let out: Vec<u32> = (0..n).map(|i| (p as *const u32).add(i).read()).collect();
        back.Unmap(0, None);
        Some(out)
    }
}

fn f16_to_f64(h: u16) -> f64 {
    let (s, e, m) = (h >> 15, (h >> 10) & 31, (h & 0x3FF) as f64);
    let v = match e {
        0 => m * 2f64.powi(-24),
        31 => {
            if m == 0.0 {
                f64::INFINITY
            } else {
                f64::NAN
            }
        }
        e => (1024.0 + m) * 2f64.powi(e as i32 - 25),
    };
    if s == 1 { -v } else { v }
}

fn to_f16(x: f64) -> u16 {
    if x >= 65520.0 {
        return 0x7C00;
    }
    let (mut lo, mut hi) = (0u16, 0x7BFFu16);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if f16_to_f64(mid) <= x { lo = mid } else { hi = mid - 1 }
    }
    let (a, b) = (f16_to_f64(lo), if lo == 0x7BFF { 65536.0 } else { f16_to_f64(lo + 1) });
    if x - a > b - x || (x - a == b - x && lo & 1 == 1) { lo + 1 } else { lo }
}

fn model(h: u16, ln2: f32, inv: &[f32; 6]) -> u16 {
    if h & 0x7FFF > 0x7C00 {
        return h | 0x0200;
    }
    let c = (f16_to_f64(h) as f32).max(-26.0).min(17.0);
    let n = (c + 0.5).floor();
    let r = c - n;
    let t = r * ln2;
    let mut p = inv[5];
    for k in (0..5).rev() {
        p = inv[k] + t * p;
    }
    let p = 1.0 + t * (1.0 + t * p);
    to_f16((p * f32::from_bits(((n as i32 + 127) as u32) << 23)) as f64)
}

#[test]
fn exp16_on_this_card() {
    let words: Vec<u8> = [0x7E06B102u32, 0xBF810000].iter().flat_map(|x| x.to_le_bytes()).collect();
    let ins = bb_shader::decode::decode(&words).unwrap();
    let t = bb_shader::translate::translate_compute(&ins, 0x10 << 1 | 1 << 7, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
    let h = t.hlsl(0);
    let f = h.lines().find(|l| l.starts_with("uint bb_exp16(uint h)")).unwrap_or_else(|| panic!("{h}"));
    let consts: Vec<f32> = f.match_indices("asfloat(0x").map(|(i, _)| f32::from_bits(u32::from_str_radix(&f[i + 10..i + 18], 16).unwrap())).collect();
    assert_eq!(consts.len(), 7, "{f}");
    let ln2 = consts[0];
    let inv = [consts[1], consts[2], consts[3], consts[4], consts[5], consts[6]];
    let rne = h.lines().find(|l| l.starts_with("uint bb_f16_rne(float f)")).unwrap_or_else(|| panic!("{h}"));
    let hlsl = format!("RWByteAddressBuffer o : register(u0);\n{rne}\n{f}\n[numthreads(64, 1, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) {{ o.Store(id.x * 4u, bb_exp16(id.x & 0xFFFFu)); }}\n");
    let Some(out) = (unsafe { run(&hlsl, 1024) }) else { return };
    let (mut vs_model, mut vs_nearest, mut worst) = (0u32, 0u32, 0f64);
    let mut shown = 0;
    for x in 0..=0xFFFFu16 {
        let got = out[x as usize] as u16;
        let xf = f16_to_f64(x);
        if xf.is_nan() {
            if got != x | 0x0200 {
                vs_model += 1;
            }
            continue;
        }
        let m = model(x, ln2, &inv);
        let exact = xf.exp2();
        let nearest = to_f16(exact);
        if got != m {
            vs_model += 1;
        }
        if got != nearest {
            vs_nearest += 1;
            if shown < 8 {
                shown += 1;
                println!("input {x:#06x} (2^{xf}): card {got:#06x}, nearest {nearest:#06x}, model {m:#06x}");
            }
        }
        if out[x as usize] >> 16 != 0 {
            vs_model += 1;
        }
        if exact < 65520.0 {
            let ulp = if exact < 2f64.powi(-14) { 2f64.powi(-24) } else { 2f64.powi(exact.log2().floor() as i32 - 10) };
            worst = worst.max((f16_to_f64(got) - exact).abs() / ulp);
        } else if got != 0x7C00 {
            vs_model += 1;
        }
    }
    println!("V_EXP_F16 on this card: {vs_model} of 65,536 inputs differ from the f32 model, {vs_nearest} from 2^x rounded to the nearest f16; worst {worst} ULP");
    assert_eq!(vs_model, 0);
    assert!(worst <= 0.51, "{worst}");
}

fn f16_rne(x: f32) -> u16 {
    let s = if x.is_sign_negative() { 0x8000u16 } else { 0 };
    let a = x.abs() as f64;
    let m = to_f16(a);
    s | m
}

#[test]
fn f32tof16_rounding_on_this_card() {
    let hlsl = "RWByteAddressBuffer o : register(u0);\n[numthreads(64, 1, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) { uint i = id.x & 0xFFFFu; uint k = id.x >> 16; uint b = (k & 1u) == 0u ? 0x3F800000u + i * 16u : 0x33000000u + i * 256u; if ((k & 2u) != 0u) b |= 0x80000000u; o.Store(id.x * 4u, f32tof16(asfloat(b))); }\n";
    let Some(out) = (unsafe { run(hlsl, 4096) }) else { return };
    let (mut rne, mut rtz, mut neither) = (0u32, 0u32, 0u32);
    let mut shown = 0;
    for (n, &got) in out.iter().enumerate() {
        let (i, k) = (n as u32 & 0xFFFF, n as u32 >> 16);
        let mut b = if k & 1 == 0 { 0x3F80_0000 + i * 16 } else { 0x3300_0000 + i * 256 };
        if k & 2 != 0 {
            b |= 0x8000_0000;
        }
        let x = f32::from_bits(b);
        let near = f16_rne(x);
        let (mut lo, mut hi) = (0u16, 0x7BFFu16);
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if f16_to_f64(mid) <= x.abs() as f64 { lo = mid } else { hi = mid - 1 }
        }
        let tz = (near & 0x8000) | lo;
        let g = got as u16;
        let (is_n, is_z) = (g == near, g == tz);
        if is_n && !is_z {
            rne += 1;
        } else if is_z && !is_n {
            rtz += 1;
        } else if !is_n && !is_z {
            neither += 1;
            if shown < 6 {
                shown += 1;
                println!("f32 {b:#010x}: card {g:#06x}, nearest {near:#06x}, toward zero {tz:#06x}");
            }
        }
    }
    println!("f32tof16 on this card over {} inputs where the two roundings differ or not: {rne} only nearest-even, {rtz} only toward zero, {neither} neither", out.len());
    assert_eq!(neither, 0);
}
