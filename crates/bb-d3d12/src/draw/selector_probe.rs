use super::*;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CaptureShader {
    Gather,
    P000,
}

impl CaptureShader {
    fn from_env(value: Option<&std::ffi::OsStr>) -> Option<Self> {
        match value.and_then(std::ffi::OsStr::to_str) {
            Some("1") => Some(Self::Gather),
            Some("718131847762d3ab") => Some(Self::P000),
            _ => None,
        }
    }

    fn key(self) -> (usize, u64) {
        match self {
            Self::Gather => (4608, 0x006bb1ae6bd7a1ef),
            Self::P000 => (5568, 0x718131847762d3ab),
        }
    }

    fn matches(self, isa: &[u8]) -> bool {
        let (len, hash) = self.key();
        isa.len() == len && code_hash(isa) == hash
    }
}
const PACKET: [u32; 7] = [0x4005cf00, 0x6c090102, 0, 0x10040, 1, 0x402c0347, 0x90];
const MAX_PROBES: u32 = 8;
const MAX_GROUPS: u32 = 1024;
const MAX_UPLOAD: u64 = 16 << 20;
const ROW_BYTES: u64 = 24;
const ROW_TAG: u32 = 0x4753_5030;
const HLSL: &str = r#"
cbuffer Probe : register(b0) { uint groups, slots, headerBytes, recordsBytes, headerRem, recordsRem; };
[numthreads(64, 1, 1)]
void main(uint x : SV_DispatchThreadID) {
    if (x >= groups) return;
    ByteAddressBuffer header = ResourceDescriptorHeap[0];
    ByteAddressBuffer records = ResourceDescriptorHeap[1];
    RWByteAddressBuffer output = ResourceDescriptorHeap[2];
    uint h = headerBytes >= 4 ? header.Load(headerRem) : 0u;
    uint at = (h & ~3u) + x * 24u;
    bool valid = headerBytes >= 4 && at <= recordsBytes && recordsBytes - at >= 4;
    uint raw = valid ? records.Load(min(at, 0xFFFFFFE0u) + recordsRem) : 0u;
    uint slot = raw & 0xFFFFFFu;
    uint status = headerBytes < 4 ? 1u : !valid ? 2u : slot >= slots ? 3u : 0u;
    output.Store4(x * 24u, uint4(h, at, raw, slot));
    output.Store2(x * 24u + 16u, uint2(status, 0x47535030u));
}
"#;

fn selected_shader() -> Option<CaptureShader> {
    static SHADER: OnceLock<Option<CaptureShader>> = OnceLock::new();
    *SHADER.get_or_init(|| CaptureShader::from_env(std::env::var_os("BLACKBEBE_CAPTURE_GATHER_SELECTOR").as_deref()))
}

pub(crate) fn start_if_enabled() {
    if selected_shader().is_some() {
        let _ = pipeline();
    }
}

pub(super) struct Prepared {
    shader: CaptureShader,
    pipeline: &'static Pipeline,
}

pub(super) fn prepare(pso: usize) -> Option<Prepared> {
    let shader = selected_shader()?;
    let (_, hash) = shader.key();
    let s = unsafe { crate::pso::state(pso as *const Header) };
    if !s.compute || !s.shaders.iter().any(|(name, isa)| *name == "cs" && shader.matches(isa)) { return None; }
    if !s.meta.iter().any(|(name, bytes)| *name == "packet" && packet_matches(bytes)) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            crate::warn(format_args!("gather selector capture found shader {hash:016x}, but its compute packet differs"));
        }
        return None;
    }
    let ready = pipeline();
    static SEEN: AtomicBool = AtomicBool::new(false);
    if !SEEN.swap(true, Ordering::Relaxed) {
        crate::warn(format_args!("gather selector capture found shader {hash:016x}; private pipeline ready={}", ready.is_some()));
    }
    ready.map(|pipeline| Prepared { shader, pipeline })
}

fn packet_matches(bytes: &[u8]) -> bool {
    bytes.len() == std::mem::size_of_val(&PACKET)
        && bytes.chunks_exact(4).zip(PACKET).all(|(b, n)| b == n.to_le_bytes())
}

