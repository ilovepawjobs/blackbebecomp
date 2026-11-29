
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::sync::Mutex;

type HRESULT = i32;
const S_OK: HRESULT = 0;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_GS_INVALID_CONTAINER_NAME: HRESULT = 0x8083_0001_u32 as i32;
const E_GS_OUT_OF_LOCAL_STORAGE: HRESULT = 0x8083_0003_u32 as i32;
const E_GS_UPDATE_TOO_BIG: HRESULT = 0x8083_0005_u32 as i32;
const E_GS_PROVIDED_BUFFER_TOO_SMALL: HRESULT = 0x8083_0007_u32 as i32;
const E_GS_BLOB_NOT_FOUND: HRESULT = 0x8083_0008_u32 as i32;

pub const FAMILY: crate::xuser::Guid = crate::xuser::Guid(0x704c3f58, 0xe629, 0x4cc2, [0xb1, 0x97, 0x30, 0x51, 0x1b, 0x99, 0x6f, 0xe2]);
pub const IID: crate::xuser::Guid = crate::xuser::Guid(0x1bfff3af, 0xf14a, 0x40a3, [0x8e, 0x35, 0x9a, 0xda, 0x90, 0x65, 0x93, 0xf9]);

const QUOTA: i64 = 256 * 1024 * 1024;
const MAX_BLOB: usize = 16 * 1024 * 1024;
const BLOB_STRUCT: usize = 24;
const MAX_CONTAINER_NAME: usize = 256;
const MAX_BLOB_NAME: usize = 65;

static FILES: Mutex<()> = Mutex::new(());

struct Provider {
    root: PathBuf,
}
struct Container {
    dir: PathBuf,
    name: String,
}
struct Update {
    dir: PathBuf,
    display: String,
    writes: Vec<(String, Vec<u8>)>,
    deletes: Vec<String>,
}

