use super::*;
use std::sync::{Barrier, mpsc};
use std::time::{Duration, Instant};

fn pending() -> ComputeProgram {
    ComputeProgram { dxil: Vec::new(), source: None, phase: "native", native: Mutex::new(ComputeNative::Building), continuations: Mutex::new(Vec::new()) }
}

#[test]
fn native_completion_racing_registration_notifies_each_recording_once() {
    let program = Arc::new(pending());
    let barrier = Arc::new(Barrier::new(9));
    let (send, receive) = mpsc::channel();
    let threads: Vec<_> = (0..8).map(|k| {
        let (program, barrier, send) = (program.clone(), barrier.clone(), send.clone());
        std::thread::spawn(move || {
            barrier.wait();
            ComputeProgram::record(0, &program, Box::new(move |result| { assert!(result.is_err()); send.send(k).unwrap(); }));
        })
    }).collect();
    barrier.wait();
    program.publish(Err("fixture refusal".into()));
    for thread in threads { thread.join().unwrap(); }
    drop(send);
    let mut got: Vec<_> = receive.try_iter().collect();
    got.sort_unstable();
    assert_eq!(got, (0..8).collect::<Vec<_>>());
    assert!(program.continuations.lock().unwrap().is_empty());
}

fn source() -> usize {
    let desc = crate::pso::ComputeDesc {
        root_signature: std::ptr::null_mut(), cs: crate::pso::Bytecode { code: std::ptr::null(), length: 0 }, node_mask: 0,
        cached: crate::pso::Bytecode { code: std::ptr::null(), length: 0 }, flags: 0,
    };
    let mut out = std::ptr::null_mut();
    assert_eq!(unsafe { crate::pso::create_compute_pipeline_state(std::ptr::null_mut(), &desc, &crate::slots::IID_D3D12_PIPELINE_STATE, &mut out) }, crate::S_OK);
    out as usize
}

fn allocator(device: *mut Header) -> *mut Header {
    let mut out = std::ptr::null_mut();
    assert_eq!(unsafe { crate::allocator::create_command_allocator(device, 0, &crate::slots::IID_D3D12_COMMAND_ALLOCATOR, &mut out) }, crate::S_OK);
    out.cast()
}

fn close(list: *mut Header) {
    let index = crate::slots::D3D12_GRAPHICS_COMMAND_LIST8.iter().position(|name| *name == "Close").unwrap();
    let call: unsafe extern "system" fn(*mut Header) -> crate::HRESULT = unsafe { std::mem::transmute((*list).table.add(index).read()) };
    assert_eq!(unsafe { call(list) }, crate::S_OK);
}

fn reset(list: *mut Header, allocator: *mut Header) {
    let index = crate::slots::D3D12_GRAPHICS_COMMAND_LIST8.iter().position(|name| *name == "Reset").unwrap();
    let call: unsafe extern "system" fn(*mut Header, *mut Header, *mut Header) -> crate::HRESULT = unsafe { std::mem::transmute((*list).table.add(index).read()) };
    assert_eq!(unsafe { call(list, allocator, std::ptr::null_mut()) }, crate::S_OK);
}

