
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
    let device = crate::device::device().expect("the device exists before its queues");
    let pc = unsafe { crate::device::state(device).pc.clone() };
    start_on(name, queue, &pc)
}

pub fn start_on(name: &str, queue: ID3D12CommandQueue, pc: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Arc<Worker> {
    let fence: ID3D12Fence = unsafe { pc.CreateFence(0, windows::Win32::Graphics::Direct3D12::D3D12_FENCE_FLAG_NONE) }.expect("a PC fence");
    let watch = {
        let mut all = WATCHES.lock().unwrap();
        let w = Arc::new(Watch { name: format!("{name} #{}", all.len()), fence: fence.clone(), worker: Mutex::new(WorkerNow::Idle), pending: Mutex::new(std::collections::VecDeque::new()), completer_since: Mutex::new(None), gpu_waits: Mutex::new(Vec::new()), submitted: Mutex::new(std::collections::VecDeque::new()) });
        all.push(w.clone());
        w
    };
    let (sender, receiver) = mpsc::channel::<Work>();
    let q = queue.clone();
    std::thread::Builder::new().name(format!("blackbebe queue {name}")).spawn(move || run(q, fence, watch, receiver)).expect("a queue worker thread");
    Arc::new(Worker { sender: Mutex::new(sender) })
}

pub struct Watch {
    name: String,
    fence: ID3D12Fence,
    worker: Mutex<WorkerNow>,
    pending: Mutex<std::collections::VecDeque<(u64, Pending)>>,
    completer_since: Mutex<Option<std::time::Instant>>,
    gpu_waits: Mutex<Vec<(ID3D12Fence, u64)>>,
    submitted: Mutex<std::collections::VecDeque<(u64, usize, std::time::Instant)>>,
}

static CONTENT: Mutex<Option<(std::collections::HashMap<usize, Vec<PieceOp>>, std::collections::VecDeque<usize>)>> = Mutex::new(None);

#[derive(Clone)]
struct PieceOp {
    kind: u8,
    pso: usize,
    label: &'static str,
    n: [u64; 3],
    args: Option<ArgsAt>,
}

fn push_op(piece: usize, op: PieceOp) {
    let k = {
        let mut g = CONTENT.lock().unwrap();
        match g.as_mut().and_then(|(m, _)| m.get_mut(&piece)) {
            Some(v) if v.len() < 256 => {
                v.push(op);
                v.len()
            }
            _ => return,
        }
    };
    mark_after(piece, k);
}

pub fn piece_other(piece: usize, label: &'static str, n: u64) {
    piece_other_at(piece, label, n, 0);
}

pub fn piece_other_at(piece: usize, label: &'static str, n: u64, va: u64) {
    push_op(piece, PieceOp { kind: 3, pso: 0, label, n: [n, va, 0], args: None });
}

pub fn piece_last_groups(piece: usize, x: u32, y: u32, z: u32) {
    let mut g = CONTENT.lock().unwrap();
    if let Some(last) = g.as_mut().and_then(|(m, _)| m.get_mut(&piece)).and_then(|v| v.last_mut()) {
        last.n = [x as u64, y as u64, z as u64];
    }
}

#[derive(Clone)]
struct ArgsAt {
    resource: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    offset: u64,
    va: u64,
    gpu: bool,
}

unsafe impl Send for ArgsAt {}

pub fn piece_new(piece: usize) {
    let mut g = CONTENT.lock().unwrap();
    let (m, order) = g.get_or_insert_with(Default::default);
    if m.insert(piece, Vec::new()).is_none() {
        order.push_back(piece);
        if order.len() > 8192
            && let Some(old) = order.pop_front()
        {
            m.remove(&old);
            if let Some(c) = CRUMB_OF.lock().unwrap().as_mut() {
                c.remove(&old);
            }
        }
    }
}

struct Crumbs {
    buffer: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    cpu: *mut u32,
    support: u32,
}

unsafe impl Send for Crumbs {}
unsafe impl Sync for Crumbs {}

const CRUMB_SLOTS: u64 = 1 << 16;
static CRUMBS: std::sync::OnceLock<Option<Crumbs>> = std::sync::OnceLock::new();
static NEXT_CRUMB: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CRUMB_OF: Mutex<Option<std::collections::HashMap<usize, u32>>> = Mutex::new(None);

fn crumbs(dev: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Option<&'static Crumbs> {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    CRUMBS
        .get_or_init(|| {
            if std::env::var_os("BLACKBEBE_NO_GPU_MARKS").is_some() {
                return None;
            }
            unsafe {
                let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
                dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS3, &mut o as *mut _ as *mut _, std::mem::size_of_val(&o) as u32).ok()?;
                let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: CRUMB_SLOTS * 4, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
                let mut b: Option<ID3D12Resource> = None;
                dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut b).ok()?;
                let b = b?;
                let mut p: *mut std::ffi::c_void = std::ptr::null_mut();
                b.Map(0, None, Some(&mut p)).ok()?;
                std::ptr::write_bytes(p as *mut u8, 0, (CRUMB_SLOTS * 4) as usize);
                Some(Crumbs { buffer: b, cpu: p as *mut u32, support: o.WriteBufferImmediateSupportFlags.0 as u32 })
            }
        })
        .as_ref()
}

