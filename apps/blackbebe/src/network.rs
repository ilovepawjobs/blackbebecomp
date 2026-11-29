
use std::ffi::c_void;

const AF_INET: u16 = 2;
const AF_INET6: u16 = 23;

#[link(name = "ws2_32")]
unsafe extern "system" {
    #[link_name = "bind"]
    fn ws_bind(socket: usize, name: *const u8, len: i32) -> i32;
}

unsafe extern "system" fn bind(socket: usize, name: *const u8, len: i32) -> i32 {
    if name.is_null() || len < 2 {
        return unsafe { ws_bind(socket, name, len) };
    }
    let mut a = unsafe { std::slice::from_raw_parts(name, len as usize) }.to_vec();
    let family = u16::from_le_bytes([a[0], a[1]]);
    let mut changed = false;
    if family == AF_INET && a.len() >= 8 && a[4..8] == [0, 0, 0, 0] {
        a[4..8].copy_from_slice(&[127, 0, 0, 1]);
        changed = true;
    } else if family == AF_INET6 && a.len() >= 24 && a[8..24].iter().all(|b| *b == 0) {
        a[23] = 1;
        changed = true;
    }
    if changed {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            eprintln!("Blackbebe: the game listens on the network; its sockets are kept on this PC (loopback)");
        }
    }
    unsafe { ws_bind(socket, a.as_ptr(), len) }
}

pub fn redirect(dll: &str, name: Option<&str>, ordinal: Option<u16>) -> Option<usize> {
    if dll != "ws2_32.dll" {
        return None;
    }
    (name == Some("bind") || ordinal == Some(2)).then_some(bind as *const c_void as usize)
}
