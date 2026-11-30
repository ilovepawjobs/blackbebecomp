use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(super) fn write(path: &Path, source: &str, dxil: &[u8]) {
    let mut bytes = Vec::with_capacity(16 + source.len() + dxil.len());
    bytes.extend_from_slice(super::MAGIC);
    bytes.extend_from_slice(&(source.len() as u64).to_le_bytes());
    bytes.extend_from_slice(source.as_bytes());
    bytes.extend_from_slice(dxil);
    // Persistence is best effort: a successful compile must remain successful.
    let _ = publish(path, |file| file.write_all(&bytes));
}

fn temporary(path: &Path) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let next = NEXT.fetch_add(1, Relaxed);
        let tmp = path.with_extension(format!("tmp{}-{next}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn publish(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let (tmp, mut file) = temporary(path)?;
    let result = write(&mut file);
    // Close our file before publishing; no other writer can hold this scratch file.
    drop(file);
    let result = result.and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
#[path = "cache/tests.rs"]
mod tests;
