use std::collections::HashMap;
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

#[derive(Default)]
struct Probe {
    target: AtomicUsize,
    calls: AtomicUsize,
}

impl Probe {
    const fn new() -> Self {
        Self { target: AtomicUsize::new(0), calls: AtomicUsize::new(0) }
    }

    fn sample(&self) -> Option<usize> {
        let n = self.calls.fetch_add(1, Relaxed).wrapping_add(1);
        (n != 0 && (n <= 8 || n.is_power_of_two())).then_some(n)
    }
}

static OPEN: Probe = Probe::new();
static SUBMIT: Probe = Probe::new();
static SYNC: Probe = Probe::new();
static WAIT: Probe = Probe::new();
static NEXT: Probe = Probe::new();
static GOTO: Probe = Probe::new();
static REGISTRATION_ID: AtomicUsize = AtomicUsize::new(1);
static READY: Probe = Probe::new();
static LOOP: Probe = Probe::new();
static REGISTER: Probe = Probe::new();
static CLOSE: Probe = Probe::new();

#[derive(Clone)]
struct Plane {
    address: usize,
    pitch: usize,
}

fn tracing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BLACKBEBE_TRACE_BINK").is_some_and(|v| v == "1"))
}

fn tracing_lifecycle() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BLACKBEBE_TRACE_BINK_LIFECYCLE").is_some_and(|v| v == "1"))
}

fn tracing_progress() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| tracing_lifecycle() && std::env::var_os("BLACKBEBE_TRACE_BINK_PROGRESS").is_some_and(|v| v == "1"))
}

fn lifecycle_site() -> (usize, String) {
    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
    let error = unsafe { GetLastError() };
    let stack = crate::crash::here();
    let mut title = stack.split(" <- ").filter(|frame| frame.contains(".exe+") && !frame.starts_with("blackbebe.exe+")).take(8).peekable();
    let caller = if title.peek().is_some() { title.collect::<Vec<_>>().join(" <- ") } else { stack };
    unsafe { SetLastError(error) };
    (NEXT_ID.fetch_add(1, Relaxed).wrapping_add(1), caller)
}

fn refresh() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BLACKBEBE_BINK_REFRESH").is_some_and(|v| v == "1"))
}

#[derive(Default)]
struct CompletionClock {
    first: Option<Instant>,
    last: Option<Instant>,
    max_gap: Duration,
}

impl CompletionClock {
    fn record(&mut self, now: Instant) {
        self.first.get_or_insert(now);
        if let Some(last) = self.last.replace(now) {
            self.max_gap = self.max_gap.max(now.saturating_duration_since(last));
        }
    }

    fn elapsed_ms(&self, now: Instant) -> (Option<u128>, Option<u128>, u128) {
        let age = |time| now.saturating_duration_since(time).as_millis();
        (self.first.map(age), self.last.map(age), self.max_gap.as_millis())
    }
}

#[derive(Default)]
struct PlaybackProgress {
    loop_calls: usize,
    clock_ready: usize,
    clock_wait: usize,
    advances: usize,
    submissions: usize,
    last_submit: Option<i32>,
    last_title_gate: Option<TitleGate>,
}

#[derive(Debug, PartialEq, Eq)]
struct TitleGate {
    initialized: bool,
    state: u8,
    requested_mode: bool,
    requested: u32,
    tick: u32,
    divisor: u32,
    end: u32,
}

fn title_gate_from_bytes(bytes: &[u8; 0x58]) -> TitleGate {
    TitleGate {
        initialized: bytes[0] != 0,
        state: bytes[0x10],
        requested_mode: bytes[0x38] != 0,
        requested: u32_at(bytes, 0x3c),
        tick: u32_at(bytes, 0x0c),
        divisor: u32_at(bytes, 0x40),
        end: u32_at(bytes, 0x54),
    }
}

fn title_gate(handle: usize, descriptor: usize) -> Option<TitleGate> {
    let object = descriptor.checked_sub(0x58)?;
    if usize::from_le_bytes(read::<8>(object.checked_add(0x50)?)?) != handle {
        return None;
    }
    Some(title_gate_from_bytes(&read::<0x58>(object.checked_add(0x1b4)?)?))
}

