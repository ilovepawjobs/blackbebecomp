
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_COPY,
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_RANGE,
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD,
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

pub struct PcPiece {
    pub list: ID3D12GraphicsCommandList,
    pub _allocator: ID3D12CommandAllocator,
    pub pipelines: Vec<windows::Win32::Graphics::Direct3D12::ID3D12PipelineState>,
    pub bindings: Vec<Arc<crate::draw::ComputeBindings>>,
}

#[derive(Default)]
pub struct DeferredPiece {
    state: Mutex<Option<Result<Arc<PcPiece>, String>>>,
    ready: std::sync::Condvar,
}

impl DeferredPiece {
    pub(crate) fn publish(&self, result: Result<Arc<PcPiece>, String>) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.is_some() {
            return false;
        }
        *state = Some(result);
        self.ready.notify_all();
        true
    }

    fn wait(&self) -> Result<Arc<PcPiece>, String> {
        let mut state = self.state.lock().unwrap();
        while state.is_none() {
            state = self.ready.wait(state).unwrap();
        }
        state.as_ref().unwrap().clone()
    }
}

#[derive(Clone)]
pub enum Op {
    Pc(Arc<PcPiece>),
    Deferred(Arc<DeferredPiece>),
    SelectorProbe(Arc<crate::draw::selector_probe::Probe>),
    GuestReadback(Arc<crate::query::GuestReadback>),
    Synchronize,
    Retain(Vec<ID3D12Resource>),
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
    queue: usize,
    sender: Mutex<mpsc::Sender<Work>>,
}

impl Worker {
    pub fn send(&self, w: Work) {
        let sender = self.sender.lock().unwrap();
        if counter_filter().is_some() && let Work::Ops(ops) = &w {
            for op in ops {
                match *op {
                    Op::Write { address, value: Value::Plain(value), bytes, .. } => counter_trace(self.queue, address, format_args!("enqueued write {value:#x}/{bytes}")),
                    Op::Wait { address, reference, func, .. } => counter_trace(self.queue, address, format_args!("enqueued wait {reference:#x} func {func}")),
                    _ => {}
                }
            }
        }
        let _ = sender.send(w);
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
    Arc::new(Worker { queue: queue.as_raw() as usize, sender: Mutex::new(sender) })
}

enum DoneValue {
    Plain(u64),
    GpuTimestamp { buffer: ID3D12Resource, offset: u64 },
    GpuTimestampFallback,
    SystemTimestamp,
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

fn read_memory(address: u64, out: &mut [u8]) -> bool {
    let mut got = 0usize;
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(), address as *const _, out.as_mut_ptr().cast(), out.len(), &mut got,
        ) != 0 && got == out.len()
    }
}

fn read_counts(resource: &ID3D12Resource, offset: u64) -> Result<[u32; 3], String> {
    unsafe {
        let desc = resource.GetDesc();
        if offset.checked_add(12).is_none_or(|end| end > desc.Width) { return Err("arguments outside the resource".into()); }
        let mut heap = D3D12_HEAP_PROPERTIES::default();
        resource.GetHeapProperties(Some(&mut heap), None).map_err(|e| e.to_string())?;
        if heap.Type != D3D12_HEAP_TYPE_UPLOAD && heap.Type != D3D12_HEAP_TYPE_READBACK {
            return Err("GPU-only arguments require an ordered snapshot".into());
        }
        let mut p = std::ptr::null_mut();
        resource.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
        let mut bytes = [0u8; 12];
        let ok = read_memory(p as u64 + offset, &mut bytes);
        resource.Unmap(0, None);
        if !ok { return Err("arguments are not readable".into()); }
        Ok(std::array::from_fn(|k| u32::from_le_bytes(bytes[k * 4..k * 4 + 4].try_into().unwrap())))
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
        {
            let mut bytes = [0u8; 12];
            if read_memory(crate::gpupages::translate(a.va).unwrap_or(a.va), &mut bytes) {
                Ok(std::array::from_fn(|k| u32::from_le_bytes(bytes[k * 4..k * 4 + 4].try_into().unwrap())))
            } else { Err("arguments are not readable".into()) }
        }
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
    Preparing { piece: usize, since: std::time::Instant },
    Failed,
    Waiting { address: u64, func: u32, reference: u64, bytes: u8, since: std::time::Instant },
}

#[derive(Clone, Copy)]
enum Pending {
    Write { address: u64, value: Value },
    Signal { pc_fence: usize, value: u64 },
    ReadBack,
    Pieces,
    Mark,
}

impl std::fmt::Display for Pending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Pending::Write { address, value: Value::Plain(v) } => write!(f, "a write of {v:#x} to {address:#x}"),
            Pending::Write { address, value: Value::GpuTimestamp | Value::SystemTimestamp } => write!(f, "a timestamp write to {address:#x}"),
            Pending::Signal { pc_fence, value } => write!(f, "a fence signal (PC fence {pc_fence:#x}) to {value:#x}"),
            Pending::ReadBack => write!(f, "a read-back into title memory"),
            Pending::Pieces => write!(f, "command list storage release"),
            Pending::Mark => write!(f, "a drain"),
        }
    }
}

