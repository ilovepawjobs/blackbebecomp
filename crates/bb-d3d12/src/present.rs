
use crate::object::Header;
use crate::{HRESULT, S_OK};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2, IDXGISwapChain3};
use windows::core::Interface;

static WINDOW: AtomicUsize = AtomicUsize::new(0);
pub static PRESENTS: AtomicU64 = AtomicU64::new(0);
pub static PRESENT_THREAD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub static FRAME_REPORT: Mutex<Option<fn(u64)>> = Mutex::new(None);

#[link(name = "user32")]
unsafe extern "system" {
    fn SendMessageTimeoutW(window: usize, msg: u32, w: usize, l: *const u16, flags: u32, timeout: u32, result: *mut usize) -> isize;
}

fn title_fps() {
    let Some((fps, ms)) = crate::overlay::frame() else { return };
    let text: Vec<u16> = format!("Blackbebe - {fps:.1} fps ({ms:.1} ms)").encode_utf16().chain([0]).collect();
    let hwnd = WINDOW.load(Relaxed);
    if hwnd != 0 {
        let mut r = 0usize;
        unsafe { SendMessageTimeoutW(hwnd, 0x000C, 0, text.as_ptr(), 2, 50, &mut r) };
    }
}

fn screenshot_key() -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetAsyncKeyState(key: i32) -> i16;
        fn GetForegroundWindow() -> usize;
    }
    static DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let hwnd = WINDOW.load(Relaxed);
    let (down, focused) = unsafe { (GetAsyncKeyState(0x7B) as u16 & 0x8000 != 0, GetForegroundWindow() == hwnd && hwnd != 0) };
    let was = DOWN.swap(down, Relaxed);
    down && !was && focused
}

pub fn set_window(hwnd: usize) {
    WINDOW.store(hwnd, Relaxed);
}

struct Chain {
    swap: IDXGISwapChain3,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    width: u64,
    height: u32,
}

unsafe impl Send for Chain {}

static CHAIN: Mutex<Option<Chain>> = Mutex::new(None);

#[repr(C)]
pub struct PlaneParameters {
    pub token: u64,
    pub resource_count: u32,
    pub resources: *const *mut Header,
    pub src_view_rects: *const [i32; 4],
    pub dest_placement_base: *const [f32; 4],
    pub color_space: u32,
    pub scale_filter: u32,
    pub extended_desc_count: u32,
    pub extended_descs: *const u8,
    pub flags: u32,
}

#[repr(C)]
pub struct PresentParameters {
    pub immediate_threshold_percent: f32,
    pub view_count: u32,
    pub extended_desc_count: u32,
    pub extended_descs: *const u8,
    pub flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<PlaneParameters>() == 0x48);
    assert!(std::mem::offset_of!(PlaneParameters, flags) == 0x40);
    assert!(std::mem::size_of::<PresentParameters>() == 0x20);
    assert!(std::mem::offset_of!(PresentParameters, extended_descs) == 0x10);
    assert!(std::mem::offset_of!(PresentParameters, flags) == 0x18);
};

unsafe fn log_planes(plane_count: u32, planes: *const PlaneParameters, params: *const PresentParameters) {
    static LAST: Mutex<(String, u32)> = Mutex::new((String::new(), 0));
    let mut text = match unsafe { params.as_ref() } {
        Some(p) => format!("{plane_count} planes, present flags {:#x}, {} views, {} extended present descriptors", p.flags, p.view_count, p.extended_desc_count),
        None => format!("{plane_count} planes, default present parameters"),
    };
    if !planes.is_null() {
        for i in 0..plane_count.min(4) as usize {
            let p = unsafe { &*planes.add(i) };
            let mut rs = Vec::new();
            for k in 0..p.resource_count.min(4) as usize {
                let r = if p.resources.is_null() { std::ptr::null_mut() } else { unsafe { *p.resources.add(k) } };
                if r.is_null() {
                    rs.push("null".to_string());
                } else {
                    let d = unsafe { crate::resource::state(r) }.desc;
                    rs.push(format!("{}x{} format {} flags {:#x}", d.width, d.height, d.format, d.flags));
                }
            }
            let (src, dst) = unsafe { (p.src_view_rects.as_ref().copied(), p.dest_placement_base.as_ref().copied()) };
            text += &format!("; plane {i}: {} resources [{}], colour space {}, scale filter {}, source rect {src:?}, placement {dst:?}, flags {:#x}", p.resource_count, rs.join(", "), p.color_space, p.scale_filter, p.flags);
        }
    }
    let mut last = LAST.lock().unwrap();
    if last.0 != text && last.1 < 24 {
        last.1 += 1;
        crate::warn(format_args!("PresentX at frame {}: {text}", PRESENTS.load(Relaxed) + 1));
        last.0 = text;
    }
}

