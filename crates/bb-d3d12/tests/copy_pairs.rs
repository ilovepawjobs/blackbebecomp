
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

fn hr(r: &windows::core::Result<()>) -> String {
    match r {
        Ok(()) => "ok".into(),
        Err(e) => format!("{:#010x}", e.code().0 as u32),
    }
}

struct Rig {
    dev: ID3D12Device,
    queue: ID3D12CommandQueue,
    alloc: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    next: std::cell::Cell<u64>,
}

impl Rig {
    unsafe fn new(debug: bool) -> Result<Rig, String> {
        unsafe {
            if debug {
                let mut dbg: Option<ID3D12Debug> = None;
                if D3D12GetDebugInterface(&mut dbg).is_err() {
                    return Err("no debug layer on this PC".into());
                }
                dbg.unwrap().EnableDebugLayer();
            }
            let mut dev: Option<ID3D12Device> = None;
            if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
                return Err("no device".into());
            }
            let dev = dev.unwrap();
            let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            Ok(Rig { dev, queue, alloc, list, fence, next: std::cell::Cell::new(1) })
        }
    }

    unsafe fn run(&self, f: impl FnOnce(&ID3D12GraphicsCommandList)) -> (String, String) {
        unsafe {
            f(&self.list);
            let closed = self.list.Close();
            if closed.is_ok() {
                self.queue.ExecuteCommandLists(&[Some(self.list.cast::<ID3D12CommandList>().unwrap())]);
                let n = self.next.get();
                self.next.set(n + 1);
                if self.queue.Signal(&self.fence, n).is_ok() {
                    let _ = self.fence.SetEventOnCompletion(n, windows::Win32::Foundation::HANDLE::default());
                }
            }
            let removed = hr(&self.dev.GetDeviceRemovedReason());
            let _ = self.alloc.Reset();
            let _ = self.list.Reset(&self.alloc, None);
            (hr(&closed), removed)
        }
    }

    unsafe fn messages(&self) -> (u32, String) {
        let mut text = String::new();
        let mut count = 0;
        unsafe {
            if let Ok(q) = self.dev.cast::<ID3D12InfoQueue>() {
                for i in 0..q.GetNumStoredMessages() {
                    let mut len = 0usize;
                    let _ = q.GetMessage(i, None, &mut len);
                    let mut buf = vec![0u8; len];
                    let m = buf.as_mut_ptr() as *mut D3D12_MESSAGE;
                    if q.GetMessage(i, Some(m), &mut len).is_ok() && (*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                        count += 1;
                        if count <= 2 {
                            let t = std::ffi::CStr::from_ptr((*m).pDescription as *const std::ffi::c_char).to_string_lossy().replace(['\r', '\n'], " ");
                            text.push_str(&format!(" | id {}: {}", (*m).ID.0, t.chars().take(300).collect::<String>()));
                        }
                    }
                }
                q.ClearStoredMessages();
            }
        }
        (count, text)
    }
}

fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::ManuallyDrop::new(Some(r.clone())), Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: before, StateAfter: after }),
        },
    }
}

fn tex_desc(fmt: i32, w: u64, h: u32, mips: u16, samples: u32, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: w, Height: h, DepthOrArraySize: 1, MipLevels: mips, Format: DXGI_FORMAT(fmt), SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 }, Flags: flags, ..Default::default() }
}

unsafe fn tex(dev: &ID3D12Device, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut r) }.map_err(|e| format!("texture format {} not created: {e}", desc.Format.0))?;
    Ok(r.unwrap())
}

unsafe fn buf(dev: &ID3D12Device, bytes: u64, heap: D3D12_HEAP_TYPE) -> ID3D12Resource {
    let h = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let state = if heap == D3D12_HEAP_TYPE_UPLOAD {
        D3D12_RESOURCE_STATE_GENERIC_READ
    } else if heap == D3D12_HEAP_TYPE_READBACK {
        D3D12_RESOURCE_STATE_COPY_DEST
    } else {
        D3D12_RESOURCE_STATE_COMMON
    };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&h, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }.expect("buffer");
    r.unwrap()
}

