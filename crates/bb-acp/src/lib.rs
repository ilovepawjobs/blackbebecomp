
#![allow(non_snake_case)]

mod opus;
pub mod xapu;
pub mod xdsp;

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub type HRESULT = i32;
pub type ApuAddress = u32;

const S_OK: HRESULT = 0;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const fn apu_error(n: u32) -> HRESULT {
    (0x8000_0000 | (0xACA << 16) | n) as i32
}
const fn acp_error(n: u32) -> HRESULT {
    (0x8000_0000 | (0xAC8 << 16) | n) as i32
}
const APU_E_HEAP_ALREADY_ALLOCATED: HRESULT = apu_error(1);
const ACP_E_ALREADY_ALLOCATED: HRESULT = acp_error(0x001);
const ACP_E_NOT_ALLOCATED: HRESULT = acp_error(0x002);
const ACP_E_QUEUE_FULL: HRESULT = acp_error(0x003);
const ACP_E_MESSAGE_ALREADY_REGISTERED: HRESULT = acp_error(0x005);
const ACP_E_MESSAGE_NOT_REGISTERED: HRESULT = acp_error(0x006);
const ACP_E_ALREADY_CONNECTED: HRESULT = acp_error(0x009);
const ACP_E_NOT_CONNECTED: HRESULT = acp_error(0x00a);
const ACP_E_STILL_CONNECTED: HRESULT = acp_error(0x010);

const APU_ALLOC_CACHED: u32 = 1;
const APU_ALLOC_NONCACHED: u32 = 2;

fn trace(line: std::fmt::Arguments) {
    eprintln!("acp: {line}");
}

const APU_BASE: u32 = 0x0010_0000;
const DEFAULT_CACHED: u32 = 64 << 20;
const DEFAULT_NONCACHED: u32 = 0x12_0000;

struct Region {
    start: u32,
    end: u32,
    free: BTreeMap<u32, u32>,
}

impl Region {
    fn new(start: u32, end: u32) -> Region {
        let mut free = BTreeMap::new();
        if end > start {
            free.insert(start, end - start);
        }
        Region { start, end, free }
    }

