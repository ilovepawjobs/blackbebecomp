
use super::*;

const E_NOT_SUPPORTED: HRESULT = 0x8007_0032_u32 as i32;
const E_INSUFFICIENT_BUFFER: HRESULT = 0x8007_007A_u32 as i32;

#[repr(C)]
struct Block {
    queue: usize,
    context: *mut c_void,
    callback: Option<unsafe extern "system" fn(*mut Block)>,
    internal: [usize; 4],
}

mod engine {
    use super::*;
    use crate::xuser::{Provider, ProviderData};

    struct State {
        user: usize,
        inner: Box<[usize; 7]>,
        context: usize,
        identity: usize,
        provider: Provider,
        status: HRESULT,
        size: usize,
        work_due: bool,
        callback_due: bool,
        cleaned: bool,
    }
    static STATES: Mutex<Vec<State>> = Mutex::new(Vec::new());

    fn states() -> std::sync::MutexGuard<'static, Vec<State>> {
        STATES.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn call(p: Provider, op: u32, inner: usize, size: usize, buffer: *mut c_void, context: usize) -> HRESULT {
        let d = ProviderData { block: inner as *mut c_void, buffer_size: size, buffer, context: context as *mut c_void };
        unsafe { p(op, &d) }
    }

    unsafe extern "system" fn get_status(_this: *mut c_void, block: *mut c_void, _wait: bool) -> HRESULT {
        states().iter().find(|s| s.user == block as usize).map(|s| s.status).unwrap_or(E_INVALIDARG)
    }
    unsafe extern "system" fn begin(_this: *mut c_void, block: *mut c_void, context: *mut c_void, identity: *const u8, _name: *const u8, provider: Provider) -> HRESULT {
        let inner = Box::new([0usize; 7]);
        let at = inner.as_ptr() as usize;
        assert_ne!(at, block as usize);
        {
            let mut s = states();
            s.retain(|s| s.user != block as usize);
            s.push(State { user: block as usize, inner, context: context as usize, identity: identity as usize, provider, status: E_PENDING, size: 0, work_due: false, callback_due: false, cleaned: false });
        }
        let hr = call(provider, 0, at, 0, std::ptr::null_mut(), context as usize);
        if hr < 0 {
            states().retain(|s| s.user != block as usize);
        }
        hr
    }
    unsafe extern "system" fn schedule(_this: *mut c_void, block: *mut c_void, _delay: u32) -> HRESULT {
        match states().iter_mut().find(|s| s.inner.as_ptr() as usize == block as usize) {
            Some(s) => {
                s.work_due = true;
                S_OK
            }
            None => E_INVALIDARG,
        }
    }
    unsafe extern "system" fn complete(_this: *mut c_void, block: *mut c_void, hr: HRESULT, size: usize) {
        let mut s = states();
        let s = s.iter_mut().find(|s| s.inner.as_ptr() as usize == block as usize).expect("XAsyncComplete with a block the engine did not hand out");
        s.status = hr;
        s.size = if hr < 0 { 0 } else { size };
        s.callback_due = true;
    }
    unsafe extern "system" fn get_result(_this: *mut c_void, block: *mut c_void, identity: *const u8, size: usize, buffer: *mut c_void, used: *mut usize) -> HRESULT {
        let (p, inner, context, need) = {
            let s = states();
            let Some(s) = s.iter().find(|s| s.user == block as usize) else { return E_INVALIDARG };
            if s.status == E_PENDING {
                return E_PENDING;
            }
            if s.identity != identity as usize {
                return E_INVALIDARG;
            }
            if s.status < 0 {
                return s.status;
            }
            if s.size == 0 {
                return E_NOT_SUPPORTED;
            }
            if size < s.size {
                return E_INSUFFICIENT_BUFFER;
            }
            (s.provider, s.inner.as_ptr() as usize, s.context, s.size)
        };
        let hr = call(p, 2, inner, size, buffer, context);
        if !used.is_null() {
            unsafe { used.write(need) };
        }
        call(p, 4, inner, 0, std::ptr::null_mut(), context);
        states().retain(|s| s.user != block as usize);
        hr
    }
    unsafe extern "system" fn none() -> HRESULT {
        panic!("an engine slot the save code should not use");
    }

