
use crate::HRESULT;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const ORIGIN: u32 = 0;
const S_FALSE: HRESULT = 1;

#[derive(Default)]
struct Pace {
    interval_us: u32,
    period: u32,
    start: Option<Instant>,
    offset_us: u32,
    ticks: u64,
    ancillary: Vec<usize>,
    vblank_ancillary: Vec<usize>,
    consumed: u64,
    late: u64,
    waits: u64,
    tokens: u64,
    presented: u64,
    history: std::collections::VecDeque<Record>,
}

#[derive(Clone, Copy, Default)]
struct Record {
    token: u64,
    origin: i64,
    present_call: i64,
    present_return: i64,
    gpu_done: i64,
    flip: i64,
}

const HISTORY: usize = 17;

pub fn qpc() -> i64 {
    let mut t = 0i64;
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
    t
}

fn record_origin(p: &mut Pace, token: u64) {
    if p.history.len() == HISTORY {
        p.history.pop_front();
    }
    p.history.push_back(Record { token, origin: qpc(), ..Default::default() });
}

fn with_record(token: u64, f: impl FnOnce(&mut Record)) {
    let mut p = clock().pace.lock().unwrap();
    if let Some(r) = p.history.iter_mut().find(|r| r.token == token) {
        f(r);
    }
}

pub fn present_called(token: u64, call: i64, ret: i64) {
    with_record(token, |r| {
        r.present_call = call;
        r.present_return = ret;
    });
}

struct Clock {
    pace: Mutex<Pace>,
    tick: Condvar,
}

fn clock() -> &'static Clock {
    static C: OnceLock<Clock> = OnceLock::new();
    C.get_or_init(|| {
        let c = Clock { pace: Mutex::new(Pace::default()), tick: Condvar::new() };
        std::thread::Builder::new().name("blackbebe frame clock".into()).spawn(run).expect("the frame clock thread");
        c
    })
}

fn run() {
    loop {
        let wait = {
            let p = clock().pace.lock().unwrap();
            match p.start {
                Some(start) if p.interval_us > 0 => {
                    let next = start + Duration::from_micros(p.interval_us as u64 * (p.ticks + 1) + p.offset_us as u64);
                    next.saturating_duration_since(Instant::now())
                }
                _ => Duration::from_millis(5),
            }
        };
        std::thread::sleep(wait);
        let mut p = clock().pace.lock().unwrap();
        if p.start.is_some() && p.interval_us > 0 {
            p.ticks += 1;
            for &e in p.ancillary.iter().chain(&p.vblank_ancillary) {
                unsafe { windows_sys::Win32::System::Threading::SetEvent(e as *mut core::ffi::c_void) };
            }
            clock().tick.notify_all();
        }
    }
}

pub fn presented(token: u64, gpu_done: i64, flip: i64) {
    with_record(token, |r| {
        r.gpu_done = gpu_done;
        r.flip = flip;
    });
    let mut p = clock().pace.lock().unwrap();
    p.presented += 1;
    clock().tick.notify_all();
}

pub fn report(frames: u64) {
    let mut p = clock().pace.lock().unwrap();
    let (late, waits) = (std::mem::take(&mut p.late), std::mem::take(&mut p.waits));
    crate::report(format_args!(
        "frame pacing over the last {frames} frames: {waits} origin waits, {late} found it already signalled (title late); interval {} us, period {}, frames in flight {}",
        p.interval_us,
        p.period,
        p.tokens.saturating_sub(p.presented)
    ));
}

pub fn current_token() -> u64 {
    clock().pace.lock().unwrap().tokens
}

pub unsafe extern "system" fn set_frame_interval_x(_device: *mut crate::object::Header, _output: *mut core::ffi::c_void, length_us: u32, period: u32, flags: u32) -> HRESULT {
    crate::trace(format_args!("SetFrameIntervalX({length_us} us, period {period}, flags {flags:#x})"));
    if length_us == 0 || !(1..=4).contains(&period) {
        return crate::E_INVALIDARG;
    }
    let mut p = clock().pace.lock().unwrap();
    let first = p.interval_us == 0;
    p.interval_us = length_us;
    p.period = period;
    if first || p.start.is_none() { S_FALSE } else { 0 }
}