fn root_matches(blob: &[u8]) -> bool {
    let get = |o: usize| Some(u32::from_le_bytes(blob.get(o..o.checked_add(4)?)?.try_into().ok()?));
    if blob.get(..4) != Some(b"DXBC") || get(28) != Some(1) { return false; }
    let Some(at) = get(32).map(|a| a as usize) else { return false };
    if blob.get(at..at + 4) != Some(b"RTS0") { return false; }
    let get = |o| get(at + 8 + o);
    if [get(0), get(4), get(8), get(20)] != [Some(2), Some(2), Some(24), Some(0x400)] {
        return false;
    }
    if [get(24), get(28), get(36), get(40)] != [Some(0), Some(0), Some(1), Some(0)] {
        return false;
    }
    let (Some(table), Some(constants)) = (get(32).map(|x| x as usize), get(44).map(|x| x as usize)) else { return false };
    if get(table) != Some(5) || [get(constants), get(constants + 4), get(constants + 8)] != [Some(501), Some(0), Some(2)] {
        return false;
    }
    let Some(ranges) = get(table + 4).map(|x| x as usize) else { return false };
    [16, 77, 78, 9, 8].into_iter().enumerate().all(|(i, register)| {
        let o = ranges + 24 * i;
        [get(o), get(o + 4), get(o + 8), get(o + 12), get(o + 20)]
            == [Some(u32::from(i >= 3)), Some(1), Some(register), Some(1), Some(u32::MAX)]
    })
}

struct Input {
    res: ID3D12Resource,
    offset: u64,
    elements: u32,
    len: u32,
    rem: u32,
    va: u64,
    source_slot: u64,
    source_len: u64,
    owner: Option<usize>,
}

impl Input {
    fn record(slot: u64) -> Result<(u64, u64), String> {
        use crate::descriptors::*;
        let heaps = crate::heap::HEAPS.lock().unwrap();
        if !heaps.iter().any(|&(base, bytes, ty)| ty == 0 && slot >= base && (slot - base) % 32 == 0 && (slot - base).saturating_add(32) <= bytes as u64) {
            return Err("selector input descriptor heap is no longer live".into());
        }
        let (kind, id) = unsafe { read_record(slot) }.ok_or("unknown selector input descriptor")?;
        match kind {
            KIND_CBV => cbv(id).map(|(va, size)| (va, size as u64)),
            KIND_SRV => buffer_view(id),
            _ => None,
        }.ok_or_else(|| "selector input is not a recorded CBV or buffer SRV".into())
    }

    fn new(dev: &ID3D12Device, slot: u64, header: bool) -> Result<Self, String> {
        let (va, bytes) = Self::record(slot)?;
        if va % 4 != 0 || bytes % 4 != 0 || bytes < 4 || va.checked_add(bytes).is_none() {
            return Err("unverified selector input alignment or extent".into());
        }
        if let Some((id, start, width, res)) = crate::resource::selector_gpu_source(va, bytes)? {
            let native = unsafe { res.GetDesc() };
            if native.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER || native.Width < width || native.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 != 0 {
                return Err("selector GPU input does not support a raw host read".into());
            }
            let at = va - start;
            let (offset, elements, rem) = view_range_at(at, bytes, width, translate::view_offsets_on())?;
            if offset / 4 + elements as u64 > RAW_SRV_END_MAX { return Err("selector GPU view exceeds host raw limit".into()); }
            return Ok(Self { res, offset, elements, len: u32::try_from(bytes).map_err(|e| e.to_string())?, rem, va, source_slot: slot, source_len: bytes, owner: Some(id) });
        }
        let copy = if header { 4 } else { bytes };
        if copy > MAX_UPLOAD { return Err("CPU selector input exceeds capture budget".into()); }
        let res = buffer(dev, D3D12_HEAP_TYPE_UPLOAD, copy, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE)?;
        let input = Self { res, offset: 0, elements: (copy / 4) as u32, len: copy as u32, rem: 0, va, source_slot: slot, source_len: bytes, owner: None };
        input.snapshot()?;
        Ok(input)
    }

