
use crate::resource::ResourceDesc;
use crate::{HRESULT, S_OK};
use std::ffi::c_void;
use std::sync::OnceLock;

const ANACONDA: u32 = 5;

const CANDIDATES: &[&str] = &[
];

struct Library(usize);

fn library() -> Option<usize> {
    static L: OnceLock<Library> = OnceLock::new();
    let l = L.get_or_init(|| {
        let mut paths: Vec<String> = std::env::var("BLACKBEBE_XG_DLL").ok().into_iter().collect();
        paths.extend(CANDIDATES.iter().map(|s| s.to_string()));
        for p in paths {
            let wide: Vec<u16> = p.encode_utf16().chain([0]).collect();
            let m = unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr()) } as usize;
            if m != 0 {
                if let Some(set) = proc(m, c"XGSetHardwareVersion") {
                    unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(u32)>(set)(ANACONDA) };
                }
                crate::trace(format_args!("XG: xg_xs.dll from {p}, hardware Xbox Series X"));
                return Library(m);
            }
        }
        eprintln!("Blackbebe: xg_xs.dll was not found (set BLACKBEBE_XG_DLL): texture layouts cannot be computed");
        Library(0)
    });
    (l.0 != 0).then_some(l.0)
}

fn proc(module: usize, name: &std::ffi::CStr) -> Option<usize> {
    unsafe { windows_sys::Win32::System::LibraryLoader::GetProcAddress(module as *mut c_void, name.as_ptr().cast()) }.map(|f| f as usize)
}

