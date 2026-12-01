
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

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BackingSpans {
    Single(u64),
    Multiple(Vec<(u64, u64)>),
}

fn spans_with(table: &BTreeMap<u64, Option<u64>>, va: u64, size: u64) -> Option<BackingSpans> {
    let end = va.checked_add(size)?;
    if size == 0 {
        return Some(BackingSpans::Single(va));
    }
    let mut at = va;
    let mut spans = Vec::<(u64, u64)>::new();
    let mut first = None::<(u64, u64)>;
    let mut push = |base: u64, len: u64| -> Option<()> {
        base.checked_add(len)?;
        if len == 0 {
            return Some(());
        }
        let last = spans.last_mut().or(first.as_mut());
        match last {
            Some((start, size)) if start.checked_add(*size) == Some(base) => *size = size.checked_add(len)?,
            None => first = Some((base, len)),
            Some(_) => {
                if spans.is_empty() {
                    spans.push(first.take()?);
                }
                spans.push((base, len));
            }
        }
        Some(())
    };
    for (&page, &target) in table.range(va / PAGE..=(end - 1) / PAGE) {
        let start = page * PAGE;
        if at < start {
            push(at, start - at)?;
            at = start;
        }
        let end_page = end.min(start.saturating_add(PAGE));
        let base = target?.checked_add(at - start)?;
        push(base, end_page - at)?;
        at = end_page;
    }
    push(at, end - at)?;
    if spans.is_empty() {
        Some(BackingSpans::Single(first?.0))
    } else {
        Some(BackingSpans::Multiple(spans))
    }
}

pub(crate) fn backing_spans(va: u64, size: u64) -> Option<BackingSpans> {
    if TABLE_LEN.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return va.checked_add(size).map(|_| BackingSpans::Single(va));
    }
    spans_with(&TABLE.lock().unwrap(), va, size)
}

