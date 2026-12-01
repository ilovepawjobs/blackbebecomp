
use std::ffi::c_void;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/bb_tls_host.dll"));
const HOSTS: usize = 4;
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
    HostIo(std::io::Error),
    HostChanged(PathBuf),
}

fn host(root: &Path, slot: usize, image: &[u8]) -> Result<PathBuf, Error> {
    static NEXT_FILE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let hash = image.iter().fold(0xcbf29ce484222325u64, |h, byte| (h ^ u64::from(*byte)).wrapping_mul(0x100000001b3));
    let directory = root.join(format!("{hash:016x}"));
    std::fs::create_dir_all(&directory).map_err(Error::HostIo)?;
    let path = directory.join(format!("bb_tls_host_{slot}.dll"));
    match std::fs::read(&path) {
        Ok(bytes) if bytes == image => return Ok(path),
        Ok(_) => return Err(Error::HostChanged(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::HostIo(error)),
    }
    let (temporary, mut file) = loop {
        let next = NEXT_FILE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temporary = directory.join(format!(".{}.{next}.tmp", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary) {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(Error::HostIo(error)),
        }
    };
    let written = file.write_all(image).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(Error::HostIo(error));
    }
    let from: Vec<u16> = temporary.as_os_str().encode_wide().chain([0]).collect();
    let to: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        let error = std::io::Error::last_os_error();
        let _ = std::fs::remove_file(&temporary);
        return match std::fs::read(&path) {
            Ok(bytes) if bytes == image => Ok(path),
            Ok(_) => Err(Error::HostChanged(path)),
            Err(_) => Err(Error::HostIo(error)),
        };
    }
    Ok(path)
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
    let wide = if main_program {
        Vec::new()
    } else {
        let slot = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if slot >= HOSTS {
            return Err(Error::HostMissing);
        }
        let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("Blackbebe").join("tls-hosts");
        host(&root, slot, HOST)?.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>()
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        static NEXT_ROOT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let next = NEXT_ROOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!("blackbebe TLS é 漢 {} {next}", std::process::id()))
    }

    #[test]
    fn host_publication_reuses_exact_bytes_and_never_replaces_changed_files() {
        let root = root();
        let first = host(&root, 0, HOST).unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), HOST);
        assert_eq!(host(&root, 0, HOST).unwrap(), first);
        assert_ne!(host(&root, 1, HOST).unwrap(), first);
        let other = host(&root, 0, b"another image").unwrap();
        assert_ne!(other, first);
        assert_eq!(std::fs::read(&first).unwrap(), HOST);
        std::fs::write(&first, b"changed").unwrap();
        assert!(matches!(host(&root, 0, HOST), Err(Error::HostChanged(path)) if path == first));
        assert_eq!(std::fs::read(&first).unwrap(), b"changed");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_host_publication_only_exposes_complete_images() {
        let root = root();
        let ready = std::sync::Barrier::new(8);
        let paths = std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for _ in 0..8 {
                let (root, ready) = (&root, &ready);
                workers.push(scope.spawn(move || {
                    ready.wait();
                    let path = host(root, 0, HOST).unwrap();
                    assert_eq!(std::fs::read(&path).unwrap(), HOST);
                    path
                }));
            }
            workers.into_iter().map(|worker| worker.join().unwrap()).collect::<Vec<_>>()
        });
        assert!(paths.iter().all(|path| *path == paths[0]));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn published_host_survives_rewriting_its_input_after_relocation() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree};
        let root = root();
        std::fs::create_dir_all(&root).unwrap();
        let input = root.join("build-host.dll");
        std::fs::write(&input, HOST).unwrap();
        let published = host(&root.join("runtime"), 0, &std::fs::read(&input).unwrap()).unwrap();
        let image = bb_pe::Image::parse(HOST).unwrap();
        let reservation = unsafe { VirtualAlloc(image.image_base as *const c_void, image.size_of_image as usize, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!reservation.is_null());
        let wide: Vec<u16> = published.as_os_str().encode_wide().chain([0]).collect();
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        assert!(!module.is_null());
        let base = module as usize;
        assert_ne!(base as u64, image.image_base);
        let callbacks = (base + image.directory(bb_pe::dir::TLS).rva as usize + 24) as *const usize;
        let before = unsafe { callbacks.read_volatile() };
        assert!((base..base + image.size_of_image as usize).contains(&before));
        std::fs::write(&input, HOST).unwrap();
        assert_eq!(unsafe { callbacks.read_volatile() }, before);
        for _ in 0..8 {
            std::thread::spawn(|| {}).join().unwrap();
        }
        unsafe {
            assert_ne!(windows_sys::Win32::Foundation::FreeLibrary(module), 0);
            assert_ne!(VirtualFree(reservation, 0, MEM_RELEASE), 0);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
