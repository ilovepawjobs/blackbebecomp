
use crate::object::{self, Header, Kind};
use crate::{Guid, HRESULT, S_OK, slots};
use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_1;
use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, D3D12GetDebugInterface, ID3D12Debug, ID3D12Device};

pub const SIZE: usize = 96;
const NULL_CB_AT: usize = 16;
const OUT_OF_LINE_AT: usize = 24;
const STATE_AT: usize = 88;

#[repr(C)]
pub struct CreateParameters {
    pub version: u32,
    pub process_debug_flags: u32,
    pub graphics_command_queue_ring_size_bytes: u32,
    pub offchip_tessellation_buffer: u64,
    pub graphics_scratch_memory_size_bytes: u32,
    pub compute_scratch_memory_size_bytes: u32,
    pub disable_geometry_shader_allocations: i32,
    pub disable_tessellation_shader_allocations: i32,
    pub disable_dxr: i32,
    pub disable_automatic_dpbb_break_batch_events: i32,
    pub dxr_stack_buffer: u64,
    pub dxr_stack_buffer_override_size_bytes: u32,
    pub create_device_flags: u32,
    pub auto_hdr_paper_white_level_nits: u32,
    pub disable_automatic_command_segment_chaining: i32,
    pub amplification_shader_indirect_args_buffer_size: u32,
    pub amplification_shader_payload_buffer_size: u32,
}

pub struct State {
    pub pc: ID3D12Device,
}

struct DevicePtr(*mut Header);
unsafe impl Send for DevicePtr {}
unsafe impl Sync for DevicePtr {}
static DEVICE: OnceLock<DevicePtr> = OnceLock::new();

pub unsafe fn state(device: *const Header) -> &'static State {
    unsafe { &*((device as *const u8).add(STATE_AT) as *const *const State).read() }
}

pub fn device() -> Option<*mut Header> {
    DEVICE.get().map(|d| d.0)
}

unsafe fn destroy(_: *mut Header) {
}

fn kind() -> &'static Kind {
    static K: OnceLock<Kind> = OnceLock::new();
    K.get_or_init(|| Kind {
        name: "ID3D12Device",
        slots: slots::D3D12_DEVICE11,
        iids: vec![
            slots::IID_D3D12_OBJECT,
            slots::IID_D3D12_DEVICE,
            slots::IID_D3D12_DEVICE1,
            slots::IID_D3D12_DEVICE2,
            slots::IID_D3D12_DEVICE3,
            slots::IID_D3D12_DEVICE4,
            slots::IID_D3D12_DEVICE5,
            slots::IID_D3D12_DEVICE6,
            slots::IID_D3D12_DEVICE7,
            slots::IID_D3D12_DEVICE8,
            slots::IID_D3D12_DEVICE9,
            slots::IID_D3D12_DEVICE10,
            slots::IID_D3D12_DEVICE11,
        ],
        destroy,
        other: Some(crate::dxgi::for_device),
        skip_void: None,
    })
}

fn slot(name: &str) -> usize {
    slots::D3D12_DEVICE11.iter().position(|s| *s == name).unwrap_or_else(|| panic!("no device slot {name}"))
}

