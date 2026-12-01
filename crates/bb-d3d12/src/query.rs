
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, slots};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::{D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE, ID3D12QueryHeap};

pub const SIZE: usize = 24;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct QueryHeapDesc {
    pub heap_type: u32,
    pub count: u32,
    pub node_mask: u32,
}

pub struct State {
    pub desc: QueryHeapDesc,
    pub pc: Option<ID3D12QueryHeap>,
}

pub fn pc_type(console: u32) -> u32 {
    match console {
        7 | 11 => 5,
        9 => 0,
        10 => 1,
        t => t,
    }
}

pub unsafe fn state(heap: *const Header) -> &'static State {
    unsafe { &*((heap as *const u8).add(16) as *const *const State).read() }
}

unsafe fn destroy(this: *mut Header) {
    unsafe {
        drop(Box::from_raw(((this as *const u8).add(16) as *const *mut State).read()));
        object::free_object(this, SIZE);
    }
}

fn kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "ID3D12QueryHeap",
        slots: slots::D3D12_QUERY_HEAP,
        iids: vec![slots::IID_D3D12_OBJECT, slots::IID_D3D12_DEVICE_CHILD, slots::IID_D3D12_PAGEABLE, slots::IID_D3D12_QUERY_HEAP],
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

pub unsafe extern "system" fn create_query_heap(device: *mut Header, desc: *const QueryHeapDesc, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }).copied() else { return crate::E_INVALIDARG };
    let pc_desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE(pc_type(d.heap_type) as i32), Count: d.count, NodeMask: 0 };
    let mut pc: Option<ID3D12QueryHeap> = None;
    let r = unsafe { crate::device::state(device).pc.CreateQueryHeap(&pc_desc, &mut pc) };
    crate::trace(format_args!("CreateQueryHeap(type {}, {} queries) -> {}", d.heap_type, d.count, if r.is_ok() { "ok" } else { "the PC refused it" }));
    let object = object::new_object(table(), SIZE);
    unsafe { ((object as *mut u8).add(16) as *mut *mut State).write(Box::into_raw(Box::new(State { desc: d, pc }))) };
    unsafe { crate::common::hand_out(object, riid, out) }
}

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;

pub static BEGUN: AtomicU64 = AtomicU64::new(0);
pub static ENDED: AtomicU64 = AtomicU64::new(0);
pub static SPLIT: AtomicU64 = AtomicU64::new(0);
pub static RESOLVED: AtomicU64 = AtomicU64::new(0);
pub static COPIED_BACK: AtomicU64 = AtomicU64::new(0);
pub static REFUSED: AtomicU64 = AtomicU64::new(0);
pub static NONZERO: AtomicU64 = AtomicU64::new(0);

fn refuse(why: std::fmt::Arguments) {
    if REFUSED.fetch_add(1, Relaxed) < 8 {
        crate::warn(format_args!("a query call is not made: {why}"));
    }
}

unsafe fn pc_query(heap: *mut Header, ty: u32, what: &str) -> Option<(ID3D12QueryHeap, i32)> {
    if heap.is_null() {
        refuse(format_args!("{what} with no query heap"));
        return None;
    }
    let Some(pc) = (unsafe { state(heap) }).pc.clone() else {
        refuse(format_args!("{what} on a query heap the PC refused"));
        return None;
    };
    if ty > 3 {
        refuse(format_args!("{what} of query type {ty} (stream-out statistics or the console's predication status: no PC form written)"));
        return None;
    }
    Some((pc, ty as i32))
}

pub unsafe extern "system" fn begin_query(list: *mut Header, heap: *mut Header, ty: u32, index: u32) {
    let Some((pc, ty)) = (unsafe { pc_query(heap, ty, "BeginQuery") }) else { return };
    if ty == 2 {
        return;
    }
    let s = unsafe { crate::list::state(list) };
    let mut r = s.rec.lock().unwrap();
    let Some(c) = r.current.clone() else { return };
    unsafe { c.BeginQuery(&pc, D3D12_QUERY_TYPE(ty), index) };
    r.open_queries.push((pc, ty, index));
    BEGUN.fetch_add(1, Relaxed);
    crate::diagnose::removed_at(|| format!("recording BeginQuery (type {ty}, index {index})"));
}

