
use crate::opus;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

const S_OK: i32 = 0;
const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
const E_OUTOFMEMORY: i32 = 0x8007_000E_u32 as i32;
const XAPU_E_QUEUE_FULL: i32 = 0x8AC8_1000_u32 as i32;
const XAPU_E_PENDING_RESULTS: i32 = 0x8AC8_1001_u32 as i32;
const XAPU_E_INVALID_COMMAND: i32 = 0x8AC8_1002_u32 as i32;
const XAPU_E_INVALID_STREAM_INDEX: i32 = 0x8AC8_1003_u32 as i32;
const XAPU_E_ALREADY_ACTIVE: i32 = 0x8AC8_1005_u32 as i32;
const XAPU_E_BUFFER_TOO_SMALL: i32 = 0x8AC8_1006_u32 as i32;
const XAPU_E_BAD_OPUS_PACKET: i32 = 0x8AC8_1008_u32 as i32;

const DECODE_OPUS: u32 = 1;
#[allow(dead_code)]
const DECODE_CONVERT_OPUS: u32 = 2;
const CONVERT_PCM: u32 = 3;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

const OUTPUT_READY: u32 = 1;

const RESULT_SIZE: usize = 80;

#[repr(C)]
pub struct ConnectInput {
    pub process_type: u32,
    pub max_stream_count: u32,
    pub max_queued_commands_per_stream: u32,
    pub base_data_length: u32,
    pub max_frame_count_per_output: u32,
    pub options: u32,
}

#[derive(Clone, Copy, Default)]
struct Stream {
    active: bool,
    channels: u32,
    in_flight: u32,
}

struct Client {
    process: u32,
    queued_per_stream: u32,
    streams: Vec<Stream>,
    decoders: Vec<Option<opus::Decoder>>,
    options: u32,
    results: VecDeque<[u8; RESULT_SIZE]>,
    base: *mut u8,
    base_len: usize,
    submitted: u32,
    completed: u32,
}

unsafe impl Send for Client {}

struct ClientRegistry {
    clients: BTreeMap<usize, Client>,
    last_handle: usize,
}

impl ClientRegistry {
    const fn new() -> Self {
        Self { clients: BTreeMap::new(), last_handle: 0 }
    }

    fn insert(&mut self, client: Client) -> Result<usize, Client> {
        // Never recycle handles, including after the registry becomes empty.
        let Some(handle) = self.last_handle.checked_add(1) else { return Err(client) };
        self.clients.insert(handle, client);
        self.last_handle = handle;
        Ok(handle)
    }
}

static CLIENTS: Mutex<ClientRegistry> = Mutex::new(ClientRegistry::new());

fn read_u32(p: *const u8, at: usize) -> u32 {
    unsafe { (p.add(at) as *const u32).read_unaligned() }
}
fn read_ptr(p: *const u8, at: usize) -> *mut u8 {
    unsafe { (p.add(at) as *const *mut u8).read_unaligned() }
}

pub fn opus_frames(packet: &[u8]) -> Option<u32> {
    let toc = *packet.first()?;
    let config = toc >> 3;
    let tenths: u32 = match config {
        0..=11 => [4, 8, 16, 24][(config % 4) as usize],
        12..=15 => [4, 8][(config % 2) as usize],
        _ => [1, 2, 4, 8][(config % 4) as usize],
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*packet.get(1)? & 0x3F) as u32,
    };
    if count == 0 || count * tenths > 48 {
        return None;
    }
    Some(count * tenths * 120)
}