    fn snapshot(&self) -> Result<(), String> {
        let mut to: *mut std::ffi::c_void = std::ptr::null_mut();
        unsafe { self.res.Map(0, Some(&D3D12_RANGE::default()), Some(&mut to)) }.map_err(|e| e.to_string())?;
        let result = (|| {
            if to.is_null() { return Err("selector upload did not map"); }
            let mut done = 0u64;
            while done < self.len as u64 {
                let src = self.va + done;
                let n = (self.len as u64 - done).min(crate::gpupages::PAGE - src % crate::gpupages::PAGE);
                let cpu = crate::gpupages::translate(src).filter(|&p| p + n <= crate::gpupages::readable_until(p, n))
                    .ok_or("selector CPU page is unavailable")?;
                unsafe { std::ptr::copy_nonoverlapping(cpu as *const u8, to.cast::<u8>().add(done as usize), n as usize) };
                done += n;
            }
            Ok(())
        })();
        unsafe { self.res.Unmap(0, None) };
        result.map_err(str::to_string)
    }

    fn refresh(&self) -> Result<(), String> {
        if Self::record(self.source_slot)? != (self.va, self.source_len) {
            return Err("selector input descriptor was changed before submission".into());
        }
        match (self.owner, crate::resource::selector_gpu_source(self.va, self.source_len)?) {
            (Some(expected), Some((actual, _, _, res))) if expected == actual && self.res.as_raw() == res.as_raw() => Ok(()),
            (None, None) => {
                if std::env::var_os("BLACKBEBE_REFRESH").is_some() { self.snapshot()?; }
                Ok(())
            }
            _ => Err("selector input ownership changed before submission".into()),
        }
    }
}

fn buffer(dev: &ID3D12Device, ty: D3D12_HEAP_TYPE, len: u64, state: D3D12_RESOURCE_STATES, flags: D3D12_RESOURCE_FLAGS) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: ty, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: len, Height: 1, DepthOrArraySize: 1, MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default()
    };
    let mut res = None;
    unsafe { dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut res) }.map_err(|e| e.to_string())?;
    res.ok_or_else(|| "selector capture allocation returned no resource".into())
}

pub(super) type Pipeline = (ID3D12RootSignature, ID3D12PipelineState);

fn pipeline() -> Option<&'static Pipeline> {
    static PIPE: OnceLock<Result<Pipeline, String>> = OnceLock::new();
    static STARTED: AtomicBool = AtomicBool::new(false);
    if let Some(result) = PIPE.get() { return result.as_ref().ok(); }
    let dev = crate::device::device().map(|d| unsafe { crate::device::state(d).pc.clone() })?;
    if claim_once(&STARTED) {
        if let Err(e) = std::thread::Builder::new().name("gather selector capture".into()).spawn(move || {
            crate::dxc::WAIT_FULLY.with(|w| w.set(true));
            let result = create_pipeline(&dev, HLSL);
            match &result {
                Ok(_) => crate::warn(format_args!("gather selector capture private pipeline ready")),
                Err(e) => crate::warn(format_args!("gather selector capture pipeline refused: {e}")),
            }
            let _ = PIPE.set(result);
        }) {
            crate::warn(format_args!("gather selector capture worker could not start: {e}"));
        }
    }
    None
}

fn create_pipeline(dev: &ID3D12Device, hlsl: &str) -> Result<Pipeline, String> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    unsafe { dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&mut options as *mut D3D12_FEATURE_DATA_D3D12_OPTIONS).cast(), std::mem::size_of_val(&options) as u32) }.map_err(|e| e.to_string())?;
    if options.ResourceBindingTier.0 < D3D12_RESOURCE_BINDING_TIER_3.0 { return Err("selector probe requires tier 3 direct descriptor indexing".into()); }
    let param = D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 6 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: 1, pParameters: &param, NumStaticSamplers: 0, pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    let mut blob = None;
    unsafe { D3D12SerializeVersionedRootSignature(&desc, &mut blob, None) }.map_err(|e| e.to_string())?;
    let blob = blob.ok_or("selector root signature was not serialized")?;
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
    let root: ID3D12RootSignature = unsafe { dev.CreateRootSignature(0, bytes) }.map_err(|e| e.to_string())?;
    let dxil = crate::dxc::compile(hlsl, "cs_6_6")?;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: dxil.as_ptr().cast(), BytecodeLength: dxil.len() }, ..Default::default()
    };
    let pso = unsafe { dev.CreateComputePipelineState(&desc) }.map_err(|e| e.to_string());
    drop(std::mem::ManuallyDrop::into_inner(desc.pRootSignature));
    Ok((root, pso?))
}

