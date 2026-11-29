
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
        let d = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Blackbebe").join("dxil-cache");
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
    if let Some(f) = &file {
        if let Ok(bytes) = std::fs::read(f) {
            let n = source.len();
            if bytes.len() > 16 + n && &bytes[..8] == MAGIC && u64::from_le_bytes(bytes[8..16].try_into().unwrap()) == n as u64 && &bytes[16..16 + n] == source.as_bytes() {
                HITS.fetch_add(1, Relaxed);
                return Ok(bytes[16 + n..].to_vec());
            }
        }
    }
    MISSES.fetch_add(1, Relaxed);
    let _t = crate::timing::timed(crate::timing::DXC);
    let dxil = compile_bounded(source, profile, file.clone())?;
    if let Some(f) = &file {
        let mut out = Vec::with_capacity(16 + source.len() + dxil.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(source.len() as u64).to_le_bytes());
        out.extend_from_slice(source.as_bytes());
        out.extend_from_slice(&dxil);
        let tmp = f.with_extension(format!("tmp{}", std::process::id()));
        if std::fs::write(&tmp, &out).is_ok() && std::fs::rename(&tmp, f).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    Ok(dxil)
}

std::thread_local! {
    pub static WAIT_FULLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static FRAME_WAIT: std::sync::Mutex<(u64, u64)> = std::sync::Mutex::new((u64::MAX, 0));

fn frame_budget_ms() -> u64 {
    static B: OnceLock<u64> = OnceLock::new();
    *B.get_or_init(|| std::env::var("BLACKBEBE_DXC_FRAME_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(40))
}

struct Turn;
static TURNS: (std::sync::Mutex<usize>, std::sync::Condvar) = (std::sync::Mutex::new(0), std::sync::Condvar::new());

impl Turn {
    fn take() -> Turn {
        static MAX: OnceLock<usize> = OnceLock::new();
        let max = *MAX.get_or_init(|| std::env::var("BLACKBEBE_DXC_THREADS").ok().and_then(|v| v.parse().ok()).filter(|n| *n > 0).unwrap_or(8));
        let mut running = TURNS.1.wait_while(TURNS.0.lock().unwrap(), |n| *n >= max).unwrap();
        *running += 1;
        Turn
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *TURNS.0.lock().unwrap() -= 1;
        TURNS.1.notify_one();
    }
}

pub const PENDING: &str = "compiling (still running";

fn compile_bounded(source: &str, profile: &str, file: Option<std::path::PathBuf>) -> Result<Vec<u8>, String> {
    use std::collections::HashMap;
    use std::sync::{Arc, Condvar, Mutex};
    type Slot = Arc<(Mutex<Option<Result<Vec<u8>, String>>>, Condvar)>;
    static RUNNING: Mutex<Option<HashMap<u64, Slot>>> = Mutex::new(None);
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
                wait = std::time::Duration::ZERO;
                s.clone()
            }
            None => {
                let s: Slot = Arc::new((Mutex::new(None), Condvar::new()));
                m.insert(key, s.clone());
                let (src, prof, out) = (source.to_owned(), profile.to_owned(), s.clone());
                std::thread::Builder::new()
                    .name("blackbebe dxc".into())
                    .spawn(move || {
                        let _turn = Turn::take();
                        let t = std::time::Instant::now();
                        let r = compile_now(&src, &prof);
                        let took = t.elapsed();
                        if took.as_secs_f64() > 1.0 {
                            crate::warn(format_args!("dxc took {:.1} s for a {prof} shader of {} lines ({} bytes){}", took.as_secs_f64(), src.lines().count(), src.len(), if r.is_ok() { "" } else { ", and failed" }));
                        }
                        if let (Ok(d), Some(f)) = (&r, &file) {
                            let mut b = Vec::with_capacity(16 + src.len() + d.len());
                            b.extend_from_slice(MAGIC);
                            b.extend_from_slice(&(src.len() as u64).to_le_bytes());
                            b.extend_from_slice(src.as_bytes());
                            b.extend_from_slice(d);
                            let tmp = f.with_extension(format!("tmp{}b", std::process::id()));
                            if std::fs::write(&tmp, &b).is_ok() && std::fs::rename(&tmp, f).is_err() {
                                let _ = std::fs::remove_file(&tmp);
                            }
                        }
                        *out.0.lock().unwrap() = Some(r);
                        out.1.notify_all();
                    })
                    .map_err(|e| format!("no thread for dxc: {e}"))?;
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
            if let Some(m) = RUNNING.lock().unwrap().as_mut() {
                m.remove(&key);
            }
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
    #[test]
    fn cache_returns_the_same_dxil_only_for_the_same_source() {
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
}
