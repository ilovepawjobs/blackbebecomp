
use crate::object::Header;
use crate::{HRESULT, S_OK};
use std::collections::BTreeMap;
use std::sync::Mutex;

pub const PAGE: u64 = 64 * 1024;
const PAGES_PER_2MB: u64 = 32;
const FLAG_2MB_PAGES: u32 = 2;

const INCREMENTING: u32 = 0;
const CONSTANT: u32 = 1;
const NULL_PAGES: u32 = 2;
const SKIP: u32 = 3;

static TABLE: Mutex<BTreeMap<u64, Option<u64>>> = Mutex::new(BTreeMap::new());
static TABLE_LEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn translate(va: u64) -> Option<u64> {
    if TABLE_LEN.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return Some(va);
    }
    match TABLE.lock().unwrap().get(&(va / PAGE)) {
        Some(Some(p)) => Some(p + va % PAGE),
        Some(None) => None,
        None => Some(va),
    }
}

pub fn readable_until(addr: u64, need: u64) -> u64 {
    use std::sync::atomic::Ordering::SeqCst;
    thread_local! {
        static CACHE: std::cell::RefCell<(u64, std::collections::HashMap<u64, bool, std::hash::BuildHasherDefault<PageHash>>)> = std::cell::RefCell::new((u64::MAX, Default::default()));
    }
    const P: u64 = 4096;
    let mut end = addr;
    let stop = addr.saturating_add(need.max(1));
    while end < stop {
        let page = end / P;
        let known = CACHE.with(|c| {
            let mut c = c.borrow_mut();
            let v = bb_xmem::MAP_VERSION.load(SeqCst);
            if c.0 != v {
                c.0 = v;
                c.1.clear();
            }
            c.1.get(&page).copied()
        });
        match known {
            Some(true) => end = (page + 1) * P,
            Some(false) => return end,
            None => {
                let before = bb_xmem::MAP_VERSION.load(SeqCst);
                let (ok, region_end) = query(end);
                CACHE.with(|c| {
                    let mut c = c.borrow_mut();
                    if bb_xmem::MAP_VERSION.load(SeqCst) == before && c.0 == before {
                        let last = if ok { region_end.div_ceil(P) } else { page + 1 };
                        for k in page..last.min(page + 4096) {
                            c.1.insert(k, ok);
                        }
                    }
                });
                if !ok {
                    return end;
                }
                end = region_end;
            }
        }
    }
    end
}

#[derive(Default)]
pub struct PageHash(u64);

impl std::hash::Hasher for PageHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (v ^ self.0).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_right(29);
    }
}

fn query(addr: u64) -> (bool, u64) {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery};
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let got = unsafe { VirtualQuery(addr as *const _, &mut m, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
    if got == 0 || m.State != MEM_COMMIT || m.Protect & (PAGE_NOACCESS | PAGE_GUARD) != 0 || m.Protect == 0 {
        return (false, addr);
    }
    let region_end = m.BaseAddress as u64 + m.RegionSize as u64;
    (region_end > addr, region_end.max(addr + 1))
}

pub fn mapped_pages() -> usize {
    TABLE.lock().unwrap().len()
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Range {
    pub kind: u32,
    pub start: u32,
    pub count: u32,
}

#[repr(C)]
pub struct Batch {
    pub destination: u64,
    pub range_count: u32,
    pub ranges: *const Range,
}

fn plan(destination: u64, ranges: &[Range], pool: u64, pool_pages: u32, flags: u32) -> Result<Vec<(u64, Option<u64>)>, HRESULT> {
    let per = if flags & FLAG_2MB_PAGES != 0 { PAGES_PER_2MB } else { 1 };
    if destination % (PAGE * per) != 0 {
        return Err(crate::E_INVALIDARG);
    }
    let uses_pool = ranges.iter().any(|r| r.kind == INCREMENTING || r.kind == CONSTANT);
    if uses_pool && (pool == 0 || pool_pages == 0 || pool % PAGE != 0) {
        return Err(crate::E_INVALIDARG);
    }
    let mut out = Vec::new();
    let mut page = destination / PAGE;
    for r in ranges {
        let n = r.count as u64;
        match r.kind {
            INCREMENTING => {
                if r.start as u64 + n > pool_pages as u64 {
                    return Err(crate::E_INVALIDARG);
                }
                for i in 0..n * per {
                    out.push((page + i, Some(pool + (r.start as u64 * per + i) * PAGE)));
                }
            }
            CONSTANT => {
                if r.start >= pool_pages {
                    return Err(crate::E_INVALIDARG);
                }
                for i in 0..n * per {
                    out.push((page + i, Some(pool + (r.start as u64 * per + i % per) * PAGE)));
                }
            }
            NULL_PAGES => {
                for i in 0..n * per {
                    out.push((page + i, None));
                }
            }
            SKIP => {}
            _ => return Err(crate::E_INVALIDARG),
        }
        page += n * per;
    }
    Ok(out)
}

fn apply(updates: Vec<(u64, Option<u64>)>) {
    let mut t = TABLE.lock().unwrap();
    for (page, to) in updates {
        if to == Some(page * PAGE) {
            t.remove(&page);
        } else {
            t.insert(page, to);
        }
    }
    TABLE_LEN.store(t.len(), std::sync::atomic::Ordering::Release);
}

fn in_order(queue: *mut Header, updates: Vec<(u64, Option<u64>)>) {
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    if FIRST.swap(false, std::sync::atomic::Ordering::Relaxed) {
        crate::trace(format_args!("CopyPageMappingsX: the title remaps GPU pages ({} in the first call)", updates.len()));
    }
    unsafe { crate::queue::state(queue) }.worker.send(crate::sched::Work::Then(Box::new(move || apply(updates))));
}

pub unsafe extern "system" fn copy_page_mappings_x(queue: *mut Header, destination: u64, count: u32, ranges: *const Range, pool: u64, pool_pages: u32, flags: u32) -> HRESULT {
    if count > 0 && ranges.is_null() {
        return crate::E_INVALIDARG;
    }
    let r = if count == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(ranges, count as usize) } };
    match plan(destination, r, pool, pool_pages, flags) {
        Ok(u) => {
            in_order(queue, u);
            S_OK
        }
        Err(e) => e,
    }
}