fn transition(list: &ID3D12GraphicsCommandList, res: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) {
    unsafe { list.ResourceBarrier(&[crate::present::barrier(res, before, after)]); }
}

struct Native {
    list: ID3D12CommandList,
    allocator: ID3D12CommandAllocator,
    heap: ID3D12DescriptorHeap,
    scratch: ID3D12Resource,
    readback: ID3D12Resource,
}

fn native(dev: &ID3D12Device, pipeline: &Pipeline, ty: D3D12_COMMAND_LIST_TYPE, inputs: &[Input; 2], count: u32, heap_slots: u32) -> Result<Native, String> {
    let scratch = buffer(dev, D3D12_HEAP_TYPE_DEFAULT, ROW_BYTES * u64::from(count), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?;
    let readback = buffer(dev, D3D12_HEAP_TYPE_READBACK, ROW_BYTES * u64::from(count), D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE)?;
    let heap: ID3D12DescriptorHeap = unsafe { dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 3, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0,
    }) }.map_err(|e| e.to_string())?;
    let (root, pso) = pipeline;
    let allocator: ID3D12CommandAllocator = unsafe { dev.CreateCommandAllocator(ty) }.map_err(|e| e.to_string())?;
    let list: ID3D12GraphicsCommandList = unsafe { dev.CreateCommandList(0, ty, &allocator, pso) }.map_err(|e| e.to_string())?;
    unsafe {
        let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let inc = dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        for (i, input) in inputs.iter().enumerate() {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_SRV_DIMENSION_BUFFER, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: input.offset / 4, NumElements: input.elements, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } },
            };
            dev.CreateShaderResourceView(&input.res, Some(&desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i * inc });
        }
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { NumElements: count * (ROW_BYTES / 4) as u32, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() } },
        };
        dev.CreateUnorderedAccessView(&scratch, None, Some(&desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + 2 * inc });
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(root);
        let params = [count, heap_slots, inputs[0].len, inputs[1].len, inputs[0].rem, inputs[1].rem];
        list.SetComputeRoot32BitConstants(0, params.len() as u32, params.as_ptr().cast(), 0);
        list.Dispatch(count.div_ceil(64), 1, 1);
        transition(&list, &scratch, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE);
        list.CopyBufferRegion(&readback, 0, &scratch, 0, ROW_BYTES * u64::from(count));
        list.Close().map_err(|e| e.to_string())?;
    }
    Ok(Native { list: list.cast().map_err(|e| e.to_string())?, allocator, heap, scratch, readback })
}

pub struct Probe {
    id: u32,
    shader: CaptureShader,
    guest: usize,
    groups: [u32; 3],
    user: [u32; 4],
    table: u64,
    heap_base: u64,
    heap_slots: u32,
    count: u32,
    inputs: [Input; 2],
    list: ID3D12CommandList,
    _allocator: ID3D12CommandAllocator,
    _heap: ID3D12DescriptorHeap,
    _scratch: ID3D12Resource,
    readback: ID3D12Resource,
    claimed: AtomicBool,
}

