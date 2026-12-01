
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, Mutex, RwLock};

pub const MEM_WRITE_WATCH: u32 = 0x0020_0000;
const WRITE_WATCH_FLAG_RESET: u32 = 1;
pub const PAGE: usize = 4096;
const ROOM: usize = 4096;

#[repr(C)]
pub struct Overlapped {
    pub internal: usize,
    pub internal_high: usize,
    pub offset: u32,
    pub offset_high: u32,
    pub event: *mut c_void,
}

const STATUS_PENDING: usize = 0x103;
const ERROR_IO_PENDING: u32 = 997;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetWriteWatch(flags: u32, base: *const c_void, size: usize, addresses: *mut usize, count: *mut usize, granularity: *mut u32) -> u32;
    fn ReadFile(file: *mut c_void, buffer: *mut u8, bytes: u32, read: *mut u32, overlapped: *mut Overlapped) -> i32;
    fn ReadProcessMemory(process: *mut c_void, base: *const c_void, buffer: *mut c_void, size: usize, read: *mut usize) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn GetLastError() -> u32;
    fn SetLastError(error: u32);
}

static IN_FLIGHT: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());
static IN_FLIGHT_COUNT: AtomicU64 = AtomicU64::new(0);
pub static FILE_READS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub fn touches(addr: usize, len: usize) -> bool {
    if len == 0 || MODE.load(Relaxed) != 2 {
        return false;
    }
    let r = REGIONS.read().unwrap();
    let from = r.range(..=addr).next_back().map_or(addr, |(b, _)| *b);
    r.range(from..addr + len).any(|(_, t)| addr < t.base + t.size && addr + len > t.base)
}

pub unsafe extern "system" fn ReadFileX(file: *mut c_void, buffer: *mut u8, bytes: u32, read: *mut u32, overlapped: *mut Overlapped) -> i32 {
    let ok = unsafe { ReadFile(file, buffer, bytes, read, overlapped) };
    let error = unsafe { GetLastError() };
    if touches(buffer as usize, bytes as usize) {
        if ok == 0 && error == ERROR_IO_PENDING && !overlapped.is_null() {
            FILE_READS[1].fetch_add(1, Relaxed);
            IN_FLIGHT.lock().unwrap().push((buffer as usize, bytes as usize, overlapped as usize));
            IN_FLIGHT_COUNT.fetch_add(1, SeqCst);
        } else {
            FILE_READS[0].fetch_add(1, Relaxed);
        }
        changed(buffer as usize, bytes as usize);
        unsafe { SetLastError(error) };
    }
    ok
}

fn settle() {
    if IN_FLIGHT_COUNT.load(SeqCst) == 0 {
        return;
    }
    let mut ranges = Vec::new();
    {
        let mut list = IN_FLIGHT.lock().unwrap();
        list.retain(|&(addr, len, ov)| {
            let mut status = 0usize;
            let mut got = 0usize;
            let readable = unsafe { ReadProcessMemory(GetCurrentProcess(), ov as *const c_void, (&mut status as *mut usize).cast(), 8, &mut got) } != 0 && got == 8;
            ranges.push((addr, len));
            readable && status == STATUS_PENDING
        });
        IN_FLIGHT_COUNT.store(list.len() as u64, SeqCst);
    }
    for (addr, len) in ranges {
        changed(addr, len);
    }
}

static MODE: AtomicU8 = AtomicU8::new(0);

