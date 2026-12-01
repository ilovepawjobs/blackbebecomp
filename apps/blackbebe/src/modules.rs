
use crate::imports::{RESOLVER, Resolver};
use bb_loader::Loaded;
use bb_pe::ImportName;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use windows_sys::Win32::Foundation::{ERROR_MOD_NOT_FOUND, ERROR_PROC_NOT_FOUND, SetLastError};
use windows_sys::Win32::System::LibraryLoader as ll;

static TRACED: AtomicU32 = AtomicU32::new(0);

fn trace(line: std::fmt::Arguments) {
    if TRACED.fetch_add(1, Relaxed) < 300 {
        eprintln!("modules: {line}");
    }
}

static CONSOLE: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());

fn console_handle(name: &str) -> usize {
    let n = name.rsplit(['\\', '/']).next().unwrap_or(name).to_ascii_lowercase();
    let n = if n.ends_with(".dll") { n } else { format!("{n}.dll") };
    let mut c = CONSOLE.lock().unwrap();
    if let Some((_, h)) = c.iter().find(|(m, _)| *m == n) {
        return *h;
    }
    let h = unsafe {
        windows_sys::Win32::System::Memory::VirtualAlloc(std::ptr::null(), 4096, windows_sys::Win32::System::Memory::MEM_RESERVE, windows_sys::Win32::System::Memory::PAGE_NOACCESS)
    } as usize;
    c.push((n, h));
    h
}

fn console_name(handle: usize) -> Option<String> {
    CONSOLE.lock().unwrap().iter().find(|(_, h)| *h == handle).map(|(n, _)| n.clone())
}

fn with<T>(f: impl FnOnce(&mut Resolver) -> T) -> T {
    f(RESOLVER.lock().unwrap().as_mut().expect("the resolver is set before the game runs"))
}

fn exe_base() -> usize {
    with(|r| r.images.iter().find(|i| i.name.ends_with(".exe")).map(|i| i.base).unwrap_or(0))
}

pub fn attach(images: Vec<Loaded>) {
    for image in images {
        if let Err(e) = bb_loader::tls::install(&image) {
            eprintln!("Blackbebe: TLS of {} failed: {e:?}", image.name);
        }
        if image.entry() == 0 {
            continue;
        }
        println!("Blackbebe: DllMain of {}", image.name);
        let ok = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, u32, usize) -> i32>(image.entry())(image.base, 1, 0) };
        if ok == 0 {
            eprintln!("Blackbebe: DllMain of {} returned FALSE", image.name);
        }
    }
}

unsafe fn wide(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut n = 0;
    unsafe {
        while *p.add(n) != 0 {
            n += 1;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)))
    }
}

unsafe fn narrow(p: *const u8) -> Option<String> {
    if p.is_null() {
        return None;
    }
    Some(unsafe { std::ffi::CStr::from_ptr(p.cast()) }.to_string_lossy().into_owned())
}

fn module_handle(name: Option<&str>) -> Option<usize> {
    let Some(name) = name else { return Some(exe_base()) };
    if let Some(i) = with(|r| r.find(name)) {
        return Some(with(|r| r.images[i].base));
    }
    if Resolver::console(name) {
        return Some(console_handle(name));
    }
    None
}

pub unsafe extern "system" fn get_module_handle_w(name: *const u16) -> *mut c_void {
    let n = unsafe { wide(name) };
    let h = match module_handle(n.as_deref()) {
        Some(h) => h as *mut c_void,
        None => unsafe { ll::GetModuleHandleW(name) },
    };
    trace(format_args!("GetModuleHandleW({n:?}) -> {h:?}"));
    h
}

pub unsafe extern "system" fn get_module_handle_a(name: *const u8) -> *mut c_void {
    let n = unsafe { narrow(name) };
    let h = match module_handle(n.as_deref()) {
        Some(h) => h as *mut c_void,
        None => unsafe { ll::GetModuleHandleA(name) },
    };
    trace(format_args!("GetModuleHandleA({n:?}) -> {h:?}"));
    h
}