static WATCHES: Mutex<Vec<Arc<Watch>>> = Mutex::new(Vec::new());

#[derive(Clone)]
struct CounterPublication {
    queue: String,
    value: u64,
    host_address: u64,
    bytes: u8,
    fence: u64,
    at: std::time::Instant,
}

static STORED: Mutex<Option<std::collections::HashMap<u64, CounterPublication>>> = Mutex::new(None);

fn sample_counter(
    address: u64,
    bytes: u8,
    translate: impl FnOnce(u64) -> Option<u64>,
    read: impl FnOnce(u64, &mut [u8]) -> bool,
) -> String {
    let Some(target) = translate(address) else { return "unmapped GPU page".into() };
    if !matches!(bytes, 4 | 8) { return format!("unsupported width {bytes}") }
    let mut data = [0u8; 8];
    if read(target, &mut data[..bytes as usize]) { format!("{:#x} at CPU {target:#x}", u64::from_le_bytes(data)) }
    else { format!("unreadable at CPU {target:#x}") }
}

unsafe fn store_counter(target: u64, value: u64, bytes: u8) -> Option<u64> {
    match bytes {
        8 => { unsafe { (target as *mut u64).write_volatile(value) }; Some(value) }
        4 => { unsafe { (target as *mut u32).write_volatile(value as u32) }; Some(value as u32 as u64) }
        _ => None,
    }
}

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
            Some(p) => out.push(format!("no queue write to {address:#x} is pending; last recorded publication {:#x}/{} bytes from queue {} at fence {:#x} via CPU {:#x}, {:.1} s ago", p.value, p.bytes, p.queue, p.fence, p.host_address, now.saturating_duration_since(p.at).as_secs_f64())),
            None => out.push(format!("no queue write to {address:#x} is pending and none has been stored in this run (the title's processor or a shader writes it, or its write was never submitted)")),
        }
    } else {
        out.extend(writers);
    }
    for w in &watches {
        let current = *w.worker.lock().unwrap();
        let worker = match current {
            WorkerNow::Idle => "worker idle".to_string(),
            WorkerNow::Busy => "worker submitting".to_string(),
            WorkerNow::Preparing { piece, since } => format!("worker awaiting native piece {piece:#x} for {:.1} s", now.duration_since(since).as_secs_f64()),
            WorkerNow::Failed => "worker stopped after a native piece failed".to_string(),
            WorkerNow::Waiting { address, func, reference, bytes, since } => {
                let v = sample_counter(address, bytes, crate::gpupages::translate, read_memory);
                format!("worker in a memory wait at {address:#x} (func {func}, reference {reference:#x}; value now {v}) for {:.1} s", now.duration_since(since).as_secs_f64())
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
            Done::Write { address, value, .. } => Pending::Write { address: *address, value: match value { DoneValue::Plain(v) => Value::Plain(*v), DoneValue::SystemTimestamp => Value::SystemTimestamp, _ => Value::GpuTimestamp } },
            Done::Signal(f, v) => Pending::Signal { pc_fence: crate::fence::pc_of(*f as *const crate::object::Header).map_or(0, |p| windows::core::Interface::as_raw(p) as usize), value: *v },
            Done::ReadBack { .. } | Done::GuestReadback(_) => Pending::ReadBack,
            Done::Mark(_) => Pending::Mark,
            Done::Pieces(_) => Pending::Pieces,
            Done::Retain(_) => Pending::Mark,
            Done::SelectorProbe(_) => Pending::Mark,
        };
        self.watch.pending.lock().unwrap().push_back((item.0, p));
        self.sender.send(item)
    }
}

