
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

type HRESULT = i32;
const S_OK: HRESULT = 0;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const GAMEINPUT_E_READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
const KIND_GAMEPAD: u32 = 0x0004_0000;
const STATUS_CONNECTED: u32 = 0x1;
const STATUS_INPUT_ENABLED: u32 = 0x2;
const PRESS_SECONDS: f64 = 0.25;

static REAL_CREATE: AtomicUsize = AtomicUsize::new(0);
static START: OnceLock<Instant> = OnceLock::new();
static SCHEDULE: OnceLock<Vec<(u32, f64)>> = OnceLock::new();
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

fn env_flag(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !matches!(v.to_str(), Some("0" | "false" | "off" | "")))
}

pub fn enabled() -> bool {
    env_flag("BLACKBEBE_PAD") || keys()
}

fn keys() -> bool {
    env_flag("BLACKBEBE_PAD_KEYS")
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(key: i32) -> i16;
    fn GetForegroundWindow() -> *mut c_void;
    fn GetWindowThreadProcessId(window: *mut c_void, process: *mut u32) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
}

fn focused() -> bool {
    let mut process = 0u32;
    unsafe {
        let window = GetForegroundWindow();
        !window.is_null() && GetWindowThreadProcessId(window, &mut process) != 0 && process == GetCurrentProcessId()
    }
}

fn down(key: i32) -> bool {
    unsafe { GetAsyncKeyState(key) as u16 & 0x8000 != 0 }
}

fn keyboard_state() -> (u32, [f32; 6]) {
    if !keys() || !focused() {
        return (0, [0.0; 6]);
    }
    let mut b = 0u32;
    if down(0x09) { b |= 0x1 }
    if down(0x5A) { b |= 0x2 }
    if down(0x0D) || down(0x20) { b |= 0x4 }
    if down(0x1B) || down(0x08) { b |= 0x8 }
    if down(0x58) { b |= 0x10 }
    if down(0x59) { b |= 0x20 }
    if down(0x26) { b |= 0x40 }
    if down(0x28) { b |= 0x80 }
    if down(0x25) { b |= 0x100 }
    if down(0x27) { b |= 0x200 }
    if down(0x51) { b |= 0x400 }
    if down(0x45) { b |= 0x800 }
    let mut axes = [0.0f32; 6];
    if down(0x57) { axes[3] = 1.0 }
    if down(0x53) { axes[3] = -1.0 }
    if down(0x41) { axes[2] = -1.0 }
    if down(0x44) { axes[2] = 1.0 }
    if down(0x10) { axes[0] = 1.0 }
    if down(0x11) { axes[1] = 1.0 }
    (b, axes)
}

fn button(name: &str) -> Option<u32> {
    Some(match name.to_ascii_uppercase().as_str() {
        "MENU" => 0x1,
        "VIEW" => 0x2,
        "A" => 0x4,
        "B" => 0x8,
        "X" => 0x10,
        "Y" => 0x20,
        "UP" => 0x40,
        "DOWN" => 0x80,
        "LEFT" => 0x100,
        "RIGHT" => 0x200,
        "LB" => 0x400,
        "RB" => 0x800,
        _ => return None,
    })
}

pub fn hook(real: usize) -> usize {
    REAL_CREATE.store(real, Relaxed);
    START.get_or_init(Instant::now);
    let text = std::env::var("BLACKBEBE_PAD").unwrap_or_default();
    let schedule: Vec<(u32, f64)> = text
        .split(',')
        .filter_map(|e| {
            let (b, t) = e.trim().split_once('@')?;
            Some((button(b)?, t.trim().parse::<f64>().ok()?))
        })
        .collect();
    eprintln!("Blackbebe: virtual gamepad for this run: {schedule:?} (button bits, seconds), keyboard mapping {}", if keys() { "on" } else { "off" });
    SCHEDULE.get_or_init(|| schedule);
    game_input_create as *const () as usize
}

