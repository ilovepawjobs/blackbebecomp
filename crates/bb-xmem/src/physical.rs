
use crate::{KB64, Kind, MB2, Region, XMEM_2MB_CLUSTERS, cpu_protection, fail, register, unregister};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_ADDRESS, ERROR_INVALID_PARAMETER, ERROR_NOT_ENOUGH_MEMORY, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER,
    FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, MapViewOfFile3, PAGE_NOACCESS, PAGE_READWRITE, SEC_COMMIT, UnmapViewOfFile,
    UnmapViewOfFile2, VirtualFree,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

struct Section {
    handle: HANDLE,
    pages: usize,
    live: usize,
    gpu_optimal: bool,
    view: usize,
}

unsafe impl Send for Section {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct View {
    section: usize,
    offset: u64,
}

#[derive(Clone, Copy, Debug)]
struct Piece {
    len: usize,
    view: Option<View>,
}

struct Reservation {
    size: usize,
    protect: u32,
    page: usize,
    pieces: BTreeMap<usize, Piece>,
}

struct State {
    sections: BTreeMap<usize, Section>,
    next_page: usize,
    reservations: BTreeMap<usize, Reservation>,
    allocated: usize,
}

static STATE: Mutex<State> = Mutex::new(State {
    sections: BTreeMap::new(),
    next_page: 0x100,
    reservations: BTreeMap::new(),
    allocated: 0,
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectionView {
    pub handle: HANDLE,
    pub key: usize,
    pub section_bytes: u64,
    pub title: usize,
    pub offset: u64,
    pub len: usize,
}

unsafe impl Send for SectionView {}

pub fn section_view(va: usize) -> Option<SectionView> {
    let st = STATE.lock().unwrap();
    let base = reservation_of(&st, va)?;
    let (&at, piece) = st.reservations.get(&base)?.pieces.range(..=va).next_back()?;
    if va >= at + piece.len {
        return None;
    }
    let v = piece.view?;
    let s = st.sections.get(&v.section)?;
    let mut len = piece.len;
    for (&next, p) in st.reservations.get(&base)?.pieces.range(at + piece.len..) {
        match p.view {
            Some(w) if next == at + len && w.section == v.section && w.offset == v.offset + len as u64 => len += p.len,
            _ => break,
        }
    }
    Some(SectionView { handle: s.handle, key: v.section, section_bytes: (s.pages * KB64) as u64, title: at, offset: v.offset, len })
}

pub fn allocated_pages() -> usize {
    STATE.lock().unwrap().allocated
}

fn process() -> HANDLE {
    unsafe { GetCurrentProcess() }
}

fn last_error() -> u32 {
    unsafe { GetLastError() }
}

pub const FRAMES_PER_PAGE: usize = 16;

fn index_of(pfn: usize) -> Option<usize> {
    (pfn % FRAMES_PER_PAGE == 0).then_some(pfn / FRAMES_PER_PAGE)
}

impl State {
    fn locate(&self, pfn: usize) -> Option<(usize, u64)> {
        let page = index_of(pfn)?;
        let (&first, s) = self.sections.range(..=page).next_back()?;
        (page < first + s.pages).then(|| (first, ((page - first) * KB64) as u64))
    }
}

pub fn page_pointer(page: usize) -> Option<*mut u8> {
    let st = STATE.lock().unwrap();
    let (first, offset) = st.locate(page)?;
    Some((st.sections[&first].view + offset as usize) as *mut u8)
}

pub fn write_pages(pages: &[usize], offset: usize, data: &[u8]) -> bool {
    let mut at = offset;
    let mut done = 0;
    while done < data.len() {
        let (index, within) = (at / KB64, at % KB64);
        let Some(&page) = pages.get(index) else { return false };
        let Some(p) = page_pointer(page) else { return false };
        let n = (KB64 - within).min(data.len() - done);
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr().add(done), p.add(within), n) };
        done += n;
        at += n;
    }
    true
}

pub fn read_pages(pages: &[usize], offset: usize, len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; len];
    let mut at = offset;
    let mut done = 0;
    while done < len {
        let (index, within) = (at / KB64, at % KB64);
        let p = page_pointer(*pages.get(index)?)?;
        let n = (KB64 - within).min(len - done);
        unsafe { std::ptr::copy_nonoverlapping(p.add(within), out.as_mut_ptr().add(done), n) };
        done += n;
        at += n;
    }
    Some(out)
}

pub(crate) fn reserve(base: usize, size: usize, page: usize, xmem_flags: u64, protect: u32) -> usize {
    let size = size.div_ceil(page) * page;
    let mut changing = crate::Changing::range(base, if base != 0 { size } else { 0 });
    let at = crate::virtual_alloc(base, size, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, if page == MB2 { MB2 } else { KB64 }, crate::window(xmem_flags));
    if at == 0 {
        return 0;
    }
    changing.also(at, size);
    let mut pieces = BTreeMap::new();
    pieces.insert(at, Piece { len: size, view: None });
    STATE.lock().unwrap().reservations.insert(at, Reservation { size, protect: cpu_protection(protect), page, pieces });
    register(Region { generation: 0, base: at, size, xmem_flags, protect, page, kind: Kind::Mappable });
    at
}

