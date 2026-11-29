
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const FIRST: u64 = 1_200;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static FRAME: AtomicU64 = AtomicU64::new(0);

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

pub fn presented(n: u64) {
    if FRAME.swap(0, Relaxed) != 0 {
        let mut lines = std::mem::take(&mut *LINES.lock().unwrap());
        let shown: Vec<String> = crate::present::SHOWN.lock().unwrap().iter().map(|r| format!("{r:#x}")).collect();
        lines.push(format!("shown [{}]", shown.join(", ")));
        let dir = std::env::var_os("BLACKBEBE_RUNS_DIR").map(std::path::PathBuf::from).or_else(|| Some(std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Blackbebe").join("runs")));
        if let Some(dir) = dir {
            let count = lines.len();
            let _ = std::thread::Builder::new().name("blackbebe frame notes".into()).spawn(move || {
                let _ = std::fs::create_dir_all(&dir);
                let path = dir.join(format!("frame-notes-{n}.txt"));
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
    if e != 0 && n + 1 >= FIRST && (n + 1) % e == 0 {
        LINES.lock().unwrap().clear();
        FRAME.store(n + 1, Relaxed);
    }
}