enum Done {
    Write { address: u64, value: DoneValue, bytes: u8, release: Option<mpsc::Sender<()>> },
    Signal(usize, u64),
    ReadBack { from: windows::Win32::Graphics::Direct3D12::ID3D12Resource, bytes: u64, dst: u64 },
    Mark(mpsc::Sender<()>),
    Pieces(Vec<Arc<PcPiece>>),
    Retain(Vec<ID3D12Resource>),
    SelectorProbe(Arc<crate::draw::selector_probe::Probe>),
    GuestReadback(crate::query::SubmittedGuestReadback),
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

pub(crate) fn queue_trace(args: std::fmt::Arguments<'_>) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if *ON.get_or_init(|| std::env::var_os("BLACKBEBE_TRACE_QUEUES").is_some())
        && COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 50000
    {
        crate::warn(args);
    }
}

struct CounterFilter {
    start: u64,
    end: u64,
    first_frame: u64,
}

fn counter_filter() -> Option<&'static CounterFilter> {
    static FILTER: std::sync::OnceLock<Option<CounterFilter>> = std::sync::OnceLock::new();
    FILTER.get_or_init(|| {
        let spec = std::env::var("BLACKBEBE_TRACE_QUEUE_COUNTERS").ok()?;
        let (range, first_frame) = spec.split_once('@')?;
        let (start, end) = range.split_once('-')?;
        let address = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok();
        let (start, end) = (address(start)?, address(end)?);
        if start >= end {
            return None;
        }
        Some(CounterFilter { start, end, first_frame: first_frame.parse().ok()? })
    }).as_ref()
}

fn counter_trace(queue: usize, address: u64, what: std::fmt::Arguments<'_>) {
    let Some(filter) = counter_filter() else { return };
    if !(filter.start..filter.end).contains(&address) {
        return;
    }
    use std::sync::atomic::Ordering::Relaxed;
    let frame = crate::present::PRESENTS.load(Relaxed);
    if frame < filter.first_frame {
        return;
    }
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = COUNT.fetch_add(1, Relaxed);
    if seq < 4096 {
        static SINCE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let micros = SINCE.get_or_init(std::time::Instant::now).elapsed().as_micros();
        crate::warn(format_args!("counter #{seq} frame {frame} queue {queue:#x} {address:#x}: {what} (trace +{micros} us)"));
    } else if seq == 4096 {
        crate::warn(format_args!("queue counter trace limit reached; later matching events are omitted"));
    }
}

fn park_counter_waits() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BLACKBEBE_PARK_COUNTER_WAITS").is_some_and(|v| v == "1"))
}

fn park_counter(target: Option<u64>, observed: Option<u64>, bytes: u8) {
    use windows_sys::Win32::System::Threading::{Sleep, WaitOnAddress};
    match (target, observed, bytes) {
        (Some(target), Some(value), 8) => unsafe {
            WaitOnAddress(target as *const _, (&value as *const u64).cast(), 8, 1);
        },
        (Some(target), Some(value), 4) => unsafe {
            let value = value as u32;
            WaitOnAddress(target as *const _, (&value as *const u32).cast(), 4, 1);
        },
        _ => unsafe { Sleep(1) },
    }
}

