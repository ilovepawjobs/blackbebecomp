
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, GetThreadContext, ReadProcessMemory};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenThread, ResumeThread, SuspendThread};

struct Game {
    base: usize,
    size: usize,
    pdata: &'static [[u32; 3]],
}

static GAME: OnceLock<Game> = OnceLock::new();
static SAMPLES: Mutex<Option<HashMap<(String, u32), u32>>> = Mutex::new(None);
static TAKEN: AtomicU64 = AtomicU64::new(0);
static BUSY_THREAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static BUSY_SAMPLES: Mutex<Option<HashMap<(String, u32, u32), u32>>> = Mutex::new(None);
static BUSY_TAKEN: AtomicU64 = AtomicU64::new(0);

fn core_range() -> (usize, usize) {
    static R: OnceLock<(usize, usize)> = OnceLock::new();
    *R.get_or_init(|| {
        let name: Vec<u16> = "blackbebe_core.dll".encode_utf16().chain([0]).collect();
        unsafe {
            let base = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(name.as_ptr()) as usize;
            if base == 0 {
                return (0, 0);
            }
            let pe = (base + 0x3c) as *const u32;
            let size = ((base + pe.read() as usize + 24 + 56) as *const u32).read() as usize;
            (base, size)
        }
    })
}

fn core_frame(ctx: &CONTEXT, stack: &[u64]) -> u32 {
    let (base, size) = core_range();
    if base == 0 {
        return 0;
    }
    let rip = ctx.Rip as usize;
    if rip >= base && rip < base + size {
        return (rip - base) as u32;
    }
    for &w in stack {
        let w = w as usize;
        if after_call(base, size, w) {
            return (w - base) as u32;
        }
    }
    0
}

pub fn set_game(base: usize, size: usize, pdata_rva: u32, pdata_size: u32) {
    let pdata = unsafe { std::slice::from_raw_parts((base + pdata_rva as usize) as *const [u32; 3], pdata_size as usize / 12) };
    let _ = GAME.set(Game { base, size, pdata });
}

fn function_of(g: &Game, rva: u32) -> Option<u32> {
    let i = g.pdata.partition_point(|e| e[0] <= rva);
    (i > 0 && rva < g.pdata[i - 1][1]).then(|| g.pdata[i - 1][0])
}

#[repr(align(16))]
struct Aligned(CONTEXT);

const CONTROL_INTEGER: u32 = 0x10_0003;

unsafe fn sample(thread: windows_sys::Win32::Foundation::HANDLE, ctx: &mut Aligned, stack: &mut [u64; 512]) -> Option<usize> {
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return None;
        }
        ctx.0.ContextFlags = CONTROL_INTEGER;
        let ok = GetThreadContext(thread, &mut ctx.0) != 0;
        let mut words = 0usize;
        if ok {
            for bytes in [4096usize, 1024, 256] {
                let mut read = 0usize;
                if ReadProcessMemory(GetCurrentProcess(), ctx.0.Rsp as *const _, stack.as_mut_ptr().cast(), bytes, &mut read) != 0 {
                    words = read / 8;
                    break;
                }
            }
        }
        ResumeThread(thread);
        ok.then_some(words)
    }
}

fn after_call(base: usize, size: usize, w: usize) -> bool {
    if !w.checked_sub(base).is_some_and(|offset| offset >= 8 && offset < size) {
        return false;
    }
    let mut bytes = [0u8; 7];
    for len in (2..=bytes.len()).rev() {
        let mut read = 0usize;
        let copied = unsafe { ReadProcessMemory(GetCurrentProcess(), (w - len) as *const _, bytes.as_mut_ptr().cast(), len, &mut read) };
        if copied != 0 && read == len {
            return len >= 5 && bytes[len - 5] == 0xE8 || (2..=len).any(|k| bytes[len - k] == 0xFF && (bytes[len - k + 1] >> 3) & 7 == 2);
        }
    }
    false
}

fn place_of(ctx: &CONTEXT, stack: &[u64]) -> (String, u32) {
    let rip = ctx.Rip as usize;
    let module = crate::crash::place(rip).split('+').next().unwrap_or("?").to_owned();
    let Some(g) = GAME.get() else { return (module, 0) };
    if rip >= g.base && rip < g.base + g.size {
        return (module, function_of(g, (rip - g.base) as u32).unwrap_or(0));
    }
    for &w in stack {
        let w = w as usize;
        if after_call(g.base, g.size, w) {
            return (module, function_of(g, (w - g.base) as u32).unwrap_or(0));
        }
    }
    (module, 0)
}

