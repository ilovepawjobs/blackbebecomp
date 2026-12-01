
use crate::HRESULT;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

const ORIGIN: u32 = 0;
const DISPLAY_VBLANK: u32 = 1;
const DISPLAY_FLIP: u32 = 2;
const DISABLE_SIGNAL: u32 = 1;
const S_FALSE: HRESULT = 1;

#[derive(Default)]
struct FlipEvent {
    host_owned: bool,
    scheduled: bool,
    enabled: bool,
    signals: u64,
    consumed: u64,
    ancillary: Vec<usize>,
}

impl FlipEvent {
    fn enable_host(&mut self) -> bool {
        if self.scheduled {
            return false;
        }
        self.host_owned = true;
        true
    }

    fn schedule(&mut self, ancillary: Vec<usize>, enabled: bool) {
        self.scheduled = true;
        self.enabled = enabled;
        self.ancillary = ancillary;
        if !enabled {
            self.consumed = self.signals;
        }
    }

    fn signal_host_flip(&mut self) -> bool {
        if !self.host_owned || !self.enabled {
            return false;
        }
        self.signals = self.signals.saturating_add(1);
        true
    }

    fn pending(&self) -> bool {
        self.host_owned && self.enabled && self.signals > self.consumed
    }
}

#[derive(Default)]
struct EarlyOrigins {
    reserved_through: u64,
    pending: std::collections::BTreeMap<u64, u64>,
    retired_through: u64,
    out_of_order: std::collections::BTreeSet<u64>,
}

impl EarlyOrigins {
    fn reserve(&mut self, token: u64, ticks: u64, seen: u64) {
        let target = ticks.max(seen.saturating_add(1)).max(self.reserved_through.saturating_add(1));
        self.pending.insert(token, target);
        self.reserved_through = target;
    }

    fn retire(&mut self, token: u64) {
        if token > self.retired_through {
            self.out_of_order.insert(token);
            while self.out_of_order.remove(&self.retired_through.saturating_add(1)) {
                self.retired_through += 1;
            }
        }
    }

    fn ready(&self, token: u64, ticks: u64, period: u32) -> bool {
        self.pending.get(&token).is_none_or(|&target| {
            ticks >= target && token.saturating_sub(self.retired_through).saturating_sub(1) < u64::from(period)
        })
    }

    fn admit(&mut self, token: u64) -> Option<u64> {
        self.pending.remove(&token)
    }
}

fn exact_early_origin() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BLACKBEBE_EXACT_EARLY_ORIGIN").is_some_and(|v| v == "1"))
}

#[derive(Default)]
struct Pace {
    interval_us: u32,
    period: u32,
    start: Option<Instant>,
    offset_us: u32,
    ticks: u64,
    ancillary: Vec<usize>,
    vblank_ancillary: Vec<usize>,
    scheduled_events: u8,
    flip: FlipEvent,
    early: EarlyOrigins,
    consumed: u64,
    late: u64,
    waits: u64,
    tokens: u64,
    presented: u64,
    history: std::collections::VecDeque<Record>,
}

impl Pace {
    fn event_scheduled(&self, event: u32) -> bool {
        event <= DISPLAY_FLIP && self.scheduled_events & (1 << event) != 0
    }

    fn set_event_schedule(&mut self, event: u32, offset_us: u32, ancillary: Vec<usize>, enabled: bool) {
        let bit = 1 << event;
        if enabled {
            self.scheduled_events |= bit;
        } else {
            self.scheduled_events &= !bit;
        }
        match event {
            ORIGIN => {
                self.offset_us = offset_us;
                self.ancillary = ancillary;
                if self.start.is_none() {
                    self.start = Some(Instant::now());
                    self.ticks = 0;
                    self.consumed = 0;
                }
            }
            DISPLAY_VBLANK => self.vblank_ancillary = ancillary,
            DISPLAY_FLIP => self.flip.schedule(ancillary, enabled),
            _ => unreachable!(),
        }
    }