pub unsafe extern "system" fn copy_page_mappings_batch_x(queue: *mut Header, count: u32, batches: *const Batch, pool: u64, pool_pages: u32, flags: u32) -> HRESULT {
    if count > 0 && batches.is_null() {
        return crate::E_INVALIDARG;
    }
    let mut all = Vec::new();
    for i in 0..count as usize {
        let b = unsafe { &*batches.add(i) };
        if b.range_count > 0 && b.ranges.is_null() {
            return crate::E_INVALIDARG;
        }
        let r = if b.range_count == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(b.ranges, b.range_count as usize) } };
        match plan(b.destination, r, pool, pool_pages, flags) {
            Ok(u) => all.extend(u),
            Err(e) => return e,
        }
    }
    in_order(queue, all);
    S_OK
}

pub unsafe extern "system" fn clear_page_mappings_x(queue: *mut Header, destination: u64, count: u32, flags: u32) -> HRESULT {
    let range = [Range { kind: NULL_PAGES, start: 0, count }];
    match plan(destination, &range, 0, 0, flags) {
        Ok(u) => {
            in_order(queue, u);
            S_OK
        }
        Err(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_become_page_table_entries() {
        let pool = 0x10_0000_0000u64;
        let dest = 0x20_0000_0000u64;
        let ranges = [
            Range { kind: INCREMENTING, start: 2, count: 2 },
            Range { kind: SKIP, start: 0, count: 1 },
            Range { kind: CONSTANT, start: 5, count: 2 },
            Range { kind: NULL_PAGES, start: 0, count: 1 },
        ];
        let u = plan(dest, &ranges, pool, 8, 0).unwrap();
        let p = dest / PAGE;
        assert_eq!(u, vec![(p, Some(pool + 2 * PAGE)), (p + 1, Some(pool + 3 * PAGE)), (p + 3, Some(pool + 5 * PAGE)), (p + 4, Some(pool + 5 * PAGE)), (p + 5, None)]);
        assert!(plan(dest, &[Range { kind: INCREMENTING, start: 7, count: 2 }], pool, 8, 0).is_err());
        apply(u);
        assert_eq!(translate(dest + 10), Some(pool + 2 * PAGE + 10));
        assert_eq!(translate(dest + 2 * PAGE), Some(dest + 2 * PAGE));
        assert_eq!(translate(dest + 5 * PAGE), None);
    }
}

#[cfg(test)]
mod readable_tests {
    use super::readable_until;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};

    #[test]
    fn committed_reserved_and_changes() {
        let base = unsafe { VirtualAlloc(std::ptr::null(), 256 << 10, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert!(base != 0);
        assert!(!unsafe { VirtualAlloc(base as *const _, 128 << 10, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        assert!(readable_until(base, 128 << 10) >= base + (128 << 10));
        assert_eq!(readable_until(base + (128 << 10), 4096), base + (128 << 10));
        assert!(readable_until(base + 4096, 64 << 10) >= base + (68 << 10));
        assert_eq!(readable_until(base + (192 << 10), 4096), base + (192 << 10));
        assert!(!unsafe { VirtualAlloc((base + (128 << 10)) as *const _, 128 << 10, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        bb_xmem::MAP_VERSION.fetch_add(2, std::sync::atomic::Ordering::SeqCst);
        assert!(readable_until(base + (128 << 10), 128 << 10) >= base + (256 << 10));
    }
}
