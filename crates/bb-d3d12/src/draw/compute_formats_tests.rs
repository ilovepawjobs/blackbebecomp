use super::*;

fn shader() -> Translation {
    let words = [
        0xBE8A_0304u32, 0xBE8B_0380,
        0xF408_0F05, 0xFA00_0000,
        0xF408_1005, 0xFA00_0020,
        0xBF8C_C07F,
        0x7E00_0280,
        0xE00C_2000, 0x800F_0100,
        0xBF8C_0F70,
        0xE078_2000, 0x8010_0100,
        0xBF81_0000,
    ];
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let code = bb_shader::decode::decode(&bytes).unwrap();
    translate::translate_compute_wave(&code, 8 << 1, [1, 1, 1], true, false).unwrap_or_else(|e| panic!("{}", e.0))
}

fn program() -> ComputeProgram {
    ComputeProgram { dxil: Vec::new(), source: None, phase: "native", native: Mutex::new(ComputeNative::Idle), continuations: Mutex::new(Vec::new()) }
}

#[test]
fn static_formats_keep_dynamic_bindings_and_stride_bits_separate() {
    let mut t = shader();
    assert_eq!(t.format_bindings(), [0]);
    let h = t.specialize_formats(&[(0, 57)]).unwrap();
    assert!(h.contains("bb_typed(r0,") && h.contains(", 57u)"));
    assert!(!h.contains("bb_stride(0) >> 16"));
    assert!(h.contains("bb_stride(0) & 0xFFFFu"));
    assert!(t.specialize_formats(&[(0, 0)]).unwrap().contains(", 0u)"));
    for bad in [vec![], vec![(1, 57)], vec![(0, 39)], vec![(0, 57), (0, 57)]] {
        assert!(t.specialize_formats(&bad).is_err());
    }
    t.resources.push(Resource::TableTyped { user: 0, offset: 64, index: Some((translate::Src::Run(0), 1)) });
    assert_eq!(t.format_bindings(), [0]);
    assert!(t.specialize_formats(&[(0, 57), (2, 42)]).is_err());
    let p = ComputePipeline { t, generic: None, variants: Mutex::new(ComputeVariants::default()) };
    let mut words = vec![0u32; 16];
    words[4] = 0x0C00_0000 | (57 << 16) | 2;
    let a = p.program(0, &words).unwrap();
    words[4] = 0x0800_0000 | (57 << 16) | 512;
    let b = p.program(0, &words).unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    words[4] = 42 << 16 | 4;
    assert!(!Arc::ptr_eq(&a, &p.program(0, &words).unwrap()));
    assert!(p.program(0, &[]).is_err());
}

#[test]
fn format_variants_deduplicate_concurrent_requests_and_bound_retention() {
    use std::sync::{Barrier, atomic::AtomicUsize};
    let cache = Arc::new(Mutex::new(ComputeVariants::default()));
    let barrier = Arc::new(Barrier::new(8));
    let made = Arc::new(AtomicUsize::new(0));
    let threads: Vec<_> = (0..8).map(|_| {
        let (cache, barrier, made) = (cache.clone(), barrier.clone(), made.clone());
        std::thread::spawn(move || {
            barrier.wait();
            cache.lock().unwrap().get(vec![(0, 42)], || { made.fetch_add(1, Relaxed); program() })
        })
    }).collect();
    let programs: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(made.load(Relaxed), 1);
    assert!(programs.iter().all(|p| Arc::ptr_eq(p, &programs[0])));
    let mut cache = cache.lock().unwrap();
    for f in 0..7 { cache.get(vec![(0, f)], program); }
    let a = cache.get(vec![(0, 57)], program);
    let b = cache.get(vec![(0, 57)], || panic!("transient variant was duplicated"));
    assert!(Arc::ptr_eq(&a, &b));
    assert_eq!(cache.resident.len(), 8);
    assert_eq!(cache.transient.len(), 1);
    let owner = Arc::downgrade(&a);
    drop((a, b));
    assert!(owner.upgrade().is_none());
    cache.get(vec![(0, 42)], || panic!("resident variant was duplicated"));
    assert!(cache.transient.is_empty());
}

