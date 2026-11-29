
use std::ffi::{CStr, CString, c_char, c_void};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

type HRESULT = i32;
const S_OK: HRESULT = 0;
const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
const E_PENDING: HRESULT = 0x8000_000A_u32 as i32;
const E_GS_INVALID_CONTAINER_NAME: HRESULT = 0x8083_0001_u32 as i32;
const E_GS_OUT_OF_LOCAL_STORAGE: HRESULT = 0x8083_0003_u32 as i32;
const E_GS_UPDATE_TOO_BIG: HRESULT = 0x8083_0005_u32 as i32;
const E_GS_QUOTA_EXCEEDED: HRESULT = 0x8083_0006_u32 as i32;
const E_GS_PROVIDED_BUFFER_TOO_SMALL: HRESULT = 0x8083_0007_u32 as i32;
const E_GS_BLOB_NOT_FOUND: HRESULT = 0x8083_0008_u32 as i32;

pub const FAMILY: crate::xuser::Guid = crate::xuser::Guid(0x704c3f58, 0xe629, 0x4cc2, [0xb1, 0x97, 0x30, 0x51, 0x1b, 0x99, 0x6f, 0xe2]);
pub const IID: crate::xuser::Guid = crate::xuser::Guid(0x1bfff3af, 0xf14a, 0x40a3, [0x8e, 0x35, 0x9a, 0xda, 0x90, 0x65, 0x93, 0xf9]);

const QUOTA: i64 = 256 * 1024 * 1024;
const MAX_BLOB: usize = 16 * 1024 * 1024;
const BLOB_STRUCT: usize = 24;
const MAX_CONTAINER_NAME: usize = 256;
const MAX_BLOB_NAME: usize = 65;
const NEW: &str = "~new";
const PREV: &str = "~prev";

macro_rules! gslog {
    ($($t:tt)*) => { eprintln!("gamesave: {}", format_args!($($t)*)) };
}

fn hx(hr: HRESULT) -> String {
    format!("{:#010x}", hr as u32)
}

static FILES: Mutex<()> = Mutex::new(());

fn files() -> std::sync::MutexGuard<'static, ()> {
    FILES.lock().unwrap_or_else(|e| e.into_inner())
}

struct Provider {
    root: PathBuf,
}
struct Container {
    dir: PathBuf,
    name: String,
}
struct Update {
    dir: PathBuf,
    container: String,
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
            if let Some(v) = file.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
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

fn shown(s: &Option<String>) -> String {
    s.as_ref().map(|s| format!("{s:?}")).unwrap_or_else(|| "(null)".to_string())
}

fn side(dir: &Path, ending: &str) -> PathBuf {
    let mut name = dir.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(ending);
    dir.with_file_name(name)
}

fn is_side(file: &str) -> bool {
    file.ends_with(NEW) || file.ends_with(PREV)
}

fn container_dirs(root: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(root) else { return Vec::new() };
    let mut v: Vec<(String, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let f = e.file_name().to_string_lossy().into_owned();
            (e.path().is_dir() && !is_side(&f)).then(|| (decode(&f), e.path()))
        })
        .collect();
    v.sort();
    v
}

fn blobs(dir: &Path) -> Vec<(String, PathBuf, u64)> {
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

fn used(root: &Path) -> i64 {
    container_dirs(root).iter().map(|c| blobs(&c.1).iter().map(|b| b.2 as i64).sum::<i64>()).sum()
}

fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last = Ok(());
    for k in 0..6 {
        last = std::fs::rename(from, to);
        if last.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15 * (k + 1)));
    }
    last
}

fn recover(root: &Path) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        let f = e.file_name().to_string_lossy().into_owned();
        if f.ends_with(NEW) {
            let _ = std::fs::remove_dir_all(e.path());
        } else if let Some(main) = f.strip_suffix(PREV) {
            let main = root.join(main);
            if !main.exists() {
                let r = rename(&e.path(), &main);
                gslog!("container {:?} had only its previous version on disk: put back ({})", decode(&f[..f.len() - PREV.len()]), if r.is_ok() { "done" } else { "failed" });
            }
        }
    }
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

struct Listed {
    name: String,
    display: String,
    blob_count: u32,
    total_size: u64,
    modified: i64,
}

