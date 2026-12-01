
#![allow(non_snake_case)]

mod bcpack;
mod inflate;
mod admission;

use std::ffi::c_void;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::IntoRawHandle;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, Mutex, mpsc};

pub type HRESULT = i32;
pub const S_OK: HRESULT = 0;
pub const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
pub const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
pub const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
pub const E_PENDING: HRESULT = 0x8000_000A_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
pub const E_DSTORAGE_INVALID_QUEUE_CAPACITY: HRESULT = 0x8924_0003_u32 as i32;

const MIN_QUEUE_CAPACITY: u16 = 0x80;
const MAX_QUEUE_CAPACITY: u16 = 0x2000;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

impl Guid {
    pub const fn parse(s: &str) -> Guid {
        let b = s.as_bytes();
        const fn hex(c: u8) -> u64 {
            match c {
                b'0'..=b'9' => (c - b'0') as u64,
                b'a'..=b'f' => (c - b'a' + 10) as u64,
                b'A'..=b'F' => (c - b'A' + 10) as u64,
                _ => panic!("not hex"),
            }
        }
        const fn field(b: &[u8], from: usize, len: usize) -> u64 {
            let mut v = 0;
            let mut i = 0;
            while i < len {
                v = v * 16 + hex(b[from + i]);
                i += 1;
            }
            v
        }
        let mut tail = [0u8; 8];
        tail[0] = field(b, 19, 2) as u8;
        tail[1] = field(b, 21, 2) as u8;
        let mut i = 0;
        while i < 6 {
            tail[2 + i] = field(b, 24 + 2 * i, 2) as u8;
            i += 1;
        }
        Guid(field(b, 0, 8) as u32, field(b, 9, 4) as u16, field(b, 14, 4) as u16, tail)
    }
}

pub const IID_IUNKNOWN: Guid = Guid::parse("00000000-0000-0000-c000-000000000046");
pub const IID_FACTORY_X: Guid = Guid::parse("fb3b54ac-bf82-463a-b777-73195837864d");
pub const IID_FACTORY_X1: Guid = Guid::parse("c74c2a5b-1e43-46a5-a224-9116358e1118");
pub const IID_FACTORY_X2: Guid = Guid::parse("62959d11-d45f-4884-a0a3-f7862ea243ae");
pub const IID_FILE_X: Guid = Guid::parse("43704f9f-27c6-4a9f-8815-d16527894df4");
pub const IID_STATUS_ARRAY_X: Guid = Guid::parse("cd66d752-2786-44f7-9070-e2a6fdad3f1b");
pub const IID_QUEUE_X: Guid = Guid::parse("a3f6649a-8c2c-4b3a-8b6e-10186a04b9bc");
pub const IID_QUEUE_X1: Guid = Guid::parse("3c02cb0c-c050-4195-99a1-a1ce94ba33c5");
pub const IID_QUEUE_X2: Guid = Guid::parse("3af5c948-6297-426c-bffc-8f18959fb87b");

static TRACED: AtomicU32 = AtomicU32::new(0);

fn trace(line: std::fmt::Arguments) {
    if TRACED.fetch_add(1, Relaxed) < 300 {
        eprintln!("dstorage: {line}");
    }
}

pub static PATH_MAP: Mutex<Option<fn(&str) -> Option<String>>> = Mutex::new(None);

pub static FENCE_SIGNAL: Mutex<Option<fn(*mut c_void, u64)>> = Mutex::new(None);

#[repr(C)]
struct Object<T> {
    vtbl: *const c_void,
    refs: AtomicU32,
    iids: &'static [Guid],
    data: T,
}

fn new_object<T>(vtbl: *const c_void, iids: &'static [Guid], data: T) -> *mut Object<T> {
    Box::into_raw(Box::new(Object { vtbl, refs: AtomicU32::new(1), iids, data }))
}