fn encode(name: &str) -> String {
    name.bytes().map(|b| if b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_' { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn decode(file: &str) -> String {
    let b = file.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Ok(v) = u8::from_str_radix(&file[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn root() -> PathBuf {
    if let Some(p) = std::env::var_os("BLACKBEBE_SAVES") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("Blackbebe").join("GameSave")
}

fn arg(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(p) }.to_str().ok().map(str::to_owned)
}

fn blobs(dir: &std::path::Path) -> Vec<(String, PathBuf, u64)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<(String, PathBuf, u64)> = rd
        .flatten()
        .filter_map(|e| {
            let f = e.file_name().to_string_lossy().into_owned();
            let name = f.strip_prefix("b_")?;
            if name.ends_with(".tmp") {
                return None;
            }
            Some((decode(name), e.path(), e.metadata().ok()?.len()))
        })
        .collect();
    v.sort();
    v
}

fn used(root: &std::path::Path) -> i64 {
    let Ok(rd) = std::fs::read_dir(root) else { return 0 };
    rd.flatten().map(|c| blobs(&c.path()).iter().map(|b| b.2 as i64).sum::<i64>()).sum()
}

#[repr(C)]
struct ContainerInfo {
    name: *const c_char,
    display_name: *const c_char,
    blob_count: u32,
    total_size: u64,
    last_modified: i64,
    needs_sync: bool,
}
#[repr(C)]
struct BlobInfo {
    name: *const c_char,
    size: u32,
}
type ContainerCallback = unsafe extern "system" fn(*const ContainerInfo, *mut c_void) -> bool;
type BlobCallback = unsafe extern "system" fn(*const BlobInfo, *mut c_void) -> bool;

fn each_container(p: &Provider, prefix: Option<&str>, only: Option<&str>, ctx: *mut c_void, cb: ContainerCallback) {
    let Ok(rd) = std::fs::read_dir(&p.root) else { return };
    let mut dirs: Vec<_> = rd.flatten().filter(|e| e.path().is_dir()).collect();
    dirs.sort_by_key(|e| e.file_name());
    for e in dirs {
        let name = decode(&e.file_name().to_string_lossy());
        if only.is_some_and(|o| o != name) || prefix.is_some_and(|pre| !name.starts_with(pre)) {
            continue;
        }
        let b = blobs(&e.path());
        let display = std::fs::read_to_string(e.path().join("display")).unwrap_or_default();
        let modified = std::fs::metadata(e.path()).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        let (cname, cdisplay) = (CString::new(name).unwrap_or_default(), CString::new(display).unwrap_or_default());
        let info = ContainerInfo { name: cname.as_ptr(), display_name: cdisplay.as_ptr(), blob_count: b.len() as u32, total_size: b.iter().map(|x| x.2).sum(), last_modified: modified, needs_sync: false };
        if !unsafe { cb(&info, ctx) } {
            break;
        }
    }
}

static PENDING: Mutex<Vec<(usize, Pending)>> = Mutex::new(Vec::new());

enum Pending {
    Provider(usize),
    Quota(i64),
    Done(HRESULT),
    Read(HRESULT, Vec<(String, Vec<u8>)>),
}

static INIT_ID: u8 = 0;
static QUOTA_ID: u8 = 0;
static DELETE_ID: u8 = 0;
static READ_ID: u8 = 0;
static SUBMIT_ID: u8 = 0;

fn take(block: *mut c_void) -> Option<Pending> {
    let mut p = PENDING.lock().unwrap();
    let k = p.iter().position(|(b, _)| *b == block as usize)?;
    Some(p.remove(k).1)
}

fn peek_size(block: *mut c_void) -> (HRESULT, usize) {
    let p = PENDING.lock().unwrap();
    match p.iter().find(|(b, _)| *b == block as usize).map(|(_, v)| v) {
        Some(Pending::Provider(_)) | Some(Pending::Quota(_)) => (S_OK, 8),
        Some(Pending::Done(hr)) => (*hr, 0),
        Some(Pending::Read(hr, v)) => (*hr, if *hr < 0 { 0 } else { read_size(v).max(1) }),
        None => (E_FAIL, 0),
    }
}

unsafe extern "system" fn provider(op: u32, data: *const crate::xuser::ProviderData) -> HRESULT {
    let d = unsafe { &*data };
    match op {
        0 => crate::xuser::schedule(d.block),
        1 => {
            let (hr, size) = peek_size(d.block);
            crate::xuser::complete(d.block, hr, size);
            S_OK
        }
        2 => {
            let p = PENDING.lock().unwrap();
            match p.iter().find(|(b, _)| *b == d.block as usize).map(|(_, v)| v) {
                Some(Pending::Provider(h)) => unsafe { (d.buffer as *mut usize).write(*h) },
                Some(Pending::Quota(q)) => unsafe { (d.buffer as *mut i64).write(*q) },
                Some(Pending::Read(_, v)) => {
                    unsafe { fill_blobs(v, d.buffer as *mut u8) };
                }
                _ => {}
            }
            S_OK
        }
        4 => {
            let _ = take(d.block);
            S_OK
        }
        _ => S_OK,
    }
}

fn start(block: *mut c_void, id: &'static u8, name: &'static [u8], result: Pending) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    PENDING.lock().unwrap().push((block as usize, result));
    let hr = crate::xuser::begin(block, id, name, provider);
    if hr < 0 {
        let _ = take(block);
    }
    hr
}

fn open_provider(config: *const c_char) -> Result<usize, HRESULT> {
    let config = arg(config).ok_or(E_INVALIDARG)?;
    let root = root().join(encode(&config));
    std::fs::create_dir_all(&root).map_err(|_| E_GS_OUT_OF_LOCAL_STORAGE)?;
    eprintln!("Blackbebe: game saves for configuration {config} are kept in {}", root.display());
    Ok(Box::into_raw(Box::new(Provider { root })) as usize)
}

fn provider_ref<'a>(h: *mut c_void) -> Option<&'a Provider> {
    (!h.is_null()).then(|| unsafe { &*(h as *const Provider) })
}
fn container_ref<'a>(h: *mut c_void) -> Option<&'a Container> {
    (!h.is_null()).then(|| unsafe { &*(h as *const Container) })
}

unsafe extern "system" fn initialize_provider(_this: *mut c_void, _user: *mut c_void, config: *const c_char, _sync: bool, out: *mut usize) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let r = open_provider(config);
    unsafe { out.write(*r.as_ref().unwrap_or(&0)) };
    r.map(|_| S_OK).unwrap_or_else(|e| e)
}
unsafe extern "system" fn initialize_provider_async(_this: *mut c_void, _user: *mut c_void, config: *const c_char, _sync: bool, block: *mut c_void) -> HRESULT {
    match open_provider(config) {
        Ok(h) => start(block, &INIT_ID, b"XGameSaveInitializeProviderAsync\0", Pending::Provider(h)),
        Err(e) => start(block, &INIT_ID, b"XGameSaveInitializeProviderAsync\0", Pending::Done(e)),
    }
}
unsafe extern "system" fn initialize_provider_result(_this: *mut c_void, block: *mut c_void, out: *mut usize) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(0) };
    let hr = crate::xuser::get_result(block, &INIT_ID, 8, out as *mut c_void);
    let _ = take(block);
    hr
}
unsafe extern "system" fn close_provider(_this: *mut c_void, h: *mut c_void) {
    if !h.is_null() {
        drop(unsafe { Box::from_raw(h as *mut Provider) });
    }
}