fn list_containers(root: &Path, prefix: Option<&str>, only: Option<&str>) -> Vec<Listed> {
    let _g = files();
    container_dirs(root)
        .into_iter()
        .filter(|(name, _)| !only.is_some_and(|o| o != name) && !prefix.is_some_and(|pre| !name.starts_with(pre)))
        .map(|(name, dir)| {
            let b = blobs(&dir);
            let display = std::fs::read_to_string(dir.join("display")).unwrap_or_default();
            let modified = std::fs::metadata(dir.join("display")).or_else(|_| std::fs::metadata(&dir)).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            Listed { name, display, blob_count: b.len() as u32, total_size: b.iter().map(|x| x.2).sum(), modified }
        })
        .collect()
}

fn hand_containers(list: Vec<Listed>, ctx: *mut c_void, cb: ContainerCallback) -> usize {
    let mut n = 0;
    for c in list {
        gslog!("  container {:?} display {:?} blobs {} total {} bytes modified {} needsSync false", c.name, c.display, c.blob_count, c.total_size, c.modified);
        let (cname, cdisplay) = (CString::new(c.name).unwrap_or_default(), CString::new(c.display).unwrap_or_default());
        let info = ContainerInfo { name: cname.as_ptr(), display_name: cdisplay.as_ptr(), blob_count: c.blob_count, total_size: c.total_size, last_modified: c.modified, needs_sync: false };
        n += 1;
        if !unsafe { cb(&info, ctx) } {
            break;
        }
    }
    n
}

enum Work {
    Provider(Result<usize, HRESULT>),
    Quota(PathBuf),
    Delete(PathBuf),
    Read(PathBuf, Result<Option<Vec<String>>, HRESULT>),
    Submit(Update),
}
enum Done {
    Nothing,
    Handle(usize),
    Quota(i64),
    Blobs(Vec<(String, Vec<u8>)>),
}
struct Call {
    name: &'static str,
    block: usize,
    work: Mutex<Option<Work>>,
    done: Mutex<Done>,
}

static CALLS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static READS: Mutex<Vec<(usize, u32, usize)>> = Mutex::new(Vec::new());

static INIT_ID: u8 = 1;
static QUOTA_ID: u8 = 2;
static DELETE_ID: u8 = 3;
static READ_ID: u8 = 4;
static SUBMIT_ID: u8 = 5;

fn run(work: Work) -> (HRESULT, usize, Done) {
    match work {
        Work::Provider(Ok(h)) => (S_OK, std::mem::size_of::<usize>(), Done::Handle(h)),
        Work::Provider(Err(e)) => (e, 0, Done::Nothing),
        Work::Quota(root) => {
            let _g = files();
            (S_OK, std::mem::size_of::<i64>(), Done::Quota(QUOTA - used(&root)))
        }
        Work::Delete(dir) => (delete_dir(&dir), 0, Done::Nothing),
        Work::Read(_, Err(e)) => (e, 0, Done::Nothing),
        Work::Read(dir, Ok(names)) => match read_blobs(&dir, names) {
            Ok(v) => (S_OK, read_size(&v), Done::Blobs(v)),
            Err(e) => (e, 0, Done::Nothing),
        },
        Work::Submit(u) => (apply(&u), 0, Done::Nothing),
    }
}

