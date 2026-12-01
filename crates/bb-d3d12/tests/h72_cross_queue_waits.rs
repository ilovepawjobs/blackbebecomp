
use bb_d3d12::sched::{Op, Value, Work, piece_last_args, piece_last_groups, piece_last_indirect, piece_new, piece_op, piece_other, piece_progress_of, piece_start, report_after_ms, stall_report, start_on};
use std::time::{Duration, Instant};
use std::sync::Arc;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

fn device() -> Option<ID3D12Device> {
    let mut dev: Option<ID3D12Device> = None;
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev) }.ok()?;
    dev
}

fn queue(dev: &ID3D12Device, t: D3D12_COMMAND_LIST_TYPE) -> ID3D12CommandQueue {
    unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: t, ..Default::default() }) }.unwrap()
}

fn buffers(dev: &ID3D12Device, bytes: u64) -> (ID3D12Resource, ID3D12Resource) {
    let h = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let make = || {
        let mut r: Option<ID3D12Resource> = None;
        unsafe { dev.CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r) }.unwrap();
        r.unwrap()
    };
    (make(), make())
}

fn upload_counts(dev: &ID3D12Device, counts: [u32; 3]) -> ID3D12Resource {
    let h = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    unsafe {
        dev.CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut r).unwrap();
        let r = r.unwrap();
        let mut p: *mut std::ffi::c_void = std::ptr::null_mut();
        r.Map(0, None, Some(&mut p)).unwrap();
        std::ptr::copy_nonoverlapping(counts.as_ptr(), (p as *mut u32).add(4), 3);
        r.Unmap(0, None);
        r
    }
}

fn copy_list(dev: &ID3D12Device, t: D3D12_COMMAND_LIST_TYPE, dst: &ID3D12Resource, src: &ID3D12Resource, bytes: u64) -> Arc<bb_d3d12::sched::PcPiece> {
    unsafe {
        let a: ID3D12CommandAllocator = dev.CreateCommandAllocator(t).unwrap();
        let l: ID3D12GraphicsCommandList = dev.CreateCommandList(0, t, &a, None).unwrap();
        l.CopyBufferRegion(dst, 0, src, 0, bytes);
        l.Close().unwrap();
        Arc::new(bb_d3d12::sched::PcPiece { list: l, _allocator: a, pipelines: Vec::new(), bindings: Vec::new() })
    }
}

fn cells(n: usize) -> &'static mut [u64] {
    Box::leak(vec![0u64; n].into_boxed_slice())
}

fn read(c: &u64) -> u64 {
    unsafe { (c as *const u64).read_volatile() }
}

fn wait_until(what: &str, secs: u64, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(secs), "{what}: not done after {secs} s");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn ping_pong() {
    let t0 = Instant::now();
    let Some(dev) = device() else {
        eprintln!("no D3D12 device: skipped");
        return;
    };
    eprintln!("ping-pong: device after {:?}, removed reason {:?}", t0.elapsed(), unsafe { dev.GetDeviceRemovedReason() });
    let (qa, qb) = (queue(&dev, D3D12_COMMAND_LIST_TYPE_DIRECT), queue(&dev, D3D12_COMMAND_LIST_TYPE_COMPUTE));
    let (wa, wb) = (start_on("test direct", qa, &dev), start_on("test compute", qb, &dev));
    const MB: u64 = 1 << 20;
    let (x, y) = buffers(&dev, 16 * MB);
    let la = copy_list(&dev, D3D12_COMMAND_LIST_TYPE_DIRECT, &y, &x, 16 * MB);
    let lb = copy_list(&dev, D3D12_COMMAND_LIST_TYPE_COMPUTE, &x, &y, 16 * MB);
    let c = cells(3);
    let (l0, l1, done) = (&c[0] as *const u64 as u64, &c[1] as *const u64 as u64, &c[2] as *const u64 as u64);
    let t = Instant::now();
    const FRAMES: u64 = 300;
    for n in 1..=FRAMES {
        wb.send(Work::Ops(vec![Op::Wait { address: l0, func: 7, reference: n, mask: u64::MAX, bytes: 8, flags: 0 }, Op::Pc(lb.clone()), Op::Write { address: l1, value: Value::Plain(n), bytes: 8, flags: 0, confirm: false }]));
        wa.send(Work::Ops(vec![
            Op::Pc(la.clone()),
            Op::Write { address: l0, value: Value::Plain(n), bytes: 8, flags: 0, confirm: false },
            Op::Wait { address: l1, func: 7, reference: n, mask: u64::MAX, bytes: 8, flags: 0 },
            Op::Write { address: done, value: Value::Plain(n), bytes: 8, flags: 0, confirm: false },
        ]));
    }
    wait_until("ping-pong of 300 frames", 60, || read(&c[2]) == FRAMES);
    eprintln!("ping-pong: {FRAMES} frames of cross-queue waits in {:.0} ms; L0 {} L1 {}", t.elapsed().as_secs_f64() * 1000.0, read(&c[0]), read(&c[1]));
    assert_eq!((read(&c[0]), read(&c[1])), (FRAMES, FRAMES));
    std::mem::forget((wa, wb));
}

