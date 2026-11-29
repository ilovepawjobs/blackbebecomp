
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

unsafe fn run(dev: &ID3D12Device, queue: &ID3D12CommandQueue, hlsl: &str, threads: u32, groups: u32) -> Option<Vec<[u32; 4]>> {
    bb_d3d12::dxc::WAIT_FULLY.with(|w| w.set(true));
    let dxil = match bb_d3d12::dxc::compile(hlsl, "cs_6_6") {
        Ok(d) => d,
        Err(e) => {
            println!("the shader did not compile: {e}\n{hlsl}");
            return None;
        }
    };
    unsafe {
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
        let pso = match pso {
            Ok(p) => p,
            Err(e) => {
                println!("the PC refused the pipeline: {e}");
                return None;
            }
        };
        let bytes = (groups * threads * 16) as u64;
        let dst = buffer(dev, bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let back = buffer(dev, bytes, D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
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
        let n = (groups * threads) as usize;
        let out: Vec<[u32; 4]> = (0..n).map(|i| (p as *const [u32; 4]).add(i).read()).collect();
        back.Unmap(0, None);
        Some(out)
    }
}

unsafe fn device() -> Option<(ID3D12Device, ID3D12CommandQueue)> {
    let mut dev: Option<ID3D12Device> = None;
    if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev) }.is_err() {
        println!("skipped: no device");
        return None;
    }
    let dev = dev?;
    let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }) }.ok()?;
    Some((dev, queue))
}

const MAIN: &str = "void main(uint3 bb_gid : SV_GroupID, uint3 bb_tid : SV_GroupThreadID, uint bb_gidx : SV_GroupIndex)";

fn value(g: u32, j: u32) -> u32 {
    (g << 16) | (j << 4) | 5
}
fn cond(g: u32, j: u32) -> bool {
    (j * 7 + g * 3) % 5 < 2
}

#[test]
fn lane_forms_on_this_card() {
    use bb_shader::translate::{lane_bad, lane_decls, lane_prologue};
    let Some((dev, queue)) = (unsafe { device() }) else { return };
    let groups = 5u32;
    let mut all_ok = true;
    for shape in [(8u32, 8u32, 1u32), (16, 16, 1), (8, 4, 1), (32, 1, 1), (64, 1, 1), (4, 4, 1), (48, 1, 1), (4, 4, 4), (8, 8, 2)] {
        let (x, y, z) = shape;
        let threads = x * y * z;
        let hlsl = format!(
            "RWByteAddressBuffer o : register(u0);\ngroupshared uint bb_t[{slots}];\n{}[WaveSize(32)]\n[numthreads({x}, {y}, {z})]\n{MAIN} {{\n{}    bool bad = {bad};\n    uint n = min(32u, {threads}u - (bb_gidx & ~31u));\n    uint v = (bb_gid.x << 16) | (bb_gidx << 4) | 5u;\n    uint c = (bb_gidx * 5u + bb_gid.x + 3u) % n;\n    uint r = WaveReadLaneAt(v, bb_pcl(c));\n    uint bal = bb_ballot(((bb_gidx * 7u + bb_gid.x * 3u) % 5u) < 2u);\n    uint first = WaveReadLaneAt(v, bb_pcl(bal != 0u ? firstbitlow(bal) : 0u));\n    bool old = WaveActiveAllTrue(bb_pl == (bb_gidx & 31u));\n    GroupMemoryBarrierWithGroupSync();\n    if (WaveIsFirstLane()) bb_t[bb_gidx >> 5] = bal;\n    GroupMemoryBarrierWithGroupSync();\n    bool moved = WaveGetLaneIndex() != bb_pl || bb_pcl(bb_gidx & 31u) != WaveGetLaneIndex();\n    bool bad2 = {bad};\n    bool differs = WaveReadLaneAt(v, bb_pcl(c)) != r || bb_ballot(((bb_gidx * 7u + bb_gid.x * 3u) % 5u) < 2u) != bal || bb_t[bb_gidx >> 5] != bal;\n    o.Store4((bb_gid.x * {threads}u + bb_gidx) * 16u, uint4((bad ? 1u : 0u) | (old ? 2u : 0u) | (moved ? 4u : 0u) | (bad2 ? 8u : 0u) | (differs ? 16u : 0u) | (bb_pl << 8), r, bal, first));\n}}\n",
            lane_decls(true, true),
            lane_prologue(true, true),
            slots = threads.div_ceil(32),
            bad = lane_bad(threads)
        );
        let Some(t) = (unsafe { run(&dev, &queue, &hlsl, threads, groups) }) else {
            all_ok = false;
            continue;
        };
        let (mut pass, mut old, mut read_ok, mut ballot_ok, mut first_ok, mut after_ok) = (0, 0, 0, 0, 0, 0);
        for (i, e) in t.iter().enumerate() {
            let (g, j) = (i as u32 / threads, i as u32 % threads);
            let block = j & !31;
            let n = 32.min(threads - block);
            pass += (e[0] & 1 == 0) as u32;
            old += (e[0] & 2 != 0) as u32;
            after_ok += (e[0] & 0x1C == 0) as u32;
            let c = (j * 5 + g + 3) % n;
            read_ok += (e[1] == value(g, block + c)) as u32;
            let bal = (0..n).fold(0u32, |m, k| m | ((cond(g, block + k) as u32) << k));
            ballot_ok += (e[2] == bal) as u32;
            let f = if bal != 0 { bal.trailing_zeros() } else { 0 };
            first_ok += (e[3] == value(g, block + f)) as u32;
        }
        let total = t.len() as u32;
        let lanes: Vec<String> = t.iter().take(16).map(|e| format!("{}", e[0] >> 8)).collect();
        println!("numthreads {shape:?}: {total} threads in {groups} groups; new check passes {pass}, old check (PC lane == SV_GroupIndex % 32) passed {old}; console lane read right in {read_ok}; console-order ballot right in {ballot_ok}; first-console-lane read right in {first_ok}; map, check, read and ballot unchanged after two group barriers in {after_ok}; PC lanes of threads 0..15: {}", lanes.join(" "));
        all_ok &= pass == total && read_ok == total && ballot_ok == total && first_ok == total && after_ok == total;
    }
    assert!(all_ok, "a lane form gave something else than the console's on this card");
}

