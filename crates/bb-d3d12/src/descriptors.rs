
use crate::object::Header;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, D3D12_DESCRIPTOR_HEAP_DESC, D3D12_DESCRIPTOR_HEAP_FLAG_NONE, D3D12_DESCRIPTOR_HEAP_TYPE,
    D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_SRV_DIMENSION,
    ID3D12DescriptorHeap,
};

pub const MAGIC: u32 = 0x5344_4242;
pub const KIND_SRV: u32 = 1;
pub const KIND_UAV: u32 = 2;
pub const KIND_CBV: u32 = 3;
pub const KIND_SAMPLER: u32 = 4;
pub const KIND_RTV: u32 = 5;
pub const KIND_DSV: u32 = 6;

const CHUNK: u32 = 65536;

struct Staging {
    heaps: Vec<(ID3D12DescriptorHeap, usize)>,
    increment: usize,
    next: u64,
    free: Vec<u64>,
}

static STAGING: Mutex<[Option<Staging>; 4]> = Mutex::new([None, None, None, None]);

pub fn heap_type_of(kind: u32) -> usize {
    match kind {
        KIND_SAMPLER => 1,
        KIND_RTV => 2,
        KIND_DSV => 3,
        _ => 0,
    }
}

pub fn allocate(kind: u32) -> Option<(u64, D3D12_CPU_DESCRIPTOR_HANDLE)> {
    let t = heap_type_of(kind);
    let device = crate::device::device()?;
    let pc = unsafe { &crate::device::state(device).pc };
    let mut all = STAGING.lock().unwrap();
    let s = all[t].get_or_insert_with(|| Staging {
        heaps: Vec::new(),
        increment: unsafe { pc.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE(t as i32)) } as usize,
        next: 0,
        free: Vec::new(),
    });
    if let Some(n) = s.free.pop() {
        let chunk = (n / CHUNK as u64) as usize;
        let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: s.heaps[chunk].1 + (n % CHUNK as u64) as usize * s.increment };
        drop(all);
        born(space_of(kind), n);
        return Some((n, handle));
    }
    let n = s.next;
    let chunk = (n / CHUNK as u64) as usize;
    if chunk >= s.heaps.len() {
        let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE(t as i32), NumDescriptors: CHUNK, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE, NodeMask: 0 };
        let heap: ID3D12DescriptorHeap = unsafe { pc.CreateDescriptorHeap(&desc) }.ok()?;
        let start = unsafe { heap.GetCPUDescriptorHandleForHeapStart() }.ptr;
        s.heaps.push((heap, start));
    }
    s.next += 1;
    let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: s.heaps[chunk].1 + (n % CHUNK as u64) as usize * s.increment };
    drop(all);
    born(space_of(kind), n);
    Some((n, handle))
}

pub fn handle(kind: u32, number: u64) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
    {
        let _t = crate::timing::timed(crate::timing::VIEWS);
        make_pending(kind, number);
    }
    let all = STAGING.lock().unwrap();
    let s = all[heap_type_of(kind)].as_ref()?;
    let (_, start) = s.heaps.get((number / CHUNK as u64) as usize)?;
    Some(D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + (number % CHUNK as u64) as usize * s.increment })
}

pub unsafe fn write_record(slot: u64, kind: u32, number: u64) {
    let p = slot as *mut u8;
    unsafe {
        (p as *mut u32).write_unaligned(MAGIC);
        (p.add(4) as *mut u32).write_unaligned(kind);
        (p.add(8) as *mut u64).write_unaligned(number);
        if let Some(sp) = space_of(kind) {
            (p.add(16) as *mut u32).write_unaligned(generation(sp, number));
        }
    }
}

pub unsafe fn read_record(slot: u64) -> Option<(u32, u64)> {
    let p = slot as *const u8;
    unsafe {
        if (p as *const u32).read_unaligned() != MAGIC {
            return None;
        }
        let (kind, number) = ((p.add(4) as *const u32).read_unaligned(), (p.add(8) as *const u64).read_unaligned());
        if let Some(sp) = space_of(kind) {
            if (p.add(16) as *const u32).read_unaligned() != generation(sp, number) {
                note_stale(kind);
                return None;
            }
        }
        Some((kind, number))
    }
}

pub unsafe extern "system" fn create_shader_resource_view(_device: *mut Header, resource: *mut Header, desc: *const D3D12_SHADER_RESOURCE_VIEW_DESC, dest: u64) {
    let Some((number, handle)) = allocate(KIND_SRV) else { return };
    unsafe {
        keep_view_desc(KIND_SRV, number, resource, desc.as_ref().map(|d| ViewDesc::Srv(*d)));
        if !resource.is_null() {
            SRV_RESOURCES.lock().unwrap().insert(number, resource as usize);
        }
        if let (false, Some(v)) = (resource.is_null(), desc.as_ref()) {
            if v.ViewDimension.0 == 1 {
                let b = v.Anonymous.Buffer;
                let stride = if b.StructureByteStride != 0 { b.StructureByteStride as u64 } else if b.Flags.0 & 1 != 0 { 4 } else { format_bytes(v.Format.0 as u32) };
                let va = crate::resource::state(resource).va;
                let first = if b.Flags.0 & 2 != 0 { b.FirstElement } else { b.FirstElement.saturating_mul(stride) };
                BUFFER_VIEWS.lock().unwrap().insert(number, (va.saturating_add(first), b.NumElements as u64 * stride));
                BUFFER_FORMATS.lock().unwrap().insert((KIND_SRV, number), (v.Format.0 as u32, stride as u32));
            }
        }
        PENDING_SRV.lock().unwrap().get_or_insert_with(Default::default).insert(number, (resource as usize, desc.as_ref().copied(), handle.ptr));
        write_record(dest, KIND_SRV, number);
    }
}

struct Deferred {
    resources: [usize; 2],
    make: Box<dyn FnOnce() + Send>,
}
static PENDING_VIEWS: Mutex<Option<std::collections::HashMap<(u32, u64), Deferred>>> = Mutex::new(None);

fn defer(kind: u32, number: u64, resources: [usize; 2], make: Box<dyn FnOnce() + Send>) {
    PENDING_VIEWS.lock().unwrap().get_or_insert_with(Default::default).insert((kind, number), Deferred { resources, make });
}

fn make_pending(kind: u32, number: u64) {
    if kind == KIND_SRV {
        return make_pending_srv(number);
    }
    let make = PENDING_VIEWS.lock().unwrap().get_or_insert_with(Default::default).remove(&(kind, number));
    if let Some(pending) = make {
        (pending.make)();
    }
}

static PENDING_SRV: Mutex<Option<std::collections::HashMap<u64, (usize, Option<D3D12_SHADER_RESOURCE_VIEW_DESC>, usize)>>> = Mutex::new(None);