pub fn enabled() -> bool {
    match MODE.load(Relaxed) {
        0 => {
            let on = !std::env::var_os("BLACKBEBE_WRITE_WATCH").is_some_and(|v| v == "0");
            MODE.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
        m => m == 2,
    }
}

pub fn set_enabled(on: bool) {
    MODE.store(if on { 2 } else { 1 }, Relaxed);
}

static CLOCK: AtomicU64 = AtomicU64::new(1);

fn tick() -> u64 {
    CLOCK.fetch_add(1, SeqCst) + 1
}

struct Inner {
    stamps: Vec<u64>,
    room: Vec<usize>,
}

struct Tracked {
    base: usize,
    size: usize,
    birth: u64,
    inner: Mutex<Inner>,
}

static REGIONS: RwLock<BTreeMap<usize, Arc<Tracked>>> = RwLock::new(BTreeMap::new());
static WATCHED_BYTES: AtomicU64 = AtomicU64::new(0);
static STAT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub fn take_stats() -> (u64, u64, u64, u64) {
    (STAT[0].swap(0, Relaxed), STAT[1].swap(0, Relaxed), STAT[2].swap(0, Relaxed), WATCHED_BYTES.load(Relaxed))
}

pub(crate) fn register(base: usize, size: usize) {
    let pages = size.div_ceil(PAGE);
    let t = Tracked { base, size, birth: tick(), inner: Mutex::new(Inner { stamps: vec![0; pages], room: vec![0; ROOM] }) };
    if REGIONS.write().unwrap().insert(base, Arc::new(t)).is_none() {
        WATCHED_BYTES.fetch_add(size as u64, Relaxed);
    }
}

pub(crate) fn unregister(base: usize) {
    if let Some(t) = REGIONS.write().unwrap().remove(&base) {
        WATCHED_BYTES.fetch_sub(t.size as u64, Relaxed);
    }
}

pub fn covers(addr: usize) -> bool {
    let r = REGIONS.read().unwrap();
    r.range(..=addr).next_back().is_some_and(|(_, t)| addr < t.base + t.size)
}

pub fn changed(addr: usize, len: usize) {
    if len == 0 || MODE.load(Relaxed) != 2 {
        return;
    }
    let r = REGIONS.read().unwrap();
    let from = r.range(..=addr).next_back().map_or(addr, |(b, _)| *b);
    for (_, t) in r.range(from..addr + len) {
        let a = addr.max(t.base);
        let b = (addr + len).min(t.base + t.size);
        if a >= b {
            continue;
        }
        let mut g = t.inner.lock().unwrap();
        let s = tick();
        for p in (a - t.base) / PAGE..=(b - 1 - t.base) / PAGE {
            g.stamps[p] = s;
        }
    }
}

pub fn stamps(addr: usize, len: usize, out: &mut Vec<u64>) -> bool {
    out.clear();
    if len == 0 || MODE.load(Relaxed) != 2 {
        return false;
    }
    let t0 = std::time::Instant::now();
    settle();
    let regions = REGIONS.read().unwrap();
    let Some(t) = regions.range(..=addr).next_back().map(|(_, t)| t).filter(|t| addr + len <= t.base + t.size) else { return false };
    let first = (addr - t.base) / PAGE;
    let last = (addr + len - 1 - t.base) / PAGE;
    let mut guard = t.inner.lock().unwrap();
    let g = &mut *guard;
    let mut ok = true;
    for start in (first..=last).step_by(ROOM) {
        let pages = ROOM.min(last - start + 1);
        let mut n = pages;
        let mut granularity = 0u32;
        let r = unsafe { GetWriteWatch(WRITE_WATCH_FLAG_RESET, (t.base + start * PAGE) as *const c_void, pages * PAGE, g.room.as_mut_ptr(), &mut n, &mut granularity) };
        STAT[1].fetch_add(1, Relaxed);
        if r != 0 || n > pages || (n > 0 && granularity as usize != PAGE) {
            ok = false;
            break;
        }
        if n > 0 {
            let s = tick();
            for i in 0..n {
                g.stamps[(g.room[i] - t.base) / PAGE] = s;
            }
            STAT[2].fetch_add(n as u64, Relaxed);
        }
    }
    if ok {
        out.extend(g.stamps[first..=last].iter().map(|&s| s.max(t.birth)));
    }
    drop(guard);
    drop(regions);
    STAT[0].fetch_add(t0.elapsed().as_micros() as u64, Relaxed);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MEM_2MB_PAGES, VirtualFreeX, XMEM_GRAPHICS, XMemVirtualAlloc};
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE};

    const PROT: u32 = PAGE_READWRITE | crate::PAGE_GRAPHICS_READWRITE;

    fn region(size: usize) -> usize {
        set_enabled(true);
        let p = unsafe { XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_2MB_PAGES | MEM_RESERVE | MEM_COMMIT, XMEM_GRAPHICS, PROT) } as usize;
        assert!(p != 0 && covers(p), "graphics memory is allocated watched");
        p
    }

    fn put(a: usize, v: u8) {
        unsafe { (a as *mut u8).write_volatile(v) }
    }

    fn get(addr: usize, len: usize) -> Vec<u64> {
        let mut v = Vec::new();
        assert!(stamps(addr, len, &mut v));
        v
    }

    struct Copy {
        addr: usize,
        len: usize,
        bytes: Vec<u8>,
        held: Vec<u64>,
        copied_pages: usize,
    }

    impl Copy {
        fn new(addr: usize, len: usize) -> Copy {
            Copy { addr, len, bytes: vec![0; len], held: Vec::new(), copied_pages: 0 }
        }

        fn update(&mut self) {
            let now = get(self.addr, self.len);
            self.held.resize(now.len(), 0);
            let page0 = self.addr - self.addr % PAGE;
            for (k, &s) in now.iter().enumerate() {
                if self.held[k] != s {
                    let a = (page0 + k * PAGE).max(self.addr);
                    let b = (page0 + (k + 1) * PAGE).min(self.addr + self.len);
                    unsafe { std::ptr::copy_nonoverlapping(a as *const u8, self.bytes.as_mut_ptr().add(a - self.addr), b - a) };
                    self.held[k] = s;
                    self.copied_pages += 1;
                }
            }
        }

        fn equals_memory(&self) -> bool {
            self.bytes == unsafe { std::slice::from_raw_parts(self.addr as *const u8, self.len) }
        }
    }

    #[test]
    fn write_upload_write_again_and_partial_ranges() {
        let base = region(4 << 20);
        for k in 0..16 {
            put(base + k * PAGE, 0);
        }
        let mut c = Copy::new(base + 100, 3 * PAGE);
        c.update();
        assert!(c.equals_memory());
        let first = c.copied_pages;
        assert_eq!(first, 4, "a new copy takes every page");
        c.update();
        assert_eq!(c.copied_pages, first, "nothing written: nothing copied");
        put(base + PAGE + 5, 7);
        c.update();
        assert_eq!(c.copied_pages, first + 1, "one page written: one page copied");
        assert!(c.equals_memory());
        put(base + PAGE + 5, 8);
        put(base + 3 * PAGE + 99, 9);
        put(base + 3 * PAGE + 101, 9);
        put(base + 9 * PAGE, 1);
        c.update();
        assert_eq!(c.copied_pages, first + 3);
        assert!(c.equals_memory());
        let mut far = Copy::new(base + 8 * PAGE, 4 * PAGE);
        far.update();
        put(base + 9 * PAGE, 2);
        c.update();
        far.update();
        assert!(far.equals_memory() && far.copied_pages == 5);
        assert_eq!(unsafe { VirtualFreeX(base as *mut c_void, 0, MEM_RELEASE) }, 1);
        assert!(!covers(base));
    }

    #[test]
    fn two_buffers_sharing_a_page_both_see_one_write() {
        let base = region(2 << 20);
        let mut a = Copy::new(base + 4 * PAGE, PAGE + 2000);
        let mut b = Copy::new(base + 5 * PAGE + 2000, 3 * PAGE);
        let mut more: Vec<Copy> = (0..4).map(|_| Copy::new(base + 4 * PAGE, PAGE + 2000)).collect();
        a.update();
        b.update();
        more.iter_mut().for_each(Copy::update);
        for round in 1..=50u8 {
            put(base + 5 * PAGE + 1999, round);
            put(base + 5 * PAGE + 2000, round);
            if round % 2 == 0 {
                a.update();
                b.update();
            } else {
                b.update();
                a.update();
            }
            let k = round as usize % 4;
            more[k].update();
            assert!(a.equals_memory() && b.equals_memory() && more[k].equals_memory(), "round {round}");
        }
        more.iter_mut().for_each(Copy::update);
        assert!(more.iter().all(Copy::equals_memory));
        unsafe { VirtualFreeX(base as *mut c_void, 0, MEM_RELEASE) };
    }

    #[test]
    fn dense_writes_across_query_boundaries_reach_every_observer() {
        let pages = 2 * ROOM + 17;
        let bytes = pages * PAGE;
        let base = region(bytes);
        let mut all = Copy::new(base, bytes);
        let mut crossing = Copy::new(base + (ROOM - 2) * PAGE + 91, 5 * PAGE);
        all.update();
        crossing.update();
        for value in 1..=4u8 {
            for page in 0..pages {
                put(base + page * PAGE + 127, value);
            }
            if value % 2 == 0 {
                crossing.update();
                all.update();
            } else {
                all.update();
                crossing.update();
            }
            assert!(all.equals_memory() && crossing.equals_memory());
            assert_eq!(all.copied_pages, pages * (usize::from(value) + 1));
            let copied = (all.copied_pages, crossing.copied_pages);
            crossing.update();
            all.update();
            assert_eq!((all.copied_pages, crossing.copied_pages), copied);
        }
        unsafe { VirtualFreeX(base as *mut c_void, 0, MEM_RELEASE) };
    }

    #[test]
    fn a_write_during_the_copy_is_never_lost() {
        use std::sync::atomic::AtomicBool;
        let pages = 64;
        let base = region(2 << 20);
        let stop = Arc::new(AtomicBool::new(false));
        let go = Arc::new(AtomicU64::new(0));
        let done = Arc::new(AtomicU64::new(0));
        let writer = {
            let (stop, go, done) = (stop.clone(), go.clone(), done.clone());
            std::thread::spawn(move || {
                let mut x = 0x9E37_79B9_7F4A_7C15u64;
                let mut round = 0;
                while !stop.load(SeqCst) {
                    let want = go.load(SeqCst);
                    if want == round {
                        std::hint::spin_loop();
                        continue;
                    }
                    round = want;
                    let n = 20 + (x >> 60) * 40;
                    for _ in 0..n {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        let at = base + (x as usize % (pages * PAGE - 8));
                        unsafe { (at as *mut u64).write_unaligned(x) };
                    }
                    done.store(round, SeqCst);
                }
            })
        };
        let mut c = Copy::new(base, pages * PAGE);
        let mut d = Copy::new(base + 3 * PAGE + 17, 40 * PAGE);
        for round in 1..=4000u64 {
            go.store(round, SeqCst);
            c.update();
            d.update();
            c.update();
            while done.load(SeqCst) != round {
                std::hint::spin_loop();
            }
            let now = get(base, pages * PAGE);
            for (k, &s) in now.iter().enumerate() {
                if c.held[k] == s {
                    let a = base + k * PAGE;
                    let same = c.bytes[k * PAGE..(k + 1) * PAGE] == *unsafe { std::slice::from_raw_parts(a as *const u8, PAGE) };
                    assert!(same, "round {round}: page {k} has an unchanged stamp but differs from the copy: a write was lost");
                }
            }
            c.update();
            d.update();
            assert!(c.equals_memory() && d.equals_memory(), "round {round}");
        }
        stop.store(true, SeqCst);
        writer.join().unwrap();
        unsafe { VirtualFreeX(base as *mut c_void, 0, MEM_RELEASE) };
    }

    #[test]
    fn a_pending_file_read_into_watched_memory_is_not_lost() {
        for cover in [false, true] {
            pending_read(cover);
        }
    }

    fn pending_read(cover: bool) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateFileW(name: *const u16, access: u32, share: u32, security: *mut c_void, disposition: u32, flags: u32, template: *mut c_void) -> *mut c_void;
            fn GetOverlappedResult(h: *mut c_void, ov: *mut Overlapped, bytes: *mut u32, wait: i32) -> i32;
            fn CloseHandle(h: *mut c_void) -> i32;
        }
        let size = 256usize << 20;
        let base = region(size);
        let file = std::env::temp_dir().join("bb-h38-watch-read.bin");
        std::fs::write(&file, vec![0x11u8; size]).unwrap();
        let name: Vec<u16> = file.to_string_lossy().encode_utf16().chain(Some(0)).collect();
        unsafe {
            std::ptr::write_bytes(base as *mut u8, 0xEE, size);
            let mut c = Copy::new(base, size);
            c.update();
            let h = CreateFileW(name.as_ptr(), 0x8000_0000, 1, std::ptr::null_mut(), 3, 0x2000_0000 | 0x4000_0000, std::ptr::null_mut());
            assert!(h as isize != -1);
            let mut ov: Overlapped = std::mem::zeroed();
            let ok = if cover { ReadFileX(h, base as *mut u8, size as u32, std::ptr::null_mut(), &mut ov) } else { ReadFile(h, base as *mut u8, size as u32, std::ptr::null_mut(), &mut ov) };
            let pending = ok == 0 && GetLastError() == ERROR_IO_PENDING;
            let mut updates = 0;
            loop {
                let mut got = 0u32;
                let done = GetOverlappedResult(h, &mut ov, &mut got, 0) != 0;
                c.update();
                updates += 1;
                if done {
                    break;
                }
            }
            c.update();
            let all_file = std::slice::from_raw_parts(base as *const u8, size).iter().all(|&b| b == 0x11);
            println!("pending at return: {pending}; {updates} updates while it ran; in flight now: {}", IN_FLIGHT_COUNT.load(SeqCst));
            assert!(all_file, "the read filled the memory");
            if !cover {
                let stale = c.bytes.iter().filter(|&&b| b != 0x11).count();
                println!("WITHOUT ReadFileX (Windows' report alone): {} MB of the {} MB copy still hold the old bytes after the read completed", stale >> 20, size >> 20);
                CloseHandle(h);
                VirtualFreeX(base as *mut c_void, 0, MEM_RELEASE);
                let _ = std::fs::remove_file(&file);
                return;
            }
            assert!(c.equals_memory(), "the copy holds the file's bytes: no page kept the old ones");
            assert_eq!(IN_FLIGHT.lock().unwrap().iter().filter(|e| e.0 == base).count(), 0, "the finished read is no longer tracked");
            let before = c.copied_pages;
            c.update();
            assert_eq!(c.copied_pages, before, "and nothing is copied again once it has landed");
            CloseHandle(h);
            VirtualFreeX(base as *mut c_void, 0, MEM_RELEASE);
        }
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn commit_and_decommit_give_new_stamps_and_a_new_region_never_matches_an_old_copy() {
        set_enabled(true);
        unsafe {
            let base = XMemVirtualAlloc(std::ptr::null_mut(), 4 << 20, MEM_2MB_PAGES | MEM_RESERVE, XMEM_GRAPHICS, PROT) as usize;
            assert!(base != 0 && covers(base));
            let before = get(base, 2 << 20);
            assert!(!XMemVirtualAlloc(base as *mut c_void, 2 << 20, MEM_COMMIT, XMEM_GRAPHICS, PROT).is_null());
            let committed = get(base, 2 << 20);
            assert!(committed.iter().zip(&before).all(|(a, b)| a > b), "a commit gives every page a new stamp");
            put(base + 5 * PAGE, 3);
            let written = get(base, 2 << 20);
            assert!(written[5] > committed[5] && written[4] == committed[4]);
            assert_eq!(VirtualFreeX((base + 5 * PAGE) as *mut c_void, PAGE, MEM_DECOMMIT), 1);
            let gone = get(base, 2 << 20);
            assert!(gone[5] > written[5] && gone[4] == written[4]);
            assert!(!crate::VirtualAllocX((base + 5 * PAGE) as *mut c_void, PAGE, MEM_COMMIT, PAGE_READWRITE).is_null());
            let back = get(base, 2 << 20);
            assert!(back[5] > gone[5]);
            assert_eq!(*((base + 5 * PAGE) as *const u8), 0);
            let newest = *back.iter().max().unwrap();
            assert_eq!(VirtualFreeX(base as *mut c_void, 0, MEM_RELEASE), 1);
            let mut none = Vec::new();
            let again = XMemVirtualAlloc(base as *mut c_void, 4 << 20, MEM_2MB_PAGES | MEM_RESERVE | MEM_COMMIT, XMEM_GRAPHICS, PROT) as usize;
            if again != 0 {
                assert!(get(again, 4 << 20).iter().all(|&s| s > newest));
                VirtualFreeX(again as *mut c_void, 0, MEM_RELEASE);
            }
            let cpu = XMemVirtualAlloc(std::ptr::null_mut(), 1 << 20, MEM_RESERVE | MEM_COMMIT, crate::XMEM_CPU, PAGE_READWRITE) as usize;
            assert!(!covers(cpu) && !stamps(cpu, PAGE, &mut none));
            VirtualFreeX(cpu as *mut c_void, 0, MEM_RELEASE);
        }
    }
}
