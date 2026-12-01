
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};
use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS, RtlLookupFunctionEntry, RtlVirtualUnwind};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW};

static IMAGES: Mutex<Vec<(String, usize, usize)>> = Mutex::new(Vec::new());
static REPORTED: AtomicU32 = AtomicU32::new(0);
static XERROR_REPORT: AtomicUsize = AtomicUsize::new(0);

const CONTINUE_SEARCH: i32 = 0;

pub fn add_image(name: &str, base: usize, size: usize) {
    IMAGES.lock().unwrap().push((name.to_owned(), base, size));
}

pub fn place(address: usize) -> String {
    let images = IMAGES.lock().unwrap();
    for (name, base, size) in images.iter() {
        if address >= *base && address < base + size {
            return format!("{name}+{:#x}", address - base);
        }
    }
    drop(images);
    let mut module = std::ptr::null_mut();
    unsafe {
        if GetModuleHandleExW(0x4 | 0x2, address as *const u16, &mut module) != 0 {
            let mut name = [0u16; 260];
            let n = GetModuleFileNameW(module, name.as_mut_ptr(), 260) as usize;
            let path = String::from_utf16_lossy(&name[..n]);
            let file = path.rsplit('\\').next().unwrap_or(&path).to_owned();
            return format!("{file}+{:#x}", address - module as usize);
        }
    }
    format!("{address:#x}")
}

fn stack_readable(addr: u64, bytes: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    if addr == 0 || ((addr as i64) << 16) >> 16 != addr as i64 {
        return false;
    }
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let ret = unsafe {
        VirtualQuery(
            addr as *const std::ffi::c_void,
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if ret == 0 || mbi.State != MEM_COMMIT || mbi.Protect == 0 || (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) != 0 {
        return false;
    }
    let base = mbi.BaseAddress as usize;
    let Some(end) = base.checked_add(mbi.RegionSize) else {
        return false;
    };
    let a = addr as usize;
    a >= base && a.checked_add(bytes).is_some_and(|e| e <= end)
}

fn unwind_frame_readable(c: &CONTEXT, base: u64, entry: *const windows_sys::Win32::System::Diagnostics::Debug::IMAGE_RUNTIME_FUNCTION_ENTRY) -> bool {
    let unwind_rva = unsafe { (*entry).Anonymous.UnwindInfoAddress } as u64;
    let info = base.wrapping_add(unwind_rva);
    if !stack_readable(info, 4) {
        return false;
    }
    let frame_reg = unsafe { ((info + 3) as *const u8).read() } & 0xF;
    if frame_reg != 0 {
        let reg_val = unsafe { (&c.Rax as *const u64).add(frame_reg as usize).read() };
        if reg_val < 0x10000 || !stack_readable(reg_val, 64) {
            return false;
        }
    }
    c.Rsp >= 0x10000 && stack_readable(c.Rsp, 64)
}

fn stack(context: &CONTEXT) -> Vec<usize> {
    let mut c = *context;
    let mut out = Vec::new();
    for _ in 0..16 {
        if c.Rip < 0x10000 || c.Rsp < 0x10000 || !stack_readable(c.Rsp, 8) {
            break;
        }
        let (prev_rip, prev_rsp) = (c.Rip, c.Rsp);
        let mut base = 0u64;
        unsafe {
            let entry = RtlLookupFunctionEntry(c.Rip, &mut base, std::ptr::null_mut());
            if entry.is_null() {
                c.Rip = (c.Rsp as *const u64).read();
                c.Rsp = c.Rsp.wrapping_add(8);
            } else if base != 0 && c.Rip >= base && unwind_frame_readable(&c, base, entry) {
                let mut handler_data = std::ptr::null_mut();
                let mut frame = 0u64;
                RtlVirtualUnwind(0, base, c.Rip, entry, &mut c, &mut handler_data, &mut frame, std::ptr::null_mut());
            } else {
                break;
            }
        }
        if c.Rip == 0 || (c.Rip == prev_rip && c.Rsp == prev_rsp) {
            break;
        }
        out.push(c.Rip as usize);
    }
    out
}

fn describe(code: u32) -> &'static str {
    match code {
        0xC000_0005 => "access violation",
        0xC000_001D => "illegal instruction",
        0xC000_0096 => "privileged instruction",
        0xC000_0094 => "integer divide by zero",
        0xC000_00FD => "stack overflow",
        0x8000_0003 => "breakpoint",
        _ => "exception",
    }
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    let record = unsafe { &*(*info).ExceptionRecord };
    let code = record.ExceptionCode as u32;
    let fault = matches!(code, 0xC000_0005 | 0xC000_001D | 0xC000_0096 | 0xC000_0094 | 0xC000_00FD | 0x8000_0003);
    if fault && REPORTED.fetch_add(1, Relaxed) < 3 {
        let at = record.ExceptionAddress as usize;
        let extra = if code == 0xC000_0005 && record.NumberParameters >= 2 {
            let kind = match record.ExceptionInformation[0] {
                0 => "reading",
                1 => "writing",
                8 => "executing",
                _ => "touching",
            };
            format!(" {kind} {:#x}", record.ExceptionInformation[1])
        } else {
            String::new()
        };
        let mut instruction = [0u8; 16];
        let mut read = 0;
        unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(windows_sys::Win32::System::Threading::GetCurrentProcess(), at as *const _, instruction.as_mut_ptr().cast(), instruction.len(), &mut read);
        }
        let bytes: String = instruction[..read.min(instruction.len())].iter()
            .map(|b| format!("{b:02x} "))
            .collect();
        eprintln!("Blackbebe: {} ({code:#x}) at {}{extra}; bytes {bytes}", describe(code), place(at));
        let context = unsafe { &*(*info).ContextRecord };
        eprintln!(
            "Blackbebe:   AMD instructions carried out so far: CLZERO {}, SSE4a {}, MONITORX {}, MWAITX {}, CLWB {}",
            crate::amd::CLZERO.load(Relaxed),
            crate::amd::SSE4A.load(Relaxed),
            crate::amd::MONITORX.load(Relaxed),
            crate::amd::MWAITX.load(Relaxed),
            crate::clwb::CLWB.load(Relaxed),
        );
        eprintln!(
            "Blackbebe:   rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} r8 {:#x} r9 {:#x} r12 {:#x}",
            context.Rax, context.Rbx, context.Rcx, context.Rdx, context.Rsi, context.Rdi, context.R8, context.R9, context.R12
        );
        let frames: Vec<String> = stack(context).into_iter().map(place).collect();
        eprintln!("Blackbebe:   called from {}", frames.join(" <- "));
        if code == 0xC000_0005 {
            eprintln!("Blackbebe:   {}", bb_xmem::physical::history_of(record.ExceptionInformation[1]));
        }
        crate::apitrace::dump();
        crate::sync_trace::dump();
        bb_xmem::physical::report_aliases();
    }
    CONTINUE_SEARCH
}

