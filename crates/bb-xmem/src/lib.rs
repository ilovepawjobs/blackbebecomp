
#![allow(non_snake_case)]

pub mod heap;
pub mod physical;
pub mod watch;

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, SetLastError};
use windows_sys::Win32::System::Memory::{
    MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_READWRITE,
    VirtualAlloc2, VirtualFree, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub const XMEM_CPU: u64 = 0x1;
pub const XMEM_GRAPHICS: u64 = 0x3;
pub const XMEM_GRAPHICS_32BIT_ADDRESS: u64 = 0x7;
pub const XMEM_TOOL: u64 = 0x10;
pub const XMEM_MAPPABLE: u64 = 0x20;
pub const XMEM_2MB_ALIGN: u64 = 0x40;
pub const XMEM_BANDWIDTH_MASK: u64 = 0x380;
pub const XMEM_ADDRESS_BITS_MASK: u64 = 0x7000;
pub const XMEM_2MB_CLUSTERS: u64 = 0x2000_0000;
pub const MEM_TOP_DOWN: u32 = 0x10_0000;
pub const MEM_2MB_PAGES: u32 = 0x2000_0000;
pub const MEM_64K_PAGES: u32 = 0x2040_0000;
pub const MEM_PHYSICAL: u32 = 0x0040_0000;
pub const PAGE_GRAPHICS_NOACCESS: u32 = 0x0800;
pub const PAGE_GRAPHICS_READONLY: u32 = 0x1000;
pub const PAGE_GRAPHICS_READWRITE: u32 = 0x2000;
pub const PAGE_GRAPHICS_EXECUTE: u32 = 0x4000;
pub const PAGE_GRAPHICS_EXECUTE_READ: u32 = 0x8000;
pub const PAGE_GRAPHICS_EXECUTE_READWRITE: u32 = 0x1_0000;
pub const PAGE_GRAPHICS_COHERENT: u32 = 0x2_0000;
pub const PAGE_GRAPHICS_NOCACHE: u32 = 0x4_0000;
pub const PAGE_NOCACHE: u32 = 0x200;
pub const PAGE_WRITECOMBINE: u32 = 0x400;
const PAGE_GRAPHICS_ACCESS: u32 = PAGE_GRAPHICS_READONLY
    | PAGE_GRAPHICS_READWRITE
    | PAGE_GRAPHICS_EXECUTE
    | PAGE_GRAPHICS_EXECUTE_READ
    | PAGE_GRAPHICS_EXECUTE_READWRITE;

pub const KB64: usize = 64 * 1024;
pub const MB2: usize = 2 * 1024 * 1024;
pub(crate) const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;
pub(crate) const MEM_PRESERVE_PLACEHOLDER: u32 = 0x2;

pub fn cpu_protection(protect: u32) -> u32 {
    let cpu = protect & 0x1FF;
    if cpu == 0 || cpu == PAGE_NOACCESS {
        if protect & PAGE_GRAPHICS_ACCESS != 0 { PAGE_READWRITE } else { PAGE_NOACCESS }
    } else {
        cpu
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Virtual,
    Mappable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub generation: u64,
    pub base: usize,
    pub size: usize,
    pub xmem_flags: u64,
    pub protect: u32,
    pub page: usize,
    pub kind: Kind,
}

impl Region {
    pub fn graphics(&self) -> bool {
        self.xmem_flags & 0x2 != 0
    }

    pub fn gpu_optimal(&self) -> bool {
        gpu_optimal(self.xmem_flags)
    }
}

pub fn gpu_optimal(xmem_flags: u64) -> bool {
    match xmem_flags & XMEM_BANDWIDTH_MASK {
        0 => xmem_flags & 0x2 != 0,
        0x280 | 0x380 => true,
        _ => false,
    }
}

static REGIONS: Mutex<BTreeMap<usize, Region>> = Mutex::new(BTreeMap::new());

pub fn regions() -> Vec<Region> {
    REGIONS.lock().unwrap().values().copied().collect()
}

pub fn region_at(address: usize) -> Option<Region> {
    let r = REGIONS.lock().unwrap();
    r.range(..=address).next_back().map(|(_, r)| *r).filter(|r| address < r.base + r.size)
}

pub(crate) fn register(mut region: Region) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    region.generation = NEXT.fetch_add(1, Relaxed);
    REGIONS.lock().unwrap().insert(region.base, region);
}

pub(crate) fn unregister(base: usize) -> Option<Region> {
    REGIONS.lock().unwrap().remove(&base)
}

static COMMITTED: AtomicU64 = AtomicU64::new(0);
static COMMITTED_GPU_OPTIMAL: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);

