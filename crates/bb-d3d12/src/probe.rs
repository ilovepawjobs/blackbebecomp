
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

pub const MAX_TEXELS: usize = 64;
pub const MAX_RESOURCES: usize = 96;

pub fn half(h: u16) -> f32 {
    small_float(h as u32 & 0x7fff, 10) * if h & 0x8000 != 0 { -1.0 } else { 1.0 }
}

pub fn small_float(v: u32, mantissa: u32) -> f32 {
    let e = (v >> mantissa) & 0x1f;
    let m = v & ((1 << mantissa) - 1);
    let frac = m as f32 / (1u32 << mantissa) as f32;
    match e {
        0 => frac * 2f32.powi(-14),
        31 => {
            if m == 0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        _ => (1.0 + frac) * 2f32.powi(e as i32 - 15),
    }
}

pub fn readable(format: i32) -> Option<i32> {
    Some(match format {
        2 | 10 | 24 | 26 | 28 | 29 | 34 | 41 | 54 | 56 | 61 | 87 | 91 => format,
        1 => 2,
        9 => 10,
        23 => 24,
        27 => 28,
        33 => 34,
        39 | 40 | 19 | 20 | 21 => 41,
        53 | 55 => 56,
        60 => 61,
        90 | 93 => 87,
        _ => return None,
    })
}

pub fn block_compressed(format: i32) -> bool {
    (70..=84).contains(&format) || (94..=99).contains(&format)
}

pub fn decode(format: i32, t: &[u8]) -> Option<([f32; 4], usize)> {
    let f = readable(format)?;
    let need = match f {
        2 => 16,
        10 => 8,
        24 | 26 | 28 | 29 | 34 | 41 | 87 | 91 => 4,
        54 | 56 => 2,
        _ => 1,
    };
    if t.len() < need {
        return None;
    }
    let u16_at = |i: usize| u16::from_le_bytes([t[i], t[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([t[i], t[i + 1], t[i + 2], t[i + 3]]);
    Some(match f {
        2 => ([f32::from_bits(u32_at(0)), f32::from_bits(u32_at(4)), f32::from_bits(u32_at(8)), f32::from_bits(u32_at(12))], 4),
        10 => ([half(u16_at(0)), half(u16_at(2)), half(u16_at(4)), half(u16_at(6))], 4),
        24 => {
            let v = u32_at(0);
            ([(v & 0x3ff) as f32 / 1023.0, ((v >> 10) & 0x3ff) as f32 / 1023.0, ((v >> 20) & 0x3ff) as f32 / 1023.0, (v >> 30) as f32 / 3.0], 4)
        }
        26 => {
            let v = u32_at(0);
            ([small_float(v & 0x7ff, 6), small_float((v >> 11) & 0x7ff, 6), small_float(v >> 22, 5), 1.0], 3)
        }
        28 | 29 => ([t[0] as f32 / 255.0, t[1] as f32 / 255.0, t[2] as f32 / 255.0, t[3] as f32 / 255.0], 4),
        87 | 91 => ([t[2] as f32 / 255.0, t[1] as f32 / 255.0, t[0] as f32 / 255.0, t[3] as f32 / 255.0], 4),
        34 => ([half(u16_at(0)), half(u16_at(2)), 0.0, 1.0], 2),
        41 => ([f32::from_bits(u32_at(0)), 0.0, 0.0, 1.0], 1),
        54 => ([half(u16_at(0)), 0.0, 0.0, 1.0], 1),
        56 => ([u16_at(0) as f32 / 65535.0, 0.0, 0.0, 1.0], 1),
        _ => ([t[0] as f32 / 255.0, 0.0, 0.0, 1.0], 1),
    })
}

pub fn points(w: u32, h: u32, d: u32, volume: bool) -> (Vec<(u32, u32, u32)>, usize) {
    let (w, h, d) = (w.max(1), h.max(1), if volume { d.max(1) } else { 1 });
    let per = if volume { 4 } else { 8 };
    let nz = if volume { d.min(4) } else { 1 };
    let (mut nx, mut ny) = (w.min(per), h.min(per));
    if !volume && h == 1 {
        nx = w.min(MAX_TEXELS as u32);
    }
    if !volume && w == 1 {
        ny = h.min(MAX_TEXELS as u32);
    }
    let at = |i: u32, n: u32, size: u32| ((2 * i as u64 + 1) * size as u64 / (2 * n as u64)) as u32;
    let mut out = Vec::with_capacity((nx * ny * nz) as usize);
    for k in 0..nz {
        for j in 0..ny {
            for i in 0..nx {
                out.push((at(i, nx, w), at(j, ny, h), at(k, nz, d)));
            }
        }
    }
    let centre = ((nz / 2) * ny * nx + (ny / 2) * nx + nx / 2) as usize;
    out[centre] = (w / 2, h / 2, d / 2);
    (out, centre)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    pub n: usize,
    pub comps: usize,
    pub min: [f32; 4],
    pub max: [f32; 4],
    pub mean: [f32; 4],
    pub nonzero: usize,
    pub nan_inf: usize,
    pub centre: [f32; 4],
}

pub fn stats(format: i32, bytes: &[u8], size: usize, n: usize, centre: usize) -> Option<Stats> {
    let mut s = Stats { n, comps: 0, min: [f32::NAN; 4], max: [f32::NAN; 4], mean: [f32::NAN; 4], nonzero: 0, nan_inf: 0, centre: [0.0; 4] };
    let mut sum = [0f64; 4];
    let mut finite = [0u32; 4];
    for i in 0..n {
        let (v, comps) = decode(format, bytes.get(i * size..(i + 1) * size)?)?;
        s.comps = comps;
        let colour = comps.min(3);
        if v[..colour].iter().any(|c| *c != 0.0) {
            s.nonzero += 1;
        }
        if v[..comps].iter().any(|c| !c.is_finite()) {
            s.nan_inf += 1;
        }
        for c in 0..comps {
            if v[c].is_finite() {
                s.min[c] = if finite[c] == 0 { v[c] } else { s.min[c].min(v[c]) };
                s.max[c] = if finite[c] == 0 { v[c] } else { s.max[c].max(v[c]) };
                sum[c] += v[c] as f64;
                finite[c] += 1;
            }
        }
        if i == centre {
            s.centre = v;
        }
    }
    for c in 0..s.comps {
        if finite[c] > 0 {
            s.mean[c] = (sum[c] / finite[c] as f64) as f32;
        }
    }
    Some(s)
}

fn number(v: f32) -> String {
    if v.is_nan() {
        "nan".into()
    } else if v.is_infinite() {
        if v > 0.0 { "inf".into() } else { "-inf".into() }
    } else if v == 0.0 {
        "0".into()
    } else if (1e-4..1e7).contains(&v.abs()) {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        format!("{v:e}")
    }
}

fn tuple(v: &[f32; 4], comps: usize) -> String {
    format!("({})", v[..comps].iter().map(|c| number(*c)).collect::<Vec<_>>().join(", "))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[derive(Clone)]
pub struct Target {
    pub resource: ID3D12Resource,
    pub written: bool,
    pub named: u32,
    pub shown: bool,
    pub step: Option<u32>,
}

unsafe impl Send for Target {}

enum Kind {
    Texels,
    Blocks,
    Skipped(String),
}

struct Entry {
    target: Target,
    desc: D3D12_RESOURCE_DESC,
    kind: Kind,
    points: Vec<(u32, u32, u32)>,
    centre: usize,
    size: usize,
    place: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}

#[derive(Clone, Debug)]
pub struct Probed {
    pub resource: usize,
    pub line: String,
    pub stats: Option<Stats>,
}

pub struct Submitted {
    entries: Vec<Entry>,
    buffer: Option<ID3D12Resource>,
    bytes: u64,
    fence: ID3D12Fence,
    _allocator: ID3D12CommandAllocator,
    _list: ID3D12GraphicsCommandList,
    pub copies: u32,
}

unsafe impl Send for Submitted {}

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

unsafe fn plan(device: &ID3D12Device, target: Target, offset: &mut u64) -> Entry {
    let desc = unsafe { target.resource.GetDesc() };
    let mut e = Entry { target, desc, kind: Kind::Texels, points: Vec::new(), centre: 0, size: 0, place: Default::default() };
    let f = desc.Format.0;
    let skip = |e: &mut Entry, why: String| e.kind = Kind::Skipped(why);
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER || desc.Dimension == D3D12_RESOURCE_DIMENSION_UNKNOWN {
        skip(&mut e, "not a texture".into());
        return e;
    }
    if desc.SampleDesc.Count > 1 {
        skip(&mut e, format!("multisampled, {} samples", desc.SampleDesc.Count));
        return e;
    }
    if f >= 100 && !(f == 115) {
        skip(&mut e, "a video or palette format".into());
        return e;
    }
    let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut row_bytes, mut total) = (0u32, 0u64, 0u64);
    unsafe { device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut fp), Some(&mut rows), Some(&mut row_bytes), Some(&mut total)) };
    let w = fp.Footprint.Width.max(1);
    if total == u64::MAX || fp.Footprint.Format.0 == 0 || row_bytes == 0 || row_bytes == u64::MAX {
        skip(&mut e, "the PC gives no copy layout for it".into());
        return e;
    }
    let volume = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let (n, width, height);
    if block_compressed(f) {
        e.kind = Kind::Blocks;
        e.size = (row_bytes / w.div_ceil(4) as u64) as usize;
        let (bw, bh) = (w.div_ceil(4), fp.Footprint.Height.max(1).div_ceil(4));
        let (nx, ny) = (bw.min(2), bh.min(2));
        for j in 0..ny {
            for i in 0..nx {
                e.points.push((((2 * i + 1) * bw / (2 * nx)) * 4, ((2 * j + 1) * bh / (2 * ny)) * 4, 0));
            }
        }
        n = e.points.len() as u32;
        (width, height) = (n * 4, 4);
        if e.size == 0 || e.size > 16 || w % 4 != 0 || fp.Footprint.Height % 4 != 0 {
            skip(&mut e, format!("a block-compressed texture whose size is not whole blocks ({} bytes a block)", row_bytes / w.div_ceil(4) as u64));
            return e;
        }
    } else {
        e.size = (row_bytes / w as u64) as usize;
        if e.size == 0 || e.size > 16 || e.size as u64 * w as u64 != row_bytes {
            skip(&mut e, format!("a texel of {row_bytes} bytes a row of {w}: not read"));
            return e;
        }
        let (p, c) = points(w, fp.Footprint.Height, fp.Footprint.Depth, volume);
        e.points = p;
        e.centre = c;
        n = e.points.len() as u32;
        (width, height) = (n, 1);
    }
    let pitch = (n as u64 * e.size as u64).next_multiple_of(256) as u32;
    e.place = D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: *offset, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fp.Footprint.Format, Width: width, Height: height, Depth: 1, RowPitch: pitch } };
    *offset = (*offset + pitch as u64).next_multiple_of(512);
    e
}