impl Probe {
    fn build(id: u32, guest: usize, shape: [u32; 3], d: &DrawState, user: &[u32], list_type: u32, selected: Prepared) -> Result<Self, String> {
        let groups = shape[0];
        let count = groups.min(MAX_GROUPS);
        let user: [u32; 4] = user.try_into().map_err(|_| "selector requires four compute user dwords")?;
        let rs = unsafe { crate::rootsig::state(d.root_signature as *const Header) };
        if !root_matches(&rs.blob) || layout_of(rs).heaps != (Some(3), None) { return Err("selector root signature shape differs".into()); }
        let table = match d.root.first() { Some(RootArg::Table(t)) => *t, _ => return Err("selector root table is unset".into()) };
        let heap_base = d.view_heap;
        if heap_base == 0 || u64::from(user[3]) != heap_base { return Err("selector requires a 32-bit view heap base".into()); }
        let heap_slots = {
            let heaps = crate::heap::HEAPS.lock().unwrap();
            let visible = crate::heap::SHADER_VISIBLE.lock().unwrap();
            let (_, bytes, _) = heaps.iter().find(|&&(base, _, ty)| ty == 0 && base == heap_base && visible.contains(&base)).ok_or("selector view heap is unknown")?;
            u32::try_from(*bytes / 32).map_err(|e| e.to_string())?
        };
        let header_slot = table.checked_add(32).ok_or("selector CBV address overflow")?;
        let record_slot = user[2].wrapping_mul(32) / 32;
        if record_slot >= heap_slots || header_slot < heap_base || (header_slot - heap_base) % 32 != 0 || (header_slot - heap_base) / 32 >= u64::from(heap_slots) {
            return Err("selector input descriptor lies outside the bound view heap".into());
        }
        let d = crate::device::device().ok_or("selector capture has no device")?;
        let dev = unsafe { &crate::device::state(d).pc };
        let inputs = [Input::new(dev, header_slot, true)?, Input::new(dev, heap_base + 32 * u64::from(record_slot), false)?];
        let Native { list, allocator, heap, scratch, readback } = native(dev, selected.pipeline, crate::queue::pc_type(list_type), &inputs, count, heap_slots)?;
        Ok(Self { id, shader: selected.shader, guest, groups: shape, user, table, heap_base, heap_slots, count, inputs, list, _allocator: allocator, _heap: heap, _scratch: scratch, readback, claimed: AtomicBool::new(false) })
    }

    pub(crate) fn claim(&self) -> Option<ID3D12CommandList> {
        if !claim_once(&self.claimed) { return None; }
        if let Err(why) = self.inputs.iter().try_for_each(Input::refresh) {
            crate::warn(format_args!("gather selector capture {} not submitted: {why}", self.id));
            return None;
        }
        Some(self.list.clone())
    }

    pub(crate) fn complete_async(self: Arc<Self>, queue: usize, fence: u64) {
        let id = self.id;
        if let Err(e) = std::thread::Builder::new().name("gather selector readback".into()).spawn(move || self.complete(queue, fence)) {
            crate::warn(format_args!("gather selector capture {id} could not start readback: {e}"));
        }
    }

    fn complete(&self, queue: usize, fence: u64) {
        let id = self.id;
        let Ok(rows) = read_rows(&self.readback, self.count) else {
            crate::warn(format_args!("gather selector capture {id} could not map completed results"));
            return;
        };
        if !valid_rows(&rows, self.inputs[0].len, self.inputs[1].len, self.heap_slots) {
            crate::warn(format_args!("gather selector capture {id} invalid completed records"));
            return;
        }
        let (_, hash) = self.shader.key();
        let path = crash_dir().join(format!("gather-selector-{}-{id}.tsv", std::process::id()));
        let mut slots: Vec<_> = rows.iter().filter(|r| r[4] == 0).map(|r| r[3]).collect();
        slots.sort_unstable();
        slots.dedup();
        let complete = self.count == self.groups[0] && rows.iter().all(|r| r[4] == 0);
        let result = (|| -> std::io::Result<()> {
            let mut f = std::io::BufWriter::new(std::fs::File::create(&path)?);
            writeln!(f, "shader={hash:016x}\tguest={:#x}\tqueue={queue:#x}\tfence={fence:#x}\tgroups={:?}\tsampled={}\tcomplete={}\troot={:08x?}\ttable={:#x}\theap={:#x}\theap_slots={}\theader={:#x}:{}:{}\trecords={:#x}:{}:{}", self.guest, self.groups, self.count, complete, self.user, self.table, self.heap_base, self.heap_slots, self.inputs[0].va, self.inputs[0].len, if self.inputs[0].owner.is_some() {"GPU"} else {"CPU"}, self.inputs[1].va, self.inputs[1].len, if self.inputs[1].owner.is_some() {"GPU"} else {"CPU"})?;
            writeln!(f, "group_x\theader\trecord_byte\tselector_raw\tguest_slot\tstatus")?;
            for (i, row) in rows.iter().enumerate() {
                writeln!(f, "{i}\t{:08x}\t{:08x}\t{:08x}\t{}\t{}", row[0], row[1], row[2], row[3], row[4])?;
            }
            f.flush()
        })();
        match result {
            Ok(()) => crate::warn(format_args!("gather selector capture {id}: {}/{} X groups, {} distinct in-heap slots, complete={complete}; {}", self.count, self.groups[0], slots.len(), path.display())),
            Err(e) => crate::warn(format_args!("gather selector capture {id} could not write results: {e}")),
        }
    }
}