fn note_progress(handle: usize, f: impl FnOnce(&mut PlaybackProgress)) {
    if !tracing_progress() {
        return;
    }
    let saved = unsafe { GetLastError() };
    if let Some(movie) = movies().lock().unwrap_or_else(|e| e.into_inner()).get_mut(&handle) {
        f(&mut movie.progress);
    }
    unsafe { SetLastError(saved) };
}

struct Movie {
    registration: usize,
    descriptor: usize,
    frames: Vec<[Plane; 5]>,
    completed: usize,
    seek_completed: usize,
    requests: u8,
    clock: CompletionClock,
    progress: PlaybackProgress,
}

fn movies() -> &'static Mutex<HashMap<usize, Movie>> {
    static MOVIES: OnceLock<Mutex<HashMap<usize, Movie>>> = OnceLock::new();
    MOVIES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read<const N: usize>(address: usize) -> Option<[u8; N]> {
    if address == 0 {
        return None;
    }
    let mut buffer = [0; N];
    let mut copied = 0;
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), address as *const _, buffer.as_mut_ptr().cast(), N, &mut copied) };
    (ok != 0 && copied == N).then_some(buffer)
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn registered(descriptor: usize) -> Option<Vec<[Plane; 5]>> {
    let count = u32::from_le_bytes(read::<4>(descriptor)?) as usize;
    if !(1..=3).contains(&count) {
        return None;
    }
    let mut frames = Vec::with_capacity(count);
    for f in 0..count {
        let bytes = read::<0x50>(descriptor.checked_add(0x18 + f * 0x50)?)?;
        frames.push(std::array::from_fn(|i| {
            let at = i * 0x10;
            let address = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()) as usize;
            let pitch = u32_at(&bytes, at + 0xc) as usize;
            Plane { address, pitch }
        }));
    }
    Some(frames)
}

fn slot(descriptor: usize) -> Option<usize> {
    Some(u32::from_le_bytes(read::<4>(descriptor.checked_add(0x14)?)?) as usize)
}

#[derive(Clone, Copy)]
struct FrameCursor {
    registration: usize,
    descriptor: usize,
    previous: usize,
    count: usize,
}

fn current_slot(handle: usize) -> Option<FrameCursor> {
    let (registration, descriptor, count) = {
        let movies = movies().lock().unwrap_or_else(|e| e.into_inner());
        let movie = movies.get(&handle)?;
        (movie.registration, movie.descriptor, movie.frames.len())
    };
    Some(FrameCursor { registration, descriptor, previous: slot(descriptor)?, count })
}

fn async_work(handle: usize) -> bool {
    handle.checked_add(0xf0).and_then(read::<32>).is_some_and(|words| words.iter().any(|&b| b != 0))
}

fn completed_slot(previous: usize, count: usize, next: Option<usize>, pending_single_slot: bool) -> Option<usize> {
    if !(1..=3).contains(&count) || previous >= count || (count == 1 && !pending_single_slot) {
        return None;
    }
    next.filter(|&index| index == (previous + 1) % count)
}

fn stream_frame_numbers(header: [u8; 20]) -> (u32, u32, u32) {
    (u32_at(&header, 8), u32_at(&header, 12), u32_at(&header, 16))
}

fn nominal_ms(frames: u32, numerator: u32, denominator: u32) -> Option<u128> {
    if frames == 0 || numerator == 0 || denominator == 0 {
        return None;
    }
    Some(u128::from(frames) * u128::from(denominator) * 1000 / u128::from(numerator))
}

fn stream_position(total: u32, current: u32, previous: u32) -> &'static str {
    if total == 0 || current == 0 || current > total || previous > total {
        "unknown"
    } else if previous == total {
        if current == total { "last-selected-and-previous" } else { "wrapped-or-repositioned" }
    } else if current == total {
        "last-selected"
    } else {
        "before-last"
    }
}