fn sub(r: &ID3D12Resource, i: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION { pResource: unsafe { std::mem::transmute_copy(r) }, Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i } }
}

fn placed(r: &ID3D12Resource, fmt: i32, w: u32, h: u32, pitch: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(r) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT(fmt), Width: w, Height: h, Depth: 1, RowPitch: pitch } } },
    }
}

#[derive(Clone)]
struct Grid {
    w: u32,
    h: u32,
    unit: u32,
    bytes: Vec<u8>,
}

impl Grid {
    fn at(&self, x: u32, y: u32) -> &[u8] {
        let i = ((y * self.w + x) * self.unit) as usize;
        &self.bytes[i..i + self.unit as usize]
    }
}

fn depth_value(x: u32, y: u32) -> f32 {
    (1 + x / 8 + 8 * (y / 8)) as f32 / 128.0
}

fn depth_grid(w: u32, h: u32) -> Grid {
    let mut bytes = Vec::new();
    for y in 0..h {
        for x in 0..w {
            bytes.extend_from_slice(&depth_value(x, y).to_le_bytes());
        }
    }
    Grid { w, h, unit: 4, bytes }
}

fn stencil_grid(w: u32, h: u32) -> Grid {
    let mut bytes = Vec::new();
    for y in 0..h {
        for x in 0..w {
            bytes.push((x / 8 + 8 * (y / 8)) as u8);
        }
    }
    Grid { w, h, unit: 1, bytes }
}

