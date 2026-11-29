
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

type HRESULT = i32;
const S_OK: HRESULT = 0;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_INSUFFICIENT_BUFFER: HRESULT = 0x8007_007A_u32 as i32;
const E_NOT_FOUND: HRESULT = 0x8007_0490_u32 as i32;
const E_GAMEUSER_USER_NOT_FOUND: HRESULT = 0x8924_5104_u32 as i32;
const E_GAMEUSER_FAILED_TO_GET_TOKEN: HRESULT = 0x8924_5111_u32 as i32;

#[repr(C)]
#[derive(PartialEq, Eq)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

const USERS: Guid = Guid(0x01acd177, 0x91f9, 0x4763, [0xa3, 0x8e, 0xcc, 0xbb, 0x55, 0xce, 0x32, 0xe0]);
const USERS_GAMERTAG: Guid = Guid(0xcef4fac0, 0x7676, 0x4a94, [0xa1, 0x19, 0x4c, 0x43, 0xf9, 0xeb, 0x5b, 0x74]);
const ASYNC: Guid = Guid(0x073b7dcb, 0x1fcf, 0x4030, [0x94, 0xbe, 0xe3, 0xc9, 0xeb, 0x62, 0x34, 0x28]);

pub const XUID: u64 = 0x0009_0000_0000_0001;
const LOCAL_ID: u64 = 1;
const GAMERTAG: &[u8] = b"player1\0";

type QueryApiImpl = unsafe extern "system" fn(*const Guid, *const Guid, *mut *mut c_void) -> HRESULT;
static REAL: AtomicUsize = AtomicUsize::new(0);

fn real() -> Option<QueryApiImpl> {
    let p = REAL.load(Relaxed);
    (p != 0).then(|| unsafe { std::mem::transmute::<usize, QueryApiImpl>(p) })
}

pub fn hook(real_fn: usize) -> usize {
    REAL.store(real_fn, Relaxed);
    eprintln!("Blackbebe: the game's Xbox user is the local account \"player1\" (no network)");
    query_api_impl as *const () as usize
}

#[repr(C)]
pub(crate) struct Object {
    pub(crate) vtable: std::sync::atomic::AtomicPtr<usize>,
}

struct Table<const N: usize>([usize; N]);

unsafe extern "system" fn query_api_impl(family: *const Guid, iid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let (f, i) = unsafe { (&*family, &*iid) };
    if *f == USERS {
        let obj: *const Object = if *i == USERS { &USERS_OBJ } else if *i == USERS_GAMERTAG { &GAMERTAG_OBJ } else { std::ptr::null() };
        unsafe { out.write(obj as *mut c_void) };
        if obj.is_null() {
            eprintln!("Blackbebe: an XUser interface Blackbebe does not provide was asked for ({:08x})", i.0);
            return E_NOINTERFACE;
        }
        return S_OK;
    }
    if *f == crate::gamesave::FAMILY && *i == crate::gamesave::IID {
        unsafe { out.write(crate::gamesave::object()) };
        return S_OK;
    }
    match real() {
        Some(r) => unsafe { r(family, iid, out) },
        None => E_NOINTERFACE,
    }
}

#[repr(C)]
pub(crate) struct ProviderData {
    pub(crate) block: *mut c_void,
    pub(crate) buffer_size: usize,
    pub(crate) buffer: *mut c_void,
    pub(crate) context: *mut c_void,
}
pub(crate) type Provider = unsafe extern "system" fn(u32, *const ProviderData) -> HRESULT;

static ASYNC_OBJ: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn set_async_engine(obj: *mut c_void) {
    ASYNC_OBJ.store(obj as usize, Relaxed);
}

fn async_obj() -> Option<*mut *const usize> {
    let p = ASYNC_OBJ.load(Relaxed);
    if p != 0 {
        return Some(p as *mut *const usize);
    }
    let mut o: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { real()?(&ASYNC, &ASYNC, &mut o) };
    if hr < 0 || o.is_null() {
        eprintln!("Blackbebe: the PC game runtime gave no XAsync engine ({hr:#x})");
        return None;
    }
    ASYNC_OBJ.store(o as usize, Relaxed);
    Some(o as *mut *const usize)
}

