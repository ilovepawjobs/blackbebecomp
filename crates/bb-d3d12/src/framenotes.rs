
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const FIRST: u64 = 1_200;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static FRAME: AtomicU64 = AtomicU64::new(0);

static REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static VIDEO_FRAME: AtomicU64 = AtomicU64::new(0);

pub fn video_frame(frame: u64) -> bool {
    VIDEO_FRAME.load(Relaxed) == frame
}

pub fn request_next_frame() {
    REQUESTED.store(true, Relaxed);
}

fn every() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| std::env::var("BLACKBEBE_FRAME_NOTES").ok().and_then(|v| v.parse().ok()).unwrap_or(1_800))
}

pub fn on() -> bool {
    FRAME.load(Relaxed) != 0
}

pub fn note(line: String) {
    if on() {
        LINES.lock().unwrap().push(line);
    }
}

pub fn presented(n: u64, queue: Option<&windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue>, source: Option<&windows::Win32::Graphics::Direct3D12::ID3D12Resource>) {
    if FRAME.swap(0, Relaxed) != 0 {
        let probe = queue.and_then(|q| crate::probe::at_present(q, source, n));
        let mut lines = std::mem::take(&mut *LINES.lock().unwrap());
        let shown: Vec<String> = crate::present::SHOWN.lock().unwrap().iter().map(|r| format!("{r:#x}")).collect();
        lines.push(format!("shown [{}]", shown.join(", ")));
        let dir = std::env::var_os("BLACKBEBE_RUNS_DIR").map(std::path::PathBuf::from).or_else(|| Some(std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Blackbebe").join("runs")));
        if let Some(dir) = dir {
            let _ = std::thread::Builder::new().name("blackbebe frame notes".into()).spawn(move || {
                let _ = std::fs::create_dir_all(&dir);
                let path = dir.join(format!("frame-notes-{n}.txt"));
                if let Some(probe) = probe {
                    match probe.recv_timeout(std::time::Duration::from_secs(15)) {
                        Ok(l) => lines.extend(l),
                        Err(_) => lines.push("probe failed: no answer from the probe's thread in 15 s".into()),
                    }
                }
                let count = lines.len();
                let mut text = lines.join("\n");
                text.push('\n');
                match std::fs::write(&path, text) {
                    Ok(()) => crate::warn(format_args!("frame notes: {count} lines of frame {n} written to {}", path.display())),
                    Err(e) => crate::warn(format_args!("frame notes of frame {n} not written: {e}")),
                }
            });
        }
    }
    let e = every();
    let total = crate::draw::DRAWN.load(Relaxed) + crate::draw::NOT_DRAWN.load(Relaxed) + crate::draw::DISPATCHED.load(Relaxed) + crate::draw::NOT_DISPATCHED.load(Relaxed);
    let busy = total.saturating_sub(LAST_TOTAL.swap(total, Relaxed)) >= 1_000;
    let since = n.saturating_sub(LAST_BUSY_NOTES.load(Relaxed));
    let first_busy = busy && e != 0 && since >= 600;
    if first_busy {
        LAST_BUSY_NOTES.store(n, Relaxed);
        FOLLOW.store(n + FOLLOWS[0], Relaxed);
    }
    let follow = FOLLOW.load(Relaxed);
    let followed = follow != 0 && n + 1 >= follow;
    if followed {
        let base = LAST_BUSY_NOTES.load(Relaxed);
        FOLLOW.store(FOLLOWS.iter().map(|f| base + f).find(|f| *f > n + 1).unwrap_or(0), Relaxed);
    }
    let video = REQUESTED.swap(false, Relaxed);
    if video {
        VIDEO_FRAME.store(n + 1, Relaxed);
    }
    if video || (e != 0 && ((n + 1 >= FIRST && (n + 1) % e == 0) || first_busy || followed)) {
        LINES.lock().unwrap().clear();
        crate::probe::clear();
        FRAME.store(n + 1, Relaxed);
    }
}

pub fn scene_start() -> u64 {
    LAST_BUSY_NOTES.load(Relaxed)
}

static LAST_TOTAL: AtomicU64 = AtomicU64::new(0);
static LAST_BUSY_NOTES: AtomicU64 = AtomicU64::new(0);
static FOLLOW: AtomicU64 = AtomicU64::new(0);
const FOLLOWS: [u64; 8] = [60, 61, 150, 151, 300, 301, 900, 901];
