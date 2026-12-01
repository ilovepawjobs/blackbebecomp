
use crate::object::{self, Header, Kind};
use crate::sched::{Op, Value};
use crate::{Guid, HRESULT, S_OK, slots};
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, ID3D12CommandAllocator, ID3D12GraphicsCommandList, ID3D12PipelineState};

pub const SIZE: usize = 1392;
const TYPE_AT: usize = 16;
pub const STATE_AT: usize = 1384;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ListDesc {
    pub list_type: u32,
    pub flags: u32,
    pub node_mask: u32,
    pub resource_barrier_batch_size: u32,
}

pub struct Recording {
    pub allocator: ID3D12CommandAllocator,
    pub console_allocator: usize,
    pub current: Option<ID3D12GraphicsCommandList>,
    pub ops: Vec<Op>,
    pub pipelines: Vec<ID3D12PipelineState>,
    pub bindings: Vec<std::sync::Arc<crate::draw::ComputeBindings>>,
    pub pso: usize,
    pub draw: crate::draw::DrawState,
    pub refresh: Vec<(u64, u64, usize)>,
    pub open_queries: Vec<(windows::Win32::Graphics::Direct3D12::ID3D12QueryHeap, i32, u32)>,
    pub barriers: crate::barriers::Recording,
}

impl Recording {
    fn push_piece(&mut self, c: ID3D12GraphicsCommandList) {
        if !self.refresh.is_empty() {
            let items = std::mem::take(&mut self.refresh);
            self.ops.push(Op::Refresh(items));
        }
        self.ops.push(Op::Pc(std::sync::Arc::new(crate::sched::PcPiece { list: c, _allocator: self.allocator.clone(), pipelines: std::mem::take(&mut self.pipelines), bindings: std::mem::take(&mut self.bindings) })));
    }
}

pub struct State {
    pub desc: ListDesc,
    pub rec: Mutex<Recording>,
}

pub unsafe fn state(list: *const Header) -> &'static State {
    unsafe { &*((list as *const u8).add(STATE_AT) as *const *const State).read() }
}

pub fn is_list(list: *const Header) -> bool {
    matches!(object::kind_of(list).map(|k| k.name), Some("ID3D12GraphicsCommandList") | Some("ID3D12XboxDmaCommandList"))
}

unsafe fn destroy(this: *mut Header) {
    unsafe {
        drop(Box::from_raw(((this as *const u8).add(STATE_AT) as *const *mut State).read()));
        object::free_object(this, SIZE);
    }
}

fn graphics_kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "ID3D12GraphicsCommandList",
        slots: slots::D3D12_GRAPHICS_COMMAND_LIST8,
        iids: vec![
            slots::IID_D3D12_OBJECT,
            slots::IID_D3D12_DEVICE_CHILD,
            slots::IID_D3D12_COMMAND_LIST,
            slots::IID_D3D12_GRAPHICS_COMMAND_LIST,
            slots::IID_D3D12_GRAPHICS_COMMAND_LIST1,
            slots::IID_D3D12_GRAPHICS_COMMAND_LIST2,
            slots::IID_D3D12_GRAPHICS_COMMAND_LIST3,
            slots::IID_D3D12_GRAPHICS_COMMAND_LIST4,
            slots::IID_D3D12_GRAPHICS_COMMAND_LIST5,
            slots::IID_D3D12_GRAPHICS_COMMAND_LIST6,
            slots::IID_D3D12_GRAPHICS_COMMAND_LIST7,
            slots::IID_D3D12_GRAPHICS_COMMAND_LIST8,
        ],
        destroy,
        other: None,
        skip_void: Some(slots::D3D12_GRAPHICS_COMMAND_LIST8_RETURNS),
    })
}

fn dma_kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "ID3D12XboxDmaCommandList",
        slots: slots::D3D12_DMA_COMMAND_LIST,
        iids: vec![slots::IID_D3D12_OBJECT, slots::IID_D3D12_DEVICE_CHILD, slots::IID_D3D12_COMMAND_LIST, slots::IID_D3D12_XBOX_DMA_COMMAND_LIST],
        destroy,
        other: None,
        skip_void: Some(slots::D3D12_DMA_COMMAND_LIST_RETURNS),
    })
}

fn new_piece(list_type: u32, allocator: &ID3D12CommandAllocator) -> Option<ID3D12GraphicsCommandList> {
    let device = crate::device::device()?;
    let r: windows::core::Result<ID3D12GraphicsCommandList> = unsafe { crate::device::state(device).pc.CreateCommandList(0, crate::queue::pc_type(list_type), allocator, None) };
    match r {
        Ok(l) => {
            crate::sched::piece_start(&l);
            if crate::diagnose::dred_on() {
                let n = crate::diagnose::new_piece(windows::core::Interface::as_raw(&l) as usize);
                let _ = unsafe { l.SetName(&windows::core::HSTRING::from(format!("bb-piece-{n}"))) };
            }
            Some(l)
        }
        Err(e) => {
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
                crate::warn(format_args!("a PC command list piece (type {list_type}) was refused: {e}"));
            }
            crate::diagnose::report_removed();
            None
        }
    }
}

pub fn close_piece(c: &ID3D12GraphicsCommandList) -> Result<(), windows::core::Error> {
    close_piece_with(c, &mut Vec::new())
}

fn close_piece_with(c: &ID3D12GraphicsCommandList, open: &mut Vec<(windows::Win32::Graphics::Direct3D12::ID3D12QueryHeap, i32, u32)>) -> Result<(), windows::core::Error> {
    for (heap, ty, index) in open.drain(..) {
        crate::query::SPLIT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        unsafe { c.EndQuery(&heap, windows::Win32::Graphics::Direct3D12::D3D12_QUERY_TYPE(ty), index) };
    }
    let r = unsafe { c.Close() };
    crate::diagnose::removed_after("closing a recorded PC piece");
    if let Err(e) = &r {
        static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n < 10 || n.is_power_of_two() {
            crate::warn(format_args!("a recorded PC piece could not be closed and is dropped (refusal {}): {e}", n + 1));
        }
    }
    r
}

fn split(s: &State) {
    let mut r = s.rec.lock().unwrap();
    if let Some(c) = r.current.take() {
        let mut open = std::mem::take(&mut r.open_queries);
        if close_piece_with(&c, &mut open).is_ok() {
            r.push_piece(c);
        }
    }
    let a = r.allocator.clone();
    r.current = new_piece(s.desc.list_type, &a);
}