fn slot(obj: *mut *const usize, n: usize) -> usize {
    unsafe { *(*obj).add(n) }
}

pub(crate) fn begin(block: *mut c_void, identity: *const u8, name: &'static [u8], provider: Provider) -> HRESULT {
    begin_with(block, std::ptr::null_mut(), identity, name, provider)
}
pub(crate) fn begin_with(block: *mut c_void, context: *mut c_void, identity: *const u8, name: &'static [u8], provider: Provider) -> HRESULT {
    let Some(a) = async_obj() else { return E_NOTIMPL };
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(*mut *const usize, *mut c_void, *mut c_void, *const u8, *const u8, Provider) -> HRESULT>(slot(a, 7))(a, block, context, identity, name.as_ptr(), provider) }
}
pub(crate) fn schedule(block: *mut c_void) -> HRESULT {
    let Some(a) = async_obj() else { return E_NOTIMPL };
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(*mut *const usize, *mut c_void, u32) -> HRESULT>(slot(a, 9))(a, block, 0) }
}
pub(crate) fn complete(block: *mut c_void, hr: HRESULT, size: usize) {
    if let Some(a) = async_obj() {
        unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(*mut *const usize, *mut c_void, HRESULT, usize)>(slot(a, 10))(a, block, hr, size) }
    }
}
pub(crate) fn get_result(block: *mut c_void, identity: *const u8, size: usize, buffer: *mut c_void) -> HRESULT {
    let Some(a) = async_obj() else { return E_NOTIMPL };
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(*mut *const usize, *mut c_void, *const u8, usize, *mut c_void, *mut usize) -> HRESULT>(slot(a, 11))(a, block, identity, size, buffer, std::ptr::null_mut()) }
}
pub(crate) fn get_status(block: *mut c_void) -> HRESULT {
    let Some(a) = async_obj() else { return E_NOTIMPL };
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(*mut *const usize, *mut c_void, bool) -> HRESULT>(slot(a, 3))(a, block, false) }
}

static ADD_ID: u8 = 0;
static PRIVILEGE_ID: u8 = 0;
static TOKEN_ID: u8 = 0;

unsafe extern "system" fn add_provider(op: u32, data: *const ProviderData) -> HRESULT {
    let d = unsafe { &*data };
    match op {
        0 => schedule(d.block),
        1 => {
            complete(d.block, S_OK, std::mem::size_of::<usize>());
            S_OK
        }
        2 => {
            USER_REFS.fetch_add(1, Relaxed);
            unsafe { (d.buffer as *mut usize).write(&USER as *const u8 as usize) };
            S_OK
        }
        _ => S_OK,
    }
}

unsafe extern "system" fn privilege_provider(op: u32, data: *const ProviderData) -> HRESULT {
    let d = unsafe { &*data };
    match op {
        0 => schedule(d.block),
        1 => {
            complete(d.block, S_OK, 0);
            S_OK
        }
        _ => S_OK,
    }
}

unsafe extern "system" fn token_provider(op: u32, data: *const ProviderData) -> HRESULT {
    let d = unsafe { &*data };
    match op {
        0 => schedule(d.block),
        1 => {
            complete(d.block, E_GAMEUSER_FAILED_TO_GET_TOKEN, 0);
            S_OK
        }
        _ => S_OK,
    }
}

static USER: u8 = 0;
static USER_REFS: AtomicU64 = AtomicU64::new(0);
static TOKENS: AtomicU64 = AtomicU64::new(0);

fn is_user(h: *mut c_void) -> bool {
    h as usize == &USER as *const u8 as usize
}

pub(crate) unsafe extern "system" fn qi(_this: *mut c_void, _iid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    if !out.is_null() {
        unsafe { out.write(std::ptr::null_mut()) };
    }
    E_NOINTERFACE
}
pub(crate) unsafe extern "system" fn add_ref(_this: *mut c_void) -> u32 {
    1
}
pub(crate) unsafe extern "system" fn release(_this: *mut c_void) -> u32 {
    1
}

