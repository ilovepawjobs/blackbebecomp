//! Process-isolated lifecycle checks; all audio is generated in memory.
use bb_acp::xapu::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};

struct CountingAllocator;
static LIVE_BYTES: AtomicIsize = AtomicIsize::new(0);

// Requested live Rust allocation sizes, excluding libopus' C allocations and
// allocator overhead. One test in this binary keeps the measurement isolated.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            LIVE_BYTES.fetch_add(layout.size() as isize, Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size() as isize, Relaxed);
        unsafe { System.dealloc(p, layout) };
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let next = unsafe { System.realloc(p, layout, size) };
        if !next.is_null() {
            LIVE_BYTES.fetch_add(size as isize - layout.size() as isize, Relaxed);
        }
        next
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
const PENDING_RESULTS: i32 = 0x8AC8_1001_u32 as i32;

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn connect(process: u32) -> usize {
    let params = ConnectInput { process_type: process, max_stream_count: 1, max_queued_commands_per_stream: 2, base_data_length: 16, max_frame_count_per_output: 0, options: 0 };
    let (mut data, mut handle) = ([0usize; 2], 0usize);
    unsafe { assert_eq!(XApuConnect(&params, &mut data, &mut handle), 0) };
    assert_ne!(handle, 0);
    assert_ne!(data[0], 0);
    handle
}

fn command(kind: u32, channels: u32) -> [u8; 64] {
    let mut cmd = [0u8; 64];
    cmd[0..4].copy_from_slice(&kind.to_le_bytes());
    cmd[24..28].copy_from_slice(&channels.to_le_bytes());
    cmd
}

fn enqueue(handle: usize, cmd: &[u8; 64]) {
    unsafe { assert_eq!(XApuEnqueueCommand(handle, cmd.as_ptr(), std::ptr::null_mut()), 0) };
}

fn dequeue(handle: usize) -> [u8; 80] {
    let mut result = [0u8; 80];
    unsafe { assert_eq!(XApuDequeueResult(handle, result.as_mut_ptr()), 0) };
    assert_eq!(word(&result, 44), 0);
    result
}

fn process(handle: usize, input: &[u8], output: &mut [u8]) -> [u8; 80] {
    let mut cmd = command(3, 0);
    cmd[40..44].copy_from_slice(&(input.len() as u32).to_le_bytes());
    cmd[44..52].copy_from_slice(&(input.as_ptr() as usize).to_le_bytes());
    cmd[52..56].copy_from_slice(&(output.len() as u32).to_le_bytes());
    cmd[56..64].copy_from_slice(&(output.as_mut_ptr() as usize).to_le_bytes());
    enqueue(handle, &cmd);
    dequeue(handle)
}

fn opus_packet() -> Vec<u8> {
    use audiopus_sys as sys;
    unsafe {
        let mut error = 0;
        let encoder = sys::opus_encoder_create(48_000, 2, 2049, &mut error);
        assert_eq!(error, 0);
        assert!(!encoder.is_null());
        let samples = [0f32; 960 * 2];
        let mut packet = vec![0u8; 4000];
        let n = sys::opus_encode_float(encoder, samples.as_ptr(), 960, packet.as_mut_ptr(), packet.len() as i32);
        sys::opus_encoder_destroy(encoder);
        assert!(n > 0);
        packet.truncate(n as usize);
        packet
    }
}

fn cycle(opus: bool, packet: &[u8]) -> usize {
    let handle = connect(if opus { 1 } else { 3 });
    enqueue(handle, &command(1, 2));
    dequeue(handle);
    let pcm = [0u8; 4 * 2 * 4];
    let mut output = [0u8; 960 * 2 * 4];
    let result = process(handle, if opus { packet } else { &pcm }, &mut output);
    let frames = if opus { 960 } else { 4 };
    assert_eq!(word(&result, 48), frames);
    assert_eq!(word(&result, 52), frames * 2 * 4);
    enqueue(handle, &command(2, 0));
    dequeue(handle);
    let mut completed = 0;
    unsafe {
        assert_eq!(XApuGetResultCount(handle, &mut completed), 0);
        assert_eq!(completed, 3);
        assert_eq!(XApuDisconnect(handle), 0);
    }
    handle
}