pub fn install() {
    unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
}

pub fn hook_x_error_report(real: usize) -> usize {
    XERROR_REPORT.store(real, Relaxed);
    x_error_report as *const () as usize
}

unsafe extern "system" fn x_error_report(hr: i32, message: *const u8) {
    let mut buffer = [0u8; 512];
    let mut read = 0usize;
    let ok = if message.is_null() {
        0
    } else {
        unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                message.cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut read,
            )
        }
    };
    let text = if message.is_null() {
        "<null>".to_owned()
    } else if ok == 0 || read == 0 {
        format!("<unreadable {message:p}>")
    } else {
        let len = buffer[..read].iter().position(|b| *b == 0).unwrap_or(read);
        let suffix = if len == read { "..." } else { "" };
        format!("{}{}", String::from_utf8_lossy(&buffer[..len]), suffix)
    };
    eprintln!("Blackbebe: XErrorReport({hr:#010x}, {text:?})");
    let real = XERROR_REPORT.load(Relaxed);
    if real != 0 {
        let f: unsafe extern "system" fn(i32, *const u8) = unsafe { std::mem::transmute(real) };
        unsafe { f(hr, message) };
    }
}

pub fn watchdog(seconds: u64) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        dump_threads(&format!("watchdog after {seconds} s"));
    });
}

pub fn stall_watch(seconds: u64) {
    std::thread::spawn(move || {
        let mut last = (0u64, std::time::Instant::now());
        let mut said = false;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let n = bb_d3d12::present::PRESENTS.load(Relaxed);
            if n != last.0 {
                last = (n, std::time::Instant::now());
                said = false;
            } else if n > 0 && !said && last.1.elapsed().as_secs() >= seconds {
                said = true;
                dump_threads(&format!("no frame shown for {seconds} s (frame {n})"));
            }
        }
    });
}