unsafe extern "system" fn get_remaining_quota(_this: *mut c_void, h: *mut c_void, out: *mut i64) -> HRESULT {
    let (Some(p), false) = (provider_ref(h), out.is_null()) else { return E_INVALIDARG };
    let _g = FILES.lock().unwrap();
    unsafe { out.write(QUOTA - used(&p.root)) };
    S_OK
}
unsafe extern "system" fn get_remaining_quota_async(_this: *mut c_void, h: *mut c_void, block: *mut c_void) -> HRESULT {
    let Some(p) = provider_ref(h) else { return E_INVALIDARG };
    let q = {
        let _g = FILES.lock().unwrap();
        QUOTA - used(&p.root)
    };
    start(block, &QUOTA_ID, b"XGameSaveGetRemainingQuotaAsync\0", Pending::Quota(q))
}
unsafe extern "system" fn get_remaining_quota_result(_this: *mut c_void, block: *mut c_void, out: *mut i64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let hr = crate::xuser::get_result(block, &QUOTA_ID, 8, out as *mut c_void);
    let _ = take(block);
    hr
}

fn container_dir(p: &Provider, name: &str) -> Result<PathBuf, HRESULT> {
    if name.is_empty() || name.len() >= MAX_CONTAINER_NAME {
        return Err(E_GS_INVALID_CONTAINER_NAME);
    }
    Ok(p.root.join(encode(name)))
}

fn delete_container_now(h: *mut c_void, name: *const c_char) -> HRESULT {
    let (Some(p), Some(name)) = (provider_ref(h), arg(name)) else { return E_INVALIDARG };
    let dir = match container_dir(p, &name) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let _g = FILES.lock().unwrap();
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => S_OK,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => S_OK,
        Err(_) => E_FAIL,
    }
}
unsafe extern "system" fn delete_container(_this: *mut c_void, h: *mut c_void, name: *const c_char) -> HRESULT {
    delete_container_now(h, name)
}
unsafe extern "system" fn delete_container_async(_this: *mut c_void, h: *mut c_void, name: *const c_char, block: *mut c_void) -> HRESULT {
    let hr = delete_container_now(h, name);
    start(block, &DELETE_ID, b"XGameSaveDeleteContainerAsync\0", Pending::Done(hr))
}
unsafe extern "system" fn async_done_result(_this: *mut c_void, block: *mut c_void) -> HRESULT {
    let hr = crate::xuser::get_status(block);
    let _ = take(block);
    hr
}