fn make_pending_srv(number: u64) {
    let Some((resource, desc, handle)) = PENDING_SRV.lock().unwrap().get_or_insert_with(Default::default).remove(&number) else { return };
    let resource = resource as *mut Header;
    let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: handle };
    let desc: *const D3D12_SHADER_RESOURCE_VIEW_DESC = desc.as_ref().map_or(std::ptr::null(), |d| d as *const _);
    let device = crate::device::device().unwrap();
    unsafe {
        let pc = crate::resource::pc_resource(resource);
        let mut d = desc.as_ref().copied();
        let mut ok = true;
        if let Some(v) = d.as_mut() {
            let res = pc.as_ref().map(|r| r.GetDesc().Format.0 as u32).unwrap_or(0);
            let mut f = crate::formats::view_format(v.Format.0 as u32, res);
            let dims = v.ViewDimension.0;
            let plane = if dims == 4 { v.Anonymous.Texture2D.PlaneSlice } else if dims == 5 { v.Anonymous.Texture2DArray.PlaneSlice } else { 0 };
            if let Some((_, read, stencil)) = crate::formats::depth_view(res) {
                let wants_stencil = plane == 1 || matches!(f, 22 | 47 | 62);
                f = if wants_stencil && stencil != 0 { stencil } else { read };
                let p = if wants_stencil && stencil != 0 { 1 } else { 0 };
                if dims == 4 { v.Anonymous.Texture2D.PlaneSlice = p } else if dims == 5 { v.Anonymous.Texture2DArray.PlaneSlice = p }
            } else if plane > 0 {
                ok = view_refused("shader resource", "a plane slice on a single-plane format", f);
            }
            v.Format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f as i32);
            if ok {
                if let Some(r) = pc.as_ref() {
                    ok = fit_view(v, &r.GetDesc());
                }
            }
            if ok && dims == 1 {
                if let Err(why) = buffer_srv_ok(v, pc.as_ref().map(|r| r.GetDesc().Width)) {
                    ok = view_refused("shader resource", why, f);
                }
            }
            if ok && v.Shader4ComponentMapping == 0 {
                ok = view_refused("shader resource", "a component mapping of 0 (the PC removes the device for it)", f);
            }
            if ok && f != 0 && !crate::formats::is_typeless(f) && crate::formats::support(f) & (crate::formats::SUPPORT_SHADER_LOAD | crate::formats::SUPPORT_SHADER_SAMPLE) == 0 {
                ok = view_refused("shader resource", "a format the PC cannot read", f);
            }
        }
        if ok && (pc.is_some() || d.is_some()) {
            crate::device::state(device).pc.CreateShaderResourceView(pc.as_ref(), d.as_ref().map(|d| d as *const _), handle);
            let dim = match d.as_ref() {
                Some(v) => v.ViewDimension.0 as u32,
                None => pc.as_ref().map(|r| resource_view_dim(&r.GetDesc())).unwrap_or(0),
            };
            note_made(KIND_SRV, number, Made { dim, null: false, srv: d, uav: None, resource: pc.clone() });
        } else {
            null_srv(handle, desc.as_ref().copied());
            note_made(KIND_SRV, number, Made { dim: desc.as_ref().map_or(4, |v| v.ViewDimension.0 as u32), null: true, srv: None, uav: None, resource: None });
        }
    }
}

#[derive(Clone)]
pub struct Made {
    pub dim: u32,
    pub null: bool,
    pub srv: Option<D3D12_SHADER_RESOURCE_VIEW_DESC>,
    pub uav: Option<windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC>,
    pub resource: Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
}

unsafe impl Send for Made {}

static MADE: Mutex<Option<std::collections::HashMap<(u32, u64), Made>>> = Mutex::new(None);

fn note_made(kind: u32, number: u64, m: Made) {
    MADE.lock().unwrap().get_or_insert_with(Default::default).insert((kind, number), m);
}

pub fn made(kind: u32, number: u64) -> Option<Made> {
    MADE.lock().unwrap().as_ref()?.get(&(kind, number)).cloned()
}

fn resource_view_dim(r: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC) -> u32 {
    match r.Dimension.0 {
        1 => 1,
        2 => if r.DepthOrArraySize > 1 { 3 } else { 2 },
        3 => match (r.SampleDesc.Count > 1, r.DepthOrArraySize > 1) {
            (false, false) => 4,
            (false, true) => 5,
            (true, false) => 6,
            (true, true) => 7,
        },
        4 => 8,
        _ => 0,
    }
}

fn null_srv(handle: D3D12_CPU_DESCRIPTOR_HANDLE, desc: Option<D3D12_SHADER_RESOURCE_VIEW_DESC>) {
    let Some(device) = crate::device::device() else { return };
    let mut d = desc.unwrap_or(D3D12_SHADER_RESOURCE_VIEW_DESC {
        ViewDimension: D3D12_SRV_DIMENSION(4),
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        ..Default::default()
    });
    d.Format = null_format(d.Format.0 as u32, d.ViewDimension.0 == 1, d.ViewDimension.0 == 1 && unsafe { d.Anonymous.Buffer }.Flags.0 & 1 != 0, unsafe { d.ViewDimension.0 == 1 && d.Anonymous.Buffer.StructureByteStride != 0 });
    if d.Shader4ComponentMapping == 0 {
        d.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    }
    unsafe { crate::device::state(device).pc.CreateShaderResourceView(None, Some(&d), handle) };
}

fn null_uav(handle: D3D12_CPU_DESCRIPTOR_HANDLE, desc: Option<windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC>) {
    use windows::Win32::Graphics::Direct3D12::{D3D12_UAV_DIMENSION, D3D12_UNORDERED_ACCESS_VIEW_DESC};
    let Some(device) = crate::device::device() else { return };
    let mut d = desc.unwrap_or(D3D12_UNORDERED_ACCESS_VIEW_DESC { ViewDimension: D3D12_UAV_DIMENSION(4), ..Default::default() });
    let (buffer, raw, structured) = unsafe { (d.ViewDimension.0 == 1, d.ViewDimension.0 == 1 && d.Anonymous.Buffer.Flags.0 & 1 != 0, d.ViewDimension.0 == 1 && d.Anonymous.Buffer.StructureByteStride != 0) };
    d.Format = null_format(d.Format.0 as u32, buffer, raw, structured);
    if buffer {
        d.Anonymous.Buffer.CounterOffsetInBytes = 0;
    }
    unsafe { crate::device::state(device).pc.CreateUnorderedAccessView(None, None, Some(&d), handle) };
}

fn null_format(f: u32, buffer: bool, raw: bool, structured: bool) -> windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT {
    let f = if raw {
        39
    } else if structured {
        0
    } else if f != 0 && !crate::formats::is_typeless(f) && crate::formats::support(f) != 0 {
        f
    } else if buffer {
        42
    } else {
        28
    };
    windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f as i32)
}

#[allow(dead_code)]
fn _unused(_: *mut c_void) {}

fn allowed(pc: Option<&windows::Win32::Graphics::Direct3D12::ID3D12Resource>, flag: i32, what: &str, no_desc: bool) -> bool {
    match pc {
        Some(r) if unsafe { r.GetDesc() }.Flags.0 & flag == 0 => {
            static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
            let mut said = SAID.lock().unwrap();
            if !said.iter().any(|w| w == what) {
                said.push(what.to_owned());
                crate::warn(format_args!("a {what} view of a resource the PC did not make for it is left empty (first case: format {})", unsafe { r.GetDesc() }.Format.0));
            }
            false
        }
        Some(_) => true,
        None => !no_desc,
    }
}

fn buffer_srv_ok(v: &D3D12_SHADER_RESOURCE_VIEW_DESC, width: Option<u64>) -> Result<(), &'static str> {
    let b = unsafe { v.Anonymous.Buffer };
    let f = v.Format.0 as u32;
    if b.Flags.0 & !1 != 0 {
        return Err("a buffer view flag the PC does not have (the console's strided typed views)");
    }
    let raw = b.Flags.0 & 1 != 0;
    let elem = if raw {
        if f != 39 || b.StructureByteStride != 0 {
            return Err("a raw buffer view that is not R32_TYPELESS with no stride");
        }
        if b.FirstElement % 4 != 0 {
            return Err("a raw buffer view not starting at a multiple of 16 bytes");
        }
        4
    } else if b.StructureByteStride != 0 {
        if f != 0 {
            return Err("a structured buffer view with a format");
        }
        b.StructureByteStride as u64
    } else {
        if f == 0 || crate::formats::is_typeless(f) {
            return Err("a typed buffer view with no typed format");
        }
        format_bytes(f)
    };
    if b.NumElements == 0 {
        return Err("a buffer view of no elements");
    }
    if b.FirstElement.saturating_add(b.NumElements as u64).saturating_mul(elem) > crate::draw::RAW_SRV_END_MAX * 4 {
        return Err("a buffer view ending past 4 GB - 32 bytes of its PC buffer");
    }
    match width {
        Some(w) if b.FirstElement.saturating_add(b.NumElements as u64).saturating_mul(elem) > w => Err("a buffer view past the end of its PC buffer"),
        _ => Ok(()),
    }
}

