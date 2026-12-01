
use bb_loader::{Exported, Loaded};
use bb_pe::ImportName;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};

const PC_RUNTIME: &[&str] = &[
    "vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll", "msvcp140_atomic_wait.dll",
    "msvcp140_codecvt_ids.dll", "concrt140.dll",
];

const CONSOLE_DLLS: &[&str] = &[
    "xmem.dll", "d3d12_xs.dll", "xg_xs.dll", "xapu.dll", "acphal.dll", "chad.dll", "xcrdapi.dll",
];

pub static RESOLVER: std::sync::Mutex<Option<Resolver>> = std::sync::Mutex::new(None);

pub struct Resolver {
    game_dir: PathBuf,
    pub(crate) images: Vec<Loaded>,
    pub(crate) paths: Vec<PathBuf>,
    attached: Vec<bool>,
    by_name: HashMap<String, usize>,
    loading: Vec<String>,
    windows: HashMap<String, usize>,
    stubs: Vec<String>,
    stub_page: Option<(usize, usize)>,
}

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

fn describe(name: &ImportName) -> String {
    match name {
        ImportName::Name { name, .. } => name.clone(),
        ImportName::Ordinal(o) => format!("#{o}"),
    }
}

extern "system" fn missing(index: usize) -> ! {
    let name = STUB_NAMES.lock().map(|n| n.get(index).cloned().unwrap_or_default()).unwrap_or_default();
    eprintln!("Blackbebe: the game called {name}, which Blackbebe does not provide yet; stopping.");
    std::process::exit(10);
}

static STUB_NAMES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

impl Resolver {
    pub fn new(game_dir: PathBuf) -> Resolver {
        Resolver {
            game_dir,
            images: Vec::new(),
            paths: Vec::new(),
            attached: Vec::new(),
            by_name: HashMap::new(),
            loading: Vec::new(),
            windows: HashMap::new(),
            stubs: Vec::new(),
            stub_page: None,
        }
    }

    pub fn image(&self, index: usize) -> &Loaded {
        &self.images[index]
    }