unsafe extern "system" fn provider(op: u32, data: *const crate::xuser::ProviderData) -> HRESULT {
    let d = unsafe { &*data };
    let key = d.context as usize;
    if !CALLS.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
        gslog!("an async provider call (op {op}) for a call that is not alive: refused");
        return E_FAIL;
    }
    let call = unsafe { &*(d.context as *const Call) };
    match op {
        0 => {
            let hr = crate::xuser::schedule(d.block);
            if hr < 0 {
                gslog!("{} could not be scheduled on the title's queue -> {}", call.name, hx(hr));
            }
            hr
        }
        1 => {
            let Some(work) = call.work.lock().unwrap_or_else(|e| e.into_inner()).take() else { return S_OK };
            let read = matches!(work, Work::Read(..));
            let (hr, size, done) = run(work);
            if read {
                let count = if let Done::Blobs(v) = &done { v.len() as u32 } else { 0 };
                let mut r = READS.lock().unwrap_or_else(|e| e.into_inner());
                r.retain(|e| e.0 != call.block);
                r.push((call.block, count, size));
            }
            *call.done.lock().unwrap_or_else(|e| e.into_inner()) = done;
            gslog!("{}(block {:#x}) completes -> {} ({} result bytes)", call.name, call.block, hx(hr), size);
            crate::xuser::complete(d.block, hr, size);
            S_OK
        }
        2 => {
            match &*call.done.lock().unwrap_or_else(|e| e.into_inner()) {
                Done::Handle(h) => unsafe { (d.buffer as *mut usize).write_unaligned(*h) },
                Done::Quota(q) => unsafe { (d.buffer as *mut i64).write_unaligned(*q) },
                Done::Blobs(v) => unsafe { fill_blobs(v, d.buffer as *mut u8) },
                Done::Nothing => {}
            }
            S_OK
        }
        4 => {
            CALLS.lock().unwrap_or_else(|e| e.into_inner()).retain(|c| *c != key);
            drop(unsafe { Box::from_raw(d.context as *mut Call) });
            S_OK
        }
        _ => S_OK,
    }
}

fn start(block: *mut c_void, id: &'static u8, name: &'static CStr, work: Work) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    let call = Box::into_raw(Box::new(Call { name: name.to_str().unwrap_or("XGameSave"), block: block as usize, work: Mutex::new(Some(work)), done: Mutex::new(Done::Nothing) }));
    CALLS.lock().unwrap_or_else(|e| e.into_inner()).push(call as usize);
    let hr = crate::xuser::begin_with(block, call as *mut c_void, id, name.to_bytes_with_nul(), provider);
    if hr < 0 {
        let mut calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = calls.iter().position(|c| *c == call as usize) {
            calls.remove(k);
            drop(unsafe { Box::from_raw(call) });
        }
    }
    hr
}

fn open_provider(config: *const c_char) -> Result<usize, HRESULT> {
    let config = arg(config).ok_or(E_INVALIDARG)?;
    let root = root().join(encode(&config));
    let _g = files();
    std::fs::create_dir_all(&root).map_err(|_| E_GS_OUT_OF_LOCAL_STORAGE)?;
    recover(&root);
    eprintln!("Blackbebe: game saves for configuration {config} are kept in {}", root.display());
    Ok(Box::into_raw(Box::new(Provider { root })) as usize)
}

fn provider_ref<'a>(h: *mut c_void) -> Option<&'a Provider> {
    (!h.is_null()).then(|| unsafe { &*(h as *const Provider) })
}
fn container_ref<'a>(h: *mut c_void) -> Option<&'a Container> {
    (!h.is_null()).then(|| unsafe { &*(h as *const Container) })
}

unsafe extern "system" fn initialize_provider(_this: *mut c_void, user: *mut c_void, config: *const c_char, sync: bool, out: *mut usize) -> HRESULT {
    let hr = if out.is_null() {
        E_INVALIDARG
    } else {
        let r = open_provider(config);
        unsafe { out.write(*r.as_ref().unwrap_or(&0)) };
        r.map(|_| S_OK).unwrap_or_else(|e| e)
    };
    gslog!("XGameSaveInitializeProvider(user {:#x}, configuration {}, syncOnDemand {sync}) -> {} provider {:#x}", user as usize, shown(&arg(config)), hx(hr), if out.is_null() { 0 } else { unsafe { *out } });
    hr
}
unsafe extern "system" fn initialize_provider_async(_this: *mut c_void, user: *mut c_void, config: *const c_char, sync: bool, block: *mut c_void) -> HRESULT {
    let opened = open_provider(config);
    let hr = start(block, &INIT_ID, c"XGameSaveInitializeProviderAsync", Work::Provider(opened));
    gslog!("XGameSaveInitializeProviderAsync(user {:#x}, configuration {}, syncOnDemand {sync}, block {:#x}) -> {}", user as usize, shown(&arg(config)), block as usize, hx(hr));
    hr
}
unsafe extern "system" fn initialize_provider_result(_this: *mut c_void, block: *mut c_void, out: *mut usize) -> HRESULT {
    let hr = if out.is_null() {
        E_INVALIDARG
    } else {
        unsafe { out.write(0) };
        crate::xuser::get_result(block, &INIT_ID, std::mem::size_of::<usize>(), out as *mut c_void)
    };
    gslog!("XGameSaveInitializeProviderResult(block {:#x}) -> {} provider {:#x}", block as usize, hx(hr), if out.is_null() { 0 } else { unsafe { *out } });
    hr
}
unsafe extern "system" fn close_provider(_this: *mut c_void, h: *mut c_void) {
    gslog!("XGameSaveCloseProvider(provider {:#x})", h as usize);
    if !h.is_null() {
        drop(unsafe { Box::from_raw(h as *mut Provider) });
    }
}