fn buttons_now() -> u32 {
    let t = START.get().map(|s| s.elapsed().as_secs_f64()).unwrap_or(0.0);
    let scripted = SCHEDULE.get().map(|v| v.iter().filter(|(_, at)| t >= *at && t < at + PRESS_SECONDS).fold(0, |a, (b, _)| a | b)).unwrap_or(0);
    scripted | keyboard_state().0
}

#[repr(C)]
struct Object {
    vtbl: *const usize,
}
unsafe impl Sync for Object {}

const PAD_ID: [u8; 32] = *b"BLACKBEBE-VIRTUAL-GAMEPAD-000001";

fn device_info() -> *const u8 {
    static INFO: OnceLock<[u8; 320]> = OnceLock::new();
    INFO.get_or_init(|| {
        let mut b = [0u8; 320];
        b[0..4].copy_from_slice(&320u32.to_le_bytes());
        b[4..6].copy_from_slice(&0x045Eu16.to_le_bytes());
        b[12..14].copy_from_slice(&0x0001u16.to_le_bytes());
        b[14..16].copy_from_slice(&0x0005u16.to_le_bytes());
        b[32..64].copy_from_slice(&PAD_ID);
        b[64..96].copy_from_slice(&PAD_ID);
        b[96..100].copy_from_slice(&(-1i32).to_le_bytes());
        b[104..108].copy_from_slice(&KIND_GAMEPAD.to_le_bytes());
        b
    })
    .as_ptr()
}

unsafe extern "system" fn ret_zero() -> usize {
    0
}
unsafe extern "system" fn ret_one() -> u32 {
    1
}
unsafe extern "system" fn ret_notimpl() -> HRESULT {
    E_NOTIMPL
}
unsafe extern "system" fn no_interface(_this: *mut c_void, _iid: *const c_void, out: *mut *mut c_void) -> HRESULT {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    E_NOINTERFACE
}
unsafe extern "system" fn dev_info(_this: *mut c_void) -> *const u8 {
    device_info()
}
unsafe extern "system" fn dev_status(_this: *mut c_void) -> u32 {
    STATUS_CONNECTED | STATUS_INPUT_ENABLED
}

static DEV_VTBL: OnceLock<[usize; 22]> = OnceLock::new();
static DEVICE: AtomicUsize = AtomicUsize::new(0);

fn device() -> *mut c_void {
    let t = DEV_VTBL.get_or_init(|| {
        let z = ret_zero as *const () as usize;
        let n = ret_notimpl as *const () as usize;
        [no_interface as *const () as usize, ret_one as *const () as usize, ret_one as *const () as usize, dev_info as *const () as usize, dev_status as *const () as usize, z, n, z, z, n, z, z, z, z, n, n, n, n, n, n, z, z]
    });
    let p = DEVICE.load(Relaxed);
    if p != 0 {
        return p as *mut c_void;
    }
    let obj = Box::leak(Box::new(Object { vtbl: t.as_ptr() })) as *mut Object as usize;
    match DEVICE.compare_exchange(0, obj, Relaxed, Relaxed) {
        Ok(_) => obj as *mut c_void,
        Err(other) => other as *mut c_void,
    }
}

fn is_device(p: *mut c_void) -> bool {
    !p.is_null() && p as usize == DEVICE.load(Relaxed)
}

#[repr(C)]
struct Reading {
    vtbl: *const usize,
    refs: AtomicU32,
    timestamp: u64,
    sequence: u64,
    buttons: u32,
    axes: [f32; 6],
}

static READ_VTBL: OnceLock<[usize; 25]> = OnceLock::new();

fn reading_vtbl() -> *const usize {
    READ_VTBL
        .get_or_init(|| {
            let z = ret_zero as *const () as usize;
            let mut t = [z; 25];
            t[0] = no_interface as *const () as usize;
            t[1] = rd_add_ref as *const () as usize;
            t[2] = rd_release as *const () as usize;
            t[3] = rd_kind as *const () as usize;
            t[4] = rd_sequence as *const () as usize;
            t[5] = rd_timestamp as *const () as usize;
            t[6] = rd_device as *const () as usize;
            t[7] = rd_raw_report as *const () as usize;
            t[22] = rd_gamepad as *const () as usize;
            t
        })
        .as_ptr()
}