unsafe extern "system" fn get_node_count(_: *mut Header) -> u32 {
    1
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapProperties {
    pub heap_type: u32,
    pub cpu_page_property: u32,
    pub memory_pool_preference: u32,
    pub creation_node_mask: u32,
    pub visible_node_mask: u32,
}

pub const UMA: bool = true;
pub const CACHE_COHERENT_UMA: bool = false;

pub fn custom_heap_properties(heap_type: u32) -> HeapProperties {
    const CUSTOM: u32 = 4;
    const NOT_AVAILABLE: u32 = 1;
    const WRITE_COMBINE: u32 = 2;
    const WRITE_BACK: u32 = 3;
    const L0: u32 = 1;
    const L1: u32 = 2;
    let (cpu, pool) = match heap_type {
        2 => (if CACHE_COHERENT_UMA { WRITE_BACK } else { WRITE_COMBINE }, L0),
        1 => (NOT_AVAILABLE, if UMA { L0 } else { L1 }),
        3 => (WRITE_BACK, L0),
        _ => (0, 0),
    };
    HeapProperties { heap_type: CUSTOM, cpu_page_property: cpu, memory_pool_preference: pool, creation_node_mask: 1, visible_node_mask: 1 }
}

unsafe extern "system" fn get_custom_heap_properties(out: *mut HeapProperties, _this: *mut Header, _node_mask: u32, heap_type: u32) -> *mut HeapProperties {
    unsafe { out.write(custom_heap_properties(heap_type)) };
    crate::trace(format_args!("GetCustomHeapProperties({heap_type}) -> {:?}", custom_heap_properties(heap_type)));
    out
}

pub fn descriptor_size(heap_type: u32) -> u32 {
    match heap_type {
        0 => 32,
        1 | 4 => 16,
        2 => 112,
        _ => 128,
    }
}

unsafe extern "system" fn get_descriptor_handle_increment_size(_: *mut Header, heap_type: u32) -> u32 {
    descriptor_size(heap_type)
}

fn make_table() -> *const usize {
    let written = vec![
        (3, crate::common::get_private_data as *const () as usize),
        (4, crate::common::set_private_data as *const () as usize),
        (5, crate::common::set_private_data_interface as *const () as usize),
        (6, crate::common::set_name as *const () as usize),
        (slot("GetNodeCount"), get_node_count as *const () as usize),
        (slot("GetCustomHeapProperties"), get_custom_heap_properties as *const () as usize),
        (slot("CreateCommandQueue"), crate::queue::create_command_queue as *const () as usize),
        (slot("CreateFence"), crate::fence::create_fence as *const () as usize),
        (slot("CreateCommandQueueX"), crate::queue::create_command_queue_x as *const () as usize),
        (slot("CreateCommandAllocator"), crate::allocator::create_command_allocator as *const () as usize),
        (slot("CreateCommandListX"), crate::list::create_command_list_x as *const () as usize),
        (slot("GetDescriptorHandleIncrementSize"), get_descriptor_handle_increment_size as *const () as usize),
        (slot("CreatePlacedResourceX"), crate::resource::create_placed_resource_x as *const () as usize),
        (slot("CreateDescriptorHeap"), crate::heap::create_descriptor_heap as *const () as usize),
        (slot("CreateRootSignature"), crate::rootsig::create_root_signature as *const () as usize),
        (slot("CreateQueryHeap"), crate::query::create_query_heap as *const () as usize),
        (slot("RegisterPagePoolX"), crate::pages::register_page_pool_x as *const () as usize),
        (slot("UnregisterPagePoolX"), crate::pages::unregister_page_pool_x as *const () as usize),
        (slot("CreateCommandSignature"), crate::signature::create_command_signature as *const () as usize),
        (slot("CreateComputePipelineStateX"), crate::pso::create_compute_pipeline_state_x as *const () as usize),
        (slot("CreateComputePipelineState"), crate::pso::create_compute_pipeline_state as *const () as usize),
        (slot("CreateGraphicsPipelineStateX"), crate::pso::create_graphics_pipeline_state_x as *const () as usize),
        (slot("CreateGraphicsPipelineState"), crate::pso::create_graphics_pipeline_state as *const () as usize),
        (slot("CreatePipelineState"), crate::pso::create_pipeline_state as *const () as usize),
        (slot("DeserializeComputePipelineStateX"), crate::pso::deserialize_compute_pipeline_state_x as *const () as usize),
        (slot("DeserializeGraphicsPipelineStateX"), crate::pso::deserialize_graphics_pipeline_state_x as *const () as usize),
        (slot("CreateDerivedGraphicsPipelineStateX"), crate::pso::create_derived_graphics_pipeline_state_x as *const () as usize),
        (slot("GetResourceAllocationInfo"), crate::xg::get_resource_allocation_info as *const () as usize),
        (slot("GetResourceAllocationInfo1"), crate::xg::get_resource_allocation_info1 as *const () as usize),
        (slot("GetResourceAllocationInfo2"), crate::xg::get_resource_allocation_info2 as *const () as usize),
        (slot("CreateCommittedResource"), crate::resource::create_committed_resource as *const () as usize),
        (slot("CreateCommittedResource1"), crate::resource::create_committed_resource1 as *const () as usize),
        (slot("CreateCommittedResource2"), crate::resource::create_committed_resource2 as *const () as usize),
        (slot("CreateCommittedResource3"), crate::resource::create_committed_resource3 as *const () as usize),
        (slot("CreateCommittedResourceX"), crate::resource::create_committed_resource_x as *const () as usize),
        (slot("CreateShaderResourceView"), crate::descriptors::create_shader_resource_view as *const () as usize),
        (slot("CreateUnorderedAccessView"), crate::descriptors::create_unordered_access_view as *const () as usize),
        (slot("CreateConstantBufferView"), crate::descriptors::create_constant_buffer_view as *const () as usize),
        (slot("CreateSampler"), crate::descriptors::create_sampler as *const () as usize),
        (slot("CreateSamplerX"), crate::descriptors::create_sampler_x as *const () as usize),
        (slot("CreateRenderTargetView"), crate::descriptors::create_render_target_view as *const () as usize),
        (slot("CreateDepthStencilView"), crate::descriptors::create_depth_stencil_view as *const () as usize),
        (slot("CopyDescriptorsSimple"), crate::descriptors::copy_descriptors_simple as *const () as usize),
        (slot("CopyDescriptors"), crate::descriptors::copy_descriptors as *const () as usize),
        (slot("CreatePlacedRawShaderResourceViewX"), crate::descriptors::create_placed_raw_shader_resource_view_x as *const () as usize),
        (slot("CreatePlacedRawUnorderedAccessViewX"), crate::descriptors::create_placed_raw_unordered_access_view_x as *const () as usize),
        (slot("CreatePlacedShaderResourceViewX"), crate::descriptors::create_placed_shader_resource_view_x as *const () as usize),
        (slot("CreatePlacedUnorderedAccessViewX"), crate::descriptors::create_placed_unordered_access_view_x as *const () as usize),
        (slot("CreatePlacedResourceX1"), crate::resource::create_placed_resource_x1 as *const () as usize),
        (slot("SetFrameIntervalX"), crate::frames::set_frame_interval_x as *const () as usize),
        (slot("ScheduleFrameEventX"), crate::frames::schedule_frame_event_x as *const () as usize),
        (slot("WaitFrameEventX"), crate::frames::wait_frame_event_x as *const () as usize),
        (slot("GetFrameStatisticsX"), crate::frames::get_frame_statistics_x as *const () as usize),
    ];
    object::table(kind(), &written)
}

fn create_pc_device() -> Result<ID3D12Device, String> {
    crate::pix::load();
    if std::env::var_os("BLACKBEBE_D3D12_DEBUG").is_some_and(|v| v == "1") {
        let mut debug: Option<ID3D12Debug> = None;
        if unsafe { D3D12GetDebugInterface(&mut debug) }.is_ok() {
            if let Some(d) = debug {
                unsafe { d.EnableDebugLayer() };
            }
        }
    }
    crate::diagnose::before_device();
    let mut device: Option<ID3D12Device> = None;
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_1, &mut device) }.map_err(|e| format!("D3D12CreateDevice: {e}"))?;
    let device = device.ok_or_else(|| "D3D12CreateDevice gave no device".to_owned())?;
    crate::diagnose::after_device(&device);
    if !bb_shader::translate::d16_sample_enabled() {
        crate::trace(format_args!("BLACKBEBE_D16_SAMPLE=0: shaders with D16 image samples are refused"));
    }
    Ok(device)
}

