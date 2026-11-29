
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, S_OK, slots};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::ID3D12CommandAllocator;

pub const SIZE: usize = 24;
const STATE_AT: usize = 16;

pub struct State {
    pub list_type: u32,
    pub pc: ID3D12CommandAllocator,
    pub callback: std::sync::Mutex<(usize, u64)>,
    pub arena: std::sync::Mutex<Arena>,
}

#[derive(Default)]
pub struct Arena {
    chunks: Vec<(usize, usize)>,
    current: usize,
    used: usize,
}

const CHUNK: usize = 1 << 20;

impl Arena {
    pub fn alloc(&mut self, size: usize, align: usize) -> Option<usize> {
        let align = align.max(16);
        if !align.is_power_of_two() {
            return None;
        }
        loop {
            if let Some(&(base, len)) = self.chunks.get(self.current) {
                let at = (base + self.used).next_multiple_of(align);
                if at + size <= base + len {
                    self.used = at + size - base;
                    return Some(at);
                }
                if self.current + 1 < self.chunks.len() {
                    self.current += 1;
                    self.used = 0;
                    continue;
                }
            }
            let len = (size + align).next_multiple_of(CHUNK);
            let p = unsafe { windows_sys::Win32::System::Memory::VirtualAlloc(std::ptr::null(), len, windows_sys::Win32::System::Memory::MEM_COMMIT | windows_sys::Win32::System::Memory::MEM_RESERVE, windows_sys::Win32::System::Memory::PAGE_READWRITE) } as usize;
            if p == 0 {
                return None;
            }
            self.chunks.push((p, len));
            self.current = self.chunks.len() - 1;
            self.used = 0;
        }
    }

    fn reset(&mut self) {
        self.current = 0;
        self.used = 0;
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        for (p, _) in self.chunks.drain(..) {
            unsafe { windows_sys::Win32::System::Memory::VirtualFree(p as *mut c_void, 0, windows_sys::Win32::System::Memory::MEM_RELEASE) };
        }
    }
}

pub unsafe fn state(allocator: *const Header) -> &'static State {
    unsafe { &*((allocator as *const u8).add(STATE_AT) as *const *const State).read() }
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
        name: "ID3D12CommandAllocator",
        slots: slots::D3D12_COMMAND_ALLOCATOR,
        iids: vec![slots::IID_D3D12_OBJECT, slots::IID_D3D12_DEVICE_CHILD, slots::IID_D3D12_PAGEABLE, slots::IID_D3D12_COMMAND_ALLOCATOR],
        destroy,
        other: None,
        skip_void: None,
    })
}

unsafe extern "system" fn reset(this: *mut Header) -> HRESULT {
    let r = unsafe { state(this).pc.Reset() };
    if r.is_ok() {
        unsafe { state(this) }.arena.lock().unwrap().reset();
    }
    if let Err(e) = &r {
        let n = RESET_REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n < 5 || n.is_power_of_two() {
            crate::warn(format_args!("a command allocator reset was refused (refusal {}): {e}", n + 1));
        }
    }
    r.map(|_| S_OK).unwrap_or_else(|e| e.code().0)
}

unsafe extern "system" fn set_allocator_callback_x(this: *mut Header, callback: usize, context: u64) {
    *unsafe { state(this) }.callback.lock().unwrap() = (callback, context);
}

fn table() -> *const usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| {
        let mut written = crate::common::object_slots();
        written.extend([
            (7, crate::common::get_device as *const () as usize),
            (8, reset as *const () as usize),
            (9, set_allocator_callback_x as *const () as usize),
        ]);
        object::table(kind(), &written) as usize
    }) as *const usize
}

pub unsafe extern "system" fn create_command_allocator(device: *mut Header, list_type: u32, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let pc: windows::core::Result<ID3D12CommandAllocator> = unsafe { crate::device::state(device).pc.CreateCommandAllocator(crate::queue::pc_type(list_type)) };
    let pc = match pc {
        Ok(a) => a,
        Err(e) => {
            crate::trace(format_args!("CreateCommandAllocator(type {list_type}) failed: {e}"));
            return e.code().0;
        }
    };
    let object = object::new_object(table(), SIZE);
    let s = State { list_type, pc, callback: std::sync::Mutex::new((0, 0)), arena: Default::default() };
    unsafe { ((object as *mut u8).add(STATE_AT) as *mut *mut State).write(Box::into_raw(Box::new(s))) };
    unsafe { crate::common::hand_out(object, riid, out) }
}

pub static RESET_REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
mod tests {
    #[test]
    fn arena_aligns_grows_and_reuses_after_reset() {
        let mut a = super::Arena::default();
        let p = a.alloc(100, 256).unwrap();
        assert_eq!(p % 256, 0);
        let q = a.alloc(100, 16).unwrap();
        assert!(q >= p + 100 && q % 16 == 0);
        let big = a.alloc(3 << 20, 4096).unwrap();
        assert_eq!(big % 4096, 0);
        unsafe { std::ptr::write_bytes(big as *mut u8, 0xAB, 3 << 20) };
        a.reset();
        assert_eq!(a.alloc(100, 256).unwrap(), p, "the first chunk is reused after a reset");
    }
}