pub fn piece_start(l: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList) {
    use windows::Win32::Graphics::Direct3D12::*;
    let raw = windows::core::Interface::as_raw(l) as usize;
    piece_new(raw);
    let mut dev: Option<ID3D12Device> = None;
    if unsafe { l.GetDevice(&mut dev) }.is_err() {
        return;
    }
    let Some(dev) = dev else { return };
    let Some(c) = crumbs(&dev) else { return };
    let t = unsafe { l.GetType() }.0 as u32;
    if c.support & (1 << t) == 0 {
        return;
    }
    let slot = (NEXT_CRUMB.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % CRUMB_SLOTS) as u32;
    unsafe { c.cpu.add(slot as usize).write_volatile(0) };
    CRUMB_OF.lock().unwrap().get_or_insert_with(Default::default).insert(raw, slot);
    write_mark(l, c, slot, 0x8000_0000, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN);
}

fn write_mark(l: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList, c: &Crumbs, slot: u32, value: u32, mode: windows::Win32::Graphics::Direct3D12::D3D12_WRITEBUFFERIMMEDIATE_MODE) {
    use windows::Win32::Graphics::Direct3D12::*;
    let Ok(l2) = windows::core::Interface::cast::<ID3D12GraphicsCommandList2>(l) else { return };
    unsafe {
        let p = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: c.buffer.GetGPUVirtualAddress() + slot as u64 * 4, Value: value };
        l2.WriteBufferImmediate(1, &p, Some(&mode));
    }
}

fn mark_after(piece: usize, k: usize) {
    let Some(Some(c)) = CRUMBS.get() else { return };
    let Some(slot) = CRUMB_OF.lock().unwrap().as_ref().and_then(|m| m.get(&piece).copied()) else { return };
    let raw = piece as *mut std::ffi::c_void;
    let l = unsafe { <windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList as windows::core::Interface>::from_raw_borrowed(&raw) };
    if let Some(l) = l {
        write_mark(l, c, slot, 0x8000_0000 | k as u32, windows::Win32::Graphics::Direct3D12::D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT);
    }
}

pub fn piece_progress_of(piece: usize) -> Option<u32> {
    piece_progress(piece)
}

fn piece_progress(piece: usize) -> Option<u32> {
    let Some(Some(c)) = CRUMBS.get() else { return None };
    let slot = CRUMB_OF.lock().unwrap().as_ref().and_then(|m| m.get(&piece).copied())?;
    Some(unsafe { c.cpu.add(slot as usize).read_volatile() })
}

pub fn piece_op(piece: usize, compute: bool, pso: usize) {
    push_op(piece, PieceOp { kind: compute as u8, pso, label: "", n: [0; 3], args: None });
}

pub fn piece_last_indirect(piece: usize) {
    let mut g = CONTENT.lock().unwrap();
    if let Some(last) = g.as_mut().and_then(|(m, _)| m.get_mut(&piece)).and_then(|v| v.last_mut()) {
        last.kind = 2;
    }
}