unsafe extern "system" fn query_interface<T>(this: *mut Object<T>, iid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        if out.is_null() {
            return E_POINTER;
        }
        let iid = *iid;
        if iid == IID_IUNKNOWN || (*this).iids.contains(&iid) {
            (*this).refs.fetch_add(1, SeqCst);
            *out = this.cast();
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn add_ref<T>(this: *mut Object<T>) -> u32 {
    unsafe { (*this).refs.fetch_add(1, SeqCst) + 1 }
}

unsafe extern "system" fn release<T>(this: *mut Object<T>) -> u32 {
    unsafe {
        let left = (*this).refs.fetch_sub(1, SeqCst) - 1;
        if left == 0 {
            drop(Box::from_raw(this));
        }
        left
    }
}

unsafe fn hand_out<T>(object: *mut Object<T>, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        let hr = query_interface(object, riid, out);
        release(object);
        hr
    }
}

#[repr(C)]
struct FactoryVtbl {
    query_interface: unsafe extern "system" fn(*mut Object<()>, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Object<()>) -> u32,
    release: unsafe extern "system" fn(*mut Object<()>) -> u32,
    create_queue: unsafe extern "system" fn(*mut Object<()>, *const QueueDesc, *const Guid, *mut *mut c_void) -> HRESULT,
    open_file: unsafe extern "system" fn(*mut Object<()>, *const u16, *const Guid, *mut *mut c_void) -> HRESULT,
    create_status_array: unsafe extern "system" fn(*mut Object<()>, u32, *const u8, *const Guid, *mut *mut c_void) -> HRESULT,
    set_cpu_affinity: unsafe extern "system" fn(*mut Object<()>, u64) -> HRESULT,
    set_debug_flags: unsafe extern "system" fn(*mut Object<()>, u32),
    set_staging_buffer_size: unsafe extern "system" fn(*mut Object<()>, u32) -> HRESULT,
    get_stats: unsafe extern "system" fn(*mut Object<()>, *mut u8),
    create_queue1: unsafe extern "system" fn(*mut Object<()>, *const QueueDesc1, *const Guid, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct QueueDesc {
    pub source_type: u64,
    pub capacity: u16,
    pub priority: i8,
    pub name: *const u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct QueueDesc1 {
    pub desc: QueueDesc,
    pub options: u64,
}

unsafe extern "system" fn factory_add_ref(_: *mut Object<()>) -> u32 {
    2
}
unsafe extern "system" fn factory_release(_: *mut Object<()>) -> u32 {
    1
}

static FACTORY_VTBL: FactoryVtbl = FactoryVtbl {
    query_interface: query_interface::<()>,
    add_ref: factory_add_ref,
    release: factory_release,
    create_queue: factory_create_queue,
    open_file: factory_open_file,
    create_status_array: factory_create_status_array,
    set_cpu_affinity: factory_set_cpu_affinity,
    set_debug_flags: factory_set_debug_flags,
    set_staging_buffer_size: factory_set_staging_buffer_size,
    get_stats: factory_get_stats,
    create_queue1: factory_create_queue1,
};

static FACTORY_IIDS: [Guid; 3] = [IID_FACTORY_X, IID_FACTORY_X1, IID_FACTORY_X2];

struct FactoryPtr(*mut Object<()>);
unsafe impl Send for FactoryPtr {}
unsafe impl Sync for FactoryPtr {}

static FACTORY: std::sync::OnceLock<FactoryPtr> = std::sync::OnceLock::new();

fn factory() -> *mut Object<()> {
    FACTORY.get_or_init(|| FactoryPtr(new_object((&FACTORY_VTBL as *const FactoryVtbl).cast(), &FACTORY_IIDS, ()))).0
}

static REQUESTS: AtomicU64 = AtomicU64::new(0);
static SOURCE_BYTES: AtomicU64 = AtomicU64::new(0);
static DESTINATION_BYTES: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU32 = AtomicU32::new(0);
static OPEN_FILES: AtomicU32 = AtomicU32::new(0);
static UNSUPPORTED: AtomicU32 = AtomicU32::new(0);

pub unsafe extern "system" fn DStorageGetFactory(riid: *const Guid, ppv: *mut *mut c_void) -> HRESULT {
    let hr = unsafe { query_interface(factory(), riid, ppv) };
    trace(format_args!("DStorageGetFactory({:?}) -> {hr:#x}", unsafe { riid.as_ref() }));
    hr
}

unsafe extern "system" fn factory_create_queue(_: *mut Object<()>, desc: *const QueueDesc, riid: *const Guid, ppv: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
    unsafe { create_queue(*d, 0, riid, ppv) }
}

unsafe extern "system" fn factory_create_queue1(_: *mut Object<()>, desc: *const QueueDesc1, riid: *const Guid, ppv: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
    unsafe { create_queue(d.desc, d.options, riid, ppv) }
}

unsafe fn c_str(p: *const u8) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(p.cast()) }.to_string_lossy().into_owned()
}

unsafe fn w_str(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    unsafe {
        while *p.add(n) != 0 {
            n += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
    }
}

unsafe extern "system" fn factory_open_file(_: *mut Object<()>, path: *const u16, riid: *const Guid, ppv: *mut *mut c_void) -> HRESULT {
    let name = unsafe { w_str(path) };
    let pc = PATH_MAP.lock().unwrap().map(|m| m(&name)).flatten().unwrap_or_else(|| name.clone());
    let opened = std::fs::OpenOptions::new().read(true).share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ).open(&pc);
    trace(format_args!("OpenFile({name}) -> {}", if opened.is_ok() { "ok" } else { "failed" }));
    match opened {
        Ok(f) => {
            OPEN_FILES.fetch_add(1, Relaxed);
            let object = new_object((&FILE_VTBL as *const FileVtbl).cast(), &FILE_IIDS, FileData { file: Mutex::new(Some(Arc::new(f))), name: name.into() });
            unsafe { hand_out(object, riid, ppv) }
        }
        Err(e) => {
            if !ppv.is_null() {
                unsafe { *ppv = std::ptr::null_mut() };
            }
            e.raw_os_error().map(|c| (c as u32 & 0xFFFF) as i32 | 0x8007_0000_u32 as i32).unwrap_or(E_FAIL)
        }
    }
}

unsafe extern "system" fn factory_create_status_array(_: *mut Object<()>, capacity: u32, name: *const u8, riid: *const Guid, ppv: *mut *mut c_void) -> HRESULT {
    trace(format_args!("CreateStatusArray({capacity}, {})", unsafe { c_str(name) }));
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let object = new_object((&STATUS_VTBL as *const StatusVtbl).cast(), &STATUS_IIDS, StatusData { entries });
    unsafe { hand_out(object, riid, ppv) }
}

unsafe extern "system" fn factory_set_cpu_affinity(_: *mut Object<()>, affinity: u64) -> HRESULT {
    trace(format_args!("SetCpuAffinity({affinity:#x})"));
    S_OK
}

unsafe extern "system" fn factory_set_debug_flags(_: *mut Object<()>, flags: u32) {
    trace(format_args!("SetDebugFlags({flags:#x})"));
}

unsafe extern "system" fn factory_set_staging_buffer_size(_: *mut Object<()>, size: u32) -> HRESULT {
    trace(format_args!("SetStagingBufferSize({size:#x})"));
    S_OK
}

unsafe extern "system" fn factory_get_stats(_: *mut Object<()>, stats: *mut u8) {
    if stats.is_null() {
        return;
    }
    unsafe {
        std::ptr::write_bytes(stats, 0, 256);
        let normal = stats.add(48);
        (normal.add(24) as *mut u32).write_unaligned(REQUESTS.load(Relaxed) as u32);
        (normal.add(32) as *mut u64).write_unaligned(SOURCE_BYTES.load(Relaxed));
        (normal.add(40) as *mut u64).write_unaligned(DESTINATION_BYTES.load(Relaxed));
    }
}

struct FileData {
    file: Mutex<Option<Arc<std::fs::File>>>,
    name: Arc<str>,
}

#[repr(C)]
struct FileVtbl {
    query_interface: unsafe extern "system" fn(*mut Object<FileData>, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Object<FileData>) -> u32,
    release: unsafe extern "system" fn(*mut Object<FileData>) -> u32,
    close: unsafe extern "system" fn(*mut Object<FileData>),
    get_handle: unsafe extern "system" fn(*mut Object<FileData>) -> *mut c_void,
}

static FILE_IIDS: [Guid; 1] = [IID_FILE_X];
static FILE_VTBL: FileVtbl =
    FileVtbl { query_interface: query_interface::<FileData>, add_ref: add_ref::<FileData>, release: release::<FileData>, close: file_close, get_handle: file_get_handle };

unsafe extern "system" fn file_close(this: *mut Object<FileData>) {
    unsafe { (*this).data.file.lock().unwrap().take() };
}

unsafe extern "system" fn file_get_handle(this: *mut Object<FileData>) -> *mut c_void {
    unsafe { (*this).data.file.lock().unwrap().as_ref().and_then(|f| f.try_clone().ok()).map(|f| f.into_raw_handle()).unwrap_or(std::ptr::null_mut()) }
}

struct StatusData {
    entries: Vec<AtomicI32>,
}

#[repr(C)]
struct StatusVtbl {
    query_interface: unsafe extern "system" fn(*mut Object<StatusData>, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Object<StatusData>) -> u32,
    release: unsafe extern "system" fn(*mut Object<StatusData>) -> u32,
    is_complete: unsafe extern "system" fn(*mut Object<StatusData>, u32) -> bool,
    get_hresult: unsafe extern "system" fn(*mut Object<StatusData>, u32) -> HRESULT,
}

static STATUS_IIDS: [Guid; 1] = [IID_STATUS_ARRAY_X];
static STATUS_VTBL: StatusVtbl = StatusVtbl {
    query_interface: query_interface::<StatusData>,
    add_ref: add_ref::<StatusData>,
    release: release::<StatusData>,
    is_complete: status_is_complete,
    get_hresult: status_get_hresult,
};

unsafe extern "system" fn status_get_hresult(this: *mut Object<StatusData>, index: u32) -> HRESULT {
    unsafe { (&(*this).data.entries).get(index as usize).map(|e| e.load(SeqCst)).unwrap_or(E_INVALIDARG) }
}

unsafe extern "system" fn status_is_complete(this: *mut Object<StatusData>, index: u32) -> bool {
    unsafe { status_get_hresult(this, index) != E_PENDING }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Request {
    pub options: u64,
    pub destination: *mut u8,
    pub destination_page_offset: u16,
    pub _pad: [u8; 6],
    pub destination_size: u32,
    pub file: *mut c_void,
    pub file_offset: u64,
    pub source_size: u32,
    pub intermediate_size: u32,
    pub cancellation_tag: u64,
    pub name: *const u8,
}

const _: () = assert!(std::mem::size_of::<Request>() == 72);
const _: () = assert!(std::mem::offset_of!(Request, destination_size) == 24);
const _: () = assert!(std::mem::offset_of!(Request, file) == 32);
const _: () = assert!(std::mem::offset_of!(Request, source_size) == 48);
const _: () = assert!(std::mem::offset_of!(Request, name) == 64);
const _: () = assert!(std::mem::size_of::<QueueDesc>() == 24 && std::mem::size_of::<QueueDesc1>() == 32);

pub const OPT_ZLIB: u64 = 0x1;
pub const OPT_BCPACK_MASK: u64 = 0xF << 1;
pub const OPT_SWIZZLE_MASK: u64 = 0xFFFF << 5;
pub const OPT_DESTINATION_PHYSICAL: u64 = 0x20_0000;
pub const OPT_SOURCE_MEMORY: u64 = 0x40_0000;
pub const OPT_SOURCE_PHYSICAL: u64 = 0x80_0000;

enum Entry {
    Request(Request, Option<Arc<std::fs::File>>, Option<Arc<str>>),
    Status(usize, u32),
    Signal(usize, u64),
    Event(usize),
    Stop,
}

unsafe impl Send for Entry {}

struct QueueData {
    sender: Mutex<Option<mpsc::Sender<Entry>>>,
    pending: Mutex<Vec<Entry>>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    desc: QueueDesc,
    options: u64,
    error_event: usize,
    errors: Arc<Mutex<(u32, Vec<u8>)>>,
    name: String,
    admission: Arc<admission::Admission>,
}

impl Drop for QueueData {
    fn drop(&mut self) {
        if self.error_event != 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.error_event as *mut c_void) };
        }
    }
}