    fn take(&mut self, size: u32, align: u32) -> Option<u32> {
        let (at, run, len) = self.free.iter().find_map(|(&at, &len)| {
            let aligned = (APU_BASE + at).next_multiple_of(align) - APU_BASE;
            (aligned + size <= at + len).then_some((aligned, at, len))
        })?;
        self.free.remove(&run);
        if at > run {
            self.free.insert(run, at - run);
        }
        if at + size < run + len {
            self.free.insert(at + size, run + len - (at + size));
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut len: u32) {
        if let Some((&prev, &plen)) = self.free.range(..at).next_back() {
            if prev + plen == at {
                self.free.remove(&prev);
                at = prev;
                len += plen;
            }
        }
        if let Some(&next_len) = self.free.get(&(at + len)) {
            self.free.remove(&(at + len));
            len += next_len;
        }
        self.free.insert(at, len);
    }
}

struct Heap {
    base: *mut u8,
    size: u32,
    cached: Region,
    noncached: Region,
    blocks: BTreeMap<u32, (u32, bool)>,
}

unsafe impl Send for Heap {}

static HEAP: Mutex<Option<Heap>> = Mutex::new(None);

fn create(cached: u32, noncached: u32) -> Result<(), HRESULT> {
    let mut h = HEAP.lock().unwrap();
    if h.is_some() {
        return Err(APU_E_HEAP_ALREADY_ALLOCATED);
    }
    let noncached = if noncached == 0 { DEFAULT_NONCACHED } else { noncached };
    let cached_len = cached.next_multiple_of(65536);
    let size = cached_len.checked_add(noncached.next_multiple_of(65536)).ok_or(E_INVALIDARG)?;
    let layout = std::alloc::Layout::from_size_align(size as usize, 65536).map_err(|_| E_INVALIDARG)?;
    let base = unsafe { std::alloc::alloc_zeroed(layout) };
    if base.is_null() {
        return Err(E_OUTOFMEMORY);
    }
    trace(format_args!("APU heap: {cached} bytes cached, {noncached} bytes non-cached"));
    *h = Some(Heap { base, size, cached: Region::new(0, cached_len), noncached: Region::new(cached_len, size), blocks: BTreeMap::new() });
    Ok(())
}

fn ensure() {
    if HEAP.lock().unwrap().is_none() {
        let _ = create(DEFAULT_CACHED, DEFAULT_NONCACHED);
    }
}

pub unsafe extern "system" fn ApuCreateHeap(cached: u32, noncached: u32) -> HRESULT {
    if cached == 0 {
        return E_INVALIDARG;
    }
    match create(cached, noncached) {
        Ok(()) => S_OK,
        Err(e) => e,
    }
}

fn alloc(size: u32, align: u32, cached: bool) -> Result<(*mut u8, ApuAddress), HRESULT> {
    ensure();
    let mut g = HEAP.lock().unwrap();
    let h = g.as_mut().unwrap();
    let region = if cached { &mut h.cached } else { &mut h.noncached };
    let at = region.take(size, align).ok_or(E_OUTOFMEMORY)?;
    h.blocks.insert(at, (size, cached));
    let p = unsafe { h.base.add(at as usize) };
    unsafe { std::ptr::write_bytes(p, 0, size as usize) };
    Ok((p, APU_BASE + at))
}

pub unsafe extern "system" fn ApuAlloc(va: *mut *mut c_void, pa: *mut ApuAddress, size: u32, align: u32, flags: u32) -> HRESULT {
    if va.is_null() || size == 0 || align == 0 || align & 3 != 0 || !align.is_power_of_two() || (flags != APU_ALLOC_CACHED && flags != APU_ALLOC_NONCACHED) {
        if !va.is_null() {
            unsafe { va.write(std::ptr::null_mut()) };
        }
        return E_INVALIDARG;
    }
    let r = alloc(size, align, flags == APU_ALLOC_CACHED);
    unsafe {
        match r {
            Ok((p, a)) => {
                va.write(p as *mut c_void);
                if !pa.is_null() {
                    pa.write(a);
                }
                S_OK
            }
            Err(e) => {
                va.write(std::ptr::null_mut());
                if !pa.is_null() {
                    pa.write(0);
                }
                e
            }
        }
    }
}

pub unsafe extern "system" fn ApuFree(va: *mut c_void) {
    let mut g = HEAP.lock().unwrap();
    let Some(h) = g.as_mut() else { return };
    let at = (va as usize).wrapping_sub(h.base as usize);
    if at >= h.size as usize {
        return;
    }
    if let Some((size, cached)) = h.blocks.remove(&(at as u32)) {
        if cached { h.cached.give(at as u32, size) } else { h.noncached.give(at as u32, size) }
    }
}

fn block_of(h: &Heap, at: u32) -> Option<(u32, u32)> {
    let (&start, &(size, _)) = h.blocks.range(..=at).next_back()?;
    (at < start + size).then_some((start, size))
}

pub unsafe extern "system" fn ApuMapVirtualAddress(va: *const c_void) -> ApuAddress {
    let g = HEAP.lock().unwrap();
    let Some(h) = g.as_ref() else { return 0 };
    let at = (va as usize).wrapping_sub(h.base as usize);
    if at >= h.size as usize || block_of(h, at as u32).is_none() {
        return 0;
    }
    APU_BASE + at as u32
}

pub unsafe extern "system" fn ApuMapApuAddress(pa: ApuAddress) -> *mut c_void {
    map_apu(pa).map(|p| p as *mut c_void).unwrap_or(std::ptr::null_mut())
}

fn map_apu(pa: ApuAddress) -> Option<*mut u8> {
    let g = HEAP.lock().unwrap();
    let h = g.as_ref()?;
    let at = pa.checked_sub(APU_BASE)?;
    block_of(h, at)?;
    Some(unsafe { h.base.add(at as usize) })
}

pub unsafe extern "system" fn ApuIsVirtualAddressValid(va: *const c_void, align: u32) -> bool {
    let pa = unsafe { ApuMapVirtualAddress(va) };
    pa != 0 && (align == 0 || pa % align == 0)
}

pub unsafe extern "system" fn ApuHeapGetState(state: *mut u32, flags: u32) -> HRESULT {
    if state.is_null() || (flags != APU_ALLOC_CACHED && flags != APU_ALLOC_NONCACHED) {
        return E_INVALIDARG;
    }
    let g = HEAP.lock().unwrap();
    let Some(h) = g.as_ref() else { return apu_error(2) };
    let cached = flags == APU_ALLOC_CACHED;
    let r = if cached { &h.cached } else { &h.noncached };
    let free: u32 = r.free.values().sum();
    let largest = r.free.values().copied().max().unwrap_or(0);
    let (count, allocated) = h.blocks.values().filter(|(_, c)| *c == cached).fold((0u32, 0u32), |(n, b), (s, _)| (n + 1, b + s));
    let lost = (r.end - r.start).saturating_sub(free + allocated);
    unsafe {
        for (i, v) in [free, allocated, lost, largest, count].into_iter().enumerate() {
            state.add(i).write(v);
        }
    }
    S_OK
}

const CONTEXT_SIZES: [u32; 6] = [32, 160, 32, 16, 64, 32];
const CONTEXT_MAXIMA: [u32; 6] = [4096, 4096, 4096, 4096, 512, 3584];

static CONTEXTS: Mutex<Option<Vec<usize>>> = Mutex::new(None);

pub unsafe extern "system" fn AcpHalAllocateShapeContexts(contexts: *mut u8) -> HRESULT {
    if contexts.is_null() {
        return E_INVALIDARG;
    }
    let counts: Vec<u32> = (0..6).map(|i| unsafe { (contexts.add(i * 4) as *const u32).read_unaligned() }).collect();
    if counts.iter().zip(CONTEXT_MAXIMA).any(|(c, m)| *c > m) {
        return E_INVALIDARG;
    }
    if (counts[0] != 0 || counts[5] != 0) && counts[0] != counts[4] + counts[5] {
        return E_INVALIDARG;
    }
    let mut c = CONTEXTS.lock().unwrap();
    if c.is_some() {
        return ACP_E_ALREADY_ALLOCATED;
    }
    let mut arrays = Vec::new();
    for i in 0..6 {
        let bytes = counts[i] * CONTEXT_SIZES[i];
        let (p, a) = if bytes == 0 {
            (std::ptr::null_mut(), 0)
        } else {
            match alloc(bytes, 64, false) {
                Ok(v) => v,
                Err(e) => {
                    for p in arrays {
                        unsafe { ApuFree(p as *mut c_void) };
                    }
                    return e;
                }
            }
        };
        unsafe {
            (contexts.add(24 + i * 8) as *mut *mut u8).write_unaligned(p);
            (contexts.add(72 + i * 4) as *mut u32).write_unaligned(a);
        }
        if !p.is_null() {
            arrays.push(p as usize);
        }
    }
    trace(format_args!("SHAPE contexts: SRC {}, EQ/Comp {}, Filt/Vol {}, DMA {}, XMA {}, PCM {}", counts[0], counts[1], counts[2], counts[3], counts[4], counts[5]));
    *c = Some(arrays);
    S_OK
}

pub unsafe extern "system" fn AcpHalReleaseShapeContexts() -> HRESULT {
    if ACP.lock().unwrap().as_ref().is_some_and(|a| a.connected) {
        return ACP_E_STILL_CONNECTED;
    }
    let Some(arrays) = CONTEXTS.lock().unwrap().take() else { return ACP_E_NOT_ALLOCATED };
    for p in arrays {
        unsafe { ApuFree(p as *mut c_void) };
    }
    S_OK
}

const AUDIO_FRAME: Duration = Duration::from_nanos(2_666_667);
const ASAP: u32 = 0xFFFF_FFFF;
const NEXT_FRAME: u32 = 0;

const CMD_LOAD_SHAPE_FLOWGRAPH: u32 = 1;
const CMD_REGISTER_MESSAGE: u32 = 2;
const CMD_UNREGISTER_MESSAGE: u32 = 3;
const CMD_START_FLOWGRAPH: u32 = 4;
const CMD_LAST: u32 = 27;

const MSG_AUDIO_FRAME_START: u32 = 0x01;
const MSG_FLOWGRAPH_COMPLETED: u32 = 0x02;
const MSG_COMMAND_COMPLETED: u32 = 0x10;
const MSG_ERROR: u32 = 0x40;
const MSG_DISCONNECTED: u32 = 0x80;
const MSG_MASK: u32 = 0xFF;

const MESSAGE_SIZE: usize = 28;

struct Command {
    kind: u32,
    id: u64,
    frame: u32,
    data: [u8; 16],
    notification: ApuAddress,
}

struct Flowgraph {
    address: ApuAddress,
    persist: bool,
    waiting: bool,
}

struct Acp {
    connected: bool,
    capacity_commands: usize,
    capacity_messages: usize,
    commands: VecDeque<Command>,
    messages: VecDeque<[u8; MESSAGE_SIZE]>,
    dropped: u32,
    registered: u32,
    frame: u32,
    flowgraphs: Vec<Flowgraph>,
    since: Instant,
}

static ACP: Mutex<Option<Acp>> = Mutex::new(None);

impl Acp {
    fn message(&mut self, kind: u32, data: &[u8]) {
        if self.registered & kind == 0 {
            return;
        }
        if self.messages.len() >= self.capacity_messages {
            self.dropped += 1;
            return;
        }
        let mut m = [0u8; MESSAGE_SIZE];
        m[0..4].copy_from_slice(&kind.to_le_bytes());
        m[4..8].copy_from_slice(&self.dropped.to_le_bytes());
        m[8..12].copy_from_slice(&(self.since.elapsed().as_micros() as u32).to_le_bytes());
        m[12..12 + data.len()].copy_from_slice(data);
        self.dropped = 0;
        self.messages.push_back(m);
    }