unsafe extern "system" fn get_container_info(_this: *mut c_void, h: *mut c_void, name: *const c_char, ctx: *mut c_void, cb: Option<ContainerCallback>) -> HRESULT {
    let (Some(p), Some(name), Some(cb)) = (provider_ref(h), arg(name), cb) else { return E_INVALIDARG };
    let _g = FILES.lock().unwrap();
    each_container(p, None, Some(&name), ctx, cb);
    S_OK
}
unsafe extern "system" fn enumerate_container_info(_this: *mut c_void, h: *mut c_void, ctx: *mut c_void, cb: Option<ContainerCallback>) -> HRESULT {
    let (Some(p), Some(cb)) = (provider_ref(h), cb) else { return E_INVALIDARG };
    let _g = FILES.lock().unwrap();
    each_container(p, None, None, ctx, cb);
    S_OK
}
unsafe extern "system" fn enumerate_container_info_by_name(_this: *mut c_void, h: *mut c_void, prefix: *const c_char, ctx: *mut c_void, cb: Option<ContainerCallback>) -> HRESULT {
    let (Some(p), Some(cb)) = (provider_ref(h), cb) else { return E_INVALIDARG };
    let prefix = arg(prefix);
    let _g = FILES.lock().unwrap();
    each_container(p, prefix.as_deref(), None, ctx, cb);
    S_OK
}

unsafe extern "system" fn create_container(_this: *mut c_void, h: *mut c_void, name: *const c_char, out: *mut usize) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(0) };
    let (Some(p), Some(name)) = (provider_ref(h), arg(name)) else { return E_INVALIDARG };
    let dir = match container_dir(p, &name) {
        Ok(d) => d,
        Err(e) => return e,
    };
    unsafe { out.write(Box::into_raw(Box::new(Container { dir, name })) as usize) };
    S_OK
}
unsafe extern "system" fn close_container(_this: *mut c_void, h: *mut c_void) {
    if !h.is_null() {
        drop(unsafe { Box::from_raw(h as *mut Container) });
    }
}

unsafe extern "system" fn enumerate_blob_info_by_name(_this: *mut c_void, h: *mut c_void, prefix: *const c_char, ctx: *mut c_void, cb: Option<BlobCallback>) -> HRESULT {
    let (Some(c), Some(cb)) = (container_ref(h), cb) else { return E_INVALIDARG };
    let prefix = arg(prefix);
    let list = {
        let _g = FILES.lock().unwrap();
        blobs(&c.dir)
    };
    for (name, _, size) in list {
        if prefix.as_deref().is_some_and(|pre| !name.starts_with(pre)) {
            continue;
        }
        let cname = CString::new(name).unwrap_or_default();
        let info = BlobInfo { name: cname.as_ptr(), size: size as u32 };
        if !unsafe { cb(&info, ctx) } {
            break;
        }
    }
    S_OK
}
unsafe extern "system" fn enumerate_blob_info(this: *mut c_void, h: *mut c_void, ctx: *mut c_void, cb: Option<BlobCallback>) -> HRESULT {
    unsafe { enumerate_blob_info_by_name(this, h, std::ptr::null(), ctx, cb) }
}

fn read_blobs(c: &Container, names: *const *const c_char, count: u32) -> Result<Vec<(String, Vec<u8>)>, HRESULT> {
    let _g = FILES.lock().unwrap();
    let all = blobs(&c.dir);
    let wanted: Vec<String> = if names.is_null() || count == 0 {
        all.iter().map(|b| b.0.clone()).collect()
    } else {
        (0..count as usize).map(|k| arg(unsafe { *names.add(k) }).ok_or(E_INVALIDARG)).collect::<Result<_, _>>()?
    };
    wanted
        .into_iter()
        .map(|n| {
            let (_, path, _) = all.iter().find(|b| b.0 == n).ok_or(E_GS_BLOB_NOT_FOUND)?;
            Ok((n, std::fs::read(path).map_err(|_| E_FAIL)?))
        })
        .collect()
}

fn read_size(v: &[(String, Vec<u8>)]) -> usize {
    v.iter().map(|(n, d)| BLOB_STRUCT + n.len() + 1 + d.len()).sum()
}

unsafe fn fill_blobs(v: &[(String, Vec<u8>)], buf: *mut u8) {
    let mut at = BLOB_STRUCT * v.len();
    for (k, (name, data)) in v.iter().enumerate() {
        unsafe {
            let name_at = buf.add(at);
            std::ptr::copy_nonoverlapping(name.as_ptr(), name_at, name.len());
            name_at.add(name.len()).write(0);
            at += name.len() + 1;
            let data_at = buf.add(at);
            std::ptr::copy_nonoverlapping(data.as_ptr(), data_at, data.len());
            at += data.len();
            let e = buf.add(BLOB_STRUCT * k);
            (e as *mut usize).write_unaligned(name_at as usize);
            (e.add(8) as *mut u64).write_unaligned(data.len() as u64);
            (e.add(16) as *mut usize).write_unaligned(data_at as usize);
        }
    }
}

