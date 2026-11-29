
use bb_d3d12::probe::{self, Target};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::core::Interface;

static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Rig {
    dev: ID3D12Device,
    queue: ID3D12CommandQueue,
    messages: Option<ID3D12InfoQueue>,
}

unsafe fn rig() -> Option<Rig> {
    unsafe {
        let mut dbg: Option<ID3D12Debug> = None;
        if D3D12GetDebugInterface(&mut dbg).is_ok() {
            dbg.unwrap().EnableDebugLayer();
        } else {
            println!("no debug layer on this PC: its messages are not checked");
        }
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return None;
        }
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let messages = dev.cast::<ID3D12InfoQueue>().ok();
        if let Some(q) = &messages {
            q.ClearStoredMessages();
        }
        Some(Rig { dev, queue, messages })
    }
}

unsafe fn complaints(rig: &Rig) -> u32 {
    let Some(q) = &rig.messages else { return 0 };
    let mut count = 0;
    unsafe {
        for i in 0..q.GetNumStoredMessages() {
            let mut len = 0usize;
            let _ = q.GetMessage(i, None, &mut len);
            let mut buf = vec![0u64; len.div_ceil(8)];
            let m = buf.as_mut_ptr() as *mut D3D12_MESSAGE;
            if q.GetMessage(i, Some(m), &mut len).is_ok() && (*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                count += ((*m).Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0) as u32;
                println!("debug layer: severity {} id {}: {}", (*m).Severity.0, (*m).ID.0, std::ffi::CStr::from_ptr((*m).pDescription as *const std::ffi::c_char).to_string_lossy());
            }
        }
        q.ClearStoredMessages();
    }
    count
}

unsafe fn texture(dev: &ID3D12Device, dim: D3D12_RESOURCE_DIMENSION, w: u64, h: u32, d: u16, format: i32, flags: D3D12_RESOURCE_FLAGS, samples: u32) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: dim, Width: w, Height: h, DepthOrArraySize: d, MipLevels: 1, Format: DXGI_FORMAT(format), SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 }, Flags: flags, ..Default::default() };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut r) }.unwrap_or_else(|e| panic!("texture format {format}: {e}"));
    r.unwrap()
}

fn transition(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 { Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER { pResource: std::mem::ManuallyDrop::new(Some(r.clone())), Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore: before, StateAfter: after }) },
    }
}

unsafe fn run(rig: &Rig, f: impl FnOnce(&ID3D12GraphicsCommandList)) {
    unsafe {
        let alloc: ID3D12CommandAllocator = rig.dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = rig.dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        f(&list);
        list.Close().expect("the list closes");
        rig.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = rig.dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        rig.queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
    }
}

