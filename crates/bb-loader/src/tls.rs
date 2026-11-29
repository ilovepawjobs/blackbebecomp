
use std::ffi::c_void;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const HOSTS: [&str; 4] = [
    concat!(env!("OUT_DIR"), "/bb_tls_host_0.dll"),
    concat!(env!("OUT_DIR"), "/bb_tls_host_1.dll"),
    concat!(env!("OUT_DIR"), "/bb_tls_host_2.dll"),
    concat!(env!("OUT_DIR"), "/bb_tls_host_3.dll"),
];
static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

type IndexFn = unsafe extern "system" fn() -> u32;
type InstallFn = unsafe extern "system" fn(*const u8, usize, usize, *const usize, usize, *mut c_void) -> i32;
type Callback = unsafe extern "system" fn(*mut c_void, u32, *mut c_void);

const PROCESS_ATTACH: u32 = 1;

#[derive(Debug)]
pub enum Error {
    HostMissing,
    TooBig(usize),
    NotSlotZero(u32),
}

pub fn install(loaded: &crate::Loaded) -> Result<(), Error> {
    let d = loaded.image.directory(bb_pe::dir::TLS);
    if d.rva == 0 {
        return Ok(());
    }
    let dir = (loaded.base + d.rva as usize) as *const u64;
    let (start, end, index_at, callbacks_at, zero_fill) = unsafe {
        (
            dir.read_unaligned() as usize,
            dir.add(1).read_unaligned() as usize,
            dir.add(2).read_unaligned() as usize,
            dir.add(3).read_unaligned() as usize,
            (dir.add(4) as *const u32).read_unaligned() as usize,
        )
    };
    let main_program = loaded.name.ends_with(".exe");
    let host = if main_program { "" } else { HOSTS.get(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)).ok_or(Error::HostMissing)? };
    let wide: Vec<u16> = host.encode_utf16().chain([0]).collect();
    unsafe {
        let module = if main_program { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) } else { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Err(Error::HostMissing);
        }
        let index: IndexFn = std::mem::transmute(GetProcAddress(module, c"bb_tls_index".as_ptr().cast()).ok_or(Error::HostMissing)?);
        let install: InstallFn = std::mem::transmute(GetProcAddress(module, c"bb_tls_install".as_ptr().cast()).ok_or(Error::HostMissing)?);
        let mut count = 0usize;
        if callbacks_at != 0 {
            while (callbacks_at as *const usize).add(count).read() != 0 {
                count += 1;
            }
        }
        let slot = index();
        if main_program && slot != 0 {
            return Err(Error::NotSlotZero(slot));
        }
        (index_at as *mut u32).write_unaligned(slot);
        if install(start as *const u8, end - start, zero_fill, callbacks_at as *const usize, count, loaded.base as *mut c_void) == 0 {
            return Err(Error::TooBig(end - start + zero_fill));
        }
        for i in 0..count {
            let cb: Callback = std::mem::transmute((callbacks_at as *const usize).add(i).read());
            cb(loaded.base as *mut c_void, PROCESS_ATTACH, std::ptr::null_mut());
        }
    }
    Ok(())
}