fn is_reading(p: *mut c_void) -> bool {
    !p.is_null() && unsafe { *(p as *const *const usize) } == reading_vtbl()
}

fn real_pad_state(wrapper: *mut c_void) -> Option<(u32, [f32; 6])> {
    let mut r: *mut c_void = std::ptr::null_mut();
    if unsafe { real_current(wrapper, KIND_GAMEPAD, std::ptr::null_mut(), &mut r) } != S_OK || r.is_null() {
        return None;
    }
    let mut st = [0u8; 28];
    let obj = r as *mut *const usize;
    let ok = unsafe {
        let ok = std::mem::transmute::<usize, unsafe extern "system" fn(*mut *const usize, *mut u8) -> bool>(slot(obj, 22))(obj, st.as_mut_ptr());
        std::mem::transmute::<usize, unsafe extern "system" fn(*mut *const usize) -> u32>(slot(obj, 2))(obj);
        ok
    };
    if !ok {
        return None;
    }
    let buttons = u32::from_le_bytes(st[0..4].try_into().unwrap());
    let mut axes = [0.0f32; 6];
    for (i, a) in axes.iter_mut().enumerate() {
        *a = f32::from_le_bytes(st[4 + i * 4..8 + i * 4].try_into().unwrap());
    }
    Some((buttons, axes))
}

fn new_reading(wrapper: *mut c_void, timestamp: u64) -> *mut c_void {
    let (mut buttons, mut axes) = (buttons_now(), keyboard_state().1);
    if let Some((b, a)) = real_pad_state(wrapper) {
        buttons |= b;
        for (k, r) in axes.iter_mut().zip(a) {
            if r.abs() > k.abs() {
                *k = r;
            }
        }
    }
    let r = Box::new(Reading { vtbl: reading_vtbl(), refs: AtomicU32::new(1), timestamp, sequence: SEQUENCE.fetch_add(1, Relaxed), buttons, axes });
    Box::into_raw(r) as *mut c_void
}

unsafe extern "system" fn rd_add_ref(this: *mut c_void) -> u32 {
    unsafe { &*(this as *const Reading) }.refs.fetch_add(1, Relaxed) + 1
}
unsafe extern "system" fn rd_release(this: *mut c_void) -> u32 {
    let left = unsafe { &*(this as *const Reading) }.refs.fetch_sub(1, Relaxed) - 1;
    if left == 0 {
        drop(unsafe { Box::from_raw(this as *mut Reading) });
    }
    left
}
unsafe extern "system" fn rd_kind(_this: *mut c_void) -> u32 {
    KIND_GAMEPAD
}
unsafe extern "system" fn rd_sequence(this: *mut c_void, _kind: u32) -> u64 {
    unsafe { &*(this as *const Reading) }.sequence
}
unsafe extern "system" fn rd_timestamp(this: *mut c_void) -> u64 {
    unsafe { &*(this as *const Reading) }.timestamp
}
unsafe extern "system" fn rd_device(_this: *mut c_void, out: *mut *mut c_void) {
    if !out.is_null() {
        unsafe { out.write(device()) };
    }
}
unsafe extern "system" fn rd_raw_report(_this: *mut c_void, out: *mut *mut c_void) -> bool {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    false
}
unsafe extern "system" fn rd_gamepad(this: *mut c_void, state: *mut u8) -> bool {
    if state.is_null() {
        return false;
    }
    unsafe {
        let r = &*(this as *const Reading);
        (state as *mut u32).write_unaligned(r.buttons);
        for (i, value) in r.axes.iter().enumerate() {
            (state.add(4 + i * 4) as *mut f32).write_unaligned(*value);
        }
    }
    true
}

