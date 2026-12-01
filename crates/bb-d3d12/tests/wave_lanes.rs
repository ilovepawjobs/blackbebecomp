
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
        let range = D3D12_DESCRIPTOR_RANGE1 { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV, NumDescriptors: 1, BaseShaderRegister: 0, RegisterSpace: 0, Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE, OffsetInDescriptorsFromTableStart: 0 };
        let params = [D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: &range } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL }];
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
        let heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }).ok()?;
        let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { NumElements: (bytes / 4) as u32, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() } },
        };
        dev.CreateUnorderedAccessView(&dst, None, Some(&view), heap.GetCPUDescriptorHandleForHeapStart());
        let back = buffer(dev, bytes, D3D12_RESOURCE_FLAG_NONE, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).ok()?;
        list.SetComputeRootSignature(&root);
        list.SetPipelineState(&pso);
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootDescriptorTable(0, heap.GetGPUDescriptorHandleForHeapStart());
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

#[test]
fn translated_lds_counters_reserve_once_per_source_wave() {
    let (dev, queue) = (unsafe { device() }).expect("LDS counter readback needs a device");
    for (wave32, threads, mask) in [
        (true, 32, 0u64),
        (true, 32, 0x80000002),
        (true, 64, 0x80000002),
        (true, 64, 0xffffffff),
        (false, 64, 0),
        (false, 64, 0x80000002),
        (false, 64, 0x8000000200000000),
        (false, 64, 0x8000000280000002),
        (false, 128, 0x8000000280000002),
        (false, 128, u64::MAX),
    ] {
        for consume in [false, true] {
            for initial in [100u32, if consume { 1 } else { u32::MAX - 1 }] {
                let mut words = vec![0x7e0402ff, 0xdeadbeef, 0xbefc03ff, 0xabcd1234, 0xbe8403ff, mask as u32];
                if wave32 {
                    words.push(0xbefe0304);
                } else {
                    words.extend([0xbe8503ff, (mask >> 32) as u32, 0xbefe0404]);
                }
                words.extend([if consume { 0xd8f40008 } else { 0xd8f80008 }, 0x02000000, if wave32 { 0xbefe03c1 } else { 0xbefe04c1 }, 0xbf810000]);
                let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
                let code = bb_shader::decode::decode(&bytes).unwrap();
                let t = bb_shader::translate::translate_compute_wave(&code, 0x8080, [threads, 1, 1], wave32, false).unwrap_or_else(|e| panic!("wave32={wave32}, threads={threads}, mask={mask:#x}: {}", e.0));
                let mut h = t.hlsl(0);
                let start = h.find("    v2 = 3735928559u;").expect("sentinel initialization");
                h.insert_str(start, &format!("    if (bb_gidx == 0u) {{ bb_lds[0] = 0x12345678u; bb_lds[2] = {initial}u; bb_lds[3] = 0xabcdef01u; }}\n    GroupMemoryBarrierWithGroupSync();\n"));
                h.insert_str(h.rfind('}').unwrap(), &format!("    GroupMemoryBarrierWithGroupSync();\n    o.Store4((bb_gid.x * {threads}u + bb_gidx) * 16u, uint4(v2, bb_lds[2], bb_lds[0], bb_lds[3]));\n"));
                let h = format!("RWByteAddressBuffer o : register(u0);\n{h}");
                let output = unsafe { run(&dev, &queue, &h, threads, 3) }.expect("translated LDS counter executes");
                let width = if wave32 { 32 } else { 64 };
                let waves = threads / width;
                let count = mask.count_ones();
                let delta = if consume { 0u32.wrapping_sub(count) } else { count };
                let final_counter = initial.wrapping_add(delta.wrapping_mul(waves));
                for (group, result) in output.chunks_exact(threads as usize).enumerate() {
                    let mut reservations = Vec::new();
                    for wave in result.chunks_exact(width as usize) {
                        let mut base = None;
                        for (lane, &value) in wave.iter().enumerate() {
                            assert_eq!(&value[1..], &[final_counter, 0x12345678, 0xabcdef01], "group={group}, lane={lane}, wave32={wave32}, consume={consume}, mask={mask:#x}");
                            if mask >> lane & 1 == 0 {
                                assert_eq!(value[0], 0xdeadbeef, "inactive destination, lane={lane}");
                            } else {
                                assert_eq!(*base.get_or_insert(value[0]), value[0], "one common reservation base per source wave");
                            }
                        }
                        if let Some(base) = base {
                            reservations.push(base);
                        }
                    }
                    let mut expected = if count == 0 { Vec::new() } else { (0..waves).map(|w| initial.wrapping_add(delta.wrapping_mul(w))).collect::<Vec<_>>() };
                    reservations.sort_unstable();
                    expected.sort_unstable();
                    assert_eq!(reservations, expected, "indivisible reservations, group={group}, wave32={wave32}, consume={consume}, mask={mask:#x}");
                }
                println!("LDS counter wave32={wave32}, threads={threads}, mask={mask:#018x}, consume={consume}, initial={initial:#x}: {} lane results passed", output.len());
            }
        }
    }
}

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

#[test]
fn translated_cross_lane_operations_preserve_execution_masks() {
    let Some((dev, queue)) = (unsafe { device() }) else { return };
    for wave32 in [true, false] {
        for masked in [false, true] {
            for (op, offset, scatter, swizzle, collision) in [
                (0xDACC_0000, 0, false, false, false),
                (0xDACC_0000, 4, false, false, false),
                (0xDAC8_0000, 0, true, false, false),
                (0xDAC8_0000, 0, true, false, true),
                (0xD8D4_0000, 0x041F, false, true, false),
            ] {
                let mut words = vec![0x4A04_00FFu32, 1000, 0x4C02_00BF, 0x3402_0282, 0x7E08_02FF, 777];
                if collision {
                    words.push(0x7E02_0280);
                }
                if masked {
                    words.extend_from_slice(&[0x3606_0081, 0x7DA4_0680]);
                }
                words.extend_from_slice(&[op | offset, if swizzle { 0x0400_0002 } else { 0x0400_0201 }, 0xBEFE_04C1, 0xBF81_0000]);
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                let code = bb_shader::decode::decode(&bytes).unwrap();
                let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
                let h = t.hlsl(0);
                let end = h.rfind('}').unwrap();
                let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4(bb_gidx * 16u, uint4(v4, 0u, 0u, 0u));\n}}\n", &h[..end]);
                let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
                for (lane, v) in output.iter().enumerate() {
                    let lane = lane as u32;
                    let half = lane & !31;
                    let source = if swizzle { lane ^ 1 } else if collision { half + if masked { 30 } else { 31 } } else { half + ((63 - lane + offset / 4) & 31) };
                    let expected = if masked && lane & 1 != 0 {
                        777
                    } else if (collision && lane & 31 != 0) || (masked && source & 1 != 0) {
                        0
                    } else {
                        1000 + source
                    };
                    assert_eq!(v[0], expected, "wave32 {wave32}, masked {masked}, scatter {scatter}, swizzle {swizzle}, offset {offset}, collision {collision}, lane {lane}");
                }
            }
        }
    }
}