fn view_refused(what: &str, why: &str, format: u32) -> bool {
    static SAID: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap();
    if !said.iter().any(|(w, y)| w == what && y == why) {
        said.push((what.to_owned(), why.to_owned()));
        crate::warn(format_args!("a {what} view is left empty: {why} (format {format})"));
    }
    false
}

pub unsafe extern "system" fn create_unordered_access_view(_device: *mut Header, resource: *mut Header, counter: *mut Header, desc: *const windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC, dest: u64) {
    let Some((number, handle)) = allocate(KIND_UAV) else { return };
    keep_view_desc(KIND_UAV, number, resource, unsafe { desc.as_ref() }.map(|d| ViewDesc::Uav(*d)));
    if !resource.is_null() {
        UAV_RESOURCES.lock().unwrap().insert(number, resource as usize);
    }
    match unsafe { desc.as_ref() } {
        Some(v) if v.ViewDimension.0 == 1 => {
            let b = unsafe { v.Anonymous.Buffer };
            let elem = if b.StructureByteStride > 0 { b.StructureByteStride as u64 } else if b.Flags.0 & 1 != 0 { 4 } else { format_bytes(v.Format.0 as u32) };
            let first = if b.Flags.0 & 2 != 0 { b.FirstElement } else { b.FirstElement.saturating_mul(elem) };
            UAV_BUFFER_VIEWS.lock().unwrap().insert(number, (first, b.NumElements as u64 * elem));
            BUFFER_FORMATS.lock().unwrap().insert((KIND_UAV, number), (v.Format.0 as u32, elem as u32));
        }
        _ => {
            UAV_BUFFER_VIEWS.lock().unwrap().remove(&number);
        }
    }
    let (resource, counter, desc, hptr) = (resource as usize, counter as usize, unsafe { desc.as_ref() }.copied(), handle.ptr);
    defer(KIND_UAV, number, [resource, counter], Box::new(move || {
        let resource = resource as *mut Header;
        let counter = counter as *mut Header;
        let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: hptr };
        let desc: *const windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC = desc.as_ref().map_or(std::ptr::null(), |d| d as *const _);
            let device = crate::device::device().unwrap();
            unsafe {
                let pc = crate::resource::pc_resource(resource);
                let counter = crate::resource::pc_resource(counter);
                let mut d = desc.as_ref().copied();
                let mut ok = allowed(pc.as_ref(), 0x4, "unordered access", desc.is_null());
                if let (true, Some(v)) = (ok, d.as_mut()) {
                    let res = pc.as_ref().map(|r| r.GetDesc().Format.0 as u32).unwrap_or(0);
                    let f = crate::formats::view_format(v.Format.0 as u32, res);
                    let dims = v.ViewDimension.0;
                    let plane = if dims == 4 { v.Anonymous.Texture2D.PlaneSlice } else if dims == 5 { v.Anonymous.Texture2DArray.PlaneSlice } else { 0 };
                    v.Format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f as i32);
                    if plane > 0 {
                        ok = view_refused("unordered access", "a plane slice on a single-plane format", f);
                    } else if f != 0 && !crate::formats::is_typeless(f) && crate::formats::support(f) & crate::formats::SUPPORT_TYPED_UAV == 0 {
                        ok = view_refused("unordered access", "a format the PC cannot write through a typed UAV", f);
                    }
                    if ok {
                        if let Some(r) = pc.as_ref() {
                            ok = fit_uav(v, &r.GetDesc());
                        }
                    }
                }
                if ok {
                    crate::device::state(device).pc.CreateUnorderedAccessView(pc.as_ref(), counter.as_ref(), d.as_ref().map(|d| d as *const _), handle);
                    let dim = match d.as_ref() {
                        Some(v) => v.ViewDimension.0 as u32,
                        None => pc.as_ref().map(|r| resource_view_dim(&r.GetDesc())).unwrap_or(0),
                    };
                    note_made(KIND_UAV, number, Made { dim, null: false, srv: None, uav: d, resource: pc.clone() });
                } else {
                    null_uav(handle, desc.as_ref().copied());
                    note_made(KIND_UAV, number, Made { dim: desc.as_ref().map_or(4, |v| v.ViewDimension.0 as u32), null: true, srv: None, uav: None, resource: None });
                }
            }
    }));
    unsafe { write_record(dest, KIND_UAV, number) };
}

#[derive(Default)]
struct CbvRecords {
    records: Vec<(u64, u32)>,
    by_desc: std::collections::HashMap<(u64, u32), u64>,
}

impl CbvRecords {
    fn intern(&mut self, desc: (u64, u32)) -> u64 {
        *self.by_desc.entry(desc).or_insert_with(|| {
            let number = self.records.len() as u64;
            self.records.push(desc);
            number
        })
    }
}

static CBVS: Mutex<Option<CbvRecords>> = Mutex::new(None);

pub fn cbv(number: u64) -> Option<(u64, u32)> {
    CBVS.lock().unwrap().as_ref()?.records.get(number as usize).copied()
}

#[repr(C)]
pub struct CbvDesc {
    pub buffer_location: u64,
    pub size_in_bytes: u32,
}

pub unsafe extern "system" fn create_constant_buffer_view(device: *mut Header, desc: *const CbvDesc, dest: u64) {
    let (va, size) = match unsafe { desc.as_ref() } {
        Some(d) => (d.buffer_location, d.size_in_bytes),
        None => (unsafe { ((device as *const u8).add(16) as *const u64).read() }, 256),
    };
    let number = CBVS.lock().unwrap().get_or_insert_with(Default::default).intern((va, size));
    unsafe { write_record(dest, KIND_CBV, number) };
}

pub unsafe extern "system" fn create_sampler(_device: *mut Header, desc: *const windows::Win32::Graphics::Direct3D12::D3D12_SAMPLER_DESC, dest: u64) {
    let Some((number, handle)) = allocate(KIND_SAMPLER) else { return };
    let device = crate::device::device().unwrap();
    unsafe {
        if let Some(d) = desc.as_ref() {
            crate::device::state(device).pc.CreateSampler(d, handle);
        }
        keep_sampler_desc(number, desc.as_ref().copied().map(SamplerDesc::Basic));
        write_record(dest, KIND_SAMPLER, number);
    }
}

static VIEW_RESOURCES: Mutex<Option<std::collections::HashMap<(u32, u64), Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource>>>> = Mutex::new(None);

fn keep_view_resource(kind: u32, number: u64, r: Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource>) {
    VIEW_RESOURCES.lock().unwrap().get_or_insert_with(Default::default).insert((kind, number), r);
}

static TARGET_RESOURCES: Mutex<Option<std::collections::HashMap<(u32, u64), usize>>> = Mutex::new(None);

fn note_target_resource(kind: u32, number: u64, resource: usize) {
    TARGET_RESOURCES.lock().unwrap().get_or_insert_with(Default::default).insert((kind, number), resource);
}

pub fn target_resource(kind: u32, number: u64) -> Option<usize> {
    TARGET_RESOURCES.lock().unwrap().as_ref().and_then(|m| m.get(&(kind, number)).copied()).filter(|r| *r != 0)
}

pub fn view_resource(kind: u32, number: u64) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    make_pending(kind, number);
    VIEW_RESOURCES.lock().unwrap().as_ref().and_then(|m| m.get(&(kind, number)).cloned().flatten())
}