    fn tick_ancillary(&self) -> impl Iterator<Item = &usize> {
        self.ancillary.iter().chain(&self.vblank_ancillary)
            .chain(self.flip.ancillary.iter().filter(|_| !self.flip.host_owned))
    }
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

fn record_origin(p: &mut Pace, token: u64, signaled: bool) {
    if p.history.len() == HISTORY {
        p.history.pop_front();
    }
    p.history.push_back(Record { token, origin: if signaled { qpc() } else { 0 }, ..Default::default() });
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

pub fn wait_early_present_origin(token: u64) -> HRESULT {
    if token == 0 || !exact_early_origin() { return 0; }
    let deadline = Instant::now() + Duration::from_secs(30);
    let clock = clock();
    let mut pace = clock.pace.lock().unwrap();
    loop {
        if pace.early.ready(token, pace.ticks, pace.period) {
            if let Some(target) = pace.early.admit(token) {
                pace.consumed = pace.consumed.max(target);
                if let Some(record) = pace.history.iter_mut().find(|r| r.token == token) {
                    record.origin = qpc();
                }
            }
            return 0;
        }
        let now = Instant::now();
        if now >= deadline { return crate::E_FAIL; }
        let left = deadline.saturating_duration_since(now).min(Duration::from_millis(100));
        pace = clock.tick.wait_timeout(pace, left).unwrap().0;
        drop(pace);
        if let Some(device) = crate::device::device() {
            if let Err(error) = unsafe { crate::device::state(device).pc.GetDeviceRemovedReason() } {
                return error.code().0;
            }
        } else {
            return crate::E_FAIL;
        }
        pace = clock.pace.lock().unwrap();
    }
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
        if let Some(start) = p.start.filter(|_| p.interval_us > 0) {
            if exact_early_origin() {
                let elapsed = Duration::from_micros(p.interval_us as u64 * (p.ticks + 1) + p.offset_us as u64);
                if Instant::now().saturating_duration_since(start) < elapsed { continue; }
            }
            p.ticks += 1;
            for &e in p.tick_ancillary() {
                unsafe { windows_sys::Win32::System::Threading::SetEvent(e as *mut core::ffi::c_void) };
            }
            clock().tick.notify_all();
        }
    }
}

pub fn presented(token: u64, gpu_done: i64, flip: i64, host_ok: bool) {
    let c = clock();
    let mut p = c.pace.lock().unwrap();
    let synthetic_flip = !p.flip.host_owned;
    if let Some(record) = p.history.iter_mut().find(|r| r.token == token) {
        record.gpu_done = gpu_done;
        if synthetic_flip {
            record.flip = flip;
        }
    }
    p.presented += 1;
    if exact_early_origin() && host_ok && !p.flip.host_owned && token <= p.tokens {
        p.early.retire(token);
    }
    c.tick.notify_all();
}

pub fn enable_host_display_flip_events() -> bool {
    clock().pace.lock().unwrap().flip.enable_host()
}

pub fn display_flipped(token: u64, flip_qpc: i64) {
    if flip_qpc <= 0 {
        return;
    }
    let c = clock();
    let mut p = c.pace.lock().unwrap();
    if !p.flip.host_owned {
        return;
    }
    if let Some(record) = p.history.iter_mut().find(|r| r.token == token) {
        record.flip = flip_qpc;
    }
    if exact_early_origin() && token <= p.tokens {
        p.early.retire(token);
        c.tick.notify_all();
    }
    if p.flip.signal_host_flip() {
        for &e in &p.flip.ancillary {
            unsafe { windows_sys::Win32::System::Threading::SetEvent(e as *mut core::ffi::c_void) };
        }
        c.tick.notify_all();
    }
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
    unsafe { list.as_ref().filter(|l| l.count != 0).map(|l| std::slice::from_raw_parts(l.objects, l.count as usize).to_vec()).unwrap_or_default() }
}

pub unsafe extern "system" fn schedule_frame_event_x(_device: *mut crate::object::Header, event: u32, offset_us: u32, list: *const ObjectList, flags: u32) -> HRESULT {
    let enabled = flags & DISABLE_SIGNAL == 0;
    let mut p = clock().pace.lock().unwrap();
    if p.interval_us == 0 || event > DISPLAY_FLIP || (!enabled && event == ORIGIN)
        || (event != ORIGIN && !p.event_scheduled(ORIGIN))
    {
        return crate::E_INVALIDARG;
    }
    let objects = if enabled { unsafe { handles(list) } } else { Vec::new() };
    crate::trace(format_args!("ScheduleFrameEventX(type {event}, offset {offset_us} us, {} ancillary, flags {flags:#x})", objects.len()));
    p.set_event_schedule(event, offset_us, objects, enabled);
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
    if !p.event_scheduled(event) {
        return crate::E_INVALIDARG;
    }
    let late_rule = std::env::var_os("BLACKBEBE_PACE_LATE").is_none_or(|v| v != "0");
    let seen = if event == ORIGIN && late_rule { p.consumed } else { p.ticks };
    let exact = event == ORIGIN && exact_early_origin();
    if event == ORIGIN {
        p.waits += 1;
        if p.ticks > seen {
            p.late += 1;
        }
    }
    loop {
        let in_flight = p.tokens.saturating_sub(p.presented);
        let ready = if event == DISPLAY_FLIP && p.flip.host_owned {
            p.flip.pending()
        } else {
            let after = if exact { seen.max(p.early.reserved_through) } else { seen };
            p.ticks > after && (event != ORIGIN || in_flight < p.period as u64)
        };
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
                        if exact {
                            let ticks = p.ticks;
                            p.early.reserve(t, ticks, seen);
                        }
                        record_origin(&mut p, t, !exact);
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
    if event == DISPLAY_FLIP && p.flip.host_owned {
        p.flip.consumed = p.flip.signals;
    }
    if event == ORIGIN {
        p.consumed = p.ticks;
        p.tokens += 1;
        let t = p.tokens;
        record_origin(&mut p, t, true);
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
    if types & TYPE_FRAME_EVENT != 0 && r.origin != 0 {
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

#[cfg(test)]
mod tests {
    use super::{EarlyOrigins, FlipEvent, Pace};

    #[test]
    fn early_tokens_have_distinct_origins_and_do_not_spend_their_own_slot() {
        let mut origin = EarlyOrigins::default();
        origin.reserve(1, 100, 100);
        origin.reserve(2, 100, 100);
        assert!(origin.ready(3, 100, 1));
        assert_eq!(origin.reserved_through, 102);
        assert!(!origin.ready(1, 100, 1));
        assert!(origin.ready(1, 101, 1));
        assert_eq!(origin.admit(1), Some(101));
        assert!(!origin.ready(2, 102, 1));
        origin.retire(1);
        assert!(origin.ready(2, 102, 1));
        assert_eq!(origin.admit(2), Some(102));
    }

    #[test]
    fn queued_retirements_cannot_hide_an_older_missing_frame() {
        let mut origin = EarlyOrigins::default();
        origin.reserve(4, 101, 100);
        origin.retire(3);
        origin.retire(2);
        origin.retire(3);
        assert_eq!(origin.retired_through, 0);
        assert!(!origin.ready(4, 101, 3));
        origin.retire(1);
        assert_eq!(origin.retired_through, 3);
        assert!(origin.ready(4, 101, 3));
    }

    #[test]
    fn host_flip_cannot_be_signaled_by_a_frame_tick_or_queue_ack() {
        let mut pace = Pace::default();
        assert!(pace.flip.enable_host());
        pace.flip.schedule(vec![42], true);
        pace.ticks = 3;
        pace.presented = 1;
        assert!(!pace.flip.pending());
        assert!(pace.flip.signal_host_flip());
        assert!(pace.flip.pending());
        pace.flip.consumed = pace.flip.signals;
        assert!(!pace.flip.pending());
    }

    #[test]
    fn only_observed_display_completion_releases_a_flip_wait() {
        use super::{DISABLE_SIGNAL, DISPLAY_FLIP, DISPLAY_VBLANK, ORIGIN, S_FALSE, display_flipped, enable_host_display_flip_events, presented, schedule_frame_event_x, set_frame_interval_x, wait_frame_event_x};
        use std::ptr::{null, null_mut};
        assert!(enable_host_display_flip_events());
        unsafe {
            assert_eq!(set_frame_interval_x(null_mut(), null_mut(), 33_333, 3, 0), S_FALSE);
            let poll = |event| wait_frame_event_x(null_mut(), event, 0, null(), 0, null_mut());
            assert_eq!(schedule_frame_event_x(null_mut(), DISPLAY_FLIP, 0, null(), 0), crate::E_INVALIDARG);
            assert_eq!(schedule_frame_event_x(null_mut(), ORIGIN, 0, null(), 0), 0);
            assert_eq!(schedule_frame_event_x(null_mut(), ORIGIN, 0, null(), DISABLE_SIGNAL), crate::E_INVALIDARG);
            assert_eq!(poll(DISPLAY_FLIP), crate::E_INVALIDARG);
            assert_eq!(poll(DISPLAY_VBLANK), crate::E_INVALIDARG);
            assert_eq!(schedule_frame_event_x(null_mut(), DISPLAY_VBLANK, 0, null(), 0), 0);
            assert_eq!(schedule_frame_event_x(null_mut(), DISPLAY_FLIP, 0, null(), 0), 0);
            assert_eq!(poll(DISPLAY_FLIP), S_FALSE);
            presented(1, 100, 120, true);
            assert_eq!(poll(DISPLAY_FLIP), S_FALSE);
            display_flipped(1, 0);
            assert_eq!(poll(DISPLAY_FLIP), S_FALSE);
            display_flipped(1, 130);
            assert_eq!(poll(DISPLAY_FLIP), 0);
            assert_eq!(poll(DISPLAY_FLIP), S_FALSE);
            display_flipped(1, 150);
            assert_eq!(schedule_frame_event_x(null_mut(), DISPLAY_FLIP, 0, null(), DISABLE_SIGNAL), 0);
            assert_eq!(poll(DISPLAY_FLIP), crate::E_INVALIDARG);
            assert_eq!(poll(DISPLAY_VBLANK), S_FALSE);
            assert_eq!(schedule_frame_event_x(null_mut(), DISPLAY_FLIP, 0, null(), 0), 0);
            assert_eq!(poll(DISPLAY_FLIP), S_FALSE);
        }
    }

    #[test]
    fn fallback_frame_event_schedules_keep_each_ancillary_list_separate() {
        use super::{DISPLAY_FLIP, DISPLAY_VBLANK, ORIGIN};
        let mut pace = Pace::default();
        assert!(!pace.event_scheduled(DISPLAY_FLIP));
        assert!(!pace.event_scheduled(DISPLAY_VBLANK));
        pace.set_event_schedule(ORIGIN, 0, vec![1], true);
        pace.set_event_schedule(DISPLAY_VBLANK, 0, vec![2], true);
        pace.set_event_schedule(DISPLAY_FLIP, 0, vec![3], true);
        assert!(pace.event_scheduled(DISPLAY_FLIP));
        assert_eq!(pace.tick_ancillary().copied().collect::<Vec<_>>(), [1, 2, 3]);
        pace.set_event_schedule(DISPLAY_FLIP, 0, vec![], false);
        assert!(!pace.event_scheduled(DISPLAY_FLIP));
        assert!(pace.event_scheduled(DISPLAY_VBLANK));
        assert_eq!(pace.tick_ancillary().copied().collect::<Vec<_>>(), [1, 2]);
        pace.set_event_schedule(DISPLAY_FLIP, 0, vec![4], true);
        pace.set_event_schedule(DISPLAY_VBLANK, 0, vec![], false);
        assert!(!pace.event_scheduled(DISPLAY_VBLANK));
        assert!(pace.event_scheduled(DISPLAY_FLIP));
        assert_eq!(pace.tick_ancillary().copied().collect::<Vec<_>>(), [1, 4]);
    }

    #[test]
    fn host_flip_requires_enabled_schedule_and_cannot_switch_after_schedule() {
        let mut flip = FlipEvent::default();
        assert!(flip.enable_host());
        assert!(!flip.signal_host_flip());
        flip.schedule(vec![], false);
        assert!(!flip.signal_host_flip());
        flip.schedule(vec![], true);
        assert!(flip.signal_host_flip());
        let mut legacy = FlipEvent::default();
        legacy.schedule(vec![], true);
        assert!(!legacy.enable_host());
        assert!(!legacy.signal_host_flip());
    }
}
