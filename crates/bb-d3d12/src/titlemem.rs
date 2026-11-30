
use crate::rtpc::{TitleMemory, Window};
use std::collections::HashMap;
use std::sync::Mutex;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

struct Opened {
    made_for: (usize, u64, u64),
    _heap: ID3D12Heap,
    buffer: ID3D12Resource,
    gpu_va: u64,
}

pub struct TitleWindows {
    dev: ID3D12Device3,
    virt: Mutex<HashMap<usize, Opened>>,
    sections: Mutex<HashMap<usize, Opened>>,
    retired: Mutex<Vec<Opened>>,
}

fn place(dev: &ID3D12Device3, heap: &ID3D12Heap, bytes: u64) -> Result<(ID3D12Resource, u64), String> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER,
        ..Default::default()
    };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreatePlacedResource(heap, 0, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r) }.map_err(|e| format!("a buffer over the title's memory ({bytes} bytes): {e}"))?;
    let r = r.ok_or("no resource")?;
    let va = unsafe { r.GetGPUVirtualAddress() };
    Ok((r, va))
}

impl TitleWindows {
    pub fn new(dev: &ID3D12Device) -> Result<TitleWindows, String> {
        use windows::core::Interface;
        Ok(TitleWindows { dev: dev.cast().map_err(|e| format!("no ID3D12Device3: {e}"))?, virt: Mutex::new(HashMap::new()), sections: Mutex::new(HashMap::new()), retired: Mutex::new(Vec::new()) })
    }

    fn virt_window(&self, va: usize) -> Option<Window> {
        let region = bb_xmem::region_at(va).filter(|r| r.kind == bb_xmem::Kind::Virtual)?;
        let key = (region.base, region.size as u64, region.generation);
        let mut g = self.virt.lock().unwrap();
        if g.get(&region.base).is_none_or(|o| o.made_for != key) {
            let heap: ID3D12Heap = unsafe { self.dev.OpenExistingHeapFromAddress(region.base as *const _) }.ok()?;
            let (buffer, gpu_va) = place(&self.dev, &heap, region.size as u64).ok()?;
            if let Some(old) = g.insert(region.base, Opened { made_for: key, _heap: heap, buffer, gpu_va }) {
                self.retired.lock().unwrap().push(old);
            }
        }
        let o = &g[&region.base];
        Some(Window { title: region.base as u64, pc: o.gpu_va, bytes: region.size as u64 })
    }

    fn section_window(&self, va: usize) -> Option<Window> {
        let v = bb_xmem::physical::section_view(va)?;
        let key = (v.key, v.section_bytes, 0);
        let mut g = self.sections.lock().unwrap();
        if g.get(&v.key).is_none_or(|o| o.made_for != key) {
            let heap: ID3D12Heap = unsafe { self.dev.OpenExistingHeapFromFileMapping(windows::Win32::Foundation::HANDLE(v.handle as *mut _)) }.ok()?;
            let (buffer, gpu_va) = place(&self.dev, &heap, v.section_bytes).ok()?;
            if let Some(old) = g.insert(v.key, Opened { made_for: key, _heap: heap, buffer, gpu_va }) {
                self.retired.lock().unwrap().push(old);
            }
        }
        let o = &g[&v.key];
        Some(Window { title: v.title as u64, pc: o.gpu_va + v.offset, bytes: v.len as u64 })
    }

    pub fn buffer_at(&self, va: u64) -> Option<(ID3D12Resource, u64)> {
        let va = va as usize;
        if let Some(v) = bb_xmem::physical::section_view(va) {
            let g = self.sections.lock().unwrap();
            return g.get(&v.key).map(|o| (o.buffer.clone(), v.offset + (va - v.title) as u64));
        }
        let region = bb_xmem::region_at(va)?;
        let g = self.virt.lock().unwrap();
        g.get(&region.base).filter(|o| o.made_for == (region.base, region.size as u64, region.generation)).map(|o| (o.buffer.clone(), (va - region.base) as u64))
    }
}

impl TitleMemory for TitleWindows {
    fn window(&self, va: u64) -> Option<Window> {
        let va = usize::try_from(va).ok()?;
        self.section_window(va).or_else(|| self.virt_window(va))
    }
}