pub unsafe fn submit(device: &ID3D12Device, queue: &ID3D12CommandQueue, targets: Vec<Target>) -> Result<Submitted, String> {
    let mut seen: HashMap<usize, usize> = HashMap::new();
    let mut entries: Vec<Entry> = Vec::new();
    let mut offset = 0u64;
    for t in targets {
        let raw = t.resource.as_raw() as usize;
        if let Some(i) = seen.get(&raw) {
            let e = &mut entries[*i].target;
            e.written |= t.written;
            e.shown |= t.shown;
            e.step = match (e.step, t.step) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            e.named += t.named;
            continue;
        }
        seen.insert(raw, entries.len());
        entries.push(unsafe { plan(device, t, &mut offset) });
    }
    unsafe {
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| format!("CreateFence: {e}"))?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| format!("CreateCommandAllocator: {e}"))?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(|e| format!("CreateCommandList: {e}"))?;
        let read: Vec<&Entry> = entries.iter().filter(|e| !matches!(e.kind, Kind::Skipped(_))).collect();
        let mut buffer: Option<ID3D12Resource> = None;
        let mut copies = 0u32;
        if !read.is_empty() {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: offset.max(512), Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut buffer).map_err(|e| format!("CreateCommittedResource of the {offset}-byte read-back buffer: {e}"))?;
            let back = buffer.as_ref().ok_or("no read-back buffer")?;
            let to: Vec<D3D12_RESOURCE_BARRIER> = read.iter().map(|e| transition(&e.target.resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)).collect();
            list.ResourceBarrier(&to);
            for e in &read {
                let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&e.target.resource), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
                let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(back), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: e.place } };
                let side = if matches!(e.kind, Kind::Blocks) { 4 } else { 1 };
                for (i, (x, y, z)) in e.points.iter().enumerate() {
                    let b = D3D12_BOX { left: *x, top: *y, front: *z, right: x + side, bottom: y + side, back: z + 1 };
                    list.CopyTextureRegion(&dst, i as u32 * side, 0, 0, &src, Some(&b));
                    copies += 1;
                }
            }
            let from: Vec<D3D12_RESOURCE_BARRIER> = read.iter().map(|e| transition(&e.target.resource, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)).collect();
            list.ResourceBarrier(&from);
        }
        list.Close().map_err(|e| format!("closing the list of {copies} texel copies: {e}"))?;
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().map_err(|e| format!("the list as a command list: {e}"))?)]);
        queue.Signal(&fence, 1).map_err(|e| format!("Signal behind the texel copies: {e}"))?;
        device.GetDeviceRemovedReason().map_err(|e| format!("the device was removed at the texel copies: {e}"))?;
        Ok(Submitted { entries, buffer, bytes: offset, fence, _allocator: allocator, _list: list, copies })
    }
}