unsafe extern "system" fn read_blob_data(_this: *mut c_void, h: *mut c_void, names: *const *const c_char, count: *mut u32, size: usize, out: *mut u8) -> HRESULT {
    let (Some(c), false, false) = (container_ref(h), count.is_null(), out.is_null()) else { return E_INVALIDARG };
    let v = match read_blobs(c, names, unsafe { *count }) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if read_size(&v) > size {
        return E_GS_PROVIDED_BUFFER_TOO_SMALL;
    }
    unsafe {
        fill_blobs(&v, out);
        count.write(v.len() as u32);
    }
    S_OK
}
unsafe extern "system" fn read_blob_data_async(_this: *mut c_void, h: *mut c_void, names: *const *const c_char, count: u32, block: *mut c_void) -> HRESULT {
    let Some(c) = container_ref(h) else { return E_INVALIDARG };
    let r = match read_blobs(c, names, count) {
        Ok(v) => Pending::Read(S_OK, v),
        Err(e) => Pending::Read(e, Vec::new()),
    };
    start(block, &READ_ID, b"XGameSaveReadBlobDataAsync\0", r)
}
unsafe extern "system" fn read_blob_data_result(_this: *mut c_void, block: *mut c_void, size: usize, out: *mut u8, count: *mut u32) -> HRESULT {
    if out.is_null() || count.is_null() {
        return E_INVALIDARG;
    }
    let n = match PENDING.lock().unwrap().iter().find(|(b, _)| *b == block as usize).map(|(_, v)| v) {
        Some(Pending::Read(_, v)) => {
            if read_size(v) > size {
                return E_GS_PROVIDED_BUFFER_TOO_SMALL;
            }
            v.len() as u32
        }
        _ => 0,
    };
    let hr = crate::xuser::get_result(block, &READ_ID, size, out as *mut c_void);
    if hr >= 0 {
        unsafe { count.write(n) };
    }
    let _ = take(block);
    hr
}

unsafe extern "system" fn create_update(_this: *mut c_void, h: *mut c_void, display: *const c_char, out: *mut usize) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    unsafe { out.write(0) };
    let Some(c) = container_ref(h) else { return E_INVALIDARG };
    let u = Update { dir: c.dir.clone(), display: arg(display).unwrap_or_else(|| c.name.clone()), writes: Vec::new(), deletes: Vec::new() };
    unsafe { out.write(Box::into_raw(Box::new(u)) as usize) };
    S_OK
}
unsafe extern "system" fn close_update(_this: *mut c_void, h: *mut c_void) {
    if !h.is_null() {
        drop(unsafe { Box::from_raw(h as *mut Update) });
    }
}
fn update_mut<'a>(h: *mut c_void) -> Option<&'a mut Update> {
    (!h.is_null()).then(|| unsafe { &mut *(h as *mut Update) })
}
unsafe extern "system" fn submit_blob_write(_this: *mut c_void, h: *mut c_void, name: *const c_char, data: *const u8, size: usize) -> HRESULT {
    let (Some(u), Some(name)) = (update_mut(h), arg(name)) else { return E_INVALIDARG };
    if name.is_empty() || name.len() >= MAX_BLOB_NAME || (data.is_null() && size != 0) {
        return E_INVALIDARG;
    }
    if size > MAX_BLOB {
        return E_GS_UPDATE_TOO_BIG;
    }
    let bytes = if size == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(data, size) }.to_vec() };
    u.deletes.retain(|d| *d != name);
    u.writes.retain(|(n, _)| *n != name);
    u.writes.push((name, bytes));
    S_OK
}
unsafe extern "system" fn submit_blob_delete(_this: *mut c_void, h: *mut c_void, name: *const c_char) -> HRESULT {
    let (Some(u), Some(name)) = (update_mut(h), arg(name)) else { return E_INVALIDARG };
    u.writes.retain(|(n, _)| *n != name);
    u.deletes.push(name);
    S_OK
}