#[test]
#[ignore]
fn typed_read_preparation_uses_the_bound_descriptor_kind() {
    assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, crate::S_OK);
    let device = crate::device::device().unwrap();
    let range = D3D12_DESCRIPTOR_RANGE1 { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV, NumDescriptors: 1, BaseShaderRegister: 0, RegisterSpace: 0, Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE, OffsetInDescriptorsFromTableStart: 0 };
    let parameter = D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: &range } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL };
    let root_desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC { Version: D3D_ROOT_SIGNATURE_VERSION_1_1, Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: &parameter, ..Default::default() } } };
    let mut blob = None;
    unsafe { D3D12SerializeVersionedRootSignature(&root_desc, &mut blob, None) }.unwrap();
    let blob = blob.unwrap();
    let mut root = std::ptr::null_mut();
    assert_eq!(unsafe { crate::rootsig::create_root_signature(device, 0, blob.GetBufferPointer().cast(), blob.GetBufferSize(), &crate::slots::IID_D3D12_ROOT_SIGNATURE, &mut root) }, crate::S_OK);
    let heap = crate::device::HeapProperties { heap_type: 1, cpu_page_property: 0, memory_pool_preference: 0, creation_node_mask: 1, visible_node_mask: 1 };
    let desc = crate::resource::ResourceDesc { dimension: 1, alignment: 0, width: 256, height: 1, depth_or_array_size: 1, mip_levels: 1, format: 0, sample_count: 1, sample_quality: 0, layout: 1, flags: 4 };
    let mut resource = std::ptr::null_mut();
    assert_eq!(unsafe { crate::resource::create_committed_resource(device, &heap, 0, &desc, 0, std::ptr::null(), &crate::slots::IID_D3D12_RESOURCE, &mut resource) }, crate::S_OK);
    let view = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R16G16B16A16_UINT, ViewDimension: D3D12_UAV_DIMENSION_BUFFER, Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 2, NumElements: 16, ..Default::default() } } };
    let mut slot = [0u64; 4];
    unsafe { crate::descriptors::create_unordered_access_view(device, resource.cast(), std::ptr::null_mut(), &view, slot.as_mut_ptr() as u64) };
    let (kind, number) = unsafe { crate::descriptors::read_record(slot.as_ptr() as u64) }.unwrap();
    assert_eq!(kind, crate::descriptors::KIND_UAV);
    assert!(crate::descriptors::buffer_view(number).is_none());
    assert_eq!(crate::descriptors::uav_buffer_view(number), Some((16, 128)));
    let t = shader();
    assert!(matches!(t.resources[0], Resource::TableTyped { user: 0, offset: 0, index: None }));
    let pipeline = ComputePipeline { t, generic: None, variants: Mutex::new(ComputeVariants::default()) };
    let state = DrawState { root_signature: root as usize, root: vec![RootArg::Table(slot.as_ptr() as u64)], ..Default::default() };
    assert_eq!(pipeline.pending_formats(&state), Some(vec![(0, 12)]));
    let mut words = [0u32; 8];
    words[4] = 12 << 16 | 8;
    let program = pipeline.program(0, &words).unwrap();
    assert!(program.source.as_ref().unwrap().contains(", 12u)"));
    *program.native.lock().unwrap() = ComputeNative::Finished(Err("fixture refusal".into()));
    assert_eq!(pipeline.pending_formats(&state), None);
    unsafe {
        crate::object::unkeep(resource.cast());
        crate::object::unkeep(root.cast());
    }
}