unsafe fn fill(rig: &Rig, tex: &ID3D12Resource, texel: &dyn Fn(u32, u32, u32) -> Vec<u8>) {
    unsafe {
        let desc = tex.GetDesc();
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let (mut rows, mut row_bytes, mut total) = (0u32, 0u64, 0u64);
        rig.dev.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut fp), Some(&mut rows), Some(&mut row_bytes), Some(&mut total));
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let bd = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: total, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
        let mut up: Option<ID3D12Resource> = None;
        rig.dev.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &bd, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut up).unwrap();
        let up = up.unwrap();
        let mut p = std::ptr::null_mut();
        up.Map(0, None, Some(&mut p)).unwrap();
        let base = p as *mut u8;
        let across = if probe::block_compressed(desc.Format.0) { fp.Footprint.Width.div_ceil(4) } else { fp.Footprint.Width };
        for z in 0..fp.Footprint.Depth {
            for y in 0..rows {
                let mut at = base.add(fp.Offset as usize + (z * rows + y) as usize * fp.Footprint.RowPitch as usize);
                for x in 0..across {
                    let t = texel(x, y, z);
                    std::ptr::copy_nonoverlapping(t.as_ptr(), at, t.len());
                    at = at.add(t.len());
                }
            }
        }
        up.Unmap(0, None);
        run(rig, |list| {
            list.ResourceBarrier(&[transition(tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
            let dst = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(tex), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
            let src = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&up), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp } };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            list.ResourceBarrier(&[transition(tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
        });
    }
}

fn small(f: f32, mantissa: u32) -> u32 {
    if f.is_nan() {
        return (31 << mantissa) | 1;
    }
    if f == 0.0 {
        return 0;
    }
    let e = f.log2().floor() as i32;
    let m = ((f / 2f32.powi(e) - 1.0) * (1u32 << mantissa) as f32).round() as u32;
    (((e + 15) as u32) << mantissa) | m
}

fn encode(format: i32, v: [f32; 4]) -> Vec<u8> {
    let unorm = |x: f32, n: f32| (x.clamp(0.0, 1.0) * n).round() as u32;
    match format {
        2 => v.iter().flat_map(|c| c.to_le_bytes()).collect(),
        10 => v.iter().flat_map(|c| ((small(c.abs(), 10) | if *c < 0.0 { 0x8000 } else { 0 }) as u16).to_le_bytes()).collect(),
        24 => (unorm(v[0], 1023.0) | unorm(v[1], 1023.0) << 10 | unorm(v[2], 1023.0) << 20 | unorm(v[3], 3.0) << 30).to_le_bytes().to_vec(),
        26 => (small(v[0], 6) | small(v[1], 6) << 11 | small(v[2], 5) << 22).to_le_bytes().to_vec(),
        28 => v.iter().map(|c| unorm(*c, 255.0) as u8).collect(),
        87 => [v[2], v[1], v[0], v[3]].iter().map(|c| unorm(*c, 255.0) as u8).collect(),
        41 => v[0].to_le_bytes().to_vec(),
        54 => (small(v[0], 10) as u16).to_le_bytes().to_vec(),
        34 => [v[0], v[1]].iter().flat_map(|c| (small(*c, 10) as u16).to_le_bytes()).collect(),
        56 => (unorm(v[0], 65535.0) as u16).to_le_bytes().to_vec(),
        61 => vec![unorm(v[0], 255.0) as u8],
        _ => panic!("no encoder for format {format}"),
    }
}

fn stored(format: i32, v: [f32; 4]) -> (usize, [f32; 4]) {
    let q = |x: f32, n: f32| (x.clamp(0.0, 1.0) * n).round() / n;
    match format {
        2 | 10 => (4, v),
        24 => (4, [q(v[0], 1023.0), q(v[1], 1023.0), q(v[2], 1023.0), q(v[3], 3.0)]),
        26 => (3, [v[0], v[1], v[2], 1.0]),
        28 | 87 => (4, [q(v[0], 255.0), q(v[1], 255.0), q(v[2], 255.0), q(v[3], 255.0)]),
        34 => (2, [v[0], v[1], 0.0, 1.0]),
        41 | 54 => (1, [v[0], 0.0, 0.0, 1.0]),
        56 => (1, [q(v[0], 65535.0), 0.0, 0.0, 1.0]),
        61 => (1, [q(v[0], 255.0), 0.0, 0.0, 1.0]),
        _ => panic!("format {format}"),
    }
}

const PATTERNS: [&str; 4] = ["zeros", "constant", "gradient", "one odd texel"];

fn pattern(name: &str, format: i32, size: (u32, u32, u32), x: u32, y: u32, z: u32) -> [f32; 4] {
    let float = matches!(format, 2 | 10 | 26 | 41);
    match name {
        "zeros" => [0.0; 4],
        "constant" => [0.5, 1.0, 0.25, 1.0],
        "gradient" => [((x / 8) % 8 + 1) as f32 / 8.0, ((y / 4) % 4) as f32 * 0.5, (z % 4 + 1) as f32 * 0.25, 1.0],
        _ => {
            let centre = (x, y, z) == (size.0 / 2, size.1 / 2, size.2 / 2);
            match (float, centre) {
                (true, true) => [f32::NAN, 2.0, 0.5, 1.0],
                (true, false) => [0.25, 2.0, 0.5, 1.0],
                (false, true) => [1.0, 0.0, 0.0, 0.0],
                (false, false) => [0.0; 4],
            }
        }
    }
}

fn close(a: f32, b: f32) -> bool {
    (a.is_nan() && b.is_nan()) || (a - b).abs() <= 1e-6 * b.abs().max(1.0)
}

#[test]
fn known_contents_are_reported() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let Some(rig) = rig() else { return };
        let mut cases: Vec<(i32, bool, (u32, u32, u32), &str, ID3D12Resource)> = Vec::new();
        for (format, volume) in [(2, false), (10, false), (24, false), (26, false), (28, false), (41, false), (10, true)] {
            let size = if volume { (32, 16, 8) } else { (64, 32, 1) };
            for name in PATTERNS {
                let dim = if volume { D3D12_RESOURCE_DIMENSION_TEXTURE3D } else { D3D12_RESOURCE_DIMENSION_TEXTURE2D };
                let t = texture(&rig.dev, dim, size.0 as u64, size.1, size.2 as u16, format, D3D12_RESOURCE_FLAG_NONE, 1);
                fill(&rig, &t, &|x, y, z| encode(format, pattern(name, format, size, x, y, z)));
                cases.push((format, volume, size, name, t));
            }
        }
        let targets: Vec<Target> = cases.iter().enumerate().map(|(i, c)| Target { resource: c.4.clone(), written: i % 2 == 0, named: i as u32 + 1, shown: i == 0, step: None }).collect();
        let submitted = probe::submit(&rig.dev, &rig.queue, targets).expect("the probe's copies are submitted");
        let (read, bytes) = submitted.cost();
        println!("{} textures, {read} read with {} one-texel copies into a {bytes}-byte read-back buffer", cases.len(), submitted.copies);
        assert_eq!(read, cases.len());
        assert_eq!(submitted.copies as usize, cases.len() * 64);
        assert!(bytes <= cases.len() as u64 * 1024);
        let probed = submitted.finish().expect("the probe reads its buffer");
        assert_eq!(probed.len(), cases.len());
        for (i, ((format, volume, size, name, tex), p)) in cases.iter().zip(&probed).enumerate() {
            println!("{name}: {}", p.line);
            assert_eq!(p.resource, tex.as_raw() as usize);
            let s = p.stats.as_ref().unwrap_or_else(|| panic!("format {format} is decoded"));
            let (points, centre) = probe::points(size.0, size.1, size.2, *volume);
            assert_eq!(points.len(), 64);
            let values: Vec<(usize, [f32; 4])> = points.iter().map(|(x, y, z)| stored(*format, pattern(name, *format, *size, *x, *y, *z))).collect();
            let comps = values[0].0;
            assert_eq!((s.n, s.comps), (64, comps), "format {format} {name}");
            let nonzero = values.iter().filter(|(_, v)| v[..comps.min(3)].iter().any(|c| *c != 0.0)).count();
            let nan = values.iter().filter(|(_, v)| v[..comps].iter().any(|c| !c.is_finite())).count();
            assert_eq!((s.nonzero, s.nan_inf), (nonzero, nan), "format {format} {name}: nonzero, nan/inf");
            for c in 0..comps {
                let finite: Vec<f32> = values.iter().map(|(_, v)| v[c]).filter(|v| v.is_finite()).collect();
                let min = finite.iter().cloned().fold(f32::INFINITY, f32::min);
                let max = finite.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                let mean = (finite.iter().map(|v| *v as f64).sum::<f64>() / finite.len() as f64) as f32;
                assert!(close(s.min[c], min) && close(s.max[c], max) && close(s.mean[c], mean), "format {format} {name} component {c}: min {} max {} mean {}, expected {min} {max} {mean}", s.min[c], s.max[c], s.mean[c]);
                assert!(close(s.centre[c], values[centre].1[c]), "format {format} {name} component {c}: centre {} expected {}", s.centre[c], values[centre].1[c]);
            }
            match *name {
                "zeros" => assert_eq!((s.nonzero, s.nan_inf, s.max[0]), (0, 0, 0.0)),
                "constant" => assert!(s.nonzero == 64 && close(s.min[0], s.max[0]) && s.nan_inf == 0),
                "gradient" => assert!(s.nonzero == 64 && s.max[0] == if *volume { 0.5 } else { 1.0 } && close(s.min[0], stored(*format, [0.125; 4]).1[0])),
                _ if matches!(format, 2 | 10 | 26 | 41) => assert!(s.nan_inf == 1 && s.centre[0].is_nan() && s.min[0] == 0.25 && s.max[0] == 0.25),
                _ => assert!(s.nonzero == 1 && s.centre[0] == 1.0 && s.nan_inf == 0),
            }
            let head = format!("probe {:#x} {}x{}x{} format {format} mip 0: 64 texels; min (", tex.as_raw() as usize, size.0, size.1, size.2);
            assert!(p.line.starts_with(&head), "{}", p.line);
            assert!(p.line.contains(&format!("; nonzero {nonzero} of 64; nan/inf {nan}; centre (")) && p.line.contains("; raw first texel "), "{}", p.line);
            assert!(p.line.contains(&format!("; written-this-frame {}; named {} times", i % 2 == 0, i + 1)), "{}", p.line);
            assert_eq!(p.line.ends_with("; shown"), i == 0);
        }
        assert_eq!(complaints(&rig), 0, "the debug layer complained");
        rig.dev.GetDeviceRemovedReason().expect("the device is alive");
    }
}

