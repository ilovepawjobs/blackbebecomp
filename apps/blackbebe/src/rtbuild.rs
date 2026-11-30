
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static BATCHED: AtomicUsize = AtomicUsize::new(0);
static REHYDRATE: AtomicUsize = AtomicUsize::new(0);
static COPY: AtomicUsize = AtomicUsize::new(0);
static PREBUILD: AtomicUsize = AtomicUsize::new(0);

type F4 = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
type F5 = unsafe extern "system" fn(usize, usize, usize, usize, usize) -> usize;

unsafe extern "system" fn batched2x(this: usize, list: usize, n: usize, descs: usize) -> usize {
    bb_d3d12::rt::batched2x(n as u32, descs);
    if bb_d3d12::rt::pc_builds_on() && unsafe { bb_d3d12::rt::pc_build(list as *mut _, n as u32, descs, false) } {
        return 0;
    }
    unsafe { std::mem::transmute::<usize, F4>(BATCHED.load(Relaxed))(this, list, n, descs) }
}

unsafe extern "system" fn rehydrate(this: usize, list: usize, n: usize, descs: usize, overrides: usize) -> usize {
    bb_d3d12::rt::rehydrate(n as u32, descs);
    if bb_d3d12::rt::pc_builds_on() && unsafe { bb_d3d12::rt::pc_build(list as *mut _, n as u32, descs, true) } {
        return 0;
    }
    unsafe { std::mem::transmute::<usize, F5>(REHYDRATE.load(Relaxed))(this, list, n, descs, overrides) }
}

unsafe extern "system" fn copy(this: usize, list: usize, dest: usize, source: usize, mode: usize) -> usize {
    bb_d3d12::rt::copy(mode as u32);
    if bb_d3d12::rt::pc_builds_on() && unsafe { bb_d3d12::rt::pc_copy(list as *mut _, dest as u64, source as u64, mode as u32) } {
        return 0;
    }
    unsafe { std::mem::transmute::<usize, F5>(COPY.load(Relaxed))(this, list, dest, source, mode) }
}

unsafe extern "system" fn prebuild(this: usize, inputs: usize, stream: usize, info: usize) -> usize {
    bb_d3d12::rt::prebuild();
    unsafe { std::mem::transmute::<usize, F4>(PREBUILD.load(Relaxed))(this, inputs, stream, info) }
}

pub fn hook(name: &str, real: usize) -> usize {
    if std::env::var_os("BLACKBEBE_RT_LOG").is_some_and(|v| v == "0") {
        return real;
    }
    let method = name.strip_prefix('?').and_then(|n| n.split('@').next()).unwrap_or("");
    let (slot, ours): (&AtomicUsize, usize) = match method {
        "BuildRaytracingAccelerationStructureBatched2X" => (&BATCHED, batched2x as usize),
        "RehydrateRaytracingAccelerationStructureBatched2X" => (&REHYDRATE, rehydrate as usize),
        "CopyRaytracingAccelerationStructure" => (&COPY, copy as usize),
        "GetRaytracingAccelerationStructurePrebuildInfo" => (&PREBUILD, prebuild as usize),
        _ => return real,
    };
    slot.store(real, Relaxed);
    eprintln!("Blackbebe: XboxBvhBuilder::{method} counted (bb_d3d12::rt), then forwarded to the title's DLL");
    ours
}
