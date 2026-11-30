
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_COPY,
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_RANGE,
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK,
    D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE_COPY_QUEUE_TIMESTAMP, D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
    D3D12_QUERY_TYPE_TIMESTAMP, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
    ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12QueryHeap, ID3D12Resource,
};
use windows::core::Interface;

#[derive(Clone, Copy, Debug)]
pub enum Value {
    Plain(u64),
    GpuTimestamp,
    SystemTimestamp,
}

#[derive(Clone)]
pub enum Op {
    Pc(ID3D12GraphicsCommandList),
    Indirect(std::sync::Arc<crate::indirect::Call>),
    Write { address: u64, value: Value, bytes: u8, flags: u32, confirm: bool },
    Wait { address: u64, func: u32, reference: u64, mask: u64, bytes: u8, flags: u32 },
    Refresh(Vec<(u64, u64, usize)>),
    Copy { dst: u64, src: u64, bytes: u64 },
    ReadBack { from: windows::Win32::Graphics::Direct3D12::ID3D12Resource, bytes: u64, dst: u64 },
}

unsafe impl Send for Op {}

pub enum Work {
    Ops(Vec<Op>),
    Signal(usize, u64),
    WaitFence(ID3D12Fence, u64),
    Then(Box<dyn FnOnce() + Send>),
}

unsafe impl Send for Work {}

pub struct Worker {
    sender: Mutex<mpsc::Sender<Work>>,
}

impl Worker {
    pub fn send(&self, w: Work) {
        let _ = self.sender.lock().unwrap().send(w);
    }
}

pub fn compare(func: u32, value: u64, reference: u64) -> bool {
    match func {
        1 => false,
        2 => value < reference,
        3 => value == reference,
        4 => value <= reference,
        5 => value > reference,
        6 => value != reference,
        7 => value >= reference,
        _ => true,
    }
}

pub fn start(name: &str, queue: ID3D12CommandQueue) -> Arc<Worker> {
    let (sender, receiver) = mpsc::channel::<Work>();
    let q = queue.clone();
    std::thread::Builder::new().name(format!("blackbebe queue {name}")).spawn(move || run(q, receiver)).expect("a queue worker thread");
    Arc::new(Worker { sender: Mutex::new(sender) })
}

enum DoneValue {
    Plain(u64),
    GpuTimestamp { buffer: ID3D12Resource, offset: u64 },
    GpuTimestampFallback,
    SystemTimestamp,
}

enum Done {
    Write { address: u64, value: DoneValue, bytes: u8, release: Option<mpsc::Sender<()>> },
    Signal(usize, u64),
    ReadBack { from: windows::Win32::Graphics::Direct3D12::ID3D12Resource, bytes: u64, dst: u64 },
    Mark(mpsc::Sender<()>),
}

unsafe impl Send for Done {}

const TIMESTAMP_SLOTS: usize = 64;

struct TimestampSlot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    release: Option<mpsc::Receiver<()>>,
}

struct TimestampRing {
    heap: ID3D12QueryHeap,
    buffer: ID3D12Resource,
    slots: Vec<TimestampSlot>,
    next: usize,
}

