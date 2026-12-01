
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D::Dxc::{CLSID_DxcCompiler, DxcBuffer, DxcCreateInstance, IDxcBlob, IDxcCompiler3, IDxcResult};
use windows::core::{HSTRING, Interface, PCWSTR};

const SDK: &str = r"C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64";

fn load() -> Result<(), String> {
    static LOADED: OnceLock<Result<(), String>> = OnceLock::new();
    LOADED
        .get_or_init(|| {
            let dir = std::env::var("BLACKBEBE_DXC_DIR").unwrap_or_else(|_| SDK.to_owned());
            for dll in ["dxil.dll", "dxcompiler.dll"] {
                let path = HSTRING::from(format!("{dir}\\{dll}"));
                if unsafe { windows::Win32::System::LibraryLoader::LoadLibraryW(&path) }.is_ok() {
                    continue;
                }
                let bare = HSTRING::from(dll);
                if unsafe { windows::Win32::System::LibraryLoader::LoadLibraryW(&bare) }.is_err() {
                    return Err(format!("{dll} not found in {dir} (the Windows SDK's shader compiler)"));
                }
            }
            Ok(())
        })
        .clone()
}

fn cache_dir() -> Option<&'static std::path::PathBuf> {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        if std::env::var_os("BLACKBEBE_DXIL_CACHE").is_some_and(|v| v == "0") {
            return None;
        }
        let d = match std::env::var_os("BLACKBEBE_DXIL_CACHE_DIR") {
            Some(path) if !path.is_empty() => std::path::PathBuf::from(path),
            Some(_) => return None,
            None => std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Blackbebe").join("dxil-cache"),
        };
        std::fs::create_dir_all(&d).ok()?;
        Some(d)
    })
    .as_ref()
}

fn compiler_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let dir = std::env::var("BLACKBEBE_DXC_DIR").unwrap_or_else(|_| SDK.to_owned());
        match std::fs::metadata(format!(r"{dir}\dxcompiler.dll")) {
            Ok(m) => format!("{}:{:?}", m.len(), m.modified().ok()),
            Err(_) => "unknown".into(),
        }
    })
}