pub unsafe extern "system" fn end_query(list: *mut Header, heap: *mut Header, ty: u32, index: u32) {
    let Some((pc, ty)) = (unsafe { pc_query(heap, ty, "EndQuery") }) else { return };
    let s = unsafe { crate::list::state(list) };
    let mut r = s.rec.lock().unwrap();
    let Some(c) = r.current.clone() else { return };
    let raw = windows::core::Interface::as_raw(&pc);
    let open = r.open_queries.iter().position(|(h, t, i)| windows::core::Interface::as_raw(h) == raw && *t == ty && *i == index);
    match open {
        Some(k) => {
            r.open_queries.remove(k);
        }
        None if ty != 2 => return,
        None => {}
    }
    unsafe { c.EndQuery(&pc, D3D12_QUERY_TYPE(ty), index) };
    ENDED.fetch_add(1, Relaxed);
}

static POOL: std::sync::Mutex<Vec<(ID3D12Resource, u64)>> = std::sync::Mutex::new(Vec::new());

pub fn copy_back(kind: &str) -> bool {
    static MODE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let m = MODE.get_or_init(|| std::env::var("BLACKBEBE_COPY_BACK").unwrap_or_default());
    m == "1" || m == kind
}

pub fn read_back_buffer(bytes: u64) -> Option<ID3D12Resource> {
    let want = bytes.next_multiple_of(65536);
    {
        let mut p = POOL.lock().unwrap();
        if let Some(k) = p.iter().position(|(_, n)| *n == want) {
            return Some(p.swap_remove(k).0);
        }
    }
    let device = crate::device::device()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: want, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    if let Err(e) = unsafe { crate::device::state(device).pc.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut r) } {
        refuse(format_args!("a read-back buffer of {want} bytes: {e}"));
        return None;
    }
    r
}

fn result_bytes(ty: i32) -> u64 {
    if ty == 3 { std::mem::size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>() as u64 } else { 8 }
}

enum ReadbackSource {
    Occlusion { heap: ID3D12QueryHeap, ty: D3D12_QUERY_TYPE, start: u32, count: u32 },
    Buffer { source: ID3D12Resource, offset: u64, rows: ReadbackRows },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadbackRows {
    row_bytes: u64,
    row_pitch: u64,
    rows: u32,
}

impl ReadbackRows {
    pub(crate) fn new(row_bytes: u64, row_pitch: u64, rows: u32) -> Option<Self> {
        (row_bytes > 0 && row_bytes <= row_pitch && rows > 0).then_some(())?;
        (u64::from(rows - 1)).checked_mul(row_pitch)?.checked_add(row_bytes)?;
        Some(Self { row_bytes, row_pitch, rows })
    }

    pub(crate) fn span(self) -> u64 {
        u64::from(self.rows - 1) * self.row_pitch + self.row_bytes
    }

    pub(crate) fn payload(self) -> u64 {
        u64::from(self.rows) * self.row_bytes
    }

