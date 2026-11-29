
use std::collections::HashMap;
use std::sync::Mutex;
use windows::Win32::Graphics::Direct3D12::{D3D12_FEATURE_DATA_FORMAT_SUPPORT, D3D12_FEATURE_FORMAT_SUPPORT};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use windows::Win32::Graphics::Direct3D12::{D3D12_FORMAT_SUPPORT1_DEPTH_STENCIL, D3D12_FORMAT_SUPPORT1_RENDER_TARGET, D3D12_FORMAT_SUPPORT1_SHADER_LOAD, D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE, D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW};
pub const SUPPORT_SHADER_LOAD: u32 = D3D12_FORMAT_SUPPORT1_SHADER_LOAD.0 as u32;
pub const SUPPORT_SHADER_SAMPLE: u32 = D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE.0 as u32;
pub const SUPPORT_RENDER_TARGET: u32 = D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 as u32;
pub const SUPPORT_DEPTH_STENCIL: u32 = D3D12_FORMAT_SUPPORT1_DEPTH_STENCIL.0 as u32;
pub const SUPPORT_TYPED_UAV: u32 = D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 as u32;

pub fn resource_format(format: u32) -> u32 {
    match format {
        116 | 117 => 10,
        118 => 19,
        119 | 120 => 19,
        187 => 189,
        188 => 190,
        189 => 13,
        190 => 49,
        191 => 44,
        f => f,
    }
}

pub fn depth_resource_format(format: u32) -> u32 {
    match resource_format(format) {
        40 => 39,
        45 => 44,
        55 => 53,
        20 => 19,
        f => f,
    }
}

pub fn view_format(format: u32, resource: u32) -> u32 {
    match (format, resource) {
        (118, _) => 20,
        (119, _) => 21,
        (120, _) => 22,
        (191, _) => 46,
        (f, _) => resource_format(f),
    }
}

pub fn depth_view(resource: u32) -> Option<(u32, u32, u32)> {
    match resource {
        39 | 40 => Some((40, 41, 0)),
        44 | 45 => Some((45, 46, 47)),
        53 | 55 => Some((55, 56, 0)),
        19 | 20 => Some((20, 21, 22)),
        _ => None,
    }
}

pub fn support(format: u32) -> u32 {
    static CACHE: Mutex<Option<HashMap<u32, u32>>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap();
    let map = c.get_or_insert_with(HashMap::new);
    if let Some(s) = map.get(&format) {
        return *s;
    }
    let mut data = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: DXGI_FORMAT(format as i32), ..Default::default() };
    let s = crate::device::device()
        .and_then(|d| {
            unsafe { crate::device::state(d).pc.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, &mut data as *mut _ as *mut _, std::mem::size_of::<D3D12_FEATURE_DATA_FORMAT_SUPPORT>() as u32) }.ok()
        })
        .map(|_| data.Support1.0 as u32)
        .unwrap_or(0);
    map.insert(format, s);
    s
}

pub fn is_typeless(format: u32) -> bool {
    matches!(format, 1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97)
}
