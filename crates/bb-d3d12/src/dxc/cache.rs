use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(super) fn read(path: &Path, source: &str) -> Option<Vec<u8>> {
    let mut bytes = fs::read(path).ok()?;
    let payload = 16usize.checked_add(source.len())?;
    if bytes.len() <= payload || bytes.get(..8)? != super::MAGIC
        || u64::from_le_bytes(bytes.get(8..16)?.try_into().ok()?) != source.len() as u64
        || bytes.get(16..payload)? != source.as_bytes()
    {
        return None;
    }
    bytes.drain(..payload);
    Some(bytes)
}

pub(super) fn write(path: &Path, source: &str, dxil: &[u8]) -> bool {
    let mut header = [0u8; 16];
    header[..8].copy_from_slice(super::MAGIC);
    header[8..].copy_from_slice(&(source.len() as u64).to_le_bytes());
    publish(path, |file| {
        file.write_all(&header)?;
        file.write_all(source.as_bytes())?;
        file.write_all(dxil)
    }).is_ok()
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
