
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};

const WS_VISIBLE: u32 = 0x1000_0000;
const SW_HIDE: i32 = 0;
const GWL_WNDPROC: i32 = -4;
const WM_QUERYENDSESSION: u32 = 0x0011;
const WM_SYSCOMMAND: u32 = 0x0112;
const SC_CLOSE: usize = 0xF060;

static ORIGINAL_WNDPROC: AtomicIsize = AtomicIsize::new(0);

pub fn shown() -> bool {
    std::env::var_os("BLACKBEBE_WINDOW").is_some_and(|v| v == "1")
}

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExA(ex: u32, class: *const u8, name: *const u8, style: u32, x: i32, y: i32, w: i32, h: i32, parent: *mut c_void, menu: *mut c_void, instance: *mut c_void, param: *mut c_void) -> *mut c_void;
    fn ShowWindow(window: *mut c_void, show: i32) -> i32;
    fn SetForegroundWindow(window: *mut c_void) -> i32;
    fn SystemParametersInfoW(action: u32, param: u32, out: *mut c_void, winini: u32) -> i32;
    fn AdjustWindowRectEx(rect: *mut [i32; 4], style: u32, menu: i32, ex: u32) -> i32;
    fn GetWindowLongPtrA(window: *mut c_void, index: i32) -> isize;
    fn SetWindowLongPtrA(window: *mut c_void, index: i32, value: isize) -> isize;
    fn CallWindowProcA(previous: isize, window: *mut c_void, msg: u32, w: usize, l: isize) -> isize;
}

// The game owns the window class and its WndProc, so closing the window only destroys it:
// the detached render/audio/worker threads keep the process (and its memory) alive.
unsafe extern "system" fn close_wndproc(window: *mut c_void, msg: u32, w: usize, l: isize) -> isize {
    // Only the user's X button (or system shutdown) sends these. The game itself posts
    // plain WM_CLOSE to swap windows during login, which must not kill the process.
    if msg == WM_QUERYENDSESSION || (msg == WM_SYSCOMMAND && (w & 0xFFF0) == SC_CLOSE) {
        eprintln!("Blackbebe: the game window was closed; exiting the process");
        unsafe { windows_sys::Win32::System::Threading::ExitProcess(0) }
    }
    unsafe { CallWindowProcA(ORIGINAL_WNDPROC.load(Relaxed), window, msg, w, l) }
}

fn fit(style: u32, ex: u32, w: i32, h: i32) -> (i32, i32, i32, i32) {
    let mut area = [0i32; 4];
    if unsafe { SystemParametersInfoW(0x30, 0, area.as_mut_ptr() as *mut c_void, 0) } == 0 {
        return (0, 0, w, h);
    }
    let (aw, ah) = (area[2] - area[0], area[3] - area[1]);
    let (mw, mh) = (((aw as f32 * 0.85) as i32).min(1600), ((ah as f32 * 0.85) as i32).min(900));
    let aspect = if w > 0 && h > 0 { w as f32 / h as f32 } else { 16.0 / 9.0 };
    let (mut cw, mut ch) = (mw, (mw as f32 / aspect) as i32);
    if ch > mh {
        ch = mh;
        cw = (mh as f32 * aspect) as i32;
    }
    let mut r = [0, 0, cw, ch];
    unsafe { AdjustWindowRectEx(&mut r, style, 0, ex) };
    let (ww, wh) = (r[2] - r[0], r[3] - r[1]);
    (area[0] + (aw - ww) / 2, area[1] + (ah - wh) / 2, ww, wh)
}

pub unsafe extern "system" fn create_window_ex_a(
    ex: u32,
    class: *const u8,
    _name: *const u8,
    style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    parent: *mut c_void,
    menu: *mut c_void,
    instance: *mut c_void,
    param: *mut c_void,
) -> *mut c_void {
    const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    let top_level = parent.is_null();
    eprintln!("Blackbebe: the game asks for a window of style {style:#x}, extended {ex:#x}");
    let (style, ex) = match (shown(), top_level) {
        (true, true) => (WS_OVERLAPPEDWINDOW | WS_VISIBLE, WS_EX_APPWINDOW),
        (true, false) => (style, ex),
        (false, _) => (style & !WS_VISIBLE, ex),
    };
    let (x, y, w, h) = if shown() && top_level { fit(style, ex, w, h) } else { (x, y, w, h) };
    let hwnd = unsafe { CreateWindowExA(ex, class, c"Blackbebe".as_ptr().cast(), style, x, y, w, h, parent, menu, instance, param) };
    if top_level && !hwnd.is_null() {
        let original = unsafe { GetWindowLongPtrA(hwnd, GWL_WNDPROC) };
        if original != 0 && ORIGINAL_WNDPROC.compare_exchange(0, original, Relaxed, Relaxed).is_ok() {
            unsafe { SetWindowLongPtrA(hwnd, GWL_WNDPROC, close_wndproc as *const () as isize) };
            eprintln!("Blackbebe: closing this window will exit the process");
        }
    }
    bb_d3d12::present::set_window(hwnd as usize);
    eprintln!("Blackbebe: the game's window {hwnd:?} ({w}x{h}, {})", if shown() { "shown" } else { "hidden: BLACKBEBE_WINDOW=1 shows it" });
    hwnd
}

pub unsafe extern "system" fn show_window(window: *mut c_void, show: i32) -> i32 {
    let r = unsafe { ShowWindow(window, if shown() { show } else { SW_HIDE }) };
    if shown() && show != SW_HIDE {
        unsafe { SetForegroundWindow(window) };
    }
    r
}

pub fn redirect(name: &str) -> Option<usize> {
    Some(match name {
        "CreateWindowExA" => create_window_ex_a as *const () as usize,
        "ShowWindow" => show_window as *const () as usize,
        _ => return None,
    })
}