pub(crate) fn charge(bytes: u64, gpu_optimal: bool) {
    let now = COMMITTED.fetch_add(bytes, Relaxed) + bytes;
    PEAK.fetch_max(now, Relaxed);
    if gpu_optimal {
        COMMITTED_GPU_OPTIMAL.fetch_add(bytes, Relaxed);
    }
}

pub fn committed() -> (u64, u64) {
    (COMMITTED.load(Relaxed), PEAK.load(Relaxed))
}

pub(crate) fn uncharge(bytes: u64, gpu_optimal: bool) {
    let _ = COMMITTED.try_update(Relaxed, Relaxed, |c| Some(c.saturating_sub(bytes)));
    if gpu_optimal {
        let _ = COMMITTED_GPU_OPTIMAL.try_update(Relaxed, Relaxed, |c| Some(c.saturating_sub(bytes)));
    }
}

static TRACED: AtomicU64 = AtomicU64::new(0);
const TRACE_LIMIT: u64 = 400;

pub(crate) fn trace(line: std::fmt::Arguments) {
    if TRACED.fetch_add(1, Relaxed) < TRACE_LIMIT {
        eprintln!("xmem: {line}");
    }
}

pub(crate) fn fail<T>(error: u32, value: T) -> T {
    unsafe { SetLastError(error) };
    value
}

pub fn page_size(allocation_type: u32) -> usize {
    if allocation_type & MEM_64K_PAGES == MEM_64K_PAGES {
        KB64
    } else if allocation_type & MEM_2MB_PAGES != 0 {
        MB2
    } else {
        4096
    }
}

pub fn highest_address(xmem_flags: u64) -> usize {
    if xmem_flags & XMEM_GRAPHICS_32BIT_ADDRESS == XMEM_GRAPHICS_32BIT_ADDRESS {
        return 0xFFFF_FFFF;
    }
    match (xmem_flags & XMEM_ADDRESS_BITS_MASK) >> 12 {
        0 => 0,
        n => (1usize << (47 - n)) - 1,
    }
}

static GRAPHICS_RANGE: Mutex<(usize, usize)> = Mutex::new((2 << 30, 5 * GPU_RANGE_PER_PAGE_TABLE_4MB));

pub const GPU_RANGE_PER_PAGE_TABLE_4MB: usize = (159_375usize << 30) / 5_000;

pub fn set_graphics_range(low: usize, high: usize) {
    *GRAPHICS_RANGE.lock().unwrap() = (low, high);
}

pub fn graphics_range() -> (usize, usize) {
    *GRAPHICS_RANGE.lock().unwrap()
}

pub fn any_graphics_memory() -> bool {
    REGIONS.lock().unwrap().values().any(|r| r.graphics())
}

pub(crate) fn window(xmem_flags: u64) -> (usize, usize) {
    let limit = highest_address(xmem_flags);
    if xmem_flags & 0x2 != 0 {
        let (low, high) = graphics_range();
        if limit != 0 && limit < 1 << 32 {
            return (low, limit.min(high - 1));
        }
        let top = if limit != 0 { limit.min(high - 1) } else { high - 1 };
        (low.max(1 << 32), top)
    } else {
        (0, limit)
    }
}

pub static MAP_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct ChangeLog {
    first: u64,
    ranges: std::collections::VecDeque<(usize, usize)>,
}

static CHANGE_LOG: Mutex<ChangeLog> = Mutex::new(ChangeLog { first: 0, ranges: std::collections::VecDeque::new() });
pub static CHANGE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const CHANGE_LOG_KEPT: usize = 65536;

fn log_change(start: usize, end: usize) {
    let mut l = CHANGE_LOG.lock().unwrap();
    if l.ranges.len() == CHANGE_LOG_KEPT {
        l.ranges.pop_front();
        l.first += 1;
    }
    l.ranges.push_back((start, end));
    CHANGE_SEQ.store(l.first + l.ranges.len() as u64, std::sync::atomic::Ordering::SeqCst);
}

pub fn changes_since(seq: u64, mut f: impl FnMut(usize, usize)) -> Result<u64, u64> {
    let l = CHANGE_LOG.lock().unwrap();
    let now = l.first + l.ranges.len() as u64;
    if seq < l.first || seq > now {
        return Err(now);
    }
    for &(s, e) in l.ranges.iter().skip((seq - l.first) as usize) {
        f(s, e);
    }
    Ok(now)
}