pub fn piece_last_args(piece: usize, resource: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, offset: u64, va: u64, gpu: bool) {
    let mut g = CONTENT.lock().unwrap();
    if let Some(last) = g.as_mut().and_then(|(m, _)| m.get_mut(&piece)).and_then(|v| v.last_mut()) {
        last.args = Some(ArgsAt { resource: resource.clone(), offset, va, gpu });
    }
}

fn read_counts(resource: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, offset: u64) -> Result<[u32; 3], String> {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        resource.GetDevice(&mut dev).map_err(|e| e.to_string())?;
        let dev = dev.ok_or("no device")?;
        let q: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() }).map_err(|e| e.to_string())?;
        let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
        let mut rb: Option<ID3D12Resource> = None;
        dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut rb).map_err(|e| e.to_string())?;
        let rb = rb.ok_or("no read-back buffer")?;
        let a: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).map_err(|e| e.to_string())?;
        let l: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &a, None).map_err(|e| e.to_string())?;
        l.CopyBufferRegion(&rb, 0, resource, offset, 12);
        l.Close().map_err(|e| e.to_string())?;
        q.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&l).map_err(|e: windows::core::Error| e.to_string())?)]);
        let f: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
        q.Signal(&f, 1).map_err(|e| e.to_string())?;
        let t = std::time::Instant::now();
        while f.GetCompletedValue() < 1 {
            if t.elapsed().as_secs() >= 2 {
                return Err("the read-back copy did not finish in 2 s".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut p: *mut std::ffi::c_void = std::ptr::null_mut();
        rb.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 12 }), Some(&mut p)).map_err(|e| e.to_string())?;
        let w = std::slice::from_raw_parts(p as *const u32, 3);
        let out = [w[0], w[1], w[2]];
        rb.Unmap(0, None);
        Ok(out)
    }
}

fn probe_engines(dev: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> String {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    let mut out = Vec::new();
    for (name, t) in [("direct", D3D12_COMMAND_LIST_TYPE_DIRECT), ("compute", D3D12_COMMAND_LIST_TYPE_COMPUTE), ("copy", D3D12_COMMAND_LIST_TYPE_COPY)] {
        let r = unsafe {
            (|| -> Result<f64, String> {
                let e = |e: windows::core::Error| e.to_string();
                let q: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: t, ..Default::default() }).map_err(e)?;
                let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
                let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                let (mut a, mut b): (Option<ID3D12Resource>, Option<ID3D12Resource>) = (None, None);
                dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut a).map_err(e)?;
                dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut b).map_err(e)?;
                let (a, b) = (a.ok_or("no buffer")?, b.ok_or("no buffer")?);
                let al: ID3D12CommandAllocator = dev.CreateCommandAllocator(t).map_err(e)?;
                let l: ID3D12GraphicsCommandList = dev.CreateCommandList(0, t, &al, None).map_err(e)?;
                l.CopyBufferRegion(&b, 0, &a, 0, 256);
                l.Close().map_err(e)?;
                let f: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(e)?;
                let t0 = std::time::Instant::now();
                q.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&l).map_err(e)?)]);
                q.Signal(&f, 1).map_err(e)?;
                while f.GetCompletedValue() < 1 {
                    if t0.elapsed().as_secs() >= 2 {
                        std::mem::forget((q, l, al, a, b));
                        return Err("not done in 2 s".into());
                    }
                    std::thread::yield_now();
                }
                std::mem::forget(q);
                Ok(t0.elapsed().as_secs_f64() * 1000.0)
            })()
        };
        out.push(match r {
            Ok(ms) => format!("{name} {ms:.2} ms"),
            Err(e) => format!("{name} {e}"),
        });
    }
    format!("a new PC queue of each type given a 256-byte copy and a fence signal: {}", out.join(", "))
}

fn counts_text(a: &ArgsAt) -> String {
    let counts = if a.gpu {
        read_counts(&a.resource, a.offset)
    } else {
        Ok(unsafe { std::ptr::read_volatile(a.va as *const [u32; 3]) })
    };
    match counts {
        Ok([x, y, z]) => format!(" (args at title va {:#x}, {}: {x} x {y} x {z} groups now{})", a.va, if a.gpu { "GPU-written buffer" } else { "title memory" }, if x > 65_535 || y > 65_535 || z > 65_535 { "; the PC takes 65,535 per dimension" } else { "" }),
        Err(e) => format!(" (args at title va {:#x}: not read: {e})", a.va),
    }
}