fn apply(u: &Update) -> HRESULT {
    let _g = FILES.lock().unwrap();
    let Some(root) = u.dir.parent() else { return E_FAIL };
    let size: i64 = u.writes.iter().map(|(_, d)| d.len() as i64).sum();
    if used(root) + size > QUOTA {
        return E_GS_OUT_OF_LOCAL_STORAGE;
    }
    if std::fs::create_dir_all(&u.dir).is_err() {
        return E_GS_OUT_OF_LOCAL_STORAGE;
    }
    let file = |n: &str| u.dir.join(format!("b_{}", encode(n)));
    for (n, d) in &u.writes {
        let tmp = u.dir.join(format!("b_{}.tmp", encode(n)));
        if std::fs::write(&tmp, d).is_err() {
            for (n2, _) in &u.writes {
                let _ = std::fs::remove_file(u.dir.join(format!("b_{}.tmp", encode(n2))));
            }
            return E_GS_OUT_OF_LOCAL_STORAGE;
        }
    }
    for (n, _) in &u.writes {
        if std::fs::rename(u.dir.join(format!("b_{}.tmp", encode(n))), file(n)).is_err() {
            return E_FAIL;
        }
    }
    for n in &u.deletes {
        let _ = std::fs::remove_file(file(n));
    }
    let _ = std::fs::write(u.dir.join("display"), &u.display);
    eprintln!("Blackbebe: game save written: {} ({} blobs, {} bytes)", u.dir.display(), u.writes.len(), size);
    S_OK
}
unsafe extern "system" fn submit_update(_this: *mut c_void, h: *mut c_void) -> HRESULT {
    let Some(u) = update_mut(h) else { return E_INVALIDARG };
    apply(u)
}
unsafe extern "system" fn submit_update_async(_this: *mut c_void, h: *mut c_void, block: *mut c_void) -> HRESULT {
    let Some(u) = update_mut(h) else { return E_INVALIDARG };
    let hr = apply(u);
    start(block, &SUBMIT_ID, b"XGameSaveSubmitUpdateAsync\0", Pending::Done(hr))
}

unsafe extern "system" fn not_provided(_this: *mut c_void) -> HRESULT {
    eprintln!("Blackbebe: an XGameSave call Blackbebe does not provide yet was made (XGameSaveFiles)");
    E_NOTIMPL
}

static TABLE: std::sync::OnceLock<[usize; 33]> = std::sync::OnceLock::new();
static OBJ: crate::xuser::Object = crate::xuser::Object { vtable: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) };