fn read_rows(readback: &ID3D12Resource, count: u32) -> Result<Vec<[u32; 6]>, String> {
    let size = (ROW_BYTES * u64::from(count)) as usize;
    let mut ptr = std::ptr::null_mut();
    unsafe { readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: size }), Some(&mut ptr)) }.map_err(|e| e.to_string())?;
    if ptr.is_null() { return Err("selector readback did not map".into()); }
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size) };
    let rows = bytes.chunks_exact(ROW_BYTES as usize).map(|b| {
        let w = |k| u32::from_le_bytes(b[k..k + 4].try_into().unwrap());
        [w(0), w(4), w(8), w(12), w(16), w(20)]
    }).collect();
    unsafe { readback.Unmap(0, Some(&D3D12_RANGE::default())) };
    Ok(rows)
}

fn claim_once(claimed: &AtomicBool) -> bool {
    !claimed.swap(true, Ordering::AcqRel)
}

fn valid_rows(rows: &[[u32; 6]], header_bytes: u32, record_bytes: u32, slots: u32) -> bool {
    let Some(first) = rows.first() else { return false };
    rows.iter().enumerate().all(|(x, &[header, at, raw, slot, status, tag])| {
        let readable = at <= record_bytes && record_bytes.wrapping_sub(at) >= 4;
        let expected = if header_bytes < 4 { 1 } else if !readable { 2 } else if slot >= slots { 3 } else { 0 };
        tag == ROW_TAG && header == first[0] && at == (header & !3).wrapping_add((x as u32).wrapping_mul(24))
            && slot == raw & 0x00ff_ffff && status == expected && (status != 1 && status != 2 || raw == 0)
    })
}

