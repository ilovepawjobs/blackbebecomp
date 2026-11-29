
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, slots};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_SIGNATURE_DESC, D3D12_INDIRECT_ARGUMENT_DESC, ID3D12CommandSignature};

pub const SIZE: usize = 24;

#[repr(C)]
pub struct SignatureDesc {
    pub byte_stride: u32,
    pub count: u32,
    pub arguments: *const [u32; 4],
    pub node_mask: u32,
}

pub struct State {
    pub byte_stride: u32,
    pub arguments: Vec<[u32; 4]>,
    pub root_signature: *mut Header,
    pub pc: Option<ID3D12CommandSignature>,
}

unsafe impl Send for State {}
unsafe impl Sync for State {}

pub unsafe fn state(sig: *const Header) -> &'static State {
    unsafe { &*((sig as *const u8).add(16) as *const *const State).read() }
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
        name: "ID3D12CommandSignature",
        slots: slots::D3D12_COMMAND_SIGNATURE,
        iids: vec![slots::IID_D3D12_OBJECT, slots::IID_D3D12_DEVICE_CHILD, slots::IID_D3D12_PAGEABLE, slots::IID_D3D12_COMMAND_SIGNATURE],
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

pub unsafe extern "system" fn create_command_signature(device: *mut Header, desc: *const SignatureDesc, root_signature: *mut Header, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }) else { return crate::E_INVALIDARG };
    if d.count == 0 || d.arguments.is_null() || d.byte_stride == 0 || d.byte_stride % 4 != 0 {
        return crate::E_INVALIDARG;
    }
    let arguments: Vec<[u32; 4]> = if d.arguments.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(d.arguments, d.count as usize) }.to_vec() };
    let pc_only = arguments.iter().all(|a| a[0] < 100);
    let pc = if pc_only {
        let pc_desc = D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: d.byte_stride,
            NumArgumentDescs: d.count,
            pArgumentDescs: arguments.as_ptr() as *const D3D12_INDIRECT_ARGUMENT_DESC,
            NodeMask: 0,
        };
        let needs_root = arguments.iter().any(|a| matches!(a[0], 5..=8));
        let rs = if !needs_root || root_signature.is_null() { None } else { Some(unsafe { crate::rootsig::state(root_signature) }.pc.clone()) };
        let mut s: Option<ID3D12CommandSignature> = None;
        let r = unsafe { crate::device::state(device).pc.CreateCommandSignature(&pc_desc, rs.as_ref(), &mut s) };
        if let Err(e) = r {
            crate::warn(format_args!("CreateCommandSignature: the PC refused it: {e}"));
        }
        s
    } else {
        None
    };
    crate::trace(format_args!(
        "CreateCommandSignature(stride {}, arguments {:?}) -> {}",
        d.byte_stride,
        arguments.iter().map(|a| a[0]).collect::<Vec<_>>(),
        if pc.is_some() { "PC signature" } else { "console arguments only" }
    ));
    let object = object::new_object(table(), SIZE);
    let s = State { byte_stride: d.byte_stride, arguments, root_signature, pc };
    unsafe { ((object as *mut u8).add(16) as *mut *mut State).write(Box::into_raw(Box::new(s))) };
    unsafe { crate::common::hand_out(object, riid, out) }
}