fn note_completed(handle: usize, before: FrameCursor, pending_single_slot: bool) {
    let FrameCursor { registration, descriptor, previous, count } = before;
    let Some(next) = completed_slot(previous, count, slot(descriptor), pending_single_slot) else { return };
    let (n, planes, following) = {
        let mut movies = movies().lock().unwrap_or_else(|e| e.into_inner());
        let Some(movie) = movies.get_mut(&handle).filter(|m| m.descriptor == descriptor && m.registration == registration) else { return };
        if tracing_lifecycle() {
            movie.clock.record(Instant::now());
        }
        movie.completed = movie.completed.saturating_add(1);
        let n = movie.completed;
        let Some(planes) = movie.frames.get(previous).cloned() else { return };
        let following = (next != previous).then(|| movie.frames.get(next).cloned()).flatten();
        (n, planes, following)
    };
    if refresh() {
        for p in planes.iter().chain(following.iter().flatten()).filter(|p| p.pitch != 0) {
            bb_d3d12::draw::mark_cpu_texture_write(p.address);
        }
    }
    if !tracing() || (n > 3 && !n.is_power_of_two()) {
        return;
    }
    let frame = bb_d3d12::present::PRESENTS.load(Relaxed);
    let mut has_pixels = false;
    let samples: Vec<String> = planes.iter().filter(|p| p.address != 0 && p.pitch >= 32).map(|p| {
        match read::<32>(p.address) {
            Some(bytes) => {
                let nonzero = bytes.iter().filter(|&&b| b != 0).count();
                has_pixels |= nonzero != 0;
                format!("{:#x}:{}:{nonzero}/32", p.address, p.pitch)
            }
            None => format!("{:#x}:{}:unreadable", p.address, p.pitch),
        }
    }).collect();
    log(format_args!("decoded planes handle={handle:#x} completed={n} present={frame} slot={previous}->Some({next}) [{}]", samples.join(", ")));
    if let Some(planes) = following.as_ref() {
        let samples: Vec<String> = planes.iter().filter(|p| p.address != 0 && p.pitch >= 32).map(|p| {
            match read::<32>(p.address) {
                Some(bytes) => {
                    let nonzero = bytes.iter().filter(|&&b| b != 0).count();
                    has_pixels |= nonzero != 0;
                    format!("{:#x}:{}:{nonzero}/32", p.address, p.pitch)
                }
                None => format!("{:#x}:{}:unreadable", p.address, p.pitch),
            }
        }).collect();
        log(format_args!("following planes handle={handle:#x} completed={n} present={frame} slot=Some({next}) [{}]", samples.join(", ")));
    }
    static CAPTURE: OnceLock<bool> = OnceLock::new();
    static REQUESTED: AtomicUsize = AtomicUsize::new(0);
    if has_pixels && *CAPTURE.get_or_init(|| std::env::var_os("BLACKBEBE_TRACE_BINK_FRAMES").is_some_and(|v| v == "1")) {
        let request = {
            let mut movies = movies().lock().unwrap_or_else(|e| e.into_inner());
            movies.get_mut(&handle).filter(|m| m.descriptor == descriptor && m.registration == registration).is_some_and(|m| {
                let allowed = m.requests == 0 || (m.requests == 1 && n >= 8) || (m.requests == 2 && n >= 64);
                if !allowed || REQUESTED.try_update(Relaxed, Relaxed, |count| (count < 8).then(|| count + 1)).is_err() {
                    return false;
                }
                m.requests += 1;
                true
            })
        };
        if request {
            bb_d3d12::framenotes::request_next_frame();
            log(format_args!("frame capture requested for handle={handle:#x} after present={frame}"));
            for p in planes.iter().filter(|p| p.address != 0 && p.pitch >= 32) {
                let offset = p.address % 65536;
                let aliases = bb_xmem::physical::aliases_of(p.address);
                let text: Vec<String> = aliases.iter().take(12).map(|base| format!("{:#x}", base + offset)).collect();
                log(format_args!("frame plane aliases for {:#x}: [{}]", p.address, text.join(", ")));
            }
        }
    }
}

#[derive(Clone, Copy)]
struct SeekCursor {
    buffers: FrameCursor,
    frames: u32,
    native_decoded: u32,
}