pub(super) fn record(list: *mut Header, d: &DrawState, user: &[u32], how: &DispatchHow, selected: Prepared) {
    static IDS: AtomicU32 = AtomicU32::new(0);
    static WARNED: AtomicBool = AtomicBool::new(false);
    if IDS.load(Ordering::Relaxed) >= MAX_PROBES { return; }
    let s = unsafe { crate::list::state(list) };
    let DispatchHow::Direct(x, y, z) = *how else {
        if !WARNED.swap(true, Ordering::Relaxed) { crate::warn(format_args!("gather selector capture does not sample GPU indirect commands")); }
        return;
    };
    if x == 0 || y == 0 || z == 0 {
        static EMPTY: AtomicBool = AtomicBool::new(false);
        if !EMPTY.swap(true, Ordering::Relaxed) {
            crate::warn(format_args!("gather selector capture skipped empty dispatch ({x}, {y}, {z})"));
        }
        return;
    }
    if s.rec.lock().unwrap().console_allocator == 0 {
        static PRIVATE: AtomicBool = AtomicBool::new(false);
        if !PRIVATE.swap(true, Ordering::Relaxed) {
            crate::warn(format_args!("gather selector capture skipped a host-only command recording"));
        }
        return;
    }
    let Ok(id) = IDS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |i| (i < MAX_PROBES).then_some(i + 1)) else { return };
    match Probe::build(id, list as usize, [x, y, z], d, user, s.desc.list_type, selected) {
        Ok(p) => crate::list::insert_selector_probe(s, Arc::new(p)),
        Err(why) => crate::warn(format_args!("gather selector capture {id} not recorded: {why}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_row_validation_preserves_wrap_mask_and_distinct_oob() {
        let rows = [[0xffff_fff3, 0xffff_fff0, 0, 0, 2, ROW_TAG], [0xffff_fff3, 8, 0xff00_0000, 0, 0, ROW_TAG],
                    [0xffff_fff3, 32, 0x12ff_ffff, 0xff_ffff, 3, ROW_TAG]];
        assert!(valid_rows(&rows, 4, 36, 100));
        assert!(!valid_rows(&rows, 4, 36, 0));
        assert!(!valid_rows(&rows, 4, 34, 100));
        assert!(!valid_rows(&rows, 3, 36, 100));
        let mut wrong = rows;
        wrong[1][1] += 4;
        assert!(!valid_rows(&wrong, 4, 36, 100));
        assert!(!valid_rows(&[[0, 0, 0, 0, 0, ROW_TAG], [0, 0, 0, 0, 0, ROW_TAG]], 4, 36, 100));
        assert!(valid_rows(&[[0, 0, 0, 0, 0, ROW_TAG]], 4, 4, 100));
        assert!(valid_rows(&[[0, 0, 0, 0, 1, ROW_TAG]], 0, 4, 100));
    }

    #[test]
    #[ignore]
    fn actual_title_capture_passes_all_selector_gates() {
        check_corpus("BLACKBEBE_SELECTOR_CORPUS", CaptureShader::Gather, CaptureShader::P000);
    }

    #[test]
    #[ignore]
    fn exact_original_p000_capture_passes_only_p000_selector_gates() {
        check_corpus("BLACKBEBE_SELECTOR_P000_CORPUS", CaptureShader::P000, CaptureShader::Gather);
    }

    fn check_corpus(var: &str, target: CaptureShader, other: CaptureShader) {
        let path = std::path::PathBuf::from(std::env::var_os(var).expect("folder containing p000 capture"));
        let isa = std::fs::read(path.join("p000_cs.isa")).unwrap();
        let packet = std::fs::read(path.join("p000_packet.bin")).unwrap();
        let root = std::fs::read(path.join("p000_rootsig.bin")).unwrap();
        assert!(target.matches(&isa), "ISA size {} hash {:016x}", isa.len(), code_hash(&isa));
        assert!(packet_matches(&packet));
        assert!(root_matches(&root));
        assert!(!target.matches(&isa[..isa.len() - 28]));
        assert!(!other.matches(&isa));
        let mut changed = isa;
        changed[0] ^= 1;
        assert!(!target.matches(&changed));
    }

    #[test]
    fn selector_is_disabled_by_default_and_targets_are_opted_in_separately() {
        let parse = |s: &str| CaptureShader::from_env(Some(std::ffi::OsStr::new(s)));
        assert_eq!(CaptureShader::from_env(None), None);
        for value in ["", "0", "true", "p000", "006bb1ae6bd7a1ef"] {
            assert_eq!(parse(value), None);
        }
        assert_eq!(parse("1"), Some(CaptureShader::Gather));
        assert_eq!(parse("718131847762d3ab"), Some(CaptureShader::P000));
        assert_ne!(CaptureShader::Gather.key(), CaptureShader::P000.key());
    }

    #[test]
    fn exact_packet_and_root_gates_reject_nearby_signatures() {
        let pkt = PACKET.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        assert!(packet_matches(&pkt));
        let mut bad = pkt.clone();
        bad[16] ^= 0x10;
        assert!(!packet_matches(&bad));
        assert!(!packet_matches(&pkt[..pkt.len()-1]));

        let mut root = vec![0u8; 260];
        root[..4].copy_from_slice(b"DXBC");
        root[36..40].copy_from_slice(b"RTS0");
        let mut put = |at: usize, n: u32| root[at..at + 4].copy_from_slice(&n.to_le_bytes());
        put(28, 1);
        put(32, 36);
        for (off, value) in [(0,2), (4,2), (8,24), (20,0x400), (24,0), (28,0), (32,48), (36,1), (40,0), (44,176), (48,5), (52,56), (176,501), (180,0), (184,2)] {
            put(44 + off,value);
        }
        for (i, reg) in [16,77,78,9,8].into_iter().enumerate() {
            let at = 44 + 56 + 24 * i;
            for (off,value) in [(0,u32::from(i>=3)),(4,1),(8,reg),(12,1),(20,u32::MAX)] { put(at+off,value); }
        }
        assert!(root_matches(&root));
        root[44 + 20] = 1;
        assert!(!root_matches(&root));
        root[44 + 20] = 0;
        root[44 + 56 + 24 + 8] = 76;
        assert!(!root_matches(&root));
        assert!(!root_matches(&root[..43]));
    }

    #[test]
    #[ignore]
    fn native_probe_reads_gpu_authored_selectors_after_prior_queue_piece() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        unsafe {
            let mut dev: Option<ID3D12Device> = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).unwrap();
            let dev = dev.unwrap();
            let ty = D3D12_COMMAND_LIST_TYPE_DIRECT;
            let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: ty, ..Default::default() }).unwrap();
            let header = buffer(&dev, D3D12_HEAP_TYPE_UPLOAD, 16, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE).unwrap();
            let gpu = buffer(&dev, D3D12_HEAP_TYPE_DEFAULT, 64, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS).unwrap();
            let producer_heap: ID3D12DescriptorHeap = dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0,
            }).unwrap();
            let producer_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS, ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { NumElements: 16, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() } },
            };
            dev.CreateUnorderedAccessView(&gpu, None, Some(&producer_uav), producer_heap.GetCPUDescriptorHandleForHeapStart());
            crate::dxc::WAIT_FULLY.with(|w| w.set(true));
            let (producer_root, producer_pso) = create_pipeline(&dev, "[numthreads(1,1,1)] void main() { RWByteAddressBuffer dst = ResourceDescriptorHeap[0]; dst.Store(12u, 0xff000000u); dst.Store(36u, 0x12ffffffu); }").unwrap();
            let allocator: ID3D12CommandAllocator = dev.CreateCommandAllocator(ty).unwrap();
            let producer: ID3D12GraphicsCommandList = dev.CreateCommandList(0, ty, &allocator, &producer_pso).unwrap();
            let write = |resource: &ID3D12Resource, len: usize, words: &[(usize,u32)]| {
                let mut p: *mut std::ffi::c_void = std::ptr::null_mut();
                resource.Map(0, Some(&D3D12_RANGE::default()), Some(&mut p)).unwrap();
                std::ptr::write_bytes(p.cast::<u8>(), 0, len);
                for &(at,value) in words { p.cast::<u32>().add(at / 4).write(value); }
                resource.Unmap(0,None);
            };
            write(&header, 16, &[(4,0xffff_fff3)]);
            producer.SetDescriptorHeaps(&[Some(producer_heap.clone())]);
            producer.SetComputeRootSignature(&producer_root);
            transition(&producer, &gpu, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            producer.Dispatch(1, 1, 1);
            transition(&producer, &gpu, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
            producer.Close().unwrap();
            let pipe = create_pipeline(&dev, HLSL).unwrap();
            let input = |res, elements, len| Input { res, offset: 0, elements, len, rem: 4, va: 0, source_slot: 0, source_len: 0, owner: None };
            let inputs = [input(header, 4, 4), input(gpu, 16, 36)];
            let recorded = native(&dev, &pipe, ty, &inputs, 3, 100).unwrap();
            queue.ExecuteCommandLists(&[Some(producer.cast().unwrap()), Some(recorded.list.clone())]);
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            assert_eq!(fence.GetCompletedValue(),1);
            let actual = read_rows(&recorded.readback, 3).unwrap();
            assert!(valid_rows(&actual, 4, 36, 100));
            assert_eq!(actual, [
                [0xffff_fff3, 0xffff_fff0, 0, 0, 2, ROW_TAG],
                [0xffff_fff3, 8, 0xff00_0000, 0, 0, ROW_TAG],
                [0xffff_fff3, 32, 0x12ff_ffff, 0x00ff_ffff, 3, ROW_TAG],
            ]);
            println!("3 selector records match wrapping, zero-slot, and heap out-of-range cases after a queue-ordered UAV write and transition to COMMON");
        }
    }

    #[test]
    fn probe_can_only_be_queued_once_even_on_resubmission() {
        let claim = AtomicBool::new(false);
        std::thread::scope(|s| {
            let a = s.spawn(|| claim_once(&claim));
            let b = s.spawn(|| claim_once(&claim));
            assert_ne!(a.join().unwrap(), b.join().unwrap());
        });
        assert!(!claim_once(&claim));
    }
}