impl TimestampRing {
    fn new(queue: &ID3D12CommandQueue) -> Result<Self, String> {
        let queue_type = unsafe { queue.GetDesc() }.Type;
        let heap_type = if queue_type == D3D12_COMMAND_LIST_TYPE_COPY {
            D3D12_QUERY_HEAP_TYPE_COPY_QUEUE_TIMESTAMP
        } else if queue_type == D3D12_COMMAND_LIST_TYPE_DIRECT || queue_type == D3D12_COMMAND_LIST_TYPE_COMPUTE {
            D3D12_QUERY_HEAP_TYPE_TIMESTAMP
        } else {
            return Err(format!("queue type {} does not support timestamp queries", queue_type.0));
        };
        let device = crate::device::device().ok_or("no D3D12 device for timestamp queries")?;
        let pc = unsafe { &crate::device::state(device).pc };
        let query_desc = D3D12_QUERY_HEAP_DESC { Type: heap_type, Count: TIMESTAMP_SLOTS as u32, NodeMask: 0 };
        let mut heap: Option<ID3D12QueryHeap> = None;
        unsafe { pc.CreateQueryHeap(&query_desc, &mut heap) }.map_err(|e| format!("CreateQueryHeap for GPU timestamps: {e}"))?;
        let heap = heap.ok_or("CreateQueryHeap returned no timestamp heap")?;
        let buffer_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: (TIMESTAMP_SLOTS * std::mem::size_of::<u64>()) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        unsafe {
            pc.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &buffer_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        }.map_err(|e| format!("CreateCommittedResource for GPU timestamps: {e}"))?;
        let buffer = buffer.ok_or("CreateCommittedResource returned no timestamp buffer")?;
        let mut slots = Vec::with_capacity(TIMESTAMP_SLOTS);
        for _ in 0..TIMESTAMP_SLOTS {
            let allocator: ID3D12CommandAllocator = unsafe { pc.CreateCommandAllocator(queue_type) }
                .map_err(|e| format!("CreateCommandAllocator for GPU timestamps: {e}"))?;
            let list: ID3D12GraphicsCommandList = unsafe { pc.CreateCommandList(0, queue_type, &allocator, None) }
                .map_err(|e| format!("CreateCommandList for GPU timestamps: {e}"))?;
            unsafe { list.Close() }.map_err(|e| format!("Close timestamp command list: {e}"))?;
            slots.push(TimestampSlot { allocator, list, release: None });
        }
        Ok(Self { heap, buffer, slots, next: 0 })
    }

    fn record(&mut self, queue: &ID3D12CommandQueue) -> Result<(u64, ID3D12Resource, mpsc::Sender<()>), String> {
        let index = self.next;
        self.next = (self.next + 1) % self.slots.len();
        let slot = &mut self.slots[index];
        if let Some(release) = slot.release.take() {
            release.recv().map_err(|_| "timestamp slot completion channel closed".to_owned())?;
        }
        unsafe {
            slot.allocator.Reset().map_err(|e| format!("Reset timestamp allocator: {e}"))?;
            slot.list.Reset(&slot.allocator, None).map_err(|e| format!("Reset timestamp command list: {e}"))?;
            slot.list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, index as u32);
            slot.list.ResolveQueryData(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, index as u32, 1, &self.buffer, (index * 8) as u64);
            slot.list.Close().map_err(|e| format!("Close timestamp command list: {e}"))?;
            let list: ID3D12CommandList = slot.list.cast().map_err(|e| format!("Cast timestamp command list: {e}"))?;
            queue.ExecuteCommandLists(&[Some(list)]);
        }
        crate::diagnose::removed_after("ExecuteCommandLists of a GPU timestamp query");
        let (release_tx, release_rx) = mpsc::channel();
        slot.release = Some(release_rx);
        Ok(((index * 8) as u64, self.buffer.clone(), release_tx))
    }
}

static WAITED: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

