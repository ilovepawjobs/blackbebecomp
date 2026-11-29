
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, slots};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::{D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE, ID3D12QueryHeap};

pub const SIZE: usize = 24;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct QueryHeapDesc {
    pub heap_type: u32,
    pub count: u32,
    pub node_mask: u32,
}

pub struct State {
    pub desc: QueryHeapDesc,
    pub pc: Option<ID3D12QueryHeap>,
}

pub fn pc_type(console: u32) -> u32 {
    match console {
        7 | 11 => 5,
        9 => 0,
        10 => 1,
        t => t,
    }
}

pub unsafe fn state(heap: *const Header) -> &'static State {
    unsafe { &*((heap as *const u8).add(16) as *const *const State).read() }
}

unsafe fn destroy(this: *mut Header) {
    unsafe {
        drop(Box::from_raw(((this as *const u8).add(16) as *const *mut State).read()));
        object::free_object(this, SIZE);
    }
}

fn kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "ID3D12QueryHeap",
        slots: slots::D3D12_QUERY_HEAP,
        iids: vec![slots::IID_D3D12_OBJECT, slots::IID_D3D12_DEVICE_CHILD, slots::IID_D3D12_PAGEABLE, slots::IID_D3D12_QUERY_HEAP],
        destroy,
        other: None,
        skip_void: None,
    })
}

fn table() -> *const usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| {
        let mut w = crate::common::object_slots();
        w.push((7, crate::common::get_device as *const () as usize));
        object::table(kind(), &w) as usize
    }) as *const usize
}

pub unsafe extern "system" fn create_query_heap(device: *mut Header, desc: *const QueryHeapDesc, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }).copied() else { return crate::E_INVALIDARG };
    let pc_desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE(pc_type(d.heap_type) as i32), Count: d.count, NodeMask: 0 };
    let mut pc: Option<ID3D12QueryHeap> = None;
    let r = unsafe { crate::device::state(device).pc.CreateQueryHeap(&pc_desc, &mut pc) };
    crate::trace(format_args!("CreateQueryHeap(type {}, {} queries) -> {}", d.heap_type, d.count, if r.is_ok() { "ok" } else { "the PC refused it" }));
    let object = object::new_object(table(), SIZE);
    unsafe { ((object as *mut u8).add(16) as *mut *mut State).write(Box::into_raw(Box::new(State { desc: d, pc }))) };
    unsafe { crate::common::hand_out(object, riid, out) }
}

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;

pub static BEGUN: AtomicU64 = AtomicU64::new(0);
pub static ENDED: AtomicU64 = AtomicU64::new(0);
pub static SPLIT: AtomicU64 = AtomicU64::new(0);
pub static RESOLVED: AtomicU64 = AtomicU64::new(0);
pub static COPIED_BACK: AtomicU64 = AtomicU64::new(0);
pub static REFUSED: AtomicU64 = AtomicU64::new(0);
pub static NONZERO: AtomicU64 = AtomicU64::new(0);

fn refuse(why: std::fmt::Arguments) {
    if REFUSED.fetch_add(1, Relaxed) < 8 {
        crate::warn(format_args!("a query call is not made: {why}"));
    }
}

unsafe fn pc_query(heap: *mut Header, ty: u32, what: &str) -> Option<(ID3D12QueryHeap, i32)> {
    if heap.is_null() {
        refuse(format_args!("{what} with no query heap"));
        return None;
    }
    let Some(pc) = (unsafe { state(heap) }).pc.clone() else {
        refuse(format_args!("{what} on a query heap the PC refused"));
        return None;
    };
    if ty > 3 {
        refuse(format_args!("{what} of query type {ty} (stream-out statistics or the console's predication status: no PC form written)"));
        return None;
    }
    Some((pc, ty as i32))
}

pub unsafe extern "system" fn begin_query(list: *mut Header, heap: *mut Header, ty: u32, index: u32) {
    let Some((pc, ty)) = (unsafe { pc_query(heap, ty, "BeginQuery") }) else { return };
    if ty == 2 {
        return;
    }
    let s = unsafe { crate::list::state(list) };
    let mut r = s.rec.lock().unwrap();
    let Some(c) = r.current.clone() else { return };
    unsafe { c.BeginQuery(&pc, D3D12_QUERY_TYPE(ty), index) };
    r.open_queries.push((pc, ty, index));
    BEGUN.fetch_add(1, Relaxed);
    crate::diagnose::removed_at(|| format!("recording BeginQuery (type {ty}, index {index})"));
}