#[repr(C)]
struct QueueVtbl {
    query_interface: unsafe extern "system" fn(*mut Object<QueueData>, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Object<QueueData>) -> u32,
    release: unsafe extern "system" fn(*mut Object<QueueData>) -> u32,
    enqueue_request: unsafe extern "system" fn(*mut Object<QueueData>, *const Request),
    enqueue_status: unsafe extern "system" fn(*mut Object<QueueData>, *mut c_void, u32),
    enqueue_signal: unsafe extern "system" fn(*mut Object<QueueData>, *mut c_void, u64),
    submit: unsafe extern "system" fn(*mut Object<QueueData>),
    cancel_requests_with_tag: unsafe extern "system" fn(*mut Object<QueueData>, u64, u64),
    close: unsafe extern "system" fn(*mut Object<QueueData>),
    get_error_event: unsafe extern "system" fn(*mut Object<QueueData>) -> *mut c_void,
    retrieve_error_record: unsafe extern "system" fn(*mut Object<QueueData>, *mut u8),
    query: unsafe extern "system" fn(*mut Object<QueueData>, *mut u8),
    enqueue_set_event: unsafe extern "system" fn(*mut Object<QueueData>, *mut c_void),
    query1: unsafe extern "system" fn(*mut Object<QueueData>, *mut u8),
}

static QUEUE_IIDS: [Guid; 3] = [IID_QUEUE_X, IID_QUEUE_X1, IID_QUEUE_X2];
static QUEUE_VTBL: QueueVtbl = QueueVtbl {
    query_interface: query_interface::<QueueData>,
    add_ref: add_ref::<QueueData>,
    release: queue_release,
    enqueue_request: queue_enqueue_request,
    enqueue_status: queue_enqueue_status,
    enqueue_signal: queue_enqueue_signal,
    submit: queue_submit,
    cancel_requests_with_tag: queue_cancel,
    close: queue_close,
    get_error_event: queue_get_error_event,
    retrieve_error_record: queue_retrieve_error_record,
    query: queue_query,
    enqueue_set_event: queue_enqueue_set_event,
    query1: queue_query1,
};

unsafe fn create_queue(desc: QueueDesc, options: u64, riid: *const Guid, ppv: *mut *mut c_void) -> HRESULT {
    if !ppv.is_null() {
        unsafe { *ppv = std::ptr::null_mut() };
    }
    if !(MIN_QUEUE_CAPACITY..=MAX_QUEUE_CAPACITY).contains(&desc.capacity) {
        return E_DSTORAGE_INVALID_QUEUE_CAPACITY;
    }
    let name = unsafe { c_str(desc.name) };
    trace(format_args!("CreateQueue({name}, source {}, capacity {}, priority {}, options {options:#x})", desc.source_type, desc.capacity, desc.priority));
    let error_event = unsafe { windows_sys::Win32::System::Threading::CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) } as usize;
    if error_event == 0 {
        return hresult_of(&std::io::Error::last_os_error());
    }
    let errors = Arc::new(Mutex::new((0u32, vec![0u8; 656])));
    let (sender, receiver) = mpsc::channel::<Entry>();
    let worker_errors = errors.clone();
    let worker_name = name.clone();
    let admission = Arc::new(admission::Admission::new(desc.capacity));
    let worker_admission = admission.clone();
    let worker = match std::thread::Builder::new()
        .name(format!("dstorage {name}"))
        .spawn(move || work(receiver, worker_errors, error_event, worker_name, worker_admission))
    {
        Ok(worker) => worker,
        Err(error) => {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(error_event as *mut c_void) };
            return hresult_of(&error);
        }
    };
    let object = new_object(
        (&QUEUE_VTBL as *const QueueVtbl).cast(),
        &QUEUE_IIDS,
        QueueData { sender: Mutex::new(Some(sender)), pending: Mutex::new(Vec::new()), worker: Mutex::new(Some(worker)), desc, options, error_event, errors, name, admission },
    );
    unsafe {
        let hr = query_interface(object, riid, ppv);
        queue_release(object);
        hr
    }
}