fn transition(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

pub fn barrier(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    transition(resource, before, after)
}

fn make_chain(queue: &ID3D12CommandQueue, width: u64, height: u32, format: u32) -> Option<Chain> {
    let hwnd = WINDOW.load(Relaxed);
    if hwnd == 0 {
        crate::trace(format_args!("PresentX: the game has no window yet"));
        return None;
    }
    let device = crate::device::device()?;
    unsafe {
        let pc = &crate::device::state(device).pc;
        let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width as u32,
            Height: height,
            Format: DXGI_FORMAT(format as i32),
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        let swap = factory.CreateSwapChainForHwnd(queue, HWND(hwnd as *mut _), &desc, None, None);
        let swap = match swap {
            Ok(s) => s.cast::<IDXGISwapChain3>().ok()?,
            Err(e) => {
                crate::trace(format_args!("PresentX: CreateSwapChainForHwnd failed: {e}"));
                return None;
            }
        };
        let allocator: ID3D12CommandAllocator = pc.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let list: ID3D12GraphicsCommandList = pc.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
        let _ = list.Close();
        crate::trace(format_args!("PresentX: a {width}x{height} swap chain (format {format}) on the game's window"));
        Some(Chain { swap, allocator, list, width, height })
    }
}

struct PresentRoute {
    token: u64,
    plane_count: u32,
    resource_count: u32,
    guest: usize,
}

fn show(queue: &ID3D12CommandQueue, source: Option<ID3D12Resource>, width: u64, height: u32, format: u32, route: PresentRoute) {
    let _t = crate::timing::timed(crate::timing::SHOW);
    let gpu_done = crate::frames::qpc();
    let mut c = CHAIN.lock().unwrap();
    if c.is_none() {
        *c = make_chain(queue, width, height, format);
    }
    let Some(chain) = c.as_mut() else { return };
    let host_ok;
    unsafe {
        let index = chain.swap.GetCurrentBackBufferIndex();
        let Ok(back) = chain.swap.GetBuffer::<ID3D12Resource>(index) else { return };
        let _ = chain.allocator.Reset();
        let _ = chain.list.Reset(&chain.allocator, None);
        let copied = source.is_some() && width == chain.width && height == chain.height;
        if let Some(src) = source.as_ref() {
            if std::env::var_os("BLACKBEBE_CAPTURE_SCREEN").is_none() {
                capture(queue, src, width, height);
            }
            chain.list.ResourceBarrier(&[transition(src, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE), transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST)]);
            if copied {
                chain.list.CopyResource(&back, src);
            }
            chain.list.ResourceBarrier(&[transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON), transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT)]);
        }
        let submitted = crate::list::close_piece(&chain.list).is_ok();
        if submitted {
            queue.ExecuteCommandLists(&[Some(chain.list.cast::<ID3D12CommandList>().unwrap())]);
            crate::diagnose::removed_after("ExecuteCommandLists of the copy to the window");
        }
        crate::diagnose::removed_after("the window copy's barriers and copy (before the overlay)");
        crate::overlay::draw(queue, index, &back, (chain.width, chain.height), crate::overlay::window_size(WINDOW.load(Relaxed)), format);
        crate::diagnose::removed_after("the stats overlay (Direct3D 11 on 12, Direct2D)");
        if screenshot_key() {
            let dir = std::env::current_dir().unwrap_or_default().join("runs").join("shots");
            let _ = std::fs::create_dir_all(&dir);
            let file = dir.join(format!("shot_{}.bmp", PRESENTS.load(Relaxed) + 1));
            save_frame(queue, &back, chain.width, chain.height, file.clone().into_os_string(), false, PRESENTS.load(Relaxed) + 1);
            crate::warn(format_args!("screenshot saved: {}", file.display()));
        }
        {
            static AT: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
            let at = AT.get_or_init(|| std::env::var("BLACKBEBE_SHOT_AT").ok().map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect()).unwrap_or_default());
            let (frame, start) = (PRESENTS.load(Relaxed) + 1, crate::framenotes::scene_start());
            if !at.is_empty() && start != 0 && at.iter().any(|n| start + n == frame) {
                let file = crate::draw::crash_dir().join(format!("scene-{frame}-plus{}.bmp", frame - start));
                save_frame(queue, &back, chain.width, chain.height, file.clone().into_os_string(), false, frame);
                crate::warn(format_args!("scene picture saved: {}", file.display()));
            }
        }
        if std::env::var_os("BLACKBEBE_CAPTURE_SCREEN").is_some() && source.is_some() {
            capture(queue, &back, chain.width, chain.height);
        }
        let frame = PRESENTS.load(Relaxed) + 1;
        if crate::framenotes::video_frame(frame) {
            let path = crate::draw::crash_dir().join(format!("video-window-{frame}.bmp"));
            save_frame_scaled(queue, &back, chain.width, chain.height, path.into_os_string(), false, frame, 4);
        }
        let r = chain.swap.Present(1, DXGI_PRESENT(0));
        host_ok = submitted && copied && r.0 == 0;
        if crate::framenotes::video_frame(frame) {
            let host = source.as_ref().map_or(0, |p| p.as_raw() as usize);
            crate::warn(format_args!(
                "present-route frame {frame} token {:#x} planes {} plane0_resources {} guest {:#x} host {host:#x} input {width}x{height} format {format} backbuffer {} {}x{} copy_submitted {} dxgi {:#010x}",
                route.token, route.plane_count, route.resource_count, route.guest,
                index, chain.width, chain.height, submitted && copied, r.0 as u32
            ));
        }
        crate::diagnose::removed_after("Present to the window");
        if r.is_err() && PRESENTS.load(Relaxed) < 3 {
            crate::trace(format_args!("PresentX: Present failed: {r:?}"));
        }
        let pc = &crate::device::state(crate::device::device().unwrap()).pc;
        if let Ok(f) = pc.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) {
            let _ = queue.Signal(&f, 1);
            if f.GetCompletedValue() < 1 {
                let _ = f.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default());
            }
        }
    }
    let n = PRESENTS.fetch_add(1, Relaxed) + 1;
    crate::census::presented(n);
    crate::framenotes::presented(n, Some(queue), source.as_ref());
    crate::pix::presented(n, crate::framenotes::scene_start());
    title_fps();
    if n <= 3 || n % 300 == 0 {
        crate::trace(format_args!("PresentX: frame {n} shown"));
    }
    if n % 300 == 0 {
        crate::sched::report(300);
        crate::timing::report(300);
        crate::frames::report(300);
        crate::report(format_args!(
            "views read through another dimension so far: {} made again as a one-slice 2D array, {} bound as null views",
            crate::draw::VIEWS_REMADE.load(Relaxed),
            crate::draw::VIEWS_NULLED.load(Relaxed)
        ));
        crate::report(format_args!(
            "64-bit image atomics so far: {} bound through an R32G32_UINT view made again; R32G32 textures not made castable: {}",
            crate::draw::ATOMIC64_VIEWS.load(Relaxed),
            crate::resource::ATOMIC64_PLAIN.load(Relaxed)
        ));
        crate::report(format_args!(
            "null buffer views so far: {} reads bound as null raw views (read 0), {} writes bound as null raw views (dropped)",
            crate::draw::NULL_BUFFER_READS.load(Relaxed),
            crate::draw::NULL_BUFFER_WRITES.load(Relaxed)
        ));
        crate::report(format_args!(
            "texture copies so far: {} made on the PC, {} refused; DispatchX thread counts not whole groups: {}",
            crate::draw::COPIES.load(Relaxed),
            crate::draw::COPIES_REFUSED.load(Relaxed),
            crate::draw::PARTIAL_GROUPS.load(Relaxed)
        ));
        crate::report(format_args!(
            "compiled shader cache so far: {} from disk, {} compiled; upload pages reserved but not committed (read as zeros): {}",
            crate::dxc::HITS.load(Relaxed),
            crate::dxc::MISSES.load(Relaxed),
            crate::draw::UNCOMMITTED_READS.load(Relaxed)
        ));
        crate::report(format_args!(
            "texture fills so far: {} by the detiler, {} by XG",
            crate::draw::DETILED.load(Relaxed),
            crate::draw::XG_FILLS.load(Relaxed)
        ));
        let k: Vec<f64> = crate::draw::UP_KIND.iter().map(|a| a.swap(0, Relaxed) as f64 / 1048576.0).collect();
        crate::report(format_args!("buffer reads over the last 300 frames: vertex {:.0} MB, table views {:.0} MB, root buffers {:.0} MB, index {:.0} MB", k[0], k[1], k[2], k[3]));
        let mut big: Vec<((u64, u64), u64)> = crate::draw::BIG_VIEWS.lock().unwrap().take().unwrap_or_default().into_iter().collect();
        big.sort_by_key(|(k, n)| std::cmp::Reverse(k.1 * n));
        let parts: Vec<String> = big.iter().take(8).map(|((va, b), n)| format!("{va:#x} {:.1} MB x{n}", *b as f64 / 1048576.0)).collect();
        crate::report(format_args!("table views of 1 MB or more: {} distinct; by bytes read: {}", big.len(), parts.join(", ")));
        crate::report(format_args!(
            "resident buffer copies: {:.0} MB held, {:.0} MB copied and {:.0} ms fingerprinting over the last 300 frames",
            crate::draw::RESIDENT_BYTES.load(Relaxed) as f64 / 1048576.0,
            crate::draw::RESIDENT_COPIED.swap(0, Relaxed) as f64 / 1048576.0,
            crate::draw::RESIDENT_HASH_US.swap(0, Relaxed) as f64 / 1000.0
        ));
        crate::watched::report(300);
        crate::gpupages::report(300);
        crate::draw::mirror_report(300);
        crate::report(format_args!(
            "queries so far: {} begun, {} ended, {} ended early at a piece's end, {} resolved; texture-to-buffer copies read back: {}; {} bytes copied back to the title, {} calls refused; 8-byte words not zero in what came back over the last 300 frames: {}",
            crate::query::BEGUN.load(Relaxed),
            crate::query::ENDED.load(Relaxed),
            crate::query::SPLIT.load(Relaxed),
            crate::query::RESOLVED.load(Relaxed),
            crate::draw::READ_BACKS.load(Relaxed),
            crate::query::COPIED_BACK.load(Relaxed),
            crate::query::REFUSED.load(Relaxed),
            crate::query::NONZERO.swap(0, Relaxed)
        ));
        crate::report(format_args!("pipeline builds left for a later frame so far (frame build budget): {}; PC pipelines made on helper threads so far: {}", crate::draw::BUILDS_DEFERRED.load(Relaxed), crate::draw::PC_MADE_ASYNC.load(Relaxed)));
        let skips = crate::draw::take_skips();
        let total: u64 = skips.iter().map(|(_, n)| n).sum();
        if total > 0 {
            let top: Vec<String> = skips.iter().take(12).map(|(r, n)| format!("{n} x {r}")).collect();
            crate::report(format_args!("skipped over the last 300 frames: {total}; by reason: {}", top.join(" | ")));
        }
        let [c0, c1] = crate::draw::canaries();
        if c0.0 > 0 || c1.0 > 0 {
            crate::warn(format_args!("written through unused heap slots (a shader read a table entry nobody filled): slot 0: {} dwords {:x?}; slot 1: {} dwords {:x?}", c0.0, c0.1, c1.0, c1.1));
        }
        let (cut, id) = crate::draw::loops_cut();
        if cut > 0 {
            let by: Vec<String> = crate::draw::loops_cut_by_shader().iter().map(|(i, n)| format!("{i:#010x}: {n}")).collect();
            crate::warn(format_args!("shader loops cut by their guard (65,536 passes) so far: {cut}; the last in the shader with id {id:#010x}; by shader: {}", by.join(", ")));
        }
        if let Some(f) = *FRAME_REPORT.lock().unwrap() {
            f(300);
        }
    }
    crate::frames::presented(route.token, gpu_done, crate::frames::qpc(), host_ok);
}