#[test]
fn hung_writer_is_named() {
    let Some(dev) = device() else {
        eprintln!("no D3D12 device: skipped");
        return;
    };
    report_after_ms(300);
    let (qa, qb) = (queue(&dev, D3D12_COMMAND_LIST_TYPE_DIRECT), queue(&dev, D3D12_COMMAND_LIST_TYPE_COMPUTE));
    let (wa, wb) = (start_on("held writer", qa, &dev), start_on("waiter", qb, &dev));
    let hold: ID3D12Fence = unsafe { dev.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    let (x, y) = buffers(&dev, 1 << 20);
    let la = copy_list(&dev, D3D12_COMMAND_LIST_TYPE_DIRECT, &y, &x, 1 << 20);
    let raw = windows::core::Interface::as_raw(&la.list) as usize;
    piece_new(raw);
    piece_other(raw, "buffer copy from the ring (bytes)", 4096);
    piece_op(raw, true, 0x1111);
    piece_last_groups(raw, 8, 4, 1);
    piece_op(raw, true, 0x1111);
    piece_last_groups(raw, 8, 4, 1);
    piece_op(raw, true, 0x1234);
    piece_last_indirect(raw);
    let args = upload_counts(&dev, [70_000, 2, 3]);
    piece_last_args(raw, &args, 16, 0x818e919e0, true);
    let c = cells(2);
    let (label, after) = (&c[0] as *const u64 as u64, &c[1] as *const u64 as u64);
    c[0] = 0x8b0;
    wa.send(Work::WaitFence(hold.clone(), 1));
    wa.send(Work::Ops(vec![Op::Pc(la.clone()), Op::Write { address: label, value: Value::Plain(0x8b1), bytes: 8, flags: 0, confirm: false }]));
    wb.send(Work::Ops(vec![Op::Wait { address: label, func: 7, reference: 0x8b1, mask: u64::MAX, bytes: 8, flags: 0 }, Op::Write { address: after, value: Value::Plain(1), bytes: 8, flags: 0, confirm: false }]));
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!((read(&c[0]), read(&c[1])), (0x8b0, 0), "nothing may complete while the writer's GPU work is held");
    let report = stall_report(label);
    for l in &report {
        eprintln!("report: {l}");
    }
    let writer = format!("a write of 0x8b1 to {label:#x} is pending on queue held writer");
    assert!(report.iter().any(|l| l.starts_with(&writer)), "the pending write and its queue are named");
    let held = report.iter().find(|l| l.starts_with("queue held writer")).expect("a line for the writer's queue");
    assert!(held.contains("completer waiting") && held.contains("its GPU waits for PC fence"), "the writer's queue: completer waiting for its GPU, which waits for a fence: {held}");
    assert!(held.contains("1 PC pieces not finished; piece 1 "), "the unfinished piece: {held}");
    assert!(held.contains(&format!("{raw:#x} submitted ")), "the unfinished piece by its pointer: {held}");
    assert!(
        held.contains("s ago: buffer copy from the ring (bytes) 4096, dispatch 0x1111 (8 x 4 x 1 groups) x2, indirect dispatch 0x1234 (args at title va 0x818e919e0, GPU-written buffer: 70000 x 2 x 3 groups now; the PC takes 65,535 per dimension)"),
        "the unfinished piece's work in order, repeats folded, group counts direct and read back: {held}"
    );
    let probe = report.last().unwrap();
    assert!(probe.starts_with("a new PC queue of each type given a 256-byte copy and a fence signal: direct ") && !probe.contains("not done"), "the engines still run new work while one queue is held: {probe}");
    let waiter = report.iter().find(|l| l.starts_with("queue waiter")).expect("a line for the waiting queue");
    assert!(waiter.contains(&format!("memory wait at {label:#x}")) && waiter.contains("value now 0x8b0"), "the waiting queue: {waiter}");
    unsafe { hold.Signal(1) }.unwrap();
    wait_until("the held writer released", 10, || read(&c[1]) == 1);
    assert_eq!(read(&c[0]), 0x8b1);
    let after_report = stall_report(label);
    assert!(after_report[0].contains("the last one stored 0x8b1 from queue held writer"), "{}", after_report[0]);
    report_after_ms(5000);
    std::mem::forget((wa, wb));
}

#[test]
fn pieces_before_a_wait_are_seen_finished() {
    let Some(dev) = device() else {
        eprintln!("no D3D12 device: skipped");
        return;
    };
    let q = queue(&dev, D3D12_COMMAND_LIST_TYPE_COMPUTE);
    let w = start_on("finished before wait", q, &dev);
    let (x, y) = buffers(&dev, 1 << 20);
    let l = copy_list(&dev, D3D12_COMMAND_LIST_TYPE_COMPUTE, &y, &x, 1 << 20);
    let c = cells(1);
    let cell = &c[0] as *const u64 as u64;
    w.send(Work::Ops(vec![Op::Pc(l.clone()), Op::Wait { address: cell, func: 7, reference: 1, mask: u64::MAX, bytes: 8, flags: 0 }]));
    std::thread::sleep(Duration::from_millis(500));
    let report = stall_report(cell);
    let line = report.iter().find(|l| l.starts_with("queue finished before wait")).expect("a line for the queue");
    eprintln!("{line}");
    assert!(line.contains("worker in a memory wait") && !line.contains("not finished"), "the piece before the wait is done: {line}");
    unsafe { (cell as *mut u64).write_volatile(1) };
    std::thread::sleep(Duration::from_millis(200));
    let removed = unsafe { dev.GetDeviceRemovedReason() };
    assert!(removed.is_ok(), "device removed: {removed:?}");
    std::mem::forget((x, y, l, w));
}

#[test]
fn progress_marks_say_where_the_gpu_is() {
    let Some(dev) = device() else {
        eprintln!("no D3D12 device: skipped");
        return;
    };
    report_after_ms(5000);
    let q = queue(&dev, D3D12_COMMAND_LIST_TYPE_COMPUTE);
    let w = start_on("marked", q, &dev);
    let hold: ID3D12Fence = unsafe { dev.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    let (x, y) = buffers(&dev, 1 << 20);
    let (l, raw) = unsafe {
        let a: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).unwrap();
        let l: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &a, None).unwrap();
        piece_start(&l);
        let raw = windows::core::Interface::as_raw(&l) as usize;
        l.CopyBufferRegion(&y, 0, &x, 0, 1 << 20);
        piece_other(raw, "buffer copy from the ring (bytes)", 1 << 20);
        l.CopyBufferRegion(&x, 0, &y, 0, 1 << 20);
        piece_other(raw, "buffer copy from the ring (bytes)", 1 << 20);
        l.Close().unwrap();
        (Arc::new(bb_d3d12::sched::PcPiece { list: l, _allocator: a, pipelines: Vec::new(), bindings: Vec::new() }), raw)
    };
    let c = cells(1);
    let cell = &c[0] as *const u64 as u64;
    w.send(Work::WaitFence(hold.clone(), 1));
    w.send(Work::Ops(vec![Op::Pc(l.clone()), Op::Write { address: cell, value: Value::Plain(1), bytes: 8, flags: 0, confirm: false }]));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(piece_progress_of(raw), Some(0), "held behind the fence wait: not started");
    let report = stall_report(cell);
    let line = report.iter().find(|l| l.starts_with("queue marked")).expect("a line for the queue");
    eprintln!("{line}");
    assert!(line.contains("[GPU has not started it] buffer copy from the ring (bytes) 1048576 x2"), "{line}");
    unsafe { hold.Signal(1) }.unwrap();
    wait_until("the marked piece done", 10, || read(&c[0]) == 1);
    assert_eq!(piece_progress_of(raw), Some(0x8000_0002), "both operations' marks written");
    std::mem::forget((x, y, l, w));
}
