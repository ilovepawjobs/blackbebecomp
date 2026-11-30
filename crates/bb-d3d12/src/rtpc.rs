
use std::collections::BTreeMap;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

pub const AS_ALIGN: u64 = 256;
pub const BUILD_FLAGS_PC: u32 = 0x3F;
pub const ALLOW_UPDATE: u32 = 0x1;
pub const ALLOW_COMPACTION: u32 = 0x2;
pub const PERFORM_UPDATE: u32 = 0x20;
pub const XBOX_DEHYDRATE: u32 = 0x4000_0000;
pub const GEOMETRY_FLAGS_PC: u32 = 0x3;
pub const INSTANCE_FLAGS_KEPT: u32 = 0x0F;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub title: u64,
    pub pc: u64,
    pub bytes: u64,
}

impl Window {
    pub fn pc_of(&self, va: u64, bytes: u64) -> Option<u64> {
        let off = va.checked_sub(self.title)?;
        (off.checked_add(bytes)? <= self.bytes).then_some(self.pc + off)
    }
}

pub trait TitleMemory {
    fn window(&self, va: u64) -> Option<Window>;
    fn pc(&self, va: u64, bytes: u64) -> Option<u64> {
        self.window(va)?.pc_of(va, bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bottom,
    Top,
}

pub struct PcAs {
    pub resource: ID3D12Resource,
    pub gpu_va: u64,
    pub size: u64,
    slot: Option<(usize, u64)>,
    pub kind: Kind,
    pub flags: u32,
    shape: Vec<u64>,
    updatable: bool,
    compacted: Option<(ID3D12Resource, u64)>,
    pub instances: Option<(ID3D12Resource, u32)>,
}

pub struct PostbuildWrite {
    pub from: ID3D12Resource,
    pub bytes: u64,
    pub title_dst: u64,
}

#[derive(Default)]
pub struct Outcome {
    pub writes: Vec<PostbuildWrite>,
    pub refused: Vec<String>,
    pub blas: u32,
    pub tlas: u32,
    pub updates: u32,
    pub rebuilt: u32,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Stats {
    pub builds: u64,
    pub updates: u64,
    pub rebuilt_for_update: u64,
    pub grown: u64,
    pub copies: u64,
    pub refused: u64,
    pub as_bytes: u64,
    pub pool_bytes: u64,
    pub own_bytes: u64,
    pub scratch_bytes: u64,
}

pub fn pc_build_flags(title: u32) -> u32 {
    title & BUILD_FLAGS_PC
}

pub fn pc_instance_flags(title: u8) -> u8 {
    title & INSTANCE_FLAGS_KEPT as u8
}

pub const POOLED_MAX: u64 = 4 << 20;
pub const POOL_CHUNK: u64 = 32 << 20;

pub fn grown_size(current: u64, need: u64) -> Option<u64> {
    let step = if need <= POOLED_MAX { AS_ALIGN } else { 65536 };
    (need > current).then(|| need.max(AS_ALIGN).next_multiple_of(step))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranges {
    free: Vec<(u64, u64)>,
}

impl Ranges {
    pub fn new(size: u64) -> Ranges {
        Ranges { free: vec![(0, size)] }
    }
    pub fn alloc(&mut self, len: u64) -> Option<u64> {
        let k = self.free.iter().position(|&(_, l)| l >= len)?;
        let (off, l) = self.free[k];
        if l == len {
            self.free.remove(k);
        } else {
            self.free[k] = (off + len, l - len);
        }
        Some(off)
    }
    pub fn free(&mut self, off: u64, len: u64) {
        let k = self.free.partition_point(|&(o, _)| o < off);
        self.free.insert(k, (off, len));
        if k + 1 < self.free.len() && self.free[k].0 + self.free[k].1 == self.free[k + 1].0 {
            self.free[k].1 += self.free[k + 1].1;
            self.free.remove(k + 1);
        }
        if k > 0 && self.free[k - 1].0 + self.free[k - 1].1 == self.free[k].0 {
            self.free[k - 1].1 += self.free[k].1;
            self.free.remove(k);
        }
    }
    pub fn free_bytes(&self) -> u64 {
        self.free.iter().map(|r| r.1).sum()
    }
}

struct Pool {
    buf: ID3D12Resource,
    va: u64,
    ranges: Ranges,
}

pub fn gpu_table(entries: impl Iterator<Item = (u64, u64)>) -> Vec<u32> {
    let mut v: Vec<(u64, u64)> = entries.collect();
    v.sort_unstable();
    v.iter().flat_map(|&(c, p)| [c as u32, (c >> 32) as u32, p as u32, (p >> 32) as u32]).collect()
}

pub fn vertex_bytes(format: u32) -> Option<u64> {
    Some(match format {
        6 => 12,
        16 | 10 | 13 | 11 => 8,
        34 | 37 | 35 | 24 | 28 | 31 => 4,
        49 | 51 => 2,
        _ => return None,
    })
}

fn rd32(p: usize) -> u32 {
    unsafe { (p as *const u32).read_unaligned() }
}
fn rd64(p: usize) -> u64 {
    unsafe { (p as *const u64).read_unaligned() }
}

const INSTANCE_PASS: &str = r#"
#define RS "RootConstants(num32BitConstants=8, b0), SRV(t0), SRV(t1), UAV(u0)"
cbuffer C : register(b0) { uint count; uint layout; uint first; uint wbytes; uint wbaseLo; uint wbaseHi; uint tableCount; uint pad; };
ByteAddressBuffer src : register(t0);   // title memory: one window, from its base
ByteAddressBuffer table : register(t1); // sorted (console VA, PC VA)
RWByteAddressBuffer dst : register(u0); // PC instances, then a dword per instance (1 = unknown BLAS)
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint i = id.x;
    if (i >= count) return;
    uint64_t wbase = (uint64_t(wbaseHi) << 32) | wbaseLo;
    uint at = first + i * 64;
    bool ok = true;
    if (layout == 1) {
        // ARRAY_OF_POINTERS: a title GPU address per instance, inside the same window.
        uint2 p2 = src.Load2(first + i * 8);
        uint64_t p = (uint64_t(p2.y) << 32) | p2.x;
        ok = p >= wbase && p - wbase <= uint64_t(wbytes) - 64 && (p & 15) == 0;
        at = ok ? uint(p - wbase) : 0;
    }
    uint4 t0 = src.Load4(at);
    uint4 t1 = src.Load4(at + 16);
    uint4 t2 = src.Load4(at + 32);
    uint4 last = src.Load4(at + 48);
    uint64_t blas = (uint64_t(last.w) << 32) | last.z;
    uint lo = 0, hi = tableCount;
    while (lo < hi) {
        uint mid = (lo + hi) / 2;
        uint4 e = table.Load4(mid * 16);
        uint64_t k = (uint64_t(e.y) << 32) | e.x;
        if (k < blas) lo = mid + 1; else hi = mid;
    }
    uint64_t pc = 0;
    if (lo < tableCount) {
        uint4 e = table.Load4(lo * 16);
        if (((uint64_t(e.y) << 32) | e.x) == blas) pc = (uint64_t(e.w) << 32) | e.z;
    }
    bool known = ok && pc != 0;
    if (!known) {
        // Never hit: mask 0, and the PC's own small structure in place of an address it does not have.
        uint4 d = table.Load4(tableCount * 16);
        pc = (uint64_t(d.w) << 32) | d.z;
    }
    uint o = i * 64;
    dst.Store4(o, t0);
    dst.Store4(o + 16, t1);
    dst.Store4(o + 32, t2);
    uint idmask = known ? last.x : (last.x & 0x00FFFFFF);
    uint flags = last.y & 0x0FFFFFFF;
    dst.Store4(o + 48, uint4(idmask, flags, uint(pc), uint(pc >> 32)));
    dst.Store(count * 64 + i * 4, known ? 0 : 1);
}
"#;

pub struct Builder {
    device: ID3D12Device5,
    table: BTreeMap<u64, PcAs>,
    scratch: Option<(ID3D12Resource, u64)>,
    retired: Vec<ID3D12Resource>,
    retired_ranges: Vec<(usize, u64, u64)>,
    pools: Vec<Pool>,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    lookup: Option<(ID3D12Resource, u32)>,
    lookup_dirty: bool,
    standin: Option<(ID3D12Resource, ID3D12Resource)>,
    pub stats: Stats,
}

unsafe impl Send for Builder {}

fn buffer(width: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: width, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() }
}

fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }) },
        ..Default::default()
    }
}