#[test]
fn textures_are_back_in_common_and_every_shape_is_copied_cleanly() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let Some(rig) = rig() else { return };
        let d2 = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        let none = D3D12_RESOURCE_FLAG_NONE;
        let depth = texture(&rig.dev, d2, 128, 64, 1, 40, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, 1);
        let depth_stencil = texture(&rig.dev, d2, 128, 64, 1, 19, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, 1);
        let views: ID3D12DescriptorHeap = rig.dev.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 2, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE, NodeMask: 0 }).unwrap();
        let step = rig.dev.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV) as usize;
        let h0 = views.GetCPUDescriptorHandleForHeapStart();
        let h1 = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h0.ptr + step };
        let view = |format: i32| D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT(format), ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() };
        rig.dev.CreateDepthStencilView(&depth, Some(&view(40)), h0);
        rig.dev.CreateDepthStencilView(&depth_stencil, Some(&view(20)), h1);
        run(&rig, |list| {
            list.ResourceBarrier(&[transition(&depth, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_DEPTH_WRITE), transition(&depth_stencil, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_DEPTH_WRITE)]);
            list.ClearDepthStencilView(h0, D3D12_CLEAR_FLAG_DEPTH, 0.25, 0, None);
            list.ClearDepthStencilView(h1, D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL, 0.5, 7, None);
            list.ResourceBarrier(&[transition(&depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COMMON), transition(&depth_stencil, D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_COMMON)]);
        });
        let mut constants: Vec<(i32, ID3D12Resource)> = Vec::new();
        for format in [34, 54, 56, 61, 87] {
            let t = texture(&rig.dev, d2, 40, 24, 1, format, none, 1);
            fill(&rig, &t, &|_, _, _| encode(format, [0.5, 0.25, 1.0, 1.0]));
            constants.push((format, t));
        }
        let line = texture(&rig.dev, d2, 16, 1, 1, 24, none, 1);
        fill(&rig, &line, &|x, _, _| encode(24, [x as f32 / 15.0, 0.0, 0.0, 1.0]));
        let one_d = texture(&rig.dev, D3D12_RESOURCE_DIMENSION_TEXTURE1D, 256, 1, 1, 41, none, 1);
        fill(&rig, &one_d, &|x, _, _| (x as f32).to_le_bytes().to_vec());
        let single = texture(&rig.dev, d2, 1, 1, 1, 28, none, 1);
        fill(&rig, &single, &|_, _, _| vec![255, 0, 0, 255]);
        let array = texture(&rig.dev, d2, 32, 32, 6, 28, none, 1);
        fill(&rig, &array, &|_, _, _| vec![51, 51, 51, 255]);
        let bc1 = texture(&rig.dev, d2, 64, 64, 1, 71, none, 1);
        fill(&rig, &bc1, &|x, y, _| vec![x as u8, y as u8, 0xaa, 0xbb, 1, 2, 3, 4]);
        let bc7 = texture(&rig.dev, d2, 16, 8, 1, 98, none, 1);
        fill(&rig, &bc7, &|_, _, _| vec![0; 16]);
        let uint = texture(&rig.dev, d2, 8, 8, 1, 42, none, 1);
        fill(&rig, &uint, &|x, y, _| (x + y * 8).to_le_bytes().to_vec());
        let shared_exponent = texture(&rig.dev, d2, 8, 8, 1, 67, none, 1);
        let typeless = texture(&rig.dev, d2, 8, 8, 1, 9, none, 1);
        fill(&rig, &typeless, &|_, _, _| encode(10, [1.0, 2.0, 4.0, 1.0]));
        let msaa = texture(&rig.dev, d2, 64, 64, 1, 28, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, 4);
        assert_eq!(complaints(&rig), 0, "the debug layer complained about the test's own setup");

        let mut all: Vec<ID3D12Resource> = vec![depth.clone(), depth_stencil.clone(), line.clone(), one_d.clone(), single.clone(), array.clone(), bc1.clone(), bc7.clone(), uint.clone(), shared_exponent.clone(), typeless.clone(), msaa.clone()];
        all.extend(constants.iter().map(|c| c.1.clone()));
        all.push(depth.clone());
        let targets = || all.iter().map(|r| Target { resource: r.clone(), written: false, named: 1, shown: false, step: None }).collect::<Vec<_>>();
        let first = probe::submit(&rig.dev, &rig.queue, targets()).expect("submitted").finish().expect("read");
        for p in &first {
            println!("{}", p.line);
        }
        assert_eq!(complaints(&rig), 0, "the debug layer complained about the probe's copies");
        rig.dev.GetDeviceRemovedReason().expect("the device is alive after the probe");
        assert_eq!(first.len(), all.len() - 1);
        let of = |r: &ID3D12Resource| first.iter().find(|p| p.resource == r.as_raw() as usize).unwrap();

        let s = of(&depth).stats.clone().unwrap();
        assert_eq!((s.comps, s.min[0], s.max[0], s.nonzero), (1, 0.25, 0.25, 64));
        assert!(of(&depth).line.contains("; named 2 times; read as format 41"), "{}", of(&depth).line);
        let s = of(&depth_stencil).stats.clone().unwrap();
        assert_eq!((s.comps, s.min[0], s.max[0]), (1, 0.5, 0.5));
        for (format, t) in &constants {
            let s = of(t).stats.clone().unwrap();
            let (comps, v) = stored(*format, [0.5, 0.25, 1.0, 1.0]);
            assert_eq!(s.comps, comps);
            for c in 0..comps {
                assert!(close(s.min[c], v[c]) && close(s.max[c], v[c]) && close(s.centre[c], v[c]), "format {format} component {c}: {} {} expected {}", s.min[c], s.max[c], v[c]);
            }
        }
        let s = of(&line).stats.clone().unwrap();
        assert_eq!((s.n, s.min[0], s.max[0], s.nonzero), (16, 0.0, 1.0, 15));
        assert!(close(s.centre[0], stored(24, [8.0 / 15.0, 0.0, 0.0, 1.0]).1[0]));
        let s = of(&one_d).stats.clone().unwrap();
        assert_eq!((s.n, s.min[0], s.max[0], s.centre[0]), (64, 2.0, 254.0, 128.0));
        let s = of(&single).stats.clone().unwrap();
        assert_eq!((s.n, s.centre, s.nonzero), (1, [1.0, 0.0, 0.0, 1.0], 1));
        let s = of(&array).stats.clone().unwrap();
        assert_eq!((s.n, s.min[0], s.max[2]), (64, 0.2, 0.2));
        let s = of(&typeless).stats.clone().unwrap();
        assert_eq!((s.min[1], s.max[2]), (2.0, 4.0));
        assert!(of(&typeless).line.ends_with("; read as format 10"));
        let l = &of(&bc1).line;
        assert!(l.contains("mip 0: 4 blocks of 4x4 texels; block-compressed, raw only; nonzero 4 of 4; raw blocks 0404aabb01020304 0c04aabb01020304 040caabb01020304 0c0caabb01020304;"), "{l}");
        assert!(of(&bc7).line.contains("mip 0: 4 blocks of 4x4 texels; block-compressed, raw only; nonzero 0 of 4; raw blocks 00000000000000000000000000000000 "), "{}", of(&bc7).line);
        let l = &of(&uint).line;
        assert!(l.contains("mip 0: 64 texels; format not decoded; nonzero 63 of 64; raw first 4 texels 00000000 01000000 02000000 03000000;"), "{l}");
        assert!(of(&shared_exponent).line.contains("format 67 mip 0: 64 texels; format not decoded;"));
        assert!(of(&msaa).line.contains("format 28: not read (multisampled, 4 samples); written-this-frame false"), "{}", of(&msaa).line);
        assert!(of(&msaa).stats.is_none());

        let second = probe::submit(&rig.dev, &rig.queue, targets()).expect("submitted again").finish().expect("read again");
        fill(&rig, &single, &|_, _, _| vec![0, 255, 0, 255]);
        let third = probe::submit(&rig.dev, &rig.queue, vec![Target { resource: single.clone(), written: true, named: 1, shown: true, step: None }]).expect("submitted").finish().expect("read");
        assert_eq!(complaints(&rig), 0, "the debug layer complained: a texture was not left in COMMON");
        rig.dev.GetDeviceRemovedReason().expect("the device is alive after the second probe");
        assert_eq!(first.iter().map(|p| &p.line).collect::<Vec<_>>(), second.iter().map(|p| &p.line).collect::<Vec<_>>());
        assert_eq!(third[0].stats.as_ref().unwrap().centre, [0.0, 1.0, 0.0, 1.0]);
        assert!(third[0].line.ends_with("; written-this-frame true; named 1 times; shown"));

        let gone = texture(&rig.dev, d2, 64, 64, 1, 28, none, 1);
        fill(&rig, &gone, &|_, _, _| vec![255, 255, 255, 255]);
        let submitted = probe::submit(&rig.dev, &rig.queue, vec![Target { resource: gone.clone(), written: true, named: 1, shown: false, step: None }]).expect("submitted");
        drop(gone);
        let p = submitted.finish().expect("read");
        assert_eq!(p[0].stats.as_ref().unwrap().min, [1.0; 4]);
        assert_eq!(complaints(&rig), 0);

        if rig.messages.is_some() {
            run(&rig, |list| list.ResourceBarrier(&[transition(&single, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]));
            run(&rig, |list| list.ResourceBarrier(&[transition(&single, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]));
            let n = complaints(&rig);
            println!("control: a texture left in COPY_SOURCE and then used from COMMON gave {n} debug layer errors");
            assert!(n > 0, "the debug layer did not report a texture left out of COMMON: the COMMON check proves nothing");
        }
    }
}

