
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, S_OK, slots};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAGS, ID3D12CommandQueue,
};

pub const SIZE: usize = 32;
const TYPE_AT: usize = 16;
const STATE_AT: usize = 24;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct QueueDesc {
    pub list_type: u32,
    pub priority: i32,
    pub flags: u32,
    pub node_mask: u32,
}

pub struct State {
    pub desc: QueueDesc,
    pub pc: ID3D12CommandQueue,
    pub worker: std::sync::Arc<crate::sched::Worker>,
}

pub const TYPE_DMA: u32 = 16;

pub fn pc_type(console: u32) -> D3D12_COMMAND_LIST_TYPE {
    if console == TYPE_DMA { D3D12_COMMAND_LIST_TYPE_COPY } else { D3D12_COMMAND_LIST_TYPE(console as i32) }
}

pub unsafe fn state(queue: *const Header) -> &'static State {
    unsafe { &*((queue as *const u8).add(STATE_AT) as *const *const State).read() }
}

unsafe fn destroy(this: *mut Header) {
    unsafe {
        drop(Box::from_raw(((this as *const u8).add(STATE_AT) as *const *mut State).read()));
        object::free_object(this, SIZE);
    }
}

fn kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "ID3D12CommandQueue",
        slots: slots::D3D12_COMMAND_QUEUE,
        iids: vec![slots::IID_D3D12_OBJECT, slots::IID_D3D12_DEVICE_CHILD, slots::IID_D3D12_PAGEABLE, slots::IID_D3D12_COMMAND_QUEUE],
        destroy,
        other: None,
        skip_void: None,
    })
}

fn slot(name: &str) -> usize {
    slots::D3D12_COMMAND_QUEUE.iter().position(|s| *s == name).unwrap_or_else(|| panic!("no queue slot {name}"))
}

unsafe extern "system" fn get_desc(this: *mut Header, out: *mut QueueDesc) {
    unsafe { out.write(state(this).desc) };
}

pub const XBOX_GPU_TIMESTAMP_FREQUENCY: u64 = 99_750_000;

pub fn scale_gpu_timestamp(value: u64, host_frequency: u64) -> u64 {
    if host_frequency == 0 {
        return value;
    }
    (value as u128 * XBOX_GPU_TIMESTAMP_FREQUENCY as u128 / host_frequency as u128).min(u64::MAX as u128) as u64
}

unsafe extern "system" fn get_timestamp_frequency(_this: *mut Header, out: *mut u64) -> HRESULT {
    unsafe { out.write(XBOX_GPU_TIMESTAMP_FREQUENCY) };
    S_OK
}

unsafe extern "system" fn get_clock_calibration(this: *mut Header, gpu: *mut u64, cpu: *mut u64) -> HRESULT {
    let queue = unsafe { &state(this).pc };
    let frequency = match unsafe { queue.GetTimestampFrequency() } {
        Ok(f) => f,
        Err(e) => return e.code().0,
    };
    let mut host_gpu = 0u64;
    let mut host_cpu = 0u64;
    match unsafe { queue.GetClockCalibration(&mut host_gpu, &mut host_cpu) } {
        Ok(()) => {
            unsafe {
                gpu.write(scale_gpu_timestamp(host_gpu, frequency));
                cpu.write(host_cpu);
            }
            S_OK
        }
        Err(e) => e.code().0,
    }
}

fn table() -> *const usize {
    static T: OnceLock<usize> = OnceLock::new();
    *T.get_or_init(|| {
        let mut written = crate::common::object_slots();
        written.extend([
            (7, crate::common::get_device as *const () as usize),
            (slot("GetDesc"), get_desc as *const () as usize),
            (slot("GetTimestampFrequency"), get_timestamp_frequency as *const () as usize),
            (slot("GetClockCalibration"), get_clock_calibration as *const () as usize),
            (slot("Signal"), crate::fence::queue_signal as *const () as usize),
            (slot("ExecuteCommandLists"), crate::list::execute_command_lists as *const () as usize),
            (slot("ExecuteCommandLists2X"), crate::list::execute_command_lists_2x as *const () as usize),
            (slot("PresentX"), crate::present::present_x as *const () as usize),
            (slot("CopyPageMappingsX"), crate::gpupages::copy_page_mappings_x as *const () as usize),
            (slot("CopyPageMappingsBatchX"), crate::gpupages::copy_page_mappings_batch_x as *const () as usize),
            (slot("ClearPageMappingsX"), crate::gpupages::clear_page_mappings_x as *const () as usize),
            (slot("Wait"), crate::fence::queue_wait as *const () as usize),
        ]);
        object::table(kind(), &written) as usize
    }) as *const usize
}

pub unsafe extern "system" fn create_command_queue(device: *mut Header, desc: *const QueueDesc, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }).copied() else { return crate::E_INVALIDARG };
    let pc_desc = D3D12_COMMAND_QUEUE_DESC {
        Type: pc_type(d.list_type),
        Priority: if d.priority >= 10000 { 100 } else { d.priority },
        Flags: D3D12_COMMAND_QUEUE_FLAGS((d.flags & 0x1) as i32),
        NodeMask: 0,
    };
    let pc: windows::core::Result<ID3D12CommandQueue> = unsafe { crate::device::state(device).pc.CreateCommandQueue(&pc_desc) };
    crate::trace(format_args!("CreateCommandQueue(type {}, priority {}, flags {:#x}) -> {}", d.list_type, d.priority, d.flags, if pc.is_ok() { "ok" } else { "failed" }));
    let pc = match pc {
        Ok(q) => q,
        Err(e) => return e.code().0,
    };
    let object = object::new_object(table(), SIZE);
    unsafe {
        let base = object as *mut u8;
        (base.add(TYPE_AT) as *mut u32).write(d.list_type);
        let worker = crate::sched::start(&format!("type {}{}", d.list_type, if pc_desc.Priority >= 100 { " high" } else { "" }), pc.clone());
        (base.add(STATE_AT) as *mut *mut State).write(Box::into_raw(Box::new(State { desc: d, pc, worker })));
    }
    unsafe { crate::common::hand_out(object, riid, out) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn dma_queues_are_copy_queues_on_the_pc() {
        assert_eq!(super::pc_type(16), windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_COPY);
        assert_eq!(super::pc_type(2), windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_COMPUTE);
    }

    #[test]
    fn host_gpu_timestamps_are_scaled_to_the_xbox_frequency() {
        assert_eq!(super::scale_gpu_timestamp(1_000_000_000, 1_000_000_000), 99_750_000);
        assert_eq!(super::scale_gpu_timestamp(500_000_000, 1_000_000_000), 49_875_000);
        assert_eq!(super::scale_gpu_timestamp(123, 0), 123);
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct QueueDescX {
    pub list_type: u32,
    pub flags: u32,
    pub engine_or_pipe_index: u32,
    pub queue_index: u32,
}

pub unsafe extern "system" fn create_command_queue_x(device: *mut Header, desc: *const QueueDescX, riid: *const Guid, out: *mut *mut c_void) -> HRESULT {
    let Some(d) = (unsafe { desc.as_ref() }).copied() else { return crate::E_INVALIDARG };
    crate::trace(format_args!("CreateCommandQueueX(type {}, flags {:#x}, engine/pipe {}, queue {})", d.list_type, d.flags, d.engine_or_pipe_index, d.queue_index));
    let compute = d.list_type == 2;
    let plain = QueueDesc { list_type: d.list_type, priority: if compute && d.engine_or_pipe_index % 2 == 1 { 100 } else { 0 }, flags: d.flags, node_mask: 0 };
    unsafe { create_command_queue(device, &plain, riid, out) }
}