pub(crate) fn insert_selector_probe(s: &State, capture: std::sync::Arc<crate::draw::selector_probe::Probe>) {
    let mut r = s.rec.lock().unwrap();
    if r.console_allocator == 0 || !r.open_queries.is_empty() || r.barriers.has_open_transition() || r.barriers.error.is_some() {
        crate::warn(format_args!("gather selector capture dropped on an indirect recording or open query/barrier"));
        return;
    }
    if let Err(why) = insert_between_pieces(s.desc.list_type, &mut r, Op::SelectorProbe(capture)) {
        crate::warn(format_args!("gather selector capture not inserted: {why}"));
    }
}

pub(crate) fn insert_guest_readback(s: &State, work: std::sync::Arc<crate::query::GuestReadback>) -> Result<(), String> {
    let mut r = s.rec.lock().unwrap();
    if s.desc.list_type != 0 || !r.open_queries.is_empty() || r.barriers.has_open_transition() || r.barriers.error.is_some() {
        return Err("guest readback requires a direct list with no open queries or split barriers".into());
    }
    insert_between_pieces(s.desc.list_type, &mut r, Op::GuestReadback(work))
}

pub(crate) fn can_defer_compute(s: &State) -> bool {
    let r = s.rec.lock().unwrap();
    r.console_allocator != 0 && r.current.is_some() && matches!(s.desc.list_type, 0 | 2)
        && r.open_queries.is_empty() && !r.barriers.has_open_transition() && r.barriers.error.is_none()
}

pub(crate) fn insert_compute(s: &State, work: std::sync::Arc<crate::sched::DeferredPiece>) -> Result<(), String> {
    let mut r = s.rec.lock().unwrap();
    if r.console_allocator == 0 || !matches!(s.desc.list_type, 0 | 2) || !r.open_queries.is_empty() || r.barriers.has_open_transition() || r.barriers.error.is_some() {
        return Err("deferred compute requires a direct or compute list without open queries or split barriers".into());
    }
    insert_between_pieces(s.desc.list_type, &mut r, Op::Deferred(work))
}

fn insert_between_pieces(list_type: u32, r: &mut Recording, op: Op) -> Result<(), String> {
    let prior = r.current.take().ok_or("no native list is recording")?;
    if let Err(e) = close_piece(&prior) {
        let why = format!("closing the current native piece: {e}");
        r.barriers.error = Some(why.clone());
        return Err(why);
    }
    let Some(next) = new_piece(list_type, &r.allocator) else {
        let why = "cannot open the next native list after closing the current piece".to_owned();
        r.barriers.error = Some(why.clone());
        return Err(why);
    };
    r.push_piece(prior);
    r.ops.push(op);
    r.current = Some(next);
    Ok(())
}

pub fn with_current<T>(s: &State, f: impl FnOnce(&ID3D12GraphicsCommandList) -> T) -> Option<T> {
    let r = s.rec.lock().unwrap();
    r.current.as_ref().map(f)
}

pub(crate) fn record_pipeline<T>(s: &State, pipeline: &ID3D12PipelineState, record: impl FnOnce(&ID3D12GraphicsCommandList) -> T) -> Option<T> {
    use windows::core::Interface;
    let mut r = s.rec.lock().unwrap();
    if r.current.is_none() {
        return None;
    }
    if !r.pipelines.iter().any(|p| p.as_raw() == pipeline.as_raw()) {
        r.pipelines.push(pipeline.clone());
    }
    r.current.as_ref().map(record)
}

pub(crate) fn retain_compute(s: &State, bindings: std::sync::Arc<crate::draw::ComputeBindings>) {
    let mut r = s.rec.lock().unwrap();
    if !r.bindings.iter().any(|b| std::sync::Arc::ptr_eq(b, &bindings)) {
        r.bindings.push(bindings);
    }
}

unsafe extern "system" fn get_type(this: *mut Header) -> u32 {
    unsafe { state(this).desc.list_type }
}

unsafe extern "system" fn close(this: *mut Header) -> HRESULT {
    let s = unsafe { state(this) };
    let mut r = s.rec.lock().unwrap();
    let invalid = r.barriers.error.is_some();
    if let Some(c) = r.current.take() {
        let mut open = std::mem::take(&mut r.open_queries);
        if let Err(e) = close_piece_with(&c, &mut open) {
            return e.code().0;
        }
        if !invalid {
            r.push_piece(c);
        }
    }
    if invalid {
        r.ops.clear();
        r.barriers.resources.clear();
        return crate::E_INVALIDARG;
    }
    if !r.barriers.resources.is_empty() {
        let resources = r.barriers.resources.clone();
        r.ops.push(Op::Retain(resources));
    }
    S_OK
}

unsafe extern "system" fn reset(this: *mut Header, allocator: *mut Header, initial: *mut Header) -> HRESULT {
    unsafe { reset_recording(this, allocator, initial, false) }
}

unsafe fn reset_recording(this: *mut Header, allocator: *mut Header, initial: *mut Header, minimal: bool) -> HRESULT {
    if allocator.is_null() {
        crate::warn(format_args!("command list Reset without an allocator: E_INVALIDARG"));
        return crate::E_INVALIDARG;
    }
    let (s, a) = unsafe { (state(this), crate::allocator::state(allocator).pc.clone()) };
    let mut r = s.rec.lock().unwrap();
    if let Some(c) = r.current.take() {
        let mut open = std::mem::take(&mut r.open_queries);
        let _ = close_piece_with(&c, &mut open);
    }
    r.ops.clear();
    r.pipelines.clear();
    r.bindings.clear();
    r.refresh.clear();
    r.open_queries.clear();
    r.barriers = Default::default();
    if !minimal {
        r.draw = Default::default();
    }
    if !minimal || !initial.is_null() {
        r.pso = initial as usize;
    }
    r.current = new_piece(s.desc.list_type, &a);
    r.allocator = a;
    r.console_allocator = allocator as usize;
    if r.current.is_some() { S_OK } else { crate::E_FAIL }
}

unsafe extern "system" fn reset_x(this: *mut Header, allocator: *mut Header, initial: *mut Header, flags: u32) -> HRESULT {
    if flags & !1 != 0 { return crate::E_INVALIDARG; }
    if flags & 1 != 0 {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            crate::warn(format_args!("ResetX MINIMAL_STATE: state inheritance from the preceding submitted list is not modeled"));
        }
    }
    unsafe { reset_recording(this, allocator, initial, flags & 1 != 0) }
}

unsafe extern "system" fn sync_top(this: *mut Header, flags: u32, control: u32, address: u64, bytes: usize) {
    let params = crate::barriers::SyncParams { flags, control, address, bytes: bytes as u64 };
    if let Err(error) = crate::barriers::synchronize(this, crate::barriers::Pipe::Top, params) {
        crate::barriers::fail(this, error);
    }
}

unsafe extern "system" fn sync_bottom(this: *mut Header, flags: u32, control: u32, address: u64, bytes: usize) {
    let params = crate::barriers::SyncParams { flags, control, address, bytes: bytes as u64 };
    if let Err(error) = crate::barriers::synchronize(this, crate::barriers::Pipe::Bottom, params) {
        crate::barriers::fail(this, error);
    }
}