unsafe extern "system" fn get_remaining_quota(_this: *mut c_void, h: *mut c_void, out: *mut i64) -> HRESULT {
    let (Some(p), false) = (provider_ref(h), out.is_null()) else {
        gslog!("XGameSaveGetRemainingQuota(provider {:#x}) -> {}", h as usize, hx(E_INVALIDARG));
        return E_INVALIDARG;
    };
    let q = {
        let _g = files();
        QUOTA - used(&p.root)
    };
    unsafe { out.write(q) };
    gslog!("XGameSaveGetRemainingQuota(provider {:#x}) -> {} remaining {q} bytes", h as usize, hx(S_OK));
    S_OK
}
unsafe extern "system" fn get_remaining_quota_async(_this: *mut c_void, h: *mut c_void, block: *mut c_void) -> HRESULT {
    let hr = match provider_ref(h) {
        Some(p) => start(block, &QUOTA_ID, c"XGameSaveGetRemainingQuotaAsync", Work::Quota(p.root.clone())),
        None => E_INVALIDARG,
    };
    gslog!("XGameSaveGetRemainingQuotaAsync(provider {:#x}, block {:#x}) -> {}", h as usize, block as usize, hx(hr));
    hr
}
unsafe extern "system" fn get_remaining_quota_result(_this: *mut c_void, block: *mut c_void, out: *mut i64) -> HRESULT {
    let hr = if out.is_null() { E_INVALIDARG } else { crate::xuser::get_result(block, &QUOTA_ID, std::mem::size_of::<i64>(), out as *mut c_void) };
    gslog!("XGameSaveGetRemainingQuotaResult(block {:#x}) -> {} remaining {} bytes", block as usize, hx(hr), if hr < 0 { 0 } else { unsafe { *out } });
    hr
}

fn container_dir(p: &Provider, name: &str) -> Result<PathBuf, HRESULT> {
    if name.is_empty() || name.len() >= MAX_CONTAINER_NAME {
        return Err(E_GS_INVALID_CONTAINER_NAME);
    }
    Ok(p.root.join(encode(name)))
}

fn delete_dir(dir: &Path) -> HRESULT {
    let _g = files();
    let gone = |d: &Path| match std::fs::remove_dir_all(d) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    if gone(&side(dir, PREV)) && gone(dir) { S_OK } else { E_FAIL }
}

fn delete_target(h: *mut c_void, name: &Option<String>) -> Result<PathBuf, HRESULT> {
    let (Some(p), Some(name)) = (provider_ref(h), name) else { return Err(E_INVALIDARG) };
    container_dir(p, name)
}
unsafe extern "system" fn delete_container(_this: *mut c_void, h: *mut c_void, name: *const c_char) -> HRESULT {
    let name = arg(name);
    let hr = delete_target(h, &name).map(|d| delete_dir(&d)).unwrap_or_else(|e| e);
    gslog!("XGameSaveDeleteContainer(provider {:#x}, container {}) -> {}", h as usize, shown(&name), hx(hr));
    hr
}
unsafe extern "system" fn delete_container_async(_this: *mut c_void, h: *mut c_void, name: *const c_char, block: *mut c_void) -> HRESULT {
    let name = arg(name);
    let hr = match delete_target(h, &name) {
        Ok(dir) => start(block, &DELETE_ID, c"XGameSaveDeleteContainerAsync", Work::Delete(dir)),
        Err(e) => e,
    };
    gslog!("XGameSaveDeleteContainerAsync(provider {:#x}, container {}, block {:#x}) -> {}", h as usize, shown(&name), block as usize, hx(hr));
    hr
}
unsafe extern "system" fn delete_container_result(_this: *mut c_void, block: *mut c_void) -> HRESULT {
    let hr = crate::xuser::get_status(block);
    gslog!("XGameSaveDeleteContainerResult(block {:#x}) -> {}", block as usize, hx(hr));
    hr
}