#[test]
#[ignore]
fn format_variants_write_exact_values_and_survive_source_release() {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC};
    use std::sync::{Barrier, mpsc};
    assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, crate::S_OK);
    let device = crate::device::device().unwrap();
    let dev = unsafe { &crate::device::state(device).pc };
    let desc = crate::pso::ComputeDesc {
        root_signature: std::ptr::null_mut(), cs: crate::pso::Bytecode { code: std::ptr::null(), length: 0 }, node_mask: 0,
        cached: crate::pso::Bytecode { code: std::ptr::null(), length: 0 }, flags: 0,
    };
    let mut source = std::ptr::null_mut();
    assert_eq!(unsafe { crate::pso::create_compute_pipeline_state(std::ptr::null_mut(), &desc, &crate::slots::IID_D3D12_PIPELINE_STATE, &mut source) }, crate::S_OK);
    let source = source as usize;
    let t = shader();
    let p = Arc::new(ComputePipeline { generic: None, t, variants: Mutex::new(ComputeVariants::default()) });
    let buffer = |heap_type, state, flags| {
        let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() };
        let mut resource: Option<ID3D12Resource> = None;
        unsafe { dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut resource) }.unwrap();
        resource.unwrap()
    };
    let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE);
    let mut cpu = std::ptr::null_mut();
    unsafe {
        upload.Map(0, None, Some(&mut cpu)).unwrap();
        cpu.cast::<u32>().write(0x3C00_4081);
        upload.Unmap(0, None);
    }
    let heap: ID3D12DescriptorHeap = unsafe { dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 4, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..Default::default() }) }.unwrap();
    let step = unsafe { dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) } as usize;
    let handle = |n: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: unsafe { heap.GetCPUDescriptorHandleForHeapStart().ptr } + n * step };
    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_SRV_DIMENSION_BUFFER, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { NumElements: 64, Flags: D3D12_BUFFER_SRV_FLAG_RAW, ..Default::default() } } };
    unsafe { dev.CreateShaderResourceView(&upload, Some(&srv), handle(0)) };
    let root = compute_root().unwrap();
    let mut ops = Vec::new();
    let mut retained = Vec::new();
    let mut readbacks = Vec::new();
    for (n, format, expected) in [(0usize, 42u32, 0x3C00_4081), (1, 57, 0x4081), (2, 62, 0x81)] {
        if n == 2 {
            let mut cache = p.variants.lock().unwrap();
            for f in 0..6 { cache.get(vec![(0, f)], program); }
            assert_eq!(cache.resident.len(), 8);
        }
        let output = buffer(D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER, Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { NumElements: 64, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() } } };
        unsafe { dev.CreateUnorderedAccessView(&output, None, Some(&uav), handle(n + 1)) };
        let mut words = [0u32; 16];
        words[1] = n as u32 + 1;
        words[4] = format << 16 | 4;
        let program = p.program(source, &words).unwrap();
        let owner = Arc::downgrade(&program);
        let native = if n == 0 {
            let barrier = Arc::new(Barrier::new(4));
            let before = PC_MADE_ASYNC.load(Relaxed);
            let threads: Vec<_> = (0..4).map(|_| {
                let (p, barrier) = (program.clone(), barrier.clone());
                std::thread::spawn(move || { barrier.wait(); ComputeProgram::ready(source, &p).unwrap() })
            }).collect();
            let all: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
            assert!(all.iter().all(|v| v.as_raw() == all[0].as_raw()));
            assert_eq!(PC_MADE_ASYNC.load(Relaxed), before + 1);
            all[0].clone()
        } else { ComputeProgram::ready(source, &program).unwrap() };
        let constants = pc().unwrap().constants(&words);
        let desc = crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        let (recorded, _) = crate::list::record_indirect(desc, 0, DrawState::default(), |list| {
            crate::list::record_pipeline(unsafe { crate::list::state(list) }, &native, |l| unsafe {
                l.SetDescriptorHeaps(&[Some(heap.clone())]);
                l.SetComputeRootSignature(root);
                l.SetComputeRootConstantBufferView(0, constants);
                l.SetPipelineState(&native);
                l.Dispatch(1, 1, 1);
                l.ResourceBarrier(&[crate::present::barrier(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                l.CopyBufferRegion(&readback, 0, &output, 0, 16);
            }).unwrap();
        }).unwrap();
        assert!(recorded.iter().any(|op| matches!(op, crate::sched::Op::Pc(piece) if piece.pipelines.len() == 1)));
        ops.extend(recorded);
        drop((native, program));
        if n == 2 { assert!(owner.upgrade().is_none()); }
        retained.push(output);
        readbacks.push((readback, expected));
    }
    drop(p);
    unsafe { crate::object::unkeep(source as *mut Header) };
    let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
    let worker = crate::sched::start_on("format-variant-test", queue, dev);
    worker.send(crate::sched::Work::Ops(ops));
    let (done, completion) = mpsc::channel();
    worker.send(crate::sched::Work::Then(Box::new(move || { done.send(()).unwrap(); })));
    completion.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    for (readback, expected) in &readbacks {
        let mut cpu = std::ptr::null_mut();
        unsafe {
            readback.Map(0, None, Some(&mut cpu)).unwrap();
            assert_eq!(std::slice::from_raw_parts(cpu.cast::<u32>(), 4), [*expected, 0, 0, 1]);
            readback.Unmap(0, None);
        }
    }
}
