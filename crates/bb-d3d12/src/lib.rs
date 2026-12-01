
#![allow(non_snake_case)]

pub mod allocator;
mod barriers;
pub mod census;
pub mod common;
mod compute_warm;
pub mod descriptors;
pub mod device;
pub mod diagnose;
pub mod draw;
pub mod dxc;
pub mod dxgi;
pub mod fence;
pub mod formats;
pub mod framenotes;
pub mod frames;
pub mod gpupages;
pub mod heap;
mod indirect;
mod mesh_warm;
pub mod bigalloc;
pub mod list;
pub mod rt;
pub mod titlemem;
pub mod rtpc;
pub mod memcensus;
pub mod object;
pub mod pages;
pub mod pix;
mod overlay;
pub mod present;
pub mod probe;
pub mod pso;
pub mod query;
pub mod queue;
pub mod resource;
pub mod rootsig;
pub mod sched;
pub mod timing;
pub mod watched;
#[rustfmt::skip]
#[allow(dead_code)]
pub mod signature;
pub mod slots;
pub mod xg;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

pub type HRESULT = i32;
pub const S_OK: HRESULT = 0;
pub const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
pub const E_INVALIDARG: HRESULT = 0x8007_0057_u32 as i32;
pub const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
pub const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
pub const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Guid(pub u32, pub u16, pub u16, pub [u8; 8]);

pub const IID_IUNKNOWN: Guid = Guid(0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);

static TRACED: AtomicU32 = AtomicU32::new(0);

pub fn trace(line: std::fmt::Arguments) {
    if TRACED.fetch_add(1, Relaxed) < 3000 {
        eprintln!("d3d12: {line}");
    }
}

pub fn warn(line: std::fmt::Arguments) {
    eprintln!("d3d12: {line}");
}

pub fn report(line: std::fmt::Arguments) {
    eprintln!("d3d12: {line}");
}

#[repr(C)]
pub struct VirtualMemoryConfiguration {
    pub flags: u32,
    pub page_table_memory_4mb_page_count: u32,
    pub frame_buffer_preserve_memory_size_bytes: u32,
    pub minimum_valid_graphics_address: u64,
    pub maximum_valid_graphics_address: u64,
}

pub static DEVICE_CREATED: AtomicBool = AtomicBool::new(false);

pub fn graphics_range(page_table_4mb_pages: u32) -> (u64, u64) {
    let n = match page_table_4mb_pages {
        0 => 5,
        n => n.min(33),
    } as u64;
    (2 << 30, n * bb_xmem::GPU_RANGE_PER_PAGE_TABLE_4MB as u64)
}

pub unsafe extern "system" fn D3D12ConfigureVirtualMemoryX(configuration: *mut VirtualMemoryConfiguration) -> HRESULT {
    let Some(c) = (unsafe { configuration.as_mut() }) else { return E_INVALIDARG };
    let (low, high) = graphics_range(c.page_table_memory_4mb_page_count);
    let late = DEVICE_CREATED.load(Relaxed) || bb_xmem::any_graphics_memory();
    if !late {
        bb_xmem::set_graphics_range(low as usize, high as usize);
    }
    let (low, high) = bb_xmem::graphics_range();
    c.minimum_valid_graphics_address = low as u64;
    c.maximum_valid_graphics_address = high as u64;
    eprintln!(
        "Blackbebe: D3D12ConfigureVirtualMemoryX: page tables {} x 4 MB, frame buffer preserve {} bytes -> GPU range {low:#x}..{high:#x}{}",
        c.page_table_memory_4mb_page_count,
        c.frame_buffer_preserve_memory_size_bytes,
        if late { " (too late: E_FAIL)" } else { "" }
    );
    if late { E_FAIL } else { S_OK }
}

pub fn export(name: &str) -> Option<usize> {
    Some(match name {
        "D3D12ConfigureVirtualMemoryX" => D3D12ConfigureVirtualMemoryX as *const () as usize,
        "D3D12XboxCreateDevice" => device::D3D12XboxCreateDevice as *const () as usize,
        "D3D12SerializeVersionedRootSignature" => rootsig::D3D12SerializeVersionedRootSignature as *const () as usize,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_range_is_the_platform() {
        assert_eq!(graphics_range(0), (2 << 30, (159_375u64 << 30) / 1000));
        assert_eq!(graphics_range(5), graphics_range(0));
        assert_eq!(graphics_range(99), graphics_range(33));
    }
}