pub unsafe extern "system" fn D3D12XboxCreateDevice(_adapter: *mut c_void, parameters: *const CreateParameters, riid: *const Guid, device_out: *mut *mut c_void) -> HRESULT {
    if let Some(p) = unsafe { parameters.as_ref() } {
        crate::trace(format_args!(
            "D3D12XboxCreateDevice(version {:#x}, debug flags {:#x}, queue ring {:#x}, flags {:#x}, DXR off {}, tessellation off {})",
            p.version, p.process_debug_flags, p.graphics_command_queue_ring_size_bytes, p.create_device_flags, p.disable_dxr, p.disable_tessellation_shader_allocations
        ));
    }
    let made = DEVICE.get_or_init(|| {
        let pc = match create_pc_device() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("Blackbebe: the PC graphics device could not be made: {e}");
                return DevicePtr(std::ptr::null_mut());
            }
        };
        let object = object::new_object(make_table(), SIZE);
        let null_cb = unsafe {
            bb_xmem::XMemVirtualAlloc(
                std::ptr::null_mut(),
                64 * 1024,
                windows_sys::Win32::System::Memory::MEM_RESERVE | windows_sys::Win32::System::Memory::MEM_COMMIT | bb_xmem::MEM_64K_PAGES,
                bb_xmem::XMEM_GRAPHICS,
                windows_sys::Win32::System::Memory::PAGE_READWRITE | bb_xmem::PAGE_GRAPHICS_READONLY,
            )
        } as u64;
        unsafe {
            let base = object as *mut u8;
            (base.add(NULL_CB_AT) as *mut u64).write(null_cb);
            (base.add(OUT_OF_LINE_AT) as *mut u32).write(1);
            (base.add(STATE_AT) as *mut *const State).write(Box::into_raw(Box::new(State { pc })));
        }
        crate::DEVICE_CREATED.store(true, std::sync::atomic::Ordering::SeqCst);
        DevicePtr(object)
    });
    if made.0.is_null() {
        return crate::E_FAIL;
    }
    crate::draw::selector_probe::start_if_enabled();
    if device_out.is_null() {
        return S_OK;
    }
    unsafe {
        let qi: unsafe extern "system" fn(*mut Header, *const Guid, *mut *mut c_void) -> HRESULT = std::mem::transmute(*(*made.0).table);
        qi(made.0, riid, device_out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_heap_properties_follow_the_platform_table() {
        assert_eq!(custom_heap_properties(2), HeapProperties { heap_type: 4, cpu_page_property: 2, memory_pool_preference: 1, creation_node_mask: 1, visible_node_mask: 1 });
        assert_eq!(custom_heap_properties(1).cpu_page_property, 1);
        assert_eq!(custom_heap_properties(1).memory_pool_preference, 1);
        assert_eq!(custom_heap_properties(3).cpu_page_property, 3);
    }
}
