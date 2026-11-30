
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

pub const DRAW: u32 = 0;
pub const DRAW_INDEXED: u32 = 1;
pub const DISPATCH: u32 = 2;
pub const DISPATCH_MESH: u32 = 10;
pub const PADDING: u32 = 100;
pub const DISPATCHX: u32 = 104;
pub const DISPATCH_SINGLE: u32 = 105;
pub const FLAG_USE_THREAD_DIMENSIONS: u32 = 0x20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndirectKind {
    Dispatch,
    Draw,
    DrawIndexed,
    Mesh,
}

impl IndirectKind {
    pub fn arg_bytes(self) -> u32 {
        match self {
            IndirectKind::Dispatch | IndirectKind::Mesh => 12,
            IndirectKind::Draw => 16,
            IndirectKind::DrawIndexed => 20,
        }
    }

    pub fn pc_type(self) -> u32 {
        match self {
            IndirectKind::Draw => DRAW,
            IndirectKind::DrawIndexed => DRAW_INDEXED,
            IndirectKind::Dispatch => DISPATCH,
            IndirectKind::Mesh => DISPATCH_MESH,
        }
    }
}

pub fn indirect_kind(byte_stride: u32, arguments: &[[u32; 4]]) -> Result<IndirectKind, String> {
    let mut lead = 0u32;
    let mut found: Option<(IndirectKind, u32)> = None;
    for a in arguments {
        let kind = match a[0] {
            PADDING => {
                if found.is_none() {
                    lead = lead.checked_add(a[1]).ok_or("padding past 4 GB")?;
                }
                continue;
            }
            DISPATCH => IndirectKind::Dispatch,
            DISPATCH_SINGLE if a[1] & FLAG_USE_THREAD_DIMENSIONS != 0 => {
                return Err(format!("a DISPATCH_SINGLE signature with flags {:#x} counts threads (USE_THREAD_DIMENSIONS): not written yet", a[1]));
            }
            DISPATCH_SINGLE => IndirectKind::Dispatch,
            DRAW => IndirectKind::Draw,
            DRAW_INDEXED => IndirectKind::DrawIndexed,
            DISPATCH_MESH => IndirectKind::Mesh,
            other => return Err(format!("indirect argument type {other} is not written yet")),
        };
        if found.is_some() {
            return Err("a signature of more than one draw or dispatch".into());
        }
        found = Some((kind, lead));
    }
    let (kind, lead) = found.ok_or("a signature with no draw or dispatch")?;
    if lead != 0 {
        return Err(format!("{lead} bytes of padding before the arguments: not written yet"));
    }
    if byte_stride % 4 != 0 || byte_stride < kind.arg_bytes() {
        return Err(format!("a stride of {byte_stride} bytes for {kind:?} arguments of {} bytes", kind.arg_bytes()));
    }
    Ok(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_titles_signatures() {
        assert_eq!(indirect_kind(12, &[[DISPATCH, 0, 0, 0]]), Ok(IndirectKind::Dispatch));
        assert_eq!(indirect_kind(12, &[[DISPATCH_SINGLE, 0, 0, 0]]), Ok(IndirectKind::Dispatch));
        assert_eq!(indirect_kind(12, &[[DISPATCH_MESH, 0, 0, 0]]), Ok(IndirectKind::Mesh));
        assert_eq!(indirect_kind(16, &[[DRAW, 0, 0, 0]]), Ok(IndirectKind::Draw));
        assert_eq!(indirect_kind(20, &[[DRAW_INDEXED, 0, 0, 0]]), Ok(IndirectKind::DrawIndexed));
    }

    #[test]
    fn dispatch_single_flags() {
        assert_eq!(indirect_kind(12, &[[DISPATCH_SINGLE, 0x8040, 0, 0]]), Ok(IndirectKind::Dispatch));
        assert!(indirect_kind(12, &[[DISPATCH_SINGLE, 0x20, 0, 0]]).unwrap_err().contains("USE_THREAD_DIMENSIONS"));
        assert!(indirect_kind(12, &[[DISPATCH_SINGLE, 0x8020, 0, 0]]).is_err());
    }

    #[test]
    fn strides_and_padding() {
        assert_eq!(indirect_kind(32, &[[DISPATCH, 0, 0, 0]]), Ok(IndirectKind::Dispatch));
        assert_eq!(indirect_kind(16, &[[DISPATCH, 0, 0, 0], [PADDING, 4, 0, 0]]), Ok(IndirectKind::Dispatch));
        assert!(indirect_kind(8, &[[DISPATCH, 0, 0, 0]]).is_err());
        assert!(indirect_kind(16, &[[DRAW_INDEXED, 0, 0, 0]]).is_err());
        assert!(indirect_kind(14, &[[DISPATCH, 0, 0, 0]]).is_err());
        assert!(indirect_kind(16, &[[PADDING, 4, 0, 0], [DISPATCH, 0, 0, 0]]).is_err());
    }

    #[test]
    fn refused_signatures() {
        assert!(indirect_kind(12, &[]).is_err());
        assert!(indirect_kind(16, &[[DISPATCHX, 0, 0, 0]]).is_err());
        assert!(indirect_kind(16, &[[5, 0, 0, 1], [DISPATCH, 0, 0, 0]]).is_err());
        assert!(indirect_kind(32, &[[DISPATCH, 0, 0, 0], [DRAW, 0, 0, 0]]).is_err());
        assert!(indirect_kind(16, &[[103, 0, 0, 0], [DISPATCH, 0, 0, 0]]).is_err());
        assert!(indirect_kind(16, &[[102, 0, 0, 0], [DRAW, 0, 0, 0]]).is_err());
    }
}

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
        "CreateCommandSignature(stride {}, arguments {:?}) -> {}; ExecuteIndirect: {}",
        d.byte_stride,
        arguments.iter().map(|a| if a[0] == DISPATCH_SINGLE { format!("{} flags {:#x}", a[0], a[1]) } else { a[0].to_string() }).collect::<Vec<_>>(),
        if pc.is_some() { "PC signature" } else { "console arguments only" },
        match indirect_kind(d.byte_stride, &arguments) {
            Ok(k) => format!("{k:?}"),
            Err(e) => e,
        }
    ));
    let object = object::new_object(table(), SIZE);
    let s = State { byte_stride: d.byte_stride, arguments, root_signature, pc };
    unsafe { ((object as *mut u8).add(16) as *mut *mut State).write(Box::into_raw(Box::new(s))) };
    unsafe { crate::common::hand_out(object, riid, out) }
}