fn widen(start: usize, len: usize) -> (usize, usize) {
    if len == 0 {
        return (usize::MAX, 0);
    }
    let end = start.saturating_add(len);
    (start & !(KB64 - 1), if end > usize::MAX - KB64 { usize::MAX } else { (end + KB64 - 1) & !(KB64 - 1) })
}

pub fn note_changed(start: usize, len: usize) {
    drop(Changing::range(start, len));
}

pub(crate) struct Changing(usize, usize);

impl Changing {
    pub(crate) fn new() -> Changing {
        Changing::range(0, usize::MAX)
    }

    pub(crate) fn range(start: usize, len: usize) -> Changing {
        let (s, e) = widen(start, len);
        if s < e {
            log_change(s, e);
        }
        MAP_VERSION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Changing(s, e)
    }

    pub(crate) fn also(&mut self, start: usize, len: usize) {
        let (s, e) = widen(start, len);
        if s < e {
            self.0 = self.0.min(s);
            self.1 = self.1.max(e);
        }
    }
}

impl Drop for Changing {
    fn drop(&mut self) {
        if self.0 < self.1 {
            log_change(self.0, self.1);
        }
        MAP_VERSION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

pub(crate) fn virtual_alloc(base: usize, size: usize, allocation_type: u32, protect: u32, align: usize, (lowest, highest): (usize, usize)) -> usize {
    let mut changing = crate::Changing::range(base, if base != 0 { size } else { 0 });
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if align > KB64 { align } else { 0 },
    };
    let mut parameter: MEM_EXTENDED_PARAMETER = unsafe { std::mem::zeroed() };
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&mut requirements as *mut MEM_ADDRESS_REQUIREMENTS).cast();
    let use_requirements = base == 0 && allocation_type & MEM_RESERVE != 0 && (highest != 0 || lowest != 0 || align > KB64);
    let p = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            base as *const c_void,
            size,
            allocation_type,
            protect,
            if use_requirements { &mut parameter } else { std::ptr::null_mut() },
            u32::from(use_requirements),
        ) as usize
    };
    if p != 0 {
        changing.also(p, size);
    }
    p
}

pub unsafe extern "system" fn XMemVirtualAlloc(base: *mut c_void, size: usize, allocation_type: u32, xmem_flags: u64, protect: u32) -> *mut c_void {
    let p = unsafe { xmem_virtual_alloc(base, size, allocation_type, xmem_flags, protect) };
    trace(format_args!("XMemVirtualAlloc({base:?}, {size:#x}, type {allocation_type:#x}, flags {xmem_flags:#x}, protect {protect:#x}) -> {p:?}"));
    p
}

unsafe fn xmem_virtual_alloc(base: *mut c_void, size: usize, allocation_type: u32, xmem_flags: u64, protect: u32) -> *mut c_void {
    let page = page_size(allocation_type);
    let reserve = allocation_type & MEM_RESERVE != 0;
    if xmem_flags & XMEM_MAPPABLE != 0 {
        if !reserve || allocation_type & MEM_COMMIT != 0 || page == 4096 {
            return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
        }
        if allocation_type & MEM_REPLACE_PLACEHOLDER != 0 {
            return physical::adopt(base as usize, size, page, xmem_flags, protect) as *mut c_void;
        }
        return physical::reserve(base as usize, size, page, xmem_flags, protect) as *mut c_void;
    }
    let windows_type = allocation_type & (MEM_COMMIT | MEM_RESERVE | MEM_RESERVE_PLACEHOLDER | MEM_REPLACE_PLACEHOLDER | MEM_TOP_DOWN);
    let placeholder = allocation_type & MEM_RESERVE_PLACEHOLDER != 0;
    let align = if placeholder || page == MB2 || xmem_flags & XMEM_2MB_ALIGN != 0 { MB2 } else { KB64 };
    let rounded = if base.is_null() { size.div_ceil(page) * page } else { size };
    let windows_protect = if placeholder { PAGE_NOACCESS } else { cpu_protection(protect) };
    let watch_it = reserve && !placeholder && allocation_type & MEM_REPLACE_PLACEHOLDER == 0 && xmem_flags & 0x2 != 0 && watch::enabled();
    let mut p = if watch_it { virtual_alloc(base as usize, rounded, windows_type | watch::MEM_WRITE_WATCH, windows_protect, align, window(xmem_flags)) } else { 0 };
    let watched = p != 0;
    if p == 0 {
        p = virtual_alloc(base as usize, rounded, windows_type, windows_protect, align, window(xmem_flags));
    }
    if p == 0 {
        return std::ptr::null_mut();
    }
    if watched {
        watch::register(p, rounded);
    } else if allocation_type & MEM_COMMIT != 0 {
        watch::changed(p, rounded);
    }
    if reserve {
        register(Region { generation: 0, base: p, size: rounded, xmem_flags, protect, page, kind: Kind::Virtual });
    }
    if allocation_type & MEM_COMMIT != 0 {
        charge(rounded as u64, gpu_optimal(xmem_flags));
    }
    p as *mut c_void
}

