
use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_CREATE_DEVICE_BGRA_SUPPORT, ID3D11DeviceContext, ID3D11Resource};
use windows::Win32::Graphics::Direct3D11on12::{D3D11_RESOURCE_FLAGS, D3D11On12CreateDevice, ID3D11On12Device};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIDevice, IDXGIFactory4, IDXGISurface};
use windows::core::{Interface, w};

#[derive(Clone, Default)]
struct Sample {
    cpu_share: f64,
    cpu_cores: f64,
    system_share: f64,
    gpu: Option<(f64, String)>,
    vram: Option<(u64, u64)>,
    ram: u64,
    committed: u64,
}

static SAMPLE: Mutex<Option<Sample>> = Mutex::new(None);

struct Frames {
    second: std::time::Instant,
    count: u32,
    worst: f64,
    last: std::time::Instant,
    fps: f64,
    ms: f64,
    worst_ms: f64,
    drawn: u64,
    skipped: u64,
    dispatched: u64,
    per_frame: (f64, f64, f64),
}

static FRAMES: Mutex<Option<Frames>> = Mutex::new(None);

pub fn enabled() -> bool {
    std::env::var("BLACKBEBE_OVERLAY").map(|v| v != "0").unwrap_or(true)
}

pub fn frame() -> Option<(f64, f64)> {
    let now = std::time::Instant::now();
    let mut g = FRAMES.lock().unwrap();
    let f = g.get_or_insert_with(|| Frames { second: now, count: 0, worst: 0.0, last: now, fps: 0.0, ms: 0.0, worst_ms: 0.0, drawn: 0, skipped: 0, dispatched: 0, per_frame: (0.0, 0.0, 0.0) });
    let dt = now.duration_since(f.last).as_secs_f64() * 1000.0;
    f.last = now;
    f.worst = f.worst.max(dt);
    f.count += 1;
    let secs = now.duration_since(f.second).as_secs_f64();
    if secs < 1.0 {
        return None;
    }
    f.fps = f.count as f64 / secs;
    f.ms = 1000.0 / f.fps.max(0.001);
    f.worst_ms = f.worst;
    let (d, s, x) = (crate::draw::DRAWN.load(Relaxed), crate::draw::NOT_DRAWN.load(Relaxed), crate::draw::DISPATCHED.load(Relaxed));
    let n = f.count as f64;
    f.per_frame = (d.saturating_sub(f.drawn) as f64 / n, s.saturating_sub(f.skipped) as f64 / n, x.saturating_sub(f.dispatched) as f64 / n);
    (f.drawn, f.skipped, f.dispatched) = (d, s, x);
    f.second = now;
    f.count = 0;
    f.worst = 0.0;
    Some((f.fps, f.ms))
}

fn text(render: (u64, u32), window: (u32, u32)) -> String {
    let f = FRAMES.lock().unwrap();
    let s = SAMPLE.lock().unwrap().clone().unwrap_or_default();
    let mut t = String::new();
    if let Some(f) = f.as_ref() {
        t += &format!("Blackbebe   {:.1} fps   {:.1} ms   (worst {:.1} ms)\n", f.fps, f.ms, f.worst_ms);
        t += &format!("Draws {:.0} / frame   skipped {:.0}   dispatches {:.0}\n", f.per_frame.0, f.per_frame.1, f.per_frame.2);
    }
    t += &format!("CPU  game {:.0}% ({:.1} cores)   system {:.0}%\n", s.cpu_share, s.cpu_cores, s.system_share);
    t += &match &s.gpu {
        Some((p, kind)) => format!("GPU  {p:.0}% ({kind})\n"),
        None => "GPU  -\n".into(),
    };
    let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
    t += &match s.vram {
        Some((used, budget)) => format!("VRAM {:.1} GB used (budget {:.1})   RAM {:.1} GB in use, {:.1} GB committed\n", gb(used), gb(budget), gb(s.ram), gb(s.committed)),
        None => format!("RAM  {:.1} GB in use, {:.1} GB committed\n", gb(s.ram), gb(s.committed)),
    };
    t += &format!("{}x{} -> window {}x{}", render.0, render.1, window.0, window.1);
    t
}

fn filetime(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

fn start_sampler() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("blackbebe overlay stats".into()).spawn(sampler);
    });
}