unsafe extern "system" fn get_container_info(_this: *mut c_void, h: *mut c_void, name: *const c_char, ctx: *mut c_void, cb: Option<ContainerCallback>) -> HRESULT {
    let name = arg(name);
    let (Some(p), Some(n), Some(cb)) = (provider_ref(h), name.as_ref(), cb) else {
        gslog!("XGameSaveGetContainerInfo(provider {:#x}, container {}) -> {}", h as usize, shown(&name), hx(E_INVALIDARG));
        return E_INVALIDARG;
    };
    let list = list_containers(&p.root, None, Some(n));
    gslog!("XGameSaveGetContainerInfo(provider {:#x}, container {}) -> {} ({} found)", h as usize, shown(&name), hx(S_OK), list.len());
    hand_containers(list, ctx, cb);
    S_OK
}
unsafe extern "system" fn enumerate_container_info(_this: *mut c_void, h: *mut c_void, ctx: *mut c_void, cb: Option<ContainerCallback>) -> HRESULT {
    let (Some(p), Some(cb)) = (provider_ref(h), cb) else {
        gslog!("XGameSaveEnumerateContainerInfo(provider {:#x}) -> {}", h as usize, hx(E_INVALIDARG));
        return E_INVALIDARG;
    };
    let list = list_containers(&p.root, None, None);
    gslog!("XGameSaveEnumerateContainerInfo(provider {:#x}) -> {} ({} containers)", h as usize, hx(S_OK), list.len());
    hand_containers(list, ctx, cb);
    S_OK
}
unsafe extern "system" fn enumerate_container_info_by_name(_this: *mut c_void, h: *mut c_void, prefix: *const c_char, ctx: *mut c_void, cb: Option<ContainerCallback>) -> HRESULT {
    let prefix = arg(prefix);
    let (Some(p), Some(cb)) = (provider_ref(h), cb) else {
        gslog!("XGameSaveEnumerateContainerInfoByName(provider {:#x}, prefix {}) -> {}", h as usize, shown(&prefix), hx(E_INVALIDARG));
        return E_INVALIDARG;
    };
    let list = list_containers(&p.root, prefix.as_deref(), None);
    gslog!("XGameSaveEnumerateContainerInfoByName(provider {:#x}, prefix {}) -> {} ({} containers)", h as usize, shown(&prefix), hx(S_OK), list.len());
    hand_containers(list, ctx, cb);
    S_OK
}

unsafe extern "system" fn create_container(_this: *mut c_void, h: *mut c_void, name: *const c_char, out: *mut usize) -> HRESULT {
    let name = arg(name);
    let made = if out.is_null() {
        Err(E_INVALIDARG)
    } else {
        unsafe { out.write(0) };
        match (provider_ref(h), name.as_ref()) {
            (Some(p), Some(n)) => container_dir(p, n).map(|dir| Box::into_raw(Box::new(Container { dir, name: n.clone() })) as usize),
            _ => Err(E_INVALIDARG),
        }
    };
    if let Ok(c) = made {
        unsafe { out.write(c) };
    }
    let hr = made.map(|_| S_OK).unwrap_or_else(|e| e);
    gslog!("XGameSaveCreateContainer(provider {:#x}, container {}) -> {} container handle {:#x}", h as usize, shown(&name), hx(hr), made.unwrap_or(0));
    hr
}
unsafe extern "system" fn close_container(_this: *mut c_void, h: *mut c_void) {
    gslog!("XGameSaveCloseContainer(container handle {:#x})", h as usize);
    if !h.is_null() {
        drop(unsafe { Box::from_raw(h as *mut Container) });
    }
}