impl Submitted {
    pub fn cost(&self) -> (usize, u64) {
        (self.entries.iter().filter(|e| !matches!(e.kind, Kind::Skipped(_))).count(), self.bytes)
    }

    pub fn finish(self) -> Result<Vec<Probed>, String> {
        let bytes = unsafe {
            if self.fence.GetCompletedValue() < 1 {
                let event = windows::Win32::System::Threading::CreateEventW(None, false, false, None).map_err(|e| format!("CreateEvent: {e}"))?;
                let set = self.fence.SetEventOnCompletion(1, event);
                let waited = if set.is_ok() { windows::Win32::System::Threading::WaitForSingleObject(event, 10_000).0 } else { 0 };
                let _ = windows::Win32::Foundation::CloseHandle(event);
                if let Err(e) = set {
                    std::mem::forget(self);
                    return Err(format!("SetEventOnCompletion: {e}"));
                }
                if waited != 0 {
                    std::mem::forget(self);
                    return Err("the GPU did not finish the texel copies in 10 s".into());
                }
            }
            if self.fence.GetCompletedValue() == u64::MAX {
                return Err("the device was removed before the texel copies were done".into());
            }
            match &self.buffer {
                Some(b) => {
                    let mut p = std::ptr::null_mut();
                    b.Map(0, Some(&D3D12_RANGE { Begin: 0, End: self.bytes as usize }), Some(&mut p)).map_err(|e| format!("Map of the read-back buffer: {e}"))?;
                    if p.is_null() {
                        return Err("Map of the read-back buffer gave no address".into());
                    }
                    let v = std::slice::from_raw_parts(p as *const u8, self.bytes as usize).to_vec();
                    b.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
                    v
                }
                None => Vec::new(),
            }
        };
        Ok(self.entries.iter().map(|e| line(e, &bytes)).collect())
    }
}