    pub fn install() {
        static TABLE: std::sync::OnceLock<[usize; 12]> = std::sync::OnceLock::new();
        static OBJECT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let t = TABLE.get_or_init(|| {
            let mut t = [none as *const () as usize; 12];
            t[3] = get_status as *const () as usize;
            t[7] = begin as *const () as usize;
            t[9] = schedule as *const () as usize;
            t[10] = complete as *const () as usize;
            t[11] = get_result as *const () as usize;
            t
        });
        let o = OBJECT.get_or_init(|| Box::into_raw(Box::new(t.as_ptr() as usize)) as usize);
        crate::xuser::set_async_engine(*o as *mut c_void);
    }

    pub fn dispatch() -> (u32, u32) {
        let (mut works, mut callbacks) = (0, 0);
        loop {
            let work = {
                let mut s = states();
                s.iter_mut().find(|s| s.work_due).map(|s| {
                    s.work_due = false;
                    (s.provider, s.inner.as_ptr() as usize, s.context)
                })
            };
            if let Some((p, inner, context)) = work {
                works += 1;
                call(p, 1, inner, 0, std::ptr::null_mut(), context);
                continue;
            }
            let cb = {
                let mut s = states();
                s.iter_mut().find(|s| s.callback_due).map(|s| {
                    s.callback_due = false;
                    s.user
                })
            };
            let Some(user) = cb else { break };
            callbacks += 1;
            let block = user as *mut Block;
            if let Some(f) = unsafe { (*block).callback } {
                unsafe { f(block) };
            }
            let clean = {
                let mut s = states();
                s.iter_mut().find(|s| s.user == user && s.size == 0 && !s.cleaned).map(|s| {
                    s.cleaned = true;
                    (s.provider, s.inner.as_ptr() as usize, s.context)
                })
            };
            if let Some((p, inner, context)) = clean {
                call(p, 4, inner, 0, std::ptr::null_mut(), context);
            }
        }
        (works, callbacks)
    }
}

static ONE: Mutex<()> = Mutex::new(());

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("target").join("h31-scratch").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Default)]
struct Seen {
    callbacks: u32,
    submit_result: Option<HRESULT>,
}
unsafe extern "system" fn count_callback(block: *mut Block) {
    unsafe { (*((*block).context as *mut Seen)).callbacks += 1 };
}
unsafe extern "system" fn submit_callback(block: *mut Block) {
    unsafe {
        let seen = &mut *((*block).context as *mut Seen);
        seen.callbacks += 1;
        seen.submit_result = Some(submit_update_result(std::ptr::null_mut(), block as *mut c_void));
    }
}
fn block(seen: &mut Seen, callback: unsafe extern "system" fn(*mut Block)) -> Box<Block> {
    Box::new(Block { queue: 0, context: seen as *mut Seen as *mut c_void, callback: Some(callback), internal: [0; 4] })
}

#[derive(Default)]
struct Listing {
    containers: Vec<(String, String, u32, u64, i64, bool)>,
    blobs: Vec<(String, u32)>,
}
unsafe extern "system" fn on_container(info: *const ContainerInfo, ctx: *mut c_void) -> bool {
    unsafe {
        let i = &*info;
        (*(ctx as *mut Listing)).containers.push((CStr::from_ptr(i.name).to_str().unwrap().to_string(), CStr::from_ptr(i.display_name).to_str().unwrap().to_string(), i.blob_count, i.total_size, i.last_modified, i.needs_sync));
    }
    true
}
unsafe extern "system" fn on_blob(info: *const BlobInfo, ctx: *mut c_void) -> bool {
    unsafe {
        let i = &*info;
        (*(ctx as *mut Listing)).blobs.push((CStr::from_ptr(i.name).to_str().unwrap().to_string(), i.size));
    }
    true
}