fn piece_text(piece: usize, reads: &mut u32) -> String {
    let ops = CONTENT.lock().unwrap().as_ref().and_then(|(m, _)| m.get(&piece).cloned());
    let Some(v) = ops else { return "(not recorded)".into() };
    let progress = match piece_progress(piece) {
        None => String::new(),
        Some(0) => "[GPU has not started it] ".into(),
        Some(p) if (p & 0x7fff_ffff) as usize >= v.len() => format!("[GPU finished all {} recorded operations; on what follows them: barriers, or the piece's end] ", v.len()),
        Some(p) => format!("[GPU on operation {} of {}: the ones before are done] ", (p & 0x7fff_ffff) + 1, v.len()),
    };
    if v.is_empty() {
        return format!("{progress}(nothing recorded: barriers only, or an empty piece)");
    }
    let mut parts: Vec<(String, u32)> = Vec::new();
    for o in &v {
        let mut t = match o.kind {
            3 if o.n[1] != 0 => format!("{} {} from title va {:#x}", o.label, o.n[0], o.n[1]),
            3 => format!("{} {}", o.label, o.n[0]),
            k => {
                let mut t = format!("{} {:#x}", ["draw", "dispatch", "indirect dispatch"][k as usize % 3], o.pso);
                if k == 1 && o.n[0] > 0 {
                    t += &format!(" ({} x {} x {} groups)", o.n[0], o.n[1], o.n[2]);
                }
                t
            }
        };
        if let Some(a) = &o.args {
            if *reads < 16 {
                *reads += 1;
                t += &counts_text(a);
            } else {
                t += &format!(" (args at title va {:#x})", a.va);
            }
        }
        match parts.last_mut() {
            Some((last, k)) if *last == t => *k += 1,
            _ => parts.push((t, 1)),
        }
    }
    format!("{progress}{}", parts.iter().map(|(t, k)| if *k > 1 { format!("{t} x{k}") } else { t.clone() }).collect::<Vec<_>>().join(", "))
}

unsafe impl Send for Watch {}
unsafe impl Sync for Watch {}

#[derive(Clone, Copy)]
enum WorkerNow {
    Idle,
    Busy,
    Waiting { address: u64, func: u32, reference: u64, bytes: u8, since: std::time::Instant },
}

#[derive(Clone, Copy)]
enum Pending {
    Write { address: u64, value: Value },
    Signal { pc_fence: usize, value: u64 },
    ReadBack,
    Mark,
}

impl std::fmt::Display for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Pending::Write { address, value: Value::Plain(v) } => write!(f, "a write of {v:#x} to {address:#x}"),
            Pending::Write { address, value: Value::Timestamp } => write!(f, "a timestamp write to {address:#x}"),
            Pending::Signal { pc_fence, value } => write!(f, "a fence signal (PC fence {pc_fence:#x}) to {value:#x}"),
            Pending::ReadBack => write!(f, "a read-back into title memory"),
            Pending::Mark => write!(f, "a drain"),
        }
    }
}

static WATCHES: Mutex<Vec<Arc<Watch>>> = Mutex::new(Vec::new());

static STORED: Mutex<Option<std::collections::HashMap<u64, (String, u64, std::time::Instant)>>> = Mutex::new(None);

static REPORT_AFTER_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(5000);

pub fn report_after_ms(ms: u64) {
    REPORT_AFTER_MS.store(ms, std::sync::atomic::Ordering::Relaxed);
}

fn report_after() -> std::time::Duration {
    std::time::Duration::from_millis(REPORT_AFTER_MS.load(std::sync::atomic::Ordering::Relaxed))
}

