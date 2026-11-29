
use crate::object::Header;
use crate::{Guid, HRESULT, S_OK};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;

static DATA: Mutex<Option<HashMap<(usize, [u8; 16]), Vec<u8>>>> = Mutex::new(None);
static NAMES: Mutex<Option<HashMap<usize, String>>> = Mutex::new(None);

const NOT_FOUND: HRESULT = 0x887A_0002_u32 as i32;
const MORE_DATA: HRESULT = 0x887A_0003_u32 as i32;

fn key(guid: &Guid) -> [u8; 16] {
    unsafe { std::mem::transmute_copy(guid) }
}

pub unsafe extern "system" fn get_private_data(this: *mut Header, guid: *const Guid, size: *mut u32, data: *mut c_void) -> HRESULT {
    unsafe {
        let d = DATA.lock().unwrap();
        let Some(v) = d.as_ref().and_then(|m| m.get(&(this as usize, key(&*guid)))) else {
            *size = 0;
            return NOT_FOUND;
        };
        if data.is_null() {
            *size = v.len() as u32;
            return S_OK;
        }
        if (*size as usize) < v.len() {
            *size = v.len() as u32;
            return MORE_DATA;
        }
        std::ptr::copy_nonoverlapping(v.as_ptr(), data.cast(), v.len());
        *size = v.len() as u32;
        S_OK
    }
}

pub unsafe extern "system" fn set_private_data(this: *mut Header, guid: *const Guid, size: u32, data: *const c_void) -> HRESULT {
    unsafe {
        let mut d = DATA.lock().unwrap();
        let m = d.get_or_insert_with(HashMap::new);
        let k = (this as usize, key(&*guid));
        if data.is_null() {
            m.remove(&k);
        } else {
            m.insert(k, std::slice::from_raw_parts(data.cast::<u8>(), size as usize).to_vec());
        }
    }
    S_OK
}

pub unsafe extern "system" fn set_private_data_interface(this: *mut Header, guid: *const Guid, data: *mut c_void) -> HRESULT {
    let p = data as usize;
    unsafe { set_private_data(this, guid, 8, (&p as *const usize).cast()) }
}

pub unsafe extern "system" fn set_name(this: *mut Header, name: *const u16) -> HRESULT {
    if name.is_null() {
        return S_OK;
    }
    let mut n = 0;
    let s = unsafe {
        while *name.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(name, n))
    };
    NAMES.lock().unwrap().get_or_insert_with(HashMap::new).insert(this as usize, s);
    S_OK
}

pub fn name_of(object: *const Header) -> Option<String> {
    NAMES.lock().unwrap().as_ref().and_then(|m| m.get(&(object as usize)).cloned())
}

pub fn object_slots() -> Vec<(usize, usize)> {
    vec![
        (3, get_private_data as *const () as usize),
        (4, set_private_data as *const () as usize),
        (5, set_private_data_interface as *const () as usize),
        (6, set_name as *const () as usize),
    ]
}

pub unsafe extern "system" fn get_device(_this: *mut Header, riid: *const Guid, out: *mut *mut c_void) {
    match crate::device::device() {
        Some(d) => unsafe {
            hand_out_ref(d, riid, out);
        },
        None => {
            if !out.is_null() {
                unsafe { *out = std::ptr::null_mut() };
            }
        }
    }
}

pub unsafe fn hand_out_ref(object: *mut Header, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        let qi: unsafe extern "system" fn(*mut Header, *const Guid, *mut *mut c_void) -> HRESULT = std::mem::transmute(*(*object).table);
        qi(object, riid, out)
    }
}

pub unsafe fn hand_out(object: *mut Header, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let mut tmp: *mut c_void = std::ptr::null_mut();
    let target = if out.is_null() { &mut tmp as *mut *mut c_void } else { out };
    unsafe {
        let hr = hand_out_ref(object, riid, target);
        let rel: unsafe extern "system" fn(*mut Header) -> u32 = std::mem::transmute(*(*object).table.add(2));
        if out.is_null() && hr == S_OK {
            rel(object);
        }
        rel(object);
        hr
    }
}