#[test]
fn translated_dpp_fetches_obey_source_activity() {
    let Some((dev, queue)) = (unsafe { device() }) else { return };
    for wave32 in [true, false] {
        for fetch_inactive in [false, true] {
            for (dpp8, bound_zero) in [(false, false), (false, true), (true, false)] {
                let mut words = vec![0x4A04_00FFu32, 1000, 0x7E08_02FF, 777, 0x3606_0081, 0x7DA4_0680];
                if dpp8 {
                    let selectors = (0..8).fold(0u32, |s, k| s | ((7 - k) << (3 * k)));
                    words.extend_from_slice(&[0x7E08_0200 | if fetch_inactive { 234 } else { 233 }, selectors << 8 | 2]);
                } else {
                    words.extend_from_slice(&[0x7E08_02FA, 0xFF01_4102 | if fetch_inactive { 1 << 18 } else { 0 } | if bound_zero { 1 << 19 } else { 0 }]);
                }
                words.extend_from_slice(&[0xBEFE_04C1, 0xBF81_0000]);
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                let code = bb_shader::decode::decode(&bytes).unwrap();
                let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
                let h = t.hlsl(0);
                let end = h.rfind('}').unwrap();
                let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4(bb_gidx * 16u, uint4(v4, 0u, 0u, 0u));\n}}\n", &h[..end]);
                let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
                for (lane, value) in output.iter().enumerate() {
                    let lane = lane as u32;
                    let expected = if lane & 1 != 0 { 777 } else if fetch_inactive { 1000 + (lane & !7) + 7 - (lane & 7) } else if dpp8 || bound_zero { 0 } else { 777 };
                    assert_eq!(value[0], expected, "wave32 {wave32}, fetch_inactive {fetch_inactive}, dpp8 {dpp8}, bound_zero {bound_zero}, lane {lane}");
                }
            }
        }
    }
}

#[test]
fn translated_scalar_reads_preserve_mask_width() {
    let Some((dev, queue)) = (unsafe { device() }) else { return };
    for wave32 in [true, false] {
        let mut words = Vec::new();
        if wave32 {
            words.push(0xBEEB_0380u32);
        }
        words.extend_from_slice(&[0x7D84_0080, 0xBE85_106A, 0xBE86_166A, 0xBE87_0F6B, 0xBF06_806B, 0x7E04_0205, 0x7E06_0206, 0x7E08_0207, 0xBF81_0000]);
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let code = bb_shader::decode::decode(&bytes).unwrap();
        let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
        let h = t.hlsl(0);
        let end = h.rfind('}').unwrap();
        let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4(bb_gidx * 16u, uint4(v2, v3, v4, scc));\n}}\n", &h[..end]);
        let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
        for (lane, value) in output.iter().enumerate() {
            let has_bit = !wave32 || lane < 32;
            assert_eq!(*value, [has_bit as u32, if has_bit { 63 } else { u32::MAX }, 0, 1], "wave32 {wave32}, lane {lane}");
        }
    }
}

#[test]
fn translated_scalar_exec_writes_preserve_the_other_half() {
    let Some((dev, queue)) = (unsafe { device() }) else { return };
    for wave32 in [true, false] {
        for clear_high in [false, true] {
            if wave32 && clear_high { continue; }
            let mut words = vec![0x7E02_0284u32, 0x7E10_0501, 0x7E04_02FF, 777];
            if clear_high {
                words.push(0xBEFF_0380);
            }
            words.extend_from_slice(&[0x927E_8008, 0x7E04_0289, 0xBEFE_04C1, 0xBF81_0000]);
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let code = bb_shader::decode::decode(&bytes).unwrap();
            let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
            let h = t.hlsl(0);
            let end = h.rfind('}').unwrap();
            let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4(bb_gidx * 16u, uint4(v2, 0u, 0u, 0u));\n}}\n", &h[..end]);
            let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
            for (lane, value) in output.iter().enumerate() {
                let active = if wave32 { lane % 32 < 4 } else { lane < 4 || (!clear_high && lane >= 32) };
                assert_eq!(value[0], if active { 9 } else { 777 }, "wave32 {wave32}, clear_high {clear_high}, lane {lane}");
            }
        }
    }
}

#[test]
fn translated_scalar_packing_writes_exec_halves() {
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("scalar packing test needs a device") };
    for wave32 in [false, true] {
        for high in [false, true] {
            if wave32 && high { continue; }
            for op in [50u32, 51, 52] {
                for dynamic in [false, true] {
                    let source = if dynamic { 8 } else { 128 };
                    let words = [
                        0x800AFF00 | source, 0x80001234,
                        0x7E0202FF, 777,
                        0x8000FF0A | (op << 23) | ((126 + high as u32) << 16), 0x12345678,
                        0x7E020289, 0xBEFE04C1, 0xBF810000,
                    ];
                    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let code = bb_shader::decode::decode(&bytes).unwrap();
                    assert!(code[2].name.starts_with("S_PACK_"));
                    let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
                    let h = t.hlsl(0);
                    let end = h.rfind('}').unwrap();
                    let h = format!("RWByteAddressBuffer o : register(u0);\n{}o.Store4((bb_gid.x * 64u + bb_gidx) * 16u, uint4(v1, 0u, 0u, 0u));\n}}", &h[..end]);
                    let values = unsafe { run(&dev, &queue, &h, 64, 16) }.expect("scalar packing executes");
                    for (lane, value) in values.iter().enumerate() {
                        let a = 0x80001234u32 + if dynamic { (lane / 64) as u32 } else { 0 };
                        let packed = match op {
                            50 => (a & 0xFFFF) | 0x56780000,
                            51 => (a & 0xFFFF) | 0x12340000,
                            _ => (a >> 16) | 0x12340000,
                        };
                        let local = lane as u32 % if wave32 { 32 } else { 64 };
                        let selected = wave32 || (local >= 32) == high;
                        let active = !selected || packed >> (local & 31) & 1 != 0;
                        assert_eq!(value[0], if active { 9 } else { 777 }, "wave32 {wave32}, high {high}, op {op}, dynamic {dynamic}, lane {lane}");
                    }
                }
            }
        }
    }
}

#[test]
fn translated_scalar_add_immediates_write_vcc() {
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("scalar arithmetic test needs a device") };
    for wave32 in [false, true] {
        for d in [106u32, 107] {
            for (base, immediate) in [(0u32, 228i16), (0x7FFFFFF8, 1), (0x80000000, -1), (0xFFFF8000, 32767), (0x7FFF8000, -32768)] {
                let words = [
                    0xBE800300 | (d << 16) | 8,
                    0x8000FF00 | (d << 16) | d, base,
                    0xB7800000 | (d << 16) | immediate as u16 as u32,
                    0xBE940300 | d, 0x7E020214, 0x7E0402FD,
                    0xBF810000,
                ];
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                let code = bb_shader::decode::decode(&bytes).unwrap();
                assert_eq!(code[2].name, "S_ADDK_I32");
                let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
                let h = t.hlsl(0);
                let end = h.rfind('}').unwrap();
                let h = format!("RWByteAddressBuffer o : register(u0);\n{}o.Store4((bb_gid.x * 64u + bb_gidx) * 16u, uint4(v1, v2, 0u, 0u));\n}}", &h[..end]);
                let values = unsafe { run(&dev, &queue, &h, 64, 16) }.expect("scalar arithmetic executes");
                for (lane, value) in values.iter().enumerate() {
                    let input = base.wrapping_add((lane / 64) as u32) as i32;
                    let (result, overflow) = input.overflowing_add(immediate as i32);
                    assert_eq!(*value, [result as u32, overflow as u32, 0, 0], "wave32 {wave32}, d {d}, base {base:#x}, immediate {immediate}, lane {lane}");
                }
            }
        }
    }
}