unsafe extern "system" fn queue_release(this: *mut Object<QueueData>) -> u32 {
    unsafe {
        let left = (*this).refs.fetch_sub(1, SeqCst) - 1;
        if left == 0 {
            queue_close(this);
            drop(Box::from_raw(this));
        }
        left
    }
}

fn send(this: *mut Object<QueueData>, entry: Entry) {
    let q = unsafe { &(*this).data };
    let sender = loop {
        let sender = q.sender.lock().unwrap();
        let mut state = q.admission.state.lock().unwrap();
        if sender.is_none() || state.closed {
            if let Entry::Status(array, _) = entry {
                unsafe { release(array as *mut Object<StatusData>) };
            }
            return;
        }
        if state.used < q.admission.limit {
            state.used += 1;
            break sender;
        }
        drop(sender);
        state = q.admission.available.wait_while(state, |s| !s.closed && s.used >= q.admission.limit).unwrap();
        drop(state);
    };
    let sender = sender.as_ref().unwrap();
    let auto = q.options & 1 == 0;
    let threshold = (q.desc.capacity as usize / 2).max(1);
    let full = {
        let mut p = q.pending.lock().unwrap();
        p.push(entry);
        auto && p.len() >= threshold
    };
    if full {
        submit_pending(q, sender);
    }
}

fn submit_pending(q: &QueueData, sender: &mpsc::Sender<Entry>) {
    let mut pending = q.pending.lock().unwrap();
    for entry in pending.drain(..) {
        if let Err(mpsc::SendError(entry)) = sender.send(entry) {
            if let Entry::Status(array, _) = entry {
                unsafe { release(array as *mut Object<StatusData>) };
            }
            q.admission.complete();
        }
    }
}

fn submit(this: *mut Object<QueueData>) {
    let q = unsafe { &(*this).data };
    let sender = q.sender.lock().unwrap();
    if let Some(sender) = sender.as_ref() {
        submit_pending(q, sender);
    }
}

unsafe extern "system" fn queue_enqueue_request(this: *mut Object<QueueData>, request: *const Request) {
    let Some(r) = (unsafe { request.as_ref() }).copied() else { return };
    let from_file = r.options & OPT_SOURCE_MEMORY == 0;
    let (file, name) = if from_file && !r.file.is_null() {
        let f = r.file as *mut Object<FileData>;
        unsafe { ((*f).data.file.lock().unwrap().clone(), Some((*f).data.name.clone())) }
    } else {
        (None, None)
    };
    send(this, Entry::Request(r, file, name));
}

unsafe extern "system" fn queue_enqueue_status(this: *mut Object<QueueData>, array: *mut c_void, index: u32) {
    let a = array as *mut Object<StatusData>;
    unsafe {
        if let Some(e) = (&(*a).data.entries).get(index as usize) {
            e.store(E_PENDING, SeqCst);
        }
        add_ref(a);
    }
    send(this, Entry::Status(a as usize, index));
}

unsafe extern "system" fn queue_enqueue_signal(this: *mut Object<QueueData>, fence: *mut c_void, value: u64) {
    send(this, Entry::Signal(fence as usize, value));
}

unsafe extern "system" fn queue_enqueue_set_event(this: *mut Object<QueueData>, event: *mut c_void) {
    send(this, Entry::Event(event as usize));
}

unsafe extern "system" fn queue_submit(this: *mut Object<QueueData>) {
    submit(this);
}

unsafe extern "system" fn queue_cancel(this: *mut Object<QueueData>, mask: u64, value: u64) {
    trace(format_args!("CancelRequestsWithTag({mask:#x}, {value:#x}) on {} (requests already handed to the worker still run)", unsafe { &(*this).data.name }));
}

unsafe extern "system" fn queue_close(this: *mut Object<QueueData>) {
    let q = unsafe { &(*this).data };
    let mut worker = q.worker.lock().unwrap();
    {
        let mut sender = q.sender.lock().unwrap();
        if let Some(sender) = sender.take() {
            q.admission.close();
            submit_pending(q, &sender);
            let _ = sender.send(Entry::Stop);
        }
    }
    if let Some(worker) = worker.take() {
        let _ = worker.join();
    }
}

unsafe extern "system" fn queue_get_error_event(this: *mut Object<QueueData>) -> *mut c_void {
    unsafe {
        let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
        let mut event = std::ptr::null_mut();
        if windows_sys::Win32::Foundation::DuplicateHandle(process, (*this).data.error_event as *mut c_void, process, &mut event, 0, 0, windows_sys::Win32::Foundation::DUPLICATE_SAME_ACCESS) == 0 {
            return std::ptr::null_mut();
        }
        event
    }
}

unsafe extern "system" fn queue_retrieve_error_record(this: *mut Object<QueueData>, record: *mut u8) {
    if record.is_null() {
        return;
    }
    unsafe {
        let mut e = (*this).data.errors.lock().unwrap();
        std::ptr::copy_nonoverlapping(e.1.as_ptr(), record, 656);
        (record as *mut u32).write_unaligned(e.0);
        if e.0 == 0 {
            (record.add(12) as *mut i32).write_unaligned(-1);
        }
        e.0 = 0;
        e.1.fill(0);
        windows_sys::Win32::System::Threading::ResetEvent((*this).data.error_event as *mut c_void);
    }
}

unsafe fn query_into(this: *mut Object<QueueData>, info: *mut u8, with_options: bool) {
    if info.is_null() {
        return;
    }
    unsafe {
        let d = (*this).data.desc;
        std::ptr::copy_nonoverlapping((&d as *const QueueDesc).cast::<u8>(), info, 24);
        let at = if with_options {
            (info.add(24) as *mut u64).write_unaligned((*this).data.options);
            32
        } else {
            24
        };
        let pending = (*this).data.pending.lock().unwrap().len() as u16;
        (info.add(at) as *mut u16).write_unaligned((*this).data.admission.empty());
        (info.add(at + 2) as *mut u16).write_unaligned((d.capacity / 2).max(1).saturating_sub(pending).max(1));
    }
}