pub fn readable_until(addr: u64, need: u64) -> u64 {
    thread_local! {
        static CACHE: std::cell::RefCell<(u64, Spans)> = std::cell::RefCell::new((u64::MAX, Spans::default()));
    }
    const P: u64 = 4096;
    let mut end = addr;
    let stop = addr.saturating_add(need.max(1));
    while end < stop {
        let page = end / P;
        let (known, seen) = CACHE.with(|c| {
            let mut c = c.borrow_mut();
            catch_up(&mut c);
            (c.1.get(page), c.0)
        });
        match known {
            Some((true, span_end)) => end = span_end * P,
            Some((false, _)) => return end,
            None => {
                let before = seen;
                let t = std::time::Instant::now();
                let (ok, region_end) = query(end);
                READ_QUERIES.fetch_add(1, Relaxed);
                READ_QUERY_US.fetch_add(t.elapsed().as_micros() as u64, Relaxed);
                QUERIES_HERE.with(|q| q.set(q.get() + 1));
                let last = if ok { region_end.div_ceil(P) } else { page + 1 };
                CACHE.with(|c| {
                    let mut c = c.borrow_mut();
                    if c.0 == before && untouched_since(before, page, last) {
                        c.1.insert(page, last, ok);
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
struct Spans(std::collections::BTreeMap<u64, (u64, bool)>);

impl Spans {
    fn get(&self, page: u64) -> Option<(bool, u64)> {
        let (_, &(end, ok)) = self.0.range(..=page).next_back()?;
        (page < end).then_some((ok, end))
    }

    fn insert(&mut self, first: u64, end: u64, ok: bool) {
        self.drop_range(first, end);
        self.0.insert(first, (end, ok));
    }

    fn drop_range(&mut self, a: u64, b: u64) {
        if a >= b {
            return;
        }
        if let Some((&s, &(e, ok))) = self.0.range(..a).next_back() {
            if e > a {
                self.0.insert(s, (a, ok));
                if e > b {
                    self.0.insert(b, (e, ok));
                }
            }
        }
        let inside: Vec<u64> = self.0.range(a..b).map(|(&s, _)| s).collect();
        for s in inside {
            let (e, ok) = self.0.remove(&s).unwrap();
            if e > b {
                self.0.insert(b, (e, ok));
            }
        }
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
static READ_QUERIES: AtomicU64 = AtomicU64::new(0);
static READ_QUERY_US: AtomicU64 = AtomicU64::new(0);
static READ_RANGES: AtomicU64 = AtomicU64::new(0);
static READ_DROPS: AtomicU64 = AtomicU64::new(0);

std::thread_local! {
    static QUERIES_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub fn queries_here() -> u64 {
    QUERIES_HERE.with(|q| q.get())
}

fn untouched_since(seq: u64, first: u64, end: u64) -> bool {
    const P: u64 = 4096;
    if bb_xmem::CHANGE_SEQ.load(std::sync::atomic::Ordering::SeqCst) == seq {
        return true;
    }
    let mut touched = false;
    let seen = bb_xmem::changes_since(seq, |s, e| {
        if (s as u64) / P < end && (e as u64).div_ceil(P) > first {
            touched = true;
        }
    });
    seen.is_ok() && !touched
}

fn catch_up(c: &mut (u64, Spans)) {
    const P: u64 = 4096;
    if c.0 == bb_xmem::CHANGE_SEQ.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let mut all = false;
    let seen = bb_xmem::changes_since(c.0, |s, e| {
        if s == 0 && e == usize::MAX {
            all = true;
        } else {
            ranges.push((s as u64 / P, (e as u64).div_ceil(P)));
        }
    });
    match seen {
        Ok(now) => {
            c.0 = now;
            READ_RANGES.fetch_add(ranges.len() as u64 + all as u64, Relaxed);
            if all {
                READ_DROPS.fetch_add(1, Relaxed);
                c.1.clear();
            } else {
                for (a, b) in ranges {
                    c.1.drop_range(a, b);
                }
            }
        }
        Err(now) => {
            c.0 = now;
            READ_DROPS.fetch_add(1, Relaxed);
            c.1.clear();
        }
    }
}

pub fn report(frames: u64) {
    crate::report(format_args!(
        "readable-memory checks over the last {frames} frames: {} VirtualQuery calls taking {:.1} ms (all threads); {} changed ranges applied to the threads' caches, {} whole-cache drops",
        READ_QUERIES.swap(0, Relaxed),
        READ_QUERY_US.swap(0, Relaxed) as f64 / 1000.0,
        READ_RANGES.swap(0, Relaxed),
        READ_DROPS.swap(0, Relaxed)
    ));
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
    fn texture_backing_uses_every_mapped_page_and_respects_partial_edges() {
        use super::{spans_with, BackingSpans, PAGE};
        let m = [(2, Some(9 * PAGE)), (3, Some(10 * PAGE)), (5, Some(9 * PAGE))].into_iter().collect();
        assert_eq!(spans_with(&m, 2 * PAGE + 3, 2 * PAGE - 7), Some(BackingSpans::Single(9 * PAGE + 3)));
        assert_eq!(spans_with(&m, PAGE + 5, 4 * PAGE), Some(BackingSpans::Multiple(vec![(PAGE + 5, PAGE - 5), (9 * PAGE, 2 * PAGE), (4 * PAGE, PAGE), (9 * PAGE, 5)])));
        let gaps = [(2, None)].into_iter().collect();
        assert_eq!(spans_with(&gaps, 2 * PAGE - 1, 2), None);
        assert_eq!(spans_with(&m, u64::MAX - 2, 4), None);
    }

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
        bb_xmem::note_changed((base + (128 << 10)) as usize, 128 << 10);
        assert!(readable_until(base + (128 << 10), 128 << 10) >= base + (256 << 10));
    }

    #[test]
    fn a_change_elsewhere_keeps_answers() {
        use super::queries_here;
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
        let a = unsafe { VirtualAlloc(std::ptr::null(), 256 << 10, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        let b = unsafe { VirtualAlloc(std::ptr::null(), 256 << 10, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert!(a != 0 && b != 0);
        assert!(readable_until(a, 256 << 10) >= a + (256 << 10));
        let q = queries_here();
        assert!(readable_until(a + 4096, 64 << 10) >= a + (68 << 10));
        assert_eq!(queries_here(), q, "asked again: from the cache");
        for _ in 0..100 {
            bb_xmem::note_changed(b as usize, 64 << 10);
        }
        assert!(readable_until(a, 256 << 10) >= a + (256 << 10));
        assert_eq!(queries_here(), q, "a change elsewhere: still from the cache");
        assert!(unsafe { VirtualFree((a + (128 << 10)) as *mut _, 128 << 10, MEM_DECOMMIT) } != 0);
        bb_xmem::note_changed((a + (128 << 10)) as usize, 128 << 10);
        assert_eq!(readable_until(a + (128 << 10), 4096), a + (128 << 10));
        assert!(queries_here() > q, "a change there: asked again");
        let q = queries_here();
        assert!(readable_until(a, 64 << 10) >= a + (64 << 10));
        assert_eq!(queries_here(), q);
    }

    #[test]
    fn a_commit_through_the_titles_virtual_alloc_is_seen() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, VirtualFree};
        let base = unsafe { VirtualAlloc(std::ptr::null(), 128 << 10, MEM_RESERVE, PAGE_READWRITE) } as u64;
        assert!(base != 0);
        assert_eq!(readable_until(base, 4096), base);
        let p = unsafe { bb_xmem::VirtualAllocX(base as *mut _, 64 << 10, MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_eq!(p, base);
        assert!(readable_until(base, 64 << 10) >= base + (64 << 10));
        assert!(unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) } != 0);
        bb_xmem::note_changed(base as usize, 128 << 10);
    }

    #[test]
    #[ignore]
    fn lookups_during_a_map_storm() {
        use bb_xmem::physical::{XMemAllocatePhysicalPages, XMemMapPhysicalPages};
        use bb_xmem::{KB64, MEM_64K_PAGES, XMEM_CPU, XMEM_MAPPABLE, XMemVirtualAlloc};
        use super::queries_here;
        const VIEWS: usize = 4000;
        unsafe {
            let big = 1usize << 30;
            let p = VirtualAlloc(std::ptr::null(), big, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as *mut u8;
            assert!(!p.is_null());
            for o in (0..big).step_by(4096) {
                p.add(o).write(1);
            }
            let mut pages = [0usize; 64];
            let mut count = 64usize;
            assert_eq!(XMemAllocatePhysicalPages(0, &mut count, pages.as_mut_ptr()), 1);
            let at = XMemVirtualAlloc(std::ptr::null_mut(), (VIEWS + 1000) * KB64, MEM_64K_PAGES | MEM_RESERVE, XMEM_CPU | XMEM_MAPPABLE, PAGE_READWRITE) as usize;
            for i in 0..VIEWS + 1000 {
                XMemMapPhysicalPages((at + i * KB64) as *mut _, 1, &pages[i % 64]);
            }
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let s2 = stop.clone();
            let mapper = std::thread::spawn(move || {
                let mut n = 0u64;
                while !s2.load(std::sync::atomic::Ordering::Relaxed) {
                    for i in VIEWS..VIEWS + 1000 {
                        let va = (at + i * KB64) as *mut std::ffi::c_void;
                        XMemMapPhysicalPages(va, 1, std::ptr::null());
                        XMemMapPhysicalPages(va, 1, &pages[i % 64]);
                        n += 2;
                    }
                }
                n
            });
            let run = |lookups: u64, f: &dyn Fn(u64, u64) -> u64| {
                let mut x = 12345u64;
                let t = std::time::Instant::now();
                for _ in 0..lookups {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let (va, n) = if x >> 63 == 0 { (p as u64 + (x >> 20) % (big as u64 - 65536), 8192) } else { ((at + ((x >> 20) as usize % VIEWS) * KB64) as u64, 4096) };
                    assert!(f(va, n) >= va + n);
                }
                t.elapsed().as_secs_f64() * 1e6 / lookups as f64
            };
            let q0 = queries_here();
            let us = run(200_000, &|va, n| readable_until(va, n));
            println!("this build: {us:.2} us a lookup, {} VirtualQuery calls in 200000 lookups", queries_here() - q0);
            let us = run(2_000, &|va, n| old_readable_until(va, n));
            println!("the cache before H73 (a8d5c51, copied below): {us:.1} us a lookup (2000 lookups)");
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let maps = mapper.join().unwrap();
            println!("{maps} map calls meanwhile");
        }
    }

    fn old_readable_until(addr: u64, need: u64) -> u64 {
        use std::sync::atomic::Ordering::SeqCst;
        thread_local! {
            static CACHE: std::cell::RefCell<(u64, std::collections::HashMap<u64, bool>)> = std::cell::RefCell::new((u64::MAX, Default::default()));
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
                    let (ok, region_end) = super::query(end);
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

    #[test]
    fn kept_unless_touched_during_the_query() {
        let seq = bb_xmem::CHANGE_SEQ.load(std::sync::atomic::Ordering::SeqCst);
        assert!(super::untouched_since(seq, 0x50_0000, 0x50_0010));
        bb_xmem::note_changed(0x5_1000_0000, 0x1_0000);
        assert!(super::untouched_since(seq, 0x50_0000, 0x50_0010), "a change elsewhere");
        bb_xmem::note_changed(0x5_0000_8000, 0x1000);
        assert!(!super::untouched_since(seq, 0x50_0000, 0x50_0010), "a change there");
        assert!(!super::untouched_since(u64::MAX, 0x50_0000, 0x50_0010), "a sequence number the log does not hold");
    }

    #[test]
    fn spans_answer_and_cut() {
        let mut m = super::Spans::default();
        m.insert(100, 1000, true);
        m.insert(1000, 1001, false);
        assert_eq!(m.get(99), None);
        assert_eq!(m.get(100), Some((true, 1000)));
        assert_eq!(m.get(999), Some((true, 1000)));
        assert_eq!(m.get(1000), Some((false, 1001)));
        assert_eq!(m.get(1001), None);
        m.drop_range(200, 300);
        assert_eq!(m.get(150), Some((true, 200)));
        assert_eq!(m.get(250), None);
        assert_eq!(m.get(300), Some((true, 1000)));
        m.drop_range(150, 400);
        assert_eq!((m.get(149), m.get(150), m.get(399), m.get(400)), (Some((true, 150)), None, None, Some((true, 1000))));
        m.drop_range(0, 2000);
        assert_eq!(m.get(500), None);
        assert!(m.0.is_empty());
        m.insert(10, 20, true);
        m.insert(15, 30, false);
        assert_eq!((m.get(14), m.get(15), m.get(29)), (Some((true, 15)), Some((false, 30)), Some((false, 30))));
    }
}
