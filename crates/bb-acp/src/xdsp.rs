
use std::sync::Mutex;

const S_OK: i32 = 0;
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
const E_POINTER: i32 = 0x8000_4003_u32 as i32;
const XDSP_E_NO_DEVICE_RESOURCES: i32 = 0x8AC8_10A2_u32 as i32;
const XDSP_E_NOT_ALL_HANDLES_DEACTIVATED: i32 = 0x8AC8_10A4_u32 as i32;
const XDSP_E_INVALID_IMPULSE_RESPONSE_LENGTH: i32 = 0x8AC8_10A7_u32 as i32;

const CONVOLUTION: u32 = 1;
const FORWARD_FFT: u32 = 2;
const INVERSE_FFT: u32 = 3;
const DEINTERLEAVED: u32 = 2;

#[repr(C)]
#[derive(Default)]
pub struct Status {
    last_submitted: u32,
    last_processed: u32,
    first_failed: u32,
    result: i32,
}

struct Stream {
    client: usize,
    kind: u32,
    block_frames: u32,
    channels: u32,
    status: Box<Status>,
}

struct Client {
    base: usize,
    len: usize,
    max_streams: u32,
    max_channels: u32,
    active: u32,
}

#[derive(Default)]
struct State {
    clients: Vec<Option<Client>>,
    streams: Vec<Option<Stream>>,
}

static STATE: Mutex<State> = Mutex::new(State { clients: Vec::new(), streams: Vec::new() });

pub unsafe extern "system" fn XDspConnectWithMaximumStreamLimit(base: *mut f32, length: u32, impulse_seconds: u32, max_streams: u32, max_channels: u32, handle: *mut usize) -> i32 {
    if handle.is_null() || base.is_null() || !(65536..=500 << 20).contains(&length) || !(1..=256).contains(&max_streams) || !(1..=2).contains(&max_channels) || impulse_seconds > 128 {
        return E_INVALIDARG;
    }
    let mut s = STATE.lock().unwrap();
    s.clients.push(Some(Client { base: base as usize, len: length as usize, max_streams, max_channels, active: 0 }));
    let id = s.clients.len();
    eprintln!("xdsp: connect({length} bytes, {impulse_seconds} s of impulse response, {max_streams} streams, {max_channels} channels) -> client {id} (silent: the arithmetic is not written yet)");
    unsafe { handle.write(id) };
    S_OK
}

pub unsafe extern "system" fn XDspActivate(client: usize, params: *const u32, status: *mut *mut Status, stream: *mut usize) -> i32 {
    if params.is_null() || status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    let (kind, options, block, channels, ir_floats) = unsafe { (params.read(), params.add(1).read(), params.add(2).read(), params.add(3).read(), params.add(4).read()) };
    let valid_block = match kind {
        CONVOLUTION => matches!(block, 512 | 1024),
        FORWARD_FFT | INVERSE_FFT => matches!(block, 512 | 1024 | 2048) && channels == 1 && ir_floats == 0,
        _ => false,
    };
    if !valid_block || !(1..=2).contains(&channels) || (options & DEINTERLEAVED != 0 && channels != 2) {
        return E_INVALIDARG;
    }
    if kind == CONVOLUTION && (ir_floats < 9 * block * 2 || ir_floats > 16 * 48000 * 2) {
        return XDSP_E_INVALID_IMPULSE_RESPONSE_LENGTH;
    }
    let mut s = STATE.lock().unwrap();
    let Some(c) = s.clients.get_mut(client.wrapping_sub(1)).and_then(|c| c.as_mut()) else { return E_INVALIDARG };
    if c.active >= c.max_streams || channels > c.max_channels {
        return XDSP_E_NO_DEVICE_RESOURCES;
    }
    c.active += 1;
    let mut st = Box::new(Status::default());
    let p = &mut *st as *mut Status;
    s.streams.push(Some(Stream { client, kind, block_frames: block, channels, status: st }));
    let id = s.streams.len();
    unsafe {
        status.write(p);
        stream.write(id);
    }
    S_OK
}

pub unsafe extern "system" fn XDspSubmitCommand(stream: usize, command: *const u8, sequence: *mut u32) -> i32 {
    if command.is_null() {
        return E_INVALIDARG;
    }
    let mut s = STATE.lock().unwrap();
    let Some(st) = s.streams.get_mut(stream.wrapping_sub(1)).and_then(|x| x.as_mut()) else { return E_INVALIDARG };
    let output = unsafe { (command.add(16) as *const *mut f32).read_unaligned() };
    if output.is_null() || output as usize % 16 != 0 {
        return E_INVALIDARG;
    }
    let floats = match st.kind {
        CONVOLUTION => st.block_frames * st.channels,
        _ => st.block_frames * 2,
    };
    let client = st.client;
    let inside = s.clients.get(client.wrapping_sub(1)).and_then(|c| c.as_ref()).is_some_and(|c| {
        let at = output as usize;
        at >= c.base && at + floats as usize * 4 <= c.base + c.len
    });
    let st = s.streams[stream - 1].as_mut().unwrap();
    if !inside {
        return E_INVALIDARG;
    }
    unsafe { std::ptr::write_bytes(output, 0, floats as usize) };
    st.status.last_submitted += 1;
    st.status.last_processed = st.status.last_submitted;
    if !sequence.is_null() {
        unsafe { sequence.write(st.status.last_submitted) };
    }
    S_OK
}

pub unsafe extern "system" fn XDspDeactivate(stream: usize) -> i32 {
    let mut s = STATE.lock().unwrap();
    let Some(st) = s.streams.get_mut(stream.wrapping_sub(1)).and_then(|x| x.take()) else { return E_INVALIDARG };
    if let Some(c) = s.clients.get_mut(st.client.wrapping_sub(1)).and_then(|c| c.as_mut()) {
        c.active = c.active.saturating_sub(1);
    }
    S_OK
}

pub unsafe extern "system" fn XDspDisconnect(client: usize) -> i32 {
    let mut s = STATE.lock().unwrap();
    let Some(c) = s.clients.get(client.wrapping_sub(1)).and_then(|c| c.as_ref()) else { return E_INVALIDARG };
    if c.active > 0 {
        return XDSP_E_NOT_ALL_HANDLES_DEACTIVATED;
    }
    s.clients[client - 1] = None;
    S_OK
}

pub fn export(name: &str) -> Option<usize> {
    Some(match name {
        "XDspConnectWithMaximumStreamLimit" => XDspConnectWithMaximumStreamLimit as *const () as usize,
        "XDspActivate" => XDspActivate as *const () as usize,
        "XDspSubmitCommand" => XDspSubmitCommand as *const () as usize,
        "XDspDeactivate" => XDspDeactivate as *const () as usize,
        "XDspDisconnect" => XDspDisconnect as *const () as usize,
        _ => return None,
    })
}