#[test]
fn translated_code_loads_write_vcc() {
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("code load test needs a device") };
    let table = [0x7FFFFFFFu32, 0x80000000, 0x01234567, 0xFEDCBA98, 0, 1, u32::MAX, 0x12345678];
    for wave32 in [false, true] {
        for buffer in [false, true] {
            for dynamic in [false, true] {
                for (d, count, op) in [(106u32, 1u32, 0u32), (107, 1, 0), (106, 2, 1), (104, 4, 2)] {
                    let mut words = vec![
                        0xBE941F00, 0xBE9603FF, 0,
                        0x870A8C08,
                        0xBEE803FF, 10, 0xBEE903FF, 11,
                        0xBEEA03FF, 12, 0xBEEB03FF, 13,
                        0xF400000A | ((op + if buffer { 8 } else { 0 }) << 18) | (d << 6), 0,
                        0xBF8CC07F,
                        0x7E02026A, 0x7E04026B, 0x7E060268, 0x7E080269,
                        0xBF810000,
                    ];
                    let offset = words.len() as u32 * 4 - 4;
                    words[2] = offset + table.len() as u32 * 4;
                    words[13] = ((if dynamic { 10 } else { 125 }) << 25) | offset;
                    words.extend(table);
                    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let code = bb_shader::decode::decode(&bytes).unwrap();
                    let t = bb_shader::translate::with_code(&bytes, || {
                        bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false)
                    }).unwrap();
                    let h = t.hlsl(0);
                    let end = h.rfind('}').unwrap();
                    let h = format!("RWByteAddressBuffer o : register(u0);\n{}o.Store4((bb_gid.x * 64u + bb_gidx) * 16u, uint4(v1, v2, v3, v4));\n}}", &h[..end]);
                    let values = unsafe { run(&dev, &queue, &h, 64, 16) }.expect("code load executes");
                    for (lane, value) in values.iter().enumerate() {
                        let index = if dynamic { (lane / 64 & 12) / 4 } else { 0 };
                        let mut registers = [10u32, 11, 12, 13];
                        registers[(d - 104) as usize..(d - 104 + count) as usize].copy_from_slice(&table[index..index + count as usize]);
                        assert_eq!(*value, [registers[2], registers[3], registers[0], registers[1]], "wave32 {wave32}, buffer {buffer}, dynamic {dynamic}, d {d}, count {count}, lane {lane}");
                    }
                }
            }
        }
    }
}

#[test]
fn translated_scalar_buffer_loads_preserve_out_of_range_dwords() {
    let Some((dev, queue)) = (unsafe { device() }) else { return };
    for offset in [1008u32, 1016, 1024] {
        let words = [
            0xBE85_0380,
            0xF408_0002, 0xFA00_0000,
            0xBE88_03FF, 200,
            0xBE89_03FF, 201,
            0xBE8A_03FF, 202,
            0xBE8B_03FF, 203,
            0xF428_0200, 0xFA00_0000 | offset,
            0x7E04_0208, 0x7E06_0209, 0x7E08_020A, 0x7E0A_020B,
            0xBF81_0000,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let code = bb_shader::decode::decode(&bytes).unwrap();
        let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], false, true).unwrap();
        let mut h = t.hlsl(0).replace("ByteAddressBuffer r0 = ResourceDescriptorHeap[bb_index[0][0]];", "RWByteAddressBuffer r0 = o;");
        let constants = h.find("cbuffer BbDraw").unwrap();
        let constants_end = constants + h[constants..].find('\n').unwrap();
        h.replace_range(constants..constants_end, "static uint4 bb_index[1]; static uint4 bb_strides[1]; static uint4 bb_user_data[1]; static uint bb_base_vertex; static uint bb_base_instance;");
        let main = h.find("void main(").unwrap();
        let begin = main + h[main..].find('{').unwrap() + 1;
        h.insert_str(begin, "\n    if (bb_gidx == 0u) o.Store4(1008u, uint4(100u, 101u, 102u, 103u));\n    DeviceMemoryBarrierWithGroupSync();\n");
        let end = h.rfind('}').unwrap();
        let h = format!("RWByteAddressBuffer o : register(u0);\n{}    DeviceMemoryBarrierWithGroupSync();\n    o.Store4(bb_gidx * 16u, uint4(v2, v3, v4, v5));\n}}\n", &h[..end]);
        let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
        for (lane, value) in output.iter().enumerate() {
            let expected = std::array::from_fn(|k| {
                let address = offset + k as u32 * 4;
                if address < 1024 { 100 + (address - 1008) / 4 } else { 200 + k as u32 }
            });
            assert_eq!(*value, expected, "offset {offset}, lane {lane}");
        }
    }
}

#[test]
fn translated_typed_loads_and_atomics_share_the_buffer() {
    let Some((dev, queue)) = (unsafe { device() }) else { return };
    let words = [
        0xBE85_0380u32, 0xF408_0002, 0xFA00_0020,
        0x7E02_0287,
        0xE000_2000, 0x8000_0200,
        0xE0C8_6000, 0x8000_0100,
        0xBF81_0000,
    ];
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let code = bb_shader::decode::decode(&bytes).unwrap();
    for wave32 in [true, false] {
        let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, true).unwrap();
        assert!(matches!(t.resources.as_slice(), [bb_shader::translate::Resource::TableRwTyped { .. }]));
        let mut h = t.hlsl(0).replace("RWByteAddressBuffer r0 = ResourceDescriptorHeap[bb_index[0][0]];", "RWByteAddressBuffer r0 = o;");
        let constants = h.find("cbuffer BbDraw").unwrap();
        let constants_end = constants + h[constants..].find('\n').unwrap();
        h.replace_range(constants..constants_end, "static uint4 bb_index[1]; static uint4 bb_strides[1] = {uint4(2752516u, 0u, 0u, 0u)}; static uint4 bb_user_data[1]; static uint bb_base_vertex; static uint bb_base_instance;");
        let main = h.find("void main(").unwrap();
        let begin = main + h[main..].find('{').unwrap() + 1;
        h.insert_str(begin, "\n    o.Store(bb_gidx * 4u, 200u + bb_gidx);\n    DeviceMemoryBarrierWithGroupSync();\n");
        let end = h.rfind('}').unwrap();
        let h = format!("RWByteAddressBuffer o : register(u0);\n{}    uint after = o.Load(bb_gidx * 4u);\n    DeviceMemoryBarrierWithGroupSync();\n    o.Store4(bb_gidx * 16u, uint4(v2, v1, after, 0u));\n}}\n", &h[..end]);
        let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
        for (lane, value) in output.iter().enumerate() {
            let n = 200 + lane as u32;
            assert_eq!(*value, [n, n, n + 7, 0], "wave32 {wave32}, lane {lane}");
        }
    }
}

#[test]
fn translated_mask_constants_preserve_inline_extension() {
    let Some((dev, queue)) = (unsafe { device() }) else { return };
    for wave32 in [true, false] {
        for literal in [false, true] {
            let mut words = vec![0x7E02_02FFu32, 777];
            let op = if wave32 { 14 } else { 15 };
            let source = if literal { 255 } else { 194 };
            words.push(0x8000_0000 | op << 23 | 126 << 16 | source << 8 | 126);
            if literal {
                words.push(0xFFFF_FFFE);
            }
            words.extend_from_slice(&[0x7E02_0289, 0xBEFE_04C1, 0xBF81_0000]);
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let code = bb_shader::decode::decode(&bytes).unwrap();
            let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
            let h = t.hlsl(0);
            let end = h.rfind('}').unwrap();
            let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4(bb_gidx * 16u, uint4(v1, 0u, 0u, 0u));\n}}\n", &h[..end]);
            let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
            for (lane, value) in output.iter().enumerate() {
                let active = if wave32 { lane % 32 != 0 } else { lane != 0 && (!literal || lane < 32) };
                assert_eq!(value[0], if active { 9 } else { 777 }, "wave32 {wave32}, literal {literal}, lane {lane}");
            }
        }
    }
}