    fn ranges(self) -> impl Iterator<Item = (u64, u64)> {
        (0..self.rows).map(move |row| (u64::from(row) * self.row_pitch, self.row_bytes))
    }
}

pub struct GuestReadback {
    source: ReadbackSource,
    bytes: u64,
    address: u64,
    destination: usize,
}

pub(crate) fn enqueue_guest_buffer_readback(
    list: &crate::list::State, destination: *mut Header, source: ID3D12Resource, offset: u64, rows: ReadbackRows
) -> Result<(), String> {
    let dst = unsafe { crate::resource::state(destination) };
    let bytes = rows.span();
    if dst.committed_heap_type != Some(3) || offset.checked_add(bytes).is_none_or(|end| end > dst.desc.width) {
        return Err("buffer is not an explicit READBACK destination or the requested range is invalid".into());
    }
    let address = dst.va.checked_add(offset).filter(|address| address.checked_add(bytes).is_some()).ok_or("READBACK address overflow")?;
    unsafe { object::keep(destination) };
    let work = std::sync::Arc::new(GuestReadback { source: ReadbackSource::Buffer { source, offset, rows }, bytes, address, destination: destination as usize });
    crate::list::insert_guest_readback(list, work)
}

impl Drop for GuestReadback {
    fn drop(&mut self) {
        unsafe { object::unkeep(self.destination as *mut Header) };
    }
}

pub(crate) struct SubmittedGuestReadback {
    work: std::sync::Arc<GuestReadback>,
    buffer: ID3D12Resource,
    _allocator: ID3D12CommandAllocator,
    _list: ID3D12GraphicsCommandList,
}

impl GuestReadback {
    pub(crate) fn submit(self: std::sync::Arc<Self>, queue: &ID3D12CommandQueue) -> Result<SubmittedGuestReadback, String> {
        let device = crate::device::device().ok_or("no device for guest readback")?;
        let dev = unsafe { &crate::device::state(device).pc };
        let queue_type = unsafe { queue.GetDesc() }.Type;
        if queue_type != D3D12_COMMAND_LIST_TYPE_DIRECT {
            return Err("guest readback was submitted outside a direct queue".into());
        }
        let buffer = read_back_buffer(self.bytes).ok_or("no staging buffer for guest readback")?;
        let alloc: ID3D12CommandAllocator = unsafe { dev.CreateCommandAllocator(queue_type) }.map_err(|e| e.to_string())?;
        let list: ID3D12GraphicsCommandList = unsafe { dev.CreateCommandList(0, queue_type, &alloc, None) }.map_err(|e| e.to_string())?;
        unsafe {
            match &self.source {
                ReadbackSource::Occlusion { heap, ty, start, count } => list.ResolveQueryData(heap, *ty, *start, *count, &buffer, 0),
                ReadbackSource::Buffer { source, offset, .. } => {
                    list.ResourceBarrier(&[crate::present::barrier(source, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    list.CopyBufferRegion(&buffer, 0, source, *offset, self.bytes);
                    list.ResourceBarrier(&[crate::present::barrier(source, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
                }
            }
        }
        crate::list::close_piece(&list).map_err(|e| e.to_string())?;
        use windows::core::Interface;
        let command = list.cast::<ID3D12CommandList>().map_err(|e| e.to_string())?;
        unsafe { queue.ExecuteCommandLists(&[Some(command)]) };
        match &self.source {
            ReadbackSource::Occlusion { count, .. } => { RESOLVED.fetch_add(u64::from(*count), Relaxed); }
            ReadbackSource::Buffer { .. } => { crate::draw::READ_BACKS.fetch_add(1, Relaxed); }
        }
        Ok(SubmittedGuestReadback { work: self, buffer, _allocator: alloc, _list: list })
    }
}

impl SubmittedGuestReadback {
    pub(crate) fn complete(self) {
        match &self.work.source {
            ReadbackSource::Buffer { rows, .. } => read_back_rows(self.buffer, *rows, self.work.address),
            ReadbackSource::Occlusion { .. } => read_back(self.buffer, self.work.bytes, self.work.address),
        }
    }
}

pub unsafe extern "system" fn resolve_query_data(list: *mut Header, heap: *mut Header, ty: u32, start: u32, count: u32, dest: *mut Header, offset: u64) {
    let Some((pc, ty)) = (unsafe { pc_query(heap, ty, "ResolveQueryData") }) else { return };
    if dest.is_null() || count == 0 {
        return;
    }
    let (heap_count, d) = unsafe { (state(heap).desc.count, crate::resource::state(dest)) };
    let bytes = count as u64 * result_bytes(ty);
    if start as u64 + count as u64 > heap_count as u64 {
        refuse(format_args!("ResolveQueryData of queries {start}..+{count} of a heap of {heap_count}"));
        return;
    }
    if d.desc.dimension != 1 || offset.checked_add(bytes).is_none_or(|end| end > d.desc.width) {
        refuse(format_args!("ResolveQueryData of {bytes} bytes at {offset} of a destination of {} bytes (dimension {})", d.desc.width, d.desc.dimension));
        return;
    }
    if offset % 8 != 0 {
        refuse(format_args!("ResolveQueryData requires an eight-byte destination offset, got {offset}"));
        return;
    }
    let Some(address) = d.va.checked_add(offset) else { return };
    let s = unsafe { crate::list::state(list) };
    if d.committed_heap_type == Some(3) && matches!(ty, 0 | 1) {
        unsafe { object::keep(dest) };
        let work = std::sync::Arc::new(GuestReadback { source: ReadbackSource::Occlusion { heap: pc, ty: D3D12_QUERY_TYPE(ty), start, count }, bytes, address, destination: dest as usize });
        if let Err(why) = crate::list::insert_guest_readback(s, work) {
            refuse(format_args!("ResolveQueryData for a READBACK buffer: {why}"));
        }
        return;
    }
    if !copy_back("queries") {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            crate::warn(format_args!("query results are not copied back to the title (BLACKBEBE_COPY_BACK=1 or =queries turns it on); first ResolveQueryData: type {ty}, queries {start}..+{count}, {bytes} bytes to title address {:#x}; callers {:x?}", d.va + offset, crate::draw::caller_addresses(8)));
        }
        return;
    }
    let Some(buffer) = read_back_buffer(bytes) else { return };
    if crate::list::with_current(s, |c| unsafe { c.ResolveQueryData(&pc, D3D12_QUERY_TYPE(ty), start, count, &buffer, 0) }).is_none() {
        return;
    }
    RESOLVED.fetch_add(count as u64, Relaxed);
    crate::diagnose::removed_at(|| format!("recording ResolveQueryData (type {ty}, queries {start}..+{count} of {heap_count}, {bytes} bytes)"));
    crate::list::push(list, crate::sched::Op::ReadBack { from: buffer, bytes, dst: address });
}

pub fn read_back(from: ID3D12Resource, bytes: u64, dst: u64) {
    if let Some(rows) = ReadbackRows::new(bytes, bytes, 1) {
        read_back_rows(from, rows, dst);
    }
}

fn read_back_rows(from: ID3D12Resource, rows: ReadbackRows, dst: u64) {
    let Ok(size) = usize::try_from(rows.span()) else { return };
    if dst.checked_add(rows.span()).is_none() {
        return;
    }
    let mut p = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: size };
    if unsafe { from.Map(0, Some(&range), Some(&mut p)) }.is_err() || p.is_null() {
        refuse(format_args!("a read-back buffer could not be mapped"));
        return;
    }
    let page = crate::gpupages::PAGE;
    let mut copied = 0u64;
    let mut nonzero = 0u64;
    for (row_offset, row_bytes) in rows.ranges() {
        let row = unsafe { (p as *const u8).add(row_offset as usize) };
        let mut done = 0u64;
        while done < row_bytes {
            let a = dst + row_offset + done;
            let n = (row_bytes - done).min(page - a % page);
            match crate::gpupages::translate(a) {
                Some(cpu) => {
                    unsafe { std::ptr::copy_nonoverlapping(row.add(done as usize), cpu as *mut u8, n as usize) };
                    copied += n;
                }
                None => refuse(format_args!("readback results for {a:#x}: the title has no memory there")),
            }
            done += n;
        }
        nonzero += (0..row_bytes / 8).filter(|k| unsafe { (row as *const u64).add(*k as usize).read_unaligned() } != 0).count() as u64;
    }
    NONZERO.fetch_add(nonzero, Relaxed);
    COPIED_BACK.fetch_add(copied, Relaxed);
    unsafe { from.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
    let width = unsafe { from.GetDesc() }.Width;
    let mut pool = POOL.lock().unwrap();
    if pool.len() < 64 && width <= 1 << 20 {
        pool.push((from, width));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};

    #[test]
    fn readback_row_hull_excludes_tail_padding_and_tracks_only_payload() {
        let rows = ReadbackRows::new(80, 256, 3).unwrap();
        assert_eq!(rows.span(), 592);
        assert_eq!(rows.payload(), 240);
        assert_eq!(rows.ranges().collect::<Vec<_>>(), vec![(0, 80), (256, 80), (512, 80)]);
        assert!(ReadbackRows::new(257, 256, 1).is_none());
        assert!(ReadbackRows::new(1, u64::MAX, 2).is_none());
        assert!(ReadbackRows::new(1, 256, 0).is_none());
    }

    #[test]
    #[ignore]
    fn guest_occlusion_resolve_publishes_to_committed_readback_without_override() {
        assert!(!copy_back("queries"));
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, crate::S_OK);
        let device = crate::device::device().unwrap();
        let dev = unsafe { &crate::device::state(device).pc };
        let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
        let mut blob = None;
        unsafe { D3D12SerializeRootSignature(&D3D12_ROOT_SIGNATURE_DESC::default(), D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None) }.unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = unsafe { dev.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())) }.unwrap();
        crate::dxc::WAIT_FULLY.with(|w| w.set(true));
        let vs = crate::dxc::compile("float4 main(uint v:SV_VertexID):SV_Position { return float4(v==2 ? 3 : -1, v==1 ? -3 : 1, 0, 1); }", "vs_6_6").unwrap();
        let ps = crate::dxc::compile("float4 main():SV_Target { return 1; }", "ps_6_6").unwrap();
        let code = |b: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: b.as_ptr().cast(), BytecodeLength: b.len() };
        let sample = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0].RenderTargetWriteMask = 15;
        let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
        formats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        let pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())), VS: code(&vs), PS: code(&ps), BlendState: blend, SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE, NumRenderTargets: 1, RTVFormats: formats, SampleDesc: sample, ..Default::default()
        };
        let pso: ID3D12PipelineState = unsafe { dev.CreateGraphicsPipelineState(&pso_desc) }.unwrap();
        drop(std::mem::ManuallyDrop::into_inner(pso_desc.pRootSignature));
        let target_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 8, Height: 8, DepthOrArraySize: 1, MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM, SampleDesc: sample, Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..Default::default()
        };
        let mut target: Option<ID3D12Resource> = None;
        unsafe { dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &target_desc, D3D12_RESOURCE_STATE_RENDER_TARGET, None, &mut target) }.unwrap();
        let target = target.unwrap();
        let rtv_heap: ID3D12DescriptorHeap = unsafe { dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() }) }.unwrap();
        let rtv = unsafe { rtv_heap.GetCPUDescriptorHandleForHeapStart() };
        unsafe { dev.CreateRenderTargetView(&target, None, rtv) };
        let mut heap = std::ptr::null_mut();
        let qdesc = QueryHeapDesc { heap_type: 0, count: 2, node_mask: 0 };
        assert_eq!(unsafe { create_query_heap(device, &qdesc, &slots::IID_D3D12_QUERY_HEAP, &mut heap) }, crate::S_OK);
        let heap = heap.cast::<Header>();
        let mut buffer = std::ptr::null_mut();
        let props = crate::device::HeapProperties { heap_type: 3, cpu_page_property: 0, memory_pool_preference: 0, creation_node_mask: 1, visible_node_mask: 1 };
        let rd = crate::resource::ResourceDesc { dimension: 1, width: 256, height: 1, depth_or_array_size: 1, mip_levels: 1, sample_count: 1, layout: 1, ..Default::default() };
        assert_eq!(unsafe { crate::resource::create_committed_resource(device, &props, 0, &rd, 0x400, std::ptr::null(), &slots::IID_D3D12_RESOURCE, &mut buffer) }, crate::S_OK);
        let buffer = buffer.cast::<Header>();
        let va = unsafe { crate::resource::state(buffer).va } as *mut u64;
        let sentinel = 0xA5A5_71B3_A5A5_71B3u64;
        for i in 0..4 {
            unsafe { va.add(i).write_volatile(sentinel) };
        }
        let desc = crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        let (ops, _allocator) = crate::list::record_indirect(desc, 0, Default::default(), |list| {
            let slot = |name| slots::D3D12_GRAPHICS_COMMAND_LIST8.iter().position(|s| *s == name).unwrap();
            let query = |name| -> unsafe extern "system" fn(*mut Header, *mut Header, u32, u32) {
                unsafe { std::mem::transmute(*(*list).table.add(slot(name))) }
            };
            unsafe {
                query("BeginQuery")(list, heap, 0, 0);
                crate::list::with_current(crate::list::state(list), |c| {
                    c.SetGraphicsRootSignature(&root);
                    c.SetPipelineState(&pso);
                    c.OMSetRenderTargets(1, Some(&rtv), false, None);
                    c.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 8.0, Height: 8.0, MinDepth: 0.0, MaxDepth: 1.0 }]);
                    c.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: 8, bottom: 8 }]);
                    c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                    c.DrawInstanced(3, 1, 0, 0);
                }).unwrap();
                query("EndQuery")(list, heap, 0, 0);
                query("BeginQuery")(list, heap, 0, 1);
                query("EndQuery")(list, heap, 0, 1);
                let resolve: unsafe extern "system" fn(*mut Header, *mut Header, u32, u32, u32, *mut Header, u64) =
                    std::mem::transmute(*(*list).table.add(slot("ResolveQueryData")));
                resolve(list, heap, 0, 0, 2, buffer, 8);
            }
        }).unwrap();
        assert_eq!(ops.iter().filter(|op| matches!(op, crate::sched::Op::GuestReadback(_))).count(), 1);
        let worker = crate::sched::start_on("occlusion-readback-test", queue, dev);
        let (send, receive) = std::sync::mpsc::channel();
        worker.send(crate::sched::Work::Ops(ops));
        worker.send(crate::sched::Work::Then(Box::new(move || send.send(()).unwrap())));
        receive.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        let words = std::array::from_fn::<_, 4, _>(|i| unsafe { va.add(i).read_volatile() });
        assert_eq!(words, [sentinel, 64, 0, sentinel]);
        assert_eq!(RESOLVED.load(Relaxed), 2);
        assert_eq!(COPIED_BACK.load(Relaxed), 16);
        unsafe {
            dev.GetDeviceRemovedReason().unwrap();
            object::unkeep(heap);
            object::unkeep(buffer);
        }
    }
}