fn seek_cursor(handle: usize) -> Option<SeekCursor> {
    let buffers = current_slot(handle)?;
    let native_descriptor = usize::from_le_bytes(read::<8>(handle.checked_add(0xb0)?)?);
    if native_descriptor != buffers.descriptor {
        return None;
    }
    let frames = u32::from_le_bytes(read::<4>(handle.checked_add(0x08)?)?);
    let native_decoded = u32::from_le_bytes(read::<4>(handle.checked_add(0x630)?)?);
    Some(SeekCursor { buffers, frames, native_decoded })
}

fn seek_writes(before: SeekCursor, after: SeekCursor) -> Option<(u32, u8)> {
    let a = before.buffers;
    let b = after.buffers;
    if a.registration != b.registration || a.descriptor != b.descriptor || a.count != b.count ||
        !(1..=3).contains(&a.count) || a.previous >= a.count || b.previous >= b.count || before.frames != after.frames {
        return None;
    }
    let new_frames = after.native_decoded.checked_sub(before.native_decoded)?;
    if new_frames == 0 || new_frames > before.frames || (a.previous + new_frames as usize % a.count) % a.count != b.previous {
        return None;
    }
    let mut written = 0u8;
    for offset in 0..a.count.min(new_frames as usize) {
        written |= 1 << ((a.previous + offset) % a.count);
    }
    Some((new_frames, written))
}

fn note_seek(handle: usize, before: SeekCursor) {
    let Some(after) = seek_cursor(handle) else { return };
    let Some((new_frames, written)) = seek_writes(before, after) else { return };
    let (planes, total) = {
        let mut movies = movies().lock().unwrap_or_else(|e| e.into_inner());
        let Some(movie) = movies.get_mut(&handle).filter(|m| {
            m.registration == after.buffers.registration && m.descriptor == after.buffers.descriptor
        }) else { return };
        movie.seek_completed = movie.seek_completed.saturating_add(new_frames as usize);
        let mut planes = [0; 15];
        if refresh() {
            for (i, frame) in movie.frames.iter().enumerate() {
                if written & (1 << i) != 0 {
                    for (j, plane) in frame.iter().enumerate().filter(|(_, p)| p.pitch != 0) {
                        planes[i * 5 + j] = plane.address;
                    }
                }
            }
        }
        (planes, movie.seek_completed)
    };
    for address in planes.into_iter().filter(|&address| address != 0) {
        bb_d3d12::draw::mark_cpu_texture_write(address);
    }
    if tracing() || tracing_progress() {
        log(format_args!("BinkGoto handle={handle:#x} native_finalizations={new_frames} seek_total={total} written_slots={written:#05b} slot={}->{}", before.buffers.previous, after.buffers.previous));
    }
}

fn log(args: std::fmt::Arguments<'_>) {
    let (error, thread) = unsafe { (GetLastError(), GetCurrentThreadId()) };
    let _ = writeln!(std::io::stderr().lock(), "bink: [{thread}] {args}");
    unsafe { SetLastError(error) };
}

unsafe extern "system" fn open(source: usize, options: usize, flags: u32) -> usize {
    let error = unsafe { GetLastError() };
    let site = tracing_lifecycle().then(lifecycle_site);
    let n = if site.is_none() { OPEN.sample() } else { None };
    if let Some((id, caller)) = &site {
        let frame = bb_d3d12::present::PRESENTS.load(Relaxed);
        log(format_args!("BinkOpenWithOptions event={id} enter present={frame} source={source:#x} options={options:#x} flags={flags:#x} caller={caller}"));
    } else if let Some(n) = n {
        log(format_args!("BinkOpenWithOptions #{n} enter source={source:#x} options={options:#x} flags={flags:#x}"));
    }
    unsafe { SetLastError(error) };
    let real: unsafe extern "system" fn(usize, usize, u32) -> usize = unsafe { std::mem::transmute(OPEN.target.load(Relaxed)) };
    let handle = unsafe { real(source, options, flags) };
    if let Some((id, _)) = site {
        let error = unsafe { GetLastError() };
        log(format_args!("BinkOpenWithOptions event={id} -> {handle:#x} last_error={error:#x}"));
        unsafe { SetLastError(error) };
    } else if let Some(n) = n {
        log(format_args!("BinkOpenWithOptions #{n} -> {handle:#x}"));
    }
    handle
}

