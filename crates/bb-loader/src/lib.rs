
pub mod tls;

use bb_pe::{ExportTarget, Image, ImportName, scn};
use std::collections::HashMap;
use std::ffi::c_void;
use windows_sys::Win32::System::Diagnostics::Debug::{IMAGE_RUNTIME_FUNCTION_ENTRY, RtlAddFunctionTable};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, PAGE_READONLY,
    PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
};

pub trait Resolver {
    fn resolve(&mut self, dll: &str, name: &ImportName) -> Option<usize>;
}

#[derive(Debug)]
pub enum Error {
    Pe(bb_pe::Error),
    Memory(u32),
    NotX64,
    ExceptionTable,
}

impl From<bb_pe::Error> for Error {
    fn from(e: bb_pe::Error) -> Self {
        Error::Pe(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Pe(e) => write!(f, "{e}"),
            Error::Memory(code) => write!(f, "VirtualAlloc refused the image (Windows error {code})"),
            Error::NotX64 => write!(f, "not an x64 image"),
            Error::ExceptionTable => write!(f, "RtlAddFunctionTable refused the exception table"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone)]
pub struct Unresolved {
    pub dll: String,
    pub name: ImportName,
}

#[derive(Clone)]
pub struct Loaded {
    pub name: String,
    pub base: usize,
    pub image: Image,
    pub exports_by_name: HashMap<String, Exported>,
    pub exports_by_ordinal: HashMap<u32, Exported>,
    pub unresolved: Vec<Unresolved>,
}

#[derive(Debug, Clone)]
pub enum Exported {
    Address(usize),
    Forwarder(String),
}

impl Loaded {
    pub fn entry(&self) -> usize {
        if self.image.entry_rva == 0 { 0 } else { self.base + self.image.entry_rva as usize }
    }

    pub fn export(&self, name: &ImportName) -> Option<&Exported> {
        match name {
            ImportName::Name { name, .. } => self.exports_by_name.get(name),
            ImportName::Ordinal(o) => self.exports_by_ordinal.get(&u32::from(*o)),
        }
    }
}

fn last_error() -> u32 {
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
}

fn alloc(at: usize, size: usize) -> Option<usize> {
    let p = unsafe { VirtualAlloc(at as *const c_void, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    (!p.is_null()).then_some(p as usize)
}

pub fn protection(characteristics: u32) -> u32 {
    let (r, w, x) = (
        characteristics & scn::MEM_READ != 0,
        characteristics & scn::MEM_WRITE != 0,
        characteristics & scn::MEM_EXECUTE != 0,
    );
    match (x, w, r) {
        (true, true, _) => PAGE_EXECUTE_READWRITE,
        (true, false, _) => PAGE_EXECUTE_READ,
        (false, true, _) => PAGE_READWRITE,
        (false, false, true) => PAGE_READONLY,
        (false, false, false) => PAGE_NOACCESS,
    }
}

pub fn load(
    name: &str,
    file: &[u8],
    resolver: &mut dyn Resolver,
    unresolved_stub: &mut dyn FnMut(usize, &str, &ImportName) -> usize,
) -> Result<Loaded, Error> {
    let image = Image::parse(file)?;
    if image.machine != bb_pe::MACHINE_AMD64 {
        return Err(Error::NotX64);
    }
    let size = image.size_of_image as usize;
    let base = match alloc(image.image_base as usize, size) {
        Some(b) => b,
        None => alloc(0, size).ok_or_else(|| Error::Memory(last_error()))?,
    };
    let mapped = |rva: u32| (base + rva as usize) as *mut u8;
    unsafe {
        let headers = (image.size_of_headers as usize).min(file.len()).min(size);
        std::ptr::copy_nonoverlapping(file.as_ptr(), base as *mut u8, headers);
        for s in &image.sections {
            let len = (s.raw_size.min(s.virtual_size.max(s.raw_size)) as usize)
                .min(file.len().saturating_sub(s.raw_offset as usize))
                .min(size.saturating_sub(s.virtual_address as usize));
            if s.raw_size > 0 && len > 0 {
                std::ptr::copy_nonoverlapping(file.as_ptr().add(s.raw_offset as usize), mapped(s.virtual_address), len);
            }
        }
        let delta = (base as u64).wrapping_sub(image.image_base);
        if delta != 0 {
            for rva in image.relocations(file)? {
                let p = mapped(rva).cast::<u64>();
                p.write_unaligned(p.read_unaligned().wrapping_add(delta));
            }
        }
    }
    let mut unresolved = Vec::new();
    for dll in image.imports(file)? {
        for f in &dll.functions {
            let address = match resolver.resolve(&dll.dll, &f.name) {
                Some(a) => a,
                None => {
                    let a = unresolved_stub(unresolved.len(), &dll.dll, &f.name);
                    unresolved.push(Unresolved { dll: dll.dll.clone(), name: f.name.clone() });
                    a
                }
            };
            unsafe { mapped(f.iat_rva).cast::<u64>().write_unaligned(address as u64) };
        }
    }
    let mut exports_by_name = HashMap::new();
    let mut exports_by_ordinal = HashMap::new();
    for e in image.exports(file)? {
        let x = match e.target {
            ExportTarget::Rva(rva) => Exported::Address(base + rva as usize),
            ExportTarget::Forwarder(f) => Exported::Forwarder(f),
        };
        if let Some(n) = &e.name {
            exports_by_name.insert(n.clone(), x.clone());
        }
        exports_by_ordinal.insert(e.ordinal, x);
    }
    unsafe {
        let mut old = 0u32;
        VirtualProtect(base as *const c_void, image.size_of_headers as usize, PAGE_READONLY, &mut old);
        for s in &image.sections {
            let len = s.virtual_size.max(s.raw_size) as usize;
            if len > 0 {
                VirtualProtect(mapped(s.virtual_address).cast(), len, protection(s.characteristics), &mut old);
            }
        }
    }
    let pdata = image.directory(bb_pe::dir::EXCEPTION);
    if pdata.rva != 0 && pdata.size >= 12 {
        let ok = unsafe {
            RtlAddFunctionTable(
                mapped(pdata.rva).cast::<IMAGE_RUNTIME_FUNCTION_ENTRY>(),
                pdata.size / 12,
                base as u64,
            )
        };
        if ok == 0 {
            return Err(Error::ExceptionTable);
        }
    }
    Ok(Loaded { name: name.to_owned(), base, image, exports_by_name, exports_by_ordinal, unresolved })
}

pub unsafe fn unload(loaded: Loaded) {
    unsafe { VirtualFree(loaded.base as *mut c_void, 0, MEM_RELEASE) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protections_follow_the_section_flags() {
        assert_eq!(protection(scn::MEM_READ | scn::MEM_EXECUTE), PAGE_EXECUTE_READ);
        assert_eq!(protection(scn::MEM_READ | scn::MEM_WRITE), PAGE_READWRITE);
        assert_eq!(protection(scn::MEM_READ), PAGE_READONLY);
        assert_eq!(protection(scn::MEM_READ | scn::MEM_WRITE | scn::MEM_EXECUTE), PAGE_EXECUTE_READWRITE);
    }

    struct None_;
    impl Resolver for None_ {
        fn resolve(&mut self, _: &str, _: &ImportName) -> Option<usize> {
            None
        }
    }

    #[test]
    fn a_windows_dll_maps_and_lists_its_exports() {
        let path = r"C:\Windows\System32\version.dll";
        let Ok(file) = std::fs::read(path) else { return };
        let mut stubs = 0usize;
        let loaded = load("version.dll", &file, &mut None_, &mut |i, _, _| {
            stubs += 1;
            0x1000 + i
        })
        .unwrap();
        assert!(loaded.exports_by_name.contains_key("GetFileVersionInfoW"));
        assert!(stubs > 0, "its imports were all unresolved on purpose");
        unsafe { unload(loaded) };
    }
}