pub unsafe extern "system" fn XApuConnect(params: *const ConnectInput, data: *mut [usize; 2], handle: *mut usize) -> i32 {
    let Some(p) = (unsafe { params.as_ref() }) else { return E_INVALIDARG };
    if data.is_null() || handle.is_null() || !(DECODE_OPUS..=CONVERT_PCM).contains(&p.process_type) || !(1..=500).contains(&p.max_stream_count) || !(1..=16).contains(&p.max_queued_commands_per_stream) {
        return E_INVALIDARG;
    }
    let len = (p.base_data_length as usize).max(16);
    let Ok(layout) = std::alloc::Layout::from_size_align(len, 16) else { return E_INVALIDARG };
    let base = unsafe { std::alloc::alloc_zeroed(layout) };
    if base.is_null() {
        return E_OUTOFMEMORY;
    }
    let client = Client {
        process: p.process_type,
        queued_per_stream: p.max_queued_commands_per_stream,
        streams: vec![Stream::default(); p.max_stream_count as usize],
        decoders: (0..p.max_stream_count).map(|_| None).collect(),
        options: p.options,
        results: VecDeque::new(),
        base,
        base_len: len,
        submitted: 0,
        completed: 0,
    };
    let mut clients = CLIENTS.lock().unwrap();
    let id = match clients.insert(client) {
        Ok(id) => id,
        Err(client) => {
            unsafe { std::alloc::dealloc(client.base, layout) };
            return E_OUTOFMEMORY;
        }
    };
    let kind = ["", "DecodeOpus", "DecodeConvertOpus", "ConvertPCM"][p.process_type as usize];
    eprintln!(
        "xapu: XApuConnect({kind}, {} streams, {} commands each, {} bytes, options {:#x}) -> client {id}",
        p.max_stream_count, p.max_queued_commands_per_stream, p.base_data_length, p.options
    );
    unsafe {
        *data = [base as usize, 0];
        handle.write(id);
    }
    S_OK
}

fn result_for(command: *const u8) -> [u8; RESULT_SIZE] {
    let mut r = [0u8; RESULT_SIZE];
    unsafe { std::ptr::copy_nonoverlapping(command, r.as_mut_ptr(), 24) };
    r
}

fn put(r: &mut [u8; RESULT_SIZE], at: usize, v: &[u8]) {
    r[at..at + v.len()].copy_from_slice(v);
}

impl Client {
    #[allow(clippy::too_many_arguments)]
    fn decode_into(&mut self, index: usize, input: *const u8, input_len: u32, start: u32, count: u32, channels: usize, output: *mut u8) -> bool {
        let Some(d) = self.decoders[index].as_mut() else { return false };
        let packet = unsafe { std::slice::from_raw_parts(input, input_len as usize) };
        let mut pcm = Vec::new();
        let Some(n) = d.decode(packet, &mut pcm) else { return false };
        let (start, count) = (start as usize, (count as usize).min(n.saturating_sub(start as usize)));
        let out = output as *mut f32;
        for f in 0..count {
            for c in 0..channels {
                let v = pcm[(start + f) * channels + c];
                let at = if self.options & 4 != 0 { c * count + f } else { f * channels + c };
                unsafe { out.add(at).write_unaligned(v) };
            }
        }
        true
    }

    fn run(&mut self, command: *const u8, kind: u32, index: usize) -> [u8; RESULT_SIZE] {
        let mut r = result_for(command);
        let mut error = S_OK;
        let s = &mut self.streams[index];
        match kind {
            ACTIVATE => {
                if s.active {
                    error = XAPU_E_ALREADY_ACTIVE;
                } else {
                    let channels = read_u32(command, 24);
                    if channels == 1 || channels == 2 {
                        *s = Stream { active: true, channels, in_flight: s.in_flight };
                        if self.process != CONVERT_PCM {
                            self.decoders[index] = opus::Decoder::new(channels);
                            if self.decoders[index].is_none() {
                                error = E_OUTOFMEMORY;
                            }
                        }
                    } else {
                        error = E_INVALIDARG;
                    }
                }
                put(&mut r, 64, &1.0f32.to_le_bytes());
            }
            DEACTIVATE => {
                s.active = false;
                self.decoders[index] = None;
            }
            RESET => {
                if let Some(d) = self.decoders[index].as_mut() {
                    d.reset();
                }
            }
            NOTIFY => {}
            PROCESS => {
                let first = read_u32(command, 32);
                let wanted = read_u32(command, 36);
                let input_len = read_u32(command, 40);
                let input = read_ptr(command, 44);
                let max_out = read_u32(command, 52);
                let output = read_ptr(command, 56);
                let frames = if self.process == CONVERT_PCM {
                    Some(input_len / (4 * s.channels.max(1)))
                } else if input.is_null() || input_len == 0 {
                    None
                } else {
                    opus_frames(unsafe { std::slice::from_raw_parts(input, input_len as usize) })
                };
                match frames {
                    None => error = XAPU_E_BAD_OPUS_PACKET,
                    Some(n) => {
                        let start = first.min(n);
                        let count = if wanted == 0 { n - start } else { wanted.min(n - start) };
                        let bytes = count * s.channels.max(1) * 4;
                        let channels = s.channels.max(1) as usize;
                        if bytes > max_out || (bytes > 0 && output.is_null()) {
                            error = XAPU_E_BUFFER_TOO_SMALL;
                        } else if self.process != CONVERT_PCM && !self.decode_into(index, input, input_len, start, count, channels, output) {
                            error = XAPU_E_BAD_OPUS_PACKET;
                        } else {
                            if self.process == CONVERT_PCM && bytes != 0 {
                                let offset = start as usize * channels * 4;
                                unsafe { std::ptr::copy_nonoverlapping(input.add(offset), output, bytes as usize) };
                            }
                            put(&mut r, 48, &count.to_le_bytes());
                            put(&mut r, 52, &bytes.to_le_bytes());
                            put(&mut r, 56, &(output as usize).to_le_bytes());
                            if self.process != DECODE_OPUS {
                                put(&mut r, 24, &OUTPUT_READY.to_le_bytes());
                            }
                        }
                    }
                }
                put(&mut r, 64, &1.0f32.to_le_bytes());
                put(&mut r, 68, &input_len.to_le_bytes());
                put(&mut r, 72, &(input as usize).to_le_bytes());
            }
            _ => error = XAPU_E_INVALID_COMMAND,
        }
        put(&mut r, 44, &error.to_le_bytes());
        r
    }
}