    pub fn load_image(&mut self, path: &Path) -> Result<usize, String> {
        let name = lower(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        if let Some(&i) = self.by_name.get(&name) {
            return Ok(i);
        }
        let file = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        self.loading.push(name.clone());
        let mut stub = |_i: usize, _dll: &str, _n: &ImportName| 0usize;
        let mut adapter = Adapter { r: self, pending: Vec::new() };
        let mut loaded = bb_loader::load(&name, &file, &mut adapter, &mut stub).map_err(|e| format!("{name}: {e}"))?;
        let pending = std::mem::take(&mut adapter.pending);
        self.loading.pop();
        for (i, u) in loaded.unresolved.clone().into_iter().enumerate() {
            let address = self.make_stub(&format!("{}!{}", u.dll, describe(&u.name)));
            let _ = (i, &pending);
            for dll in loaded.image.imports(&file).map_err(|e| e.to_string())? {
                if !dll.dll.eq_ignore_ascii_case(&u.dll) {
                    continue;
                }
                for f in dll.functions.iter().filter(|f| f.name == u.name) {
                    let slot = (loaded.base + f.iat_rva as usize) as *mut u64;
                    write_protected(slot, address as u64);
                }
            }
        }
        loaded.unresolved.retain(|_| true);
        let index = self.images.len();
        self.by_name.insert(name, index);
        self.images.push(loaded);
        self.paths.push(path.to_path_buf());
        self.attached.push(false);
        crate::crash::add_image(&self.images[index].name, self.images[index].base, self.images[index].image.size_of_image as usize);
        Ok(index)
    }

    fn windows_function(&mut self, dll: &str, name: &ImportName) -> Option<usize> {
        let key = lower(dll);
        let module = match self.windows.get(&key) {
            Some(&m) => m,
            None => {
                let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
                let m = unsafe { LoadLibraryW(wide.as_ptr()) } as usize;
                self.windows.insert(key, m);
                m
            }
        };
        if module == 0 {
            return None;
        }
        let p = unsafe {
            match name {
                ImportName::Name { name, .. } => {
                    let c: Vec<u8> = name.bytes().chain([0]).collect();
                    GetProcAddress(module as *mut c_void, c.as_ptr())
                }
                ImportName::Ordinal(o) => GetProcAddress(module as *mut c_void, *o as usize as *const u8),
            }
        };
        p.map(|f| f as usize)
    }

    fn resolve(&mut self, dll: &str, name: &ImportName) -> Option<usize> {
        let key = lower(dll);
        let (by_name, by_ordinal) = match name {
            ImportName::Name { name: n, .. } => (Some(n.as_str()), None),
            ImportName::Ordinal(o) => (None, Some(*o as u16)),
        };
        if let Some(a) = crate::network::redirect(&key, by_name, by_ordinal) {
            return Some(a);
        }
        if let ImportName::Name { name: n, .. } = name {
            if let Some(a) = bb_xmem::redirect(n).or_else(|| crate::sync_trace::redirect(n)).or_else(|| crate::crash::exits::redirect(n)).or_else(|| crate::modules::redirect(n)).or_else(|| crate::guardheap::redirect(n)).or_else(|| crate::crash::debug_output::redirect(n)).or_else(|| crate::files::redirect(n)).or_else(|| crate::window::redirect(n)) {
                return Some(a);
            }
        }
        if key == "gameinput.dll" && (by_ordinal == Some(1) || by_name == Some("GameInputCreate")) && crate::vpad::enabled() {
            let real = self.windows_function(dll, name)?;
            return Some(crate::vpad::hook(real));
        }
        if CONSOLE_DLLS.contains(&key.as_str()) {
            return hle_lookup(&key, name);
        }
        let local = self.game_dir.join(dll);
        if local.is_file() && !self.loading.contains(&key) && !PC_RUNTIME.contains(&key.as_str()) {
            let index = self.load_image(&local).ok()?;
            return match self.images[index].export(name)?.clone() {
                Exported::Address(a) if key == "xboxbvhbuilder.dll" => Some(by_name.map_or(a, |n| crate::rtbuild::hook(n, a))),
                Exported::Address(a) if key == "bink2scarlett.dll" => Some(by_name.map_or(a, |n| crate::binktrace::hook(n, a))),
                Exported::Address(a) => Some(a),
                Exported::Forwarder(f) => {
                    let (to, func) = f.split_once('.')?;
                    self.resolve(&format!("{to}.dll"), &ImportName::Name { hint: 0, name: func.to_owned() })
                }
            };
        }
        let f = self.windows_function(dll, name)?;
        let traced = format!("{}!{}", dll, describe(name));
        if crate::apitrace::wanted() && !key.starts_with("api-ms-win-crt-") && !crate::apitrace::hot(&traced) {
            return Some(crate::apitrace::wrap(&traced, f));
        }
        Some(f)
    }

    fn make_stub(&mut self, name: &str) -> usize {
        const SIZE: usize = 32;
        let (page, used) = match self.stub_page {
            Some((p, u)) if u + SIZE <= 64 * 1024 => (p, u),
            _ => {
                let p = unsafe { VirtualAlloc(std::ptr::null(), 64 * 1024, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) } as usize;
                (p, 0)
            }
        };
        let index = {
            let mut names = STUB_NAMES.lock().unwrap();
            names.push(name.to_owned());
            names.len() - 1
        };
        self.stubs.push(name.to_owned());
        let at = page + used;
        let mut code = Vec::with_capacity(SIZE);
        code.extend_from_slice(&[0x48, 0xB9]);
        code.extend_from_slice(&(index as u64).to_le_bytes());
        code.extend_from_slice(&[0x48, 0xB8]);
        code.extend_from_slice(&(missing as *const () as usize as u64).to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xE0]);
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
        self.stub_page = Some((page, used + SIZE));
        at
    }

    pub fn take_unattached(&mut self) -> Vec<Loaded> {
        let mut out = Vec::new();
        for i in 0..self.images.len() {
            if !self.attached[i] && !self.images[i].name.ends_with(".exe") {
                self.attached[i] = true;
                out.push(self.images[i].clone());
            }
        }
        out
    }

