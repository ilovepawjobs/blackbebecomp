
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, S_OK, slots};
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12Fence};

pub const SIZE: usize = 24;
const STATE_AT: usize = 16;

pub struct State {
    pub pc: ID3D12Fence,
    pub flags: u32,
    pub cell: *mut u64,
}

unsafe impl Send for State {}
unsafe impl Sync for State {}

pub unsafe fn state(fence: *const Header) -> &'static State {
    unsafe { &*((fence as *const u8).add(STATE_AT) as *const *const State).read() }
}

pub fn pc_of(fence: *const Header) -> Option<&'static ID3D12Fence> {
    if fence.is_null() || object::kind_of(fence).map(|k| k.name) != Some("ID3D12Fence") {
        return None;
    }
    Some(unsafe { &state(fence).pc })
}

unsafe fn destroy(this: *mut Header) {
    unsafe {
        drop(Box::from_raw(((this as *const u8).add(STATE_AT) as *const *mut State).read()));
        object::free_object(this, SIZE);
    }
}

fn kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "ID3D12Fence",
        slots: slots::D3D12_FENCE1,
        iids: vec![slots::IID_D3D12_OBJECT, slots::IID_D3D12_DEVICE_CHILD, slots::IID_D3D12_PAGEABLE, slots::IID_D3D12_FENCE, slots::IID_D3D12_FENCE1],
        destroy,
        other: None,
        skip_void: None,
    })
}

fn publish(s: &State, value: u64) {
    unsafe { s.cell.write_volatile(value) };
}

unsafe extern "system" fn get_completed_value(this: *mut Header) -> u64 {
    let s = unsafe { state(this) };
    let v = unsafe { s.pc.GetCompletedValue() };
    publish(s, v);
    v
}

unsafe extern "system" fn set_event_on_completion(this: *mut Header, value: u64, event: *mut c_void) -> HRESULT {
    unsafe { state(this).pc.SetEventOnCompletion(value, HANDLE(event)) }.map(|_| S_OK).unwrap_or_else(|e| e.code().0)
}

unsafe extern "system" fn signal(this: *mut Header, value: u64) -> HRESULT {
    let s = unsafe { state(this) };
    let r = unsafe { s.pc.Signal(value) };
    publish(s, value);
    r.map(|_| S_OK).unwrap_or_else(|e| e.code().0)
}

unsafe extern "system" fn get_creation_flags(this: *mut Header) -> u32 {
    unsafe { state(this).flags }
}

static ADDRESS_REPORTED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn get_gpu_address_x(this: *mut Header) -> u64 {
    if !ADDRESS_REPORTED.swap(true, Relaxed) {
        crate::trace(format_args!("GetGpuAddressX: the game uses a fence's memory address (kept by CPU-side updates)"));
    }
    unsafe { state(this).cell as u64 }
}

fn table() -> *const usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| {
        let mut written = crate::common::object_slots();
        written.extend([
            (7, crate::common::get_device as *const () as usize),
            (8, get_completed_value as *const () as usize),
            (9, set_event_on_completion as *const () as usize),
            (10, signal as *const () as usize),
            (11, get_creation_flags as *const () as usize),
            (12, get_gpu_address_x as *const () as usize),
        ]);
        object::table(kind(), &written) as usize
    }) as *const usize
}

static BLOCKS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

pub fn cell_index(address: u64) -> Option<usize> {
    let blocks = BLOCKS.lock().unwrap();
    blocks.iter().enumerate().find_map(|(k, &b)| {
        let a = address as usize;
        (a >= b && a < b + 64 * 1024).then(|| k * 8192 + (a - b) / 8)
    })
}

fn new_cell(initial: u64) -> *mut u64 {
    static BLOCK: std::sync::Mutex<(usize, usize)> = std::sync::Mutex::new((0, 0));
    let mut b = BLOCK.lock().unwrap();
    if b.0 == 0 || b.1 + 8 > 64 * 1024 {
        let p = unsafe {
            bb_xmem::XMemVirtualAlloc(
                std::ptr::null_mut(),
                64 * 1024,
                windows_sys::Win32::System::Memory::MEM_RESERVE | windows_sys::Win32::System::Memory::MEM_COMMIT | bb_xmem::MEM_64K_PAGES,
                bb_xmem::XMEM_GRAPHICS,
                windows_sys::Win32::System::Memory::PAGE_READWRITE | bb_xmem::PAGE_GRAPHICS_READWRITE,
            )
        } as usize;
        *b = (p, 0);
        BLOCKS.lock().unwrap().push(p);
    }
    let cell = (b.0 + b.1) as *mut u64;
    b.1 += 8;
    unsafe { cell.write(initial) };
    cell
}

pub unsafe extern "system" fn create_fence(device: *mut Header, initial: u64, flags: u32, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let pc: windows::core::Result<ID3D12Fence> = unsafe { crate::device::state(device).pc.CreateFence(initial, D3D12_FENCE_FLAG_NONE) };
    let pc = match pc {
        Ok(f) => f,
        Err(e) => return e.code().0,
    };
    let object = object::new_object(table(), SIZE);
    let s = State { pc, flags, cell: new_cell(initial) };
    unsafe { ((object as *mut u8).add(STATE_AT) as *mut *mut State).write(Box::into_raw(Box::new(s))) };
    unsafe { crate::common::hand_out(object, riid, out) }
}

pub fn signal_from_dstorage(fence: *mut c_void, value: u64) {
    let f = fence as *mut Header;
    if pc_of(f).is_some() {
        unsafe { signal(f, value) };
    }
}

pub unsafe extern "system" fn queue_signal(queue: *mut Header, fence: *mut Header, value: u64) -> HRESULT {
    if pc_of(fence).is_none() {
        return crate::E_INVALIDARG;
    }
    unsafe { crate::queue::state(queue) }.worker.send(crate::sched::Work::Signal(fence as usize, value));
    S_OK
}

pub unsafe extern "system" fn queue_wait(queue: *mut Header, fence: *mut Header, value: u64) -> HRESULT {
    let Some(f) = pc_of(fence) else { return crate::E_INVALIDARG };
    unsafe { crate::queue::state(queue) }.worker.send(crate::sched::Work::WaitFence(f.clone(), value));
    S_OK
}

pub fn complete(fence: *mut Header, value: u64) {
    if pc_of(fence).is_none() {
        return;
    }
    let s = unsafe { state(fence) };
    publish(s, value);
    let _ = unsafe { s.pc.Signal(value) };
}