pub fn stall_report(address: u64) -> Vec<String> {
    let now = std::time::Instant::now();
    let watches: Vec<Arc<Watch>> = WATCHES.lock().unwrap().clone();
    let mut out = Vec::new();
    let mut reads = 0u32;
    let mut writers = Vec::new();
    for w in &watches {
        let pending = w.pending.lock().unwrap();
        for (i, (at, p)) in pending.iter().enumerate() {
            if let Pending::Write { address: a, .. } = p
                && *a == address
            {
                let done = unsafe { w.fence.GetCompletedValue() };
                writers.push(format!("{p} is pending on queue {} ({i} completer items before it; it waits for the queue's GPU work up to its fence value {at}, done so far {done})", w.name));
            }
        }
    }
    if writers.is_empty() {
        let stored = STORED.lock().unwrap();
        match stored.as_ref().and_then(|m| m.get(&address)) {
            Some((q, v, t)) => out.push(format!("no queue write to {address:#x} is pending; the last one stored {v:#x} from queue {q} {:.1} s ago", now.duration_since(*t).as_secs_f64())),
            None => out.push(format!("no queue write to {address:#x} is pending and none has been stored in this run (the title's processor or a shader writes it, or its write was never submitted)")),
        }
    } else {
        out.extend(writers);
    }
    for w in &watches {
        let worker = match *w.worker.lock().unwrap() {
            WorkerNow::Idle => "worker idle".to_string(),
            WorkerNow::Busy => "worker submitting".to_string(),
            WorkerNow::Waiting { address, func, reference, bytes, since } => {
                let v = unsafe { if bytes == 8 { (address as *const u64).read_volatile() } else { (address as *const u32).read_volatile() as u64 } };
                format!("worker in a memory wait at {address:#x} (func {func}, reference {reference:#x}; value now {v:#x}) for {:.1} s", now.duration_since(since).as_secs_f64())
            }
        };
        let pending = w.pending.lock().unwrap();
        let done = unsafe { w.fence.GetCompletedValue() };
        let completer = match (pending.front(), *w.completer_since.lock().unwrap()) {
            (Some((at, p)), Some(t)) => format!("completer waiting {:.1} s for the GPU work before {p} (fence value {at}, done {done}); {} items queued", now.duration_since(t).as_secs_f64(), pending.len()),
            (Some((at, p)), None) => format!("completer at {p} (fence value {at}, done {done}); {} items queued", pending.len()),
            (None, _) => format!("completer idle (fence done {done})"),
        };
        let gpu_waits: Vec<String> = w
            .gpu_waits
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(f, v)| {
                let c = unsafe { f.GetCompletedValue() };
                (c < *v).then(|| format!("PC fence {:#x} to reach {v:#x} (now {c:#x})", windows::core::Interface::as_raw(f) as usize))
            })
            .collect();
        let gpu = if gpu_waits.is_empty() { String::new() } else { format!("; its GPU waits for {}", gpu_waits.join(", ")) };
        drop(pending);
        let unfinished: Vec<(usize, std::time::Instant)> = w.submitted.lock().unwrap().iter().filter(|(v, _, _)| *v > done).map(|(_, p, t)| (*p, *t)).collect();
        let mut pieces = String::new();
        if !unfinished.is_empty() {
            pieces = format!("; {} PC pieces not finished", unfinished.len());
            for (i, (p, t)) in unfinished.iter().take(6).enumerate() {
                pieces += &format!("; piece {} {p:#x} submitted {:.1} s ago: {}", i + 1, now.duration_since(*t).as_secs_f64(), piece_text(*p, &mut reads));
            }
        }
        out.push(format!("queue {}: {worker}; {completer}{gpu}{pieces}", w.name));
    }
    if let Some(w) = watches.first() {
        let mut dev: Option<windows::Win32::Graphics::Direct3D12::ID3D12Device> = None;
        if unsafe { w.fence.GetDevice(&mut dev) }.is_ok()
            && let Some(dev) = dev
        {
            out.push(probe_engines(&dev));
        }
    }
    out
}

static REPORTS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn print_report(headline: String, address: Option<u64>) {
    crate::warn(format_args!("{headline}"));
    if REPORTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
        let lines = match address {
            Some(a) => stall_report(a),
            None => stall_report(u64::MAX).into_iter().skip(1).collect(),
        };
        for l in lines {
            crate::warn(format_args!("  {l}"));
        }
    }
}