pub unsafe extern "system" fn VirtualAllocX(base: *mut c_void, size: usize, allocation_type: u32, protect: u32) -> *mut c_void {
    let windows_type = allocation_type & !(MEM_64K_PAGES | MEM_2MB_PAGES | MEM_PHYSICAL);
    let windows_protect = if allocation_type & MEM_RESERVE_PLACEHOLDER != 0 { protect } else { cpu_protection(protect) };
    if allocation_type & 0x8_0000 != 0 && !base.is_null() && watch::covers(base as usize) {
        return base;
    }
    let mut changing = crate::Changing::range(base as usize, if base.is_null() { 0 } else { size });
    let p = unsafe { windows_sys::Win32::System::Memory::VirtualAlloc(base, size, windows_type, windows_protect) };
    if !p.is_null() {
        changing.also(p as usize, size);
    }
    drop(changing);
    if !p.is_null() && allocation_type & MEM_COMMIT != 0 {
        watch::changed(p as usize, size);
    }
    trace(format_args!("VirtualAlloc({base:?}, {size:#x}, type {allocation_type:#x}, protect {protect:#x}) -> {p:?}"));
    p
}

pub unsafe extern "system" fn VirtualProtectX(address: *const c_void, size: usize, protect: u32, old: *mut u32) -> i32 {
    let _changing = crate::Changing::range(address as usize, size);
    let ok = unsafe { VirtualProtect(address, size, cpu_protection(protect), old) };
    if ok != 0 {
        watch::changed(address as usize, size);
    }
    ok
}

pub unsafe extern "system" fn VirtualFreeX(address: *mut c_void, size: usize, free_type: u32) -> i32 {
    let a = address as usize;
    let _changing = match (size, region_at(a)) {
        (0, Some(r)) => crate::Changing::range(a, r.base + r.size - a),
        (0, None) => crate::Changing::new(),
        _ => crate::Changing::range(a, size),
    };
    trace(format_args!("VirtualFree({address:?}, {size:#x}, {free_type:#x})"));
    if free_type & MEM_RELEASE != 0 && free_type & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) == 0 {
        if let Some(r) = region_at(a).filter(|r| r.base == a) {
            if r.kind == Kind::Mappable {
                return i32::from(physical::release(a));
            }
            watch::unregister(a);
            let ok = unsafe { VirtualFree(address, size, free_type) };
            if ok != 0 {
                unregister(a);
                uncharge(r.size as u64, r.gpu_optimal());
            }
            return ok;
        }
    }
    let ok = unsafe { VirtualFree(address, size, free_type) };
    if ok != 0 && free_type & windows_sys::Win32::System::Memory::MEM_DECOMMIT != 0 {
        let len = if size == 0 { region_at(a).map_or(0, |r| r.base + r.size - a) } else { size };
        watch::changed(a, len);
    }
    ok
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AllocationHooks {
    pub alloc: Option<unsafe extern "system" fn(usize, u64) -> *mut c_void>,
    pub free: Option<unsafe extern "system" fn(*mut c_void, u64)>,
}

static HOOKS: AtomicUsize = AtomicUsize::new(0);

pub fn bind_hooks(hooks: *const AllocationHooks) {
    HOOKS.store(hooks as usize, Relaxed);
}

fn hooks() -> Option<AllocationHooks> {
    let p = HOOKS.load(Relaxed) as *const AllocationHooks;
    let h = unsafe { *p.as_ref()? };
    (h.alloc.is_some() && h.free.is_some()).then_some(h)
}