unsafe extern "system" fn submit(handle: usize, threads: usize, count: i32) -> i32 {
    let n = tracing().then(|| SUBMIT.sample()).flatten();
    if let Some(n) = n {
        log(format_args!("BinkDoFrameAsyncMulti #{n} enter handle={handle:#x} threads={threads:#x} count={count}"));
    }
    let real: unsafe extern "system" fn(usize, usize, i32) -> i32 = unsafe { std::mem::transmute(SUBMIT.target.load(Relaxed)) };
    let result = unsafe { real(handle, threads, count) };
    note_progress(handle, |p| {
        p.submissions = p.submissions.saturating_add(1);
        p.last_submit = Some(result);
    });
    if let Some(n) = n {
        log(format_args!("BinkDoFrameAsyncMulti #{n} -> {result}"));
    }
    result
}

unsafe extern "system" fn synchronous(handle: usize) -> i32 {
    let error = unsafe { GetLastError() };
    let n = if tracing() { SYNC.sample() } else { None };
    let before = current_slot(handle);
    if let Some(n) = n {
        log(format_args!("BinkDoFrame #{n} enter handle={handle:#x}"));
    }
    unsafe { SetLastError(error) };
    let real: unsafe extern "system" fn(usize) -> i32 = unsafe { std::mem::transmute(SYNC.target.load(Relaxed)) };
    let result = unsafe { real(handle) };
    let error = unsafe { GetLastError() };
    if let Some(n) = n {
        log(format_args!("BinkDoFrame #{n} -> {result}"));
    }
    if let Some(before) = before {
        note_completed(handle, before, false);
    }
    unsafe { SetLastError(error) };
    result
}

unsafe extern "system" fn wait(handle: usize, timeout: i32) -> i32 {
    let error = unsafe { GetLastError() };
    let n = if tracing() { WAIT.sample() } else { None };
    if let Some(n) = n {
        log(format_args!("BinkDoFrameAsyncWait #{n} enter handle={handle:#x} timeout={timeout}"));
    }
    let real: unsafe extern "system" fn(usize, i32) -> i32 = unsafe { std::mem::transmute(WAIT.target.load(Relaxed)) };
    let before = current_slot(handle);
    let pending_single_slot = before.is_some_and(|cursor| cursor.count == 1) && async_work(handle);
    unsafe { SetLastError(error) };
    let result = unsafe { real(handle, timeout) };
    if let Some(n) = n {
        log(format_args!("BinkDoFrameAsyncWait #{n} -> {result}"));
    }
    if let Some(before) = before.filter(|_| result == 1) {
        let error = unsafe { GetLastError() };
        note_completed(handle, before, pending_single_slot);
        unsafe { SetLastError(error) };
    }
    result
}

unsafe extern "system" fn next(handle: usize) {
    let n = tracing().then(|| NEXT.sample()).flatten();
    if let Some(n) = n {
        log(format_args!("BinkNextFrame #{n} enter handle={handle:#x}"));
    }
    let real: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(NEXT.target.load(Relaxed)) };
    unsafe { real(handle) };
    note_progress(handle, |p| p.advances = p.advances.saturating_add(1));
    if let Some(n) = n {
        log(format_args!("BinkNextFrame #{n} returned"));
    }
}

unsafe extern "system" fn goto(handle: usize, frame: u32, flags: u32) {
    let before_error = unsafe { GetLastError() };
    let before = seek_cursor(handle);
    unsafe { SetLastError(before_error) };
    let real: unsafe extern "system" fn(usize, u32, u32) = unsafe { std::mem::transmute(GOTO.target.load(Relaxed)) };
    unsafe { real(handle, frame, flags) };
    let after_error = unsafe { GetLastError() };
    if let Some(before) = before {
        note_seek(handle, before);
    }
    unsafe { SetLastError(after_error) };
}

unsafe extern "system" fn ready(handle: usize) -> i32 {
    let real: unsafe extern "system" fn(usize) -> i32 = unsafe { std::mem::transmute(READY.target.load(Relaxed)) };
    let result = unsafe { real(handle) };
    note_progress(handle, |p| {
        let count = if result == 0 { &mut p.clock_ready } else { &mut p.clock_wait };
        *count = count.saturating_add(1);
    });
    result
}