#[test]
fn translated_movk_exec_writes_preserve_the_other_half() {
    let (dev, queue) = (unsafe { device() }).expect("D3D12 device");
    for wave32 in [true, false] {
        for high in [false, true] {
            if wave32 && high { continue; }
            for immediate in [0u16, 15, 0xffff, 0x8000] {
                let words = [0x7E04_02FF, 777, 0xB000_0000 | ((if high { 127 } else { 126 }) << 16) | immediate as u32, 0x7E04_0289, 0xBEFE_04C1, 0xBF81_0000];
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                let code = bb_shader::decode::decode(&bytes).unwrap();
                let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
                let h = t.hlsl(0);
                let end = h.rfind('}').unwrap();
                let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4(bb_gidx * 16u, uint4(v2, 0u, 0u, 0u));\n}}\n", &h[..end]);
                let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
                let bits = immediate as i16 as i32 as u32;
                for (lane, value) in output.iter().enumerate() {
                    let lane = lane as u32 % if wave32 { 32 } else { 64 };
                    let changed = wave32 || (lane >= 32) == high;
                    let active = !changed || bits >> (lane & 31) & 1 != 0;
                    assert_eq!(value[0], if active { 9 } else { 777 }, "wave32 {wave32}, high {high}, immediate {immediate:#x}, lane {lane}");
                }
            }
        }
    }
}

#[test]
fn translated_reductions_read_overwritten_mask_halves() {
    let (dev, queue) = (unsafe { device() }).expect("D3D12 device");
    for source in [4u32, 106] {
        for threshold in [0u32, 40, 64] {
            for high in [false, true] {
                for replacement in [0u32, 1, u32::MAX] {
                    let dest = source + u32::from(high);
                    let words = [0xD4C1_0000 | source, 0x0200_0100 | ((128 + threshold) << 9), 0xBE80_03FF | (dest << 16), replacement, 0xBE86_1000 | source, 0xBE87_1600 | source, 0xBE88_1400 | source, 0x7E04_0206, 0x7E06_0207, 0x7E08_0208, 0xBF81_0000];
                    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let code = bb_shader::decode::decode(&bytes).unwrap();
                    let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], false, false).unwrap();
                    let h = t.hlsl(0);
                    let end = h.rfind('}').unwrap();
                    let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4(bb_gidx * 16u, uint4(v2, v3, v4, scc));\n}}\n", &h[..end]);
                    let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
                    let original = if threshold == 64 { u64::MAX } else { (1u64 << threshold) - 1 };
                    let mask = if high { (replacement as u64) << 32 | (original & 0xffff_ffff) } else { (original & 0xffff_ffff_0000_0000) | replacement as u64 };
                    let expected = [mask.count_ones(), if mask == 0 { u32::MAX } else { mask.leading_zeros() }, if mask == 0 { u32::MAX } else { mask.trailing_zeros() }, u32::from(mask != 0)];
                    for (lane, value) in output.iter().enumerate() {
                        assert_eq!(*value, expected, "source {source}, threshold {threshold}, high {high}, replacement {replacement:#x}, lane {lane}");
                    }
                }
            }
        }
    }
}

#[test]
fn translated_exec_reads_overwritten_mask_halves() {
    let (dev, queue) = (unsafe { device() }).expect("D3D12 device");
    for source in [4u32, 106] {
        for threshold in [0u32, 40, 64] {
            for high in [true, false] {
                for replacement in [0u32, 1, u32::MAX] {
                    let dest = source + u32::from(high);
                    let words = [0x7E04_02FF, 777, 0xD4C1_0000 | source, 0x0200_0100 | ((128 + threshold) << 9), 0xBE80_03FF | (dest << 16), replacement, 0xBEFE_0400 | source, 0x7E04_0289, 0xBEFE_04C1, 0xBF81_0000];
                    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let code = bb_shader::decode::decode(&bytes).unwrap();
                    let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], false, false).unwrap();
                    let h = t.hlsl(0);
                    let end = h.rfind('}').unwrap();
                    let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4(bb_gidx * 16u, uint4(v2, 0u, 0u, 0u));\n}}\n", &h[..end]);
                    let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
                    let original = if threshold == 64 { u64::MAX } else { (1u64 << threshold) - 1 };
                    let mask = if high { (replacement as u64) << 32 | (original & 0xffff_ffff) } else { (original & 0xffff_ffff_0000_0000) | replacement as u64 };
                    for (lane, value) in output.iter().enumerate() {
                        assert_eq!(value[0], if mask >> lane & 1 != 0 { 9 } else { 777 }, "source {source}, threshold {threshold}, high {high}, replacement {replacement:#x}, lane {lane}");
                    }
                }
            }
        }
    }
}

#[test]
fn translated_float_to_integer_conversions_saturate() {
    let (dev, queue) = (unsafe { device() }).expect("D3D12 device");
    let cases = [
        (0x0000_0000u32, 0u32, 0u32),
        (0x8000_0000, 0, 0),
        (0x3FE0_0000, 1, 1),
        (0xBFE0_0000, u32::MAX, 0),
        (0x3F00_0000, 0, 0),
        (0xBF00_0000, 0, 0),
        (0x4EFF_FFFF, 0x7FFF_FF80, 0x7FFF_FF80),
        (0x4F00_0000, 0x7FFF_FFFF, 0x8000_0000),
        (0x4F00_0001, 0x7FFF_FFFF, 0x8000_0100),
        (0xCEFF_FFFF, 0x8000_0080, 0),
        (0xCF00_0000, 0x8000_0000, 0),
        (0xCF00_0001, 0x8000_0000, 0),
        (0x4F7F_FFFF, 0x7FFF_FFFF, 0xFFFF_FF00),
        (0x4F80_0000, 0x7FFF_FFFF, u32::MAX),
        (0x4F80_0001, 0x7FFF_FFFF, u32::MAX),
        (0x7F7F_FFFF, 0x7FFF_FFFF, u32::MAX),
        (0xFF7F_FFFF, 0x8000_0000, 0),
        (0x7F80_0000, 0x7FFF_FFFF, u32::MAX),
        (0xFF80_0000, 0x8000_0000, 0),
        (0x7FC0_0000, 0, 0),
        (0xFFC0_0000, 0, 0),
        (0x7F80_0001, 0, 0),
        (0xFFFF_FFFF, 0, 0),
        (0x0000_0001, 0, 0),
        (0x8000_0001, 0, 0),
    ];
    for wave32 in [true, false] {
        for (input, signed, unsigned) in cases {
            for varying in [false, true] {
                let words = [0x7E04_02FF, input, 0x7E06_1102, 0x7E08_0F02, 0xBF81_0000];
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                let code = bb_shader::decode::decode(&bytes).unwrap();
                let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
                let mut h = t.hlsl(0);
                if varying {
                    let assign = format!("v2 = {input}u;");
                    assert!(h.contains(&assign));
                    h = h.replace(&assign, &format!("v2 = (bb_gidx & 1u) == 0u ? {input}u : 0u;"));
                }
                let end = h.rfind('}').unwrap();
                let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4(bb_gidx * 16u, uint4(v3, v4, 0u, 0u));\n}}\n", &h[..end]);
                let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated shader executes");
                for (lane, value) in output.iter().enumerate() {
                    let expected = if varying && lane & 1 != 0 { [0; 4] } else { [signed, unsigned, 0, 0] };
                    assert_eq!(*value, expected, "wave32 {wave32}, varying {varying}, input {input:#010x}, lane {lane}");
                }
            }
        }
    }
}