struct Completer {
    sender: mpsc::Sender<(u64, Done)>,
    watch: Arc<Watch>,
}

impl Completer {
    fn send(&self, item: (u64, Done)) -> Result<(), mpsc::SendError<(u64, Done)>> {
        let p = match &item.1 {
            Done::Write { address, value, .. } => Pending::Write { address: *address, value: *value },
            Done::Signal(f, v) => Pending::Signal { pc_fence: crate::fence::pc_of(*f as *const crate::object::Header).map_or(0, |p| windows::core::Interface::as_raw(p) as usize), value: *v },
            Done::ReadBack { .. } => Pending::ReadBack,
            Done::Mark(_) => Pending::Mark,
        };
        self.watch.pending.lock().unwrap().push_back((item.0, p));
        self.sender.send(item)
    }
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
    crate::report(format_args!(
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

fn complete_in_order(fence: ID3D12Fence, watch: Arc<Watch>, receiver: mpsc::Receiver<(u64, Done)>) {
    let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.unwrap_or_default();
    while let Ok((at, done)) = receiver.recv() {
        let t = std::time::Instant::now();
        *watch.completer_since.lock().unwrap() = Some(t);
        wait_fence_reported(&fence, at, event, &watch);
        *watch.completer_since.lock().unwrap() = None;
        add(0, t);
        if let Done::Write { address, value, .. } = &done {
            let v = match value {
                Value::Plain(v) => *v,
                Value::Timestamp => 0,
            };
            let mut s = STORED.lock().unwrap();
            let m = s.get_or_insert_with(std::collections::HashMap::new);
            if m.len() < 4096 || m.contains_key(address) {
                m.insert(*address, (watch.name.clone(), v, std::time::Instant::now()));
            }
        }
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
        watch.pending.lock().unwrap().pop_front();
    }
}

fn wait_fence_reported(fence: &ID3D12Fence, value: u64, event: windows::Win32::Foundation::HANDLE, watch: &Watch) {
    use windows::Win32::System::Threading::WaitForSingleObject;
    unsafe {
        if fence.GetCompletedValue() >= value {
            return;
        }
        if event.is_invalid() || fence.SetEventOnCompletion(value, event).is_err() {
            let _ = fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default());
            return;
        }
        let started = std::time::Instant::now();
        let mut reported = false;
        loop {
            let ms = report_after().as_millis().clamp(1, u32::MAX as u128 - 1) as u32;
            if WaitForSingleObject(event, ms) == windows::Win32::Foundation::WAIT_OBJECT_0 || fence.GetCompletedValue() >= value {
                break;
            }
            if !reported {
                reported = true;
                let what = watch.pending.lock().unwrap().front().map(|(_, p)| p.to_string()).unwrap_or_default();
                let address = match watch.pending.lock().unwrap().front() {
                    Some((_, Pending::Write { address, .. })) => Some(*address),
                    _ => None,
                };
                print_report(
                    format!(
                        "queue {}: the GPU work before {what} has not finished after {:.1} s (its fence value {value}, done {})",
                        watch.name,
                        started.elapsed().as_secs_f64(),
                        fence.GetCompletedValue()
                    ),
                    address,
                );
            }
        }
        if reported {
            crate::warn(format_args!("queue {}: the GPU work before fence value {value} finished after {:.1} s", watch.name, started.elapsed().as_secs_f64()));
        }
    }
}

fn run(queue: ID3D12CommandQueue, fence: ID3D12Fence, watch: Arc<Watch>, receiver: mpsc::Receiver<Work>) {
    let (to_completer_raw, completer_rx) = mpsc::channel::<(u64, Done)>();
    let cf = fence.clone();
    let cw = watch.clone();
    std::thread::Builder::new().name("blackbebe queue completer".into()).spawn(move || complete_in_order(cf, cw, completer_rx)).expect("a completer thread");
    let to_completer = Completer { sender: to_completer_raw, watch: watch.clone() };
    let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.unwrap_or_default();
    let mut submitted = 0u64;
    let mut pending: Vec<Option<ID3D12CommandList>> = Vec::new();
    let flush = |pending: &mut Vec<Option<ID3D12CommandList>>, submitted: &mut u64| {
        if !pending.is_empty() {
            unsafe { queue.ExecuteCommandLists(pending) };
            crate::diagnose::removed_after(&format!("ExecuteCommandLists of {} title lists", pending.len()));
            *submitted += 1;
            let _ = unsafe { queue.Signal(&fence, *submitted) };
            let now = std::time::Instant::now();
            let done = unsafe { fence.GetCompletedValue() };
            let mut q = watch.submitted.lock().unwrap();
            while q.front().is_some_and(|(v, _, _)| *v <= done) || q.len() > 4096 {
                q.pop_front();
            }
            for l in pending.iter().flatten() {
                q.push_back((*submitted, windows::core::Interface::as_raw(l) as usize, now));
            }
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
    loop {
        *watch.worker.lock().unwrap() = WorkerNow::Idle;
        let Ok(work) = receiver.recv() else { break };
        *watch.worker.lock().unwrap() = WorkerNow::Busy;
        match work {
            Work::Ops(ops) => {
                for op in ops {
                    match op {
                        Op::Pc(l) => pending.push(Some(windows::core::Interface::cast(&l).expect("a PC command list"))),
                        Op::Refresh(items) => crate::draw::refresh(&items),
                        Op::Copy { dst, src, bytes } => {
                            flush(&mut pending, &mut submitted);
                            drain(&mut submitted);
                            copy_memory(dst, src, bytes);
                        }
                        Op::ReadBack { from, bytes, dst } => {
                            flush(&mut pending, &mut submitted);
                            let at = mark(&mut submitted);
                            let _ = to_completer.send((at, Done::ReadBack { from, bytes, dst }));
                        }
                        Op::Write { address, value, bytes } => {
                            flush(&mut pending, &mut submitted);
                            let at = mark(&mut submitted);
                            let _ = to_completer.send((at, Done::Write { address, value, bytes }));
                        }
                        Op::Wait { address, func, reference, mask, bytes } => {
                            flush(&mut pending, &mut submitted);
                            let started = std::time::Instant::now();
                            let mut reported = false;
                            *watch.worker.lock().unwrap() = WorkerNow::Waiting { address, func, reference, bytes, since: started };
                            let mut v;
                            loop {
                                v = unsafe { if bytes == 8 { (address as *const u64).read_volatile() } else { (address as *const u32).read_volatile() as u64 } };
                                if compare(func, v & mask, reference) {
                                    break;
                                }
                                if !reported && started.elapsed() >= report_after() {
                                    reported = true;
                                    print_report(
                                        format!(
                                            "queue {}: memory wait at {address:#x} (func {func}, mask {mask:#x}, reference {reference:#x}, {bytes} bytes) not satisfied after {:.1} s: value {v:#x}",
                                            watch.name,
                                            started.elapsed().as_secs_f64()
                                        ),
                                        Some(address),
                                    );
                                }
                                std::thread::yield_now();
                            }
                            if reported {
                                crate::warn(format_args!("queue {}: memory wait at {address:#x} satisfied after {:.1} s (value {v:#x})", watch.name, started.elapsed().as_secs_f64()));
                            }
                            *watch.worker.lock().unwrap() = WorkerNow::Busy;
                            add(2, started);
                        }
                    }
                }
                flush(&mut pending, &mut submitted);
            }
            Work::Signal(f, v) => {
                flush(&mut pending, &mut submitted);
                let at = mark(&mut submitted);
                let _ = to_completer.send((at, Done::Signal(f, v)));
            }
            Work::WaitFence(f, v) => {
                flush(&mut pending, &mut submitted);
                {
                    let mut g = watch.gpu_waits.lock().unwrap();
                    g.retain(|(f, v)| unsafe { f.GetCompletedValue() } < *v);
                    if g.len() >= 64 {
                        g.remove(0);
                    }
                    g.push((f.clone(), v));
                }
                let _ = unsafe { queue.Wait(&f, v) };
                crate::diagnose::removed_after("a queue Wait on a fence");
            }
            Work::Then(f) => {
                flush(&mut pending, &mut submitted);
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
