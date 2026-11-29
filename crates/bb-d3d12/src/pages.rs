
use crate::HRESULT;
use std::sync::Mutex;

static POOLS: Mutex<Vec<Option<(u64, u32)>>> = Mutex::new(Vec::new());

pub fn pool(handle: usize) -> Option<(u64, u32)> {
    POOLS.lock().unwrap().get(handle.checked_sub(1)?).copied().flatten()
}

pub fn pool_containing(address: u64) -> Option<(u64, u32)> {
    POOLS.lock().unwrap().iter().flatten().copied().find(|(a, n)| address >= *a && address < a + *n as u64 * 65536)
}

pub unsafe extern "system" fn register_page_pool_x(_device: *mut crate::object::Header, address: u64, pages: u32, handle: *mut usize) -> HRESULT {
    if address % 65536 != 0 || pages == 0 || handle.is_null() {
        return crate::E_INVALIDARG;
    }
    let h = {
        let mut p = POOLS.lock().unwrap();
        p.push(Some((address, pages)));
        p.len()
    };
    crate::trace(format_args!("RegisterPagePoolX({address:#x}, {pages} pages = {} MB) -> {h}", pages as u64 * 64 / 1024));
    unsafe { handle.write(h) };
    0
}

pub unsafe extern "system" fn unregister_page_pool_x(_device: *mut crate::object::Header, handle: usize) -> HRESULT {
    let mut p = POOLS.lock().unwrap();
    match handle.checked_sub(1).and_then(|i| p.get_mut(i)) {
        Some(slot) => {
            *slot = None;
            0
        }
        None => crate::E_INVALIDARG,
    }
}