unsafe extern "system" fn flush_pipeline(this: *mut Header, flags: u32, address: u64, bytes: usize) {
    if let Err(error) = crate::barriers::flush(this, flags, address, bytes as u64) {
        crate::barriers::fail(this, error);
    }
}

unsafe extern "system" fn resource_barrier(this: *mut Header, count: u32, barriers: *const crate::barriers::ResourceBarrier) -> u64 {
    BARRIERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match unsafe { crate::barriers::legacy(this, count, barriers, 0) } {
        Ok(summary) => crate::barriers::actions(summary),
        Err(error) => { crate::barriers::fail(this, error); 0 }
    }
}

unsafe extern "system" fn resource_barrier_x(this: *mut Header, count: u32, barriers: *const crate::barriers::ResourceBarrier, flags: u32, actions: *mut crate::barriers::SummaryActions) {
    BARRIERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let summary = match unsafe { crate::barriers::legacy(this, count, barriers, flags) } {
        Ok(summary) => summary,
        Err(error) => { crate::barriers::fail(this, error); Default::default() }
    };
    if !actions.is_null() {
        unsafe { actions.write(summary) };
    }
}

pub static BARRIERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn push(this: *mut Header, op: Op) {
    let s = unsafe { state(this) };
    let mut r = s.rec.lock().unwrap();
    if let Some(c) = r.current.take() {
        let mut open = std::mem::take(&mut r.open_queries);
        if close_piece_with(&c, &mut open).is_ok() {
            r.push_piece(c);
        }
    }
    r.ops.push(op);
    let a = r.allocator.clone();
    r.current = new_piece(s.desc.list_type, &a);
}

fn value_of_bop(value: u64, bytes: u8, flags: u32) -> Value {
    if bytes != 8 {
        return Value::Plain(value);
    }
    match flags & 0x3 {
        0x1 => Value::GpuTimestamp,
        0x2 => Value::SystemTimestamp,
        _ => Value::Plain(value),
    }
}

fn value_of_top(value: u64, bytes: u8, flags: u32) -> Value {
    if bytes != 8 {
        return Value::Plain(value);
    }
    match flags & 0xc {
        0x4 => Value::GpuTimestamp,
        0x8 => Value::SystemTimestamp,
        _ => Value::Plain(value),
    }
}

#[cfg(test)]
mod timestamp_value_tests {
    use super::{value_of_bop, value_of_top, Value};

    #[test]
    fn bottom_of_pipe_flags_select_their_clock_domain() {
        assert!(matches!(value_of_bop(7, 8, 0), Value::Plain(7)));
        assert!(matches!(value_of_bop(7, 8, 1), Value::GpuTimestamp));
        assert!(matches!(value_of_bop(7, 8, 2), Value::SystemTimestamp));
        assert!(matches!(value_of_bop(7, 4, 1), Value::Plain(7)));
    }

    #[test]
    fn top_of_pipe_flags_select_their_clock_domain() {
        assert!(matches!(value_of_top(7, 8, 0), Value::Plain(7)));
        assert!(matches!(value_of_top(7, 8, 4), Value::GpuTimestamp));
        assert!(matches!(value_of_top(7, 8, 8), Value::SystemTimestamp));
        assert!(matches!(value_of_top(7, 8, 3), Value::Plain(7)));
        assert!(matches!(value_of_top(7, 4, 4), Value::Plain(7)));
    }
}

unsafe extern "system" fn write32_bop(this: *mut Header, address: u64, value: u32, flush: u32, flags: u32) {
    crate::sched::queue_trace(format_args!("list {this:p} bottom-of-pipe write32: {address:#x} = {value:#x}, flush {flush:#x}, flags {flags:#x}"));
    if let Err(error) = crate::barriers::flush(this, flush, 0, crate::barriers::RANGE_ALL) {
        crate::barriers::fail(this, error);
    }
    push(this, Op::Write { address, value: value_of_bop(value as u64, 4, flags), bytes: 4, flags, confirm: false });
}

unsafe extern "system" fn write64_bop(this: *mut Header, address: u64, value: u64, flush: u32, flags: u32) {
    crate::sched::queue_trace(format_args!("list {this:p} bottom-of-pipe write64: {address:#x} = {value:#x}, flush {flush:#x}, flags {flags:#x}"));
    if let Err(error) = crate::barriers::flush(this, flush, 0, crate::barriers::RANGE_ALL) {
        crate::barriers::fail(this, error);
    }
    push(this, Op::Write { address, value: value_of_bop(value, 8, flags), bytes: 8, flags, confirm: false });
}

unsafe extern "system" fn write32_bop2(this: *mut Header, address: u64, value: u32, sync: u32, control: u32, flags: u32) {
    crate::sched::queue_trace(format_args!("list {this:p} bottom-of-pipe write32x2: {address:#x} = {value:#x}, sync {sync:#x}, control {control:#x}, flags {flags:#x}"));
    let params = crate::barriers::SyncParams { flags: sync, control, address: 0, bytes: crate::barriers::RANGE_ALL };
    if let Err(error) = crate::barriers::synchronize(this, crate::barriers::Pipe::Bottom, params) {
        crate::barriers::fail(this, error);
    }
    push(this, Op::Write { address, value: value_of_bop(value as u64, 4, flags), bytes: 4, flags, confirm: false });
}

unsafe extern "system" fn write64_bop2(this: *mut Header, address: u64, value: u64, sync: u32, control: u32, flags: u32) {
    crate::sched::queue_trace(format_args!("list {this:p} bottom-of-pipe write64x2: {address:#x} = {value:#x}, sync {sync:#x}, control {control:#x}, flags {flags:#x}"));
    let params = crate::barriers::SyncParams { flags: sync, control, address: 0, bytes: crate::barriers::RANGE_ALL };
    if let Err(error) = crate::barriers::synchronize(this, crate::barriers::Pipe::Bottom, params) {
        crate::barriers::fail(this, error);
    }
    push(this, Op::Write { address, value: value_of_bop(value, 8, flags), bytes: 8, flags, confirm: false });
}

unsafe extern "system" fn write32_top(this: *mut Header, address: u64, value: u32, flags: u32) {
    crate::sched::queue_trace(format_args!("list {this:p} top-of-pipe write32: {address:#x} = {value:#x}, flags {flags:#x}"));
    push(this, Op::Write { address, value: value_of_top(value as u64, 4, flags), bytes: 4, flags, confirm: flags & 1 != 0 });
}

unsafe extern "system" fn write64_top(this: *mut Header, address: u64, value: u64, flags: u32) {
    crate::sched::queue_trace(format_args!("list {this:p} top-of-pipe write64: {address:#x} = {value:#x}, flags {flags:#x}"));
    push(this, Op::Write { address, value: value_of_top(value, 8, flags), bytes: 8, flags, confirm: flags & 1 != 0 });
}