fn module_path(handle: usize) -> Option<String> {
    let handle = if handle == 0 { exe_base() } else { handle };
    if let Some(p) = with(|r| r.images.iter().position(|i| i.base == handle).map(|i| r.paths[i].clone())) {
        return Some(p.to_string_lossy().into_owned());
    }
    console_name(handle).map(|n| format!("C:\\Windows\\System32\\{n}"))
}

fn copy_out<T: Copy + Default>(s: &[T], buffer: *mut T, size: u32) -> u32 {
    if size == 0 || buffer.is_null() {
        return 0;
    }
    let n = s.len().min(size as usize - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(s.as_ptr(), buffer, n);
        buffer.add(n).write(T::default());
    }
    if n < s.len() {
        unsafe { SetLastError(windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER) };
        size
    } else {
        n as u32
    }
}

pub unsafe extern "system" fn get_module_file_name_w(handle: *mut c_void, buffer: *mut u16, size: u32) -> u32 {
    match module_path(handle as usize) {
        Some(p) => {
            trace(format_args!("GetModuleFileNameW({handle:?}) -> {p}"));
            let w: Vec<u16> = p.encode_utf16().collect();
            copy_out(&w, buffer, size)
        }
        None => unsafe { ll::GetModuleFileNameW(handle, buffer, size) },
    }
}

pub unsafe extern "system" fn get_module_file_name_a(handle: *mut c_void, buffer: *mut u8, size: u32) -> u32 {
    match module_path(handle as usize) {
        Some(p) => {
            trace(format_args!("GetModuleFileNameA({handle:?}) -> {p}"));
            copy_out(p.as_bytes(), buffer, size)
        }
        None => unsafe { ll::GetModuleFileNameA(handle, buffer, size) },
    }
}

pub unsafe extern "system" fn get_proc_address(handle: *mut c_void, name: *const u8) -> usize {
    let h = handle as usize;
    let import = if (name as usize) < 0x1_0000 {
        ImportName::Ordinal(name as usize as u16)
    } else {
        ImportName::Name { hint: 0, name: unsafe { narrow(name) }.unwrap_or_default() }
    };
    let shown = match &import {
        ImportName::Name { name, .. } => name.clone(),
        ImportName::Ordinal(o) => format!("#{o}"),
    };
    let found = if let Some(i) = with(|r| r.images.iter().position(|i| i.base == h)) {
        let exported = with(|r| r.export_of(i, &import));
        let runtime = with(|r| r.images[i].name.eq_ignore_ascii_case("xgameruntime.dll"));
        match (&import, exported) {
            (ImportName::Name { name, .. }, Some(real)) if runtime && name == "QueryApiImpl" => Some(crate::xuser::hook(real)),
            (ImportName::Name { name, .. }, Some(real)) if runtime && name == "XErrorReport" => Some(crate::crash::hook_x_error_report(real)),
            _ => exported,
        }
    } else if let Some(dll) = console_name(h) {
        crate::imports::hle_lookup(&dll, &import)
    } else {
        let redirected = match &import {
            ImportName::Name { name, .. } => bb_xmem::redirect(name).or_else(|| crate::sync_trace::redirect(name)).or_else(|| crate::crash::exits::redirect(name)).or_else(|| redirect(name)).or_else(|| crate::crash::debug_output::redirect(name)).or_else(|| crate::files::redirect(name)).or_else(|| crate::window::redirect(name)),
            _ => None,
        };
        let pc = redirected.or_else(|| unsafe { ll::GetProcAddress(handle, name) }.map(|f| f as usize));
        let runtime = pc_module_file(handle).is_some_and(|p| p.to_ascii_lowercase().ends_with("xgameruntime.dll"));
        match (&import, pc) {
            (ImportName::Name { name, .. }, Some(real)) if runtime && name == "QueryApiImpl" => Some(crate::xuser::hook(real)),
            (ImportName::Name { name, .. }, Some(real)) if runtime && name == "XErrorReport" => Some(crate::crash::hook_x_error_report(real)),
            _ => pc,
        }
    };
    trace(format_args!("GetProcAddress({}, {shown}) -> {:#x}", module_path(h).unwrap_or_else(|| format!("{h:#x}")), found.unwrap_or(0)));
    match found {
        Some(f) => f,
        None => {
            unsafe { SetLastError(ERROR_PROC_NOT_FOUND) };
            0
        }
    }
}

