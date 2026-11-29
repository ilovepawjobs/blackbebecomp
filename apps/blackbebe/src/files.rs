
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, HANDLE, INVALID_HANDLE_VALUE, SetLastError};
use windows_sys::Win32::Storage::FileSystem as fs;

static GAME: OnceLock<PathBuf> = OnceLock::new();

pub fn set_game_folder(dir: PathBuf) {
    let _ = GAME.set(dir);
}

fn own_folder(drive: char) -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let p = base.join("Blackbebe").join(drive.to_string());
    let _ = std::fs::create_dir_all(&p);
    p
}

pub fn map(path: &str) -> Option<(String, bool)> {
    let b = path.as_bytes();
    if b.len() < 2 || b[1] != b':' || (b.len() > 2 && b[2] != b'\\' && b[2] != b'/') {
        return None;
    }
    let drive = (b[0] as char).to_ascii_uppercase();
    let rest = path[2..].trim_start_matches(['\\', '/']).replace('/', "\\");
    let (root, game) = match drive {
        'G' => (GAME.get()?.clone(), true),
        'T' | 'D' => (own_folder(drive), false),
        _ => return None,
    };
    let full = if rest.is_empty() { root } else { root.join(rest) };
    Some((full.to_string_lossy().into_owned(), game))
}

static TRACED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn trace(line: std::fmt::Arguments) {
    if TRACED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 200 {
        eprintln!("files: {line}");
    }
}