unsafe extern "system" fn write32_bos(this: *mut Header, address: u64, value: u32, stage: u32) {
    crate::sched::queue_trace(format_args!("list {this:p} bottom-of-shader write32: {address:#x} = {value:#x}, stage {stage}"));
    push(this, Op::Write { address, value: Value::Plain(value as u64), bytes: 4, flags: 0, confirm: false });
}

unsafe extern "system" fn wait32(this: *mut Header, address: u64, func: u32, reference: u32, mask: u32, flags: u32) {
    crate::sched::queue_trace(format_args!("list {this:p} wait32: {address:#x}, func {func}, reference {reference:#x}, mask {mask:#x}, flags {flags:#x}"));
    push(this, Op::Wait { address, func, reference: reference as u64, mask: mask as u64, bytes: 4, flags });
}

unsafe extern "system" fn wait64(this: *mut Header, address: u64, func: u32, reference: u64, flags: u32) {
    crate::sched::queue_trace(format_args!("list {this:p} wait64: {address:#x}, func {func}, reference {reference:#x}, flags {flags:#x}"));
    push(this, Op::Wait { address, func, reference, mask: u64::MAX, bytes: 8, flags });
}

unsafe extern "system" fn clear_render_target_view(this: *mut Header, rtv: u64, color: *const [f32; 4], rect_count: u32, rects: *const windows::Win32::Foundation::RECT) {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET};
    unsafe {
        let Some((kind, number)) = crate::descriptors::read_record(rtv) else { return };
        if kind != crate::descriptors::KIND_RTV || color.is_null() {
            return;
        }
        let (Some(handle), Some(res)) = (crate::descriptors::handle(kind, number), crate::descriptors::view_resource(kind, number)) else { return };
        let rects = if rects.is_null() || rect_count == 0 { None } else { Some(std::slice::from_raw_parts(rects, rect_count as usize)) };
        let c = *color;
        if std::env::var_os("BLACKBEBE_TRACE_PRESENTS").is_some() {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 60 {
                crate::warn(format_args!("clear rtv record {number} to {c:?}"));
            }
        }
        with_current(state(this), |l| {
            l.ResourceBarrier(&[crate::present::barrier(&res, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            l.ClearRenderTargetView(handle, &c, rects);
            crate::sched::piece_other(windows::core::Interface::as_raw(l) as usize, "ClearRenderTargetView", 1);
            l.ResourceBarrier(&[crate::present::barrier(&res, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COMMON)]);
        });
        CLEARS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

unsafe extern "system" fn clear_depth_stencil_view(this: *mut Header, dsv: u64, flags: u32, depth: f32, stencil: u8, rect_count: u32, rects: *const windows::Win32::Foundation::RECT) {
    use windows::Win32::Graphics::Direct3D12::{D3D12_CLEAR_FLAGS, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_DEPTH_WRITE};
    unsafe {
        let Some((kind, number)) = crate::descriptors::read_record(dsv) else { return };
        if kind != crate::descriptors::KIND_DSV {
            return;
        }
        let (Some(handle), Some(res)) = (crate::descriptors::handle(kind, number), crate::descriptors::view_resource(kind, number)) else { return };
        let has_stencil = matches!(crate::descriptors::dsv_format(number), Some(20 | 45));
        let f = if has_stencil { flags & 3 } else { flags & 1 };
        if f == 0 {
            return;
        }
        let rects = if rects.is_null() || rect_count == 0 { None } else { Some(std::slice::from_raw_parts(rects, rect_count as usize)) };
        with_current(state(this), |l| {
            l.ResourceBarrier(&[crate::present::barrier(&res, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_DEPTH_WRITE)]);
            l.ClearDepthStencilView(handle, D3D12_CLEAR_FLAGS(f as i32), depth, stencil, rects);
            crate::sched::piece_other(windows::core::Interface::as_raw(l) as usize, "ClearDepthStencilView", 1);
            l.ResourceBarrier(&[crate::present::barrier(&res, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COMMON)]);
        });
    }
}

pub static CLEARS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

unsafe extern "system" fn marker(_this: *mut Header) {}

fn graphics_slot(name: &str) -> usize {
    slots::D3D12_GRAPHICS_COMMAND_LIST8.iter().position(|s| *s == name).unwrap_or_else(|| panic!("no list slot {name}"))
}

fn dma_slot(name: &str) -> usize {
    slots::D3D12_DMA_COMMAND_LIST.iter().position(|s| *s == name).unwrap_or_else(|| panic!("no DMA list slot {name}"))
}

unsafe extern "system" fn set_pipeline_state(this: *mut Header, pso: *mut Header) {
    unsafe { state(this) }.rec.lock().unwrap().pso = pso as usize;
    crate::draw::prepare_compute(pso, true);
}

fn census_draw(this: *mut Header, dispatch: bool) {
    let pso = unsafe { state(this) }.rec.lock().unwrap().pso;
    crate::census::draw(pso, dispatch);
}

unsafe extern "system" fn draw_instanced(this: *mut Header, v: u32, i: u32, sv: u32, si: u32) {
    census_draw(this, false);
    crate::draw::draw(this, false, v, i, sv, 0, si);
}
unsafe extern "system" fn draw_indexed_instanced(this: *mut Header, c: u32, i: u32, s: u32, b: i32, si: u32) {
    census_draw(this, false);
    crate::draw::draw(this, true, c, i, s, b, si);
}

unsafe extern "system" fn set_descriptor_heaps(this: *mut Header, n: u32, heaps: *const *mut Header) {
    unsafe { crate::draw::set_descriptor_heaps(this, n, heaps) };
}

unsafe extern "system" fn driver_hint_x(_this: *mut Header, feature: u64, value: u64) -> u64 {
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
        crate::trace(format_args!("DriverHintX(feature {feature}, value {value}): nothing to do on the PC"));
    }
    0
}

unsafe extern "system" fn allocate_from_command_allocator_x(this: *mut Header, size: u32, align: u32) -> *mut c_void {
    let a = unsafe { state(this) }.rec.lock().unwrap().console_allocator;
    if a == 0 {
        return std::ptr::null_mut();
    }
    let p = unsafe { crate::allocator::state(a as *const Header) }.arena.lock().unwrap().alloc(size as usize, align as usize);
    p.map_or(std::ptr::null_mut(), |p| p as *mut c_void)
}

unsafe extern "system" fn copy_memory_to_memory_x(this: *mut Header, dst: u64, src: u64, bytes: u64, _flags: u32) {
    if bytes > 0 {
        push(this, Op::Copy { dst, src, bytes });
    }
}

unsafe extern "system" fn copy_buffer_region(this: *mut Header, dst: *mut Header, dst_offset: u64, src: *mut Header, src_offset: u64, bytes: u64) {
    if dst.is_null() || src.is_null() || bytes == 0 {
        return;
    }
    let (d, s) = unsafe { (crate::resource::state(dst), crate::resource::state(src)) };
    if d.desc.dimension != crate::resource::DIMENSION_BUFFER || s.desc.dimension != crate::resource::DIMENSION_BUFFER ||
        dst_offset.checked_add(bytes).is_none_or(|end| end > d.desc.width) ||
        src_offset.checked_add(bytes).is_none_or(|end| end > s.desc.width) {
        crate::warn(format_args!("CopyBufferRegion: byte range outside a buffer ({src_offset:#x} -> {dst_offset:#x}, {bytes} bytes)"));
        return;
    }
    if crate::draw::gpu_written(dst) || crate::draw::gpu_written(src) {
        crate::draw::copy_buffer_region_gpu(this, dst, dst_offset, src, src_offset, bytes);
    } else if let (Some(dst), Some(src)) = (d.va.checked_add(dst_offset), s.va.checked_add(src_offset)) {
        push(this, Op::Copy { dst, src, bytes });
    }
}
unsafe extern "system" fn dispatch(this: *mut Header, x: u32, y: u32, z: u32) {
    census_draw(this, true);
    crate::draw::dispatch(this, x, y, z);
}
unsafe extern "system" fn dispatch_x(this: *mut Header, x: u32, y: u32, z: u32, flags: u32) {
    census_draw(this, true);
    crate::draw::dispatch_x(this, x, y, z, flags);
}
unsafe extern "system" fn barrier(this: *mut Header, groups: u32, barrier_groups: *const crate::barriers::Group) {
    BARRIERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Err(error) = unsafe { crate::barriers::enhanced(this, groups, barrier_groups) } {
        crate::barriers::fail(this, error);
    }
}
unsafe extern "system" fn copy_texture_region_x(this: *mut Header, dst: *const crate::draw::CopyLocation, x: u32, y: u32, z: u32, src: *const crate::draw::CopyLocation, src_box: *const D3D12_BOX, flags: u32) {
    unsafe {
        if let (Some(d), Some(s)) = (dst.as_ref(), src.as_ref()) {
            crate::draw::copy_texture_region(this, d, x, y, z, s, src_box.as_ref(), flags);
        }
    }
}
unsafe extern "system" fn copy_texture_region(this: *mut Header, dst: *const crate::draw::CopyLocation, x: u32, y: u32, z: u32, src: *const crate::draw::CopyLocation, src_box: *const D3D12_BOX) {
    unsafe { copy_texture_region_x(this, dst, x, y, z, src, src_box, 0) };
}
unsafe extern "system" fn copy_resource(this: *mut Header, dst: *mut Header, src: *mut Header) {
    unsafe { copy_resource_x(this, dst, src, 0) };
}
unsafe extern "system" fn copy_resource_x(this: *mut Header, dst: *mut Header, src: *mut Header, flags: u32) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let (d, s) = unsafe { (crate::resource::state(dst), crate::resource::state(src)) };
    match (d.desc.dimension == 1, s.desc.dimension == 1) {
        (true, true) if !crate::draw::gpu_written(dst) && !crate::draw::gpu_written(src) => push(this, Op::Copy { dst: d.va, src: s.va, bytes: s.desc.width.min(d.desc.width) }),
        (true, true) => crate::draw::copy_buffer_gpu(this, dst, src),
        (false, false) => crate::draw::copy_resource(this, dst, src, flags),
        _ => {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                crate::warn(format_args!("CopyResourceX between a buffer and a texture (D3D12 has no such copy): not made"));
            }
        }
    }
}
unsafe extern "system" fn dispatch_mesh(this: *mut Header, x: u32, y: u32, z: u32) {
    if y != 1 || z != 1 {
        static REPORTED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if REPORTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
            let pso = unsafe { state(this) }.rec.lock().unwrap().pso;
            crate::warn(format_args!("DispatchMesh(list {this:p}, raw [{x:#010x}, {y:#010x}, {z:#010x}]), pipeline {pso:#x}"));
        }
    }
    census_draw(this, false);
    crate::draw::dispatch_mesh(this, x, y, z, 0, 0);
}
unsafe extern "system" fn dispatch_mesh_x(this: *mut Header, x: u32, flags: u64, _indirect: u64, payload: u64) {
    census_draw(this, false);
    crate::draw::dispatch_mesh(this, x, 1, 1, flags, payload);
}
unsafe extern "system" fn execute_indirect(this: *mut Header, sig: *mut Header, max: u32, args: *mut Header, ao: u64, count: *mut Header, co: u64) {
    if max == 0 {
        return;
    }
    match unsafe { crate::indirect::Call::capture(this, sig, max, args, ao, count, co) } {
        Ok(call) => {
            census_draw(this, call.compute());
            push(this, Op::Indirect(std::sync::Arc::new(call)));
        }
        Err(why) => crate::warn(format_args!("ExecuteIndirect: {why}")),
    }
}