unsafe fn blob_at(buf: &[u8], k: usize) -> (String, Vec<u8>) {
    unsafe {
        let e = buf.as_ptr().add(24 * k);
        let name = CStr::from_ptr((e as *const *const c_char).read_unaligned()).to_str().unwrap().to_string();
        let size = (e.add(8) as *const u32).read_unaligned() as usize;
        let data = std::slice::from_raw_parts((e.add(16) as *const *const u8).read_unaligned(), size).to_vec();
        (name, data)
    }
}

#[test]
fn kit_sequence_with_async_forms() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    engine::install();
    let dir = scratch("sequence");
    let this = std::ptr::null_mut();
    let user = 0x1234usize as *mut c_void;
    unsafe {
        std::env::set_var("BLACKBEBE_SAVES", &dir);

        let mut seen = Seen::default();
        let mut b = block(&mut seen, count_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        let mut p = 0usize;
        assert_eq!(initialize_provider_async(this, user, c"scid-1".as_ptr(), false, bp), S_OK);
        assert_eq!(initialize_provider_result(this, bp, &mut p), E_PENDING);
        assert_eq!((seen.callbacks, p), (0, 0));
        assert_eq!(engine::dispatch(), (1, 1));
        assert_eq!(seen.callbacks, 1);
        assert_eq!(initialize_provider_result(this, bp, &mut p), S_OK);
        assert_ne!(p, 0);
        let p = p as *mut c_void;

        let mut l = Listing::default();
        assert_eq!(enumerate_container_info(this, p, &mut l as *mut Listing as _, Some(on_container)), S_OK);
        assert!(l.containers.is_empty());
        let mut c = 0usize;
        assert_eq!(create_container(this, p, c"Profile/Slot 1".as_ptr(), &mut c), S_OK);
        let c = c as *mut c_void;

        let mut u = 0usize;
        assert_eq!(create_update(this, c, c"Slot one".as_ptr(), &mut u), S_OK);
        let header = [7u8; 0x128];
        assert_eq!(submit_blob_write(this, u as _, c"Save Game Header".as_ptr(), header.as_ptr(), header.len()), S_OK);
        assert_eq!(submit_blob_write(this, u as _, c"Save Game Data".as_ptr(), b"hello".as_ptr(), 5), S_OK);
        let mut seen = Seen::default();
        let mut b = block(&mut seen, submit_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        assert_eq!(submit_update_async(this, u as _, bp), S_OK);
        close_update(this, u as _);
        assert!(!dir.join("scid-1").join("Profile%2FSlot%201").exists(), "nothing is written before the queue runs the work");
        assert_eq!(engine::dispatch(), (1, 1));
        assert_eq!((seen.callbacks, seen.submit_result), (1, Some(S_OK)));
        assert!(CALLS.lock().unwrap().is_empty(), "every finished call was cleaned up");

        let mut l = Listing::default();
        assert_eq!(get_container_info(this, p, c"Profile/Slot 1".as_ptr(), &mut l as *mut Listing as _, Some(on_container)), S_OK);
        assert_eq!(l.containers.len(), 1);
        let got = &l.containers[0];
        assert_eq!((got.0.as_str(), got.1.as_str(), got.2, got.3, got.5), ("Profile/Slot 1", "Slot one", 2, 0x128 + 5, false));
        assert!(got.4 > 1_700_000_000, "last modified is a time_t");
        assert_eq!(enumerate_blob_info_by_name(this, c, c"Save Game".as_ptr(), &mut l as *mut Listing as _, Some(on_blob)), S_OK);
        assert_eq!(l.blobs, vec![("Save Game Data".to_string(), 5), ("Save Game Header".to_string(), 0x128)]);

        let names = [c"Save Game Header".as_ptr(), c"Save Game Data".as_ptr()];
        let need = (24 + 17 + 0x128) + (24 + 15 + 5);
        let mut buf = vec![0u8; need];
        let mut n = 2u32;
        assert_eq!(read_blob_data(this, c, names.as_ptr(), &mut n, need - 1, buf.as_mut_ptr()), E_GS_PROVIDED_BUFFER_TOO_SMALL);
        assert_eq!(read_blob_data(this, c, names.as_ptr(), &mut n, need, buf.as_mut_ptr()), S_OK);
        assert_eq!(n, 2);
        assert_eq!(blob_at(&buf, 0), ("Save Game Header".to_string(), header.to_vec()));
        assert_eq!(blob_at(&buf, 1), ("Save Game Data".to_string(), b"hello".to_vec()));

        let mut seen = Seen::default();
        let mut b = block(&mut seen, count_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        assert_eq!(read_blob_data_async(this, c, names.as_ptr(), 2, bp), S_OK);
        assert_eq!(engine::dispatch(), (1, 1));
        let mut buf2 = vec![0u8; need];
        let mut n2 = 0u32;
        assert_eq!(read_blob_data_result(this, bp, need - 1, buf2.as_mut_ptr(), &mut n2), E_GS_PROVIDED_BUFFER_TOO_SMALL);
        assert_eq!(read_blob_data_result(this, bp, need, buf2.as_mut_ptr(), &mut n2), S_OK);
        assert_eq!(n2, 2);
        assert_eq!(blob_at(&buf2, 0), ("Save Game Header".to_string(), header.to_vec()));
        assert_eq!(blob_at(&buf2, 1), ("Save Game Data".to_string(), b"hello".to_vec()));
        let missing = [c"Nope".as_ptr()];
        let mut b = block(&mut seen, count_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        assert_eq!(read_blob_data_async(this, c, missing.as_ptr(), 1, bp), S_OK);
        engine::dispatch();
        assert_eq!(read_blob_data_result(this, bp, need, buf2.as_mut_ptr(), &mut n2), E_GS_BLOB_NOT_FOUND);

        let mut b = block(&mut seen, count_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        assert_eq!(get_remaining_quota_async(this, p, bp), S_OK);
        engine::dispatch();
        let mut q = 0i64;
        assert_eq!(get_remaining_quota_result(this, bp, &mut q), S_OK);
        assert_eq!(q, QUOTA - 0x128 - 5);

        let mut u2 = 0usize;
        assert_eq!(create_update(this, c, c"Slot one".as_ptr(), &mut u2), S_OK);
        assert_eq!(submit_blob_delete(this, u2 as _, c"Save Game Data".as_ptr()), S_OK);
        assert_eq!(submit_update(this, u2 as _), S_OK);
        close_update(this, u2 as _);
        let mut n1 = 1u32;
        let one = [c"Save Game Data".as_ptr()];
        assert_eq!(read_blob_data(this, c, one.as_ptr(), &mut n1, need, buf.as_mut_ptr()), E_GS_BLOB_NOT_FOUND);
        let mut all = 0u32;
        assert_eq!(read_blob_data(this, c, std::ptr::null(), &mut all, need, buf.as_mut_ptr()), S_OK);
        assert_eq!(all, 1);
        assert_eq!(blob_at(&buf, 0).0, "Save Game Header");
        assert_eq!(std::fs::read(dir.join("scid-1").join("Profile%2FSlot%201~prev").join("b_Save%20Game%20Data")).unwrap(), b"hello");
        close_container(this, c);

        let mut b = block(&mut seen, count_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        assert_eq!(delete_container_async(this, p, c"Profile/Slot 1".as_ptr(), bp), S_OK);
        assert_eq!(delete_container_result(this, bp), E_PENDING);
        engine::dispatch();
        assert_eq!(delete_container_result(this, bp), S_OK);
        let mut l = Listing::default();
        assert_eq!(enumerate_container_info(this, p, &mut l as *mut Listing as _, Some(on_container)), S_OK);
        assert!(l.containers.is_empty());
        assert!(std::fs::read_dir(dir.join("scid-1")).unwrap().next().is_none(), "the previous version went with the container");
        close_provider(this, p);
        assert!(CALLS.lock().unwrap().is_empty());
        std::env::remove_var("BLACKBEBE_SAVES");
    }
}

#[test]
fn failed_update_keeps_the_container() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("failed-update");
    let this = std::ptr::null_mut();
    unsafe {
        std::env::set_var("BLACKBEBE_SAVES", &dir);
        let mut p = 0usize;
        assert_eq!(initialize_provider(this, std::ptr::null_mut(), c"scid-2".as_ptr(), false, &mut p), S_OK);
        let p = p as *mut c_void;
        let mut c = 0usize;
        assert_eq!(create_container(this, p, c"Slot".as_ptr(), &mut c), S_OK);
        let c = c as *mut c_void;
        let write = |name: &CStr, data: &[u8]| {
            let mut u = 0usize;
            assert_eq!(create_update(this, c, c"Slot".as_ptr(), &mut u), S_OK);
            assert_eq!(submit_blob_write(this, u as _, name.as_ptr(), data.as_ptr(), data.len()), S_OK);
            let hr = submit_update(this, u as _);
            close_update(this, u as _);
            hr
        };
        let read = |name: &CStr| {
            let names = [name.as_ptr()];
            let mut buf = vec![0u8; 4096];
            let mut n = 1u32;
            assert_eq!(read_blob_data(this, c, names.as_ptr(), &mut n, buf.len(), buf.as_mut_ptr()), S_OK);
            blob_at(&buf, 0).1
        };
        assert_eq!(write(c"Data", b"first"), S_OK);

        let slot = dir.join("scid-2").join("Slot");
        std::fs::write(side(&slot, NEW), b"in the way").unwrap();
        assert_eq!(write(c"Data", b"second"), E_GS_OUT_OF_LOCAL_STORAGE);
        assert_eq!(read(c"Data"), b"first");
        std::fs::remove_file(side(&slot, NEW)).unwrap();

        let big = vec![1u8; 9 * 1024 * 1024];
        let mut u = 0usize;
        assert_eq!(create_update(this, c, c"Slot".as_ptr(), &mut u), S_OK);
        assert_eq!(submit_blob_write(this, u as _, c"A".as_ptr(), big.as_ptr(), big.len()), S_OK);
        assert_eq!(submit_blob_write(this, u as _, c"B".as_ptr(), big.as_ptr(), big.len()), S_OK);
        assert_eq!(submit_update(this, u as _), E_GS_UPDATE_TOO_BIG);
        close_update(this, u as _);
        assert_eq!(submit_blob_write(this, std::ptr::null_mut(), c"A".as_ptr(), big.as_ptr(), 1), E_INVALIDARG);
        assert_eq!(read(c"Data"), b"first");
        assert_eq!(blobs(&slot).len(), 1);

        assert_eq!(write(c"Data", b"second"), S_OK);
        assert_eq!(read(c"Data"), b"second");
        assert_eq!(std::fs::read(side(&slot, PREV).join("b_Data")).unwrap(), b"first");

        std::fs::remove_dir_all(&slot).unwrap();
        close_container(this, c);
        close_provider(this, p);
        let mut p = 0usize;
        assert_eq!(initialize_provider(this, std::ptr::null_mut(), c"scid-2".as_ptr(), false, &mut p), S_OK);
        assert_eq!(std::fs::read(slot.join("b_Data")).unwrap(), b"first");
        close_provider(this, p as _);
        std::env::remove_var("BLACKBEBE_SAVES");
    }
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<u64> {
    std::fs::create_dir_all(to)?;
    let mut n = 0;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        if e.path().is_dir() {
            n += copy_tree(&e.path(), &to.join(e.file_name()))?;
        } else {
            std::fs::copy(e.path(), to.join(e.file_name()))?;
            n += 1;
        }
    }
    Ok(n)
}

#[test]
fn real_folder_copy_report() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(real) = std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Blackbebe").join("GameSave")) else { return };
    if !real.is_dir() {
        println!("REAL FOLDER: {} is not there", real.display());
        return;
    }
    let dir = scratch("real-copy");
    let files = copy_tree(&real, &dir).unwrap();
    println!("REAL FOLDER: {} copied to {} ({files} files)", real.display(), dir.display());
    let this = std::ptr::null_mut();
    let mut configs: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.path().is_dir()).map(|e| decode(&e.file_name().to_string_lossy())).collect();
    configs.sort();
    unsafe {
        std::env::set_var("BLACKBEBE_SAVES", &dir);
        for config in configs {
            let cconfig = CString::new(config.clone()).unwrap();
            let mut p = 0usize;
            assert_eq!(initialize_provider(this, std::ptr::null_mut(), cconfig.as_ptr(), false, &mut p), S_OK);
            let p = p as *mut c_void;
            let mut l = Listing::default();
            assert_eq!(enumerate_container_info(this, p, &mut l as *mut Listing as _, Some(on_container)), S_OK);
            println!("REAL FOLDER: configuration {config}: the title would be told of {} containers", l.containers.len());
            for (name, display, count, total, modified, sync) in &l.containers {
                println!("REAL FOLDER:   container {name:?} display {display:?} blobs {count} total {total} modified {modified} needsSync {sync}");
                let cname = CString::new(name.clone()).unwrap();
                let mut c = 0usize;
                assert_eq!(create_container(this, p, cname.as_ptr(), &mut c), S_OK);
                let mut b = Listing::default();
                assert_eq!(enumerate_blob_info(this, c as _, &mut b as *mut Listing as _, Some(on_blob)), S_OK);
                let need: usize = b.blobs.iter().map(|(n, s)| 24 + n.len() + 1 + *s as usize).sum();
                let mut buf = vec![0u8; need.max(1)];
                let mut n = 0u32;
                assert_eq!(read_blob_data(this, c as _, std::ptr::null(), &mut n, need, buf.as_mut_ptr()), S_OK);
                assert_eq!(n as usize, b.blobs.len());
                for k in 0..n as usize {
                    let (bn, data) = blob_at(&buf, k);
                    assert_eq!((bn.as_str(), data.len() as u32), (b.blobs[k].0.as_str(), b.blobs[k].1));
                    println!("REAL FOLDER:     blob {bn:?} {} bytes read back", data.len());
                }
                close_container(this, c as _);
            }
            let mut q = 0i64;
            assert_eq!(get_remaining_quota(this, p, &mut q), S_OK);
            println!("REAL FOLDER: configuration {config}: remaining quota {q} bytes");
            close_provider(this, p);
        }
        std::env::remove_var("BLACKBEBE_SAVES");
    }
}

static REAL_CALLBACKS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
unsafe extern "system" fn real_callback(_block: *mut Block) {
    REAL_CALLBACKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}
fn wait_callbacks(n: u32) -> bool {
    for _ in 0..300 {
        if REAL_CALLBACKS.load(std::sync::atomic::Ordering::SeqCst) >= n {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

#[test]
#[ignore]
fn real_engine_async_round_trip() {
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> isize;
        fn GetProcAddress(module: isize, name: *const u8) -> usize;
    }
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = scratch("real-engine");
    let name: Vec<u16> = "C:/Windows/System32/xgameruntime.dll".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let module = LoadLibraryW(name.as_ptr());
        let real = if module == 0 { 0 } else { GetProcAddress(module, c"QueryApiImpl".as_ptr() as *const u8) };
        if real == 0 {
            println!("REAL ENGINE: the PC runtime is not on this machine: nothing measured");
            return;
        }
        crate::xuser::hook(real);
        crate::xuser::set_async_engine(std::ptr::null_mut());
        std::env::set_var("BLACKBEBE_SAVES", &dir);
        let this = std::ptr::null_mut();
        let mut seen = Seen::default();

        let mut b = block(&mut seen, real_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        let hr = initialize_provider_async(this, 0x1234usize as _, c"scid-real".as_ptr(), false, bp);
        println!("REAL ENGINE: XGameSaveInitializeProviderAsync -> {}", hx(hr));
        assert_eq!(hr, S_OK);
        assert!(wait_callbacks(1), "the completion callback did not run within 3 s");
        let mut p = 0usize;
        let hr = initialize_provider_result(this, bp, &mut p);
        println!("REAL ENGINE: XGameSaveInitializeProviderResult -> {} provider {p:#x}", hx(hr));
        assert_eq!(hr, S_OK);
        assert_ne!(p, 0);
        let p = p as *mut c_void;

        let mut c = 0usize;
        assert_eq!(create_container(this, p, c"Slot".as_ptr(), &mut c), S_OK);
        let mut u = 0usize;
        assert_eq!(create_update(this, c as _, c"Slot".as_ptr(), &mut u), S_OK);
        assert_eq!(submit_blob_write(this, u as _, c"Save Game Header".as_ptr(), [3u8; 0x128].as_ptr(), 0x128), S_OK);
        assert_eq!(submit_blob_write(this, u as _, c"Save Game Data".as_ptr(), b"hello".as_ptr(), 5), S_OK);
        let mut b = block(&mut seen, real_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        assert_eq!(submit_update_async(this, u as _, bp), S_OK);
        assert!(wait_callbacks(2), "the submit callback did not run within 3 s");
        let hr = submit_update_result(this, bp);
        println!("REAL ENGINE: XGameSaveSubmitUpdateResult -> {}", hx(hr));
        assert_eq!(hr, S_OK);
        close_update(this, u as _);

        let mut b = block(&mut seen, real_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        assert_eq!(read_blob_data_async(this, c as _, std::ptr::null(), 0, bp), S_OK);
        assert!(wait_callbacks(3), "the read callback did not run within 3 s");
        let need = (24 + 17 + 0x128) + (24 + 15 + 5);
        let mut buf = vec![0u8; need];
        let mut n = 0u32;
        let hr = read_blob_data_result(this, bp, need, buf.as_mut_ptr(), &mut n);
        println!("REAL ENGINE: XGameSaveReadBlobDataResult -> {} ({n} blobs)", hx(hr));
        assert_eq!((hr, n), (S_OK, 2));
        assert_eq!(blob_at(&buf, 0), ("Save Game Data".to_string(), b"hello".to_vec()));
        assert_eq!(blob_at(&buf, 1).1.len(), 0x128);

        let mut b = block(&mut seen, real_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        assert_eq!(get_remaining_quota_async(this, p, bp), S_OK);
        assert!(wait_callbacks(4), "the quota callback did not run within 3 s");
        let mut q = 0i64;
        assert_eq!(get_remaining_quota_result(this, bp, &mut q), S_OK);
        assert_eq!(q, QUOTA - 0x128 - 5);

        let mut b = block(&mut seen, real_callback);
        let bp = &mut *b as *mut Block as *mut c_void;
        assert_eq!(delete_container_async(this, p, c"Slot".as_ptr(), bp), S_OK);
        assert!(wait_callbacks(5), "the delete callback did not run within 3 s");
        let hr = delete_container_result(this, bp);
        println!("REAL ENGINE: XGameSaveDeleteContainerResult -> {}", hx(hr));
        assert_eq!(hr, S_OK);
        std::thread::sleep(std::time::Duration::from_millis(100));
        println!("REAL ENGINE: calls not cleaned up by the engine: {}", CALLS.lock().unwrap().len());
        close_container(this, c as _);
        close_provider(this, p);
        std::env::remove_var("BLACKBEBE_SAVES");
    }
}

fn manifest_strings(bytes: &[u8]) -> Vec<String> {
    let (mut at, mut out) = (0, Vec::new());
    while at + 4 <= bytes.len() {
        let n = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        at += 4;
        if at + n > bytes.len() {
            break;
        }
        out.push(String::from_utf8_lossy(&bytes[at..at + n]).into_owned());
        at += n;
    }
    out
}

#[test]
#[ignore]
fn older_layer_save_converted_in_scratch() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(from) = std::env::var_os("BLACKBEBE_H31_IMPORT_FROM").map(PathBuf::from) else {
        println!("IMPORT: BLACKBEBE_H31_IMPORT_FROM is not set: nothing done");
        return;
    };
    let dir = scratch("import");
    let config = from.file_name().unwrap().to_string_lossy().into_owned();
    let root = dir.join(encode(&config));
    for e in std::fs::read_dir(&from).unwrap().flatten().filter(|e| e.path().is_dir()) {
        let Some((_, version)) = std::fs::read_dir(e.path()).unwrap().flatten().filter_map(|v| Some((v.file_name().to_string_lossy().strip_prefix('v')?.parse::<u32>().ok()?, v.path()))).max() else { continue };
        let names = manifest_strings(&std::fs::read(version.join("manifest")).unwrap());
        assert!(names.len() >= 2, "a manifest with a container name and a display name");
        let to = root.join(encode(&names[0]));
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("display"), &names[1]).unwrap();
        for (k, blob) in names[2..].iter().enumerate() {
            std::fs::copy(version.join(k.to_string()), to.join(format!("b_{}", encode(blob)))).unwrap();
        }
        println!("IMPORT: {} -> container {:?} display {:?} blobs {:?}", version.display(), names[0], names[1], &names[2..]);
    }
    let this = std::ptr::null_mut();
    unsafe {
        std::env::set_var("BLACKBEBE_SAVES", &dir);
        let cconfig = CString::new(config.clone()).unwrap();
        let mut p = 0usize;
        assert_eq!(initialize_provider(this, std::ptr::null_mut(), cconfig.as_ptr(), false, &mut p), S_OK);
        let p = p as *mut c_void;
        let mut l = Listing::default();
        assert_eq!(enumerate_container_info(this, p, &mut l as *mut Listing as _, Some(on_container)), S_OK);
        println!("IMPORT: configuration {config}: the title would be told of {} containers (scratch copy {})", l.containers.len(), root.display());
        for (name, display, count, total, _, _) in &l.containers {
            let cname = CString::new(name.clone()).unwrap();
            let mut c = 0usize;
            assert_eq!(create_container(this, p, cname.as_ptr(), &mut c), S_OK);
            let mut b = Listing::default();
            assert_eq!(enumerate_blob_info(this, c as _, &mut b as *mut Listing as _, Some(on_blob)), S_OK);
            let need: usize = b.blobs.iter().map(|(n, s)| 24 + n.len() + 1 + *s as usize).sum();
            let mut buf = vec![0u8; need.max(1)];
            let mut n = 0u32;
            assert_eq!(read_blob_data(this, c as _, std::ptr::null(), &mut n, need, buf.as_mut_ptr()), S_OK);
            let read: Vec<String> = (0..n as usize).map(|k| blob_at(&buf, k)).map(|(bn, d)| format!("{bn:?} {} bytes", d.len())).collect();
            println!("IMPORT:   container {name:?} display {display:?} blobs {count} total {total}: {}", read.join(", "));
            close_container(this, c as _);
        }
        close_provider(this, p);
        std::env::remove_var("BLACKBEBE_SAVES");
    }
}
