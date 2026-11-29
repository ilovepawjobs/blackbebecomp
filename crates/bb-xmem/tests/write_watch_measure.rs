
use std::ffi::c_void;
use std::time::Instant;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_DECOMMIT, MEM_EXTENDED_PARAMETER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER,
    MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_READONLY,
    PAGE_READWRITE, SEC_COMMIT, VirtualAlloc2, VirtualFree, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const MEM_WRITE_WATCH: u32 = 0x0020_0000;
const WRITE_WATCH_FLAG_RESET: u32 = 1;
const MEM_PRESERVE_PLACEHOLDER: u32 = 2;
const P: usize = 4096;
const KB64: usize = 64 << 10;

#[repr(C)]
struct MemoryStatusEx {
    length: u32,
    load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page: u64,
    avail_page: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_ext: u64,
}

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: *mut c_void,
}

#[repr(C)]
struct ExceptionRecord {
    code: u32,
    flags: u32,
    record: *mut ExceptionRecord,
    address: *mut c_void,
    nparams: u32,
    info: [usize; 15],
}

#[repr(C)]
struct ExceptionPointers {
    record: *mut ExceptionRecord,
    context: *mut c_void,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetWriteWatch(flags: u32, base: *const c_void, size: usize, addresses: *mut *mut c_void, count: *mut usize, granularity: *mut u32) -> u32;
    fn ResetWriteWatch(base: *const c_void, size: usize) -> u32;
    fn ReadFile(h: *mut c_void, buf: *mut u8, n: u32, read: *mut u32, ov: *mut c_void) -> i32;
    fn GlobalMemoryStatusEx(m: *mut MemoryStatusEx) -> i32;
    fn CreateFileW(name: *const u16, access: u32, share: u32, security: *mut c_void, disposition: u32, flags: u32, template: *mut c_void) -> *mut c_void;
    fn GetOverlappedResult(h: *mut c_void, ov: *mut Overlapped, bytes: *mut u32, wait: i32) -> i32;
    fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*mut ExceptionPointers) -> i32) -> *mut c_void;
    fn RemoveVectoredExceptionHandler(h: *mut c_void) -> u32;
}

fn err() -> u32 {
    unsafe { GetLastError() }
}

fn alloc(base: usize, size: usize, ty: u32, prot: u32, req: Option<(usize, usize, usize)>) -> (usize, u32) {
    unsafe {
        let mut r = MEM_ADDRESS_REQUIREMENTS { LowestStartingAddress: std::ptr::null_mut(), HighestEndingAddress: std::ptr::null_mut(), Alignment: 0 };
        let mut p: MEM_EXTENDED_PARAMETER = std::mem::zeroed();
        if let Some((lo, hi, al)) = req {
            r = MEM_ADDRESS_REQUIREMENTS { LowestStartingAddress: lo as *mut c_void, HighestEndingAddress: hi as *mut c_void, Alignment: al };
            p.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
            p.Anonymous2.Pointer = (&mut r as *mut MEM_ADDRESS_REQUIREMENTS).cast();
        }
        let a = VirtualAlloc2(GetCurrentProcess(), base as *const c_void, size, ty, prot, if req.is_some() { &mut p } else { std::ptr::null_mut() }, u32::from(req.is_some())) as usize;
        (a, if a == 0 { err() } else { 0 })
    }
}

fn watch(base: usize, size: usize, reset: bool, out: &mut Vec<*mut c_void>) -> Result<usize, u32> {
    let mut n = out.capacity();
    let mut g = 0u32;
    let r = unsafe { GetWriteWatch(if reset { WRITE_WATCH_FLAG_RESET } else { 0 }, base as *const c_void, size, out.as_mut_ptr(), &mut n, &mut g) };
    if r != 0 {
        return Err(err());
    }
    unsafe { out.set_len(n) };
    assert_eq!(g as usize, P, "granularity");
    Ok(n)
}

fn pages(base: usize, size: usize, reset: bool) -> Result<Vec<usize>, u32> {
    let mut v = Vec::with_capacity(size / P + 1);
    watch(base, size, reset, &mut v)?;
    Ok(v.iter().map(|p| (*p as usize - base) / P).collect())
}

