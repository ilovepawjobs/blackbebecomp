
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, S_OK, slots};
use std::ffi::c_void;
use std::sync::OnceLock;

pub const NOT_FOUND: HRESULT = 0x887A_0002_u32 as i32;

struct Ptr(*mut Header);
unsafe impl Send for Ptr {}
unsafe impl Sync for Ptr {}

unsafe fn keep(_: *mut Header) {
}

fn dxgi_slots() -> Vec<(usize, usize)> {
    vec![
        (3, crate::common::set_private_data as *const () as usize),
        (4, crate::common::set_private_data_interface as *const () as usize),
        (5, crate::common::get_private_data as *const () as usize),
    ]
}

fn slot(table: &[&str], name: &str) -> usize {
    table.iter().position(|s| *s == name).unwrap_or_else(|| panic!("no DXGI slot {name}"))
}

fn device_kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "IDXGIDevice",
        slots: slots::DXGI_DEVICE2,
        iids: vec![slots::IID_DXGI_OBJECT, slots::IID_DXGI_DEVICE, slots::IID_DXGI_DEVICE1, slots::IID_DXGI_DEVICE2],
        destroy: keep,
        other: Some(|iid| crate::device::device().filter(|_| *iid != slots::IID_DXGI_ADAPTER)),
        skip_void: None,
    })
}

static MAX_LATENCY: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(3);

unsafe extern "system" fn device_get_adapter(_: *mut Header, out: *mut *mut Header) -> HRESULT {
    let a = adapter();
    unsafe {
        (*a).refs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *out = a;
    }
    S_OK
}

unsafe extern "system" fn device_get_parent(this: *mut Header, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let _ = this;
    unsafe { crate::common::hand_out_ref(adapter(), riid, out) }
}

unsafe extern "system" fn set_maximum_frame_latency(_: *mut Header, latency: u32) -> HRESULT {
    MAX_LATENCY.store(latency, std::sync::atomic::Ordering::Relaxed);
    S_OK
}

unsafe extern "system" fn get_maximum_frame_latency(_: *mut Header, out: *mut u32) -> HRESULT {
    unsafe { out.write(MAX_LATENCY.load(std::sync::atomic::Ordering::Relaxed)) };
    S_OK
}

fn dxgi_device() -> *mut Header {
    static D: OnceLock<Ptr> = OnceLock::new();
    D.get_or_init(|| {
        let t = slots::DXGI_DEVICE2;
        let mut w = dxgi_slots();
        w.extend([
            (slot(t, "GetParent"), device_get_parent as *const () as usize),
            (slot(t, "GetAdapter"), device_get_adapter as *const () as usize),
            (slot(t, "SetMaximumFrameLatency"), set_maximum_frame_latency as *const () as usize),
            (slot(t, "GetMaximumFrameLatency"), get_maximum_frame_latency as *const () as usize),
        ]);
        Ptr(object::new_object(object::table(device_kind(), &w), 16))
    })
    .0
}

pub fn for_device(iid: &Guid) -> Option<*mut Header> {
    [slots::IID_DXGI_OBJECT, slots::IID_DXGI_DEVICE, slots::IID_DXGI_DEVICE1, slots::IID_DXGI_DEVICE2].contains(iid).then(dxgi_device)
}

fn adapter_kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "IDXGIAdapter",
        slots: slots::DXGI_ADAPTER2,
        iids: vec![slots::IID_DXGI_OBJECT, slots::IID_DXGI_ADAPTER, slots::IID_DXGI_ADAPTER1, slots::IID_DXGI_ADAPTER2],
        destroy: keep,
        other: None,
        skip_void: None,
    })
}

unsafe extern "system" fn enum_outputs(_: *mut Header, index: u32, out: *mut *mut Header) -> HRESULT {
    crate::trace(format_args!("IDXGIAdapter::EnumOutputs({index})"));
    if index != 0 {
        unsafe { *out = std::ptr::null_mut() };
        return NOT_FOUND;
    }
    let o = output();
    unsafe {
        (*o).refs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *out = o;
    }
    S_OK
}

fn adapter() -> *mut Header {
    static A: OnceLock<Ptr> = OnceLock::new();
    A.get_or_init(|| {
        let t = slots::DXGI_ADAPTER2;
        let mut w = dxgi_slots();
        w.push((slot(t, "EnumOutputs"), enum_outputs as *const () as usize));
        Ptr(object::new_object(object::table(adapter_kind(), &w), 16))
    })
    .0
}

fn output_kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind { name: "IDXGIOutput", slots: slots::DXGI_OUTPUT, iids: vec![slots::IID_DXGI_OBJECT, slots::IID_DXGI_OUTPUT], destroy: keep, other: None, skip_void: None })
}

unsafe extern "system" fn output_get_parent(_: *mut Header, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    unsafe { crate::common::hand_out_ref(adapter(), riid, out) }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ModeDesc {
    pub width: u32,
    pub height: u32,
    pub refresh_numerator: u32,
    pub refresh_denominator: u32,
    pub format: u32,
    pub scanline_ordering: u32,
    pub scaling: u32,
    pub flags: u32,
}

pub fn modes(format: u32) -> Vec<ModeDesc> {
    vec![ModeDesc { width: 3840, height: 2160, refresh_numerator: 60, refresh_denominator: 1, format, scanline_ordering: 1, scaling: 0, flags: 0 }]
}

unsafe extern "system" fn get_display_mode_list_x(_: *mut Header, format: u32, _flags: u32, count: *mut u32, out: *mut ModeDesc) -> HRESULT {
    if count.is_null() {
        return crate::E_INVALIDARG;
    }
    let m = modes(format);
    unsafe {
        if out.is_null() {
            *count = m.len() as u32;
            return S_OK;
        }
        let n = (*count as usize).min(m.len());
        std::ptr::copy_nonoverlapping(m.as_ptr(), out, n);
        *count = n as u32;
    }
    crate::trace(format_args!("GetDisplayModeListX(format {format}) -> {:?}", m));
    S_OK
}

fn output() -> *mut Header {
    static O: OnceLock<Ptr> = OnceLock::new();
    O.get_or_init(|| {
        let t = slots::DXGI_OUTPUT;
        let mut w = dxgi_slots();
        w.push((slot(t, "GetParent"), output_get_parent as *const () as usize));
        w.push((slot(t, "GetDisplayModeListX"), get_display_mode_list_x as *const () as usize));
        Ptr(object::new_object(object::table(output_kind(), &w), 16))
    })
    .0
}
