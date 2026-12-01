
use super::*;

const NULL_KINDS: u32 = 8;
pub(super) const PAGE_SLOTS: u32 = 2048;
const SAMPLER_RING_MIN: u32 = 256;
const FILLS_PER_SYNC: usize = 64;
const MAKES_PER_SYNC: usize = 16;
const MAKE_MS: u128 = 4;
const MAKE_BUDGET_SHARE: f64 = 0.85;

pub(super) fn take_later(later: &mut std::collections::VecDeque<u32>, queued: &mut std::collections::HashSet<u32>, max: usize, mut room: impl FnMut() -> bool) -> Vec<u32> {
    let mut out = Vec::new();
    while out.len() < max && room() {
        let Some(k) = later.pop_front() else { break };
        queued.remove(&k);
        out.push(k);
    }
    out
}

fn srv_null_kind(n: u64) -> u32 {
    use crate::descriptors::*;
    match view_desc(KIND_SRV, n).and_then(|(_, d)| d) {
        Some(ViewDesc::Srv(d)) => match d.ViewDimension.0 {
            2 => 1,
            3 => 2,
            5 => 4,
            8 => 5,
            9 => 6,
            _ => 3,
        },
        _ => 3,
    }
}
pub(super) const VIEWS_MAX: u32 = 1_000_000;
const META_HEADER: u32 = 16;
const META_SLOT: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Layout {
    pub view_base: u64,
    pub view_slots: u32,
    pub pool_first: u32,
    pub pool_pages: u32,
    pub sampler_base: u64,
    pub sampler_slots: u32,
    pub sampler_first: u32,
    pub nulls: u32,
    pub page_table: u32,
    pub null_sampler: u32,
}

impl Layout {
    pub fn views_total(&self) -> u32 {
        self.page_table + 3
    }

    pub fn words_view(&self) -> u32 {
        self.page_table + 1
    }

    pub fn typed_meta_view(&self) -> u32 {
        self.page_table + 2
    }

    pub fn pool_slots(&self) -> u32 {
        self.pool_pages * PAGE_SLOTS
    }

    pub fn pages(&self) -> u32 {
        self.view_slots.div_ceil(PAGE_SLOTS)
    }

    pub fn with_pool(&self, pages: u32) -> Layout {
        let nulls = self.pool_first + pages * PAGE_SLOTS;
        Layout { pool_pages: pages, nulls, page_table: nulls + NULL_KINDS, ..*self }
    }
}

#[allow(dead_code)]
pub(super) fn slot_index(m: &Layout, page_table: &[u32], address: u64) -> Option<u32> {
    if address < m.view_base || (address - m.view_base) / 32 >= m.view_slots as u64 {
        return None;
    }
    let o = address - m.view_base;
    let base = *page_table.get((o >> 16) as usize)?;
    (base != u32::MAX).then_some(base + ((o & 0xFFFF) >> 5) as u32)
}

pub(super) fn plan(heaps: &[(u64, usize, u32)], visible: &[u64], ring_views: u32, samplers_total: u32, views_max: u32) -> Option<Layout> {
    let largest = |t: u32| heaps.iter().filter(|h| h.2 == t && visible.contains(&h.0)).max_by_key(|h| h.1).copied();
    let (vb, vbytes, _) = largest(0)?;
    let view_slots = (vbytes / 32) as u32;
    let (sampler_base, sampler_slots) = match largest(1) {
        Some((b, bytes, _)) if (bytes / 16) as u32 + 1 + SAMPLER_RING_MIN <= samplers_total => (b, (bytes / 16) as u32),
        _ => (0, 0),
    };
    let room = views_max.checked_sub(ring_views + NULL_KINDS + 3)? / PAGE_SLOTS;
    let pool_pages = view_slots.div_ceil(PAGE_SLOTS).min(room);
    if pool_pages == 0 {
        return None;
    }
    let base = Layout {
        view_base: vb,
        view_slots,
        pool_first: ring_views,
        pool_pages: 0,
        sampler_base,
        sampler_slots,
        sampler_first: samplers_total - sampler_slots - 1,
        nulls: 0,
        page_table: 0,
        null_sampler: samplers_total - 1,
    };
    Some(base.with_pool(pool_pages))
}
pub(super) fn device_can(dev: &ID3D12Device) -> bool {
    let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
    let (a, b) = unsafe {
        (
            dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, &mut o as *mut _ as *mut _, std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32).is_ok(),
            dev.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, &mut sm as *mut _ as *mut _, std::mem::size_of::<D3D12_FEATURE_DATA_SHADER_MODEL>() as u32).is_ok(),
        )
    };
    let ok = a && b && o.ResourceBindingTier.0 >= D3D12_RESOURCE_BINDING_TIER_3.0 && sm.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;
    crate::warn(format_args!("mirrored heap: resource binding tier {} (query {a}), highest shader model {:#x} (query {b}): {}", o.ResourceBindingTier.0, sm.HighestShaderModel.0, if ok { "can be made" } else { "not made (draws that index descriptors at run time are refused)" }));
    ok
}

pub(super) fn make_nulls(dev: &ID3D12Device, views: &ID3D12DescriptorHeap, view_size: u32, samplers: &ID3D12DescriptorHeap, sampler_size: u32, m: &Layout) {
    unsafe {
        let start = views.GetCPUDescriptorHandleForHeapStart().ptr;
        for k in 0..NULL_KINDS {
            write_null(dev, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + ((m.nulls + k) * view_size) as usize }, k);
        }
        write_null_sampler(dev, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: samplers.GetCPUDescriptorHandleForHeapStart().ptr + (m.null_sampler * sampler_size) as usize });
    }
}

fn write_null(dev: &ID3D12Device, h: D3D12_CPU_DESCRIPTOR_HANDLE, k: u32) {
    if k == 7 {
        let u = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 1, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } },
        };
        unsafe { dev.CreateUnorderedAccessView(None, None, Some(&u), h) };
        return;
    }
    let mut d = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, ..Default::default() };
    unsafe {
        match k {
            0 => {
                d.Format = DXGI_FORMAT_R32_TYPELESS;
                d.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
                d.Anonymous.Buffer = D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 1, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW };
            }
            1 => d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE1D,
            2 => d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE1DARRAY,
            3 => d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D,
            4 => d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            5 => d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE3D,
            _ => d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURECUBE,
        }
        if k >= 1 {
            d.Anonymous.Texture2D.MipLevels = u32::MAX;
        }
        dev.CreateShaderResourceView(None, Some(&d), h);
    }
}

fn write_null_sampler(dev: &ID3D12Device, h: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let s = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        MaxLOD: f32::MAX,
        ..Default::default()
    };
    unsafe { dev.CreateSampler(&s, h) };
}

pub(super) fn null_index(m: &Layout, r: &Resource) -> Result<u32, String> {
    let tex = |dim: u32| match dim {
        0 => 1,
        4 => 2,
        2 => 5,
        3 => 6,
        5 => 4,
        _ => 3,
    };
    Ok(match r {
        Resource::TableBuffer { .. } | Resource::TableTyped { .. } => m.nulls,
        Resource::TableRwBuffer { .. } | Resource::TableRwTyped { .. } => m.nulls + 7,
        Resource::TableTexture { dim, .. } => m.nulls + if *dim == 3 { 3 } else { tex(*dim) },
        Resource::TableImage { dim, uav: false, .. } => m.nulls + tex(*dim),
        Resource::TableSampler { .. } | Resource::TableSamplerCmp { .. } => m.null_sampler,
        Resource::TableWords { .. } => m.words_view(),
        other => return Err(format!("{other:?} at a run-time address has no null view")),
    })
}

#[derive(Clone, Copy, Default)]
struct SlotMeta {
    typed_srv_bad: bool,
    typed_uav_fmt: u16,
    typed_uav_bad: bool,
}

pub(super) const NOT_NULL: u8 = 0xFF;

pub(super) enum Put<'a> {
    Null(u32),
    Copy(D3D12_CPU_DESCRIPTOR_HANDLE),
    Srv(&'a ID3D12Resource, &'a D3D12_SHADER_RESOURCE_VIEW_DESC),
}

pub(super) fn put(dev: &ID3D12Device, dst: D3D12_CPU_DESCRIPTOR_HANDLE, held: &mut u8, v: Put) -> bool {
    match v {
        Put::Null(k) => {
            if *held as u32 == k {
                return false;
            }
            write_null(dev, dst, k);
            *held = k as u8;
        }
        Put::Copy(src) => {
            unsafe { dev.CopyDescriptorsSimple(1, dst, src, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
            *held = NOT_NULL;
        }
        Put::Srv(res, desc) => {
            unsafe { dev.CreateShaderResourceView(res, Some(desc), dst) };
            *held = NOT_NULL;
        }
    }
    true
}

#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub(super) struct SyncCost {
    pub syncs: u64,
    pub us: u64,
    pub us_max: u64,
    pub us_scan: u64,
    pub written: u64,
    pub null_kept: u64,
    pub words_skipped: u64,
    pub ring_frame_max: u32,
}

impl SyncCost {
    pub fn line(&self, ring: u32) -> String {
        let n = self.syncs.max(1) as f64;
        let frames = if self.ring_frame_max > 0 { format!("{:.1}", ring as f64 / self.ring_frame_max as f64) } else { "-".into() };
        format!(
            "sync cost over the last {} syncs: {:.2} ms a sync (most {:.2} ms; the scan {:.2} ms), {:.0} slots written a sync, {:.0} null views already in place (no D3D12 call), {:.0} words entries not computed; per-frame ring views at most {} of a ring of {} ({frames} frames)",
            self.syncs,
            self.us as f64 / n / 1000.0,
            self.us_max as f64 / 1000.0,
            self.us_scan as f64 / n / 1000.0,
            self.written as f64 / n,
            self.null_kept as f64 / n,
            self.words_skipped as f64 / n,
            self.ring_frame_max,
            ring
        )
    }
}

pub(super) fn pages_with_records(mem: &[u8]) -> u32 {
    let slots = mem.len() / 32;
    let mut pages = 0;
    for first in (0..slots).step_by(PAGE_SLOTS as usize) {
        let end = (first + PAGE_SLOTS as usize).min(slots);
        if (first..end).any(|k| unsafe { (mem.as_ptr().add(k * 32) as *const u32).read_unaligned() } == crate::descriptors::MAGIC) {
            pages += 1;
        }
    }
    pages
}

#[derive(Default)]
pub(super) struct SyncState {
    held: Vec<u8>,
    pub cost: SyncCost,
    words_stale: bool,
    last_ring: Option<u32>,
    refused_page: Vec<bool>,
    pub pages_refused_distinct: u32,
    views: Vec<[u64; 3]>,
    samplers: Vec<[u64; 2]>,
    frame: Option<u64>,
    unfilled: Vec<usize>,
    buffer_slots: HashMap<u64, (D3D12_CPU_DESCRIPTOR_HANDLE, u32)>,
    unfilled_set: std::collections::HashSet<usize>,
    later: std::collections::VecDeque<u32>,
    later_set: std::collections::HashSet<u32>,
    pub made_later: u64,
    pub cpu_buffers: u64,
    pub uav_textures: u64,
    pub other: u64,
    pub syncs: u64,
    pub changed: u64,
    page_of: Vec<u32>,
    pages_used: u32,
    pub pages_refused: u64,
    page_table: Option<(ID3D12Resource, usize)>,
    words: Option<(ID3D12Resource, usize)>,
    words_unknown: Vec<bool>,
    pub words_unknown_slots: u64,
    words_unknown_why: String,
    typed_meta: Option<(ID3D12Resource, usize)>,
    slot_meta: Vec<SlotMeta>,
    typed_srv_bad: u64,
    typed_srv_bad_why: String,
    typed_uav_bad: u64,
    typed_uav_bad_why: String,
    typed_uav_formats: std::collections::BTreeMap<u32, u32>,
}

pub(super) fn make_page_table(dev: &ID3D12Device, views: &ID3D12DescriptorHeap, view_size: u32, m: &Layout) -> Option<SyncState> {
    let pages = m.pages();
    let bytes = (pages as u64 * 4).next_multiple_of(256);
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let mut res: Option<ID3D12Resource> = None;
    unsafe {
        dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut res).ok()?;
        let res = res?;
        let mut p = std::ptr::null_mut();
        res.Map(0, None, Some(&mut p)).ok()?;
        std::ptr::write_bytes(p as *mut u8, 0xFF, bytes as usize);
        let v = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: (bytes / 4) as u32, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
        };
        let h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.GetCPUDescriptorHandleForHeapStart().ptr + (m.page_table * view_size) as usize };
        dev.CreateShaderResourceView(&res, Some(&v), h);
        let words = make_words_table(dev, views, view_size, m);
        let typed_meta = make_typed_meta_table(dev, views, view_size, m);
        Some(SyncState {
            page_of: vec![u32::MAX; pages as usize],
            page_table: Some((res, p as usize)),
            words,
            words_unknown: vec![false; m.pool_slots() as usize],
            held: vec![NOT_NULL; m.pool_slots() as usize],
            refused_page: vec![false; pages as usize],
            typed_meta,
            slot_meta: vec![SlotMeta::default(); m.pool_slots() as usize],
            ..Default::default()
        })
    }
}

fn make_typed_meta_table(dev: &ID3D12Device, views: &ID3D12DescriptorHeap, view_size: u32, m: &Layout) -> Option<(ID3D12Resource, usize)> {
    let bytes = (META_HEADER as u64 + m.pool_slots() as u64 * META_SLOT as u64).next_multiple_of(256);
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let mut res: Option<ID3D12Resource> = None;
    unsafe {
        dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut res).ok()?;
        let res = res?;
        let mut p = std::ptr::null_mut();
        res.Map(0, None, Some(&mut p)).ok()?;
        std::ptr::write_bytes(p as *mut u8, 0, bytes as usize);
        (p as *mut u32).write(m.pool_first);
        (p as *mut u32).add(1).write(m.pool_slots());
        let v = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: (bytes / 4) as u32, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
        };
        let h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.GetCPUDescriptorHandleForHeapStart().ptr + (m.typed_meta_view() * view_size) as usize };
        dev.CreateShaderResourceView(&res, Some(&v), h);
        Some((res, p as usize))
    }
}