pub unsafe extern "system" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    let p = match hooks() {
        Some(h) => unsafe { h.alloc.unwrap()(size, attributes) },
        None => unsafe { heap::XMemAllocDefault(size, attributes) },
    };
    trace(format_args!("XMemAlloc({size:#x}, {attributes:#x}) -> {p:?}"));
    p
}

pub unsafe extern "system" fn XMemFree(address: *mut c_void, attributes: u64) {
    match hooks() {
        Some(h) => unsafe { h.free.unwrap()(address, attributes) },
        None => unsafe { heap::XMemFreeDefault(address, attributes) },
    }
}

#[repr(C)]
#[derive(Default)]
pub struct WorkingSetStatistics {
    pub game_limit: usize,
    pub game_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub game_allocated_physical_page_count: u32,
    pub gpu_optimal_bandwidth_limit: usize,
    pub gpu_optimal_bandwidth_used: usize,
    pub tools_gpu_optimal_bandwidth_limit: usize,
    pub tools_gpu_optimal_bandwidth_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
    pub direct_storage_used: u32,
    pub frame_preserve_buffer_size: u32,
    pub game_used_peak: usize,
    pub gpu_page_table_size: u32,
    pub cpu_page_table_size: u32,
    pub reserved1: [usize; 2],
}

pub const TITLE_LIMIT: usize = 13 << 30;
pub const GPU_OPTIMAL_LIMIT: usize = 10 << 30;

pub unsafe extern "system" fn XMemGetWorkingSetStatistics(_flags: u32, statistics: *mut WorkingSetStatistics) -> i32 {
    let Some(s) = (unsafe { statistics.as_mut() }) else { return fail(ERROR_INVALID_PARAMETER, 0) };
    *s = WorkingSetStatistics {
        game_limit: TITLE_LIMIT,
        game_used: COMMITTED.load(Relaxed) as usize,
        game_allocated_physical_page_count: physical::allocated_pages() as u32,
        gpu_optimal_bandwidth_limit: GPU_OPTIMAL_LIMIT,
        gpu_optimal_bandwidth_used: COMMITTED_GPU_OPTIMAL.load(Relaxed) as usize,
        game_used_peak: PEAK.load(Relaxed) as usize,
        ..Default::default()
    };
    1
}

pub extern "system" fn XMemIsToolsMemAvailable() -> i32 {
    0
}

pub extern "system" fn XMemTransferMemory(_transfer_type: u32, _size: usize) -> i32 {
    1
}

pub fn export(name: &str) -> Option<usize> {
    Some(match name {
        "XMemVirtualAlloc" => XMemVirtualAlloc as *const () as usize,
        "XMemAllocatePhysicalPages" => physical::XMemAllocatePhysicalPages as *const () as usize,
        "XMemFreePhysicalPages" => physical::XMemFreePhysicalPages as *const () as usize,
        "XMemMapPhysicalPages" => physical::XMemMapPhysicalPages as *const () as usize,
        "XMemMapPhysicalPagesScatter" => physical::XMemMapPhysicalPagesScatter as *const () as usize,
        "XMemAlloc" => XMemAlloc as *const () as usize,
        "XMemFree" => XMemFree as *const () as usize,
        "XMemAllocDefault" => heap::XMemAllocDefault as *const () as usize,
        "XMemFreeDefault" => heap::XMemFreeDefault as *const () as usize,
        "XMemGetWorkingSetStatistics" => XMemGetWorkingSetStatistics as *const () as usize,
        "XMemIsToolsMemAvailable" => XMemIsToolsMemAvailable as *const () as usize,
        "XMemTransferMemory" => XMemTransferMemory as *const () as usize,
        _ => return None,
    })
}