pub fn start() {
    let ms: u64 = std::env::var("BLACKBEBE_SAMPLE_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    if ms == 0 {
        return;
    }
    std::thread::Builder::new()
        .name("blackbebe sampler".into())
        .spawn(move || {
            let mut open: (u32, windows_sys::Win32::Foundation::HANDLE) = (0, std::ptr::null_mut());
            let mut ctx: Aligned = unsafe { std::mem::zeroed() };
            let mut stack = [0u64; 512];
            loop {
                std::thread::sleep(std::time::Duration::from_millis(ms));
                let busy = BUSY_THREAD.load(Relaxed);
                if busy != 0 && TAKEN.load(Relaxed) % 2 == 1 {
                    let h = unsafe { OpenThread(0x2 | 0x8, 0, busy) };
                    if !h.is_null() {
                        if let Some(words) = unsafe { sample(h, &mut ctx, &mut stack) } {
                            let (module, f) = place_of(&ctx.0, &stack[..words]);
                            let core = core_frame(&ctx.0, &stack[..words]);
                            BUSY_TAKEN.fetch_add(1, Relaxed);
                            *BUSY_SAMPLES.lock().unwrap().get_or_insert_with(HashMap::new).entry((module, core & !0xF, f)).or_insert(0) += 1;
                        }
                        unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
                    }
                }
                let tid = bb_d3d12::present::PRESENT_THREAD.load(Relaxed);
                if tid == 0 {
                    continue;
                }
                if open.0 != tid {
                    let h = unsafe { OpenThread(0x2 | 0x8 | 0x40, 0, tid) };
                    if h.is_null() {
                        continue;
                    }
                    if !open.1.is_null() {
                        unsafe { windows_sys::Win32::Foundation::CloseHandle(open.1) };
                    }
                    open = (tid, h);
                }
                let Some(words) = (unsafe { sample(open.1, &mut ctx, &mut stack) }) else { continue };
                let key = place_of(&ctx.0, &stack[..words]);
                TAKEN.fetch_add(1, Relaxed);
                *SAMPLES.lock().unwrap().get_or_insert_with(HashMap::new).entry(key).or_insert(0) += 1;
            }
        })
        .expect("the sampler thread");
}

fn thread_times() -> Vec<(u32, u64)> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetThreadTimes};
    let mut out = Vec::new();
    unsafe {
        let pid = GetCurrentProcessId();
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut ok = Thread32First(snap, &mut e) != 0;
        while ok {
            if e.th32OwnerProcessID == pid {
                let h = OpenThread(0x800, 0, e.th32ThreadID);
                if !h.is_null() {
                    let (mut c, mut x, mut k, mut u) = std::mem::zeroed();
                    if GetThreadTimes(h, &mut c, &mut x, &mut k, &mut u) != 0 {
                        let t = |f: windows_sys::Win32::Foundation::FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
                        out.push((e.th32ThreadID, t(k) + t(u)));
                    }
                    windows_sys::Win32::Foundation::CloseHandle(h);
                }
            }
            ok = Thread32Next(snap, &mut e) != 0;
        }
        windows_sys::Win32::Foundation::CloseHandle(snap);
    }
    out
}

fn name_of(tid: u32) -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetThreadDescription(thread: *mut core::ffi::c_void, name: *mut *mut u16) -> i32;
        fn LocalFree(p: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }
    unsafe {
        let h = OpenThread(0x800, 0, tid);
        if h.is_null() {
            return String::new();
        }
        let mut p = std::ptr::null_mut();
        let mut s = String::new();
        if GetThreadDescription(h, &mut p) >= 0 && !p.is_null() {
            let n = (0..).take_while(|&i| *p.add(i) != 0).count();
            s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            LocalFree(p.cast());
        }
        windows_sys::Win32::Foundation::CloseHandle(h);
        s
    }
}

fn describe(key: &(String, u32)) -> String {
    match key {
        (m, 0) => m.clone(),
        (m, f) if m.starts_with("game") => format!("{m} in +{f:#x}"),
        (m, f) => format!("{m} (called from game +{f:#x})"),
    }
}