fn put(a: usize, v: u8) {
    unsafe { (a as *mut u8).write_volatile(v) }
}

fn free(a: usize) {
    unsafe { VirtualFree(a as *mut c_void, 0, MEM_RELEASE) };
}

#[test]
fn a_kinds() {
    let mb = 1 << 20;
    println!("--- which memory kinds can carry MEM_WRITE_WATCH (MEASURED on this PC)");
    let (a, e) = alloc(0, 64 * mb, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE, None);
    println!("1. VirtualAlloc2 RESERVE|COMMIT|WRITE_WATCH, no parameters: address {a:#x}, error {e}");
    assert!(a != 0);
    assert_eq!(pages(a, 64 * mb, false), Ok(vec![]));
    let _ = unsafe { (a as *const u8).add(5 * P).read_volatile() };
    println!("   after the FIRST touch of page 5, a read (a never-touched page): marked {:?}", pages(a, 64 * mb, false));
    let _ = pages(a, 64 * mb, true);
    let _ = unsafe { (a as *const u8).add(5 * P).read_volatile() };
    println!("   after a second read of page 5 (touched before): marked {:?}", pages(a, 64 * mb, false));
    assert_eq!(pages(a, 64 * mb, false), Ok(vec![]), "a read of a touched page marks nothing");
    put(a + 3 * P + 7, 1);
    put(a + 9 * P, 0);
    println!("   after writes to pages 3 and 9 (page 9: the value it already held): {:?}", pages(a, 64 * mb, false));
    assert_eq!(pages(a, 64 * mb, true), Ok(vec![3, 9]));
    let _ = unsafe { (a as *const u8).add(11 * P).read_volatile() };
    let _ = pages(a, 64 * mb, true);
    put(a + 11 * P, 1);
    assert_eq!(pages(a, 64 * mb, true), Ok(vec![11]), "a write after a first-touch read and a reset is seen");
    assert_eq!(pages(a, 64 * mb, false), Ok(vec![]), "reset by the flag");
    for k in 0..8 {
        put(a + k * P, 1);
    }
    let mut small: Vec<*mut c_void> = Vec::with_capacity(3);
    let r = watch(a, 64 * mb, true, &mut small);
    let left = pages(a, 64 * mb, false);
    println!("   8 pages written, room for 3, WITH reset: returned {r:?} {:?}; still marked after: {left:?}", small.iter().map(|p| (*p as usize - a) / P).collect::<Vec<_>>());
    let _ = pages(a, 64 * mb, true);
    let mut old = 0;
    let p1 = unsafe { VirtualProtect(a as *const c_void, mb, PAGE_READONLY, &mut old) };
    let p2 = unsafe { VirtualProtect(a as *const c_void, mb, PAGE_READWRITE, &mut old) };
    put(a + 2 * P, 5);
    println!("   VirtualProtect READONLY ({p1}) then READWRITE ({p2}), write to page 2: {:?}", pages(a, 64 * mb, true));
    unsafe { core::arch::x86_64::_mm_stream_si64((a + 20 * P) as *mut i64, 77) };
    unsafe { core::arch::x86_64::_mm_sfence() };
    println!("   non-temporal store (movnti) to page 20: {:?}", pages(a, 64 * mb, true));
    let src = vec![3u8; mb];
    unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), (a + 32 * P) as *mut u8, mb) };
    println!("   memcpy of 1 MB at page 32: {} pages marked", pages(a, 64 * mb, true).unwrap().len());
    let dir = std::env::temp_dir().join("bb-h38-ww.bin");
    std::fs::write(&dir, vec![9u8; 256 << 10]).unwrap();
    {
        use std::os::windows::io::AsRawHandle;
        let f = std::fs::File::open(&dir).unwrap();
        let mut got = 0u32;
        let ok = unsafe { ReadFile(f.as_raw_handle() as *mut c_void, (a + 100 * P) as *mut u8, 256 << 10, &mut got, std::ptr::null_mut()) };
        let w = pages(a, 64 * mb, true).unwrap();
        println!("   ReadFile (the kernel writes) of {got} bytes at page 100: ok {ok}, {} pages marked, first {:?} last {:?}", w.len(), w.first(), w.last());
    }
    put(a + 40 * P, 1);
    let d = unsafe { VirtualFree((a + 40 * P) as *mut c_void, P, MEM_DECOMMIT) };
    let after_decommit = pages(a, 64 * mb, false);
    let (c, ce) = alloc(a + 40 * P, P, MEM_COMMIT, PAGE_READWRITE, None);
    let after_commit = pages(a, 64 * mb, false);
    put(a + 40 * P, 2);
    println!("   page 40 written, decommitted ({d}): marked {after_decommit:?}; committed again ({c:#x}, error {ce}): marked {after_commit:?}; written again: {:?}", pages(a, 64 * mb, true));
    free(a);

    let (a, e) = alloc(0, 64 * mb, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE, Some((1 << 32, (159usize << 30) - 1, 2 * mb)));
    println!("2. the same with MEM_ADDRESS_REQUIREMENTS (4 GB.., 2 MB aligned): address {a:#x}, error {e}");
    if a != 0 {
        put(a + P, 1);
        println!("   write to page 1: {:?}", pages(a, 64 * mb, true));
        free(a);
    }
    let (a, e) = alloc(0, 64 * mb, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_READWRITE, None);
    let (c, ce) = alloc(a + 2 * mb, mb, MEM_COMMIT, PAGE_READWRITE, None);
    println!("3. RESERVE|WRITE_WATCH {a:#x} (error {e}), later COMMIT of 1 MB inside without the flag: {c:#x} (error {ce})");
    put(a + 2 * mb + 5 * P, 1);
    println!("   write to committed page: over the committed part {:?}; over the whole reservation (mostly not committed) {:?}", pages(a + 2 * mb, mb, false), pages(a, 64 * mb, true));
    let (c2, ce2) = alloc(a + 4 * mb, mb, MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE, None);
    println!("   COMMIT|WRITE_WATCH inside the watched reservation: {c2:#x} (error {ce2})");
    free(a);
    let (a, _) = alloc(0, 64 * mb, MEM_RESERVE, PAGE_READWRITE, None);
    let (c, ce) = alloc(a, mb, MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE, None);
    println!("4. RESERVE without the flag, then COMMIT|WRITE_WATCH: {c:#x} (error {ce})");
    let (c, _) = alloc(a, mb, MEM_COMMIT, PAGE_READWRITE, None);
    println!("   GetWriteWatch on memory reserved without the flag ({c:#x}): {:?}", pages(a, mb, false));
    free(a);
    let (a, e) = alloc(0, 64 * mb, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER | MEM_WRITE_WATCH, PAGE_NOACCESS, None);
    println!("5. RESERVE|RESERVE_PLACEHOLDER|WRITE_WATCH: {a:#x} (error {e})");
    if a != 0 {
        free(a);
    }
    unsafe {
        let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, 0, (64 * mb) as u32, std::ptr::null());
        let (a, _) = alloc(0, 64 * mb, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, None);
        VirtualFree(a as *mut c_void, KB64, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
        let v = MapViewOfFile3(section, GetCurrentProcess(), a as *const c_void, 0, KB64, MEM_REPLACE_PLACEHOLDER | MEM_WRITE_WATCH, PAGE_READWRITE, std::ptr::null_mut(), 0);
        println!("6. MapViewOfFile3 REPLACE_PLACEHOLDER|WRITE_WATCH: {:p} (error {})", v.Value, if v.Value.is_null() { err() } else { 0 });
        let v = if v.Value.is_null() { MapViewOfFile3(section, GetCurrentProcess(), a as *const c_void, 0, KB64, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0) } else { v };
        assert!(!v.Value.is_null());
        put(a + P, 1);
        println!("   GetWriteWatch on a section view (mapped without the flag), one page written: {:?}", pages(a, KB64, false));
        VirtualFree((a + KB64) as *mut c_void, KB64, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
        let (r, re) = alloc(a + KB64, KB64, MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER | MEM_WRITE_WATCH, PAGE_READWRITE, None);
        println!("7. a 64 KB placeholder replaced by private memory, RESERVE|COMMIT|REPLACE_PLACEHOLDER|WRITE_WATCH: {r:#x} (error {re})");
        if r != 0 {
            put(r + 2 * P, 1);
            println!("   write to its page 2: {:?}", pages(r, KB64, true));
        }
        CloseHandle(section);
    }
}