pub fn redirect(name: &str) -> Option<usize> {
    Some(match name {
        "VirtualAlloc" => VirtualAllocX as *const () as usize,
        "VirtualFree" => VirtualFreeX as *const () as usize,
        "VirtualProtect" => VirtualProtectX as *const () as usize,
        "ReadFile" if watch::enabled() => watch::ReadFileX as *const () as usize,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_protections_keep_the_cpu_part() {
        assert_eq!(cpu_protection(PAGE_READWRITE | PAGE_WRITECOMBINE | PAGE_GRAPHICS_READWRITE), PAGE_READWRITE);
        assert_eq!(cpu_protection(0x02 | PAGE_GRAPHICS_READWRITE), 0x02);
        assert_eq!(cpu_protection(PAGE_NOACCESS | PAGE_GRAPHICS_READWRITE), PAGE_READWRITE);
        assert_eq!(cpu_protection(PAGE_NOACCESS), PAGE_NOACCESS);
    }

    #[test]
    fn address_limits_follow_xmem_h() {
        assert_eq!(highest_address(XMEM_GRAPHICS_32BIT_ADDRESS), 0xFFFF_FFFF);
        assert_eq!(highest_address(0x7000), (1 << 40) - 1);
        assert_eq!(highest_address(0x1000), (1 << 46) - 1);
        assert_eq!(highest_address(XMEM_GRAPHICS), 0);
    }

    #[test]
    fn the_platform_examples_allocate() {
        unsafe {
            let cpu = XMemVirtualAlloc(std::ptr::null_mut(), 1 << 20, MEM_RESERVE | MEM_COMMIT, XMEM_CPU, PAGE_READWRITE);
            assert!(!cpu.is_null());
            *(cpu as *mut u32) = 7;
            let gfx = XMemVirtualAlloc(std::ptr::null_mut(), MB2, MEM_2MB_PAGES | MEM_RESERVE | MEM_COMMIT, XMEM_GRAPHICS, PAGE_READWRITE | PAGE_GRAPHICS_READONLY);
            assert!(!gfx.is_null());
            assert_eq!(gfx as usize % MB2, 0, "2 MB pages come 2 MB aligned");
            assert!(region_at(gfx as usize + 5).unwrap().gpu_optimal());
            let low = XMemVirtualAlloc(std::ptr::null_mut(), 1 << 20, MEM_64K_PAGES | MEM_RESERVE | MEM_COMMIT, XMEM_GRAPHICS_32BIT_ADDRESS, 0x02 | PAGE_GRAPHICS_READWRITE);
            assert!(!low.is_null());
            assert!((low as usize) < 1 << 32, "XMEM_GRAPHICS_32BIT_ADDRESS: in the low 4 GB");
            let (g0, g1) = graphics_range();
            for p in [gfx as usize, low as usize] {
                assert!(p >= g0 && p < g1, "graphics memory inside the GPU's range");
            }
            assert_eq!((g0, g1), (2 << 30, (159_375usize << 30) / 1000), "the default: 2 GB .. 159.375 GB");
            let reserve = XMemVirtualAlloc(std::ptr::null_mut(), 1 << 30, MEM_64K_PAGES | MEM_RESERVE, XMEM_CPU, PAGE_READWRITE);
            assert!(!reserve.is_null());
            let commit = XMemVirtualAlloc(reserve, MB2, MEM_COMMIT, XMEM_CPU, PAGE_READWRITE);
            assert_eq!(commit, reserve);
            *(commit as *mut u64) = 1;
            for p in [cpu, gfx, low, reserve] {
                assert_eq!(VirtualFreeX(p, 0, MEM_RELEASE), 1);
                assert!(region_at(p as usize).is_none());
            }
        }
    }

    #[test]
    fn change_log_ranges() {
        assert_eq!(widen(0x1_0001, 1), (0x1_0000, 0x2_0000));
        assert_eq!(widen(0x2_0000, 0x1_0000), (0x2_0000, 0x3_0000));
        assert_eq!(widen(5, 0), (usize::MAX, 0));
        assert_eq!(widen(0, usize::MAX), (0, usize::MAX));
        let seq = CHANGE_SEQ.load(std::sync::atomic::Ordering::SeqCst);
        note_changed(0x7_1234_0000, 0x2_0000);
        let mut seen = Vec::new();
        assert!(changes_since(seq, |s, e| seen.push((s, e))).is_ok());
        assert_eq!(seen.iter().filter(|r| **r == (0x7_1234_0000, 0x7_1236_0000)).count(), 2, "at its start and its end");
        assert!(changes_since(u64::MAX, |_, _| panic!()).is_err());
        for _ in 0..CHANGE_LOG_KEPT {
            note_changed(0x7_1240_0000, 1);
        }
        assert!(changes_since(seq, |_, _| panic!()).is_err());
        let seq = CHANGE_SEQ.load(std::sync::atomic::Ordering::SeqCst);
        let p = virtual_alloc(0, 0x3_0000, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE, 0, (0, 0));
        assert!(p != 0);
        let mut seen = Vec::new();
        let _ = changes_since(seq, |s, e| seen.push((s, e)));
        assert!(seen.contains(&(p, p + 0x3_0000)));
        assert!(unsafe { VirtualFree(p as *mut c_void, 0, MEM_RELEASE) } != 0);
    }
}