fn load(name: &str) -> Option<usize> {
    if let Some(i) = with(|r| r.find(name)) {
        return Some(with(|r| r.images[i].base));
    }
    if Resolver::console(name) {
        return Some(console_handle(name));
    }
    if name.rsplit(['\\', '/']).next().is_some_and(|n| n.eq_ignore_ascii_case("xgameruntime.dll") || n.eq_ignore_ascii_case("xgameruntime")) {
        if let Some(path) = std::env::var_os("BLACKBEBE_GAME_RUNTIME_DLL") {
            use std::os::windows::ffi::OsStrExt;
            let wide: Vec<u16> = path.encode_wide().chain([0]).collect();
            let module = unsafe { ll::LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), ll::LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | ll::LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) };
            if !module.is_null() {
                return Some(module as usize);
            }
            trace(format_args!("configured game runtime {path:?} could not be loaded: {}", unsafe { windows_sys::Win32::Foundation::GetLastError() }));
        }
    }
    if let Some(path) = with(|r| r.shipped(name)) {
        let (base, new) = with(|r| {
            let i = r.load_image(&path).ok()?;
            Some((r.images[i].base, r.take_unattached()))
        })?;
        attach(new);
        return Some(base);
    }
    None
}

pub unsafe extern "system" fn load_library_w(name: *const u16) -> *mut c_void {
    let n = unsafe { wide(name) }.unwrap_or_default();
    let h = match load(&n) {
        Some(h) => h as *mut c_void,
        None => unsafe { ll::LoadLibraryW(name) },
    };
    trace(format_args!("LoadLibraryW({n}) -> {h:?}"));
    h
}

pub unsafe extern "system" fn load_library_ex_w(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void {
    let n = unsafe { wide(name) }.unwrap_or_default();
    let h = match load(&n) {
        Some(h) => h as *mut c_void,
        None => unsafe { ll::LoadLibraryExW(name, file, flags) },
    };
    trace(format_args!("LoadLibraryExW({n}, {flags:#x}) -> {h:?}"));
    h
}

pub unsafe extern "system" fn load_library_ex_a(name: *const u8, file: *mut c_void, flags: u32) -> *mut c_void {
    let n = unsafe { narrow(name) }.unwrap_or_default();
    let h = match load(&n) {
        Some(h) => h as *mut c_void,
        None => unsafe { ll::LoadLibraryExA(name, file, flags) },
    };
    trace(format_args!("LoadLibraryExA({n}, {flags:#x}) -> {h:?}"));
    if h.is_null() {
        unsafe { SetLastError(ERROR_MOD_NOT_FOUND) };
    }
    h
}

pub unsafe extern "system" fn free_library(handle: *mut c_void) -> i32 {
    let h = handle as usize;
    if with(|r| r.image_at(h).is_some()) || console_name(h).is_some() {
        return 1;
    }
    unsafe { windows_sys::Win32::Foundation::FreeLibrary(handle) }
}

pub fn redirect(name: &str) -> Option<usize> {
    Some(match name {
        "GetModuleHandleW" => get_module_handle_w as *const () as usize,
        "GetModuleHandleA" => get_module_handle_a as *const () as usize,
        "GetModuleFileNameW" => get_module_file_name_w as *const () as usize,
        "GetModuleFileNameA" => get_module_file_name_a as *const () as usize,
        "GetProcAddress" => get_proc_address as *const () as usize,
        "LoadLibraryW" => load_library_w as *const () as usize,
        "LoadLibraryExW" => load_library_ex_w as *const () as usize,
        "LoadLibraryExA" => load_library_ex_a as *const () as usize,
        "FreeLibrary" => free_library as *const () as usize,
        _ => return None,
    })
}

fn pc_module_file(handle: *mut c_void) -> Option<String> {
    let mut buf = [0u16; 520];
    let n = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(handle as _, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    (n > 0).then(|| String::from_utf16_lossy(&buf[..n]))
}
