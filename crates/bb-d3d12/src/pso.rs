
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, slots};
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

pub const SIZE: usize = 56;
const STATE_AT: usize = 48;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Bytecode {
    pub code: *const u8,
    pub length: usize,
}

impl Bytecode {
    fn bytes(&self) -> Vec<u8> {
        if self.code.is_null() || self.length == 0 {
            return Vec::new();
        }
        unsafe { std::slice::from_raw_parts(self.code, self.length) }.to_vec()
    }
}

#[repr(C)]
pub struct ComputeDesc {
    pub root_signature: *mut Header,
    pub cs: Bytecode,
    pub node_mask: u32,
    pub cached: Bytecode,
    pub flags: u32,
}

#[repr(C)]
pub struct GraphicsDescStart {
    pub root_signature: *mut Header,
    pub vs: Bytecode,
    pub ps: Bytecode,
    pub ds: Bytecode,
    pub hs: Bytecode,
    pub gs: Bytecode,
}

pub struct State {
    pub compute: bool,
    pub root_signature: *mut Header,
    pub shaders: Vec<(&'static str, Vec<u8>)>,
    pub derived: Vec<Vec<u8>>,
    pub meta: Vec<(String, Vec<u8>)>,
    pub inputs: Vec<InputElement>,
    pub topology_type: u32,
}

pub const TOPOLOGY_TYPE_RECT: u32 = 19;
pub const TOPOLOGY_TYPE_QUAD: u32 = 32;

pub fn serialized_topology_type(meta: &[u8]) -> Option<u32> {
    let w = |i: usize| u32::from_le_bytes([meta[4 * i], meta[4 * i + 1], meta[4 * i + 2], meta[4 * i + 3]]);
    if meta.len() < 80 || w(1) != 0x1000 || w(7) != u32::MAX || meta[39] != 0 {
        return None;
    }
    Some(meta[38] as u32)
}

impl State {
    pub fn primitive_topology_type(&self) -> Option<u32> {
        match self.meta.iter().find(|(n, _)| n == "meta") {
            Some((_, m)) => serialized_topology_type(m),
            None => Some(self.topology_type).filter(|t| *t != 0),
        }
    }
}

#[derive(Clone, Debug)]
pub struct InputElement {
    pub name: String,
    pub index: u32,
    pub format: u32,
    pub slot: u32,
    pub offset: u32,
    pub per_instance: bool,
    pub step: u32,
}

unsafe fn input_layout(at: *const u8) -> Vec<InputElement> {
    use windows::Win32::Graphics::Direct3D12::D3D12_INPUT_LAYOUT_DESC;
    let d = unsafe { (at as *const D3D12_INPUT_LAYOUT_DESC).read_unaligned() };
    if d.pInputElementDescs.is_null() || d.NumElements == 0 || d.NumElements > 64 {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(d.pInputElementDescs, d.NumElements as usize) }
        .iter()
        .map(|e| InputElement {
            name: if e.SemanticName.is_null() { String::new() } else { unsafe { e.SemanticName.to_string() }.unwrap_or_default() },
            index: e.SemanticIndex,
            format: e.Format.0 as u32,
            slot: e.InputSlot,
            offset: e.AlignedByteOffset,
            per_instance: e.InputSlotClass.0 == 1,
            step: e.InstanceDataStepRate,
        })
        .collect()
}

unsafe impl Send for State {}
unsafe impl Sync for State {}

static DUMPED: AtomicU32 = AtomicU32::new(0);
static MADE: AtomicU32 = AtomicU32::new(0);

pub fn dump(kind: &str, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let n = DUMPED.fetch_add(1, Relaxed);
    dump_as(n, kind, bytes);
}

fn dump_as(n: u32, kind: &str, bytes: &[u8]) {
    let Some(dir) = std::env::var_os("BLACKBEBE_DUMP_SHADERS") else { return };
    let dir = std::path::PathBuf::from(dir);
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(format!("{n:06}_{kind}.bin")), bytes);
}

unsafe fn destroy(this: *mut Header) {
    crate::draw::release_pipeline(this as usize);
    unsafe {
        drop(Box::from_raw(((this as *const u8).add(STATE_AT) as *const *mut State).read()));
        object::free_object(this, SIZE);
    }
}