fn avail() -> (u64, u64) {
    let mut m: MemoryStatusEx = unsafe { std::mem::zeroed() };
    m.length = std::mem::size_of::<MemoryStatusEx>() as u32;
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.avail_phys >> 20, m.avail_page >> 20)
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

#[test]
fn b_costs() {
    println!("--- cost of GetWriteWatch / ResetWriteWatch (MEASURED; release build)");
    let (phys, page) = avail();
    println!("available now: {phys} MB physical, {page} MB commit");
    for gb in [1usize, 8] {
        let size = gb << 30;
        if (page as usize) < (size >> 20) + 4096 {
            println!("{gb} GB: skipped, not enough commit available");
            continue;
        }
        let (a, e) = alloc(0, size, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE, None);
        assert!(a != 0, "{gb} GB watched: error {e}");
        let n = size / P;
        let mut buf: Vec<*mut c_void> = Vec::with_capacity(n);
        let t = Instant::now();
        for k in (0..n).step_by(10) {
            put(a + k * P, 1);
        }
        let touch = ms(t);
        let t = Instant::now();
        let got = watch(a, size, true, &mut buf).unwrap();
        println!("{gb} GB region ({n} pages): first touch of every 10th page {touch:.1} ms; GetWriteWatch+reset of those {got} pages {:.2} ms", ms(t));
        let t = Instant::now();
        let got = watch(a, size, true, &mut buf).unwrap();
        println!("  nothing written: GetWriteWatch with reset over the whole region {:.3} ms ({got} pages)", ms(t));
        let mut little: Vec<*mut c_void> = Vec::with_capacity(4096);
        let t = Instant::now();
        let got = watch(a, size, true, &mut little).unwrap();
        println!("  nothing written, room for 4,096 pages only: GetWriteWatch with reset over the whole region {:.3} ms ({got} pages)", ms(t));
        for (label, step) in [("0.1 %", 1000usize), ("1 %", 100), ("10 %", 10)] {
            let t = Instant::now();
            for k in (0..n).step_by(step) {
                put(a + k * P, 2);
            }
            let w1 = ms(t);
            let count = n.div_ceil(step);
            let t = Instant::now();
            for k in (0..n).step_by(step) {
                put(a + k * P, 3);
            }
            let w2 = ms(t);
            let t = Instant::now();
            let got = watch(a, size, false, &mut buf).unwrap();
            let q = ms(t);
            let t = Instant::now();
            assert_eq!(unsafe { ResetWriteWatch(a as *const c_void, size) }, 0);
            let r = ms(t);
            for k in (0..n).step_by(step) {
                put(a + k * P, 4);
            }
            let t = Instant::now();
            let got2 = watch(a, size, true, &mut buf).unwrap();
            let qr = ms(t);
            assert_eq!((got, got2), (count, count));
            println!(
                "  {label} of pages written, spread ({count} pages): first write after a reset {:.0} ns a page, second write {:.0} ns a page; GetWriteWatch {q:.2} ms; ResetWriteWatch {r:.2} ms; GetWriteWatch with the reset flag {qr:.2} ms",
                w1 * 1e6 / count as f64,
                w2 * 1e6 / count as f64
            );
            for k in 0..count {
                put(a + k * P, 5);
            }
            let _ = watch(a, size, true, &mut buf).unwrap();
            let t = Instant::now();
            for k in 0..count {
                put(a + k * P, 6);
            }
            let w = ms(t);
            let t = Instant::now();
            let got = watch(a, size, true, &mut buf).unwrap();
            println!("  {label} as one block ({got} pages): first write after a reset {:.0} ns a page; GetWriteWatch with the reset flag {:.2} ms", w * 1e6 / count as f64, ms(t));
        }
        for (label, len, reps) in [("64 KB", KB64, 2000usize), ("1 MB", 1 << 20, 2000), ("41 MB", 41 << 20, 1000), ("174 MB", 174 << 20, 500)] {
            let t = Instant::now();
            for i in 0..reps {
                let at = a + ((i * 7919 * KB64) % (size - len)) / KB64 * KB64;
                watch(at, len, true, &mut buf).unwrap();
            }
            let big = ms(t) * 1000.0 / reps as f64;
            let mut fit: Vec<*mut c_void> = Vec::with_capacity(len / P);
            let t = Instant::now();
            for i in 0..reps {
                let at = a + ((i * 7919 * KB64) % (size - len)) / KB64 * KB64;
                watch(at, len, true, &mut fit).unwrap();
            }
            println!("  a {label} range, nothing written: {big:.2} us a call with room for the whole region's pages, {:.2} us a call with room for the range's pages (GetWriteWatch with reset)", ms(t) * 1000.0 / reps as f64);
        }
        for k in (0..n).step_by(100) {
            put(a + k * P, 7);
        }
        for (label, len, reps) in [("64 KB", KB64, 2000usize), ("1 MB", 1 << 20, 2000), ("174 MB", 174 << 20, 500)] {
            let mut buf: Vec<*mut c_void> = Vec::with_capacity(len / P);
            let t = Instant::now();
            let mut total = 0;
            for i in 0..reps {
                let at = a + ((i * 7919 * KB64) % (size - len)) / KB64 * KB64;
                total += watch(at, len, false, &mut buf).unwrap();
            }
            println!("  a {label} range with 1 % of its pages marked: {:.2} us a call ({} pages a call)", ms(t) * 1000.0 / reps as f64, total / reps);
        }
        free(a);
    }
    let size = 1usize << 30;
    let (a, _) = alloc(0, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE, None);
    let n = size / P;
    for k in (0..n).step_by(10) {
        put(a + k * P, 1);
    }
    let t = Instant::now();
    for k in (0..n).step_by(10) {
        put(a + k * P, 2);
    }
    println!("no watch, 1 GB: a write to a touched page {:.0} ns a page", ms(t) * 1e6 / (n / 10) as f64);
    free(a);
}