fn make_words_table(dev: &ID3D12Device, views: &ID3D12DescriptorHeap, view_size: u32, m: &Layout) -> Option<(ID3D12Resource, usize)> {
    use bb_shader::translate::h37::{HEADER, SLOT};
    let bytes = (HEADER as u64 + m.pool_slots() as u64 * SLOT as u64).next_multiple_of(256);
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let mut res: Option<ID3D12Resource> = None;
    unsafe {
        dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut res).ok()?;
        let res = res?;
        let mut p = std::ptr::null_mut();
        res.Map(0, None, Some(&mut p)).ok()?;
        std::ptr::write_bytes(p as *mut u8, 0, bytes as usize);
        (p as *mut u32).write(m.pool_first);
        (p as *mut u32).add(1).write(m.pool_slots());
        let v = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: (bytes / 4) as u32, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
        };
        let h = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.GetCPUDescriptorHandleForHeapStart().ptr + (m.words_view() * view_size) as usize };
        dev.CreateShaderResourceView(&res, Some(&v), h);
        Some((res, p as usize))
    }
}

pub fn run_words_of(w: &Words) -> Result<[u32; 4], String> {
    use bb_shader::translate::h37::SERVED;
    let reads = translate::WordReads { bits: [0, SERVED[1], SERVED[2], SERVED[3], 0, 0, 0, 0], zero: vec![(1, u32::MAX)] };
    w.check(&reads)?;
    let nonzero = if w.known[1] == u32::MAX { w.w[1] != 0 } else { true };
    Ok([nonzero as u32, w.w[1] & SERVED[1], w.w[2] & SERVED[2], w.w[3] & SERVED[3]])
}

pub fn run_words(slot: u64) -> Result<[u32; 4], String> {
    if unsafe { crate::descriptors::read_record(slot) }.is_none() {
        return Ok([0; 4]);
    }
    run_words_of(&console_words(slot)?)
}

fn write_slot_words(st: &mut SyncState, q: u32, slot: u64) {
    use bb_shader::translate::h37::{HEADER, SLOT};
    let Some(p) = st.words.as_ref().map(|w| w.1) else { return };
    let Some(was) = st.words_unknown.get(q as usize).copied() else { return };
    let (w, unknown) = match run_words(slot) {
        Ok(w) => (w, None),
        Err(e) => ([0; 4], Some(e)),
    };
    unsafe { std::ptr::copy_nonoverlapping(w.as_ptr() as *const u8, (p as *mut u8).add((HEADER + q * SLOT) as usize), 16) };
    st.words_unknown[q as usize] = unknown.is_some();
    match (was, unknown) {
        (false, Some(e)) => {
            st.words_unknown_slots += 1;
            st.words_unknown_why = e;
        }
        (true, None) => st.words_unknown_slots -= 1,
        _ => {}
    }
}

fn write_slot_meta(st: &mut SyncState, q: u32, word: u32, size: u32, meta: SlotMeta, why: Option<String>) {
    if let Some(p) = st.typed_meta.as_ref().map(|m| m.1) {
        let pair = [word, size];
        unsafe { std::ptr::copy_nonoverlapping(pair.as_ptr() as *const u8, (p as *mut u8).add((META_HEADER + q * META_SLOT) as usize), 8) };
    }
    let Some(old) = st.slot_meta.get(q as usize).copied() else { return };
    st.slot_meta[q as usize] = meta;
    match (old.typed_srv_bad, meta.typed_srv_bad) {
        (false, true) => {
            st.typed_srv_bad += 1;
            if let Some(w) = why.as_ref() {
                st.typed_srv_bad_why = w.clone();
            }
        }
        (true, false) => st.typed_srv_bad -= 1,
        _ => {}
    }
    match (old.typed_uav_bad, meta.typed_uav_bad) {
        (false, true) => {
            st.typed_uav_bad += 1;
            if let Some(w) = why.as_ref() {
                st.typed_uav_bad_why = w.clone();
            }
        }
        (true, false) => st.typed_uav_bad -= 1,
        _ => {}
    }
    if old.typed_uav_fmt != meta.typed_uav_fmt {
        if old.typed_uav_fmt != 0 {
            if let Some(c) = st.typed_uav_formats.get_mut(&(old.typed_uav_fmt as u32)) {
                *c -= 1;
                if *c == 0 {
                    st.typed_uav_formats.remove(&(old.typed_uav_fmt as u32));
                }
            }
        }
        if meta.typed_uav_fmt != 0 {
            *st.typed_uav_formats.entry(meta.typed_uav_fmt as u32).or_insert(0) += 1;
        }
    }
}

fn mirror_raw_range(at: u64, bytes: u64, width: u64) -> Option<(u64, u32, u32)> {
    if bytes == 0 || at >= width || at.saturating_add(bytes) > width {
        return None;
    }
    let rem = (at % 16) as u32;
    let lo = at - rem as u64;
    let n = ((bytes + rem as u64).next_multiple_of(4) / 4).max(1);
    if lo + n * 4 > width || lo / 4 + n > RAW_SRV_END_MAX {
        return None;
    }
    let elements = u32::try_from(n).ok()?;
    Some((lo, elements, rem))
}

pub(super) fn changed_slots<const N: usize>(mem: &[u8], stride: usize, cache: &mut Vec<[u64; N]>) -> Vec<u32> {
    let slots = mem.len() / stride;
    if cache.len() < slots {
        cache.resize(slots, [u64::MAX; N]);
    }
    assert!(8 * N <= stride);
    let mut out = Vec::new();
    let p = mem.as_ptr();
    for (k, c) in cache.iter_mut().enumerate().take(slots) {
        let now: [u64; N] = unsafe { (p.add(k * stride) as *const [u64; N]).read_unaligned() };
        if now != *c {
            *c = now;
            out.push(k as u32);
        }
    }
    out
}

pub(super) static LOCK_WAIT_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(super) static LOCK_WAITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn sync(pc: &Pc, m: &Layout, list: &crate::list::State) {
    let frame = crate::present::PRESENTS.load(Relaxed);
    let t_lock = std::time::Instant::now();
    let mut st = pc.mirror_state.lock().unwrap();
    let waited = t_lock.elapsed().as_micros() as u64;
    if waited >= 100 {
        LOCK_WAIT_US.fetch_add(waited, Relaxed);
        LOCK_WAITS.fetch_add(1, Relaxed);
    }
    if st.frame == Some(frame) {
        return;
    }
    st.frame = Some(frame);
    st.syncs += 1;
    let t_sync = std::time::Instant::now();
    let ring_now = pc.next_view.load(Relaxed);
    if let Some(was) = st.last_ring.replace(ring_now) {
        st.cost.ring_frame_max = st.cost.ring_frame_max.max(ring_now.wrapping_sub(was));
    }
    let Some(device) = crate::device::device() else { return };
    let dev = unsafe { &crate::device::state(device).pc };
    let heaps = crate::heap::HEAPS.lock().unwrap();
    let alive = |base: u64, bytes: usize| heaps.iter().any(|h| h.0 == base && h.1 >= bytes);
    let buffer_slots = std::mem::take(&mut st.buffer_slots);
    let view_bytes = m.view_slots as usize * 32;
    let mut record_pages = None;
    if alive(m.view_base, view_bytes) {
        let mem = unsafe { std::slice::from_raw_parts(m.view_base as *const u8, view_bytes) };
        let t_scan = std::time::Instant::now();
        let mut cache = std::mem::take(&mut st.views);
        let changed = changed_slots::<3>(mem, 32, &mut cache);
        st.views = cache;
        st.cost.us_scan += t_scan.elapsed().as_micros() as u64;
        st.changed += changed.len() as u64;
        if st.syncs <= 3 || st.syncs.is_power_of_two() {
            record_pages = Some(pages_with_records(mem));
        }
        let start = unsafe { pc.views.GetCPUDescriptorHandleForHeapStart() }.ptr;
        let write = |st: &mut SyncState, k: u32, base: u32, make: bool| {
            let q = base + k % PAGE_SLOTS - m.pool_first;
            let dst = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + ((base + k % PAGE_SLOTS) * pc.view_size) as usize };
            let was = st.held.get(q as usize).copied().unwrap_or(NOT_NULL);
            let (later, held, called) = mirror_view(pc, list, dev, m.view_base + k as u64 * 32, dst, q, st, make, was);
            if let Some(h) = st.held.get_mut(q as usize) {
                *h = held;
            }
            if called {
                st.cost.written += 1;
            } else {
                st.cost.null_kept += 1;
            }
            if later && st.later_set.insert(k) {
                st.later.push_back(k);
            }
            if st.pages_refused == 0 {
                write_slot_words(st, q, m.view_base + k as u64 * 32);
            } else {
                st.words_stale = true;
                st.cost.words_skipped += 1;
            }
        };
        for k in changed {
            let page = (k / PAGE_SLOTS) as usize;
            match st.page_of.get(page).copied() {
                Some(u32::MAX) => {
                    if unsafe { ((m.view_base + k as u64 * 32) as *const u32).read_unaligned() } != crate::descriptors::MAGIC {
                        continue;
                    }
                    if st.pages_used >= m.pool_pages {
                        st.pages_refused += 1;
                        if let Some(r) = st.refused_page.get_mut(page) {
                            if !*r {
                                *r = true;
                                st.pages_refused_distinct += 1;
                            }
                        }
                        continue;
                    }
                    let base = m.pool_first + st.pages_used * PAGE_SLOTS;
                    st.pages_used += 1;
                    let first = page as u32 * PAGE_SLOTS;
                    for j in first..(first + PAGE_SLOTS).min(m.view_slots) {
                        write(&mut st, j, base, false);
                    }
                    st.page_of[page] = base;
                    if let Some((_, p)) = &st.page_table {
                        unsafe { (*p as *mut u32).add(page).write_volatile(base) };
                    }
                }
                Some(base) => write(&mut st, k, base, false),
                None => {}
            }
        }
        let t0 = std::time::Instant::now();
        for _ in 0..MAKES_PER_SYNC {
            if t0.elapsed().as_millis() >= MAKE_MS || !crate::overlay::vram_room(MAKE_BUDGET_SHARE) {
                break;
            }
            let SyncState { later, later_set, .. } = &mut *st;
            let Some(k) = take_later(later, later_set, 1, || true).pop() else { break };
            if let Some(base) = st.page_of.get((k / PAGE_SLOTS) as usize).copied().filter(|b| *b != u32::MAX) {
                write(&mut st, k, base, true);
                st.made_later += 1;
            }
        }
    }
    if alive(m.view_base, view_bytes) {
        for (slot, (dst, q)) in buffer_slots {
            if !st.buffer_slots.contains_key(&slot) {
                let (_, held, _) = mirror_view(pc, list, dev, slot, dst, q, &mut st, true, NOT_NULL);
                if let Some(h) = st.held.get_mut(q as usize) { *h = held; }
            }
        }
    }
    let sampler_bytes = m.sampler_slots as usize * 16;
    if m.sampler_slots > 0 && alive(m.sampler_base, sampler_bytes) {
        let mem = unsafe { std::slice::from_raw_parts(m.sampler_base as *const u8, sampler_bytes) };
        let mut cache = std::mem::take(&mut st.samplers);
        let changed = changed_slots::<2>(mem, 16, &mut cache);
        st.samplers = cache;
        let start = unsafe { pc.samplers.GetCPUDescriptorHandleForHeapStart() }.ptr;
        for k in changed {
            let dst = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + ((m.sampler_first + k) * pc.sampler_size) as usize };
            let src = match unsafe { crate::descriptors::read_record(m.sampler_base + k as u64 * 16) } {
                Some((crate::descriptors::KIND_SAMPLER, n)) => crate::descriptors::handle(crate::descriptors::KIND_SAMPLER, n),
                _ => None,
            };
            match src {
                Some(src) => unsafe { dev.CopyDescriptorsSimple(1, dst, src, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER) },
                None => write_null_sampler(dev, dst),
            }
        }
    }
    drop(heaps);
    let n = st.unfilled.len().min(FILLS_PER_SYNC);
    let fill: Vec<usize> = st.unfilled.drain(..n).collect();
    for r in &fill {
        st.unfilled_set.remove(r);
    }
    let said = st.syncs;
    let (cpu, uav, other, changed, used, refused) = (st.cpu_buffers, st.uav_textures, st.other, st.changed, st.pages_used, st.pages_refused);
    let (held, made_later, unfilled, refused_pages) = (st.later.len(), st.made_later, st.unfilled.len(), st.pages_refused_distinct);
    let us = t_sync.elapsed().as_micros() as u64;
    st.cost.syncs += 1;
    st.cost.us += us;
    st.cost.us_max = st.cost.us_max.max(us);
    let line = said <= 3 || said.is_power_of_two();
    let cost = if line { std::mem::take(&mut st.cost) } else { SyncCost::default() };
    drop(st);
    for r in fill {
        pc.fill_texture(r, list);
    }
    if line {
        let pages = record_pages.map_or("not counted".to_string(), |n| format!("{n} of {}", m.pages()));
        crate::warn(format_args!(
            "mirrored heap sync {said}: {changed} slot changes so far; pages mirrored {used} of a pool of {} ({refused} slot writes into {refused_pages} pages with descriptors that found no room; pages of the title's heap holding descriptors now {pages}); slots held as null views: {cpu} CPU-written buffers, {uav} unordered access textures, {other} other; texture views waiting for their PC resource {held} ({made_later} made later so far; at most {MAKES_PER_SYNC} / {MAKE_MS} ms a sync, below {:.0} % of the card's budget); textures waiting to be filled {unfilled}; PC resources {}; {}",
            m.pool_pages,
            MAKE_BUDGET_SHARE * 100.0,
            crate::resource::PC_MADE.load(Relaxed),
            cost.line(m.pool_first)
        ));
    }
}

