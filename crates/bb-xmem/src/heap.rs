
use crate::{KB64, MB2, MEM_2MB_PAGES, MEM_64K_PAGES, XMEM_CPU, XMEM_GRAPHICS, XMEM_GRAPHICS_32BIT_ADDRESS, XMemVirtualAlloc};
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::Mutex;
use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapAlloc, HeapFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE};

pub const MEMTYPE_HEAP_CACHEABLE: u64 = 0x0;
pub const MEMTYPE_PHYSICAL_CACHEABLE: u64 = 0x7;
pub const MEMTYPE_PHYSICAL_UNCACHED: u64 = 0x9;
const MEMTYPES: usize = 0xD;

const RW: u32 = 0x04;
const WC: u32 = 0x400;
const NC: u32 = 0x200;
const G_RO: u32 = crate::PAGE_GRAPHICS_READONLY;
const G_RW: u32 = crate::PAGE_GRAPHICS_READWRITE;
const G_XR: u32 = crate::PAGE_GRAPHICS_EXECUTE_READ;
const G_XRW: u32 = crate::PAGE_GRAPHICS_EXECUTE_READWRITE;
const G_COH: u32 = crate::PAGE_GRAPHICS_COHERENT;
const G_NC: u32 = crate::PAGE_GRAPHICS_NOCACHE;

const TYPES: [(u32, bool); MEMTYPES] = [
    (RW, false),
    (RW | WC | G_RW, true),
    (RW | WC | G_RO, true),
    (RW | G_COH | G_RW, true),
    (RW | G_RO, true),
    (RW | WC | G_NC | G_XRW, true),
    (RW | G_XRW | G_NC | G_COH, true),
    (RW, false),
    (RW | WC, false),
    (RW | NC, false),
    (RW | G_COH | G_NC | G_RW, true),
    (RW | G_XR, true),
    (RW | WC | G_XRW, true),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attributes {
    pub page_size: u64,
    pub alignment: usize,
    pub memory_type: u64,
    pub address_32bit: bool,
}

impl Attributes {
    pub fn parse(a: u64) -> Attributes {
        let alignment_code = (a >> 24) & 0x1F;
        Attributes {
            page_size: (a >> 14) & 0x3,
            alignment: if alignment_code == 0 { 1 } else { 1usize << alignment_code },
            memory_type: (a >> 29) & 0xF,
            address_32bit: (a >> 33) & 1 != 0,
        }
    }

    fn graphics(&self) -> bool {
        TYPES.get(self.memory_type as usize).is_some_and(|t| t.1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Heap,
    Virtual,
    Internal(usize, bool),
}

pub fn route(size: usize, a: &Attributes) -> Route {
    if a.memory_type == MEMTYPE_HEAP_CACHEABLE && a.alignment <= 16 && a.page_size == 0 {
        return Route::Heap;
    }
    let physical = (MEMTYPE_PHYSICAL_CACHEABLE..=MEMTYPE_PHYSICAL_UNCACHED).contains(&a.memory_type);
    if physical || a.address_32bit || size > 128 * 1024 || a.alignment >= KB64 || a.page_size == 2 {
        return Route::Virtual;
    }
    Route::Internal(a.memory_type as usize, size < 4096 && a.alignment <= 4096)
}

fn page_of(a: &Attributes) -> usize {
    match a.page_size {
        2 => MB2,
        1 => KB64,
        _ if a.graphics() => KB64,
        _ => 4096,
    }
}

fn allocation_type(page: usize) -> u32 {
    match page {
        MB2 => MEM_2MB_PAGES,
        KB64 => MEM_64K_PAGES,
        _ => 0,
    }
}

fn xmem_flags(a: &Attributes) -> u64 {
    match (a.graphics(), a.address_32bit) {
        (true, true) => XMEM_GRAPHICS_32BIT_ADDRESS,
        (true, false) => XMEM_GRAPHICS,
        _ => XMEM_CPU,
    }
}

struct Internal {
    base: usize,
    reserved: usize,
    committed: usize,
    chunk: usize,
    free: BTreeMap<usize, usize>,
    used: HashMap<usize, (usize, usize)>,
    memory_type: usize,
    flags: u64,
}

impl Internal {
    fn new(memory_type: usize, a: &Attributes) -> Option<Internal> {
        let page = page_of(a);
        let reserved = 2usize << 30;
        let flags = xmem_flags(a);
        let protect = TYPES[memory_type].0;
        let base = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), reserved, MEM_RESERVE | allocation_type(page), flags, protect) } as usize;
        (base != 0).then(|| Internal {
            base,
            reserved,
            committed: 0,
            chunk: if page == MB2 { MB2 } else { 512 * 1024 },
            free: BTreeMap::new(),
            used: HashMap::new(),
            memory_type,
            flags,
        })
    }

    fn take(&mut self, size: usize, align: usize) -> Option<usize> {
        let found = self.free.iter().find_map(|(&at, &len)| {
            let start = at.next_multiple_of(align);
            (start + size <= at + len).then_some((at, len, start))
        });
        let (at, len, start) = found?;
        self.free.remove(&at);
        let end = start + size;
        if end < at + len {
            self.free.insert(end, at + len - end);
        }
        self.used.insert(start, (at, end - at));
        Some(start)
    }

    fn alloc(&mut self, size: usize, align: usize) -> Option<usize> {
        let size = size.max(1).next_multiple_of(16);
        let align = align.max(16);
        if let Some(p) = self.take(size, align) {
            return Some(p);
        }
        let grow = (size + align).next_multiple_of(self.chunk);
        if self.committed + grow > self.reserved {
            return None;
        }
        let at = self.base + self.committed;
        let p = unsafe { XMemVirtualAlloc(at as *mut c_void, grow, MEM_COMMIT, self.flags, TYPES[self.memory_type].0) };
        if p.is_null() {
            return None;
        }
        self.committed += grow;
        self.give(at, grow);
        self.take(size, align)
    }

    fn give(&mut self, mut at: usize, mut len: usize) {
        if let Some((&prev, &plen)) = self.free.range(..at).next_back() {
            if prev + plen == at {
                self.free.remove(&prev);
                at = prev;
                len += plen;
            }
        }
        if let Some(&nlen) = self.free.get(&(at + len)) {
            self.free.remove(&(at + len));
            len += nlen;
        }
        self.free.insert(at, len);
    }

    fn contains(&self, p: usize) -> bool {
        p >= self.base && p < self.base + self.reserved
    }

    fn release(&mut self, p: usize) -> bool {
        match self.used.remove(&p) {
            Some((at, len)) => {
                self.give(at, len);
                true
            }
            None => false,
        }
    }
}