static VEH_LO: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static VEH_HI: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static VEH_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

unsafe extern "system" fn on_fault(p: *mut ExceptionPointers) -> i32 {
    use std::sync::atomic::Ordering::Relaxed;
    let r = unsafe { &*(*p).record };
    if r.code == 0xC000_0005 && r.nparams >= 2 && r.info[0] == 1 {
        let at = r.info[1];
        if at >= VEH_LO.load(Relaxed) && at < VEH_HI.load(Relaxed) {
            let mut old = 0;
            unsafe { VirtualProtect((at / KB64 * KB64) as *const c_void, KB64, PAGE_READWRITE, &mut old) };
            VEH_HITS.fetch_add(1, Relaxed);
            return -1;
        }
    }
    0
}

#[test]
fn c_protection_on_section_views() {
    use std::sync::atomic::Ordering::Relaxed;
    println!("--- the other way for section views: read-only protection and a vectored handler (MEASURED)");
    let views = 4096usize;
    let size = views * KB64;
    unsafe {
        let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE | SEC_COMMIT, 0, size as u32, std::ptr::null());
        let (a, _) = alloc(0, size, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, None);
        let t = Instant::now();
        for k in 0..views {
            if k + 1 < views {
                VirtualFree((a + k * KB64) as *mut c_void, KB64, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            }
            let v = MapViewOfFile3(section, GetCurrentProcess(), (a + k * KB64) as *const c_void, (k * KB64) as u64, KB64, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0);
            assert!(!v.Value.is_null());
        }
        println!("{views} views of 64 KB mapped in {:.1} ms", ms(t));
        for k in 0..views {
            put(a + k * KB64, 1);
        }
        let mut old = 0;
        let two = VirtualProtect(a as *const c_void, 2 * KB64, PAGE_READONLY, &mut old);
        println!("one VirtualProtect over two neighbouring views: {two} (error {})", if two == 0 { err() } else { 0 });
        let t = Instant::now();
        for k in 0..views {
            assert!(VirtualProtect((a + k * KB64) as *const c_void, KB64, PAGE_READONLY, &mut old) != 0);
        }
        println!("VirtualProtect to READONLY, one call a view: {:.2} us a view", ms(t) * 1000.0 / views as f64);
        let file = std::env::temp_dir().join("bb-h38-ww2.bin");
        std::fs::write(&file, vec![9u8; KB64]).unwrap();
        {
            use std::os::windows::io::AsRawHandle;
            let f = std::fs::File::open(&file).unwrap();
            let mut got = 0u32;
            let ok = ReadFile(f.as_raw_handle() as *mut c_void, (a + 5 * KB64) as *mut u8, KB64 as u32, &mut got, std::ptr::null_mut());
            println!("ReadFile into a read-only view: returned {ok} (error {}), {got} bytes: the kernel's write is refused, not trapped", if ok == 0 { err() } else { 0 });
        }
        VEH_LO.store(a, Relaxed);
        VEH_HI.store(a + size, Relaxed);
        let h = AddVectoredExceptionHandler(1, on_fault);
        let t = Instant::now();
        for k in 0..views {
            put(a + k * KB64 + 100, 2);
        }
        let faulted = ms(t);
        println!("first write to each read-only view through the handler (fault, VirtualProtect back, continue): {:.2} us a view, {} faults", faulted * 1000.0 / views as f64, VEH_HITS.load(Relaxed));
        let t = Instant::now();
        for k in 0..views {
            put(a + k * KB64 + 100, 3);
        }
        println!("second write: {:.0} ns a view", ms(t) * 1e6 / views as f64);
        RemoveVectoredExceptionHandler(h);
        CloseHandle(section);
    }
}

