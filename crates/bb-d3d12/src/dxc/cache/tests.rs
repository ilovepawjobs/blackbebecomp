use super::*;
use std::sync::{Arc, Barrier, mpsc};
use std::time::Duration;

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let path = std::env::temp_dir().join(format!(
                "bb-dxil-write-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create fixture directory: {e}"),
            }
        }
    }

    fn entries(&self) -> Vec<PathBuf> {
        let mut entries: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        entries
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn preserves_v1_encoding_and_replaces_an_existing_entry() {
    let dir = Directory::new();
    let path = dir.0.join("entry.bin");
    let source = "[numthreads(1,1,1)] void main() {}";
    // Filesystem fixtures; native compiled payloads are exercised by dxc_cache.rs.
    for payload in [
        b"first compiled fixture".as_slice(),
        b"second compiled fixture".as_slice(),
    ] {
        write(&path, source, payload);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[..8], super::super::MAGIC);
        assert_eq!(
            u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            source.len() as u64
        );
        assert_eq!(&bytes[16..16 + source.len()], source.as_bytes());
        assert_eq!(&bytes[16 + source.len()..], payload);
        assert_eq!(dir.entries(), vec![path.clone()]);
    }
}

#[test]
fn publishing_does_not_publish_another_writers_open_file() {
    let dir = Directory::new();
    let path = dir.0.join("entry.bin");
    let (ready_a, a_ready) = mpsc::channel();
    let (finish_a, a_finish) = mpsc::channel();
    let (ready_b, b_ready) = mpsc::channel();
    let (finish_b, b_finish) = mpsc::channel();
    std::thread::scope(|s| {
        let target = &path;
        let a = s.spawn(move || {
            publish(target, |file| {
                file.write_all(b"complete first entry")?;
                ready_a.send(()).unwrap();
                a_finish.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(())
            })
        });
        a_ready.recv_timeout(Duration::from_secs(5)).unwrap();
        let b = s.spawn(move || {
            publish(target, |file| {
                ready_b.send(()).unwrap();
                b_finish.recv_timeout(Duration::from_secs(5)).unwrap();
                file.write_all(b"complete second entry")
            })
        });
        b_ready.recv_timeout(Duration::from_secs(5)).unwrap();
        finish_a.send(()).unwrap();
        let result_a = a.join().unwrap();
        let first = fs::read(&path);
        finish_b.send(()).unwrap();
        let result_b = b.join().unwrap();
        result_a.unwrap();
        assert_eq!(first.unwrap(), b"complete first entry");
        result_b.unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"complete second entry");
    });
    assert_eq!(dir.entries(), vec![path]);
}

#[test]
fn concurrent_same_entry_readers_observe_only_complete_entries() {
    let dir = Directory::new();
    let path = dir.0.join("entry.bin");
    let entries: Vec<_> = (0..8)
        .map(|id| format!("complete fixture {id}: {}", "synthetic data ".repeat(512)).into_bytes())
        .collect();
    publish(&path, |file| file.write_all(&entries[0])).unwrap();
    let start = Arc::new(Barrier::new(entries.len() + 1));
    let published = AtomicU64::new(0);
    std::thread::scope(|s| {
        for entry in &entries {
            let start = start.clone();
            let path = &path;
            let published = &published;
            s.spawn(move || {
                start.wait();
                for _ in 0..16 {
                    // Windows may deny a competing rename; persistence is best effort.
                    if publish(path, |file| file.write_all(entry)).is_ok() {
                        published.fetch_add(1, Relaxed);
                    }
                }
            });
        }
        start.wait();
        let mut read = 0;
        for _ in 0..500 {
            if let Ok(bytes) = fs::read(&path) {
                read += 1;
                assert!(
                    entries.contains(&bytes),
                    "a reader observed an incomplete entry"
                );
            }
        }
        assert!(read > 0);
    });
    assert!(published.load(Relaxed) > 0);
    assert!(entries.contains(&fs::read(&path).unwrap()));
    assert_eq!(dir.entries(), vec![path]);
}

#[test]
fn concurrent_different_entries_remain_independent() {
    let dir = Directory::new();
    std::thread::scope(|s| {
        for id in 0..8 {
            let path = dir.0.join(format!("entry-{id}.bin"));
            s.spawn(move || {
                let bytes = format!("complete synthetic fixture {id}");
                for _ in 0..16 {
                    publish(&path, |file| file.write_all(bytes.as_bytes())).unwrap();
                }
                assert_eq!(fs::read(path).unwrap(), bytes.as_bytes());
            });
        }
    });
    assert_eq!(dir.entries().len(), 8);
}

#[test]
fn failed_write_cleans_only_its_own_scratch_and_preserves_existing_data() {
    let dir = Directory::new();
    let path = dir.0.join("entry.bin");
    fs::write(&path, b"existing entry").unwrap();
    let (other_path, mut other_file) = temporary(&path).unwrap();
    other_file
        .write_all(b"another writer's unfinished entry")
        .unwrap();
    let result = publish(&path, |file| {
        file.write_all(b"unfinished write")?;
        Err(io::Error::other("synthetic write failure"))
    });
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"existing entry");
    assert_eq!(
        fs::read(&other_path).unwrap(),
        b"another writer's unfinished entry"
    );
    assert_eq!(dir.entries().len(), 2);
    other_file.write_all(b" still writable").unwrap();
    drop(other_file);
}

#[test]
fn publication_failure_cleans_its_scratch_without_removing_other_files() {
    let dir = Directory::new();
    let path = dir.0.join("entry.bin");
    fs::create_dir(&path).unwrap();
    let other = dir.0.join("another-writer.tmp");
    fs::write(&other, b"untouched fixture").unwrap();
    assert!(publish(&path, |file| file.write_all(b"complete entry")).is_err());
    assert!(path.is_dir());
    assert_eq!(fs::read(&other).unwrap(), b"untouched fixture");
    assert_eq!(dir.entries().len(), 2);
    // The public best-effort writer must not turn a persistence error into failure.
    write(
        &path,
        "[numthreads(1,1,1)] void main() {}",
        b"compiled fixture",
    );
    assert_eq!(dir.entries().len(), 2);
}

#[test]
fn scratch_creation_failure_leaves_existing_files_unchanged() {
    let dir = Directory::new();
    let parent = dir.0.join("not-a-directory");
    fs::write(&parent, b"existing fixture").unwrap();
    let path = parent.join("entry.bin");
    assert!(publish(&path, |_| panic!("write called without a scratch file")).is_err());
    write(
        &path,
        "[numthreads(1,1,1)] void main() {}",
        b"compiled fixture",
    );
    assert_eq!(fs::read(&parent).unwrap(), b"existing fixture");
    assert_eq!(dir.entries(), vec![parent]);
}