pub(crate) fn adopt(base: usize, size: usize, page: usize, xmem_flags: u64, protect: u32) -> usize {
    let _changing = crate::Changing::range(base, size);
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    if base == 0 || base % KB64 != 0 || size % page != 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { VirtualQuery(base as *const c_void, &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) } != 0;
    if !ok || info.State != MEM_RESERVE || info.BaseAddress as usize != base || info.RegionSize < size {
        return fail(ERROR_INVALID_ADDRESS, 0);
    }
    let mut pieces = BTreeMap::new();
    pieces.insert(base, Piece { len: size, view: None });
    STATE.lock().unwrap().reservations.insert(base, Reservation { size, protect: cpu_protection(protect), page, pieces });
    register(Region { generation: 0, base, size, xmem_flags, protect, page, kind: Kind::Mappable });
    base
}

pub(crate) fn release(base: usize) -> bool {
    let mut changing = crate::Changing::range(0, 0);
    let mut st = STATE.lock().unwrap();
    let Some(r) = st.reservations.remove(&base) else { return false };
    changing.also(base, r.size);
    drop(st);
    let mut ok = true;
    for (&start, piece) in &r.pieces {
        unsafe {
            if piece.view.is_some() {
                ok &= UnmapViewOfFile2(process(), MEMORY_MAPPED_VIEW_ADDRESS { Value: start as *mut c_void }, crate::MEM_PRESERVE_PLACEHOLDER) != 0;
            }
            ok &= VirtualFree(start as *mut c_void, 0, MEM_RELEASE) != 0;
        }
    }
    unregister(base);
    ok
}

pub unsafe extern "system" fn XMemAllocatePhysicalPages(xmem_flags: u64, count: *mut usize, pages: *mut usize) -> i32 {
    let Some(n) = (unsafe { count.as_mut() }) else { return fail(ERROR_INVALID_PARAMETER, 0) };
    let requested = std::mem::replace(n, 0);
    let clusters = xmem_flags & XMEM_2MB_CLUSTERS != 0;
    if requested == 0 || pages.is_null() || (clusters && requested % 32 != 0) {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let Some(bytes) = requested.checked_mul(KB64) else { return fail(ERROR_NOT_ENOUGH_MEMORY, 0) };
    let bytes = bytes as u64;
    let handle = unsafe {
        CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, (bytes >> 32) as u32, bytes as u32, std::ptr::null())
    };
    if handle.is_null() {
        return 0;
    }
    let mut changing = crate::Changing::range(0, 0);
    let view = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, 0) }.Value as usize;
    if view == 0 {
        let error = last_error();
        unsafe { CloseHandle(handle) };
        return fail(error, 0);
    }
    changing.also(view, bytes as usize);
    drop(changing);
    let gpu_optimal = crate::gpu_optimal(xmem_flags & crate::XMEM_BANDWIDTH_MASK);
    let mut st = STATE.lock().unwrap();
    let first = if clusters { st.next_page.next_multiple_of(32) } else { st.next_page };
    let Some(next) = first.checked_add(requested).filter(|next| *next <= usize::MAX / FRAMES_PER_PAGE) else {
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut c_void }); CloseHandle(handle); }
        return fail(ERROR_NOT_ENOUGH_MEMORY, 0);
    };
    st.next_page = next;
    st.sections.insert(first, Section { handle, pages: requested, live: requested, gpu_optimal, view });
    st.allocated += requested;
    drop(st);
    for i in 0..requested {
        unsafe { pages.add(i).write((first + i) * FRAMES_PER_PAGE) };
    }
    *n = requested;
    crate::charge(bytes, gpu_optimal);
    crate::trace(format_args!("XMemAllocatePhysicalPages(flags {xmem_flags:#x}, {} pages) -> first frame {:#x}", *n, first * FRAMES_PER_PAGE));
    1
}

pub unsafe extern "system" fn XMemFreePhysicalPages(count: usize, pages: *const usize) -> i32 {
    let mut changing = crate::Changing::range(0, 0);
    if pages.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let mut st = STATE.lock().unwrap();
    let mut all = true;
    for i in 0..count {
        let page = unsafe { pages.add(i).read() };
        let Some((first, _)) = st.locate(page) else {
            all = false;
            continue;
        };
        let s = st.sections.get_mut(&first).unwrap();
        s.live -= 1;
        st.allocated -= 1;
        let s = &st.sections[&first];
        crate::uncharge(KB64 as u64, s.gpu_optimal);
        if s.live == 0 {
            let s = st.sections.remove(&first).unwrap();
            changing.also(s.view, s.pages * KB64);
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: s.view as *mut c_void });
                CloseHandle(s.handle);
            }
        }
    }
    if all { 1 } else { fail(ERROR_INVALID_PARAMETER, 0) }
}