    fn error(&mut self, code: HRESULT, additional: u32) {
        let mut d = [0u8; 8];
        d[0..4].copy_from_slice(&code.to_le_bytes());
        d[4..8].copy_from_slice(&additional.to_le_bytes());
        self.message(MSG_ERROR, &d);
    }

    fn run(&mut self, c: Command) {
        let word = |at: usize| u32::from_le_bytes(c.data[at..at + 4].try_into().unwrap());
        match c.kind {
            CMD_REGISTER_MESSAGE => {
                let m = word(0) & MSG_MASK;
                if self.registered & m == m && m != 0 {
                    self.error(ACP_E_MESSAGE_ALREADY_REGISTERED, m);
                }
                self.registered |= m;
            }
            CMD_UNREGISTER_MESSAGE => {
                let m = word(0) & MSG_MASK;
                if self.registered & m != m {
                    self.error(ACP_E_MESSAGE_NOT_REGISTERED, m);
                }
                self.registered &= !m;
            }
            CMD_LOAD_SHAPE_FLOWGRAPH => {
                self.flowgraphs.push(Flowgraph { address: word(4), persist: word(8) == 1, waiting: word(12) == 1 });
            }
            CMD_START_FLOWGRAPH => {
                for f in &mut self.flowgraphs {
                    f.waiting = false;
                }
            }
            _ => {}
        }
        if c.notification != 0 {
            if let Some(p) = map_apu(c.notification) {
                unsafe { (p as *mut u32).write_volatile(1) };
            }
        }
        if c.id != 0 {
            let mut d = [0u8; 16];
            d[0..4].copy_from_slice(&c.kind.to_le_bytes());
            d[4..12].copy_from_slice(&c.id.to_le_bytes());
            d[12..16].copy_from_slice(&self.frame.to_le_bytes());
            self.message(MSG_COMMAND_COMPLETED, &d);
        }
    }

