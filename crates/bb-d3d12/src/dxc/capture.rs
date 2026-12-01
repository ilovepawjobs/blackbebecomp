use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

static BYTES: AtomicUsize = AtomicUsize::new(0);
static FILES: AtomicUsize = AtomicUsize::new(0);
const BUDGET: usize = 64 * 1024 * 1024;

pub(super) struct CompileCapture {
    path: PathBuf,
    size: usize,
}

impl CompileCapture {
    pub(super) fn start(key: u64, profile: &str, source: &str) -> Option<Self> {
        let directory = std::env::var_os("BLACKBEBE_RUNS_DIR").map(PathBuf::from)?;
        if !profile.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') || source.len() > 16 * 1024 * 1024 {
            return None;
        }
        let size = source.len();
        FILES.fetch_update(Relaxed, Relaxed, |n| (n < 32).then_some(n + 1)).ok()?;
        if BYTES.fetch_update(Relaxed, Relaxed, |n| n.checked_add(size).filter(|n| *n <= BUDGET)).is_err() {
            FILES.fetch_sub(1, Relaxed);
            return None;
        }
        let write = || -> std::io::Result<PathBuf> {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            std::fs::create_dir_all(&directory)?;
            let sequence = NEXT.fetch_add(1, Relaxed);
            let path = directory.join(format!("active-dxc-{}-{sequence}-{key:016x}-{profile}.hlsl", std::process::id()));
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
            if let Err(error) = file.write_all(source.as_bytes()) {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
            Ok(path)
        };
        match write() {
            Ok(path) => Some(Self { path, size }),
            Err(error) => {
                BYTES.fetch_sub(size, Relaxed);
                FILES.fetch_sub(1, Relaxed);
                crate::warn(format_args!("dxc input capture key={key:016x} failed: {error}"));
                None
            }
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn finish(self, success: bool) {
        if success && std::fs::remove_file(&self.path).is_ok() {
            BYTES.fetch_sub(self.size, Relaxed);
            FILES.fetch_sub(1, Relaxed);
        }
    }
}