pub fn object() -> *mut c_void {
    let t = TABLE.get_or_init(|| {
        let f: [usize; 33] = [
            crate::xuser::qi as *const () as usize,
            crate::xuser::add_ref as *const () as usize,
            crate::xuser::release as *const () as usize,
            initialize_provider as *const () as usize,
            initialize_provider_async as *const () as usize,
            initialize_provider_result as *const () as usize,
            close_provider as *const () as usize,
            get_remaining_quota as *const () as usize,
            get_remaining_quota_async as *const () as usize,
            get_remaining_quota_result as *const () as usize,
            delete_container as *const () as usize,
            delete_container_async as *const () as usize,
            async_done_result as *const () as usize,
            get_container_info as *const () as usize,
            enumerate_container_info as *const () as usize,
            enumerate_container_info_by_name as *const () as usize,
            create_container as *const () as usize,
            close_container as *const () as usize,
            enumerate_blob_info as *const () as usize,
            enumerate_blob_info_by_name as *const () as usize,
            read_blob_data as *const () as usize,
            read_blob_data_async as *const () as usize,
            read_blob_data_result as *const () as usize,
            create_update as *const () as usize,
            close_update as *const () as usize,
            submit_blob_write as *const () as usize,
            submit_blob_delete as *const () as usize,
            submit_update as *const () as usize,
            submit_update_async as *const () as usize,
            async_done_result as *const () as usize,
            not_provided as *const () as usize,
            not_provided as *const () as usize,
            not_provided as *const () as usize,
        ];
        f
    });
    OBJ.vtable.compare_exchange(std::ptr::null_mut(), t.as_ptr() as *mut usize, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Relaxed).ok();
    &OBJ as *const crate::xuser::Object as *mut c_void
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_round_trip() {
        let dir = std::env::temp_dir().join(format!("bb_gamesave_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        unsafe {
            std::env::set_var("BLACKBEBE_SAVES", &dir);
            let this = std::ptr::null_mut();
            let mut p = 0usize;
            assert_eq!(initialize_provider(this, std::ptr::null_mut(), c"scid-1".as_ptr(), false, &mut p), S_OK);
            let mut c = 0usize;
            assert_eq!(create_container(this, p as _, c"Profile/Slot 1".as_ptr(), &mut c), S_OK);
            let mut u = 0usize;
            assert_eq!(create_update(this, c as _, c"Slot one".as_ptr(), &mut u), S_OK);
            assert_eq!(submit_blob_write(this, u as _, c"World".as_ptr(), b"abc".as_ptr(), 3), S_OK);
            assert_eq!(submit_blob_write(this, u as _, c"Player".as_ptr(), b"hello".as_ptr(), 5), S_OK);
            assert_eq!(submit_update(this, u as _), S_OK);
            close_update(this, u as _);
            let names = [c"Player".as_ptr(), c"World".as_ptr()];
            let need = (24 + 7 + 5) + (24 + 6 + 3);
            let mut buf = vec![0u8; need];
            let mut n = 2u32;
            assert_eq!(read_blob_data(this, c as _, names.as_ptr(), &mut n, need - 1, buf.as_mut_ptr()), E_GS_PROVIDED_BUFFER_TOO_SMALL);
            assert_eq!(read_blob_data(this, c as _, names.as_ptr(), &mut n, need, buf.as_mut_ptr()), S_OK);
            assert_eq!(n, 2);
            let blob = |k: usize| {
                let e = buf.as_ptr().add(24 * k);
                let name = CStr::from_ptr((e as *const *const c_char).read_unaligned()).to_str().unwrap().to_string();
                let size = (e.add(8) as *const u32).read_unaligned() as usize;
                let data = std::slice::from_raw_parts((e.add(16) as *const *const u8).read_unaligned(), size).to_vec();
                (name, data)
            };
            assert_eq!(blob(0), ("Player".to_string(), b"hello".to_vec()));
            assert_eq!(blob(1), ("World".to_string(), b"abc".to_vec()));
            unsafe extern "system" fn count(info: *const ContainerInfo, ctx: *mut c_void) -> bool {
                let i = unsafe { &*info };
                assert_eq!(unsafe { CStr::from_ptr(i.name) }.to_str().unwrap(), "Profile/Slot 1");
                assert_eq!(unsafe { CStr::from_ptr(i.display_name) }.to_str().unwrap(), "Slot one");
                assert_eq!((i.blob_count, i.total_size), (2, 8));
                unsafe { *(ctx as *mut u32) += 1 };
                true
            }
            let mut seen = 0u32;
            assert_eq!(enumerate_container_info(this, p as _, &mut seen as *mut u32 as _, Some(count)), S_OK);
            assert_eq!(seen, 1);
            let mut u2 = 0usize;
            assert_eq!(create_update(this, c as _, c"Slot one".as_ptr(), &mut u2), S_OK);
            assert_eq!(submit_blob_delete(this, u2 as _, c"World".as_ptr()), S_OK);
            assert_eq!(submit_update(this, u2 as _), S_OK);
            close_update(this, u2 as _);
            let mut n1 = 1u32;
            let one = [c"World".as_ptr()];
            assert_eq!(read_blob_data(this, c as _, one.as_ptr(), &mut n1, 4096, buf.as_mut_ptr()), E_GS_BLOB_NOT_FOUND);
            close_container(this, c as _);
            assert_eq!(delete_container(this, p as _, c"Profile/Slot 1".as_ptr()), S_OK);
            let mut seen2 = 0u32;
            enumerate_container_info(this, p as _, &mut seen2 as *mut u32 as _, Some(count));
            assert_eq!(seen2, 0);
            close_provider(this, p as _);
            std::env::remove_var("BLACKBEBE_SAVES");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