fn block_grid(w: u32, h: u32, salt: u32) -> Grid {
    let mut bytes = Vec::new();
    for y in 0..h {
        for x in 0..w {
            for k in 0..4u32 {
                let v = (x + 1).wrapping_mul(0x9E37_79B1) ^ (y + 1).wrapping_mul(0x85EB_CA6B) ^ (k + 1 + salt).wrapping_mul(0xC2B2_AE35);
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    Grid { w, h, unit: 16, bytes }
}

fn compare(dst: &Grid, src: &Grid, (x0, y0, x1, y1): (u32, u32, u32, u32), (dx, dy): (u32, u32)) -> String {
    if dst.unit != src.unit {
        return format!("unit{}vs{}", dst.unit, src.unit);
    }
    for y in y0..y1 {
        for x in x0..x1 {
            let (tx, ty) = (x - x0 + dx, y - y0 + dy);
            if tx >= dst.w || ty >= dst.h {
                return format!("outside({tx},{ty})");
            }
            if dst.at(tx, ty) != src.at(x, y) {
                return format!("DIFFER(at {tx},{ty}: {:02x?} want {:02x?})", &dst.at(tx, ty)[..dst.unit.min(4) as usize], &src.at(x, y)[..src.unit.min(4) as usize]);
            }
        }
    }
    format!("match({})", (x1 - x0) * (y1 - y0))
}

fn unit_of(fmt: i32) -> (u32, u32) {
    match fmt {
        70..=84 | 94..=99 => (4, 16),
        1..=4 => (1, 16),
        60..=65 => (1, 1),
        _ => (1, 4),
    }
}

unsafe fn read_tex(rig: &Rig, t: &ID3D12Resource, subresource: u32, before: D3D12_RESOURCE_STATES) -> Option<Grid> {
    unsafe {
        let desc = t.GetDesc();
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let (mut rows, mut row_bytes, mut total) = (0u32, 0u64, 0u64);
        rig.dev.GetCopyableFootprints(&desc, subresource, 1, 0, Some(&mut fp), Some(&mut rows), Some(&mut row_bytes), Some(&mut total));
        if total == 0 || total == u64::MAX {
            return None;
        }
        let rb = buf(&rig.dev, total, D3D12_HEAP_TYPE_READBACK);
        let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&rb), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp } };
        let (closed, removed) = rig.run(|l| {
            if before != D3D12_RESOURCE_STATE_COPY_SOURCE {
                l.ResourceBarrier(&[transition(t, before, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            l.CopyTextureRegion(&dst, 0, 0, 0, &sub(t, subresource), None);
        });
        if closed != "ok" || removed != "ok" {
            return None;
        }
        let (_, unit) = unit_of(fp.Footprint.Format.0);
        read_buf(&rb, rows, row_bytes as u32, fp.Footprint.RowPitch, unit)
    }
}

unsafe fn read_buf(rb: &ID3D12Resource, rows: u32, row_bytes: u32, pitch: u32, unit: u32) -> Option<Grid> {
    unsafe {
        let mut p = std::ptr::null_mut();
        rb.Map(0, None, Some(&mut p)).ok()?;
        let mut bytes = Vec::new();
        for r in 0..rows {
            bytes.extend_from_slice(std::slice::from_raw_parts((p as *const u8).add((r * pitch) as usize), row_bytes as usize));
        }
        rb.Unmap(0, None);
        Some(Grid { w: row_bytes / unit, h: rows, unit, bytes })
    }
}

unsafe fn upload(dev: &ID3D12Device, g: &Grid, pitch: u32) -> ID3D12Resource {
    unsafe {
        let b = buf(dev, (g.h * pitch) as u64, D3D12_HEAP_TYPE_UPLOAD);
        let mut p = std::ptr::null_mut();
        b.Map(0, None, Some(&mut p)).unwrap();
        let row = (g.w * g.unit) as usize;
        for y in 0..g.h as usize {
            std::ptr::copy_nonoverlapping(g.bytes.as_ptr().add(y * row), (p as *mut u8).add(y * pitch as usize), row);
        }
        b.Unmap(0, None);
        b
    }
}

unsafe fn source(rig: &Rig, kind: &str, plane: u32) -> Result<(ID3D12Resource, u32, Grid), String> {
    unsafe {
        match kind {
            "19" | "20" | "19m" => {
                let samples = if kind == "19m" { 4 } else { 1 };
                let fmt = if kind == "20" { 20 } else { 19 };
                let t = tex(&rig.dev, &tex_desc(fmt, 64, 64, 1, samples, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL), D3D12_RESOURCE_STATE_DEPTH_WRITE)?;
                let heap: ID3D12DescriptorHeap = rig.dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() }).map_err(|e| e.to_string())?;
                let h = heap.GetCPUDescriptorHandleForHeapStart();
                let vd = D3D12_DEPTH_STENCIL_VIEW_DESC {
                    Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                    ViewDimension: if samples > 1 { D3D12_DSV_DIMENSION_TEXTURE2DMS } else { D3D12_DSV_DIMENSION_TEXTURE2D },
                    Flags: D3D12_DSV_FLAG_NONE,
                    Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_DSV { MipSlice: 0 } },
                };
                rig.dev.CreateDepthStencilView(&t, Some(&vd), h);
                let (closed, removed) = rig.run(|l| {
                    for by in 0..8u32 {
                        for bx in 0..8u32 {
                            let r = RECT { left: (bx * 8) as i32, top: (by * 8) as i32, right: (bx * 8 + 8) as i32, bottom: (by * 8 + 8) as i32 };
                            l.ClearDepthStencilView(h, D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL, depth_value(bx * 8, by * 8), (bx + 8 * by) as u8, Some(&[r]));
                        }
                    }
                    l.ResourceBarrier(&[transition(&t, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                });
                if closed != "ok" || removed != "ok" {
                    return Err(format!("the depth source was not filled (close {closed}, removed {removed})"));
                }
                Ok((t, plane, if plane == 0 { depth_grid(64, 64) } else { stencil_grid(64, 64) }))
            }
            "3" | "4" | "3mip" => {
                let (size, mips, s) = if kind == "3mip" { (32, 2, 1) } else { (16, 1, 0) };
                let fmt = if kind == "4" { 4 } else { 3 };
                let t = tex(&rig.dev, &tex_desc(fmt, size, size as u32, mips, 1, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COPY_DEST)?;
                let g = block_grid(16, 16, 7);
                let up = upload(&rig.dev, &g, 256);
                let (closed, removed) = rig.run(|l| {
                    l.CopyTextureRegion(&sub(&t, s), 0, 0, 0, &placed(&up, fmt, 16, 16, 256), None);
                    l.ResourceBarrier(&[transition(&t, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                });
                if closed != "ok" || removed != "ok" {
                    return Err(format!("the 128-bit source was not filled (close {closed}, removed {removed})"));
                }
                Ok((t, s, g))
            }
            k => Err(format!("no source kind {k}")),
        }
    }
}

fn destination(fmt: i32, src: &Grid, mip: bool) -> (D3D12_RESOURCE_DESC, u32) {
    let (k, _) = unit_of(fmt);
    let m = if mip { 2 } else { 1 };
    (tex_desc(fmt, (src.w * k * m) as u64, src.h * k * m, m as u16, 1, D3D12_RESOURCE_FLAG_NONE), mip as u32)
}

const PART: (u32, u32, u32, u32) = (4, 4, 12, 12);
const PART_AT: (u32, u32) = (2, 6);

fn result(case: &str, debug: bool, rig: &Rig, setup: Result<(String, String, String), String>) -> String {
    let (count, messages) = if debug { unsafe { rig.messages() } } else { (0, String::new()) };
    match setup {
        Ok((closed, removed, bytes)) => format!("RESULT {case} debug={} close={closed} removed={removed} messages={count} bytes={bytes}{messages}", debug as u8),
        Err(e) => format!("RESULT {case} debug={} setup failed: {e} messages={count}{messages}", debug as u8),
    }
}

fn run_case(case: &str, debug: bool) -> String {
    let p: Vec<&str> = case.split(':').collect();
    unsafe {
        let rig = match Rig::new(debug) {
            Ok(r) => r,
            Err(e) => return format!("RESULT {case} debug={} {e}", debug as u8),
        };
        let num = |s: &str| s.parse::<i32>().unwrap_or(0);
        let r = (|| -> Result<(String, String, String), String> {
            match p[0] {
                "t2t" => {
                    let (src, s, g) = source(&rig, p[1], num(p[2]) as u32)?;
                    let (dd, ds) = destination(num(p[3]), &g, p[1] == "3mip");
                    let dst = tex(&rig.dev, &dd, D3D12_RESOURCE_STATE_COPY_DEST)?;
                    let _ = rig.messages();
                    let (k, _) = unit_of(num(p[3]));
                    let part = p[4] == "p";
                    let b = D3D12_BOX { left: PART.0, top: PART.1, front: 0, right: PART.2, bottom: PART.3, back: 1 };
                    let (closed, removed) = rig.run(|l| l.CopyTextureRegion(&sub(&dst, ds), if part { PART_AT.0 * k } else { 0 }, if part { PART_AT.1 * k } else { 0 }, 0, &sub(&src, s), part.then_some(&b as *const D3D12_BOX)));
                    let bytes = if closed == "ok" && removed == "ok" {
                        match read_tex(&rig, &dst, ds, D3D12_RESOURCE_STATE_COPY_DEST) {
                            Some(got) => if part { compare(&got, &g, PART, PART_AT) } else { compare(&got, &g, (0, 0, g.w, g.h), (0, 0)) },
                            None => "not-read".into(),
                        }
                    } else {
                        "not-run".into()
                    };
                    Ok((closed, removed, bytes))
                }
                "t2b" => {
                    let (src, s, g) = source(&rig, p[1], num(p[2]) as u32)?;
                    let f = num(p[3]);
                    let (k, unit) = unit_of(f);
                    if unit != g.unit {
                        return Err(format!("footprint unit {unit} for a source of unit {}", g.unit));
                    }
                    let pitch = (g.w * g.unit).next_multiple_of(256);
                    let rb = buf(&rig.dev, (pitch * g.h) as u64, D3D12_HEAP_TYPE_READBACK);
                    let _ = rig.messages();
                    let part = p[4] == "p";
                    let b = D3D12_BOX { left: PART.0, top: PART.1, front: 0, right: PART.2, bottom: PART.3, back: 1 };
                    let (closed, removed) = rig.run(|l| l.CopyTextureRegion(&placed(&rb, f, g.w * k, g.h * k, pitch), 0, 0, 0, &sub(&src, s), part.then_some(&b as *const D3D12_BOX)));
                    let bytes = if closed == "ok" && removed == "ok" {
                        match read_buf(&rb, g.h, g.w * g.unit, pitch, g.unit) {
                            Some(got) => if part { compare(&got, &g, PART, (0, 0)) } else { compare(&got, &g, (0, 0, g.w, g.h), (0, 0)) },
                            None => "not-read".into(),
                        }
                    } else {
                        "not-run".into()
                    };
                    Ok((closed, removed, bytes))
                }
                "b2t" => {
                    let (f, d) = (num(p[1]), num(p[2]));
                    let (fk, funit) = unit_of(f);
                    let (dk, dunit) = unit_of(d);
                    let g = if dunit == 16 { block_grid(16, 16, 3) } else { depth_grid(64, 64) };
                    let pitch = (g.w * g.unit).next_multiple_of(256);
                    let up = upload(&rig.dev, &g, pitch);
                    let (dd, ds) = destination(d, &g, false);
                    let dst = tex(&rig.dev, &dd, D3D12_RESOURCE_STATE_COPY_DEST)?;
                    let _ = rig.messages();
                    let (fw, fh) = (g.w * g.unit / funit * fk, g.h * fk);
                    let part = p[3] == "p";
                    let scale = fk * g.unit / funit;
                    let b = D3D12_BOX { left: PART.0 * scale, top: PART.1 * fk, front: 0, right: PART.2 * scale, bottom: PART.3 * fk, back: 1 };
                    let (closed, removed) = rig.run(|l| l.CopyTextureRegion(&sub(&dst, ds), if part { PART_AT.0 * dk } else { 0 }, if part { PART_AT.1 * dk } else { 0 }, 0, &placed(&up, f, fw, fh, pitch), part.then_some(&b as *const D3D12_BOX)));
                    let bytes = if closed == "ok" && removed == "ok" {
                        match read_tex(&rig, &dst, ds, D3D12_RESOURCE_STATE_COPY_DEST) {
                            Some(got) => if part { compare(&got, &g, PART, PART_AT) } else { compare(&got, &g, (0, 0, g.w, g.h), (0, 0)) },
                            None => "not-read".into(),
                        }
                    } else {
                        "not-run".into()
                    };
                    Ok((closed, removed, bytes))
                }
                "layer" | "buffer" => layer_case(&rig, &p),
                other => Err(format!("no case kind {other}")),
            }
        })();
        result(case, debug, &rig, r)
    }
}

unsafe fn layer_case(rig: &Rig, p: &[&str]) -> Result<(String, String, String), String> {
    use bb_d3d12::draw::{CopyWay, copy_way, record_through_buffer, through_buffer_plan};
    unsafe {
        let (src, s, g) = source(rig, p[1], 0)?;
        let d: i32 = p[2].parse().unwrap_or(0);
        let part = p[3] == "p";
        let flags = p.get(4).and_then(|f| u32::from_str_radix(f, 16).ok()).unwrap_or(0);
        let (dd, ds) = destination(d, &g, p[1] == "3mip");
        let dst = tex(&rig.dev, &dd, D3D12_RESOURCE_STATE_COPY_DEST)?;
        let (k, _) = unit_of(d);
        let b = D3D12_BOX { left: PART.0, top: PART.1, front: 0, right: PART.2, bottom: PART.3, back: 1 };
        let at = if part { (PART_AT.0 * k, PART_AT.1 * k, 0) } else { (0, 0, 0) };
        let _ = rig.messages();
        let way = if p[0] == "buffer" {
            through_buffer_plan(&rig.dev, &src.GetDesc(), s, &dst.GetDesc(), ds, k, at, part.then_some(&b)).map(CopyWay::ThroughBuffer)
        } else {
            copy_way(&rig.dev, &src.GetDesc(), s, &dst.GetDesc(), ds, flags, at, part.then_some(&b))
        };
        let way = match way {
            Ok(w) => w,
            Err(why) => return Ok(("-".into(), "-".into(), format!("REFUSED({why})"))),
        };
        let _ = rig.messages();
        let (name, closed, removed) = match &way {
            CopyWay::Direct => {
                let (c, r) = rig.run(|l| l.CopyTextureRegion(&sub(&dst, ds), at.0, at.1, at.2, &sub(&src, s), part.then_some(&b as *const D3D12_BOX)));
                ("direct".to_string(), c, r)
            }
            CopyWay::ThroughBuffer(plan) => {
                let mid = buf(&rig.dev, plan.bytes, D3D12_HEAP_TYPE_DEFAULT);
                let (c, r) = rig.run(|l| {
                    record_through_buffer(l, &src, s, &dst, ds, at, part.then_some(&b), &mid, plan);
                    record_through_buffer(l, &src, s, &dst, ds, at, part.then_some(&b), &mid, plan);
                });
                (format!("through-buffer-{}-bytes", plan.bytes), c, r)
            }
        };
        let bytes = if closed == "ok" && removed == "ok" {
            match read_tex(rig, &dst, ds, D3D12_RESOURCE_STATE_COPY_DEST) {
                Some(got) => if part { compare(&got, &g, PART, PART_AT) } else { compare(&got, &g, (0, 0, g.w, g.h), (0, 0)) },
                None => "not-read".into(),
            }
        } else {
            "not-run".into()
        };
        Ok((closed, removed, format!("{bytes} way={name}")))
    }
}

#[test]
#[ignore]
fn one_case() {
    let Ok(case) = std::env::var("BB_COPY_CASE") else { return };
    println!("{}", run_case(&case, std::env::var("BB_COPY_DEBUG").is_ok_and(|v| v == "1")));
}

fn child(case: &str, debug: bool) -> String {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "one_case", "--nocapture", "--test-threads=1"])
        .env("BB_COPY_CASE", case)
        .env("BB_COPY_DEBUG", if debug { "1" } else { "0" })
        .output()
        .expect("the test binary runs itself");
    let text = String::from_utf8_lossy(&out.stdout);
    match text.lines().find_map(|l| l.find("RESULT ").map(|i| &l[i..])) {
        Some(l) => l.to_string(),
        None => format!("RESULT {case} debug={} the process ended without a result (exit {:?})", debug as u8, out.status.code()),
    }
}

fn unavailable(line: &str) -> bool {
    line.contains("no device") || line.contains("no debug layer")
}

fn accepted(line: &str) -> bool {
    line.contains("close=ok") && line.contains("removed=ok") && line.contains("bytes=match(") && (line.contains("debug=0") || line.contains("messages=0"))
}

const MEASURED: &[&str] = &[
    "t2t:19:0:39:w",
    "t2t:19:0:41:w",
    "t2t:20:0:41:w",
    "t2t:19:0:39:p",
    "t2t:20:0:39:w",
    "t2t:19m:0:39:w",
    "t2t:3:0:41:w",
    "t2t:19:0:60:w",
    "t2t:3:0:77:w",
    "t2t:3:0:97:w",
    "t2t:3:0:98:w",
    "t2t:3:0:99:w",
    "t2t:3:0:95:w",
    "t2t:4:0:98:w",
    "t2t:4:0:99:w",
    "t2t:3:0:98:p",
    "t2t:3mip:0:98:w",
    "t2b:19:0:39:w",
    "t2b:19:0:41:w",
    "t2b:19:0:40:w",
    "t2b:19:0:39:p",
    "t2b:20:0:39:w",
    "t2b:19:1:60:w",
    "t2b:19m:0:39:w",
    "t2b:3:0:3:w",
    "t2b:3:0:3:p",
    "t2b:3:0:98:w",
    "b2t:39:39:w",
    "b2t:41:39:w",
    "b2t:39:41:w",
    "b2t:41:41:w",
    "b2t:39:39:p",
    "b2t:98:98:w",
    "b2t:97:98:w",
    "b2t:98:99:w",
    "b2t:99:99:w",
    "b2t:98:97:w",
    "b2t:3:98:w",
    "b2t:98:98:p",
];

#[test]
fn measure_copy_pairs() {
    let mut lines = Vec::new();
    for case in MEASURED {
        for debug in [true, false] {
            let line = child(case, debug);
            if unavailable(&line) {
                println!("skipped: {line}");
                return;
            }
            println!("{line}");
            lines.push((*case, debug, line));
        }
    }
    println!("\ncase                 debug-layer  no-debug-layer");
    for case in MEASURED {
        let of = |d: bool| lines.iter().find(|(c, dbg, _)| c == case && *dbg == d).map(|(_, _, l)| if accepted(l) { "accepted" } else { "REFUSED " }).unwrap_or("?");
        println!("{case:<20} {}     {}", of(true), of(false));
    }
    for (case, want) in RELIED {
        for debug in [true, false] {
            let line = &lines.iter().find(|(c, d, _)| c == case && *d == debug).unwrap().2;
            if *want || debug {
                assert_eq!(accepted(line), *want, "copy_way relies on this: {line}");
            }
        }
    }
}

const RELIED: &[(&str, bool)] = &[
    ("t2t:19:0:39:w", true),
    ("t2t:19:0:41:w", true),
    ("t2t:20:0:39:w", true),
    ("t2t:20:0:41:w", true),
    ("t2t:19:0:39:p", true),
    ("t2t:3:0:95:w", true),
    ("t2t:3:0:97:w", true),
    ("t2t:3:0:98:w", true),
    ("t2t:3:0:99:w", true),
    ("t2t:4:0:98:w", true),
    ("t2t:4:0:99:w", true),
    ("t2t:3:0:98:p", true),
    ("t2t:3mip:0:98:w", true),
    ("t2t:19m:0:39:w", false),
    ("t2t:3:0:41:w", false),
    ("t2t:19:0:60:w", false),
];

const LAYER: &[(&str, &str)] = &[
    ("layer:19:39:w:0", "way=direct"),
    ("layer:19:39:w:80", "way=direct"),
    ("layer:19:41:p:80", "way=direct"),
    ("layer:20:41:w:80", "way=direct"),
    ("layer:3:98:w:0", "way=direct"),
    ("layer:3:99:p:0", "way=direct"),
    ("layer:3:97:w:0", "way=direct"),
    ("layer:3mip:98:w:0", "way=direct"),
    ("layer:3:77:w:0", "way=direct"),
    ("layer:19m:39:w:80", "REFUSED(texture copy from a 4-sample texture to a 1-sample one"),
    ("layer:19:39:w:100", "REFUSED(texture copy with flags 0x100 (COPY_STENCIL_SAMPLE_TO_RED)"),
    ("layer:19:39:w:180", "REFUSED(texture copy with flags 0x180 (COPY_STENCIL_SAMPLE_TO_GREEN)"),
    ("layer:19:39:w:200", "REFUSED(texture copy with flags 0x200 (COPY_DEPTH_STENCIL_SAMPLES_TO_RED_GREEN)"),
    ("layer:3:41:w:0", "REFUSED(texture copy between PC formats 3 and 41 (not a D3D12 copy pair)"),
    ("buffer:19:39:w", "way=through-buffer-32512-bytes"),
    ("buffer:19:41:p", "way=through-buffer-32512-bytes"),
    ("buffer:20:39:p", "way=through-buffer-32512-bytes"),
    ("buffer:3:98:w", "way=through-buffer-4096-bytes"),
    ("buffer:3:99:p", "way=through-buffer-4096-bytes"),
    ("buffer:3mip:98:w", "way=through-buffer-4096-bytes"),
];

#[test]
fn layer_copies_arrive() {
    for (case, want) in LAYER {
        for debug in [true, false] {
            let line = child(case, debug);
            if unavailable(&line) {
                println!("skipped: {line}");
                return;
            }
            println!("{line}");
            if want.starts_with("REFUSED") {
                assert!(line.contains(want), "{case}: wanted {want}: {line}");
            } else {
                assert!(accepted(&line) && line.contains(want), "{case}: wanted {want}: {line}");
            }
        }
    }
}