fn map(st: &mut State, base: usize, va: usize, pages: &[Option<usize>]) -> Result<(), u32> {
    let _changing = crate::Changing::range(va, pages.len() * KB64);
    let end = va + pages.len() * KB64;
    let profile = (pages.len() >= 16_384 && std::env::var_os("BLACKBEBE_XMEM_MAP_PROFILE").is_some()).then(std::time::Instant::now);
    let mut split_elapsed = std::time::Duration::ZERO;
    let mut view_elapsed = std::time::Duration::ZERO;
    let mut splits = 0usize;
    let mut views = 0usize;
    let mut next_report = 4096usize;
    {
        let mut seen = std::collections::BTreeSet::new();
        if pages.iter().flatten().any(|p| !seen.insert(*p)) {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
                let first: Vec<_> = pages.iter().take(8).collect();
                crate::trace(format_args!("map: one page twice in one call at {va:#x} ({} entries, reservation page {:#x}): {first:?}", pages.len(), st.reservations.get(&base).map(|r| r.page).unwrap_or(0)));
                eprintln!("xmem: map: one page twice in one call at {va:#x} ({} entries): {first:?}", pages.len());
            }
        }
    }
    let mut located = Vec::with_capacity(pages.len());
    for p in pages {
        located.push(match p {
            Some(p) => Some(st.locate(*p).ok_or(ERROR_INVALID_PARAMETER)?),
            None => None,
        });
    }
    let handles: BTreeMap<usize, HANDLE> = st.sections.iter().map(|(k, s)| (*k, s.handle)).collect();
    let r = st.reservations.get_mut(&base).ok_or(ERROR_INVALID_ADDRESS)?;
    if va < base || end > base + r.size || va % KB64 != 0 {
        return Err(ERROR_INVALID_ADDRESS);
    }
    let protect = r.protect;
    let first = *r.pieces.range(..=va).next_back().ok_or(ERROR_INVALID_ADDRESS)?.0;
    let over: Vec<(usize, Piece)> = r.pieces.range(first..end).filter(|(k, p)| *k + p.len > va).map(|(k, p)| (*k, *p)).collect();
    if over.is_empty() {
        return Err(ERROR_INVALID_ADDRESS);
    }
    let mut keep = Vec::new();
    for &(start, piece) in &over {
        if let Some(v) = piece.view {
            if unsafe { UnmapViewOfFile2(process(), MEMORY_MAPPED_VIEW_ADDRESS { Value: start as *mut c_void }, crate::MEM_PRESERVE_PLACEHOLDER) } == 0 {
                return Err(last_error());
            }
            if start < va {
                keep.push((start, va - start, v));
            }
            if start + piece.len > end {
                keep.push((end, start + piece.len - end, View { section: v.section, offset: v.offset + (end - start) as u64 }));
            }
        }
        r.pieces.remove(&start);
    }
    let a = over[0].0;
    let b = over.last().map(|(s, p)| s + p.len).unwrap();
    unsafe {
        if over.len() > 1 && VirtualFree(a as *mut c_void, b - a, MEM_RELEASE | crate::MEM_COALESCE_PLACEHOLDERS) == 0 {
            return Err(last_error());
        }
        if a < va && VirtualFree(a as *mut c_void, va - a, MEM_RELEASE | crate::MEM_PRESERVE_PLACEHOLDER) == 0 {
            return Err(last_error());
        }
        if end < b && VirtualFree(va as *mut c_void, end - va, MEM_RELEASE | crate::MEM_PRESERVE_PLACEHOLDER) == 0 {
            return Err(last_error());
        }
    }
    if a < va {
        r.pieces.insert(a, Piece { len: va - a, view: None });
    }
    if end < b {
        r.pieces.insert(end, Piece { len: b - end, view: None });
    }
    let map_view = |at: usize, len: usize, v: View, views: &mut usize, view_elapsed: &mut std::time::Duration| -> Result<(), u32> {
        let started = std::time::Instant::now();
        let p = unsafe { MapViewOfFile3(handles[&v.section], process(), at as *const c_void, v.offset, len, MEM_REPLACE_PLACEHOLDER, protect, std::ptr::null_mut(), 0) };
        let result = if p.Value.is_null() { Err(last_error()) } else { Ok(()) };
        let elapsed = started.elapsed();
        if profile.is_some() {
            *view_elapsed += elapsed;
            *views += 1;
        }
        if elapsed.as_millis() >= 100 {
            eprintln!("xmem: mapping {len:#x} bytes at {at:#x}, section {:#x} offset {:#x}, took {} ms", v.section, v.offset, elapsed.as_millis());
        }
        result
    };
    for (at, len, v) in keep {
        map_view(at, len, v, &mut views, &mut view_elapsed)?;
        r.pieces.insert(at, Piece { len, view: Some(v) });
    }
    let mut i = 0;
    let mut placeholder_start = va;
    while i < located.len() {
        let mut j = i + 1;
        while j < located.len()
            && match (located[i], located[j - 1], located[j]) {
                (None, _, None) => true,
                _ => false,
            }
        {
            j += 1;
        }
        let at = va + i * KB64;
        let len = (j - i) * KB64;
        if at + len < end {
            let started = profile.map(|_| std::time::Instant::now());
            if unsafe { VirtualFree(at as *mut c_void, len, MEM_RELEASE | crate::MEM_PRESERVE_PLACEHOLDER) } == 0 {
                return Err(last_error());
            }
            if let Some(started) = started {
                split_elapsed += started.elapsed();
                splits += 1;
            }
        }
        debug_assert_eq!(placeholder_start, at);
        match located[i] {
            Some((section, offset)) => {
                let v = View { section, offset };
                map_view(at, len, v, &mut views, &mut view_elapsed)?;
                r.pieces.insert(at, Piece { len, view: Some(v) });
            }
            None => {
                r.pieces.insert(at, Piece { len, view: None });
            }
        }
        placeholder_start = at + len;
        i = j;
        if let Some(started) = profile
            && (i >= next_report || i == located.len())
        {
            eprintln!("xmem: bulk map {va:#x}: {i}/{} pages in {} ms; {splits} splits {} ms; {views} view replacements {} ms",
                located.len(), started.elapsed().as_millis(), split_elapsed.as_millis(), view_elapsed.as_millis());
            next_report = (i / 4096 + 1) * 4096;
        }
    }
    Ok(())
}