pub fn report(frames: u64) {
    let taken = TAKEN.swap(0, Relaxed);
    let samples = SAMPLES.lock().unwrap().take().unwrap_or_default();
    if taken > 0 {
        let mut list: Vec<_> = samples.into_iter().collect();
        list.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        let parts: Vec<String> = list.iter().take(10).map(|(k, n)| format!("{:.0} % {}", *n as f64 * 100.0 / taken as f64, describe(k))).collect();
        eprintln!("Blackbebe: render thread over the last {frames} frames ({taken} samples): {}", parts.join("; "));
    }
    static LAST: Mutex<Option<(std::time::Instant, HashMap<u32, u64>)>> = Mutex::new(None);
    let now = thread_times();
    let mut last = LAST.lock().unwrap();
    let wall = last.as_ref().map(|(t, _)| t.elapsed().as_secs_f64()).unwrap_or(0.0);
    let before = last.take().map(|(_, m)| m).unwrap_or_default();
    let mut busy: Vec<(u32, u64)> = now.iter().map(|&(t, v)| (t, v.saturating_sub(*before.get(&t).unwrap_or(&0)))).collect();
    *last = Some((std::time::Instant::now(), now.into_iter().collect()));
    drop(last);
    if wall == 0.0 {
        return;
    }
    busy.sort_by_key(|&(_, v)| std::cmp::Reverse(v));
    let bt = BUSY_TAKEN.swap(0, Relaxed);
    let bs = BUSY_SAMPLES.lock().unwrap().take().unwrap_or_default();
    if bt > 0 {
        let mut list: Vec<_> = bs.into_iter().collect();
        list.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        let parts: Vec<String> = list.iter().take(10).map(|((m, c, f), n)| format!("{:.0} % {m} (blackbebe_core +{c:#x}, game +{f:#x})", *n as f64 * 100.0 / bt as f64)).collect();
        eprintln!("Blackbebe: busiest thread {} over the last {frames} frames ({bt} samples): {}", BUSY_THREAD.load(Relaxed), parts.join("; "));
    }
    let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    if let Some(&(t, _)) = busy.iter().find(|&&(t, _)| t != me && name_of(t) != "blackbebe sampler") {
        BUSY_THREAD.store(t, Relaxed);
    }
    let total: u64 = busy.iter().map(|&(_, v)| v).sum();
    let mut parts = Vec::new();
    for &(tid, v) in busy.iter().take(8) {
        let ms = v as f64 / 10_000.0;
        let mut at = String::new();
        unsafe {
            let h = OpenThread(0x2 | 0x8, 0, tid);
            if !h.is_null() && tid != windows_sys::Win32::System::Threading::GetCurrentThreadId() {
                let mut ctx: Aligned = std::mem::zeroed();
                let mut stack = [0u64; 512];
                if let Some(words) = sample(h, &mut ctx, &mut stack) {
                    at = describe(&place_of(&ctx.0, &stack[..words]));
                }
            }
            if !h.is_null() {
                windows_sys::Win32::Foundation::CloseHandle(h);
            }
        }
        let name = name_of(tid);
        parts.push(format!("{tid} {}{:.0} % of a core, now at {at}", if name.is_empty() { String::new() } else { format!("\"{name}\" ") }, ms / (wall * 10.0)));
    }
    eprintln!(
        "Blackbebe: processor time over the last {frames} frames ({wall:.1} s): all threads {:.2} cores; busiest: {}",
        total as f64 / 1e7 / wall,
        parts.join("; ")
    );
}

#[cfg(test)]
mod tests {
    use super::after_call;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree};

    #[test]
    fn call_candidates_can_cross_unmapped_image_pages() {
        struct Region(*mut core::ffi::c_void);
        impl Drop for Region {
            fn drop(&mut self) {
                unsafe { VirtualFree(self.0, 0, MEM_RELEASE) };
            }
        }
        let region = Region(unsafe { VirtualAlloc(std::ptr::null(), 12288, MEM_RESERVE, PAGE_NOACCESS) });
        assert!(!region.0.is_null());
        let base = region.0 as usize;
        let code = unsafe { VirtualAlloc((base + 8192) as *const _, 4096, MEM_COMMIT, PAGE_READWRITE) } as *mut u8;
        assert_eq!(code as usize, base + 8192);
        unsafe {
            std::ptr::write_bytes(code, 0x90, 128);
            std::ptr::copy_nonoverlapping([0xE8, 0, 0, 0, 0].as_ptr(), code, 5);
            std::ptr::copy_nonoverlapping([0xFF, 0xD0].as_ptr(), code.add(32), 2);
            std::ptr::copy_nonoverlapping([0xFF, 0x15, 0, 0, 0, 0].as_ptr(), code.add(64), 6);
            std::ptr::copy_nonoverlapping([0xFF, 0xE0].as_ptr(), code.add(96), 2);
        }
        assert!(!after_call(base, 12288, base + 4096));
        assert!(!after_call(base, 12288, base + 8192));
        assert!(after_call(base, 12288, code as usize + 5));
        assert!(after_call(base, 12288, code as usize + 34));
        assert!(after_call(base, 12288, code as usize + 70));
        unsafe { std::ptr::copy_nonoverlapping([0xFF, 0xD0].as_ptr(), code, 2) };
        assert!(after_call(base, 12288, code as usize + 2));
        assert!(!after_call(base, 12288, code as usize + 98));
        assert!(!after_call(base, 12288, code as usize + 120));
        assert!(!after_call(base, 12288, base + 12288));
        assert!(!after_call(base, 12288, base - 1));
        assert!(!after_call(usize::MAX - 4, 16, usize::MAX));
    }
}