#[test]
fn corpus_entry_check_on_this_card() {
    let Some(dir) = std::env::var_os("BLACKBEBE_CORPUS") else {
        println!("skipped: BLACKBEBE_CORPUS not set");
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let list = std::env::var("BLACKBEBE_ONE").unwrap_or_else(|_| "012972,010861".into());
    let Some((dev, queue)) = (unsafe { device() }) else { return };
    for n in list.split(',') {
        let get = |k: &str| std::fs::read(dir.join(format!("{n}_{k}.bin"))).ok();
        let (Some(code), Some(packet)) = (get("cs_isa"), get("sc_packet")) else {
            println!("{n}: not a compute pipeline with console code in the corpus");
            continue;
        };
        let packet: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        let nt = [packet[3] & 0xFFFF, packet[3] >> 16, packet[4] & 0xFFFF];
        let ins = bb_shader::decode::decode(&code).expect("decode");
        let t = match bb_shader::translate::with_code(&code, || bb_shader::translate::translate_compute_wave(&ins, packet[6], nt, packet[4] & 0x10_0000 != 0, false)) {
            Ok(t) => t,
            Err(e) => {
                println!("{n}: stops: {}", e.0);
                continue;
            }
        };
        let h = t.hlsl(0);
        assert!(h.matches("bb_qperm(").count() == 1, "{n}: a compute shader calls the pixel quad helper");
        let h: String = h.lines().filter(|l| !l.starts_with("uint bb_qperm(")).map(|l| format!("{l}
")).collect();
        let count = |s: &str| h.matches(s).count();
        println!(
            "{n}: numthreads {nt:?}; [WaveSize(32)] {}; WaveActiveAnyTrue {}, WaveActiveCountBits {}, WaveActiveBitOr {}, WaveActiveAllEqual {}, WaveGetLaneIndex {}, WaveReadLaneAt {} (through bb_pcl {}), bb_ballot( {}, WaveActiveBallot {}, WaveReadLaneFirst {}, WavePrefix {}, WaveIsFirstLane {}",
            count("[WaveSize(32)]"), count("WaveActiveAnyTrue("), count("WaveActiveCountBits("), count("WaveActiveBitOr("), count("WaveActiveAllEqual("), count("WaveGetLaneIndex("), count("WaveReadLaneAt("), count(", bb_pcl("), count("bb_ballot("), count("WaveActiveBallot("), count("WaveReadLaneFirst("), count("WavePrefix"), count("WaveIsFirstLane(")
        );
        assert!(count("[WaveSize(32)]") == 1, "{n} is not a wave-level translation");
        assert!(count("WaveGetLaneIndex(") == count("uint bb_pl = WaveGetLaneIndex();") && count("WaveReadLaneAt(") == count(", bb_pcl(") && count("WaveActiveBallot(") + count("WaveReadLaneFirst(") + count("WavePrefix") == 0, "{n}: an order-dependent form is left");
        let decls: String = h.lines().filter(|l| l.starts_with("static uint bb_cb") || l.starts_with("static uint bb_pm") || l.starts_with("uint bb_pcl(") || l.starts_with("uint bb_ballot(")).map(|l| format!("{l}\n")).collect();
        let first: String = h.lines().filter(|l| l.starts_with("    bb_cb = ") || l.starts_with("    uint bb_pl = ") || l.starts_with("    bb_pm")).map(|l| format!("{l}\n")).collect();
        let mut selects: Vec<String> = Vec::new();
        let mut rest = h.as_str();
        while let Some(p) = rest.find(", bb_pcl(") {
            rest = &rest[p + ", bb_pcl(".len()..];
            let mut depth = 1;
            let Some(end) = rest.char_indices().find(|(_, c)| {
                match c {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                depth == 0
            }).map(|(k, _)| k) else { break };
            let arg = &rest[..end];
            if arg.replace("bb_gidx", "").chars().all(|c| c.is_ascii_digit() || "u()&|^+-*<>?: ".contains(c)) && !selects.iter().any(|s| s == arg) {
                selects.push(arg.to_string());
            }
        }
        selects.truncate(30);
        let threads = nt[0] * nt[1] * nt[2];
        if !selects.is_empty() && threads % 32 == 0 {
            let body: String = selects.iter().enumerate().map(|(k, a)| format!("    {{ uint c = {a}; uint r = WaveReadLaneAt(v, bb_pcl({a})); if (c < 32u && r == ((bb_gid.x << 16) | (((bb_gidx & ~31u) + c) << 4) | 5u)) ok |= 1u << {k}u; if (c != (bb_gidx & 31u)) other |= 1u << {k}u; }}\n")).collect();
            let hlsl = format!(
                "RWByteAddressBuffer o : register(u0);\n{decls}[WaveSize(32)]\n[numthreads({}, {}, {})]\n{MAIN} {{\n{first}    uint v = (bb_gid.x << 16) | (bb_gidx << 4) | 5u;\n    uint ok = 0u, other = 0u;\n{body}    o.Store4((bb_gid.x * {threads}u + bb_gidx) * 16u, uint4(ok, other, 0u, 0u));\n}}\n",
                nt[0], nt[1], nt[2]
            );
            let Some(r) = (unsafe { run(&dev, &queue, &hlsl, threads, 4) }) else { panic!("{n}: its lane selects did not run") };
            let all = (1u32 << selects.len()) - 1;
            let right = r.iter().filter(|e| e[0] == all).count();
            let others = r.iter().filter(|e| e[1] != 0).count();
            println!("{n}: {} lane selects of its own text (the first: {}): every select reads the value of the console lane it names in {right} of {} threads ({others} threads read another lane than their own in some select)", selects.len(), selects[0], r.len());
            assert!(right == r.len(), "{n}: a lane select read another lane than the one it names");
        }
        let Some((check, tail)) = h.lines().filter(|l| l.starts_with("    if (") && l.contains("WaveActiveCountBits(true) != min(32u")).find_map(|l| [") return;", ") InterlockedOr(bb_xbad, 1u);"].iter().find(|t| l.ends_with(**t)).map(|t| (l, *t))) else {
            panic!("{n}: no entry check found");
        };
        let bad = &check["    if (".len()..check.len() - tail.len()];
        let threads = nt[0] * nt[1] * nt[2];
        let groups = 16u32;
        let hlsl = format!(
            "RWByteAddressBuffer o : register(u0);\n{decls}[WaveSize(32)]\n[numthreads({}, {}, {})]\n{MAIN} {{\n{first}    bool bad = {bad};\n    o.Store4((bb_gid.x * {threads}u + bb_gidx) * 16u, uint4(bad ? 1u : 0u, WaveGetLaneIndex(), WaveActiveCountBits(true), WaveActiveAllTrue(WaveGetLaneIndex() == (bb_gidx & 31u)) ? 1u : 0u));\n}}\n",
            nt[0], nt[1], nt[2]
        );
        println!("{n}: its entry check: if ({bad}) ..");
        let Some(r) = (unsafe { run(&dev, &queue, &hlsl, threads, groups) }) else { panic!("{n}: its first lines did not run") };
        let pass = r.iter().filter(|e| e[0] == 0).count();
        let old = r.iter().filter(|e| e[3] == 1).count();
        println!("{n}: {} threads in {groups} groups of {nt:?}: {pass} pass its entry check ({} of the first group's {threads}); the check of before (PC lane == SV_GroupIndex % 32) holds for {old}", r.len(), r.iter().take(threads as usize).filter(|e| e[0] == 0).count());
        assert!(pass == r.len(), "{n}: {} threads fail the entry check on this card", r.len() - pass);
    }
}