fn sampler() {
    use windows::Win32::System::Performance::*;
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
    unsafe {
        let mut si = SYSTEM_INFO::default();
        GetSystemInfo(&mut si);
        let cores = si.dwNumberOfProcessors.max(1) as f64;
        let me = GetCurrentProcess();
        let pid = std::process::id();
        let mut query = PDH_HQUERY::default();
        let mut counter = PDH_HCOUNTER::default();
        let pdh = PdhOpenQueryW(None, 0, &mut query) == 0 && PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut counter) == 0;
        if pdh {
            PdhCollectQueryData(query);
        }
        let adapter = adapter();
        let times = || {
            let (mut c, mut e, mut k, mut u) = Default::default();
            let _ = GetProcessTimes(me, &mut c, &mut e, &mut k, &mut u);
            let (mut si, mut sk, mut su) = Default::default();
            let _ = GetSystemTimes(Some(&mut si), Some(&mut sk), Some(&mut su));
            (filetime(k) + filetime(u), filetime(si), filetime(sk) + filetime(su), std::time::Instant::now())
        };
        let mut before = times();
        let tag = format!("pid_{pid}_");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let now = times();
            let wall = now.3.duration_since(before.3).as_secs_f64() * 1e7;
            let busy = now.0.saturating_sub(before.0) as f64;
            let (idle, total) = (now.1.saturating_sub(before.1) as f64, now.2.saturating_sub(before.2) as f64);
            let mut s = Sample {
                cpu_cores: busy / wall.max(1.0),
                cpu_share: 100.0 * busy / (wall.max(1.0) * cores),
                system_share: if total > 0.0 { 100.0 * (total - idle) / total } else { 0.0 },
                ..Default::default()
            };
            before = now;
            if pdh && PdhCollectQueryData(query) == 0 {
                let (mut size, mut count) = (0u32, 0u32);
                let _ = PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
                if size > 0 {
                    let mut buf = vec![0u64; size as usize / 8 + 1];
                    let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
                    if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) == 0 {
                        let mut by_kind: std::collections::BTreeMap<String, f64> = Default::default();
                        for k in 0..count as usize {
                            let it = &*items.add(k);
                            let name = it.szName.to_string().unwrap_or_default();
                            if !name.starts_with(&tag) || it.FmtValue.CStatus != 0 {
                                continue;
                            }
                            let kind = name.rsplit("engtype_").next().unwrap_or("?").to_string();
                            *by_kind.entry(kind).or_default() += it.FmtValue.Anonymous.doubleValue;
                        }
                        s.gpu = Some(by_kind.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)).map(|(k, v)| (v.min(100.0), k)).unwrap_or((0.0, "idle".into())));
                    }
                }
            }
            if let Some(a) = adapter.as_ref() {
                let mut m = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                if a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut m).is_ok() {
                    s.vram = Some((m.CurrentUsage, m.Budget));
                }
            }
            let mut pm = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
            if K32GetProcessMemoryInfo(me, &mut pm, pm.cb).as_bool() {
                s.ram = pm.WorkingSetSize as u64;
                s.committed = pm.PagefileUsage as u64;
            }
            *SAMPLE.lock().unwrap() = Some(s);
        }
    }
}

fn adapter() -> Option<IDXGIAdapter3> {
    let device = crate::device::device()?;
    unsafe {
        let luid = crate::device::state(device).pc.GetAdapterLuid();
        let f: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        f.EnumAdapterByLuid(luid).ok()
    }
}

pub(crate) fn vram_room(fraction: f64) -> bool {
    static ADAPTER: std::sync::OnceLock<Option<IDXGIAdapter3>> = std::sync::OnceLock::new();
    let Some(a) = ADAPTER.get_or_init(adapter).as_ref() else { return true };
    let mut m = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    if unsafe { a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut m) }.is_err() || m.Budget == 0 {
        return true;
    }
    (m.CurrentUsage as f64) < fraction * m.Budget as f64
}

struct Overlay {
    on12: ID3D11On12Device,
    context: ID3D11DeviceContext,
    d2d: ID2D1DeviceContext,
    format: IDWriteTextFormat,
    text: ID2D1SolidColorBrush,
    back: ID2D1SolidColorBrush,
    targets: Vec<Option<(ID3D11Resource, ID2D1Bitmap1)>>,
    size: f32,
}

unsafe impl Send for Overlay {}

static OVERLAY: Mutex<Option<Result<Overlay, ()>>> = Mutex::new(None);

fn make(queue: &ID3D12CommandQueue, height: u32) -> windows::core::Result<Overlay> {
    let device = crate::device::device().ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(-1)))?;
    unsafe {
        let pc = &crate::device::state(device).pc;
        let (mut d11, mut context) = (None, None);
        D3D11On12CreateDevice(pc, D3D11_CREATE_DEVICE_BGRA_SUPPORT.0 as u32, None, Some(&[Some(queue.cast()?)]), 0, Some(&mut d11), Some(&mut context), None)?;
        let d11 = d11.unwrap();
        let on12: ID3D11On12Device = d11.cast()?;
        let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let d2d_device = factory.CreateDevice(&d11.cast::<IDXGIDevice>()?)?;
        let d2d = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let size = (height as f32 / 50.0).max(12.0);
        let format = dw.CreateTextFormat(w!("Consolas"), None, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
        let text = d2d.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.55, g: 1.0, b: 0.55, a: 1.0 }, None)?;
        let back = d2d.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.6 }, None)?;
        Ok(Overlay { on12, context: context.unwrap(), d2d, format, text, back, targets: Vec::new(), size })
    }
}