fn graphics_table() -> *const usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| {
        let mut w = crate::common::object_slots();
        w.push((7, crate::common::get_device as *const () as usize));
        for (name, f) in [
            ("GetType", get_type as *const () as usize),
            ("Close", close as *const () as usize),
            ("Reset", reset as *const () as usize),
            ("ResetX", reset_x as *const () as usize),
            ("ResourceBarrier", resource_barrier as *const () as usize),
            ("ResourceBarrierX", resource_barrier_x as *const () as usize),
            ("SyncBottomOfPipeX", sync_bottom as *const () as usize),
            ("SyncTopOfPipeX", sync_top as *const () as usize),
            ("FlushPipelineX", flush_pipeline as *const () as usize),
            ("Write32BitValueBottomOfPipeX", write32_bop as *const () as usize),
            ("Write64BitValueBottomOfPipeX", write64_bop as *const () as usize),
            ("Write32BitValueBottomOfPipe2X", write32_bop2 as *const () as usize),
            ("Write64BitValueBottomOfPipe2X", write64_bop2 as *const () as usize),
            ("Write32BitValueTopOfPipeX", write32_top as *const () as usize),
            ("Write64BitValueTopOfPipeX", write64_top as *const () as usize),
            ("Write32BitValueBottomOfShaderX", write32_bos as *const () as usize),
            ("Wait32BitValueX", wait32 as *const () as usize),
            ("Wait64BitValueX", wait64 as *const () as usize),
            ("ClearRenderTargetView", clear_render_target_view as *const () as usize),
            ("ClearDepthStencilView", clear_depth_stencil_view as *const () as usize),
            ("OMSetStencilRef", crate::draw::om_set_stencil_ref as *const () as usize),
            ("OMSetDepthBounds", crate::draw::om_set_depth_bounds as *const () as usize),
            ("OMSetDepthBoundsX", crate::draw::om_set_depth_bounds as *const () as usize),
            ("OMSetBlendFactor", crate::draw::om_set_blend_factor as *const () as usize),
            ("BeginQuery", crate::query::begin_query as *const () as usize),
            ("EndQuery", crate::query::end_query as *const () as usize),
            ("ResolveQueryData", crate::query::resolve_query_data as *const () as usize),
            ("SetPipelineState", set_pipeline_state as *const () as usize),
            ("DrawInstanced", draw_instanced as *const () as usize),
            ("DrawIndexedInstanced", draw_indexed_instanced as *const () as usize),
            ("Dispatch", dispatch as *const () as usize),
            ("DispatchX", dispatch_x as *const () as usize),
            ("Barrier", barrier as *const () as usize),
            ("CopyTextureRegion", copy_texture_region as *const () as usize),
            ("CopyTextureRegionX", copy_texture_region_x as *const () as usize),
            ("CopyResource", copy_resource as *const () as usize),
            ("CopyResourceX", copy_resource_x as *const () as usize),
            ("DispatchMesh", dispatch_mesh as *const () as usize),
            ("DispatchMeshX", dispatch_mesh_x as *const () as usize),
            ("CopyMemoryToMemoryX", copy_memory_to_memory_x as *const () as usize),
            ("DriverHintX", driver_hint_x as *const () as usize),
            ("AllocateFromCommandAllocatorX", allocate_from_command_allocator_x as *const () as usize),
            ("CopyBufferRegion", copy_buffer_region as *const () as usize),
            ("ExecuteIndirect", execute_indirect as *const () as usize),
            ("SetDescriptorHeaps", set_descriptor_heaps as *const () as usize),
            ("SetGraphicsRootSignature", crate::draw::set_graphics_root_signature as *const () as usize),
            ("SetGraphicsRootDescriptorTable", crate::draw::set_graphics_root_descriptor_table as *const () as usize),
            ("SetGraphicsRoot32BitConstant", crate::draw::set_graphics_root_32bit_constant as *const () as usize),
            ("SetGraphicsRoot32BitConstants", crate::draw::set_graphics_root_32bit_constants as *const () as usize),
            ("SetGraphicsRootConstantBufferView", crate::draw::set_graphics_root_address as *const () as usize),
            ("SetGraphicsRootShaderResourceView", crate::draw::set_graphics_root_address as *const () as usize),
            ("SetGraphicsRootUnorderedAccessView", crate::draw::set_graphics_root_address as *const () as usize),
            ("IASetPrimitiveTopology", crate::draw::ia_set_primitive_topology as *const () as usize),
            ("IASetVertexBuffers", crate::draw::ia_set_vertex_buffers as *const () as usize),
            ("IASetIndexBuffer", crate::draw::ia_set_index_buffer as *const () as usize),
            ("RSSetViewports", crate::draw::rs_set_viewports as *const () as usize),
            ("RSSetScissorRects", crate::draw::rs_set_scissor_rects as *const () as usize),
            ("OMSetRenderTargets", crate::draw::om_set_render_targets as *const () as usize),
            ("SetComputeRootSignature", crate::draw::set_compute_root_signature as *const () as usize),
            ("SetComputeRootDescriptorTable", crate::draw::set_compute_root_descriptor_table as *const () as usize),
            ("SetComputeRoot32BitConstant", crate::draw::set_compute_root_32bit_constant as *const () as usize),
            ("SetComputeRoot32BitConstants", crate::draw::set_compute_root_32bit_constants as *const () as usize),
            ("SetComputeRootConstantBufferView", crate::draw::set_compute_root_address as *const () as usize),
            ("SetComputeRootShaderResourceView", crate::draw::set_compute_root_address as *const () as usize),
            ("SetComputeRootUnorderedAccessView", crate::draw::set_compute_root_address as *const () as usize),
        ] {
            w.push((graphics_slot(name), f));
        }
        for m in ["SetMarker", "BeginEvent", "EndEvent", "InsertGpuMarker", "InsertTimingMarker"] {
            w.push((graphics_slot(m), marker as *const () as usize));
        }
        object::table(graphics_kind(), &w) as usize
    }) as *const usize
}