#[test]
fn d_cost_by_region_size_and_place() {
    println!("--- GetWriteWatch with reset of one 64 KB range: by region size and place (MEASURED; release build)");
    for (label, size, commit_all) in [("2 MB", 2usize << 20, true), ("64 MB", 64 << 20, true), ("1 GB", 1 << 30, true), ("8 GB", 8 << 30, true), ("24 GB reserved, 64 MB committed at each end", 24 << 30, false)] {
        let (a, e) = alloc(0, size, MEM_RESERVE | if commit_all { MEM_COMMIT } else { 0 } | MEM_WRITE_WATCH, PAGE_READWRITE, None);
        if a == 0 {
            println!("{label}: not allocated (error {e})");
            continue;
        }
        if !commit_all {
            assert!(alloc(a, 64 << 20, MEM_COMMIT, PAGE_READWRITE, None).0 != 0);
            assert!(alloc(a + size - (64 << 20), 64 << 20, MEM_COMMIT, PAGE_READWRITE, None).0 != 0);
        }
        let mut buf: Vec<*mut c_void> = Vec::with_capacity(64);
        let mut line = format!("{label}:");
        for (place, at) in [("start", a), ("middle", a + size / 2 / KB64 * KB64), ("end", a + size - KB64)] {
            if !commit_all && place == "middle" {
                let r = watch(at, KB64, true, &mut buf);
                line += &format!(" middle (reserved, not committed): {r:?};");
                continue;
            }
            put(at, 1);
            let _ = watch(at, KB64, true, &mut buf);
            let reps = 300;
            let t = Instant::now();
            for _ in 0..reps {
                watch(at, KB64, true, &mut buf).unwrap();
            }
            let clean = ms(t) * 1000.0 / reps as f64;
            let t = Instant::now();
            for _ in 0..reps {
                put(at + P, 1);
                assert_eq!(watch(at, KB64, true, &mut buf).unwrap(), 1);
            }
            line += &format!(" {place}: {clean:.1} us nothing written, {:.1} us with one page written each time;", ms(t) * 1000.0 / reps as f64);
        }
        println!("{line}");
        free(a);
    }
    let regions: Vec<usize> = (0..1024).map(|_| alloc(0, 2 << 20, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE, None).0).collect();
    let mut buf: Vec<*mut c_void> = Vec::with_capacity(512);
    for &r in &regions {
        put(r, 1);
    }
    let t = Instant::now();
    let mut n = 0;
    for &r in &regions {
        n += watch(r, 2 << 20, true, &mut buf).unwrap();
    }
    println!("1,024 separate regions of 2 MB (2 GB together), each asked whole with reset: {:.2} ms for all ({n} pages)", ms(t));
    for r in regions {
        free(r);
    }
}

