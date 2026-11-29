
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree};

const PAGE: usize = 4096;
const ARENA: usize = 1 << 38;

static BASE: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicUsize = AtomicUsize::new(0);
static SIZES: Mutex<Option<HashMap<usize, usize>>> = Mutex::new(None);

unsafe extern "C" {
    #[link_name = "free"]
    fn crt_free(p: *mut c_void);
    #[link_name = "realloc"]
    fn crt_realloc(p: *mut c_void, size: usize) -> *mut c_void;
}

pub fn wanted() -> bool {
    std::env::var_os("BLACKBEBE_GUARD_HEAP").is_some_and(|v| v == "1")
}

fn arena() -> usize {
    let b = BASE.load(Relaxed);
    if b != 0 {
        return b;
    }
    let p = unsafe { VirtualAlloc(std::ptr::null(), ARENA, MEM_RESERVE, PAGE_NOACCESS) } as usize;
    match BASE.compare_exchange(0, p, Relaxed, Relaxed) {
        Ok(_) => p,
        Err(other) => {
            unsafe { VirtualFree(p as *mut c_void, 0, windows_sys::Win32::System::Memory::MEM_RELEASE) };
            other
        }
    }
}

fn inside(p: usize) -> bool {
    let b = BASE.load(Relaxed);
    b != 0 && p >= b && p < b + ARENA
}

fn take(size: usize) -> *mut c_void {
    let base = arena();
    let rounded = size.max(1).next_multiple_of(16);
    let pages = rounded.div_ceil(PAGE);
    let slot = NEXT.fetch_add((pages + 1) * PAGE, Relaxed);
    if slot + (pages + 1) * PAGE > ARENA {
        return std::ptr::null_mut();
    }
    let start = base + slot;
    if unsafe { VirtualAlloc(start as *const c_void, pages * PAGE, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
        return std::ptr::null_mut();
    }
    let p = start + pages * PAGE - rounded;
    SIZES.lock().unwrap().get_or_insert_with(HashMap::new).insert(p, size);
    p as *mut c_void
}

fn release(p: usize) -> Option<usize> {
    let size = SIZES.lock().unwrap().get_or_insert_with(HashMap::new).remove(&p)?;
    let first = p & !(PAGE - 1);
    let end = (p + size.max(1).next_multiple_of(16)).next_multiple_of(PAGE);
    unsafe { VirtualFree(first as *mut c_void, end - first, MEM_DECOMMIT) };
    Some(size)
}

pub unsafe extern "C" fn malloc(size: usize) -> *mut c_void {
    take(size)
}

pub unsafe extern "C" fn calloc(count: usize, size: usize) -> *mut c_void {
    match count.checked_mul(size) {
        Some(n) => take(n),
        None => std::ptr::null_mut(),
    }
}

pub unsafe extern "C" fn free(p: *mut c_void) {
    let a = p as usize;
    if a == 0 {
        return;
    }
    if inside(a) {
        if release(a).is_none() {
            eprintln!("Blackbebe: guard heap: free of {a:#x}, not a live block (double free?) from {}", crate::crash::here());
        }
    } else {
        unsafe { crt_free(p) };
    }
}

pub unsafe extern "C" fn realloc(p: *mut c_void, size: usize) -> *mut c_void {
    let a = p as usize;
    if a == 0 {
        return take(size);
    }
    if !inside(a) {
        return unsafe { crt_realloc(p, size) };
    }
    if size == 0 {
        unsafe { free(p) };
        return std::ptr::null_mut();
    }
    let old = SIZES.lock().unwrap().get_or_insert_with(HashMap::new).get(&a).copied();
    let Some(old) = old else {
        eprintln!("Blackbebe: guard heap: realloc of {a:#x}, not a live block, from {}", crate::crash::here());
        return std::ptr::null_mut();
    };
    let q = take(size);
    if !q.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(p as *const u8, q as *mut u8, old.min(size)) };
        release(a);
    }
    q
}

pub fn redirect(name: &str) -> Option<usize> {
    if !wanted() {
        return None;
    }
    Some(match name {
        "malloc" => malloc as *const () as usize,
        "calloc" => calloc as *const () as usize,
        "realloc" => realloc as *const () as usize,
        "free" => free as *const () as usize,
        _ => return None,
    })
}