fn dma_table() -> *const usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| {
        let mut w = crate::common::object_slots();
        w.push((7, crate::common::get_device as *const () as usize));
        for (name, f) in [
            ("GetType", get_type as *const () as usize),
            ("Close", close as *const () as usize),
            ("Reset", reset as *const () as usize),
            ("Write64BitValueBottomOfPipeX", write64_bop as *const () as usize),
            ("Wait64BitValueX", wait64 as *const () as usize),
        ] {
            w.push((dma_slot(name), f));
        }
        for m in ["SetMarker", "BeginEvent", "EndEvent", "InsertGpuMarker", "InsertTimingMarker"] {
            w.push((dma_slot(m), marker as *const () as usize));
        }
        object::table(dma_kind(), &w) as usize
    }) as *const usize
}

pub unsafe extern "system" fn create_command_list_x(
    _device: *mut Header,
    desc: *const ListDesc,
    allocator: *mut Header,
    initial: *mut Header,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }).copied() else { return crate::E_INVALIDARG };
    if allocator.is_null() {
        return crate::E_INVALIDARG;
    }
    let a = unsafe { crate::allocator::state(allocator).pc.clone() };
    let Some(piece) = new_piece(d.list_type, &a) else { return crate::E_FAIL };
    static MADE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
        crate::trace(format_args!("CreateCommandListX(type {}, flags {:#x}, barrier batch {})", d.list_type, d.flags, d.resource_barrier_batch_size));
    }
    let table = if d.list_type == crate::queue::TYPE_DMA { dma_table() } else { graphics_table() };
    let object = object::new_object(table, SIZE);
    let s = State { desc: d, rec: Mutex::new(Recording { allocator: a, console_allocator: allocator as usize, current: Some(piece), ops: Vec::new(), pipelines: Vec::new(), bindings: Vec::new(), pso: initial as usize, draw: Default::default(), refresh: Vec::new(), open_queries: Vec::new(), barriers: Default::default() }) };
    unsafe {
        let base = object as *mut u8;
        (base.add(TYPE_AT) as *mut u32).write(d.list_type);
        (base.add(STATE_AT) as *mut *mut State).write(Box::into_raw(Box::new(s)));
    }
    unsafe { crate::common::hand_out(object, riid, out) }
}