    pub fn image_at(&self, base: usize) -> Option<&Loaded> {
        self.images.iter().find(|i| i.base == base)
    }

    pub fn find(&self, name: &str) -> Option<usize> {
        let n = lower(name.rsplit(['\\', '/']).next().unwrap_or(name));
        self.by_name.get(&n).or_else(|| self.by_name.get(&format!("{n}.dll"))).copied()
    }

    pub fn shipped(&self, dll: &str) -> Option<PathBuf> {
        let file = dll.rsplit(['\\', '/']).next().unwrap_or(dll);
        let key = lower(file);
        if PC_RUNTIME.contains(&key.as_str()) || PC_RUNTIME.contains(&format!("{key}.dll").as_str()) {
            return None;
        }
        let p = self.game_dir.join(file);
        let p = if p.is_file() { p } else { self.game_dir.join(format!("{file}.dll")) };
        p.is_file().then_some(p)
    }

    pub fn console(dll: &str) -> bool {
        let n = lower(dll.rsplit(['\\', '/']).next().unwrap_or(dll));
        CONSOLE_DLLS.contains(&n.as_str()) || CONSOLE_DLLS.contains(&format!("{n}.dll").as_str())
    }

    pub fn export_of(&mut self, index: usize, name: &ImportName) -> Option<usize> {
        match self.images[index].export(name)?.clone() {
            Exported::Address(a) if self.images[index].name == "bink2scarlett.dll" => Some(match name {
                ImportName::Name { name, .. } => crate::binktrace::hook(name, a),
                ImportName::Ordinal(_) => a,
            }),
            Exported::Address(a) => Some(a),
            Exported::Forwarder(f) => {
                let (to, func) = f.split_once('.')?;
                self.resolve(&format!("{to}.dll"), &ImportName::Name { hint: 0, name: func.to_owned() })
            }
        }
    }

    pub fn resolve_public(&mut self, dll: &str, name: &ImportName) -> Option<usize> {
        self.resolve(dll, name)
    }

    pub fn register_images(&self) {
        for i in &self.images {
            crate::crash::add_image(&i.name, i.base, i.image.size_of_image as usize);
        }
    }

    pub fn report(&self) {
        println!("Blackbebe: {} images mapped; {} imports nobody provides yet:", self.images.len(), self.stubs.len());
        for i in &self.images {
            println!("  image {} at {:#x} ({:#x} bytes)", i.name, i.base, i.image.size_of_image);
        }
        let mut by_dll: std::collections::BTreeMap<String, Vec<&str>> = Default::default();
        for s in &self.stubs {
            let (d, f) = s.split_once('!').unwrap_or((s, ""));
            by_dll.entry(lower(d)).or_default().push(f);
        }
        for (d, fs) in by_dll {
            println!("  {d}: {} ({})", fs.len(), fs.join(", "));
        }
    }
}

struct Adapter<'a> {
    r: &'a mut Resolver,
    pending: Vec<(String, ImportName)>,
}

impl bb_loader::Resolver for Adapter<'_> {
    fn resolve(&mut self, dll: &str, name: &ImportName) -> Option<usize> {
        let found = self.r.resolve(dll, name);
        if found.is_none() {
            self.pending.push((dll.to_owned(), name.clone()));
        }
        found
    }
}

fn write_protected(slot: *mut u64, value: u64) {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let mut old = 0u32;
    unsafe {
        VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut old);
        slot.write_unaligned(value);
        VirtualProtect(slot.cast(), 8, old, &mut old);
    }
}

pub(crate) fn hle_lookup(dll: &str, name: &ImportName) -> Option<usize> {
    let ImportName::Name { name, .. } = name else { return None };
    match dll {
        "xmem.dll" => bb_xmem::export(name),
        "d3d12_xs.dll" => bb_d3d12::export(name),
        "xcrdapi.dll" => bb_dstorage::export(name),
        "xg_xs.dll" => bb_d3d12::xg::export(name),
        "acphal.dll" => bb_acp::export(name),
        "xapu.dll" => bb_acp::xapu::export(name),
        "chad.dll" => bb_acp::xdsp::export(name),
        _ => None,
    }
}
