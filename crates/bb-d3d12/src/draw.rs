
use crate::mesh_warm::{Recipe, Shaders, Variant};
use crate::object::Header;
use bb_shader::translate::{self, Resource, Stage, Translation};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

#[path = "mirror.rs"]
mod mirror;

mod pipeline_trace;
use pipeline_trace::PipelineTrace;

mod compute_bindings;
pub use compute_bindings::ComputeBindings;

#[derive(Debug, Clone, Default)]
pub enum RootArg {
    #[default]
    None,
    Table(u64),
    Constants(Vec<u32>),
    Address(u64),
}

#[derive(Clone, Default)]
pub struct DrawState {
    pub root_signature: usize,
    pub root: Vec<RootArg>,
    pub vertex_buffers: [(u64, u32, u32); 16],
    pub index_buffer: Option<(u64, u32, u32)>,
    pub topology: u32,
    pub viewports: Vec<D3D12_VIEWPORT>,
    pub scissors: Vec<RECT>,
    pub rtvs: Vec<u64>,
    pub dsv: Option<u64>,
    pub stencil_ref: u32,
    pub depth_bounds: Option<[f32; 2]>,
    pub blend_factor: Option<[f32; 4]>,
    pub compute_root_signature: usize,
    pub compute_root: Vec<RootArg>,
    pub view_heap: u64,
    pub sampler_heap: u64,
}

fn with_state(list: *mut Header, f: impl FnOnce(&mut DrawState)) {
    let s = unsafe { crate::list::state(list) };
    f(&mut s.rec.lock().unwrap().draw);
}

pub unsafe extern "system" fn set_graphics_root_signature(list: *mut Header, rs: *mut Header) {
    with_state(list, |d| {
        if d.root_signature != rs as usize {
            d.root_signature = rs as usize;
            d.root.clear();
        }
    });
}

fn root_slot(d: &mut DrawState, index: u32) -> &mut RootArg {
    if d.root.len() <= index as usize {
        d.root.resize(index as usize + 1, RootArg::None);
    }
    &mut d.root[index as usize]
}

pub unsafe extern "system" fn set_graphics_root_descriptor_table(list: *mut Header, index: u32, handle: u64) {
    with_state(list, |d| *root_slot(d, index) = RootArg::Table(handle));
}

pub unsafe extern "system" fn set_graphics_root_32bit_constant(list: *mut Header, index: u32, value: u32, offset: u32) {
    with_state(list, |d| {
        let r = root_slot(d, index);
        if !matches!(r, RootArg::Constants(_)) {
            *r = RootArg::Constants(Vec::new());
        }
        if let RootArg::Constants(v) = r {
            if v.len() <= offset as usize {
                v.resize(offset as usize + 1, 0);
            }
            v[offset as usize] = value;
        }
    });
}

pub unsafe extern "system" fn set_graphics_root_32bit_constants(list: *mut Header, index: u32, count: u32, data: *const u32, offset: u32) {
    if data.is_null() {
        return;
    }
    let values = unsafe { std::slice::from_raw_parts(data, count as usize) }.to_vec();
    with_state(list, |d| {
        let r = root_slot(d, index);
        if !matches!(r, RootArg::Constants(_)) {
            *r = RootArg::Constants(Vec::new());
        }
        if let RootArg::Constants(v) = r {
            let end = (offset + count) as usize;
            if v.len() < end {
                v.resize(end, 0);
            }
            v[offset as usize..end].copy_from_slice(&values);
        }
    });
}

pub unsafe extern "system" fn set_graphics_root_address(list: *mut Header, index: u32, va: u64) {
    with_state(list, |d| *root_slot(d, index) = RootArg::Address(va));
}

fn replace_descriptor_heaps(d: &mut DrawState, view: u64, sampler: u64) {
    if (d.view_heap, d.sampler_heap) == (view, sampler) {
        return;
    }
    (d.view_heap, d.sampler_heap) = (view, sampler);
    for arg in d.root.iter_mut().chain(d.compute_root.iter_mut()) {
        if matches!(arg, RootArg::Table(_)) {
            *arg = RootArg::None;
        }
    }
}

pub unsafe extern "system" fn set_descriptor_heaps(list: *mut Header, count: u32, heaps: *const *mut Header) {
    if count > 2 || count != 0 && heaps.is_null() {
        return;
    }
    let (mut view, mut sampler) = (0, 0);
    for k in 0..count as usize {
        let Some(h) = (unsafe { heaps.add(k).read().as_ref() }) else { return };
        let st = unsafe { crate::heap::state(h) };
        if st.desc.flags & 1 == 0 { return; }
        match st.desc.heap_type {
            0 if view == 0 => view = st.base,
            1 if sampler == 0 => sampler = st.base,
            _ => return,
        }
    }
    with_state(list, |d| replace_descriptor_heaps(d, view, sampler));
}

pub unsafe extern "system" fn set_compute_root_signature(list: *mut Header, rs: *mut Header) {
    with_state(list, |d| {
        if d.compute_root_signature != rs as usize {
            d.compute_root_signature = rs as usize;
            d.compute_root.clear();
        }
    });
}

fn compute_slot(d: &mut DrawState, index: u32) -> &mut RootArg {
    if d.compute_root.len() <= index as usize {
        d.compute_root.resize(index as usize + 1, RootArg::None);
    }
    &mut d.compute_root[index as usize]
}

pub unsafe extern "system" fn set_compute_root_descriptor_table(list: *mut Header, index: u32, handle: u64) {
    with_state(list, |d| *compute_slot(d, index) = RootArg::Table(handle));
}

pub unsafe extern "system" fn set_compute_root_32bit_constant(list: *mut Header, index: u32, value: u32, offset: u32) {
    with_state(list, |d| {
        let r = compute_slot(d, index);
        if !matches!(r, RootArg::Constants(_)) {
            *r = RootArg::Constants(Vec::new());
        }
        if let RootArg::Constants(v) = r {
            if v.len() <= offset as usize {
                v.resize(offset as usize + 1, 0);
            }
            v[offset as usize] = value;
        }
    });
}

pub unsafe extern "system" fn set_compute_root_32bit_constants(list: *mut Header, index: u32, count: u32, data: *const u32, offset: u32) {
    if data.is_null() {
        return;
    }
    let values = unsafe { std::slice::from_raw_parts(data, count as usize) }.to_vec();
    with_state(list, |d| {
        let r = compute_slot(d, index);
        if !matches!(r, RootArg::Constants(_)) {
            *r = RootArg::Constants(Vec::new());
        }
        if let RootArg::Constants(v) = r {
            let end = (offset + count) as usize;
            if v.len() < end {
                v.resize(end, 0);
            }
            v[offset as usize..end].copy_from_slice(&values);
        }
    });
}

pub unsafe extern "system" fn set_compute_root_address(list: *mut Header, index: u32, va: u64) {
    with_state(list, |d| *compute_slot(d, index) = RootArg::Address(va));
}

pub unsafe extern "system" fn ia_set_primitive_topology(list: *mut Header, topology: u32) {
    with_state(list, |d| d.topology = topology);
}

pub unsafe extern "system" fn ia_set_vertex_buffers(list: *mut Header, start: u32, count: u32, views: *const D3D12_VERTEX_BUFFER_VIEW) {
    with_state(list, |d| {
        for k in 0..count as usize {
            let slot = start as usize + k;
            if slot < 16 {
                d.vertex_buffers[slot] = if views.is_null() { (0, 0, 0) } else { unsafe { let v = &*views.add(k); (v.BufferLocation, v.SizeInBytes, v.StrideInBytes) } };
            }
        }
    });
}

pub unsafe extern "system" fn ia_set_index_buffer(list: *mut Header, view: *const D3D12_INDEX_BUFFER_VIEW) {
    let v = unsafe { view.as_ref() }.map(|v| (v.BufferLocation, v.SizeInBytes, v.Format.0 as u32));
    with_state(list, |d| d.index_buffer = v);
}

pub unsafe extern "system" fn rs_set_viewports(list: *mut Header, count: u32, v: *const D3D12_VIEWPORT) {
    let vs = if v.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(v, count as usize) }.to_vec() };
    with_state(list, |d| d.viewports = vs);
}

pub unsafe extern "system" fn rs_set_scissor_rects(list: *mut Header, count: u32, r: *const RECT) {
    let rs = if r.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(r, count as usize) }.to_vec() };
    with_state(list, |d| d.scissors = rs);
}

pub unsafe extern "system" fn om_set_render_targets(list: *mut Header, count: u32, rtvs: *const u64, single: i32, dsv: *const u64) {
    let mut numbers = Vec::new();
    for k in 0..count as u64 {
        let slot = unsafe { if single != 0 { *rtvs + k * crate::device::descriptor_size(2) as u64 } else { *rtvs.add(k as usize) } };
        if let Some((kind, n)) = unsafe { crate::descriptors::read_record(slot) } {
            if kind == crate::descriptors::KIND_RTV {
                numbers.push(n);
            }
        }
    }
    let depth = unsafe { dsv.as_ref() }.and_then(|slot| unsafe { crate::descriptors::read_record(*slot) }).filter(|(k, _)| *k == crate::descriptors::KIND_DSV).map(|(_, n)| n);
    with_state(list, |d| {
        d.rtvs = numbers;
        d.dsv = depth;
    });
}

pub unsafe extern "system" fn om_set_stencil_ref(list: *mut Header, value: u32) {
    with_state(list, |d| d.stencil_ref = value);
}

pub unsafe extern "system" fn om_set_depth_bounds(list: *mut Header, min: f32, max: f32) {
    let value = |x: f32| if x.is_nan() { 0.0 } else { x };
    with_state(list, |d| d.depth_bounds = Some([value(min), value(max)]));
}

pub unsafe extern "system" fn om_set_blend_factor(list: *mut Header, factor: *const f32) {
    let f = if factor.is_null() { [1.0; 4] } else { unsafe { [*factor, *factor.add(1), *factor.add(2), *factor.add(3)] } };
    with_state(list, |d| d.blend_factor = Some(f));
}

fn user_layout(blob: &[u8]) -> Vec<(u32, u32, u32)> {
    let rd = |o: usize| u32::from_le_bytes(blob.get(o..o + 4).map(|b| b.try_into().unwrap()).unwrap_or([0; 4]));
    let mut b0 = 0usize;
    if blob.starts_with(b"DXBC") {
        let n = rd(28) as usize;
        for k in 0..n {
            let o = rd(32 + 4 * k) as usize;
            if blob.get(o..o + 4) == Some(b"RTS0") {
                b0 = o + 8;
            }
        }
    }
    let rd0 = |o: usize| rd(b0 + o);
    let (count, params) = (rd0(4) as usize, rd0(8) as usize);
    let mut out = Vec::new();
    let mut next = 0;
    for k in 0..count {
        let t = rd0(params + 12 * k);
        let payload = rd0(params + 12 * k + 8) as usize;
        let n = match t {
            0 => 1,
            1 => rd0(payload + 8),
            _ => 2,
        };
        out.push((t, n, next));
        next += n;
    }
    out
}

fn root_flags(blob: &[u8]) -> u32 {
    let rd = |o: usize| u32::from_le_bytes(blob.get(o..o + 4).map(|b| b.try_into().unwrap()).unwrap_or([0; 4]));
    let mut b0 = 0usize;
    if blob.starts_with(b"DXBC") {
        for k in 0..rd(28) as usize {
            let o = rd(32 + 4 * k) as usize;
            if blob.get(o..o + 4) == Some(b"RTS0") {
                b0 = o + 8;
            }
        }
    }
    rd(b0 + 20)
}

fn layout_of(rs: &crate::rootsig::State) -> &crate::rootsig::Parsed {
    rs.parsed.get_or_init(|| crate::rootsig::Parsed { layout: user_layout(&rs.blob), heaps: heap_slots(&rs.blob) })
}

fn heap_slots(blob: &[u8]) -> (Option<u32>, Option<u32>) {
    let flags = root_flags(blob);
    let mut next = user_layout(blob).iter().map(|(_, n, first)| first + n).max().unwrap_or(0);
    let views = (flags & 0x400 != 0).then(|| {
        next += 1;
        next - 1
    });
    let samplers = (flags & 0x800 != 0).then_some(next);
    (views, samplers)
}

fn views() -> u32 {
    static V: OnceLock<u32> = OnceLock::new();
    *V.get_or_init(|| 1 << std::env::var("BLACKBEBE_RING_VIEWS_LOG2").ok().and_then(|v| v.parse::<u32>().ok()).filter(|n| (17..=19).contains(n)).unwrap_or(19))
}
const SAMPLERS: u32 = 2048;
const RING: u64 = 1 << 30;

fn upload_memo_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("BLACKBEBE_UPLOAD_MEMO").is_ok_and(|v| v.trim() == "1"))
}

pub static MEMO_HITS: AtomicU64 = AtomicU64::new(0);
pub static MEMO_STALE: AtomicU64 = AtomicU64::new(0);
pub static MEMO_KEPT: AtomicU64 = AtomicU64::new(0);

struct MemoEntry {
    ring_before: u64,
    view_before: u32,
    view: u32,
    shadow: Vec<u8>,
}

#[derive(Default)]
struct Memo {
    stamp: (u64, u64),
    entries: HashMap<(u64, u64), MemoEntry>,
    shadow_bytes: u64,
}

thread_local! {
    static UPLOAD_MEMO: std::cell::RefCell<Memo> = std::cell::RefCell::new(Memo::default());
}

fn memo_slots_alive(ring_now: u64, ring_before: u64, view_now: u32, view_before: u32) -> bool {
    ring_now.wrapping_sub(ring_before) < RING / 2 && view_now.wrapping_sub(view_before) < (views() - 16) / 2
}

fn read_title(va: u64, n: u64, out: &mut Vec<u8>) -> bool {
    out.clear();
    let mut done = 0;
    while done < n {
        let src = va + done;
        let k = (crate::gpupages::PAGE - src % crate::gpupages::PAGE).min(n - done);
        if src < crate::gpupages::PAGE {
            return false;
        }
        let Some(cpu) = crate::gpupages::translate(src).filter(|&c| crate::gpupages::readable_until(c, k) >= c + k) else { return false };
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(cpu as *const u8, k as usize) });
        done += k;
    }
    true
}

fn title_bytes_equal(va: u64, shadow: &[u8]) -> bool {
    let n = shadow.len() as u64;
    let mut done = 0;
    while done < n {
        let src = va + done;
        let k = (crate::gpupages::PAGE - src % crate::gpupages::PAGE).min(n - done);
        let Some(cpu) = crate::gpupages::translate(src).filter(|&c| crate::gpupages::readable_until(c, k) >= c + k) else { return false };
        if unsafe { std::slice::from_raw_parts(cpu as *const u8, k as usize) } != &shadow[done as usize..(done + k) as usize] {
            return false;
        }
        done += k;
    }
    true
}

fn memo_keep(va: u64, bytes: u64, ring_before: u64, view_before: u32, view: u32) {
    let stamp = (crate::frames::current_token(), bb_xmem::MAP_VERSION.load(Relaxed));
    UPLOAD_MEMO.with(|m| {
        let mut m = m.borrow_mut();
        if m.stamp != stamp {
            m.stamp = stamp;
            m.entries.clear();
            m.shadow_bytes = 0;
        }
        if m.shadow_bytes + bytes > 64 << 20 {
            return;
        }
        let mut shadow = Vec::with_capacity(bytes as usize);
        if !read_title(va, bytes, &mut shadow) {
            return;
        }
        m.shadow_bytes += bytes;
        if let Some(old) = m.entries.insert((va, bytes), MemoEntry { ring_before, view_before, view, shadow }) {
            m.shadow_bytes -= old.shadow.len() as u64;
        }
        MEMO_KEPT.fetch_add(1, Relaxed);
    });
}

pub fn mirror_report(frames: u64) {
    let (us, n) = (mirror::LOCK_WAIT_US.swap(0, Relaxed), mirror::LOCK_WAITS.swap(0, Relaxed));
    if n > 0 {
        crate::report(format_args!("mirrored heap lock over the last {frames} frames: recording threads waited {:.0} ms in {n} waits of 0.1 ms or more (a frame's sync runs under it)", us as f64 / 1000.0));
    }
}

pub fn memo_report(n: u64) {
    if !upload_memo_on() {
        return;
    }
    let (h, s, k) = (MEMO_HITS.swap(0, Relaxed), MEMO_STALE.swap(0, Relaxed), MEMO_KEPT.swap(0, Relaxed));
    crate::warn(format_args!("upload reuse at frame {n}: {h} binds from an earlier copy, {s} ranges found changed (copied again), {k} copies kept"));
}

struct Pc {
    views: ID3D12DescriptorHeap,
    samplers: ID3D12DescriptorHeap,
    view_size: u32,
    sampler_size: u32,
    next_view: AtomicU32,
    next_sampler: AtomicU32,
    ring: ID3D12Resource,
    ring_cpu: usize,
    ring_va: u64,
    ring_at: AtomicU64,
    root: ID3D12RootSignature,
    static_samplers: Mutex<HashMap<([u32; 4], bool), u32>>,
    table_samplers: Mutex<HashMap<u64, u32>>,
    diag: ID3D12Resource,
    diag_cpu: usize,
    mirror: Option<mirror::Layout>,
    sampler_ring: u32,
    mirror_state: Mutex<mirror::SyncState>,
}

unsafe impl Send for Pc {}
unsafe impl Sync for Pc {}

fn pc() -> Option<&'static Pc> {
    static PC: OnceLock<Option<Pc>> = OnceLock::new();
    PC.get_or_init(|| {
        let device = crate::device::device()?;
        unsafe {
            let dev = &crate::device::state(device).pc;
            let (views, samplers, mirror, mirror_state) = make_heaps(dev)?;
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: RING, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
            let mut ring: Option<ID3D12Resource> = None;
            dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut ring).ok()?;
            let ring = ring?;
            let mut p = std::ptr::null_mut();
            ring.Map(0, None, Some(&mut p)).ok()?;
            let root = bindless_root(dev)?;
            let dheap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_CUSTOM, CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, MemoryPoolPreference: D3D12_MEMORY_POOL_L0, ..Default::default() };
            let ddesc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 4096, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..Default::default() };
            let mut diag: Option<ID3D12Resource> = None;
            dev.CreateCommittedResource(&dheap, D3D12_HEAP_FLAG_NONE, &ddesc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None, &mut diag).ok()?;
            let diag = diag?;
            let mut dp = std::ptr::null_mut();
            diag.Map(0, None, Some(&mut dp)).ok()?;
            std::ptr::write_bytes(dp as *mut u8, 0, 4096);
            let raw = |first: u64, n: u32| D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: first, NumElements: n, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } },
            };
            let inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let slot = |k: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.GetCPUDescriptorHandleForHeapStart().ptr + k * inc };
            dev.CreateUnorderedAccessView(&diag, None, Some(&raw(0, 64)), slot(15));
            dev.CreateUnorderedAccessView(&diag, None, Some(&raw(256, 256)), slot(0));
            dev.CreateUnorderedAccessView(&diag, None, Some(&raw(512, 256)), slot(1));
            let null = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, ..Default::default() };
            for k in 2..15 {
                dev.CreateShaderResourceView(None, Some(&null), slot(k));
            }
            Some(Pc {
                diag,
                diag_cpu: dp as usize,
                view_size: dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
                sampler_size: dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER),
                views,
                samplers,
                next_view: AtomicU32::new(0),
                next_sampler: AtomicU32::new(0),
                ring_va: ring.GetGPUVirtualAddress(),
                ring_cpu: p as usize,
                ring,
                ring_at: AtomicU64::new(0),
                root,
                static_samplers: Mutex::new(HashMap::new()),
                table_samplers: Mutex::new(HashMap::new()),
                sampler_ring: mirror.map_or(SAMPLERS, |m| if m.sampler_slots > 0 { m.sampler_first } else { m.null_sampler }),
                mirror,
                mirror_state: Mutex::new(mirror_state),
            })
        }
    })
    .as_ref()
}

fn make_heaps(dev: &ID3D12Device) -> Option<(ID3D12DescriptorHeap, ID3D12DescriptorHeap, Option<mirror::Layout>, mirror::SyncState)> {
    let heap = |t: D3D12_DESCRIPTOR_HEAP_TYPE, n: u32| -> Option<ID3D12DescriptorHeap> {
        unsafe { dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: t, NumDescriptors: n, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }) }.ok()
    };
    let plan = if !std::env::var_os("BLACKBEBE_MIRROR").is_some_and(|v| v == "1") || std::env::var_os("BLACKBEBE_NO_MIRROR").is_some() || !mirror::device_can(dev) {
        None
    } else {
        mirror::plan(&crate::heap::HEAPS.lock().unwrap(), &crate::heap::SHADER_VISIBLE.lock().unwrap(), views(), SAMPLERS, mirror::VIEWS_MAX)
    };
    if let Some(mut m) = plan {
        while m.pool_pages > 0 {
            if let Some(views) = heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, m.views_total()) {
                let samplers = heap(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, SAMPLERS)?;
                let (vs, ss) = unsafe { (dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV), dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER)) };
                mirror::make_nulls(dev, &views, vs, &samplers, ss, &m);
                let Some(state) = mirror::make_page_table(dev, &views, vs, &m) else { break };
                crate::warn(format_args!(
                    "mirrored heap made: {} PC view slots; the title's heap at {:#x} ({} slots, {} pages of 64 KB) gets a pool of {} pages; sampler mirror {} slots at {:#x}",
                    m.views_total(), m.view_base, m.view_slots, m.pages(), m.pool_pages, m.sampler_slots, m.sampler_base
                ));
                return Some((views, samplers, Some(m), state));
            }
            crate::warn(format_args!("the PC refused a shader-visible heap of {} views", m.views_total()));
            m = m.with_pool(m.pool_pages / 2);
        }
        crate::warn(format_args!("no mirrored heap: draws that index descriptors at run time are refused"));
    }
    Some((heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, views())?, heap(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, SAMPLERS)?, None, Default::default()))
}

unsafe fn bindless_root(dev: &ID3D12Device) -> Option<ID3D12RootSignature> {
    let params = [
        D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 99, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_VERTEX },
        D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 1, RegisterSpace: 99, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL },
        D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 99, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_MESH },
    ];
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    let mut blob = None;
    let mut errors = None;
    unsafe { D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut errors)) }.ok()?;
    let blob = blob?;
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()) };
    unsafe { dev.CreateRootSignature(0, bytes) }.ok()
}

fn texture_upload_plane(dev: &ID3D12Device, len: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: len, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let mut resource: Option<ID3D12Resource> = None;
    unsafe {
        dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut resource).ok()?;
        let resource = resource?;
        let mut cpu = std::ptr::null_mut();
        resource.Map(0, Some(&D3D12_RANGE::default()), Some(&mut cpu)).ok()?;
        (!cpu.is_null()).then_some((resource, cpu.cast()))
    }
}

impl Pc {
    fn constants(&self, words: &[u32]) -> u64 {
        let bytes = (words.len() * 4) as u64;
        let at = self.alloc(bytes.next_multiple_of(256), 256);
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr() as *const u8, (self.ring_cpu as u64 + at) as *mut u8, bytes as usize) };
        self.ring_va + at
    }

    fn view(&self) -> (u32, D3D12_CPU_DESCRIPTOR_HANDLE) {
        let i = 16 + self.next_view.fetch_add(1, Relaxed) % (views() - 16);
        let start = unsafe { self.views.GetCPUDescriptorHandleForHeapStart() };
        (i, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + (i * self.view_size) as usize })
    }

    fn view_handle(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let start = unsafe { self.views.GetCPUDescriptorHandleForHeapStart() };
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + (i * self.view_size) as usize }
    }

    fn upload_for(&self, list: &crate::list::State, va: u64, bytes: u64) -> Option<u64> {
        let at = self.upload(va, bytes)?;
        list.rec.lock().unwrap().refresh.push((va, bytes, self.ring_cpu + at as usize));
        Some(at)
    }

    fn alloc(&self, len: u64, align: u64) -> u64 {
        loop {
            let cur = self.ring_at.load(Relaxed);
            let mut at = cur.next_multiple_of(align);
            if at % RING + len > RING {
                at = (at / RING + 1) * RING;
            }
            if self.ring_at.compare_exchange(cur, at + len, Relaxed, Relaxed).is_ok() {
                return at % RING;
            }
        }
    }

    fn upload(&self, va: u64, bytes: u64) -> Option<u64> {
        self.upload_aligned(va, bytes, 256)
    }

    fn upload_aligned(&self, va: u64, bytes: u64, align: u64) -> Option<u64> {
        let _t = crate::timing::timed(crate::timing::UPLOAD);
        crate::timing::UPLOAD_BYTES.fetch_add(bytes, Relaxed);
        if bb_xmem::watch::enabled() {
            crate::watched::RING[usize::from(bb_xmem::watch::covers(va as usize))].fetch_add(bytes, Relaxed);
        }
        let len = bytes.next_multiple_of(256).max(256);
        if len > RING / 4 {
            return None;
        }
        let at = self.alloc(len, align);
        let mut done = 0;
        let mut ok = (0u64, 0u64);
        while done < bytes {
            let src = va + done;
            let n = (crate::gpupages::PAGE - src % crate::gpupages::PAGE).min(bytes - done);
            let to = (self.ring_cpu as u64 + at + done) as *mut u8;
            let cpu = crate::gpupages::translate(src).filter(|&c| {
                if c < ok.0 || c + n > ok.1 {
                    ok = (c, crate::gpupages::readable_until(c, bytes - done));
                }
                c + n <= ok.1
            });
            if cpu.is_none() && crate::gpupages::translate(src).is_some() {
                UNCOMMITTED_READS.fetch_add(1, Relaxed);
            }
            match cpu {
                _ if src < crate::gpupages::PAGE => unsafe { std::ptr::write_bytes(to, 0, n as usize) },
                Some(cpu) => unsafe { std::ptr::copy_nonoverlapping(cpu as *const u8, to, n as usize) },
                None => unsafe { std::ptr::write_bytes(to, 0, n as usize) },
            }
            done += n;
        }
        Some(at)
    }

    fn fill_texture(&self, resource: usize, list: &crate::list::State) {
        let _t = crate::timing::timed(crate::timing::FILL);
        if is_gpu_texture(resource) {
            return;
        }
        let frame = crate::present::PRESENTS.load(Relaxed);
        let st = unsafe { crate::resource::state(resource as *mut Header) };
        let d1 = st.desc;
        let epoch = if d1.format == 61 { cpu_texture_epoch(st.va) } else { 0 };
        if let Some(w) = WATCH.lock().unwrap().get_or_insert_with(HashMap::new).get(&resource) {
            if w.skip || (frame < w.next && w.epoch == epoch) {
                return;
            }
        }
        let skip = |why: &str| {
            WATCH.lock().unwrap().get_or_insert_with(HashMap::new).insert(resource, Watch { hash: 0, next: 0, interval: 0, skip: true, epoch: 0, video_sample: None });
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Relaxed) < 8 {
                crate::warn(format_args!("texture not filled ({}x{} format {} flags {:#x} dim {}): {why}", d1.width, d1.height, d1.format, d1.flags, d1.dimension));
            }
        };
        if d1.dimension != 3 {
            return skip("not 2D");
        }
        if d1.flags & 0x3 != 0 {
            return skip("the GPU writes it (render target or depth)");
        }
        if crate::formats::resource_format(d1.format) != d1.format {
            return skip("its PC format differs");
        }
        if unsafe { crate::resource::cast_group_written(resource as *mut Header) } {
            self.note_gpu_write(resource);
        }
        let Some(pc_res) = (unsafe { crate::resource::pc_resource(resource as *mut Header) }) else { return skip("no PC resource") };
        let desc = crate::resource::ResourceDesc { dimension: d1.dimension, alignment: d1.alignment, width: d1.width, height: d1.height, depth_or_array_size: d1.depth_or_array_size, mip_levels: d1.mip_levels, format: d1.format, sample_count: d1.sample_count, sample_quality: d1.sample_quality, layout: d1.layout, flags: d1.flags };
        let Some(computer) = crate::xg::Computer::new(&desc) else { return skip("XG made no address computer") };
        let Some(size) = crate::xg::layout(&desc).map(|a| a.size) else { return skip("XG gave no size") };
        {
            let mut overlap: Vec<(usize, u64, u64)> = Vec::new();
            for k in 0..=16u64 {
                let at = st.va + (size.saturating_sub(1)) * k / 16;
                if let Some((b, start, width)) = crate::resource::buffer_object_containing(at) {
                    if is_gpu_written(b) && !overlap.iter().any(|o| o.0 == b as usize) {
                        overlap.push((b as usize, start, width));
                    }
                }
            }
            if !overlap.is_empty() {
                static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
                let mut said = SAID.lock().unwrap();
                if said.len() < 40 && !said.contains(&st.va) {
                    said.push(st.va);
                    crate::warn(format_args!("a {}x{} format {} texture at {:#x} ({} bytes) shares memory with {} GPU-written buffer(s): first at {:#x}, {} bytes", d1.width, d1.height, d1.format, st.va, size, overlap.len(), overlap[0].1, overlap[0].2));
                }
            }
        }
        let Some(backing) = texture_backing(st.va, size) else { return };
        let tiled = backing.as_ptr();
        let h = unsafe { fingerprint(tiled, size as usize) };
        {
            let mut g = WATCH.lock().unwrap();
            if let Some(w) = g.as_mut().and_then(|m| m.get_mut(&resource)) {
                if w.hash == h {
                    w.interval = (w.interval * 2).clamp(1, 16);
                    w.next = frame + w.interval;
                    w.epoch = epoch;
                    return;
                }
            }
        }
        let Some(device) = crate::device::device() else { return };
        let pc_desc = unsafe { pc_res.GetDesc() };
        let pc_mips = pc_desc.MipLevels.max(1) as u32;
        let subs = pc_mips * d1.depth_or_array_size.max(1) as u32;
        let dev = unsafe { &crate::device::state(device).pc };
        let mut copies = Vec::new();
        let mut owned_plane = None;
        let mut video_sample = None;
        for sub in 0..subs {
            let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut rows = 0u32;
            let mut row_bytes = 0u64;
            let mut total = 0u64;
            unsafe { dev.GetCopyableFootprints(&pc_desc, sub, 1, 0, Some(&mut fp), Some(&mut rows), Some(&mut row_bytes), Some(&mut total)) };
            let pitch = fp.Footprint.RowPitch;
            if pitch == 0 || rows == 0 || fp.Footprint.Depth == 0 || row_bytes == 0 || row_bytes > u64::from(pitch) {
                return;
            }
            let Some(padded) = (u64::from(pitch) * u64::from(rows)).checked_mul(u64::from(fp.Footprint.Depth)) else { return };
            let Some(len) = total.max(padded).checked_next_multiple_of(512).filter(|len| *len != 0 && *len <= RING / 4) else { return };
            let (at, dst) = if epoch != 0 && subs == 1 {
                let Some((upload, dst)) = texture_upload_plane(dev, len) else {
                    static SAID: AtomicU32 = AtomicU32::new(0);
                    if SAID.fetch_add(1, Relaxed) < 3 {
                        crate::warn(format_args!("could not allocate retained upload for a {}x{} video plane", d1.width, d1.height));
                    }
                    return;
                };
                owned_plane = Some(upload);
                (0, dst)
            } else {
                let at = self.alloc(len, 512);
                (at, (self.ring_cpu as u64 + at) as *mut u8)
            };
            let hr = unsafe { detile_subresource(&computer, &desc, pc_mips, sub, rows, row_bytes, pitch, size, tiled, dst) };
            if hr == 0 && sub == 0 {
                dump_texture(&desc, dst, pitch as u64, rows as u64, row_bytes, tiled);
                if epoch != 0 && desc.format == 61 && size >= 32 {
                    let raw = unsafe { std::slice::from_raw_parts(tiled, 32) };
                    let (points, _) = crate::probe::points(d1.width as u32, rows, 1, false);
                    let mut lo = u8::MAX;
                    let mut hi = 0u8;
                    let mut nonzero = 0;
                    for (x, y, _) in &points {
                        let offset = *y as u64 * pitch as u64 + *x as u64;
                        if offset < total {
                            let value = unsafe { dst.add(offset as usize).read() };
                            lo = lo.min(value);
                            hi = hi.max(value);
                            nonzero += usize::from(value != 0);
                        }
                    }
                    let raw_nonzero = raw.iter().filter(|&&b| b != 0).count();
                    video_sample = Some(VideoSample { frame, epoch, raw_nonzero, staged_nonzero: nonzero, samples: points.len(), lo, hi });
                }
            }
            if hr != 0 {
                static SAID: AtomicU32 = AtomicU32::new(0);
                if SAID.fetch_add(1, Relaxed) < 3 {
                    crate::warn(format_args!("XG CopyFromSubresource failed ({hr:#x}) for a {}x{} format {} texture", d1.width, d1.height, d1.format));
                }
                return;
            }
            if let Some(upload) = owned_plane.as_ref() {
                unsafe { upload.Unmap(0, None) };
            }
            fp.Offset = at;
            copies.push((sub, fp));
        }
        {
            let mut r = list.rec.lock().unwrap();
            let Some(l) = r.current.as_ref() else { return };
            let upload = owned_plane.as_ref().unwrap_or(&self.ring);
            unsafe {
                l.ResourceBarrier(&[crate::present::barrier(&pc_res, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                for (sub, fp) in &copies {
                    let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&pc_res), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: *sub } };
                    let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(upload), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *fp } };
                    l.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                }
                crate::sched::piece_other_at(windows::core::Interface::as_raw(l) as usize, if owned_plane.is_some() { "texture fill from retained plane" } else { "texture fill from the ring (subresources)" }, copies.len() as u64, st.va);
                l.ResourceBarrier(&[crate::present::barrier(&pc_res, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
            if let Some(upload) = owned_plane {
                r.barriers.resources.push(upload);
                r.barriers.resources.push(pc_res);
            }
        }
        WATCH.lock().unwrap().get_or_insert_with(Default::default).insert(resource, Watch { hash: h, next: frame + 1, interval: 1, skip: false, epoch, video_sample });
        *FILLED_TIMES.lock().unwrap().get_or_insert_with(Default::default).entry(resource).or_insert(0) += 1;
        static FILLED: AtomicU32 = AtomicU32::new(0);
        if FILLED.fetch_add(1, Relaxed) < 5 {
            crate::warn(format_args!("texture filled from the title's memory: {}x{} format {}, {} subresources", d1.width, d1.height, d1.format, copies.len()));
        }
    }

    fn note_gpu_write(&self, resource: usize) {
        if WATCH.lock().unwrap().get_or_insert_with(HashMap::new).contains_key(&resource) {
            return;
        }
        let st = unsafe { crate::resource::state(resource as *mut Header) };
        let d1 = st.desc;
        let desc = crate::resource::ResourceDesc { dimension: d1.dimension, alignment: d1.alignment, width: d1.width, height: d1.height, depth_or_array_size: d1.depth_or_array_size, mip_levels: d1.mip_levels, format: d1.format, sample_count: d1.sample_count, sample_quality: d1.sample_quality, layout: d1.layout, flags: d1.flags };
        let Some(size) = crate::xg::layout(&desc).map(|a| a.size) else { return };
        let Some(backing) = texture_backing(st.va, size) else { return };
        let h = unsafe { fingerprint(backing.as_ptr(), size as usize) };
        let frame = crate::present::PRESENTS.load(Relaxed);
        WATCH.lock().unwrap().get_or_insert_with(HashMap::new).insert(resource, Watch { hash: h, next: frame + 1, interval: 1, skip: false, epoch: 0, video_sample: None });
    }

    fn null_raw_view(&self, uav: bool) -> Result<u32, String> {
        let (i, h) = self.view();
        let device = crate::device::device().ok_or("no device")?;
        unsafe {
            if uav {
                let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 1, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } },
                };
                crate::device::state(device).pc.CreateUnorderedAccessView(None, None, Some(&desc), h);
                compute_bindings::uav(i, None, desc);
            } else {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 1, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
                };
                crate::device::state(device).pc.CreateShaderResourceView(None, Some(&desc), h);
                compute_bindings::srv(i, None, desc);
            }
        }
        Ok(i)
    }

    fn raw_view(&self, at: u64, bytes: u64) -> u32 {
        let (i, h) = self.view();
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: at / 4, NumElements: (bytes.next_multiple_of(4) / 4).max(1) as u32, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
        };
        if let Some(d) = crate::device::device() {
            unsafe { crate::device::state(d).pc.CreateShaderResourceView(&self.ring, Some(&desc), h) };
        }
        i
    }

    fn raw_view_of(&self, res: &ID3D12Resource, at: u64, bytes: u64, uav: bool) -> Result<(u32, u32), String> {
        if at % 4 != 0 {
            return Err(format!("a raw view at byte {at} (not a multiple of 4)"));
        }
        let d = unsafe { res.GetDesc() };
        if d.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
            return Err("a raw buffer view of a PC resource that is not a buffer".into());
        }
        let (lo, n, rem) = view_range_at(at, bytes, d.Width, translate::view_offsets_on())?;
        if uav && d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return Err("a writable raw view of a PC buffer made without unordered access".into());
        }
        if !uav && lo / 4 + n as u64 > RAW_SRV_END_MAX {
            return Err(format!("a raw read view of bytes {at}..{} of a {}-byte PC buffer: it ends past 4 GB - 32 bytes (the PC removes the device for it)", lo + n as u64 * 4, d.Width));
        }
        if uav && rem != 0 && lo / 4 + n as u64 > RAW_SRV_END_MAX {
            return Err(format!("a raw writable view of bytes {at}..{} of a {}-byte PC buffer, {rem} bytes off a multiple of 16: it ends past 4 GB - 32 bytes (not written)", lo + n as u64 * 4, d.Width));
        }
        if rem != 0 {
            VIEW_OFFSETS.fetch_add(1, Relaxed);
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Relaxed) < 8 {
                crate::warn(format_args!("a raw {} view of bytes {at}..{} of a {}-byte PC buffer is made from byte {lo}; its shader adds {rem} to its addresses", if uav { "writable" } else { "read" }, at + bytes, d.Width));
            }
        }
        let (i, h) = self.view();
        let device = crate::device::device().ok_or("no device")?;
        unsafe {
            if uav {
                let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: lo / 4, NumElements: n, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } },
                };
                crate::device::state(device).pc.CreateUnorderedAccessView(res, None, Some(&desc), h);
                compute_bindings::uav(i, Some(res), desc);
            } else {
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: lo / 4, NumElements: n, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
                };
                crate::device::state(device).pc.CreateShaderResourceView(res, Some(&desc), h);
                compute_bindings::srv(i, Some(res), desc);
            }
        }
        Ok((i, rem))
    }

    fn gpu_own(&self, r: *mut Header, list: &crate::list::State) -> Result<ID3D12Resource, String> {
        let width = unsafe { crate::resource::state(r) }.desc.width;
        if width > gpu_own_max() && !is_gpu_written(r) {
            return Err(format!("a GPU write into a buffer of {} MB (over {} MB: a shared arena; GPU ownership by written range is not written yet)", width >> 20, gpu_own_max() >> 20));
        }
        let pc_res = unsafe { crate::resource::pc_resource(r) }.ok_or("a buffer written by the GPU has no PC resource")?;
        let first = GPU_WRITTEN.lock().unwrap().get_or_insert_with(std::collections::HashSet::new).insert(r as usize);
        if first {
            let st = unsafe { crate::resource::state(r) };
            let (va, width) = (st.va, st.desc.width);
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Relaxed) < 60 {
                crate::warn(format_args!("a buffer of {} bytes at {va:#x} (console flags {:#x}) is owned by the GPU from frame {} on (its first GPU write)", width, st.desc.flags, crate::present::PRESENTS.load(Relaxed) + 1));
            }
            let mut done = 0;
            while done < width {
                let n = (width - done).min(RING / 8);
                let (upload, at) = if let Some((upload, _)) = compute_bindings::upload(va + done, n) {
                    list.rec.lock().unwrap().barriers.retain(&upload);
                    (upload, 0)
                } else {
                    (self.ring.clone(), self.upload(va + done, n).ok_or("a GPU-written buffer too big for the ring")?)
                };
                crate::list::with_current(list, |l| {
                    unsafe {
                        l.ResourceBarrier(&[crate::present::barrier(&pc_res, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                        l.CopyBufferRegion(&pc_res, done, &upload, at, n);
                        crate::sched::piece_other_at(windows::core::Interface::as_raw(l) as usize, "first-GPU-write copy of title memory into a PC buffer (bytes)", n, va + done);
                        l.ResourceBarrier(&[crate::present::barrier(&pc_res, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
                    }
                })
                .ok_or("the list has no PC piece recording")?;
                done += n;
            }
        }
        Ok(pc_res)
    }

    fn buffer_read(&self, list: &crate::list::State, va: u64, bytes: u64) -> Result<(u32, u32), String> {
        if let Some((r, start, width)) = crate::resource::buffer_object_containing(va) {
            if is_gpu_written(r) {
                let pc_res = unsafe { crate::resource::pc_resource(r) }.ok_or("a GPU-written buffer with no PC resource")?;
                return self.raw_view_of(&pc_res, va - start, bytes.min(start + width - va), false);
            }
        }
        if let Some((upload, cpu)) = compute_bindings::upload(va, bytes) {
            let mut recording = list.rec.lock().unwrap();
            recording.barriers.retain(&upload);
            recording.refresh.push((va, bytes, cpu));
            drop(recording);
            return self.raw_view_of(&upload, 0, bytes, false);
        }
        if bytes >= RESIDENT_MIN {
            match self.resident_view(va, bytes) {
                Ok(i) => return Ok((i, 0)),
                Err(why) => {
                    static SAID: AtomicU32 = AtomicU32::new(0);
                    if SAID.fetch_add(1, Relaxed) < 4 {
                        crate::warn(format_args!("a large buffer view stays on the ring: {why}"));
                    }
                }
            }
        }
        let memo = upload_memo_on();
        if memo {
            if let Some(i) = self.memo_hit(va, bytes) {
                return Ok((i, 0));
            }
        }
        let (ring_before, view_before) = (self.ring_at.load(Relaxed), self.next_view.load(Relaxed));
        let at = self.upload_for(list, va, bytes).ok_or("a buffer too big for the ring")?;
        let i = self.raw_view(at, bytes);
        if memo {
            memo_keep(va, bytes, ring_before, view_before, i);
        }
        Ok((i, 0))
    }

    fn memo_hit(&self, va: u64, bytes: u64) -> Option<u32> {
        let stamp = (crate::frames::current_token(), bb_xmem::MAP_VERSION.load(Relaxed));
        let (ring_now, view_now) = (self.ring_at.load(Relaxed), self.next_view.load(Relaxed));
        UPLOAD_MEMO.with(|m| {
            let mut m = m.borrow_mut();
            if m.stamp != stamp {
                m.stamp = stamp;
                m.entries.clear();
                m.shadow_bytes = 0;
                return None;
            }
            let e = m.entries.get(&(va, bytes))?;
            if !memo_slots_alive(ring_now, e.ring_before, view_now, e.view_before) {
                return None;
            }
            if !title_bytes_equal(va, &e.shadow) {
                MEMO_STALE.fetch_add(1, Relaxed);
                return None;
            }
            MEMO_HITS.fetch_add(1, Relaxed);
            Some(e.view)
        })
    }

    fn resident_view(&self, va: u64, bytes: u64) -> Result<u32, String> {
        let frame = crate::frames::current_token();
        let copy = (frame % RESIDENT_COPIES as u64) as usize;
        let mut g = RESIDENT.lock().unwrap();
        let map = g.get_or_insert_with(HashMap::new);
        if !map.contains_key(&(va, bytes)) {
            map.insert((va, bytes), Arc::new(Mutex::new(Resident { copies: Default::default(), versions: Default::default(), hashed: u64::MAX })));
        }
        let view = map.get(&(va, bytes)).unwrap().clone();
        drop(g);
        let mut rg = view.lock().unwrap();
        let r = &mut *rg;
        if r.copies[copy].is_none() {
            let device = crate::device::device().ok_or("no device")?;
            r.copies[copy] = Some(ResidentCopy::new(unsafe { &crate::device::state(device).pc }, bytes)?);
        }
        if r.hashed != frame {
            let t = std::time::Instant::now();
            r.versions.update(va, bytes);
            r.hashed = frame;
            RESIDENT_HASH_US.fetch_add(t.elapsed().as_micros() as u64, Relaxed);
        }
        let snapshot = r.copies[copy].as_mut().unwrap();
        let copied = unsafe { r.versions.bring(va, bytes, snapshot.cpu as *mut u8, &mut snapshot.versions) };
        RESIDENT_COPIED.fetch_add(copied, Relaxed);
        let res = snapshot.resource.clone();
        drop(rg);
        self.raw_view_of(&res, 0, bytes, false).map(|v| v.0)
    }

    fn table_sampler(&self, number: u64) -> Result<(u32, u32), String> {
        let mut m = self.table_samplers.lock().unwrap();
        if let Some(i) = m.get(&number) {
            return Ok((*i, 0));
        }
        let src = crate::descriptors::handle(crate::descriptors::KIND_SAMPLER, number).ok_or("a sampler record with no PC sampler")?;
        let i = self.next_sampler.fetch_add(1, Relaxed) % self.sampler_ring;
        unsafe {
            let h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.samplers.GetCPUDescriptorHandleForHeapStart().ptr + (i * self.sampler_size) as usize };
            let device = crate::device::device().ok_or("no device")?;
            crate::device::state(device).pc.CopyDescriptorsSimple(1, h, src, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER);
        }
        m.insert(number, i);
        Ok((i, 0))
    }

    fn static_sampler(&self, s: [u32; 4], cmp: bool) -> u32 {
        let mut m = self.static_samplers.lock().unwrap();
        if let Some(i) = m.get(&(s, cmp)) {
            return *i;
        }
        let i = self.next_sampler.fetch_add(1, Relaxed) % self.sampler_ring;
        let bits = |v: u64, hi: u32, lo: u32| ((v >> lo) & ((1u64 << (hi - lo + 1)) - 1)) as u32;
        let lo = s[0] as u64 | (s[1] as u64) << 32;
        let hi = s[2] as u64 | (s[3] as u64) << 32;
        let addr = |m: u32| match m {
            0 => D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            1 => D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
            2 => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            3 | 5 | 7 => D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE,
            _ => D3D12_TEXTURE_ADDRESS_MODE_BORDER,
        };
        let (mag, min, mip) = (bits(hi, 21, 20), bits(hi, 23, 22), bits(hi, 27, 26));
        let aniso = mag >= 2 || min >= 2;
        let linear = |f: u32| f == 1 || f == 3;
        let filter = if aniso {
            D3D12_FILTER_ANISOTROPIC
        } else {
            D3D12_FILTER((if mip == 2 { 0x1 } else { 0 }) | (if linear(mag) { 0x4 } else { 0 }) | (if linear(min) { 0x10 } else { 0 }))
        };
        let desc = D3D12_SAMPLER_DESC {
            Filter: if cmp { D3D12_FILTER(filter.0 | 0x80) } else { filter },
            AddressU: addr(bits(lo, 2, 0)),
            AddressV: addr(bits(lo, 5, 3)),
            AddressW: addr(bits(lo, 8, 6)),
            MipLODBias: ((bits(hi, 11, 0) | bits(hi, 13, 12) << 12) as i32).wrapping_shl(18).wrapping_shr(18) as f32 / 256.0,
            MaxAnisotropy: if aniso { 1 << bits(lo, 11, 9).min(4) } else { 1 },
            ComparisonFunc: if cmp { D3D12_COMPARISON_FUNC(bits(lo, 14, 12) as i32 + 1) } else { D3D12_COMPARISON_FUNC_NEVER },
            BorderColor: [0.0; 4],
            MinLOD: bits(lo, 43, 32) as f32 / 256.0,
            MaxLOD: if mip == 0 { 0.0 } else { bits(lo, 55, 44) as f32 / 256.0 },
        };
        unsafe {
            let start = self.samplers.GetCPUDescriptorHandleForHeapStart();
            if let Some(d) = crate::device::device() {
                crate::device::state(d).pc.CreateSampler(&desc, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + (i * self.sampler_size) as usize });
            }
        }
        m.insert((s, cmp), i);
        i
    }
}

#[derive(Clone, Copy)]
enum DepthBounds {
    Disabled,
    Enabled,
    Xbox,
}

impl DepthBounds {
    fn from_pso(s: &crate::pso::State) -> Self {
        if s.meta.iter().any(|(name, _)| name == "packet") { Self::Xbox } else { Self::Disabled }
    }
}

fn depth_bounds_supported(dev: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS2::default();
    unsafe { dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS2, (&mut options as *mut D3D12_FEATURE_DATA_D3D12_OPTIONS2).cast(), std::mem::size_of_val(&options) as u32) }.is_ok()
        && options.DepthBoundsTestSupported.as_bool()
}

fn host_depth_bounds() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    let Some(dev) = crate::device::device() else { return false };
    *SUPPORTED.get_or_init(|| depth_bounds_supported(&unsafe { crate::device::state(dev) }.pc))
}

struct Pipeline {
    vs: Translation,
    ps: Translation,
    vs_dxil: Vec<u8>,
    ps_dxil: Vec<u8>,
    count: u32,
    blend: D3D12_BLEND_DESC,
    rasterizer: Option<D3D12_RASTERIZER_DESC>,
    depth: Option<D3D12_DEPTH_STENCIL_DESC>,
    depth_bounds: DepthBounds,
    rect_gs: OnceLock<Result<Vec<u8>, String>>,
    by_targets: Mutex<HashMap<(Vec<u32>, u32, bool), ID3D12PipelineState>>,
    mesh: bool,
    topology_type: Option<u32>,
}

unsafe impl Send for Pipeline {}
unsafe impl Sync for Pipeline {}

impl Drop for Pipeline {
    fn drop(&mut self) {
        let address = self as *const Self as usize;
        if let Some(refused) = PC_REFUSED.lock().unwrap().as_mut() {
            refused.retain(|key| key.0 != address);
        }
    }
}

fn pending_mark(e: String) -> String {
    if e.contains(crate::dxc::PENDING) {
        format!("{e} retry at frame {}", crate::present::PRESENTS.load(Relaxed) + 30)
    } else {
        e
    }
}

fn retry_now<T>(r: &Result<T, String>) -> bool {
    match r {
        Err(e) if e.contains(crate::dxc::PENDING) => e.rsplit("retry at frame ").next().and_then(|n| n.parse::<u64>().ok()).is_some_and(|n| crate::present::PRESENTS.load(Relaxed) >= n),
        _ => false,
    }
}

static BUILD_SPENT: Mutex<(u64, u64)> = Mutex::new((u64::MAX, 0));
pub static BUILDS_DEFERRED: AtomicU64 = AtomicU64::new(0);

fn build_budget_left() -> bool {
    static B: OnceLock<u64> = OnceLock::new();
    let budget = *B.get_or_init(|| std::env::var("BLACKBEBE_BUILD_FRAME_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(100));
    let frame = crate::present::PRESENTS.load(Relaxed);
    let mut g = BUILD_SPENT.lock().unwrap();
    if g.0 != frame {
        *g = (frame, 0);
    }
    g.1 < budget
}

fn build_spent(since: std::time::Instant, frame: u64) {
    let mut g = BUILD_SPENT.lock().unwrap();
    if g.0 == frame {
        g.1 += since.elapsed().as_millis() as u64;
    }
}

const DEFERRED: &str = "its build waits for a later frame (this frame's build budget is spent)";
static BUILDING: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);

type PcKey = (usize, Vec<u32>, u32, bool);
static PC_MAKING: Mutex<Option<std::collections::HashSet<PcKey>>> = Mutex::new(None);
static PC_REFUSED: Mutex<Option<std::collections::HashSet<PcKey>>> = Mutex::new(None);
pub static PC_MADE_ASYNC: AtomicU64 = AtomicU64::new(0);

fn async_pso() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("BLACKBEBE_ASYNC_PSO").is_some_and(|v| v == "0"))
}

#[derive(Clone, Copy)]
enum PsoWork {
    Translate(usize),
    MakeNative,
}

struct PsoQueue<T> {
    translate: std::collections::VecDeque<(usize, T)>,
    hot: std::collections::VecDeque<T>,
    pending: HashMap<usize, u8>,
    native: std::collections::VecDeque<T>,
    native_streak: u8,
    prefer_hot: bool,
}

impl<T> Default for PsoQueue<T> {
    fn default() -> Self {
        Self { translate: Default::default(), hot: Default::default(), pending: Default::default(), native: Default::default(), native_streak: 0, prefer_hot: true }
    }
}

impl<T> PsoQueue<T> {
    fn push(&mut self, work: PsoWork, job: T) {
        match work {
            PsoWork::Translate(pso) => {
                self.pending.insert(pso, 0);
                self.translate.push_back((pso, job));
            }
            PsoWork::MakeNative => self.native.push_back(job),
        }
    }

    fn demand(&mut self, pso: usize) {
        let Some(count) = self.pending.get_mut(&pso) else { return };
        *count += 1;
        if *count == 1 {
            self.pending.remove(&pso);
            if let Some(position) = self.translate.iter().position(|(key, _)| *key == pso) {
                let (_, job) = self.translate.remove(position).unwrap();
                self.hot.push_back(job);
            }
        }
    }

    fn pop(&mut self) -> Option<T> {
        if self.native_streak < 3 || (self.translate.is_empty() && self.hot.is_empty()) {
            if let Some(job) = self.native.pop_front() {
                self.native_streak = (self.native_streak + 1).min(3);
                return Some(job);
            }
        }
        let job = if (self.prefer_hot && !self.hot.is_empty()) || self.translate.is_empty() {
            self.prefer_hot = false;
            self.hot.pop_front()?
        } else {
            self.prefer_hot = true;
            let (pso, job) = self.translate.pop_front()?;
            self.pending.remove(&pso);
            job
        };
        self.native_streak = 0;
        Some(job)
    }
}

type PsoJob = Box<dyn FnOnce() + Send>;
type PsoJobs = (Mutex<PsoQueue<PsoJob>>, std::sync::Condvar, std::sync::Condvar);
static PSO_JOBS: OnceLock<Option<Arc<PsoJobs>>> = OnceLock::new();

struct PsoProgress {
    lock: Mutex<()>,
    wake: std::sync::Condvar,
}

impl PsoProgress {
    const fn new() -> Self {
        Self { lock: Mutex::new(()), wake: std::sync::Condvar::new() }
    }

    fn completed(&self) {
        let _guard = self.lock.lock().unwrap();
        self.wake.notify_all();
    }

    fn wait<T>(&self, timeout: std::time::Duration, mut result: impl FnMut() -> Option<T>) -> Option<T> {
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = self.lock.lock().unwrap();
        loop {
            if let Some(value) = result() {
                return Some(value);
            }
            let left = deadline.checked_duration_since(std::time::Instant::now())?;
            guard = self.wake.wait_timeout(guard, left).unwrap().0;
        }
    }
}

static PSO_PROGRESS: PsoProgress = PsoProgress::new();
const PSO_WAIT: std::time::Duration = std::time::Duration::from_secs(300);
const PSO_WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;
const PSO_WAIT_TIMEOUT: &str = "pipeline creation did not complete within 300 seconds";

fn pso_demand(pso: usize) {
    if let Some(Some(jobs)) = PSO_JOBS.get() {
        jobs.0.lock().unwrap().demand(pso);
    }
}

fn pso_jobs() -> Option<&'static Arc<PsoJobs>> {
    PSO_JOBS.get_or_init(|| {
        let max = std::env::var("BLACKBEBE_PSO_THREADS").ok().and_then(|v| v.parse::<usize>().ok()).filter(|n| *n > 0).unwrap_or(12);
        let jobs = Arc::new((Mutex::new(PsoQueue::<PsoJob>::default()), std::sync::Condvar::new(), std::sync::Condvar::new()));
        let mut workers = 0;
        let general = (max - 1).max(1);
        for native in (0..general).map(|_| false).chain((max > 1).then_some(true)) {
            if native && workers == 0 {
                break;
            }
            let jobs = jobs.clone();
            match std::thread::Builder::new().name(if native { "blackbebe native pipeline" } else { "blackbebe pipeline" }.into()).stack_size(PSO_WORKER_STACK_BYTES).spawn(move || {
                crate::dxc::WAIT_FULLY.with(|w| w.set(true));
                loop {
                    let make = {
                        let (lock, general_wake, native_wake) = &*jobs;
                        let wake = if native { native_wake } else { general_wake };
                        let mut queue = lock.lock().unwrap();
                        loop {
                            if let Some(job) = if native { queue.native.pop_front() } else { queue.pop() } {
                                break job;
                            }
                            queue = wake.wait(queue).unwrap();
                        }
                    };
                    make();
                    PSO_PROGRESS.completed();
                }
            }) {
                Ok(_) => workers += 1,
                Err(e) => crate::warn(format_args!("no thread for a pipeline creation: {e}")),
            }
        }
        (workers != 0).then_some(jobs)
    }).as_ref()
}

fn on_pso_thread(work: PsoWork, make: impl FnOnce() + Send + 'static) {
    if let Some(jobs) = pso_jobs() {
        let (lock, wake, native_wake) = &**jobs;
        let native = matches!(&work, PsoWork::MakeNative);
        lock.lock().unwrap().push(work, Box::new(make));
        wake.notify_one();
        if native {
            native_wake.notify_one();
        }
        return;
    }
    crate::dxc::WAIT_FULLY.with(|wait| {
        let previous = wait.replace(true);
        make();
        wait.set(previous);
    });
    PSO_PROGRESS.completed();
}

#[derive(Clone, Copy)]
enum NativePsoError {
    Pending,
    Refused,
}

impl std::fmt::Display for NativePsoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str((*self).message())
    }
}

impl NativePsoError {
    fn message(self) -> &'static str {
        match self {
            Self::Pending => "its rect geometry shader is still compiling",
            Self::Refused => "the PC refused the pipeline",
        }
    }
}

fn native_target_key(targets: &[u32], topology: u32, dsv_format: u32, depth_bounds: bool) -> (Vec<u32>, u32, bool) {
    (targets.to_vec(), (if topology == RECT_LIST { 1000 } else { topology_type(topology).0 as u32 }) | dsv_format << 16, depth_bounds)
}

fn pc_ready(pso: usize, p: &Arc<Pipeline>, targets: &[u32], topology: u32, dsv_format: u32, depth_bounds: bool) -> Result<ID3D12PipelineState, &'static str> {
    let key = native_target_key(targets, topology, dsv_format, depth_bounds);
    if let Some(pso) = p.by_targets.lock().unwrap().get(&key) {
        return Ok(pso.clone());
    }
    if !async_pso() {
        return p.pc(targets, topology, dsv_format, depth_bounds).map_err(NativePsoError::message);
    }
    let full: PcKey = (Arc::as_ptr(p) as usize, key.0.clone(), key.1, key.2);
    if PC_REFUSED.lock().unwrap().as_ref().is_some_and(|s| s.contains(&full)) {
        return Err("the PC refused the pipeline");
    }
    if PC_MAKING.lock().unwrap().get_or_insert_with(Default::default).insert(full.clone()) {
        let (p, targets) = (p.clone(), targets.to_vec());
        let full = full.clone();
        let trace = PipelineTrace::start(pso, "graphics", "native", "queue");
        on_pso_thread(PsoWork::MakeNative, move || {
            let trace = trace.begin();
            let made = {
                let _t = crate::timing::timed(crate::timing::DRIVER);
                p.pc(&targets, topology, dsv_format, depth_bounds)
            };
            trace.end(&made);
            match made {
                Ok(_) => {
                    PC_MADE_ASYNC.fetch_add(1, Relaxed);
                }
                Err(NativePsoError::Pending) => {}
                Err(NativePsoError::Refused) => {
                    PC_REFUSED.lock().unwrap().get_or_insert_with(Default::default).insert(full.clone());
                }
            }
            if let Some(s) = PC_MAKING.lock().unwrap().as_mut() {
                s.remove(&full);
            }
        });
    }
    if crate::dxc::WAIT_FULLY.with(|wait| wait.get()) {
        return Err("its PC pipeline is being made on a helper thread (drawn from the frame it is there)");
    }
    let trace = PipelineTrace::start(pso, "graphics", "native", "wait");
    let result = PSO_PROGRESS.wait(PSO_WAIT, || {
        if let Some(pso) = p.by_targets.lock().unwrap().get(&key) {
            return Some(Ok(pso.clone()));
        }
        if PC_REFUSED.lock().unwrap().as_ref().is_some_and(|s| s.contains(&full)) {
            return Some(Err("the PC refused the pipeline"));
        }
        if !PC_MAKING.lock().unwrap().as_ref().is_some_and(|s| s.contains(&full)) {
            return Some(p.by_targets.lock().unwrap().get(&key).cloned().ok_or("its rect geometry shader is still compiling"));
        }
        None
    }).unwrap_or(Err(PSO_WAIT_TIMEOUT));
    trace.end(&result);
    result
}

struct BuildSpent(std::time::Instant, u64);

impl Drop for BuildSpent {
    fn drop(&mut self) {
        build_spent(self.0, self.1);
    }
}

static PIPELINES: Mutex<Option<HashMap<usize, Result<Arc<Pipeline>, String>>>> = Mutex::new(None);
enum ComputeTranslation<T> {
    Building,
    Finished(Result<T, String>),
}

enum ComputeRequest<T> {
    Ready(Result<T, String>),
    Pending,
    Start,
}

fn claim_compute_translation<T: Clone>(map: &mut HashMap<usize, ComputeTranslation<T>>, pso: usize, retry: impl FnOnce(&Result<T, String>) -> bool) -> ComputeRequest<T> {
    match map.get(&pso) {
        Some(ComputeTranslation::Building) => ComputeRequest::Pending,
        Some(ComputeTranslation::Finished(result)) if !retry(result) => ComputeRequest::Ready(result.clone()),
        _ => {
            map.insert(pso, ComputeTranslation::Building);
            ComputeRequest::Start
        }
    }
}

static COMPUTE_PIPELINES: Mutex<Option<HashMap<usize, ComputeTranslation<Arc<ComputePipeline>>>>> = Mutex::new(None);

fn compute_translation_result(pso: usize) -> Option<Result<Arc<ComputePipeline>, String>> {
    match COMPUTE_PIPELINES.lock().unwrap().as_ref()?.get(&pso)? {
        ComputeTranslation::Finished(result) => Some(result.clone()),
        ComputeTranslation::Building => None,
    }
}

pub(crate) fn release_pipeline(pso: usize) {
    let graphics = PIPELINES.lock().unwrap().as_mut().and_then(|m| m.remove(&pso));
    let compute = COMPUTE_PIPELINES.lock().unwrap().as_mut().and_then(|m| m.remove(&pso));
    drop(graphics);
    drop(compute);
}

fn mesh_shaders(s: &crate::pso::State) -> Option<Shaders> {
    if s.compute || s.shaders.iter().any(|(stage, _)| *stage == "vs") {
        return None;
    }
    let code = |stage| s.shaders.iter().find(|(k, _)| *k == stage).map(|(_, code)| code_hash(code));
    Some(Shaders { gs: code("gs")?, ps: code("ps") })
}

pub(crate) fn prewarm_mesh(pso: *mut Header) {
    static RECIPES: OnceLock<Vec<Recipe>> = OnceLock::new();
    static QUEUED: AtomicU32 = AtomicU32::new(0);
    const LIMIT: u32 = 16;
    let recipes = RECIPES.get_or_init(|| {
        std::env::var("BLACKBEBE_MESH_PREWARM").ok().map_or_else(Vec::new, |s| {
            s.split(';').filter(|v| !v.trim().is_empty()).take(LIMIT as usize).filter_map(|v| match v.parse() {
                Ok(recipe) => Some(recipe),
                Err(()) => {
                    crate::warn(format_args!("invalid mesh prewarm recipe {v:?}"));
                    None
                }
            }).collect()
        })
    });
    if recipes.is_empty() || !async_pso() || QUEUED.load(Relaxed) >= LIMIT {
        return;
    }
    let s = unsafe { crate::pso::state(pso) };
    let Some(shaders) = mesh_shaders(s) else { return };
    let mut matching = recipes.iter().filter(|recipe| recipe.shaders == shaders).peekable();
    if matching.peek().is_none() {
        return;
    }
    if QUEUED.fetch_add(1, Relaxed) >= LIMIT {
        return;
    }
    let mut variants = Vec::new();
    for variant in matching.filter_map(|r| r.variant.as_ref()) {
        if !variants.contains(variant) {
            variants.push(variant.clone());
        }
    }
    crate::warn(format_args!("mesh prewarm queued for pipeline {pso:p}, {} host variants", variants.len()));
    queue_graphics_pipeline(pso as usize, variants);
}

fn queue_graphics_pipeline(pso: usize, variants: Vec<Variant>) {
    if BUILDING.lock().unwrap().get_or_insert_with(Default::default).insert(pso) {
        unsafe { crate::object::keep(pso as *mut Header) };
        on_pso_thread(PsoWork::Translate(pso), move || {
            let trace = PipelineTrace::start(pso, "graphics", "translation", "work");
            let r = {
                let _t = crate::timing::timed(crate::timing::BUILD);
                build(pso).map(Arc::new).map_err(pending_mark)
            };
            match &r {
                Ok(_) => crate::warn(format_args!("pipeline {pso:#x} translated (above){}", stage_codes(pso))),
                Err(e) => {
                    crate::warn(format_args!("a pipeline {pso:#x}{} is not drawn: {e}", stage_codes(pso)));
                    crate::census::dump_refused(pso, e);
                }
            }
            let warmed = if variants.is_empty() { None } else { r.as_ref().ok().cloned() };
            trace.end(&r);
            PIPELINES.lock().unwrap().get_or_insert_with(HashMap::new).insert(pso, r);
            if let Some(p) = warmed.filter(|p| p.mesh) {
                for v in variants {
                    let _ = pc_ready(pso, &p, &v.rtvs, v.topology, v.dsv, false);
                }
            }
            if let Some(b) = BUILDING.lock().unwrap().as_mut() {
                b.remove(&pso);
            }
            unsafe { crate::object::unkeep(pso as *mut Header) };
        });
    } else {
        pso_demand(pso);
    }
}

fn pipeline(pso: usize) -> Result<Arc<Pipeline>, String> {
    if let Some(r) = PIPELINES.lock().unwrap().get_or_insert_with(HashMap::new).get(&pso) {
        if !retry_now(r) {
            return r.clone();
        }
    }
    if async_pso() {
        queue_graphics_pipeline(pso, Vec::new());
        pso_demand(pso);
        let trace = PipelineTrace::start(pso, "graphics", "translation", "wait");
        let result = PSO_PROGRESS.wait(PSO_WAIT, || {
            if BUILDING.lock().unwrap().as_ref().is_some_and(|s| s.contains(&pso)) {
                return None;
            }
            PIPELINES.lock().unwrap().as_ref()?.get(&pso).cloned()
        }).unwrap_or_else(|| Err(PSO_WAIT_TIMEOUT.into()));
        trace.end(&result);
        return result;
    }
    if !build_budget_left() {
        BUILDS_DEFERRED.fetch_add(1, Relaxed);
        return Err(DEFERRED.into());
    }
    let (started, frame) = (std::time::Instant::now(), crate::present::PRESENTS.load(Relaxed));
    let r = {
        let _t = crate::timing::timed(crate::timing::BUILD);
        build(pso).map(Arc::new).map_err(pending_mark)
    };
    build_spent(started, frame);
    match &r {
        Ok(_) => crate::warn(format_args!("pipeline {pso:#x} translated (above){}", stage_codes(pso))),
        Err(e) => {
            crate::warn(format_args!("a pipeline {pso:#x}{} is not drawn: {e}", stage_codes(pso)));
            crate::census::dump_refused(pso, e);
        }
    }
    PIPELINES.lock().unwrap().as_mut().unwrap().insert(pso, r.clone());
    r
}

fn vertex_inputs(container: &[u8], layout: &[crate::pso::InputElement]) -> Result<Vec<translate::VertexInput>, String> {
    let mut offsets = Vec::with_capacity(layout.len());
    let mut next: HashMap<u32, u32> = HashMap::new();
    for e in layout {
        let at = if e.offset == u32::MAX { *next.get(&e.slot).unwrap_or(&0) } else { e.offset };
        let size = translate::vertex_format_bytes(e.format).ok_or_else(|| format!("vertex input format {} is not written yet", e.format))?;
        next.insert(e.slot, at + size);
        offsets.push(at);
    }
    let mut out = Vec::new();
    for sig in bb_shader::xbox::input_signature(container) {
        if sig.system_value != 0 {
            continue;
        }
        let k = layout
            .iter()
            .position(|e| e.name.eq_ignore_ascii_case(&sig.name) && e.index == sig.index)
            .ok_or_else(|| format!("vertex input {}{} is not in the pipeline's input layout ({} elements)", sig.name, sig.index, layout.len()))?;
        let e = &layout[k];
        out.push(translate::VertexInput { vgpr: 4 + 4 * sig.register, mask: sig.mask, format: e.format, slot: e.slot, offset: offsets[k], instance_step: e.per_instance.then_some(e.step) });
    }
    Ok(out)
}

fn refused_by_env(hash: u64) -> bool {
    static LIST: OnceLock<Vec<u64>> = OnceLock::new();
    LIST.get_or_init(|| std::env::var("BLACKBEBE_REFUSE_CODES").map(|v| v.split(',').filter_map(|h| u64::from_str_radix(h.trim(), 16).ok()).collect()).unwrap_or_default()).contains(&hash)
}

fn build(pso: usize) -> Result<Pipeline, String> {
    let s = unsafe { crate::pso::state(pso as *const Header) };
    if s.compute {
        return Err("a compute pipeline used for a draw".into());
    }
    if let Some(h) = s.shaders.iter().map(|(_, b)| code_hash(b)).find(|h| refused_by_env(*h)) {
        return Err(format!("stage code {h:016x} is listed in BLACKBEBE_REFUSE_CODES"));
    }
    let code = |stage: &str| s.shaders.iter().find(|(n, _)| *n == stage).map(|(_, b)| b.clone());
    let meta = |stage: &str| s.meta.iter().find(|(n, _)| n == &format!("{stage}_meta")).map(|(_, b)| b.clone()).unwrap_or_default();
    if code("vs").is_none() && code("gs").is_some() {
        return build_mesh(s);
    }
    let other = s.shaders.iter().any(|(n, _)| !matches!(*n, "vs" | "ps"));
    let (Some(vs), false) = (code("vs"), other) else { return Err("not a VS + PS pipeline (other stages are not written yet)".into()) };
    let ps = code("ps");
    let unpack = |b: Vec<u8>, slot: usize| -> Result<Vec<u8>, String> {
        if !b.starts_with(b"DXBC") {
            return Ok(b);
        }
        let (code, s) = bb_shader::xbox::isa(&b).map_err(|e| format!("a DXIL pipeline's container: {e}"))?;
        if s != slot {
            return Err(format!("a DXIL pipeline's shader is in FSSM slot {s}, not {slot}"));
        }
        Ok(code)
    };
    let fetch_inputs = if vs.starts_with(b"DXBC") { Some(vertex_inputs(&vs, &s.inputs)?) } else { None };
    let vs = unpack(vs, 4)?;
    let ps_registers = ps.as_ref().filter(|b| b.starts_with(b"DXBC")).map(|b| bb_shader::xbox::pixel_registers(b));
    let ps = match ps {
        Some(ps) => Some(unpack(ps, 5)?),
        None => None,
    };
    let packet: Option<Vec<u32>> = s.meta.iter().find(|(n, _)| n == "packet").map(|(_, p)| p.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect());
    if let Some(w) = packet.as_deref().filter(|w| translate::packet_legacy(w) && w[60] != u32::MAX) {
        return Err(format!("a serialized pipeline's sample mask word (packet dword 60) is {:#x}: a sample mask other than all samples is not written yet", w[60]));
    }
    let container_exports = match &ps_registers {
        Some(Ok(r)) => Some(translate::Exports { vs_out_cntl: 0, z_format: r.z_format, db_shader_control: r.db_shader_control, ps_input_ena: Some(r.ps_input_addr) }),
        _ => None,
    };
    let exports = match &packet {
        Some(w) => translate::packet_exports(w),
        None => container_exports,
    };
    let ps_wave32 = match (&packet, &ps_registers) {
        (Some(w), _) => translate::packet_ps_wave32(w),
        (None, Some(Ok(r))) => Some(r.wave32),
        _ => None,
    };
    let no_exports = match (&packet, &ps_registers) {
        _ if exports.is_some() => String::new(),
        (Some(w), _) => format!(" [its packet of {} dwords is not a measured layout: dword 1 {:#x}, 29 {:#x}, 60 {:#x}, 86 {:#x}]", w.len(), w.get(1).copied().unwrap_or(0), w.get(29).copied().unwrap_or(0), w.get(60).copied().unwrap_or(0), w.get(86).copied().unwrap_or(0)),
        (None, Some(Err(e))) => format!(" [no packet; its DXIL pixel shader's registers are not read: {e}]"),
        (None, Some(Ok(_))) => String::new(),
        (None, None) => " [no packet and no DXIL pixel shader]".into(),
    };
    let tr = |stage: Stage, code: &[u8], meta: &[u8]| -> Result<Translation, String> {
        let ins = bb_shader::decode::decode(code).map_err(|e| format!("decode at +{:#x}: {}", e.at, e.what))?;
        translate::with_code(code, || translate::translate_exports_wave(stage, &ins, &translate::user_layout(meta), exports, if stage == Stage::Pixel { ps_wave32 } else { None }))
            .map_err(|e| if e.0.contains("(not known for this pipeline)") { format!("{}{no_exports}", e.0) } else { e.0 })
    };
    let vs_t = match &fetch_inputs {
        Some(inputs) => {
            let ins = bb_shader::decode::decode(&vs).map_err(|e| format!("decode at +{:#x}: {}", e.at, e.what))?;
            translate::with_code(&vs, || translate::translate_with_inputs(&ins, inputs)).map_err(|e| e.0)?
        }
        None => tr(Stage::Vertex, &vs, &meta("vs"))?,
    };
    let ps_t = match &ps {
        Some(ps) => tr(Stage::Pixel, ps, &meta("ps"))?,
        None => Translation::no_pixel_shader(),
    };
    let count = vs_t.attributes.iter().chain(&ps_t.attributes).map(|a| a + 1).max().unwrap_or(0);
    let vs_dxil = crate::dxc::compile(&vs_t.hlsl_with(count, &ps_t.halves()), "vs_6_6")?;
    let ps_dxil = match &ps {
        Some(_) => crate::dxc::compile(&ps_t.hlsl(count), "ps_6_6")?,
        None => Vec::new(),
    };
    static N: AtomicU32 = AtomicU32::new(0);
    if N.fetch_add(1, Relaxed) < 8 {
        let types: Vec<u32> = s.derived.iter().map(|d| u32::from_le_bytes([d[0], d[1], d[2], d[3]])).collect();
        for d in &s.derived {
            let w: Vec<u32> = d.chunks_exact(4).take(16).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            crate::warn(format_args!("derived state words: {w:x?}"));
        }
        if let Some((_, packet)) = s.meta.iter().find(|(n, _)| n == "packet") {
            let w: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            crate::warn(format_args!("packet words 48..64: {:x?}", &w[48.min(w.len())..64.min(w.len())]));
        }
        crate::warn(format_args!("translated a pipeline: VS {} resources, PS {} resources, {} attributes, derived states {types:?}", vs_t.resources.len(), ps_t.resources.len(), count));
    }
    let mut blend = None;
    let mut rasterizer = None;
    let mut depth = None;
    let mut depth_bounds = DepthBounds::from_pso(s);
    for d in &s.derived {
        let ty = u32::from_le_bytes([d[0], d[1], d[2], d[3]]);
        unsafe {
            match ty {
                0 => depth = Some((d.as_ptr().add(4) as *const D3D12_DEPTH_STENCIL_DESC).read_unaligned()),
                crate::pso::STREAM_DEPTH1 => {
                    let ds = (d.as_ptr().add(4) as *const D3D12_DEPTH_STENCIL_DESC1).read_unaligned();
                    depth = Some((d.as_ptr().add(4) as *const D3D12_DEPTH_STENCIL_DESC).read_unaligned());
                    depth_bounds = if ds.DepthBoundsTestEnable.as_bool() { DepthBounds::Enabled } else { DepthBounds::Disabled };
                }
                1 => rasterizer = Some((d.as_ptr().add(4) as *const D3D12_RASTERIZER_DESC).read_unaligned()),
                2 => blend = Some((d.as_ptr().add(4) as *const D3D12_BLEND_DESC).read_unaligned()),
                _ => {}
            }
        }
    }
    let blend = match blend {
        Some(b) => b,
        None => {
            let packet = s.meta.iter().find(|(n, _)| n == "packet").map(|(_, b)| b.as_slice()).unwrap_or(&[]);
            decode_blend(packet)?
        }
    };
    if ps_t.writes_depth_or_stencil() && depth.is_none() && s.meta.iter().find(|(n, _)| n == "packet").and_then(|(_, p)| decode_depth(p)).is_none() {
        return Err("a pixel shader that writes depth or the stencil reference in a pipeline whose depth-stencil state is not known".into());
    }
    if ps.is_none() && depth.is_none() && s.meta.iter().find(|(n, _)| n == "packet").and_then(|(_, p)| decode_depth(p)).is_none() {
        return Err("a depth-only pipeline whose depth state is not known (packet layout not measured)".into());
    }
    if depth.is_none() {
        if let Some((_, packet)) = s.meta.iter().find(|(n, _)| n == "packet") {
            depth = decode_depth(packet);
        }
    }
    if depth.is_none() {
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Relaxed) < 8 {
            crate::warn(format_args!("a pipeline's depth-stencil state is not known (packet layout not measured): drawn without a depth test"));
        }
    }
    Ok(Pipeline { vs: vs_t, ps: ps_t, vs_dxil, ps_dxil, count, blend, rasterizer, depth, depth_bounds, rect_gs: OnceLock::new(), by_targets: Mutex::new(HashMap::new()), mesh: false, topology_type: s.primitive_topology_type() })
}

fn build_mesh(s: &crate::pso::State) -> Result<Pipeline, String> {
    let code = |stage: &str| s.shaders.iter().find(|(n, _)| *n == stage).map(|(_, b)| b.clone());
    let meta = |stage: &str| s.meta.iter().find(|(n, _)| n == &format!("{stage}_meta")).map(|(_, b)| b.clone()).unwrap_or_default();
    let Some(gs) = code("gs") else { return Err("a mesh pipeline without its mesh shader".into()) };
    let ps = code("ps");
    if gs.starts_with(b"DXBC") || ps.as_ref().is_some_and(|p| p.starts_with(b"DXBC")) {
        return Err("a DXIL mesh pipeline is not written yet".into());
    }
    let packet = s.meta.iter().find(|(n, _)| n == "packet").map(|(_, b)| b.as_slice()).unwrap_or(&[]);
    let w: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let info = translate::MeshInfo::from_packet(&w)?;
    let dec = |c: &[u8]| bb_shader::decode::decode(c).map_err(|e| format!("decode at +{:#x}: {}", e.at, e.what));
    let ms_t = translate::with_code(&gs, || dec(&gs).and_then(|c| translate::translate_mesh(&c, &translate::user_layout(&meta("gs")), &info).map_err(|e| e.0)))?;
    let (ps_t, ms_dxil, ps_dxil) = match &ps {
        Some(ps) => {
            let ps_t = translate::with_code(ps, || dec(ps).and_then(|c| translate::translate_exports_wave(Stage::Pixel, &c, &translate::user_layout(&meta("ps")), translate::packet_exports(&w), translate::packet_ps_wave32(&w)).map_err(|e| e.0)))?;
            let (ms_hlsl, ps_hlsl) = ms_t.hlsl_mesh(&ps_t)?;
            (ps_t, crate::dxc::compile(&ms_hlsl, "ms_6_6")?, crate::dxc::compile(&ps_hlsl, "ps_6_6")?)
        }
        None => (Translation::no_pixel_shader(), crate::dxc::compile(&ms_t.hlsl_mesh_depth()?, "ms_6_6")?, Vec::new()),
    };
    let count = ms_t.attributes.iter().chain(&ps_t.attributes).map(|a| a + 1).max().unwrap_or(0);
    let (mut blend, mut rasterizer, mut depth) = (None, None, None);
    let mut depth_bounds = DepthBounds::from_pso(s);
    for d in &s.derived {
        let ty = u32::from_le_bytes([d[0], d[1], d[2], d[3]]);
        unsafe {
            match ty {
                0 => depth = Some((d.as_ptr().add(4) as *const D3D12_DEPTH_STENCIL_DESC).read_unaligned()),
                crate::pso::STREAM_DEPTH1 => {
                    let ds = (d.as_ptr().add(4) as *const D3D12_DEPTH_STENCIL_DESC1).read_unaligned();
                    depth = Some((d.as_ptr().add(4) as *const D3D12_DEPTH_STENCIL_DESC).read_unaligned());
                    depth_bounds = if ds.DepthBoundsTestEnable.as_bool() { DepthBounds::Enabled } else { DepthBounds::Disabled };
                }
                1 => rasterizer = Some((d.as_ptr().add(4) as *const D3D12_RASTERIZER_DESC).read_unaligned()),
                2 => blend = Some((d.as_ptr().add(4) as *const D3D12_BLEND_DESC).read_unaligned()),
                _ => {}
            }
        }
    }
    let blend = match blend {
        Some(b) => b,
        None => decode_blend(packet)?,
    };
    let depth = depth.or_else(|| decode_depth(packet));
    let rasterizer = rasterizer.or_else(|| decode_raster_mesh(&w));
    static N: AtomicU32 = AtomicU32::new(0);
    if N.fetch_add(1, Relaxed) < 8 {
        crate::warn(format_args!("translated a mesh pipeline: MS {} resources, PS {} resources, {count} attributes, group {}, LDS {} bytes", ms_t.resources.len(), ps_t.resources.len(), info.group, info.lds));
    }
    Ok(Pipeline { vs: ms_t, ps: ps_t, vs_dxil: ms_dxil, ps_dxil, count, blend, rasterizer, depth, depth_bounds, rect_gs: OnceLock::new(), by_targets: Mutex::new(HashMap::new()), mesh: true, topology_type: s.primitive_topology_type() })
}

fn packet_layout(w: &[u32]) -> Option<usize> {
    if (95..=127).contains(&w.len()) && w.len() % 2 == 1 && w[60] == u32::MAX && w[86] == u32::MAX {
        Some(0)
    } else if (108..=130).contains(&w.len()) && w[81] == u32::MAX && w[107] == u32::MAX {
        Some(21)
    } else {
        None
    }
}

fn decode_raster_mesh(w: &[u32]) -> Option<D3D12_RASTERIZER_DESC> {
    if packet_layout(w) != Some(21) {
        return None;
    }
    let mode = w[61];
    if mode & !7 != 0x201a40 {
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Relaxed) < 4 {
            crate::warn(format_args!("a mesh pipeline's PA_SU_SC_MODE_CNTL {mode:#x} is not the measured solid fill: drawn with D3D12's default rasterizer"));
        }
        return None;
    }
    let cull = match mode & 3 {
        0 => D3D12_CULL_MODE_NONE,
        1 => D3D12_CULL_MODE_FRONT,
        2 => D3D12_CULL_MODE_BACK,
        _ => return None,
    };
    Some(D3D12_RASTERIZER_DESC {
        FillMode: D3D12_FILL_MODE_SOLID,
        CullMode: cull,
        FrontCounterClockwise: (mode & 4 == 0).into(),
        DepthBias: f32::from_bits(w[66]) as i32,
        DepthBiasClamp: 0.0,
        SlopeScaledDepthBias: f32::from_bits(w[65]) / 16.0,
        DepthClipEnable: (w[60] & 0x0C00_0000 == 0).into(),
        ..Default::default()
    })
}

const RECT_LIST: u32 = 17;

fn rect_gs_source(count: u32) -> String {
    let mut io = String::from("struct V {\n    float4 pos : SV_Position;\n");
    let mut sum = String::from("    d.pos = a.pos + b.pos - c.pos;\n");
    for k in 0..count {
        io.push_str(&format!("    float4 a{k} : A{k};\n    nointerpolation float4 f{k} : F{k};\n"));
        sum.push_str(&format!("    d.a{k} = a.a{k} + b.a{k} - c.a{k};\n    d.f{k} = c.f{k};\n"));
    }
    io.push_str("};\n");
    format!(
        "{io}bool corner(float2 c, float2 a, float2 b) {{ return (a.x == c.x && b.y == c.y) || (a.y == c.y && b.x == c.x); }}\n\
         [maxvertexcount(4)]\nvoid main(triangle V v[3], inout TriangleStream<V> s) {{\n\
         float2 p0 = v[0].pos.xy / v[0].pos.w, p1 = v[1].pos.xy / v[1].pos.w, p2 = v[2].pos.xy / v[2].pos.w;\n\
         uint k = corner(p1, p0, p2) ? 1u : (corner(p0, p1, p2) ? 0u : 2u);\n\
         V c = v[k], a = v[(k + 1u) % 3u], b = v[(k + 2u) % 3u];\n    V d = c;\n{sum}\
         s.Append(a); s.Append(c); s.Append(d); s.Append(b);\n}}\n"
    )
}

fn blend_factor(c: u32) -> Result<D3D12_BLEND, String> {
    match c {
        0..=10 | 13..=18 => Ok(D3D12_BLEND(c as i32 + 1)),
        c => Err(format!("blend factor code {c} is not written yet")),
    }
}

fn decode_blend(packet: &[u8]) -> Result<D3D12_BLEND_DESC, String> {
    let w: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let Some(o) = packet_layout(&w) else {
        return Err(format!("the packet's blend words are not where they were measured ({} dwords)", w.len()));
    };
    let factor = blend_factor;
    let func = |c: u32| -> Result<D3D12_BLEND_OP, String> {
        Ok(match c { 0 => D3D12_BLEND_OP_ADD, 1 => D3D12_BLEND_OP_SUBTRACT, 2 => D3D12_BLEND_OP_MIN, 3 => D3D12_BLEND_OP_MAX, 4 => D3D12_BLEND_OP_REV_SUBTRACT, c => return Err(format!("blend function code {c} is not written yet")) })
    };
    let mut desc = D3D12_BLEND_DESC { AlphaToCoverageEnable: false.into(), IndependentBlendEnable: true.into(), ..Default::default() };
    for (k, rt) in desc.RenderTarget.iter_mut().enumerate() {
        let c = w[52 + o + k];
        let b = |hi: u32, lo: u32| (c >> lo) & ((1 << (hi - lo + 1)) - 1);
        let separate = b(29, 29) == 1;
        rt.BlendEnable = (b(30, 30) == 1).into();
        rt.SrcBlend = factor(b(4, 0))?;
        rt.BlendOp = func(b(7, 5))?;
        rt.DestBlend = factor(b(12, 8))?;
        rt.SrcBlendAlpha = if separate { factor(b(20, 16))? } else { rt.SrcBlend };
        rt.BlendOpAlpha = if separate { func(b(23, 21))? } else { rt.BlendOp };
        rt.DestBlendAlpha = if separate { factor(b(28, 24))? } else { rt.DestBlend };
        rt.LogicOp = D3D12_LOGIC_OP_NOOP;
        rt.RenderTargetWriteMask = ((w[51 + o] >> (4 * k)) & 0xf) as u8;
    }
    if dual_source(&desc) {
        for rt in desc.RenderTarget.iter_mut().skip(1) {
            *rt = D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: false.into(), SrcBlend: D3D12_BLEND_ONE, DestBlend: D3D12_BLEND_ZERO, BlendOp: D3D12_BLEND_OP_ADD, SrcBlendAlpha: D3D12_BLEND_ONE, DestBlendAlpha: D3D12_BLEND_ZERO, BlendOpAlpha: D3D12_BLEND_OP_ADD, LogicOp: D3D12_LOGIC_OP_NOOP, RenderTargetWriteMask: 0xF, ..Default::default() };
        }
    }
    Ok(desc)
}

fn dual_source(b: &D3D12_BLEND_DESC) -> bool {
    let r = &b.RenderTarget[0];
    r.BlendEnable.as_bool() && [r.SrcBlend, r.DestBlend, r.SrcBlendAlpha, r.DestBlendAlpha].iter().any(|f| (16..=19).contains(&f.0))
}

fn decode_depth(packet: &[u8]) -> Option<D3D12_DEPTH_STENCIL_DESC> {
    let w: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let o = packet_layout(&w)?;
    let (dc, sc, front, back) = (w[46 + o], w[47 + o], w[48 + o], w[49 + o]);
    let b = |v: u32, hi: u32, lo: u32| (v >> lo) & ((1 << (hi - lo + 1)) - 1);
    let func = |f: u32| D3D12_COMPARISON_FUNC(f as i32 + 1);
    let op = |o: u32| -> Option<D3D12_STENCIL_OP> {
        Some(D3D12_STENCIL_OP(match o { 0 => 1, 1 => 2, 3 => 3, 5 => 4, 6 => 5, 7 => 6, 8 => 7, 9 => 8, _ => return None }))
    };
    let back_enabled = b(dc, 7, 7) == 1;
    let front_ops = D3D12_DEPTH_STENCILOP_DESC { StencilFailOp: op(b(sc, 3, 0))?, StencilPassOp: op(b(sc, 7, 4))?, StencilDepthFailOp: op(b(sc, 11, 8))?, StencilFunc: func(b(dc, 10, 8)) };
    let back_ops = if back_enabled {
        D3D12_DEPTH_STENCILOP_DESC { StencilFailOp: op(b(sc, 15, 12))?, StencilPassOp: op(b(sc, 19, 16))?, StencilDepthFailOp: op(b(sc, 23, 20))?, StencilFunc: func(b(dc, 22, 20)) }
    } else {
        front_ops
    };
    let _ = back;
    Some(D3D12_DEPTH_STENCIL_DESC {
        DepthEnable: (b(dc, 1, 1) == 1).into(),
        DepthWriteMask: if b(dc, 2, 2) == 1 { D3D12_DEPTH_WRITE_MASK_ALL } else { D3D12_DEPTH_WRITE_MASK_ZERO },
        DepthFunc: func(b(dc, 6, 4)),
        StencilEnable: (b(dc, 0, 0) == 1).into(),
        StencilReadMask: b(front, 15, 8) as u8,
        StencilWriteMask: b(front, 23, 16) as u8,
        FrontFace: front_ops,
        BackFace: back_ops,
    })
}

fn dxgi_integer(f: u32) -> bool {
    matches!(f, 3 | 4 | 7 | 8 | 12 | 14 | 17 | 18 | 22 | 25 | 30 | 32 | 36 | 38 | 42 | 43 | 50 | 52 | 57 | 59 | 62 | 64)
}

fn dxgi_signed_integer(f: u32) -> bool {
    matches!(f, 4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64)
}

fn unwritten_topology(t: u32) -> Option<&'static str> {
    match t {
        18 => Some("a line loop draw (D3D_PRIMITIVE_TOPOLOGY_LINELOOP, an Xbox extension) is not written yet"),
        19 => Some("a quad list draw (D3D_PRIMITIVE_TOPOLOGY_QUADLIST, an Xbox extension) is not written yet"),
        20 => Some("a quad strip draw (D3D_PRIMITIVE_TOPOLOGY_QUADSTRIP, an Xbox extension) is not written yet"),
        _ => None,
    }
}

fn topology_mismatch(pipeline_type: Option<u32>, topology: u32) -> Option<String> {
    let t = pipeline_type?;
    let of_list = match topology {
        RECT_LIST => crate::pso::TOPOLOGY_TYPE_RECT,
        19 | 20 => crate::pso::TOPOLOGY_TYPE_QUAD,
        18 => 2,
        t => topology_type(t).0 as u32,
    };
    (t != of_list).then(|| format!("a pipeline of primitive topology type {t} drawn with list topology {topology} (type {of_list})"))
}

fn topology_type(t: u32) -> D3D12_PRIMITIVE_TOPOLOGY_TYPE {
    match t {
        1 => D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT,
        2 | 3 | 10 | 11 => D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE,
        33..=64 => D3D12_PRIMITIVE_TOPOLOGY_TYPE_PATCH,
        _ => D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
    }
}

impl Pipeline {
    fn pc(&self, targets: &[u32], topology: u32, dsv_format: u32, depth_bounds: bool) -> Result<ID3D12PipelineState, NativePsoError> {
        let key = native_target_key(targets, topology, dsv_format, depth_bounds);
        if let Some(p) = self.by_targets.lock().unwrap().get(&key) {
            return Ok(p.clone());
        }
        let device = crate::device::device().ok_or(NativePsoError::Refused)?;
        let pc = pc().ok_or(NativePsoError::Refused)?;
        if dual_source(&self.blend) && targets.len() != 1 {
            crate::warn(format_args!("a dual-source blend pipeline drawn into {} targets is not drawn (the PC allows one)", targets.len()));
            return Err(NativePsoError::Refused);
        }
        let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
        for (k, f) in targets.iter().take(8).enumerate() {
            formats[k] = DXGI_FORMAT(*f as i32);
        }
        if self.mesh {
            let p = self.pc_mesh(device, pc, targets, formats, dsv_format, depth_bounds).ok_or(NativePsoError::Refused)?;
            self.by_targets.lock().unwrap().insert(key, p.clone());
            return Ok(p);
        }
        let blend = self.blend;
        if topology == RECT_LIST && self.vs.writes_system_values() {
            crate::warn(format_args!("a rect list draw whose vertex shader writes clip/cull distances or a layer/viewport index is not drawn (not written yet)"));
            return Err(NativePsoError::Refused);
        }
        let gs = if topology == RECT_LIST {
            let r = match self.rect_gs.get() {
                Some(r) => r.clone(),
                None => {
                    let r = crate::dxc::compile(&rect_gs_source(self.count), "gs_6_6");
                    if !matches!(&r, Err(e) if e.contains(crate::dxc::PENDING)) {
                        let _ = self.rect_gs.set(r.clone());
                    }
                    r
                }
            };
            match r {
                Ok(b) => Some(b),
                Err(e) if e.contains(crate::dxc::PENDING) => return Err(NativePsoError::Pending),
                Err(e) => {
                    crate::warn(format_args!("the rect list geometry shader did not compile: {e}"));
                    return Err(NativePsoError::Refused);
                }
            }
        } else {
            None
        };
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(pc.root.clone())),
            GS: gs.as_ref().map(|b| D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr() as *const _, BytecodeLength: b.len() }).unwrap_or_default(),
            VS: D3D12_SHADER_BYTECODE { pShaderBytecode: self.vs_dxil.as_ptr() as *const _, BytecodeLength: self.vs_dxil.len() },
            PS: if self.ps_dxil.is_empty() { D3D12_SHADER_BYTECODE::default() } else { D3D12_SHADER_BYTECODE { pShaderBytecode: self.ps_dxil.as_ptr() as *const _, BytecodeLength: self.ps_dxil.len() } },
            BlendState: blend,
            SampleMask: u32::MAX,
            RasterizerState: {
                let mut r = self.rasterizer.unwrap_or(D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() });
                if topology == RECT_LIST {
                    r.CullMode = D3D12_CULL_MODE_NONE;
                }
                r
            },
            DepthStencilState: match (self.depth, dsv_format) {
                (Some(mut ds), f) if f != 0 => {
                    if !matches!(f, 20 | 45) {
                        ds.StencilEnable = false.into();
                    }
                    ds
                }
                _ => D3D12_DEPTH_STENCIL_DESC::default(),
            },
            DSVFormat: DXGI_FORMAT(if self.depth.is_some() { dsv_format as i32 } else { 0 }),
            PrimitiveTopologyType: topology_type(topology),
            NumRenderTargets: targets.len().min(8) as u32,
            RTVFormats: formats,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let r: windows::core::Result<ID3D12PipelineState> = {
            let _t = crate::timing::timed(crate::timing::DRIVER);
            let dev = &unsafe { crate::device::state(device) }.pc;
            if depth_bounds {
                create_graphics_depth_bounds_pso(dev, &desc, &pc.root)
            } else {
                unsafe { dev.CreateGraphicsPipelineState(&desc) }
            }
        };
        drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
        match r {
            Ok(p) => {
                self.by_targets.lock().unwrap().insert(key, p.clone());
                Ok(p)
            }
            Err(e) => {
                crate::warn(format_args!("a translated pipeline was refused by the PC: {e}"));
                Err(NativePsoError::Refused)
            }
        }
    }
}

#[repr(C, align(8))]
struct Sub<T> {
    ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE,
    inner: T,
}

#[repr(C)]
struct DepthStream<S, T> {
    graphics: S,
    depth: Sub<T>,
}

impl<T> Sub<T> {
    fn new(ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, inner: T) -> Self {
        Self { ty, inner }
    }
}

fn depth_desc1(d: D3D12_DEPTH_STENCIL_DESC) -> D3D12_DEPTH_STENCIL_DESC1 {
    D3D12_DEPTH_STENCIL_DESC1 {
        DepthEnable: d.DepthEnable,
        DepthWriteMask: d.DepthWriteMask,
        DepthFunc: d.DepthFunc,
        StencilEnable: d.StencilEnable,
        StencilReadMask: d.StencilReadMask,
        StencilWriteMask: d.StencilWriteMask,
        FrontFace: d.FrontFace,
        BackFace: d.BackFace,
        DepthBoundsTestEnable: true.into(),
    }
}

fn create_stream_pso<S>(dev: &ID3D12Device2, stream: &S) -> windows::core::Result<ID3D12PipelineState> {
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC { SizeInBytes: std::mem::size_of::<S>(), pPipelineStateSubobjectStream: (stream as *const S).cast_mut().cast() };
    unsafe { dev.CreatePipelineState(&desc) }
}

#[repr(C)]
struct GraphicsDepthBoundsStream {
    root: Sub<*mut std::ffi::c_void>,
    vs: Sub<D3D12_SHADER_BYTECODE>,
    gs: Sub<D3D12_SHADER_BYTECODE>,
    ps: Sub<D3D12_SHADER_BYTECODE>,
    blend: Sub<D3D12_BLEND_DESC>,
    mask: Sub<u32>,
    raster: Sub<D3D12_RASTERIZER_DESC>,
    rts: Sub<D3D12_RT_FORMAT_ARRAY>,
    dsv: Sub<DXGI_FORMAT>,
    sample: Sub<DXGI_SAMPLE_DESC>,
    topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
}

fn create_graphics_depth_bounds_pso(dev: &ID3D12Device, d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, root: &ID3D12RootSignature) -> windows::core::Result<ID3D12PipelineState> {
    let graphics = GraphicsDepthBoundsStream {
        root: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
        vs: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, d.VS),
        gs: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, d.GS),
        ps: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, d.PS),
        blend: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, d.BlendState),
        mask: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, d.SampleMask),
        raster: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, d.RasterizerState),
        rts: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, D3D12_RT_FORMAT_ARRAY { RTFormats: d.RTVFormats, NumRenderTargets: d.NumRenderTargets }),
        dsv: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, d.DSVFormat),
        sample: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, d.SampleDesc),
        topology: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, d.PrimitiveTopologyType),
    };
    create_stream_pso(&dev.cast()?, &DepthStream {
        graphics,
        depth: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth_desc1(d.DepthStencilState)),
    })
}

#[repr(C)]
struct MeshStream {
    root: Sub<*mut std::ffi::c_void>,
    ms: Sub<D3D12_SHADER_BYTECODE>,
    ps: Sub<D3D12_SHADER_BYTECODE>,
    blend: Sub<D3D12_BLEND_DESC>,
    mask: Sub<u32>,
    raster: Sub<D3D12_RASTERIZER_DESC>,
    rts: Sub<D3D12_RT_FORMAT_ARRAY>,
    dsv: Sub<DXGI_FORMAT>,
    sample: Sub<DXGI_SAMPLE_DESC>,
}

impl Pipeline {
    fn pc_mesh(&self, device: *mut Header, pc: &Pc, targets: &[u32], formats: [DXGI_FORMAT; 8], dsv_format: u32, depth_bounds: bool) -> Option<ID3D12PipelineState> {
        let depth = match (self.depth, dsv_format) {
            (Some(mut ds), f) if f != 0 => {
                if !matches!(f, 20 | 45) {
                    ds.StencilEnable = false.into();
                }
                ds
            }
            _ => D3D12_DEPTH_STENCIL_DESC::default(),
        };
        let stream = MeshStream {
            root: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, inner: pc.root.as_raw() },
            ms: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, inner: D3D12_SHADER_BYTECODE { pShaderBytecode: self.vs_dxil.as_ptr() as *const _, BytecodeLength: self.vs_dxil.len() } },
            ps: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, inner: if self.ps_dxil.is_empty() { D3D12_SHADER_BYTECODE::default() } else { D3D12_SHADER_BYTECODE { pShaderBytecode: self.ps_dxil.as_ptr() as *const _, BytecodeLength: self.ps_dxil.len() } } },
            blend: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, inner: self.blend },
            mask: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, inner: u32::MAX },
            raster: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, inner: self.rasterizer.unwrap_or(D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() }) },
            rts: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, inner: D3D12_RT_FORMAT_ARRAY { RTFormats: formats, NumRenderTargets: targets.len().min(8) as u32 } },
            dsv: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, inner: DXGI_FORMAT(if self.depth.is_some() { dsv_format as i32 } else { 0 }) },
            sample: Sub { ty: D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, inner: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 } },
        };
        let dev2: ID3D12Device2 = match unsafe { crate::device::state(device) }.pc.cast() {
            Ok(d) => d,
            Err(e) => {
                crate::warn(format_args!("the PC device has no ID3D12Device2 (mesh pipelines): {e}"));
                return None;
            }
        };
        let raster = stream.raster.inner;
        let result = if depth_bounds {
            create_stream_pso(&dev2, &DepthStream {
                graphics: stream,
                depth: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth_desc1(depth)),
            })
        } else {
            create_stream_pso(&dev2, &DepthStream {
                graphics: stream,
                depth: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, depth),
            })
        };
        match result {
            Ok(p) => Some(p),
            Err(e) => {
                static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
                let r = raster;
                let key = format!(
                    "targets {targets:?} dsv {dsv_format} depth-only {} depth (enable {}, write {}, func {}, stencil {}) blend0 (enable {}, mask {:#x}) raster (fill {}, cull {}, clip {}) MS attributes {:?} PS attributes {:?} PS halves {:?}",
                    self.ps_dxil.is_empty(),
                    depth.DepthEnable.as_bool(),
                    depth.DepthWriteMask.0,
                    depth.DepthFunc.0,
                    depth.StencilEnable.as_bool(),
                    self.blend.RenderTarget[0].BlendEnable.as_bool(),
                    self.blend.RenderTarget[0].RenderTargetWriteMask,
                    r.FillMode.0,
                    r.CullMode.0,
                    r.DepthClipEnable.as_bool(),
                    self.vs.attributes,
                    self.ps.attributes,
                    self.ps.halves()
                );
                let mut said = SAID.lock().unwrap();
                if said.len() < 12 && !said.contains(&key) {
                    let n = said.len();
                    said.push(key.clone());
                    crate::warn(format_args!("a translated mesh pipeline was refused by the PC: {e}; {key}"));
                    let dir = crash_dir();
                    let pair = if self.ps_dxil.is_empty() { self.vs.hlsl_mesh_depth().map(|m| (m, String::new())) } else { self.vs.hlsl_mesh(&self.ps) };
                    if let Ok((ms, ps)) = pair {
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = std::fs::write(dir.join(format!("refused-mesh-{n}-ms.hlsl")), ms);
                        if !ps.is_empty() {
                            let _ = std::fs::write(dir.join(format!("refused-mesh-{n}-ps.hlsl")), ps);
                        }
                        crate::warn(format_args!("its HLSL saved as {}\refused-mesh-{n}-ms.hlsl / -ps.hlsl", dir.display()));
                    }
                }
                None
            }
        }
    }
}

pub static DRAWN: AtomicU64 = AtomicU64::new(0);
pub static NOT_DRAWN: AtomicU64 = AtomicU64::new(0);

fn constant_words(pc: &Pc, t: &Translation, d: &DrawState, user: &[u32], base_vertex: u32, base_instance: u32, list: &crate::list::State) -> Option<Vec<u32>> {
    let (rr, ur) = t.table_rows();
    let (res_n, user_n) = (rr as usize * 4, ur as usize * 4);
    let total = 2 * res_n + user_n + 4 + if t.dynamic() { 8 } else { 0 };
    if total > 4096 * 4 {
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Relaxed) < 4 {
            crate::warn(format_args!("a shader's per-draw table of {total} dwords is over D3D12's 64 KB constant buffer"));
        }
        return None;
    }
    let mut c = vec![0u32; total];
    BIND_NOTES.with(|n| n.borrow_mut().clear());
    for (k, r) in t.resources.iter().enumerate() {
        let (index, stride) = match resolve(pc, r, d, user, t, list) {
            Ok(v) => {
                if !matches!(r, Resource::TableTexture { .. } | Resource::TableImage { .. }) {
                    note_binding(|| format!("r{k} {r:?}: heap {}", v.0));
                }
                crate::diagnose::removed_at(|| format!("binding resource {k} of {} ({r:?}, stage {:?}) as heap index {} with word {:#x}; bindings so far: {}", t.resources.len(), t.stage, v.0, v.1, BIND_NOTES.with(|n| n.borrow().join("; "))));
                v
            }
            Err(why) => {
                let kind = format!("{r:?}");
                note_skip(&format!("bind {}: {why}", kind.split([' ', '(']).next().unwrap_or("?")));
                LAST_BIND_FAILURE.with(|f| *f.borrow_mut() = format!("resource {k} of {} ({r:?}): {why}", t.resources.len()));
                static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
                let mut said = SAID.lock().unwrap();
                if said.len() < 20 && !said.contains(&why) {
                    said.push(why.clone());
                    crate::warn(format_args!("a resource is not bound ({r:?}): {why}"));
                }
                return None;
            }
        };
        c[k] = index;
        c[res_n + k] = stride;
    }
    for (k, u) in user.iter().enumerate().take(user_n) {
        c[2 * res_n + k] = *u;
    }
    c[2 * res_n + user_n] = base_vertex;
    c[2 * res_n + user_n + 1] = base_instance;
    if t.dynamic() {
        match mirror::heap_rows(pc, d, t, list) {
            Ok(rows) => c[2 * res_n + user_n + 4..].copy_from_slice(&rows),
            Err(why) => {
                static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
                let mut said = SAID.lock().unwrap();
                if said.len() < 8 && !said.contains(&why) {
                    said.push(why.clone());
                    crate::warn(format_args!("a draw is not made: {why}"));
                }
                return None;
            }
        }
    }
    Some(c)
}

fn constants(pc: &Pc, t: &Translation, d: &DrawState, user: &[u32], base_vertex: u32, base_instance: u32, list: &crate::list::State) -> Option<u64> {
    let c = constant_words(pc, t, d, user, base_vertex, base_instance, list)?;
    Some(pc.constants(&c))
}

pub(crate) fn crash_dir() -> std::path::PathBuf {
    let d = std::env::var_os("BLACKBEBE_RUNS_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| {
        std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Blackbebe").join("runs")
    });
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn code_hash(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, x| (h ^ *x as u64).wrapping_mul(0x100_0000_01b3))
}

fn stage_codes(pso: usize) -> String {
    let s = unsafe { crate::pso::state(pso as *const Header) };
    let parts: Vec<String> = s.shaders.iter().map(|(n, b)| format!("{n} code {:016x}", code_hash(b))).collect();
    format!(" ({})", parts.join(", "))
}

fn cs_code(pso: usize) -> Option<Vec<u8>> {
    let s = unsafe { crate::pso::state(pso as *const Header) };
    s.shaders.iter().find(|(n, _)| *n == "cs").map(|(_, b)| b.clone())
}

pub fn crash_dump(compute: bool, pso: usize) {
    let dir = crash_dir();
    let dir = dir.as_path();
    let write = |stage: &str, t: &Translation, attrs: u32| {
        let f = dir.join(format!("crash-pipeline-{pso:x}-{stage}.hlsl"));
        match std::fs::write(&f, t.hlsl(attrs)) {
            Ok(()) => crate::warn(format_args!("DRED: its {stage} translation saved to {}", f.display())),
            Err(e) => crate::warn(format_args!("DRED: could not save its {stage} translation: {e}")),
        }
    };
    if compute {
        match compute_pipeline(pso) {
            Ok(p) => {
                write("cs", &p.t, 0);
                if let Some(c) = cs_code(pso) {
                    let f = dir.join(format!("crash-pipeline-{pso:x}-cs-code-{:016x}.bin", code_hash(&c)));
                    match std::fs::write(&f, &c) {
                        Ok(()) => crate::warn(format_args!("DRED: its code saved to {}", f.display())),
                        Err(e) => crate::warn(format_args!("DRED: could not save its code: {e}")),
                    }
                }
            }
            Err(e) => crate::warn(format_args!("DRED: that compute pipeline has no translation ({e})")),
        }
    } else {
        match pipeline(pso) {
            Ok(p) => {
                write("vs", &p.vs, p.count);
                write("ps", &p.ps, p.count);
            }
            Err(e) => crate::warn(format_args!("DRED: that pipeline has no translation ({e})")),
        }
    }
}

static GPU_WRITTEN: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);

fn is_gpu_written(r: *mut Header) -> bool {
    GPU_WRITTEN.lock().unwrap().as_ref().is_some_and(|m| m.contains(&(r as usize)))
}

pub fn gpu_written(r: *mut Header) -> bool {
    is_gpu_written(r)
}

fn wanted_dim(r: &Resource) -> Option<u32> {
    match r {
        Resource::TableTexture { dim, .. } => Some(match dim { 0 => 2, 2 => 8, 3 => 10, 4 => 3, 5 => 5, _ => 4 }),
        Resource::TableImage { dim, .. } => Some(match dim { 0 => 2, 1 => 4, 2 => 8, 3 => 9, 4 => 3, _ => 5 }),
        _ => None,
    }
}

pub static VIEWS_REMADE: AtomicU64 = AtomicU64::new(0);
pub static VIEWS_NULLED: AtomicU64 = AtomicU64::new(0);

std::thread_local! {
    static LAST_BIND_FAILURE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

std::thread_local! {
    static BIND_NOTES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn note_binding(s: impl FnOnce() -> String) {
    if crate::diagnose::dred_on() || crate::framenotes::on() || capture_frame().is_some() {
        BIND_NOTES.with(|n| n.borrow_mut().push(s()));
    }
}

pub fn take_bind_notes() -> String {
    BIND_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()).join("; "))
}

fn bind_view(pc: &Pc, kind: u32, number: u64, wanted: Option<u32>, uav: bool) -> Result<u32, String> {
    let src = crate::descriptors::handle(kind, number).ok_or("an image descriptor with no PC view")?;
    let made = crate::descriptors::made(kind, number);
    let (i, h) = pc.view();
    let device = crate::device::device().ok_or("no device")?;
    let dev = unsafe { &crate::device::state(device).pc };
    let note = |what: &str| {
        if let Some(r) = made.as_ref().and_then(|m| m.resource.as_ref()).filter(|_| !what.starts_with("null")) {
            crate::probe::bound(r, uav);
        }
        note_binding(|| format!(
            "{} #{number} heap {i}: {what} (made {}, shader {})",
            if uav { "UAV" } else { "SRV" },
            made.as_ref().map(|m| {
                let res = m.resource.as_ref().map(|r| { let d = unsafe { r.GetDesc() }; format!(", resource {:#x} {}x{}x{} mips {} format {}", windows::core::Interface::as_raw(r) as usize, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0) }).unwrap_or_default();
                let words = match (m.srv, m.uav) {
                    (Some(v), _) => unsafe { *(&v.Anonymous as *const _ as *const [u32; 3]) },
                    (_, Some(v)) => unsafe { *(&v.Anonymous as *const _ as *const [u32; 3]) },
                    _ => [0; 3],
                };
                let console = if uav { crate::descriptors::uav_resource(number) } else { crate::descriptors::srv_resource(number) };
                let origin = console.map(|r| {
                    let d = unsafe { crate::resource::state(r as *mut Header) }.desc;
                    let fills = FILLED_TIMES.lock().unwrap().as_ref().and_then(|m| m.get(&r).copied()).unwrap_or(0);
                    let va = unsafe { crate::resource::state(r as *mut Header) }.va;
                    let backing = (d.format == 61).then(|| crate::gpupages::translate(va)).flatten();
                    let backing = backing.map_or_else(String::new, |a| format!(", CPU backing {a:#x}, write epoch {}", cpu_texture_epoch(va)));
                    let sample = WATCH.lock().unwrap().as_ref().and_then(|m| m.get(&r)).and_then(|w| w.video_sample);
                    let stage = sample.map_or_else(String::new, |s| format!(", upload frame {} epoch {} raw {}/32 staged {}/{} range {}..{}", s.frame, s.epoch, s.raw_nonzero, s.staged_nonzero, s.samples, s.lo, s.hi));
                    format!(", console flags {:#x}, filled from memory {fills} times, written by copies {}, title va {va:#x}{backing}{stage}", d.flags, is_gpu_texture(r))
                }).unwrap_or_default();
                format!("dim {}{}{}{res}{origin}, view words {words:?}", m.dim, if m.null { " null" } else { "" }, if m.resource.is_none() && !m.null { " no resource" } else { "" })
            }).unwrap_or_else(|| "unknown".into()),
            wanted.map(|w| w.to_string()).unwrap_or_else(|| "?".into())
        ))
    };
    let mismatch = match (wanted, made.as_ref()) {
        (Some(want), Some(m)) if m.dim != want => Some((want, m)),
        _ => None,
    };
    let Some((want, m)) = mismatch else {
        unsafe { dev.CopyDescriptorsSimple(1, h, src, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        note("copied");
        return Ok(i);
    };
    static SAID: Mutex<Vec<(u32, u32, bool)>> = Mutex::new(Vec::new());
    let say = |how: &str| {
        let mut said = SAID.lock().unwrap();
        if said.len() < 16 && !said.contains(&(m.dim, want, uav)) {
            said.push((m.dim, want, uav));
            crate::warn(format_args!("a {} view made as dimension {}{} is read as dimension {want}: {how}", if uav { "UAV" } else { "SRV" }, m.dim, if m.null { " (null)" } else { "" }));
        }
    };
    if m.dim == 4 && want == 5 && !m.null {
        if let Some(res) = m.resource.as_ref() {
            unsafe {
                if let (false, Some(v)) = (uav, m.srv) {
                    let t = v.Anonymous.Texture2D;
                    let mut a = v;
                    a.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DARRAY;
                    a.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: t.MostDetailedMip, MipLevels: t.MipLevels, FirstArraySlice: 0, ArraySize: 1, PlaneSlice: t.PlaneSlice, ResourceMinLODClamp: t.ResourceMinLODClamp };
                    dev.CreateShaderResourceView(res, Some(&a), h);
                    VIEWS_REMADE.fetch_add(1, Relaxed);
                    say("made again as a one-slice 2D array of the same resource");
                    note("remade as a one-slice 2D array");
                    return Ok(i);
                }
                if let (true, Some(v)) = (uav, m.uav) {
                    let t = v.Anonymous.Texture2D;
                    let mut a = v;
                    a.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
                    a.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV { MipSlice: t.MipSlice, FirstArraySlice: 0, ArraySize: 1, PlaneSlice: t.PlaneSlice };
                    dev.CreateUnorderedAccessView(res, None, Some(&a), h);
                    VIEWS_REMADE.fetch_add(1, Relaxed);
                    say("made again as a one-slice 2D array of the same resource");
                    note("remade as a one-slice 2D array");
                    return Ok(i);
                }
            }
        }
    }
    if m.dim == 9 && want == 10 && !m.null && !uav {
        if let (Some(res), Some(v)) = (m.resource.as_ref(), m.srv) {
            unsafe { dev.CreateShaderResourceView(res, Some(&cube_as_cube_array(&v)), h) };
            VIEWS_REMADE.fetch_add(1, Relaxed);
            say("made again as a cube array of one cube of the same resource");
            note("remade as a cube array of one cube");
            return Ok(i);
        }
    }
    if uav && want == 9 {
        return Err("a cube image written through unordered access (no such D3D12 view)".into());
    }
    unsafe {
        if uav {
            let d = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, ViewDimension: D3D12_UAV_DIMENSION(want as i32), ..Default::default() };
            dev.CreateUnorderedAccessView(None, None, Some(&d), h);
        } else {
            let d = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, ViewDimension: D3D12_SRV_DIMENSION(want as i32), Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, ..Default::default() };
            dev.CreateShaderResourceView(None, Some(&d), h);
        }
    }
    VIEWS_NULLED.fetch_add(1, Relaxed);
    say("bound as a null view of the shader's dimension");
    note("null view of the shader's dimension");
    Ok(i)
}

fn gather_load_view(guest: &D3D12_SHADER_RESOURCE_VIEW_DESC, mut host: D3D12_SHADER_RESOURCE_VIEW_DESC) -> Result<(D3D12_SHADER_RESOURCE_VIEW_DESC, u32), &'static str> {
    if guest.ViewDimension != D3D12_SRV_DIMENSION_TEXTURE2D || host.ViewDimension != D3D12_SRV_DIMENSION_TEXTURE2D {
        return Err("an explicit gather requires an exact 2D view");
    }
    let g = unsafe { guest.Anonymous.Texture2D };
    let mut h = unsafe { host.Anonymous.Texture2D };
    if g.MostDetailedMip != h.MostDetailedMip || (g.MipLevels != u32::MAX && g.MipLevels != h.MipLevels) {
        return Err("the host view changes the explicit gather's mip range");
    }
    let fixed = g.ResourceMinLODClamp * 256.0;
    if !fixed.is_finite() || !(0.0..=4095.0).contains(&fixed) || fixed.fract() != 0.0 {
        return Err("an explicit gather view clamp is not representable in unsigned Q4.8");
    }
    if g.MostDetailedMip != 0 && fixed != 0.0 {
        return Err("an explicit gather with both a base mip and a nonzero view clamp is not verified");
    }
    h.ResourceMinLODClamp = 0.0;
    host.Anonymous.Texture2D = h;
    Ok((host, fixed as u32))
}

fn bind_gather_texture(pc: &Pc, kind: u32, number: u64) -> Result<(u32, u32), String> {
    use crate::descriptors::{self, ViewDesc};
    if kind != descriptors::KIND_SRV {
        return Err("an explicit gather requires an SRV".into());
    }
    let src = descriptors::handle(kind, number).ok_or("an explicit gather has no host view")?;
    let (_, Some(ViewDesc::Srv(guest))) = descriptors::view_desc(kind, number).ok_or("an explicit gather has no tracked view")? else {
        return Err("an explicit gather requires tracked SRV parameters".into());
    };
    let made = descriptors::made(kind, number).ok_or("an explicit gather view was not created")?;
    let Some(resource) = made.resource.as_ref().filter(|_| !made.null) else { return Err("an explicit gather has a null or missing resource".into()); };
    let srv = made.srv.ok_or("an explicit gather view has no exact host descriptor")?;
    let (load, fixed) = gather_load_view(&guest, srv)?;
    let support = crate::formats::support(load.Format.0 as u32);
    let required = crate::formats::SUPPORT_SHADER_LOAD | crate::formats::SUPPORT_SHADER_SAMPLE;
    if support & required != required {
        return Err(format!("explicit gather Load view format {} does not support both sampling and loading", load.Format.0));
    }
    let dev = unsafe { &crate::device::state(crate::device::device().ok_or("no device")?).pc };
    let (i, dst) = pc.view();
    unsafe {
        if srv.Anonymous.Texture2D.ResourceMinLODClamp == 0.0 {
            dev.CopyDescriptorsSimple(1, dst, src, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        } else {
            dev.CreateShaderResourceView(resource, Some(&load), dst);
        }
    }
    crate::probe::bound(resource, false);
    note_binding(|| format!("explicit gather SRV #{number} heap {i}, minimum mip {fixed}/256"));
    Ok((i, fixed))
}

#[cfg(test)]
#[test]
fn explicit_gather_load_view_preserves_the_mip_range_and_packs_only_exact_clamps() {
    fn srv(base: u32, levels: u32, min: f32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
        D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: base, MipLevels: levels, PlaneSlice: 0, ResourceMinLODClamp: min },
            },
        }
    }
    for (base, min, word) in [(0, 0.0, 0), (0, 2.5, 640), (3, 0.0, 0)] {
        let v = srv(base, 4, min);
        let (load, found) = gather_load_view(&v, v).unwrap();
        let texture = unsafe { load.Anonymous.Texture2D };
        assert_eq!((texture.MostDetailedMip, texture.MipLevels, texture.ResourceMinLODClamp, found), (base, 4, 0.0, word));
        assert_eq!((load.Format, load.Shader4ComponentMapping), (v.Format, v.Shader4ComponentMapping));
    }
    for bad in [-1.0, 0.1, 16.0, f32::NAN, f32::INFINITY] {
        assert!(gather_load_view(&srv(0, 4, bad), srv(0, 4, bad)).is_err());
    }
    assert!(gather_load_view(&srv(3, 4, 1.0), srv(3, 4, 1.0)).is_err());
    assert!(gather_load_view(&srv(0, 4, 0.0), srv(0, 3, 0.0)).is_err());
    assert!(gather_load_view(&srv(0, u32::MAX, 0.0), srv(0, 3, 0.0)).is_ok());
}

pub fn cube_as_cube_array(v: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let c = unsafe { v.Anonymous.TextureCube };
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: v.Format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
        Shader4ComponentMapping: v.Shader4ComponentMapping,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV { MostDetailedMip: c.MostDetailedMip, MipLevels: c.MipLevels, First2DArrayFace: 0, NumCubes: 1, ResourceMinLODClamp: c.ResourceMinLODClamp } },
    }
}

pub fn atomic_view(resource: u32, view: u32, wide: bool) -> Result<bool, String> {
    let v = if view == 0 { resource } else { view };
    if wide {
        if matches!(resource, 15..=18) && matches!(v, 15..=18) {
            return Ok(v != 17);
        }
    } else if matches!(resource, 42 | 43) {
        return Ok(false);
    }
    Err(format!("a {}-bit image atomic on DXGI format {resource} (view format {view}) is not written yet", if wide { 64 } else { 32 }))
}

pub static ATOMIC64_VIEWS: AtomicU64 = AtomicU64::new(0);

fn atomic64_view(pc: &Pc, i: u32, number: u64, wanted: Option<u32>) -> Result<(), String> {
    let Some(m) = crate::descriptors::made(crate::descriptors::KIND_UAV, number) else { return Ok(()) };
    let Some(res) = m.resource.as_ref().filter(|_| !m.null) else { return Ok(()) };
    let rd = unsafe { res.GetDesc() };
    let mut v = m.uav.unwrap_or_else(|| {
        let mut v = D3D12_UNORDERED_ACCESS_VIEW_DESC { ViewDimension: D3D12_UAV_DIMENSION(m.dim as i32), ..Default::default() };
        match m.dim {
            3 => v.Anonymous.Texture1DArray.ArraySize = rd.DepthOrArraySize as u32,
            5 => v.Anonymous.Texture2DArray.ArraySize = rd.DepthOrArraySize as u32,
            8 => v.Anonymous.Texture3D.WSize = u32::MAX,
            _ => {}
        }
        v
    });
    if !matches!(m.dim, 2..=5 | 8) {
        return Err(format!("a 64-bit image atomic through a view of dimension {}", m.dim));
    }
    match wanted {
        Some(w) if w == m.dim => {}
        Some(5) if m.dim == 4 => {
            let t = unsafe { v.Anonymous.Texture2D };
            v.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
            v.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV { MipSlice: t.MipSlice, FirstArraySlice: 0, ArraySize: 1, PlaneSlice: t.PlaneSlice };
        }
        Some(_) => return Ok(()),
        None => {}
    }
    v.Format = DXGI_FORMAT_R32G32_UINT;
    let device = crate::device::device().ok_or("no device")?;
    unsafe { crate::device::state(device).pc.CreateUnorderedAccessView(res, None, Some(&v), pc.view_handle(i)) };
    ATOMIC64_VIEWS.fetch_add(1, Relaxed);
    note_binding(|| format!("UAV #{number} heap {i}: made again as R32G32_UINT for a 64-bit image atomic (resource format {})", rd.Format.0));
    Ok(())
}

pub static UAV_READS: AtomicU64 = AtomicU64::new(0);

fn bind_uav_as_srv(pc: &Pc, number: u64, wanted: Option<u32>) -> Result<u32, String> {
    use crate::descriptors::KIND_UAV;
    crate::descriptors::handle(KIND_UAV, number).ok_or("an image read through an unordered access descriptor with no PC view")?;
    let m = crate::descriptors::made(KIND_UAV, number).ok_or("an image read through an unordered access descriptor that was not made")?;
    let (Some(u), Some(res), false) = (m.uav, m.resource.as_ref(), m.null) else { return Err("an image read through a null unordered access descriptor".into()) };
    if wanted.is_some_and(|w| w != m.dim) {
        return Err(format!("an image read through an unordered access view of dimension {} as dimension {}", m.dim, wanted.unwrap_or(0)));
    }
    let (anonymous, format) = unsafe {
        let rd = res.GetDesc();
        let format = if u.Format == DXGI_FORMAT_UNKNOWN { rd.Format } else { u.Format };
        let a = match u.ViewDimension {
            D3D12_UAV_DIMENSION_TEXTURE1D => D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture1D: D3D12_TEX1D_SRV { MostDetailedMip: u.Anonymous.Texture1D.MipSlice, MipLevels: 1, ResourceMinLODClamp: 0.0 } },
            D3D12_UAV_DIMENSION_TEXTURE1DARRAY => {
                let t = u.Anonymous.Texture1DArray;
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture1DArray: D3D12_TEX1D_ARRAY_SRV { MostDetailedMip: t.MipSlice, MipLevels: 1, FirstArraySlice: t.FirstArraySlice, ArraySize: t.ArraySize, ResourceMinLODClamp: 0.0 } }
            }
            D3D12_UAV_DIMENSION_TEXTURE2D => {
                let t = u.Anonymous.Texture2D;
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: t.MipSlice, MipLevels: 1, PlaneSlice: t.PlaneSlice, ResourceMinLODClamp: 0.0 } }
            }
            D3D12_UAV_DIMENSION_TEXTURE2DARRAY => {
                let t = u.Anonymous.Texture2DArray;
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: t.MipSlice, MipLevels: 1, FirstArraySlice: t.FirstArraySlice, ArraySize: t.ArraySize, PlaneSlice: t.PlaneSlice, ResourceMinLODClamp: 0.0 } }
            }
            D3D12_UAV_DIMENSION_TEXTURE3D => {
                let t = u.Anonymous.Texture3D;
                let depth = (rd.DepthOrArraySize as u32 >> t.MipSlice).max(1);
                if t.FirstWSlice != 0 || (t.WSize != u32::MAX && t.WSize != depth) {
                    return Err(format!("an image read through an unordered access view of part of a 3D texture's depth (slices {}..+{})", t.FirstWSlice, t.WSize));
                }
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture3D: D3D12_TEX3D_SRV { MostDetailedMip: t.MipSlice, MipLevels: 1, ResourceMinLODClamp: 0.0 } }
            }
            d => return Err(format!("an image read through an unordered access view of dimension {} (a buffer or unknown)", d.0)),
        };
        (a, format)
    };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: format, ViewDimension: D3D12_SRV_DIMENSION(u.ViewDimension.0), Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: anonymous };
    let (i, h) = pc.view();
    let device = crate::device::device().ok_or("no device")?;
    unsafe { crate::device::state(device).pc.CreateShaderResourceView(res, Some(&desc), h) };
    UAV_READS.fetch_add(1, Relaxed);
    crate::probe::bound(res, false);
    note_binding(|| format!("SRV of UAV #{number} heap {i}: made (made dim {}, resource {:#x}, format {})", m.dim, windows::core::Interface::as_raw(res) as usize, format.0));
    Ok(i)
}

const ROOT_BUFFER_MAX: u64 = 1 << 20;
const ROOT_BUFFER_UNOWNED: u64 = 256 << 10;

fn resolve(pc: &Pc, r: &Resource, d: &DrawState, user_data: &[u32], t: &Translation, list: &crate::list::State) -> Result<(u32, u32), String> {
    let at = |offset: u32, index: &translate::Index| -> Result<u32, String> {
        match index {
            Some((src, mul)) => Ok(offset.wrapping_add(draw_word(d, user_data, t, *src, 0)?.wrapping_mul(*mul))),
            None => Ok(offset),
        }
    };
    let table_slot = |user: u8, offset: u32| table_slot(d, user, offset);
    if r.is_dynamic() {
        if matches!(r, Resource::TableTextureGather { .. }) {
            return Err("an explicit gather with a runtime-indexed view is not verified".into());
        }
        return mirror::resolve_dynamic(pc, r);
    }
    match r {
        Resource::TableWords { user, offset, index } => {
            let slot = table_slot(*user, at(*offset, index)?)?;
            let k = t.resources.iter().position(|x| x == r).ok_or("a descriptor's words not in the translation")?;
            mirror::resolve_words(pc, k, slot, t)
        }
        Resource::VertexBuffer { slot } => {
            let (va, size, stride) = *d.vertex_buffers.get(*slot as usize).ok_or("vertex buffer slot out of range")?;
            if va == 0 || size == 0 {
                return Err(format!("vertex buffer {slot} not set"));
            }
            UP_KIND[0].fetch_add(size as u64, Relaxed);
            let (i, rem) = pc.buffer_read(list, va, size as u64)?;
            Ok((i, with_rem(stride, rem)?))
        }
        Resource::TableBuffer { user, offset, index } | Resource::TableTyped { user, offset, index } => {
            let typed = matches!(r, Resource::TableTyped { .. });
            let slot = table_slot(*user, at(*offset, index)?)?;
            let (kind, number) = unsafe { crate::descriptors::read_record(slot) }.ok_or_else(|| format!("no descriptor record at {slot:#x} (table {user} + {offset})"))?;
            let (va, size) = match kind {
                crate::descriptors::KIND_CBV => crate::descriptors::cbv(number).map(|(v, s)| (v, s as u64)).ok_or("an unknown constant buffer view")?,
                crate::descriptors::KIND_SRV => match crate::descriptors::buffer_view(number) {
                    Some(v) => v,
                    None => {
                        let what = match (crate::descriptors::srv_resource(number), crate::descriptors::made(crate::descriptors::KIND_SRV, number)) {
                            (None, _) if null_views_on(t) => {
                                NULL_BUFFER_READS.fetch_add(1, Relaxed);
                                if crate::framenotes::on() {
                                    note_binding(|| format!("buffer (table {user} + {offset}): a NULL view, bound as a null raw view (reads zeros)"));
                                }
                                return Ok((pc.null_raw_view(false)?, if typed { 4 | 42 << 16 } else { 0 }));
                            }
                            (None, _) => "a null view".to_string(),
                            (Some(_), Some(m)) => format!("a view of dimension {}", m.dim),
                            (Some(r), None) => {
                                let d = unsafe { crate::resource::state(r as *mut Header) }.desc;
                                format!("a view not made yet of a resource of dimension {} format {}", d.dimension, d.format)
                            }
                        };
                        return Err(format!("a shader resource view that is not a buffer read as one ({what})"));
                    }
                },
                crate::descriptors::KIND_UAV => {
                    let r = crate::descriptors::uav_resource(number).ok_or("an unordered access view with no resource")? as *mut Header;
                    let (off, bytes) = crate::descriptors::uav_buffer_view(number).ok_or("an unordered access view that is not a buffer read as one")?;
                    (unsafe { crate::resource::state(r) }.va + off, bytes)
                }
                k => return Err(format!("a descriptor of kind {k} read as a buffer")),
            };
            if crate::framenotes::on() {
                let n = (size / 4).min(8) as usize;
                let mut words = [0u32; 8];
                if n > 0 && va != 0 && crate::gpupages::readable_until(va, n as u64 * 4) >= va + n as u64 * 4 {
                    unsafe { std::ptr::copy_nonoverlapping(va as *const u32, words.as_mut_ptr(), n) };
                    note_binding(|| format!("buffer (table {user} + {offset}): {size} bytes of the title's memory at {va:#x}, first words {:08x?}, as floats {:?}", &words[..n], words[..n].iter().map(|w| f32::from_bits(*w)).collect::<Vec<_>>()));
                    static AT: OnceLock<Vec<u64>> = OnceLock::new();
                    for &o in AT.get_or_init(|| std::env::var("BLACKBEBE_NOTE_WORD_AT").ok().map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect()).unwrap_or_default()) {
                        if o + 4 <= size && crate::gpupages::readable_until(va + o, 4) >= va + o + 4 {
                            let w = unsafe { ((va + o) as *const u32).read_unaligned() };
                            note_binding(|| format!("buffer (table {user} + {offset}) dword at byte {o}: {w:#010x} ({w} / {})", f32::from_bits(w)));
                        }
                    }
                } else {
                    note_binding(|| format!("buffer (table {user} + {offset}): {size} bytes at {va:#x}, not readable now"));
                }
            }
            let word = if typed {
                let (fmt, stride) = crate::descriptors::buffer_format(kind, number).ok_or("a typed buffer read through a view with no buffer format")?;
                if fmt == 39 {
                    let shape = match crate::descriptors::view_desc(kind, number) {
                        Some((_, Some(crate::descriptors::ViewDesc::Srv(v)))) => { let b = unsafe { v.Anonymous.Buffer }; format!("flags {:#x}, stride {}, first {}, {} elements", b.Flags.0, b.StructureByteStride, b.FirstElement, b.NumElements) }
                        _ => "an unordered access view".to_string(),
                    };
                    return Err(format!("a typed buffer read of DXGI format 39 (a raw view read by typed fetches: {shape}; the console's format word for a raw view is not known)"));
                }
                if !translate::typed_format_ok(fmt) {
                    return Err(format!("a typed buffer read of DXGI format {fmt} (not written yet)"));
                }
                if stride > 0xFFFF {
                    return Err(format!("a typed buffer read with an element stride of {stride} bytes"));
                }
                stride | fmt << 16
            } else {
                0
            };
            UP_KIND[1].fetch_add(size.max(16), Relaxed);
            if size >= 1 << 20 {
                let mut g = BIG_VIEWS.lock().unwrap();
                *g.get_or_insert_with(HashMap::new).entry((va, size)).or_insert(0) += 1;
            }
            let (i, rem) = pc.buffer_read(list, va, size.max(16))?;
            Ok((i, with_rem(word, rem)?))
        }
        Resource::TableTextureGather { user, offset, index } => {
            let slot = table_slot(*user, at(*offset, index)?)?;
            let (kind, number) = unsafe { crate::descriptors::read_record(slot) }.ok_or_else(|| format!("no explicit gather descriptor record at {slot:#x}"))?;
            if kind == crate::descriptors::KIND_SRV {
                if let Some(resource) = crate::descriptors::srv_resource(number) {
                    pc.fill_texture(resource, list);
                }
            }
            bind_gather_texture(pc, kind, number)
        }
        Resource::TableTexture { user, offset, index, d16, .. } => {
            let slot = table_slot(*user, at(*offset, index)?)?;
            let (kind, number) = unsafe { crate::descriptors::read_record(slot) }.ok_or_else(|| format!("no descriptor record at {slot:#x}"))?;
            if let Some(r) = crate::descriptors::srv_resource(number) {
                pc.fill_texture(r, list);
            }
            let i = bind_view(pc, kind, number, wanted_dim(r), false)?;
            if *d16 {
                d16_sample_view_ok(kind, number)?;
            }
            Ok((i, 0))
        }
        Resource::RootBuffer { user } => {
            let lo = user_data.get(*user as usize).copied().unwrap_or(0) as u64;
            let hi = user_data.get(*user as usize + 1).copied().unwrap_or(0) as u64 & 0xFFFF;
            let va = lo | hi << 32;
            if va == 0 {
                return Err(format!("root buffer at user dword {user} is null"));
            }
            let size = match crate::resource::buffer_containing(va) {
                Some((start, width)) => (start + width - va).min(ROOT_BUFFER_MAX),
                None => {
                    let mut n = 0;
                    while n < ROOT_BUFFER_UNOWNED && crate::gpupages::translate(va + n).is_some() {
                        n += crate::gpupages::PAGE - (va + n) % crate::gpupages::PAGE;
                    }
                    if n == 0 {
                        return Err(format!("the root address {va:#x} is neither in a buffer resource nor mapped"));
                    }
                    n.min(ROOT_BUFFER_UNOWNED)
                }
            };
            UP_KIND[2].fetch_add(size.max(16), Relaxed);
            let (i, rem) = pc.buffer_read(list, va, size.max(16))?;
            Ok((i, with_rem(0, rem)?))
        }
        Resource::RootRwBuffer { user } => {
            let lo = user_data.get(*user as usize).copied().unwrap_or(0) as u64;
            let hi = user_data.get(*user as usize + 1).copied().unwrap_or(0) as u64 & 0xFFFF;
            let va = lo | hi << 32;
            let owner = crate::resource::root_buffer_owner(va).map_err(|why| format!("a root address written ({va:#x}): {why}"))?
                .ok_or_else(|| format!("a root address written ({va:#x}) is in no registered buffer resource ({})", crate::resource::describe_address(va)))?;
            let (start, width) = (owner.start, owner.width);
            let capacity = width.checked_next_multiple_of(4).ok_or("root buffer size overflows raw-view alignment")?;
            view_range_at(va - start, start + width - va, capacity, translate::view_offsets_on())?;
            let pc_res = pc.gpu_own(owner.object, list)?;
            list.rec.lock().unwrap().barriers.retain(&pc_res);
            if unsafe { pc_res.GetDesc() }.Flags.0 & 0x4 == 0 {
                return Err("the buffer written through a root address has no unordered access on the PC".into());
            }
            UAVS.with(|u| u.borrow_mut().push(pc_res.clone()));
            let (i, rem) = pc.raw_view_of(&pc_res, va - start, start + width - va, true)?;
            Ok((i, with_rem(0, rem)?))
        }
        Resource::TableRwTyped { user, offset, index, stores } => {
            let (i, raw_word) = resolve(pc, &Resource::TableRwBuffer { user: *user, offset: *offset, index: *index }, d, user_data, t, list)?;
            let slot = table_slot(*user, at(*offset, index)?)?;
            let (kind, number) = unsafe { crate::descriptors::read_record(slot) }.ok_or_else(|| format!("no descriptor record at {slot:#x}"))?;
            let (fmt, stride) = crate::descriptors::buffer_format(kind, number).ok_or("a typed buffer write through a view with no buffer format")?;
            if !translate::typed_store_ok(fmt, *stores) || (*stores == 0 && !translate::typed_format_ok(fmt)) {
                return Err(format!("typed buffer stores {stores:#x} into DXGI format {fmt} are not written yet"));
            }
            if stride > 0xFFFF {
                return Err(format!("a typed buffer write with an element stride of {stride} bytes"));
            }
            Ok((i, stride | fmt << 16 | (raw_word & 0xFF00_0000)))
        }
        Resource::TableRwBuffer { user, offset, index } => {
            let slot = table_slot(*user, at(*offset, index)?)?;
            let (kind, number) = unsafe { crate::descriptors::read_record(slot) }.ok_or_else(|| format!("no descriptor record at {slot:#x}"))?;
            if kind != crate::descriptors::KIND_UAV {
                return Err(format!("a buffer written through a descriptor of kind {kind}"));
            }
            let Some(r) = crate::descriptors::uav_resource(number) else {
                if null_views_on(t) {
                    NULL_BUFFER_WRITES.fetch_add(1, Relaxed);
                    let stride = crate::descriptors::buffer_format(kind, number).map(|(_, s)| s).filter(|s| *s <= 0xFFFF).unwrap_or(0);
                    return Ok((pc.null_raw_view(true)?, stride));
                }
                return Err("a written buffer's view has no resource".into());
            };
            let r = r as *mut Header;
            let (off, bytes) = crate::descriptors::uav_buffer_view(number).ok_or("a written buffer's view is not a buffer view")?;
            let width = unsafe { crate::resource::state(r) }.desc.width;
            if off.saturating_add(bytes) > width {
                return Err(format!("a written buffer view of bytes {off}..{} past the end of its {width}-byte console buffer", off.saturating_add(bytes)));
            }
            view_range_at(off, bytes, width.next_multiple_of(4), translate::view_offsets_on())?;
            let pc_res = pc.gpu_own(r, list)?;
            if unsafe { pc_res.GetDesc() }.Flags.0 & 0x4 == 0 {
                return Err("the buffer written has no unordered access on the PC".into());
            }
            UAVS.with(|u| u.borrow_mut().push(pc_res.clone()));
            let stride = crate::descriptors::buffer_format(kind, number).map(|(_, s)| s).unwrap_or(0);
            if stride > 0xFFFF {
                return Err(format!("a written buffer view with an element stride of {stride} bytes"));
            }
            let (i, rem) = pc.raw_view_of(&pc_res, off, bytes, true)?;
            Ok((i, with_rem(stride, rem)?))
        }
        Resource::StaticSampler(s) => Ok((pc.static_sampler(*s, false), 0)),
        Resource::RootAccelStruct { user } => {
            let lo = user_data.get(*user as usize).copied().unwrap_or(0) as u64;
            let hi = user_data.get(*user as usize + 1).copied().unwrap_or(0) as u64 & 0xFFFF;
            let console = lo | hi << 32;
            let pc_va = crate::rt::pc_tlas(console).ok_or_else(|| format!("rt: TLAS {console:#x} not built on the PC{}", if crate::rt::pc_builds_on() { "" } else { " (BLACKBEBE_RT_PC is off)" }))?;
            let (i, h) = pc.view();
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV { Location: pc_va } },
            };
            let device = crate::device::device().ok_or("no device")?;
            unsafe { crate::device::state(device).pc.CreateShaderResourceView(None, Some(&desc), h) };
            Ok((i, 0))
        }
        Resource::TableAccelStruct { .. } => Err("a ray-tracing acceleration structure from a descriptor table is not written yet".into()),
        Resource::StaticSamplerCmp(s) => Ok((pc.static_sampler(*s, true), 0)),
        Resource::TableSampler { user, offset, index } | Resource::TableSamplerCmp { user, offset, index } => {
            let slot = table_slot(*user, at(*offset, index)?)?;
            let (kind, number) = unsafe { crate::descriptors::read_record(slot) }.ok_or_else(|| format!("no sampler record at {slot:#x}"))?;
            if kind != crate::descriptors::KIND_SAMPLER {
                return Err(format!("a sampler table slot holds a descriptor of kind {kind}"));
            }
            pc.table_sampler(number)
        }
        Resource::TableImageAtomic { user, offset, index, dim, wide } => {
            let slot = table_slot(*user, at(*offset, index)?)?;
            let (kind, number) = unsafe { crate::descriptors::read_record(slot) }.ok_or_else(|| format!("no descriptor record at {slot:#x}"))?;
            let mut remake = false;
            if kind == crate::descriptors::KIND_UAV {
                if let Some(r) = crate::descriptors::uav_resource(number) {
                    let f = unsafe { crate::resource::state(r as *mut Header) }.desc.format;
                    let vf = match crate::descriptors::view_desc(kind, number) {
                        Some((_, Some(crate::descriptors::ViewDesc::Uav(v)))) => v.Format.0 as u32,
                        _ => 0,
                    };
                    remake = atomic_view(f, vf, *wide)?;
                    if *wide {
                        let pc_res = unsafe { crate::resource::pc_resource(r as *mut Header) }.ok_or("a 64-bit image atomic's image has no PC resource")?;
                        if !crate::resource::r32g32_uint_view_ok(&pc_res) {
                            return Err(format!("a 64-bit image atomic on a PC texture of format {} not made castable to R32G32_UINT", unsafe { pc_res.GetDesc() }.Format.0));
                        }
                    }
                }
            }
            let i = resolve(pc, &Resource::TableImage { user: *user, offset: *offset, dim: *dim, uav: true, index: *index, d16: false }, d, user_data, t, list)?.0;
            if remake {
                atomic64_view(pc, i, number, wanted_dim(&Resource::TableImage { user: *user, offset: *offset, dim: *dim, uav: true, index: *index, d16: false }))?;
            }
            Ok((i, 0))
        }
        Resource::TableImage { user, offset, uav, index, d16, .. } => {
            let slot = table_slot(*user, at(*offset, index)?)?;
            let (kind, number) = unsafe { crate::descriptors::read_record(slot) }.ok_or_else(|| format!("no descriptor record at {slot:#x}"))?;
            let want = if *uav { crate::descriptors::KIND_UAV } else { crate::descriptors::KIND_SRV };
            if !*uav && kind == crate::descriptors::KIND_UAV {
                let i = bind_uav_as_srv(pc, number, wanted_dim(r))?;
                if *d16 {
                    d16_view_ok(kind, number)?;
                }
                return Ok((i, 0));
            }
            if kind != want {
                return Err(format!("an image used as {} holds a descriptor of kind {kind}", if *uav { "unordered access" } else { "a shader resource" }));
            }
            let mut d16_mode = 0u32;
            if *uav {
                if let Some(r) = crate::descriptors::uav_resource(number) {
                    pc.note_gpu_write(r);
                    if let Some(pc_res) = unsafe { crate::resource::pc_resource(r as *mut Header) } {
                        let (pcf, d1) = unsafe { (pc_res.GetDesc(), crate::resource::state(r as *mut Header).desc) };
                        if pcf.Flags.0 & 0x4 == 0 {
                            let view_format = match crate::descriptors::view_desc(kind, number) {
                                Some((_, Some(crate::descriptors::ViewDesc::Uav(v)))) => v.Format.0.to_string(),
                                _ => "none given".to_string(),
                            };
                            return Err(format!("the image written has no unordered access on the PC (console flags {:#x}, format {}, {}x{}x{}; PC format {}; view format {view_format})", d1.flags, d1.format, d1.width, d1.height, d1.depth_or_array_size, pcf.Format.0));
                        }
                        if *d16 && dxgi_integer(d1.format) {
                            d16_mode = if dxgi_signed_integer(d1.format) { 2 } else { 1 };
                        }
                        UAVS.with(|u| u.borrow_mut().push(pc_res));
                    }
                }
            } else if let Some(r) = crate::descriptors::srv_resource(number) {
                pc.fill_texture(r, list);
            }
            let i = bind_view(pc, kind, number, wanted_dim(r), *uav)?;
            if *d16 && !*uav {
                d16_view_ok(kind, number)?;
            }
            Ok((i, d16_mode))
        }
    }
}

fn d16_view_ok(kind: u32, number: u64) -> Result<(), String> {
    let f16 = |f: u32| {
        matches!(
            f,
            2 | 6 | 10 | 11 | 13 | 16 | 24 | 26 | 28 | 29 | 31 | 34 | 35 | 37 | 41 | 49 | 51 | 54 | 56 | 58 | 61 | 63 | 71 | 72 | 74 | 75 | 77 | 78 | 80 | 81 | 83 | 84 | 87 | 88 | 91 | 95 | 96 | 98 | 99
        )
    };
    let made = crate::descriptors::made(kind, number).ok_or("a D16 image load's view is not made")?;
    if made.null {
        return Err("a D16 image load from a null view is not written yet".into());
    }
    let pc_format = made.srv.map(|v| v.Format.0 as u32).filter(|f| *f != 0).or_else(|| made.resource.as_ref().map(|r| unsafe { r.GetDesc() }.Format.0 as u32));
    let title_format = match crate::descriptors::view_desc(kind, number) {
        Some((_, Some(crate::descriptors::ViewDesc::Srv(v)))) if v.Format.0 != 0 => Some(v.Format.0 as u32),
        Some((res, _)) if res != 0 => crate::resource::with_live(res, |s| s.desc.format),
        _ => None,
    };
    match (title_format, pc_format) {
        (Some(a), Some(b)) if f16(a) && f16(b) => Ok(()),
        (a, b) => Err(format!("a 16-bit image load (D16) from DXGI format {a:?} (PC view {b:?}) is not written yet: only float and normalized formats")),
    }
}

fn d16_sample_view_ok(kind: u32, number: u64) -> Result<(), String> {
    let Some(made) = crate::descriptors::made(kind, number) else { return Err("a D16 image sample's view is not made".into()) };
    if made.null {
        return Ok(());
    }
    let pc_format = made.srv.map(|v| v.Format.0 as u32).filter(|f| *f != 0).or_else(|| made.resource.as_ref().map(|r| unsafe { r.GetDesc() }.Format.0 as u32));
    let title_format = match crate::descriptors::view_desc(kind, number) {
        Some((_, Some(crate::descriptors::ViewDesc::Srv(v)))) if v.Format.0 != 0 => Some(v.Format.0 as u32),
        Some((res, _)) if res != 0 => crate::resource::with_live(res, |s| s.desc.format),
        _ => None,
    };
    match (title_format, pc_format) {
        (Some(a), Some(b)) if !dxgi_integer(a) && !dxgi_integer(b) => Ok(()),
        (a, b) => Err(format!("a 16-bit image sample (D16) of DXGI format {a:?} (PC view {b:?}): an integer or unknown format is not written yet")),
    }
}

thread_local! {
    static UAVS: std::cell::RefCell<Vec<ID3D12Resource>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn user_data(d: &DrawState) -> Vec<u32> {
    if d.root_signature == 0 {
        return Vec::new();
    }
    let rs = unsafe { crate::rootsig::state(d.root_signature as *const Header) };
    let parsed = layout_of(rs);
    let mut out = Vec::new();
    for (k, &(t, n, first)) in parsed.layout.iter().enumerate() {
        if out.len() < (first + n) as usize {
            out.resize((first + n) as usize, 0);
        }
        let a = d.root.get(k).cloned().unwrap_or_default();
        match (t, a) {
            (0, RootArg::Table(h)) => out[first as usize] = h as u32,
            (1, RootArg::Constants(v)) => {
                for (j, x) in v.iter().take(n as usize).enumerate() {
                    out[first as usize + j] = *x;
                }
            }
            (_, RootArg::Address(va)) if n == 2 => {
                out[first as usize] = va as u32;
                out[first as usize + 1] = (va >> 32) as u32;
            }
            _ => {}
        }
    }
    let (views, samplers) = parsed.heaps;
    for (slot, base) in [(views, d.view_heap), (samplers, d.sampler_heap)] {
        if let Some(k) = slot {
            if out.len() <= k as usize {
                out.resize(k as usize + 1, 0);
            }
            out[k as usize] = base as u32;
        }
    }
    out
}

pub fn draw(list: *mut Header, indexed: bool, count: u32, instances: u32, start: u32, base_vertex: i32, start_instance: u32) {
    let _t = crate::timing::timed(crate::timing::DRAW);
    launch(list, Launch::Draw { indexed, count, instances, start, base_vertex, start_instance });
}

#[derive(Clone, Copy)]
enum Launch {
    Draw { indexed: bool, count: u32, instances: u32, start: u32, base_vertex: i32, start_instance: u32 },
    Mesh { groups: u32 },
    Indirect(IndirectCall),
}

struct PatchRing {
    res: ID3D12Resource,
    at: AtomicU64,
}

unsafe impl Send for PatchRing {}
unsafe impl Sync for PatchRing {}

const PATCH_RING: u64 = 128 << 20;

fn patch_ring() -> Option<&'static PatchRing> {
    static P: OnceLock<Option<PatchRing>> = OnceLock::new();
    P.get_or_init(|| {
        let device = crate::device::device()?;
        unsafe {
            let dev = &crate::device::state(device).pc;
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: PATCH_RING, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
            let mut r: Option<ID3D12Resource> = None;
            if let Err(e) = dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r) {
                crate::warn(format_args!("the indirect draws' constants buffer ({} MB) was refused: {e}", PATCH_RING >> 20));
                return None;
            }
            Some(PatchRing { res: r?, at: AtomicU64::new(0) })
        }
    })
    .as_ref()
}

impl PatchRing {
    fn alloc(&self, len: u64) -> u64 {
        let len = len.next_multiple_of(256);
        loop {
            let cur = self.at.load(Relaxed);
            let mut at = cur.next_multiple_of(256);
            if at % PATCH_RING + len > PATCH_RING {
                at = (at / PATCH_RING + 1) * PATCH_RING;
            }
            if self.at.compare_exchange(cur, at + len, Relaxed, Relaxed).is_ok() {
                return at % PATCH_RING;
            }
        }
    }
}

fn constants_layout(t: &Translation) -> (u64, u64) {
    let (rr, ur) = t.table_rows();
    let (res_n, user_n) = (rr as u64 * 4, ur as u64 * 4);
    let total = 2 * res_n + user_n + 4 + if t.dynamic() { 8 } else { 0 };
    (total * 4, (2 * res_n + user_n) * 4)
}

pub fn draw_start_pair(kind: crate::signature::IndirectKind) -> Option<u64> {
    match kind {
        crate::signature::IndirectKind::Draw => Some(8),
        crate::signature::IndirectKind::DrawIndexed => Some(12),
        _ => None,
    }
}

pub const INDIRECT_WORK_MAX: u64 = 1 << 26;

pub fn check_indirect_args(kind: crate::signature::IndirectKind, w: &mut [u32]) -> Option<String> {
    use crate::signature::IndirectKind as K;
    let why = match kind {
        K::Dispatch => return None,
        K::Draw | K::DrawIndexed => {
            let work = w[0] as u64 * w[1] as u64;
            if work <= INDIRECT_WORK_MAX {
                return None;
            }
            let what = if kind == K::Draw { "vertices" } else { "indices" };
            format!("{} {what} x {} instances = {work} invocations (over {INDIRECT_WORK_MAX})", w[0], w[1])
        }
        K::Mesh => {
            if w[0] <= 65_535 && w[1] == 1 && w[2] == 1 || w[0] == 0 || w[1] == 0 || w[2] == 0 {
                return None;
            }
            format!("mesh groups {} x {} x {} (the PC launches at most 65,535 per dimension; Xbox Y and Z are 1)", w[0], w[1], w[2])
        }
    };
    w[0] = 0;
    Some(why)
}

pub static INDIRECT_ARGS_REFUSED: AtomicU64 = AtomicU64::new(0);

fn check_ring_args(pc: &Pc, plan: &IndirectPlan, kind: crate::signature::IndirectKind, stride: u32) -> String {
    if plan.args.resource.as_raw() != pc.ring.as_raw() {
        return String::new();
    }
    let n = (kind.arg_bytes() / 4) as usize;
    let mut first = Vec::new();
    let mut refused = Vec::new();
    for k in 0..plan.max as u64 {
        let at = pc.ring_cpu as u64 + plan.args.offset + k * stride as u64;
        let w = unsafe { std::slice::from_raw_parts_mut(at as *mut u32, n) };
        if k == 0 {
            first = w.to_vec();
        }
        if let Some(why) = check_indirect_args(kind, w) {
            INDIRECT_ARGS_REFUSED.fetch_add(1, Relaxed);
            static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
            let key: String = why.chars().filter(|c| !c.is_ascii_digit()).collect();
            let mut said = SAID.lock().unwrap();
            if said.len() < 16 && !said.contains(&key) {
                said.push(key);
                crate::warn(format_args!("an indirect {kind:?} command from title memory at {:#x} is not drawn: {why}", plan.args.va + k * stride as u64));
            }
            refused.push(format!("command {k}: {why}"));
        }
    }
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    if LOGGED.fetch_add(1, Relaxed) < 24 {
        crate::warn(format_args!("indirect {kind:?} arguments from title memory at {:#x}: first command {first:?}, {} commands, {} refused", plan.args.va, plan.max, refused.len()));
    }
    let refused = if refused.is_empty() { String::new() } else { format!(" (not drawn: {})", refused.join("; ")) };
    format!("first command {first:?}{refused}")
}

pub unsafe fn record_constants_patch(l: &ID3D12GraphicsCommandList, patch: &ID3D12Resource, ring: &ID3D12Resource, blocks: &[(u64, u64, u64, u64)], args: &IndirectSource, pair: u64) {
    unsafe {
        l.ResourceBarrier(&[crate::present::barrier(patch, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
        for (from, at, bytes, bv) in blocks {
            l.CopyBufferRegion(patch, *at, ring, *from, *bytes);
            crate::sched::piece_other(windows::core::Interface::as_raw(l) as usize, "indirect-draw constants patch copy (bytes)", *bytes);
            l.CopyBufferRegion(patch, *at + *bv, &args.resource, args.offset + pair, 8);
        }
        l.ResourceBarrier(&[crate::present::barrier(patch, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER)]);
    }
}

thread_local! {
    static INDIRECT_WHY: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub const INDIRECT_DRAW_READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT.0 | D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

const MESH_GROUPS_MAX: u32 = 65_535;

const MESH_ROOT_PARAMETER: u32 = 2;

pub fn dispatch_mesh(list: *mut Header, x: u32, y: u32, z: u32, flags: u64, payload: u64) {
    let why = if flags != 0 {
        Some("an amplification shader launch (DispatchMeshX flags 1) is not written yet")
    } else if y != 1 || z != 1 {
        Some("a DispatchMesh with Y or Z thread group counts other than 1 (not valid on Xbox) is not written yet")
    } else {
        None
    };
    if let Some(why) = why {
        NOT_DRAWN.fetch_add(1, Relaxed);
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Relaxed) < 4 {
            crate::warn(format_args!("a mesh dispatch is not drawn: {why}"));
        }
        return;
    }
    if payload != 0 {
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Relaxed) < 2 {
            crate::warn(format_args!("DispatchMeshX payload {payload:#x} not passed (the title's mesh shaders read none)"));
        }
    }
    if x > 0 {
        launch(list, Launch::Mesh { groups: x });
    }
}

fn launch(list: *mut Header, launch: Launch) {
    let indirect = if let Launch::Indirect(c) = launch { Some(c) } else { None };
    let (indexed, count, instances, start, base_vertex, start_instance) = match launch {
        Launch::Draw { indexed, count, instances, start, base_vertex, start_instance } => (indexed, count, instances, start, base_vertex, start_instance),
        Launch::Mesh { groups } => (false, groups, 1, 0, 0, 0),
        Launch::Indirect(c) => (c.kind == crate::signature::IndirectKind::DrawIndexed, 0, 0, 0, 0, 0),
    };
    let mesh = matches!(launch, Launch::Mesh { .. }) || indirect.is_some_and(|c| c.kind == crate::signature::IndirectKind::Mesh);
    let kind = match (indirect.is_some(), mesh) {
        (false, false) => "draw",
        (false, true) => "mesh draw",
        (true, false) => "indirect draw",
        (true, true) => "indirect mesh draw",
    };
    let s = unsafe { crate::list::state(list) };
    let (pso, d) = {
        let r = s.rec.lock().unwrap();
        (r.pso, r.draw.clone())
    };
    if !mesh && indirect.is_none() && crate::framenotes::on() {
        let (va, size, stride) = d.vertex_buffers[0];
        let mut first = String::new();
        if !indexed && count <= 6 && va != 0 && stride >= 8 && size as u64 >= (start as u64 + count as u64) * stride as u64 {
            for k in 0..count.min(4) as u64 {
                let at = va + (start as u64 + k) * stride as u64;
                if crate::gpupages::readable_until(at, 8) >= at + 8 {
                    let p = unsafe { std::slice::from_raw_parts(at as *const f32, 2) };
                    first += &format!(" ({}, {})", p[0], p[1]);
                }
            }
        }
        crate::framenotes::note(format!("draw-state pipeline {pso:#x}: topology {} {} count {count} instances {instances} start {start} base {base_vertex}; first vertices' first two floats:{first}", d.topology, if indexed { "indexed" } else { "plain" }));
    }
    static LOGGED: AtomicU32 = AtomicU32::new(0);
    if !mesh && indirect.is_none() && LOGGED.fetch_add(1, Relaxed) < 12 {
        crate::warn(format_args!(
            "draw: {} count {count} instances {instances} start {start} base {base_vertex} topology {} vb0 {:?} ib {:?} rtvs {:?}",
            if indexed { "indexed" } else { "plain" }, d.topology, d.vertex_buffers[0], d.index_buffer, d.rtvs
        ));
        let (va, size, stride) = d.vertex_buffers[0];
        if d.topology == 17 && va != 0 && stride >= 12 && size >= 3 * stride {
            let at = va + start as u64 * stride as u64;
            let mut corners = Vec::new();
            for k in 0..3u64 {
                if let Some(cpu) = crate::gpupages::translate(at + k * stride as u64) {
                    let p = unsafe { std::slice::from_raw_parts(cpu as *const f32, 3) };
                    corners.push(format!("({}, {}, {})", p[0], p[1], p[2]));
                }
            }
            crate::warn(format_args!("rect list vertices: {}", corners.join(" ")));
        }
    }
    let mut translation_error = None;
    let ok = (|| -> Result<(), &'static str> {
        if pso == 0 {
            return Err("no pipeline set");
        }
        if d.root_signature == 0 {
            return Err("no root signature set");
        }
        let p = pipeline(pso).map_err(|error| {
            translation_error = Some(error);
            "the pipeline is not translated"
        })?;
        if p.mesh != mesh {
            return Err(if p.mesh { "a mesh pipeline used by a draw call" } else { "DispatchMesh with a VS + PS pipeline" });
        }
        if !mesh {
            if let Some(e) = unwritten_topology(d.topology) {
                return Err(e);
            }
            if let Some(m) = topology_mismatch(p.topology_type, d.topology) {
                crate::framenotes::note(format!("draw-type pipeline {pso:#x}: {m}"));
                static SAID: AtomicU32 = AtomicU32::new(0);
                if SAID.fetch_add(1, Relaxed) < 8 {
                    crate::warn(format_args!("{m} (pipeline {pso:#x}; drawn as the list says)"));
                }
            }
        }
        let pc = pc().ok_or("the PC heaps or ring could not be made")?;
        let targets: Vec<u32> = d.rtvs.iter().map(|n| crate::descriptors::rtv_format(*n).unwrap_or(28)).collect();
        let depth = d.dsv.and_then(|n| Some((crate::descriptors::handle(crate::descriptors::KIND_DSV, n)?, crate::descriptors::view_resource(crate::descriptors::KIND_DSV, n)?, crate::descriptors::dsv_format(n)?)));
        if d.dsv.is_some() && depth.is_none() && p.depth.is_some() {
            return Err("a depth stencil view has no PC resource");
        }
        let dsv_format = if p.depth.is_some() { depth.as_ref().map(|x| x.2).unwrap_or(0) } else { 0 };
        if mesh && crate::framenotes::on() {
            if let Some(shaders) = mesh_shaders(unsafe { crate::pso::state(pso as *const Header) }) {
                let recipe = Recipe { shaders, variant: Some(Variant { topology: d.topology, dsv: dsv_format, rtvs: targets.clone() }) };
                crate::framenotes::note(format!("mesh variant {recipe}"));
            }
        }
        let bounds = d.depth_bounds.unwrap_or([0.0, 1.0]);
        let depth_bounds = match p.depth_bounds {
            DepthBounds::Disabled => false,
            DepthBounds::Enabled => dsv_format != 0,
            DepthBounds::Xbox => dsv_format != 0 && (bounds != [0.0, 1.0] || host_depth_bounds()),
        };
        if depth_bounds && !host_depth_bounds() {
            return Err("the PC cannot test the requested depth bounds");
        }
        let pc_pso = pc_ready(pso, &p, &targets, d.topology, dsv_format, depth_bounds)?;
        let user = user_data(&d);
        let bv = if indexed { base_vertex as u32 } else { start };
        let vs_c = constants(pc, &p.vs, &d, &user, bv, start_instance, s).ok_or("a vertex shader resource could not be resolved")?;
        let ps_c = constants(pc, &p.ps, &d, &user, bv, start_instance, s).ok_or("a pixel shader resource could not be resolved")?;
        let mut parts: Vec<(u64, u32)> = Vec::new();
        if mesh && indirect.is_some() {
            parts.push((vs_c, 0));
        } else if mesh {
            let mut first = 0;
            while first < count {
                let c = if first == 0 { vs_c } else { constants(pc, &p.vs, &d, &user, first, 0, s).ok_or("a mesh shader resource could not be resolved")? };
                parts.push((c, (count - first).min(MESH_GROUPS_MAX)));
                first += MESH_GROUPS_MAX;
            }
        }
        let plan = match &indirect {
            None => None,
            Some(call) => Some(indirect_plan(pc, s, call).map_err(|e| {
                INDIRECT_WHY.with(|w| *w.borrow_mut() = e);
                "the indirect arguments could not be placed"
            })?),
        };
        let checked = match (&plan, &indirect) {
            (Some(plan), Some(call)) => check_ring_args(pc, plan, call.kind, call.stride),
            _ => String::new(),
        };
        let patch = match (&plan, indirect.and_then(|c| draw_start_pair(c.kind))) {
            (Some(plan), Some(pair)) => {
                if plan.max != 1 {
                    return Err("an indirect draw of more than one command is not written yet (each command needs its own draw constants)");
                }
                let ring = patch_ring().ok_or("no buffer for indirect draw constants")?;
                let ((vs_bytes, vs_bv), (ps_bytes, ps_bv)) = (constants_layout(&p.vs), constants_layout(&p.ps));
                let (vs_at, ps_at) = (ring.alloc(vs_bytes), ring.alloc(ps_bytes));
                Some((ring, pair, [(vs_c, vs_at, vs_bytes, vs_bv), (ps_c, ps_at, ps_bytes, ps_bv)]))
            }
            _ => None,
        };
        let rt: Vec<(D3D12_CPU_DESCRIPTOR_HANDLE, ID3D12Resource)> = d
            .rtvs
            .iter()
            .filter_map(|n| Some((crate::descriptors::handle(crate::descriptors::KIND_RTV, *n)?, crate::descriptors::view_resource(crate::descriptors::KIND_RTV, *n)?)))
            .collect();
        let ib = if indexed {
            let (va, size, format) = d.index_buffer.ok_or("an indexed draw without an index buffer")?;
            let gpu = crate::resource::buffer_object_containing(va).filter(|(r, _, _)| is_gpu_written(*r)).and_then(|(r, start, _)| {
                unsafe { crate::resource::pc_resource(r) }.map(|p| unsafe { p.GetGPUVirtualAddress() } + (va - start))
            });
            let location = match gpu {
                Some(a) => a,
                None => {
                    UP_KIND[3].fetch_add(size as u64, Relaxed);
                    pc.ring_va + pc.upload_for(s, va, size as u64).ok_or("the index buffer is too big for the ring")?
                }
            };
            Some(D3D12_INDEX_BUFFER_VIEW { BufferLocation: location, SizeInBytes: size, Format: DXGI_FORMAT(format as i32) })
        } else {
            None
        };
        if rt.len() != d.rtvs.len() {
            return Err("a render target view has no PC resource");
        }
        if std::env::var_os("BLACKBEBE_TRACE_PRESENTS").is_some() {
            static N: AtomicU32 = AtomicU32::new(0);
            if N.fetch_add(1, Relaxed) < 120 {
                let names: Vec<String> = rt.iter().map(|(_, r)| format!("{:p}", r.as_raw())).collect();
                crate::warn(format_args!("draw into PC {names:?} (rtv records {:?})", d.rtvs));
            }
        }
        crate::list::with_current(s, |l| {
            unsafe {
                l.SetDescriptorHeaps(&[Some(pc.views.clone()), Some(pc.samplers.clone())]);
                l.SetGraphicsRootSignature(&pc.root);
                l.SetPipelineState(&pc_pso);
                if depth_bounds {
                    l.cast::<ID3D12GraphicsCommandList1>().map_err(|_| "the PC list cannot set depth bounds")?.OMSetDepthBounds(bounds[0], bounds[1]);
                }
                let (ito, iback) = plan.as_ref().map(|p| p.transitions(INDIRECT_DRAW_READ)).unwrap_or_default();
                if !ito.is_empty() {
                    l.ResourceBarrier(&ito);
                }
                let (vs_c, ps_c) = match (&patch, &plan) {
                    (Some((ring, pair, blocks)), Some(plan)) => {
                        let blocks = blocks.map(|(c, at, bytes, bv)| (c - pc.ring_va, at, bytes, bv));
                        record_constants_patch(l, &ring.res, &pc.ring, &blocks, &plan.args, *pair);
                        let va = ring.res.GetGPUVirtualAddress();
                        (va + blocks[0].1, va + blocks[1].1)
                    }
                    _ => (vs_c, ps_c),
                };
                l.SetGraphicsRootConstantBufferView(0, vs_c);
                l.SetGraphicsRootConstantBufferView(1, ps_c);
                if !mesh {
                    l.IASetPrimitiveTopology(if d.topology == RECT_LIST { D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST } else { D3D_PRIMITIVE_TOPOLOGY(d.topology as i32) });
                }
                if !d.viewports.is_empty() {
                    l.RSSetViewports(&d.viewports);
                }
                if !d.scissors.is_empty() {
                    l.RSSetScissorRects(&d.scissors);
                }
                let handles: Vec<D3D12_CPU_DESCRIPTOR_HANDLE> = rt.iter().map(|(h, _)| *h).collect();
                let ds = depth.as_ref().filter(|_| dsv_format != 0);
                let ds_state = match p.depth {
                    Some(x) if x.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ALL || (x.StencilEnable.as_bool() && x.StencilWriteMask != 0) => D3D12_RESOURCE_STATE_DEPTH_WRITE,
                    _ => D3D12_RESOURCE_STATE_DEPTH_READ,
                };
                let dsv_handle = ds.map(|x| x.0);
                l.OMSetRenderTargets(handles.len() as u32, if handles.is_empty() { None } else { Some(handles.as_ptr()) }, false, dsv_handle.as_ref().map(|h| h as *const _));
                if ds.is_some() {
                    l.OMSetStencilRef(d.stencil_ref);
                }
                if let Some(f) = d.blend_factor {
                    l.OMSetBlendFactor(Some(&f));
                }
                let mut to: Vec<D3D12_RESOURCE_BARRIER> = rt.iter().map(|(_, r)| crate::present::barrier(r, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET)).collect();
                let mut back: Vec<D3D12_RESOURCE_BARRIER> = rt.iter().map(|(_, r)| crate::present::barrier(r, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COMMON)).collect();
                if let Some((_, r, _)) = ds {
                    to.push(crate::present::barrier(r, D3D12_RESOURCE_STATE_COMMON, ds_state));
                    back.push(crate::present::barrier(r, ds_state, D3D12_RESOURCE_STATE_COMMON));
                }
                if let Some((ring, _, _)) = &patch {
                    back.push(crate::present::barrier(&ring.res, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER, D3D12_RESOURCE_STATE_COMMON));
                }
                back.extend(iback);
                if !to.is_empty() {
                    l.ResourceBarrier(&to);
                }
                let described = plan.as_ref().map(|p| format!("{}{}{checked}; ", p.describe(), if checked.is_empty() { "" } else { ", " })).unwrap_or_default();
                match ib {
                    Some(v) => {
                        l.IASetIndexBuffer(Some(&v));
                        match &plan {
                            Some(plan) => plan.call(l),
                            None => l.DrawIndexedInstanced(count, instances, start, base_vertex, start_instance),
                        }
                    }
                    None if mesh => match l.cast::<ID3D12GraphicsCommandList6>() {
                        Ok(l6) => {
                            let notes = format!("{described}{}", take_bind_notes());
                            shown_draw_note(&d, pso, &notes);
                            capture_note(kind, pso, &d, &notes);
                            for (c, n) in &parts {
                                l6.SetGraphicsRootConstantBufferView(MESH_ROOT_PARAMETER, *c);
                                match &plan {
                                    Some(plan) => plan.call(l),
                                    None => l6.DispatchMesh(*n, 1, 1),
                                }
                                crate::diagnose::piece_record(windows::core::Interface::as_raw(l) as usize, false, pso, notes.clone());
                            }
                        }
                        Err(e) => crate::warn(format_args!("the PC list has no ID3D12GraphicsCommandList6 (DispatchMesh): {e}")),
                    },
                    None => match &plan {
                        Some(plan) => plan.call(l),
                        None => l.DrawInstanced(count, instances, 0, start_instance),
                    },
                }
                if !mesh {
                    let notes = format!("{described}{}", take_bind_notes());
                    shown_draw_note(&d, pso, &notes);
                    capture_note(kind, pso, &d, &notes);
                    crate::diagnose::piece_record(windows::core::Interface::as_raw(l) as usize, false, pso, notes);
                }
                if !back.is_empty() {
                    l.ResourceBarrier(&back);
                }
            }
            Ok(())
        })
        .ok_or("the list has no PC piece recording")?
    })();
    match ok {
        Ok(()) => {
            DRAWN.fetch_add(1, Relaxed);
            if indirect.is_some() {
                INDIRECT_DRAWN.fetch_add(1, Relaxed);
            }
        }
        Err(why) => {
            NOT_DRAWN.fetch_add(1, Relaxed);
            let detail = if let Some(error) = translation_error {
                error
            } else if why == "the indirect arguments could not be placed" {
                format!("{why}: {}", INDIRECT_WHY.with(|w| w.borrow().clone()))
            } else {
                why.to_string()
            };
            note_skip(&detail);
            let unbound = if why.ends_with("could not be resolved") { LAST_BIND_FAILURE.with(|l| l.borrow().clone()) } else { String::new() };
            note_skipped(kind, pso, &d, &format!("{detail} {unbound}"));
            if d.rtvs.iter().any(|n| crate::descriptors::view_resource_if_made(crate::descriptors::KIND_RTV, *n).is_some_and(|r| crate::present::is_shown(&r))) {
                let key = if !unbound.is_empty() { format!("{why}: {unbound}") }
                    else if detail != why { format!("{why}: {detail}") }
                    else { why.to_string() };
                static SHOWN_SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
                let mut said = SHOWN_SAID.lock().unwrap();
                if said.len() < 40 && !said.contains(&key) {
                    said.push(key.clone());
                    crate::warn(format_args!("a draw into the shown buffer is not drawn (pipeline {pso:#x}, {} render targets, topology {}): {key}", d.rtvs.len(), d.topology));
                }
            }
            static SAID: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
            let mut said = SAID.lock().unwrap();
            if !said.contains(&why) {
                said.push(why);
                crate::warn(format_args!("a draw is not drawn: {why}"));
            }
        }
    }
}

fn shown_draw_note(d: &DrawState, pso: usize, notes: &str) {
    let Ok(spec) = std::env::var("BLACKBEBE_CAPTURE_AT") else { return };
    let frame = crate::present::PRESENTS.load(Relaxed) + 1;
    let (from, to) = match spec.split_once('-') {
        Some((a, b)) => (a.parse().unwrap_or(0u64), b.parse().unwrap_or(0u64)),
        None => (spec.parse().unwrap_or(0u64), spec.parse().unwrap_or(0u64)),
    };
    let step: u64 = std::env::var("BLACKBEBE_CAPTURE_STEP").ok().and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
    if frame < from || frame > to || (frame - from) % step != 0 {
        return;
    }
    if d.rtvs.iter().any(|n| crate::descriptors::view_resource_if_made(crate::descriptors::KIND_RTV, *n).is_some_and(|r| crate::present::is_shown(&r))) {
        crate::warn(format_args!("frame {frame}: a draw into the shown buffer, pipeline {pso:#x}, {} targets: {notes}", d.rtvs.len()));
    }
}

fn capture_frame() -> Option<u64> {
    let spec = std::env::var("BLACKBEBE_CAPTURE_AT").ok()?;
    let frame = crate::present::PRESENTS.load(Relaxed) + 1;
    let (from, to) = match spec.split_once('-') {
        Some((a, b)) => (a.parse().unwrap_or(0u64), b.parse().unwrap_or(0u64)),
        None => (spec.parse().unwrap_or(0u64), spec.parse().unwrap_or(0u64)),
    };
    let step: u64 = std::env::var("BLACKBEBE_CAPTURE_STEP").ok().and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
    (frame >= from && frame <= to && (frame - from) % step == 0).then_some(frame)
}

fn capture_note(kind: &str, pso: usize, d: &DrawState, notes: &str) {
    if crate::framenotes::on() {
        crate::framenotes::note(format!("{kind} pipeline {pso:#x} {}: {notes}", note_targets(kind, d)));
        let rtvs = d.rtvs.iter().filter_map(|n| crate::descriptors::view_resource_if_made(crate::descriptors::KIND_RTV, *n));
        let dsv = d.dsv.and_then(|n| crate::descriptors::view_resource_if_made(crate::descriptors::KIND_DSV, n));
        crate::probe::made(if kind.ends_with("dispatch") { None } else { Some(rtvs.chain(dsv)) }.into_iter().flatten());
    }
    let Some(frame) = capture_frame() else { return };
    let targets: Vec<String> = d.rtvs.iter().filter_map(|n| crate::descriptors::view_resource_if_made(crate::descriptors::KIND_RTV, *n)).map(|r| format!("{:#x}", windows::core::Interface::as_raw(&r) as usize)).collect();
    let line = format!("{kind} pipeline {pso:#x} targets [{}]: {notes}
", if kind.ends_with("dispatch") { String::new() } else { targets.join(", ") });
    let Some(dir) = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Blackbebe").join("runs")) else { return };
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("capture-notes-{frame}.txt"));
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn note_targets(kind: &str, d: &DrawState) -> String {
    if kind.ends_with("dispatch") {
        return "targets []".into();
    }
    let raw = |r: ID3D12Resource| format!("{:#x}", windows::core::Interface::as_raw(&r) as usize);
    let unmade = |kind: u32, n: u64, what: &str| match crate::descriptors::target_resource(kind, n) {
        Some(r) => note_resource(r),
        None => format!("{what}#{n}"),
    };
    let targets: Vec<String> = d.rtvs.iter().map(|n| crate::descriptors::view_resource_if_made(crate::descriptors::KIND_RTV, *n).map(raw).unwrap_or_else(|| unmade(crate::descriptors::KIND_RTV, *n, "rtv"))).collect();
    let depth = d.dsv.map(|n| crate::descriptors::view_resource_if_made(crate::descriptors::KIND_DSV, n).map(raw).unwrap_or_else(|| unmade(crate::descriptors::KIND_DSV, n, "dsv"))).unwrap_or_default();
    format!("targets [{}] depth [{depth}]", targets.join(", "))
}

fn note_resource(r: usize) -> String {
    let st = unsafe { crate::resource::state(r as *mut Header) };
    match st.pc.lock().unwrap().as_ref() {
        Some(p) => format!("{:#x} va {:#x}", windows::core::Interface::as_raw(p) as usize, st.va),
        None => format!("console{r:#x} {}x{}x{} format {} va {:#x}", st.desc.width, st.desc.height, st.desc.depth_or_array_size, st.desc.format, st.va),
    }
}

fn note_table_uavs(d: &DrawState) -> String {
    note_uavs_of(&d.compute_root)
}

fn note_uavs_of(root: &[RootArg]) -> String {
    let mut out: Vec<String> = Vec::new();
    for arg in root {
        let RootArg::Table(h) = arg else { continue };
        if *h == 0 {
            continue;
        }
        for i in 0..48u64 {
            let Some((kind, number)) = (unsafe { crate::descriptors::read_record(h + i * 32) }) else { continue };
            if kind != crate::descriptors::KIND_UAV {
                continue;
            }
            let Some(r) = crate::descriptors::uav_resource(number) else { continue };
            let name = note_resource(r);
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out.join(", ")
}

fn note_skipped(kind: &str, pso: usize, d: &DrawState, why: &str) {
    crate::probe::not_made();
    if crate::framenotes::on() {
        let may = if kind.ends_with("dispatch") { format!(" may-write [{}]", note_table_uavs(d)) } else { format!(" may-write [{}]", note_uavs_of(&d.root)) };
        crate::framenotes::note(format!("skipped {kind} pipeline {pso:#x} {}{may}: {why}", note_targets(kind, d)));
    }
}

pub static INDIRECT_NOT_RUN: AtomicU64 = AtomicU64::new(0);
pub static INDIRECT_DISPATCHED: AtomicU64 = AtomicU64::new(0);
pub static INDIRECT_EMPTY: AtomicU64 = AtomicU64::new(0);
pub static INDIRECT_DRAWN: AtomicU64 = AtomicU64::new(0);

pub fn execute_indirect(list: *mut Header, sig: *mut Header, max: u32, args: *mut Header, args_offset: u64, count: *mut Header, count_offset: u64) {
    let call = (|| -> Result<IndirectCall, String> {
        if sig.is_null() || crate::object::kind_of(sig).map(|k| k.name) != Some("ID3D12CommandSignature") {
            return Err("no command signature".into());
        }
        let st = unsafe { crate::signature::state(sig) };
        let kind = crate::signature::indirect_kind(st.byte_stride, &st.arguments)?;
        for (r, what) in [(args, "argument"), (count, "count")] {
            if !r.is_null() && crate::object::kind_of(r).map(|k| k.name) != Some("ID3D12Resource") {
                return Err(format!("the {what} buffer is not a resource"));
            }
        }
        if args.is_null() {
            return Err("no argument buffer".into());
        }
        Ok(IndirectCall { kind, stride: st.byte_stride, max, args, args_offset, count, count_offset })
    })();
    match call {
        Ok(_) if max == 0 => {
            INDIRECT_EMPTY.fetch_add(1, Relaxed);
        }
        Ok(c) if c.kind == crate::signature::IndirectKind::Dispatch => dispatch_as(list, DispatchHow::Indirect(c), false),
        Ok(c) if !indirect_draws_on() => {
            let at = if crate::framenotes::on() {
                let va = unsafe { crate::resource::state(c.args) }.va + c.args_offset;
                let gpu = is_gpu_written(c.args) || crate::resource::buffer_objects_containing(va).into_iter().any(|(r, _, _)| is_gpu_written(r));
                format!(", args at title va {va:#x} ({})", if gpu { "GPU-written buffer" } else { "title memory" })
            } else {
                String::new()
            };
            execute_indirect_not_run(list, &format!("an indirect draw ({:?}, stride {}{at}; off by default since run 114's device loss; BLACKBEBE_INDIRECT_DRAWS=1)", c.kind, c.stride))
        }
        Ok(c) => {
            let _t = crate::timing::timed(crate::timing::DRAW);
            launch(list, Launch::Indirect(c));
        }
        Err(why) => execute_indirect_not_run(list, &format!("ExecuteIndirect (up to {max} commands): {why}")),
    }
}

fn indirect_draws_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("BLACKBEBE_INDIRECT_DRAWS").is_ok_and(|v| v.trim() == "1"))
}

#[derive(Clone, Copy)]
pub struct IndirectCall {
    pub kind: crate::signature::IndirectKind,
    pub stride: u32,
    pub max: u32,
    pub args: *mut Header,
    pub args_offset: u64,
    pub count: *mut Header,
    pub count_offset: u64,
}

#[derive(Clone)]
pub struct IndirectSource {
    pub resource: ID3D12Resource,
    pub offset: u64,
    pub transition: bool,
    pub va: u64,
    pub from: &'static str,
}

pub struct IndirectPlan {
    pub signature: ID3D12CommandSignature,
    pub max: u32,
    pub args: IndirectSource,
    pub count: Option<IndirectSource>,
}

impl IndirectPlan {
    fn describe(&self) -> String {
        let count = match &self.count {
            Some(c) => format!("count at title va {:#x} ({})", c.va, c.from),
            None => "no count buffer".into(),
        };
        format!("args at title va {:#x} ({}), {count}, up to {} commands", self.args.va, self.args.from, self.max)
    }
}

pub fn pc_command_signature(dev: &ID3D12Device, kind: crate::signature::IndirectKind, stride: u32) -> Result<ID3D12CommandSignature, String> {
    static MADE: Mutex<Option<HashMap<(crate::signature::IndirectKind, u32, usize), ID3D12CommandSignature>>> = Mutex::new(None);
    let key = (kind, stride, dev.as_raw() as usize);
    let mut g = MADE.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if let Some(s) = m.get(&key) {
        return Ok(s.clone());
    }
    let arg = D3D12_INDIRECT_ARGUMENT_DESC { Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind.pc_type() as i32), ..Default::default() };
    let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: stride, NumArgumentDescs: 1, pArgumentDescs: &arg, NodeMask: 0 };
    let mut s: Option<ID3D12CommandSignature> = None;
    unsafe { dev.CreateCommandSignature(&desc, None, &mut s) }.map_err(|e| format!("the PC refused a {kind:?} command signature of stride {stride}: {e}"))?;
    let s = s.ok_or("no command signature")?;
    m.insert(key, s.clone());
    Ok(s)
}

pub unsafe fn record_indirect(l: &ID3D12GraphicsCommandList, plan: &IndirectPlan, read: D3D12_RESOURCE_STATES) {
    let (to, back) = plan.transitions(read);
    unsafe {
        if !to.is_empty() {
            l.ResourceBarrier(&to);
        }
        plan.call(l);
        if !back.is_empty() {
            l.ResourceBarrier(&back);
        }
    }
}

impl IndirectPlan {
    pub fn transitions(&self, read: D3D12_RESOURCE_STATES) -> (Vec<D3D12_RESOURCE_BARRIER>, Vec<D3D12_RESOURCE_BARRIER>) {
        let mut moved: Vec<&ID3D12Resource> = Vec::new();
        for src in std::iter::once(&self.args).chain(self.count.as_ref()) {
            if src.transition && !moved.iter().any(|r| r.as_raw() == src.resource.as_raw()) {
                moved.push(&src.resource);
            }
        }
        let to = moved.iter().map(|r| crate::present::barrier(r, D3D12_RESOURCE_STATE_COMMON, read)).collect();
        let back = moved.iter().map(|r| crate::present::barrier(r, read, D3D12_RESOURCE_STATE_COMMON)).collect();
        (to, back)
    }

    pub unsafe fn call(&self, l: &ID3D12GraphicsCommandList) {
        unsafe { l.ExecuteIndirect(&self.signature, self.max, &self.args.resource, self.args.offset, self.count.as_ref().map(|c| &c.resource), self.count.as_ref().map_or(0, |c| c.offset)) };
    }
}

fn indirect_source(pc: &Pc, list: &crate::list::State, obj: *mut Header, offset: u64, bytes: u64, refresh: bool) -> Result<IndirectSource, String> {
    let st = unsafe { crate::resource::state(obj) };
    if st.desc.dimension != crate::resource::DIMENSION_BUFFER {
        return Err("an indirect argument or count buffer that is not a buffer".into());
    }
    if offset % 4 != 0 {
        return Err(format!("an indirect buffer offset of {offset} (D3D12: a multiple of 4)"));
    }
    if offset.saturating_add(bytes) > st.desc.width {
        return Err(format!("indirect bytes {offset}..{} past the end of a {}-byte buffer", offset.saturating_add(bytes), st.desc.width));
    }
    let va = st.va + offset;
    let candidates = std::iter::once((obj, st.va, st.desc.width)).chain(crate::resource::buffer_objects_containing(va));
    for (r, start, width) in candidates {
        if !is_gpu_written(r) {
            continue;
        }
        if va + bytes > start + width {
            return Err(format!("indirect bytes at {va:#x} run past the end of the GPU-written buffer holding them"));
        }
        let resource = unsafe { crate::resource::pc_resource(r) }.ok_or("a GPU-written buffer with no PC resource")?;
        return Ok(IndirectSource { resource, offset: va - start, transition: true, va, from: "GPU-written buffer" });
    }
    let at = if refresh { pc.upload_for(list, va, bytes) } else { pc.upload(va, bytes) }.ok_or("indirect arguments too big for the ring")?;
    Ok(IndirectSource { resource: pc.ring.clone(), offset: at, transition: false, va, from: "title memory via the ring" })
}

fn indirect_plan(pc: &Pc, list: &crate::list::State, call: &IndirectCall) -> Result<IndirectPlan, String> {
    let device = crate::device::device().ok_or("no device")?;
    let dev = unsafe { &crate::device::state(device).pc };
    let signature = pc_command_signature(dev, call.kind, call.stride)?;
    let arg = call.kind.arg_bytes() as u64;
    let stride = call.stride as u64;
    let mut max = call.max;
    if !call.count.is_null() {
        let width = unsafe { crate::resource::state(call.args) }.desc.width;
        let fit = width.saturating_sub(call.args_offset).checked_sub(arg).map_or(0, |b| b / stride + 1);
        max = max.min(fit.min(u32::MAX as u64) as u32);
        if max == 0 {
            return Err("the argument buffer holds no whole command".into());
        }
    }
    let bytes = (max as u64 - 1) * stride + arg;
    let refresh = call.kind == crate::signature::IndirectKind::Dispatch;
    let args = indirect_source(pc, list, call.args, call.args_offset, bytes, refresh)?;
    let count = if call.count.is_null() { None } else { Some(indirect_source(pc, list, call.count, call.count_offset, 4, refresh)?) };
    Ok(IndirectPlan { signature, max, args, count })
}

pub fn execute_indirect_not_run(list: *mut Header, why: &str) {
    let n = INDIRECT_NOT_RUN.fetch_add(1, Relaxed);
    if n % 100_000 == 0 {
        crate::warn(format_args!("ExecuteIndirect not carried out: {} calls so far (latest: {why}); {} indirect dispatches made", n + 1, INDIRECT_DISPATCHED.load(Relaxed)));
    }
    if !crate::framenotes::on() {
        return;
    }
    let s = unsafe { crate::list::state(list) };
    let (pso, d) = {
        let r = s.rec.lock().unwrap();
        (r.pso, r.draw.clone())
    };
    let compute = pso != 0 && unsafe { crate::pso::state(pso as *const Header) }.compute;
    let kind = if compute { "dispatch" } else { "draw" };
    crate::probe::not_made();
    let may = note_uavs_of(if compute { &d.compute_root } else { &d.root });
    let targets = if compute { "targets []".to_string() } else { note_targets(kind, &d) };
    crate::framenotes::note(format!("skipped {kind} pipeline {pso:#x} {targets} may-write [{may}]: {why}"));
}

static SKIPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

fn note_skip(reason: &str) {
    if reason.starts_with("bind ") {
        let folded: String = reason.split(' ').map(|w| if w.trim_start_matches('(').starts_with("0x") && w.len() > 8 { "X" } else { w }).collect::<Vec<_>>().join(" ");
        *SKIPS.lock().unwrap().get_or_insert_with(HashMap::new).entry(folded.chars().take(160).collect()).or_insert(0) += 1;
        return;
    }
    let mut out = String::with_capacity(reason.len());
    let mut chars = reason.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            while chars.peek().is_some_and(|d| d.is_ascii_alphanumeric()) {
                chars.next();
            }
            out.push('#');
        } else {
            out.push(c);
        }
    }
    out.truncate(140);
    *SKIPS.lock().unwrap().get_or_insert_with(HashMap::new).entry(out).or_insert(0) += 1;
}

pub fn take_skips() -> Vec<(String, u64)> {
    let mut v: Vec<(String, u64)> = SKIPS.lock().unwrap().take().unwrap_or_default().into_iter().collect();
    v.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    v
}

pub fn loops_cut() -> (u32, u32) {
    match pc() {
        Some(p) => unsafe { ((p.diag_cpu as *const u32).read_volatile(), (p.diag_cpu as *const u32).add(1).read_volatile()) },
        None => (0, 0),
    }
}

pub fn canaries() -> [(u32, Vec<u32>); 2] {
    let Some(p) = pc() else { return [(0, Vec::new()), (0, Vec::new())] };
    let read = |first: usize| {
        let v: Vec<u32> = (0..256).map(|k| unsafe { (p.diag_cpu as *const u32).add(first + k).read_volatile() }).collect();
        let nz: Vec<u32> = v.iter().copied().filter(|x| *x != 0).collect();
        unsafe { std::ptr::write_bytes((p.diag_cpu as *mut u32).add(first), 0, 256) };
        (nz.len() as u32, nz.into_iter().take(6).collect())
    };
    [read(256), read(512)]
}

pub fn loops_cut_by_shader() -> Vec<(u32, u32)> {
    let Some(p) = pc() else { return Vec::new() };
    (0..31usize)
        .filter_map(|k| {
            let (id, n) = unsafe { ((p.diag_cpu as *const u32).add(2 + 2 * k).read_volatile(), (p.diag_cpu as *const u32).add(3 + 2 * k).read_volatile()) };
            (n > 0).then_some((id, n))
        })
        .collect()
}

const RESIDENT_MIN: u64 = 64 << 10;
const RESIDENT_COPIES: usize = 4;
const RESIDENT_BUDGET: u64 = 6 << 30;

struct Resident {
    copies: [Option<ResidentCopy>; RESIDENT_COPIES],
    versions: crate::watched::Versions,
    hashed: u64,
}

struct ResidentCopy {
    resource: ID3D12Resource,
    cpu: usize,
    versions: Vec<u64>,
    bytes: u64,
}

impl ResidentCopy {
    fn new(device: &ID3D12Device, bytes: u64) -> Result<Self, String> {
        let bytes = bytes.checked_next_multiple_of(65536).ok_or("resident copy size overflow")?;
        RESIDENT_BYTES.fetch_update(Relaxed, Relaxed, |used| used.checked_add(bytes).filter(|total| *total <= RESIDENT_BUDGET))
            .map_err(|_| format!("resident copies would pass {} MB", RESIDENT_BUDGET >> 20))?;
        let allocated = unsafe {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
            let mut resource: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut resource)
                .map_err(|e| format!("a resident copy of {bytes} bytes: {e}"))
                .and_then(|_| {
                    let resource = resource.ok_or("no resource")?;
                    let mut cpu = std::ptr::null_mut();
                    resource.Map(0, None, Some(&mut cpu)).map_err(|e| format!("mapping a resident copy: {e}"))?;
                    Ok(Self { resource, cpu: cpu as usize, versions: Vec::new(), bytes })
                })
        };
        if allocated.is_err() {
            RESIDENT_BYTES.fetch_sub(bytes, Relaxed);
        }
        allocated
    }
}

impl Drop for ResidentCopy {
    fn drop(&mut self) {
        RESIDENT_BYTES.fetch_sub(self.bytes, Relaxed);
    }
}

unsafe impl Send for Resident {}

static RESIDENT: Mutex<Option<HashMap<(u64, u64), Arc<Mutex<Resident>>>>> = Mutex::new(None);
pub static RESIDENT_BYTES: AtomicU64 = AtomicU64::new(0);
pub static RESIDENT_COPIED: AtomicU64 = AtomicU64::new(0);
pub static RESIDENT_HASH_US: AtomicU64 = AtomicU64::new(0);

pub static UP_KIND: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
pub static BIG_VIEWS: Mutex<Option<HashMap<(u64, u64), u64>>> = Mutex::new(None);

pub static NULL_BUFFER_READS: AtomicU64 = AtomicU64::new(0);
pub static NULL_BUFFER_WRITES: AtomicU64 = AtomicU64::new(0);

fn null_views_on(_t: &Translation) -> bool {
    static MODE: OnceLock<Option<bool>> = OnceLock::new();
    match *MODE.get_or_init(|| std::env::var("BLACKBEBE_NULL_VIEWS").ok().map(|v| v.trim() != "0")) {
        Some(on) => on,
        None => true,
    }
}

pub const RAW_SRV_END_MAX: u64 = (1 << 30) - 8;

fn gpu_own_max() -> u64 {
    static M: OnceLock<u64> = OnceLock::new();
    *M.get_or_init(|| std::env::var("BLACKBEBE_GPU_OWN_MAX_MB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(1024) << 20)
}

fn view_range(at: u64, bytes: u64, width: u64) -> Result<u32, String> {
    if at % 16 != 0 {
        return Err(format!("a raw view starting at byte {at} of its PC buffer: the PC needs a multiple of 16 (it removes the device for it; an offset into an aligned view is not written yet)"));
    }
    let n = (bytes.next_multiple_of(4) / 4).max(1);
    if at >= width || at.saturating_add(bytes) > width {
        return Err(format!("a buffer view of bytes {at}..{} past the end of its {width}-byte PC buffer (the PC removes the device for it)", at.saturating_add(bytes)));
    }
    if at + n * 4 > width {
        return Err(format!("a raw view of bytes {at}..{} that ends in the last partial dword of its {width}-byte PC buffer", at + bytes));
    }
    if n > u32::MAX as u64 {
        return Err(format!("a raw view of {bytes} bytes (over 4 G dwords)"));
    }
    Ok(n as u32)
}

fn view_range_at(at: u64, bytes: u64, width: u64, offsets: bool) -> Result<(u64, u32, u32), String> {
    let rem = at % 16;
    if rem == 0 || !offsets {
        return view_range(at, bytes, width).map(|n| (at, n, 0));
    }
    if rem % 4 != 0 {
        return Err(format!("a raw view starting at byte {at} of its PC buffer (not a multiple of 4: a byte offset inside a dword is not written)"));
    }
    if at >= width || at.saturating_add(bytes) > width {
        return Err(format!("a buffer view of bytes {at}..{} past the end of its {width}-byte PC buffer (the PC removes the device for it)", at.saturating_add(bytes)));
    }
    let n = view_range(at - rem, bytes + rem, width)?;
    Ok((at - rem, n, rem as u32))
}

fn with_rem(word: u32, rem: u32) -> Result<u32, String> {
    if !translate::view_offsets_on() {
        return Ok(word);
    }
    if word >> 24 != 0 {
        return Err(format!("a buffer's stride word {word:#x} uses the bits of its view's byte offset"));
    }
    Ok(word | rem << 24)
}

pub static VIEW_OFFSETS: AtomicU64 = AtomicU64::new(0);

pub static UNCOMMITTED_READS: AtomicU64 = AtomicU64::new(0);

pub fn refresh(items: &[(u64, u64, usize)]) {
    if std::env::var_os("BLACKBEBE_REFRESH").is_none() {
        return;
    }
    static ALL: AtomicU64 = AtomicU64::new(0);
    static CHANGED: AtomicU64 = AtomicU64::new(0);
    for &(va, bytes, dst) in items {
        let mut changed = false;
        let mut done = 0;
        while done < bytes {
            let src = va + done;
            let n = (crate::gpupages::PAGE - src % crate::gpupages::PAGE).min(bytes - done);
            let to = (dst as u64 + done) as *mut u8;
            match crate::gpupages::translate(src).filter(|&c| c + n <= crate::gpupages::readable_until(c, n)) {
                Some(cpu) => unsafe {
                    let a = std::slice::from_raw_parts(cpu as *const u8, n as usize);
                    let b = std::slice::from_raw_parts_mut(to, n as usize);
                    if a != b {
                        changed = true;
                        b.copy_from_slice(a);
                    }
                },
                None => {}
            }
            done += n;
        }
        ALL.fetch_add(1, Relaxed);
        if changed {
            CHANGED.fetch_add(1, Relaxed);
        }
    }
    if std::env::var_os("BLACKBEBE_TRACE_REFRESH").is_some() {
        static SHOWN: AtomicU64 = AtomicU64::new(0);
        let all = ALL.load(Relaxed);
        if all / 500 > SHOWN.load(Relaxed) {
            SHOWN.store(all / 500, Relaxed);
            crate::warn(format_args!("uploads changed between recording and running: {} of {all}", CHANGED.load(Relaxed)));
        }
    }
}

enum ComputeNative<T> {
    Idle,
    Building,
    Finished(Result<T, String>),
}

impl<T: Clone> ComputeNative<T> {
    fn claim(&mut self) -> bool {
        if matches!(self, Self::Idle) {
            *self = Self::Building;
            true
        } else {
            false
        }
    }

    fn result(&self) -> Option<Result<T, String>> {
        match self {
            Self::Finished(result) => Some(result.clone()),
            Self::Idle | Self::Building => None,
        }
    }
}

struct ComputePipeline {
    t: Translation,
    generic: Option<Arc<ComputeProgram>>,
    variants: Mutex<ComputeVariants>,
}

type ComputeFormats = Vec<(usize, u32)>;

#[derive(Default)]
struct ComputeVariants {
    resident: HashMap<ComputeFormats, Arc<ComputeProgram>>,
    transient: HashMap<ComputeFormats, std::sync::Weak<ComputeProgram>>,
}

impl ComputeVariants {
    fn get(&mut self, formats: ComputeFormats, make: impl FnOnce() -> ComputeProgram) -> Arc<ComputeProgram> {
        self.transient.retain(|_, program| program.strong_count() != 0);
        if let Some(program) = self.resident.get(&formats).cloned().or_else(|| self.transient.get(&formats).and_then(std::sync::Weak::upgrade)) {
            return program;
        }
        let program = Arc::new(make());
        if self.resident.len() < 8 {
            self.resident.insert(formats, program.clone());
        } else {
            self.transient.insert(formats, Arc::downgrade(&program));
        }
        program
    }
}

struct ComputeProgram {
    dxil: Vec<u8>,
    source: Option<String>,
    phase: &'static str,
    native: Mutex<ComputeNative<ID3D12PipelineState>>,
    continuations: Mutex<Vec<ComputeContinuation>>,
}

type ComputeContinuation = Box<dyn FnOnce(Result<ID3D12PipelineState, String>) + Send>;

impl ComputeProgram {
    fn publish(&self, made: Result<ID3D12PipelineState, String>) {
        let continuations = {
            let mut native = self.native.lock().unwrap();
            *native = ComputeNative::Finished(made.clone());
            std::mem::take(&mut *self.continuations.lock().unwrap())
        };
        for continuation in continuations {
            continuation(made.clone());
        }
    }

    fn record(pso: usize, p: &Arc<ComputeProgram>, continuation: ComputeContinuation) {
        let current = {
            let native = p.native.lock().unwrap();
            if let Some(result) = native.result() {
                Some((continuation, result))
            } else {
                p.continuations.lock().unwrap().push(continuation);
                None
            }
        };
        if let Some((continuation, result)) = current {
            continuation(result);
        } else {
            let _ = Self::request(pso, p, None);
        }
    }

    fn create(&self) -> Result<ID3D12PipelineState, String> {
        let compiled;
        let dxil = if let Some(source) = &self.source {
            compiled = crate::dxc::compile(source, "cs_6_6")?;
            &compiled
        } else {
            &self.dxil
        };
        let device = crate::device::device().ok_or("no device")?;
        let root = compute_root().ok_or("no compute root signature")?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr() as *const _, BytecodeLength: dxil.len() },
            ..Default::default()
        };
        let r: windows::core::Result<ID3D12PipelineState> = {
            let _t = crate::timing::timed(crate::timing::DRIVER);
            unsafe { crate::device::state(device).pc.CreateComputePipelineState(&desc) }
        };
        drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
        r.map_err(|e| format!("the PC refused the compute pipeline: {e}"))
    }

    fn request(pso: usize, p: &Arc<ComputeProgram>, warm: Option<crate::compute_warm::Reservation<'static>>) -> Option<Result<ID3D12PipelineState, String>> {
        let start = {
            let mut native = p.native.lock().unwrap();
            if let Some(result) = native.result() {
                return Some(result);
            }
            native.claim()
        };
        if start {
            if !async_pso() {
                let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.create()))
                    .unwrap_or_else(|_| Err("native compute creation panicked".into()));
                p.publish(made.clone());
                PSO_PROGRESS.completed();
                return Some(made);
            }
            let p = p.clone();
            let trace = PipelineTrace::start(pso, "compute", p.phase, "queue");
            on_pso_thread(PsoWork::MakeNative, move || {
                let _warm = warm;
                let trace = trace.begin();
                let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.create()))
                    .unwrap_or_else(|_| Err("native compute creation panicked".into()));
                trace.end(&made);
                match &made {
                    Ok(_) => { PC_MADE_ASYNC.fetch_add(1, Relaxed); }
                    Err(e) => crate::warn(format_args!("a compute pipeline is not run: {e}")),
                }
                p.publish(made);
            });
        }
        p.native.lock().unwrap().result()
    }

    fn ready(pso: usize, p: &Arc<ComputeProgram>) -> Result<ID3D12PipelineState, String> {
        if let Some(result) = Self::request(pso, p, None) {
            return result;
        }
        let trace = PipelineTrace::start(pso, "compute", p.phase, "wait");
        let result = PSO_PROGRESS.wait(PSO_WAIT, || p.native.lock().unwrap().result())
            .unwrap_or_else(|| Err(PSO_WAIT_TIMEOUT.into()));
        trace.end(&result);
        result
    }
}

unsafe impl Send for ComputePipeline {}
unsafe impl Sync for ComputePipeline {}
unsafe impl Send for ComputeProgram {}
unsafe impl Sync for ComputeProgram {}

impl ComputePipeline {
    fn formats(&self, words: &[u32]) -> Result<ComputeFormats, String> {
        if self.generic.is_some() {
            return Ok(Vec::new());
        }
        let row = self.t.table_rows().0 as usize * 4;
        self.t.format_bindings().into_iter().map(|k| {
            words.get(row + k).map(|w| (k, (w & 0xFFFFFF) >> 16)).ok_or_else(|| format!("compute binding {k} has no format word"))
        }).collect()
    }

    fn pending_formats(&self, d: &DrawState) -> Option<ComputeFormats> {
        if let Some(program) = &self.generic {
            return program.native.lock().unwrap().result().is_none().then(Vec::new);
        }
        let mut formats = Vec::new();
        for k in self.t.format_bindings() {
            let (Resource::TableTyped { user, offset, index: None } | Resource::TableRwTyped { user, offset, index: None, .. }) = &self.t.resources[k] else { return None };
            let slot = table_slot(d, *user, *offset).ok()?;
            let (kind, number) = unsafe { crate::descriptors::read_record(slot) }?;
            if matches!(self.t.resources[k], Resource::TableTyped { .. }) {
                match kind {
                    crate::descriptors::KIND_SRV if crate::descriptors::buffer_view(number).is_some() => {}
                    crate::descriptors::KIND_UAV if crate::descriptors::uav_resource(number).is_some() && crate::descriptors::uav_buffer_view(number).is_some() => {}
                    _ => return None,
                }
            }
            let (format, _) = crate::descriptors::buffer_format(kind, number)?;
            formats.push((k, format));
        }
        let variants = self.variants.lock().unwrap();
        let program = variants.resident.get(&formats).cloned().or_else(|| variants.transient.get(&formats).and_then(std::sync::Weak::upgrade));
        if program.is_some_and(|program| program.native.lock().unwrap().result().is_some()) {
            None
        } else {
            Some(formats)
        }
    }

    fn program(&self, pso: usize, words: &[u32]) -> Result<Arc<ComputeProgram>, String> {
        if let Some(program) = &self.generic {
            return Ok(program.clone());
        }
        let formats = self.formats(words)?;
        let mut variants = self.variants.lock().unwrap();
        if let Some(program) = variants.resident.get(&formats).cloned().or_else(|| variants.transient.get(&formats).and_then(std::sync::Weak::upgrade)) {
            return Ok(program);
        }
        let source = self.t.specialize_formats(&formats).map_err(|e| e.0)?;
        crate::warn(format_args!("compute format variant pso={pso:#x} key={:016x} bindings={formats:?} retained={}", code_hash(source.as_bytes()), variants.resident.len() < 8));
        Ok(variants.get(formats, || ComputeProgram { dxil: Vec::new(), source: Some(source), phase: "formats", native: Mutex::new(ComputeNative::Idle), continuations: Mutex::new(Vec::new()) }))
    }
}

fn compute_root() -> Option<&'static ID3D12RootSignature> {
    static ROOT: OnceLock<Option<ID3D12RootSignature>> = OnceLock::new();
    ROOT.get_or_init(|| {
        let device = crate::device::device()?;
        let params = [D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV, Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: 0, RegisterSpace: 99, Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC } }, ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL }];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: params.as_ptr(), NumStaticSamplers: 0, pStaticSamplers: std::ptr::null(), Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED } },
        };
        let mut blob = None;
        let mut errors = None;
        unsafe { D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut errors)) }.ok()?;
        let blob = blob?;
        unsafe {
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize());
            crate::device::state(device).pc.CreateRootSignature(0, bytes).ok()
        }
    })
    .as_ref()
}

pub(crate) fn prepare_compute(pso: *mut Header, demanded: bool) {
    static BUDGET: crate::compute_warm::Budget = crate::compute_warm::Budget::new(2, 8 * 1024 * 1024);
    if pso.is_null() || !async_pso() {
        return;
    }
    let state = unsafe { crate::pso::state(pso) };
    if !state.compute || !state.shaders.iter().any(|(stage, code)| *stage == "cs" && !code.is_empty()) {
        return;
    }
    if demanded {
        if pso_jobs().is_some() {
            let _ = request_compute_translation(pso as usize, None);
        }
        return;
    }
    if std::env::var_os("BLACKBEBE_COMPUTE_PREWARM").is_some_and(|v| v == "0") || COMPUTE_PIPELINES.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(&(pso as usize))) {
        return;
    }
    let Some(bytes) = state.shaders.iter().map(|(_, code)| code.len()).chain(state.meta.iter().map(|(_, data)| data.len())).try_fold(0usize, usize::checked_add) else { return };
    let Some(warm) = BUDGET.reserve(bytes) else { return };
    if pso_jobs().is_none() {
        return;
    }
    let _ = request_compute_translation(pso as usize, Some(warm));
}

fn request_compute_translation(pso: usize, warm: Option<crate::compute_warm::Reservation<'static>>) -> Option<Result<Arc<ComputePipeline>, String>> {
    let demanded = warm.is_none();
    let claim = {
        let mut table = COMPUTE_PIPELINES.lock().unwrap();
        claim_compute_translation(table.get_or_insert_with(HashMap::new), pso, retry_now)
    };
    match claim {
        ComputeRequest::Ready(result) => return Some(result),
        ComputeRequest::Pending => {}
        ComputeRequest::Start => {
            unsafe { crate::object::keep(pso as *mut Header) };
            let trace = PipelineTrace::start(pso, "compute", "translation", "queue");
            on_pso_thread(PsoWork::Translate(pso), move || {
                let trace = trace.begin();
                let r = {
                    let _t = crate::timing::timed(crate::timing::BUILD);
                    build_compute(pso).map(Arc::new).map_err(pending_mark)
                };
                let h = cs_code(pso).map(|c| code_hash(&c)).unwrap_or(0);
                match &r {
                    Ok(_) => crate::warn(format_args!("translated a compute pipeline {pso:#x} (code {h:016x})")),
                    Err(e) => crate::warn(format_args!("a compute pipeline {pso:#x} (code {h:016x}) is not run: {e}")),
                }
                trace.end(&r);
                let native = r.as_ref().ok().cloned();
                COMPUTE_PIPELINES.lock().unwrap().get_or_insert_with(HashMap::new).insert(pso, ComputeTranslation::Finished(r));
                if let Some(program) = native.and_then(|p| p.generic.clone()) {
                    let _ = ComputeProgram::request(pso, &program, warm);
                }
                unsafe { crate::object::unkeep(pso as *mut Header) };
            });
        }
    }
    if demanded {
        pso_demand(pso);
    }
    None
}

fn compute_pipeline(pso: usize) -> Result<Arc<ComputePipeline>, String> {
    if async_pso() {
        if let Some(result) = request_compute_translation(pso, None) {
            return result;
        }
        let trace = PipelineTrace::start(pso, "compute", "translation", "wait");
        let result = PSO_PROGRESS.wait(PSO_WAIT, || compute_translation_result(pso))
            .unwrap_or_else(|| Err(PSO_WAIT_TIMEOUT.into()));
        trace.end(&result);
        return result;
    }
    if let Some(result) = compute_translation_result(pso).filter(|r| !retry_now(r)) {
        return result;
    }
    if !build_budget_left() {
        BUILDS_DEFERRED.fetch_add(1, Relaxed);
        return Err(DEFERRED.into());
    }
    let (started, frame) = (std::time::Instant::now(), crate::present::PRESENTS.load(Relaxed));
    let r = {
        let _t = crate::timing::timed(crate::timing::BUILD);
        build_compute(pso).map(Arc::new).map_err(pending_mark)
    };
    build_spent(started, frame);
    let h = cs_code(pso).map(|c| code_hash(&c)).unwrap_or(0);
    match &r {
        Ok(_) => crate::warn(format_args!("translated a compute pipeline {pso:#x} (code {h:016x})")),
        Err(e) => crate::warn(format_args!("a compute pipeline {pso:#x} (code {h:016x}) is not run: {e}")),
    }
    COMPUTE_PIPELINES.lock().unwrap().get_or_insert_with(HashMap::new).insert(pso, ComputeTranslation::Finished(r.clone()));
    r
}

fn build_compute(pso: usize) -> Result<ComputePipeline, String> {
    let s = unsafe { crate::pso::state(pso as *const Header) };
    let code = s.shaders.iter().find(|(n, _)| *n == "cs").map(|(_, b)| b.clone()).ok_or("no compute shader")?;
    if code.starts_with(b"DXBC") {
        let (isa, slot) = bb_shader::xbox::isa(&code).map_err(|e| format!("a DXIL compute pipeline's container: {e}"))?;
        if slot != 11 {
            return Err(format!("a DXIL compute pipeline's shader is in FSSM slot {slot}, not 11"));
        }
        let (rsrc2, numthreads, wave32) = bb_shader::xbox::compute_info(&code)?;
        if numthreads.iter().any(|n| *n == 0 || *n > 1024) {
            return Err(format!("numthreads {numthreads:?} from the container look wrong"));
        }
        let ins = bb_shader::decode::decode(&isa).map_err(|e| format!("decode at +{:#x}: {}", e.at, e.what))?;
        let t = translate::with_code(&isa, || translate::translate_compute_wave(&ins, rsrc2, numthreads, wave32, true)).map_err(|e| e.0)?;
        return finish_compute(t, code_hash(&code), numthreads);
    }
    let packet = s.meta.iter().find(|(n, _)| n == "packet").map(|(_, b)| b.clone()).unwrap_or_default();
    let w: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    if w.len() < 7 {
        return Err(format!("a compute packet of {} dwords (7 measured)", w.len()));
    }
    let numthreads = [w[3] & 0xFFFF, w[3] >> 16, w[4] & 0xFFFF];
    if numthreads.iter().any(|n| *n == 0 || *n > 1024) {
        return Err(format!("numthreads {numthreads:?} from the packet look wrong"));
    }
    let ins = bb_shader::decode::decode(&code).map_err(|e| format!("decode at +{:#x}: {}", e.at, e.what))?;
    let wave32 = w[4] & 0x10_0000 != 0;
    let t = translate::with_code(&code, || translate::translate_compute_wave(&ins, w[6], numthreads, wave32, false)).map_err(|e| e.0)?;
    finish_compute(t, code_hash(&code), numthreads)
}

fn wave2d_held(hlsl: &str, hash: u64, numthreads: [u32; 3]) -> bool {
    static ONLY: std::sync::OnceLock<Option<Vec<u64>>> = std::sync::OnceLock::new();
    let Some(only) = ONLY.get_or_init(|| std::env::var("BLACKBEBE_WAVE2D_ONLY").ok().map(|v| v.split(',').filter_map(|h| u64::from_str_radix(h.trim(), 16).ok()).collect())) else { return false };
    (numthreads[1] > 1 || numthreads[2] > 1) && hlsl.contains("[WaveSize(32)]") && !only.contains(&hash)
}

fn finish_compute(t: Translation, hash: u64, numthreads: [u32; 3]) -> Result<ComputePipeline, String> {
    let hlsl = t.hlsl(0);
    {
        static LIST: OnceLock<Vec<u64>> = OnceLock::new();
        if LIST.get_or_init(|| std::env::var("BLACKBEBE_REFUSE_COMPUTE").ok().map(|v| v.split(',').filter_map(|h| u64::from_str_radix(h.trim(), 16).ok()).collect()).unwrap_or_default()).contains(&hash) {
            return Err("refused by BLACKBEBE_REFUSE_COMPUTE (a diagnostic)".into());
        }
    }
    if wave2d_held(&hlsl, hash, numthreads) {
        return Err("a wave-level compute shader of a 2D group, held back by BLACKBEBE_WAVE2D_ONLY (it wrote nothing on this card before the lane-order change)".into());
    }
    let formats = async_pso() && !t.format_bindings().is_empty() && !std::env::var_os("BLACKBEBE_COMPUTE_FORMATS").is_some_and(|v| v == "0");
    let generic = if formats { None } else {
        let (dxil, source) = if async_pso() { (Vec::new(), Some(hlsl)) } else { (crate::dxc::compile(&hlsl, "cs_6_6")?, None) };
        Some(Arc::new(ComputeProgram { dxil, source, phase: "native", native: Mutex::new(ComputeNative::Idle), continuations: Mutex::new(Vec::new()) }))
    };
    Ok(ComputePipeline { t, generic, variants: Mutex::new(ComputeVariants::default()) })
}

pub(crate) mod selector_probe;

pub static DISPATCHED: AtomicU64 = AtomicU64::new(0);
pub static NOT_DISPATCHED: AtomicU64 = AtomicU64::new(0);
pub static COMPUTE_DEFERRED: AtomicU64 = AtomicU64::new(0);

mod compute_deferred;

pub fn dispatch(list: *mut Header, x: u32, y: u32, z: u32) {
    dispatch_as(list, DispatchHow::Direct(x, y, z), false);
}

enum DispatchHow {
    Direct(u32, u32, u32),
    Indirect(IndirectCall),
}

pub const INDIRECT_DISPATCH_READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT.0 | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0);

fn dispatch_as(list: *mut Header, mut how: DispatchHow, thread_dimensions: bool) {
    let _t = crate::timing::timed(crate::timing::DISPATCH);
    if std::env::var_os("BLACKBEBE_NO_DISPATCH").is_some() {
        return;
    }
    let kind = if matches!(how, DispatchHow::Indirect(_)) { "indirect dispatch" } else { "dispatch" };
    let s = unsafe { crate::list::state(list) };
    let (pso, d) = {
        let r = s.rec.lock().unwrap();
        (r.pso, r.draw.clone())
    };
    let ok = (|| -> Result<(), String> {
        if pso == 0 || d.compute_root_signature == 0 {
            return Err("no pipeline or compute root signature set".into());
        }
        let p = compute_pipeline(pso)?;
        if thread_dimensions {
            if let DispatchHow::Direct(x, y, z) = how {
                let n = p.t.numthreads();
                let groups = dispatch_group_counts([x, y, z], n)?;
                if [x, y, z].iter().zip(n).any(|(count, size)| count % size != 0) {
                    PARTIAL_GROUPS.fetch_add(1, Relaxed);
                }
                how = DispatchHow::Direct(groups[0], groups[1], groups[2]);
            }
        }
        if let DispatchHow::Direct(x, y, z) = how {
            if x > 65_535 || y > 65_535 || z > 65_535 {
                return Err(format!("a dispatch of {x} x {y} x {z} thread groups (the PC takes 65,535 per dimension)"));
            }
        }
        let compute_view = || {
            let mut view = d.clone();
            view.root_signature = view.compute_root_signature;
            view.root.clone_from(&d.compute_root);
            let user = user_data(&view);
            (view, user)
        };
        let selector_view = selector_probe::prepare(pso).map(|probe| {
            let (view, user) = compute_view();
            selector_probe::record(list, &view, &user, &how, probe);
            (view, user)
        });
        let pc = pc().ok_or("no PC heaps")?;
        let (view, user) = selector_view.unwrap_or_else(compute_view);
        if let Ok(want) = std::env::var("BLACKBEBE_TRACE_USER") {
            static SEEN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
            let last = user.last().copied().unwrap_or(0);
            let ours = cs_code(pso).map(|c| format!("{:016x}", code_hash(&c))).is_some_and(|h| h == want.trim_start_matches("0x"));
            let fresh = ours && { let mut g = SEEN.lock().unwrap(); let f = g.len() < 12 && !g.contains(&last); if f { g.push(last); } f };
            if fresh {
                let layout = user_layout(&unsafe { crate::rootsig::state(view.root_signature as *const Header) }.blob);
                let groups = match how {
                    DispatchHow::Direct(x, y, z) => format!("{x} {y} {z} groups"),
                    DispatchHow::Indirect(_) => "indirect".into(),
                };
                crate::warn(format_args!("user data of compute pipeline {pso:#x} ({groups}): {:x?}; root layout (type, dwords, first) {layout:?}; root args {:x?}", user, view.root));
            }
        }
        let expected = if async_pso() && matches!(how, DispatchHow::Direct(..)) && crate::list::can_defer_compute(s)
            && !std::env::var_os("BLACKBEBE_DEFER_COMPUTE").is_some_and(|v| v == "0")
        { p.pending_formats(&view) } else { None };
        let capture = expected.as_ref().and_then(|_| compute_bindings::Capture::start(s, &p.t));
        UAVS.with(|u| u.borrow_mut().clear());
        let mut words = constant_words(pc, &p.t, &view, &user, 0, 0, s).ok_or("a compute resource could not be resolved")?;
        let mut uavs: Vec<ID3D12Resource> = UAVS.with(|u| std::mem::take(&mut *u.borrow_mut()));
        let mut seen = std::collections::HashSet::new();
        uavs.retain(|r| seen.insert(windows::core::Interface::as_raw(r) as usize));
        let root = compute_root().ok_or("no compute root signature")?;
        let program = p.program(pso, &words)?;
        if async_pso() && capture.is_none() && program.native.lock().unwrap().result().is_none() {
            let (guest, queries, split, valid) = {
                let recording = s.rec.lock().unwrap();
                (recording.console_allocator != 0, recording.open_queries.len(), recording.barriers.has_open_transition(), recording.barriers.error.is_none())
            };
            crate::warn(format_args!("compute pipeline {pso:#x} retains native recording wait: list_type={} guest_allocator={guest} open_queries={queries} split_transition={split} valid_barriers={valid} snapshot_supported={} format_prepass={}", s.desc.list_type, compute_bindings::eligible(&p.t), expected.is_some()));
        }
        if let Some(capture) = capture {
            if expected.as_ref() == Some(&p.formats(&words)?) {
                if let Ok(recording) = compute_deferred::Recording::new(s.desc.list_type, pso) {
                    match capture.finish(&mut words) {
                        Ok(bindings) => {
                            let DispatchHow::Direct(x, y, z) = how else { unreachable!() };
                            let notes = take_bind_notes();
                            capture_note(kind, pso, &d, &format!("deferred native recording; {notes}"));
                            return recording.enqueue(s, &program, bindings, uavs, [x, y, z], notes);
                        }
                        Err(why) => crate::warn(format_args!("compute pipeline {pso:#x} retains its recording wait: {why}")),
                    }
                }
            }
        }
        let pc_pso = ComputeProgram::ready(pso, &program)?;
        let c = pc.constants(&words);
        let plan = match &how {
            DispatchHow::Direct(..) => None,
            DispatchHow::Indirect(call) => {
                let plan = indirect_plan(pc, s, call)?;
                for src in std::iter::once(&plan.args).chain(plan.count.as_ref()) {
                    if src.transition && uavs.iter().any(|u| u.as_raw() == src.resource.as_raw()) {
                        return Err("an indirect dispatch's argument or count buffer is one it writes".into());
                    }
                }
                Some(plan)
            }
        };
        crate::list::record_pipeline(s, &pc_pso, |l| {
            unsafe {
                l.SetDescriptorHeaps(&[Some(pc.views.clone()), Some(pc.samplers.clone())]);
                l.SetComputeRootSignature(root);
                l.SetPipelineState(&pc_pso);
                l.SetComputeRootConstantBufferView(0, c);
                let to: Vec<D3D12_RESOURCE_BARRIER> = uavs.iter().map(|r| crate::present::barrier(r, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)).collect();
                let back: Vec<D3D12_RESOURCE_BARRIER> = uavs.iter().map(|r| crate::present::barrier(r, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)).collect();
                if !to.is_empty() {
                    l.ResourceBarrier(&to);
                }
                let mut notes = take_bind_notes();
                match (&how, &plan) {
                    (DispatchHow::Indirect(_), Some(plan)) => {
                        record_indirect(l, plan, INDIRECT_DISPATCH_READ);
                        notes = format!("{}; {notes}", plan.describe());
                    }
                    (DispatchHow::Direct(x, y, z), _) => l.Dispatch(*x, *y, *z),
                    _ => unreachable!(),
                }
                capture_note(kind, pso, &d, &notes);
                crate::diagnose::piece_record(windows::core::Interface::as_raw(l) as usize, true, pso, notes);
                if let DispatchHow::Direct(x, y, z) = how {
                    crate::sched::piece_last_groups(windows::core::Interface::as_raw(l) as usize, x, y, z);
                }
                if let (DispatchHow::Indirect(_), Some(plan)) = (&how, &plan) {
                    let piece = windows::core::Interface::as_raw(l) as usize;
                    crate::sched::piece_last_indirect(piece);
                    crate::sched::piece_last_args(piece, &plan.args.resource, plan.args.offset, plan.args.va, plan.args.transition);
                }
                if !back.is_empty() {
                    l.ResourceBarrier(&back);
                }
            }
        })
        .ok_or_else(|| "the list has no PC piece recording".to_string())
    })();
    match ok {
        Ok(()) => {
            DISPATCHED.fetch_add(1, Relaxed);
            if matches!(how, DispatchHow::Indirect(_)) {
                INDIRECT_DISPATCHED.fetch_add(1, Relaxed);
            }
        }
        Err(why) => {
            NOT_DISPATCHED.fetch_add(1, Relaxed);
            note_skip(&format!("{kind}: {why}"));
            let unbound = if why.ends_with("could not be resolved") { LAST_BIND_FAILURE.with(|l| l.borrow().clone()) } else { String::new() };
            note_skipped(kind, pso, &d, &format!("{why} {unbound}"));
            static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
            let mut said = SAID.lock().unwrap();
            if said.len() < 10 && !said.contains(&why) {
                said.push(why.clone());
                crate::warn(format_args!("a{} {kind} is not run: {why}", if kind == "dispatch" { "" } else { "n" }));
            }
            drop(said);
            static BY_MODULE: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
            let m = caller_module();
            let mut g = BY_MODULE.lock().unwrap();
            let n = g.get_or_insert_with(HashMap::new).entry(m.clone()).or_insert(0);
            *n += 1;
            if n.is_power_of_two() {
                crate::warn(format_args!("dispatches not run, issued from {m}: {n} so far (latest: {why})"));
            }
        }
    }
}

fn caller_module() -> String {
    let mut frames = [std::ptr::null_mut(); 16];
    unsafe {
        let n = windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(1, 16, frames.as_mut_ptr(), std::ptr::null_mut()) as usize;
        let mut own = std::ptr::null_mut();
        windows_sys::Win32::System::LibraryLoader::GetModuleHandleExW(0x4 | 0x2, caller_module as *const () as *const u16, &mut own);
        for f in &frames[..n] {
            let mut m = std::ptr::null_mut();
            if windows_sys::Win32::System::LibraryLoader::GetModuleHandleExW(0x4 | 0x2, *f as *const u16, &mut m) != 0 && m != own {
                let mut name = [0u16; 260];
                let k = windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(m, name.as_mut_ptr(), 260) as usize;
                let path = String::from_utf16_lossy(&name[..k]);
                return path.rsplit('\\').next().unwrap_or(&path).to_owned();
            }
            if m.is_null() {
                return format!("a mapped image near {:#x}", (*f as usize) & !0xFFFF);
            }
        }
        "unknown".into()
    }
}

pub fn caller_addresses(want: usize) -> Vec<usize> {
    let mut frames = [std::ptr::null_mut(); 24];
    let mut out = Vec::new();
    unsafe {
        let n = windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(1, 24, frames.as_mut_ptr(), std::ptr::null_mut()) as usize;
        let mut own = std::ptr::null_mut();
        windows_sys::Win32::System::LibraryLoader::GetModuleHandleExW(0x4 | 0x2, caller_addresses as *const () as *const u16, &mut own);
        for f in &frames[..n] {
            let mut m = std::ptr::null_mut();
            let found = windows_sys::Win32::System::LibraryLoader::GetModuleHandleExW(0x4 | 0x2, *f as *const u16, &mut m) != 0;
            if !(found && m == own) && out.len() < want {
                out.push(*f as usize);
            }
        }
    }
    out
}

static GPU_TEXTURES: Mutex<Option<std::collections::HashSet<usize>>> = Mutex::new(None);

fn is_gpu_texture(r: usize) -> bool {
    GPU_TEXTURES.lock().unwrap().as_ref().is_some_and(|m| m.contains(&r))
}

#[repr(C)]
pub struct CopyLocation {
    pub resource: *mut Header,
    pub ty: u32,
    pub _pad: u32,
    pub offset: u64,
    pub format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub row_pitch: u32,
}

fn copy_location(pc: &Pc, list: &crate::list::State, loc: &CopyLocation, dst: bool) -> Result<(D3D12_TEXTURE_COPY_LOCATION, Option<ID3D12Resource>), String> {
    if loc.resource.is_null() {
        return Err("a copy location with no resource".into());
    }
    let r = loc.resource;
    let buffer = unsafe { crate::resource::state(r) }.desc.dimension == 1;
    if (loc.ty == 0 && buffer) || (loc.ty == 1 && !buffer) {
        return Err(format!("a copy location of type {} on a {}", loc.ty, if buffer { "buffer" } else { "texture" }));
    }
    match loc.ty {
        0 => {
            let pc_res = unsafe { crate::resource::pc_resource(r) }.ok_or("a copied texture with no PC resource")?;
            if !dst {
                pc.fill_texture(r as usize, list);
            }
            let l = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(&pc_res) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: loc.offset as u32 },
            };
            Ok((l, Some(pc_res)))
        }
        1 => {
            if loc.row_pitch % 256 != 0 {
                return Err(format!("a footprint row pitch of {} bytes (the PC needs multiples of 256)", loc.row_pitch));
            }
            let fmt = crate::formats::resource_format(loc.format);
            let footprint = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT(fmt as i32), Width: loc.width, Height: loc.height, Depth: loc.depth.max(1), RowPitch: loc.row_pitch };
            let block = matches!(loc.format, 70..=84 | 94..=99);
            let rows = if block { loc.height.div_ceil(4) } else { loc.height } as u64;
            let st = unsafe { crate::resource::state(r) };
            let bytes = if dst && st.committed_heap_type == Some(3) && loc.depth == 1 {
                readback_texel_bytes(loc.format)
                    .and_then(|texel| u64::from(loc.width).checked_mul(texel))
                    .and_then(|row| crate::query::ReadbackRows::new(row, u64::from(loc.row_pitch), loc.height))
                    .map(crate::query::ReadbackRows::span)
            } else {
                None
            }.or_else(|| u64::from(loc.row_pitch).checked_mul(rows)?.checked_mul(u64::from(loc.depth.max(1))))
                .ok_or("copy footprint size overflow")?;
            if loc.offset.checked_add(bytes).is_none_or(|end| end > st.desc.width) {
                return Err(format!("a footprint of {bytes} bytes at {} past its buffer's {} bytes", loc.offset, st.desc.width));
            }
            let (res, offset, barrier) = if dst {
                let b = pc.gpu_own(r, list)?;
                (b.clone(), loc.offset, Some(b))
            } else if is_gpu_written(r) {
                let b = unsafe { crate::resource::pc_resource(r) }.ok_or("a GPU-written buffer with no PC resource")?;
                (b.clone(), loc.offset, Some(b))
            } else {
                let at = pc.upload_aligned(st.va + loc.offset, bytes, 512).ok_or("a footprint too big for the ring")?;
                (pc.ring.clone(), at, None)
            };
            let l = D3D12_TEXTURE_COPY_LOCATION {
                pResource: unsafe { std::mem::transmute_copy(&res) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: offset, Footprint: footprint } },
            };
            Ok((l, barrier))
        }
        t => Err(format!("a copy location of type {t}")),
    }
}

fn copy_said(what: &str, why: &str) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap();
    let key = format!("{what}: {why}");
    if said.len() < 12 && !said.contains(&key) {
        said.push(key.clone());
        crate::warn(format_args!("a {key}"));
    }
}

pub fn copy_flag_names(flags: u32) -> String {
    if flags == 0 {
        return "NONE".into();
    }
    let mut n: Vec<String> = Vec::new();
    if flags & 0x10 != 0 {
        n.push("RESUMMARIZE_HTILE".into());
    }
    match flags & 0x60 {
        0x20 => n.push("FORCE_DECOMPRESS_EXPAND_COLOR/DEPTH".into()),
        0x40 => n.push("FORCE_DECOMPRESS_EXPAND_STENCIL".into()),
        0x60 => n.push("FORCE_DECOMPRESS".into()),
        _ => {}
    }
    match flags & COPY_SAMPLE_FIELD {
        0 => {}
        COPY_DEPTH_TO_RED => n.push("COPY_DEPTH_SAMPLE_TO_RED".into()),
        0x100 => n.push("COPY_STENCIL_SAMPLE_TO_RED".into()),
        0x180 => n.push("COPY_STENCIL_SAMPLE_TO_GREEN".into()),
        0x200 => n.push("COPY_DEPTH_STENCIL_SAMPLES_TO_RED_GREEN".into()),
        other => n.push(format!("sample-copy field {other:#x} (no name)")),
    }
    if flags & 0x400 != 0 {
        n.push("FORCE_PROPAGATE_COLOR_CLEAR/INVALIDATE_HTILE".into());
    }
    if flags & 0x800 != 0 {
        n.push("FORCE_GATHER_COLOR_FMASK/USE_CP_DMA".into());
    }
    if flags & 0x1000 != 0 {
        n.push("FORCE_ELIMINATE_DCC".into());
    }
    if flags & !0x1FF0 != 0 {
        n.push(format!("bits {:#x} (no name)", flags & !0x1FF0));
    }
    n.join(" | ")
}

pub const COPY_SAMPLE_FIELD: u32 = 0x380;
pub const COPY_DEPTH_TO_RED: u32 = 0x80;

fn copy_kind(call: &'static str, flags: u32, a: u32, b: u32, made: bool) {
    static KINDS: Mutex<Vec<((&'static str, u32, u32, u32), [u64; 2])>> = Mutex::new(Vec::new());
    let mut kinds = KINDS.lock().unwrap();
    let key = (call, flags, a, b);
    let k = match kinds.iter().position(|(k, _)| *k == key) {
        Some(k) => k,
        None if kinds.len() < 256 => {
            kinds.push((key, [0, 0]));
            kinds.len() - 1
        }
        None => return,
    };
    kinds[k].1[!made as usize] += 1;
    let [m, r] = kinds[k].1;
    if matches!(m + r, 1 | 1_000 | 100_000) {
        crate::warn(format_args!("copy kind: {call} flags {flags:#x} ({}) source format {a} -> destination format {b}: {m} made, {r} refused so far (frame {})", copy_flag_names(flags), crate::present::PRESENTS.load(Relaxed)));
    }
}

fn copy_side(loc: &CopyLocation) -> String {
    match loc.ty {
        0 => format!("subresource {}", loc.offset as u32),
        1 => format!("footprint format {} {}x{}x{} pitch {} at byte {}", loc.format, loc.width, loc.height, loc.depth, loc.row_pitch, loc.offset),
        t => format!("location type {t}"),
    }
}

fn copy_name(r: *mut Header) -> String {
    if r.is_null() { "null".into() } else { note_resource(r as usize) }
}

pub static COPIES: AtomicU64 = AtomicU64::new(0);
pub static COPIES_REFUSED: AtomicU64 = AtomicU64::new(0);

fn copy_formats(a: u32, b: u32) -> Option<u32> {
    if a == b {
        return Some(1);
    }
    const GROUPS: [(u32, u32); 23] = [(1, 4), (5, 8), (9, 14), (15, 18), (23, 25), (27, 32), (33, 38), (39, 43), (48, 52), (53, 59), (60, 64), (70, 72), (73, 75), (76, 78), (79, 81), (82, 84), (87, 87), (90, 91), (88, 88), (92, 93), (94, 96), (97, 99), (100, 100)];
    let depth = |f: u32| matches!(f, 20 | 40 | 45 | 55);
    let group = |f: u32| GROUPS.iter().position(|&(lo, hi)| f >= lo && f <= hi);
    if !depth(a) && !depth(b) && group(a).is_some() && group(a) == group(b) {
        return Some(1);
    }
    let raw64 = |f: u32| matches!(f, 12 | 14 | 17 | 18);
    let bc64 = |f: u32| matches!(f, 71 | 72 | 80 | 81);
    let raw128 = |f: u32| matches!(f, 3 | 4);
    let bc128 = |f: u32| matches!(f, 74 | 75 | 77 | 78 | 83 | 84);
    if (raw64(a) && bc64(b)) || (raw128(a) && bc128(b)) {
        return Some(4);
    }
    if (bc64(a) && raw64(b)) || (bc128(a) && raw128(b)) {
        return Some(4);
    }
    if (matches!(a, 42 | 43) && b == 67) || (a == 67 && matches!(b, 42 | 43)) {
        return Some(1);
    }
    None
}

pub enum CopyWay {
    Direct,
    ThroughBuffer(ThroughBuffer),
}

#[derive(Clone, Copy)]
pub struct ThroughBuffer {
    pub first: D3D12_SUBRESOURCE_FOOTPRINT,
    pub second: D3D12_SUBRESOURCE_FOOTPRINT,
    pub scale: u32,
    pub bytes: u64,
}

#[allow(clippy::too_many_arguments)]
pub fn copy_way(dev: &ID3D12Device, src: &D3D12_RESOURCE_DESC, src_sub: u32, dst: &D3D12_RESOURCE_DESC, dst_sub: u32, flags: u32, at: (u32, u32, u32), src_box: Option<&D3D12_BOX>) -> Result<CopyWay, String> {
    let (a, b) = (src.Format.0 as u32, dst.Format.0 as u32);
    let field = flags & COPY_SAMPLE_FIELD;
    if !matches!(field, 0 | COPY_DEPTH_TO_RED) {
        return Err(format!("texture copy with flags {flags:#x} ({}) between PC formats {a} and {b}: a stencil sample into one colour channel is not a D3D12 copy (it needs a shader pass: not written)", copy_flag_names(flags)));
    }
    if src.SampleDesc.Count.max(1) != dst.SampleDesc.Count.max(1) {
        return Err(format!("texture copy from a {}-sample texture to a {}-sample one (PC formats {a} -> {b}): the PC fails the whole list for it; sample 0 of a multisampled buffer needs a resolve or a shader pass (not written)", src.SampleDesc.Count, dst.SampleDesc.Count));
    }
    let Some(scale) = copy_pair_new(a, b) else {
        return match copy_formats(a, b) {
            Some(_) => Ok(CopyWay::Direct),
            None => Err(format!("texture copy between PC formats {a} and {b} (not a D3D12 copy pair)")),
        };
    };
    let subresources = |d: &D3D12_RESOURCE_DESC| d.MipLevels.max(1) as u32 * if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { d.DepthOrArraySize.max(1) as u32 };
    if matches!(a, 19 | 20) {
        if src.SampleDesc.Count > 1 {
            return Err(format!("texture copy of the depth of a {}-sample buffer (PC formats {a} -> {b}): sample 0 of a multisampled depth buffer needs a resolve or a shader pass, a D3D12 copy cannot take one sample (not written)", src.SampleDesc.Count));
        }
        if src_sub >= subresources(src) {
            return Err(format!("texture copy from subresource {src_sub} of a depth + stencil buffer with {} depth subresources (the PC's stencil plane) into PC format {b}", subresources(src)));
        }
    }
    static THROUGH: OnceLock<bool> = OnceLock::new();
    if *THROUGH.get_or_init(|| std::env::var("BLACKBEBE_COPIES_THROUGH_BUFFER").is_ok_and(|v| v == "1")) {
        return through_buffer_plan(dev, src, src_sub, dst, dst_sub, scale, at, src_box).map(CopyWay::ThroughBuffer);
    }
    Ok(CopyWay::Direct)
}

pub fn copy_pair_new(a: u32, b: u32) -> Option<u32> {
    match (a, b) {
        (19 | 20, 39 | 41) => Some(1),
        (3 | 4, 95 | 97..=99) => Some(4),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn through_buffer_plan(dev: &ID3D12Device, src: &D3D12_RESOURCE_DESC, src_sub: u32, dst: &D3D12_RESOURCE_DESC, dst_sub: u32, scale: u32, at: (u32, u32, u32), src_box: Option<&D3D12_BOX>) -> Result<ThroughBuffer, String> {
    let (a, b) = (src.Format.0 as u32, dst.Format.0 as u32);
    let footprint = |d: &D3D12_RESOURCE_DESC, sub: u32| {
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        unsafe { dev.GetCopyableFootprints(d, sub, 1, 0, Some(&mut fp), None, None, Some(&mut total)) };
        (fp.Footprint, total)
    };
    let (first, bytes) = footprint(src, src_sub);
    let (dfp, dbytes) = footprint(dst, dst_sub);
    if bytes == 0 || bytes == u64::MAX || dbytes == 0 || dbytes == u64::MAX {
        return Err(format!("texture copy between PC formats {a} and {b}: the PC gives no footprint for subresource {src_sub} or {dst_sub}"));
    }
    let mip = dst_sub % dst.MipLevels.max(1) as u32;
    let (dw, dh) = (((dst.Width >> mip).max(1)) as u32, (dst.Height >> mip).max(1));
    let dd = if dst.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { (dst.DepthOrArraySize as u32 >> mip).max(1) } else { 1 };
    let whole = D3D12_BOX { left: 0, top: 0, front: 0, right: first.Width, bottom: first.Height, back: first.Depth };
    let bx = src_box.unwrap_or(&whole);
    if bx.left >= bx.right || bx.top >= bx.bottom || bx.front >= bx.back || bx.right > first.Width || bx.bottom > first.Height || bx.back > first.Depth {
        return Err(format!("texture copy of box {},{},{} to {},{},{} out of a {}x{}x{} subresource (PC formats {a} -> {b})", bx.left, bx.top, bx.front, bx.right, bx.bottom, bx.back, first.Width, first.Height, first.Depth));
    }
    let (w, h, d) = ((bx.right - bx.left) as u64 * scale as u64, (bx.bottom - bx.top) as u64 * scale as u64, (bx.back - bx.front) as u64);
    if at.0 as u64 + w > dw as u64 || at.1 as u64 + h > dh as u64 || at.2 as u64 + d > dd as u64 {
        return Err(format!("texture copy of {w}x{h}x{d} texels to {},{},{} of a {dw}x{dh}x{dd} subresource (PC formats {a} -> {b}): past its edge", at.0, at.1, at.2));
    }
    if scale == 4 && (at.0 % 4 != 0 || at.1 % 4 != 0) {
        return Err(format!("texture copy of blocks to {},{} (not a block corner; PC formats {a} -> {b})", at.0, at.1));
    }
    let second = D3D12_SUBRESOURCE_FOOTPRINT { Format: dfp.Format, Width: first.Width * scale, Height: first.Height * scale, Depth: first.Depth, RowPitch: first.RowPitch };
    Ok(ThroughBuffer { first, second, scale, bytes })
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn record_through_buffer(l: &ID3D12GraphicsCommandList, src: &ID3D12Resource, src_sub: u32, dst: &ID3D12Resource, dst_sub: u32, at: (u32, u32, u32), src_box: Option<&D3D12_BOX>, mid: &ID3D12Resource, plan: &ThroughBuffer) {
    unsafe {
        let texture = |r: &ID3D12Resource, sub: u32| D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(r), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub } };
        let buffer = |f: D3D12_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(mid), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: f } } };
        l.ResourceBarrier(&[crate::present::barrier(mid, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
        l.CopyTextureRegion(&buffer(plan.first), 0, 0, 0, &texture(src, src_sub), None);
        l.ResourceBarrier(&[crate::present::barrier(mid, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        let k = plan.scale;
        let b = src_box.map(|b| D3D12_BOX { left: b.left * k, top: b.top * k, front: b.front, right: b.right * k, bottom: b.bottom * k, back: b.back });
        l.CopyTextureRegion(&texture(dst, dst_sub), at.0, at.1, at.2, &buffer(plan.second), b.as_ref().map(|b| b as *const _));
        l.ResourceBarrier(&[crate::present::barrier(mid, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
    }
}

fn copy_mid(bytes: u64) -> Result<ID3D12Resource, String> {
    static MID: Mutex<Vec<(u64, ID3D12Resource)>> = Mutex::new(Vec::new());
    let want = bytes.next_multiple_of(65536);
    let mut mid = MID.lock().unwrap();
    if let Some((_, r)) = mid.iter().find(|(n, _)| *n == want) {
        return Ok(r.clone());
    }
    let device = crate::device::device().ok_or("no device")?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: want, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { crate::device::state(device).pc.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r) }.map_err(|e| format!("an intermediate copy buffer of {want} bytes: {e}"))?;
    let r = r.ok_or("an intermediate copy buffer was not made")?;
    crate::warn(format_args!("copies: an intermediate buffer of {want} bytes made ({} so far)", mid.len() + 1));
    mid.push((want, r.clone()));
    Ok(r)
}

pub static COPIES_THROUGH_BUFFER: AtomicU64 = AtomicU64::new(0);
pub static COPY_BUFFER_BYTES: AtomicU64 = AtomicU64::new(0);

fn region_subresources(same: bool, src: Option<u32>, dst: Option<u32>) -> Result<(u32, u32), &'static str> {
    if same && (src.is_none() || dst.is_none() || src == dst) {
        return Err("a texture region copy uses the same host subresource for source and destination");
    }
    Ok((src.unwrap_or(D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES), dst.unwrap_or(D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES)))
}

fn copy_state_barrier(r: &ID3D12Resource, subresource: u32, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    let mut barrier = crate::present::barrier(r, before, after);
    unsafe { (*barrier.Anonymous.Transition).Subresource = subresource; }
    barrier
}

fn readback_texel_bytes(format: u32) -> Option<u64> {
    Some(match format {
        2..=4 => 16,
        6..=8 => 12,
        10..=14 | 16..=18 => 8,
        24..=26 | 28..=32 | 34..=38 | 41..=43 | 67 | 87 | 91 => 4,
        49..=52 | 54 | 56..=59 | 85 | 86 | 115 => 2,
        61..=65 => 1,
        _ => return None,
    })
}

fn readback_region_rows(
    source: (u32, u32),
    at: (u32, u32, u32),
    src_box: Option<&D3D12_BOX>,
    dst: &CopyLocation,
    texel: u64,
) -> Option<(u64, crate::query::ReadbackRows)> {
    if dst.depth != 1 || at.2 != 0 || !dst.offset.is_multiple_of(512) || !dst.row_pitch.is_multiple_of(256)
        || u64::from(dst.width).checked_mul(texel)? > u64::from(dst.row_pitch) {
        return None;
    }
    let (width, height) = match src_box {
        None => source,
        Some(b) if b.front == 0 && b.back == 1 && b.right <= source.0 && b.bottom <= source.1 =>
            (b.right.checked_sub(b.left)?, b.bottom.checked_sub(b.top)?),
        _ => return None,
    };
    if at.0.checked_add(width)? > dst.width || at.1.checked_add(height)? > dst.height {
        return None;
    }
    let pitch = u64::from(dst.row_pitch);
    let offset = dst.offset.checked_add(u64::from(at.1).checked_mul(pitch)?)?.checked_add(u64::from(at.0).checked_mul(texel)?)?;
    let rows = crate::query::ReadbackRows::new(u64::from(width).checked_mul(texel)?, pitch, height)?;
    (rows.span() <= READ_BACK_MAX).then_some((offset, rows))
}

fn texture_readback_rows(
    dev: &ID3D12Device,
    source: &ID3D12Resource,
    subresource: u32,
    dst: &CopyLocation,
    at: (u32, u32, u32),
    src_box: Option<&D3D12_BOX>,
) -> Option<(u64, crate::query::ReadbackRows)> {
    let desc = unsafe { source.GetDesc() };
    let texel = readback_texel_bytes(dst.format)?;
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.SampleDesc.Count != 1
        || desc.Format.0 as u32 != dst.format
        || subresource >= u32::from(desc.MipLevels) * u32::from(desc.DepthOrArraySize) {
        return None;
    }
    let mut format = D3D12_FEATURE_DATA_FORMAT_INFO { Format: desc.Format, ..Default::default() };
    unsafe { dev.CheckFeatureSupport(D3D12_FEATURE_FORMAT_INFO, (&mut format as *mut D3D12_FEATURE_DATA_FORMAT_INFO).cast(), std::mem::size_of_val(&format) as u32) }.ok()?;
    if format.PlaneCount != 1 { return None; }
    let (mut fp, mut rows, mut row_bytes) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0, 0);
    unsafe { dev.GetCopyableFootprints(&desc, subresource, 1, 0, Some(&mut fp), Some(&mut rows), Some(&mut row_bytes), None) };
    if fp.Footprint.Format != desc.Format || rows != fp.Footprint.Height || fp.Footprint.Depth != 1
        || row_bytes != u64::from(fp.Footprint.Width).checked_mul(texel)? {
        return None;
    }
    readback_region_rows((fp.Footprint.Width, rows), at, src_box, dst, texel)
}

pub fn copy_texture_region(list: *mut Header, dst: &CopyLocation, x: u32, y: u32, z: u32, src: &CopyLocation, src_box: Option<&D3D12_BOX>, flags: u32) {
    let s = unsafe { crate::list::state(list) };
    let mut back_to_title: Option<(ID3D12Resource, u64, u64, u64)> = None;
    let mut exact_readback = None;
    let mut formats = (0u32, 0u32);
    let mut through_bytes = 0u64;
    let ok = (|| -> Result<(), String> {
        let pc = pc().ok_or("no PC heaps")?;
        let (sl, sb) = copy_location(pc, s, src, false)?;
        let (dl, db) = copy_location(pc, s, dst, true)?;
        let same = sb.as_ref().zip(db.as_ref()).is_some_and(|(a, b)| a.as_raw() == b.as_raw());
        let src_sub = (src.ty == 0).then_some(src.offset as u32);
        let dst_sub = (dst.ty == 0).then_some(dst.offset as u32);
        let (src_sub, dst_sub) = region_subresources(same, src_sub, dst_sub)?;
        let side = |l: &D3D12_TEXTURE_COPY_LOCATION, r: &Option<ID3D12Resource>| unsafe {
            match (l.Type, r) {
                (D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Some(r)) => r.GetDesc().Format.0 as u32,
                (D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, _) => l.Anonymous.PlacedFootprint.Footprint.Format.0 as u32,
                _ => 0,
            }
        };
        formats = (side(&sl, &sb), side(&dl, &db));
        if let (1, Some(b)) = (dst.ty, &db) {
            let block = matches!(dst.format, 70..=84 | 94..=99);
            let rows = if block { dst.height.div_ceil(4) } else { dst.height } as u64;
            let bytes = dst.row_pitch as u64 * rows * dst.depth.max(1) as u64;
            let dst_state = unsafe { crate::resource::state(dst.resource) };
            let va = dst_state.va;
            if dst_state.committed_heap_type == Some(3) && src.ty == 0 && flags == 0 {
                exact_readback = sb.as_ref().and_then(|source| {
                    let device = crate::device::device()?;
                    let (offset, rows) = texture_readback_rows(unsafe { &crate::device::state(device).pc }, source, src.offset as u32, dst, (x, y, z), src_box)?;
                    if offset.checked_add(rows.span())? > dst_state.desc.width { return None; }
                    Some((b.clone(), offset, rows, va.checked_add(offset)?))
                });
            }
            if bytes > 0 && bytes <= READ_BACK_MAX && dst.offset.checked_add(bytes).is_some_and(|end| end <= dst_state.desc.width) {
                if let Some(title) = va.checked_add(dst.offset) {
                    back_to_title = Some((b.clone(), dst.offset, bytes, title));
                }
            }
        }
        let mut through: Option<(ThroughBuffer, ID3D12Resource)> = None;
        if let (Some(a), Some(b), 0, 0) = (&sb, &db, src.ty, dst.ty) {
            let device = crate::device::device().ok_or("no device")?;
            let way = unsafe { copy_way(&crate::device::state(device).pc, &a.GetDesc(), src.offset as u32, &b.GetDesc(), dst.offset as u32, flags, (x, y, z), src_box) }?;
            if let CopyWay::ThroughBuffer(plan) = way {
                through = Some((plan, copy_mid(plan.bytes)?));
            }
        }
        if let Some((plan, _)) = &through {
            through_bytes = plan.bytes;
        }
        crate::list::with_current(s, |l| {
            unsafe {
                let mut to = Vec::new();
                let mut back = Vec::new();
                if let Some(r) = &sb {
                    to.push(copy_state_barrier(r, src_sub, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE));
                    back.push(copy_state_barrier(r, src_sub, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON));
                }
                if let Some(r) = &db {
                    to.push(copy_state_barrier(r, dst_sub, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST));
                    back.push(copy_state_barrier(r, dst_sub, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON));
                }
                if !to.is_empty() {
                    l.ResourceBarrier(&to);
                }
                match (&through, &sb, &db) {
                    (Some((plan, mid)), Some(a), Some(b)) => record_through_buffer(l, a, src.offset as u32, b, dst.offset as u32, (x, y, z), src_box, mid, plan),
                    _ => l.CopyTextureRegion(&dl, x, y, z, &sl, src_box.map(|b| b as *const _)),
                }
                crate::sched::piece_other(windows::core::Interface::as_raw(l) as usize, "CopyTextureRegion (title call)", 1);
                if !back.is_empty() {
                    l.ResourceBarrier(&back);
                }
            }
        })
        .ok_or_else(|| "the list has no PC piece recording".to_string())?;
        if dst.ty == 0 {
            GPU_TEXTURES.lock().unwrap().get_or_insert_with(Default::default).insert(dst.resource as usize);
        }
        Ok(())
    })();
    copy_kind("CopyTextureRegionX", flags, formats.0, formats.1, ok.is_ok());
    if ok.is_ok() && through_bytes != 0 {
        COPIES_THROUGH_BUFFER.fetch_add(1, Relaxed);
        COPY_BUFFER_BYTES.fetch_add(through_bytes, Relaxed);
    }
    if crate::framenotes::on() {
        let by = if through_bytes != 0 { format!(", through a buffer ({through_bytes} bytes)") } else { String::new() };
        let what = format!("{} -> {} at {x},{y},{z}, box {}, flags {flags:#x} ({}){by}", copy_side(src), copy_side(dst), src_box.map(|b| format!("{},{},{} to {},{},{}", b.left, b.top, b.front, b.right, b.bottom, b.back)).unwrap_or_else(|| "whole".into()), copy_flag_names(flags));
        let (a, b) = (copy_name(src.resource), copy_name(dst.resource));
        match &ok {
            Ok(()) => crate::framenotes::note(format!("copy from {a} to {b}: {what}")),
            Err(why) => crate::framenotes::note(format!("skipped copy from {a} to {b}: {why}; {what}")),
        }
    }
    match ok {
        Ok(()) => {
            COPIES.fetch_add(1, Relaxed);
            crate::diagnose::removed_at(|| format!("recording CopyTextureRegion (destination type {} format {} {}x{}x{} at {x},{y},{z}; source type {} format {} {}x{}x{}; box {:?})", dst.ty, dst.format, dst.width, dst.height, dst.depth, src.ty, src.format, src.width, src.height, src.depth, src_box.map(|b| (b.left, b.top, b.front, b.right, b.bottom, b.back))));
            if let Some((_, offset, bytes, title)) = &back_to_title {
                static SEEN: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
                let key = (*title, *bytes);
                let mut seen = SEEN.lock().unwrap();
                if !seen.contains(&key) && seen.len() < 32 {
                    seen.push(key);
                    let sd = unsafe { crate::resource::state(src.resource).desc };
                    crate::warn(format_args!("a texture copy into the title's buffer: source {}x{}x{} format {}, {bytes} bytes at buffer offset {offset} = title address {title:#x}, frame {}; callers {:x?}", sd.width, sd.height, sd.depth_or_array_size, sd.format, crate::present::PRESENTS.load(Relaxed), caller_addresses(8)));
                }
            }
            if let Some((pc_buffer, offset, rows, title)) = exact_readback {
                back_to_title = None;
                match crate::query::enqueue_guest_buffer_readback(s, dst.resource, pc_buffer, offset, rows) {
                    Ok(()) => {
                        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                        if !SAID.swap(true, Relaxed) {
                            let bytes = rows.payload();
                            crate::warn(format_args!("queued {bytes} texture bytes for committed READBACK memory at {title:#x}"));
                        }
                    }
                    Err(why) => crate::warn(format_args!("texture was not queued for committed READBACK memory at {title:#x}: {why}")),
                }
            }
            if back_to_title.is_some() && !crate::query::copy_back("textures") {
                static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    crate::warn(format_args!("texture copies into the title's buffers are not copied back to its memory (BLACKBEBE_COPY_BACK=1 or =textures turns it on)"));
                }
                back_to_title = None;
            }
            if let Some((pc_buffer, offset, bytes, title)) = back_to_title {
                if let Some(rb) = crate::query::read_back_buffer(bytes) {
                    let recorded = crate::list::with_current(s, |l| unsafe {
                        l.ResourceBarrier(&[crate::present::barrier(&pc_buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                        l.CopyBufferRegion(&rb, 0, &pc_buffer, offset, bytes);
                        crate::sched::piece_other(windows::core::Interface::as_raw(l) as usize, "read-back copy of a GPU buffer (bytes)", bytes);
                        l.ResourceBarrier(&[crate::present::barrier(&pc_buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                    });
                    if recorded.is_some() {
                        {
                            static SEEN: Mutex<Vec<(u32, u32, u32, u64)>> = Mutex::new(Vec::new());
                            let sd = unsafe { crate::resource::state(src.resource).desc };
                            let key = (sd.format, sd.width as u32, sd.height, bytes);
                            let mut seen = SEEN.lock().unwrap();
                            if !seen.contains(&key) && seen.len() < 64 {
                                seen.push(key);
                                crate::warn(format_args!("a texture copy handed back to the title: source {} ({}x{}x{} format {}, subresource {}), footprint format {} {}x{}, {bytes} bytes to title address {title:#x}, frame {}", note_resource(src.resource as usize), sd.width, sd.height, sd.depth_or_array_size, sd.format, src.offset as u32, dst.format, dst.width, dst.height, crate::present::PRESENTS.load(Relaxed)));
                            }
                        }
                        if crate::framenotes::on() {
                            crate::framenotes::note(format!("copy-back from {} -> {bytes} bytes of the title's memory at {title:#x}", note_resource(src.resource as usize)));
                        }
                        READ_BACKS.fetch_add(1, Relaxed);
                        crate::list::push(list, crate::sched::Op::ReadBack { from: rb, bytes, dst: title });
                    }
                }
            }
        }
        Err(why) => {
            COPIES_REFUSED.fetch_add(1, Relaxed);
            copy_said("texture region copy is not made", &why);
        }
    }
}

pub static READ_BACKS: AtomicU64 = AtomicU64::new(0);
const READ_BACK_MAX: u64 = 64 << 20;

pub fn copy_resource(list: *mut Header, dst: *mut Header, src: *mut Header, flags: u32) {
    let s = unsafe { crate::list::state(list) };
    let mut formats = (0u32, 0u32);
    let mut through_bytes = 0u64;
    let ok = (|| -> Result<(), String> {
        let pc = pc().ok_or("no PC heaps")?;
        let (a, b) = unsafe { (crate::resource::pc_resource(src), crate::resource::pc_resource(dst)) };
        let (a, b) = (a.ok_or("a copied resource with no PC resource")?, b.ok_or("a copy target with no PC resource")?);
        let (da, db) = unsafe { (a.GetDesc(), b.GetDesc()) };
        formats = (da.Format.0 as u32, db.Format.0 as u32);
        let same_shape = |k: u64| da.Width * k == db.Width && da.Height as u64 * k == db.Height as u64 || da.Width == db.Width * k && da.Height as u64 == db.Height as u64 * k;
        let ok = match copy_formats(da.Format.0 as u32, db.Format.0 as u32) {
            Some(k) => same_shape(k as u64) && (da.DepthOrArraySize, da.MipLevels, da.Dimension.0) == (db.DepthOrArraySize, db.MipLevels, db.Dimension.0),
            None => false,
        };
        let mut each: Vec<(u32, Option<(ThroughBuffer, ID3D12Resource)>)> = Vec::new();
        if !ok {
            let shapes = format!("{}x{}x{} mips {} format {} -> {}x{}x{} mips {} format {}", da.Width, da.Height, da.DepthOrArraySize, da.MipLevels, da.Format.0, db.Width, db.Height, db.DepthOrArraySize, db.MipLevels, db.Format.0);
            let k = copy_pair_new(da.Format.0 as u32, db.Format.0 as u32).unwrap_or(1) as u64;
            if (da.DepthOrArraySize, da.MipLevels, da.Dimension.0) != (db.DepthOrArraySize, db.MipLevels, db.Dimension.0) || da.Width * k != db.Width || da.Height as u64 * k != db.Height as u64 {
                return Err(format!("resources of different PC shapes ({shapes})"));
            }
            let device = crate::device::device().ok_or("no device")?;
            let subresources = da.MipLevels.max(1) as u32 * if da.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { da.DepthOrArraySize.max(1) as u32 };
            for i in 0..subresources {
                match copy_way(unsafe { &crate::device::state(device).pc }, &da, i, &db, i, flags, (0, 0, 0), None) {
                    Ok(CopyWay::ThroughBuffer(plan)) => each.push((i, Some((plan, copy_mid(plan.bytes)?)))),
                    Ok(CopyWay::Direct) if copy_pair_new(da.Format.0 as u32, db.Format.0 as u32).is_some() => each.push((i, None)),
                    Ok(CopyWay::Direct) => return Err(format!("resources of different PC shapes ({shapes})")),
                    Err(why) => return Err(format!("{why} (resource copy {shapes}, subresource {i})")),
                }
            }
            through_bytes = each.iter().filter_map(|(_, t)| t.as_ref().map(|(p, _)| p.bytes)).sum();
        }
        pc.fill_texture(src as usize, s);
        crate::list::with_current(s, |l| {
            unsafe {
                l.ResourceBarrier(&[crate::present::barrier(&a, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE), crate::present::barrier(&b, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                if each.is_empty() {
                    l.CopyResource(&b, &a);
                }
                crate::sched::piece_other(windows::core::Interface::as_raw(l) as usize, "CopyResource (title call; subresources copied one by one)", each.len() as u64);
                for (i, way) in &each {
                    match way {
                        Some((plan, mid)) => record_through_buffer(l, &a, *i, &b, *i, (0, 0, 0), None, mid, plan),
                        None => {
                            let side = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(r), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: *i } };
                            l.CopyTextureRegion(&side(&b), 0, 0, 0, &side(&a), None);
                        }
                    }
                }
                l.ResourceBarrier(&[crate::present::barrier(&a, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON), crate::present::barrier(&b, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
        })
        .ok_or_else(|| "the list has no PC piece recording".to_string())?;
        GPU_TEXTURES.lock().unwrap().get_or_insert_with(Default::default).insert(dst as usize);
        Ok(())
    })();
    copy_kind("CopyResourceX", flags, formats.0, formats.1, ok.is_ok());
    if ok.is_ok() && through_bytes != 0 {
        COPIES_THROUGH_BUFFER.fetch_add(1, Relaxed);
        COPY_BUFFER_BYTES.fetch_add(through_bytes, Relaxed);
    }
    if crate::framenotes::on() {
        let (a, b) = (copy_name(src), copy_name(dst));
        let by = if through_bytes != 0 { format!(", through a buffer ({through_bytes} bytes)") } else { String::new() };
        match &ok {
            Ok(()) => crate::framenotes::note(format!("copy from {a} to {b}: whole resource, flags {flags:#x} ({}){by}", copy_flag_names(flags))),
            Err(why) => crate::framenotes::note(format!("skipped copy from {a} to {b}: {why}; whole resource, flags {flags:#x} ({})", copy_flag_names(flags))),
        }
    }
    match ok {
        Ok(()) => {
            COPIES.fetch_add(1, Relaxed);
        }
        Err(why) => {
            COPIES_REFUSED.fetch_add(1, Relaxed);
            copy_said("resource copy is not made", &why);
        }
    }
}

pub fn copy_buffer_gpu(list: *mut Header, dst: *mut Header, src: *mut Header) {
    let bytes = unsafe { crate::resource::state(dst).desc.width.min(crate::resource::state(src).desc.width) };
    copy_buffer_region_gpu(list, dst, 0, src, 0, bytes);
}

pub(crate) fn copy_buffer_region_gpu(list: *mut Header, dst: *mut Header, dst_offset: u64, src: *mut Header, src_offset: u64, bytes: u64) {
    let s = unsafe { crate::list::state(list) };
    let ok = (|| -> Result<(), String> {
        if dst == src { return Err("a GPU buffer region copy within a single buffer is not supported".into()); }
        if crate::list::with_current(s, |_| ()).is_none() {
            return Err("the list has no PC piece recording".into());
        }
        let pc = pc().ok_or("no PC heaps")?;
        let src_gpu = is_gpu_written(src);
        let (from, at, barrier) = if src_gpu {
            let b = unsafe { crate::resource::pc_resource(src) }.ok_or("a GPU-written buffer with no PC resource")?;
            (b.clone(), src_offset, Some(b))
        } else {
            let va = unsafe { crate::resource::state(src).va }.checked_add(src_offset).ok_or("a buffer copy address overflows")?;
            let at = pc.upload_for(s, va, bytes).ok_or("a buffer copy too big for the ring")?;
            (pc.ring.clone(), at, None)
        };
        let d = pc.gpu_own(dst, s)?;
        if d.as_raw() == from.as_raw() {
            return Err("a GPU buffer region copy aliases the same PC buffer".into());
        }
        {
            let mut recording = s.rec.lock().unwrap();
            recording.barriers.retain(&d);
            if let Some(b) = &barrier { recording.barriers.retain(b); }
        }
        crate::list::with_current(s, |l| {
            unsafe {
                let mut to = vec![crate::present::barrier(&d, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)];
                let mut back = vec![crate::present::barrier(&d, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)];
                if let Some(b) = &barrier {
                    to.push(crate::present::barrier(b, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE));
                    back.push(crate::present::barrier(b, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON));
                }
                l.ResourceBarrier(&to);
                l.CopyBufferRegion(&d, dst_offset, &from, at, bytes);
                crate::sched::piece_other(windows::core::Interface::as_raw(l) as usize, "buffer region copy (bytes)", bytes);
                l.ResourceBarrier(&back);
            }
        })
        .ok_or_else(|| "the list has no PC piece recording".to_string())?;
        if unsafe { crate::resource::state(dst) }.committed_heap_type == Some(3) {
            let rows = crate::query::ReadbackRows::new(bytes, bytes, 1).ok_or("invalid buffer readback byte range")?;
            crate::query::enqueue_guest_buffer_readback(s, dst, d, dst_offset, rows)?;
        }
        Ok(())
    })();
    if crate::framenotes::on() {
        let (a, b) = (copy_name(src), copy_name(dst));
        match &ok {
            Ok(()) => crate::framenotes::note(format!("copy from {a}+{src_offset:#x} to {b}+{dst_offset:#x}: {bytes} buffer bytes on the PC")),
            Err(why) => crate::framenotes::note(format!("skipped copy from {a}+{src_offset:#x} to {b}+{dst_offset:#x}: {why}; {bytes} buffer bytes on the PC")),
        }
    }
    match ok {
        Ok(()) => {
            COPIES.fetch_add(1, Relaxed);
        }
        Err(why) => {
            COPIES_REFUSED.fetch_add(1, Relaxed);
            copy_said("buffer copy is not made", &why);
        }
    }
}

pub fn dispatch_x(list: *mut Header, x: u32, y: u32, z: u32, flags: u32) {
    if flags & 0x8 != 0 {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            crate::warn(format_args!("DispatchX with ordered append: the PC has no ordered append (run as a plain dispatch)"));
        }
    }
    dispatch_as(list, DispatchHow::Direct(x, y, z), flags & 0x20 != 0);
}

fn dispatch_group_counts(counts: [u32; 3], numthreads: [u32; 3]) -> Result<[u32; 3], String> {
    if numthreads.contains(&0) {
        return Err(format!("zero compute threadgroup dimension {numthreads:?}"));
    }
    Ok(std::array::from_fn(|axis| counts[axis].div_ceil(numthreads[axis])))
}

pub static PARTIAL_GROUPS: AtomicU64 = AtomicU64::new(0);

pub(crate) unsafe fn fingerprint(p: *const u8, len: usize) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut lanes = [K, K.rotate_left(17), K.rotate_left(31), K.rotate_left(47)];
    let words = len / 8;
    let w = p as *const u64;
    let mut i = 0;
    while i + 4 <= words {
        for (k, lane) in lanes.iter_mut().enumerate() {
            let v = unsafe { w.add(i + k).read_unaligned() };
            *lane = (*lane ^ v).wrapping_mul(K).rotate_left(29);
        }
        i += 4;
    }
    let mut h = lanes[0] ^ lanes[1].rotate_left(7) ^ lanes[2].rotate_left(13) ^ lanes[3].rotate_left(19);
    for j in i * 8..len {
        h = (h ^ unsafe { p.add(j).read() } as u64).wrapping_mul(K);
    }
    h ^ len as u64
}

pub struct Detiler {
    bpe: u64,
    ew: u64,
    eh: u64,
    bw: u64,
    bh: u64,
    blocks_x: u64,
    runs: Vec<Vec<(u32, u32, u32)>>,
    bases: Vec<u64>,
}

impl Detiler {
    unsafe fn copy(&self, tiled: *const u8, dst: *mut u8, pitch: u64) {
        for (b, &base) in self.bases.iter().enumerate() {
            let (bx, by) = (b as u64 % self.blocks_x, b as u64 / self.blocks_x);
            for (r, runs) in self.runs.iter().enumerate() {
                let y = by * self.bh + r as u64;
                if y >= self.eh {
                    break;
                }
                for &(x, off, n) in runs {
                    let gx = bx * self.bw + x as u64;
                    if gx >= self.ew {
                        continue;
                    }
                    let n = (n as u64).min(self.ew - gx);
                    unsafe { std::ptr::copy_nonoverlapping(tiled.add((base + off as u64) as usize), dst.add((y * pitch + gx * self.bpe) as usize), (n * self.bpe) as usize) };
                }
            }
        }
    }
}

pub static DETILED: AtomicU64 = AtomicU64::new(0);
fn dump_texture(desc: &crate::resource::ResourceDesc, linear: *const u8, pitch: u64, rows: u64, row_bytes: u64, raw: *const u8) {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let Ok(spec) = std::env::var("BLACKBEBE_DUMP_TEXTURE") else { return };
    if DONE.load(Relaxed) {
        return;
    }
    let Some((shape, at)) = spec.split_once('@') else { return };
    let want: Vec<u64> = shape.split('x').filter_map(|v| v.parse().ok()).collect();
    let frame = crate::present::PRESENTS.load(Relaxed);
    if want.len() != 3 || want[0] != desc.width || want[1] != desc.height as u64 || want[2] != desc.format as u64 || frame < at.parse().unwrap_or(0) {
        return;
    }
    DONE.store(true, Relaxed);
    let w = desc.width as usize;
    let bpp = (row_bytes / desc.width.max(1)).max(1) as usize;
    let mut out = format!("P5
{w} {rows}
255
").into_bytes();
    for y in 0..rows as usize {
        for x in 0..w {
            out.push(unsafe { linear.add(y * pitch as usize + x * bpp).read() });
        }
    }
    if let Some(dir) = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Blackbebe").join("runs")) {
        let f = dir.join(format!("dump-{}x{}-f{}-frame{frame}.pgm", desc.width, desc.height, desc.format));
        let _ = std::fs::write(&f, out);
        crate::warn(format_args!("texture dumped to {}", f.display()));
        let mut out2 = format!("P5
{w} {rows}
255
").into_bytes();
        for y in 0..rows as usize {
            for x in 0..w {
                out2.push(unsafe { raw.add((y * w + x) * bpp).read() });
            }
        }
        let f2 = dir.join(format!("dump-{}x{}-f{}-frame{frame}-raw-rows.pgm", desc.width, desc.height, desc.format));
        let _ = std::fs::write(&f2, out2);
    }
}

#[derive(Clone, Copy)]
struct VideoSample {
    frame: u64,
    epoch: u64,
    raw_nonzero: usize,
    staged_nonzero: usize,
    samples: usize,
    lo: u8,
    hi: u8,
}

struct Watch {
    hash: u64,
    next: u64,
    interval: u64,
    skip: bool,
    epoch: u64,
    video_sample: Option<VideoSample>,
}
static WATCH: Mutex<Option<HashMap<usize, Watch>>> = Mutex::new(None);

static FILLED_TIMES: Mutex<Option<HashMap<usize, u32>>> = Mutex::new(None);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CpuTextureKey {
    Virtual(u64),
    Physical(usize, u64),
}

fn cpu_texture_key(address: u64) -> CpuTextureKey {
    match bb_xmem::physical::backing_key(address as usize) {
        Some((section, offset)) => CpuTextureKey::Physical(section, offset),
        None => CpuTextureKey::Virtual(address),
    }
}

static CPU_TEXTURE_EPOCHS: Mutex<Option<HashMap<CpuTextureKey, u64>>> = Mutex::new(None);
static CPU_TEXTURE_EPOCH: AtomicU64 = AtomicU64::new(0);

pub fn mark_cpu_texture_write(address: usize) {
    if address == 0 {
        return;
    }
    let key = cpu_texture_key(address as u64);
    let mut epochs = CPU_TEXTURE_EPOCHS.lock().unwrap();
    let generation = CPU_TEXTURE_EPOCH.fetch_add(1, Relaxed) + 1;
    let m = epochs.get_or_insert_with(Default::default);
    if m.len() >= 8192 {
        m.clear();
    }
    m.insert(key, generation);
}

fn cpu_texture_epoch(va: u64) -> u64 {
    if CPU_TEXTURE_EPOCH.load(Relaxed) == 0 {
        return 0;
    }
    let Some(backing) = crate::gpupages::translate(va) else { return 0 };
    let key = cpu_texture_key(backing);
    let epochs = CPU_TEXTURE_EPOCHS.lock().unwrap();
    epochs.as_ref().and_then(|m| m.get(&key)).copied().unwrap_or(0)
}

pub(crate) fn release_resource_tracking(resource: usize) {
    if let Some(m) = WATCH.lock().unwrap().as_mut() {
        m.remove(&resource);
    }
    if let Some(m) = FILLED_TIMES.lock().unwrap().as_mut() {
        m.remove(&resource);
    }
    if let Some(m) = GPU_TEXTURES.lock().unwrap().as_mut() {
        m.remove(&resource);
    }
    if let Some(m) = GPU_WRITTEN.lock().unwrap().as_mut() {
        m.remove(&resource);
    }
}

#[cfg(test)]
#[test]
fn recycled_resource_address_does_not_inherit_texture_tracking() {
    let addr = usize::MAX;
    let unrelated = usize::MAX - 1;
    let watch = |hash| Watch { hash, next: 100, interval: 16, skip: false, epoch: 0, video_sample: None };
    WATCH.lock().unwrap().get_or_insert_with(Default::default).extend([(addr, watch(17)), (unrelated, watch(23))]);
    FILLED_TIMES.lock().unwrap().get_or_insert_with(Default::default).insert(addr, 4);
    GPU_TEXTURES.lock().unwrap().get_or_insert_with(Default::default).insert(addr);
    GPU_WRITTEN.lock().unwrap().get_or_insert_with(Default::default).insert(addr);
    release_resource_tracking(addr);
    {
        let w = WATCH.lock().unwrap();
        let w = w.as_ref().unwrap();
        assert!(!w.contains_key(&addr));
        assert_eq!(w.get(&unrelated).unwrap().hash, 23);
    }
    assert!(!FILLED_TIMES.lock().unwrap().as_ref().unwrap().contains_key(&addr));
    assert!(!is_gpu_texture(addr));
    assert!(!is_gpu_written(addr as *mut Header));
    release_resource_tracking(unrelated);
}

enum TextureBacking {
    Direct(*const u8),
    Gathered(Vec<u8>),
}

impl TextureBacking {
    fn as_ptr(&self) -> *const u8 {
        match self {
            Self::Direct(ptr) => *ptr,
            Self::Gathered(bytes) => bytes.as_ptr(),
        }
    }
}

fn texture_backing(va: u64, size: u64) -> Option<TextureBacking> {
    use crate::gpupages::{backing_spans, readable_until, BackingSpans};
    match backing_spans(va, size)? {
        BackingSpans::Single(base) => {
            (readable_until(base, size) >= base.checked_add(size)?).then_some(TextureBacking::Direct(base as *const u8))
        }
        BackingSpans::Multiple(spans) => {
            let capacity = usize::try_from(size).ok()?;
            let mut bytes = Vec::<u8>::new();
            bytes.try_reserve_exact(capacity).ok()?;
            for (base, len) in spans {
                if readable_until(base, len) < base.checked_add(len)? {
                    return None;
                }
                let end = bytes.len().checked_add(usize::try_from(len).ok()?)?;
                if end > capacity {
                    return None;
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(base as *const u8, bytes.as_mut_ptr().add(bytes.len()), len as usize);
                    bytes.set_len(end);
                }
            }
            if bytes.len() != capacity {
                return None;
            }
            crate::framenotes::note(format!("texture at {va:#x}: gathered {size} bytes from noncontiguous GPU page mappings"));
            Some(TextureBacking::Gathered(bytes))
        }
    }
}

pub static XG_FILLS: AtomicU64 = AtomicU64::new(0);

#[allow(clippy::too_many_arguments)]
unsafe fn detile_subresource(computer: &crate::xg::Computer, desc: &crate::resource::ResourceDesc, mips: u32, sub: u32, rows: u32, row_bytes: u64, pitch: u32, size: u64, tiled: *const u8, dst: *mut u8) -> crate::HRESULT {
    let mips = mips.max(1);
    match detiler_for(computer, desc, sub, sub % mips, sub / mips, rows, row_bytes, pitch, size) {
        Some(d) => {
            DETILED.fetch_add(1, Relaxed);
            unsafe { d.copy(tiled, dst, pitch as u64) };
            0
        }
        None => {
            XG_FILLS.fetch_add(1, Relaxed);
            unsafe { computer.copy_from(dst, sub, tiled, pitch, pitch * rows.max(1)) }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn detiler_for(computer: &crate::xg::Computer, desc: &crate::resource::ResourceDesc, sub: u32, mip: u32, slice: u32, rows: u32, row_bytes: u64, pitch: u32, size: u64) -> Option<Arc<Detiler>> {
    static CACHE: Mutex<Option<HashMap<[u64; 9], Option<Arc<Detiler>>>>> = Mutex::new(None);
    let key = [desc.width, desc.height as u64, desc.depth_or_array_size as u64, desc.mip_levels as u64, desc.format as u64, desc.flags as u64, desc.layout as u64, sub as u64, pitch as u64];
    if let Some(d) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return d.clone();
    }
    let t = std::time::Instant::now();
    let made = (|| -> Option<Detiler> {
        if desc.dimension != 3 {
            return None;
        }
        let bc = matches!(desc.format, 70..=84 | 94..=99);
        let w = (desc.width >> mip).max(1);
        let ew = if bc { w.div_ceil(4) } else { w };
        let bpe = row_bytes / ew;
        if bpe * ew != row_bytes || !matches!(bpe, 1 | 2 | 4 | 8 | 16) {
            return None;
        }
        let eh = rows.max(1) as u64;
        let xg = computer.swizzle_block(0)?;
        let (bw0, bh0) = (xg[1] as u64, xg[2] as u64);
        if bw0 == 0 || bh0 == 0 {
            return None;
        }
        let at = |x: u64, y: u64| computer.texel_offset(mip, x, y as u32, slice);
        'scale: for scale in [4u64, 1] {
            let (bw, bh) = (bw0 * scale, bh0 * scale);
            let (pw, ph) = (bw.min(ew), bh.min(eh));
            let base0 = at(0, 0);
            let mut pattern = Vec::with_capacity((pw * ph) as usize);
            for y in 0..ph {
                for x in 0..pw {
                    let o = at(x, y);
                    if o < base0 || o - base0 > u32::MAX as u64 {
                        continue 'scale;
                    }
                    pattern.push((o - base0) as u32);
                }
            }
            let (blocks_x, blocks_y) = (ew.div_ceil(bw), eh.div_ceil(bh));
            let mut bases = Vec::with_capacity((blocks_x * blocks_y) as usize);
            for by in 0..blocks_y {
                for bx in 0..blocks_x {
                    bases.push(at(bx * bw, by * bh));
                }
            }
            for y in 0..eh {
                for x in 0..ew {
                    let p = bases[((y / bh) * blocks_x + x / bw) as usize] + pattern[((y % bh) * pw + x % bw) as usize] as u64;
                    if p != at(x, y) || p + bpe > size {
                        continue 'scale;
                    }
                }
            }
            let mut runs = Vec::with_capacity(ph as usize);
            for y in 0..ph {
                let row = &pattern[(y * pw) as usize..((y + 1) * pw) as usize];
                let mut v: Vec<(u32, u32, u32)> = Vec::new();
                let mut x = 0usize;
                while x < row.len() {
                    let mut n = 1usize;
                    while x + n < row.len() && row[x + n] as u64 == row[x] as u64 + n as u64 * bpe {
                        n += 1;
                    }
                    v.push((x as u32, row[x], n as u32));
                    x += n;
                }
                runs.push(v);
            }
            return Some(Detiler { bpe, ew, eh, bw, bh, blocks_x, runs, bases });
        }
        None
    })();
    crate::trace(format_args!(
        "texture layout {}x{} format {} subresource {sub}: {} (checked in {:.0} ms)",
        desc.width,
        desc.height,
        desc.format,
        match &made {
            Some(d) => format!("one {}x{} pattern over {} blocks, every element's place the same as XG's: copied by it from now on", d.bw, d.bh, d.bases.len()),
            None => "kept on XG (not 2D, an odd element size, or not XG's places)".into(),
        },
        t.elapsed().as_secs_f64() * 1000.0
    ));
    let made = made.map(Arc::new);
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, made.clone());
    made
}

fn table_slot(d: &DrawState, user: u8, offset: u32) -> Result<u64, String> {
    let rs = unsafe { crate::rootsig::state(d.root_signature as *const Header) };
    let parsed = layout_of(rs);
    let layout = &parsed.layout;
    let (views, samplers) = parsed.heaps;
    for (slot, base, what) in [(views, d.view_heap, "CBV/SRV/UAV"), (samplers, d.sampler_heap, "sampler")] {
        if slot == Some(user as u32) {
            return if base == 0 { Err(format!("no {what} descriptor heap set for a shader that indexes it")) } else { Ok(base + offset as u64) };
        }
    }
    let k = layout.iter().position(|(t, _, first)| *t == 0 && *first == user as u32).ok_or_else(|| format!("no table root parameter at user dword {user} (layout {layout:?})"))?;
    match d.root.get(k) {
        Some(RootArg::Table(h)) => Ok(h + offset as u64),
        other => Err(format!("root parameter {k} (user dword {user}) holds {} instead of a table", match other { None | Some(RootArg::None) => "nothing", Some(RootArg::Constants(_)) => "constants", Some(RootArg::Address(_)) => "an address", _ => "?" })),
    }
}

fn draw_word(d: &DrawState, user_data: &[u32], t: &Translation, src: translate::Src, depth: u32) -> Result<u32, String> {
    let all = &t.resources;
    if depth > 8 {
        return Err("draw-time indexes nested too deep".into());
    }
    match src {
        translate::Src::User(k) => Ok(user_data.get(k as usize).copied().unwrap_or(0)),
        translate::Src::Run(_) => Err("a descriptor address known only when the shader runs is needed when the draw is made".into()),
        translate::Src::DescWord(id) => {
            let w = t.desc_words.get(id as usize).ok_or("a descriptor dword that is not in the translation")?;
            let off = match w.index {
                Some((s, mul)) => w.offset.wrapping_add(draw_word(d, user_data, t, s, depth + 1)?.wrapping_mul(mul)),
                None => w.offset,
            };
            mirror::draw_desc_word(table_slot(d, w.user, off)?, w.word)
        }
        translate::Src::Expr(id) => {
            let e = t.exprs.get(id as usize).ok_or("a draw-time expression that is not in the translation")?;
            e.eval(&mut |s| draw_word(d, user_data, t, s, depth + 1), &mut |res, off| draw_word(d, user_data, t, translate::Src::Buffer { res, offset: off, by: None }, depth + 1))
        }
        source @ (translate::Src::Buffer { .. } | translate::Src::BufferSize(_)) => {
            let (res, offset, by) = match source {
                translate::Src::Buffer { res, offset, by } => (res, offset, by),
                translate::Src::BufferSize(res) => (res, 0, None),
                _ => unreachable!(),
            };
            let offset = match by {
                Some((k, m)) => offset.wrapping_add(user_data.get(k as usize).copied().unwrap_or(0).wrapping_mul(m)),
                None => offset,
            };
            let Some(Resource::TableBuffer { user, offset: toff, index }) = all.get(res as usize) else {
                return Err("a draw-time index read from something other than a table buffer".into());
            };
            let toff = match index {
                Some((s, mul)) => toff.wrapping_add(draw_word(d, user_data, t, *s, depth + 1)?.wrapping_mul(*mul)),
                None => *toff,
            };
            let slot = table_slot(d, *user, toff)?;
            let (kind, number) = unsafe { crate::descriptors::read_record(slot) }.ok_or_else(|| format!("no descriptor record at {slot:#x} for a draw-time index"))?;
            let (va, size) = match kind {
                crate::descriptors::KIND_CBV => crate::descriptors::cbv(number).map(|(v, s)| (v, s as u64)).ok_or("an unknown constant buffer view")?,
                crate::descriptors::KIND_SRV => crate::descriptors::buffer_view(number).ok_or("a shader resource view that is not a buffer")?,
                k => return Err(format!("a draw-time index read from a descriptor of kind {k}")),
            };
            if matches!(source, translate::Src::BufferSize(_)) {
                return u32::try_from(size).map_err(|_| "a scalar buffer range exceeds 32-bit addressing".into());
            }
            if offset as u64 + 4 > size {
                return Err(format!("a draw-time index at byte {offset} of a {size}-byte buffer (a scalar buffer load out of range is not performed: guide 7.5; the register's earlier value is not tracked)"));
            }
            let p = crate::gpupages::translate(va + offset as u64).ok_or("a draw-time index in a null page")?;
            Ok(unsafe { (p as *const u32).read_unaligned() })
        }
    }
}

#[cfg(test)]
#[test]
#[ignore]
fn serialized_color_write_masks_match_reference() {
    let base = std::env::var("BLACKBEBE_GRAPHICS_REFERENCE").expect("BLACKBEBE_GRAPHICS_REFERENCE");
    for mesh in [false, true] {
        for mask in 0..16u8 {
            let kind = if mesh { "-mesh" } else { "" };
            let packet = std::fs::read(format!("{base}{kind}-mask{mask}.packet.bin")).unwrap();
            let blend = decode_blend(&packet).unwrap();
            for (target, desc) in blend.RenderTarget.iter().enumerate() {
                assert_eq!(desc.RenderTargetWriteMask, mask, "mesh {mesh}, mask {mask}, target {target}");
            }
        }
    }
    for enabled in 0..8 {
        for mask in 0..16u8 {
            let packet = std::fs::read(format!("{base}-rt{enabled}-mask{mask}.packet.bin")).unwrap();
            let blend = decode_blend(&packet).unwrap();
            for (target, desc) in blend.RenderTarget.iter().enumerate() {
                assert_eq!(desc.RenderTargetWriteMask, if target == enabled { mask } else { 0 }, "enabled {enabled}, mask {mask}, target {target}");
            }
        }
    }
}

#[cfg(test)]
#[test]
#[ignore]
fn serialized_graphics_pipeline_translates() {
    let input = std::env::var("BLACKBEBE_GRAPHICS_REFERENCE").expect("BLACKBEBE_GRAPHICS_REFERENCE");
    for (base, mesh) in [(input.clone(), false), (format!("{input}-mesh-mask15"), true)] {
        let read = |name: &str| std::fs::read(format!("{base}.{name}.bin")).unwrap();
        let packet = read("packet");
        let metadata = read("packet.meta");
        let vs = read(if mesh { "gs" } else { "vs" });
        let vm = read(if mesh { "gs.meta" } else { "vs.meta" });
        let ps = read("ps");
        let pm = read("ps.meta");
        let empty = crate::pso::DeserializeShader { instructions: std::ptr::null(), instructions_size: 0, metadata: std::ptr::null(), metadata_size: 0 };
        let mut desc = crate::pso::DeserializeDesc { root_signature: std::ptr::null_mut(), packet: packet.as_ptr(), packet_size: packet.len(), metadata: metadata.as_ptr(), metadata_size: metadata.len(), shaders: [empty; 7] };
        for (index, code, meta) in [(0, &ps, &pm), (if mesh { 2 } else { 1 }, &vs, &vm)] {
            desc.shaders[index] = crate::pso::DeserializeShader { instructions: code.as_ptr(), instructions_size: code.len(), metadata: meta.as_ptr(), metadata_size: meta.len() };
        }
        let mut pso = std::ptr::null_mut();
        assert_eq!(unsafe { crate::pso::deserialize_graphics_pipeline_state_x(std::ptr::null_mut(), &desc, &crate::slots::IID_D3D12_PIPELINE_STATE, &mut pso) }, crate::S_OK);
        crate::dxc::WAIT_FULLY.with(|wait| wait.set(true));
        let pipeline = build(pso as usize);
        unsafe { crate::object::unkeep(pso.cast()) };
        let pipeline = pipeline.unwrap_or_else(|e| panic!("reference pipeline: {e}"));
        assert!(!pipeline.vs_dxil.is_empty() && !pipeline.ps_dxil.is_empty());
        assert!(pipeline.vs.resources.is_empty() && pipeline.ps.resources.is_empty());
        assert_eq!(pipeline.depth.unwrap().DepthEnable.0, 0);
        assert_eq!(pipeline.blend.RenderTarget[0].BlendEnable.0, 0);
        assert_eq!(pipeline.mesh, mesh);
    }
}

#[cfg(test)]
#[test]
fn compute_translation_claim_cannot_requeue_a_finished_pipeline() {
    let mut m = HashMap::new();
    assert!(matches!(claim_compute_translation(&mut m, 1, |_| false), ComputeRequest::<u32>::Start));
    assert!(matches!(claim_compute_translation(&mut m, 1, |_| false), ComputeRequest::Pending));
    m.insert(1, ComputeTranslation::Finished(Ok(7)));
    assert!(matches!(claim_compute_translation(&mut m, 1, |_| false), ComputeRequest::Ready(Ok(7))));
    m.insert(2, ComputeTranslation::Finished(Err("later".into())));
    assert!(matches!(claim_compute_translation(&mut m, 2, |_| false), ComputeRequest::Ready(Err(_))));
    assert!(matches!(claim_compute_translation(&mut m, 2, |r| r.is_err()), ComputeRequest::Start));
    assert!(matches!(claim_compute_translation(&mut m, 2, |_| true), ComputeRequest::Pending));
}

#[cfg(test)]
#[test]
fn compute_native_result_never_allows_another_claim() {
    for expected in [Ok(42), Err("driver refused".to_owned())] {
        let state = Mutex::new(ComputeNative::Idle);
        let progress = PsoProgress::new();
        assert!(state.lock().unwrap().claim());
        assert!(!state.lock().unwrap().claim());
        std::thread::scope(|scope| {
            let (entered, waiting) = std::sync::mpsc::sync_channel(0);
            let state = &state;
            let progress = &progress;
            let waiter = scope.spawn(move || {
                let mut entered = Some(entered);
                progress.wait(std::time::Duration::from_secs(2), || {
                    let mut state = state.lock().unwrap();
                    assert!(!state.claim());
                    let result = state.result();
                    if let Some(entered) = entered.take() {
                        assert!(result.is_none());
                        entered.send(()).unwrap();
                    }
                    result
                })
            });
            waiting.recv().unwrap();
            *state.lock().unwrap() = ComputeNative::Finished(expected.clone());
            progress.completed();
            assert_eq!(waiter.join().unwrap(), Some(expected.clone()));
        });
        let mut state = state.lock().unwrap();
        assert!(!state.claim());
        assert_eq!(state.result(), Some(expected));
    }
}

#[cfg(test)]
#[test]
fn pipeline_workers_reserve_stack_for_native_shader_compilation() {
    let (send, receive) = std::sync::mpsc::channel();
    for work in [PsoWork::Translate(1), PsoWork::MakeNative] {
        let send = send.clone();
        on_pso_thread(work, move || {
            let (mut low, mut high) = (0, 0);
            unsafe { windows::Win32::System::Threading::GetCurrentThreadStackLimits(&mut low, &mut high); }
            send.send(high.saturating_sub(low)).unwrap();
        });
    }
    for _ in 0..2 {
        assert!(receive.recv_timeout(std::time::Duration::from_secs(3)).unwrap() >= PSO_WORKER_STACK_BYTES);
    }
}

#[cfg(test)]
#[test]
fn pipeline_queue_finishes_native_jobs_without_starving_translation() {
    let mut q = PsoQueue::default();
    for job in ['a', 'b', 'c'] {
        q.push(PsoWork::Translate(job as usize), job);
    }
    for job in ['1', '2', '3', '4', '5', '6', '7'] {
        q.push(PsoWork::MakeNative, job);
    }
    assert_eq!(std::iter::from_fn(|| q.pop()).collect::<String>(), "123a456b7c");
    q.push(PsoWork::MakeNative, '8');
    assert_eq!(q.pop(), Some('8'));
    assert_eq!(q.pop(), None);
    q.push(PsoWork::Translate(4), 'd');
    assert_eq!(q.pop(), Some('d'));
}

#[cfg(test)]
#[test]
fn pipeline_queue_prioritizes_demand_without_starving_first_use() {
    let mut q = PsoQueue::default();
    for job in ['a', 'b', 'c', 'd'] {
        q.push(PsoWork::Translate(job as usize), job);
    }
    for _ in 0..4 {
        q.demand('d' as usize);
        q.demand('c' as usize);
    }
    for _ in 0..32 {
        q.demand('d' as usize);
    }
    assert_eq!(std::iter::from_fn(|| q.pop()).collect::<String>(), "dacb");
    assert!(q.pending.is_empty());
}

#[cfg(test)]
#[test]
fn pipeline_queue_prioritizes_the_first_waiting_recording() {
    let mut q = PsoQueue::default();
    q.push(PsoWork::Translate(1), 'a');
    q.push(PsoWork::Translate(2), 'b');
    q.demand(2);
    assert_eq!(q.pop(), Some('b'));
    assert_eq!(q.pop(), Some('a'));
}

#[cfg(test)]
#[test]
fn pipeline_completion_wakes_every_recording_and_preserves_errors() {
    let progress = PsoProgress::new();
    let result: Mutex<Option<Result<u32, &str>>> = Mutex::new(None);
    std::thread::scope(|scope| {
        let (entered, receive) = std::sync::mpsc::channel();
        let waiters: Vec<_> = (0..8).map(|_| {
            let mut entered = Some(entered.clone());
            let (progress, result) = (&progress, &result);
            scope.spawn(move || progress.wait(std::time::Duration::from_secs(5), || {
                let value = *result.lock().unwrap();
                if let Some(send) = entered.take() {
                    send.send(()).unwrap();
                }
                value
            }))
        }).collect();
        for _ in 0..8 {
            receive.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        }
        *result.lock().unwrap() = Some(Err("translation refused"));
        progress.completed();
        for waiter in waiters {
            assert_eq!(waiter.join().unwrap(), Some(Err("translation refused")));
        }
    });
    assert_eq!(progress.wait(std::time::Duration::ZERO, || Some(7)), Some(7));
    assert_eq!(progress.wait::<u32>(std::time::Duration::ZERO, || None), None);
}

#[cfg(test)]
#[test]
fn thread_dimensions_are_converted_before_checking_host_group_limits() {
    assert_eq!(dispatch_group_counts([262144, 2, 1], [64, 2, 1]).unwrap(), [4096, 1, 1]);
    assert_eq!(dispatch_group_counts([129, 9, 2], [64, 4, 2]).unwrap(), [3, 3, 1]);
    assert_eq!(dispatch_group_counts([0, 0, 0], [64, 1, 1]).unwrap(), [0, 0, 0]);
    assert_eq!(dispatch_group_counts([u32::MAX, 1, 1], [1024, 1, 1]).unwrap(), [4194304, 1, 1]);
    assert!(dispatch_group_counts([1, 1, 1], [0, 1, 1]).is_err());
}

#[cfg(test)]
#[test]
fn pipeline_jobs_reuse_worker_threads() {
    let max = std::env::var("BLACKBEBE_PSO_THREADS").ok().and_then(|v| v.parse().ok()).filter(|n| *n > 0).unwrap_or(12);
    let (send, receive) = std::sync::mpsc::channel();
    for pso in 0..1024 {
        let send = send.clone();
        on_pso_thread(PsoWork::Translate(pso), move || {
            assert!(crate::dxc::WAIT_FULLY.with(|wait| wait.get()));
            send.send(std::thread::current().id()).unwrap();
        });
    }
    drop(send);
    let mut workers = std::collections::HashSet::new();
    for _ in 0..1024 {
        workers.insert(receive.recv_timeout(std::time::Duration::from_secs(30)).unwrap());
    }
    assert!(workers.len() <= max, "{} threads for {max} workers", workers.len());
}

#[cfg(test)]
mod depth_tests {
    use windows::Win32::Graphics::Direct3D12::*;

    #[test]
    fn packets_from_the_platform_serializer_decode_to_their_depth_state() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/pso_probe/out");
        let read = |n: &str| std::fs::read(dir.join(format!("{n}.packet"))).ok();
        let Some(d0) = read("d0_off") else { return };
        let off = super::decode_depth(&d0).unwrap();
        assert!(!off.DepthEnable.as_bool() && !off.StencilEnable.as_bool());
        let d3 = super::decode_depth(&read("d3_gequal_write").unwrap()).unwrap();
        assert!(d3.DepthEnable.as_bool());
        assert_eq!((d3.DepthFunc, d3.DepthWriteMask), (D3D12_COMPARISON_FUNC_GREATER_EQUAL, D3D12_DEPTH_WRITE_MASK_ALL));
        let d2 = super::decode_depth(&read("d2_less_nowrite").unwrap()).unwrap();
        assert_eq!((d2.DepthFunc, d2.DepthWriteMask), (D3D12_COMPARISON_FUNC_LESS, D3D12_DEPTH_WRITE_MASK_ZERO));
        let s2 = super::decode_depth(&read("s2_masks").unwrap()).unwrap();
        assert!(s2.StencilEnable.as_bool());
        assert_eq!((s2.StencilReadMask, s2.StencilWriteMask), (0x0F, 0xF0));
        let s3 = super::decode_depth(&read("s3_funcs").unwrap()).unwrap();
        assert_eq!((s3.FrontFace.StencilFunc, s3.BackFace.StencilFunc), (D3D12_COMPARISON_FUNC_EQUAL, D3D12_COMPARISON_FUNC_NOT_EQUAL));
        let s4 = super::decode_depth(&read("s4_front_ops").unwrap()).unwrap();
        assert_eq!((s4.FrontFace.StencilFailOp, s4.FrontFace.StencilDepthFailOp, s4.FrontFace.StencilPassOp), (D3D12_STENCIL_OP_INCR_SAT, D3D12_STENCIL_OP_DECR_SAT, D3D12_STENCIL_OP_INVERT));
        if let Some(s5) = read("s5_ops2") {
            let s5 = super::decode_depth(&s5).unwrap();
            assert_eq!((s5.FrontFace.StencilFailOp, s5.FrontFace.StencilDepthFailOp, s5.FrontFace.StencilPassOp), (D3D12_STENCIL_OP_ZERO, D3D12_STENCIL_OP_INCR, D3D12_STENCIL_OP_DECR));
            assert_eq!((s5.BackFace.StencilFailOp, s5.BackFace.StencilDepthFailOp, s5.BackFace.StencilPassOp, s5.BackFace.StencilFunc), (D3D12_STENCIL_OP_INCR_SAT, D3D12_STENCIL_OP_ZERO, D3D12_STENCIL_OP_INCR, D3D12_COMPARISON_FUNC_LESS_EQUAL));
        }
    }

    #[test]
    fn longer_packets_keep_the_measured_layout() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/pso_probe/out_interp");
        for (n, dwords) in [(6, 101), (8, 103)] {
            let read = |v: &str| std::fs::read(dir.join(format!("n{n}_{v}.packet"))).ok();
            let Some(d0) = read("d0_off") else { return };
            assert_eq!(d0.len(), dwords * 4);
            let off = super::decode_depth(&d0).unwrap();
            assert!(!off.DepthEnable.as_bool() && !off.StencilEnable.as_bool());
            let d3 = super::decode_depth(&read("d3_gequal_write").unwrap()).unwrap();
            assert_eq!((d3.DepthEnable.as_bool(), d3.DepthFunc, d3.DepthWriteMask), (true, D3D12_COMPARISON_FUNC_GREATER_EQUAL, D3D12_DEPTH_WRITE_MASK_ALL));
            let s2 = super::decode_depth(&read("s2_masks").unwrap()).unwrap();
            assert_eq!((s2.StencilEnable.as_bool(), s2.StencilReadMask, s2.StencilWriteMask), (true, 0x0F, 0xF0));
            assert!(super::decode_blend(&d0).is_ok());
        }
    }
}

#[cfg(test)]
mod memo_tests {
    #[test]
    fn slots_alive_until_half_a_lap() {
        let (ring, views) = (super::RING, super::views() - 16);
        assert!(super::memo_slots_alive(1000, 1000, 5, 5));
        assert!(super::memo_slots_alive(1000 + ring / 2 - 1, 1000, 5 + views / 2 - 1, 5));
        assert!(!super::memo_slots_alive(1000 + ring / 2, 1000, 5, 5));
        assert!(!super::memo_slots_alive(1000, 1000, 5 + views / 2, 5));
        assert!(super::memo_slots_alive(0, 0, 3, u32::MAX - 2));
        assert!(!super::memo_slots_alive(0, 0, views / 2, u32::MAX));
    }
}

#[cfg(test)]
mod blend_tests {
    use windows::Win32::Graphics::Direct3D12::*;

    #[test]
    fn blend_words_decode_to_what_the_kit_serialized() {
        let packet = |word: u32| -> Vec<u8> {
            let mut w = vec![0u32; 97];
            w[60] = u32::MAX;
            w[86] = u32::MAX;
            for k in 0..8 {
                w[52 + k] = word;
            }
            w.iter().flat_map(|x| x.to_le_bytes()).collect()
        };
        let rt = |word: u32| super::decode_blend(&packet(word)).map(|d| d.RenderTarget[0]);
        let rows: [(u32, i32, i32, i32, i32, i32, i32); 14] = [
            (0xe0010f01, 2, 16, 1, 2, 1, 1),
            (0xe0011001, 2, 17, 1, 2, 1, 1),
            (0xe0011101, 2, 18, 1, 2, 1, 1),
            (0xe0011201, 2, 19, 1, 2, 1, 1),
            (0xe0010d01, 2, 14, 1, 2, 1, 1),
            (0xe0010e01, 2, 15, 1, 2, 1, 1),
            (0xe0010a01, 2, 11, 1, 2, 1, 1),
            (0xe001000f, 16, 1, 1, 2, 1, 1),
            (0xe0110001, 2, 1, 1, 18, 1, 1),
            (0xf1010001, 2, 1, 1, 2, 18, 1),
            (0xe1010121, 2, 2, 2, 2, 2, 1),
            (0xe1010181, 2, 2, 3, 2, 2, 1),
            (0xe1010141, 2, 2, 4, 2, 2, 1),
            (0xe1610101, 2, 2, 1, 2, 2, 5),
        ];
        for (word, s, d, o, sa, da, oa) in rows {
            let r = rt(word).unwrap_or_else(|e| panic!("{word:#x}: {e}"));
            assert!(r.BlendEnable.as_bool(), "{word:#x}");
            assert_eq!((r.SrcBlend.0, r.DestBlend.0, r.BlendOp.0, r.SrcBlendAlpha.0, r.DestBlendAlpha.0, r.BlendOpAlpha.0), (s, d, o, sa, da, oa), "{word:#x}");
        }
        assert!(!rt(0x80000000).unwrap().BlendEnable.as_bool());
        let d = super::decode_blend(&packet(0xf1010f01)).unwrap();
        assert!(super::dual_source(&d) && d.RenderTarget[0].DestBlend.0 == 16 && d.RenderTarget[0].DestBlendAlpha.0 == 18);
        assert!(d.RenderTarget[1..].iter().all(|r| !r.BlendEnable.as_bool()));
        let d = super::decode_blend(&packet(0xe5010504)).unwrap();
        assert!(!super::dual_source(&d) && d.RenderTarget.iter().all(|r| r.BlendEnable.as_bool() && r.SrcBlend.0 == 5 && r.DestBlend.0 == 6));
        assert!(rt(0xe0010b01).is_err() && rt(0xe0010c01).is_err() && rt(0xe0011301).is_err());
        let _ = D3D12_BLEND_SRC1_COLOR;
    }
}

#[cfg(test)]
mod buffer_region_gpu_tests {
    use super::*;
    use crate::sched::{Op, Work};
    use std::ffi::c_void;
    use windows_sys::Win32::System::Memory::{VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE};

    #[test]
    #[ignore]
    fn guest_copy_buffer_region_reads_authoritative_gpu_bytes_and_preserves_neighbors() {
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, crate::S_OK);
        let device = crate::device::device().unwrap();
        let dev = unsafe { &crate::device::state(device).pc };
        let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
        let make_buffer = |pattern: u8| {
            let addr = unsafe { VirtualAlloc(std::ptr::null(), 65536, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            assert!(!addr.is_null());
            unsafe { addr.cast::<u8>().write_bytes(pattern, 65536) };
            let desc = crate::resource::ResourceDesc {
                dimension: 1, width: 65536, height: 1, depth_or_array_size: 1,
                mip_levels: 1, sample_count: 1, layout: 1, flags: 4, ..Default::default()
            };
            let mut out = std::ptr::null_mut::<c_void>();
            assert_eq!(unsafe { crate::resource::create_placed_resource_x(device, addr as u64, &desc, 0, std::ptr::null(), &crate::slots::IID_D3D12_RESOURCE, &mut out) }, crate::S_OK);
            (out.cast::<Header>(), addr)
        };
        let ((src, src_guest), (dst, dst_guest), (cpu, cpu_guest)) = (make_buffer(0x11), make_buffer(0xA5), make_buffer(0x22));
        let props = crate::device::HeapProperties { heap_type: 3, cpu_page_property: 0, memory_pool_preference: 0, creation_node_mask: 1, visible_node_mask: 1 };
        let read_desc = crate::resource::ResourceDesc { dimension: 1, width: 256, height: 1, depth_or_array_size: 1, mip_levels: 1, sample_count: 1, layout: 1, ..Default::default() };
        let mut read = std::ptr::null_mut::<c_void>();
        assert_eq!(unsafe { crate::resource::create_committed_resource(device, &props, 0, &read_desc, 0x400, std::ptr::null(), &crate::slots::IID_D3D12_RESOURCE, &mut read) }, crate::S_OK);
        let read = read.cast::<Header>();
        let read_guest = unsafe { crate::resource::state(read).va } as *mut u8;
        unsafe { read_guest.write_bytes(0xB7, 256) };
        let copied_before = crate::query::COPIED_BACK.load(Relaxed);
        let gpu_payload = [0xD1u8, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8];
        let cpu_payload = [0xC1u8, 0xC2, 0xC3, 0xC4];
        unsafe { std::ptr::copy_nonoverlapping(cpu_payload.as_ptr(), cpu_guest.cast::<u8>().add(20), cpu_payload.len()) };
        let (upload, upload_cpu) = texture_upload_plane(dev, 256).unwrap();
        unsafe { std::ptr::copy_nonoverlapping(gpu_payload.as_ptr(), upload_cpu, gpu_payload.len()) };
        let desc = crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        let (ops, _allocator) = crate::list::record_indirect(desc, 0, DrawState::default(), |list| {
            let state = unsafe { crate::list::state(list) };
            let source = pc().unwrap().gpu_own(src, state).unwrap();
            assert!(is_gpu_written(src));
            crate::list::with_current(state, |cmd| unsafe {
                cmd.ResourceBarrier(&[crate::present::barrier(&source, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                cmd.CopyBufferRegion(&source, 4, &upload, 0, gpu_payload.len() as u64);
                cmd.ResourceBarrier(&[crate::present::barrier(&source, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }).unwrap();
            let slot = crate::slots::D3D12_GRAPHICS_COMMAND_LIST8.iter().position(|s| *s == "CopyBufferRegion").unwrap();
            let copy: unsafe extern "system" fn(*mut Header, *mut Header, u64, *mut Header, u64, u64) = unsafe { std::mem::transmute(*(*list).table.add(slot)) };
            unsafe {
                copy(list, dst, 12, src, 4, 8);
                assert!(is_gpu_written(dst));
                copy(list, dst, 28, cpu, 20, 4);
                copy(list, dst, 36, src, 8, 4);
                copy(list, dst, 65535, src, 4, 8);
                copy(list, read, 17, dst, 12, 8);
            }
        }).unwrap();
        assert!(!ops.iter().any(|op| matches!(op, Op::Copy { .. })));
        assert!(ops.iter().any(|op| matches!(op, Op::Retain(resources) if resources.len() == 3)));
        assert_eq!(ops.iter().filter(|op| matches!(op, Op::GuestReadback(_))).count(), 1);
        let worker = crate::sched::start_on("buffer-region-test", queue.clone(), dev);
        let (send, receive) = std::sync::mpsc::channel();
        worker.send(Work::Ops(ops));
        worker.send(Work::Then(Box::new(move || send.send(()).unwrap())));
        receive.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        assert!(unsafe { std::slice::from_raw_parts(src_guest.cast::<u8>().add(4), 8) }.iter().all(|&b| b == 0x11));
        let host = unsafe { crate::resource::pc_resource(dst) }.unwrap();
        let actual = crate::indirect::read_gpu(&queue, &host, 0, 64).unwrap();
        let mut expected = [0xA5u8; 64];
        expected[12..20].copy_from_slice(&gpu_payload);
        expected[28..32].copy_from_slice(&cpu_payload);
        expected[36..40].copy_from_slice(&gpu_payload[4..]);
        assert_eq!(actual, expected);
        assert_eq!(crate::indirect::read_gpu(&queue, &host, 65532, 4).unwrap(), [0xA5; 4]);
        let mut expected_read = [0xB7; 256];
        expected_read[17..25].copy_from_slice(&gpu_payload);
        assert_eq!(unsafe { std::slice::from_raw_parts(read_guest, 256) }, expected_read);
        assert_eq!(crate::query::COPIED_BACK.load(Relaxed) - copied_before, 8);
        unsafe {
            dev.GetDeviceRemovedReason().unwrap();
            crate::object::unkeep(read);
        }
        for (resource, addr) in [(src, src_guest), (dst, dst_guest), (cpu, cpu_guest)] {
            unsafe {
                crate::object::unkeep(resource);
                assert_ne!(VirtualFree(addr, 0, MEM_RELEASE), 0);
            }
        }
        println!("GPU and CPU destinations match requested offsets, including exactly eight bytes published to committed READBACK");
    }
}

#[cfg(test)]
mod texture_readback_tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32A32_FLOAT;

    #[test]
    fn texture_readback_plans_exact_rows_and_rejects_out_of_bounds_boxes() {
        let dst = CopyLocation { resource: std::ptr::null_mut(), ty: 1, _pad: 0, offset: 512, format: 2, width: 7, height: 4, depth: 1, row_pitch: 256 };
        let b = D3D12_BOX { left: 1, top: 1, front: 0, right: 4, bottom: 3, back: 1 };
        let (offset, rows) = readback_region_rows((5, 3), (2, 1, 0), Some(&b), &dst, 16).unwrap();
        assert_eq!((offset, rows.payload(), rows.span()), (800, 96, 304));
        assert!(readback_region_rows((5, 3), (5, 1, 0), Some(&b), &dst, 16).is_none());
        assert!(readback_region_rows((5, 3), (2, 3, 0), Some(&b), &dst, 16).is_none());
        let bad = D3D12_BOX { right: 6, ..b };
        assert!(readback_region_rows((5, 3), (2, 1, 0), Some(&bad), &dst, 16).is_none());
        assert_eq!(readback_texel_bytes(71), None);
        assert_eq!(readback_texel_bytes(103), None);
    }

    #[test]
    #[ignore]
    fn guest_single_row_texture_copy_publishes_payload_without_padding() {
        check_guest_texture_rows(1, (5, 1), (0, 0, 0), None, &[512], 5);
    }

    #[test]
    #[ignore]
    fn guest_multi_row_texture_copy_preserves_padding_and_honors_box_and_offsets() {
        check_guest_texture_rows(3, (5, 3), (0, 0, 0), None, &[512, 768, 1024], 5);
        let b = D3D12_BOX { left: 1, top: 1, front: 0, right: 4, bottom: 3, back: 1 };
        check_guest_texture_rows(3, (7, 4), (2, 1, 0), Some(b), &[800, 1056], 3);
    }

    fn check_guest_texture_rows(height: u32, footprint: (u32, u32), at: (u32, u32, u32), source_box: Option<D3D12_BOX>, row_offsets: &[usize], copied_width: usize) {
        assert!(!crate::query::copy_back("textures"));
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, crate::S_OK);
        let device = crate::device::device().unwrap();
        let dev = unsafe { &crate::device::state(device).pc };
        let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
        let src_desc = crate::resource::ResourceDesc { dimension: 3, width: 5, height, depth_or_array_size: 1, mip_levels: 1, format: 2, sample_count: 1, flags: 1, ..Default::default() };
        let dst_desc = crate::resource::ResourceDesc { dimension: 1, width: 2048, height: 1, depth_or_array_size: 1, mip_levels: 1, sample_count: 1, layout: 1, ..Default::default() };
        let props = |heap_type| crate::device::HeapProperties { heap_type, cpu_page_property: 0, memory_pool_preference: 0, creation_node_mask: 1, visible_node_mask: 1 };
        let make = |heap, desc: &crate::resource::ResourceDesc, initial| {
            let mut out = std::ptr::null_mut();
            assert_eq!(unsafe { crate::resource::create_committed_resource(device, &props(heap), 0, desc, initial, std::ptr::null(), &crate::slots::IID_D3D12_RESOURCE, &mut out) }, crate::S_OK);
            out.cast::<Header>()
        };
        let src = make(1, &src_desc, 0);
        let dst = make(3, &dst_desc, 0x400);
        let dst_cpu = unsafe { crate::resource::state(dst).va } as *mut u8;
        unsafe { dst_cpu.write_bytes(0xA5, 2048) };
        let image = unsafe { crate::resource::pc_resource(src) }.unwrap();
        assert_eq!(unsafe { image.GetDesc() }.Format, DXGI_FORMAT_R32G32B32A32_FLOAT);
        let rtv_heap: ID3D12DescriptorHeap = unsafe { dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() }) }.unwrap();
        let rtv = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
        unsafe { dev.CreateRenderTargetView(&image, None, rtv) };
        let sl = CopyLocation { resource: src, ty: 0, _pad: 0, offset: 0, format: 0, width: 0, height: 0, depth: 0, row_pitch: 0 };
        let dl = CopyLocation { resource: dst, ty: 1, _pad: 0, offset: 512, format: 2, width: footprint.0, height: footprint.1, depth: 1, row_pitch: 256 };
        let bytes = (copied_width * row_offsets.len() * 16) as u64;
        assert_eq!(texture_readback_rows(dev, &image, 0, &dl, at, source_box.as_ref()).map(|(offset, rows)| (offset, rows.payload())), Some((row_offsets[0] as u64, bytes)));
        let copied_before = crate::query::COPIED_BACK.load(Relaxed);
        let color = [0.25f32, 0.5, 0.75, 1.0];
        let desc = crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        let (ops, _allocator) = crate::list::record_indirect(desc, 0, DrawState::default(), |list| {
            crate::list::with_current(unsafe { crate::list::state(list) }, |c| unsafe {
                c.ResourceBarrier(&[crate::present::barrier(&image, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                if let Some(b) = source_box.as_ref() {
                    c.ClearRenderTargetView(rtv, &[0.0, 0.0, 0.0, 0.0], None);
                    let rect = windows::Win32::Foundation::RECT { left: b.left as i32, top: b.top as i32, right: b.right as i32, bottom: b.bottom as i32 };
                    c.ClearRenderTargetView(rtv, &color, Some(&[rect]));
                } else {
                    c.ClearRenderTargetView(rtv, &color, None);
                }
                c.ResourceBarrier(&[crate::present::barrier(&image, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COMMON)]);
            }).unwrap();
            GPU_TEXTURES.lock().unwrap().get_or_insert_with(Default::default).insert(src as usize);
            let slot = crate::slots::D3D12_GRAPHICS_COMMAND_LIST8.iter().position(|name| *name == "CopyTextureRegionX").unwrap();
            let copy: unsafe extern "system" fn(*mut Header, *const CopyLocation, u32, u32, u32, *const CopyLocation, *const D3D12_BOX, u32) =
                unsafe { std::mem::transmute(*(*list).table.add(slot)) };
            unsafe { copy(list, &dl, at.0, at.1, at.2, &sl, source_box.as_ref().map_or(std::ptr::null(), std::ptr::from_ref), 0) };
        }).unwrap();
        assert_eq!(ops.iter().filter(|op| matches!(op, crate::sched::Op::GuestReadback(_))).count(), 1);
        let worker = crate::sched::start_on("texture-readback-test", queue, dev);
        let (send, receive) = std::sync::mpsc::channel();
        worker.send(crate::sched::Work::Ops(ops));
        worker.send(crate::sched::Work::Then(Box::new(move || send.send(()).unwrap())));
        receive.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        let actual = unsafe { std::slice::from_raw_parts(dst_cpu, 2048) };
        let pixel: Vec<u8> = color.into_iter().flat_map(f32::to_le_bytes).collect();
        let mut expected = [0xA5; 2048];
        for &offset in row_offsets {
            expected[offset..offset + copied_width * 16].copy_from_slice(&pixel.repeat(copied_width));
        }
        assert_eq!(actual, expected);
        assert_eq!(crate::query::COPIED_BACK.load(Relaxed) - copied_before, bytes);
        unsafe {
            dev.GetDeviceRemovedReason().unwrap();
            crate::object::unkeep(src);
            crate::object::unkeep(dst);
        }
        println!("{bytes} GPU-written bytes reached CPU readback; neighboring bytes and row padding unchanged");
    }
}

#[cfg(test)]
mod descriptor_heap_tests {
    use super::{replace_descriptor_heaps, DrawState, RootArg};

    #[test]
    fn heap_changes_clear_only_tables_and_unset_omitted_heaps() {
        let mut d = DrawState {
            view_heap: 10,
            sampler_heap: 20,
            root: vec![RootArg::Table(11), RootArg::Address(30)],
            compute_root: vec![RootArg::Table(21), RootArg::Constants(vec![42])],
            ..Default::default()
        };
        replace_descriptor_heaps(&mut d, 10, 20);
        assert!(matches!(d.root[0], RootArg::Table(11)));
        assert!(matches!(d.compute_root[0], RootArg::Table(21)));
        replace_descriptor_heaps(&mut d, 10, 0);
        assert_eq!((d.view_heap, d.sampler_heap), (10, 0));
        assert!(matches!(d.root[0], RootArg::None));
        assert!(matches!(d.compute_root[0], RootArg::None));
        assert!(matches!(d.root[1], RootArg::Address(30)));
        assert!(matches!(&d.compute_root[1], RootArg::Constants(v) if v == &[42]));
        replace_descriptor_heaps(&mut d, 0, 0);
        assert_eq!((d.view_heap, d.sampler_heap), (0, 0));
    }
}

#[cfg(test)]
mod copy_format_tests {
    use super::copy_formats;

    #[test]
    fn region_copy_keeps_source_and_destination_states_on_separate_subresources() {
        use super::{region_subresources, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES};
        assert_eq!(region_subresources(true, Some(0), Some(1)), Ok((0, 1)));
        assert!(region_subresources(true, Some(1), Some(1)).is_err());
        assert!(region_subresources(true, None, None).is_err());
        assert_eq!(region_subresources(false, None, Some(7)), Ok((D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, 7)));
    }

    #[test]
    fn copy_pairs_follow_the_documented_table() {
        assert_eq!(copy_formats(3, 77), Some(4));
        assert_eq!(copy_formats(3, 78), Some(4));
        assert_eq!(copy_formats(17, 71), Some(4));
        assert_eq!(copy_formats(78, 3), Some(4));
        assert_eq!(copy_formats(3, 99), None);
        assert_eq!(copy_formats(3, 95), None);
        assert_eq!(super::copy_pair_new(3, 99), Some(4));
        assert_eq!(super::copy_pair_new(3, 98), Some(4));
        assert_eq!(super::copy_pair_new(19, 39), Some(1));
        assert_eq!(super::copy_pair_new(20, 41), Some(1));
        assert_eq!(super::copy_pair_new(19, 60), None);
        assert_eq!(super::copy_flag_names(0x80), "COPY_DEPTH_SAMPLE_TO_RED");
        assert_eq!(super::copy_flag_names(0x190), "RESUMMARIZE_HTILE | COPY_STENCIL_SAMPLE_TO_GREEN");
        assert_eq!(copy_formats(2, 3), Some(1));
        assert_eq!(copy_formats(28, 29), Some(1));
        assert_eq!(copy_formats(28, 87), None);
        assert_eq!(copy_formats(40, 41), None);
        assert_eq!(copy_formats(42, 67), Some(1));
    }
}

#[cfg(test)]
mod detiler_tests {
    use super::detiler_for;
    use crate::resource::ResourceDesc;

    #[test]
    fn detiler_matches_xg_on_every_subresource() {
        let mut detiled = 0;
        for &(w, h, a, mips, f) in &[(3840u64, 2160u32, 1u16, 1u16, 61u32), (2048, 2048, 1, 12, 98), (1024, 1024, 1, 11, 71), (1024, 512, 1, 11, 28), (512, 512, 6, 10, 10), (300, 200, 1, 9, 28), (1920, 1080, 1, 1, 87), (256, 256, 4, 9, 77), (130, 66, 1, 8, 98)] {
            let desc = ResourceDesc { dimension: 3, alignment: 0, width: w, height: h, depth_or_array_size: a, mip_levels: mips, format: f, sample_count: 1, sample_quality: 0, layout: 0, flags: 0 };
            let size = crate::xg::layout(&desc).expect("XG layout").size;
            let tiled: Vec<u8> = (0..size).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
            let c = crate::xg::Computer::new(&desc).expect("XG computer");
            let bc = matches!(f, 70..=84 | 94..=99);
            let bpe: u64 = match f { 61 => 1, 28 | 87 => 4, 10 => 8, 71 => 8, 77 | 98 => 16, _ => unreachable!() };
            for sub in 0..(mips as u32 * a as u32) {
                let (mip, slice) = (sub % mips as u32, sub / mips as u32);
                let (mw, mh) = ((w >> mip).max(1), ((h as u64) >> mip).max(1));
                let (ew, eh) = if bc { (mw.div_ceil(4), mh.div_ceil(4)) } else { (mw, mh) };
                let row_bytes = ew * bpe;
                let pitch = row_bytes.next_multiple_of(256);
                let (mut a1, mut a2) = (vec![0u8; (pitch * eh) as usize], vec![0u8; (pitch * eh) as usize]);
                unsafe { assert_eq!(c.copy_from(a2.as_mut_ptr(), sub, tiled.as_ptr(), pitch as u32, (pitch * eh) as u32), 0) };
                match detiler_for(&c, &desc, sub, mip, slice, eh as u32, row_bytes, pitch as u32, size) {
                    Some(d) => {
                        detiled += 1;
                        unsafe { d.copy(tiled.as_ptr(), a1.as_mut_ptr(), pitch) };
                        for y in 0..eh as usize {
                            let r = y * pitch as usize..y * pitch as usize + row_bytes as usize;
                            assert!(a1[r.clone()] == a2[r], "{w}x{h}x{a} format {f} mips {mips}: subresource {sub} row {y} differs");
                        }
                    }
                    None => {}
                }
            }
        }
        assert!(detiled > 40, "only {detiled} subresources detiled");
        println!("{detiled} subresources detiled, every one equal to XG");
    }

    #[test]
    fn console_textures_come_back_whole_through_the_fill_path() {
        use windows::Win32::Graphics::Direct3D::*;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::core::Interface;
        if crate::xg::Computer::new(&ResourceDesc { dimension: 3, width: 4, height: 4, depth_or_array_size: 1, mip_levels: 1, format: 28, sample_count: 1, ..Default::default() }).is_none() {
            println!("skipped: no XG");
            return;
        }
        let (dev, queue) = unsafe {
            let mut dev: Option<ID3D12Device> = None;
            if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
                println!("skipped: no device");
                return;
            }
            let dev = dev.unwrap();
            let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            (dev, queue)
        };
        let shapes: &[(u64, u32, u16, u16, u32)] = &[
            (512, 256, 1, 7, 98),
            (512, 512, 1, 8, 83),
            (512, 256, 1, 7, 71),
            (64, 1024, 1, 5, 71),
            (64, 1024, 1, 5, 72),
            (1024, 1024, 1, 11, 71),
            (256, 256, 64, 9, 83),
            (256, 256, 64, 9, 71),
            (512, 512, 32, 10, 98),
            (128, 256, 8, 1, 29),
            (1536, 1748, 1, 1, 56),
            (2560, 1440, 1, 1, 61),
            (1280, 720, 1, 1, 61),
            (64, 64, 32, 1, 56),
            (512, 1056, 1, 1, 95),
            (384, 384, 1, 5, 10),
            (4, 4, 1, 1, 71),
            (130, 66, 1, 0, 98),
        ];
        let mut checked = 0u32;
        for &(w, h, a, mips, f) in shapes {
            let desc = ResourceDesc { dimension: 3, alignment: 0, width: w, height: h, depth_or_array_size: a, mip_levels: mips, format: f, sample_count: 1, sample_quality: 0, layout: 0, flags: 0x300000 };
            let size = crate::xg::layout(&desc).expect("XG layout").size;
            let c = crate::xg::Computer::new(&desc).expect("XG computer");
            let pd = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: w, Height: h, DepthOrArraySize: a, MipLevels: mips, Format: DXGI_FORMAT(f as i32), SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default() };
            unsafe {
                let mut tex: Option<ID3D12Resource> = None;
                dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &pd, D3D12_RESOURCE_STATE_COMMON, None, &mut tex).unwrap();
                let tex = tex.unwrap();
                let pd = tex.GetDesc();
                let pc_mips = pd.MipLevels.max(1) as u32;
                let subs = pc_mips * a as u32;
                let mut fps = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); subs as usize];
                let mut rows = vec![0u32; subs as usize];
                let mut row_bytes = vec![0u64; subs as usize];
                let mut total = 0u64;
                dev.GetCopyableFootprints(&pd, 0, subs, 0, Some(fps.as_mut_ptr()), Some(rows.as_mut_ptr()), Some(row_bytes.as_mut_ptr()), Some(&mut total));
                let mut source = vec![0u8; total as usize];
                let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ (w << 20) ^ ((h as u64) << 4) ^ f as u64;
                for b in source.iter_mut() {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    *b = x as u8;
                }
                let mut tiled = vec![0u8; size as usize];
                for sub in 0..subs {
                    let fp = fps[sub as usize];
                    let p = fp.Footprint.RowPitch;
                    assert_eq!(c.copy_into(tiled.as_mut_ptr(), sub, source.as_ptr().add(fp.Offset as usize), p, p * rows[sub as usize].max(1)), 0, "{w}x{h}x{a} format {f}: XG lays out subresource {sub}");
                }
                let buffer = |heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| {
                    let bd = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: total, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
                    let mut r: Option<ID3D12Resource> = None;
                    dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &bd, state, None, &mut r).unwrap();
                    r.unwrap()
                };
                let (up, map) = if f == 61 {
                    super::texture_upload_plane(&dev, total).expect("retained video plane upload")
                } else {
                    let up = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                    let mut map = std::ptr::null_mut();
                    up.Map(0, None, Some(&mut map)).unwrap();
                    (up, map.cast::<u8>())
                };
                let back = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                for sub in 0..subs {
                    let fp = fps[sub as usize];
                    let hr = super::detile_subresource(&c, &desc, pc_mips, sub, rows[sub as usize], row_bytes[sub as usize], fp.Footprint.RowPitch, size, tiled.as_ptr(), map.add(fp.Offset as usize));
                    assert_eq!(hr, 0, "{w}x{h}x{a} format {f}: subresource {sub} detiled");
                }
                up.Unmap(0, None);
                let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
                let at = |r: &ID3D12Resource, sub: u32| D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(r), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub } };
                let placed = |r: &ID3D12Resource, fp: D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(r), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp } };
                list.ResourceBarrier(&[crate::present::barrier(&tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                for sub in 0..subs {
                    list.CopyTextureRegion(&at(&tex, sub), 0, 0, 0, &placed(&up, fps[sub as usize]), None);
                }
                list.ResourceBarrier(&[crate::present::barrier(&tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                for sub in 0..subs {
                    list.CopyTextureRegion(&placed(&back, fps[sub as usize]), 0, 0, 0, &at(&tex, sub), None);
                }
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
                let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
                queue.Signal(&fence, 1).unwrap();
                fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
                let mut map = std::ptr::null_mut();
                back.Map(0, None, Some(&mut map)).unwrap();
                let got = std::slice::from_raw_parts(map as *const u8, total as usize);
                for sub in 0..subs {
                    let fp = fps[sub as usize];
                    for y in 0..rows[sub as usize] as usize {
                        let r = fp.Offset as usize + y * fp.Footprint.RowPitch as usize;
                        let r = r..r + row_bytes[sub as usize] as usize;
                        assert!(got[r.clone()] == source[r], "{w}x{h}x{a} mips {mips} format {f}: subresource {sub} (mip {}, slice {}) row {y} differs from the console texture's", sub % pc_mips, sub / pc_mips);
                    }
                    checked += 1;
                }
                back.Unmap(0, None);
                println!("{w}x{h}x{a} mips {mips} (PC {pc_mips}) format {f}: {subs} subresources, {size} console bytes, every row back as the console texture held it");
            }
        }
        println!("{checked} subresources checked");
    }
}

#[cfg(test)]
mod view_range_tests {
    use super::view_range;

    #[test]
    fn raw_views_stay_inside_their_buffer() {
        assert_eq!(view_range(0, 1000, 1001), Ok(250));
        for at in [4, 8, 12, 20] {
            assert!(view_range(at, 64, 1000).unwrap_err().contains("multiple of 16"), "{at}");
        }
        assert_eq!(view_range(16, 984, 1000), Ok(246));
        assert_eq!(view_range(0, 1, 16), Ok(1));
        assert_eq!(view_range(0, 0, 16), Ok(1));
        assert!(view_range(0, 1001, 1001).unwrap_err().contains("last partial dword"));
        assert_eq!(view_range(0, 1001, 1001u64.next_multiple_of(4)), Ok(251));
        assert_eq!(view_range(992, 9, 1004), Ok(3));
        assert!(view_range(1600, 64, 1000).unwrap_err().contains("past the end"));
        assert!(view_range(512, 1000, 1000).unwrap_err().contains("past the end"));
        assert!(view_range(1008, 0, 1000).unwrap_err().contains("past the end"));
        assert!(view_range(u64::MAX - 3, 64, 1000).is_err());
    }

    #[test]
    fn views_off_16_bytes_start_at_the_boundary_below() {
        use super::view_range_at;
        for on in [false, true] {
            assert_eq!(view_range_at(0, 1000, 1001, on), Ok((0, 250, 0)));
            assert_eq!(view_range_at(16, 984, 1000, on), Ok((16, 246, 0)));
            assert!(view_range_at(1600, 64, 1000, on).unwrap_err().contains("past the end"));
        }
        assert_eq!(view_range_at(4, 5760, 5764, true), Ok((0, 1441, 4)));
        assert_eq!(view_range_at(12, 64, 65536, true), Ok((0, 19, 12)));
        assert_eq!(view_range_at(28, 64, 65536, true), Ok((16, 19, 12)));
        assert_eq!(view_range_at(8, 4, 65536, true), Ok((0, 3, 8)));
        assert_eq!(view_range_at(65532, 4, 65536, true), Ok((65520, 4, 12)));
        assert_eq!(view_range_at(20, 9, 1004, true), Ok((16, 4, 4)));
        assert_eq!(view_range_at(20, 0, 1000, true), Ok((16, 1, 4)));
        assert!(view_range_at(1004, 4, 1000, true).unwrap_err().contains("past the end"));
        assert!(view_range_at(996, 8, 1000, true).unwrap_err().contains("past the end"));
        assert!(view_range_at(996, 0, 996, true).unwrap_err().contains("past the end"));
        assert!(view_range_at(996, 5, 1001, true).unwrap_err().contains("last partial dword"));
        for at in [1, 2, 3, 5, 18, 31] {
            assert!(view_range_at(at, 64, 1000, true).unwrap_err().contains("not a multiple of 4"), "{at}");
        }
        for at in [4, 8, 12, 20, 1, 2] {
            assert!(view_range_at(at, 64, 1000, false).unwrap_err().contains("multiple of 16"), "{at}");
        }
        assert!(view_range_at(u64::MAX - 3, 64, 1000, true).is_err());
    }
}

#[cfg(test)]
#[path = "draw/compute_formats_tests.rs"]
mod compute_formats_tests;

#[cfg(test)]
#[path = "draw/compute_deferred_tests.rs"]
mod compute_deferred_tests;

#[cfg(test)]
mod pipeline_lifetime_tests {
    use super::*;

    #[test]
    #[ignore]
    fn compute_creation_prepares_native_state_without_a_dispatch() {
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, crate::S_OK);
        let code = 0xBF810000u32.to_le_bytes();
        let packet: Vec<u8> = [0x4005CF00u32, 0x6C090102, 0, 0x10001, 0x100001, 0, 0].into_iter().flat_map(u32::to_le_bytes).collect();
        let empty = crate::pso::DeserializeShader { instructions: std::ptr::null(), instructions_size: 0, metadata: std::ptr::null(), metadata_size: 0 };
        let mut desc = crate::pso::DeserializeDesc {
            root_signature: std::ptr::null_mut(),
            packet: packet.as_ptr(),
            packet_size: packet.len(),
            metadata: std::ptr::null(),
            metadata_size: 0,
            shaders: [empty; 7],
        };
        desc.shaders[0] = crate::pso::DeserializeShader { instructions: code.as_ptr(), instructions_size: code.len(), ..empty };
        let mut source = std::ptr::null_mut();
        let hr = unsafe { crate::pso::deserialize_compute_pipeline_state_x(std::ptr::null_mut(), &desc, &crate::slots::IID_D3D12_PIPELINE_STATE, &mut source) };
        assert_eq!(hr, crate::S_OK);
        let source = source as *mut Header;
        let key = source as usize;
        let native = PSO_PROGRESS.wait(std::time::Duration::from_secs(30), || {
            compute_translation_result(key).and_then(|result| match result {
                Ok(pipeline) => pipeline.generic.as_ref().and_then(|program| program.native.lock().unwrap().result()),
                Err(error) => Some(Err(error)),
            })
        });
        unsafe { crate::object::unkeep(source) };
        assert!(native.expect("constructor preparation timed out").is_ok());
        assert!(!COMPUTE_PIPELINES.lock().unwrap().as_ref().unwrap().contains_key(&key));
    }

    #[test]
    fn pipeline_cache_follows_the_final_source_reference() {
        let code = bb_shader::decode::decode(&0xBF810000u32.to_le_bytes()).unwrap();
        for _ in 0..128 {
            let desc = crate::pso::ComputeDesc {
                root_signature: std::ptr::null_mut(),
                cs: crate::pso::Bytecode { code: std::ptr::null(), length: 0 },
                node_mask: 0,
                cached: crate::pso::Bytecode { code: std::ptr::null(), length: 0 },
                flags: 0,
            };
            let mut source = std::ptr::null_mut();
            let hr = unsafe { crate::pso::create_compute_pipeline_state(std::ptr::null_mut(), &desc, &crate::slots::IID_D3D12_PIPELINE_STATE, &mut source) };
            assert_eq!(hr, crate::S_OK);
            let source = source as *mut Header;
            let key = source as usize;
            let translated = Arc::new(ComputePipeline {
                t: translate::translate_compute(&code, 0, [1, 1, 1]).unwrap(),
                generic: Some(Arc::new(ComputeProgram { dxil: vec![0; 1024 * 1024], source: None, phase: "native", native: Mutex::new(ComputeNative::Idle), continuations: Mutex::new(Vec::new()) })),
                variants: Mutex::new(ComputeVariants::default()),
            });
            let weak = Arc::downgrade(&translated);
            COMPUTE_PIPELINES.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, ComputeTranslation::Finished(Ok(translated)));
            PIPELINES.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, Err("refused".into()));
            unsafe { crate::object::keep(source) };
            unsafe { crate::object::unkeep(source) };
            assert!(weak.upgrade().is_some());
            unsafe { crate::object::unkeep(source) };
            assert!(weak.upgrade().is_none());
            assert!(!COMPUTE_PIPELINES.lock().unwrap().as_ref().unwrap().contains_key(&key));
            assert!(!PIPELINES.lock().unwrap().as_ref().unwrap().contains_key(&key));
        }
    }

    #[test]
    fn graphics_pipeline_releases_its_target_failures() {
        let code = bb_shader::decode::decode(&0xBF810000u32.to_le_bytes()).unwrap();
        let pipeline = Arc::new(Pipeline {
            vs: translate::translate_compute(&code, 0, [1, 1, 1]).unwrap(),
            ps: translate::translate_compute(&code, 0, [1, 1, 1]).unwrap(),
            vs_dxil: Vec::new(),
            ps_dxil: Vec::new(),
            count: 0,
            blend: D3D12_BLEND_DESC::default(),
            rasterizer: None,
            depth: None,
            depth_bounds: DepthBounds::Disabled,
            rect_gs: OnceLock::new(),
            by_targets: Mutex::new(HashMap::new()),
            mesh: false,
            topology_type: None,
        });
        let key = (Arc::as_ptr(&pipeline) as usize, vec![28], 4, false);
        PC_REFUSED.lock().unwrap().get_or_insert_with(Default::default).insert(key.clone());
        drop(pipeline);
        assert!(!PC_REFUSED.lock().unwrap().as_ref().unwrap().contains(&key));
    }
}

#[cfg(test)]
mod resident_cache_tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RESERVE, MEM_RELEASE, PAGE_READWRITE};

    #[test]
    fn resident_cache_allocates_only_the_used_snapshot() {
        unsafe {
            assert_eq!(crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()), crate::S_OK);
            let pc = pc().unwrap();
            let bytes = 65540u64;
            let source = VirtualAlloc(std::ptr::null(), bytes as usize, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as u64;
            assert_ne!(source, 0);
            (source as *mut u32).write(0x12345678);
            let before = RESIDENT_BYTES.load(Relaxed);
            for _ in 0..128 {
                pc.resident_view(source, bytes).unwrap();
            }
            let entry = RESIDENT.lock().unwrap().as_ref().unwrap().get(&(source, bytes)).unwrap().clone();
            {
                let resident = entry.lock().unwrap();
                assert_eq!(resident.copies.iter().filter(|r| r.is_some()).count(), 1);
                let snapshot = resident.copies.iter().flatten().next().unwrap();
                assert_eq!(snapshot.bytes, 131072);
                assert_eq!(snapshot.resource.GetDesc().Width, 131072);
                assert_eq!((snapshot.cpu as *const u32).read(), 0x12345678);
            }
            assert_eq!(RESIDENT_BYTES.load(Relaxed), before + 131072);
            let device = crate::device::device().unwrap();
            let device = &crate::device::state(device).pc;
            assert!(ResidentCopy::new(device, RESIDENT_BUDGET + 1).is_err());
            assert!(ResidentCopy::new(device, u64::MAX).is_err());
            assert_eq!(RESIDENT_BYTES.load(Relaxed), before + 131072);
            drop(entry);
            RESIDENT.lock().unwrap().as_mut().unwrap().remove(&(source, bytes));
            assert_eq!(RESIDENT_BYTES.load(Relaxed), before);
            assert_ne!(VirtualFree(source as *mut _, 0, MEM_RELEASE), 0);
        }
    }
}

#[cfg(test)]
mod blend_factor_tests {
    use super::*;

    #[test]
    fn blend_factors_match_measured_codes_and_reject_gaps() {
        let packet_for = |src_code: u32| -> Vec<u8> {
            let mut w = vec![0u32; 95];
            w[60] = u32::MAX;
            w[86] = u32::MAX;
            w[52] = (1 << 30) | (1 << 29) | (1 << 16) | src_code;
            w.into_iter().flat_map(|x| x.to_le_bytes()).collect()
        };
        for code in (0..=10u32).chain(13..=18u32) {
            let desc = decode_blend(&packet_for(code)).unwrap();
            assert_eq!(desc.RenderTarget[0].SrcBlend, D3D12_BLEND(code as i32 + 1));
        }
        for bad in [11u32, 12, 19, 31] {
            assert!(decode_blend(&packet_for(bad)).is_err());
        }
    }
}

#[cfg(test)]
mod topology_tests {
    use crate::pso::serialized_topology_type;

    fn probe(name: &str) -> Option<Vec<u8>> {
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/pso_probe/out_h42").join(name)).ok()
    }

    #[test]
    fn the_kit_serializer_keeps_the_topology_type_in_the_pipeline_metadata() {
        for pair in ["a", "b"] {
            let Some(triangle) = probe(&format!("{pair}_t3_packet.bin")) else { return };
            let base = probe(&format!("{pair}_t3_meta.bin")).unwrap();
            for t in [1u32, 2, 3, 4, 19, 32] {
                let meta = probe(&format!("{pair}_t{t}_meta.bin")).unwrap();
                assert_eq!(serialized_topology_type(&meta), Some(t), "pair {pair} type {t}");
                assert_eq!(probe(&format!("{pair}_t{t}_packet.bin")).unwrap(), triangle, "pair {pair} type {t}: the packet does not change with the type");
                let differing: Vec<usize> = (0..meta.len()).filter(|i| meta[*i] != base[*i]).collect();
                assert!(meta.len() == base.len() && differing.iter().all(|i| *i < 4 || *i == 38), "pair {pair} type {t}: bytes {differing:?}");
            }
        }
        assert_eq!(serialized_topology_type(&[0u8; 40]), None);
    }

    #[test]
    fn the_title_pipelines_read_as_triangle_and_rect() {
        let dir = match std::env::var_os("BLACKBEBE_CORPUS") {
            Some(d) => std::path::PathBuf::from(d),
            None => std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/corpus"),
        };
        let read = |n: &str| std::fs::read(dir.join(format!("{n}_sg_meta.bin"))).ok();
        let Some(scene) = read("017676") else {
            println!("skipped: no corpus at {}", dir.display());
            return;
        };
        assert_eq!(serialized_topology_type(&scene), Some(3));
        assert_eq!(serialized_topology_type(&read("017685").unwrap()), Some(3));
        assert_eq!(serialized_topology_type(&read("027256").unwrap()), Some(3));
        assert_eq!(serialized_topology_type(&read("000085").unwrap()), Some(crate::pso::TOPOLOGY_TYPE_RECT));
        if std::env::var_os("BLACKBEBE_CORPUS_TALLY").is_some() {
            let mut tally = std::collections::BTreeMap::new();
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                if e.file_name().to_string_lossy().ends_with("_sg_meta.bin") {
                    *tally.entry(serialized_topology_type(&std::fs::read(e.path()).unwrap())).or_insert(0u32) += 1;
                }
            }
            println!("the title's graphics pipelines by primitive topology type: {tally:?}");
            assert!(tally.keys().all(|k| matches!(k, Some(3) | Some(19))), "{tally:?}");
        }
    }

    #[test]
    fn mismatches_and_unwritten_topologies_are_named() {
        use super::{topology_mismatch, unwritten_topology};
        assert_eq!(topology_mismatch(Some(3), 4), None);
        assert_eq!(topology_mismatch(Some(3), 5), None);
        assert_eq!(topology_mismatch(Some(19), 17), None);
        assert_eq!(topology_mismatch(None, 17), None);
        assert!(topology_mismatch(Some(19), 4).unwrap().contains("type 19 drawn with list topology 4"));
        assert!(topology_mismatch(Some(3), 17).is_some());
        assert!(topology_mismatch(Some(32), 4).is_some());
        assert_eq!(topology_mismatch(Some(32), 19), None);
        for t in [1, 2, 3, 4, 5, 6, 10, 11, 12, 13, 17, 33] {
            assert!(unwritten_topology(t).is_none(), "topology {t}");
        }
        assert!(unwritten_topology(18).unwrap().contains("line loop"));
        assert!(unwritten_topology(19).unwrap().contains("quad list"));
        assert!(unwritten_topology(20).unwrap().contains("quad strip"));
    }
}

#[cfg(test)]
mod rect_tests {
    use windows::Win32::Graphics::Direct3D::*;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::Interface;

    const W: u32 = 64;
    const H: u32 = 48;
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct Rig {
        dev: ID3D12Device,
        queue: ID3D12CommandQueue,
        root: ID3D12RootSignature,
    }

    fn rig() -> Option<Rig> {
        crate::dxc::WAIT_FULLY.with(|w| w.set(true));
        unsafe {
            let mut dev: Option<ID3D12Device> = None;
            if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
                println!("skipped: no device");
                return None;
            }
            let dev = dev?;
            let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).ok()?;
            let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC { Version: D3D_ROOT_SIGNATURE_VERSION_1_1, Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1::default() } };
            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).ok()?;
            let blob = blob?;
            let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).ok()?;
            Some(Rig { dev, queue, root })
        }
    }

    const PS: &str = "float4 main(float4 pos : SV_Position, float4 a0 : A0, nointerpolation float4 f0 : F0) : SV_Target { return float4(a0.xyz, f0.x); }\n";

    fn draw(rig: &Rig, vs: &str, rect: bool, topology: D3D_PRIMITIVE_TOPOLOGY, count: u32, start: u32) -> Vec<[f32; 4]> {
        draw_with_depth(rig, vs, rect, topology, count, start, None)
    }

    fn draw_with_depth(rig: &Rig, vs: &str, rect: bool, topology: D3D_PRIMITIVE_TOPOLOGY, count: u32, start: u32, depth: Option<(f32, bool)>) -> Vec<[f32; 4]> {
        let vs = crate::dxc::compile(vs, "vs_6_6").expect("the vertex shader compiles");
        let ps = crate::dxc::compile(PS, "ps_6_6").expect("the pixel shader compiles");
        let gs = if rect { crate::dxc::compile(&super::rect_gs_source(1), "gs_6_6").expect("the rect list geometry shader compiles") } else { Vec::new() };
        let mesh = depth.is_some_and(|(_, mesh)| mesh);
        let ms = if mesh {
            crate::dxc::compile(
                "struct V { float4 pos : SV_Position; float4 a0 : A0; nointerpolation float4 f0 : F0; }; [outputtopology(\"triangle\")] [numthreads(1,1,1)] void main(out vertices V v[3], out indices uint3 i[1]) { SetMeshOutputCounts(3,1); static const float2 p[3] = { float2(-1,1), float2(-1,-3), float2(3,1) }; for (uint j=0;j<3;j++) { v[j].pos=float4(p[j],0.25,1); v[j].a0=0; v[j].f0=7; } i[0]=uint3(0,1,2); }",
                "ms_6_6",
            ).expect("the mesh shader compiles")
        } else {
            Vec::new()
        };
        let code = |b: &Vec<u8>| if b.is_empty() { D3D12_SHADER_BYTECODE::default() } else { D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr() as *const _, BytecodeLength: b.len() } };
        let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
        formats[0] = DXGI_FORMAT_R32G32B32A32_FLOAT;
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0].RenderTargetWriteMask = 0xF;
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(rig.root.clone())),
            VS: code(&vs),
            GS: code(&gs),
            PS: code(&ps),
            BlendState: blend,
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            RTVFormats: formats,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        if depth.is_some() {
            desc.DSVFormat = DXGI_FORMAT_D32_FLOAT;
            desc.DepthStencilState.DepthEnable = true.into();
            desc.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        }
        unsafe {
            let pso: windows::core::Result<ID3D12PipelineState> = if mesh {
                use super::{DepthStream, MeshStream, Sub, create_stream_pso, depth_desc1};
                let graphics = MeshStream {
                    root: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, rig.root.as_raw()),
                    ms: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, code(&ms)),
                    ps: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, desc.PS),
                    blend: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, desc.BlendState),
                    mask: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, desc.SampleMask),
                    raster: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, desc.RasterizerState),
                    rts: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, D3D12_RT_FORMAT_ARRAY { RTFormats: desc.RTVFormats, NumRenderTargets: desc.NumRenderTargets }),
                    dsv: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, desc.DSVFormat),
                    sample: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, desc.SampleDesc),
                };
                create_stream_pso(&rig.dev.cast().unwrap(), &DepthStream {
                    graphics,
                    depth: Sub::new(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth_desc1(desc.DepthStencilState)),
                })
            } else if depth.is_some() {
                super::create_graphics_depth_bounds_pso(&rig.dev, &desc, &rig.root)
            } else {
                rig.dev.CreateGraphicsPipelineState(&desc)
            };
            drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
            let pso = pso.expect("the PC makes the pipeline");
            let td = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: W as u64, Height: H, DepthOrArraySize: 1, MipLevels: 1, Format: DXGI_FORMAT_R32G32B32A32_FLOAT, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default() };
            let mut target: Option<ID3D12Resource> = None;
            rig.dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &td, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut target).unwrap();
            let target = target.unwrap();
            let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut total = 0u64;
            rig.dev.GetCopyableFootprints(&td, 0, 1, 0, Some(&mut fp), None, None, Some(&mut total));
            let bd = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: total, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
            let mut back: Option<ID3D12Resource> = None;
            rig.dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &bd, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back).unwrap();
            let back = back.unwrap();
            let heap: ID3D12DescriptorHeap = rig.dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() }).unwrap();
            let rtv = heap.GetCPUDescriptorHandleForHeapStart();
            rig.dev.CreateRenderTargetView(&target, None, rtv);
            let alloc: ID3D12CommandAllocator = rig.dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = rig.dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            list.SetGraphicsRootSignature(&rig.root);
            list.SetPipelineState(&pso);
            let depth_target = depth.map(|(z, _)| {
                let td = D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_D32_FLOAT, Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, ..td };
                let mut ds: Option<ID3D12Resource> = None;
                rig.dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &td, D3D12_RESOURCE_STATE_DEPTH_WRITE, None, &mut ds).unwrap();
                let ds = ds.unwrap();
                let heap: ID3D12DescriptorHeap = rig.dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() }).unwrap();
                let handle = heap.GetCPUDescriptorHandleForHeapStart();
                rig.dev.CreateDepthStencilView(&ds, None, handle);
                list.ClearDepthStencilView(handle, D3D12_CLEAR_FLAG_DEPTH, z, 0, None);
                (ds, heap, handle)
            });
            list.OMSetRenderTargets(1, Some(&rtv), false, depth_target.as_ref().map(|(_, _, handle)| handle as *const _));
            list.ClearRenderTargetView(rtv, &[0.0; 4], None);
            list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: W as f32, Height: H as f32, MinDepth: 0.0, MaxDepth: 1.0 }]);
            list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: W as i32, bottom: H as i32 }]);
            list.IASetPrimitiveTopology(topology);
            if depth.is_some() {
                let list1: ID3D12GraphicsCommandList1 = list.cast().unwrap();
                for (left, right, min, max) in [(0, W / 3, 0.125, 0.375), (W / 3, 2 * W / 3, 0.625, 0.875), (2 * W / 3, W, 0.0, 1.0)] {
                    list.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: left as i32, top: 0, right: right as i32, bottom: H as i32 }]);
                    list1.OMSetDepthBounds(min, max);
                    if mesh {
                        list.cast::<ID3D12GraphicsCommandList6>().unwrap().DispatchMesh(1, 1, 1);
                    } else {
                        list.DrawInstanced(count, 1, start, 0);
                    }
                }
            } else {
                list.DrawInstanced(count, 1, start, 0);
            }
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::transmute_copy(&target), Subresource: 0, StateBefore: D3D12_RESOURCE_STATE_RENDER_TARGET, StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE }) },
            }]);
            let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&target), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
            let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&back), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp } };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            list.Close().expect("the list closes");
            rig.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let fence: ID3D12Fence = rig.dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            rig.queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).unwrap();
            let mut out = Vec::with_capacity((W * H) as usize);
            for y in 0..H as usize {
                let row = (p as *const u8).add(fp.Offset as usize + y * fp.Footprint.RowPitch as usize) as *const [f32; 4];
                for x in 0..W as usize {
                    out.push(row.add(x).read_unaligned());
                }
            }
            back.Unmap(0, None);
            out
        }
    }

    fn vs(corners: &[[f32; 2]], scale: [f32; 2], offset: [f32; 2], w: f32, base: u32) -> String {
        let list: Vec<String> = corners.iter().map(|c| format!("float2({:?}, {:?})", c[0], c[1])).collect();
        format!(
            "struct V {{ float4 pos : SV_Position; float4 a0 : A0; nointerpolation float4 f0 : F0; }};\n\
             static const float2 P[{n}] = {{ {} }};\n\
             V main(uint id : SV_VertexID) {{\n    float2 p = P[id + {base}u] * float2({:?}, {:?}) + float2({:?}, {:?});\n    V o;\n    o.pos = float4(p * {w:?}, 0.25 * {w:?}, {w:?});\n    o.a0 = float4(p.x, p.y, 2.0 * p.x + 3.0 * p.y + 1.0, 1.0);\n    o.f0 = float4(7.0, 7.0, 7.0, 7.0);\n    return o;\n}}\n",
            list.join(", "),
            scale[0],
            scale[1],
            offset[0],
            offset[1],
            n = corners.len()
        )
    }

    fn check(name: &str, px: &[[f32; 4]], (x0, x1, y0, y1): (f32, f32, f32, f32)) {
        let mut covered = 0;
        for y in 0..H {
            for x in 0..W {
                let (nx, ny) = ((x as f32 + 0.5) / W as f32 * 2.0 - 1.0, 1.0 - (y as f32 + 0.5) / H as f32 * 2.0);
                let p = px[(y * W + x) as usize];
                let inside = nx > x0 && nx < x1 && ny > y0 && ny < y1;
                assert_eq!(p[3] == 7.0, inside, "{name}: pixel ({x}, {y}) covered {} but inside {inside}", p[3] == 7.0);
                if inside {
                    covered += 1;
                    let want = [nx, ny, 2.0 * nx + 3.0 * ny + 1.0];
                    assert!((0..3).all(|k| (p[k] - want[k]).abs() < 1e-4), "{name}: pixel ({x}, {y}) carries {p:?}, wanted {want:?}");
                }
            }
        }
        assert!(covered > 0, "{name}: nothing covered");
    }

    #[test]
    #[ignore]
    fn depth_bounds_cull_against_stored_depth_and_update_between_draws() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let rig = rig().expect("a D3D12 device");
        assert!(super::depth_bounds_supported(&rig.dev));
        let corners = [[-1.0, 1.0], [-1.0, -1.0], [1.0, -1.0]];
        for mesh in [false, true] {
            let px = draw_with_depth(&rig, &vs(&corners, [1.0, 1.0], [0.0, 0.0], 1.0, 0), !mesh, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, 3, 0, Some((0.75, mesh)));
            for y in 0..H {
                for x in 0..W {
                    assert_eq!(px[(y * W + x) as usize][3], if x < W / 3 { 0.0 } else { 7.0 }, "mesh {mesh} pixel {x},{y}");
                }
            }
        }
        assert_ne!(super::native_target_key(&[28], 4, 40, false), super::native_target_key(&[28], 4, 40, true));
    }

    #[test]
    fn rect_lists_cover_their_whole_rectangle_in_every_vertex_order() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rig) = rig() else { return };
        let full = [[-1.0f32, 1.0], [-1.0, -1.0], [1.0, -1.0]];
        let inner = [[-0.5f32, 0.5], [-0.5, -0.25], [0.75, -0.25]];
        for (set, corners, bounds) in [("full", full, (-1.0f32, 1.0f32, -1.0f32, 1.0f32)), ("inner", inner, (-0.5, 0.75, -0.25, 0.5))] {
            for order in [[0usize, 1, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0], [1, 0, 2], [0, 2, 1]] {
                let c: Vec<[f32; 2]> = order.iter().map(|k| corners[*k]).collect();
                for w in [1.0f32, 2.0] {
                    let px = draw(&rig, &vs(&c, [1.0, 1.0], [0.0, 0.0], w, 0), true, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, 3, 0);
                    check(&format!("{set} order {order:?} w {w}"), &px, bounds);
                }
            }
        }
        let px = draw(&rig, &vs(&[[0.0, 0.0], [0.0, 1.0], [1.0, 1.0]], [2.0, -2.0], [-1.0, 1.0], 1.0, 0), true, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, 3, 0);
        check("unit corners scaled", &px, (-1.0, 1.0, -1.0, 1.0));
        let px = draw(&rig, &vs(&[[0.0, 0.0], [0.0, 2160.0], [3840.0, 2160.0]], [2.0 / 3840.0, -2.0 / 2160.0], [-1.0, 1.0], 1.0, 0), true, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, 3, 0);
        check("pixel corners scaled", &px, (-1.0, 1.0, -1.0, 1.0));
        let px = draw(&rig, &vs(&full, [1.0, 1.0], [0.0, 0.0], 1.0, 0), false, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, 3, 0);
        assert_eq!(px.iter().filter(|p| p[3] == 7.0).count() as u32, W * H / 2);
    }

    #[test]
    fn a_plain_draws_start_vertex_reaches_the_shader_only_through_the_base_vertex() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rig) = rig() else { return };
        let buffer = [[1.0f32, 1.0], [1.0, 0.0], [0.0, 1.0], [0.0, 0.0], [0.0, 2.0], [2.0, 0.0]];
        let covered = |base: u32, start: u32| draw(&rig, &vs(&buffer, [2.0, -2.0], [-1.0, 1.0], 1.0, base), false, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, 3, start).iter().filter(|p| p[3] == 7.0).count() as u32;
        assert_eq!(covered(0, 0), W * H / 2, "vertices 0-2: the half triangle");
        assert_eq!(covered(0, 3), W * H / 2, "start 3 with no base vertex: SV_VertexID still counts from 0 (the bug of runs 83-87)");
        assert_eq!(covered(3, 3), W * H, "start 3 handed over as the base vertex: the whole target");
    }
}