pub fn view_resource_if_made(kind: u32, number: u64) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    VIEW_RESOURCES.lock().unwrap().as_ref().and_then(|m| m.get(&(kind, number)).cloned().flatten())
}

pub unsafe extern "system" fn create_render_target_view(_device: *mut Header, resource: *mut Header, desc: *const windows::Win32::Graphics::Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC, dest: u64) {
    let Some((number, handle)) = allocate(KIND_RTV) else { return };
    note_target_resource(KIND_RTV, number, resource as usize);
    let (resource, desc, hptr) = (resource as usize, unsafe { desc.as_ref() }.copied(), handle.ptr);
    defer(KIND_RTV, number, [resource, 0], Box::new(move || {
        let resource = resource as *mut Header;
        let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: hptr };
        let desc: *const windows::Win32::Graphics::Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC = desc.as_ref().map_or(std::ptr::null(), |d| d as *const _);
            let device = crate::device::device().unwrap();
            unsafe {
                let pc = crate::resource::pc_resource(resource);
                let mut d = desc.as_ref().copied();
                let mut ok = allowed(pc.as_ref(), 0x1, "render target", desc.is_null());
                if let (true, Some(v)) = (ok, d.as_mut()) {
                    let res = pc.as_ref().map(|r| r.GetDesc().Format.0 as u32).unwrap_or(0);
                    let f = crate::formats::view_format(v.Format.0 as u32, res);
                    let dims = v.ViewDimension.0;
                    let plane = if dims == 4 { v.Anonymous.Texture2D.PlaneSlice } else if dims == 5 { v.Anonymous.Texture2DArray.PlaneSlice } else { 0 };
                    v.Format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f as i32);
                    if plane > 0 {
                        ok = view_refused("render target", "a plane slice on a single-plane format", f);
                    } else if f != 0 && crate::formats::support(f) & crate::formats::SUPPORT_RENDER_TARGET == 0 {
                        ok = view_refused("render target", "a format the PC cannot render to", f);
                    }
                }
                if ok {
                    crate::device::state(device).pc.CreateRenderTargetView(pc.as_ref(), d.as_ref().map(|d| d as *const _), handle);
                    let f = d.map(|v| v.Format.0 as u32).filter(|f| *f != 0).or_else(|| pc.as_ref().map(|r| r.GetDesc().Format.0 as u32)).unwrap_or(0);
                    RTV_FORMATS.lock().unwrap().insert(number, f);
                }
                keep_view_resource(KIND_RTV, number, if ok { pc } else { None });
            }
    }));
    unsafe { write_record(dest, KIND_RTV, number) };
}

fn default_depth_view(guest_format: u32, host: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC> {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

    if !matches!(guest_format, 20 | 40 | 45 | 55) || crate::formats::depth_view(host.Format.0 as u32)?.0 != guest_format {
        return None;
    }
    let slices = u32::from(host.DepthOrArraySize);
    if slices == 0 { return None; }
    let (dim, data) = match (host.Dimension, host.SampleDesc.Count > 1, slices == 1) {
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, false, true) => (D3D12_DSV_DIMENSION_TEXTURE1D, D3D12_DEPTH_STENCIL_VIEW_DESC_0 { Texture1D: D3D12_TEX1D_DSV { MipSlice: 0 } }),
        (D3D12_RESOURCE_DIMENSION_TEXTURE1D, false, false) => (D3D12_DSV_DIMENSION_TEXTURE1DARRAY, D3D12_DEPTH_STENCIL_VIEW_DESC_0 { Texture1DArray: D3D12_TEX1D_ARRAY_DSV { MipSlice: 0, FirstArraySlice: 0, ArraySize: slices } }),
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, false, true) => (D3D12_DSV_DIMENSION_TEXTURE2D, D3D12_DEPTH_STENCIL_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_DSV { MipSlice: 0 } }),
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, false, false) => (D3D12_DSV_DIMENSION_TEXTURE2DARRAY, D3D12_DEPTH_STENCIL_VIEW_DESC_0 { Texture2DArray: D3D12_TEX2D_ARRAY_DSV { MipSlice: 0, FirstArraySlice: 0, ArraySize: slices } }),
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, true, true) => (D3D12_DSV_DIMENSION_TEXTURE2DMS, D3D12_DEPTH_STENCIL_VIEW_DESC_0 { Texture2DMS: D3D12_TEX2DMS_DSV::default() }),
        (D3D12_RESOURCE_DIMENSION_TEXTURE2D, true, false) => (D3D12_DSV_DIMENSION_TEXTURE2DMSARRAY, D3D12_DEPTH_STENCIL_VIEW_DESC_0 { Texture2DMSArray: D3D12_TEX2DMS_ARRAY_DSV { FirstArraySlice: 0, ArraySize: slices } }),
        _ => return None,
    };
    Some(D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT(guest_format as i32), ViewDimension: dim, Flags: D3D12_DSV_FLAG_NONE, Anonymous: data })
}

pub unsafe extern "system" fn create_depth_stencil_view(_device: *mut Header, resource: *mut Header, desc: *const windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC, dest: u64) {
    let Some((number, handle)) = allocate(KIND_DSV) else { return };
    note_target_resource(KIND_DSV, number, resource as usize);
    let (resource, desc, hptr) = (resource as usize, unsafe { desc.as_ref() }.copied(), handle.ptr);
    defer(KIND_DSV, number, [resource, 0], Box::new(move || {
        let resource = resource as *mut Header;
        let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: hptr };
        let desc: *const windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC = desc.as_ref().map_or(std::ptr::null(), |d| d as *const _);
            let device = crate::device::device().unwrap();
            unsafe {
                let pc = crate::resource::pc_resource(resource);
                let mut d = desc.as_ref().copied();
                let mut ok = allowed(pc.as_ref(), 0x2, "depth stencil", desc.is_null());
                if ok && d.is_none() {
                    let guest_format = crate::resource::with_live(resource as usize, |s| s.desc.format).unwrap_or(0);
                    d = pc.as_ref().and_then(|r| default_depth_view(guest_format, &r.GetDesc()));
                    if d.is_none() {
                        ok = view_refused("depth stencil", "cannot infer a typed default view", guest_format);
                    }
                }
                if let (true, Some(v)) = (ok, d.as_mut()) {
                    let res = pc.as_ref().map(|r| r.GetDesc().Format.0 as u32).unwrap_or(0);
                    let f = match crate::formats::depth_view(res) {
                        Some((depth, _, _)) => depth,
                        None => crate::formats::view_format(v.Format.0 as u32, res),
                    };
                    v.Format = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(f as i32);
                    if !matches!(f, 20 | 45) {
                        v.Flags = windows::Win32::Graphics::Direct3D12::D3D12_DSV_FLAGS(v.Flags.0 & !2);
                    }
                }
                if ok {
                    crate::device::state(device).pc.CreateDepthStencilView(pc.as_ref(), d.as_ref().map(|d| d as *const _), handle);
                    if let Some(v) = d {
                        DSV_FORMATS.lock().unwrap().insert(number, v.Format.0 as u32);
                    }
                }
                keep_view_resource(KIND_DSV, number, if ok { pc } else { None });
            }
    }));
    unsafe { write_record(dest, KIND_DSV, number) };
}

