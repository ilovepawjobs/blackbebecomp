
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};

static NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LOGGED: AtomicU32 = AtomicU32::new(0);
static PAGE: AtomicUsize = AtomicUsize::new(0);
static USED: AtomicUsize = AtomicUsize::new(0);
const SIZE: usize = 128;
const PAGE_BYTES: usize = 1 << 20;

pub fn wanted() -> bool {
    std::env::var_os("BLACKBEBE_TRACE_API").is_some_and(|v| v == "1")
}

static RING: Mutex<(usize, Vec<(usize, usize, usize, u32)>)> = Mutex::new((0, Vec::new()));
static PATHS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static TEXT_FIRST: Mutex<Vec<u8>> = Mutex::new(Vec::new());

fn text_kind(name: &str) -> u8 {
    let f = name.rsplit('!').next().unwrap_or(name);
    let pathy = ["File", "Directory", "Path", "Library", "Module", "Volume", "Drive", "Find", "Event", "Mutex", "Semaphore", "Env"]
        .iter()
        .any(|k| f.contains(k));
    match (pathy, f.ends_with('W'), f.ends_with('A')) {
        (true, true, _) => 1,
        (true, _, true) => 2,
        _ => 0,
    }
}

unsafe fn read_text(p: usize, wide: bool) -> String {
    if p < 0x1_0000 {
        return String::new();
    }
    unsafe {
        if wide {
            let s = p as *const u16;
            let mut n = 0;
            while n < 260 && *s.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(s, n))
        } else {
            let s = p as *const u8;
            let mut n = 0;
            while n < 260 && *s.add(n) != 0 {
                n += 1;
            }
            String::from_utf8_lossy(std::slice::from_raw_parts(s, n)).into_owned()
        }
    }
}
const RING_SIZE: usize = 300;

extern "system" fn log(index: usize, a: usize, b: usize) {
    let (error, thread) = unsafe { (windows_sys::Win32::Foundation::GetLastError(), windows_sys::Win32::System::Threading::GetCurrentThreadId()) };
    LOGGED.fetch_add(1, Relaxed);
    let kind = TEXT_FIRST.lock().map(|k| k.get(index).copied().unwrap_or(0)).unwrap_or(0);
    let text = if kind != 0 { unsafe { read_text(a, kind == 1) } } else { String::new() };
    if let Ok(mut r) = RING.lock() {
        let (next, entries) = &mut *r;
        let slot = *next;
        if entries.len() < RING_SIZE {
            entries.push((index, a, b, thread));
        } else {
            entries[slot] = (index, a, b, thread);
        }
        *next = (*next + 1) % RING_SIZE;
        if let Ok(mut p) = PATHS.lock() {
            if p.len() < RING_SIZE {
                p.resize(RING_SIZE, String::new());
            }
            p[slot] = text;
        }
    }
    unsafe { windows_sys::Win32::Foundation::SetLastError(error) };
}

pub fn dump() {
    if !wanted() {
        return;
    }
    let Ok(r) = RING.try_lock() else { return };
    let Ok(names) = NAMES.try_lock() else { return };
    let (next, entries) = &*r;
    eprintln!("api: the last {} of {} traced calls:", entries.len(), LOGGED.load(Relaxed));
    let order: Vec<usize> = if entries.len() < RING_SIZE { (0..entries.len()).collect() } else { (0..RING_SIZE).map(|i| (next + i) % RING_SIZE).collect() };
    for i in order {
        let (f, a, b, t) = entries[i];
        let text = PATHS.try_lock().ok().and_then(|p| p.get(i).cloned()).unwrap_or_default();
        let shown = if text.is_empty() { format!("{a:#x}") } else { format!("\"{text}\"") };
        eprintln!("api:   [{t}] {}({shown}, {b:#x})", names.get(f).map(String::as_str).unwrap_or("?"));
    }
}

pub fn hot(name: &str) -> bool {
    let f = name.rsplit('!').next().unwrap_or(name);
    matches!(
        f,
        "memset" | "memcpy" | "memmove" | "memcmp" | "EnterCriticalSection" | "LeaveCriticalSection" | "TryEnterCriticalSection" | "TlsGetValue"
            | "TlsSetValue" | "AcquireSRWLockExclusive" | "ReleaseSRWLockExclusive" | "AcquireSRWLockShared" | "ReleaseSRWLockShared"
            | "QueryPerformanceCounter" | "GetCurrentThreadId" | "GetLastError" | "SetLastError" | "FlsGetValue"
    )
}

pub fn wrap(name: &str, target: usize) -> usize {
    if PAGE.load(Relaxed) == 0 {
        let p = unsafe { VirtualAlloc(std::ptr::null(), PAGE_BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) } as usize;
        PAGE.store(p, Relaxed);
    }
    let at = USED.fetch_add(SIZE, Relaxed);
    if at + SIZE > PAGE_BYTES {
        return target;
    }
    let index = {
        let mut n = NAMES.lock().unwrap();
        n.push(name.to_owned());
        TEXT_FIRST.lock().unwrap().push(text_kind(name));
        n.len() - 1
    };
    let mut c: Vec<u8> = Vec::with_capacity(SIZE);
    c.extend_from_slice(&[0x51, 0x52, 0x41, 0x50, 0x41, 0x51]);
    c.extend_from_slice(&[0x48, 0x83, 0xEC, 0x68]);
    for (i, d) in [0x20u8, 0x30, 0x40, 0x50].iter().enumerate() {
        c.extend_from_slice(&[0xF3, 0x0F, 0x7F, 0x44 + (i as u8) * 8, 0x24, *d]);
    }
    c.extend_from_slice(&[0x49, 0x89, 0xD0, 0x48, 0x89, 0xCA]);
    c.extend_from_slice(&[0x48, 0xB9]);
    c.extend_from_slice(&(index as u64).to_le_bytes());
    c.extend_from_slice(&[0x48, 0xB8]);
    c.extend_from_slice(&(log as *const () as usize as u64).to_le_bytes());
    c.extend_from_slice(&[0xFF, 0xD0]);
    for (i, d) in [0x20u8, 0x30, 0x40, 0x50].iter().enumerate() {
        c.extend_from_slice(&[0xF3, 0x0F, 0x6F, 0x44 + (i as u8) * 8, 0x24, *d]);
    }
    c.extend_from_slice(&[0x48, 0x83, 0xC4, 0x68, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59]);
    c.extend_from_slice(&[0x48, 0xB8]);
    c.extend_from_slice(&(target as u64).to_le_bytes());
    c.extend_from_slice(&[0xFF, 0xE0]);
    assert!(c.len() <= SIZE);
    let p = PAGE.load(Relaxed) + at;
    unsafe { std::ptr::copy_nonoverlapping(c.as_ptr(), p as *mut u8, c.len()) };
    p
}