fn line(e: &Entry, bytes: &[u8]) -> Probed {
    let d = &e.desc;
    let raw = e.target.resource.as_raw() as usize;
    let f = d.Format.0;
    let head = format!("probe {raw:#x} {}x{}x{} format {f}", d.Width, d.Height, d.DepthOrArraySize);
    let mut tail = format!("; written-this-frame {}; named {} times", e.target.written, e.target.named);
    if e.target.shown {
        tail += "; shown";
    }
    if let Some(step) = e.target.step.filter(|s| *s > 0) {
        tail += &format!("; step {step} from the shown buffer");
    }
    let n = e.points.len();
    let at = e.place.Offset as usize;
    let mut stats_out = None;
    let text = match &e.kind {
        Kind::Skipped(why) => format!("{head}: not read ({why}){tail}"),
        Kind::Blocks => {
            let blocks: Vec<&[u8]> = (0..n).filter_map(|k| bytes.get(at + k * e.size..at + (k + 1) * e.size)).collect();
            let nonzero = blocks.iter().filter(|b| b.iter().any(|x| *x != 0)).count();
            format!("{head} mip 0: {n} blocks of 4x4 texels; block-compressed, raw only; nonzero {nonzero} of {n}; raw blocks {}{tail}", blocks.iter().map(|b| hex(b)).collect::<Vec<_>>().join(" "))
        }
        Kind::Texels => {
            let all = bytes.get(at..at + n * e.size).unwrap_or(&[]);
            let first = hex(all.get(..e.size).unwrap_or(&[]));
            match stats(f, all, e.size, n, e.centre) {
                Some(s) => {
                    if readable(f) != Some(f) {
                        tail += &format!("; read as format {}", readable(f).unwrap_or(0));
                    }
                    let text = format!(
                        "{head} mip 0: {n} texels; min {} max {} mean {}; nonzero {} of {n}; nan/inf {}; centre {}; raw first texel {first}{tail}",
                        tuple(&s.min, s.comps),
                        tuple(&s.max, s.comps),
                        tuple(&s.mean, s.comps),
                        s.nonzero,
                        s.nan_inf,
                        tuple(&s.centre, s.comps)
                    );
                    stats_out = Some(s);
                    text
                }
                None => {
                    let nonzero = all.chunks(e.size.max(1)).filter(|t| t.iter().any(|x| *x != 0)).count();
                    let four: Vec<String> = all.chunks(e.size.max(1)).take(4).map(hex).collect();
                    format!("{head} mip 0: {n} texels; format not decoded; nonzero {nonzero} of {n}; raw first 4 texels {}{tail}", four.join(" "))
                }
            }
        }
    };
    Probed { resource: raw, line: text, stats: stats_out }
}

