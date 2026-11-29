
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, S_OK, slots};
use std::ffi::c_void;
use std::sync::OnceLock;

pub const SIZE: usize = 24;
const STATE_AT: usize = 16;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct HeapDesc {
    pub heap_type: u32,
    pub num_descriptors: u32,
    pub flags: u32,
    pub node_mask: u32,
}

pub struct State {
    pub desc: HeapDesc,
    pub base: u64,
    pub bytes: usize,
    pub attributes: u64,
}

pub fn heap_attributes() -> u64 {
    const OBJECT_RESOURCE: u64 = 4;
    const PAGESIZE_64KB: u64 = 1;
    const ALLOCATOR_D3D: u64 = 128;
    const ALIGNMENT_64K: u64 = 0x10;
    const MEMTYPE_GRAPHICS_WRITECOMBINE_GPU_READONLY: u64 = 0x2;
    OBJECT_RESOURCE | (PAGESIZE_64KB << 14) | (ALLOCATOR_D3D << 16) | (ALIGNMENT_64K << 24) | (MEMTYPE_GRAPHICS_WRITECOMBINE_GPU_READONLY << 29) | (1 << 33)
}

pub unsafe fn state(heap: *const Header) -> &'static State {
    unsafe { &*((heap as *const u8).add(STATE_AT) as *const *const State).read() }
}

unsafe fn destroy(this: *mut Header) {
    unsafe {
        let s = Box::from_raw(((this as *const u8).add(STATE_AT) as *const *mut State).read());
        HEAPS.lock().unwrap().retain(|h| h.0 != s.base);
        SHADER_VISIBLE.lock().unwrap().retain(|b| *b != s.base);
        bb_xmem::XMemFree(s.base as *mut c_void, s.attributes);
        drop(s);
        object::free_object(this, SIZE);
    }
}

fn kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "ID3D12DescriptorHeap",
        slots: slots::D3D12_DESCRIPTOR_HEAP,
        iids: vec![slots::IID_D3D12_OBJECT, slots::IID_D3D12_DEVICE_CHILD, slots::IID_D3D12_PAGEABLE, slots::IID_D3D12_DESCRIPTOR_HEAP],
        destroy,
        other: None,
        skip_void: None,
    })
}

unsafe extern "system" fn get_desc(this: *mut Header, out: *mut HeapDesc) {
    unsafe { out.write(state(this).desc) };
}

unsafe extern "system" fn cpu_start(this: *mut Header) -> u64 {
    unsafe { state(this).base }
}

unsafe extern "system" fn gpu_start(this: *mut Header) -> u64 {
    unsafe { state(this).base }
}

fn table() -> *const usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| {
        let mut w = crate::common::object_slots();
        w.extend([
            (7, crate::common::get_device as *const () as usize),
            (8, get_desc as *const () as usize),
            (9, cpu_start as *const () as usize),
            (10, gpu_start as *const () as usize),
        ]);
        object::table(kind(), &w) as usize
    }) as *const usize
}

pub unsafe extern "system" fn create_descriptor_heap(_device: *mut Header, desc: *const HeapDesc, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }).copied() else { return crate::E_INVALIDARG };
    let bytes = (d.num_descriptors.max(1) as usize) * crate::device::descriptor_size(d.heap_type) as usize;
    let attributes = heap_attributes();
    let base = unsafe { bb_xmem::XMemAlloc(bytes, attributes) } as u64;
    crate::trace(format_args!("CreateDescriptorHeap(type {}, {} descriptors, flags {:#x}) -> {base:#x}", d.heap_type, d.num_descriptors, d.flags));
    if base == 0 {
        return 0x8007_000E_u32 as i32;
    }
    let object = object::new_object(table(), SIZE);
    HEAPS.lock().unwrap().push((base, bytes, d.heap_type));
    if d.flags & 1 != 0 {
        SHADER_VISIBLE.lock().unwrap().push(base);
    }
    unsafe { ((object as *mut u8).add(STATE_AT) as *mut *mut State).write(Box::into_raw(Box::new(State { desc: d, base, bytes, attributes }))) };
    unsafe { crate::common::hand_out(object, riid, out) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn heap_attributes_carry_the_d3d_allocator_and_resource_type() {
        let a = super::heap_attributes();
        assert_eq!(a & 0x3FFF, 4, "object type Resource, as the game's hook tests");
        assert_eq!((a >> 16) & 0xFF, 128, "eXALLOCAllocatorId_D3D");
        assert_eq!((a >> 33) & 1, 1, "32-bit address");
    }
}

pub static HEAPS: std::sync::Mutex<Vec<(u64, usize, u32)>> = std::sync::Mutex::new(Vec::new());

pub static SHADER_VISIBLE: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