fn transition(r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::ManuallyDrop::new(Some(r.clone())), Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: from, StateAfter: to }),
        },
        ..Default::default()
    }
}

fn barriers(list: &ID3D12GraphicsCommandList4, b: Vec<D3D12_RESOURCE_BARRIER>) {
    unsafe { list.ResourceBarrier(&b) };
    for mut x in b {
        if x.Type == D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
            unsafe { std::mem::ManuallyDrop::drop(&mut std::mem::ManuallyDrop::take(&mut x.Anonymous.Transition).pResource) };
        }
    }
}

struct Plan {
    dest: u64,
    kind: Kind,
    flags: u32,
    update: bool,
    geoms: Vec<[u64; 7]>,
    tlas: Option<(u32, u32, Window, u64)>,
    shape: Vec<u64>,
    prebuild: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    scratch_at: u64,
    post: Vec<(u64, i32, u64)>,
}

impl Builder {
    pub fn new(device: &ID3D12Device) -> Result<Self, String> {
        let device: ID3D12Device5 = device.cast().map_err(|e| format!("no ID3D12Device5: {e}"))?;
        let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, &mut o5 as *mut _ as *mut _, std::mem::size_of_val(&o5) as u32) }.map_err(|e| format!("CheckFeatureSupport(OPTIONS5): {e}"))?;
        if o5.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
            return Err(format!("the PC device's ray tracing tier is {} (1.1 is needed for ray queries)", o5.RaytracingTier.0));
        }
        let was = crate::dxc::WAIT_FULLY.with(|w| w.replace(true));
        let dxil = crate::dxc::compile(INSTANCE_PASS, "cs_6_6");
        crate::dxc::WAIT_FULLY.with(|w| w.set(was));
        let dxil = dxil.map_err(|e| format!("the instance pass did not compile: {e}"))?;
        let (root, pso) = unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &dxil).map_err(|e| format!("CreateRootSignature: {e}"))?;
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr() as *const _, BytecodeLength: dxil.len() }, ..Default::default() };
            let pso: windows::core::Result<ID3D12PipelineState> = device.CreateComputePipelineState(&desc);
            drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
            (root, pso.map_err(|e| format!("CreateComputePipelineState: {e}"))?)
        };
        Ok(Builder { device, table: BTreeMap::new(), scratch: None, retired: Vec::new(), retired_ranges: Vec::new(), pools: Vec::new(), root, pso, lookup: None, lookup_dirty: true, standin: None, stats: Stats::default() })
    }

    pub fn lookup(&self, console_va: u64) -> Option<&PcAs> {
        self.table.get(&console_va)
    }

    pub fn pc_address(&self, console_va: u64) -> Option<u64> {
        self.table.get(&console_va).map(|a| a.gpu_va)
    }

    pub fn forget(&mut self, console_va: u64) {
        if let Some(a) = self.table.remove(&console_va) {
            self.retire_as(a);
            self.lookup_dirty = true;
        }
    }

    pub fn gpu_done(&mut self) {
        self.retired.clear();
        for (p, off, len) in std::mem::take(&mut self.retired_ranges) {
            self.pools[p].ranges.free(off, len);
        }
    }

    pub fn retired_count(&self) -> usize {
        self.retired.len() + self.retired_ranges.len()
    }

    pub fn pool_free_bytes(&self) -> u64 {
        self.pools.iter().map(|p| p.ranges.free_bytes()).sum()
    }

    fn retire_storage(&mut self, resource: ID3D12Resource, size: u64, slot: Option<(usize, u64)>) {
        self.stats.as_bytes -= size;
        match slot {
            Some((p, off)) => self.retired_ranges.push((p, off, size)),
            None => {
                self.stats.own_bytes -= size;
                self.retired.push(resource)
            }
        }
    }

    fn retire_as(&mut self, a: PcAs) {
        if let Some((r, _)) = a.instances {
            self.retired.push(r);
        }
        self.retire_storage(a.resource, a.size, a.slot);
    }

    fn pool_alloc(&mut self, len: u64) -> Result<(usize, u64), String> {
        for (k, p) in self.pools.iter_mut().enumerate() {
            if let Some(off) = p.ranges.alloc(len) {
                return Ok((k, off));
            }
        }
        let buf = self.committed(D3D12_HEAP_TYPE_DEFAULT, POOL_CHUNK, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)?;
        let va = unsafe { buf.GetGPUVirtualAddress() };
        let mut ranges = Ranges::new(POOL_CHUNK);
        let off = ranges.alloc(len).ok_or("a pooled structure larger than a pool")?;
        self.pools.push(Pool { buf, va, ranges });
        self.stats.pool_bytes += POOL_CHUNK;
        Ok((self.pools.len() - 1, off))
    }

    fn committed(&self, heap: D3D12_HEAP_TYPE, bytes: u64, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> Result<ID3D12Resource, String> {
        let mut r: Option<ID3D12Resource> = None;
        unsafe { self.device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &buffer(bytes, flags), state, None, &mut r) }.map_err(|e| format!("a {bytes}-byte buffer: {e}"))?;
        r.ok_or_else(|| "no resource".into())
    }

    fn ensure_as(&mut self, dest: u64, kind: Kind, need: u64) -> Result<(), String> {
        let have = self.table.get(&dest).map(|a| (a.size, a.kind));
        if let Some((size, k)) = have {
            if k == kind && size >= need {
                return Ok(());
            }
        }
        let size = grown_size(0, need).unwrap_or(AS_ALIGN);
        let (resource, gpu_va, slot) = if size <= POOLED_MAX {
            let (p, off) = self.pool_alloc(size)?;
            (self.pools[p].buf.clone(), self.pools[p].va + off, Some((p, off)))
        } else {
            let r = self.committed(D3D12_HEAP_TYPE_DEFAULT, size, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)?;
            self.stats.own_bytes += size;
            let va = unsafe { r.GetGPUVirtualAddress() };
            (r, va, None)
        };
        let mut instances = None;
        if let Some(old) = self.table.remove(&dest) {
            self.stats.grown += 1;
            instances = old.instances.clone();
            let PcAs { resource, size, slot, .. } = old;
            self.retire_storage(resource, size, slot);
        }
        self.stats.as_bytes += size;
        self.table.insert(dest, PcAs { resource, gpu_va, size, slot, kind, flags: 0, shape: Vec::new(), updatable: false, compacted: None, instances });
        if kind == Kind::Bottom {
            self.lookup_dirty = true;
        }
        Ok(())
    }

    fn ensure_scratch(&mut self, need: u64) -> Result<u64, String> {
        if let Some((r, size)) = &self.scratch {
            if *size >= need {
                return Ok(unsafe { r.GetGPUVirtualAddress() });
            }
        }
        let size = need.max(1 << 20).next_multiple_of(1 << 20);
        let r = self.committed(D3D12_HEAP_TYPE_DEFAULT, size, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
        let va = unsafe { r.GetGPUVirtualAddress() };
        if let Some((old, _)) = self.scratch.replace((r, size)) {
            self.retired.push(old);
        }
        self.stats.scratch_bytes = size;
        Ok(va)
    }

    fn ensure_lookup(&mut self) -> Result<(u64, u32), String> {
        if !self.lookup_dirty {
            if let Some((r, n)) = &self.lookup {
                return Ok((unsafe { r.GetGPUVirtualAddress() }, *n));
            }
        }
        let standin = self.standin.as_ref().map(|s| unsafe { s.0.GetGPUVirtualAddress() }).unwrap_or(0);
        let mut words = gpu_table(self.table.iter().filter(|(_, a)| a.kind == Kind::Bottom).map(|(c, a)| (*c, a.gpu_va)));
        let n = (words.len() / 4) as u32;
        words.extend_from_slice(&[0, 0, standin as u32, (standin >> 32) as u32]);
        let r = self.committed(D3D12_HEAP_TYPE_UPLOAD, (words.len() * 4) as u64, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        let mut p = std::ptr::null_mut();
        unsafe {
            r.Map(0, None, Some(&mut p)).map_err(|e| format!("Map: {e}"))?;
            std::ptr::copy_nonoverlapping(words.as_ptr(), p as *mut u32, words.len());
            r.Unmap(0, None);
        }
        let va = unsafe { r.GetGPUVirtualAddress() };
        if let Some((old, _)) = self.lookup.replace((r, n)) {
            self.retired.push(old);
        }
        self.lookup_dirty = false;
        Ok((va, n))
    }

    fn ensure_standin(&mut self, list: &ID3D12GraphicsCommandList4) -> Result<(), String> {
        if self.standin.is_some() {
            return Ok(());
        }
        let vb = self.committed(D3D12_HEAP_TYPE_UPLOAD, 256, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        let verts: [f32; 9] = [0.0, 0.0, 0.0, 1e-3, 0.0, 0.0, 0.0, 1e-3, 0.0];
        let mut p = std::ptr::null_mut();
        unsafe {
            vb.Map(0, None, Some(&mut p)).map_err(|e| format!("Map: {e}"))?;
            std::ptr::copy_nonoverlapping(verts.as_ptr(), p as *mut f32, 9);
            vb.Unmap(0, None);
        }
        let mut g = [0u64; 7];
        g[2] = (DXGI_FORMAT_R32G32B32_FLOAT.0 as u64) << 32;
        g[3] = 3u64 << 32;
        g[5] = unsafe { vb.GetGPUVirtualAddress() };
        g[6] = 12;
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS { Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL, Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(0), NumDescs: 1, DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY, Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: g.as_ptr() as *const _ } };
        let mut pre = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe { self.device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut pre) };
        let as_ = self.committed(D3D12_HEAP_TYPE_DEFAULT, pre.ResultDataMaxSizeInBytes.next_multiple_of(65536), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE)?;
        let scratch = self.committed(D3D12_HEAP_TYPE_DEFAULT, pre.ScratchDataSizeInBytes.max(256).next_multiple_of(65536), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)?;
        unsafe {
            let d = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC { DestAccelerationStructureData: as_.GetGPUVirtualAddress(), Inputs: inputs, SourceAccelerationStructureData: 0, ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress() };
            list.BuildRaytracingAccelerationStructure(&d, None);
        }
        self.retired.push(scratch);
        self.standin = Some((as_, vb));
        self.lookup_dirty = true;
        Ok(())
    }

    fn plan(&self, d: usize, title_post: &[(u64, u32)], mem: &dyn TitleMemory) -> Result<Plan, String> {
        let dest = rd64(d);
        let (ty, title_flags, n, layout, descs) = (rd32(d + 8), rd32(d + 12), rd32(d + 16), rd32(d + 20), rd64(d + 24));
        let source = rd64(d + 32);
        if dest == 0 || dest % AS_ALIGN != 0 {
            return Err(format!("dest {dest:#x} is not a 256-aligned address"));
        }
        if layout > 1 {
            return Err(format!("descs layout {layout}"));
        }
        let mut flags = pc_build_flags(title_flags);
        let mut update = flags & PERFORM_UPDATE != 0;
        flags &= !PERFORM_UPDATE;
        let mut geoms = Vec::new();
        let mut shape = vec![ty as u64, flags as u64, n as u64];
        let mut tlas = None;
        let kind = match ty {
            0 => {
                if n > 0 {
                    let first = if layout == 0 { 64 * n as u64 } else { 8 * n as u64 };
                    if descs % 16 != 0 {
                        return Err(format!("instance descs {descs:#x} not 16-byte aligned (PC SDK D3D12_RAYTRACING_INSTANCE_DESCS_BYTE_ALIGNMENT)"));
                    }
                    let w = mem.window(descs).ok_or_else(|| format!("instance descs {descs:#x} are not title memory the card reads"))?;
                    w.pc_of(descs, first).ok_or_else(|| format!("instance descs {descs:#x} ({first} bytes) run past their memory"))?;
                    let w = if w.bytes > u32::MAX as u64 - 64 {
                        let start = descs & !0xFF;
                        Window { title: start, pc: w.pc + (start - w.title), bytes: (w.bytes - (start - w.title)).min(u32::MAX as u64 & !0xFF) }
                    } else {
                        w
                    };
                    if descs - w.title + first > w.bytes {
                        return Err("instance descs too far into their memory".into());
                    }
                    tlas = Some((n, layout, w, descs - w.title));
                }
                Kind::Top
            }
            1 => {
                for k in 0..n as usize {
                    let g = if layout == 0 { descs as usize + 56 * k } else { rd64(descs as usize + 8 * k) as usize };
                    if g == 0 {
                        return Err(format!("geometry {k} is a null pointer"));
                    }
                    let mut w = [0u64; 7];
                    for (j, x) in w.iter_mut().enumerate() {
                        *x = rd64(g + 8 * j);
                    }
                    let gty = w[0] as u32;
                    let gflags = (w[0] >> 32) as u32 & GEOMETRY_FLAGS_PC;
                    w[0] = gty as u64 | (gflags as u64) << 32;
                    match gty {
                        0 => {
                            let (ifmt, vfmt) = (w[2] as u32, (w[2] >> 32) as u32);
                            let (ic, vc) = (w[3] as u32 as u64, w[3] >> 32);
                            let stride = w[6];
                            if w[1] != 0 {
                                w[1] = mem.pc(w[1], 48).ok_or_else(|| format!("geometry {k}: transform {:#x} is not title memory", w[1]))?;
                            }
                            let isize = match ifmt {
                                0 => 0,
                                57 => 2,
                                42 => 4,
                                f => return Err(format!("geometry {k}: index format {f}")),
                            };
                            if isize != 0 {
                                w[4] = mem.pc(w[4], ic * isize).ok_or_else(|| format!("geometry {k}: index buffer {:#x} ({ic} x {isize}) is not title memory", w[4]))?;
                            } else if ic != 0 || w[4] != 0 {
                                return Err(format!("geometry {k}: no index format but {ic} indices"));
                            }
                            let element = vertex_bytes(vfmt).ok_or_else(|| format!("geometry {k}: vertex format {vfmt} is not a ray-tracing vertex format"))?;
                            if w[1] % 16 != 0 {
                                return Err(format!("geometry {k}: transform not 16-byte aligned"));
                            }
                            if vc > 0 {
                                let bytes = stride * (vc - 1) + element;
                                w[5] = mem.pc(w[5], bytes).ok_or_else(|| format!("geometry {k}: vertex buffer {:#x} ({vc} x {stride}) is not title memory", w[5]))?;
                            }
                            shape.extend_from_slice(&[w[0], w[2], w[3], (w[1] != 0) as u64]);
                        }
                        1 => {
                            let (count, stride) = (w[1], w[3]);
                            if count > 0 {
                                w[2] = mem.pc(w[2], stride * (count - 1) + 24).ok_or_else(|| format!("geometry {k}: AABBs {:#x} are not title memory", w[2]))?;
                            }
                            shape.extend_from_slice(&[w[0], count]);
                        }
                        t => return Err(format!("geometry {k}: type {t}")),
                    }
                    geoms.push(w);
                }
                Kind::Bottom
            }
            t => return Err(format!("structure type {t}")),
        };
        if update {
            let ok = source == dest && self.table.get(&dest).is_some_and(|a| a.updatable && a.kind == kind && a.shape == shape && a.flags == flags);
            if !ok {
                update = false;
            }
        }
        let inputs = self.inputs(kind, flags, n, &geoms, 0);
        let mut prebuild = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        unsafe { self.device.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut prebuild) };
        let mut post = Vec::new();
        for &(dst, ty) in title_post {
            let bytes = match ty {
                0 | 3 => 8,
                2 => 16,
                t => return Err(format!("postbuild info type {t:#x}")),
            };
            post.push((dst, ty as i32, bytes));
        }
        Ok(Plan { dest, kind, flags, update, geoms, tlas, shape, prebuild, scratch_at: 0, post })
    }

    fn inputs(&self, kind: Kind, flags: u32, n: u32, geoms: &[[u64; 7]], instances: u64) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: if kind == Kind::Top { D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL } else { D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL },
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags as i32),
            NumDescs: n,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: if kind == Kind::Top {
                D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances }
            } else {
                D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: geoms.as_ptr() as *const _ }
            },
        }
    }

    pub unsafe fn build_batched2(&mut self, list: &ID3D12GraphicsCommandList4, n: u32, descs: *const u8, mem: &dyn TitleMemory) -> Outcome {
        let items: Vec<(usize, Vec<(u64, u32)>)> = (0..n as usize)
            .map(|k| {
                let e = descs as usize + 80 * k;
                let (np, pp) = (rd32(e + 48), rd64(e + 56) as usize);
                let post = if pp == 0 { Vec::new() } else { (0..np as usize).map(|j| (rd64(pp + 16 * j), rd32(pp + 16 * j + 8))).collect() };
                (e, post)
            })
            .collect();
        self.record(list, &items, mem)
    }

    pub unsafe fn rehydrate(&mut self, list: &ID3D12GraphicsCommandList4, n: u32, descs: *const u8, mem: &dyn TitleMemory) -> Outcome {
        let items: Vec<(usize, Vec<(u64, u32)>)> = (0..n as usize).map(|k| (descs as usize + 48 * k, Vec::new())).collect();
        self.record(list, &items, mem)
    }

    fn record(&mut self, list: &ID3D12GraphicsCommandList4, items: &[(usize, Vec<(u64, u32)>)], mem: &dyn TitleMemory) -> Outcome {
        let mut out = Outcome::default();
        let mut plans = Vec::new();
        let mut scratch_total = 0u64;
        for (d, post) in items {
            let title_update = pc_build_flags(rd32(*d + 12)) & PERFORM_UPDATE != 0;
            match self.plan(*d, post, mem) {
                Ok(mut p) => {
                    if p.update && plans.iter().any(|q: &Plan| q.dest == p.dest) {
                        p.update = false;
                    }
                    if title_update && !p.update {
                        out.rebuilt += 1;
                    }
                    let need = if p.update { p.prebuild.UpdateScratchDataSizeInBytes } else { p.prebuild.ScratchDataSizeInBytes };
                    p.scratch_at = scratch_total;
                    scratch_total += need.max(AS_ALIGN).next_multiple_of(AS_ALIGN);
                    if !p.update {
                        if let Err(e) = self.ensure_as(p.dest, p.kind, p.prebuild.ResultDataMaxSizeInBytes) {
                            out.refused.push(format!("dest {:#x}: {e}", p.dest));
                            continue;
                        }
                    }
                    plans.push(p);
                }
                Err(e) => out.refused.push(format!("dest {:#x}: {e}", rd64(*d))),
            }
        }
        self.stats.refused += out.refused.len() as u64;
        if plans.is_empty() {
            return out;
        }
        let scratch = match self.ensure_scratch(scratch_total) {
            Ok(s) => s,
            Err(e) => {
                out.refused.push(format!("scratch: {e}"));
                return out;
            }
        };
        let any_tlas = plans.iter().any(|p| p.tlas.is_some());
        if any_tlas {
            if let Err(e) = self.ensure_standin(list) {
                out.refused.push(format!("stand-in BLAS: {e}"));
                return out;
            }
        }
        let lookup = if any_tlas {
            match self.ensure_lookup() {
                Ok(l) => Some(l),
                Err(e) => {
                    out.refused.push(format!("lookup table: {e}"));
                    return out;
                }
            }
        } else {
            None
        };
        let post_count: usize = plans.iter().map(|p| p.post.len()).sum();
        let post_buf = if post_count > 0 {
            match self.committed(D3D12_HEAP_TYPE_DEFAULT, (16 * post_count as u64).next_multiple_of(256), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON) {
                Ok(r) => Some(r),
                Err(e) => {
                    out.refused.push(format!("postbuild buffer: {e}"));
                    return out;
                }
            }
        } else {
            None
        };
        let mut copies: Vec<(u64, u64, u64)> = Vec::new();
        let mut written: Vec<u64> = Vec::new();
        let mut wrote_blas = false;
        barriers(list, vec![uav_barrier()]);
        let mut post_at = 0u64;
        for p in &plans {
            let Some(a) = self.table.get(&p.dest) else { continue };
            let dest_va = a.gpu_va;
            let depends = written.contains(&dest_va) || (p.kind == Kind::Top && wrote_blas);
            let mut instances = 0u64;
            if let (Some((n, layout, w, first)), Some((table_va, table_n))) = (p.tlas, lookup) {
                let need = 64 * n as u64 + 4 * n as u64;
                let have = a.instances.as_ref().map(|(_, c)| *c).unwrap_or(0);
                if have < n {
                    let r = match self.committed(D3D12_HEAP_TYPE_DEFAULT, need.next_multiple_of(65536), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON) {
                        Ok(r) => r,
                        Err(e) => {
                            out.refused.push(format!("dest {:#x}: instance buffer: {e}", p.dest));
                            self.forget(p.dest);
                            continue;
                        }
                    };
                    let a = self.table.get_mut(&p.dest).unwrap();
                    if let Some((old, _)) = a.instances.replace((r, n)) {
                        self.retired.push(old);
                    }
                }
                let a = &self.table[&p.dest];
                let ib = a.instances.as_ref().unwrap().0.clone();
                let consts: [u32; 8] = [n, layout, first as u32, w.bytes as u32, w.title as u32, (w.title >> 32) as u32, table_n, 0];
                unsafe {
                    list.SetComputeRootSignature(&self.root);
                    list.SetPipelineState(&self.pso);
                    list.SetComputeRoot32BitConstants(0, 8, consts.as_ptr() as *const _, 0);
                    list.SetComputeRootShaderResourceView(1, w.pc);
                    list.SetComputeRootShaderResourceView(2, table_va);
                    list.SetComputeRootUnorderedAccessView(3, ib.GetGPUVirtualAddress());
                    list.Dispatch(n.div_ceil(64), 1, 1);
                    instances = ib.GetGPUVirtualAddress();
                }
                barriers(list, vec![uav_barrier(), transition(&ib, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
                written.clear();
                wrote_blas = false;
            } else if depends {
                barriers(list, vec![uav_barrier()]);
                written.clear();
                wrote_blas = false;
            }
            let n = if p.kind == Kind::Top { p.tlas.map(|t| t.0).unwrap_or(0) } else { p.geoms.len() as u32 };
            let flags = p.flags | if p.update { PERFORM_UPDATE } else { 0 };
            let inputs = self.inputs(p.kind, flags, n, &p.geoms, instances);
            let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC { DestAccelerationStructureData: dest_va, Inputs: inputs, SourceAccelerationStructureData: if p.update { dest_va } else { 0 }, ScratchAccelerationStructureData: scratch + p.scratch_at };
            let pb: Vec<D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC> = p
                .post
                .iter()
                .enumerate()
                .map(|(j, &(_, ty, _))| {
                    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC { DestBuffer: unsafe { post_buf.as_ref().unwrap().GetGPUVirtualAddress() } + post_at + 16 * j as u64, InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_TYPE(ty) }
                })
                .collect();
            unsafe { list.BuildRaytracingAccelerationStructure(&desc, if pb.is_empty() { None } else { Some(&pb) }) };
            crate::sched::piece_other(windows::core::Interface::as_raw(list) as usize, "PC acceleration-structure build (geometries or instances)", n as u64);
            for (j, &(dst, _, bytes)) in p.post.iter().enumerate() {
                copies.push((post_at + 16 * j as u64, bytes, dst));
            }
            let compact_at = p.post.iter().position(|x| x.1 == 0).map(|j| post_at + 16 * j as u64);
            post_at += 16 * p.post.len() as u64;
            if p.kind == Kind::Top && p.tlas.is_some() {
                let ib = self.table[&p.dest].instances.as_ref().unwrap().0.clone();
                barriers(list, vec![transition(&ib, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            }
            if p.kind == Kind::Top {
                out.tlas += 1;
            } else {
                out.blas += 1;
                wrote_blas = true;
            }
            if p.update {
                out.updates += 1;
                self.stats.updates += 1;
            } else {
                self.stats.builds += 1;
            }
            written.push(dest_va);
            let a = self.table.get_mut(&p.dest).unwrap();
            a.flags = p.flags;
            a.shape = p.shape.clone();
            a.updatable = p.flags & ALLOW_UPDATE != 0;
            a.compacted = compact_at.map(|o| (post_buf.clone().unwrap(), o));
        }
        self.stats.rebuilt_for_update += out.rebuilt as u64;
        barriers(list, vec![uav_barrier()]);
        if let Some(pbuf) = post_buf {
            barriers(list, vec![transition(&pbuf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let mut compacted_rb: Vec<(u64, ID3D12Resource)> = Vec::new();
            for &(at, bytes, dst) in &copies {
                let rb = match self.committed(D3D12_HEAP_TYPE_READBACK, 256, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST) {
                    Ok(r) => r,
                    Err(e) => {
                        out.refused.push(format!("read-back buffer: {e}"));
                        continue;
                    }
                };
                unsafe { list.CopyBufferRegion(&rb, 0, &pbuf, at, bytes) };
                compacted_rb.push((at, rb.clone()));
                out.writes.push(PostbuildWrite { from: rb, bytes, title_dst: dst });
            }
            for a in self.table.values_mut() {
                if let Some((buf, at)) = &a.compacted {
                    if buf.as_raw() == pbuf.as_raw() {
                        let at = *at;
                        a.compacted = compacted_rb.iter().find(|(o, _)| *o == at).map(|(_, rb)| (rb.clone(), 0));
                    }
                }
            }
            barriers(list, vec![transition(&pbuf, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            self.retired.push(pbuf);
        }
        out
    }

    pub fn copy(&mut self, list: &ID3D12GraphicsCommandList4, dst: u64, src: u64, mode: u32) -> Result<(), String> {
        if mode > 1 {
            return Err(format!("copy mode {mode:#x}"));
        }
        if dst == 0 || dst % AS_ALIGN != 0 {
            return Err(format!("copy dest {dst:#x} is not a 256-aligned address"));
        }
        let s = self.table.get(&src).ok_or_else(|| format!("copy source {src:#x} has no PC structure"))?;
        let compact = mode == 1 && s.flags & ALLOW_COMPACTION != 0;
        let mut need = s.size;
        if compact {
            if let Some((rb, at)) = &s.compacted {
                let mut p = std::ptr::null_mut();
                unsafe {
                    if rb.Map(0, Some(&D3D12_RANGE { Begin: *at as usize, End: *at as usize + 8 }), Some(&mut p)).is_ok() {
                        let v = ((p as *const u8).add(*at as usize) as *const u64).read_unaligned();
                        rb.Unmap(0, Some(&D3D12_RANGE::default()));
                        if v > 0 && v <= s.size {
                            need = v;
                        }
                    }
                }
            }
        }
        let (kind, flags, shape, src_va) = (s.kind, s.flags, s.shape.clone(), s.gpu_va);
        if dst == src {
            return Ok(());
        }
        if self.table.get(&dst).is_some_and(|a| a.size < need || a.kind != kind) {
            let old = self.table.remove(&dst).unwrap();
            self.retire_as(old);
        }
        self.ensure_as(dst, kind, need)?;
        let d = self.table.get_mut(&dst).unwrap();
        d.flags = flags;
        d.shape = shape;
        d.updatable = false;
        d.compacted = None;
        let dst_va = d.gpu_va;
        barriers(list, vec![uav_barrier()]);
        unsafe { list.CopyRaytracingAccelerationStructure(dst_va, src_va, if compact { D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT } else { D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_CLONE }) };
        barriers(list, vec![uav_barrier()]);
        self.stats.copies += 1;
        Ok(())
    }
}

pub fn apply_write(w: &PostbuildWrite, cpu: impl Fn(u64) -> Option<*mut u8>) -> Result<(), String> {
    let dst = cpu(w.title_dst).ok_or_else(|| format!("{:#x} is not title memory", w.title_dst))?;
    let mut p = std::ptr::null_mut();
    unsafe {
        w.from.Map(0, Some(&D3D12_RANGE { Begin: 0, End: w.bytes as usize }), Some(&mut p)).map_err(|e| format!("Map: {e}"))?;
        std::ptr::copy_nonoverlapping(p as *const u8, dst, w.bytes as usize);
        w.from.Unmap(0, Some(&D3D12_RANGE::default()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_flags_lose_dehydrate_and_every_non_pc_bit() {
        assert_eq!(pc_build_flags(XBOX_DEHYDRATE | 0x4 | 0x2), 0x6);
        assert_eq!(pc_build_flags(0xFFFF_FFFF), 0x3F);
        assert_eq!(pc_build_flags(0x40 | 0x80 | 0x20), 0x20, "PC OMM bits 0x40/0x80 are not the title's");
        assert_eq!(pc_build_flags(0), 0);
    }

    #[test]
    fn instance_flags_keep_only_the_four_pc_flags() {
        assert_eq!(pc_instance_flags(0xC0 | 0x4), 0x4, "TAPU16 dropped");
        assert_eq!(pc_instance_flags(0x40 | 0x1), 0x1, "TAPU4 dropped");
        assert_eq!(pc_instance_flags(0x30 | 0x8), 0x8, "the PC's OMM bits are not passed");
        assert_eq!(pc_instance_flags(0xFF), 0x0F);
    }

    #[test]
    fn sizes_grow_only_up_in_256_byte_or_64k_steps() {
        assert_eq!(grown_size(0, 1), Some(256));
        assert_eq!(grown_size(0, 1152), Some(1280));
        assert_eq!(grown_size(1280, 1280), None);
        assert_eq!(grown_size(1280, 1281), Some(1536));
        assert_eq!(grown_size(0, POOLED_MAX), Some(POOLED_MAX));
        assert_eq!(grown_size(0, POOLED_MAX + 1), Some(POOLED_MAX + 65536));
        assert_eq!(grown_size(1 << 20, 4096), None);
    }

    #[test]
    fn pool_ranges_are_first_fit_and_merge_when_freed() {
        let mut r = Ranges::new(4096);
        assert_eq!((r.alloc(1024), r.alloc(1024), r.alloc(1024)), (Some(0), Some(1024), Some(2048)));
        assert_eq!(r.alloc(2048), None, "only 1024 left");
        r.free(1024, 1024);
        assert_eq!(r.alloc(512), Some(1024), "first fit");
        r.free(0, 1024);
        r.free(1024, 512);
        r.free(2048, 1024);
        assert_eq!(r, Ranges::new(4096), "everything merged back into one range");
        assert_eq!(r.free_bytes(), 4096);
    }

    #[test]
    fn the_gpu_table_is_sorted_by_console_address_in_four_dwords() {
        let t = gpu_table([(0x2_0000_0300u64, 0xAAAA_0000_1000u64), (0x1_0000_0100, 0xBBBB_0000_2000)].into_iter());
        assert_eq!(t, vec![0x100, 1, 0x2000, 0xBBBB, 0x300, 2, 0x1000, 0xAAAA]);
    }

    #[test]
    fn windows_translate_only_whole_ranges() {
        let w = Window { title: 0x1000, pc: 0x9000_0000, bytes: 0x100 };
        assert_eq!(w.pc_of(0x1000, 0x100), Some(0x9000_0000));
        assert_eq!(w.pc_of(0x10F0, 0x10), Some(0x9000_00F0));
        assert_eq!(w.pc_of(0x10F0, 0x11), None);
        assert_eq!(w.pc_of(0xFFF, 1), None);
    }
}