fn mirror_view(pc: &Pc, list: &crate::list::State, dev: &ID3D12Device, slot: u64, dst: D3D12_CPU_DESCRIPTOR_HANDLE, q: u32, st: &mut SyncState, make: bool, held: u8) -> (bool, u8, bool) {
    use crate::descriptors::*;
    let held = std::cell::Cell::new(held);
    let called = std::cell::Cell::new(false);
    let mut later = false;
    let null = |k: u32| {
        let mut h = held.get();
        called.set(put(dev, dst, &mut h, Put::Null(k)) || called.get());
        held.set(h);
    };
    let rec = unsafe { read_record(slot) };
    let raw_srv = |va: u64, bytes: u64, upload: bool| -> Option<(u32, u32)> {
        let gpu = crate::resource::buffer_object_containing(va).filter(|(r, _, _)| is_gpu_written(*r));
        let (res, lo, elements, rem, size) = match gpu {
            Some((r, start, width)) => {
                let res = unsafe { crate::resource::pc_resource(r) }?;
                let bytes = bytes.min(width.saturating_sub(va - start));
                let (lo, elements, rem) = mirror_raw_range(va - start, bytes, width)?;
                (res, lo, elements, rem, bytes.min(u32::MAX as u64) as u32)
            }
            None if upload => {
                if bytes == 0 {
                    return None;
                }
                let at = pc.upload_for(list, va, bytes)?;
                let padded = bytes.next_multiple_of(4);
                unsafe { std::ptr::write_bytes((pc.ring_cpu as *mut u8).add((at + bytes) as usize), 0, (padded - bytes) as usize) };
                let elements = u32::try_from(padded / 4).ok()?;
                (pc.ring.clone(), at, elements, 0u32, bytes.min(u32::MAX as u64) as u32)
            }
            None => return None,
        };
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: lo / 4, NumElements: elements, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
        };
        unsafe { dev.CreateShaderResourceView(&res, Some(&desc), dst) };
        held.set(NOT_NULL);
        called.set(true);
        Some((rem, size))
    };
    let raw_uav = |r: *mut Header, off: u64, bytes: u64| -> Option<(u32, u32)> {
        let pc_res = unsafe { crate::resource::pc_resource(r) }?;
        let d = unsafe { pc_res.GetDesc() };
        if d.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER || d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
            return None;
        }
        let (lo, elements, rem) = mirror_raw_range(off, bytes, d.Width)?;
        let owned = pc.gpu_own(r, list).ok()?;
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: lo / 4, NumElements: elements, StructureByteStride: 0, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } },
        };
        unsafe { dev.CreateUnorderedAccessView(&owned, None, Some(&desc), dst) };
        held.set(NOT_NULL);
        called.set(true);
        Some((rem, bytes.min(u32::MAX as u64) as u32))
    };
    let copy = |src: D3D12_CPU_DESCRIPTOR_HANDLE| {
        unsafe { dev.CopyDescriptorsSimple(1, dst, src, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
        held.set(NOT_NULL);
        called.set(true);
    };
    let mut word = 0u32;
    let mut size = 0u32;
    let mut meta = SlotMeta::default();
    let mut why = None;
    match rec {
        Some((KIND_SRV, n)) => match buffer_view(n) {
            Some((va, bytes)) => {
                st.buffer_slots.insert(slot, (dst, q));
                if let Some((rem, sz)) = raw_srv(va, bytes, true) {
                    size = sz;
                    if let Some((fmt, stride)) = buffer_format(KIND_SRV, n) {
                        if fmt != 0 && fmt != 39 {
                            if translate::typed_format_ok(fmt) && stride <= 0xFFFF {
                                word = stride | (fmt << 16) | (rem << 24);
                            } else {
                                meta.typed_srv_bad = true;
                                why = Some(format!("typed SRV format {fmt} stride {stride}"));
                            }
                        } else {
                            word = stride.min(0xFFFF) | (rem << 24);
                        }
                    } else {
                        word = rem << 24;
                    }
                } else {
                    st.cpu_buffers += 1;
                    null(0);
                }
            }
            None if !make && srv_resource(n).is_some_and(|r| !unsafe { crate::resource::pc_made(r as *mut Header) }) => {
                later = true;
                null(srv_null_kind(n));
            }
            None => match handle(KIND_SRV, n) {
                Some(h) => {
                    copy(h);
                    if let Some(r) = srv_resource(n).filter(|r| st.unfilled_set.insert(*r)) {
                        st.unfilled.push(r);
                    }
                }
                None => {
                    st.other += 1;
                    null(3);
                }
            },
        },
        Some((KIND_UAV, n)) => match (uav_buffer_view(n), uav_resource(n)) {
            (Some((off, bytes)), Some(r)) => {
                if let Some((rem, sz)) = raw_uav(r as *mut Header, off, bytes) {
                    size = sz;
                    if let Some((fmt, stride)) = buffer_format(KIND_UAV, n) {
                        if fmt != 0 && fmt != 39 {
                            if stride <= 0xFFFF && fmt <= 0xFF {
                                word = stride | (fmt << 16) | (rem << 24);
                                meta.typed_uav_fmt = fmt as u16;
                            } else {
                                meta.typed_uav_bad = true;
                                why = Some(format!("typed UAV format {fmt} stride {stride}"));
                            }
                        } else {
                            word = stride.min(0xFFFF) | (rem << 24);
                        }
                    } else {
                        word = rem << 24;
                    }
                } else {
                    st.cpu_buffers += 1;
                    null(7);
                }
            }
            (None, None) => null(7),
            _ => {
                st.uav_textures += 1;
                null(3);
            }
        },
        Some((KIND_CBV, n)) => {
            st.buffer_slots.insert(slot, (dst, q));
            if let Some((rem, sz)) = cbv(n).and_then(|(va, sz)| raw_srv(va, sz as u64, true)) {
                word = rem << 24;
                size = sz;
            } else {
                st.cpu_buffers += 1;
                null(0);
            }
        }
        Some(_) => {
            st.other += 1;
            null(3);
        }
        None => null(3),
    }
    write_slot_meta(st, q, word, size, meta, why);
    (later, held.get(), called.get())
}

pub(super) fn heap_rows(pc: &Pc, d: &DrawState, t: &Translation, list: &crate::list::State) -> Result<[u32; 8], String> {
    let m = pc.mirror.as_ref().ok_or("a shader indexes descriptors at run time and no mirrored heap could be made")?;
    let views = t.resources.iter().any(|r| r.is_dynamic() && !r.is_sampler());
    let samplers = t.resources.iter().any(|r| r.is_dynamic() && r.is_sampler());
    if views && d.view_heap != m.view_base {
        return Err(format!("a shader indexes views at run time with heap {:#x} set, not the mirrored {:#x}", d.view_heap, m.view_base));
    }
    if samplers && (m.sampler_slots == 0 || d.sampler_heap != m.sampler_base) {
        return Err(format!("a shader indexes samplers at run time with sampler heap {:#x} set, not a mirrored one ({:#x}, {} slots)", d.sampler_heap, m.sampler_base, m.sampler_slots));
    }
    sync(pc, m, list);
    if t.resources.iter().any(|r| r.is_dynamic() && matches!(r, Resource::TableWords { .. })) {
        let st = pc.mirror_state.lock().unwrap();
        if st.words.is_none() {
            return Err("a shader reads the size words of descriptors at run-time addresses and no words table could be made".into());
        }
        if st.words_unknown_slots > 0 {
            return Err(format!("a shader reads the size words of descriptors at run-time addresses and {} mirrored slots hold descriptors whose size words are not derived (the last: {})", st.words_unknown_slots, st.words_unknown_why));
        }
        if st.pages_refused > 0 || st.words_stale {
            return Err(format!("a shader reads the size words of descriptors at run-time addresses and pages of the title's heap with descriptors are not mirrored ({} times no room)", st.pages_refused));
        }
    }
    let dyn_typed_read = t.resources.iter().any(|r| r.is_dynamic() && matches!(r, Resource::TableTyped { .. }));
    let dyn_typed_write = t.resources.iter().any(|r| r.is_dynamic() && matches!(r, Resource::TableRwTyped { .. }));
    let dyn_rw_buf = t.resources.iter().any(|r| r.is_dynamic() && matches!(r, Resource::TableRwBuffer { .. }));
    if dyn_typed_read || dyn_typed_write || dyn_rw_buf {
        let st = pc.mirror_state.lock().unwrap();
        if st.typed_meta.is_none() {
            return Err("a shader indexes typed or writable buffers at run-time addresses and no metadata table could be made".into());
        }
        if st.pages_refused > 0 {
            return Err(format!("a shader indexes typed or writable buffers at run-time addresses and pages of the title's heap with descriptors are not mirrored ({} times no room)", st.pages_refused));
        }
        if dyn_typed_read && st.typed_srv_bad > 0 {
            return Err(format!("a shader reads typed buffers at run-time addresses and {} mirrored slots hold unsupported typed SRV formats (the last: {})", st.typed_srv_bad, st.typed_srv_bad_why));
        }
        if dyn_typed_write {
            if st.typed_uav_bad > 0 {
                return Err(format!("a shader writes typed buffers at run-time addresses and {} mirrored slots hold unsupported typed UAV formats (the last: {})", st.typed_uav_bad, st.typed_uav_bad_why));
            }
            for r in &t.resources {
                if let Resource::TableRwTyped { stores, .. } = r {
                    if r.is_dynamic() {
                        for (&fmt, &count) in &st.typed_uav_formats {
                            if count > 0 && (!translate::typed_store_ok(fmt, *stores) || (*stores == 0 && !translate::typed_format_ok(fmt))) {
                                return Err(format!("typed buffer stores {stores:#x} at run-time addresses into mirrored DXGI format {fmt} are not written yet"));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok([m.view_base as u32, m.view_slots, 0, m.page_table, m.sampler_base as u32, m.sampler_slots, m.sampler_first, m.typed_meta_view()])
}

pub(super) fn resolve_dynamic(pc: &Pc, r: &Resource) -> Result<(u32, u32), String> {
    let m = pc.mirror.as_ref().ok_or("no mirrored heap")?;
    Ok((null_index(m, r)?, 0))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Words {
    pub w: [u32; 8],
    pub known: [u32; 8],
    pub nonzero: [u32; 8],
}

impl Words {
    fn set(&mut self, word: usize, lo: u32, bits: u32, v: u32) {
        let mask = if bits >= 32 { u32::MAX } else { ((1u32 << bits) - 1) << lo };
        self.w[word] = (self.w[word] & !mask) | ((v << lo) & mask);
        self.known[word] |= mask;
    }

    pub fn null() -> Words {
        Words { w: [0; 8], known: [u32::MAX; 8], nonzero: [0; 8] }
    }

    pub fn check(&self, reads: &translate::WordReads) -> Result<(), String> {
        for w in 0..8 {
            let unknown = reads.bits[w] & !self.known[w];
            if unknown != 0 {
                return Err(format!("dword {w} bits {unknown:#010x} of a descriptor are read as values and are not known (known {:#010x})", self.known[w]));
            }
        }
        for &(w, m) in &reads.zero {
            let w = w as usize & 7;
            let exact = m & !self.known[w] == 0;
            let nonzero = self.nonzero[w] != 0 && self.nonzero[w] & !m == 0;
            let one = self.w[w] & self.known[w] & m != 0;
            if !exact && !nonzero && !one {
                return Err(format!("a null test of dword {w} bits {m:#010x} of a descriptor needs bits that are not known (known {:#010x})", self.known[w]));
            }
        }
        Ok(())
    }

    pub fn served(&self, reads: &translate::WordReads) -> [u32; 8] {
        let mut out = self.w;
        for &(w, m) in &reads.zero {
            let w = w as usize & 7;
            let field = self.nonzero[w] & !self.known[w];
            if self.nonzero[w] != 0 && self.nonzero[w] & !m == 0 && field != 0 && out[w] & m == 0 {
                out[w] |= field & field.wrapping_neg();
            }
        }
        out
    }
}

pub fn cbv_words(va: u64, size: u32) -> Words {
    let q0 = va.wrapping_add(0x0010_0000_0000_0000);
    let q1 = ((size as u64 + 15) >> 4).wrapping_add(0x0002_403C_0000_0000);
    let mut w = Words::default();
    w.set(0, 0, 32, q0 as u32);
    w.set(1, 0, 32, (q0 >> 32) as u32);
    w.set(2, 0, 32, q1 as u32);
    w.set(3, 0, 32, (q1 >> 32) as u32);
    w
}

fn sq_dst_sel(mapping: u32) -> u32 {
    let mut out = 0u32;
    for i in 0..4 {
        let s = match (mapping >> (3 * i)) & 7 {
            0 => 4,
            1 => 5,
            2 => 6,
            3 => 7,
            4 => 0,
            5 => 1,
            _ => 0,
        };
        out |= s << (3 * i);
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn texture_words(va: u64, swizzle: u32, width: u64, height: u32, depth_or_array: u32, mips: u32, samples: u32, ty: u32, base: u32, levels: u32, first: u32, size: u32) -> Words {
    let mut w = Words::default();
    w.set(0, 0, 32, (va >> 8) as u32);
    w.set(1, 0, 8, ((va >> 40) & 0xFF) as u32);
    let wm1 = (width.max(1) - 1) as u32;
    let hm1 = height.max(1) - 1;
    w.set(1, 30, 2, wm1 & 3);
    w.set(2, 0, 14, wm1 >> 2);
    w.set(2, 14, 16, hm1);
    w.set(2, 30, 1, 0);
    w.set(2, 31, 1, 1);
    w.nonzero[1] = 0x1FF << 20;
    w.set(3, 0, 12, swizzle);
    let msaa = matches!(ty, 14 | 15);
    if msaa {
        w.set(3, 12, 4, 0);
        w.set(3, 16, 4, samples.max(1).trailing_zeros());
        w.set(5, 4, 4, samples.max(1));
    } else {
        let last = if levels == u32::MAX { mips.max(1) - 1 } else { base + levels.max(1) - 1 };
        w.set(3, 12, 4, base);
        w.set(3, 16, 4, last);
        w.set(5, 4, 4, mips.max(1) - 1);
    }
    w.set(3, 28, 4, ty);
    w.set(4, 13, 3, 0);
    w.set(4, 30, 2, 0);
    w.set(5, 0, 4, 0);
    match ty {
        10 => {
            let n = if size == u32::MAX { depth_or_array.saturating_sub(first) } else { size };
            w.set(4, 0, 13, first + n.max(1) - 1);
            w.set(4, 16, 14, first);
        }
        12 | 13 | 15 => {
            let n = if size == u32::MAX { depth_or_array.saturating_sub(first) } else { size };
            w.set(4, 0, 13, first + n.max(1) - 1);
            w.set(4, 16, 14, first);
        }
        8 | 9 | 14 => {
            w.set(4, 0, 13, 0);
            w.set(4, 16, 14, 0);
        }
        11 => {
            w.set(4, 0, 13, depth_or_array.max(6) - 1);
            w.set(4, 16, 14, 0);
        }
        _ => {}
    }
    w
}

pub fn buffer_words(va: u64, view: (u64, u32, u32, u32, u32)) -> Words {
    let (first, n, structure_stride, flags, format) = view;
    let mut w = Words::default();
    let mut base = |w: &mut Words, a: u64| {
        w.set(0, 0, 32, a as u32);
        w.set(1, 0, 16, ((a >> 32) & 0xFFFF) as u32);
    };
    let fields = if flags & 1 != 0 {
        base(&mut w, va + first * 4);
        (n as u64).checked_mul(4).filter(|b| *b <= u32::MAX as u64).map(|b| (0, b as u32))
    } else if flags & 2 != 0 && structure_stride != 0 {
        base(&mut w, va + first);
        Some((structure_stride, n))
    } else if flags & 2 != 0 {
        match translate::vertex_format_bytes(format).filter(|_| first == 0) {
            Some(e) => {
                base(&mut w, va);
                Some((e, n))
            }
            None => None,
        }
    } else if structure_stride != 0 {
        base(&mut w, va + first * structure_stride as u64);
        Some((structure_stride, n))
    } else {
        match translate::vertex_format_bytes(format) {
            Some(e) => {
                base(&mut w, va + first * e as u64);
                Some((e, n))
            }
            None => {
                if first == 0 {
                    base(&mut w, va);
                }
                None
            }
        }
    };
    if let Some((stride, records)) = fields.filter(|f| f.0 < 16384) {
        w.set(1, 16, 14, stride);
        w.set(2, 0, 32, records);
    }
    w.set(1, 31, 1, 0);
    if !cache_swizzle_unknown() {
        w.set(1, 30, 1, 0);
    }
    w
}

pub fn buffer_dword3(view: (u32, u32, u32), uav: bool) -> Option<u32> {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *OFF.get_or_init(|| std::env::var_os("BLACKBEBE_DWORD3").is_some_and(|v| v == "unknown")) {
        return None;
    }
    let (structure_stride, flags, format) = view;
    if flags & 1 != 0 {
        return Some(0x3101_4204);
    }
    if flags & 2 == 0 && structure_stride != 0 {
        return Some(if uav { 0x1101_4000 } else { 0x1101_4fac });
    }
    Some(match format {
        41 => 0x1101_6204,
        42 => 0x1101_4204,
        43 => 0x1101_5204,
        54 => 0x1100_d204,
        57 => 0x1100_b204,
        59 => 0x1100_c204,
        61 => 0x1100_1204,
        62 => 0x1100_5204,
        16 => 0x1104_022c,
        17 => 0x1103_e22c,
        18 => 0x1103_f22c,
        34 => 0x1101_d22c,
        36 => 0x1101_b22c,
        38 => 0x1101_c22c,
        2 => 0x1104_dfac,
        3 => 0x1104_bfac,
        4 => 0x1104_cfac,
        10 => 0x1104_7fac,
        12 => 0x1104_5fac,
        28 => 0x1103_8fac,
        24 => 0x1103_2fac,
        26 => 0x1102_43ac,
        _ => return None,
    })
}

fn with_dword3(mut w: Words, view: (u32, u32, u32), uav: bool) -> Words {
    if let Some(d) = buffer_dword3(view, uav) {
        w.set(3, 0, 32, d);
    }
    w
}

fn cache_swizzle_unknown() -> bool {
    static U: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *U.get_or_init(|| std::env::var_os("BLACKBEBE_CACHE_SWIZZLE").is_some_and(|v| v == "unknown"))
}

fn texture_view_words(mut words: Words, desc: crate::descriptors::ViewDesc) -> Words {
    use crate::descriptors::ViewDesc;
    let (format, min_lod) = unsafe {
        match desc {
            ViewDesc::Srv(v) => (v.Format.0 as u32, match v.ViewDimension.0 {
                2 => v.Anonymous.Texture1D.ResourceMinLODClamp,
                3 => v.Anonymous.Texture1DArray.ResourceMinLODClamp,
                4 => v.Anonymous.Texture2D.ResourceMinLODClamp,
                5 => v.Anonymous.Texture2DArray.ResourceMinLODClamp,
                6 | 7 => 0.0,
                8 => v.Anonymous.Texture3D.ResourceMinLODClamp,
                9 => v.Anonymous.TextureCube.ResourceMinLODClamp,
                _ => return words,
            }),
            ViewDesc::Uav(v) if v.ViewDimension.0 != 1 => (v.Format.0 as u32, 0.0),
            _ => return words,
        }
    };
    words.set(1, 29, 1, 0);
    let fixed_lod = min_lod * 256.0;
    if fixed_lod.is_finite() && (0.0..=4095.0).contains(&fixed_lod) && fixed_lod.fract() == 0.0 {
        words.set(1, 8, 12, (fixed_lod as u32).max(((words.w[3] >> 12) & 15) << 8));
    }
    if let Some(format) = crate::formats::image_format(format) {
        words.set(1, 20, 9, format);
    }
    words
}

fn texture_layout_words(mut words: Words, resource: &crate::resource::ResourceDesc, desc: crate::descriptors::ViewDesc) -> Words {
    use crate::descriptors::ViewDesc;
    let (format, plane) = unsafe {
        match desc {
            ViewDesc::Srv(v) if v.ViewDimension.0 != 1 => (v.Format.0 as u32, match v.ViewDimension.0 {
                4 => v.Anonymous.Texture2D.PlaneSlice,
                5 => v.Anonymous.Texture2DArray.PlaneSlice,
                _ => 0,
            }),
            ViewDesc::Uav(v) if v.ViewDimension.0 != 1 => (v.Format.0 as u32, match v.ViewDimension.0 {
                4 => v.Anonymous.Texture2D.PlaneSlice,
                5 => v.Anonymous.Texture2DArray.PlaneSlice,
                _ => 0,
            }),
            _ => return words,
        }
    };
    if resource.format == format && plane == 0 {
        if let Some(raw) = crate::xg::texture_view_descriptor(resource, plane) {
            words.set(3, 20, 8, (raw[3] >> 20) & 0xff);
            let swizzle = match desc {
                ViewDesc::Srv(v) => {
                    let mut swizzle = 0;
                    for i in 0..4 {
                        let component = (v.Shader4ComponentMapping >> (i * 3)) & 7;
                        let select = match component {
                            0..=3 => (raw[3] >> (component * 3)) & 7,
                            4 => 0,
                            5 => 1,
                            _ => {
                                words.known[3] &= !0xfff;
                                return words;
                            }
                        };
                        swizzle |= select << (i * 3);
                    }
                    swizzle
                }
                ViewDesc::Uav(_) => raw[3] & 0xfff,
            };
            words.set(3, 0, 12, swizzle);
            let dimension = match desc { ViewDesc::Srv(v) => v.ViewDimension.0, ViewDesc::Uav(v) => v.ViewDimension.0 };
            if resource.dimension == 3 && matches!(dimension, 4 | 5) {
                words.set(3, 28, 4, raw[3] >> 28);
            }
            if resource.dimension == 4 && matches!(desc, ViewDesc::Uav(_)) {
                words.set(5, 0, 4, 1);
            }
            let word5 = if matches!(desc, ViewDesc::Uav(_)) { raw[5] & !0x0070_0000 } else { raw[5] };
            words.set(5, 8, 24, word5 >> 8);
            if resource.sample_count == 1 && resource.flags & 0x400002 == 0 && raw[6] == 0 && raw[7] == 0 {
                words.set(6, 0, 32, raw[6]);
                words.set(7, 0, 32, raw[7]);
            }
        }
    }
    words
}

fn view_words(va: u64, r: crate::resource::ResourceDesc, desc: crate::descriptors::ViewDesc) -> Result<Words, String> {
    use crate::descriptors::ViewDesc;
    let (w, h, da, mips, samples) = (r.width, r.height, r.depth_or_array_size as u32, r.mip_levels as u32, r.sample_count);
    let words = unsafe {
        match desc {
            ViewDesc::Srv(v) => {
                let sw = sq_dst_sel(v.Shader4ComponentMapping);
                match v.ViewDimension.0 {
                    1 => {
                        let b = v.Anonymous.Buffer;
                        Ok(with_dword3(buffer_words(va, (b.FirstElement, b.NumElements, b.StructureByteStride, b.Flags.0 as u32, v.Format.0 as u32)), (b.StructureByteStride, b.Flags.0 as u32, v.Format.0 as u32), false))
                    }
                    2 => { let t = v.Anonymous.Texture1D; Ok(texture_words(va, sw, w, 1, da, mips, samples, 8, t.MostDetailedMip, t.MipLevels, 0, 1)) }
                    3 => { let t = v.Anonymous.Texture1DArray; Ok(texture_words(va, sw, w, 1, da, mips, samples, 12, t.MostDetailedMip, t.MipLevels, t.FirstArraySlice, t.ArraySize)) }
                    4 => { let t = v.Anonymous.Texture2D; Ok(texture_words(va, sw, w, h, da, mips, samples, 9, t.MostDetailedMip, t.MipLevels, 0, 1)) }
                    5 => { let t = v.Anonymous.Texture2DArray; Ok(texture_words(va, sw, w, h, da, mips, samples, 13, t.MostDetailedMip, t.MipLevels, t.FirstArraySlice, t.ArraySize)) }
                    6 => Ok(texture_words(va, sw, w, h, da, mips, samples, 14, 0, 1, 0, 1)),
                    7 => { let t = v.Anonymous.Texture2DMSArray; Ok(texture_words(va, sw, w, h, da, mips, samples, 15, 0, 1, t.FirstArraySlice, t.ArraySize)) }
                    8 => { let t = v.Anonymous.Texture3D; Ok(texture_words(va, sw, w, h, da, mips, samples, 10, t.MostDetailedMip, t.MipLevels, 0, da)) }
                    9 => { let t = v.Anonymous.TextureCube; Ok(texture_words(va, sw, w, h, da, mips, samples, 11, t.MostDetailedMip, t.MipLevels, 0, 1)) }
                    d => Err(format!("the console words of a shader resource view of dimension {d} are not written yet")),
                }
            }
            ViewDesc::Uav(v) => {
                let sw = 0xFAC;
                match v.ViewDimension.0 {
                    1 => {
                        let b = v.Anonymous.Buffer;
                        Ok(with_dword3(buffer_words(va, (b.FirstElement, b.NumElements, b.StructureByteStride, b.Flags.0 as u32, v.Format.0 as u32)), (b.StructureByteStride, b.Flags.0 as u32, v.Format.0 as u32), true))
                    }
                    2 => { let t = v.Anonymous.Texture1D; Ok(texture_words(va, sw, w, 1, da, mips, samples, 8, t.MipSlice, 1, 0, 1)) }
                    3 => { let t = v.Anonymous.Texture1DArray; Ok(texture_words(va, sw, w, 1, da, mips, samples, 12, t.MipSlice, 1, t.FirstArraySlice, t.ArraySize)) }
                    4 => { let t = v.Anonymous.Texture2D; Ok(texture_words(va, sw, w, h, da, mips, samples, 9, t.MipSlice, 1, 0, 1)) }
                    5 => { let t = v.Anonymous.Texture2DArray; Ok(texture_words(va, sw, w, h, da, mips, samples, 13, t.MipSlice, 1, t.FirstArraySlice, t.ArraySize)) }
                    8 => {
                        let t = v.Anonymous.Texture3D;
                        let mip_depth = (da >> t.MipSlice.min(31)).max(1);
                        Ok(texture_words(va, sw, w, h, mip_depth, mips, samples, 10, t.MipSlice, 1, t.FirstWSlice, t.WSize))
                    }
                    d => Err(format!("the console words of an unordered access view of dimension {d} are not written yet")),
                }
            }
        }
    }?;
    Ok(texture_layout_words(texture_view_words(words, desc), &r, desc))
}

pub fn sampler_words(desc: crate::descriptors::SamplerDesc) -> Words {
    use crate::descriptors::SamplerDesc;
    let mut words = Words::default();
    let color = match desc {
        SamplerDesc::Basic(d) => {
            let address = |v: i32| match v { 1 => Some(0), 2 => Some(1), 3 => Some(2), 4 => Some(6), 5 => Some(3), _ => None };
            if let (Some(u), Some(v), Some(w)) = (address(d.AddressU.0), address(d.AddressV.0), address(d.AddressW.0)) {
                let filter = d.Filter.0 as u32;
                if matches!(filter, 0 | 1 | 4 | 0x10 | 0x15 | 0x55 | 0x95 | 0xd5 | 0x115 | 0x195 | 0x14 | 0x11)
                    && matches!(d.MaxAnisotropy, 1 | 2 | 4 | 8 | 16)
                    && (1..=8).contains(&d.ComparisonFunc.0)
                    && d.MinLOD.is_finite() && d.MaxLOD.is_finite() && d.MipLODBias.is_finite()
                    && (-16.0..=15.0).contains(&d.MipLODBias)
                {
                    let reduction = filter >> 7;
                    let mode = if reduction >= 2 { (reduction - 1) << 29 } else { 0 };
                    words.set(0, 0, 32, u | (v << 3) | (w << 6) | (d.MaxAnisotropy.ilog2() << 9) | (((d.ComparisonFunc.0 - 1) as u32) << 12) | mode);
                    let lod = |v: f32| (v * 256.0).clamp(0.0, 4095.0) as u32;
                    words.set(1, 0, 32, lod(d.MinLOD) | (lod(d.MaxLOD) << 12));
                    let aniso = if filter & 0x40 != 0 { 2 } else { 0 };
                    let mag = ((filter >> 2) & 1) | aniso;
                    let min = ((filter >> 4) & 1) | aniso;
                    let bias = (d.MipLODBias * 256.0) as i32 as u32 & 0x3fff;
                    words.set(2, 0, 32, 0x10000000 | (mag << 20) | (min << 22) | ((1 + (filter & 1)) << 26) | bias);
                }
            }
            d.BorderColor
        }
        SamplerDesc::Extended(d) => {
            if d.flags & !0x13f != 0 || [d.performance_mip, d.performance_z, d.min_mip_slope_u, d.min_mip_offset_u, d.min_mip_slope_v_or_w, d.min_mip_offset_v_or_w].iter().any(|&v| v != 0) {
                return words;
            }
            d.border_color
        }
    };
    let kind = if color == [0.0; 4] {
        0
    } else if color == [0.0, 0.0, 0.0, 1.0] {
        1
    } else if color == [1.0; 4] {
        2
    } else {
        return words;
    };
    words.set(3, 0, 32, kind << 30);
    words
}

pub fn console_words(slot: u64) -> Result<Words, String> {
    use crate::descriptors::*;
    let (kind, n) = unsafe { read_record(slot) }.ok_or_else(|| format!("no descriptor record at {slot:#x} (its dwords are read as values)"))?;
    match kind {
        KIND_CBV => cbv(n).map(|(va, size)| cbv_words(va, size)).ok_or_else(|| "an unknown constant buffer view".into()),
        KIND_SRV | KIND_UAV => {
            let (res, desc) = view_desc(kind, n).ok_or("a view with no recorded description")?;
            if res == 0 {
                return Ok(Words::null());
            }
            let desc = desc.ok_or("a view made without a description (its fields are not derived)")?;
            let Some((r, rs_va)) = crate::resource::with_live(res, |s| (s.desc, s.va)) else {
                return Err("a view of a released resource (a stale descriptor)".into());
            };
            view_words(rs_va, r.desc(), desc)
        }
        KIND_SAMPLER => sampler_desc(n).map(sampler_words).ok_or_else(|| "a sampler with no recorded description".into()),
        k => Err(format!("the dwords of a descriptor of kind {k} read as values")),
    }
}

pub(super) fn resolve_words(pc: &Pc, k: usize, slot: u64, t: &Translation) -> Result<(u32, u32), String> {
    let reads = t.word_reads.get(&k).cloned().unwrap_or_default();
    let used = reads.bits.iter().any(|b| *b != 0) || !reads.zero.is_empty();
    let words = if used {
        let w = console_words(slot)?;
        w.check(&reads)?;
        w.served(&reads)
    } else {
        [0; 8]
    };
    let at = pc.alloc(256, 256);
    unsafe { std::ptr::copy_nonoverlapping(words.as_ptr() as *const u8, (pc.ring_cpu as u64 + at) as *mut u8, 32) };
    Ok((pc.raw_view(at, 32), 0))
}

pub(super) fn draw_desc_word(slot: u64, word: u8) -> Result<u32, String> {
    let w = console_words(slot)?;
    let k = word as usize & 7;
    if w.known[k] != u32::MAX {
        return Err(format!("dword {k} of a descriptor is needed when the draw is made and is not fully known"));
    }
    Ok(w.w[k])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn sampler_words_match_native_descriptors() {
        use crate::descriptors::{SamplerDesc, SamplerDescX};
        assert_eq!(std::mem::size_of::<SamplerDescX>(), 108);
        let path = std::env::var_os("BLACKBEBE_SAMPLER_CASES").expect("native sampler cases");
        let cases = std::fs::read_to_string(path).unwrap();
        let mut count = 0;
        for line in cases.lines().filter(|line| !line.is_empty()) {
            let fields: Vec<u32> = line.split_whitespace().map(|word| u32::from_str_radix(word, 16).unwrap()).collect();
            let desc = match fields[0] {
                0 => {
                    assert_eq!(fields.len(), 18);
                    SamplerDesc::Basic(unsafe { fields.as_ptr().add(1).cast::<D3D12_SAMPLER_DESC>().read_unaligned() })
                }
                1 => {
                    assert_eq!(fields.len(), 32);
                    SamplerDesc::Extended(unsafe { fields.as_ptr().add(1).cast::<SamplerDescX>().read_unaligned() })
                }
                _ => panic!("unknown sampler input"),
            };
            let words = sampler_words(desc);
            let reads = translate::WordReads { bits: [0, 0, 0, u32::MAX, 0, 0, 0, 0], zero: vec![] };
            words.check(&reads).unwrap();
            assert_eq!(words.w[3], fields[fields.len() - 1], "native sampler case {count}");
            let known = if fields[0] == 0 { [u32::MAX, u32::MAX, u32::MAX, u32::MAX, 0, 0, 0, 0] } else { [0, 0, 0, u32::MAX, 0, 0, 0, 0] };
            assert_eq!(words.known, known);
            for word in 0..4 {
                assert_eq!(words.w[word] & known[word], fields[fields.len() - 4 + word] & known[word], "native sampler case {count} word {word}");
            }
            count += 1;
        }
        assert!(count >= 120);
        println!("native sampler cases: {count}");
    }

    #[test]
    fn sampler_words_reject_unmeasured_fields() {
        use crate::descriptors::{SamplerDesc, SamplerDescX};
        let valid = D3D12_SAMPLER_DESC { Filter: D3D12_FILTER(0x15), AddressU: D3D12_TEXTURE_ADDRESS_MODE(1), AddressV: D3D12_TEXTURE_ADDRESS_MODE(1), AddressW: D3D12_TEXTURE_ADDRESS_MODE(1), MaxAnisotropy: 1, ComparisonFunc: D3D12_COMPARISON_FUNC(1), MaxLOD: 15.0, ..Default::default() };
        for d in [
            D3D12_SAMPLER_DESC { Filter: D3D12_FILTER(0x200), ..valid },
            D3D12_SAMPLER_DESC { AddressU: D3D12_TEXTURE_ADDRESS_MODE(0), ..valid },
            D3D12_SAMPLER_DESC { MaxAnisotropy: 3, ..valid },
            D3D12_SAMPLER_DESC { ComparisonFunc: D3D12_COMPARISON_FUNC(0), ..valid },
            D3D12_SAMPLER_DESC { MinLOD: f32::NAN, ..valid },
            D3D12_SAMPLER_DESC { MaxLOD: f32::INFINITY, ..valid },
            D3D12_SAMPLER_DESC { MipLODBias: f32::NAN, ..valid },
            D3D12_SAMPLER_DESC { MipLODBias: 16.0, ..valid },
        ] {
            assert_eq!(&sampler_words(SamplerDesc::Basic(d)).known[..3], &[0; 3]);
        }
        let d = D3D12_SAMPLER_DESC { BorderColor: [0.5; 4], ..Default::default() };
        assert_eq!(sampler_words(SamplerDesc::Basic(d)).known, [0; 8]);
        let d = D3D12_SAMPLER_DESC { BorderColor: [0.0; 4], ..Default::default() };
        let words = sampler_words(SamplerDesc::Basic(d));
        for word in [0, 1, 2, 4, 5, 6, 7] {
            let mut reads = translate::WordReads::default();
            reads.bits[word] = u32::MAX;
            assert!(words.check(&reads).is_err());
        }
        let mut d: SamplerDescX = unsafe { std::mem::zeroed() };
        d.flags = 0x200;
        assert_eq!(sampler_words(SamplerDesc::Extended(d)).known, [0; 8]);
        d.flags = 0;
        d.min_mip_offset_u = 1;
        assert_eq!(sampler_words(SamplerDesc::Extended(d)).known, [0; 8]);
    }

    #[test]
    #[ignore]
    fn sampler_records_preserve_copied_descriptions() {
        use crate::descriptors::{SamplerDescX, copy_descriptors_simple, create_sampler, create_sampler_x};
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) }, crate::S_OK);
        let device = crate::device::device().unwrap();
        let mut source = [0u64; 2];
        let mut copied = [0u64; 2];
        let source = source.as_mut_ptr() as u64;
        let copied = copied.as_mut_ptr() as u64;
        for extended in [false, true] {
            for (color, expected) in [([0.0; 4], 0), ([0.0, 0.0, 0.0, 1.0], 0x40000000), ([1.0; 4], 0x80000000)] {
                let d = D3D12_SAMPLER_DESC { Filter: D3D12_FILTER(0x15), AddressU: D3D12_TEXTURE_ADDRESS_MODE(3), AddressV: D3D12_TEXTURE_ADDRESS_MODE(3), AddressW: D3D12_TEXTURE_ADDRESS_MODE(3), MaxAnisotropy: 1, ComparisonFunc: D3D12_COMPARISON_FUNC(1), BorderColor: color, MaxLOD: 15.0, ..Default::default() };
                unsafe {
                    if extended {
                        let mut x: SamplerDescX = std::mem::zeroed();
                        x.filter_mag = 1;
                        x.filter_min = 1;
                        x.filter_mip = 2;
                        x.filter_z = 2;
                        x.address_u = 3;
                        x.address_v = 3;
                        x.address_w = 3;
                        x.max_lod = 15.0;
                        x.max_anisotropy = 1;
                        x.comparison_func = 1;
                        x.border_color = color;
                        create_sampler_x(device, &x, source);
                    } else {
                        create_sampler(device, &d, source);
                    }
                    copy_descriptors_simple(device, 1, copied, source, 1);
                    let replacement = D3D12_SAMPLER_DESC { BorderColor: [0.5; 4], ..d };
                    create_sampler(device, &replacement, source);
                }
                assert_eq!(console_words(copied).unwrap().w[3], expected);
                assert_eq!(console_words(source).unwrap().known[3], 0);
            }
        }
    }

    #[test]
    #[ignore]
    fn cpu_buffer_mirror_reads_unaligned_views_and_zeroes_padding() {
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) }, crate::S_OK);
        let device = crate::device::device().unwrap();
        let dev = unsafe { &crate::device::state(device).pc };
        let pc = pc().unwrap();
        let mut memory = vec![0u8; 65536];
        memory[3..10].copy_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77]);
        let desc = crate::resource::ResourceDesc { dimension: 1, width: 65536, height: 1, depth_or_array_size: 1, mip_levels: 1, sample_count: 1, layout: 1, ..Default::default() };
        let mut resource = std::ptr::null_mut::<std::ffi::c_void>();
        assert_eq!(unsafe { crate::resource::create_placed_resource_x(device, memory.as_ptr() as u64, &desc, 0, std::ptr::null(), &crate::slots::IID_D3D12_RESOURCE, &mut resource) }, crate::S_OK);
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8_UINT, ViewDimension: D3D12_SRV_DIMENSION_BUFFER, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 3, NumElements: 7, ..Default::default() } },
        };
        let mut record = [0u64; 4];
        let slot = record.as_mut_ptr() as u64;
        unsafe { crate::descriptors::create_shader_resource_view(device, resource.cast(), &srv, slot) };
        let original = record;
        let (source_index, _) = pc.view();
        let (output_index, output_handle) = pc.view();
        let buffer_desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..Default::default() };
        let mut output: Option<ID3D12Resource> = None;
        unsafe { dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &buffer_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut output) }.unwrap();
        let output = output.unwrap();
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER, Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { NumElements: 64, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() } } };
        unsafe { dev.CreateUnorderedAccessView(&output, None, Some(&uav), output_handle) };
        let root_desc = D3D12_ROOT_SIGNATURE_DESC { Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED, ..Default::default() };
        let mut blob = None;
        unsafe { D3D12SerializeRootSignature(&root_desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None) }.unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = unsafe { dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())) }.unwrap();
        let hlsl = format!("[numthreads(1,1,1)] void main() {{ ByteAddressBuffer source = ResourceDescriptorHeap[{source_index}]; RWByteAddressBuffer output = ResourceDescriptorHeap[{output_index}]; output.Store2(0, uint2(source.Load(0), source.Load(4))); }}");
        let dxil = crate::dxc::compile(&hlsl, "cs_6_6").unwrap();
        let pipeline_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr().cast(), BytecodeLength: dxil.len() }, ..Default::default() };
        let pipeline: ID3D12PipelineState = unsafe { dev.CreateComputePipelineState(&pipeline_desc) }.unwrap();
        drop(std::mem::ManuallyDrop::into_inner(pipeline_desc.pRootSignature));
        let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
        let list_desc = crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        let layout = Layout { view_base: slot, view_slots: 1, pool_first: source_index, pool_pages: 1, sampler_base: 0, sampler_slots: 0, sampler_first: 0, nulls: 0, page_table: 0, null_sampler: 0 };
        crate::heap::HEAPS.lock().unwrap().push((slot, 32, 0));
        let saved = std::mem::take(&mut *pc.mirror_state.lock().unwrap());
        pc.mirror_state.lock().unwrap().page_of = vec![source_index];
        for first_byte in [0x11, 0xAA] {
            crate::present::PRESENTS.fetch_add(1, Relaxed);
            memory[3] = first_byte;
            let (ops, _allocator) = crate::list::record_indirect(list_desc, 0, DrawState::default(), |list| {
                let list_state = unsafe { crate::list::state(list) };
                sync(pc, &layout, list_state);
                crate::list::with_current(list_state, |list| unsafe {
                    list.SetDescriptorHeaps(&[Some(pc.views.clone())]);
                    list.SetComputeRootSignature(&root);
                    list.SetPipelineState(&pipeline);
                    list.ResourceBarrier(&[crate::present::barrier(&output, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                    list.Dispatch(1, 1, 1);
                    list.ResourceBarrier(&[crate::present::barrier(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)]);
                });
            }).unwrap();
            for op in ops {
                match op {
                    crate::sched::Op::Pc(piece) => crate::indirect::submit(&queue, &piece.list).unwrap(),
                    crate::sched::Op::Refresh(items) => crate::draw::refresh(&items),
                    _ => panic!("unexpected mirror operation"),
                }
            }
            let bytes = crate::indirect::read_gpu(&queue, &output, 0, 8).unwrap();
            assert_eq!(bytes, [first_byte, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0]);
            assert_eq!(record, original);
            let state = pc.mirror_state.lock().unwrap();
            assert!(state.buffer_slots.contains_key(&slot));
            assert_eq!(state.cpu_buffers, 0);
        }
        *pc.mirror_state.lock().unwrap() = saved;
        crate::heap::HEAPS.lock().unwrap().retain(|h| h.0 != slot);
    }

    #[test]
    fn console_addresses_map_to_mirror_indices_by_arithmetic() {
        let heaps = [(0x8000_0000u64, 1_245_184usize * 32, 0u32), (0x8b9d_0000, 3128 * 32, 0), (0x8b91_0000, 128 * 16, 1), (0x8b90_0000, 128 * 16, 1), (0x8b92_0000, 4096 * 112, 2)];
        let m = plan(&heaps, &[0x8000_0000, 0x8b90_0000], 1 << 19, 2048, VIEWS_MAX).unwrap();
        assert_eq!((m.view_base, m.view_slots, m.pages()), (0x8000_0000, 1_245_184, 608));
        assert_eq!((m.pool_first, m.pool_pages), (1 << 19, 232));
        assert_eq!(m.nulls, (1 << 19) + 232 * 2048);
        assert_eq!(m.page_table, m.nulls + 8);
        assert!(m.views_total() <= VIEWS_MAX);
        assert_eq!((m.sampler_base, m.sampler_slots, m.sampler_first, m.null_sampler), (0x8b90_0000, 128, 2048 - 129, 2047));
        let mut pt = vec![u32::MAX; 608];
        pt[0] = m.pool_first + 2048;
        pt[5] = m.pool_first;
        assert_eq!(slot_index(&m, &pt, 0x8000_0000), Some(m.pool_first + 2048));
        assert_eq!(slot_index(&m, &pt, 0x8000_0000 + 32 * 1000 + 16), Some(m.pool_first + 2048 + 1000));
        assert_eq!(slot_index(&m, &pt, 0x8000_0000 + 5 * 65536 + 32 * 7), Some(m.pool_first + 7));
        assert_eq!(slot_index(&m, &pt, 0x8000_0000 + 2 * 65536), None, "a page not mirrored");
        assert_eq!(slot_index(&m, &pt, 0x8000_0000 + 32 * 1_245_184), None);
        assert_eq!(slot_index(&m, &pt, 0x7FFF_FFE0), None);
        let small = [(0x1000_0000u64, 100_000usize * 32, 0u32)];
        assert_eq!(plan(&small, &[0x1000_0000], 1 << 19, 2048, VIEWS_MAX).unwrap().pool_pages, 49);
        let big = [(0x1000u64, 64usize, 0u32), (0x9000_0000, 2000 * 16, 1)];
        assert_eq!(plan(&big, &[0x1000, 0x9000_0000], 1 << 19, 2048, VIEWS_MAX).unwrap().sampler_slots, 0);
        assert_eq!(plan(&[], &[], 1 << 19, 2048, VIEWS_MAX), None);
        assert_eq!(plan(&heaps, &[], 1 << 19, 2048, VIEWS_MAX), None);
        assert_eq!(plan(&heaps, &[0x8000_0000], 1 << 19, 2048, (1 << 19) + 100), None);
        assert_eq!(m.with_pool(10).views_total(), (1 << 19) + 10 * 2048 + 11);
        assert_eq!(m.with_pool(10).words_view(), m.with_pool(10).page_table + 1);
        assert_eq!(m.with_pool(10).typed_meta_view(), m.with_pool(10).page_table + 2);
    }

    #[test]
    fn changed_slots_finds_rewritten_records_only() {
        let mut mem = vec![0u8; 32 * 8];
        let mut cache: Vec<[u64; 3]> = Vec::new();
        assert_eq!(changed_slots::<3>(&mem, 32, &mut cache).len(), 8, "first sync: every slot");
        assert!(changed_slots::<3>(&mem, 32, &mut cache).is_empty());
        mem[3 * 32 + 9] = 1;
        mem[5 * 32 + 20] = 7;
        mem[6 * 32 + 28] = 7;
        assert_eq!(changed_slots::<3>(&mem, 32, &mut cache), vec![3, 5]);
    }

    #[test]
    fn held_views_are_made_a_few_per_sync() {
        let mut later = std::collections::VecDeque::new();
        let mut queued = std::collections::HashSet::new();
        for k in (0..23_840u32).chain([7]) {
            if queued.insert(k) {
                later.push_back(k);
            }
        }
        assert_eq!(later.len(), 23_840);
        let first = take_later(&mut later, &mut queued, MAKES_PER_SYNC, || true);
        assert_eq!(first, (0..MAKES_PER_SYNC as u32).collect::<Vec<_>>());
        assert!(!queued.contains(&0) && queued.contains(&(MAKES_PER_SYNC as u32)));
        assert!(take_later(&mut later, &mut queued, MAKES_PER_SYNC, || false).is_empty());
        assert_eq!(later.len(), 23_840 - MAKES_PER_SYNC);
        let mut left = 3;
        let some = take_later(&mut later, &mut queued, MAKES_PER_SYNC, || {
            left -= 1;
            left >= 0
        });
        assert_eq!(some.len(), 3);
        let mut syncs = 2;
        while !later.is_empty() {
            assert!(take_later(&mut later, &mut queued, MAKES_PER_SYNC, || true).len() <= MAKES_PER_SYNC);
            syncs += 1;
        }
        assert!(queued.is_empty());
        println!("23,840 held views made over {syncs} syncs at {MAKES_PER_SYNC} a sync");
    }

    #[test]
    fn pages_with_records_and_the_cost_line() {
        let mut mem = vec![0u8; 32 * (PAGE_SLOTS as usize * 3 + 5)];
        assert_eq!(pages_with_records(&mem), 0);
        let magic = crate::descriptors::MAGIC.to_le_bytes();
        mem[32 * (PAGE_SLOTS as usize - 1)..][..4].copy_from_slice(&magic);
        mem[32 * (PAGE_SLOTS as usize * 3)..][..4].copy_from_slice(&magic);
        assert_eq!(pages_with_records(&mem), 2);
        mem[32 * PAGE_SLOTS as usize + 4..][..4].copy_from_slice(&magic);
        assert_eq!(pages_with_records(&mem), 2);
        let c = SyncCost { syncs: 4, us: 8000, us_max: 3500, us_scan: 2000, written: 40, null_kept: 8, words_skipped: 4, ring_frame_max: 40_500 };
        let l = c.line(1 << 19);
        assert!(l.contains("2.00 ms a sync (most 3.50 ms; the scan 0.50 ms), 10 slots written a sync, 2 null views already in place"), "{l}");
        assert!(l.contains("at most 40500 of a ring of 524288 (12.9 frames)"), "{l}");
        assert!(SyncCost::default().line(1 << 19).contains("(- frames)"));
    }

    #[test]
    fn put_keeps_mirrored_slots_exact_on_the_card() {
        crate::dxc::WAIT_FULLY.with(|w| w.set(true));
        unsafe {
            let mut dev: Option<ID3D12Device> = None;
            if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
                println!("skipped: no device");
                return;
            }
            let dev = dev.unwrap();
            let buf = |w: u64, t: D3D12_HEAP_TYPE, s: D3D12_RESOURCE_STATES, f: D3D12_RESOURCE_FLAGS| {
                let d = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: w, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: f, ..Default::default() };
                let mut r: Option<ID3D12Resource> = None;
                dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: t, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &d, s, None, &mut r).unwrap();
                r.unwrap()
            };
            let td = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 1, Height: 1, DepthOrArraySize: 1, MipLevels: 1, Format: DXGI_FORMAT_R32G32B32A32_FLOAT, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default() };
            let tex = |_: u32| {
                let mut t: Option<ID3D12Resource> = None;
                dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &td, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut t).unwrap();
                t.unwrap()
            };
            let (ta, tb) = (tex(0), tex(1));
            let up = buf(1024, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE);
            let mut p = std::ptr::null_mut();
            up.Map(0, None, Some(&mut p)).unwrap();
            (p as *mut [f32; 4]).write([1.0, 2.0, 3.0, 4.0]);
            (p as *mut u8).add(512).cast::<[f32; 4]>().write([5.0, 6.0, 7.0, 8.0]);
            up.Unmap(0, None);
            const SLOTS: u32 = 4;
            let out = buf(SLOTS as u64 * 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let back = buf(SLOTS as u64 * 16, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE);
            let heap = |n: u32, f: D3D12_DESCRIPTOR_HEAP_FLAGS| -> ID3D12DescriptorHeap { dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: n, Flags: f, NodeMask: 0 }).unwrap() };
            let views = heap(70_000, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE);
            let staging = heap(2, D3D12_DESCRIPTOR_HEAP_FLAG_NONE);
            let step = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let at = |h: &ID3D12DescriptorHeap, k: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + k * step };
            let srv = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R32G32B32A32_FLOAT, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() } } };
            dev.CreateShaderResourceView(&ta, Some(&srv), at(&staging, 0));
            dev.CreateShaderResourceView(&tb, Some(&srv), at(&staging, 1));
            let (a, b) = (at(&staging, 0), at(&staging, 1));
            let mut held = [NOT_NULL; SLOTS as usize];
            let mut calls = Vec::new();
            let mut put_at = |k: usize, v: Put| calls.push(put(&dev, at(&views, k), &mut held[k], v));
            put_at(0, Put::Copy(a));
            put_at(0, Put::Null(3));
            put_at(0, Put::Null(3));
            put_at(0, Put::Copy(b));
            put_at(1, Put::Null(3));
            put_at(1, Put::Null(3));
            put_at(1, Put::Null(0));
            put_at(1, Put::Null(3));
            put_at(2, Put::Copy(a));
            put_at(2, Put::Copy(a));
            put_at(3, Put::Null(3));
            put_at(3, Put::Srv(&ta, &srv));
            put_at(3, Put::Null(3));
            assert_eq!(calls, [true, true, false, true, true, false, true, true, true, true, true, true, true]);
            assert_eq!(held, [NOT_NULL, 3, NOT_NULL, 3]);
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_UNKNOWN, ViewDimension: D3D12_UAV_DIMENSION_BUFFER, Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: SLOTS, StructureByteStride: 16, ..Default::default() } } };
            dev.CreateUnorderedAccessView(&out, None, Some(&uav), at(&views, SLOTS as usize));
            const CS: &str = "[numthreads(4, 1, 1)] void main(uint3 id : SV_DispatchThreadID) { RWStructuredBuffer<float4> o = ResourceDescriptorHeap[4]; Texture2D<float4> t = ResourceDescriptorHeap[NonUniformResourceIndex(id.x)]; o[id.x] = t.Load(int3(0, 0, 0)); }";
            let cs = crate::dxc::compile(CS, "cs_6_6").expect("the shader compiles");
            let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC { Version: D3D_ROOT_SIGNATURE_VERSION_1_1, Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 { Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED, ..Default::default() } } };
            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let root: ID3D12RootSignature = dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).unwrap();
            let pso: ID3D12PipelineState = dev.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: cs.as_ptr() as *const _, BytecodeLength: cs.len() }, ..Default::default() }).unwrap();
            let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            for (t, off) in [(&ta, 0u64), (&tb, 512)] {
                let fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: off, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32G32B32A32_FLOAT, Width: 1, Height: 1, Depth: 1, RowPitch: 256 } };
                let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(t), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
                let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&up), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp } };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            }
            let barrier = |r: &ID3D12Resource, a: D3D12_RESOURCE_STATES, b: D3D12_RESOURCE_STATES| D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE, Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::transmute_copy(r), Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: a, StateAfter: b }) } };
            list.ResourceBarrier(&[barrier(&ta, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE), barrier(&tb, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
            list.SetDescriptorHeaps(&[Some(views.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[barrier(&out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, &out, 0, SLOTS as u64 * 16);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).unwrap();
            let v = std::slice::from_raw_parts(p as *const [f32; 4], SLOTS as usize).to_vec();
            back.Unmap(0, None);
            println!("slots read: {v:?}; device removed reason: {:?}", dev.GetDeviceRemovedReason());
            assert_eq!(v, [[5.0, 6.0, 7.0, 8.0], [0.0; 4], [1.0, 2.0, 3.0, 4.0], [0.0; 4]]);
            let mut held = vec![NOT_NULL; 61_500];
            let t = std::time::Instant::now();
            for (k, h) in held.iter_mut().enumerate() {
                put(&dev, at(&views, 8 + k), h, Put::Null(0));
            }
            let made = t.elapsed().as_secs_f64() * 1000.0;
            let t = std::time::Instant::now();
            let mut kept = 0;
            for (k, h) in held.iter_mut().enumerate() {
                kept += !put(&dev, at(&views, 8 + k), h, Put::Null(0)) as usize;
            }
            let skipped = t.elapsed().as_secs_f64() * 1000.0;
            let t = std::time::Instant::now();
            for k in 0..61_500 {
                dev.CopyDescriptorsSimple(1, at(&views, 8 + k), a, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            }
            let copied = t.elapsed().as_secs_f64() * 1000.0;
            println!("61,500 slots: null views made {made:.2} ms, kept {skipped:.3} ms ({kept} kept), texture views copied {copied:.2} ms");
            assert_eq!(kept, 61_500);
        }
    }

    #[test]
    fn sync_scan_of_the_title_heap_size() {
        let mem = vec![0u8; 1_245_184 * 32];
        let mut cache: Vec<[u64; 3]> = Vec::new();
        changed_slots::<3>(&mem, 32, &mut cache);
        let t = std::time::Instant::now();
        let n = changed_slots::<3>(&mem, 32, &mut cache).len();
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        println!("scan of 1,245,184 unchanged slots: {ms:.2} ms");
        assert_eq!(n, 0);
    }

    #[test]
    #[ignore]
    fn heap_probe() {
        let mut dev: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev) }.expect("a D3D12 device");
        let dev = dev.unwrap();
        println!("device_can: {}", device_can(&dev));
        for n in [(1u32 << 19) + 1_245_184 + NULL_KINDS, 1 << 21, 4_000_000] {
            let r: windows::core::Result<ID3D12DescriptorHeap> = unsafe { dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: n, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }) };
            println!("shader-visible CBV/SRV/UAV heap of {n}: {}", match r { Ok(_) => "made".to_string(), Err(e) => format!("refused ({e})") });
        }
        let (mut lo, mut hi) = (1u32, 4_000_000u32);
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            let ok = unsafe { dev.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: mid, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }) }.is_ok();
            if ok { lo = mid } else { hi = mid }
        }
        println!("largest shader-visible CBV/SRV/UAV heap made: {lo}");
        let m = plan(&[(0x8000_0000u64, 1_245_184usize * 32, 0u32), (0x8b90_0000, 128 * 16, 1)], &[0x8000_0000, 0x8b90_0000], 1 << 19, 2048, VIEWS_MAX).unwrap();
        let ok = unsafe { dev.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: m.views_total(), Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }) };
        match ok {
            Ok(views) => {
                let samplers: ID3D12DescriptorHeap = unsafe { dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, NumDescriptors: 2048, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }) }.unwrap();
                let (vs, ss) = unsafe { (dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV), dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER)) };
                make_nulls(&dev, &views, vs, &samplers, ss, &m);
                let st = make_page_table(&dev, &views, vs, &m);
                println!("planned heap of {} views ({} pool pages): made, nulls and page table written: {}", m.views_total(), m.pool_pages, st.is_some());
            }
            Err(e) => println!("planned heap of {} views: refused ({e})", m.views_total()),
        }
        let s: windows::core::Result<ID3D12DescriptorHeap> = unsafe { dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, NumDescriptors: 2048, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }) };
        println!("shader-visible sampler heap of 2048: {}", if s.is_ok() { "made" } else { "refused" });
    }

    #[test]
    fn cbv_words_follow_the_kit_header() {
        let w = cbv_words(0x0000_0012_3456_7890, 100);
        assert_eq!(w.w[0], 0x3456_7890);
        assert_eq!(w.w[1], 0x0010_0012);
        assert_eq!(w.w[2], 7);
        assert_eq!(w.w[3], 0x0002_403C);
        assert_eq!(&w.known[..4], &[u32::MAX; 4]);
        assert_eq!(&w.known[4..], &[0; 4]);
    }

    #[test]
    #[ignore]
    fn texture_descriptors_match_reference_views() {
        use crate::descriptors::ViewDesc;
        let path = std::env::var("BLACKBEBE_DESCRIPTOR_CASES").expect("reference descriptor cases");
        let cases = std::fs::read_to_string(path).unwrap();
        let mut count = 0;
        let mut mismatches = Vec::new();
        for line in cases.lines().filter(|l| l.starts_with("case ")) {
            let f: Vec<u32> = line.split_whitespace().skip(1).map(|v| v.parse().unwrap()).collect();
            assert!(matches!(f.len(), 23 | 26));
            let flags = f.get(23).copied().unwrap_or(4);
            let address = if f.len() == 26 { f[24] as u64 | (f[25] as u64) << 32 } else { 0x123450000 };
            let r = crate::resource::ResourceDesc { dimension: f[0], width: f[1] as u64, height: f[2], depth_or_array_size: f[3] as u16, mip_levels: f[4] as u16, format: f[5], sample_count: 1, layout: f[14], flags, ..Default::default() };
            let format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f[5] as i32);
            let desc = if f[6] == 0 {
                let mut v = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: format, ViewDimension: D3D12_SRV_DIMENSION(f[7] as i32), Shader4ComponentMapping: f[8], ..Default::default() };
                match f[7] {
                    4 => v.Anonymous.Texture2D = D3D12_TEX2D_SRV { MostDetailedMip: f[9], MipLevels: f[10], PlaneSlice: 0, ResourceMinLODClamp: f32::from_bits(f[13]) },
                    5 => v.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_SRV { MostDetailedMip: f[9], MipLevels: f[10], FirstArraySlice: f[11], ArraySize: f[12], PlaneSlice: 0, ResourceMinLODClamp: f32::from_bits(f[13]) },
                    8 => v.Anonymous.Texture3D = D3D12_TEX3D_SRV { MostDetailedMip: f[9], MipLevels: f[10], ResourceMinLODClamp: f32::from_bits(f[13]) },
                    _ => panic!("unhandled native fixture"),
                }
                ViewDesc::Srv(v)
            } else {
                let mut v = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: format, ViewDimension: D3D12_UAV_DIMENSION(f[7] as i32), ..Default::default() };
                match f[7] {
                    4 => v.Anonymous.Texture2D = D3D12_TEX2D_UAV { MipSlice: f[9], PlaneSlice: 0 },
                    5 => v.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV { MipSlice: f[9], FirstArraySlice: f[11], ArraySize: f[12], PlaneSlice: 0 },
                    8 => v.Anonymous.Texture3D = D3D12_TEX3D_UAV { MipSlice: f[9], FirstWSlice: f[11], WSize: f[12] },
                    _ => panic!("unhandled native fixture"),
                }
                ViewDesc::Uav(v)
            };
            let words = view_words(address, r, desc).unwrap();
            assert_eq!(words.known, [u32::MAX; 8], "native case {count}");
            for word in 0..8 {
                if (words.w[word] ^ f[15 + word]) & words.known[word] != 0 {
                    mismatches.push(format!("case {count} format {} dimension {} view {} kind {} mip {} word {word}: host {:08x}, reference {:08x}, known {:08x}", f[5], f[0], f[7], f[6], f[9], words.w[word], f[15 + word], words.known[word]));
                }
            }
            count += 1;
        }
        println!("reference cases: {count}, mismatching words: {}", mismatches.len());
        assert!(count >= 120);
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    #[test]
    #[ignore]
    fn texture_layout_words_match_xg_without_overwriting_view_fields() {
        use crate::descriptors::ViewDesc;
        use crate::resource::ResourceDesc;
        for (format, dimension, depth, expected) in [(61, 3, 1, 5), (49, 3, 1, 5), (10, 4, 33, 5)] {
            let resource = ResourceDesc { dimension, width: if dimension == 4 { 33 } else { 1920 }, height: if dimension == 4 { 33 } else { 1080 }, depth_or_array_size: depth, mip_levels: 1, format, sample_count: 1, ..Default::default() };
            let mut view = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format as i32), ViewDimension: if dimension == 4 { D3D12_SRV_DIMENSION_TEXTURE3D } else { D3D12_SRV_DIMENSION_TEXTURE2D }, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, ..Default::default() };
            let raw = texture_words(0x1234_5678_0000, 0xFAC, resource.width, resource.height, depth as u32, 1, 1, if dimension == 4 { 10 } else { 9 }, 0, 1, 0, depth as u32);
            let before = texture_view_words(raw, ViewDesc::Srv(view));
            let after = texture_layout_words(before, &resource, ViewDesc::Srv(view));
            let sdk = crate::xg::Computer::new(&resource).expect("XG DLL and texture layout").texture_view_descriptor(0).expect("XG descriptor");
            assert_eq!((sdk[3] >> 20) & 31, expected);
            assert_eq!(after.w[3] & 0x0ff0_0000, sdk[3] & 0x0ff0_0000);
            assert_eq!(after.known[3], u32::MAX);
            assert_eq!(after.w[5] & 0xffff_ff00, sdk[5] & 0xffff_ff00);
            assert_eq!(after.known[5], u32::MAX);
            assert_eq!(&after.w[6..], &[0; 2]);
            assert_eq!(&after.known[6..], &[u32::MAX; 2]);
            let mut restored = after;
            assert_eq!(after.w[3] & 0xfff, sdk[3] & 0xfff);
            assert_eq!(after.w[3] >> 28, sdk[3] >> 28);
            restored.w[3] = before.w[3];
            restored.known[3] = before.known[3];
            restored.w[5] &= 0xff;
            restored.known[5] &= 0xff;
            restored.w[6..].copy_from_slice(&before.w[6..]);
            restored.known[6..].copy_from_slice(&before.known[6..]);
            assert_eq!(restored, before);
            view.Format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(0);
            assert_eq!(texture_layout_words(before, &resource, ViewDesc::Srv(view)), before);
            let linear = ResourceDesc { layout: 1, ..resource };
            assert_eq!(texture_layout_words(before, &linear, ViewDesc::Srv(D3D12_SHADER_RESOURCE_VIEW_DESC { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format as i32), ..view })).w[3] & 0x0ff0_0000, 0);
        }
    }

    #[test]
    fn texture_words_hold_the_size_and_levels_the_title_reads() {
        let w = texture_words(0x10000, 0xFAC, 1920, 1080, 1, 11, 1, 9, 2, u32::MAX, 0, 1);
        let width = (((w.w[2] & 0x3FFF) << 2) | (w.w[1] >> 30)) + 1;
        assert_eq!(width, 1920);
        assert_eq!(((w.w[2] >> 14) & 0xFFFF) + 1, 1080);
        assert_eq!((w.w[3] >> 12) & 0xF, 2);
        assert_eq!((w.w[3] >> 16) & 0xF, 10);
        assert_eq!(w.w[3] >> 28, 9);
        assert_eq!(w.w[2] >> 31, 1);
        assert_eq!((w.w[5] >> 4) & 0xF, 10);
        let reads = translate::WordReads { bits: [u32::MAX, 0xC000_00FF, 0x3FFF, 0xF000, 0, 0, 0, 0], zero: vec![(1, u32::MAX)] };
        assert_eq!(w.check(&reads), Ok(()));
        let tiling = translate::WordReads { bits: [0, 0, 0, 0x01F0_0000, 0, 0, 0, 0], zero: vec![] };
        assert!(w.check(&tiling).is_err());
        assert!(w.check(&translate::WordReads { zero: vec![(1, 0x1FF0_0000)], ..Default::default() }).is_ok());
        assert!(w.check(&translate::WordReads { zero: vec![(1, 0x000F_FF00)], ..Default::default() }).is_err());
        assert!(Words::null().check(&tiling).is_ok());
        let one = texture_words(0x10000, 0xFAC, 1, 1, 1, 1, 1, 9, 0, u32::MAX, 0, 1);
        assert_eq!((one.w[1], one.check(&reads)), (0, Ok(())));
        let up = one.served(&reads);
        assert!(up[1] != 0 && up[1] & 0xC000_0000 == 0 && up[1] & one.known[1] == one.w[1], "{up:x?}");
        assert_eq!((up[2], up[3]), (one.w[2], one.w[3]));
        assert_eq!(Words::null().served(&reads), [0; 8]);
        assert_eq!(one.served(&translate::WordReads { bits: [0, 0xC000_0000, 0, 0, 0, 0, 0, 0], zero: vec![] }), one.w);
        assert_eq!(w.served(&reads)[1] & 0xC000_0000, w.w[1]);
    }

    #[test]
    fn texture_view_words_preserve_typed_formats_and_unknown_lod() {
        use crate::descriptors::ViewDesc;
        let reads = translate::WordReads { bits: [0, u32::MAX, 0, 0, 0, 0, 0, 0], ..Default::default() };
        let raw = texture_words(0x10000, 0xFAC, 3840, 2160, 1, 1, 1, 9, 0, 1, 0, 1);
        assert!(raw.check(&reads).is_err());
        for (format, expected) in [(61, 0xc010_0000), (28, 0xc380_0000), (29, 0xc820_0000), (24, 0xc320_0000), (25, 0xc360_0000), (26, 0xc240_0000)] {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT(format), ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D, ..Default::default() };
            let words = texture_view_words(raw, ViewDesc::Srv(desc));
            assert_eq!(words.check(&reads), Ok(()));
            assert_eq!(words.w[1], expected);
        }
        let mut desc = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R8_UNORM, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D, ..Default::default() };
        desc.Anonymous.Texture2D.ResourceMinLODClamp = 0.1;
        let words = texture_view_words(raw, ViewDesc::Srv(desc));
        assert_eq!(words.known[1], 0xfff0_00ff);
        assert!(words.check(&reads).is_err());
        desc.Format = DXGI_FORMAT_R8_TYPELESS;
        desc.Anonymous.Texture2D.ResourceMinLODClamp = 0.0;
        assert!(texture_view_words(raw, ViewDesc::Srv(desc)).check(&reads).is_err());
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT_R16G16B16A16_FLOAT, ViewDimension: D3D12_UAV_DIMENSION_TEXTURE3D, ..Default::default() };
        let words = texture_view_words(texture_words(0x10000, 0xFAC, 33, 33, 33, 1, 1, 10, 0, 1, 0, 33), ViewDesc::Uav(desc));
        assert_eq!(words.check(&reads), Ok(()));
        assert_eq!(words.w[1], 0x0470_0000);
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_R8_UNORM, ViewDimension: D3D12_SRV_DIMENSION_BUFFER, ..Default::default() };
        assert_eq!(texture_view_words(raw, ViewDesc::Srv(desc)), raw);
    }

    #[test]
    fn run_words_serve_the_size_fields_exactly() {
        use bb_shader::translate::h37::SERVED;
        let width = |e: [u32; 4]| if e[0] & 1 == 0 { 0 } else { (((e[2] & 0x3FFF) << 2) + (e[1] >> 30) + 1) >> ((e[3] >> 12) & 15) };
        let height = |e: [u32; 4]| ((((e[2] >> 14) & 0xFFFF) + 1) >> ((e[3] >> 12) & 15)).max(1);
        for (w, h, base) in [(1920u64, 1080u32, 0u32), (1920, 1080, 2), (1, 1, 0), (5, 3, 0), (4097, 16, 1), (16384, 16384, 3)] {
            let e = run_words_of(&texture_words(0x10000, 0xFAC, w, h, 1, 12, 1, 9, base, u32::MAX, 0, 1)).unwrap();
            assert_eq!(e[0], 1, "{w}x{h}");
            assert_eq!(width(e), (w as u32) >> base, "{w}x{h} mip {base}");
            assert_eq!(height(e), (h >> base).max(1), "{w}x{h} mip {base}");
            assert_eq!(((e[3] >> 16) & 15) + 1 - ((e[3] >> 12) & 15), 12 - base, "{w}x{h} mip {base}");
            assert!(e[1] & !SERVED[1] == 0 && e[2] & !SERVED[2] == 0 && e[3] & !SERVED[3] == 0, "{e:x?}");
        }
        let e = run_words_of(&Words::null()).unwrap();
        assert_eq!((e, width(e)), ([0; 4], 0));
        let c = cbv_words(0x0000_0001_2345_6000, 256);
        let e = run_words_of(&c).unwrap();
        assert_eq!(e, [1, c.w[1] & SERVED[1], c.w[2] & SERVED[2], c.w[3] & SERVED[3]]);
        let b = buffer_words(0x0000_0001_0000_0010, (1, 1000, 48, 0, 0));
        assert!(run_words_of(&b).is_err(), "{b:x?}");
        assert!(run_words_of(&buffer_words(0x1000, (0, 16, 0, 0, 26))).is_err());
    }

    #[test]
    fn words_table_entries_follow_the_page_pool() {
        use bb_shader::translate::h37::{HEADER, SLOT};
        let m = plan(&[(0x4000_0000, 1_245_184 * 32, 0)], &[0x4000_0000], 1 << 19, 2048, VIEWS_MAX).unwrap();
        assert_eq!((m.words_view(), m.typed_meta_view(), m.views_total()), (m.page_table + 1, m.page_table + 2, m.page_table + 3));
        assert!(m.views_total() <= VIEWS_MAX);
        let mut table = vec![u32::MAX; m.pages() as usize];
        table[3] = m.pool_first + PAGE_SLOTS;
        let address = m.view_base + 3 * 65536 + 7 * 32;
        let s = slot_index(&m, &table, address).unwrap();
        let q = s - m.pool_first;
        assert_eq!(q, PAGE_SLOTS + 7);
        assert!(q < m.pool_slots());
        assert_eq!(HEADER + q * SLOT, 16 + (2048 + 7) * 16);
        assert!((HEADER as u64 + m.pool_slots() as u64 * SLOT as u64) < 1 << 32);
    }

    #[test]
    fn array_and_buffer_words() {
        let w = texture_words(0x10000, 0xFAC, 256, 256, 8, 1, 1, 13, 0, 1, 2, 3);
        assert_eq!(w.w[4] & 0x1FFF, 4);
        assert_eq!((w.w[4] >> 16) & 0x1FFF, 2);
        let b = buffer_words(0x0000_0001_0000_0010, (1, 1000, 48, 0, 0));
        assert_eq!((b.w[0], b.w[1] & 0xFFFF, (b.w[1] >> 16) & 0x3FFF, b.w[2]), (0x40, 1, 48, 1000));
    }

    #[test]
    fn buffer_dword3_is_the_measured_word() {
        let fields = |w: u32| ((w >> 12) & 0x7F, w & 0xFFF, (w >> 28) & 3);
        assert_eq!(fields(buffer_dword3((0, 0, 42), false).unwrap()), (20, 0x204, 1));
        assert_eq!(fields(buffer_dword3((0, 0, 12), true).unwrap()), (69, 0xfac, 1));
        assert_eq!(fields(buffer_dword3((0, 0, 34), false).unwrap()), (29, 0x22c, 1));
        assert_eq!(fields(buffer_dword3((0, 0, 26), false).unwrap()), (36, 0x3ac, 1));
        assert_eq!(buffer_dword3((0, 1, 39), false), Some(0x3101_4204));
        assert_eq!((buffer_dword3((20, 0, 0), false), buffer_dword3((20, 0, 0), true)), (Some(0x1101_4fac), Some(0x1101_4000)));
        assert_eq!(buffer_dword3((32, 2, 12), false), Some(0x1104_5fac));
        assert_eq!(buffer_dword3((0, 0, 6), false), None);
        let w = with_dword3(buffer_words(0x1_2345_6000, (0, 256, 0, 0, 42)), (0, 0, 42), false);
        assert_eq!((w.w[3], w.known[3]), (0x1101_4204, u32::MAX));
        assert_eq!(w.check(&translate::WordReads { bits: [0, 0, 0, 0xCFFF_FFFF, 0, 0, 0, 0], zero: vec![] }), Ok(()));
    }

    #[test]
    fn buffer_words_match_the_offline_device() {
        let measured: [((u64, u32, u32, u32, u32), [u32; 3]); 20] = [
            ((0, 256, 0, 1, 1), [0x23456000, 0x00000001, 0x00000400]),
            ((4, 100, 0, 1, 1), [0x23456010, 0x00000001, 0x00000190]),
            ((0, 1, 0, 1, 1), [0x23456000, 0x00000001, 0x00000004]),
            ((64, 65536, 0, 1, 1), [0x23456100, 0x00000001, 0x00040000]),
            ((0, 256, 20, 0, 0), [0x23456000, 0x00140001, 0x00000100]),
            ((2, 10, 48, 0, 0), [0x23456060, 0x00300001, 0x0000000a]),
            ((5, 7, 4, 0, 0), [0x23456014, 0x00040001, 0x00000007]),
            ((0, 3, 2048, 0, 0), [0x23456000, 0x08000001, 0x00000003]),
            ((0, 256, 0, 0, 42), [0x23456000, 0x00040001, 0x00000100]),
            ((9, 77, 0, 0, 42), [0x23456024, 0x00040001, 0x0000004d]),
            ((5, 100, 0, 0, 12), [0x23456028, 0x00080001, 0x00000064]),
            ((7, 33, 0, 0, 57), [0x2345600e, 0x00020001, 0x00000021]),
            ((3, 1000, 0, 0, 62), [0x23456003, 0x00010001, 0x000003e8]),
            ((1, 16, 0, 0, 2), [0x23456010, 0x00100001, 0x00000010]),
            ((2, 50, 0, 0, 28), [0x23456008, 0x00040001, 0x00000032]),
            ((2, 50, 0, 0, 24), [0x23456008, 0x00040001, 0x00000032]),
            ((0, 4096, 32, 2, 12), [0x23456000, 0x00200001, 0x00001000]),
            ((2, 1000, 12, 2, 41), [0x23456002, 0x000c0001, 0x000003e8]),
            ((64, 10, 32, 2, 12), [0x23456040, 0x00200001, 0x0000000a]),
            ((0, 10, 0, 2, 57), [0x23456000, 0x00020001, 0x0000000a]),
        ];
        for (view, words) in measured {
            let w = buffer_words(0x1_2345_6000, view);
            assert_eq!(&w.known[..3], &[u32::MAX, u32::MAX, u32::MAX], "{view:?}: dwords 0-2 known (cache swizzle [62] as the offline device wrote it: 0)");
            assert_eq!(&w.w[..3], &words, "{view:?}");
            assert_eq!(&w.known[3..], &[0; 5], "{view:?}: dword 3 and words 4-7 stay unknown");
        }
        let w = buffer_words(0x1_2345_6000, (2, 50, 0, 0, 26));
        assert_eq!((w.known[0], w.known[1], w.known[2]), (0, 0xC000_0000, 0));
        let w = buffer_words(0x1_2345_6000, (0, 50, 0, 0, 26));
        assert_eq!((w.known[0], w.known[1], w.known[2]), (u32::MAX, 0xC000_FFFF, 0));
        assert_eq!(buffer_words(0x1_2345_6000, (3, 10, 0, 2, 57)).known[2], 0);
        assert_eq!(buffer_words(0, (0, 0x4000_0000, 0, 1, 1)).known[2], 0);
        let reads = translate::WordReads { bits: [0, 0x3FFF_0000, 0, 0, 0, 0, 0, 0], zero: vec![(1, 0xC000_FFFF)] };
        assert_eq!(buffer_words(0x1_2345_6000, (0, 256, 0, 1, 1)).check(&reads), Ok(()));
        assert_eq!(buffer_words(0x1_2345_6000, (5, 100, 0, 0, 12)).check(&reads), Ok(()));
        let mut part = buffer_words(0x1_2345_6000, (0, 256, 20, 0, 0));
        part.known[1] = 0x3FFF_FFFF;
        assert!(part.check(&translate::WordReads { zero: vec![(1, 0xC000_FFFF)], ..Default::default() }).is_ok(), "address bit 32 is a known 1");
        part.w[1] &= !0xFFFF;
        assert!(part.check(&translate::WordReads { zero: vec![(1, 0xC000_FFFF)], ..Default::default() }).is_err(), "all known bits 0, two unknown");
    }

    #[test]
    fn typed_mirror_null_indices_and_raw_ranges() {
        let m = plan(&[(0x4000_0000, 1_245_184 * 32, 0)], &[0x4000_0000], 1 << 19, 2048, VIEWS_MAX).unwrap();
        let ix = Some((bb_shader::translate::Src::Run(0), 1));
        assert_eq!(null_index(&m, &Resource::TableBuffer { user: 0, offset: 0, index: ix }).unwrap(), m.nulls);
        assert_eq!(null_index(&m, &Resource::TableTyped { user: 0, offset: 0, index: ix }).unwrap(), m.nulls);
        assert_eq!(null_index(&m, &Resource::TableRwBuffer { user: 0, offset: 0, index: ix }).unwrap(), m.nulls + 7);
        assert_eq!(null_index(&m, &Resource::TableRwTyped { user: 0, offset: 0, index: ix, stores: 1 }).unwrap(), m.nulls + 7);
        assert_eq!(mirror_raw_range(0, 16, 64), Some((0, 4, 0)));
        assert_eq!(mirror_raw_range(6, 10, 64), Some((0, 4, 6)));
        assert_eq!(mirror_raw_range(3, 5, 64), Some((0, 2, 3)));
        assert_eq!(mirror_raw_range(20, 12, 64), Some((16, 4, 4)));
        assert_eq!(mirror_raw_range(0, 0, 64), None);
        assert_eq!(mirror_raw_range(60, 8, 64), None);
        assert_eq!(mirror_raw_range(0, 10, 10), None);

        let mut st = SyncState { slot_meta: vec![SlotMeta::default(); 4], ..Default::default() };
        write_slot_meta(&mut st, 1, 0, 0, SlotMeta { typed_srv_bad: true, typed_uav_fmt: 0, typed_uav_bad: false }, Some("bad srv".into()));
        assert_eq!(st.typed_srv_bad, 1);
        write_slot_meta(&mut st, 1, 0, 0, SlotMeta { typed_srv_bad: false, typed_uav_fmt: 57, typed_uav_bad: false }, None);
        assert_eq!(st.typed_srv_bad, 0);
        assert_eq!(st.typed_uav_formats.get(&57), Some(&1));
        write_slot_meta(&mut st, 2, 0, 0, SlotMeta { typed_srv_bad: false, typed_uav_fmt: 57, typed_uav_bad: false }, None);
        assert_eq!(st.typed_uav_formats.get(&57), Some(&2));
        write_slot_meta(&mut st, 1, 0, 0, SlotMeta::default(), None);
        assert_eq!(st.typed_uav_formats.get(&57), Some(&1));
        write_slot_meta(&mut st, 2, 0, 0, SlotMeta::default(), None);
        assert!(!st.typed_uav_formats.contains_key(&57));
    }
}