fn clients_remain_independent() {
    let a = connect(3);
    let b = connect(3);
    assert_ne!(a, b);
    enqueue(a, &command(1, 1));
    enqueue(b, &command(1, 2));
    dequeue(a);
    unsafe { assert_eq!(XApuDisconnect(a), 0) };

    let c = connect(3);
    assert!(c > b && b > a);
    // A disconnected handle must not address c or consume b's queued result.
    let mut result = [0u8; 80];
    let mut total = 123;
    unsafe {
        assert_eq!(XApuEnqueueCommand(a, command(4, 0).as_ptr(), &mut total), E_INVALIDARG);
        assert_eq!(XApuDequeueResult(a, result.as_mut_ptr()), E_INVALIDARG);
        assert_eq!(XApuGetResultCount(a, &mut total), 0);
        assert_eq!(total, 123);
        assert_eq!(XApuDisconnect(a), E_INVALIDARG);
        assert_eq!(XApuGetResultCount(b, std::ptr::null_mut()), 1);
        assert_eq!(XApuGetResultCount(c, std::ptr::null_mut()), 0);
    }
    dequeue(b);
    let input: Vec<u8> = [10.0f32, 11.0, 20.0, 21.0].into_iter().flat_map(f32::to_le_bytes).collect();
    let mut output = [0u8; 16];
    let result = process(b, &input, &mut output);
    assert_eq!(word(&result, 48), 2);
    assert_eq!(output.as_slice(), input);
    enqueue(b, &command(2, 0));
    dequeue(b);
    unsafe { assert_eq!(XApuDisconnect(b), 0) };

    enqueue(c, &command(1, 1));
    dequeue(c);
    let mut mono = [0u8; 8];
    let result = process(c, &input[..8], &mut mono);
    assert_eq!(word(&result, 48), 2);
    assert_eq!(mono, input[..8]);
    enqueue(c, &command(2, 0));
    dequeue(c);
    unsafe { assert_eq!(XApuDisconnect(c), 0) };

    // Preserve the existing ownership/result behavior when results remain queued.
    for kind in [3, 1] {
        let pending = connect(kind);
        enqueue(pending, &command(1, 1));
        unsafe {
            assert_eq!(XApuDisconnect(pending), PENDING_RESULTS);
            assert_eq!(XApuDisconnect(pending), E_INVALIDARG);
        }
    }
}

#[test]
fn normal_client_lifecycles_release_bookkeeping() {
    // libtest normally retains eprintln! output, which would be counted as
    // client storage. Measure in a child with capture disabled; the parent's
    // output buffer cannot affect the child's allocator.
    const CHILD: &str = "BB_XAPU_LIFECYCLE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "normal_client_lifecycles_release_bookkeeping", "--nocapture"])
            .env(CHILD, "1")
            .output().unwrap();
        println!("{}", String::from_utf8_lossy(&output.stdout));
        let stderr = &output.stderr[output.stderr.len().saturating_sub(2000)..];
        assert!(output.status.success(), "isolated lifecycle checks failed: {}", String::from_utf8_lossy(stderr));
        return;
    }
    clients_remain_independent();
    let packet = opus_packet();
    for i in 0..32 {
        cycle(i % 2 == 0, &packet);
    }
    let mut retained = [0isize; 4];
    let mut previous = 0;
    for delta in &mut retained {
        let before = LIVE_BYTES.load(Relaxed);
        for i in 0..1024 {
            let handle = cycle(i % 2 == 0, &packet);
            assert!(handle > previous);
            previous = handle;
        }
        *delta = LIVE_BYTES.load(Relaxed) - before;
    }
    println!("Four equivalent batches, 1024 stereo PCM/Opus lifecycle cycles each; retained Rust bytes: {retained:?}");
    assert_eq!(retained, [0; 4], "client bookkeeping must not retain storage for historical connections");
}
