use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

static SLOT: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicU64 = AtomicU64::new(0);
static EVENTS: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());
static ACTIVE: Mutex<BTreeMap<u32, Option<(Event, Instant)>>> = Mutex::new(BTreeMap::new());
const CAPACITY: usize = 4096;

fn rva() -> Option<usize> {
    static RVA: OnceLock<Option<usize>> = OnceLock::new();
    *RVA.get_or_init(|| {
        let value = std::env::var("BLACKBEBE_TRACE_SEMAPHORE_RVA").ok()?;
        usize::from_str_radix(value.trim().trim_start_matches("0x"), 16).ok()
    })
}

pub fn set_game(base: usize, size: usize) {
    let Some(offset) = rva() else { return };
    let Some(address) = base.checked_add(offset).filter(|_| offset.checked_add(8).is_some_and(|end| end <= size)) else {
        eprintln!("sync: semaphore handle RVA {offset:#x} is outside the title image");
        return;
    };
    SLOT.store(address, Relaxed);
    eprintln!("sync: tracing the semaphore handle stored at title+{offset:#x} ({address:#x})");
}

fn matches(handle: *mut c_void) -> bool {
    let slot = SLOT.load(Relaxed);
    if slot == 0 || handle.is_null() {
        return false;
    }
    let mut target = 0usize;
    let mut read = 0usize;
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
            GetCurrentProcess(), slot as *const _, (&mut target as *mut usize).cast(), 8, &mut read
        ) != 0 && read == 8 && target == handle as usize
    }
}

#[derive(Clone, Copy)]
struct Event {
    id: u64,
    thread: u32,
    handle: usize,
    operation: &'static str,
    argument: i64,
    time: u128,
    elapsed: u128,
    result: Option<(u32, u32)>,
    caller: usize,
}

struct Call {
    event: Event,
    started: Instant,
}

struct BlockingWait {
    thread: u32,
    id: u64,
}

impl BlockingWait {
    #[inline(never)]
    fn start(handle: *mut c_void, milliseconds: u32) -> Option<Self> {
        if SLOT.load(Relaxed) == 0 || milliseconds == 0 {
            return None;
        }
        static NEXT_WAIT: AtomicU64 = AtomicU64::new(0);
        let thread = unsafe { GetCurrentThreadId() };
        let mut caller = std::ptr::null_mut();
        unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(2, 1, &mut caller, std::ptr::null_mut()) };
        let mut active = ACTIVE.lock().unwrap();
        if active.len() >= 1024 && !active.contains_key(&thread) {
            return None;
        }
        let slot = active.entry(thread).or_default();
        if slot.is_some() {
            return None;
        }
        let id = NEXT_WAIT.fetch_add(1, Relaxed);
        *slot = Some((Event {
            id, thread, handle: handle as usize, operation: "WaitForSingleObject", argument: milliseconds as i64,
            time: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros(),
            elapsed: 0, result: None, caller: caller as usize,
        }, Instant::now()));
        Some(Self { thread, id })
    }
}

impl Drop for BlockingWait {
    fn drop(&mut self) {
        if let Some(slot) = ACTIVE.lock().unwrap().get_mut(&self.thread) {
            if slot.as_ref().is_some_and(|(event, _)| event.id == self.id) {
                *slot = None;
            }
        }
    }
}

fn record(event: Event) {
    let mut events = EVENTS.lock().unwrap();
    if events.len() == CAPACITY {
        events.pop_front();
    }
    events.push_back(event);
}

impl Call {
    #[inline(never)]
    fn start(handle: *mut c_void, operation: &'static str, argument: i64) -> Option<Self> {
        if !matches(handle) {
            return None;
        }
        let mut caller = std::ptr::null_mut();
        unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(2, 1, &mut caller, std::ptr::null_mut()) };
        let event = Event {
            id: NEXT.fetch_add(1, Relaxed),
            thread: unsafe { GetCurrentThreadId() },
            handle: handle as usize,
            operation,
            argument,
            time: SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros(),
            elapsed: 0,
            result: None,
            caller: caller as usize,
        };
        record(event);
        Some(Self { event, started: Instant::now() })
    }

    fn end(mut self, result: u32, error: u32) {
        self.event.time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros();
        self.event.elapsed = self.started.elapsed().as_micros();
        self.event.result = Some((result, error));
        record(self.event);
    }
}

#[inline(never)]
unsafe extern "system" fn wait(handle: *mut c_void, milliseconds: u32) -> u32 {
    let error = unsafe { GetLastError() };
    let call = Call::start(handle, "WaitForSingleObject", milliseconds as i64);
    let active = BlockingWait::start(handle, milliseconds);
    unsafe { SetLastError(error) };
    let result = unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(handle, milliseconds) };
    let error = unsafe { GetLastError() };
    drop(active);
    if let Some(call) = call { call.end(result, error); }
    unsafe { SetLastError(error) };
    result
}

