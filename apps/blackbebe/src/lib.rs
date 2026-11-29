
mod amd;
mod amd_patch;
mod apitrace;
mod clwb;
mod sampler;
mod crash;
mod files;
mod guardheap;

unsafe extern "C" {
    fn rand_s(value: *mut u32) -> i32;
}

fn probe(at: &str) {
    if std::env::var_os("BLACKBEBE_PROBE").is_some() {
        let mut v = 0u32;
        let e = unsafe { rand_s(&mut v) };
        println!("Blackbebe: probe {at}: rand_s error {e}");
    }
}
mod imports;
mod network;
mod xuser;
mod gamesave;
mod vpad;
mod modules;
mod window;

use std::path::{Path, PathBuf};

#[unsafe(no_mangle)]
pub extern "C" fn blackbebe_run() -> i32 {
    main();
    0
}

fn main() {
    let Some(game) = std::env::args().nth(1).map(PathBuf::from) else {
        eprintln!("usage: blackbebe <path to the title's executable>");
        return;
    };
    println!("Blackbebe: loading {}", game.display());
    let dir = game.parent().map(Path::to_path_buf).unwrap_or_default();
    files::set_game_folder(dir.clone());
    *bb_dstorage::PATH_MAP.lock().unwrap() = Some(|p| files::map(p).map(|(m, _)| m));
    *bb_dstorage::FENCE_SIGNAL.lock().unwrap() = Some(bb_d3d12::fence::signal_from_dstorage);
    let mut resolver = imports::Resolver::new(dir.clone());
    let exe = match resolver.load_image(&game) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("Blackbebe: the game did not load: {e}");
            std::process::exit(2);
        }
    };
    resolver.report();
    if let Some(bb_loader::Exported::Address(hooks)) =
        resolver.image(exe).export(&bb_pe::ImportName::Name { hint: 0, name: "__XMemAllocationHooks__".into() }).cloned()
    {
        bb_xmem::bind_hooks(hooks as *const bb_xmem::AllocationHooks);
        println!("Blackbebe: the game's allocation hooks are at {hooks:#x}");
    }
    {
        let game = resolver.image(exe);
        unsafe { amd_patch::patch_game(game.base, game.image.size_of_image as usize) };
        if let Some(d) = game.image.directories.get(3) {
            sampler::set_game(game.base, game.image.size_of_image as usize, d.rva, d.size);
        }
    }
    if std::env::var_os("BLACKBEBE_LOAD_ONLY").is_some() {
        println!("Blackbebe: loaded, not run (BLACKBEBE_LOAD_ONLY)");
        return;
    }
    resolver.register_images();
    crash::install();
    amd::install();
    *bb_d3d12::present::FRAME_REPORT.lock().unwrap() = Some(|frames| {
        amd::report(frames);
        sampler::report(frames);
    });
    sampler::start();
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(period: u32) -> u32;
    }
    unsafe { timeBeginPeriod(1) };
    for ms in [1u32, 4] {
        let t = std::time::Instant::now();
        for _ in 0..10 {
            unsafe { windows_sys::Win32::System::Threading::Sleep(ms) };
        }
        eprintln!("Blackbebe: Sleep({ms}) takes {:.2} ms here", t.elapsed().as_secs_f64() * 100.0);
    }
    xuser::init();
    crash::invalid_parameter_handler();
    let watch = std::env::var("BLACKBEBE_WATCHDOG").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
    crash::watchdog(watch);
    crash::stall_watch(12);
    let _ = std::env::set_current_dir(&dir);
    probe("before DllMains");
    let new = resolver.take_unattached();
    let exe_image = resolver.image(exe).clone();
    *imports::RESOLVER.lock().unwrap() = Some(resolver);
    modules::attach(new);
    probe("after DllMains");
    if let Err(e) = bb_loader::tls::install(&exe_image) {
        eprintln!("Blackbebe: thread-local storage for the game failed: {e:?}");
        std::process::exit(3);
    }
    probe("before the entry point");
    if std::env::var_os("BLACKBEBE_DEBUG_BREAK").is_some_and(|v| v == "1") {
        unsafe { windows_sys::Win32::System::Diagnostics::Debug::DebugBreak() };
    }
    let entry = exe_image.entry();
    let heap = unsafe { windows_sys::Win32::System::Memory::GetProcessHeap() };
    println!("Blackbebe: running the game's entry point at {entry:#x} (process heap {heap:?})");
    let code = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn() -> u32>(entry)() };
    println!("Blackbebe: the game returned {code}");
}