unsafe extern "system" fn queue_query(this: *mut Object<QueueData>, info: *mut u8) {
    unsafe { query_into(this, info, false) }
}

unsafe extern "system" fn queue_query1(this: *mut Object<QueueData>, info: *mut u8) {
    unsafe { query_into(this, info, true) }
}

fn hresult_of(e: &std::io::Error) -> HRESULT {
    e.raw_os_error().map(|c| (c as u32 & 0xFFFF) as i32 | 0x8007_0000_u32 as i32).unwrap_or(E_FAIL)
}

unsafe fn pages(array: *const usize, offset: usize, len: usize) -> Vec<usize> {
    let n = (offset + len).div_ceil(bb_xmem::KB64);
    unsafe { std::slice::from_raw_parts(array, n) }.to_vec()
}

fn run(r: &Request, file: Option<&std::fs::File>, inflater: &mut inflate::Inflater) -> Result<(u64, u64), HRESULT> {
    let bcpack = ((r.options & OPT_BCPACK_MASK) >> 1) as usize;
    if r.options & OPT_SWIZZLE_MASK != 0 {
        if UNSUPPORTED.fetch_add(1, Relaxed) == 0 {
            eprintln!("dstorage: a request asks for swizzling (options {:#x}), not written yet", r.options);
        }
        return Err(E_NOTIMPL);
    }
    if bcpack == 0 && r.options & OPT_ZLIB == 0 && r.source_size != r.destination_size {
        return Err(E_INVALIDARG);
    }
    let size = r.source_size as usize;
    let source: Vec<u8> = if r.options & OPT_SOURCE_MEMORY == 0 {
        let f = file.ok_or(E_INVALIDARG)?;
        let mut buffer = vec![0u8; size];
        let mut done = 0;
        while done < size {
            match f.seek_read(&mut buffer[done..], r.file_offset + done as u64) {
                Ok(0) => return Err(0x8007_0026_u32 as i32),
                Ok(n) => done += n,
                Err(e) => return Err(hresult_of(&e)),
            }
        }
        buffer
    } else if r.options & OPT_SOURCE_PHYSICAL != 0 {
        let offset = (r.file_offset & 0xFFFF) as usize;
        let list = unsafe { pages(r.file as *const usize, offset, size) };
        bb_xmem::physical::read_pages(&list, offset, size).ok_or(E_INVALIDARG)?
    } else {
        unsafe { std::slice::from_raw_parts(r.file as *const u8, size) }.to_vec()
    };
    let mut data: std::borrow::Cow<'_, [u8]> = std::borrow::Cow::Owned(source);
    if r.options & OPT_ZLIB != 0 {
        let expected = if bcpack != 0 { r.intermediate_size } else { r.destination_size } as usize;
        data = std::borrow::Cow::Borrowed(inflater.decompress(&data, expected)?);
    }
    if bcpack != 0 {
        data = std::borrow::Cow::Owned(bcpack::decompress(bcpack, &data, r.destination_size as usize)?);
    }
    let len = data.len();
    if len != r.destination_size as usize {
        return Err(E_FAIL);
    }
    if r.options & OPT_DESTINATION_PHYSICAL != 0 {
        let offset = r.destination_page_offset as usize;
        let list = unsafe { pages(r.destination as *const usize, offset, len) };
        if !bb_xmem::physical::write_pages(&list, offset, &data[..len]) {
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Relaxed) < 5 {
                let bad: Vec<String> = list.iter().filter(|p| bb_xmem::physical::page_pointer(**p).is_none()).take(4).map(|p| format!("{p:#x}")).collect();
                eprintln!("dstorage: a physical-page destination has pages Blackbebe does not hold: {} of {} entries, e.g. {bad:?} (offset {offset:#x}, {len} bytes)", list.iter().filter(|p| bb_xmem::physical::page_pointer(**p).is_none()).count(), list.len());
            }
            return Err(E_INVALIDARG);
        }
    } else if len != 0 {
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), r.destination, len) };
    }
    Ok((size as u64, len as u64))
}

fn work(receiver: mpsc::Receiver<Entry>, errors: Arc<Mutex<(u32, Vec<u8>)>>, error_event: usize, queue: String, admission: Arc<admission::Admission>) {
    let _exit = admission::WorkerExit(admission.clone());
    let mut failed: Option<HRESULT> = None;
    let mut inflater = inflate::Inflater::default();
    while let Ok(entry) = receiver.recv() {
        match entry {
            Entry::Request(r, file, name) => {
                let name = name.as_deref().unwrap_or("");
                REQUESTS.fetch_add(1, Relaxed);
                if let Ok(want) = std::env::var("BLACKBEBE_DS_TRACE") {
                    if name.contains(want.as_str()) {
                        eprintln!("dstorage: {name}+{:#x} {} -> {} bytes at {:p} (page offset {:#x}), options {:#x}", r.file_offset, r.source_size, r.destination_size, r.destination, r.destination_page_offset, r.options);
                    }
                }
                match run(&r, file.as_deref(), &mut inflater) {
                    Ok((s, d)) => {
                        SOURCE_BYTES.fetch_add(s, Relaxed);
                        DESTINATION_BYTES.fetch_add(d, Relaxed);
                    }
                    Err(hr) => {
                        ERRORS.fetch_add(1, Relaxed);
                        failed.get_or_insert(hr);
                        record_failure(&errors, error_event, hr, &r, name);
                        trace(format_args!("{queue}: request {name}+{:#x} ({} -> {} bytes, options {:#x}) failed {hr:#x}", r.file_offset, r.source_size, r.destination_size, r.options));
                    }
                }
                inflater.trim();
            }
            Entry::Status(array, index) => {
                let a = array as *mut Object<StatusData>;
                unsafe {
                    if let Some(e) = (&(*a).data.entries).get(index as usize) {
                        e.store(failed.take().unwrap_or(S_OK), SeqCst);
                    }
                    release(a);
                }
            }
            Entry::Signal(fence, value) => match *FENCE_SIGNAL.lock().unwrap() {
                Some(signal) => signal(fence as *mut c_void, value),
                None => trace(format_args!("{queue}: EnqueueSignal({fence:#x}, {value}) before any graphics device: not signalled")),
            },
            Entry::Event(event) => {
                unsafe { windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void) };
            }
            Entry::Stop => break,
        }
        admission.complete();
    }
}