unsafe extern "system" fn set_loop(handle: usize, will_loop: i32) {
    let real: unsafe extern "system" fn(usize, i32) = unsafe { std::mem::transmute(LOOP.target.load(Relaxed)) };
    unsafe { real(handle, will_loop) };
    let saved = unsafe { GetLastError() };
    let descriptor = movies().lock().unwrap_or_else(|e| e.into_inner()).get(&handle).map(|movie| movie.descriptor);
    if let Some(descriptor) = descriptor {
        let gate = title_gate(handle, descriptor);
        note_progress(handle, |p| {
            p.loop_calls = p.loop_calls.saturating_add(1);
            p.last_title_gate = gate;
        });
    }
    unsafe { SetLastError(saved) };
}

unsafe extern "system" fn register(handle: usize, descriptor: usize) {
    let error = unsafe { GetLastError() };
    let site = tracing_lifecycle().then(lifecycle_site);
    let frame = bb_d3d12::present::PRESENTS.load(Relaxed);
    if let Some((id, caller)) = &site {
        log(format_args!("BinkRegisterFrameBuffers event={id} enter handle={handle:#x} present={frame} descriptor={descriptor:#x} caller={caller}"));
    }
    unsafe { SetLastError(error) };
    let real: unsafe extern "system" fn(usize, usize) = unsafe { std::mem::transmute(REGISTER.target.load(Relaxed)) };
    unsafe { real(handle, descriptor) };
    let error = unsafe { GetLastError() };
    if let Some(frames) = registered(descriptor) {
        if let Some((id, _)) = &site {
            log(format_args!("BinkRegisterFrameBuffers event={id} returned with {} readable slots", frames.len()));
        }
        let n = if site.is_some() { Some(REGISTER.calls.fetch_add(1, Relaxed).wrapping_add(1)) } else { tracing().then(|| REGISTER.sample()).flatten() };
        if let Some(n) = n {
            for (slot, planes) in frames.iter().enumerate() {
                let addresses: Vec<String> = planes.iter().filter(|p| p.address != 0).map(|p| format!("{:#x}:{}", p.address, p.pitch)).collect();
                log(format_args!("BinkRegisterFrameBuffers #{n} handle={handle:#x} present={frame} slot={slot} [{}]", addresses.join(", ")));
            }
        }
        let mut movies = movies().lock().unwrap_or_else(|e| e.into_inner());
        if movies.len() < 128 || movies.contains_key(&handle) {
            let registration = REGISTRATION_ID.fetch_add(1, Relaxed);
            movies.insert(handle, Movie { registration, descriptor, frames, completed: 0, seek_completed: 0, requests: 0, clock: CompletionClock::default(), progress: PlaybackProgress::default() });
        }
    } else if let Some((id, _)) = site {
        log(format_args!("BinkRegisterFrameBuffers event={id} returned with an unreadable or invalid descriptor"));
    }
    unsafe { SetLastError(error) };
}

unsafe extern "system" fn close(handle: usize) {
    let error = unsafe { GetLastError() };
    let site = tracing_lifecycle().then(lifecycle_site);
    let movie = movies().lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    if let Some((id, caller)) = &site {
        let frame = bb_d3d12::present::PRESENTS.load(Relaxed);
        let tracked = movie.is_some();
        let close_time = Instant::now();
        log(format_args!("BinkClose event={id} enter handle={handle:#x} present={frame} registered={tracked} caller={caller}"));
        if let Some(movie) = &movie {
            if tracing_progress() {
                let p = &movie.progress;
                let gate = p.last_title_gate.as_ref().map(|g| (g.initialized, g.state, g.requested_mode, g.requested, g.tick, g.divisor, g.end));
                log(format_args!("BinkClose event={id} progress loop_calls={} bink_ready={} bink_wait={} advances={} submissions={} last_submit={:?} last_title_gate(init,state,requested_mode,requested,tick,divisor,end)={gate:?}", p.loop_calls, p.clock_ready, p.clock_wait, p.advances, p.submissions, p.last_submit));
            }
            let frame_slot = slot(movie.descriptor);
            if let Some(header) = read::<28>(handle) {
                let (total, current, previous) = stream_frame_numbers(header[..20].try_into().unwrap());
                let rate = u32_at(&header, 20);
                let rate_divisor = u32_at(&header, 24);
                let position = stream_position(total, current, previous);
                let nominal = nominal_ms(total, rate, rate_divisor);
                let (since_first, since_last, max_gap) = movie.clock.elapsed_ms(close_time);
                log(format_args!("BinkClose event={id} stream_frames={total} current_frame={current} previous_frame={previous} completed={} seek_completed={} slot={frame_slot:?}/{} position={position} rate={rate}/{rate_divisor} nominal_ms={nominal:?} since_first_decode_ms={since_first:?} since_last_decode_ms={since_last:?} max_decode_gap_ms={max_gap}", movie.completed, movie.seek_completed, movie.frames.len()));
            }
        }
    }
    unsafe { SetLastError(error) };
    let real: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(CLOSE.target.load(Relaxed)) };
    unsafe { real(handle) };
    if let Some((id, _)) = site {
        log(format_args!("BinkClose event={id} returned"));
    }
}