static HEAPS: [[Mutex<Option<Internal>>; 2]; MEMTYPES] = [const { [const { Mutex::new(None) }; 2] }; MEMTYPES];

static VIRTUAL: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());

pub unsafe extern "system" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    let a = Attributes::parse(attributes);
    if a.memory_type as usize >= MEMTYPES {
        return crate::fail(windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER, std::ptr::null_mut());
    }
    match route(size, &a) {
        Route::Heap => unsafe { HeapAlloc(GetProcessHeap(), 0, size.max(1)) },
        Route::Virtual => {
            let page = page_of(&a).max(KB64);
            let size = size.max(1).next_multiple_of(page);
            let ty = allocation_type(if a.alignment > page { MB2 } else { page });
            let p = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE | MEM_COMMIT | ty, xmem_flags(&a), TYPES[a.memory_type as usize].0) };
            if !p.is_null() {
                VIRTUAL.lock().unwrap().insert(p as usize, size);
            }
            p
        }
        Route::Internal(t, small) => {
            let mut h = HEAPS[t][usize::from(small)].lock().unwrap();
            if h.is_none() {
                *h = Internal::new(t, &a);
            }
            h.as_mut().and_then(|h| h.alloc(size, a.alignment)).unwrap_or(0) as *mut c_void
        }
    }
}

pub unsafe extern "system" fn XMemFreeDefault(address: *mut c_void, _attributes: u64) {
    let p = address as usize;
    if p == 0 {
        return;
    }
    if VIRTUAL.lock().unwrap().remove(&p).is_some() {
        unsafe { crate::VirtualFreeX(address, 0, MEM_RELEASE) };
        return;
    }
    for t in &HEAPS {
        for h in t {
            let mut h = h.lock().unwrap();
            if let Some(h) = h.as_mut().filter(|h| h.contains(p)) {
                h.release(p);
                return;
            }
        }
    }
    unsafe { HeapFree(GetProcessHeap(), 0, address) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(memory_type: u64, page_size: u64, alignment_code: u64, address_32bit: u64) -> u64 {
        (page_size << 14) | (alignment_code << 24) | (memory_type << 29) | (address_32bit << 33)
    }

    #[test]
    fn attributes_read_as_xmem_h_lays_them_out() {
        let a = Attributes::parse(make(3, 1, 0x10, 1));
        assert_eq!(a, Attributes { page_size: 1, alignment: 64 * 1024, memory_type: 3, address_32bit: true });
        assert_eq!(Attributes::parse(make(0, 0, 0x4, 0)).alignment, 16);
        assert_eq!(Attributes::parse(make(0, 0, 0x13, 0)).alignment, 512 * 1024);
    }

    #[test]
    fn routes_follow_the_platform_rules() {
        let a = |t, p, al| Attributes::parse(make(t, p, al, 0));
        assert_eq!(route(100, &a(0, 0, 4)), Route::Heap);
        assert_eq!(route(100, &a(0, 0, 5)), Route::Internal(0, true), "32-byte alignment: not HeapAlloc");
        assert_eq!(route(200 * 1024, &a(1, 0, 0)), Route::Virtual, "> 128 KB");
        assert_eq!(route(100, &a(8, 0, 0)), Route::Virtual, "physical");
        assert_eq!(route(100, &a(1, 0, 0x10)), Route::Virtual, "64 KB alignment");
        assert_eq!(route(100, &a(1, 2, 0)), Route::Virtual, "2 MB pages");
        assert_eq!(route(8000, &a(1, 0, 0)), Route::Internal(1, false));
        assert_eq!(route(100, &Attributes::parse(make(1, 0, 0, 1))), Route::Virtual, "32-bit address");
    }

    #[test]
    fn every_route_allocates_and_frees() {
        unsafe {
            for (size, attr) in [(100, make(0, 0, 4, 0)), (100, make(3, 0, 8, 0)), (6000, make(1, 0, 0xC, 0)), (300 * 1024, make(1, 0, 0x12, 0)), (100, make(1, 0, 0, 1))] {
                let a = Attributes::parse(attr);
                let p = XMemAllocDefault(size, attr);
                assert!(!p.is_null(), "{size} {a:?}");
                assert_eq!(p as usize % a.alignment, 0, "aligned as asked");
                if a.address_32bit {
                    assert!((p as usize) < 1 << 32);
                }
                std::ptr::write_bytes(p as *mut u8, 0xAB, size);
                XMemFreeDefault(p, attr);
            }
            let attr = make(3, 0, 6, 0);
            let p = XMemAllocDefault(1000, attr);
            XMemFreeDefault(p, attr);
            let q = XMemAllocDefault(1000, attr);
            assert_eq!(p, q);
            XMemFreeDefault(q, attr);
        }
    }
}