pub static SHOWN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

pub fn is_shown(r: &windows::Win32::Graphics::Direct3D12::ID3D12Resource) -> bool {
    SHOWN.lock().unwrap().contains(&(windows::core::Interface::as_raw(r) as usize))
}

pub unsafe extern "system" fn present_x(queue: *mut Header, plane_count: u32, planes: *const PlaneParameters, params: *const PresentParameters) -> HRESULT {
    let _t = crate::timing::timed(crate::timing::PRESENT_X);
    PRESENT_THREAD.store(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }, Relaxed);
    let call = crate::frames::qpc();
    {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if std::env::var_os("BLACKBEBE_TRACE_PRESENTS").is_some() && N.fetch_add(1, Relaxed) < 40 {
            let r = unsafe { planes.as_ref().filter(|p| plane_count > 0 && p.resource_count > 0 && !p.resources.is_null()).map(|p| *p.resources as usize).unwrap_or(0) };
            let pc = if r == 0 { None } else { unsafe { crate::resource::pc_resource(r as *mut Header) } };
            crate::warn(format_args!("present {} on queue {queue:p}: plane 0 resource {r:#x} PC {:?} ({plane_count} planes)", N.load(Relaxed), pc.map(|p| windows::core::Interface::as_raw(&p))));
        }
    }
    unsafe { log_planes(plane_count, planes, params) };
    let first = if plane_count > 0 { unsafe { planes.as_ref() } } else { None };
    let token = first.map_or(0, |p| p.token);
    if plane_count == 1 {
        let result = crate::frames::wait_early_present_origin(token);
        if result < 0 { return result; }
    }
    let resource = first.filter(|p| p.resource_count > 0 && !p.resources.is_null()).map(|p| unsafe { *p.resources });
    let route = PresentRoute {
        token,
        plane_count,
        resource_count: first.map_or(0, |p| p.resource_count),
        guest: resource.map_or(0, |p| p as usize),
    };
    let (pc_res, width, height, format) = match resource {
        Some(r) if !r.is_null() => {
            let d = unsafe { crate::resource::state(r) }.desc;
            (unsafe { crate::resource::pc_resource(r) }, d.width, d.height, d.format)
        }
        _ => (None, 3840, 2160, 28),
    };
    if let Some(p) = &pc_res {
        let raw = windows::core::Interface::as_raw(p) as usize;
        let mut shown = SHOWN.lock().unwrap();
        if !shown.contains(&raw) && shown.len() < 16 {
            shown.push(raw);
            crate::probe::shown(p);
        }
    }
    let q = unsafe { crate::queue::state(queue) };
    let pcq = q.pc.clone();
    q.worker.send(crate::sched::Work::Then(Box::new(move || show(&pcq, pc_res, width, height, format, route))));
    crate::frames::present_called(token, call, crate::frames::qpc());
    S_OK
}