fn add(k: usize, since: std::time::Instant) {
    WAITED[k].fetch_add(since.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    WAITED[k + 3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub fn report(frames: u64) {
    let t: Vec<u64> = WAITED.iter().map(|a| a.swap(0, std::sync::atomic::Ordering::Relaxed)).collect();
    let ms = |us: u64| us as f64 / 1000.0;
    crate::trace(format_args!(
        "queue waits over the last {frames} frames: off the submit thread (writes, signals) {:.0} ms in {}; on it (copies, presents, mapping updates) {:.0} ms in {}; memory waits {:.0} ms in {}",
        ms(t[0]),
        t[3],
        ms(t[1]),
        t[4],
        ms(t[2]),
        t[5]
    ));
}

static WRITE_TARGETS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

pub fn is_write_target(address: u64) -> bool {
    WRITE_TARGETS.lock().unwrap().contains(&address)
}

fn wait_fence(fence: &ID3D12Fence, value: u64, event: windows::Win32::Foundation::HANDLE) {
    unsafe {
        if fence.GetCompletedValue() < value {
            if event.is_invalid() || fence.SetEventOnCompletion(value, event).is_err() {
                let _ = fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default());
            } else {
                windows::Win32::System::Threading::WaitForSingleObject(event, windows::Win32::System::Threading::INFINITE);
            }
        }
    }
}

pub(crate) fn queue_trace(args: std::fmt::Arguments<'_>) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if *ON.get_or_init(|| std::env::var_os("BLACKBEBE_TRACE_QUEUES").is_some())
        && COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 50000
    {
        crate::warn(args);
    }
}

fn complete_in_order(queue: usize, pc_queue: ID3D12CommandQueue, fence: ID3D12Fence, receiver: mpsc::Receiver<(u64, Done)>) {
    let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.unwrap_or_default();
    let gpu_frequency = unsafe { pc_queue.GetTimestampFrequency() }.unwrap_or(0);
    let mut timestamp_mapping: Option<(ID3D12Resource, usize)> = None;
    queue_trace(format_args!("queue {queue:#x} host GPU timestamp frequency {gpu_frequency}"));
    while let Ok((at, done)) = receiver.recv() {
        let t = std::time::Instant::now();
        wait_fence(&fence, at, event);
        add(0, t);
        match done {
            Done::Write { address, value, bytes, release } => {
                let v = match value {
                    DoneValue::Plain(v) => v,
                    DoneValue::GpuTimestamp { buffer, offset } => {
                        if timestamp_mapping.as_ref().is_none_or(|(mapped, _)| mapped.as_raw() != buffer.as_raw()) {
                            let mut p = std::ptr::null_mut();
                            if unsafe { buffer.Map(0, None, Some(&mut p)) }.is_ok() && !p.is_null() {
                                timestamp_mapping = Some((buffer.clone(), p as usize));
                            } else {
                                static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                                if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                                    crate::warn(format_args!("queue {queue:#x} GPU timestamp readback buffer could not be mapped"));
                                }
                            }
                        }
                        if let Some((_, mapped)) = timestamp_mapping.as_ref() {
                            let host = unsafe { ((*mapped as *const u8).add(offset as usize) as *const u64).read_volatile() };
                            crate::queue::scale_gpu_timestamp(host, gpu_frequency)
                        } else {
                            gpu_timestamp_fallback(queue, &pc_queue, gpu_frequency)
                        }
                    }
                    DoneValue::GpuTimestampFallback => gpu_timestamp_fallback(queue, &pc_queue, gpu_frequency),
                    DoneValue::SystemTimestamp => {
                        let mut t = 0i64;
                        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
                        t as u64
                    }
                };
                {
                    let mut w = WRITE_TARGETS.lock().unwrap();
                    if w.len() < 256 && !w.contains(&address) {
                        w.push(address);
                    }
                }
                if let Some(target) = crate::gpupages::translate(address) {
                    unsafe {
                        if bytes == 8 {
                            (target as *mut u64).write_volatile(v);
                        } else {
                            (target as *mut u32).write_volatile(v as u32);
                        }
                    }
                    queue_trace(format_args!("queue {queue:#x} completed memory write at fence {at:#x}: {address:#x} (CPU {target:#x}) = {v:#x}, {bytes} bytes"));
                } else {
                    crate::warn(format_args!("queue {queue:#x} memory write at {address:#x} targets a null GPU page"));
                }
                if let Some(release) = release {
                    let _ = release.send(());
                }
            }
            Done::Signal(f, v) => {
                if let Some(ms) = std::env::var("BLACKBEBE_GPU_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
                crate::fence::complete(f as *mut crate::object::Header, v);
                queue_trace(format_args!("queue {queue:#x} completed guest fence signal {f:#x} = {v:#x}"));
            }
            Done::ReadBack { from, bytes, dst } => crate::query::read_back(from, bytes, dst),
            Done::Mark(s) => {
                let _ = s.send(());
            }
        }
    }
    if let Some((buffer, _)) = timestamp_mapping {
        unsafe { buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
    }
}

fn gpu_timestamp_fallback(queue: usize, pc_queue: &ID3D12CommandQueue, gpu_frequency: u64) -> u64 {
    let mut gpu = 0u64;
    let mut cpu = 0u64;
    match unsafe { pc_queue.GetClockCalibration(&mut gpu, &mut cpu) } {
        Ok(()) => crate::queue::scale_gpu_timestamp(gpu, gpu_frequency),
        Err(e) => {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                crate::warn(format_args!("queue {queue:#x} GPU clock calibration failed: {e}"));
            }
            let mut qpc = 0i64;
            let mut qpc_frequency = 0i64;
            unsafe {
                windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut qpc);
                windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut qpc_frequency);
            }
            if qpc_frequency > 0 && gpu_frequency != 0 {
                crate::queue::scale_gpu_timestamp((qpc.max(0) as u128 * gpu_frequency as u128 / qpc_frequency as u128) as u64, gpu_frequency)
            } else {
                qpc as u64
            }
        }
    }
}

