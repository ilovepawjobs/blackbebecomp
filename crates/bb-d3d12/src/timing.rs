
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

pub const WAIT_FRAME: usize = 0;
pub const PRESENT_X: usize = 1;
pub const SHOW: usize = 2;
pub const DRAW: usize = 3;
pub const DISPATCH: usize = 4;
pub const BUILD: usize = 5;
pub const DXC: usize = 6;
pub const DRIVER: usize = 7;
pub const UPLOAD: usize = 8;
pub const VIEWS: usize = 9;
pub const FILL: usize = 10;
pub static UPLOAD_BYTES: AtomicU64 = AtomicU64::new(0);
const NAMES: [&str; 11] = [
    "the title waiting in WaitFrameEventX",
    "the title in PresentX",
    "showing a frame (copy to the window, Present, its wait)",
    "recording draws (translation lookups, uploads)",
    "recording dispatches",
    "building new pipelines (translation, compiling, the driver; inside recording)",
    "of that, dxc compiling (cache misses)",
    "of that, the driver making PC pipelines",
    "uploads from the title's memory (inside recording)",
    "making PC views and resources at first use (inside recording)",
    "texture fills (inside recording)",
];

static US: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
static N: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

pub struct Timed(usize, Instant);

pub fn timed(k: usize) -> Timed {
    Timed(k, Instant::now())
}

impl Drop for Timed {
    fn drop(&mut self) {
        US[self.0].fetch_add(self.1.elapsed().as_micros() as u64, Relaxed);
        N[self.0].fetch_add(1, Relaxed);
    }
}

pub fn report(frames: u64) {
    static LAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    let now = Instant::now();
    let wall = LAST.lock().unwrap().replace(now).map(|t| now - t);
    let mut parts = Vec::new();
    for k in 0..NAMES.len() {
        let us = US[k].swap(0, Relaxed);
        let n = N[k].swap(0, Relaxed);
        parts.push(format!("{} {:.0} ms in {n}", NAMES[k], us as f64 / 1000.0));
    }
    match wall {
        Some(w) => crate::report(format_args!(
            "frame time over the last {frames} frames: {:.0} ms wall ({:.1} ms a frame); {}; uploaded {:.0} MB",
            w.as_secs_f64() * 1000.0,
            w.as_secs_f64() * 1000.0 / frames as f64,
            parts.join("; "),
            UPLOAD_BYTES.swap(0, Relaxed) as f64 / 1048576.0
        )),
        None => crate::report(format_args!("frame time up to frame {frames}: {}", parts.join("; "))),
    }
}