#[test]
fn scalar_carry_and_borrow_preserve_aliases_and_chained_scc() {
    let Some((dev, queue)) = (unsafe { device() }) else { return };
    let cases = [
        (0u32, 0u32, false),
        (0, 0, true),
        (u32::MAX, 0, true),
        (u32::MAX, u32::MAX, true),
        (0, u32::MAX, true),
        (0x7fff_ffff, 1, false),
        (0x8000_0000, u32::MAX, false),
        (1, 1, true),
    ];
    for wave32 in [false, true] {
        for subtract in [false, true] {
            let opcode = if subtract { 5 } else { 4 };
            for destination in [4u32, 5, 8] {
                for (a, b, carry) in cases {
                    let words = [
                        0xbe84_03ff, a,
                        0xbe85_03ff, b,
                        if carry { 0xbf06_8080 } else { 0xbf06_8180 },
                        0x8000_0000 | opcode << 23 | destination << 16 | 5 << 8 | 4,
                        0x8509_8081,
                        0x8000_0000 | opcode << 23 | 10 << 16 | 128 << 8 | destination,
                        0xbf81_0000,
                    ];
                    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
                    let code = bb_shader::decode::decode(&bytes).unwrap();
                    let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
                    let h = t.hlsl(0);
                    let end = h.rfind('}').unwrap();
                    let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4(bb_gidx * 16u, uint4(s{destination}, s9, s10, scc));\n}}\n", &h[..end]);
                    let (first, flag1) = if subtract { a.overflowing_sub(b) } else { a.overflowing_add(b) };
                    let (first, flag2) = if subtract { first.overflowing_sub(u32::from(carry)) } else { first.overflowing_add(u32::from(carry)) };
                    let flag = u32::from(flag1 || flag2);
                    let (second, next) = if subtract { first.overflowing_sub(flag) } else { first.overflowing_add(flag) };
                    let expected = [first, flag, second, u32::from(next)];
                    let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated scalar carry shader executes");
                    for (lane, value) in output.iter().enumerate() {
                        assert_eq!(*value, expected, "wave32 {wave32}, subtract {subtract}, destination {destination}, inputs {a:#x}/{b:#x}/{carry}, lane {lane}");
                    }
                }
            }
        }
    }
}

#[test]
#[ignore]
fn byte_permute_matches_all_256_selectors_on_the_gpu() {
    let (dev, queue) = (unsafe { device() }).expect("D3D12 device");
    let words = [
        0x7e02_02ffu32, 0x06f4_8281, 0x7e04_02ff, 0x8e7c_6503,
        0xd746_0000, 0x0401_0c08, 0xd569_0000, 0x0201_ff00, 0x0101_0101,
        0xd744_0003, 0x0402_0501, 0xd744_0004, 0x03fe_0501, 0x0704_0200,
        0xbf81_0000,
    ];
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let code = bb_shader::decode::decode(&bytes).unwrap();
    let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], true, false).unwrap();
    let h = t.hlsl(0);
    let at = h.rfind('}').unwrap();
    let h = format!("RWByteAddressBuffer o : register(u0);\n{}    o.Store4((bb_gid.x * 64u + bb_gidx) * 16u, uint4(v3, v4, v0, 0u));\n}}\n", &h[..at]);
    let output = unsafe { run(&dev, &queue, &h, 64, 4) }.expect("translated byte permute shader executes");
    assert_eq!(output.len(), 256);
    let input = [0x03u8, 0x65, 0x7c, 0x8e, 0x81, 0x82, 0xf4, 0x06];
    for (selector, actual) in output.iter().enumerate() {
        let v = match selector {
            0..=7 => input[selector],
            8..=11 => if input[(selector - 8) * 2 + 1] & 0x80 != 0 { 0xff } else { 0 },
            12 => 0,
            _ => 0xff,
        };
        let perm = u32::from_le_bytes([v; 4]);
        let ordered = u32::from_le_bytes([input[0], input[2], input[4], input[7]]);
        let mask = u32::from_le_bytes([selector as u8; 4]);
        assert_eq!(*actual, [perm, ordered, mask, 0], "selector {selector}");
    }
}

fn mesh_readback(mut h: String, capture: &str) -> String {
    let a = h.find("[outputtopology(").unwrap();
    let b = a + h[a..].find('\n').unwrap() + 1;
    h.replace_range(a..b, "");
    let a = h.find("void main(").unwrap();
    let b = a + h[a..].find(") {").unwrap() + 3;
    h.replace_range(a..b, "void main(uint3 bb_gid : SV_GroupID, uint bb_gidx : SV_GroupIndex) {");
    h = h.replace("SetMeshOutputCounts(bb_nv, bb_np);", "").replace("(bb_gid.x + bb_base_vertex)", "bb_gid.x");
    h.truncate(h.find("    if (bb_wv && bb_gidx < bb_nv) {").unwrap());
    format!("RWByteAddressBuffer o : register(u0);\n{h}    o.Store4(bb_gidx * 16u, {capture});\n}}\n")
}

#[test]
fn translated_mesh_narrow_lds_preserves_packed_values() {
    let (dev, queue) = (unsafe { device() }).expect("D3D12 device");
    let words = [0xd7650000u32, 0x020100c1, 0xd7660000, 0x020200c1, 0x34020081, 0x4a0400ff, 0x00008000, 0xd87c0000, 0x00000201, 0xbf8a0000, 0xd8f00000, 0x04000001, 0xd8ec0000, 0x05000001, 0xd8e80001, 0x06000001, 0xd8e40001, 0x07000001, 0x4a0200ff, 0x00000080, 0x4a0400ff, 0x00000080, 0xd8780000, 0x00000201, 0xbf8a0000, 0xd8e80000, 0x08000001, 0xd8e40000, 0x09000001, 0xb07c0000, 0xbf900009, 0xbf810000];
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let code = bb_shader::decode::decode(&bytes).unwrap();
    let info = bb_shader::translate::MeshInfo { group: 64, lds: 512, topology: 2, ..Default::default() };
    let t = bb_shader::translate::translate_mesh(&code, &[], &info).unwrap();
    for halfwords in [true, false] {
        let h = mesh_readback(t.hlsl_mesh_depth().unwrap(), if halfwords { "uint4(v4, v5, v6, v7)" } else { "uint4(v8, v9, 0u, 0u)" });
        let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated mesh LDS body executes");
        for (lane, value) in output.iter().enumerate() {
            let lane = lane as u32;
            let expected = if halfwords { [0x8000 + lane, 0xffff_8000 + lane, 128, 0xffff_ff80] } else { [128 + lane, 0xffff_ff80 + lane, 0, 0] };
            assert_eq!(*value, expected, "halfwords {halfwords}, lane {lane}");
        }
    }
}