fn hash(seed: u64, parts: &[&[u8]]) -> u64 {
    let mut h = seed;
    for p in parts {
        for &b in *p {
            h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
        h = (h ^ 0xff).wrapping_mul(0x100_0000_01b3);
    }
    h
}

const MAGIC: &[u8; 8] = b"BBDXIL1\0";

mod cache;
mod capture;

pub static HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn compile(source: &str, profile: &str) -> Result<Vec<u8>, String> {
    let guarded;
    let source = if source.contains("bb_loop_cut") {
        let id = hash(0x9e37_79b9_7f4a_7c15, &[source.as_bytes()]) as u32;
        crate::trace(format_args!("a shader with loop guards: id {id:#010x} ({profile})"));
        guarded = format!("#define BB_ID {id:#x}u\n{source}");
        guarded.as_str()
    } else {
        source
    };
    use std::sync::atomic::Ordering::Relaxed;
    let id = compiler_id();
    let parts: [&[u8]; 3] = [id.as_bytes(), profile.as_bytes(), source.as_bytes()];
    let file = cache_dir().map(|d| d.join(format!("{:016x}{:016x}-{profile}.bin", hash(0xcbf2_9ce4_8422_2325, &parts), hash(0x6c62_272e_07bb_0142, &parts))));
    if let Some(hit) = file.as_deref().and_then(|path| cache::read(path, source)) {
        HITS.fetch_add(1, Relaxed);
        return Ok(hit);
    }
    MISSES.fetch_add(1, Relaxed);
    let _t = crate::timing::timed(crate::timing::DXC);
    compile_bounded(source, profile, file)
}

std::thread_local! {
    pub static WAIT_FULLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static FRAME_WAIT: std::sync::Mutex<(u64, u64)> = std::sync::Mutex::new((u64::MAX, 0));

fn frame_budget_ms() -> u64 {
    static B: OnceLock<u64> = OnceLock::new();
    *B.get_or_init(|| std::env::var("BLACKBEBE_DXC_FRAME_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(40))
}

fn max_threads() -> usize {
    static MAX: OnceLock<usize> = OnceLock::new();
    *MAX.get_or_init(|| std::env::var("BLACKBEBE_DXC_THREADS").ok().and_then(|v| v.parse().ok()).filter(|n| *n > 0).unwrap_or(8))
}

type Slot = std::sync::Arc<(std::sync::Mutex<Option<Result<Vec<u8>, String>>>, std::sync::Condvar)>;
static RUNNING: std::sync::Mutex<Option<std::collections::HashMap<u64, Slot>>> = std::sync::Mutex::new(None);

fn retire(key: u64, slot: &Slot) {
    if let Some(m) = RUNNING.lock().unwrap().as_mut() {
        if m.get(&key).is_some_and(|current| std::sync::Arc::ptr_eq(current, slot)) {
            m.remove(&key);
        }
    }
}

struct Job {
    key: u64,
    source: String,
    profile: String,
    file: Option<std::path::PathBuf>,
    out: Slot,
}

struct Pool {
    queue: std::sync::Mutex<std::collections::VecDeque<Job>>,
    wake: std::sync::Condvar,
    spawned: std::sync::Mutex<usize>,
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool {
        queue: std::sync::Mutex::new(std::collections::VecDeque::new()),
        wake: std::sync::Condvar::new(),
        spawned: std::sync::Mutex::new(0),
    })
}

fn run_job(job: Job) {
    let t = std::time::Instant::now();
    let cached = job.file.as_deref().and_then(|path| cache::read(path, &job.source));
    let reused = cached.is_some();
    let capture = if reused { None } else { capture::CompileCapture::start(job.key, &job.profile, &job.source) };
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros();
    crate::warn(format_args!("dxc work start key={:016x} thread={thread} profile={} time_us={time} source_bytes={} cache_hit={reused} input={}", job.key, job.profile, job.source.len(), capture.as_ref().map(|c| c.path().display().to_string()).unwrap_or_else(|| "unavailable".into())));
    let r = cached.map_or_else(|| compile_now(&job.source, &job.profile), Ok);
    let took = t.elapsed();
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros();
    crate::warn(format_args!("dxc work end key={:016x} thread={thread} profile={} time_us={time} elapsed_ms={:.3} status={}", job.key, job.profile, took.as_secs_f64() * 1000.0, match &r { Ok(_) => "ready".into(), Err(e) => format!("error:{e}") }));
    if let Some(capture) = capture {
        capture.finish(r.is_ok());
    }
    if took.as_secs_f64() > 1.0 {
        crate::warn(format_args!(
            "dxc took {:.1} s for a {} shader of {} lines ({} bytes){}",
            took.as_secs_f64(),
            job.profile,
            job.source.lines().count(),
            job.source.len(),
            if r.is_ok() { "" } else { ", and failed" }
        ));
    }
    let wrote_disk = reused || match (&r, &job.file) {
        (Ok(d), Some(f)) => cache::write(f, &job.source, d),
        _ => false,
    };
    let should_evict = wrote_disk || r.is_err();
    *job.out.0.lock().unwrap() = Some(r);
    if should_evict {
        retire(job.key, &job.out);
    }
    job.out.1.notify_all();
}

fn enqueue(job: Job) -> Result<(), String> {
    let p = pool();
    let mut spawned = p.spawned.lock().unwrap();
    if *spawned < max_threads() {
        let worker = std::thread::Builder::new().name("blackbebe dxc".into()).spawn(move || loop {
            let job = {
                let mut q = p.queue.lock().unwrap();
                while q.is_empty() {
                    q = p.wake.wait(q).unwrap();
                }
                q.pop_front().unwrap()
            };
            run_job(job);
        });
        match worker {
            Ok(_) => *spawned += 1,
            Err(e) if *spawned == 0 => return Err(format!("no thread for dxc: {e}")),
            Err(_) => {}
        }
    }
    drop(spawned);
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros();
    crate::warn(format_args!("dxc queued key={:016x} thread={thread} profile={} time_us={time} source_bytes={}", job.key, job.profile, job.source.len()));
    p.queue.lock().unwrap().push_back(job);
    p.wake.notify_one();
    Ok(())
}

pub const PENDING: &str = "compiling (still running";

fn joined_wait(wait: std::time::Duration, background: bool) -> std::time::Duration {
    if background { wait } else { std::time::Duration::ZERO }
}

fn compile_bounded(source: &str, profile: &str, file: Option<std::path::PathBuf>) -> Result<Vec<u8>, String> {
    use std::collections::HashMap;
    use std::sync::{Arc, Condvar, Mutex};
    let key = hash(0x5555_5555_5555_5555, &[profile.as_bytes(), source.as_bytes()]);
    let mut wait = std::time::Duration::from_millis(std::env::var("BLACKBEBE_DXC_WAIT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2000));
    let frame = crate::present::PRESENTS.load(std::sync::atomic::Ordering::Relaxed);
    let budget = frame_budget_ms();
    let spent = {
        let mut g = FRAME_WAIT.lock().unwrap();
        if g.0 != frame {
            *g = (frame, 0);
        }
        g.1
    };
    wait = wait.min(std::time::Duration::from_millis(budget.saturating_sub(spent)));
    let background = WAIT_FULLY.with(|w| w.get());
    if background {
        wait = std::time::Duration::from_secs(300);
    }
    let slot = {
        let mut running = RUNNING.lock().unwrap();
        let m = running.get_or_insert_with(HashMap::new);
        match m.get(&key) {
            Some(s) => {
                wait = joined_wait(wait, background);
                s.clone()
            }
            None => {
                let s: Slot = Arc::new((Mutex::new(None), Condvar::new()));
                m.insert(key, s.clone());
                drop(running);
                if let Err(e) = enqueue(Job { key, source: source.to_owned(), profile: profile.to_owned(), file, out: s.clone() }) {
                    retire(key, &s);
                    return Err(e);
                }
                s
            }
        }
    };
    let (lock, cv) = &*slot;
    let waited = std::time::Instant::now();
    let g = cv.wait_timeout_while(lock.lock().unwrap(), wait, |r| r.is_none()).unwrap().0;
    if !wait.is_zero() && !background {
        let mut f = FRAME_WAIT.lock().unwrap();
        if f.0 == frame {
            f.1 += waited.elapsed().as_millis() as u64;
        }
    }
    match g.as_ref() {
        Some(r) => {
            let r = r.clone();
            drop(g);
            retire(key, &slot);
            r
        }
        None => Err(format!("{PENDING} after {} ms; skipped for now)", wait.as_millis())),
    }
}

fn compile_now(source: &str, profile: &str) -> Result<Vec<u8>, String> {
    load()?;
    unsafe {
        let compiler: IDxcCompiler3 = DxcCreateInstance(&CLSID_DxcCompiler).map_err(|e| format!("DxcCreateInstance: {e}"))?;
        let args: Vec<HSTRING> = ["-E", "main", "-T", profile, "-O3", "-HV", "2021"].iter().map(|a| HSTRING::from(*a)).collect();
        let argp: Vec<PCWSTR> = args.iter().map(|a| PCWSTR(a.as_ptr())).collect();
        let buffer = DxcBuffer { Ptr: source.as_ptr() as *const _, Size: source.len(), Encoding: 65001 };
        let result: IDxcResult = compiler.Compile(&buffer, Some(&argp), None).map_err(|e| format!("Compile: {e}"))?;
        let status = result.GetStatus().map_err(|e| format!("GetStatus: {e}"))?;
        if status.is_err() {
            let messages = result
                .GetErrorBuffer()
                .ok()
                .map(|b| {
                    let p = b.GetBufferPointer() as *const u8;
                    String::from_utf8_lossy(std::slice::from_raw_parts(p, b.GetBufferSize())).into_owned()
                })
                .unwrap_or_default();
            return Err(format!("{status:?}: {messages}"));
        }
        let blob: IDxcBlob = result.GetResult().map_err(|e| format!("GetResult: {e}"))?;
        let p = blob.GetBufferPointer() as *const u8;
        let _ = blob.cast::<IDxcBlob>();
        Ok(std::slice::from_raw_parts(p, blob.GetBufferSize()).to_vec())
    }
}

#[cfg(test)]
mod tests {
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn cache_returns_the_same_dxil_only_for_the_same_source() {
        let _guard = TEST_LOCK.lock().unwrap();
        use std::sync::atomic::Ordering::Relaxed;
        super::WAIT_FULLY.with(|w| w.set(true));
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let a = format!("// cache test {stamp}\nRWByteAddressBuffer o : register(u0);\n[numthreads(1,1,1)] void main() {{ o.Store(0, 7u); }}\n");
        let b = a.replace("7u", "8u");
        let (h0, m0) = (super::HITS.load(Relaxed), super::MISSES.load(Relaxed));
        let first = super::compile(&a, "cs_6_6").expect("compiles");
        let again = super::compile(&a, "cs_6_6").expect("compiles");
        assert_eq!(first, again, "the cached DXIL is what dxc made");
        let other = super::compile(&b, "cs_6_6").expect("compiles");
        assert_ne!(first, other, "a changed source is compiled, not taken from the cache");
        assert_eq!(super::MISSES.load(Relaxed) - m0, 2, "two sources, two compiles");
        assert_eq!(super::HITS.load(Relaxed) - h0, 1, "the repeat came from the disk");
    }

    #[test]
    fn running_map_evicts_completed_and_failed_compiles() {
        let _guard = TEST_LOCK.lock().unwrap();
        super::WAIT_FULLY.with(|w| w.set(true));
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let bad = format!("void main() {{ undefined_symbol_{stamp}(); }}\n");
        assert!(super::compile(&bad, "cs_6_6").is_err());
        let key = super::hash(0x5555_5555_5555_5555, &[b"cs_6_6", bad.as_bytes()]);
        assert!(!super::RUNNING.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(&key)));
    }

    #[test]
    fn completed_waiters_do_not_remove_replacement_jobs() {
        let _guard = TEST_LOCK.lock().unwrap();
        let old: super::Slot = Default::default();
        let current: super::Slot = Default::default();
        let key = 0xEED12345u64;
        super::RUNNING.lock().unwrap().get_or_insert_with(Default::default).insert(key, current.clone());
        super::retire(key, &old);
        assert!(super::RUNNING.lock().unwrap().as_ref().unwrap().get(&key).is_some_and(|s| std::sync::Arc::ptr_eq(s, &current)));
        super::retire(key, &current);
        assert!(!super::RUNNING.lock().unwrap().as_ref().unwrap().contains_key(&key));
    }

    #[test]
    fn only_background_callers_wait_for_in_flight_compiles() {
        let wait = std::time::Duration::from_secs(300);
        assert_eq!(super::joined_wait(wait, true), wait);
        assert_eq!(super::joined_wait(wait, false), std::time::Duration::ZERO);
    }

    #[test]
    fn queued_job_reuses_an_exact_result_published_before_it_starts() {
        let _guard = TEST_LOCK.lock().unwrap();
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let file = std::env::temp_dir().join(format!("bb_dxc_queued_{stamp}.bin"));
        let source = "this shader must not run through the compiler";
        let result = b"DXBC fixture result";
        let out: super::Slot = Default::default();
        assert!(super::cache::write(&file, source, result));
        super::run_job(super::Job { key: 0, source: source.into(), profile: "cs_6_6".into(), file: Some(file.clone()), out: out.clone() });
        let value = out.0.lock().unwrap();
        assert_eq!(value.as_ref().unwrap().as_ref().unwrap(), result);
        assert!(super::cache::read(&file, "another source").is_none());
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn background_compiles_release_results_after_writing_cache() {
        let _guard = TEST_LOCK.lock().unwrap();
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let source = format!("[numthreads(1,1,1)] void main() {{ uint value = {}u; }}", stamp as u32);
        let profile = "cs_6_6";
        let key = super::hash(0x5555_5555_5555_5555, &[profile.as_bytes(), source.as_bytes()]);
        let file = std::env::temp_dir().join(format!("bb_dxc_background_{stamp}.bin"));
        let slot: super::Slot = Default::default();
        super::RUNNING.lock().unwrap().get_or_insert_with(Default::default).insert(key, slot.clone());
        super::enqueue(super::Job { key, source: source.clone(), profile: profile.into(), file: Some(file.clone()), out: slot.clone() }).unwrap();
        let result = slot.1.wait_timeout_while(slot.0.lock().unwrap(), std::time::Duration::from_secs(30), |r| r.is_none()).unwrap().0;
        assert!(result.as_ref().expect("background compiler completed").is_ok());
        assert!(!super::RUNNING.lock().unwrap().as_ref().unwrap().contains_key(&key));
        let bytes = std::fs::read(&file).unwrap();
        assert_eq!(&bytes[..8], super::MAGIC);
        assert_eq!(&bytes[16..16 + source.len()], source.as_bytes());
        assert!(*super::pool().spawned.lock().unwrap() <= super::max_threads());
        std::fs::remove_file(file).unwrap();
    }
}