fn kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "ID3D12PipelineState",
        slots: slots::D3D12_PIPELINE_STATE,
        iids: vec![slots::IID_D3D12_OBJECT, slots::IID_D3D12_DEVICE_CHILD, slots::IID_D3D12_PAGEABLE, slots::IID_D3D12_PIPELINE_STATE],
        destroy,
        other: None,
        skip_void: None,
    })
}

fn table() -> *const usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| {
        let mut w = crate::common::object_slots();
        w.push((7, crate::common::get_device as *const () as usize));
        object::table(kind(), &w) as usize
    }) as *const usize
}

pub unsafe fn state(pso: *const Header) -> &'static State {
    unsafe { &*((pso as *const u8).add(STATE_AT) as *const *const State).read() }
}

fn make(s: State, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    for (stage, bytes) in &s.shaders {
        dump(stage, bytes);
    }
    let n = MADE.fetch_add(1, Relaxed);
    if n < 4 || n % 500 == 0 {
        crate::trace(format_args!("pipeline state {n} ({}): {}", if s.compute { "compute" } else { "graphics" }, s.shaders.iter().map(|(k, b)| format!("{k} {} bytes", b.len())).collect::<Vec<_>>().join(", ")));
    }
    let object = object::new_object(table(), SIZE);
    unsafe { ((object as *mut u8).add(STATE_AT) as *mut *mut State).write(Box::into_raw(Box::new(s))) };
    let hr = unsafe { crate::common::hand_out(object, riid, out) };
    if hr == crate::S_OK && !out.is_null() {
        crate::draw::prepare_compute(object, false);
        crate::draw::prewarm_mesh(object);
    }
    hr
}

unsafe fn compute(desc: *const ComputeDesc, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }) else { return crate::E_INVALIDARG };
    make(State { compute: true, root_signature: d.root_signature, shaders: vec![("cs", d.cs.bytes())], derived: Vec::new(), meta: Vec::new(), inputs: Vec::new(), topology_type: 0 }, riid, out)
}

unsafe fn graphics(desc: *const GraphicsDescStart, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }) else { return crate::E_INVALIDARG };
    let mut shaders = Vec::new();
    for (k, b) in [("vs", &d.vs), ("ps", &d.ps), ("ds", &d.ds), ("hs", &d.hs), ("gs", &d.gs)] {
        if !b.code.is_null() && b.length != 0 {
            shaders.push((k, b.bytes()));
        }
    }
    use windows::Win32::Graphics::Direct3D12::{D3D12_BLEND_DESC, D3D12_GRAPHICS_PIPELINE_STATE_DESC as G, D3D12_RASTERIZER_DESC};
    let base = desc as *const u8;
    let derived = unsafe {
        vec![
            state_record(1, base.add(std::mem::offset_of!(G, RasterizerState)), size_of::<D3D12_RASTERIZER_DESC>()),
            state_record(2, base.add(std::mem::offset_of!(G, BlendState)), size_of::<D3D12_BLEND_DESC>()),
            state_record(0, base.add(std::mem::offset_of!(G, DepthStencilState)), size_of::<windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_DESC>()),
        ]
    };
    let inputs = unsafe { input_layout(base.add(std::mem::offset_of!(G, InputLayout))) };
    let topology_type = unsafe { (base.add(std::mem::offset_of!(G, PrimitiveTopologyType)) as *const u32).read_unaligned() };
    make(State { compute: false, root_signature: d.root_signature, shaders, derived, meta: Vec::new(), inputs, topology_type }, riid, out)
}

unsafe fn state_record(ty: u32, at: *const u8, size: usize) -> Vec<u8> {
    let mut r = vec![0u8; DERIVED_DESC_SIZE];
    r[0..4].copy_from_slice(&ty.to_le_bytes());
    r[4..4 + size].copy_from_slice(unsafe { std::slice::from_raw_parts(at, size) });
    r
}

pub unsafe extern "system" fn create_compute_pipeline_state_x(_device: *mut Header, desc: *const ComputeDesc, _ext_count: u32, _ext: *const c_void, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    unsafe { compute(desc, riid, out) }
}

