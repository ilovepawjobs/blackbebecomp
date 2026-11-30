
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, S_OK, slots};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::{D3D12_VERSIONED_ROOT_SIGNATURE_DESC, D3D12SerializeVersionedRootSignature as pc_serialize, ID3D12RootSignature};
use windows::Win32::Graphics::Direct3D::ID3DBlob;

pub const PC_FLAGS: u32 = 0xFFF;

const BLOB_SIZE: usize = 24;

fn blob_kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind { name: "ID3D10Blob", slots: slots::D3D10_BLOB, iids: vec![slots::IID_D3D10_BLOB], destroy: blob_destroy, other: None, skip_void: None })
}

unsafe fn blob_bytes(blob: *const Header) -> &'static Vec<u8> {
    unsafe { &*((blob as *const u8).add(16) as *const *const Vec<u8>).read() }
}

unsafe fn blob_destroy(this: *mut Header) {
    unsafe {
        drop(Box::from_raw(((this as *const u8).add(16) as *const *mut Vec<u8>).read()));
        object::free_object(this, BLOB_SIZE);
    }
}

unsafe extern "system" fn get_buffer_pointer(this: *mut Header) -> *mut c_void {
    unsafe { blob_bytes(this).as_ptr() as *mut c_void }
}

unsafe extern "system" fn get_buffer_size(this: *mut Header) -> usize {
    unsafe { blob_bytes(this).len() }
}

fn blob_table() -> *const usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| object::table(blob_kind(), &[(3, get_buffer_pointer as *const () as usize), (4, get_buffer_size as *const () as usize)]) as usize) as *const usize
}

pub fn new_blob(bytes: Vec<u8>) -> *mut Header {
    let b = object::new_object(blob_table(), BLOB_SIZE);
    unsafe { ((b as *mut u8).add(16) as *mut *mut Vec<u8>).write(Box::into_raw(Box::new(bytes))) };
    b
}

fn pc_blob_bytes(b: &ID3DBlob) -> Vec<u8> {
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec() }
}

pub unsafe extern "system" fn D3D12SerializeVersionedRootSignature(desc: *const u8, blob: *mut *mut Header, error: *mut *mut Header) -> HRESULT {
    if desc.is_null() || blob.is_null() {
        return crate::E_INVALIDARG;
    }
    let mut copy = [0u8; 48];
    unsafe { std::ptr::copy_nonoverlapping(desc, copy.as_mut_ptr(), 48) };
    let flags = u32::from_le_bytes(copy[40..44].try_into().unwrap());
    copy[40..44].copy_from_slice(&(flags & PC_FLAGS).to_le_bytes());
    let mut out: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let r = unsafe { pc_serialize(copy.as_ptr() as *const D3D12_VERSIONED_ROOT_SIGNATURE_DESC, &mut out, Some(&mut err)) };
    unsafe {
        if !error.is_null() {
            *error = err.as_ref().map(|e| new_blob(pc_blob_bytes(e))).unwrap_or(std::ptr::null_mut());
        }
        match (r, out) {
            (Ok(()), Some(b)) => {
                *blob = new_blob(pc_blob_bytes(&b));
                S_OK
            }
            (r, _) => {
                let message = err.as_ref().map(|e| String::from_utf8_lossy(&pc_blob_bytes(e)).into_owned()).unwrap_or_default();
                crate::trace(format_args!("D3D12SerializeVersionedRootSignature (flags {flags:#x}) failed: {r:?} {message}"));
                *blob = std::ptr::null_mut();
                r.err().map(|e| e.code().0).unwrap_or(crate::E_FAIL)
            }
        }
    }
}

pub const SIZE: usize = 24;

pub struct State {
    pub pc: ID3D12RootSignature,
    pub blob: Vec<u8>,
    pub parsed: OnceLock<Parsed>,
}

pub struct Parsed {
    pub layout: Vec<(u32, u32, u32)>,
    pub heaps: (Option<u32>, Option<u32>),
}

pub unsafe fn state(rs: *const Header) -> &'static State {
    unsafe { &*((rs as *const u8).add(16) as *const *const State).read() }
}

unsafe fn destroy(this: *mut Header) {
    unsafe {
        drop(Box::from_raw(((this as *const u8).add(16) as *const *mut State).read()));
        object::free_object(this, SIZE);
    }
}

fn kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "ID3D12RootSignature",
        slots: slots::D3D12_ROOT_SIGNATURE,
        iids: vec![slots::IID_D3D12_OBJECT, slots::IID_D3D12_DEVICE_CHILD, slots::IID_D3D12_ROOT_SIGNATURE],
        destroy,
        other: None,
        skip_void: None,
    })
}

fn table() -> *const usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| {
        let mut w = crate::common::object_slots();
        w.push((7, crate::common::get_device as *const () as usize));
        object::table(kind(), &w) as usize
    }) as *const usize
}

pub unsafe extern "system" fn create_root_signature(device: *mut Header, _node_mask: u32, blob: *const u8, length: usize, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    if blob.is_null() || length == 0 {
        return crate::E_INVALIDARG;
    }
    let bytes = unsafe { std::slice::from_raw_parts(blob, length) }.to_vec();
    let pc: windows::core::Result<ID3D12RootSignature> = unsafe { crate::device::state(device).pc.CreateRootSignature(0, &bytes) };
    let pc = match pc {
        Ok(r) => r,
        Err(e) => {
            crate::warn(format_args!("CreateRootSignature ({length} bytes) refused by the PC: {e}"));
            return e.code().0;
        }
    };
    let object = object::new_object(table(), SIZE);
    unsafe { ((object as *mut u8).add(16) as *mut *mut State).write(Box::into_raw(Box::new(State { pc, blob: bytes, parsed: OnceLock::new() }))) };
    unsafe { crate::common::hand_out(object, riid, out) }
}