unsafe extern "system" fn enumerate_blob_info_by_name(_this: *mut c_void, h: *mut c_void, prefix: *const c_char, ctx: *mut c_void, cb: Option<BlobCallback>) -> HRESULT {
    let prefix = arg(prefix);
    let (Some(c), Some(cb)) = (container_ref(h), cb) else {
        gslog!("XGameSaveEnumerateBlobInfo(container handle {:#x}, prefix {}) -> {}", h as usize, shown(&prefix), hx(E_INVALIDARG));
        return E_INVALIDARG;
    };
    let list: Vec<(String, PathBuf, u64)> = {
        let _g = files();
        blobs(&c.dir).into_iter().filter(|b| !prefix.as_deref().is_some_and(|pre| !b.0.starts_with(pre))).collect()
    };
    gslog!("XGameSaveEnumerateBlobInfo(container {:?}, prefix {}) -> {} ({} blobs: {})", c.name, shown(&prefix), hx(S_OK), list.len(), list.iter().map(|b| format!("{:?} {} bytes", b.0, b.2)).collect::<Vec<_>>().join(", "));
    for (name, _, size) in list {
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

fn wanted(names: *const *const c_char, count: u32) -> Result<Option<Vec<String>>, HRESULT> {
    if names.is_null() || count == 0 {
        return Ok(None);
    }
    (0..count as usize).map(|k| arg(unsafe { *names.add(k) }).ok_or(E_INVALIDARG)).collect::<Result<Vec<_>, _>>().map(Some)
}

fn read_blobs(dir: &Path, names: Option<Vec<String>>) -> Result<Vec<(String, Vec<u8>)>, HRESULT> {
    let _g = files();
    let all = blobs(dir);
    let names = names.unwrap_or_else(|| all.iter().map(|b| b.0.clone()).collect());
    names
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

fn read_shown(v: &[(String, Vec<u8>)]) -> String {
    v.iter().map(|(n, d)| format!("{n:?} {} bytes", d.len())).collect::<Vec<_>>().join(", ")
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
    let (Some(c), false, false) = (container_ref(h), count.is_null(), out.is_null()) else {
        gslog!("XGameSaveReadBlobData(container handle {:#x}, buffer {size} bytes) -> {}", h as usize, hx(E_INVALIDARG));
        return E_INVALIDARG;
    };
    let asked = unsafe { *count };
    let r = wanted(names, asked).and_then(|n| read_blobs(&c.dir, n));
    let hr = match &r {
        Ok(v) if read_size(v) > size => E_GS_PROVIDED_BUFFER_TOO_SMALL,
        Ok(v) => {
            unsafe {
                fill_blobs(v, out);
                count.write(v.len() as u32);
            }
            S_OK
        }
        Err(e) => *e,
    };
    let v = r.unwrap_or_default();
    gslog!("XGameSaveReadBlobData(container {:?}, {asked} names asked, buffer {size} bytes) -> {} ({} blobs, {} bytes needed: {})", c.name, hx(hr), v.len(), read_size(&v), read_shown(&v));
    hr
}
unsafe extern "system" fn read_blob_data_async(_this: *mut c_void, h: *mut c_void, names: *const *const c_char, count: u32, block: *mut c_void) -> HRESULT {
    let Some(c) = container_ref(h) else {
        gslog!("XGameSaveReadBlobDataAsync(container handle {:#x}, block {:#x}) -> {}", h as usize, block as usize, hx(E_INVALIDARG));
        return E_INVALIDARG;
    };
    let names = wanted(names, count);
    let asked = match &names {
        Ok(Some(n)) => n.iter().map(|n| format!("{n:?}")).collect::<Vec<_>>().join(", "),
        Ok(None) => "every blob".to_string(),
        Err(_) => "a name that cannot be read".to_string(),
    };
    let hr = start(block, &READ_ID, c"XGameSaveReadBlobDataAsync", Work::Read(c.dir.clone(), names));
    gslog!("XGameSaveReadBlobDataAsync(container {:?}, asked: {asked}, block {:#x}) -> {}", c.name, block as usize, hx(hr));
    hr
}
unsafe extern "system" fn read_blob_data_result(_this: *mut c_void, block: *mut c_void, size: usize, out: *mut u8, count: *mut u32) -> HRESULT {
    let known = READS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|e| e.0 == block as usize).copied();
    let hr = if out.is_null() || count.is_null() {
        E_INVALIDARG
    } else {
        match known {
            Some((_, _, need)) if need > size => E_GS_PROVIDED_BUFFER_TOO_SMALL,
            Some((_, _, 0)) => crate::xuser::get_status(block),
            _ => crate::xuser::get_result(block, &READ_ID, size, out as *mut c_void),
        }
    };
    if hr != E_PENDING && hr != E_GS_PROVIDED_BUFFER_TOO_SMALL && hr != E_INVALIDARG {
        READS.lock().unwrap_or_else(|e| e.into_inner()).retain(|e| e.0 != block as usize);
    }
    let n = known.map(|k| k.1).unwrap_or(0);
    if hr >= 0 && !count.is_null() {
        unsafe { count.write(n) };
    }
    gslog!("XGameSaveReadBlobDataResult(block {:#x}, buffer {size} bytes) -> {} ({} blobs, {} bytes needed)", block as usize, hx(hr), n, known.map(|k| k.2).unwrap_or(0));
    hr
}

unsafe extern "system" fn create_update(_this: *mut c_void, h: *mut c_void, display: *const c_char, out: *mut usize) -> HRESULT {
    let display = arg(display);
    let made = if out.is_null() {
        Err(E_INVALIDARG)
    } else {
        unsafe { out.write(0) };
        container_ref(h).ok_or(E_INVALIDARG).map(|c| {
            let u = Update { dir: c.dir.clone(), container: c.name.clone(), display: display.clone().unwrap_or_else(|| c.name.clone()), writes: Vec::new(), deletes: Vec::new() };
            Box::into_raw(Box::new(u)) as usize
        })
    };
    if let Ok(u) = made {
        unsafe { out.write(u) };
    }
    let hr = made.map(|_| S_OK).unwrap_or_else(|e| e);
    gslog!("XGameSaveCreateUpdate(container {}, display name {}) -> {} update {:#x}", container_ref(h).map(|c| format!("{:?}", c.name)).unwrap_or_else(|| format!("handle {:#x}", h as usize)), shown(&display), hx(hr), made.unwrap_or(0));
    hr
}
unsafe extern "system" fn close_update(_this: *mut c_void, h: *mut c_void) {
    gslog!("XGameSaveCloseUpdate(update {:#x})", h as usize);
    if !h.is_null() {
        drop(unsafe { Box::from_raw(h as *mut Update) });
    }
}
fn update_mut<'a>(h: *mut c_void) -> Option<&'a mut Update> {
    (!h.is_null()).then(|| unsafe { &mut *(h as *mut Update) })
}
unsafe extern "system" fn submit_blob_write(_this: *mut c_void, h: *mut c_void, name: *const c_char, data: *const u8, size: usize) -> HRESULT {
    let name = arg(name);
    let hr = match (update_mut(h), name.as_ref()) {
        (Some(_), Some(n)) if n.is_empty() || n.len() >= MAX_BLOB_NAME || (data.is_null() && size != 0) => E_INVALIDARG,
        (Some(_), Some(_)) if size > MAX_BLOB => E_GS_UPDATE_TOO_BIG,
        (Some(u), Some(n)) => {
            let bytes = if size == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(data, size) }.to_vec() };
            u.deletes.retain(|d| d != n);
            u.writes.retain(|(w, _)| w != n);
            u.writes.push((n.clone(), bytes));
            S_OK
        }
        _ => E_INVALIDARG,
    };
    gslog!("XGameSaveSubmitBlobWrite(update {:#x}, blob {}, {size} bytes) -> {}", h as usize, shown(&name), hx(hr));
    hr
}
unsafe extern "system" fn submit_blob_delete(_this: *mut c_void, h: *mut c_void, name: *const c_char) -> HRESULT {
    let name = arg(name);
    let hr = match (update_mut(h), name.as_ref()) {
        (Some(u), Some(n)) => {
            u.writes.retain(|(w, _)| w != n);
            u.deletes.push(n.clone());
            S_OK
        }
        _ => E_INVALIDARG,
    };
    gslog!("XGameSaveSubmitBlobDelete(update {:#x}, blob {}) -> {}", h as usize, shown(&name), hx(hr));
    hr
}