fn complete_in_order(queue: usize, pc_queue: ID3D12CommandQueue, fence: ID3D12Fence, watch: Arc<Watch>, receiver: mpsc::Receiver<(u64, Done)>) {
    let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.unwrap_or_default();
    let gpu_frequency = unsafe { pc_queue.GetTimestampFrequency() }.unwrap_or(0);
    let mut timestamp_mapping: Option<(ID3D12Resource, usize)> = None;
    queue_trace(format_args!("queue {queue:#x} host GPU timestamp frequency {gpu_frequency}"));
    while let Ok((at, done)) = receiver.recv() {
        let t = std::time::Instant::now();
        *watch.completer_since.lock().unwrap() = Some(t);
        wait_fence_reported(&fence, at, event, &watch);
        *watch.completer_since.lock().unwrap() = None;
        add(0, t);
        match done {
            Done::Write { address, value, bytes, release } => {
                let plain = matches!(&value, DoneValue::Plain(_));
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
                if let Some(target) = crate::gpupages::translate(address)
                    && let Some(v) = unsafe { store_counter(target, v, bytes) }
                {
                    let published_at = std::time::Instant::now();
                    if park_counter_waits() {
                        unsafe { windows_sys::Win32::System::Threading::WakeByAddressAll(target as *const _) };
                    }
                    if plain {
                        counter_trace(queue, address, format_args!("published {v:#x}/{bytes} at fence {at:#x} via {target:#x}"));
                    }
                    queue_trace(format_args!("queue {queue:#x} completed memory write at fence {at:#x}: {address:#x} (CPU {target:#x}) = {v:#x}, {bytes} bytes"));
                    let mut stored = STORED.lock().unwrap();
                    let m = stored.get_or_insert_with(std::collections::HashMap::new);
                    if let Some(previous) = m.get_mut(&address) {
                        if previous.at <= published_at {
                            *previous = CounterPublication { queue: watch.name.clone(), value: v, host_address: target, bytes, fence: at, at: published_at };
                        }
                    } else if m.len() < 4096 {
                        m.insert(address, CounterPublication { queue: watch.name.clone(), value: v, host_address: target, bytes, fence: at, at: published_at });
                    }
                } else {
                    if plain {
                        counter_trace(queue, address, format_args!("not published at fence {at:#x}: null GPU page or invalid width {bytes}"));
                    }
                    crate::warn(format_args!("queue {queue:#x} memory write at {address:#x} was not published (null GPU page or invalid width {bytes})"));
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
            Done::GuestReadback(work) => {
                if unsafe { fence.GetCompletedValue() } != u64::MAX { work.complete(); }
            }
            Done::Retain(resources) => drop(resources),
            Done::Pieces(pieces) => drop(pieces),
            Done::SelectorProbe(probe) => {
                if unsafe { fence.GetCompletedValue() } != u64::MAX { probe.complete_async(queue, at); }
            }
            Done::Mark(s) => {
                let _ = s.send(());
            }
        }
        watch.pending.lock().unwrap().pop_front();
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
    let cq = queue.clone();
    let cw = watch.clone();
    let to_completer = Completer { sender: to_completer_raw, watch: watch.clone() };
    let queue_id = queue.as_raw() as usize;
    std::thread::Builder::new().name("blackbebe queue completer".into()).spawn(move || complete_in_order(queue_id, cq, cf, cw, completer_rx)).expect("a completer thread");
    let event = unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.unwrap_or_default();
    let mut submitted = 0u64;
    let mut pending: Vec<Option<ID3D12CommandList>> = Vec::new();
    let captures = std::cell::RefCell::new(Vec::new());
    let pieces = std::cell::RefCell::new(Vec::new());
    let mut timestamp_ring = None;
    let mut timestamp_ring_failed = false;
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
            drop(q);
            let retained = std::mem::take(&mut *pieces.borrow_mut());
            if !retained.is_empty() {
                let _ = to_completer.send((*submitted, Done::Pieces(retained)));
            }
            for capture in captures.borrow_mut().drain(..) {
                let _ = to_completer.send((*submitted, Done::SelectorProbe(capture)));
            }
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
                        Op::Pc(piece) => {
                            pending.push(Some(piece.list.cast().expect("a PC command list")));
                            pieces.borrow_mut().push(piece);
                        }
                        Op::Deferred(work) => {
                            flush(&mut pending, &mut submitted);
                            let id = Arc::as_ptr(&work) as usize;
                            *watch.worker.lock().unwrap() = WorkerNow::Preparing { piece: id, since: std::time::Instant::now() };
                            match work.wait() {
                                Ok(piece) => {
                                    pending.push(Some(piece.list.cast().expect("a deferred PC command list")));
                                    pieces.borrow_mut().push(piece);
                                }
                                Err(why) => {
                                    *watch.worker.lock().unwrap() = WorkerNow::Failed;
                                    crate::warn(format_args!("queue {} stopped before native piece {id:#x}: {why}", watch.name));
                                    return;
                                }
                            }
                            *watch.worker.lock().unwrap() = WorkerNow::Busy;
                        }
                        Op::SelectorProbe(capture) => {
                            if let Some(list) = capture.claim() {
                                pending.push(Some(list));
                                captures.borrow_mut().push(capture);
                            }
                        }
                        Op::Synchronize => {
                            flush(&mut pending, &mut submitted);
                            drain(&mut submitted);
                        }
                        Op::Retain(resources) => {
                            flush(&mut pending, &mut submitted);
                            let at = mark(&mut submitted);
                            let _ = to_completer.send((at, Done::Retain(resources)));
                        }
                        Op::Indirect(call) => {
                            flush(&mut pending, &mut submitted);
                            drain(&mut submitted);
                            if let Err(why) = call.execute(&queue) {
                                crate::warn(format_args!("ExecuteIndirect: {why}"));
                            }
                        }
                        Op::Refresh(items) => crate::draw::refresh(&items),
                        Op::Copy { dst, src, bytes } => {
                            flush(&mut pending, &mut submitted);
                            drain(&mut submitted);
                            copy_memory(dst, src, bytes);
                        }
                        Op::GuestReadback(work) => {
                            flush(&mut pending, &mut submitted);
                            match work.submit(&queue) {
                                Ok(work) => {
                                    let at = mark(&mut submitted);
                                    let _ = to_completer.send((at, Done::GuestReadback(work)));
                                }
                                Err(why) => crate::warn(format_args!("guest readback could not be submitted: {why}")),
                            }
                        }
                        Op::ReadBack { from, bytes, dst } => {
                            flush(&mut pending, &mut submitted);
                            let at = mark(&mut submitted);
                            let _ = to_completer.send((at, Done::ReadBack { from, bytes, dst }));
                        }
                        Op::Write { address, value, bytes, flags, confirm } => {
                            flush(&mut pending, &mut submitted);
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
                            flush(&mut pending, &mut submitted);
                            let at = mark(&mut submitted);
                            let (s, r) = mpsc::channel();
                            let _ = to_completer.send((at, Done::Mark(s)));
                            let _ = r.recv();
                            let target = crate::gpupages::translate(address).map(|p| format!("{p:#x}")).unwrap_or_else(|| "unmapped".into());
                            queue_trace(format_args!("queue {queue_id:#x} memory wait after completed fence {at:#x}: {address:#x} (CPU {target}), func {func}, reference {reference:#x}, mask {mask:#x}, {bytes} bytes, flags {flags:#x}"));
                            counter_trace(queue_id, address, format_args!("started wait {reference:#x} func {func} at fence {at:#x} via {target}"));
                            let started = std::time::Instant::now();
                            let mut reported = false;
                            *watch.worker.lock().unwrap() = WorkerNow::Waiting { address, func, reference, bytes, since: started };
                            let mut last = None;
                            loop {
                                let target = crate::gpupages::translate(address);
                                let v = target.map(|target| unsafe { if bytes == 8 { (target as *const u64).read_volatile() } else { (target as *const u32).read_volatile() as u64 } });
                                last = v;
                                if v.is_some_and(|v| compare(func, v & mask, reference)) {
                                    break;
                                }
                                if !reported && started.elapsed() >= report_after() {
                                    reported = true;
                                    let completed = unsafe { fence.GetCompletedValue() };
                                    let value = v.map(|v| format!("{v:#x}")).unwrap_or_else(|| "unmapped".into());
                                    let seconds = started.elapsed().as_secs_f64();
                                    crate::warn(format_args!("queue {queue_id:#x} wait at {address:#x} (func {func}, reference {reference:#x}, mask {mask:#x}, {bytes} bytes) not satisfied after {seconds:.1} s: value {value}, host fence {completed:#x}/{submitted:#x}"));
                                    crate::diagnose::removed_after("a memory wait stalled for 5 s");
                                }
                                if park_counter_waits() && started.elapsed() >= std::time::Duration::from_micros(100) {
                                    park_counter(target, v, bytes);
                                } else {
                                    std::thread::yield_now();
                                }
                            }
                            counter_trace(queue_id, address, format_args!("finished wait {reference:#x}, observed {last:#x?}"));
                            if reported {
                                crate::warn(format_args!("queue {}: memory wait at {address:#x} satisfied after {:.1} s (value {last:?})", watch.name, started.elapsed().as_secs_f64()));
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
    fn diagnostic_counter_sample_never_reads_an_explicitly_null_page() {
        let v = super::sample_counter(0x7000, 8, |_| None, |_, _| panic!("unmapped GPU page was read"));
        assert_eq!(v, "unmapped GPU page");
        let v = super::sample_counter(0x7000, 4, |_| Some(0xb000), |target, bytes| {
            assert_eq!(target, 0xb000);
            bytes.copy_from_slice(&0xaabbccddu32.to_le_bytes());
            true
        });
        assert_eq!(v, "0xaabbccdd at CPU 0xb000");
    }

    #[test]
    fn counter_write_reports_only_the_bytes_it_published() {
        let mut cell = 0x1122334455667788u64;
        let address = (&mut cell as *mut u64) as u64;
        assert_eq!(unsafe { super::store_counter(address, 0x79aabbccdd, 4) }, Some(0xaabbccdd));
        assert_eq!(cell, 0x11223344aabbccdd);
        assert_eq!(unsafe { super::store_counter(address, 0x9876543210, 8) }, Some(0x9876543210));
        assert_eq!(cell, 0x9876543210);
        assert_eq!(unsafe { super::store_counter(address, 0, 2) }, None);
        assert_eq!(cell, 0x9876543210);
    }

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
    #[ignore]
    fn blocked_work_preserves_queue_order_without_blocking_other_queue() {
        use super::*;
        use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_QUEUE_DESC, ID3D12Device};
        let wait = std::time::Duration::from_secs(8);
        let mut device: Option<ID3D12Device> = None;
        unsafe {
            windows::Win32::Graphics::Direct3D12::D3D12CreateDevice(None::<&windows::core::IUnknown>, windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0, &mut device).unwrap();
        }
        let device = device.unwrap();
        let make = |name| {
            let native: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
            start_on(name, native, &device)
        };
        let queue = make("pending test");
        let other = make("independent test");
        let (send, receive) = mpsc::channel();
        let checkpoint = |worker: &Worker, mark: &'static str| {
            let send = send.clone();
            worker.send(Work::Then(Box::new(move || { let _ = send.send(mark); })));
        };
        checkpoint(&queue, "before");
        let (release, gate) = mpsc::channel();
        let gated = send.clone();
        queue.send(Work::Then(Box::new(move || {
            let _ = gated.send("waiting");
            match gate.recv_timeout(wait) {
                Ok(()) => { let _ = gated.send("released"); }
                Err(_) => { let _ = gated.send("timed out"); }
            }
        })));
        assert_eq!(receive.recv_timeout(wait).unwrap(), "before");
        assert_eq!(receive.recv_timeout(wait).unwrap(), "waiting");
        checkpoint(&queue, "after");
        checkpoint(&other, "other");
        assert_eq!(receive.recv_timeout(wait).unwrap(), "other");
        assert!(receive.try_recv().is_err());
        release.send(()).unwrap();
        assert_eq!(receive.recv_timeout(wait).unwrap(), "released");
        assert_eq!(receive.recv_timeout(wait).unwrap(), "after");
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