#[test]
#[ignore]
fn translated_native_mesh_outputs_match_source() {
    let (dev, queue) = (unsafe { device() }).expect("D3D12 device");
    let base = std::env::var("BLACKBEBE_GRAPHICS_REFERENCE").expect("BLACKBEBE_GRAPHICS_REFERENCE");
    let code = std::fs::read(format!("{base}-mesh-mask15.gs.bin")).unwrap();
    let packet = std::fs::read(format!("{base}-mesh-mask15.packet.bin")).unwrap();
    let meta = std::fs::read(format!("{base}-mesh-mask15.gs.meta.bin")).unwrap();
    let words: Vec<u32> = packet.chunks_exact(4).map(|v| u32::from_le_bytes(v.try_into().unwrap())).collect();
    let info = bb_shader::translate::MeshInfo::from_packet(&words).unwrap();
    let ins = bb_shader::decode::decode(&code).unwrap();
    let t = bb_shader::translate::translate_mesh(&ins, &bb_shader::translate::user_layout(&meta), &info).unwrap();
    for positions in [true, false] {
        let capture = if positions { "asuint(bb_o_pos)" } else { "uint4(bb_o_prim, (bb_wv ? 1u : 0u) | (bb_wp ? 2u : 0u), bb_nv, bb_np)" };
        let h = mesh_readback(t.hlsl_mesh_depth().unwrap(), capture);
        let output = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("native mesh body executes");
        for (lane, value) in output.iter().enumerate() {
            let expected = if positions {
                match lane {
                    0 => [(-1.0f32).to_bits(), (-1.0f32).to_bits(), 0, 1.0f32.to_bits()],
                    1 => [1.0f32.to_bits(), (-1.0f32).to_bits(), 0, 1.0f32.to_bits()],
                    2 => [0, 1.0f32.to_bits(), 0, 1.0f32.to_bits()],
                    _ => [0, 0, 0, 1.0f32.to_bits()],
                }
            } else {
                match lane {
                    0 => [1 << 10 | 2 << 20, 3, 3, 1],
                    1 | 2 => [0, 1, 3, 1],
                    _ => [0, 0, 3, 1],
                }
            };
            assert_eq!(*value, expected, "positions {positions}, lane {lane}");
        }
    }
}

#[test]
fn translated_descriptor_address_arithmetic() {
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("descriptor address test needs a device") };
    let inputs = [0u32, 1, 127, 128, 0x7fffffff, 0xffffff00, 0xffffff80, 0xfffffff0];
    for shift in [0u32, 1, 31] {
        for (offset, so) in [-16i32, 0, 16].into_iter().flat_map(|offset| [125u32, 12, 4].map(move |so| (offset, so))) {
            let words = [
                0x8f0a0005 | ((128 + shift) << 8),
                0x800aff0a, 128,
                0xbe8b0380,
                0xbe8c03a0,
                0xf4080f05, (so << 25) | ((offset as u32) & 0x1fffff),
                0xbf810000,
            ];
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let code = bb_shader::decode::decode(&bytes).unwrap();
            let t = bb_shader::translate::translate_compute(&code, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
            let h = t.hlsl(0);
            let address = h.lines().find(|line| line.trim_start().starts_with("uint64_t bb_a")).expect("translated descriptor address");
            let name = address.split_whitespace().nth(1).unwrap();
            let values = inputs.iter().map(|v| format!("{v}u")).collect::<Vec<_>>().join(", ");
            let shader = format!("RWByteAddressBuffer o : register(u0);\nstatic uint input_value;\nuint bb_user(uint i) {{ return i == 1u ? input_value : 32u; }}\n[numthreads(64,1,1)]\nvoid main(uint3 id : SV_DispatchThreadID) {{ uint values[8] = {{{values}}}; input_value = values[id.x & 7u]; {address}\no.Store4(id.x * 16u, uint4(uint({name}), uint({name} >> 32), input_value, 0u)); }}");
            let out = unsafe { run(&dev, &queue, &shader, 64, 1) }.expect("translated address GPU dispatch");
            for (lane, value) in out.iter().enumerate() {
                let input = inputs[lane & 7];
                let expected = (input.wrapping_shl(shift).wrapping_add(128) as u64).wrapping_add_signed(offset as i64).wrapping_add(if so == 125 { 0 } else { 32 });
                assert_eq!(*value, [expected as u32, (expected >> 32) as u32, input, 0], "shift {shift} offset {offset} lane {lane}");
            }
        }
    }
    println!("1728 translated descriptor address results matched");
}

#[test]
fn translated_u16_add_selects_halves() {
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("u16 addition test needs a device") };
    for selectors in 0..8u32 {
        for clamp in [false, true] {
            let flags = (selectors & 3) << 11 | (selectors >> 2) << 14 | (clamp as u32) << 15;
            let words = [
                0x7E0402FF, 0x1234FFFF,
                0x7E0602FF, 0xFFFF0001,
                0xD7030002 | flags, 0x02020702,
                0xBF810000,
            ];
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let code = bb_shader::decode::decode(&bytes).unwrap();
            assert_eq!(code[2].name, "V_ADD_NC_U16");
            let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], true, false).unwrap();
            let mut h = t.hlsl(0);
            h = h.replace("v2 = 305463295u;", "v2 = (bb_gidx & 1u) == 0u ? 0x1234FFFFu : 0xFEDC0000u;");
            h = h.replace("v3 = 4294901761u;", "v3 = (bb_gidx & 2u) == 0u ? 0xFFFF0001u : 0x00008000u;");
            let end = h.rfind('}').unwrap();
            let h = format!("RWByteAddressBuffer o : register(u0);\n{}o.Store4(bb_gidx * 16u, uint4(v2, 0u, 0u, 0u));\n}}", &h[..end]);
            let values = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated u16 addition executes");
            for (lane, value) in values.iter().enumerate() {
                let a = if lane & 1 == 0 { 0x1234FFFFu32 } else { 0xFEDC0000 };
                let b = if lane & 2 == 0 { 0xFFFF0001u32 } else { 0x00008000 };
                let sum = ((a >> (16 * (selectors & 1))) & 0xFFFF) + ((b >> (16 * ((selectors >> 1) & 1))) & 0xFFFF);
                let result = if clamp { sum.min(0xFFFF) } else { sum & 0xFFFF };
                let expected = if selectors & 4 == 0 { result } else { (a & 0xFFFF) | (result << 16) };
                assert_eq!(value[0], expected, "selectors {selectors} clamp {clamp} lane {lane}");
            }
        }
    }
}

#[test]
fn translated_byte_alignment_selects_bytes() {
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("byte alignment test needs a device") };
    for wave32 in [false, true] {
        for pattern in 0..4u32 {
            let words = [0x7E0202FFu32, 0x12345678, 0x7E0402FF, 0x89ABCDEF, 0x7E060280, 0xD54F0004, 257 | (258 << 9) | (259 << 18), 0xBF810000];
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let code = bb_shader::decode::decode(&bytes).unwrap();
            assert_eq!(code[3].name, "V_ALIGNBYTE_B32");
            let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [256, 1, 1], wave32, false).unwrap();
            let mut h = t.hlsl(0);
            let hi = [0x12345678u32, 0, u32::MAX, 0x80000001][pattern as usize];
            let lo = [0x89ABCDEFu32, u32::MAX, 0, 0x7FFFFFFE][pattern as usize];
            assert!(h.contains("v1 = 305419896u;"));
            assert!(h.contains("v2 = 2309737967u;"));
            assert!(h.contains("v3 = 0u;"));
            h = h.replace("v1 = 305419896u;", &format!("v1 = {hi}u ^ (bb_gidx * 0x01010101u);"));
            h = h.replace("v2 = 2309737967u;", &format!("v2 = {lo}u;"));
            h = h.replace("v3 = 0u;", "v3 = bb_gidx | ((bb_gidx & 1u) * 0xFFFFFF00u);");
            let end = h.rfind('}').unwrap();
            let h = format!("RWByteAddressBuffer o : register(u0);\n{}o.Store4(bb_gidx * 16u, uint4(v4, v1, v2, v3));\n}}", &h[..end]);
            let values = unsafe { run(&dev, &queue, &h, 256, 1) }.expect("translated byte alignment executes");
            for (lane, value) in values.iter().enumerate() {
                let offset = lane as u32 | ((lane as u32 & 1) * 0xFFFFFF00);
                let source = (u64::from(hi ^ (lane as u32 * 0x01010101)) << 32) | u64::from(lo);
                let expected = (source >> ((offset & 3) * 8)) as u32;
                assert_eq!(value[0], expected, "wave32 {wave32}, pattern {pattern}, offset {offset:#x}");
            }
        }
    }
}