fn apply(u: &Update) -> HRESULT {
    let _g = files();
    let hr = apply_locked(u);
    let size: usize = u.writes.iter().map(|(_, d)| d.len()).sum();
    gslog!("update of container {:?} (display {:?}; writes: {}; deletes: {:?}; {size} bytes) -> {}", u.container, u.display, read_shown(&u.writes), u.deletes, hx(hr));
    hr
}

fn apply_locked(u: &Update) -> HRESULT {
    let Some(root) = u.dir.parent() else { return E_FAIL };
    let size: usize = u.writes.iter().map(|(_, d)| d.len()).sum();
    if size > MAX_BLOB {
        return E_GS_UPDATE_TOO_BIG;
    }
    let old = blobs(&u.dir);
    let kept: Vec<&(String, PathBuf, u64)> = old.iter().filter(|b| !u.writes.iter().any(|w| w.0 == b.0) && !u.deletes.contains(&b.0)).collect();
    let before: i64 = old.iter().map(|b| b.2 as i64).sum();
    let after: i64 = kept.iter().map(|b| b.2 as i64).sum::<i64>() + size as i64;
    if used(root) - before + after > QUOTA {
        return E_GS_QUOTA_EXCEEDED;
    }
    let (new, prev) = (side(&u.dir, NEW), side(&u.dir, PREV));
    let _ = std::fs::remove_dir_all(&new);
    let build = || -> std::io::Result<()> {
        std::fs::create_dir_all(&new)?;
        for b in &kept {
            let to = new.join(b.1.file_name().unwrap_or_default());
            if std::fs::hard_link(&b.1, &to).is_err() {
                std::fs::copy(&b.1, &to)?;
            }
        }
        for (n, d) in &u.writes {
            let mut f = std::fs::File::create(new.join(format!("b_{}", encode(n))))?;
            f.write_all(d)?;
            f.sync_all()?;
        }
        std::fs::write(new.join("display"), &u.display)
    };
    if let Err(e) = build() {
        gslog!("the new version of container {:?} could not be written ({e}); the container is as it was", u.container);
        let _ = std::fs::remove_dir_all(&new);
        return E_GS_OUT_OF_LOCAL_STORAGE;
    }
    let had = u.dir.exists();
    if had {
        let _ = std::fs::remove_dir_all(&prev);
        if let Err(e) = rename(&u.dir, &prev) {
            gslog!("container {:?} could not be set aside ({e}); it is as it was", u.container);
            let _ = std::fs::remove_dir_all(&new);
            return E_FAIL;
        }
    }
    if let Err(e) = rename(&new, &u.dir) {
        gslog!("the new version of container {:?} could not be put in place ({e}); the old one is put back", u.container);
        if had {
            let _ = rename(&prev, &u.dir);
        }
        let _ = std::fs::remove_dir_all(&new);
        return E_FAIL;
    }
    S_OK
}