pub unsafe extern "system" fn create_compute_pipeline_state(_device: *mut Header, desc: *const ComputeDesc, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    unsafe { compute(desc, riid, out) }
}

pub unsafe extern "system" fn create_graphics_pipeline_state_x(_device: *mut Header, desc: *const GraphicsDescStart, _ext_count: u32, _ext: *const c_void, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    unsafe { graphics(desc, riid, out) }
}

pub unsafe extern "system" fn create_graphics_pipeline_state(_device: *mut Header, desc: *const GraphicsDescStart, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    unsafe { graphics(desc, riid, out) }
}

pub fn made() -> u32 {
    MADE.load(Relaxed)
}

pub(crate) const STREAM_DEPTH1: u32 = u32::MAX;

const SUBOBJECTS: &[(u32, usize, usize)] = &[
    (0, 8, 16), (1, 8, 24), (2, 8, 24), (3, 8, 24), (4, 8, 24), (5, 8, 24), (6, 8, 24), (7, 8, 40), (8, 4, 336), (9, 4, 8),
    (10, 4, 48), (11, 4, 56), (12, 8, 24), (13, 4, 8), (14, 4, 8), (15, 4, 40), (16, 4, 8), (17, 4, 16), (18, 4, 8),
    (19, 8, 24), (20, 4, 8), (21, 4, 64), (22, 8, 32), (23, 8, 24), (24, 8, 24), (25, 4, 40), (26, 4, 32), (27, 4, 64),
    (28, 4, 16), (29, 4, 32),
];

#[repr(C)]
pub struct StreamDesc {
    pub size: usize,
    pub stream: *const u8,
}

pub unsafe extern "system" fn create_pipeline_state(_device: *mut Header, desc: *const StreamDesc, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }) else { return crate::E_INVALIDARG };
    let mut at = 0usize;
    let mut root_signature = std::ptr::null_mut();
    let mut shaders = Vec::new();
    let mut compute = false;
    let mut derived = Vec::new();
    let mut inputs = Vec::new();
    let mut topology_type = 0;
    while at + 4 <= d.size {
        let t = unsafe { (d.stream.add(at) as *const u32).read_unaligned() };
        let Some(&(_, off, size)) = SUBOBJECTS.iter().find(|s| s.0 == t) else {
            crate::trace(format_args!("CreatePipelineState: an unknown subobject type {t} at byte {at}"));
            return crate::E_INVALIDARG;
        };
        let payload = unsafe { d.stream.add(at + off) };
        match t {
            0 => root_signature = unsafe { (payload as *const *mut Header).read_unaligned() },
            1..=6 | 23 | 24 => {
                let b = unsafe { (payload as *const Bytecode).read_unaligned() };
                let stage = match t {
                    1 => "vs",
                    2 => "ps",
                    3 => "ds",
                    4 => "hs",
                    5 => "gs",
                    6 => "cs",
                    23 => "as",
                    _ => "ms",
                };
                compute |= t == 6;
                if !b.code.is_null() && b.length != 0 {
                    shaders.push((stage, b.bytes()));
                }
            }
            8 => derived.push(unsafe { state_record(2, payload, size_of::<windows::Win32::Graphics::Direct3D12::D3D12_BLEND_DESC>()) }),
            11 => derived.push(unsafe { state_record(0, payload, size_of::<windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_DESC>()) }),
            21 => derived.push(unsafe { state_record(STREAM_DEPTH1, payload, size_of::<windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_DESC1>()) }),
            12 => inputs = unsafe { input_layout(payload) },
            14 => topology_type = unsafe { (payload as *const u32).read_unaligned() },
            10 => derived.push(unsafe { state_record(1, payload, size_of::<windows::Win32::Graphics::Direct3D12::D3D12_RASTERIZER_DESC>()) }),
            _ => {}
        }
        at += size;
    }
    make(State { compute, root_signature, shaders, derived, meta: Vec::new(), inputs, topology_type }, riid, out)
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DeserializeShader {
    pub instructions: *const u8,
    pub instructions_size: usize,
    pub metadata: *const u8,
    pub metadata_size: usize,
}