unsafe fn wide_in(p: *const u16) -> Option<String> {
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

unsafe fn narrow_in(p: *const u8) -> Option<String> {
    if p.is_null() {
        return None;
    }
    Some(unsafe { std::ffi::CStr::from_ptr(p.cast()) }.to_string_lossy().into_owned())
}

unsafe fn wide_mapped(p: *const u16, what: &str) -> (Option<Vec<u16>>, bool) {
    let Some(s) = (unsafe { wide_in(p) }) else { return (None, false) };
    match map(&s) {
        Some((m, game)) => {
            trace(format_args!("{what}({s}) -> {m}"));
            (Some(m.encode_utf16().chain([0]).collect()), game)
        }
        None => (None, false),
    }
}

fn ptr(mapped: &Option<Vec<u16>>, original: *const u16) -> *const u16 {
    mapped.as_ref().map(|v| v.as_ptr()).unwrap_or(original)
}

const GENERIC_WRITE: u32 = 0x4000_0000;
const WRITE_RIGHTS: u32 = GENERIC_WRITE | 0x0002 | 0x0004 | 0x0100 | 0x0001_0000;

fn denied<T>(value: T) -> T {
    unsafe { SetLastError(ERROR_ACCESS_DENIED) };
    value
}

pub unsafe extern "system" fn create_file_w(path: *const u16, access: u32, share: u32, security: *const c_void, disposition: u32, flags: u32, template: HANDLE) -> HANDLE {
    let (m, game) = unsafe { wide_mapped(path, "CreateFileW") };
    if game && access & WRITE_RIGHTS != 0 {
        return denied(INVALID_HANDLE_VALUE);
    }
    unsafe { fs::CreateFileW(ptr(&m, path), access, share, security.cast(), disposition, flags, template) }
}

pub unsafe extern "system" fn create_file_a(path: *const u8, access: u32, share: u32, security: *const c_void, disposition: u32, flags: u32, template: HANDLE) -> HANDLE {
    let s = unsafe { narrow_in(path) };
    let w: Option<Vec<u16>> = s.as_deref().map(|s| s.encode_utf16().chain([0]).collect());
    match w {
        Some(w) => unsafe { create_file_w(w.as_ptr(), access, share, security, disposition, flags, template) },
        None => unsafe { fs::CreateFileA(path, access, share, security.cast(), disposition, flags, template) },
    }
}

pub unsafe extern "system" fn create_file_2(path: *const u16, access: u32, share: u32, disposition: u32, params: *const c_void) -> HANDLE {
    let (m, game) = unsafe { wide_mapped(path, "CreateFile2") };
    if game && access & WRITE_RIGHTS != 0 {
        return denied(INVALID_HANDLE_VALUE);
    }
    unsafe { fs::CreateFile2(ptr(&m, path), access, share, disposition, params.cast()) }
}

pub unsafe extern "system" fn get_file_attributes_w(path: *const u16) -> u32 {
    let (m, _) = unsafe { wide_mapped(path, "GetFileAttributesW") };
    unsafe { fs::GetFileAttributesW(ptr(&m, path)) }
}

pub unsafe extern "system" fn get_file_attributes_a(path: *const u8) -> u32 {
    match unsafe { narrow_in(path) } {
        Some(s) => {
            let w: Vec<u16> = s.encode_utf16().chain([0]).collect();
            unsafe { get_file_attributes_w(w.as_ptr()) }
        }
        None => unsafe { fs::GetFileAttributesA(path) },
    }
}

pub unsafe extern "system" fn get_file_attributes_ex_w(path: *const u16, level: i32, info: *mut c_void) -> i32 {
    let (m, _) = unsafe { wide_mapped(path, "GetFileAttributesExW") };
    unsafe { fs::GetFileAttributesExW(ptr(&m, path), level, info) }
}

pub unsafe extern "system" fn set_file_attributes_w(path: *const u16, attributes: u32) -> i32 {
    let (m, game) = unsafe { wide_mapped(path, "SetFileAttributesW") };
    if game {
        return denied(0);
    }
    unsafe { fs::SetFileAttributesW(ptr(&m, path), attributes) }
}

pub unsafe extern "system" fn find_first_file_w(path: *const u16, data: *mut fs::WIN32_FIND_DATAW) -> HANDLE {
    let (m, _) = unsafe { wide_mapped(path, "FindFirstFileW") };
    unsafe { fs::FindFirstFileW(ptr(&m, path), data) }
}

pub unsafe extern "system" fn create_directory_w(path: *const u16, security: *const c_void) -> i32 {
    let (m, game) = unsafe { wide_mapped(path, "CreateDirectoryW") };
    if game {
        return denied(0);
    }
    unsafe { fs::CreateDirectoryW(ptr(&m, path), security.cast()) }
}

pub unsafe extern "system" fn remove_directory_w(path: *const u16) -> i32 {
    let (m, game) = unsafe { wide_mapped(path, "RemoveDirectoryW") };
    if game {
        return denied(0);
    }
    unsafe { fs::RemoveDirectoryW(ptr(&m, path)) }
}

pub unsafe extern "system" fn delete_file_w(path: *const u16) -> i32 {
    let (m, game) = unsafe { wide_mapped(path, "DeleteFileW") };
    if game {
        return denied(0);
    }
    unsafe { fs::DeleteFileW(ptr(&m, path)) }
}

pub unsafe extern "system" fn move_file_ex_w(from: *const u16, to: *const u16, flags: u32) -> i32 {
    let (a, ga) = unsafe { wide_mapped(from, "MoveFileExW") };
    let (b, gb) = unsafe { wide_mapped(to, "MoveFileExW") };
    if ga || gb {
        return denied(0);
    }
    unsafe { fs::MoveFileExW(ptr(&a, from), ptr(&b, to), flags) }
}

pub unsafe extern "system" fn get_disk_free_space_ex_w(path: *const u16, free: *mut u64, total: *mut u64, total_free: *mut u64) -> i32 {
    let (m, _) = unsafe { wide_mapped(path, "GetDiskFreeSpaceExW") };
    unsafe { fs::GetDiskFreeSpaceExW(ptr(&m, path), free, total, total_free) }
}

pub fn redirect(name: &str) -> Option<usize> {
    Some(match name {
        "CreateFileW" => create_file_w as *const () as usize,
        "CreateFileA" => create_file_a as *const () as usize,
        "CreateFile2" => create_file_2 as *const () as usize,
        "GetFileAttributesW" => get_file_attributes_w as *const () as usize,
        "GetFileAttributesA" => get_file_attributes_a as *const () as usize,
        "GetFileAttributesExW" => get_file_attributes_ex_w as *const () as usize,
        "SetFileAttributesW" => set_file_attributes_w as *const () as usize,
        "FindFirstFileW" => find_first_file_w as *const () as usize,
        "CreateDirectoryW" => create_directory_w as *const () as usize,
        "RemoveDirectoryW" => remove_directory_w as *const () as usize,
        "DeleteFileW" => delete_file_w as *const () as usize,
        "MoveFileExW" => move_file_ex_w as *const () as usize,
        "GetDiskFreeSpaceExW" => get_disk_free_space_ex_w as *const () as usize,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_drives_map_as_the_platform_says() {
        set_game_folder(PathBuf::from(r"C:\Game"));
        assert_eq!(map(r"G:\appdata0.rpf"), Some((r"C:\Game\appdata0.rpf".to_owned(), true)));
        assert_eq!(map("g:/a/b.txt"), Some((r"C:\Game\a\b.txt".to_owned(), true)));
        assert!(map(r"T:\log.txt").unwrap().0.ends_with(r"Blackbebe\T\log.txt"));
        assert_eq!(map(r"C:\Windows\x"), None);
        assert_eq!(map("relative.txt"), None);
    }
}