unsafe extern "system" fn duplicate_handle(_this: *mut c_void, h: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    if !is_user(h) || out.is_null() {
        return E_INVALIDARG;
    }
    USER_REFS.fetch_add(1, Relaxed);
    unsafe { out.write(h) };
    S_OK
}
unsafe extern "system" fn close_handle(_this: *mut c_void, h: *mut c_void) {
    if is_user(h) {
        let _ = USER_REFS.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1));
    }
}
unsafe extern "system" fn compare(_this: *mut c_void, a: *mut c_void, b: *mut c_void) -> i32 {
    if a == b { 0 } else if (a as usize) < (b as usize) { -1 } else { 1 }
}
unsafe extern "system" fn add_async(_this: *mut c_void, options: u32, block: *mut c_void) -> HRESULT {
    eprintln!("Blackbebe: the game adds its user (options {options}): player1");
    begin(block, &ADD_ID, b"XUserAddAsync\0", add_provider)
}
unsafe extern "system" fn add_result(_this: *mut c_void, block: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    let hr = get_result(block, &ADD_ID, std::mem::size_of::<usize>(), out as *mut c_void);
    eprintln!("Blackbebe: XUserAddResult -> {hr:#x}");
    hr
}
unsafe extern "system" fn get_local_id(_this: *mut c_void, h: *mut c_void, out: *mut u64) -> HRESULT {
    if !is_user(h) || out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(LOCAL_ID) };
    S_OK
}
unsafe extern "system" fn find_by_local_id(_this: *mut c_void, id: u64, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    if id != LOCAL_ID {
        return E_NOT_FOUND;
    }
    USER_REFS.fetch_add(1, Relaxed);
    unsafe { out.write(&USER as *const u8 as *mut c_void) };
    S_OK
}
unsafe extern "system" fn get_id(_this: *mut c_void, h: *mut c_void, out: *mut u64) -> HRESULT {
    if !is_user(h) || out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(XUID) };
    S_OK
}
unsafe extern "system" fn find_by_id(_this: *mut c_void, id: u64, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    if id != XUID {
        return E_GAMEUSER_USER_NOT_FOUND;
    }
    USER_REFS.fetch_add(1, Relaxed);
    unsafe { out.write(&USER as *const u8 as *mut c_void) };
    S_OK
}
unsafe extern "system" fn get_is_guest(_this: *mut c_void, h: *mut c_void, out: *mut bool) -> HRESULT {
    if !is_user(h) || out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(false) };
    S_OK
}
unsafe extern "system" fn get_state(_this: *mut c_void, h: *mut c_void, out: *mut u32) -> HRESULT {
    if !is_user(h) || out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(0) };
    S_OK
}
unsafe extern "system" fn get_age_group(_this: *mut c_void, h: *mut c_void, out: *mut u32) -> HRESULT {
    if !is_user(h) || out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(3) };
    S_OK
}
unsafe extern "system" fn check_privilege(_this: *mut c_void, h: *mut c_void, _options: u32, _privilege: u32, has: *mut bool, reason: *mut u32) -> HRESULT {
    if !is_user(h) || has.is_null() {
        return E_INVALIDARG;
    }
    unsafe {
        has.write(true);
        if !reason.is_null() {
            reason.write(0);
        }
    }
    S_OK
}
unsafe extern "system" fn resolve_privilege_async(_this: *mut c_void, _h: *mut c_void, _o: u32, _p: u32, block: *mut c_void) -> HRESULT {
    begin(block, &PRIVILEGE_ID, b"XUserResolvePrivilegeWithUiAsync\0", privilege_provider)
}
unsafe extern "system" fn resolve_privilege_result(_this: *mut c_void, block: *mut c_void) -> HRESULT {
    get_status(block)
}
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn token_async(_this: *mut c_void, _h: *mut c_void, _o: u32, _m: *const u8, _u: *const u8, _hc: usize, _hd: *const c_void, _bs: usize, _b: *const c_void, block: *mut c_void) -> HRESULT {
    begin(block, &TOKEN_ID, b"XUserGetTokenAndSignatureAsync\0", token_provider)
}
unsafe extern "system" fn token_result_size(_this: *mut c_void, block: *mut c_void, size: *mut usize) -> HRESULT {
    if !size.is_null() {
        unsafe { size.write(0) };
    }
    get_status(block)
}
unsafe extern "system" fn token_result(_this: *mut c_void, block: *mut c_void, _size: usize, _buffer: *mut c_void, _ptr: *mut *mut c_void, _used: *mut usize) -> HRESULT {
    get_status(block)
}
unsafe extern "system" fn register_change(_this: *mut c_void, _q: *mut c_void, _ctx: *mut c_void, _cb: *const c_void, token: *mut u64) -> HRESULT {
    if token.is_null() {
        return E_INVALIDARG;
    }
    unsafe { token.write(TOKENS.fetch_add(1, Relaxed) + 1) };
    S_OK
}
unsafe extern "system" fn unregister_change(_this: *mut c_void, _token: u64, _wait: bool) -> bool {
    true
}
unsafe extern "system" fn not_provided(_this: *mut c_void) -> HRESULT {
    eprintln!("Blackbebe: an XUser call Blackbebe does not provide yet was made");
    E_NOTIMPL
}