pub unsafe extern "system" fn end_query(list: *mut Header, heap: *mut Header, ty: u32, index: u32) {
    let Some((pc, ty)) = (unsafe { pc_query(heap, ty, "EndQuery") }) else { return };
    let s = unsafe { crate::list::state(list) };
    let mut r = s.rec.lock().unwrap();
    let Some(c) = r.current.clone() else { return };
    let raw = windows::core::Interface::as_raw(&pc);
    let open = r.open_queries.iter().position(|(h, t, i)| windows::core::Interface::as_raw(h) == raw && *t == ty && *i == index);
    match open {
        Some(k) => {
            r.open_queries.remove(k);
        }
        None if ty != 2 => return,
        None => {}
    }
    unsafe { c.EndQuery(&pc, D3D12_QUERY_TYPE(ty), index) };
    ENDED.fetch_add(1, Relaxed);
}

static POOL: std::sync::Mutex<Vec<(ID3D12Resource, u64)>> = std::sync::Mutex::new(Vec::new());

pub fn copy_back(kind: &str) -> bool {
    static MODE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let m = MODE.get_or_init(|| std::env::var("BLACKBEBE_COPY_BACK").unwrap_or_default());
    m == "1" || m == kind
}

pub fn read_back_buffer(bytes: u64) -> Option<ID3D12Resource> {
    let want = bytes.next_multiple_of(65536);
    {
        let mut p = POOL.lock().unwrap();
        if let Some(k) = p.iter().position(|(_, n)| *n == want) {
            return Some(p.swap_remove(k).0);
        }
    }
    let device = crate::device::device()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: want, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    if let Err(e) = unsafe { crate::device::state(device).pc.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut r) } {
        refuse(format_args!("a read-back buffer of {want} bytes: {e}"));
        return None;
    }
    r
}

fn result_bytes(ty: i32) -> u64 {
    if ty == 3 { std::mem::size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>() as u64 } else { 8 }
}

pub unsafe extern "system" fn resolve_query_data(list: *mut Header, heap: *mut Header, ty: u32, start: u32, count: u32, dest: *mut Header, offset: u64) {
    let Some((pc, ty)) = (unsafe { pc_query(heap, ty, "ResolveQueryData") }) else { return };
    if dest.is_null() || count == 0 {
        return;
    }
    let (heap_count, d) = unsafe { (state(heap).desc.count, crate::resource::state(dest)) };
    let bytes = count as u64 * result_bytes(ty);
    if start as u64 + count as u64 > heap_count as u64 {
        refuse(format_args!("ResolveQueryData of queries {start}..+{count} of a heap of {heap_count}"));
        return;
    }
    if d.desc.dimension != 1 || offset.checked_add(bytes).is_none_or(|end| end > d.desc.width) {
        refuse(format_args!("ResolveQueryData of {bytes} bytes at {offset} of a destination of {} bytes (dimension {})", d.desc.width, d.desc.dimension));
        return;
    }
    if !copy_back("queries") {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            crate::warn(format_args!("query results are not copied back to the title (BLACKBEBE_COPY_BACK=1 or =queries turns it on); first ResolveQueryData: type {ty}, queries {start}..+{count}, {bytes} bytes to title address {:#x}; callers {:x?}", d.va + offset, crate::draw::caller_addresses(8)));
        }
        return;
    }
    let Some(buffer) = read_back_buffer(bytes) else { return };
    let s = unsafe { crate::list::state(list) };
    if crate::list::with_current(s, |c| unsafe { c.ResolveQueryData(&pc, D3D12_QUERY_TYPE(ty), start, count, &buffer, 0) }).is_none() {
        return;
    }
    RESOLVED.fetch_add(count as u64, Relaxed);
    crate::diagnose::removed_at(|| format!("recording ResolveQueryData (type {ty}, queries {start}..+{count} of {heap_count}, {bytes} bytes)"));
    crate::list::push(list, crate::sched::Op::ReadBack { from: buffer, bytes, dst: d.va + offset });
}

pub fn read_back(from: ID3D12Resource, bytes: u64, dst: u64) {
    let mut p = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: bytes as usize };
    if unsafe { from.Map(0, Some(&range), Some(&mut p)) }.is_err() || p.is_null() {
        refuse(format_args!("a read-back buffer could not be mapped"));
        return;
    }
    let page = crate::gpupages::PAGE;
    let mut done = 0u64;
    while done < bytes {
        let a = dst + done;
        let n = (bytes - done).min(page - a % page);
        match crate::gpupages::translate(a) {
            Some(cpu) => unsafe { std::ptr::copy_nonoverlapping((p as *const u8).add(done as usize), cpu as *mut u8, n as usize) },
            None => refuse(format_args!("query results for {a:#x}: the title has no memory there")),
        }
        done += n;
    }
    let nonzero = (0..bytes / 8).filter(|k| unsafe { (p as *const u64).add(*k as usize).read_unaligned() } != 0).count();
    NONZERO.fetch_add(nonzero as u64, Relaxed);
    COPIED_BACK.fetch_add(bytes, Relaxed);
    unsafe { from.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
    let width = unsafe { from.GetDesc() }.Width;
    let mut pool = POOL.lock().unwrap();
    if pool.len() < 64 && width <= 1 << 20 {
        pool.push((from, width));
    }
}
