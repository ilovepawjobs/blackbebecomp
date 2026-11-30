
use crate::Guid;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::SeqCst};

#[repr(C)]
pub struct Header {
    pub table: *const usize,
    pub bits: u32,
    pub refs: AtomicU32,
}

pub struct Kind {
    pub name: &'static str,
    pub slots: &'static [&'static str],
    pub iids: Vec<Guid>,
    pub destroy: unsafe fn(*mut Header),
    pub other: Option<fn(&Guid) -> Option<*mut Header>>,
    pub skip_void: Option<&'static [&'static str]>,
}

static SKIPPED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

extern "system" fn skipped(id: usize) {
    let first = {
        let mut s = SKIPPED.lock().unwrap();
        if s.len() <= id {
            s.resize(id + 1, 0);
        }
        s[id] += 1;
        s[id] == 1
    };
    if first {
        let (iface, slot, name) = STUBS.lock().map(|s| s[id]).unwrap_or(("?", 0, "?"));
        eprintln!("Blackbebe: {iface} slot {slot} ({name}) is skipped for now (not written yet)");
    }
}

pub fn skipped_counts() -> Vec<(&'static str, &'static str, u64)> {
    let s = SKIPPED.lock().unwrap();
    let stubs = STUBS.lock().unwrap();
    let mut v: Vec<_> = s.iter().enumerate().filter(|(_, n)| **n > 0).map(|(i, n)| (stubs[i].0, stubs[i].2, *n)).collect();
    v.sort_by(|a, b| b.2.cmp(&a.2));
    v
}

fn skip_stub(iface: &'static str, slot: usize, name: &'static str) -> usize {
    let at = stub(iface, slot, name);
    let id = STUBS.lock().unwrap().len() - 1;
    let mut code = vec![0x48, 0xB9];
    code.extend_from_slice(&(id as u64).to_le_bytes());
    code.extend_from_slice(&[0x48, 0xB8]);
    code.extend_from_slice(&(skipped as *const () as usize as u64).to_le_bytes());
    code.extend_from_slice(&[0xFF, 0xE0]);
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
    at
}

static KINDS: Mutex<Vec<(usize, &'static Kind)>> = Mutex::new(Vec::new());
static STUBS: Mutex<Vec<(&'static str, usize, &'static str)>> = Mutex::new(Vec::new());
static STUB_PAGE: AtomicUsize = AtomicUsize::new(0);
static STUB_USED: AtomicUsize = AtomicUsize::new(0);

extern "system" fn missing(id: usize) -> ! {
    let (iface, slot, name) = STUBS.lock().map(|s| s[id]).unwrap_or(("?", 0, "?"));
    eprintln!("Blackbebe: the game called {iface} slot {slot} ({name}), which Blackbebe does not provide yet; stopping.");
    std::process::exit(11);
}

fn stub(iface: &'static str, slot: usize, name: &'static str) -> usize {
    const SIZE: usize = 32;
    const BYTES: usize = 1 << 20;
    if STUB_PAGE.load(SeqCst) == 0 {
        let p = unsafe {
            windows_sys::Win32::System::Memory::VirtualAlloc(
                std::ptr::null(),
                BYTES,
                windows_sys::Win32::System::Memory::MEM_RESERVE | windows_sys::Win32::System::Memory::MEM_COMMIT,
                windows_sys::Win32::System::Memory::PAGE_EXECUTE_READWRITE,
            )
        } as usize;
        STUB_PAGE.store(p, SeqCst);
    }
    let id = {
        let mut s = STUBS.lock().unwrap();
        s.push((iface, slot, name));
        s.len() - 1
    };
    let at = STUB_PAGE.load(SeqCst) + STUB_USED.fetch_add(SIZE, SeqCst);
    let mut code = vec![0x48, 0xB9];
    code.extend_from_slice(&(id as u64).to_le_bytes());
    code.extend_from_slice(&[0x48, 0xB8]);
    code.extend_from_slice(&(missing as *const () as usize as u64).to_le_bytes());
    code.extend_from_slice(&[0xFF, 0xE0]);
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
    at
}

pub fn table(kind: &'static Kind, written: &[(usize, usize)]) -> *const usize {
    let mut t: Vec<usize> = (0..kind.slots.len())
        .map(|i| match kind.skip_void {
            Some(r) if r.get(i) == Some(&"void") => skip_stub(kind.name, i, kind.slots[i]),
            _ => stub(kind.name, i, kind.slots[i]),
        })
        .collect();
    t[0] = query_interface as *const () as usize;
    t[1] = add_ref as *const () as usize;
    t[2] = release as *const () as usize;
    for &(slot, f) in written {
        t[slot] = f;
    }
    let p = Box::leak(t.into_boxed_slice()).as_ptr();
    KINDS.lock().unwrap().push((p as usize, kind));
    p
}

pub fn kind_of(object: *const Header) -> Option<&'static Kind> {
    let t = unsafe { (*object).table } as usize;
    KINDS.lock().unwrap().iter().find(|(p, _)| *p == t).map(|(_, k)| *k)
}

static IID_NAMES: Mutex<Option<HashMap<[u8; 16], &'static str>>> = Mutex::new(None);

unsafe extern "system" fn query_interface(this: *mut Header, riid: *const Guid, out: *mut *mut core::ffi::c_void) -> i32 {
    unsafe {
        if out.is_null() {
            return crate::E_POINTER;
        }
        let iid = *riid;
        let ok = iid == crate::slots::IID_GRAPHICS_UNKNOWN
            || iid == crate::IID_IUNKNOWN
            || kind_of(this).is_some_and(|k| k.iids.contains(&iid));
        if ok {
            (*this).refs.fetch_add(1, SeqCst);
            *out = this.cast();
            0
        } else if let Some(o) = kind_of(this).and_then(|k| k.other).and_then(|f| f(&iid)) {
            (*o).refs.fetch_add(1, SeqCst);
            *out = o.cast();
            0
        } else {
            crate::trace(format_args!("QueryInterface({}, {iid:?}): not answered", kind_of(this).map(|k| k.name).unwrap_or("?")));
            *out = std::ptr::null_mut();
            crate::E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn add_ref(this: *mut Header) -> u32 {
    unsafe { (*this).refs.fetch_add(1, SeqCst) + 1 }
}

unsafe extern "system" fn release(this: *mut Header) -> u32 {
    unsafe {
        let left = (*this).refs.fetch_sub(1, SeqCst) - 1;
        if left == 0 {
            crate::common::release(this);
            if let Some(k) = kind_of(this) {
                (k.destroy)(this);
            }
        }
        left
    }
}

pub unsafe fn keep(this: *mut Header) {
    unsafe { add_ref(this) };
}

pub unsafe fn unkeep(this: *mut Header) {
    unsafe { release(this) };
}

pub fn new_object(table: *const usize, size: usize) -> *mut Header {
    let layout = std::alloc::Layout::from_size_align(size.max(16), 16).unwrap();
    unsafe {
        let p = std::alloc::alloc_zeroed(layout) as *mut Header;
        (*p).table = table;
        (*p).refs = AtomicU32::new(1);
        p
    }
}

pub unsafe fn free_object(object: *mut Header, size: usize) {
    let layout = std::alloc::Layout::from_size_align(size.max(16), 16).unwrap();
    unsafe { std::alloc::dealloc(object.cast(), layout) };
}

#[allow(dead_code)]
fn _names() -> &'static Mutex<Option<HashMap<[u8; 16], &'static str>>> {
    &IID_NAMES
}