#[test]
fn byte_alignment_rejects_unmeasured_modifiers() {
    for (word, bit) in (8..=15).map(|bit| (0, bit)).chain((59..=63).map(|bit| (1, bit - 32))) {
        let mut words = [0xD54F0000u32, 0x04020500, 0xBF810000];
        words[word] |= 1 << bit;
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let code = bb_shader::decode::decode(&bytes).unwrap();
        assert_eq!(code[0].name, "V_ALIGNBYTE_B32");
        assert!(bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], true, false).is_err(), "word {word}, bit {bit}");
    }
}

#[test]
fn translated_nested_mask_bounds_preserve_active_lanes() {
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("mask bounds test needs a device") };
    let compare = |op: u32, a: u32, b: u32| 0x7C000000 | (op << 17) | (b << 9) | a;
    for wave32 in [false, true] {
        for limit in [0u32, 16, 48, 64] {
            for threshold in [0u32, 10, 63] {
                let words = [
                    0x7E080280, 0x7E060200 | (128 + limit), 0x7E0A0200 | (128 + threshold),
                    compare(193, 256, 3), 0xBE80046A, 0xBE82246A, 0xBF88000D,
                    0x36020081, compare(194, 128, 1), 0xBE84046A,
                    0x36040082, compare(194, 128, 2), 0xBE86046A,
                    0x8A880600, 0x8A8A0604, 0xBEFE0408, 0xBF880004,
                    0xBEFE040A, compare(212, 256, 5), 0x7E080281, 0xBEFE04C1, 0xBF810000,
                ];
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                let code = bb_shader::decode::decode(&bytes).unwrap();
                let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
                let h = t.hlsl(0);
                let end = h.rfind('}').unwrap();
                let h = format!("RWByteAddressBuffer o : register(u0);\n{}o.Store4(bb_gidx * 16u, uint4(v4, 0u, 0u, 0u));\n}}", &h[..end]);
                let values = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated mask bounds execute");
                for (lane, value) in values.iter().enumerate() {
                    let lane = lane as u32;
                    let expected = u32::from(lane < limit && lane & 1 == 0 && lane & 2 != 0 && lane > threshold);
                    assert_eq!(value[0], expected, "wave32 {wave32}, limit {limit}, threshold {threshold}, lane {lane}");
                }
            }
        }
    }
}

#[test]
fn translated_masked_wave_return_preserves_scalar_fallthrough() {
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("wave return test needs a device") };
    let words: [u32; 15] = [
        0x7e220300, 0xb0090007, 0xbe94037e, 0x7c222280,
        0xbf880006, 0x7e225511, 0x8a147e14, 0xbf840006,
        0xb009003c, 0xbefe0314, 0x101c230e, 0xbefe03c1,
        0xbf018009, 0x7e040209, 0xbf810000,
    ];
    for wave32 in [false, true] {
        let mut words = words;
        if !wave32 {
            words[2] = 0xbe94047e;
            words[6] = 0x8a947e14;
            words[9] = 0xbefe0414;
            words[11] = 0xbefe04c1;
        }
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let code = bb_shader::decode::decode(&bytes).unwrap();
        let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
        let h = t.hlsl(0);
        assert!(h.contains("v17 = v0;"));
        assert!(h.contains("v2 = s9;"));
        for limit in [0u32, 1, 16, 32, 33, 63, 64] {
            let mut h = h.replace("v17 = v0;", &format!("v17 = bb_gidx < {limit}u ? 0x3F800000u : 0u;"));
            let body = h.find("    uint v0").unwrap();
            h.insert_str(body, "    o.Store4(bb_gidx * 16u, uint4(0xDEADBEEFu, 0u, 0u, 0u));\n");
            let end = h.rfind('}').unwrap();
            let h = format!("RWByteAddressBuffer o : register(u0);\n{}o.Store4(bb_gidx * 16u, uint4(v2, 0u, 0u, 0u));\n}}", &h[..end]);
            let values = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated wave return executes");
            let width = if wave32 { 32u32 } else { 64 };
            for (lane, value) in values.iter().enumerate() {
                let start = lane as u32 / width * width;
                let selected = limit.saturating_sub(start).min(width);
                let expected = if selected == width { 0xDEADBEEF } else if selected == 0 { 7 } else { 60 };
                assert_eq!(value[0], expected, "wave32 {wave32}, limit {limit}, lane {lane}");
            }
        }
    }
}

#[test]
#[ignore = "needs a compiled return-shader fixture"]
fn translated_return_shader_matches_source() {
    let dir = std::path::PathBuf::from(std::env::var_os("BLACKBEBE_RETURN_CORPUS").expect("return shader corpus"));
    let bytes = std::fs::read(dir.join("p000_cs_isa.bin")).unwrap();
    let packet = std::fs::read(dir.join("p000_sc_packet.bin")).unwrap();
    let packet: Vec<u32> = packet.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect();
    let code = bb_shader::decode::decode(&bytes).unwrap();
    let t = bb_shader::translate::with_code(&bytes, || {
        bb_shader::translate::translate_compute_wave(&code, packet[6], [packet[3] & 0xFFFF, packet[3] >> 16, packet[4] & 0xFFFF], packet[4] & 0x10_0000 != 0, false)
    }).unwrap();
    let h = t.hlsl(0);
    let user = "uint bb_user(uint k) { return bb_user_data[k >> 2][k & 3]; }";
    let stride = "uint bb_stride(uint r) { return bb_strides[r >> 2][r & 3] & 0xFFFFFFu; }";
    let address = "uint bb_at(uint r, uint a) { return min(a, 0xFFFFFFE0u) + (bb_strides[r >> 2][r & 3] >> 24); }";
    let binding = "RWByteAddressBuffer r0 = ResourceDescriptorHeap[bb_index[0][0]];";
    for text in [user, stride, address, binding] {
        assert!(h.contains(text), "missing fixture binding: {text}");
    }
    assert!(h.contains("[numthreads(64, 1, 1)]"));
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("return shader test needs a device") };
    for limit in [0u32, 1, 31, 32, 33, 63, 64, 65, 128] {
        for control in [0u32, 7, 0xFFFFFFF9] {
            let mut h = h.replace(user, &format!("uint bb_user(uint k) {{ return k == 0u ? {limit}u : {control}u; }}"))
                .replace(stride, "uint bb_stride(uint r) { return 16u; }")
                .replace(address, "uint bb_at(uint r, uint a) { return a; }")
                .replace(binding, "RWByteAddressBuffer r0 = o;");
            let body = h.find("    RWByteAddressBuffer r0 = o;").unwrap();
            h.insert_str(body, "    o.Store4(bb_gidx * 16u, uint4(0xDEADBEEFu, 0xDEADBEEFu, 0xDEADBEEFu, 0xDEADBEEFu));\n    o.Store4((bb_gidx + 64u) * 16u, uint4(0xDEADBEEFu, 0xDEADBEEFu, 0xDEADBEEFu, 0xDEADBEEFu));\n");
            let h = format!("RWByteAddressBuffer o : register(u0);\n{h}");
            let values = unsafe { run(&dev, &queue, &h, 128, 1) }.expect("translated return shader executes");
            for lane in 0..64u32 {
                let selected = lane < limit;
                let first = if selected { [control, lane, limit, 1] } else { [0xDEADBEEF; 4] };
                let second = if selected && control == 0 {
                    [0xDEADBEEF; 4]
                } else {
                    [if selected { control.wrapping_add(7) } else { control }, lane, limit, 2]
                };
                assert_eq!(values[lane as usize], first, "first store, limit {limit}, control {control}, lane {lane}");
                assert_eq!(values[lane as usize + 64], second, "second store, limit {limit}, control {control}, lane {lane}");
            }
        }
    }
}