#[repr(C)]
struct Wrapper {
    vtbl: *const usize,
    real: *mut *const usize,
}

fn real(this: *mut c_void) -> *mut *const usize {
    unsafe { (*(this as *const Wrapper)).real }
}
fn slot(obj: *mut *const usize, n: usize) -> usize {
    unsafe { *(*obj).add(n) }
}

macro_rules! fwd {
    ($name:ident, $n:expr, ($($a:ident: $t:ty),*) -> $r:ty) => {
        unsafe extern "system" fn $name(this: *mut c_void $(, $a: $t)*) -> $r {
            let o = real(this);
            unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(*mut *const usize $(, $t)*) -> $r>(slot(o, $n))(o $(, $a)*) }
        }
    };
}

fwd!(gi_qi, 0, (iid: *const c_void, out: *mut *mut c_void) -> HRESULT);
fwd!(gi_add_ref, 1, () -> u32);
fwd!(gi_release, 2, () -> u32);
fwd!(gi_timestamp, 3, () -> u64);
fwd!(real_current, 4, (kind: u32, device: *mut c_void, out: *mut *mut c_void) -> HRESULT);
fwd!(real_next, 5, (r: *mut c_void, kind: u32, device: *mut c_void, out: *mut *mut c_void) -> HRESULT);
fwd!(real_previous, 6, (r: *mut c_void, kind: u32, device: *mut c_void, out: *mut *mut c_void) -> HRESULT);
fwd!(real_temporal, 7, (t: u64, device: *mut c_void, out: *mut *mut c_void) -> HRESULT);
fwd!(gi_reading_cb, 8, (device: *mut c_void, kind: u32, threshold: f32, ctx: *mut c_void, cb: usize, token: *mut u64) -> HRESULT);
fwd!(real_device_cb, 9, (device: *mut c_void, kind: u32, status: u32, enumeration: u32, ctx: *mut c_void, cb: usize, token: *mut u64) -> HRESULT);
fwd!(gi_guide_cb, 10, (device: *mut c_void, ctx: *mut c_void, cb: usize, token: *mut u64) -> HRESULT);
fwd!(gi_layout_cb, 11, (device: *mut c_void, ctx: *mut c_void, cb: usize, token: *mut u64) -> HRESULT);
fwd!(gi_stop_cb, 12, (token: u64) -> ());
fwd!(gi_unregister, 13, (token: u64, timeout: u64) -> bool);
fwd!(gi_dispatcher, 14, (out: *mut *mut c_void) -> HRESULT);
fwd!(gi_aggregate, 15, (kind: u32, out: *mut *mut c_void) -> HRESULT);
fwd!(real_find_id, 16, (id: *const u8, out: *mut *mut c_void) -> HRESULT);
fwd!(gi_find_object, 17, (obj: *mut c_void, out: *mut *mut c_void) -> HRESULT);
fwd!(gi_find_handle, 18, (h: *mut c_void, out: *mut *mut c_void) -> HRESULT);
fwd!(gi_find_string, 19, (s: *const u16, out: *mut *mut c_void) -> HRESULT);
fwd!(gi_oem, 20, (vid: u16, pid: u16, iface: u8, coll: u8) -> HRESULT);
fwd!(gi_focus, 21, (policy: u32) -> ());