pub unsafe extern "system" fn copy_descriptors_simple(_device: *mut Header, count: u32, dest: u64, src: u64, heap_type: u32) {
    let stride = crate::device::descriptor_size(heap_type) as usize;
    unsafe { std::ptr::copy(src as *const u8, dest as *mut u8, count as usize * stride) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "system" fn copy_descriptors(
    _device: *mut Header,
    dest_ranges: u32,
    dest_starts: *const u64,
    dest_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    heap_type: u32,
) {
    let stride = crate::device::descriptor_size(heap_type) as usize;
    let size = |p: *const u32, i: usize| if p.is_null() { 1 } else { (unsafe { *p.add(i) }) as usize };
    let (mut di, mut d_off, mut si, mut s_off) = (0usize, 0usize, 0usize, 0usize);
    while di < dest_ranges as usize && si < src_ranges as usize {
        unsafe {
            let d = *dest_starts.add(di) as usize + d_off * stride;
            let s = *src_starts.add(si) as usize + s_off * stride;
            std::ptr::copy(s as *const u8, d as *mut u8, stride);
        }
        d_off += 1;
        s_off += 1;
        if d_off == size(dest_sizes, di) {
            di += 1;
            d_off = 0;
        }
        if s_off == size(src_sizes, si) {
            si += 1;
            s_off = 0;
        }
    }
}

unsafe fn location_of(xdesc: *const u8) -> u64 {
    unsafe { (xdesc.add(40) as *const u64).read_unaligned() }
}

pub unsafe extern "system" fn create_placed_raw_shader_resource_view_x(device: *mut Header, resource_desc: *const crate::resource::ResourceDesc, xdesc: *const u8, dest: u64) {
    unsafe {
        let (Some(rd), false) = (resource_desc.as_ref(), xdesc.is_null()) else { return };
        let r = crate::resource::internal(location_of(xdesc), *rd);
        create_shader_resource_view(device, r, xdesc.cast(), dest);
    }
}

pub unsafe extern "system" fn create_placed_raw_unordered_access_view_x(device: *mut Header, resource_desc: *const crate::resource::ResourceDesc, xdesc: *const u8, dest: u64) {
    unsafe {
        let (Some(rd), false) = (resource_desc.as_ref(), xdesc.is_null()) else { return };
        if (xdesc.add(48) as *const u64).read_unaligned() != 0 {
            static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !ONCE.swap(true, std::sync::atomic::Ordering::Relaxed) {
                crate::trace(format_args!("CreatePlacedRawUnorderedAccessViewX: a counter location given; views are made without counters for now"));
            }
        }
        let r = crate::resource::internal(location_of(xdesc), *rd);
        create_unordered_access_view(device, r, std::ptr::null_mut(), xdesc.cast(), dest);
    }
}

pub unsafe extern "system" fn create_placed_shader_resource_view_x(device: *mut Header, resource: *mut Header, xdesc: *const u8, dest: u64) {
    unsafe { create_shader_resource_view(device, resource, xdesc.cast(), dest) };
}

pub unsafe extern "system" fn create_placed_unordered_access_view_x(device: *mut Header, resource: *mut Header, xdesc: *const u8, dest: u64) {
    unsafe { create_unordered_access_view(device, resource, std::ptr::null_mut(), xdesc.cast(), dest) };
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SamplerDescX {
    pub flags: u32,
    pub filter_mag: u32,
    pub filter_min: u32,
    pub filter_mip: u32,
    pub filter_z: u32,
    pub filter_mode: u32,
    pub address_u: u32,
    pub address_v: u32,
    pub address_w: u32,
    pub min_lod: f32,
    pub max_lod: f32,
    pub mip_lod_bias: f32,
    pub mip_lod_bias_secondary: f32,
    pub max_anisotropy: u32,
    pub anisotropy_bias: f32,
    pub anisotropy_threshold: u32,
    pub comparison_func: u32,
    pub border_color: [f32; 4],
    pub performance_mip: u32,
    pub performance_z: u32,
    pub min_mip_slope_u: u32,
    pub min_mip_offset_u: u32,
    pub min_mip_slope_v_or_w: u32,
    pub min_mip_offset_v_or_w: u32,
}

#[derive(Clone, Copy)]
pub enum SamplerDesc {
    Basic(windows::Win32::Graphics::Direct3D12::D3D12_SAMPLER_DESC),
    Extended(SamplerDescX),
}

static SAMPLER_DESCS: Mutex<Option<std::collections::HashMap<u64, SamplerDesc>>> = Mutex::new(None);

fn keep_sampler_desc(number: u64, desc: Option<SamplerDesc>) {
    let mut all = SAMPLER_DESCS.lock().unwrap();
    let all = all.get_or_insert_with(Default::default);
    if let Some(desc) = desc {
        all.insert(number, desc);
    } else {
        all.remove(&number);
    }
}

pub fn sampler_desc(number: u64) -> Option<SamplerDesc> {
    SAMPLER_DESCS.lock().unwrap().as_ref()?.get(&number).copied()
}

pub fn pc_sampler(x: &SamplerDescX) -> windows::Win32::Graphics::Direct3D12::D3D12_SAMPLER_DESC {
    use windows::Win32::Graphics::Direct3D12::{D3D12_COMPARISON_FUNC, D3D12_FILTER, D3D12_SAMPLER_DESC, D3D12_TEXTURE_ADDRESS_MODE};
    let reduction = match x.filter_mode {
        1 => 2,
        2 => 3,
        _ if x.comparison_func > 1 => 1,
        _ => 0,
    };
    let aniso = x.filter_mag >= 2 || x.filter_min >= 2;
    let filter = if aniso {
        0x55 | (reduction << 7)
    } else {
        let mip = u32::from(x.filter_mip == 2);
        ((x.filter_min & 1) << 4) | ((x.filter_mag & 1) << 2) | mip | (reduction << 7)
    };
    D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER(filter as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(x.address_u as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(x.address_v as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(x.address_w as i32),
        MipLODBias: x.mip_lod_bias,
        MaxAnisotropy: if aniso { x.max_anisotropy.clamp(1, 16) } else { 1 },
        ComparisonFunc: D3D12_COMPARISON_FUNC(if reduction == 1 { x.comparison_func } else { 1 } as i32),
        BorderColor: x.border_color,
        MinLOD: x.min_lod,
        MaxLOD: x.max_lod,
    }
}

pub unsafe extern "system" fn create_sampler_x(_device: *mut Header, desc: *const SamplerDescX, dest: u64) {
    let Some((number, handle)) = allocate(KIND_SAMPLER) else { return };
    let device = crate::device::device().unwrap();
    unsafe {
        if let Some(x) = desc.as_ref() {
            crate::device::state(device).pc.CreateSampler(&pc_sampler(x), handle);
        }
        keep_sampler_desc(number, desc.as_ref().copied().map(SamplerDesc::Extended));
        write_record(dest, KIND_SAMPLER, number);
    }
}

#[derive(Clone, Copy)]
pub enum ViewDesc {
    Srv(D3D12_SHADER_RESOURCE_VIEW_DESC),
    Uav(windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC),
}

unsafe impl Send for ViewDesc {}

static VIEW_DESCS: Mutex<Option<std::collections::HashMap<(u32, u64), (usize, Option<ViewDesc>)>>> = Mutex::new(None);

fn keep_view_desc(kind: u32, number: u64, resource: *mut Header, desc: Option<ViewDesc>) {
    VIEW_DESCS.lock().unwrap().get_or_insert_with(Default::default).insert((kind, number), (resource as usize, desc));
}

pub fn view_desc(kind: u32, number: u64) -> Option<(usize, Option<ViewDesc>)> {
    VIEW_DESCS.lock().unwrap().as_ref().and_then(|m| m.get(&(kind, number)).copied())
}

static BUFFER_VIEWS: Mutex<std::collections::BTreeMap<u64, (u64, u64)>> = Mutex::new(std::collections::BTreeMap::new());

pub fn buffer_view(number: u64) -> Option<(u64, u64)> {
    BUFFER_VIEWS.lock().unwrap().get(&number).copied()
}

static DSV_FORMATS: Mutex<std::collections::BTreeMap<u64, u32>> = Mutex::new(std::collections::BTreeMap::new());

pub fn dsv_format(number: u64) -> Option<u32> {
    make_pending(KIND_DSV, number);
    DSV_FORMATS.lock().unwrap().get(&number).copied()
}

static RTV_FORMATS: Mutex<std::collections::BTreeMap<u64, u32>> = Mutex::new(std::collections::BTreeMap::new());

pub fn rtv_format(number: u64) -> Option<u32> {
    make_pending(KIND_RTV, number);
    RTV_FORMATS.lock().unwrap().get(&number).copied()
}

fn format_bytes(f: u32) -> u64 {
    match f {
        1..=4 => 16,
        5..=8 => 12,
        9..=18 => 8,
        19..=47 => 4,
        48..=59 => 2,
        60..=65 => 1,
        _ => 4,
    }
}

static SRV_RESOURCES: Mutex<std::collections::BTreeMap<u64, usize>> = Mutex::new(std::collections::BTreeMap::new());

pub fn srv_resource(number: u64) -> Option<usize> {
    SRV_RESOURCES.lock().unwrap().get(&number).copied()
}

static BUFFER_FORMATS: Mutex<std::collections::BTreeMap<(u32, u64), (u32, u32)>> = Mutex::new(std::collections::BTreeMap::new());

pub fn buffer_format(kind: u32, number: u64) -> Option<(u32, u32)> {
    BUFFER_FORMATS.lock().unwrap().get(&(kind, number)).copied()
}

static UAV_BUFFER_VIEWS: Mutex<std::collections::BTreeMap<u64, (u64, u64)>> = Mutex::new(std::collections::BTreeMap::new());

pub fn uav_buffer_view(number: u64) -> Option<(u64, u64)> {
    UAV_BUFFER_VIEWS.lock().unwrap().get(&number).copied()
}

static UAV_RESOURCES: Mutex<std::collections::BTreeMap<u64, usize>> = Mutex::new(std::collections::BTreeMap::new());

pub fn uav_resource(number: u64) -> Option<usize> {
    UAV_RESOURCES.lock().unwrap().get(&number).copied()
}

unsafe fn fit_view(v: &mut D3D12_SHADER_RESOURCE_VIEW_DESC, r: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC) -> bool {
    let dims = v.ViewDimension.0;
    if !matches!(dims, 2 | 3 | 4 | 5 | 8 | 9 | 10) {
        return true;
    }
    let mips = r.MipLevels.max(1) as u32;
    let head = unsafe { &mut *(&mut v.Anonymous as *mut _ as *mut [u32; 2]) };
    let (first, count) = (head[0], head[1]);
    let mut changed = false;
    if first >= mips {
        note_fit(dims, first, count, mips, r, "refused");
        return false;
    }
    if count != u32::MAX && first + count > mips {
        head[1] = mips - first;
        changed = true;
    }
    if matches!(dims, 3 | 5) {
        let a = unsafe { &mut *(&mut v.Anonymous as *mut _ as *mut [u32; 4]) };
        let size = r.DepthOrArraySize as u32;
        if a[2] >= size {
            note_fit(dims, first, count, mips, r, "refused (array slice past the end)");
            return false;
        }
        if a[2] + a[3] > size {
            a[3] = size - a[2];
            changed = true;
        }
    }
    if changed {
        note_fit(dims, first, count, mips, r, "cut to the texture");
    }
    true
}

unsafe fn fit_uav(v: &mut windows::Win32::Graphics::Direct3D12::D3D12_UNORDERED_ACCESS_VIEW_DESC, r: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC) -> bool {
    let dims = v.ViewDimension.0;
    let mips = r.MipLevels.max(1) as u32;
    let mut changed = false;
    unsafe {
        match dims {
            1 => {
                let b = &mut v.Anonymous.Buffer;
                let stride = if b.StructureByteStride > 0 { b.StructureByteStride as u64 } else if b.Flags.0 & 1 != 0 { 4 } else { format_bytes(v.Format.0 as u32).max(1) };
                let elements = r.Width / stride;
                if b.Flags.0 & !1 != 0 {
                    note_fit(dims, b.FirstElement as u32, b.NumElements, 0, r, "UAV refused (a buffer view flag the PC does not have)");
                    return false;
                }
                if b.FirstElement >= elements {
                    note_fit(dims, b.FirstElement as u32, b.NumElements, 0, r, "UAV refused (buffer view past the end)");
                    return false;
                }
                if b.FirstElement + b.NumElements as u64 > elements {
                    b.NumElements = (elements - b.FirstElement) as u32;
                    changed = true;
                }
            }
            2 | 4 => {
                let m = *(&v.Anonymous as *const _ as *const u32);
                if m >= mips {
                    note_fit(dims, m, 1, mips, r, "UAV refused (mip slice past the end)");
                    return false;
                }
            }
            3 | 5 => {
                let a = &mut *(&mut v.Anonymous as *mut _ as *mut [u32; 3]);
                let size = r.DepthOrArraySize as u32;
                if a[0] >= mips || a[1] >= size {
                    note_fit(dims, a[0], a[2], mips, r, "UAV refused (mip or array slice past the end)");
                    return false;
                }
                if a[2] == u32::MAX || a[1] + a[2] > size {
                    a[2] = size - a[1];
                    changed = true;
                }
            }
            8 => {
                let a = &mut *(&mut v.Anonymous as *mut _ as *mut [u32; 3]);
                if a[0] >= mips {
                    note_fit(dims, a[0], a[2], mips, r, "UAV refused (mip slice past the end)");
                    return false;
                }
                let depth = (r.DepthOrArraySize as u32 >> a[0]).max(1);
                if a[1] >= depth {
                    note_fit(dims, a[0], a[2], mips, r, "UAV refused (depth slice past the end)");
                    return false;
                }
                if a[2] != u32::MAX && a[1] + a[2] > depth {
                    a[2] = depth - a[1];
                    changed = true;
                }
            }
            _ => {}
        }
    }
    if changed {
        note_fit(dims, 0, 0, mips, r, "UAV cut to the resource");
    }
    true
}

fn note_fit(dims: i32, first: u32, count: u32, mips: u32, r: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC, what: &str) {
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if n < 8 || n.is_power_of_two() {
        crate::warn(format_args!(
            "a shader resource view (dimension {dims}, mips {first}+{count}) of a {}x{}x{} texture with {mips} mips (format {}): {what} (case {})",
            r.Width, r.Height, r.DepthOrArraySize, r.Format.0, n + 1
        ));
    }
}

pub fn counts() -> ([u64; 4], usize, usize, usize) {
    let st = STAGING.lock().unwrap();
    let per = [0, 1, 2, 3].map(|t| st[t].as_ref().map(|s| s.next).unwrap_or(0));
    drop(st);
    let cbvs = CBVS.lock().unwrap().as_ref().map_or(0, |c| c.records.len());
    let srv = PENDING_SRV.lock().unwrap().as_ref().map(|m| m.len()).unwrap_or(0);
    let views = PENDING_VIEWS.lock().unwrap().as_ref().map(|m| m.len()).unwrap_or(0);
    (per, cbvs, srv, views)
}

const SPACE_VIEW: usize = 0;
const SPACE_RTV: usize = 1;
const SPACE_DSV: usize = 2;
const SPACE_CBV: usize = 3;

fn space_of(kind: u32) -> Option<usize> {
    match kind {
        KIND_SRV | KIND_UAV => Some(SPACE_VIEW),
        KIND_RTV => Some(SPACE_RTV),
        KIND_DSV => Some(SPACE_DSV),
        KIND_CBV => Some(SPACE_CBV),
        _ => None,
    }
}

#[derive(Default)]
struct Space {
    generation: Vec<u32>,
    retired: Vec<(u64, u32)>,
    made: u64,
}

static SPACES: Mutex<[Space; 4]> = Mutex::new([const { Space { generation: Vec::new(), retired: Vec::new(), made: 0 } }; 4]);
static EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
static SWEEPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const SWEEP_EVERY: u64 = 1 << 16;

fn generation(space: usize, number: u64) -> u32 {
    SPACES.lock().unwrap()[space].generation.get(number as usize).copied().unwrap_or(0)
}

fn born(space: Option<usize>, number: u64) {
    let Some(sp) = space else { return };
    let due = {
        let mut all = SPACES.lock().unwrap();
        let s = &mut all[sp];
        let n = number as usize;
        if s.generation.len() <= n {
            s.generation.resize(n + 1, 0);
        }
        s.made += 1;
        static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let every = *EVERY.get_or_init(|| std::env::var("BLACKBEBE_SWEEP_EVERY").ok().and_then(|v| v.parse().ok()).filter(|v: &u64| *v > 0).unwrap_or(SWEEP_EVERY));
        s.made % every == 0
    };
    if due {
        sweep();
    }
}

fn note_stale(kind: u32) {
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
        crate::warn(format_args!("a descriptor record of kind {kind} names a number freed since (a copy Blackbebe could not see outlived its view): refused"));
    }
}

fn retire_descriptors(records: impl IntoIterator<Item = (u32, u64)>) {
    let epoch = EPOCH.load(Relaxed);
    let mut all = SPACES.lock().unwrap();
    for (kind, number) in records {
        if let Some(sp) = space_of(kind).filter(|&sp| sp != SPACE_CBV) {
            all[sp].retired.push((number, epoch));
        }
    }
}

pub fn sweep() {
    if SWEEPING.swap(true, Relaxed) {
        return;
    }
    let epoch = EPOCH.fetch_add(1, Relaxed).wrapping_add(1);
    let mut freed = [Vec::new(), Vec::new(), Vec::new()];
    {
        let mut all = SPACES.lock().unwrap();
        for (sp, free) in freed.iter_mut().enumerate() {
            let s = &mut all[sp];
            let mut young = Vec::new();
            for (number, retired) in std::mem::take(&mut s.retired) {
                if epoch.wrapping_sub(retired) < 2 {
                    young.push((number, retired));
                } else if let Some(value) = s.generation.get_mut(number as usize) {
                    *value = value.wrapping_add(1);
                    free.push(number);
                }
            }
            s.retired = young;
        }
    }
    let gone = |sp: usize| freed[sp].iter().copied().collect::<std::collections::HashSet<u64>>();
    let (views, rtvs, dsvs) = (gone(SPACE_VIEW), gone(SPACE_RTV), gone(SPACE_DSV));
    if let Some(m) = PENDING_SRV.lock().unwrap().as_mut() {
        m.retain(|n, _| !views.contains(n));
    }
    if let Some(m) = PENDING_VIEWS.lock().unwrap().as_mut() {
        m.retain(|(k, n), _| !match *k {
            KIND_UAV => views.contains(n),
            KIND_RTV => rtvs.contains(n),
            KIND_DSV => dsvs.contains(n),
            _ => false,
        });
    }
    let mut dropped_views = Vec::new();
    if let Some(m) = VIEW_RESOURCES.lock().unwrap().as_mut() {
        m.retain(|(k, n), v| {
            let remove = match *k {
                KIND_RTV => rtvs.contains(n),
                KIND_DSV => dsvs.contains(n),
                _ => false,
            };
            if remove {
                if let Some(r) = v.take() {
                    dropped_views.push(r);
                }
            }
            !remove
        });
    }
    drop(dropped_views);
    let mut dropped_made = Vec::new();
    if let Some(m) = MADE.lock().unwrap().as_mut() {
        m.retain(|(k, n), v| {
            let remove = matches!(*k, KIND_SRV | KIND_UAV) && views.contains(n);
            if remove {
                if let Some(r) = v.resource.take() {
                    dropped_made.push(r);
                }
            }
            !remove
        });
    }
    drop(dropped_made);
    if let Some(m) = TARGET_RESOURCES.lock().unwrap().as_mut() {
        m.retain(|(k, n), _| !match *k {
            KIND_RTV => rtvs.contains(n),
            KIND_DSV => dsvs.contains(n),
            _ => false,
        });
    }
    SRV_RESOURCES.lock().unwrap().retain(|n, _| !views.contains(n));
    UAV_RESOURCES.lock().unwrap().retain(|n, _| !views.contains(n));
    if let Some(m) = VIEW_DESCS.lock().unwrap().as_mut() {
        m.retain(|(k, n), _| !(matches!(*k, KIND_SRV | KIND_UAV) && views.contains(n)));
    }
    BUFFER_VIEWS.lock().unwrap().retain(|n, _| !views.contains(n));
    UAV_BUFFER_VIEWS.lock().unwrap().retain(|n, _| !views.contains(n));
    BUFFER_FORMATS.lock().unwrap().retain(|(k, n), _| !(matches!(*k, KIND_SRV | KIND_UAV) && views.contains(n)));
    RTV_FORMATS.lock().unwrap().retain(|n, _| !rtvs.contains(n));
    DSV_FORMATS.lock().unwrap().retain(|n, _| !dsvs.contains(n));
    {
        let mut st = STAGING.lock().unwrap();
        for (sp, t) in [(SPACE_VIEW, 0usize), (SPACE_RTV, 2), (SPACE_DSV, 3)] {
            if let Some(s) = st[t].as_mut() {
                s.free.extend(freed[sp].iter().copied());
            }
        }
    }
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, Relaxed) < 10 {
        crate::warn(format_args!(
            "descriptor sweep {epoch}: freed retired views {} RTV {} DSV {}; CBV records remain valid",
            freed[0].len(), freed[1].len(), freed[2].len()
        ));
    }
    SWEEPING.store(false, Relaxed);
}

pub fn release_resource(resource: usize) {
    let mut retired = std::collections::HashSet::new();
    let mut dropped_pending = Vec::new();
    if let Some(m) = PENDING_VIEWS.lock().unwrap().as_mut() {
        let keys: Vec<_> = m.iter().filter(|(_, v)| v.resources.contains(&resource)).map(|(k, _)| *k).collect();
        for key in keys {
            retired.insert(key);
            dropped_pending.push(m.remove(&key).unwrap());
        }
    }
    drop(dropped_pending);
    if let Some(m) = PENDING_SRV.lock().unwrap().as_mut() {
        m.retain(|number, (r, _, _)| {
            if *r != resource { return true; }
            retired.insert((KIND_SRV, *number));
            false
        });
    }
    for (kind, map) in [(KIND_SRV, &SRV_RESOURCES), (KIND_UAV, &UAV_RESOURCES)] {
        map.lock().unwrap().retain(|number, r| {
            if *r != resource { return true; }
            retired.insert((kind, *number));
            false
        });
    }
    if let Some(m) = TARGET_RESOURCES.lock().unwrap().as_mut() {
        m.retain(|id, r| {
            if *r != resource { return true; }
            retired.insert(*id);
            false
        });
    }
    if let Some(m) = VIEW_DESCS.lock().unwrap().as_mut() {
        m.retain(|id, (r, _)| {
            if *r != resource { return true; }
            retired.insert(*id);
            false
        });
    }
    let mut dropped_made = Vec::new();
    if let Some(m) = MADE.lock().unwrap().as_mut() {
        for id in &retired {
            dropped_made.extend(m.remove(id));
        }
    }
    let mut dropped_views = Vec::new();
    if let Some(m) = VIEW_RESOURCES.lock().unwrap().as_mut() {
        for id in &retired {
            dropped_views.extend(m.remove(id));
        }
    }
    drop(dropped_made);
    drop(dropped_views);
    retire_descriptors(retired);
}

#[cfg(test)]
mod default_depth_view_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

    #[test]
    fn typed_depth_defaults_preserve_host_dimension_and_slices() {
        let mut host = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: DXGI_FORMAT(39),
            DepthOrArraySize: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let single = default_depth_view(40, &host).unwrap();
        assert_eq!(single.Format, DXGI_FORMAT(40));
        assert_eq!(single.ViewDimension, D3D12_DSV_DIMENSION_TEXTURE2D);
        assert!(default_depth_view(39, &host).is_none());
        assert!(default_depth_view(45, &host).is_none());
        host.DepthOrArraySize = 3;
        let array = default_depth_view(40, &host).unwrap();
        assert_eq!(array.ViewDimension, D3D12_DSV_DIMENSION_TEXTURE2DARRAY);
        assert_eq!(unsafe { array.Anonymous.Texture2DArray.ArraySize }, 3);
        assert_eq!(unsafe { array.Anonymous.Texture2DArray.MipSlice }, 0);
        host.SampleDesc.Count = 4;
        let ms = default_depth_view(40, &host).unwrap();
        assert_eq!(ms.ViewDimension, D3D12_DSV_DIMENSION_TEXTURE2DMSARRAY);
        assert_eq!(unsafe { ms.Anonymous.Texture2DMSArray.ArraySize }, 3);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_resource_clears_descriptor_maps_and_pending_srv() {
        let fake_res = 0xDEAD_BEEF_1234_usize;
        let num = 999_001_u64;
        PENDING_SRV.lock().unwrap().get_or_insert_with(Default::default).insert(num, (fake_res, None, 0));
        SRV_RESOURCES.lock().unwrap().insert(num, fake_res);
        UAV_RESOURCES.lock().unwrap().insert(num + 1, fake_res);
        TARGET_RESOURCES.lock().unwrap().get_or_insert_with(Default::default).insert((KIND_RTV, num + 2), fake_res);
        VIEW_DESCS.lock().unwrap().get_or_insert_with(Default::default).insert((KIND_SRV, num), (fake_res, None));
        release_resource(fake_res);
        assert!(!PENDING_SRV.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(&num)));
        assert!(!SRV_RESOURCES.lock().unwrap().contains_key(&num));
        assert!(!UAV_RESOURCES.lock().unwrap().contains_key(&(num + 1)));
        assert!(!TARGET_RESOURCES.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(&(KIND_RTV, num + 2))));
        assert!(!VIEW_DESCS.lock().unwrap().as_ref().is_some_and(|m| m.contains_key(&(KIND_SRV, num))));
    }

    #[test]
    #[ignore]
    fn released_guest_view_does_not_invalidate_other_views_of_same_pc_resource() {
        use windows::Win32::Graphics::{Direct3D::D3D_FEATURE_LEVEL_12_0, Direct3D12::*};
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::core::Interface;
        let mut dev: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev) }.unwrap();
        let dev = dev.unwrap();
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1,
            DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default()
        };
        let mut host: Option<ID3D12Resource> = None;
        unsafe { dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut host) }.unwrap();
        let host = host.unwrap();
        let owner = 0xDEAD_BEEF_5520usize;
        for (res, srv, target) in [(owner, 999_020, 999_022), (owner + 1, 999_021, 999_023)] {
            keep_view_desc(KIND_SRV, srv, res as *mut Header, None);
            note_made(KIND_SRV, srv, Made { dim: 1, null: false, srv: None, uav: None, resource: Some(host.clone()) });
            note_target_resource(KIND_RTV, target, res);
            keep_view_resource(KIND_RTV, target, Some(host.clone()));
        }
        release_resource(owner);
        assert!(made(KIND_SRV, 999_020).is_none());
        assert!(view_resource_if_made(KIND_RTV, 999_022).is_none());
        assert_eq!(made(KIND_SRV, 999_021).unwrap().resource.unwrap().as_raw(), host.as_raw());
        assert_eq!(view_resource_if_made(KIND_RTV, 999_023).unwrap().as_raw(), host.as_raw());
        assert_eq!(target_resource(KIND_RTV, 999_023), Some(owner + 1));
        release_resource(owner + 1);
    }

    #[test]
    fn released_resources_cancel_deferred_views_and_counters() {
        let resource = 0xDEAD_BEEF_4444usize;
        let counter = resource + 1;
        let other = resource + 2;
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        for (kind, number, resources) in [
            (KIND_UAV, 999_010, [resource, counter]),
            (KIND_RTV, 999_011, [resource, 0]),
            (KIND_DSV, 999_012, [resource, 0]),
            (KIND_UAV, 999_013, [other, counter]),
        ] {
            let calls = calls.clone();
            defer(kind, number, resources, Box::new(move || { calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }));
        }
        release_resource(resource);
        for (kind, number) in [(KIND_UAV, 999_010), (KIND_RTV, 999_011), (KIND_DSV, 999_012)] {
            make_pending(kind, number);
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(PENDING_VIEWS.lock().unwrap().as_ref().unwrap().contains_key(&(KIND_UAV, 999_013)));
        release_resource(counter);
        make_pending(KIND_UAV, 999_013);
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[test]
    fn identical_cbv_records_keep_their_number_while_different_ranges_do_not_alias() {
        let mut records = CbvRecords::default();
        assert_eq!(records.intern((0x10000, 256)), 0);
        assert_eq!(records.intern((0x10000, 512)), 1);
        assert_eq!(records.intern((0x10000, 256)), 0);
        assert_eq!(records.intern((0x10100, 256)), 2);
        assert_eq!(records.records, [(0x10000, 256), (0x10000, 512), (0x10100, 256)]);
    }

    #[test]
    fn sweep_clears_made_and_companion_metadata_for_dead_slots() {
        let num_view = 700_001_u64;
        let num_dsv = 700_002_u64;
        {
            let mut all = SPACES.lock().unwrap();
            for (sp, n) in [(SPACE_VIEW, num_view as usize), (SPACE_DSV, num_dsv as usize)] {
                if all[sp].generation.len() <= n {
                    all[sp].generation.resize(n + 1, 0);
                }
            }
        }
        note_made(KIND_SRV, num_view, Made { dim: 4, null: true, srv: None, uav: None, resource: None });
        BUFFER_FORMATS.lock().unwrap().insert((KIND_SRV, num_view), (28, 16));
        UAV_BUFFER_VIEWS.lock().unwrap().insert(num_view, (0x1000, 4096));
        TARGET_RESOURCES.lock().unwrap().get_or_insert_with(Default::default).insert((KIND_DSV, num_dsv), 0x1234);
        DSV_FORMATS.lock().unwrap().insert(num_dsv, 45);
        EPOCH.fetch_add(4, Relaxed);
        sweep();
        assert!(made(KIND_SRV, num_view).is_some());
        assert_eq!(dsv_format(num_dsv), Some(45));
        let generation_before = generation(SPACE_VIEW, num_view);
        let mut saved = [0u64; 4];
        unsafe { write_record(saved.as_mut_ptr() as u64, KIND_SRV, num_view) };
        sweep();
        assert_eq!(unsafe { read_record(saved.as_ptr() as u64) }, Some((KIND_SRV, num_view)));
        retire_descriptors([(KIND_SRV, num_view), (KIND_DSV, num_dsv)]);
        EPOCH.fetch_add(4, Relaxed);
        sweep();
        assert_eq!(generation(SPACE_VIEW, num_view), generation_before.wrapping_add(1));
        assert_eq!(unsafe { read_record(saved.as_ptr() as u64) }, None);
        assert!(made(KIND_SRV, num_view).is_none());
        assert!(!BUFFER_FORMATS.lock().unwrap().contains_key(&(KIND_SRV, num_view)));
        assert!(!UAV_BUFFER_VIEWS.lock().unwrap().contains_key(&num_view));
        assert!(target_resource(KIND_DSV, num_dsv).is_none());
        assert!(!DSV_FORMATS.lock().unwrap().contains_key(&num_dsv));
    }
}