pub unsafe extern "system" fn XApuEnqueueCommand(handle: usize, command: *const u8, total: *mut u32) -> i32 {
    if command.is_null() {
        return E_INVALIDARG;
    }
    let mut clients = CLIENTS.lock().unwrap();
    let Some(c) = clients.clients.get_mut(&handle) else { return E_INVALIDARG };
    let kind = read_u32(command, 0);
    let index = read_u32(command, 4) as usize;
    if !(ACTIVATE..=RESET).contains(&kind) {
        return XAPU_E_INVALID_COMMAND;
    }
    if index >= c.streams.len() {
        return XAPU_E_INVALID_STREAM_INDEX;
    }
    if c.streams[index].in_flight >= c.queued_per_stream {
        return XAPU_E_QUEUE_FULL;
    }
    let r = c.run(command, kind, index);
    c.streams[index].in_flight += 1;
    c.results.push_back(r);
    c.submitted += 1;
    if !total.is_null() {
        unsafe { total.write(c.submitted) };
    }
    S_OK
}

pub unsafe extern "system" fn XApuGetResultCount(handle: usize, total: *mut u32) -> u32 {
    let clients = CLIENTS.lock().unwrap();
    let Some(c) = clients.clients.get(&handle) else { return 0 };
    if !total.is_null() {
        unsafe { total.write(c.completed + c.results.len() as u32) };
    }
    c.results.len() as u32
}

pub unsafe extern "system" fn XApuDequeueResult(handle: usize, out: *mut u8) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut clients = CLIENTS.lock().unwrap();
    let Some(c) = clients.clients.get_mut(&handle) else { return E_INVALIDARG };
    let Some(r) = c.results.pop_front() else { return XAPU_E_PENDING_RESULTS };
    let index = u32::from_le_bytes(r[4..8].try_into().unwrap()) as usize;
    if let Some(s) = c.streams.get_mut(index) {
        s.in_flight = s.in_flight.saturating_sub(1);
    }
    c.completed += 1;
    unsafe { std::ptr::copy_nonoverlapping(r.as_ptr(), out, RESULT_SIZE) };
    S_OK
}

pub unsafe extern "system" fn XApuDisconnect(handle: usize) -> i32 {
    let mut clients = CLIENTS.lock().unwrap();
    let Some(c) = clients.clients.remove(&handle) else { return E_INVALIDARG };
    let pending = !c.results.is_empty();
    unsafe { std::alloc::dealloc(c.base, std::alloc::Layout::from_size_align_unchecked(c.base_len, 16)) };
    if pending { XAPU_E_PENDING_RESULTS } else { S_OK }
}