pub fn dump_threads(why: &str) {
    let started = std::time::Instant::now();
    use windows_sys::Win32::System::Diagnostics::Debug::{GetThreadContext, ReadProcessMemory};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_ALL_ACCESS};
    struct Snap {
        tid: u32,
        rip: usize,
        words: [u64; 64],
        count: usize,
    }
    let mut snaps = Vec::with_capacity(128);
    {
        let seconds = why;
        eprintln!("Blackbebe: {seconds}: where every thread is");
        unsafe {
            let me = GetCurrentThreadId();
            let pid = GetCurrentProcessId();
            let proc = GetCurrentProcess();
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            let mut entry: THREADENTRY32 = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut ok = Thread32First(snap, &mut entry) != 0;
            while ok {
                if entry.th32OwnerProcessID == pid && entry.th32ThreadID != me {
                    let t = OpenThread(THREAD_ALL_ACCESS, 0, entry.th32ThreadID);
                    if !t.is_null() {
                        let mut got = None;
                        if SuspendThread(t) != u32::MAX {
                            #[repr(align(16))]
                            struct Aligned(CONTEXT);
                            let mut c: Aligned = std::mem::zeroed();
                            c.0.ContextFlags = 0x10_000B;
                            if GetThreadContext(t, &mut c.0) != 0 {
                                let mut words = [0u64; 64];
                                let mut read = 0usize;
                                if c.0.Rsp >= 0x10000 {
                                    let _ = ReadProcessMemory(proc, c.0.Rsp as *const _, words.as_mut_ptr().cast(), std::mem::size_of_val(&words), &mut read);
                                }
                                got = Some(Snap { tid: entry.th32ThreadID, rip: c.0.Rip as usize, words, count: read / 8 });
                            }
                            ResumeThread(t);
                        }
                        windows_sys::Win32::Foundation::CloseHandle(t);
                        if let Some(s) = got {
                            snaps.push(s);
                        }
                    }
                }
                ok = Thread32Next(snap, &mut entry) != 0;
            }
            windows_sys::Win32::Foundation::CloseHandle(snap);
        }
    }
    for s in snaps {
        let mut frames = vec![place(s.rip)];
        for &w in &s.words[..s.count] {
            if w >= 0x10000 {
                let p = place(w as usize);
                if p.contains('+') {
                    frames.push(p);
                    if frames.len() >= 12 {
                        break;
                    }
                }
            }
        }
        eprintln!("Blackbebe:   thread {}: {}", s.tid, frames.join(" <- "));
    }
    eprintln!("Blackbebe: thread snapshot finished in {} ms", started.elapsed().as_millis());
    crate::sync_trace::dump();
}

pub fn here() -> String {
    let mut frames = [std::ptr::null_mut(); 24];
    let n = unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(1, 24, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
    frames[..n].iter().map(|f| place(*f as usize)).collect::<Vec<_>>().join(" <- ")
}

pub mod exits {
    use std::ffi::c_void;
    unsafe extern "C" {
        fn _exit(code: i32) -> !;
    }
    pub unsafe extern "system" fn exit_process(code: u32) -> ! {
        eprintln!("Blackbebe: the game called ExitProcess({code}) from {}", super::here());
        unsafe { windows_sys::Win32::System::Threading::ExitProcess(code) }
    }
    pub unsafe extern "system" fn terminate_process(process: *mut c_void, code: u32) -> i32 {
        eprintln!("Blackbebe: the game called TerminateProcess({process:?}, {code}) from {}", super::here());
        unsafe { windows_sys::Win32::System::Threading::TerminateProcess(process, code) }
    }
    pub unsafe extern "C" fn exit(code: i32) -> ! {
        eprintln!("Blackbebe: the game called exit({code}) from {}", super::here());
        unsafe { _exit(code) }
    }
    pub unsafe extern "C" fn exit_now(code: i32) -> ! {
        eprintln!("Blackbebe: the game called _exit({code}) from {}", super::here());
        unsafe { _exit(code) }
    }
    pub unsafe extern "C" fn abort() -> ! {
        eprintln!("Blackbebe: the game called abort() from {}", super::here());
        unsafe { _exit(3) }
    }

    pub fn redirect(name: &str) -> Option<usize> {
        Some(match name {
            "ExitProcess" => exit_process as *const () as usize,
            "TerminateProcess" => terminate_process as *const () as usize,
            "exit" => exit as *const () as usize,
            "_exit" | "_Exit" | "quick_exit" => exit_now as *const () as usize,
            "abort" => abort as *const () as usize,
            _ => return None,
        })
    }
}

pub fn invalid_parameter_handler() {
    unsafe extern "C" {
        fn _set_invalid_parameter_handler(handler: Option<unsafe extern "C" fn(*const u16, *const u16, *const u16, u32, usize)>) -> usize;
    }
    unsafe extern "C" fn handler(_expression: *const u16, _function: *const u16, _file: *const u16, _line: u32, _reserved: usize) {
        eprintln!("Blackbebe: a C runtime function got an invalid parameter; caller {}", here());
        unsafe { windows_sys::Win32::System::Threading::ExitProcess(0xC000_000D) }
    }
    unsafe { _set_invalid_parameter_handler(Some(handler)) };
}

pub mod debug_output {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static LINES: AtomicU32 = AtomicU32::new(0);

    fn line(s: &str) {
        if LINES.fetch_add(1, Relaxed) < 2000 {
            eprintln!("game: {}", s.trim_end());
        }
    }

    pub unsafe extern "system" fn output_a(s: *const u8) {
        if !s.is_null() {
            line(&unsafe { std::ffi::CStr::from_ptr(s.cast()) }.to_string_lossy());
        }
    }

    pub unsafe extern "system" fn output_w(s: *const u16) {
        if s.is_null() {
            return;
        }
        let mut n = 0;
        unsafe {
            while *s.add(n) != 0 {
                n += 1;
            }
            line(&String::from_utf16_lossy(std::slice::from_raw_parts(s, n)));
        }
    }

    pub fn redirect(name: &str) -> Option<usize> {
        Some(match name {
            "OutputDebugStringA" => output_a as *const () as usize,
            "OutputDebugStringW" => output_w as *const () as usize,
            _ => return None,
        })
    }
}