#[repr(C)]
pub struct ObjectList {
    pub count: u32,
    pub objects: *const usize,
}

unsafe fn handles(list: *const ObjectList) -> Vec<usize> {
    unsafe { list.as_ref().map(|l| std::slice::from_raw_parts(l.objects, l.count as usize).to_vec()).unwrap_or_default() }
}

pub unsafe extern "system" fn schedule_frame_event_x(_device: *mut crate::object::Header, event: u32, offset_us: u32, list: *const ObjectList, flags: u32) -> HRESULT {
    let objects = unsafe { handles(list) };
    crate::trace(format_args!("ScheduleFrameEventX(type {event}, offset {offset_us} us, {} ancillary, flags {flags:#x})", objects.len()));
    let mut p = clock().pace.lock().unwrap();
    if p.interval_us == 0 {
        return crate::E_INVALIDARG;
    }
    match event {
        ORIGIN => {
            p.offset_us = offset_us;
            p.ancillary = objects;
            if p.start.is_none() {
                p.start = Some(Instant::now());
                p.ticks = 0;
                p.consumed = 0;
            }
        }
        _ => p.vblank_ancillary = objects,
    }
    0
}

#[repr(C)]
pub struct WaitList {
    pub count: u32,
    pub objects: *const usize,
    pub signaled_index: *mut u32,
}

pub unsafe extern "system" fn wait_frame_event_x(_device: *mut crate::object::Header, event: u32, timeout_ms: u32, list: *const WaitList, flags: u32, token: *mut u64) -> HRESULT {
    let _t = crate::timing::timed(crate::timing::WAIT_FRAME);
    let deadline = (timeout_ms != 0xFFFF_FFFF).then(|| Instant::now() + Duration::from_millis(timeout_ms as u64));
    let c = clock();
    let mut p = c.pace.lock().unwrap();
    if p.start.is_none() {
        return crate::E_INVALIDARG;
    }
    let late_rule = std::env::var_os("BLACKBEBE_PACE_LATE").is_none_or(|v| v != "0");
    let seen = if event == ORIGIN && late_rule { p.consumed } else { p.ticks };
    if event == ORIGIN {
        p.waits += 1;
        if p.ticks > seen {
            p.late += 1;
        }
    }
    loop {
        let in_flight = p.tokens.saturating_sub(p.presented);
        let ready = p.ticks > seen && (event != ORIGIN || in_flight < p.period as u64);
        if ready {
            break;
        }
        let left = match deadline {
            Some(d) => match d.checked_duration_since(Instant::now()) {
                Some(l) if !l.is_zero() => l,
                _ => {
                    if event == ORIGIN && flags & 0x2 != 0 && !token.is_null() {
                        p.tokens += 1;
                        let t = p.tokens;
                        record_origin(&mut p, t);
                        unsafe { token.write(p.tokens) };
                    }
                    if let Some(l) = unsafe { list.as_ref() } {
                        if !l.signaled_index.is_null() {
                            unsafe { l.signaled_index.write(0xFFFF_FFFF) };
                        }
                    }
                    return S_FALSE;
                }
            },
            None => Duration::from_millis(100),
        };
        p = c.tick.wait_timeout(p, left).unwrap().0;
    }
    if event == ORIGIN {
        p.consumed = p.ticks;
        p.tokens += 1;
        let t = p.tokens;
        record_origin(&mut p, t);
        if !token.is_null() {
            unsafe { token.write(p.tokens) };
        }
    }
    if let Some(l) = unsafe { list.as_ref() } {
        if !l.signaled_index.is_null() {
            unsafe { l.signaled_index.write(0xFFFF_FFFE) };
        }
    }
    0
}

