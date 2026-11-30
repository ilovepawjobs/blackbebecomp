use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        for next in 0u64.. {
            let path = std::env::temp_dir()
                .join(format!("bb-dxil-native-test-{}-{next}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("create fixture directory: {e}"),
            }
        }
        unreachable!()
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn native_cache_round_trip_and_nonfatal_write_failures() {
    let dir = Directory::new();
    // Initialize OnceLocks and environment in a fresh process, never in other tests.
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "native_cache_child", "--nocapture"])
        .env("LOCALAPPDATA", &dir.0)
        .env("BLACKBEBE_DXIL_CACHE", "1")
        .env("BB_DXIL_TEST_ROOT", &dir.0)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "isolated native cache test failed: {status}"
    );
}

#[test]
#[ignore = "invoked by the parent with an isolated cache directory"]
fn native_cache_child() {
    use bb_d3d12::dxc::{HITS, MISSES, WAIT_FULLY, compile};
    let root =
        PathBuf::from(std::env::var_os("BB_DXIL_TEST_ROOT").expect("isolated parent process"));
    assert_eq!(std::env::var_os("LOCALAPPDATA").unwrap(), root.as_os_str());
    let cache = root.join("Blackbebe").join("dxil-cache");
    let source =
        "RWByteAddressBuffer o : register(u0); [numthreads(1,1,1)] void main() { o.Store(0, 7u); }";
    WAIT_FULLY.with(|w| w.set(true));
    let first = compile(source, "cs_6_6").expect("synthetic HLSL compiles");
    let entries: Vec<_> = fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    let original = fs::read(entry).unwrap();
    let modified = fs::metadata(entry).unwrap().modified().unwrap();
    assert_eq!(compile(source, "cs_6_6").unwrap(), first);
    assert_eq!(HITS.load(Relaxed), 1);
    assert_eq!(MISSES.load(Relaxed), 1);
    assert_eq!(fs::read(entry).unwrap(), original);
    assert_eq!(fs::metadata(entry).unwrap().modified().unwrap(), modified);

    let other = cache.join("another-writer.tmp");
    fs::write(&other, b"unpublished synthetic fixture").unwrap();
    let preserved = root.join("preserved-entry.bin");
    fs::rename(entry, &preserved).unwrap();
    fs::create_dir(entry).unwrap();
    assert_eq!(
        compile(source, "cs_6_6").expect("publication failure is nonfatal"),
        first
    );
    assert!(entry.is_dir());
    assert_eq!(
        fs::read_dir(&cache).unwrap().count(),
        2,
        "no owned scratch file remains"
    );
    fs::remove_dir(entry).unwrap();
    fs::rename(&preserved, entry).unwrap();

    let preserved_cache = root.join("preserved-cache");
    fs::rename(&cache, &preserved_cache).unwrap();
    fs::write(&cache, b"synthetic obstruction").unwrap();
    let changed = source.replace("7u", "8u");
    let second = compile(&changed, "cs_6_6").expect("scratch creation failure is nonfatal");
    assert_ne!(first, second);
    fs::remove_file(&cache).unwrap();
    fs::rename(&preserved_cache, &cache).unwrap();
    assert_eq!(compile(&changed, "cs_6_6").unwrap(), second);
    assert_eq!(compile(&changed, "cs_6_6").unwrap(), second);
    assert_eq!(compile(source, "cs_6_6").unwrap(), first);
    assert_eq!(
        MISSES.load(Relaxed),
        4,
        "two sources plus the two failed persistence attempts"
    );
    assert_eq!(HITS.load(Relaxed), 3, "ordinary reuse must not recompile");
    assert_eq!(fs::read(entry).unwrap(), original);
    assert_eq!(fs::metadata(entry).unwrap().modified().unwrap(), modified);
    assert_eq!(fs::read(other).unwrap(), b"unpublished synthetic fixture");
    assert_eq!(
        fs::read_dir(cache).unwrap().count(),
        3,
        "two entries and the unrelated scratch file"
    );
}