unsafe fn ops_of(count: u32, lists: *const *mut Header) -> Vec<Op> {
    let mut ops = Vec::new();
    for i in 0..count as usize {
        let l = unsafe { *lists.add(i) };
        if is_list(l) {
            let recording = unsafe { state(l) }.rec.lock().unwrap();
            if recording.barriers.error.is_none() {
                ops.extend(recording.ops.iter().cloned());
            } else {
                crate::warn(format_args!("list {l:p} has invalid barriers and was not submitted"));
            }
        }
    }
    ops
}

pub unsafe extern "system" fn execute_command_lists(queue: *mut Header, count: u32, lists: *const *mut Header) {
    unsafe {
        let ops = ops_of(count, lists);
        if std::env::var_os("BLACKBEBE_TRACE_PRESENTS").is_some() {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 80 {
                let pcs = ops.iter().filter(|o| matches!(o, Op::Pc(_))).count();
                crate::warn(format_args!("submit on queue {queue:p} type {}: {count} lists, {pcs} PC pieces, {} ops", crate::queue::state(queue).desc.list_type, ops.len()));
            }
        }
        crate::queue::state(queue).worker.send(crate::sched::Work::Ops(ops));
    }
    SUBMITTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub unsafe extern "system" fn execute_command_lists_2x(queue: *mut Header, count: u32, lists: *const *mut Header, _token: u64, _flags: u32) {
    unsafe { execute_command_lists(queue, count, lists) };
}

pub static SUBMITTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);


pub(crate) fn record_indirect(desc: ListDesc, pso: usize, draw: crate::draw::DrawState, record: impl FnOnce(*mut Header)) -> Result<(Vec<Op>, ID3D12CommandAllocator), String> {
    let device = crate::device::device().ok_or("no device")?;
    let allocator: ID3D12CommandAllocator = unsafe { crate::device::state(device).pc.CreateCommandAllocator(crate::queue::pc_type(desc.list_type)) }.map_err(|e| e.to_string())?;
    let piece = new_piece(desc.list_type, &allocator).ok_or("no indirect recording piece")?;
    let object = object::new_object(graphics_table(), SIZE);
    let s = State { desc, rec: Mutex::new(Recording { allocator: allocator.clone(), console_allocator: 0, current: Some(piece), ops: Vec::new(), pipelines: Vec::new(), bindings: Vec::new(), pso, draw, refresh: Vec::new(), open_queries: Vec::new(), barriers: Default::default() }) };
    unsafe {
        ((object as *mut u8).add(TYPE_AT) as *mut u32).write(desc.list_type);
        ((object as *mut u8).add(STATE_AT) as *mut *mut State).write(Box::into_raw(Box::new(s)));
    }
    record(object);
    let hr = unsafe { close(object) };
    let ops = std::mem::take(&mut unsafe { state(object) }.rec.lock().unwrap().ops);
    unsafe { destroy(object) };
    if hr != S_OK {
        return Err(format!("closing indirect commands failed: {hr:#x}"));
    }
    Ok((ops, allocator))
}