const STATISTICS_SIZE: usize = 56;
const TYPE_FRAME_INTERVAL: u32 = 0x1;
const TYPE_FRAME_EVENT: u32 = 0x2;
const TYPE_RENDER: u32 = 0x100;
const TYPE_PRESENT: u32 = 0x1000;
const TYPE_DISPLAY: u32 = 0x10000;
const TYPE_INPUT: u32 = 0x100000;

fn entry(entries: &mut Vec<[u8; STATISTICS_SIZE]>, ty: u32) -> &mut [u8; STATISTICS_SIZE] {
    let mut e = [0u8; STATISTICS_SIZE];
    e[0..4].copy_from_slice(&ty.to_le_bytes());
    entries.push(e);
    entries.last_mut().unwrap()
}

fn put(e: &mut [u8; STATISTICS_SIZE], at: usize, v: &[u8]) {
    e[at..at + v.len()].copy_from_slice(v);
}

pub unsafe extern "system" fn get_frame_statistics_x(_device: *mut crate::object::Header, token: u64, types: u32, count: *mut u32, out: *mut u8) -> HRESULT {
    let known = TYPE_FRAME_INTERVAL | TYPE_FRAME_EVENT | TYPE_RENDER | TYPE_PRESENT | TYPE_DISPLAY | TYPE_INPUT;
    if count.is_null() || types == 0 || types & !known != 0 {
        return crate::E_INVALIDARG;
    }
    let (r, interval_us, period, offset_us, issued) = {
        let p = clock().pace.lock().unwrap();
        (p.history.iter().find(|r| r.token == token).copied(), p.interval_us, p.period, p.offset_us, p.tokens)
    };
    if token == 0 || token > issued {
        return crate::E_INVALIDARG;
    }
    let Some(r) = r else { return S_FALSE };
    let mut entries: Vec<[u8; STATISTICS_SIZE]> = Vec::new();
    if types & TYPE_FRAME_INTERVAL != 0 {
        let e = entry(&mut entries, TYPE_FRAME_INTERVAL);
        put(e, 8, &interval_us.to_le_bytes());
        put(e, 12, &period.to_le_bytes());
    }
    if types & TYPE_FRAME_EVENT != 0 {
        let e = entry(&mut entries, TYPE_FRAME_EVENT);
        put(e, 16, &r.origin.to_le_bytes());
        put(e, 24, &r.origin.to_le_bytes());
        put(e, 32, &r.origin.to_le_bytes());
        put(e, 40, &offset_us.to_le_bytes());
    }
    if types & TYPE_RENDER != 0 && r.gpu_done != 0 {
        let e = entry(&mut entries, TYPE_RENDER);
        put(e, 16, &r.gpu_done.to_le_bytes());
        put(e, 24, &(r.gpu_done - r.present_call.max(r.origin)).max(0).to_le_bytes());
    }
    if types & TYPE_PRESENT != 0 && r.present_call != 0 {
        let e = entry(&mut entries, TYPE_PRESENT);
        e[9] = 1;
        e[10] = 1;
        put(e, 16, &r.present_call.to_le_bytes());
        put(e, 24, &r.present_return.to_le_bytes());
        put(e, 32, &r.present_return.to_le_bytes());
        put(e, 40, &r.gpu_done.to_le_bytes());
        put(e, 50, &1u16.to_le_bytes());
    }
    if types & TYPE_DISPLAY != 0 && r.flip != 0 {
        let e = entry(&mut entries, TYPE_DISPLAY);
        put(e, 16, &r.flip.to_le_bytes());
        put(e, 24, &r.flip.to_le_bytes());
    }
    unsafe {
        let room = *count as usize;
        if out.is_null() || room == 0 {
            *count = entries.len() as u32;
        } else {
            let n = room.min(entries.len());
            for (i, e) in entries.iter().take(n).enumerate() {
                std::ptr::copy_nonoverlapping(e.as_ptr(), out.add(i * STATISTICS_SIZE), STATISTICS_SIZE);
            }
            *count = n as u32;
        }
    }
    if entries.is_empty() { S_FALSE } else { 0 }
}