unsafe extern "system" fn gi_current(this: *mut c_void, kind: u32, device: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    if is_device(device) || device.is_null() && kind & KIND_GAMEPAD != 0 && (buttons_now() != 0 || keys()) {
        if out.is_null() || kind & KIND_GAMEPAD == 0 {
            return GAMEINPUT_E_READING_NOT_FOUND;
        }
        unsafe { out.write(new_reading(this, gi_timestamp(this))) };
        return S_OK;
    }
    unsafe { real_current(this, kind, device, out) }
}
unsafe extern "system" fn gi_next(this: *mut c_void, r: *mut c_void, kind: u32, device: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    if is_reading(r) || is_device(device) {
        if !out.is_null() {
            unsafe { out.write(std::ptr::null_mut()) };
        }
        return GAMEINPUT_E_READING_NOT_FOUND;
    }
    unsafe { real_next(this, r, kind, device, out) }
}
unsafe extern "system" fn gi_previous(this: *mut c_void, r: *mut c_void, kind: u32, device: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    if is_reading(r) || is_device(device) {
        if !out.is_null() {
            unsafe { out.write(std::ptr::null_mut()) };
        }
        return GAMEINPUT_E_READING_NOT_FOUND;
    }
    unsafe { real_previous(this, r, kind, device, out) }
}
unsafe extern "system" fn gi_temporal(this: *mut c_void, t: u64, device: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    if is_device(device) {
        unsafe { gi_current(this, KIND_GAMEPAD, device, out) }
    } else {
        unsafe { real_temporal(this, t, device, out) }
    }
}
type DeviceCallback = unsafe extern "system" fn(u64, *mut c_void, *mut c_void, u64, u32, u32);
unsafe extern "system" fn gi_device_cb(this: *mut c_void, device: *mut c_void, kind: u32, status: u32, enumeration: u32, ctx: *mut c_void, cb: usize, token: *mut u64) -> HRESULT {
    let hr = unsafe { real_device_cb(this, device, kind, status, enumeration, ctx, cb, token) };
    if hr >= 0 && cb != 0 && device.is_null() && kind & KIND_GAMEPAD != 0 && status & STATUS_CONNECTED != 0 {
        unsafe {
            let t = if token.is_null() { 0 } else { *token };
            std::mem::transmute::<usize, DeviceCallback>(cb)(t, ctx, self::device(), gi_timestamp(this), STATUS_CONNECTED | STATUS_INPUT_ENABLED, 0);
        }
        eprintln!("Blackbebe: the virtual gamepad was announced to the game");
    }
    hr
}
unsafe extern "system" fn gi_find_id(this: *mut c_void, id: *const u8, out: *mut *mut c_void) -> HRESULT {
    if !id.is_null() && unsafe { std::slice::from_raw_parts(id, 32) } == PAD_ID {
        if !out.is_null() {
            unsafe { out.write(device()) };
        }
        return S_OK;
    }
    unsafe { real_find_id(this, id, out) }
}

static GI_VTBL: OnceLock<[usize; 22]> = OnceLock::new();

unsafe extern "system" fn game_input_create(out: *mut *mut c_void) -> HRESULT {
    let create = REAL_CREATE.load(Relaxed);
    if create == 0 || out.is_null() {
        return E_NOTIMPL;
    }
    let mut obj: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(*mut *mut c_void) -> HRESULT>(create)(&mut obj) };
    if hr < 0 || obj.is_null() {
        return hr;
    }
    let t = GI_VTBL.get_or_init(|| {
        [
            gi_qi as *const () as usize,
            gi_add_ref as *const () as usize,
            gi_release as *const () as usize,
            gi_timestamp as *const () as usize,
            gi_current as *const () as usize,
            gi_next as *const () as usize,
            gi_previous as *const () as usize,
            gi_temporal as *const () as usize,
            gi_reading_cb as *const () as usize,
            gi_device_cb as *const () as usize,
            gi_guide_cb as *const () as usize,
            gi_layout_cb as *const () as usize,
            gi_stop_cb as *const () as usize,
            gi_unregister as *const () as usize,
            gi_dispatcher as *const () as usize,
            gi_aggregate as *const () as usize,
            gi_find_id as *const () as usize,
            gi_find_object as *const () as usize,
            gi_find_handle as *const () as usize,
            gi_find_string as *const () as usize,
            gi_oem as *const () as usize,
            gi_focus as *const () as usize,
        ]
    });
    let w = Box::leak(Box::new(Wrapper { vtbl: t.as_ptr(), real: obj as *mut *const usize }));
    unsafe { out.write(w as *mut Wrapper as *mut c_void) };
    S_OK
}