#[cfg(test)]
mod barrier_tests {
    #[test]
    #[ignore]
    fn regular_reset_discards_draw_state_and_abandoned_refreshes() {
        use super::*;
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, S_OK);
        let device = crate::device::device().unwrap();
        let mut allocator = std::ptr::null_mut();
        assert_eq!(unsafe { crate::allocator::create_command_allocator(device, 0, &slots::IID_D3D12_COMMAND_ALLOCATOR, &mut allocator) }, S_OK);
        let allocator = allocator.cast::<Header>();
        let mut list = std::ptr::null_mut();
        let desc = ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        assert_eq!(unsafe { create_command_list_x(device, &desc, allocator, std::ptr::null_mut(), &slots::IID_D3D12_GRAPHICS_COMMAND_LIST, &mut list) }, S_OK);
        let list = list.cast::<Header>();
        assert_eq!(unsafe { close(list) }, S_OK);
        {
            let mut r = unsafe { state(list) }.rec.lock().unwrap();
            r.pso = 0x1234;
            r.draw.view_heap = 0x2000;
            r.draw.compute_root_signature = 0x1000;
            r.draw.compute_root.push(crate::draw::RootArg::Constants(vec![42]));
            r.refresh.push((0x3000, 4, 0x4000));
        }
        unsafe { crate::draw::om_set_depth_bounds(list, 0.25, 0.75) };
        assert_eq!(unsafe { state(list) }.rec.lock().unwrap().draw.depth_bounds, Some([0.25, 0.75]));
        assert_eq!(unsafe { reset_x(list, allocator, std::ptr::null_mut(), 2) }, crate::E_INVALIDARG);
        assert_eq!(unsafe { reset_x(list, allocator, std::ptr::null_mut(), 0) }, S_OK);
        {
            let r = unsafe { state(list) }.rec.lock().unwrap();
            assert_eq!(r.pso, 0);
            assert_eq!(r.draw.view_heap, 0);
            assert_eq!(r.draw.depth_bounds, None);
            assert_eq!(r.draw.compute_root_signature, 0);
            assert!(r.draw.compute_root.is_empty());
            assert!(r.refresh.is_empty());
        }
        assert_eq!(unsafe { close(list) }, S_OK);
        unsafe {
            object::unkeep(list);
            object::unkeep(allocator);
        }
    }

    #[test]
    #[ignore]
    fn submitted_piece_survives_guest_list_reset_and_allocator_release() {
        use super::*;
        use std::{sync::{Arc, mpsc}, time::Duration};
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::DXGI_SAMPLE_DESC};

        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, S_OK);
        let device = crate::device::device().unwrap();
        let dev = unsafe { &crate::device::state(device).pc };
        let queue: ID3D12CommandQueue = unsafe { dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
        let worker = crate::sched::start_on("list-storage-test", queue, dev);
        let alloc = || {
            let mut out = std::ptr::null_mut();
            assert_eq!(unsafe { crate::allocator::create_command_allocator(device, 0, &slots::IID_D3D12_COMMAND_ALLOCATOR, &mut out) }, S_OK);
            out.cast::<Header>()
        };
        let (original, replacement) = (alloc(), alloc());
        let make_buffer = |heap_type, state| {
            let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 256, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
            let mut res: Option<ID3D12Resource> = None;
            unsafe { dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: heap_type, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut res) }.unwrap();
            res.unwrap()
        };
        let upload = make_buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let readback = make_buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let words = [0x1234_5678u32, 0x9abc_def0, 0xcafe_babe];
        let mut ptr = std::ptr::null_mut();
        unsafe {
            upload.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut ptr)).unwrap();
            std::ptr::copy_nonoverlapping(words.as_ptr(), ptr.cast::<u32>(), words.len());
            upload.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 12 }));
        }
        let desc = ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        let mut out = std::ptr::null_mut();
        assert_eq!(unsafe { create_command_list_x(device, &desc, original, std::ptr::null_mut(), &slots::IID_D3D12_GRAPHICS_COMMAND_LIST, &mut out) }, S_OK);
        let list = out.cast::<Header>();
        with_current(unsafe { state(list) }, |l| unsafe { l.CopyBufferRegion(&readback, 0, &upload, 0, 12) }).unwrap();
        assert_eq!(unsafe { close(list) }, S_OK);
        let ops = unsafe { ops_of(1, &list) };
        let [Op::Pc(piece)] = ops.as_slice() else { panic!("expected exactly one native piece") };
        assert_eq!(piece._allocator, unsafe { crate::allocator::state(original).pc.clone() });
        let owner = Arc::downgrade(piece);
        let (unblock, gate) = mpsc::channel();
        worker.send(crate::sched::Work::Then(Box::new(move || { let _ = gate.recv_timeout(Duration::from_secs(10)); })));
        worker.send(crate::sched::Work::Ops(ops));
        assert_eq!(unsafe { reset(list, replacement, std::ptr::null_mut()) }, S_OK);
        crate::common::release(original);
        assert!(owner.upgrade().is_some(), "queued work lost its recorded piece after Reset");
        assert_eq!(unsafe { close(list) }, S_OK);
        crate::common::release(list);
        crate::common::release(replacement);
        let (done, completion) = mpsc::channel();
        worker.send(crate::sched::Work::Then(Box::new(move || { done.send(()).unwrap(); })));
        unblock.send(()).unwrap();
        completion.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(owner.upgrade().is_none(), "completed work still retains its native piece");
        let mut ptr = std::ptr::null_mut();
        unsafe {
            readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 12 }), Some(&mut ptr)).unwrap();
            assert_eq!(std::slice::from_raw_parts(ptr.cast::<u32>(), words.len()), &words);
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }

    #[test]
    #[ignore]
    fn failed_barrier_close_releases_allocator_for_reset() {
        use super::*;
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) }, S_OK);
        let device = crate::device::device().unwrap();
        let mut allocator = std::ptr::null_mut();
        assert_eq!(unsafe { crate::allocator::create_command_allocator(device, 0, &slots::IID_D3D12_COMMAND_ALLOCATOR, &mut allocator) }, S_OK);
        let allocator = allocator.cast::<Header>();
        let mut list = std::ptr::null_mut();
        let desc = ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        assert_eq!(unsafe { create_command_list_x(device, &desc, allocator, std::ptr::null_mut(), &slots::IID_D3D12_GRAPHICS_COMMAND_LIST, &mut list) }, S_OK);
        let list = list.cast::<Header>();
        for _ in 0..3 {
            crate::barriers::fail(list, "invalid barrier test".into());
            assert_eq!(unsafe { close(list) }, crate::E_INVALIDARG);
            {
                let r = unsafe { state(list) }.rec.lock().unwrap();
                assert!(r.current.is_none());
                assert!(r.ops.is_empty());
            }
            assert_eq!(unsafe { reset(list, allocator, std::ptr::null_mut()) }, S_OK);
            assert!(unsafe { state(list) }.rec.lock().unwrap().barriers.error.is_none());
        }
        assert_eq!(unsafe { close(list) }, S_OK);
        assert_eq!(unsafe { reset(list, allocator, std::ptr::null_mut()) }, S_OK);
        assert_eq!(unsafe { reset(list, allocator, std::ptr::null_mut()) }, S_OK);
        assert_eq!(unsafe { close(list) }, S_OK);
        crate::common::release(list);
        crate::common::release(allocator);
    }

    #[test]
    #[ignore]
    fn write_flags_preserve_literal_values_and_select_timestamps() {
        use super::*;
        assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) }, S_OK);
        let desc = ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 };
        let value = 0x1234_5678_9ABC_DEF0u64;
        let (ops, _allocator) = record_indirect(desc, 0, crate::draw::DrawState::default(), |list| unsafe {
            for flags in 0..12 {
                write64_top(list, 0, value, flags);
                if flags < 4 {
                    write32_top(list, 0, value as u32, flags);
                }
            }
            for flags in 0..3 {
                write64_bop(list, 0, value, 0, flags);
                write64_bop2(list, 0, value, 0, 0, flags);
            }
        }).unwrap();
        let writes: Vec<_> = ops.iter().filter_map(|op| match op {
            Op::Write { value, bytes, .. } => Some((*value, *bytes)),
            _ => None,
        }).collect();
        assert_eq!(writes.len(), 22);
        let mut n = 0;
        for flags in 0..12 {
            for half in 0..2 {
                if half == 1 && flags >= 4 {
                    continue;
                }
                let (actual, bytes) = writes[n];
                n += 1;
                assert_eq!(bytes, if half == 0 { 8 } else { 4 });
                match (half, actual) {
                    (0, Value::Plain(v)) => {
                        assert_eq!(flags & 12, 0, "timestamp flags {flags:#x} wrote a literal");
                        assert_eq!(v, value);
                    }
                    (0, Value::GpuTimestamp) => assert_eq!(flags & 12, 4, "flags {flags:#x} selected a GPU timestamp"),
                    (0, Value::SystemTimestamp) => assert_eq!(flags & 12, 8, "flags {flags:#x} selected a system timestamp"),
                    (1, Value::Plain(v)) => {
                        assert_eq!(flags & 12, 0, "32-bit timestamp flags {flags:#x} wrote a literal");
                        assert_eq!(v, value as u32 as u64);
                    }
                    (1, _) => panic!("32-bit top write flags {flags:#x} selected a timestamp"),
                    (other, _) => panic!("unexpected top write width {other}"),
                }
            }
        }
        for flags in 0..3 {
            for half in 0..2 {
                match (flags, writes[16 + flags * 2 + half].0) {
                    (0, Value::Plain(v)) => assert_eq!(v, value),
                    (1, Value::GpuTimestamp) => {}
                    (2, Value::SystemTimestamp) => {}
                    _ => panic!("BOP flags {flags:#x} selected the wrong timestamp kind"),
                }
            }
        }
    }

    #[test]
    fn barrier_summary_initializes_all_output_fields() {
        use crate::barriers::{SummaryActions, SyncParams};
        #[repr(C)]
        struct Output {
            summary: SummaryActions,
            guard: u64,
        }
        let sync = SyncParams { flags: u32::MAX, control: u32::MAX, address: u64::MAX, bytes: u64::MAX };
        let mut output = Output { summary: SummaryActions { bottom: sync, top: sync, supplemental: u32::MAX }, guard: 0x1234_5678_9ABC_DEF0 };
        unsafe { super::resource_barrier_x(std::ptr::null_mut(), 0, std::ptr::null(), 0, &mut output.summary) };
        assert_eq!(output.summary, SummaryActions::default());
        assert_eq!(output.guard, 0x1234_5678_9ABC_DEF0);
    }
}