fn capture(queue: &ID3D12CommandQueue, source: &ID3D12Resource, width: u64, height: u32) {
    let Some(path) = std::env::var_os("BLACKBEBE_CAPTURE") else { return };
    let spec = std::env::var("BLACKBEBE_CAPTURE_AT").unwrap_or_else(|_| "1".into());
    let (from, to) = match spec.split_once('-') {
        Some((a, b)) => (a.parse().unwrap_or(1u64), b.parse().unwrap_or(1u64)),
        None => (spec.parse().unwrap_or(1u64), spec.parse().unwrap_or(1u64)),
    };
    let frame = PRESENTS.load(Relaxed) + 1;
    if frame < from || frame > to {
        return;
    }
    let step: u64 = std::env::var("BLACKBEBE_CAPTURE_STEP").ok().and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
    if (frame - from) % step != 0 {
        return;
    }
    let stats = path.to_string_lossy().ends_with(".stats");
    let path: std::ffi::OsString = if from == to {
        path
    } else {
        let p = std::path::PathBuf::from(&path);
        p.with_file_name(format!("{}_{frame}.bmp", p.file_stem().and_then(|s| s.to_str()).unwrap_or("frame"))).into_os_string()
    };
    save_frame(queue, source, width, height, path, stats, frame);
}