static OFF: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Frame {
    textures: HashMap<usize, Target>,
    ops: Vec<(Vec<usize>, Vec<usize>)>,
}

static SEEN: Mutex<Option<Frame>> = Mutex::new(None);
static SHOWN: Mutex<Vec<Target>> = Mutex::new(Vec::new());

std::thread_local! {
    static BOUND: std::cell::RefCell<Vec<(ID3D12Resource, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn enabled() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !OFF.load(Relaxed) && *ENV.get_or_init(|| std::env::var("BLACKBEBE_PROBE").map(|v| v != "0").unwrap_or(true))
}

fn max_resources() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| std::env::var("BLACKBEBE_PROBE_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(MAX_RESOURCES))
}

pub fn shown(resource: &ID3D12Resource) {
    let mut s = SHOWN.lock().unwrap();
    if s.len() < 16 && !s.iter().any(|t| t.resource.as_raw() == resource.as_raw()) {
        s.push(Target { resource: resource.clone(), written: false, named: 0, shown: true, step: Some(0) });
    }
}

pub fn not_made() {
    BOUND.with(|b| b.borrow_mut().clear());
}

pub fn bound(resource: &ID3D12Resource, written: bool) {
    if crate::framenotes::on() && enabled() {
        BOUND.with(|b| b.borrow_mut().push((resource.clone(), written)));
    }
}

fn saw(frame: &mut Frame, op: &mut (Vec<usize>, Vec<usize>), resource: ID3D12Resource, written: bool) {
    if unsafe { resource.GetDesc() }.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        return;
    }
    let raw = resource.as_raw() as usize;
    if written { &mut op.0 } else { &mut op.1 }.push(raw);
    let t = frame.textures.entry(raw).or_insert(Target { resource, written: false, named: 0, shown: false, step: None });
    t.written |= written;
    t.named += 1;
}

pub fn made(targets: impl Iterator<Item = ID3D12Resource>) {
    let bound = BOUND.with(|b| std::mem::take(&mut *b.borrow_mut()));
    if !crate::framenotes::on() || !enabled() {
        return;
    }
    let mut seen = SEEN.lock().unwrap();
    let frame = seen.get_or_insert_with(Frame::default);
    let mut op = (Vec::new(), Vec::new());
    for (r, written) in bound {
        saw(frame, &mut op, r, written);
    }
    for r in targets {
        saw(frame, &mut op, r, true);
    }
    if !op.0.is_empty() {
        frame.ops.push(op);
    }
}

pub fn clear() {
    *SEEN.lock().unwrap() = None;
}

fn failed(what: String) -> Vec<String> {
    OFF.store(true, Relaxed);
    clear();
    crate::warn(format_args!("texel probe failed and is off for the rest of the run: {what}"));
    vec![format!("probe failed: {what}")]
}