pub fn export(name: &str) -> Option<usize> {
    Some(match name {
        "XApuConnect" => XApuConnect as *const () as usize,
        "XApuEnqueueCommand" => XApuEnqueueCommand as *const () as usize,
        "XApuGetResultCount" => XApuGetResultCount as *const () as usize,
        "XApuDequeueResult" => XApuDequeueResult as *const () as usize,
        "XApuDisconnect" => XApuDisconnect as *const () as usize,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry_client() -> Client {
        Client {
            process: CONVERT_PCM, queued_per_stream: 1, streams: Vec::new(), decoders: Vec::new(), options: 0,
            results: VecDeque::new(), base: std::ptr::null_mut(), base_len: 0, submitted: 0, completed: 0,
        }
    }

    #[test]
    fn registry_removes_disconnected_records_without_reusing_handles() {
        let mut registry = ClientRegistry::new();
        let active = registry.insert(registry_client()).ok().unwrap();
        let baseline = registry.clients.len();
        let mut previous = active;
        for _ in 0..4096 {
            let handle = registry.insert(registry_client()).ok().unwrap();
            assert!(handle > previous);
            assert_eq!(registry.clients.len(), baseline + 1);
            assert!(registry.clients.remove(&handle).is_some());
            assert_eq!(registry.clients.len(), baseline);
            assert!(registry.clients.contains_key(&active));
            previous = handle;
        }
        registry.clients.remove(&active);
        assert!(registry.clients.is_empty());
        assert!(registry.insert(registry_client()).ok().unwrap() > previous);
    }

    #[test]
    fn registry_handle_exhaustion_does_not_wrap_or_remove_live_clients() {
        let mut registry = ClientRegistry::new();
        registry.last_handle = usize::MAX - 1;
        let handle = registry.insert(registry_client()).ok().unwrap();
        assert_eq!(handle, usize::MAX);
        assert!(registry.insert(registry_client()).is_err());
        assert_eq!(registry.clients.len(), 1);
        assert!(registry.clients.contains_key(&handle));
        registry.clients.remove(&handle);
        assert!(registry.insert(registry_client()).is_err());
        assert!(registry.clients.is_empty());
        assert_eq!(registry.last_handle, usize::MAX);
    }

    struct PcmClient(usize);

    impl PcmClient {
        fn new(channels: u32) -> Self {
            let params = ConnectInput { process_type: CONVERT_PCM, max_stream_count: 1, max_queued_commands_per_stream: 1, base_data_length: 16, max_frame_count_per_output: 0, options: 0 };
            let (mut data, mut handle) = ([0usize; 2], 0usize);
            unsafe { assert_eq!(XApuConnect(&params, &mut data, &mut handle), S_OK) };
            let client = Self(handle);
            let mut command = [0u8; 64];
            command[0..4].copy_from_slice(&ACTIVATE.to_le_bytes());
            command[24..28].copy_from_slice(&channels.to_le_bytes());
            let result = client.submit(&command);
            assert_eq!(i32::from_le_bytes(result[44..48].try_into().unwrap()), S_OK);
            client
        }

        fn submit(&self, command: &[u8; 64]) -> [u8; RESULT_SIZE] {
            let mut result = [0u8; RESULT_SIZE];
            unsafe {
                assert_eq!(XApuEnqueueCommand(self.0, command.as_ptr(), std::ptr::null_mut()), S_OK);
                assert_eq!(XApuDequeueResult(self.0, result.as_mut_ptr()), S_OK);
            }
            result
        }
    }

    impl Drop for PcmClient {
        fn drop(&mut self) {
            unsafe { XApuDisconnect(self.0) };
        }
    }

    fn check_pcm(channels: u32, first: u32, wanted: u32, capacity: usize, expected: &[f32], status: i32) {
        let client = PcmClient::new(channels);
        // Distinct samples expose both a frame-offset error and a channel-stride error.
        let input: Vec<u8> = if channels == 1 { vec![10.0f32, 20.0, 30.0, 40.0] } else { vec![10.0f32, 11.0, 20.0, 21.0, 30.0, 31.0, 40.0, 41.0] }
            .into_iter().flat_map(f32::to_le_bytes).collect();
        let mut output = vec![0xA5u8; 8 + capacity + 8];
        let out = unsafe { output.as_mut_ptr().add(8) };
        let mut command = [0u8; 64];
        command[0..4].copy_from_slice(&PROCESS.to_le_bytes());
        command[32..36].copy_from_slice(&first.to_le_bytes());
        command[36..40].copy_from_slice(&wanted.to_le_bytes());
        command[40..44].copy_from_slice(&(input.len() as u32).to_le_bytes());
        command[44..52].copy_from_slice(&(input.as_ptr() as usize).to_le_bytes());
        command[52..56].copy_from_slice(&(capacity as u32).to_le_bytes());
        command[56..64].copy_from_slice(&(out as usize).to_le_bytes());
        let result = client.submit(&command);
        assert_eq!(i32::from_le_bytes(result[44..48].try_into().unwrap()), status);
        let expected: Vec<u8> = expected.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut guarded = vec![0xA5u8; output.len()];
        guarded[8..8 + expected.len()].copy_from_slice(&expected);
        assert_eq!(output, guarded, "samples, unused output capacity and both guards");
        if status == S_OK {
            assert_eq!(u32::from_le_bytes(result[24..28].try_into().unwrap()), OUTPUT_READY);
            assert_eq!(u32::from_le_bytes(result[48..52].try_into().unwrap()), (expected.len() / (channels as usize * 4)) as u32);
            assert_eq!(u32::from_le_bytes(result[52..56].try_into().unwrap()), expected.len() as u32);
            assert_eq!(usize::from_le_bytes(result[56..64].try_into().unwrap()), out as usize);
        }
        assert_eq!(u32::from_le_bytes(result[68..72].try_into().unwrap()), input.len() as u32);
        assert_eq!(usize::from_le_bytes(result[72..80].try_into().unwrap()), input.as_ptr() as usize);
    }

    #[test]
    fn pcm_mono_nonzero_start() {
        check_pcm(1, 2, 1, 4, &[30.0], S_OK);
    }

    #[test]
    fn pcm_stereo_nonzero_start() {
        check_pcm(2, 1, 2, 24, &[20.0, 21.0, 30.0, 31.0], S_OK);
    }

    #[test]
    fn pcm_frame_zero_is_unchanged() {
        check_pcm(1, 0, 2, 8, &[10.0, 20.0], S_OK);
        check_pcm(2, 0, 1, 8, &[10.0, 11.0], S_OK);
    }

    #[test]
    fn pcm_output_too_small_leaves_buffer_untouched() {
        check_pcm(1, 1, 2, 7, &[], XAPU_E_BUFFER_TOO_SMALL);
        check_pcm(2, 1, 2, 15, &[], XAPU_E_BUFFER_TOO_SMALL);
        check_pcm(1, 1, 1, 0, &[], XAPU_E_BUFFER_TOO_SMALL);
    }

    #[test]
    fn pcm_request_is_clamped_at_input_end() {
        check_pcm(1, 3, u32::MAX, 4, &[40.0], S_OK);
        check_pcm(2, 2, u32::MAX, 16, &[30.0, 31.0, 40.0, 41.0], S_OK);
    }

    #[test]
    fn pcm_zero_requested_count_means_remaining_frames() {
        check_pcm(1, 2, 0, 8, &[30.0, 40.0], S_OK);
        check_pcm(2, 3, 0, 8, &[40.0, 41.0], S_OK);
    }

    #[test]
    fn pcm_start_at_or_beyond_end_returns_zero_frames() {
        for channels in [1, 2] {
            check_pcm(channels, 4, 0, 0, &[], S_OK);
            check_pcm(channels, 5, 1, 8, &[], S_OK);
            check_pcm(channels, u32::MAX, u32::MAX, 0, &[], S_OK);
        }
    }

    #[test]
    fn opus_table_of_contents_gives_frame_counts() {
        assert_eq!(opus_frames(&[(31 << 3) | 0]), Some(960));
        assert_eq!(opus_frames(&[(28 << 3) | 1]), Some(240));
        assert_eq!(opus_frames(&[(1 << 3) | 3, 3]), Some(2880));
        assert_eq!(opus_frames(&[(3 << 3) | 3, 3]), None);
    }

    #[test]
    fn a_stream_decodes_in_order() {
        let input = ConnectInput { process_type: DECODE_OPUS, max_stream_count: 2, max_queued_commands_per_stream: 2, base_data_length: 65536, max_frame_count_per_output: 0, options: 1 };
        let mut out = [0usize; 2];
        let mut h = 0usize;
        unsafe {
            assert_eq!(XApuConnect(&input, &mut out, &mut h), S_OK);
            let mut activate = [0u8; 56];
            activate[0..4].copy_from_slice(&ACTIVATE.to_le_bytes());
            activate[24..28].copy_from_slice(&2u32.to_le_bytes());
            assert_eq!(XApuEnqueueCommand(h, activate.as_ptr(), std::ptr::null_mut()), S_OK);
            let packet = [(31u8 << 3), 0, 0, 0];
            let mut pcm = vec![1u8; 960 * 2 * 4];
            let mut process = [0u8; 64];
            process[0..4].copy_from_slice(&PROCESS.to_le_bytes());
            process[40..44].copy_from_slice(&4u32.to_le_bytes());
            process[44..52].copy_from_slice(&(packet.as_ptr() as usize).to_le_bytes());
            process[52..56].copy_from_slice(&(pcm.len() as u32).to_le_bytes());
            process[56..64].copy_from_slice(&(pcm.as_mut_ptr() as usize).to_le_bytes());
            assert_eq!(XApuEnqueueCommand(h, process.as_ptr(), std::ptr::null_mut()), S_OK);
            assert_eq!(XApuEnqueueCommand(h, process.as_ptr(), std::ptr::null_mut()), XAPU_E_QUEUE_FULL);
            assert_eq!(XApuGetResultCount(h, std::ptr::null_mut()), 2);
            let mut r = [0u8; RESULT_SIZE];
            assert_eq!(XApuDequeueResult(h, r.as_mut_ptr()), S_OK);
            assert_eq!(XApuDequeueResult(h, r.as_mut_ptr()), S_OK);
            assert_eq!(u32::from_le_bytes(r[48..52].try_into().unwrap()), 960);
            assert!(pcm.chunks_exact(4).all(|b| f32::from_le_bytes(b.try_into().unwrap()).is_finite()));
            assert_eq!(XApuDequeueResult(h, r.as_mut_ptr()), XAPU_E_PENDING_RESULTS);
            assert_eq!(XApuDisconnect(h), S_OK);
        }
    }

    #[test]
    fn opus_tone_decodes() {
        use audiopus_sys as sys;
        unsafe {
            let mut e = 0;
            let enc = sys::opus_encoder_create(48_000, 2, 2049, &mut e);
            assert!(e == 0 && !enc.is_null());
            let input = ConnectInput { process_type: DECODE_OPUS, max_stream_count: 1, max_queued_commands_per_stream: 2, base_data_length: 65536, max_frame_count_per_output: 0, options: 1 };
            let (mut out, mut h) = ([0usize; 2], 0usize);
            assert_eq!(XApuConnect(&input, &mut out, &mut h), S_OK);
            let mut activate = [0u8; 56];
            activate[0..4].copy_from_slice(&ACTIVATE.to_le_bytes());
            activate[24..28].copy_from_slice(&2u32.to_le_bytes());
            assert_eq!(XApuEnqueueCommand(h, activate.as_ptr(), std::ptr::null_mut()), S_OK);
            let mut r = [0u8; RESULT_SIZE];
            assert_eq!(XApuDequeueResult(h, r.as_mut_ptr()), S_OK);
            let mut last_rms = 0.0f32;
            let mut want_rms = 0.0f32;
            for k in 0..6 {
                let tone: Vec<f32> = (0..960).flat_map(|i| {
                    let t = (k * 960 + i) as f32 / 48_000.0;
                    let v = 0.5 * (t * 440.0 * std::f32::consts::TAU).sin();
                    [v, v]
                }).collect();
                want_rms = (tone.iter().map(|v| v * v).sum::<f32>() / tone.len() as f32).sqrt();
                let mut packet = vec![0u8; 4000];
                let n = sys::opus_encode_float(enc, tone.as_ptr(), 960, packet.as_mut_ptr(), packet.len() as i32);
                assert!(n > 0, "encode {n}");
                packet.truncate(n as usize);
                let mut pcm = vec![0f32; 960 * 2];
                let mut process = [0u8; 64];
                process[0..4].copy_from_slice(&PROCESS.to_le_bytes());
                process[40..44].copy_from_slice(&(packet.len() as u32).to_le_bytes());
                process[44..52].copy_from_slice(&(packet.as_ptr() as usize).to_le_bytes());
                process[52..56].copy_from_slice(&((pcm.len() * 4) as u32).to_le_bytes());
                process[56..64].copy_from_slice(&(pcm.as_mut_ptr() as usize).to_le_bytes());
                assert_eq!(XApuEnqueueCommand(h, process.as_ptr(), std::ptr::null_mut()), S_OK);
                assert_eq!(XApuDequeueResult(h, r.as_mut_ptr()), S_OK);
                assert_eq!(i32::from_le_bytes(r[44..48].try_into().unwrap()), S_OK);
                assert_eq!(u32::from_le_bytes(r[48..52].try_into().unwrap()), 960);
                last_rms = (pcm.iter().map(|v| v * v).sum::<f32>() / pcm.len() as f32).sqrt();
            }
            assert!((last_rms - want_rms).abs() < 0.15 * want_rms, "decoded RMS {last_rms}, tone RMS {want_rms}");
            assert_eq!(XApuDisconnect(h), S_OK);
            sys::opus_encoder_destroy(enc);
        }
    }
}