unsafe extern "system" fn submit_update(_this: *mut c_void, h: *mut c_void) -> HRESULT {
    let hr = update_mut(h).map(|u| apply(u)).unwrap_or(E_INVALIDARG);
    gslog!("XGameSaveSubmitUpdate(update {:#x}) -> {}", h as usize, hx(hr));
    hr
}
unsafe extern "system" fn submit_update_async(_this: *mut c_void, h: *mut c_void, block: *mut c_void) -> HRESULT {
    let hr = match update_mut(h) {
        Some(u) if !block.is_null() => {
            let taken = Update { dir: u.dir.clone(), container: u.container.clone(), display: u.display.clone(), writes: std::mem::take(&mut u.writes), deletes: std::mem::take(&mut u.deletes) };
            start(block, &SUBMIT_ID, c"XGameSaveSubmitUpdateAsync", Work::Submit(taken))
        }
        _ => E_INVALIDARG,
    };
    gslog!("XGameSaveSubmitUpdateAsync(update {:#x}, block {:#x}) -> {}", h as usize, block as usize, hx(hr));
    hr
}
unsafe extern "system" fn submit_update_result(_this: *mut c_void, block: *mut c_void) -> HRESULT {
    let hr = crate::xuser::get_status(block);
    gslog!("XGameSaveSubmitUpdateResult(block {:#x}) -> {}", block as usize, hx(hr));
    hr
}

unsafe extern "system" fn not_provided(_this: *mut c_void) -> HRESULT {
    gslog!("an XGameSaveFiles call was made: Blackbebe does not provide it (the title does not link one) -> {}", hx(E_NOTIMPL));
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
            delete_container_result as *const () as usize,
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
            submit_update_result as *const () as usize,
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
mod tests;