pub fn steps(ops: &[(Vec<usize>, Vec<usize>)], roots: &[usize]) -> HashMap<usize, u32> {
    let mut writers: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, (writes, _)) in ops.iter().enumerate() {
        for w in writes {
            writers.entry(*w).or_default().push(i);
        }
    }
    let mut out: HashMap<usize, u32> = roots.iter().map(|r| (*r, 0)).collect();
    let mut level: Vec<usize> = roots.to_vec();
    let mut walked = vec![false; ops.len()];
    let mut step = 0;
    while !level.is_empty() {
        step += 1;
        let mut next = Vec::new();
        for res in level {
            for i in writers.get(&res).map(|v| v.as_slice()).unwrap_or(&[]) {
                if std::mem::replace(&mut walked[*i], true) {
                    continue;
                }
                for r in &ops[*i].1 {
                    if !out.contains_key(r) {
                        out.insert(*r, step);
                        next.push(*r);
                    }
                }
            }
        }
        level = next;
    }
    out
}

pub fn at_present(queue: &ID3D12CommandQueue, shown: Option<&ID3D12Resource>, frame: u64) -> Option<std::sync::mpsc::Receiver<Vec<String>>> {
    let seen = SEEN.lock().unwrap().take();
    if !enabled() {
        return None;
    }
    let Frame { textures: mut map, ops } = seen.unwrap_or_default();
    if let Some(s) = shown {
        self::shown(s);
    }
    let roots: Vec<Target> = SHOWN.lock().unwrap().clone();
    for r in &roots {
        map.entry(r.resource.as_raw() as usize).or_insert(r.clone()).shown = true;
    }
    if map.is_empty() {
        return None;
    }
    let distance = steps(&ops, &roots.iter().map(|r| r.resource.as_raw() as usize).collect::<Vec<_>>());
    let mut targets: Vec<(u64, Target)> = map
        .into_values()
        .map(|mut t| {
            let d = unsafe { t.resource.GetDesc() };
            t.step = distance.get(&(t.resource.as_raw() as usize)).copied();
            (d.Width * d.Height as u64 * d.DepthOrArraySize as u64, t)
        })
        .collect();
    targets.sort_by_key(|(size, t)| (t.step.unwrap_or(u32::MAX), !t.written, std::cmp::Reverse(*size), std::cmp::Reverse(t.named), t.resource.as_raw() as usize));
    let named = targets.len();
    let written = targets.iter().filter(|(_, t)| t.written).count();
    let chained = targets.iter().filter(|(_, t)| t.step.is_some()).count();
    targets.truncate(max_resources());
    let kept = targets.len();
    let chained_kept = targets.iter().filter(|(_, t)| t.step.is_some()).count();
    let (sender, receiver) = std::sync::mpsc::channel();
    let mut device: Option<ID3D12Device> = None;
    if let Err(e) = unsafe { queue.GetDevice(&mut device) } {
        let _ = sender.send(failed(format!("frame {frame}: the queue's device: {e}")));
        return Some(receiver);
    }
    let device = device?;
    let (hand, taken) = std::sync::mpsc::channel::<(Submitted, String)>();
    let to_notes = sender.clone();
    let spawned = std::thread::Builder::new().name("blackbebe texel probe".into()).spawn(move || {
        let Ok((s, head)) = taken.recv() else { return };
        let lines = match s.finish() {
            Ok(p) => std::iter::once(head).chain(p.into_iter().map(|p| p.line)).collect(),
            Err(e) => failed(format!("frame {frame}: {e}")),
        };
        crate::diagnose::removed_at(|| format!("the texel probe's read-back of frame {frame}"));
        let _ = to_notes.send(lines);
    });
    if let Err(e) = spawned {
        let _ = sender.send(failed(format!("frame {frame}: no helper thread: {e}")));
        return Some(receiver);
    }
    let submitted = unsafe { submit(&device, queue, targets.into_iter().map(|(_, t)| t).collect()) };
    crate::diagnose::removed_at(|| format!("the texel probe's copies of {kept} textures at the present of frame {frame}"));
    match submitted {
        Err(e) => {
            let _ = sender.send(failed(format!("frame {frame}: {e}")));
        }
        Ok(s) => {
            let (read, bytes) = s.cost();
            let head = format!("probe summary: {kept} of {named} textures named by the frame probed ({written} written by it; {chained} on the chain from the shown buffers, {chained_kept} of those probed; limit {}, BLACKBEBE_PROBE_MAX), {read} read with {} one-texel copies into a {bytes}-byte read-back buffer; values are those after the frame's work (what the next reader sees)", max_resources(), s.copies);
            let _ = hand.send((s, head));
        }
    }
    Some(receiver)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves() {
        assert_eq!(half(0x3c00), 1.0);
        assert_eq!(half(0x3800), 0.5);
        assert_eq!(half(0xc000), -2.0);
        assert_eq!(half(0x7bff), 65504.0);
        assert_eq!(half(0x0001), 2f32.powi(-24));
        assert_eq!(half(0x0000), 0.0);
        assert!(half(0x7c00).is_infinite() && half(0x7c00) > 0.0);
        assert!(half(0xfc00).is_infinite() && half(0xfc00) < 0.0);
        assert!(half(0x7e00).is_nan());
    }

    #[test]
    fn format_2_and_41_floats() {
        let mut t = Vec::new();
        for v in [1.5f32, -0.25, 1e-20, f32::NAN] {
            t.extend_from_slice(&v.to_le_bytes());
        }
        let (v, n) = decode(2, &t).unwrap();
        assert_eq!((v[0], v[1], v[2], n), (1.5, -0.25, 1e-20, 4));
        assert!(v[3].is_nan());
        assert_eq!(decode(1, &t).unwrap().0[0], 1.5);
        for f in [41, 39, 40, 19, 20] {
            assert_eq!(decode(f, &0.75f32.to_le_bytes()).unwrap(), ([0.75, 0.0, 0.0, 1.0], 1), "format {f}");
        }
    }

    #[test]
    fn format_10_and_34_and_54_halves() {
        let t = [0x00, 0x3c, 0x00, 0x38, 0x00, 0xc0, 0x00, 0x7e];
        let (v, n) = decode(10, &t).unwrap();
        assert_eq!((v[0], v[1], v[2], n), (1.0, 0.5, -2.0, 4));
        assert!(v[3].is_nan());
        assert_eq!(decode(34, &t).unwrap(), ([1.0, 0.5, 0.0, 1.0], 2));
        assert_eq!(decode(54, &t).unwrap(), ([1.0, 0.0, 0.0, 1.0], 1));
        assert_eq!(decode(9, &t).unwrap().0[1], 0.5);
    }

    #[test]
    fn format_24_ten_ten_ten_two() {
        assert_eq!(decode(24, &0xffff_ffffu32.to_le_bytes()).unwrap(), ([1.0, 1.0, 1.0, 1.0], 4));
        assert_eq!(decode(24, &0x0000_03ffu32.to_le_bytes()).unwrap().0, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(decode(24, &0x000f_fc00u32.to_le_bytes()).unwrap().0, [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(decode(24, &0x3ff0_0000u32.to_le_bytes()).unwrap().0, [0.0, 0.0, 1.0, 0.0]);
        assert_eq!(decode(24, &0x4000_0000u32.to_le_bytes()).unwrap().0, [0.0, 0.0, 0.0, 1.0 / 3.0]);
        assert_eq!(decode(24, &0x0000_01ffu32.to_le_bytes()).unwrap().0[0], 511.0 / 1023.0);
    }

    #[test]
    fn format_26_11_11_10() {
        let one = 0x3c0u32 | (0x3c0 << 11) | (0x1e0 << 22);
        assert_eq!(decode(26, &one.to_le_bytes()).unwrap(), ([1.0, 1.0, 1.0, 1.0], 3));
        let v = 0x380u32 | (0x3e0 << 11) | (0x210 << 22);
        assert_eq!(decode(26, &v.to_le_bytes()).unwrap().0, [0.5, 1.5, 3.0, 1.0]);
        let v = 0x7c0u32 | (0x7c1 << 11) | (0x001 << 22);
        let d = decode(26, &v.to_le_bytes()).unwrap().0;
        assert!(d[0].is_infinite() && d[1].is_nan());
        assert_eq!(d[2], 2f32.powi(-14) / 32.0);
        assert_eq!(decode(26, &[0; 4]).unwrap().0, [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn eight_and_sixteen_bit_unorms() {
        assert_eq!(decode(28, &[255, 0, 51, 255]).unwrap(), ([1.0, 0.0, 0.2, 1.0], 4));
        assert_eq!(decode(29, &[0, 255, 0, 0]).unwrap().0, [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(decode(27, &[0, 255, 0, 0]).unwrap().0, [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(decode(87, &[255, 0, 51, 255]).unwrap().0, [0.2, 0.0, 1.0, 1.0]);
        assert_eq!(decode(91, &[0, 0, 255, 0]).unwrap().0, [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(decode(61, &[51]).unwrap(), ([0.2, 0.0, 0.0, 1.0], 1));
        assert_eq!(decode(56, &[0xff, 0xff]).unwrap(), ([1.0, 0.0, 0.0, 1.0], 1));
        assert_eq!(decode(56, &[0x00, 0x80]).unwrap().0[0], 32768.0 / 65535.0);
        assert_eq!(decode(55, &[0xff, 0xff]).unwrap().0[0], 1.0);
    }

    #[test]
    fn undecoded_and_short() {
        assert!(decode(71, &[0; 8]).is_none());
        assert!(decode(42, &[0; 4]).is_none());
        assert!(decode(2, &[0; 8]).is_none());
        assert!(block_compressed(71) && block_compressed(98) && !block_compressed(28));
    }

    #[test]
    fn grids() {
        let (p, c) = points(3840, 2160, 1, false);
        assert_eq!(p.len(), 64);
        assert_eq!(p[0], (240, 135, 0));
        assert_eq!(p[63], (3600, 2025, 0));
        assert_eq!(p[c], (1920, 1080, 0));
        let (p, c) = points(16, 1, 1, false);
        assert_eq!(p.len(), 16);
        assert_eq!(p.iter().map(|q| q.0).collect::<Vec<_>>(), (0..16).collect::<Vec<_>>());
        assert_eq!(p[c], (8, 0, 0));
        let (p, _) = points(1, 200, 1, false);
        assert_eq!(p.len(), 64);
        let (p, c) = points(1, 1, 1, false);
        assert_eq!((p.len(), p[c]), (1, (0, 0, 0)));
        let (p, c) = points(32, 32, 16, true);
        assert_eq!(p.len(), 64);
        assert_eq!(p[0], (4, 4, 2));
        assert_eq!(p[63], (28, 28, 14));
        assert_eq!(p[c], (16, 16, 8));
        let (p, _) = points(64, 64, 6, false);
        assert!(p.iter().all(|q| q.2 == 0));
        for (w, h, d, v) in [(3840, 2160, 1, false), (5, 3, 1, false), (2, 2, 2, true), (160, 90, 64, true), (7, 1, 1, false)] {
            let (p, _) = points(w, h, d, v);
            let mut q = p.clone();
            q.sort();
            q.dedup();
            assert_eq!(q.len(), p.len(), "{w}x{h}x{d}");
            assert!(p.iter().all(|t| t.0 < w && t.1 < h && t.2 < d));
        }
    }

    #[test]
    fn statistics() {
        let mut b = Vec::new();
        for v in [0.0f32, 2.0, f32::NAN, -1.0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let s = stats(41, &b, 4, 4, 1).unwrap();
        assert_eq!((s.n, s.comps, s.min[0], s.max[0], s.nonzero, s.nan_inf, s.centre[0]), (4, 1, -1.0, 2.0, 3, 1, 2.0));
        assert_eq!(s.mean[0], 1.0 / 3.0);
        let s = stats(28, &[0, 0, 0, 255, 0, 0, 0, 255], 4, 2, 0).unwrap();
        assert_eq!((s.nonzero, s.max[3], s.min[0]), (0, 1.0, 0.0));
        assert_eq!(number(0.5), "0.5");
        assert_eq!(number(0.0), "0");
        assert_eq!(number(65504.0), "65504");
        assert_eq!(number(f32::NAN), "nan");
        assert_eq!(number(1e-20), "1e-20");
    }
}

#[cfg(test)]
mod chain_tests {
    #[test]
    fn steps_from_the_shown_buffer() {
        let ops = vec![(vec![5], vec![6]), (vec![4], vec![1]), (vec![2], vec![4]), (vec![1], vec![2, 3])];
        let s = super::steps(&ops, &[1]);
        assert_eq!((s.get(&1), s.get(&2), s.get(&3), s.get(&4)), (Some(&0), Some(&1), Some(&1), Some(&2)));
        assert_eq!((s.get(&5), s.get(&6), s.len()), (None, None, 4));
        assert!(super::steps(&ops, &[]).is_empty());
    }
}