#[repr(C)]
pub struct DeserializeDesc {
    pub root_signature: *mut Header,
    pub packet: *const u8,
    pub packet_size: usize,
    pub metadata: *const u8,
    pub metadata_size: usize,
    pub shaders: [DeserializeShader; 7],
}

fn raw(p: *const u8, n: usize) -> Vec<u8> {
    if p.is_null() || n == 0 {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(p, n) }.to_vec()
}

unsafe fn deserialize(compute: bool, desc: *const DeserializeDesc, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }) else { return crate::E_INVALIDARG };
    let names: &[&'static str] = if compute { &["cs"] } else { &["ps", "vs", "gs", "es", "hs", "ls", "fs"] };
    let packet = raw(d.packet, d.packet_size);
    let metadata = raw(d.metadata, d.metadata_size);
    let id = DUMPED.fetch_add(1, Relaxed);
    dump_as(id, if compute { "sc_packet" } else { "sg_packet" }, &packet);
    dump_as(id, if compute { "sc_meta" } else { "sg_meta" }, &metadata);
    let mut shaders = Vec::new();
    let mut meta = vec![("packet".to_owned(), packet.clone()), ("meta".to_owned(), metadata.clone())];
    for (i, n) in names.iter().enumerate() {
        let s = unsafe { std::ptr::addr_of!(d.shaders).cast::<DeserializeShader>().add(i).read_unaligned() };
        let code = raw(s.instructions, s.instructions_size);
        if !code.is_empty() {
            dump_as(id, &format!("{n}_isa"), &code);
            let m = raw(s.metadata, s.metadata_size);
            dump_as(id, &format!("{n}_isameta"), &m);
            meta.push((format!("{n}_meta"), m));
            shaders.push((*n, code));
        }
    }
    let state = State { compute, root_signature: d.root_signature, shaders, derived: Vec::new(), meta, inputs: Vec::new(), topology_type: 0 };
    let n = MADE.fetch_add(1, Relaxed);
    if n < 4 || n % 500 == 0 {
        crate::trace(format_args!("serialized pipeline state {n} ({}): packet {} bytes, metadata {} bytes", if compute { "compute" } else { "graphics" }, packet.len(), metadata.len()));
    }
    let object = object::new_object(table(), SIZE);
    unsafe { ((object as *mut u8).add(STATE_AT) as *mut *mut State).write(Box::into_raw(Box::new(state))) };
    let hr = unsafe { crate::common::hand_out(object, riid, out) };
    if hr == crate::S_OK && !out.is_null() {
        crate::draw::prepare_compute(object, false);
        crate::draw::prewarm_mesh(object);
    }
    hr
}

pub unsafe extern "system" fn deserialize_compute_pipeline_state_x(_device: *mut Header, desc: *const DeserializeDesc, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    unsafe { deserialize(true, desc, riid, out) }
}

pub unsafe extern "system" fn deserialize_graphics_pipeline_state_x(_device: *mut Header, desc: *const DeserializeDesc, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    unsafe { deserialize(false, desc, riid, out) }
}

const DERIVED_DESC_SIZE: usize = 332;

pub unsafe extern "system" fn create_derived_graphics_pipeline_state_x(_device: *mut Header, source: *mut Header, count: u32, descs: *const u8, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    if source.is_null() || (count > 0 && descs.is_null()) {
        return crate::E_INVALIDARG;
    }
    let src = unsafe { state(source) };
    let mut derived = src.derived.clone();
    for i in 0..count as usize {
        derived.push(unsafe { std::slice::from_raw_parts(descs.add(i * DERIVED_DESC_SIZE), DERIVED_DESC_SIZE) }.to_vec());
    }
    let s = State { compute: src.compute, root_signature: src.root_signature, shaders: src.shaders.clone(), derived, meta: src.meta.clone(), inputs: src.inputs.clone(), topology_type: src.topology_type };
    let object = object::new_object(table(), SIZE);
    unsafe { ((object as *mut u8).add(STATE_AT) as *mut *mut State).write(Box::into_raw(Box::new(s))) };
    let hr = unsafe { crate::common::hand_out(object, riid, out) };
    if hr == crate::S_OK && !out.is_null() {
        crate::draw::prepare_compute(object, false);
        crate::draw::prewarm_mesh(object);
    }
    hr
}