pub fn hook(name: &str, real: usize) -> usize {
    let (probe, ours): (&Probe, usize) = match name {
        "BinkOpenWithOptions" => (&OPEN, open as *const () as usize),
        "BinkDoFrame" => (&SYNC, synchronous as *const () as usize),
        "BinkDoFrameAsyncMulti" => (&SUBMIT, submit as *const () as usize),
        "BinkDoFrameAsyncWait" => (&WAIT, wait as *const () as usize),
        "BinkNextFrame" => (&NEXT, next as *const () as usize),
        "BinkGoto" => (&GOTO, goto as *const () as usize),
        "BinkWait" if tracing_progress() => (&READY, ready as *const () as usize),
        "BinkSetWillLoop" if tracing_progress() => (&LOOP, set_loop as *const () as usize),
        "BinkRegisterFrameBuffers" => (&REGISTER, register as *const () as usize),
        "BinkClose" => (&CLOSE, close as *const () as usize),
        _ => return real,
    };
    let lifecycle = matches!(name, "BinkOpenWithOptions" | "BinkRegisterFrameBuffers" | "BinkClose") && tracing_lifecycle();
    let progress = matches!(name, "BinkWait" | "BinkSetWillLoop" | "BinkDoFrameAsyncMulti" | "BinkNextFrame" | "BinkGoto") && tracing_progress();
    if real == 0 || !(tracing() || lifecycle || progress || (refresh() && matches!(name, "BinkRegisterFrameBuffers" | "BinkDoFrame" | "BinkDoFrameAsyncWait" | "BinkGoto" | "BinkClose"))) {
        return real;
    }
    match probe.target.compare_exchange(0, real, Relaxed, Relaxed) {
        Ok(_) => ours,
        Err(saved) if saved == real => ours,
        Err(_) => real,
    }
}

#[cfg(test)]
mod tests {
    use super::{CompletionClock, completed_slot, nominal_ms, stream_frame_numbers, stream_position, FrameCursor, SeekCursor, TitleGate, seek_writes, title_gate_from_bytes};
    use std::time::{Duration, Instant};

    fn cursor(slot: usize, count: usize, decoded: u32) -> SeekCursor {
        SeekCursor { buffers: FrameCursor { registration: 5, descriptor: 0x1000, previous: slot, count }, frames: 84, native_decoded: decoded }
    }

    #[test]
    fn native_seek_marks_all_written_slots_even_when_index_returns_to_start() {
        assert_eq!(seek_writes(cursor(1, 3, 10), cursor(1, 3, 13)), Some((3, 0b111)));
        assert_eq!(seek_writes(cursor(2, 3, 10), cursor(1, 3, 12)), Some((2, 0b101)));
        assert_eq!(seek_writes(cursor(1, 2, 10), cursor(0, 2, 11)), Some((1, 0b10)));
        assert_eq!(seek_writes(cursor(0, 1, 10), cursor(0, 1, 11)), Some((1, 0b1)));
    }