#[inline(never)]
unsafe extern "system" fn release(handle: *mut c_void, count: i32, previous: *mut i32) -> i32 {
    let error = unsafe { GetLastError() };
    let call = Call::start(handle, "ReleaseSemaphore", count as i64);
    unsafe { SetLastError(error) };
    let result = unsafe { windows_sys::Win32::System::Threading::ReleaseSemaphore(handle, count, previous) };
    let error = unsafe { GetLastError() };
    if let Some(call) = call { call.end(result as u32, error); }
    unsafe { SetLastError(error) };
    result
}

pub fn redirect(name: &str) -> Option<usize> {
    rva()?;
    match name {
        "WaitForSingleObject" => Some(wait as *const () as usize),
        "ReleaseSemaphore" => Some(release as *const () as usize),
        _ => None,
    }
}

pub fn dump() {
    let active = ACTIVE.try_lock().ok().map(|active| active.values().filter_map(|entry| *entry).collect::<Vec<_>>()).unwrap_or_default();
    for (event, started) in active {
        let caller = crate::crash::place(event.caller);
        eprintln!("sync: active wait id={} thread={} handle={:#x} operation={} argument={} time_us={} elapsed_ms={:.3} caller={caller}", event.id, event.thread, event.handle, event.operation, event.argument, event.time, started.elapsed().as_secs_f64() * 1000.0);
    }
    let events = {
        let Ok(events) = EVENTS.try_lock() else { return };
        if events.is_empty() { return; }
        events.iter().copied().collect::<Vec<_>>()
    };
    eprintln!("sync: last {} semaphore trace records, {} calls observed", events.len(), NEXT.load(Relaxed));
    for event in events {
        let caller = crate::crash::place(event.caller);
        match event.result {
            None => eprintln!("sync: start id={} thread={} handle={:#x} operation={} argument={} time_us={} caller={caller}", event.id, event.thread, event.handle, event.operation, event.argument, event.time),
            Some((result, error)) => eprintln!("sync: end id={} thread={} handle={:#x} operation={} argument={} time_us={} elapsed_us={} result={result:#x} last_error={error:#x} caller={caller}", event.id, event.thread, event.handle, event.operation, event.argument, event.time, event.elapsed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semaphore_trace_preserves_native_results_counts_and_errors() {
        use windows_sys::Win32::System::Threading::{CreateSemaphoreW, ReleaseSemaphore, WaitForSingleObject};
        unsafe {
            let handle = CreateSemaphoreW(std::ptr::null(), 0, 1, std::ptr::null());
            let control = CreateSemaphoreW(std::ptr::null(), 0, 1, std::ptr::null());
            assert!(!handle.is_null() && !control.is_null());
            struct Restore(usize);
            impl Drop for Restore {
                fn drop(&mut self) { SLOT.store(self.0, Relaxed); }
            }
            let _restore = Restore(SLOT.swap((&handle as *const *mut c_void) as usize, Relaxed));
            for count in [2, 1, 1] {
                let mut expected_previous = -7;
                let mut actual_previous = -7;
                SetLastError(0x1234);
                let expected = ReleaseSemaphore(control, count, &mut expected_previous);
                let expected_error = GetLastError();
                SetLastError(0x1234);
                let actual = release(handle, count, &mut actual_previous);
                assert_eq!((actual, GetLastError(), actual_previous), (expected, expected_error, expected_previous));
            }
            for _ in 0..2 {
                SetLastError(0x5678);
                let expected = WaitForSingleObject(control, 0);
                let expected_error = GetLastError();
                SetLastError(0x5678);
                let actual = wait(handle, 0);
                assert_eq!((actual, GetLastError()), (expected, expected_error));
            }
            let events = EVENTS.lock().unwrap();
            assert!(events.iter().any(|e| e.handle == handle as usize && e.operation == "ReleaseSemaphore" && e.argument == 2 && e.result.is_some_and(|(r, _)| r == 0)));
            assert!(events.iter().any(|e| e.handle == handle as usize && e.operation == "WaitForSingleObject" && e.result.is_some_and(|(r, _)| r == 0)));
            assert!(events.iter().any(|e| e.handle == handle as usize && e.operation == "WaitForSingleObject" && e.result.is_some_and(|(r, _)| r == 258)));
            windows_sys::Win32::Foundation::CloseHandle(handle);
            windows_sys::Win32::Foundation::CloseHandle(control);
        }
    }
}
