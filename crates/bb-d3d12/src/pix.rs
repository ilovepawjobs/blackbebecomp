
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

type CaptureNextFrame = unsafe extern "system" fn(file: *const u16, frames: u32) -> i32;

static CAPTURE: OnceLock<Option<CaptureNextFrame>> = OnceLock::new();
static DONE: AtomicU64 = AtomicU64::new(0);

fn wide(s: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn find() -> Option<std::path::PathBuf> {
    let v = std::env::var_os("BLACKBEBE_PIX")?;
    if v != "1" {
        return Some(std::path::PathBuf::from(v));
    }
    let root = std::path::PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into())).join("Microsoft PIX");
    let mut versions: Vec<_> = std::fs::read_dir(root).ok()?.flatten().map(|e| e.path().join("WinPixGpuCapturer.dll")).filter(|p| p.exists()).collect();
    versions.sort();
    versions.pop()
}

pub fn load() {
    CAPTURE.get_or_init(|| {
        let path = find()?;
        let w = wide(&path);
        unsafe {
            let module = windows_sys::Win32::System::LibraryLoader::LoadLibraryW(w.as_ptr());
            if module.is_null() {
                crate::warn(format_args!("PIX: {} did not load (error {}): no captures this run", path.display(), windows_sys::Win32::Foundation::GetLastError()));
                return None;
            }
            let f = windows_sys::Win32::System::LibraryLoader::GetProcAddress(module, c"CaptureNextFrame".as_ptr().cast());
            crate::warn(format_args!("PIX: {} loaded before the PC device; CaptureNextFrame {}", path.display(), if f.is_some() { "found" } else { "NOT found" }));
            f.map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, CaptureNextFrame>(f))
        }
    });
}

pub fn on() -> bool {
    matches!(CAPTURE.get(), Some(Some(_)))
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
}

fn key_capture(n: u64, capture: CaptureNextFrame) {
    static WAS_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static TAKEN: AtomicU64 = AtomicU64::new(0);
    let down = unsafe { GetAsyncKeyState(0x78) } as u16 & 0x8000 != 0;
    if !down || WAS_DOWN.swap(down, Relaxed) {
        if !down {
            WAS_DOWN.store(false, Relaxed);
        }
        return;
    }
    if TAKEN.fetch_add(1, Relaxed) >= 4 {
        return;
    }
    let dir = std::env::var_os("BLACKBEBE_RUNS_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Blackbebe").join("runs"));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join(format!("key-frame-{}.wpix", n + 2));
    let w = wide(&file);
    let hr = unsafe { capture(w.as_ptr(), 1) };
    crate::warn(format_args!("PIX: F9 pressed: capture of the frame after {} -> {}: result {hr:#x}", n + 1, file.display()));
}

pub fn presented(n: u64, scene_start: u64) {
    let Some(Some(capture)) = CAPTURE.get() else { return };
    key_capture(n, *capture);
    if scene_start == 0 {
        return;
    }
    static AT: OnceLock<Vec<u64>> = OnceLock::new();
    let at = AT.get_or_init(|| std::env::var("BLACKBEBE_PIX_AT").unwrap_or_else(|_| "150".into()).split(',').filter_map(|v| v.trim().parse().ok()).collect());
    let since = (n + 1).saturating_sub(scene_start);
    if !at.contains(&since) || DONE.load(Relaxed) >= at.len() as u64 {
        return;
    }
    DONE.fetch_add(1, Relaxed);
    let dir = std::env::var_os("BLACKBEBE_RUNS_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Blackbebe").join("runs"));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join(format!("frame-{}.wpix", n + 2));
    let w = wide(&file);
    let hr = unsafe { capture(w.as_ptr(), 1) };
    crate::warn(format_args!("PIX: capture of the frame after {} asked for ({} frames into the scene) -> {}: result {hr:#x}", n + 1, since, file.display()));
}
