
use std::collections::BTreeSet;
use std::sync::Mutex;

#[derive(Default)]
struct Frame {
    draws: [u32; 3],
    dispatches: [u32; 3],
    psos: BTreeSet<usize>,
}

static FRAME: Mutex<Option<Frame>> = Mutex::new(None);

pub fn kind(pso: usize) -> usize {
    if pso == 0 {
        return 0;
    }
    let s = unsafe { crate::pso::state(pso as *const crate::object::Header) };
    match s.shaders.first() {
        Some((_, b)) if b.starts_with(b"DXBC") => 1,
        Some(_) => 2,
        None => 0,
    }
}

pub fn draw(pso: usize, dispatch: bool) {
    let k = kind(pso);
    let mut f = FRAME.lock().unwrap();
    let f = f.get_or_insert_with(Frame::default);
    if dispatch { f.dispatches[k] += 1 } else { f.draws[k] += 1 }
    if pso != 0 && f.psos.insert(pso) {
        dump_used(pso, k);
    }
}

fn dump_used(pso: usize, kind: usize) {
    static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    let Some(dir) = std::env::var_os("BLACKBEBE_DUMP_USED") else { return };
    static HASHES: std::sync::OnceLock<Option<BTreeSet<u64>>> = std::sync::OnceLock::new();
    let hashes = HASHES.get_or_init(|| std::env::var("BLACKBEBE_DUMP_USED_HASHES").ok().map(|value| {
        value.split(',').filter_map(|s| u64::from_str_radix(s.trim(), 16).ok()).collect()
    }));
    let s = unsafe { crate::pso::state(pso as *const crate::object::Header) };
    let mut seen = SEEN.lock().unwrap();
    if seen.contains(&pso) {
        return;
    }
    if let Some(hashes) = hashes {
        if seen.len() >= 32 || !s.shaders.iter().any(|(_, bytes)| hashes.contains(&crate::draw::code_hash(bytes))) {
            return;
        }
    }
    seen.push(pso);
    let n = seen.len() - 1;
    let dir = std::path::PathBuf::from(dir);
    let _ = std::fs::create_dir_all(&dir);
    let mut names = Vec::new();
    for (stage, b) in &s.shaders {
        let f = format!("p{n:03}_{stage}.{}", if kind == 1 { "dxbc" } else { "isa" });
        let _ = std::fs::write(dir.join(&f), b);
        names.push(f);
    }
    for (what, b) in &s.meta {
        let _ = std::fs::write(dir.join(format!("p{n:03}_{what}.bin")), b);
    }
    if !s.root_signature.is_null() {
        let rs = unsafe { crate::rootsig::state(s.root_signature) };
        let _ = std::fs::write(dir.join(format!("p{n:03}_rootsig.bin")), &rs.blob);
    }
    crate::warn(format_args!("pipeline {n} first used ({}, {}): {}", if s.compute { "compute" } else { "graphics" }, ["none", "DXIL", "RDNA 2"][kind], names.join(" ")));
}

pub fn dump_refused(pso: usize, why: &str) {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if !(why.contains("MRTZ") || why.contains("DB_SHADER_CONTROL") || why.contains("no packet")) {
        return;
    }
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if n >= 48 {
        return;
    }
    let Some(dir) = std::env::var_os("BLACKBEBE_RUNS_DIR").map(std::path::PathBuf::from) else { return };
    let _ = std::fs::create_dir_all(&dir);
    let s = unsafe { crate::pso::state(pso as *const crate::object::Header) };
    for (stage, b) in &s.shaders {
        let _ = std::fs::write(dir.join(format!("refused-{n:02}_{stage}.bin")), b);
    }
    for (what, b) in &s.meta {
        let _ = std::fs::write(dir.join(format!("refused-{n:02}_{what}.bin")), b);
    }
    let _ = std::fs::write(dir.join(format!("refused-{n:02}_why.txt")), format!("pipeline {pso:#x}: {why}
"));
}

pub fn presented(n: u64) {
    let f = FRAME.lock().unwrap().take().unwrap_or_default();
    let in_window = std::env::var("BLACKBEBE_CENSUS_FRAMES").ok().and_then(|v| v.split_once('-').map(|(a, b)| (a.parse::<u64>().unwrap_or(0), b.parse::<u64>().unwrap_or(0)))).is_some_and(|(a, b)| n >= a && n <= b);
    if n <= 8 || n % 300 == 0 || in_window {
        crate::warn(format_args!(
            "frame {n}: draws none/DXIL/RDNA2 {:?}, dispatches {:?}, {} pipelines; drawn so far {}, not drawn {}",
            f.draws, f.dispatches, f.psos.len(), crate::draw::DRAWN.load(std::sync::atomic::Ordering::Relaxed), crate::draw::NOT_DRAWN.load(std::sync::atomic::Ordering::Relaxed)
        ));
        if n % 300 == 0 {
            crate::overlay::log_memory(n);
            crate::memcensus::at_frame(n);
            crate::bigalloc::report(n);
            crate::draw::memo_report(n);
        }
    }
}