fn reservation_of(st: &State, va: usize) -> Option<usize> {
    let (&base, r) = st.reservations.range(..=va).next_back()?;
    (va < base + r.size).then_some(base)
}

fn expand(page: usize, entries: impl Iterator<Item = Option<usize>>) -> Vec<Option<usize>> {
    let per = page / KB64;
    entries.flat_map(|e| (0..per).map(move |k| e.map(|p| p + k * FRAMES_PER_PAGE))).collect()
}

pub unsafe extern "system" fn XMemMapPhysicalPages(va: *mut c_void, count: usize, pages: *const usize) -> *mut c_void {
    let mut st = STATE.lock().unwrap();
    let Some(base) = reservation_of(&st, va as usize) else { return fail(ERROR_INVALID_ADDRESS, std::ptr::null_mut()) };
    let page = st.reservations[&base].page;
    let entries = (0..count).map(|i| if pages.is_null() { None } else { Some(unsafe { pages.add(i).read() }) });
    let list = expand(page, entries);
    crate::trace(format_args!("XMemMapPhysicalPages({va:?}, {count}, first {:?})", list.first()));
    match map(&mut st, base, va as usize, &list) {
        Ok(()) => {
            note(va as usize, &list, "XMemMapPhysicalPages");
            va
        }
        Err(e) => {
            eprintln!("xmem: XMemMapPhysicalPages({va:?}, {count}) failed: error {e}");
            fail(e, std::ptr::null_mut())
        }
    }
}