pub fn export(name: &str) -> Option<usize> {
    let c = std::ffi::CString::new(name).ok()?;
    proc(library()?, &c)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocationInfo {
    pub size: u64,
    pub alignment: u64,
}

pub fn layout(desc: &ResourceDesc) -> Option<AllocationInfo> {
    if desc.dimension == crate::resource::DIMENSION_BUFFER {
        const ALIGN: u64 = 65536;
        return Some(AllocationInfo { size: desc.width.next_multiple_of(ALIGN), alignment: ALIGN });
    }
    let create = proc(library()?, c"XGCreateTextureComputer")?;
    let mut computer: *mut *const usize = std::ptr::null_mut();
    let hr: HRESULT = unsafe {
        std::mem::transmute::<usize, unsafe extern "C" fn(*const ResourceDesc, *mut *mut *const usize) -> HRESULT>(create)(desc, &mut computer)
    };
    if hr != S_OK || computer.is_null() {
        return None;
    }
    unsafe {
        let v = *computer;
        let size = std::mem::transmute::<usize, unsafe extern "C" fn(*mut *const usize) -> u64>(*v.add(3))(computer);
        let alignment = std::mem::transmute::<usize, unsafe extern "C" fn(*mut *const usize) -> u64>(*v.add(4))(computer);
        std::mem::transmute::<usize, unsafe extern "C" fn(*mut *const usize) -> u32>(*v.add(1))(computer);
        Some(AllocationInfo { size, alignment })
    }
}

pub unsafe extern "system" fn get_resource_allocation_info(out: *mut AllocationInfo, _device: *mut crate::object::Header, _mask: u32, count: u32, descs: *const ResourceDesc) -> *mut AllocationInfo {
    let mut total = AllocationInfo { size: 0, alignment: 1 };
    for i in 0..count as usize {
        let d = unsafe { &*descs.add(i) };
        match layout(d) {
            Some(l) => {
                total.size = total.size.next_multiple_of(l.alignment.max(1)) + l.size;
                total.alignment = total.alignment.max(l.alignment);
            }
            None => {
                total = AllocationInfo { size: u64::MAX, alignment: 0 };
                crate::trace(format_args!("GetResourceAllocationInfo: no layout for {d:?}"));
                break;
            }
        }
    }
    static SHOWN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SHOWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 6 {
        let first = unsafe { descs.as_ref() };
        crate::trace(format_args!("GetResourceAllocationInfo({count} descs, first {first:?}) -> {total:?}"));
    }
    unsafe { out.write(total) };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xg_lays_out_a_texture() {
        if library().is_none() {
            return;
        }
        let d = ResourceDesc { dimension: 3, width: 1024, height: 1024, depth_or_array_size: 1, mip_levels: 11, format: 28, sample_count: 1, ..Default::default() };
        let l = layout(&d).expect("a layout");
        assert!(l.size >= 1024 * 1024 * 4, "{l:?}");
        assert!(l.alignment.is_power_of_two());
        let b = layout(&ResourceDesc { dimension: 1, width: 100, height: 1, depth_or_array_size: 1, mip_levels: 1, sample_count: 1, ..Default::default() }).unwrap();
        assert_eq!(b, AllocationInfo { size: 65536, alignment: 65536 });
    }

    #[test]
    fn alignment_and_4kb_layout_do_not_change_these_layouts() {
        if library().is_none() {
            return;
        }
        for &(w, h, a, m, f) in &[(512u64, 512u32, 1u16, 8u16, 98u32), (512, 256, 1, 7, 98), (64, 1024, 1, 5, 71), (256, 256, 64, 9, 83), (1024, 1024, 1, 11, 71), (128, 128, 1, 6, 71), (4, 4, 1, 1, 71)] {
            let shape = |al: u64, lay: u32| {
                let d = ResourceDesc { dimension: 3, alignment: al, width: w, height: h, depth_or_array_size: a, mip_levels: m, format: f, sample_count: 1, layout: lay, ..Default::default() };
                let c = Computer::new(&d).expect("XG computer");
                let places: Vec<u64> = (0..m as u32).flat_map(|mip| [(0, 0), (4, 4), (60, 12), (13, 70)].map(|(x, y)| c.texel_offset(mip, x, y, a as u32 - 1))).collect();
                (layout(&d), c.swizzle_block(0), places)
            };
            let base = shape(0, 0);
            for (al, lay) in [(4096u64, 0u32), (65536, 0), (4096, 261), (0, 261)] {
                assert_eq!(shape(al, lay), base, "{w}x{h}x{a} mips {m} format {f}: alignment {al} layout {lay}");
            }
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AllocationInfo1 {
    pub offset: u64,
    pub alignment: u64,
    pub size: u64,
}

fn allocation_info(descs: &[ResourceDesc], infos: *mut AllocationInfo1) -> AllocationInfo {
    let mut total = AllocationInfo { size: 0, alignment: 1 };
    for (i, d) in descs.iter().enumerate() {
        let Some(l) = layout(d) else {
            return AllocationInfo { size: u64::MAX, alignment: 0 };
        };
        let offset = total.size.next_multiple_of(l.alignment.max(1));
        total.size = offset + l.size;
        total.alignment = total.alignment.max(l.alignment);
        if !infos.is_null() {
            unsafe { infos.add(i).write(AllocationInfo1 { offset, alignment: l.alignment, size: l.size }) };
        }
    }
    total
}

pub unsafe extern "system" fn get_resource_allocation_info1(out: *mut AllocationInfo, _device: *mut crate::object::Header, _mask: u32, count: u32, descs: *const ResourceDesc, infos: *mut AllocationInfo1) -> *mut AllocationInfo {
    let d = unsafe { std::slice::from_raw_parts(descs, count as usize) };
    unsafe { out.write(allocation_info(d, infos)) };
    out
}

pub unsafe extern "system" fn get_resource_allocation_info2(out: *mut AllocationInfo, _device: *mut crate::object::Header, _mask: u32, count: u32, descs: *const crate::resource::ResourceDesc1, infos: *mut AllocationInfo1) -> *mut AllocationInfo {
    let d: Vec<ResourceDesc> = unsafe { std::slice::from_raw_parts(descs, count as usize) }.iter().map(|x| x.desc()).collect();
    unsafe { out.write(allocation_info(&d, infos)) };
    out
}

pub struct Computer(*mut *const usize);

impl Computer {
    pub fn new(desc: &ResourceDesc) -> Option<Computer> {
        let create = proc(library()?, c"XGCreateTextureComputer")?;
        let mut computer: *mut *const usize = std::ptr::null_mut();
        let hr: HRESULT = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*const ResourceDesc, *mut *mut *const usize) -> HRESULT>(create)(desc, &mut computer) };
        (hr == S_OK && !computer.is_null()).then_some(Computer(computer))
    }

    pub unsafe fn copy_from(&self, linear: *mut u8, sub: u32, tiled: *const u8, row_pitch: u32, slice_pitch: u32) -> HRESULT {
        unsafe {
            let f = *(*self.0).add(9);
            std::mem::transmute::<usize, unsafe extern "C" fn(*mut *const usize, *mut u8, u32, u32, u32, *const u8, u32, u32) -> HRESULT>(f)(self.0, linear, 0, sub, 0, tiled, row_pitch, slice_pitch)
        }
    }

    pub unsafe fn copy_into(&self, tiled: *mut u8, sub: u32, linear: *const u8, row_pitch: u32, slice_pitch: u32) -> HRESULT {
        unsafe {
            let f = *(*self.0).add(8);
            std::mem::transmute::<usize, unsafe extern "C" fn(*mut *const usize, *mut u8, u32, u32, *const u8, u32, u32) -> HRESULT>(f)(self.0, tiled, 0, sub, linear, row_pitch, slice_pitch)
        }
    }
}

impl Computer {
    pub fn texel_offset(&self, mip: u32, x: u64, y: u32, slice: u32) -> u64 {
        unsafe {
            let f = *(*self.0).add(6);
            std::mem::transmute::<usize, unsafe extern "C" fn(*mut *const usize, u32, u32, u64, u32, u32, u32, *mut u32) -> u64>(f)(self.0, 0, mip, x, y, slice, 0, std::ptr::null_mut())
        }
    }
}

impl Computer {
    pub fn texture_view_descriptor(&self, plane: u32) -> Option<[u32; 8]> {
        let mut words = [0u32; 8];
        let hr = unsafe {
            let f = *(*self.0).add(11);
            std::mem::transmute::<usize, unsafe extern "C" fn(*mut *const usize, u32, *mut [u32; 8]) -> HRESULT>(f)(self.0, plane, &mut words)
        };
        (hr == S_OK).then_some(words)
    }

    pub fn swizzle_block(&self, plane: u32) -> Option<[u32; 4]> {
        let mut info = [0u32; 4];
        let hr = unsafe {
            let f = *(*self.0).add(13);
            std::mem::transmute::<usize, unsafe extern "C" fn(*mut *const usize, u32, *mut [u32; 4]) -> HRESULT>(f)(self.0, plane, &mut info)
        };
        (hr == S_OK).then_some(info)
    }
}

pub fn texture_view_descriptor(desc: &ResourceDesc, plane: u32) -> Option<[u32; 8]> {
    type Key = [u64; 12];
    static CACHE: std::sync::Mutex<std::collections::BTreeMap<Key, Option<[u32; 8]>>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let key = [desc.dimension as u64, desc.alignment, desc.width, desc.height as u64, desc.depth_or_array_size as u64, desc.mip_levels as u64, desc.format as u64, desc.sample_count as u64, desc.sample_quality as u64, desc.layout as u64, desc.flags as u64, plane as u64];
    let mut cache = CACHE.lock().unwrap();
    *cache.entry(key).or_insert_with(|| Computer::new(desc)?.texture_view_descriptor(plane))
}

impl Drop for Computer {
    fn drop(&mut self) {
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut *const usize) -> u32>(*(*self.0).add(1))(self.0) };
    }
}