fn run(queue: ID3D12CommandQueue, receiver: mpsc::Receiver<Work>) {
    let device = crate::device::device().expect("the device exists before its queues");
    let pc = unsafe { &crate::device::state(device).pc };
    let fence: ID3D12Fence = unsafe { pc.CreateFence(0, windows::Win32::Graphics::Direct3D12::D3D12_FENCE_FLAG_NONE) }.expect("a PC fence");
    let (to_completer, completer_rx) = mpsc::channel::<(u64, Done)>();
    let cf = fence.clone();
    let cq = queue.clone();
    let queue_id = queue.as_raw() as usize;
    std::thread::Builder::new().name("blackbebe queue completer".into()).spawn(move || complete_in_order(queue_id, cq, cf, completer_rx)).expect("a completer thread");
    let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.unwrap_or_default();
    let mut submitted = 0u64;
    let mut pending: Vec<Option<ID3D12CommandList>> = Vec::new();
    let mut timestamp_ring = None;
    let mut timestamp_ring_failed = false;
    let flush = |pending: &mut Vec<Option<ID3D12CommandList>>| {
        if !pending.is_empty() {
            unsafe { queue.ExecuteCommandLists(pending) };
            crate::diagnose::removed_after(&format!("ExecuteCommandLists of {} title lists", pending.len()));
            pending.clear();
        }
    };
    let mark = |submitted: &mut u64| {
        *submitted += 1;
        let _ = unsafe { queue.Signal(&fence, *submitted) };
        *submitted
    };
    let drain = |submitted: &mut u64| {
        let t = std::time::Instant::now();
        let v = mark(submitted);
        let (s, r) = mpsc::channel();
        let _ = to_completer.send((v, Done::Mark(s)));
        let _ = r.recv();
        wait_fence(&fence, v, event);
        add(1, t);
    };
    while let Ok(work) = receiver.recv() {
        match work {
            Work::Ops(ops) => {
                for op in ops {
                    match op {
                        Op::Pc(l) => pending.push(Some(windows::core::Interface::cast(&l).expect("a PC command list"))),
                        Op::Indirect(call) => {
                            flush(&mut pending);
                            drain(&mut submitted);
                            if let Err(why) = call.execute(&queue) {
                                crate::warn(format_args!("ExecuteIndirect: {why}"));
                            }
                        }
                        Op::Refresh(items) => crate::draw::refresh(&items),
                        Op::Copy { dst, src, bytes } => {
                            flush(&mut pending);
                            drain(&mut submitted);
                            copy_memory(dst, src, bytes);
                        }
                        Op::ReadBack { from, bytes, dst } => {
                            flush(&mut pending);
                            let at = mark(&mut submitted);
                            let _ = to_completer.send((at, Done::ReadBack { from, bytes, dst }));
                        }
                        Op::Write { address, value, bytes, flags, confirm } => {
                            flush(&mut pending);
                            queue_trace(format_args!("queue {queue_id:#x} memory write: {address:#x} = {value:?}, {bytes} bytes, flags {flags:#x}, confirm {confirm}"));
                            let (value, release) = match value {
                                Value::Plain(v) => (DoneValue::Plain(v), None),
                                Value::SystemTimestamp => (DoneValue::SystemTimestamp, None),
                                Value::GpuTimestamp => {
                                    if timestamp_ring.is_none() && !timestamp_ring_failed {
                                        match TimestampRing::new(&queue) {
                                            Ok(ring) => {
                                                queue_trace(format_args!("queue {queue_id:#x} created a {TIMESTAMP_SLOTS}-slot GPU timestamp ring"));
                                                timestamp_ring = Some(ring);
                                            }
                                            Err(e) => {
                                                timestamp_ring_failed = true;
                                                crate::warn(format_args!("queue {queue_id:#x} GPU timestamp query ring unavailable: {e}"));
                                            }
                                        }
                                    }
                                    if let Some(ring) = timestamp_ring.as_mut().filter(|_| !timestamp_ring_failed) {
                                        match ring.record(&queue) {
                                            Ok((offset, buffer, release)) => (DoneValue::GpuTimestamp { buffer, offset }, Some(release)),
                                            Err(e) => {
                                                timestamp_ring_failed = true;
                                                crate::warn(format_args!("queue {queue_id:#x} GPU timestamp query failed: {e}"));
                                                (DoneValue::GpuTimestampFallback, None)
                                            }
                                        }
                                    } else {
                                        (DoneValue::GpuTimestampFallback, None)
                                    }
                                }
                            };
                            let at = mark(&mut submitted);
                            let _ = to_completer.send((at, Done::Write { address, value, bytes, release }));
                            if confirm {
                                let (s, r) = mpsc::channel();
                                let _ = to_completer.send((at, Done::Mark(s)));
                                let _ = r.recv();
                                queue_trace(format_args!("queue {queue_id:#x} write confirmation completed at fence {at:#x}: {address:#x}"));
                            }
                        }
                        Op::Wait { address, func, reference, mask, bytes, flags } => {
                            flush(&mut pending);
                            let at = mark(&mut submitted);
                            let (s, r) = mpsc::channel();
                            let _ = to_completer.send((at, Done::Mark(s)));
                            let _ = r.recv();
                            let target = crate::gpupages::translate(address).map(|p| format!("{p:#x}")).unwrap_or_else(|| "unmapped".into());
                            queue_trace(format_args!("queue {queue_id:#x} memory wait after completed fence {at:#x}: {address:#x} (CPU {target}), func {func}, reference {reference:#x}, mask {mask:#x}, {bytes} bytes, flags {flags:#x}"));
                            let started = std::time::Instant::now();
                            let mut reported = false;
                            loop {
                                let v = crate::gpupages::translate(address).map(|target| unsafe { if bytes == 8 { (target as *const u64).read_volatile() } else { (target as *const u32).read_volatile() as u64 } });
                                if v.is_some_and(|v| compare(func, v & mask, reference)) {
                                    break;
                                }
                                if !reported && started.elapsed().as_secs() >= 5 {
                                    reported = true;
                                    let completed = unsafe { fence.GetCompletedValue() };
                                    let value = v.map(|v| format!("{v:#x}")).unwrap_or_else(|| "unmapped".into());
                                    crate::warn(format_args!("queue {queue_id:#x} wait at {address:#x} (func {func}, reference {reference:#x}, mask {mask:#x}, {bytes} bytes) not satisfied after 5 s: value {value}, host fence {completed:#x}/{submitted:#x}"));
                                    crate::diagnose::removed_after("a memory wait stalled for 5 s");
                                }
                                std::thread::yield_now();
                            }
                            add(2, started);
                        }
                    }
                }
                flush(&mut pending);
            }
            Work::Signal(f, v) => {
                flush(&mut pending);
                let at = mark(&mut submitted);
                let _ = to_completer.send((at, Done::Signal(f, v)));
            }
            Work::WaitFence(f, v) => {
                flush(&mut pending);
                let _ = unsafe { queue.Wait(&f, v) };
                crate::diagnose::removed_after("a queue Wait on a fence");
            }
            Work::Then(f) => {
                flush(&mut pending);
                drain(&mut submitted);
                f();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore]
    fn memory_commands_follow_gpu_page_mappings() {
        use super::*;
        use windows_sys::Win32::System::Memory::{VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RESERVE, MEM_RELEASE, PAGE_READWRITE};
        unsafe {
            assert_eq!(crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()), crate::S_OK);
            let device = crate::device::device().unwrap();
            let desc = crate::queue::QueueDesc { list_type: 0, priority: 0, flags: 0, node_mask: 0 };
            let mut queue = std::ptr::null_mut();
            assert_eq!(crate::queue::create_command_queue(device, &desc, &crate::slots::IID_D3D12_COMMAND_QUEUE, &mut queue), crate::S_OK);
            let queue = queue as *mut crate::object::Header;
            let worker = &crate::queue::state(queue).worker;
            let page = crate::gpupages::PAGE as usize;
            let pool = VirtualAlloc(std::ptr::null(), 2 * page, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as u64;
            let address = VirtualAlloc(std::ptr::null(), page, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as u64;
            assert!(pool != 0 && address != 0);
            let source = pool + page as u64;
            let reference = 0x1234_5678_9ABC_DEF0u64;
            ((source + 256) as *mut u64).write(reference);
            ((source + 272) as *mut u32).write(0xFEDC_BA98);
            ((address + 64) as *mut u64).write(0xABCD);
            ((address + 80) as *mut u32).write(0xCDEF);
            let range = crate::gpupages::Range { kind: 0, start: 1, count: 1 };
            assert_eq!(crate::gpupages::copy_page_mappings_x(queue, address, 1, &range, pool, 2, 0), crate::S_OK);
            worker.send(Work::Ops(vec![
                Op::Write { address: address + 64, value: Value::Plain(reference), bytes: 8, flags: 0, confirm: false },
                Op::Write { address: address + 80, value: Value::Plain(0x7654_3210), bytes: 4, flags: 0, confirm: false },
                Op::Wait { address: address + 256, func: 3, reference, mask: u64::MAX, bytes: 8, flags: 0 },
                Op::Wait { address: address + 272, func: 3, reference: 0xBA98, mask: 0xFFFF, bytes: 4, flags: 0 },
            ]));
            let (send, receive) = mpsc::channel();
            worker.send(Work::Then(Box::new(move || { send.send(()).unwrap(); })));
            receive.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            assert_eq!(((source + 64) as *const u64).read(), reference);
            assert_eq!(((source + 80) as *const u32).read(), 0x7654_3210);
            assert_eq!(((address + 64) as *const u64).read(), 0xABCD);
            assert_eq!(((address + 80) as *const u32).read(), 0xCDEF);
            let range = crate::gpupages::Range { kind: 0, start: 0, count: 1 };
            assert_eq!(crate::gpupages::copy_page_mappings_x(queue, address, 1, &range, address, 1, 0), crate::S_OK);
            let (send, receive) = mpsc::channel();
            worker.send(Work::Then(Box::new(move || { send.send(()).unwrap(); })));
            receive.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            assert_eq!(VirtualFree(pool as *mut _, 0, MEM_RELEASE), 1);
            assert_eq!(VirtualFree(address as *mut _, 0, MEM_RELEASE), 1);
            crate::object::unkeep(queue);
        }
    }

    #[test]
    fn comparisons_follow_d3d12_comparison_func() {
        use super::compare;
        assert!(compare(7, 5, 5) && compare(7, 6, 5) && !compare(7, 4, 5));
        assert!(compare(3, 2, 2) && !compare(3, 2, 3));
        assert!(compare(2, 1, 2) && !compare(1, 0, 0) && compare(8, 0, 1));
    }
}

fn copy_memory(dst: u64, src: u64, bytes: u64) {
    let page = crate::gpupages::PAGE;
    let mut done = 0u64;
    while done < bytes {
        let (d, s) = (dst + done, src + done);
        let n = (bytes - done).min(page - d % page).min(page - s % page);
        match (crate::gpupages::translate(d), crate::gpupages::translate(s)) {
            (Some(dp), Some(sp)) => unsafe { std::ptr::copy(sp as *const u8, dp as *mut u8, n as usize) },
            _ => {
                static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
                    crate::warn(format_args!("a GPU memory copy touches a null page ({d:#x} <- {s:#x}, {n} bytes): skipped"));
                }
            }
        }
        done += n;
    }
}