fn save_frame(queue: &ID3D12CommandQueue, source: &ID3D12Resource, width: u64, height: u32, path: std::ffi::OsString, stats: bool, frame: u64) {
    save_frame_scaled(queue, source, width, height, path, stats, frame, 1);
}

fn save_frame_scaled(queue: &ID3D12CommandQueue, source: &ID3D12Resource, width: u64, height: u32, path: std::ffi::OsString, stats: bool, frame: u64, scale: usize) {
    let Some(device) = crate::device::device() else { return };
    unsafe {
        let pc = &crate::device::state(device).pc;
        let desc = source.GetDesc();
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        pc.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total));
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let buffer_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: total,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut readback: Option<ID3D12Resource> = None;
        if pc.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut readback).is_err() {
            return;
        }
        let Some(readback) = readback else { return };
        let Ok(allocator) = pc.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT) else { return };
        let Ok(list) = pc.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None) else { return };
        list.ResourceBarrier(&[transition(source, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&readback),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(source),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        list.ResourceBarrier(&[transition(source, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        if crate::list::close_piece(&list).is_ok() {
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            crate::diagnose::removed_after("ExecuteCommandLists of a frame capture");
        }
        let Ok(f) = pc.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) else { return };
        let _ = queue.Signal(&f, 1);
        if f.GetCompletedValue() < 1 {
            let _ = f.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default());
        }
        let mut p: *mut c_void = std::ptr::null_mut();
        if readback.Map(0, None, Some(&mut p)).is_err() || p.is_null() {
            return;
        }
        if stats {
            let bytes = std::slice::from_raw_parts(p as *const u8, total as usize);
            let pitch = footprint.Footprint.RowPitch as usize;
            let mean = |x0: usize, x1: usize, y0: usize, y1: usize, st: usize| {
                let (mut sum, mut n) = (0u64, 0u64);
                for y in (y0..y1.min(height as usize)).step_by(st) {
                    for x in (x0..x1.min(width as usize)).step_by(st) {
                        let i = y * pitch + x * 4;
                        sum += bytes[i] as u64 + bytes[i + 1] as u64 + bytes[i + 2] as u64;
                        n += 3;
                    }
                }
                sum as f64 / n.max(1) as f64
            };
            crate::warn(format_args!("frame {frame}: mean {:.1}, text area {:.1}", mean(0, width as usize, 0, height as usize, 32), mean(2600, 3840, 1950, 2150, 4)));
            readback.Unmap(0, None);
            return;
        }
        let (w, h) = ((width as usize).div_ceil(scale), (height as usize).div_ceil(scale));
        let pitch = footprint.Footprint.RowPitch as usize;
        let row = (w * 3).next_multiple_of(4);
        let mut bmp = Vec::with_capacity(54 + row * h);
        let size = (54 + row * h) as u32;
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&size.to_le_bytes());
        bmp.extend_from_slice(&[0, 0, 0, 0]);
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&(w as i32).to_le_bytes());
        bmp.extend_from_slice(&(h as i32).to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&24u16.to_le_bytes());
        bmp.extend_from_slice(&[0u8; 24]);
        let bytes = std::slice::from_raw_parts(p as *const u8, total as usize);
        for y in (0..h).rev() {
            let line = &bytes[y * scale * pitch..y * scale * pitch + width as usize * 4];
            for x in 0..w {
                let x = x * scale * 4;
                bmp.extend_from_slice(&[line[x + 2], line[x + 1], line[x]]);
            }
            bmp.resize(bmp.len() + (row - w * 3), 0);
        }
        let first: [u8; 4] = bytes[..4].try_into().unwrap();
        readback.Unmap(0, None);
        crate::trace(format_args!("capture: frame saved to {} (first pixel RGBA {first:?})", std::path::Path::new(&path).display()));
        let _ = std::fs::write(&path, bmp);
    }
}