#[test]
fn a_noted_frame_gets_probe_lines_in_its_notes_file() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let Some(rig) = rig() else { return };
        let dir = std::env::temp_dir().join(format!("texel-probe-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("BLACKBEBE_RUNS_DIR", &dir);
        std::env::set_var("BLACKBEBE_FRAME_NOTES", "1");
        std::env::set_var("BLACKBEBE_PROBE_MAX", "4");
        let d2 = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        let make = |w: u64, h: u32, rgba: [u8; 4]| {
            let t = texture(&rig.dev, d2, w, h, 1, 28, D3D12_RESOURCE_FLAG_NONE, 1);
            fill(&rig, &t, &|_, _, _| rgba.to_vec());
            t
        };
        let shown = make(64, 64, [0, 0, 0, 255]);
        let target = make(32, 32, [255, 255, 255, 255]);
        let written = make(128, 128, [0, 0, 0, 0]);
        let read_big = make(256, 256, [51, 51, 51, 255]);
        let read_small = make(8, 8, [9, 9, 9, 9]);
        let dropped_op = make(16, 16, [1, 1, 1, 1]);
        assert!(!bb_d3d12::framenotes::on());
        probe::bound(&dropped_op, true);
        bb_d3d12::framenotes::presented(1199, None, None);
        assert!(bb_d3d12::framenotes::on());
        bb_d3d12::framenotes::note("draw pipeline 0x1 targets [] depth []: a made draw".into());
        probe::bound(&written, true);
        probe::bound(&read_big, false);
        probe::bound(&read_big, false);
        probe::made([target.clone()].into_iter());
        probe::bound(&dropped_op, true);
        probe::not_made();
        probe::bound(&target, false);
        probe::bound(&read_small, false);
        probe::made([shown.clone()].into_iter());
        bb_d3d12::framenotes::presented(1200, Some(&rig.queue), Some(&shown));
        let path = dir.join("frame-notes-1200.txt");
        let started = std::time::Instant::now();
        let text = loop {
            if let Ok(t) = std::fs::read_to_string(&path) {
                if t.contains("probe") {
                    break t;
                }
            }
            assert!(started.elapsed().as_secs() < 20, "no notes file with probe lines at {}", path.display());
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        println!("{text}");
        let raw = |r: &ID3D12Resource| format!("probe {:#x} ", r.as_raw() as usize);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "draw pipeline 0x1 targets [] depth []: a made draw");
        assert!(lines[1].starts_with("shown ["));
        assert!(lines[2].starts_with("probe summary: 4 of 5 textures named by the frame probed (3 written by it; 4 on the chain from the shown buffers, 4 of those probed; limit 4, BLACKBEBE_PROBE_MAX), 4 read with 256 one-texel copies into a "), "{}", lines[2]);
        assert!(lines[3].starts_with(&raw(&shown)) && lines[3].contains("nonzero 0 of 64") && lines[3].ends_with("; written-this-frame true; named 1 times; shown"), "{}", lines[3]);
        assert!(lines[4].starts_with(&raw(&target)) && lines[4].contains("min (1, 1, 1, 1)") && lines[4].ends_with("; written-this-frame true; named 2 times; step 1 from the shown buffer"), "{}", lines[4]);
        assert!(lines[5].starts_with(&raw(&read_small)) && lines[5].contains("nonzero 64 of 64") && lines[5].ends_with("; written-this-frame false; named 1 times; step 1 from the shown buffer"), "{}", lines[5]);
        assert!(lines[6].starts_with(&raw(&read_big)) && lines[6].contains("mean (0.2, 0.2, 0.2, 1)") && lines[6].ends_with("; written-this-frame false; named 2 times; step 2 from the shown buffer"), "{}", lines[6]);
        assert_eq!(lines.len(), 7);
        assert!(!text.contains(&raw(&dropped_op)) && !text.contains(&raw(&written)));
        assert_eq!(complaints(&rig), 0, "the debug layer complained");
        rig.dev.GetDeviceRemovedReason().expect("the device is alive");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn cost_of_a_full_probe() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let Some(rig) = rig() else { return };
        let textures: Vec<ID3D12Resource> = (0..96).map(|i| texture(&rig.dev, D3D12_RESOURCE_DIMENSION_TEXTURE2D, 512, 512, 1, [2, 10, 26, 28][i % 4], D3D12_RESOURCE_FLAG_NONE, 1)).collect();
        for round in 0..3 {
            let targets: Vec<Target> = textures.iter().map(|r| Target { resource: r.clone(), written: true, named: 1, shown: false, step: None }).collect();
            let t = std::time::Instant::now();
            let submitted = probe::submit(&rig.dev, &rig.queue, targets).expect("submitted");
            let submit = t.elapsed();
            let (read, bytes) = submitted.cost();
            let copies = submitted.copies;
            let t = std::time::Instant::now();
            let probed = submitted.finish().expect("read");
            println!("round {round}: {read} textures, {copies} one-texel copies, a {bytes}-byte read-back buffer: submit {:.2} ms (on the queue's worker), wait + read + decode {:.2} ms (on the helper thread){}", submit.as_secs_f64() * 1000.0, t.elapsed().as_secs_f64() * 1000.0, if rig.messages.is_some() { "; WITH the debug layer, which a run does not have" } else { "" });
            assert_eq!((read, copies, probed.len()), (96, 96 * 64, 96));
            assert!(bytes <= 96 * 1024);
        }
        assert_eq!(complaints(&rig), 0);
    }
}