fn record_failure(errors: &Mutex<(u32, Vec<u8>)>, event: usize, hr: HRESULT, r: &Request, file: &str) {
    let mut e = errors.lock().unwrap();
    e.0 += 1;
    if e.0 == 1 {
        let b = &mut e.1;
        b[8..12].copy_from_slice(&hr.to_le_bytes());
        b[12..16].copy_from_slice(&0i32.to_le_bytes());
        b[16..24].copy_from_slice(&r.options.to_le_bytes());
        b[24..32].copy_from_slice(&(r.destination as u64).to_le_bytes());
        b[32..36].copy_from_slice(&r.destination_size.to_le_bytes());
        for (i, w) in file.encode_utf16().take(259).enumerate() {
            b[36 + 2 * i..38 + 2 * i].copy_from_slice(&w.to_le_bytes());
        }
        b[560..568].copy_from_slice(&r.file_offset.to_le_bytes());
        b[568..576].copy_from_slice(&(r.file as u64).to_le_bytes());
        b[576..580].copy_from_slice(&r.source_size.to_le_bytes());
        b[584..592].copy_from_slice(&r.cancellation_tag.to_le_bytes());
    }
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void) };
}

pub fn export(name: &str) -> Option<usize> {
    Some(match name {
        "DStorageGetFactory" => DStorageGetFactory as *const () as usize,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submitted_entries_hold_capacity_until_completion_and_close_wakes_producers() {
        let timeout = std::time::Duration::from_secs(5);
        for close_full in [false, true] {
            let admission = Arc::new(admission::Admission::new(128));
            let worker_admission = admission.clone();
            let (sender, receiver) = mpsc::channel();
            let (observed, receive) = mpsc::channel();
            let (permit, gate) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let _exit = admission::WorkerExit(worker_admission.clone());
                while let Ok(entry) = receiver.recv() {
                    match entry {
                        Entry::Signal(_, value) => {
                            observed.send(value).unwrap();
                            gate.recv_timeout(timeout).unwrap();
                            worker_admission.complete();
                        }
                        Entry::Stop => break,
                        _ => panic!("unexpected queue entry"),
                    }
                }
            });
            let q = new_object(
                (&QUEUE_VTBL as *const QueueVtbl).cast(), &QUEUE_IIDS,
                QueueData {
                    sender: Mutex::new(Some(sender)), pending: Mutex::new(Vec::new()), worker: Mutex::new(Some(worker)),
                    desc: QueueDesc { source_type: 0, capacity: 128, priority: 0, name: std::ptr::null() },
                    options: 1, error_event: 0, errors: Arc::new(Mutex::new((0, vec![0; 656]))), name: String::new(), admission,
                },
            ) as usize;
            let empty = || unsafe {
                let mut info = [0u8; 28];
                queue_query(q as *mut Object<QueueData>, info.as_mut_ptr());
                u16::from_le_bytes(info[24..26].try_into().unwrap())
            };
            assert_eq!(empty(), 127);
            for value in 0..127 {
                send(q as *mut Object<QueueData>, Entry::Signal(0, value));
            }
            assert_eq!(empty(), 0);
            submit(q as *mut Object<QueueData>);
            assert_eq!(receive.recv_timeout(timeout).unwrap(), 0);
            assert_eq!(empty(), 0);
            let (started, ready) = mpsc::channel();
            let (finished, done) = mpsc::channel();
            let producer = std::thread::spawn(move || {
                started.send(()).unwrap();
                send(q as *mut Object<QueueData>, Entry::Signal(0, 127));
                finished.send(()).unwrap();
            });
            ready.recv_timeout(timeout).unwrap();
            assert!(matches!(done.recv_timeout(std::time::Duration::from_millis(25)), Err(mpsc::RecvTimeoutError::Timeout)));
            let closer = if close_full {
                Some(std::thread::spawn(move || unsafe { queue_close(q as *mut Object<QueueData>) }))
            } else {
                permit.send(()).unwrap();
                None
            };
            done.recv_timeout(timeout).unwrap();
            producer.join().unwrap();
            for _ in 0..127 {
                permit.send(()).unwrap();
            }
            if let Some(closer) = closer {
                closer.join().unwrap();
            } else {
                unsafe { queue_close(q as *mut Object<QueueData>) };
            }
            let rest: Vec<_> = receive.into_iter().collect();
            assert_eq!(rest, (1u64..if close_full { 127 } else { 128 }).collect::<Vec<_>>());
            assert_eq!(empty(), 127);
            unsafe { queue_release(q as *mut Object<QueueData>) };
        }
    }

    #[test]
    fn returned_file_and_error_handles_survive_independent_owners() {
        use std::os::windows::io::FromRawHandle;
        unsafe {
            let path = std::env::temp_dir().join(format!("bb-dstorage-handle-{}.bin", std::process::id()));
            std::fs::write(&path, b"owned file fixture").unwrap();
            let wide: Vec<_> = path.to_string_lossy().encode_utf16().chain([0]).collect();
            let mut file = std::ptr::null_mut();
            assert_eq!(factory_open_file(std::ptr::null_mut(), wide.as_ptr(), &IID_FILE_X, &mut file), S_OK);
            let file = file as *mut Object<FileData>;
            let first = file_get_handle(file);
            let second = file_get_handle(file);
            assert!(!first.is_null() && !second.is_null() && first != second);
            assert_ne!(windows_sys::Win32::Foundation::CloseHandle(first), 0);
            assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
            file_close(file);
            release(file);
            let second = std::fs::File::from_raw_handle(second);
            let mut bytes = [0u8; 18];
            assert_eq!(second.seek_read(&mut bytes, 0).unwrap(), bytes.len());
            assert_eq!(&bytes, b"owned file fixture");
            drop(second);
            std::fs::remove_file(path).unwrap();

            let desc = QueueDesc { source_type: 0, capacity: 128, priority: 0, name: std::ptr::null() };
            let mut q = std::ptr::null_mut();
            assert_eq!(create_queue(desc, 1, &IID_QUEUE_X, &mut q), S_OK);
            let q = q as *mut Object<QueueData>;
            let first = queue_get_error_event(q);
            let second = queue_get_error_event(q);
            assert!(!first.is_null() && !second.is_null() && first != second);
            assert_ne!(windows_sys::Win32::Foundation::CloseHandle(first), 0);
            assert_ne!(windows_sys::Win32::System::Threading::SetEvent((*q).data.error_event as *mut c_void), 0);
            queue_release(q);
            assert_eq!(windows_sys::Win32::System::Threading::WaitForSingleObject(second, 0), 0);
            assert_ne!(windows_sys::Win32::Foundation::CloseHandle(second), 0);
        }
    }

    #[test]
    fn request_output_sizes_are_checked_before_destination_writes() {
        let mut inflater = inflate::Inflater::default();
        let plain = vec![0x31u8; 257];
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        let mut destination = vec![0xCDu8; plain.len() + 1];
        let mut request = Request {
            options: OPT_SOURCE_MEMORY,
            destination: destination.as_mut_ptr(),
            destination_page_offset: 0,
            _pad: [0; 6],
            destination_size: plain.len() as u32,
            file: plain.as_ptr() as *mut c_void,
            file_offset: 0,
            source_size: plain.len() as u32,
            intermediate_size: 0,
            cancellation_tag: 0,
            name: std::ptr::null(),
        };
        for expected in [plain.len() - 1, plain.len() + 1] {
            request.destination_size = expected as u32;
            assert_eq!(run(&request, None, &mut inflater), Err(E_INVALIDARG));
            assert!(destination.iter().all(|&b| b == 0xCD));
        }
        request.options |= OPT_ZLIB;
        request.file = packed.as_ptr() as *mut c_void;
        request.source_size = packed.len() as u32;
        for expected in [plain.len() - 1, plain.len() + 1] {
            request.destination_size = expected as u32;
            assert_eq!(run(&request, None, &mut inflater), Err(E_FAIL));
            assert!(destination.iter().all(|&b| b == 0xCD));
        }
        request.destination_size = plain.len() as u32;
        assert_eq!(run(&request, None, &mut inflater), Ok((packed.len() as u64, plain.len() as u64)));
        assert_eq!(destination[..plain.len()], plain);
        assert_eq!(destination[plain.len()], 0xCD);
    }

    #[test]
    fn zlib_bcpack_requests_use_the_intermediate_size() {
        let mut inflater = inflate::Inflater::default();
        for (bc, block) in [(1usize, 8usize), (5, 16), (7, 16)] {
            let mut plain: Vec<u8> = (0..256 * block).map(|i| ((i * 2654435761usize) >> 13) as u8 & 15).collect();
            if bc == 7 {
                for b in plain.chunks_mut(16) {
                    b[0] = 0x40;
                }
            }
            let packed = match bcpack::compress(bc, &plain) {
                Ok(packed) => packed,
                Err(E_NOTIMPL) => return,
                Err(hr) => panic!("BC{bc} compress {hr:#x}"),
            };
            let source = miniz_oxide::deflate::compress_to_vec_zlib(&packed, 6);
            let mut destination = vec![0xCDu8; plain.len() + 1];
            let mut request = Request {
                options: OPT_SOURCE_MEMORY | OPT_ZLIB | ((bc as u64) << 1),
                destination: destination.as_mut_ptr(),
                destination_page_offset: 0,
                _pad: [0; 6],
                destination_size: plain.len() as u32,
                file: source.as_ptr() as *mut c_void,
                file_offset: 0,
                source_size: source.len() as u32,
                intermediate_size: packed.len() as u32,
                cancellation_tag: 0,
                name: std::ptr::null(),
            };
            assert_eq!(run(&request, None, &mut inflater), Ok((source.len() as u64, plain.len() as u64)), "BC{bc}");
            assert_eq!(destination[..plain.len()], plain, "BC{bc}");
            assert_eq!(destination[plain.len()], 0xCD);
            destination.fill(0xCD);
            request.intermediate_size += 1;
            assert_eq!(run(&request, None, &mut inflater), Err(E_FAIL));
            assert!(destination.iter().all(|&b| b == 0xCD));
        }
    }

    #[test]
    fn queue_close_waits_for_worker_exit_and_preserves_pending_order() {
        let (sender, receiver) = mpsc::channel();
        let (stopped, observed) = mpsc::channel();
        let (finish, exit) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut values = Vec::new();
            while let Ok(entry) = receiver.recv() {
                match entry {
                    Entry::Signal(fence, value) => values.push((fence, value)),
                    Entry::Stop => {
                        stopped.send(values).unwrap();
                        exit.recv().unwrap();
                        break;
                    }
                    _ => panic!("unexpected queue entry"),
                }
            }
        });
        let q = new_object(
            (&QUEUE_VTBL as *const QueueVtbl).cast(),
            &QUEUE_IIDS,
            QueueData {
                sender: Mutex::new(Some(sender)),
                pending: Mutex::new(vec![Entry::Signal(1, 2), Entry::Signal(3, 4)]),
                worker: Mutex::new(Some(worker)),
                desc: QueueDesc { source_type: 0, capacity: 128, priority: 0, name: std::ptr::null() },
                options: 1,
                error_event: 0,
                errors: Arc::new(Mutex::new((0, vec![0; 656]))),
                name: String::new(),
                admission: Arc::new(admission::Admission::new(128)),
            },
        ) as usize;
        let (done, returned) = mpsc::channel();
        let closer = std::thread::spawn(move || {
            unsafe { queue_close(q as *mut Object<QueueData>) };
            done.send(()).unwrap();
        });
        let timeout = std::time::Duration::from_secs(5);
        assert_eq!(observed.recv_timeout(timeout).unwrap(), [(1, 2), (3, 4)]);
        assert!(matches!(returned.try_recv(), Err(mpsc::TryRecvError::Empty)));
        send(q as *mut Object<QueueData>, Entry::Signal(5, 6));
        assert!(unsafe { (*(q as *mut Object<QueueData>)).data.pending.lock().unwrap().is_empty() });
        finish.send(()).unwrap();
        returned.recv_timeout(timeout).unwrap();
        closer.join().unwrap();
        unsafe {
            queue_close(q as *mut Object<QueueData>);
            queue_release(q as *mut Object<QueueData>);
        }
    }

    #[test]
    fn retrieving_errors_starts_a_new_failure_interval() {
        unsafe {
            let desc = QueueDesc { source_type: 0, capacity: 128, priority: 2, name: std::ptr::null() };
            let mut q = std::ptr::null_mut();
            assert_eq!(create_queue(desc, 1, &IID_QUEUE_X, &mut q), S_OK);
            let q = q as *mut Object<QueueData>;
            let data = &(*q).data;
            let event = queue_get_error_event(q);
            let request = Request {
                options: 0,
                destination: std::ptr::null_mut(),
                destination_page_offset: 0,
                _pad: [0; 6],
                destination_size: 0,
                file: std::ptr::null_mut(),
                file_offset: 0,
                source_size: 0,
                intermediate_size: 0,
                cancellation_tag: 0,
                name: std::ptr::null(),
            };
            let mut record = [0u8; 656];
            let word = |record: &[u8], at: usize| i32::from_le_bytes(record[at..at + 4].try_into().unwrap());
            record_failure(&data.errors, data.error_event, E_FAIL, &request, "first");
            record_failure(&data.errors, data.error_event, E_INVALIDARG, &request, "second");
            assert_eq!(windows_sys::Win32::System::Threading::WaitForSingleObject(event, 0), 0);
            queue_retrieve_error_record(q, record.as_mut_ptr());
            assert_eq!(word(&record, 0), 2);
            assert_eq!(word(&record, 8), E_FAIL);
            assert_eq!(word(&record, 12), 0);
            assert_eq!(windows_sys::Win32::System::Threading::WaitForSingleObject(event, 0), 258);
            record_failure(&data.errors, data.error_event, E_INVALIDARG, &request, "third");
            assert_eq!(windows_sys::Win32::System::Threading::WaitForSingleObject(event, 0), 0);
            queue_retrieve_error_record(q, record.as_mut_ptr());
            assert_eq!(word(&record, 0), 1);
            assert_eq!(word(&record, 8), E_INVALIDARG);
            queue_retrieve_error_record(q, record.as_mut_ptr());
            assert_eq!(word(&record, 0), 0);
            assert_eq!(word(&record, 12), -1);
            queue_release(q);
            windows_sys::Win32::Foundation::CloseHandle(event);
        }
    }

    #[test]
    fn guids_parse_as_the_header_writes_them() {
        assert_eq!(IID_FACTORY_X2, Guid(0x62959d11, 0xd45f, 0x4884, [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae]));
    }

    #[test]
    fn a_queue_reads_files_in_order() {
        let dir = std::env::temp_dir().join("bb-dstorage-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("data.bin");
        let plain: Vec<u8> = (0..100_000u32).map(|i| (i * 7) as u8).collect();
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&plain, 6);
        let mut contents = plain.clone();
        contents.extend_from_slice(&packed);
        std::fs::write(&path, &contents).unwrap();
        unsafe {
            let mut f: *mut c_void = std::ptr::null_mut();
            assert_eq!(DStorageGetFactory(&IID_FACTORY_X2, &mut f), S_OK);
            let factory = &*(*(f as *const *const FactoryVtbl));
            let desc = QueueDesc { source_type: 0, capacity: 128, priority: 0, name: c"test".as_ptr().cast() };
            let mut q: *mut c_void = std::ptr::null_mut();
            assert_eq!((factory.create_queue)(f.cast(), &desc, &IID_QUEUE_X, &mut q), S_OK);
            let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
            let mut file: *mut c_void = std::ptr::null_mut();
            assert_eq!((factory.open_file)(f.cast(), wide.as_ptr(), &IID_FILE_X, &mut file), S_OK);
            let mut s: *mut c_void = std::ptr::null_mut();
            assert_eq!((factory.create_status_array)(f.cast(), 4, std::ptr::null(), &IID_STATUS_ARRAY_X, &mut s), S_OK);
            let queue = &*(*(q as *const *const QueueVtbl));
            let status = &*(*(s as *const *const StatusVtbl));
            let mut a = vec![0u8; plain.len()];
            let mut b = vec![0u8; plain.len()];
            let mut r = Request {
                options: 0,
                destination: a.as_mut_ptr(),
                destination_page_offset: 0,
                _pad: [0; 6],
                destination_size: plain.len() as u32,
                file,
                file_offset: 0,
                source_size: plain.len() as u32,
                intermediate_size: 0,
                cancellation_tag: 0,
                name: std::ptr::null(),
            };
            (queue.enqueue_request)(q.cast(), &r);
            r.options = OPT_ZLIB;
            r.destination = b.as_mut_ptr();
            r.file_offset = plain.len() as u64;
            r.source_size = packed.len() as u32;
            (queue.enqueue_request)(q.cast(), &r);
            (queue.enqueue_status)(q.cast(), s, 2);
            (queue.submit)(q.cast());
            let start = std::time::Instant::now();
            while !(status.is_complete)(s.cast(), 2) {
                assert!(start.elapsed().as_secs() < 10);
                std::thread::yield_now();
            }
            assert_eq!((status.get_hresult)(s.cast(), 2), S_OK);
            assert!(a == plain && b == plain);
            ((*(*(q as *const *const QueueVtbl))).release)(q.cast());
        }
    }

    #[test]
    fn requests_start_at_submit() {
        unsafe {
            let mut f: *mut c_void = std::ptr::null_mut();
            assert_eq!(DStorageGetFactory(&IID_FACTORY_X2, &mut f), S_OK);
            let factory = &*(*(f as *const *const FactoryVtbl));
            let desc = QueueDesc { source_type: 1, capacity: 128, priority: 0, name: c"submit".as_ptr().cast() };
            let mut q: *mut c_void = std::ptr::null_mut();
            assert_eq!((factory.create_queue)(f.cast(), &desc, &IID_QUEUE_X, &mut q), S_OK);
            let mut s: *mut c_void = std::ptr::null_mut();
            assert_eq!((factory.create_status_array)(f.cast(), 1, std::ptr::null(), &IID_STATUS_ARRAY_X, &mut s), S_OK);
            let queue = &*(*(q as *const *const QueueVtbl));
            let status = &*(*(s as *const *const StatusVtbl));
            let mut source = vec![1u8; 4096];
            let mut dest = vec![0u8; 4096];
            let r = Request {
                options: OPT_SOURCE_MEMORY,
                destination: dest.as_mut_ptr(),
                destination_page_offset: 0,
                _pad: [0; 6],
                destination_size: 4096,
                file: source.as_mut_ptr().cast(),
                file_offset: 0,
                source_size: 4096,
                intermediate_size: 0,
                cancellation_tag: 0,
                name: std::ptr::null(),
            };
            (queue.enqueue_request)(q.cast(), &r);
            (queue.enqueue_status)(q.cast(), s, 0);
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!(status.is_complete)(s.cast(), 0), "nothing starts before Submit");
            source.fill(2);
            (queue.submit)(q.cast());
            let start = std::time::Instant::now();
            while !(status.is_complete)(s.cast(), 0) {
                assert!(start.elapsed().as_secs() < 10);
                std::thread::yield_now();
            }
            assert_eq!((status.get_hresult)(s.cast(), 0), S_OK);
            assert!(dest.iter().all(|b| *b == 2), "the request read the memory as it was at Submit");
            ((*(*(q as *const *const QueueVtbl))).release)(q.cast());
        }
    }
}