#[test]
fn e_overlapped_unbuffered_read_into_watched_memory() {
    println!("--- an overlapped unbuffered ReadFile into watched memory (MEASURED)");
    let size = 512usize << 20;
    let file = std::env::temp_dir().join("bb-h38-ww3.bin");
    std::fs::write(&file, vec![0x11u8; size]).unwrap();
    let name: Vec<u16> = file.to_string_lossy().encode_utf16().chain(Some(0)).collect();
    let (a, e) = alloc(0, size, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE, None);
    assert!(a != 0, "error {e}");
    unsafe { std::ptr::write_bytes(a as *mut u8, 0xEE, size) };
    let n = size / P;
    let mut buf: Vec<*mut c_void> = Vec::with_capacity(n);
    watch(a, size, true, &mut buf).unwrap();
    unsafe {
        let h = CreateFileW(name.as_ptr(), 0x8000_0000, 1, std::ptr::null_mut(), 3, 0x2000_0000 | 0x4000_0000, std::ptr::null_mut());
        assert!(h as isize != -1, "open: error {}", err());
        let mut ov: Overlapped = std::mem::zeroed();
        let ok = ReadFile(h, a as *mut u8, size as u32, std::ptr::null_mut(), (&mut ov as *mut Overlapped).cast());
        let pending = ok == 0 && err() == 997;
        println!("ReadFile of {} MB returned {ok} (pending: {pending})", size >> 20);
        let mut reports = vec![0u32; n];
        let mut new_at_last_report = vec![false; n];
        let (mut polls, mut early, mut first_poll) = (0, 0usize, 0);
        let is_new = |k: usize| (a + k * P) as *const u8 as usize != 0 && *((a + k * P) as *const u8) == 0x11 && *((a + k * P + P - 1) as *const u8) == 0x11;
        loop {
            let mut got = 0u32;
            let done = GetOverlappedResult(h, &mut ov, &mut got, 0) != 0;
            let count = watch(a, size, true, &mut buf).unwrap();
            if polls == 0 {
                first_poll = count;
            }
            polls += 1;
            for p in &buf[..count] {
                let k = (*p as usize - a) / P;
                reports[k] += 1;
                new_at_last_report[k] = is_new(k);
                early += usize::from(!new_at_last_report[k]);
            }
            if done {
                assert_eq!(got as usize, size);
                break;
            }
        }
        let count = watch(a, size, true, &mut buf).unwrap();
        for p in &buf[..count] {
            let k = (*p as usize - a) / P;
            reports[k] += 1;
            new_at_last_report[k] = is_new(k);
        }
        let all_new = (0..n).all(is_new);
        let never = reports.iter().filter(|&&r| r == 0).count();
        let lost = (0..n).filter(|&k| reports[k] > 0 && !new_at_last_report[k]).count();
        println!("{polls} polls while it ran; the first poll reported {first_poll} of {n} pages; pages reported while still holding the old bytes: {early} times");
        println!("after completion: every page holds the file's bytes: {all_new}; pages NEVER reported: {never}; pages whose LAST report came before their data: {lost}");
        println!("(a page counted in either of the last two is a write that a reset in between would lose)");
        CloseHandle(h);
    }
    free(a);
    let _ = std::fs::remove_file(&file);
}