pub fn draw(queue: &ID3D12CommandQueue, index: u32, back: &ID3D12Resource, render: (u64, u32), window: (u32, u32), format: u32) {
    if !enabled() {
        return;
    }
    start_sampler();
    let mut g = OVERLAY.lock().unwrap();
    if g.is_none() {
        let made = if matches!(format, 28 | 87) {
            make(queue, render.1).map_err(|e| crate::warn(format_args!("the stats overlay is off: {e}")))
        } else {
            crate::warn(format_args!("the stats overlay is off: Direct2D cannot draw on swap chain format {format}"));
            Err(())
        };
        *g = Some(made);
    }
    let Some(Ok(o)) = g.as_mut() else { return };
    let i = index as usize;
    if o.targets.len() <= i {
        o.targets.resize(i + 1, None);
    }
    unsafe {
        if o.targets[i].is_none() {
            let flags = D3D11_RESOURCE_FLAGS { BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, ..Default::default() };
            let mut wrapped: Option<ID3D11Resource> = None;
            if let Err(e) = o.on12.CreateWrappedResource(back, &flags, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_PRESENT, &mut wrapped) {
                crate::warn(format_args!("the stats overlay could not wrap the back buffer: {e}"));
                return;
            }
            let Some(wrapped) = wrapped else { return };
            let Ok(surface) = wrapped.cast::<IDXGISurface>() else { return };
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT(format as i32), alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            match o.d2d.CreateBitmapFromDxgiSurface(&surface, Some(&props)) {
                Ok(b) => o.targets[i] = Some((wrapped, b)),
                Err(e) => {
                    crate::warn(format_args!("the stats overlay has no Direct2D target: {e}"));
                    return;
                }
            }
        }
        let Some((wrapped, bitmap)) = o.targets[i].clone() else { return };
        let words: Vec<u16> = text(render, window).encode_utf16().collect();
        let lines = words.iter().filter(|c| **c == b'\n' as u16).count() as f32 + 1.0;
        let pad = o.size * 0.5;
        let width = o.size * 31.0;
        let panel = D2D_RECT_F { left: 0.0, top: 0.0, right: width + 2.0 * pad, bottom: lines * o.size * 1.2 + 2.0 * pad };
        let area = D2D_RECT_F { left: pad, top: pad, right: width + pad, bottom: panel.bottom };
        o.on12.AcquireWrappedResources(&[Some(wrapped.clone())]);
        o.d2d.SetTarget(&bitmap);
        o.d2d.BeginDraw();
        o.d2d.FillRectangle(&panel, &o.back);
        o.d2d.DrawText(&words, &o.format, &area, &o.text, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
        let r = o.d2d.EndDraw(None, None);
        o.d2d.SetTarget(None);
        o.on12.ReleaseWrappedResources(&[Some(wrapped)]);
        o.context.Flush();
        if let Err(e) = r {
            crate::warn(format_args!("the stats overlay could not draw: {e}"));
        }
    }
}

pub fn window_size(hwnd: usize) -> (u32, u32) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetClientRect(window: usize, rect: *mut [i32; 4]) -> i32;
    }
    let mut r = [0i32; 4];
    if hwnd != 0 {
        unsafe { GetClientRect(hwnd, &mut r) };
    }
    ((r[2] - r[0]).max(0) as u32, (r[3] - r[1]).max(0) as u32)
}

pub fn log_memory(frame: u64) {
    use windows::Win32::Graphics::Dxgi::DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL;
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    static ADAPTER: std::sync::OnceLock<Option<IDXGIAdapter3>> = std::sync::OnceLock::new();
    let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
    let mut pm = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe { let _ = K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pm, pm.cb); }
    let (mut local, mut non_local) = (DXGI_QUERY_VIDEO_MEMORY_INFO::default(), DXGI_QUERY_VIDEO_MEMORY_INFO::default());
    if let Some(a) = ADAPTER.get_or_init(adapter).as_ref() {
        unsafe {
            let _ = a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local);
            let _ = a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut non_local);
        }
    }
    crate::warn(format_args!(
        "frame {frame} memory: private {:.2} GB (title memory through xmem {:.2} GB, peak {:.2}), working set {:.2} GB; video on the card {:.2} of {:.2} GB, in system memory {:.2} GB; PC resources {} ({:.2} GB); allocator resets refused {}",
        gb(pm.PagefileUsage as u64), gb(bb_xmem::committed().0), gb(bb_xmem::committed().1), gb(pm.WorkingSetSize as u64), gb(local.CurrentUsage), gb(local.Budget), gb(non_local.CurrentUsage),
        crate::resource::PC_MADE.load(Relaxed), gb(crate::resource::PC_BYTES.load(Relaxed)), crate::allocator::RESET_REFUSED.load(Relaxed)
    ));
    let (per, cbvs, srv, views) = crate::descriptors::counts();
    crate::warn(format_args!(
        "frame {frame} descriptors: numbers handed out CBV/SRV/UAV {} sampler {} RTV {} DSV {}; constant buffer views {cbvs}; views waiting to be made: SRV {srv}, other {views}",
        per[0], per[1], per[2], per[3]
    ));
}
