
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandList, ID3D12CommandQueue, ID3D12Fence, ID3D12GraphicsCommandList};

#[derive(Clone, Copy, Debug)]
pub enum Value {
    Plain(u64),
    Timestamp,
}

#[derive(Clone)]
pub enum Op {
    Pc(ID3D12GraphicsCommandList),
    Indirect(std::sync::Arc<crate::indirect::Call>),
    Write { address: u64, value: Value, bytes: u8 },
    Wait { address: u64, func: u32, reference: u64, mask: u64, bytes: u8 },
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

enum Done {
    Write { address: u64, value: Value, bytes: u8 },
    Signal(usize, u64),
    ReadBack { from: windows::Win32::Graphics::Direct3D12::ID3D12Resource, bytes: u64, dst: u64 },
    Mark(mpsc::Sender<()>),
}

unsafe impl Send for Done {}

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

fn complete_in_order(fence: ID3D12Fence, receiver: mpsc::Receiver<(u64, Done)>) {
    let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.unwrap_or_default();
    while let Ok((at, done)) = receiver.recv() {
        let t = std::time::Instant::now();
        wait_fence(&fence, at, event);
        add(0, t);
        match done {
            Done::Write { address, value, bytes } => {
                let v = match value {
                    Value::Plain(v) => v,
                    Value::Timestamp => {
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
                unsafe {
                    if bytes == 8 {
                        (address as *mut u64).write_volatile(v);
                    } else {
                        (address as *mut u32).write_volatile(v as u32);
                    }
                }
            }
            Done::Signal(f, v) => {
                if let Some(ms) = std::env::var("BLACKBEBE_GPU_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
                crate::fence::complete(f as *mut crate::object::Header, v);
            }
            Done::ReadBack { from, bytes, dst } => crate::query::read_back(from, bytes, dst),
            Done::Mark(s) => {
                let _ = s.send(());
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
    std::thread::Builder::new().name("blackbebe queue completer".into()).spawn(move || complete_in_order(cf, completer_rx)).expect("a completer thread");
    let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.unwrap_or_default();
    let mut submitted = 0u64;
    let mut pending: Vec<Option<ID3D12CommandList>> = Vec::new();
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
                        Op::Write { address, value, bytes } => {
                            flush(&mut pending);
                            let at = mark(&mut submitted);
                            let _ = to_completer.send((at, Done::Write { address, value, bytes }));
                        }
                        Op::Wait { address, func, reference, mask, bytes } => {
                            flush(&mut pending);
                            let started = std::time::Instant::now();
                            let mut reported = false;
                            loop {
                                let v = unsafe { if bytes == 8 { (address as *const u64).read_volatile() } else { (address as *const u32).read_volatile() as u64 } };
                                if compare(func, v & mask, reference) {
                                    break;
                                }
                                if !reported && started.elapsed().as_secs() >= 5 {
                                    reported = true;
                                    crate::trace(format_args!("queue wait at {address:#x} (func {func}, reference {reference:#x}) not satisfied after 5 s: value {v:#x}"));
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