    #[test]
    fn native_seek_requires_consistent_registration_and_counter() {
        let before = cursor(1, 2, 10);
        let mut replaced = cursor(0, 2, 11);
        replaced.buffers.registration += 1;
        assert_eq!(seek_writes(before, replaced), None);
        replaced.buffers.registration -= 1;
        replaced.buffers.descriptor += 1;
        assert_eq!(seek_writes(before, replaced), None);
        assert_eq!(seek_writes(before, cursor(1, 2, 10)), None);
        assert_eq!(seek_writes(before, cursor(1, 2, 11)), None);
        assert_eq!(seek_writes(before, cursor(0, 2, 9)), None);
        assert_eq!(seek_writes(cursor(1, 2, u32::MAX), cursor(0, 2, 0)), None);
        assert_eq!(seek_writes(before, cursor(0, 2, 95)), None);
    }

    #[test]
    fn native_progress_gate_preserves_mode_and_frame_values() {
        let mut bytes = [0; 0x58];
        bytes[0] = 1;
        bytes[0x10] = 9;
        bytes[0x38] = 1;
        for (offset, value) in [(0xc, 42u32), (0x3c, 21), (0x40, 2), (0x54, 84)] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let wanted = TitleGate { initialized: true, state: 9, requested_mode: true, requested: 21, tick: 42, divisor: 2, end: 84 };
        assert_eq!(title_gate_from_bytes(&bytes), wanted);
        bytes[0x38] = 0;
        assert_eq!(title_gate_from_bytes(&bytes), TitleGate { requested_mode: false, ..wanted });
    }

    #[test]
    fn only_a_real_rotation_completes_a_multi_slot_frame() {
        assert_eq!(completed_slot(0, 2, Some(0), false), None);
        assert_eq!(completed_slot(1, 2, Some(1), false), None);
        assert_eq!(completed_slot(1, 2, Some(0), false), Some(0));
        assert_eq!(completed_slot(0, 3, Some(2), false), None);
        assert_eq!(completed_slot(1, 3, Some(2), false), Some(2));
        assert_eq!(completed_slot(2, 3, Some(0), false), Some(0));
        assert_eq!(completed_slot(0, 0, Some(0), true), None);
        assert_eq!(completed_slot(2, 2, Some(0), true), None);
        assert_eq!(completed_slot(0, 2, None, true), None);
    }

    #[test]
    fn single_slot_wait_requires_outstanding_async_work() {
        assert_eq!(completed_slot(0, 1, Some(0), false), None);
        assert_eq!(completed_slot(0, 1, Some(0), true), Some(0));
        assert_eq!(completed_slot(0, 1, Some(1), true), None);
    }

    #[test]
    fn elapsed_decode_observations_do_not_claim_an_end_reason() {
        let start = Instant::now();
        let mut clock = CompletionClock::default();
        assert_eq!(clock.elapsed_ms(start), (None, None, 0));
        clock.record(start);
        clock.record(start + Duration::from_secs(8));
        clock.record(start + Duration::from_secs(9));
        assert_eq!(clock.elapsed_ms(start + Duration::from_secs(12)), (Some(12_000), Some(3_000), 8_000));
        assert_eq!(nominal_ms(240, 24_000, 1_001), Some(10_010));
        assert_eq!(nominal_ms(240, 0, 1_001), None);
        assert_eq!(nominal_ms(u32::MAX, 1, u32::MAX), Some(u128::from(u32::MAX).pow(2) * 1000));
        assert_eq!(stream_position(240, 4, 3), "before-last");
        assert_eq!(stream_position(240, 240, 239), "last-selected");
        assert_eq!(stream_position(240, 1, 240), "wrapped-or-repositioned");
        assert_eq!(stream_position(240, 240, 240), "last-selected-and-previous");
        assert_eq!(stream_position(240, 241, 238), "unknown");
    }

    #[test]
    fn close_reads_frame_numbers_separately_from_width_and_height() {
        let mut header = [0; 20];
        for (i, n) in [2560u32, 1440, 343, 2, 1].into_iter().enumerate() {
            header[i * 4..i * 4 + 4].copy_from_slice(&n.to_le_bytes());
        }
        assert_eq!(stream_frame_numbers(header), (343, 2, 1));
    }
}