pub unsafe extern "system" fn XMemMapPhysicalPagesScatter(addresses: *const *mut c_void, count: usize, pages: *const usize) -> i32 {
    if addresses.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let mut st = STATE.lock().unwrap();
    let mut i = 0;
    while i < count {
        let (va, pg) = unsafe { (addresses.add(i).read() as usize, if pages.is_null() { 0 } else { pages.add(i).read() }) };
        let Some(base) = reservation_of(&st, va) else {
            eprintln!("xmem: XMemMapPhysicalPagesScatter at {va:#x}: not in a mappable reservation");
            return fail(ERROR_INVALID_ADDRESS, 0);
        };
        let mut group = vec![(pg != 0).then_some(pg)];
        let mut j = i + 1;
        while j < count {
            let (va2, pg2) = unsafe { (addresses.add(j).read() as usize, if pages.is_null() { 0 } else { pages.add(j).read() }) };
            if va2 != va + group.len() * KB64 || reservation_of(&st, va2) != Some(base) {
                break;
            }
            group.push((pg2 != 0).then_some(pg2));
            j += 1;
        }
        let mapped = map(&mut st, base, va, &group);
        if mapped.is_ok() {
            note(va, &group, "XMemMapPhysicalPagesScatter");
        }
        if let Err(e) = mapped {
            eprintln!("xmem: XMemMapPhysicalPagesScatter at {va:#x} ({} pages) failed: error {e}", group.len());
            return fail(e, 0);
        }
        i = j;
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MEM_2MB_PAGES, MEM_64K_PAGES, PAGE_GRAPHICS_COHERENT, PAGE_GRAPHICS_READWRITE, XMEM_CPU, XMEM_GRAPHICS, XMEM_MAPPABLE, XMemVirtualAlloc, VirtualFreeX};
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, PAGE_READONLY};

    #[test]
    fn failed_physical_allocation_returns_zero_pages() {
        unsafe {
            let mut page = 0x1234usize;
            for (flags, requested) in [(0, usize::MAX), (XMEM_2MB_CLUSTERS, 31), (0, 0)] {
                let mut count = requested;
                assert_eq!(XMemAllocatePhysicalPages(flags, &mut count, &mut page), 0);
                assert_eq!(count, 0);
                assert_eq!(page, 0x1234);
            }
            let mut count = 1;
            assert_eq!(XMemAllocatePhysicalPages(0, &mut count, std::ptr::null_mut()), 0);
            assert_eq!(count, 0);
        }
    }

    #[test]
    fn the_platform_example_maps_one_page_twice() {
        unsafe {
            let mut pages = [0usize; 64];
            let mut count = 64usize;
            assert_eq!(XMemAllocatePhysicalPages(XMEM_2MB_CLUSTERS, &mut count, pages.as_mut_ptr()), 1);
            assert_eq!(count, 64);
            assert_eq!(pages[0] % 32, 0);
            let rw = XMemVirtualAlloc(std::ptr::null_mut(), 4 << 20, MEM_64K_PAGES | MEM_RESERVE, XMEM_CPU | XMEM_MAPPABLE, PAGE_READWRITE);
            let ro = XMemVirtualAlloc(std::ptr::null_mut(), 4 << 20, MEM_2MB_PAGES | MEM_RESERVE, XMEM_CPU | XMEM_MAPPABLE, PAGE_READONLY);
            assert!(!rw.is_null() && !ro.is_null());
            assert_eq!(XMemMapPhysicalPages(rw, 64, pages.as_ptr()), rw);
            assert_eq!(XMemMapPhysicalPages(ro, 2, [pages[0], pages[32]].as_ptr()), ro);
            assert_eq!(backing_key(rw as usize + 19), backing_key(ro as usize + 19));
            assert_ne!(backing_key(rw as usize + 19), backing_key(ro as usize + 20));
            assert!(backing_key(rw as usize + 19).is_some());
            std::ptr::write_bytes(rw as *mut u8, 0x17, 4 << 20);
            let a = std::slice::from_raw_parts(rw as *const u8, 4 << 20);
            let b = std::slice::from_raw_parts(ro as *const u8, 4 << 20);
            assert!(a == b);
            assert_eq!(XMemMapPhysicalPages(ro, 2, std::ptr::null()), ro);
            assert_eq!(backing_key(ro as usize + 19), None);
            assert!(backing_key(rw as usize + 19).is_some());
            assert_eq!(XMemMapPhysicalPages(rw, 64, std::ptr::null()), rw);
            assert_eq!(XMemFreePhysicalPages(64, pages.as_ptr()), 1);
            assert_eq!(VirtualFreeX(rw, 0, MEM_RELEASE), 1);
            assert_eq!(VirtualFreeX(ro, 0, MEM_RELEASE), 1);
        }
    }

    #[test]
    fn a_split_placeholder_becomes_a_mappable_reservation() {
        use crate::{MEM_PRESERVE_PLACEHOLDER, XMEM_GRAPHICS_32BIT_ADDRESS};
        use windows_sys::Win32::System::Memory::{MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER};
        unsafe {
            let ph = XMemVirtualAlloc(std::ptr::null_mut(), 32 * KB64, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, XMEM_CPU, PAGE_NOACCESS) as usize;
            assert!(ph != 0);
            assert_eq!(VirtualFreeX(ph as *mut c_void, 10 * KB64, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER), 1, "split");
            let r = XMemVirtualAlloc(ph as *mut c_void, 10 * KB64, MEM_64K_PAGES | MEM_RESERVE | MEM_REPLACE_PLACEHOLDER, XMEM_GRAPHICS_32BIT_ADDRESS | XMEM_MAPPABLE, 0x1004);
            assert_eq!(r as usize, ph);
            let mut pages = [0usize; 2];
            let mut count = 2usize;
            assert_eq!(XMemAllocatePhysicalPages(0, &mut count, pages.as_mut_ptr()), 1);
            assert_eq!(XMemMapPhysicalPages(r, 2, pages.as_ptr()), r);
            *(r as *mut u32) = 5;
            assert_eq!(read_pages(&pages, 0, 4).unwrap(), 5u32.to_le_bytes());
            assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
            assert_eq!(VirtualFreeX(r, 0, MEM_RELEASE), 1);
        }
    }

    #[test]
    fn random_maps_match_the_model() {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, MEM_COMMIT, VirtualQuery};
        unsafe {
            let mut frames = Vec::new();
            for _ in 0..2 {
                let mut p = [0usize; 12];
                let mut n = 12usize;
                assert_eq!(XMemAllocatePhysicalPages(0, &mut n, p.as_mut_ptr()), 1);
                frames.extend_from_slice(&p);
            }
            for f in &frames {
                assert!(write_pages(&[*f], 0x100, &(*f as u64).to_le_bytes()));
            }
            const SLOTS: usize = 48;
            let at = XMemVirtualAlloc(std::ptr::null_mut(), SLOTS * KB64, MEM_64K_PAGES | MEM_RESERVE, XMEM_CPU | XMEM_MAPPABLE, PAGE_READWRITE) as usize;
            assert!(at != 0);
            let mut model: Vec<Option<usize>> = vec![None; SLOTS];
            let mut seed = 0x1234_5678_9abc_def0u64;
            let mut rnd = |n: usize| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((seed >> 33) as usize) % n
            };
            let mut history: Vec<String> = Vec::new();
            for step in 0..5000 {
                let count = 1 + rnd(8);
                let frame = |r: &mut dyn FnMut(usize) -> usize| if r(5) == 0 { 0 } else { frames[r(frames.len())] };
                if rnd(2) == 0 {
                    let start = rnd(SLOTS - count + 1);
                    let consecutive = rnd(2) == 0;
                    let first = rnd(frames.len() - count + 1);
                    let list: Vec<usize> = (0..count).map(|k| if consecutive { frames[first + k] } else { frames[rnd(frames.len())] }).collect();
                    let null = rnd(10) == 0;
                    let r = XMemMapPhysicalPages((at + start * KB64) as *mut c_void, count, if null { std::ptr::null() } else { list.as_ptr() });
                    assert!(!r.is_null(), "step {step}: map failed");
                    for k in 0..count {
                        model[start + k] = if null || list[k] == 0 { None } else { Some(list[k]) };
                    }
                    history.push(format!("map {start}+{count} {:?}", if null { vec![] } else { list }));
                } else {
                    let mut slots: Vec<usize> = Vec::new();
                    while slots.len() < count {
                        let s = if !slots.is_empty() && rnd(2) == 0 { (slots[slots.len() - 1] + 1) % SLOTS } else { rnd(SLOTS) };
                        if !slots.contains(&s) {
                            slots.push(s);
                        }
                    }
                    let list: Vec<usize> = (0..count).map(|_| frame(&mut rnd)).collect();
                    let vas: Vec<*mut c_void> = slots.iter().map(|s| (at + s * KB64) as *mut c_void).collect();
                    assert_eq!(XMemMapPhysicalPagesScatter(vas.as_ptr(), count, list.as_ptr()), 1, "step {step}: scatter failed");
                    for (k, s) in slots.iter().enumerate() {
                        model[*s] = if list[k] == 0 { None } else { Some(list[k]) };
                    }
                    history.push(format!("scatter {slots:?} {list:?}"));
                }
                for (slot, want) in model.iter().enumerate() {
                    let va = at + slot * KB64;
                    let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                    VirtualQuery(va as *const c_void, &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>());
                    let mapped = mbi.State == MEM_COMMIT;
                    let tail = || history.iter().rev().take(6).cloned().collect::<Vec<_>>().join(" | ");
                    match want {
                        Some(f) => {
                            assert!(mapped, "step {step}: slot {slot} should show frame {f:#x} but is not mapped; last calls: {}", tail());
                            let got = ((va + 0x100) as *const u64).read();
                            assert_eq!(got, *f as u64, "step {step}: slot {slot} shows frame {got:#x}, not {f:#x}; last calls: {}", tail());
                        }
                        None => assert!(!mapped, "step {step}: slot {slot} should be unmapped; last calls: {}", tail()),
                    }
                }
            }
            assert_eq!(XMemMapPhysicalPages(at as *mut c_void, SLOTS, std::ptr::null()), at as *mut c_void);
            assert_eq!(VirtualFreeX(at as *mut c_void, 0, MEM_RELEASE), 1);
            assert_eq!(XMemFreePhysicalPages(frames.len(), frames.as_ptr()), 1);
        }
    }

    #[test]
    fn partial_remaps_preserve_neighbours_after_a_bulk_map() {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, MEM_COMMIT, VirtualQuery};
        unsafe {
            let mut pages = [0usize; 320];
            let mut count = pages.len();
            assert_eq!(XMemAllocatePhysicalPages(0, &mut count, pages.as_mut_ptr()), 1);
            let at = XMemVirtualAlloc(std::ptr::null_mut(), pages.len() * KB64, MEM_64K_PAGES | MEM_RESERVE, XMEM_CPU | XMEM_MAPPABLE, PAGE_READWRITE) as usize;
            assert!(at != 0);
            let phase = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let missing = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let (p, d, m) = (phase.clone(), done.clone(), missing.clone());
            let (ready, receive) = std::sync::mpsc::channel();
            let watcher = std::thread::spawn(move || {
                use std::sync::atomic::Ordering::SeqCst;
                ready.send(()).unwrap();
                while !d.load(SeqCst) {
                    let before = p.load(SeqCst);
                    if before & 1 == 0 {
                        std::thread::yield_now();
                        continue;
                    }
                    let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                    VirtualQuery((at + 160 * KB64) as *const c_void, &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>());
                    if before == p.load(SeqCst) && info.State != MEM_COMMIT {
                        m.fetch_add(1, SeqCst);
                    }
                }
            });
            receive.recv().unwrap();
            for _ in 0..128 {
                assert_eq!(XMemMapPhysicalPages(at as *mut c_void, pages.len(), pages.as_ptr()) as usize, at);
                phase.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                assert_eq!(XMemMapPhysicalPages(at as *mut c_void, 1, pages[1..].as_ptr()) as usize, at);
                phase.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            watcher.join().unwrap();
            let seen = missing.load(std::sync::atomic::Ordering::SeqCst);
            assert_eq!(XMemMapPhysicalPages(at as *mut c_void, pages.len(), std::ptr::null()) as usize, at);
            assert_eq!(VirtualFreeX(at as *mut c_void, 0, MEM_RELEASE), 1);
            assert_eq!(XMemFreePhysicalPages(pages.len(), pages.as_ptr()), 1);
            assert_eq!(seen, 0, "a page outside the remapped range became unmapped");
        }
    }

    #[test]
    fn remapping_neighbours_never_unmaps_a_page() {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, MEM_COMMIT, VirtualQuery};
        unsafe {
            let mut frames = [0usize; 16];
            let mut n = 16usize;
            assert_eq!(XMemAllocatePhysicalPages(0, &mut n, frames.as_mut_ptr()), 1);
            let at = XMemVirtualAlloc(std::ptr::null_mut(), 8 * KB64, MEM_64K_PAGES | MEM_RESERVE, XMEM_CPU | XMEM_MAPPABLE, PAGE_READWRITE) as usize;
            assert!(!XMemMapPhysicalPages(at as *mut c_void, 8, frames.as_ptr()).is_null());
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let missing = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
            let watched = at + 3 * KB64;
            let (s2, m2) = (stop.clone(), missing.clone());
            let watcher = std::thread::spawn(move || {
                while !s2.load(std::sync::atomic::Ordering::Relaxed) {
                    let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                    VirtualQuery(watched as *const c_void, &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>());
                    if mbi.State != MEM_COMMIT {
                        m2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            });
            for k in 0..2000 {
                let f = frames[8 + k % 8];
                for slot in [0usize, 1, 2, 4, 5, 6, 7] {
                    assert!(!XMemMapPhysicalPages((at + slot * KB64) as *mut c_void, 1, [f].as_ptr()).is_null());
                }
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            watcher.join().unwrap();
            assert_eq!(missing.load(std::sync::atomic::Ordering::Relaxed), 0, "page 3 was seen unmapped while its neighbours were remapped");
            assert_eq!(XMemMapPhysicalPages(at as *mut c_void, 8, std::ptr::null()), at as *mut c_void);
            assert_eq!(VirtualFreeX(at as *mut c_void, 0, MEM_RELEASE), 1);
            assert_eq!(XMemFreePhysicalPages(16, frames.as_ptr()), 1);
        }
    }

    #[test]
    fn partial_remaps_and_scatter() {
        unsafe {
            let mut pages = [0usize; 8];
            let mut count = 8usize;
            assert_eq!(XMemAllocatePhysicalPages(0, &mut count, pages.as_mut_ptr()), 1);
            let at = XMemVirtualAlloc(std::ptr::null_mut(), 16 * KB64, MEM_64K_PAGES | MEM_RESERVE, XMEM_GRAPHICS | XMEM_MAPPABLE, PAGE_READWRITE | PAGE_GRAPHICS_READWRITE | PAGE_GRAPHICS_COHERENT) as usize;
            assert!(at != 0);
            assert!(crate::region_at(at).unwrap().graphics());
            assert!(!XMemMapPhysicalPages(at as *mut c_void, 8, pages.as_ptr()).is_null());
            for s in 0..8 {
                *((at + s * KB64) as *mut u32) = s as u32;
            }
            assert!(!XMemMapPhysicalPages((at + 3 * KB64) as *mut c_void, 1, [pages[7]].as_ptr()).is_null());
            let read = |s: usize| *((at + s * KB64) as *const u32);
            assert_eq!([read(0), read(1), read(2), read(3), read(4), read(7)], [0, 1, 2, 7, 4, 7]);
            *((at + 3 * KB64) as *mut u32) = 70;
            assert_eq!(read(7), 70, "one page, two addresses");
            let vas = [(at + 10 * KB64) as *mut c_void, (at + 11 * KB64) as *mut c_void, (at + 2 * KB64) as *mut c_void];
            assert_eq!(XMemMapPhysicalPagesScatter(vas.as_ptr(), 3, [pages[1], pages[2], 0].as_ptr()), 1);
            assert_eq!([read(10), read(11)], [1, 2]);
            let st = STATE.lock().unwrap();
            let r = &st.reservations[&at];
            let total: usize = r.pieces.values().map(|p| p.len).sum();
            assert_eq!(total, 16 * KB64, "the pieces still tile the reservation");
            assert!(r.pieces[&(at + 2 * KB64)].view.is_none());
            drop(st);
            assert_eq!(read_pages(&pages, 0, 4).unwrap(), 0u32.to_le_bytes());
            assert!(write_pages(&pages, 4 * KB64 + 8, &[9, 9]));
            assert_eq!(*((at + 4 * KB64 + 8) as *const u16), 0x0909);
            assert_eq!(XMemFreePhysicalPages(8, pages.as_ptr()), 1);
            assert_eq!(VirtualFreeX(at as *mut c_void, 0, MEM_RELEASE), 1);
        }
    }
}

pub fn report_aliases() {
    let Ok(st) = STATE.try_lock() else {
        eprintln!("xmem: physical mapping state is busy; skipping alias report");
        return;
    };
    let mut at: BTreeMap<(usize, u64), Vec<usize>> = BTreeMap::new();
    for r in st.reservations.values() {
        for (&start, piece) in &r.pieces {
            if let Some(v) = piece.view {
                for k in 0..piece.len / KB64 {
                    at.entry((v.section, v.offset + (k * KB64) as u64)).or_default().push(start + k * KB64);
                }
            }
        }
    }
    let shared: Vec<_> = at.iter().filter(|(_, vas)| vas.len() > 1).collect();
    eprintln!("xmem: {} mapped physical pages, {} of them at more than one address", at.len(), shared.len());
    for ((section, offset), vas) in shared.iter().take(20) {
        let list: Vec<String> = vas.iter().map(|v| format!("{v:#x}")).collect();
        eprintln!("xmem:   page {} at {}", section + (*offset as usize / KB64), list.join(", "));
    }
}

pub fn backing_key(va: usize) -> Option<(usize, u64)> {
    let st = STATE.lock().unwrap();
    let base = reservation_of(&st, va)?;
    let (&start, piece) = st.reservations.get(&base)?.pieces.range(..=va).next_back()?;
    let view = piece.view.filter(|_| va - start < piece.len)?;
    Some((view.section, view.offset.checked_add((va - start) as u64)?))
}

pub fn aliases_of(va: usize) -> Vec<usize> {
    let st = STATE.lock().unwrap();
    let Some(base) = reservation_of(&st, va) else { return Vec::new() };
    let r = &st.reservations[&base];
    let Some((&start, piece)) = r.pieces.range(..=va).next_back() else { return Vec::new() };
    let Some(v) = piece.view.filter(|_| va < start + piece.len) else { return Vec::new() };
    let want = (v.section, v.offset + ((va - start) / KB64 * KB64) as u64);
    let mut out = Vec::new();
    for r in st.reservations.values() {
        for (&s, p) in &r.pieces {
            if let Some(w) = p.view {
                for k in 0..p.len / KB64 {
                    if (w.section, w.offset + (k * KB64) as u64) == want {
                        out.push(s + k * KB64);
                    }
                }
            }
        }
    }
    out
}

struct PageHistory {
    maps: u32,
    unmaps: u32,
    last: Option<usize>,
    at_ms: u64,
    by: &'static str,
}

static HISTORY: Mutex<Option<std::collections::HashMap<usize, PageHistory>>> = Mutex::new(None);

fn note(va: usize, pages: &[Option<usize>], by: &'static str) {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let at_ms = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    let mut g = HISTORY.lock().unwrap();
    let h = g.get_or_insert_with(Default::default);
    for (k, p) in pages.iter().enumerate() {
        let e = h.entry(va / KB64 + k).or_insert(PageHistory { maps: 0, unmaps: 0, last: None, at_ms, by });
        if p.is_some() { e.maps += 1 } else { e.unmaps += 1 }
        e.last = *p;
        e.at_ms = at_ms;
        e.by = by;
    }
}

pub fn history_of(va: usize) -> String {
    let Ok(g) = HISTORY.try_lock() else { return "the page history is busy".into() };
    match g.as_ref().and_then(|h| h.get(&(va / KB64))) {
        None => format!("the page at {:#x} was never mapped or unmapped by the title", va & !(KB64 - 1)),
        Some(e) => format!(
            "the page at {:#x}: mapped {} times, unmapped {} times; last {} by {} at {} ms",
            va & !(KB64 - 1), e.maps, e.unmaps, match e.last { Some(p) => format!("mapped to frame {p:#x}"), None => "unmapped".into() }, e.by, e.at_ms
        ),
    }
}