    fn tick(&mut self) {
        let frame = self.frame;
        self.message(MSG_AUDIO_FRAME_START, &frame.to_le_bytes());
        let mut later = VecDeque::new();
        while let Some(c) = self.commands.pop_front() {
            let due = c.frame == ASAP || c.frame == NEXT_FRAME || c.frame.wrapping_sub(frame) as i32 <= 0;
            if due { self.run(c) } else { later.push_back(c) }
        }
        self.commands = later;
        let done: Vec<ApuAddress> = self.flowgraphs.iter().filter(|f| !f.waiting).map(|f| f.address).collect();
        for a in done {
            self.message(MSG_FLOWGRAPH_COMPLETED, &a.to_le_bytes());
        }
        self.flowgraphs.retain(|f| f.persist || f.waiting);
    }
}

fn clock() {
    let start = Instant::now();
    let mut n: u64 = 0;
    loop {
        n += 1;
        let next = start + AUDIO_FRAME * n as u32;
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        let mut g = ACP.lock().unwrap();
        let Some(a) = g.as_mut() else { continue };
        if !a.connected {
            continue;
        }
        a.frame = a.frame.wrapping_add(1);
        a.tick();
    }
}

#[repr(C)]
struct Object {
    vtable: *const *const (),
}

struct Table([*const (); 6]);
unsafe impl Sync for Table {}

static VTABLE: Table = Table([
    connect as *const (),
    disconnect as *const (),
    submit_command as *const (),
    pop_message as *const (),
    get_num_messages as *const (),
    release as *const (),
]);

pub unsafe extern "system" fn AcpHalCreate(out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    ensure();
    let o = Box::into_raw(Box::new(Object { vtable: VTABLE.0.as_ptr() }));
    unsafe { out.write(o as *mut c_void) };
    S_OK
}

unsafe extern "system" fn connect(_this: *mut Object, commands: u32, messages: u32) -> HRESULT {
    if commands == 0 {
        return E_INVALIDARG;
    }
    static CLOCK: OnceLock<()> = OnceLock::new();
    let mut g = ACP.lock().unwrap();
    if g.as_ref().is_some_and(|a| a.connected) {
        return ACP_E_ALREADY_CONNECTED;
    }
    *g = Some(Acp {
        connected: true,
        capacity_commands: commands as usize,
        capacity_messages: messages as usize,
        commands: VecDeque::new(),
        messages: VecDeque::new(),
        dropped: 0,
        registered: 0,
        frame: 0,
        flowgraphs: Vec::new(),
        since: Instant::now(),
    });
    drop(g);
    CLOCK.get_or_init(|| {
        std::thread::Builder::new().name("blackbebe audio frame clock".into()).spawn(clock).expect("the audio clock thread");
    });
    trace(format_args!("Connect({commands} commands, {messages} messages): audio frames every 2.667 ms (no sound yet)"));
    S_OK
}

unsafe extern "system" fn disconnect(_this: *mut Object) -> HRESULT {
    let mut g = ACP.lock().unwrap();
    let Some(a) = g.as_mut().filter(|a| a.connected) else { return ACP_E_NOT_CONNECTED };
    a.connected = false;
    a.commands.clear();
    a.flowgraphs.clear();
    a.message(MSG_DISCONNECTED, &[]);
    S_OK
}

unsafe extern "system" fn submit_command(_this: *mut Object, kind: u32, id: u64, frame: u32, data: *const u8, notification: ApuAddress) -> HRESULT {
    if !(1..=CMD_LAST).contains(&kind) {
        return E_INVALIDARG;
    }
    let needs = match kind {
        CMD_LOAD_SHAPE_FLOWGRAPH => 16,
        CMD_REGISTER_MESSAGE | CMD_UNREGISTER_MESSAGE => 4,
        _ => 0,
    };
    if needs > 0 && data.is_null() {
        return E_INVALIDARG;
    }
    let mut copy = [0u8; 16];
    if needs > 0 {
        unsafe { std::ptr::copy_nonoverlapping(data, copy.as_mut_ptr(), needs) };
    }
    let mut g = ACP.lock().unwrap();
    let Some(a) = g.as_mut().filter(|a| a.connected) else { return ACP_E_NOT_CONNECTED };
    if a.commands.len() >= a.capacity_commands {
        return ACP_E_QUEUE_FULL;
    }
    let c = Command { kind, id, frame, data: copy, notification };
    if frame == ASAP && matches!(kind, CMD_REGISTER_MESSAGE | CMD_UNREGISTER_MESSAGE) {
        a.run(c);
    } else {
        a.commands.push_back(c);
    }
    S_OK
}

unsafe extern "system" fn pop_message(_this: *mut Object, out: *mut u8) -> bool {
    if out.is_null() {
        return false;
    }
    let mut g = ACP.lock().unwrap();
    let Some(m) = g.as_mut().and_then(|a| a.messages.pop_front()) else { return false };
    unsafe { std::ptr::copy_nonoverlapping(m.as_ptr(), out, MESSAGE_SIZE) };
    true
}

unsafe extern "system" fn get_num_messages(_this: *mut Object) -> u32 {
    ACP.lock().unwrap().as_ref().map(|a| a.messages.len() as u32).unwrap_or(0)
}

unsafe extern "system" fn release(this: *mut Object) {
    if !this.is_null() {
        drop(unsafe { Box::from_raw(this) });
    }
}

pub fn export(name: &str) -> Option<usize> {
    Some(match name {
        "ApuCreateHeap" => ApuCreateHeap as *const () as usize,
        "ApuAlloc" => ApuAlloc as *const () as usize,
        "ApuFree" => ApuFree as *const () as usize,
        "ApuMapVirtualAddress" => ApuMapVirtualAddress as *const () as usize,
        "ApuMapApuAddress" => ApuMapApuAddress as *const () as usize,
        "ApuIsVirtualAddressValid" => ApuIsVirtualAddressValid as *const () as usize,
        "ApuHeapGetState" => ApuHeapGetState as *const () as usize,
        "AcpHalCreate" => AcpHalCreate as *const () as usize,
        "AcpHalAllocateShapeContexts" => AcpHalAllocateShapeContexts as *const () as usize,
        "AcpHalReleaseShapeContexts" => AcpHalReleaseShapeContexts as *const () as usize,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_allocates_maps_and_frees() {
        unsafe {
            assert_eq!(ApuCreateHeap(1 << 20, 0), S_OK);
            assert_eq!(ApuCreateHeap(1 << 20, 0), APU_E_HEAP_ALREADY_ALLOCATED);
            let mut va = std::ptr::null_mut();
            let mut pa = 0;
            assert_eq!(ApuAlloc(&mut va, &mut pa, 1000, 256, APU_ALLOC_CACHED), S_OK);
            assert_eq!(pa % 256, 0);
            assert_eq!(ApuMapVirtualAddress(va), pa);
            assert_eq!(ApuMapApuAddress(pa + 10), (va as *mut u8).add(10) as *mut c_void);
            assert!(ApuIsVirtualAddressValid(va, 256));
            assert_eq!(ApuAlloc(&mut va, &mut pa, 0, 4, APU_ALLOC_CACHED), E_INVALIDARG);
            let mut vb = std::ptr::null_mut();
            assert_eq!(ApuAlloc(&mut vb, &mut pa, 64, 4, APU_ALLOC_NONCACHED), S_OK);
            ApuFree(vb);
            assert_eq!(ApuMapVirtualAddress(vb), 0);
            let mut ctx = [0u8; 96];
            ctx[16..20].copy_from_slice(&4u32.to_le_bytes());
            ctx[0..4].copy_from_slice(&4u32.to_le_bytes());
            assert_eq!(AcpHalAllocateShapeContexts(ctx.as_mut_ptr()), S_OK);
            assert_ne!(u32::from_le_bytes(ctx[88..92].try_into().unwrap()), 0);
            assert_eq!(AcpHalAllocateShapeContexts(ctx.as_mut_ptr()), ACP_E_ALREADY_ALLOCATED);
        }
    }
}