fn wait(what: &str, check: impl Fn() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < Duration::from_secs(10), "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore]
fn deferred_dispatch_survives_reset_and_preserves_queue_order() {
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC};
    crate::dxc::WAIT_FULLY.with(|w| w.set(true));
    assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, crate::S_OK);
    let device = crate::device::device().unwrap();
    let dev = unsafe { &crate::device::state(device).pc };
    let buffer = |heap_type, state, flags| {
        let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() };
        let mut resource: Option<ID3D12Resource> = None;
        unsafe { dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut resource) }.unwrap();
        resource.unwrap()
    };
    let output = buffer(D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
    let hlsl = "cbuffer C : register(b0, space99) { uint4 bindings; }; [numthreads(1,1,1)] void main() { ByteAddressBuffer a = ResourceDescriptorHeap[bindings.x]; RWByteAddressBuffer b = ResourceDescriptorHeap[bindings.y]; b.Store(0u, a.Load(0u) + bindings.z); }";
    let program = Arc::new(ComputeProgram { dxil: crate::dxc::compile(hlsl, "cs_6_6").unwrap(), ..pending() });
    let native = program.create().unwrap();
    let source = source();
    let original = allocator(device);
    let replacement = allocator(device);
    let desc = crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
    let mut out = std::ptr::null_mut();
    assert_eq!(unsafe { crate::list::create_command_list_x(device, &desc, original, std::ptr::null_mut(), &crate::slots::IID_D3D12_GRAPHICS_COMMAND_LIST, &mut out) }, crate::S_OK);
    let list = out.cast::<Header>();
    let state = unsafe { crate::list::state(list) };
    let mut markers = Box::new([0u64; 3]);
    let (prior, later, independent) = (markers.as_mut_ptr() as u64, unsafe { markers.as_mut_ptr().add(1) } as u64, unsafe { markers.as_mut_ptr().add(2) } as u64);
    let write = |address, value| crate::sched::Op::Write { address, value: crate::sched::Value::Plain(value), bytes: 8, flags: 0, confirm: false };
    crate::list::push(list, write(prior, 1));
    let code = bb_shader::decode::decode(&0xBF810000u32.to_le_bytes()).unwrap();
    let mut translation = translate::translate_compute(&code, 0, [1, 1, 1]).unwrap();
    translation.resources = vec![Resource::RootBuffer { user: 0 }, Resource::RootRwBuffer { user: 2 }];
    let mut input = Box::new([0u32; 64]);
    input[0] = 11;
    let pc = pc().unwrap();
    let capture = compute_bindings::Capture::start(state, &translation).unwrap();
    let (src, _) = pc.buffer_read(state, input.as_ptr() as u64, 16).unwrap();
    let (dst, _) = pc.raw_view_of(&output, 0, 16, true).unwrap();
    let mut words = [src, dst, 9, 0];
    let bindings = capture.finish(&mut words).unwrap();
    let owner = Arc::downgrade(&bindings);
    let start = Instant::now();
    compute_deferred::Recording::new(0, source).unwrap().enqueue(state, &program, bindings, vec![output.clone()], [1, 1, 1], "retained fixture".into()).unwrap();
    assert!(start.elapsed() < Duration::from_secs(1), "recording waited on the pending native program");
    crate::list::with_current(state, |command| unsafe {
        command.ResourceBarrier(&[crate::present::barrier(&output, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        command.CopyBufferRegion(&readback, 0, &output, 0, 4);
    }).unwrap();
    crate::list::push(list, write(later, 2));
    close(list);
    let ops = state.rec.lock().unwrap().ops.clone();
    assert_eq!(ops.iter().filter(|op| matches!(op, crate::sched::Op::Deferred(_))).count(), 1);
    input[0] = 77;
    words[2] = 900;
    let null = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_SRV_DIMENSION_BUFFER, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { NumElements: 4, Flags: D3D12_BUFFER_SRV_FLAG_RAW, ..Default::default() } } };
    unsafe { dev.CreateShaderResourceView(None, Some(&null), pc.view_handle(src)) };
    reset(list, replacement);
    unsafe {
        crate::object::unkeep(list);
        crate::object::unkeep(original);
        crate::object::unkeep(replacement);
        crate::object::unkeep(source as *mut Header);
    }
    let queue = || unsafe { dev.CreateCommandQueue::<ID3D12CommandQueue>(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
    let worker = crate::sched::start_on("deferred-order", queue(), dev);
    let other = crate::sched::start_on("deferred-independent", queue(), dev);
    worker.send(crate::sched::Work::Ops(ops));
    other.send(crate::sched::Work::Ops(vec![write(independent, 3)]));
    let load = |address: u64| unsafe { (address as *const u64).read_volatile() };
    wait("prior GPU work did not pass the retained compile", || load(prior) == 1);
    wait("an independent queue was blocked by the compile", || load(independent) == 3);
    assert_eq!(load(later), 0);
    assert!(owner.upgrade().is_some());
    program.publish(Ok(native));
    drop(program);
    let (done, completion) = mpsc::channel();
    worker.send(crate::sched::Work::Then(Box::new(move || { done.send(()).unwrap(); })));
    completion.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(load(later), 2);
    assert!(owner.upgrade().is_none());
    let mut cpu = std::ptr::null_mut();
    unsafe {
        readback.Map(0, None, Some(&mut cpu)).unwrap();
        assert_eq!(cpu.cast::<u32>().read(), if std::env::var_os("BLACKBEBE_REFRESH").is_some() { 86 } else { 20 });
        readback.Unmap(0, None);
    }
    let failed = Arc::new(crate::sched::DeferredPiece::default());
    assert!(failed.publish(Err("fixture native refusal".into())));
    assert!(!failed.publish(Err("duplicate refusal".into())));
    let stopped = crate::sched::start_on("deferred-failed", queue(), dev);
    stopped.send(crate::sched::Work::Ops(vec![crate::sched::Op::Deferred(failed), write(later, 99)]));
    let (never, canceled) = mpsc::channel();
    stopped.send(crate::sched::Work::Then(Box::new(move || { never.send(()).unwrap(); })));
    assert!(canceled.recv_timeout(Duration::from_secs(10)).is_err());
    assert_eq!(load(later), 2, "failed work published a later queue operation");
}