#[test]
fn translated_scalar_condition_masks_select_only_source_lane_zero() {
    let (dev, queue) = (unsafe { device() }).expect("SCC mask readback needs a device");
    for wave32 in [false, true] {
        let words = [
            0xBF00_8004u32,
            if wave32 { 0x8716_FD7E } else { 0x8796_FD7E },
            0xD501_0002, (22 << 18) | (129 << 9) | 128,
            0xBF81_0000,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let code = bb_shader::decode::decode(&bytes).unwrap();
        let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1, [64, 1, 1], wave32, false).unwrap();
        let user = "uint bb_user(uint k) { return bb_user_data[k >> 2][k & 3]; }";
        for value in [0u32, 1] {
            let h = t.hlsl(0);
            assert!(h.contains(user));
            let h = h.replace(user, &format!("uint bb_user(uint k) {{ return {value}u; }}"));
            let end = h.rfind('}').unwrap();
            let h = format!("RWByteAddressBuffer o : register(u0);\n{}o.Store4(bb_gidx * 16u, uint4(v2, 0u, 0u, 0u));\n}}", &h[..end]);
            let values = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated SCC mask executes");
            let width = if wave32 { 32 } else { 64 };
            for (lane, result) in values.iter().enumerate() {
                assert_eq!(result[0], u32::from(value == 0 && lane % width == 0), "wave32={wave32}, source={value}, lane={lane}");
            }
        }
    }
}

#[test]
fn translated_scalar_mask_joins_preserve_lane_bits() {
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("mask join test needs a device") };
    for wave32 in [false, true] {
        let words = [
            0x7e0602a0u32, 0xbf008004, 0xbf840003,
            0x7d820700, if wave32 { 0xbe8a036a } else { 0xbe8a046a }, 0xbf820002,
            0x850a0505, 0x850b0606, 0xd5010002, (10 << 18) | (129 << 9) | 128, 0xbf810000,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let code = bb_shader::decode::decode(&bytes).unwrap();
        let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
        let h = t.hlsl(0);
        let user = "uint bb_user(uint k) { return bb_user_data[k >> 2][k & 3]; }";
        assert!(h.contains(user));
        for mode in [0u32, 1] {
            for (a, b) in [(0u32, 0u32), (u32::MAX, 1), (0xAAAAAAAA, 0x55555555), (0x12345678, 0x87654321)] {
                let h = h.replace(user, &format!("uint bb_user(uint k) {{ uint values[3] = {{{mode}u, {a}u, {b}u}}; return values[k]; }}"));
                let end = h.rfind('}').unwrap();
                let h = format!("RWByteAddressBuffer o : register(u0);\n{}o.Store4(bb_gidx * 16u, uint4(v2, 0u, 0u, 0u));\n}}", &h[..end]);
                let values = unsafe { run(&dev, &queue, &h, 64, 1) }.expect("translated mask joins execute");
                for (lane, value) in values.iter().enumerate() {
                    let mask = if !wave32 && lane >= 32 { b } else { a };
                    let expected = if mode == 0 { u32::from(lane < 32) } else { (mask >> (lane & 31)) & 1 };
                    assert_eq!(value[0], expected, "wave32 {wave32}, mode {mode}, inputs {a:#x}/{b:#x}, lane {lane}");
                }
            }
        }
    }
}

#[test]
fn translated_uniform_escapes_preserve_branch_paths() {
    let Some((dev, queue)) = (unsafe { device() }) else { panic!("branch path test needs a device") };
    let programs: [&[u32]; 3] = [
        &[0x7e220300, 0x7e1c0300, 0xbf018004, 0xbf840008, 0x101c230e, 0xbf018005, 0xbf840002, 0x7e1c5511, 0xbf820005, 0x101c230e, 0x101c230e, 0xbf820001, 0x7e220300, 0x101c230e, 0x101c230e, 0xbf810000],
        &[0x7e220300, 0x7e1c0300, 0xbf018004, 0xbf840004, 0x101c230e, 0xbf018005, 0xbf850004, 0xbf820005, 0x7e1c5511, 0xbf018006, 0xbf840002, 0x101c230e, 0x101c230e, 0x101c230e, 0xbf810000],
        &[0x7e220300, 0x7e1c0300, 0xbf018004, 0xbf840007, 0xbf018005, 0xbf840003, 0x101c230e, 0xbf018006, 0xbf840004, 0x7e1c5511, 0xbf820002, 0x101c230e, 0x101c230e, 0x101c230e, 0xbf810000],
    ];
    for (program, words) in programs.iter().enumerate() {
        let mut marker = 1u32;
        let words: Vec<u32> = words.iter().map(|w| {
            if matches!(*w, 0x101c230e | 0x7e1c5511) {
                let instruction = 37 << 25 | 14 << 17 | 14 << 9 | (128 + marker);
                marker <<= 1;
                instruction
            } else {
                *w
            }
        }).collect();
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let code = bb_shader::decode::decode(&bytes).unwrap();
        for wave32 in [false, true] {
            let t = bb_shader::translate::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
            let h = t.hlsl(0);
            let user = "uint bb_user(uint k) { return bb_user_data[k >> 2][k & 3]; }";
            assert!(h.contains(user));
            let mut h = h.replace(user, "static uint branch_controls;\nuint bb_user(uint k) { return (branch_controls >> k) & 1u; }");
            let body = h.find("    v0 = bb_tid.x;").unwrap();
            h.insert_str(body, "    branch_controls = bb_gid.x;\n");
            let end = h.rfind('}').unwrap();
            let h = format!("RWByteAddressBuffer o : register(u0);\n{}o.Store4((bb_gid.x * 64u + bb_gidx) * 16u, uint4(v14, scc, 0u, 0u));\n}}", &h[..end]);
            let values = unsafe { run(&dev, &queue, &h, 64, 8) }.expect("translated branch paths execute");
            for controls in 0..8u32 {
                let mut pc = 0usize;
                let mut scc = false;
                let mut trace = 0u32;
                let mut steps = 0;
                loop {
                    steps += 1;
                    assert!(steps <= code.len());
                    let i = &code[pc];
                    match i.name {
                        "S_ENDPGM" => break,
                        "S_CMP_LG_I32" => {
                            let register = i.bits(7, 0);
                            assert!((4..=6).contains(&register));
                            scc = controls & (1 << (register - 4)) != 0;
                        }
                        "V_ADD_NC_U32" => {
                            let bb_shader::decode::Operand::Int(value) = i.src(8, 0) else { panic!("branch marker must be an integer") };
                            trace += value as u32;
                        }
                        "V_MOV_B32" | "S_BRANCH" | "S_CBRANCH_SCC0" | "S_CBRANCH_SCC1" => {}
                        name => panic!("unexpected branch fixture instruction {name}"),
                    }
                    let jump = i.name == "S_BRANCH" || i.name == "S_CBRANCH_SCC0" && !scc || i.name == "S_CBRANCH_SCC1" && scc;
                    pc = if jump { ((i.at as i64 + 4 + i64::from(i.bits(15, 0) as u16 as i16) * 4) / 4) as usize } else { pc + 1 };
                }
                for lane in 0..64u32 {
                    assert_eq!(values[(controls * 64 + lane) as usize], [lane + trace, u32::from(scc), 0, 0], "program {program}, wave32 {wave32}, controls {controls}, lane {lane}");
                }
            }
        }
    }
}