unsafe extern "system" fn get_gamertag(_this: *mut c_void, h: *mut c_void, component: u32, size: usize, out: *mut u8, used: *mut usize) -> HRESULT {
    if !is_user(h) || out.is_null() || component > 3 {
        return E_INVALIDARG;
    }
    let text: &[u8] = if component == 2 { b"\0" } else { GAMERTAG };
    if size < text.len() {
        return E_INSUFFICIENT_BUFFER;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), out, text.len());
        if !used.is_null() {
            used.write(text.len());
        }
    }
    S_OK
}

const fn users_table() -> [usize; 37] {
    [0; 37]
}

static USERS_TABLE: std::sync::OnceLock<Table<37>> = std::sync::OnceLock::new();
static GAMERTAG_TABLE: std::sync::OnceLock<Table<4>> = std::sync::OnceLock::new();
static USERS_OBJ: Object = Object { vtable: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) };
static GAMERTAG_OBJ: Object = Object { vtable: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) };

pub fn init() {
    let users = USERS_TABLE.get_or_init(|| {
        let mut t = users_table();
        for s in t.iter_mut() {
            *s = not_provided as *const () as usize;
        }
        let set = |t: &mut [usize; 37], n: usize, f: usize| t[n] = f;
        set(&mut t, 0, qi as *const () as usize);
        set(&mut t, 1, add_ref as *const () as usize);
        set(&mut t, 2, release as *const () as usize);
        set(&mut t, 3, duplicate_handle as *const () as usize);
        set(&mut t, 4, close_handle as *const () as usize);
        set(&mut t, 5, compare as *const () as usize);
        set(&mut t, 7, add_async as *const () as usize);
        set(&mut t, 8, add_result as *const () as usize);
        set(&mut t, 9, get_local_id as *const () as usize);
        set(&mut t, 10, find_by_local_id as *const () as usize);
        set(&mut t, 11, get_id as *const () as usize);
        set(&mut t, 12, find_by_id as *const () as usize);
        set(&mut t, 13, get_is_guest as *const () as usize);
        set(&mut t, 14, get_state as *const () as usize);
        set(&mut t, 19, get_age_group as *const () as usize);
        set(&mut t, 20, check_privilege as *const () as usize);
        set(&mut t, 21, resolve_privilege_async as *const () as usize);
        set(&mut t, 22, resolve_privilege_result as *const () as usize);
        set(&mut t, 23, token_async as *const () as usize);
        set(&mut t, 24, token_result_size as *const () as usize);
        set(&mut t, 25, token_result as *const () as usize);
        set(&mut t, 33, register_change as *const () as usize);
        set(&mut t, 34, unregister_change as *const () as usize);
        Table(t)
    });
    let gamertag = GAMERTAG_TABLE.get_or_init(|| Table([qi as *const () as usize, add_ref as *const () as usize, release as *const () as usize, get_gamertag as *const () as usize]));
    USERS_OBJ.vtable.store(users.0.as_ptr() as *mut usize, Relaxed);
    GAMERTAG_OBJ.vtable.store(gamertag.0.as_ptr() as *mut usize, Relaxed);
}
