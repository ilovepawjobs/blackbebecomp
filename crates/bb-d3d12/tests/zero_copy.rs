
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;
use windows_sys::Win32::System::Memory as M;

const SIZE: usize = 64 << 20;

struct Rig {
    dev: ID3D12Device3,
    queue: ID3D12CommandQueue,
}

fn rig() -> Option<Rig> {
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return None;
        }
        let dev: ID3D12Device3 = dev?.cast().ok()?;
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).ok()?;
        Some(Rig { dev, queue })
    }
}

fn buffer_desc(width: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: width, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, Flags: flags, ..Default::default() }
}

fn gpu_read(rig: &Rig, src: &ID3D12Resource) -> (Vec<u8>, f64) {
    unsafe {
        let mut vram: Option<ID3D12Resource> = None;
        rig.dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &buffer_desc(SIZE as u64, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COMMON, None, &mut vram).unwrap();
        let vram = vram.unwrap();
        let mut back: Option<ID3D12Resource> = None;
        rig.dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &buffer_desc(SIZE as u64, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back).unwrap();
        let back = back.unwrap();
        let fence: ID3D12Fence = rig.dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let run = |n: u64, f: &dyn Fn(&ID3D12GraphicsCommandList)| -> f64 {
            let alloc: ID3D12CommandAllocator = rig.dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = rig.dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            f(&list);
            list.Close().unwrap();
            let t = std::time::Instant::now();
            rig.queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
            rig.queue.Signal(&fence, n).unwrap();
            fence.SetEventOnCompletion(n, windows::Win32::Foundation::HANDLE::default()).unwrap();
            t.elapsed().as_secs_f64() * 1000.0
        };
        let ms = run(1, &|l| l.CopyBufferRegion(&vram, 0, src, 0, SIZE as u64));
        run(2, &|l| l.CopyBufferRegion(&back, 0, &vram, 0, SIZE as u64));
        let mut p = std::ptr::null_mut();
        back.Map(0, None, Some(&mut p)).unwrap();
        let v = std::slice::from_raw_parts(p as *const u8, SIZE).to_vec();
        back.Unmap(0, None);
        (v, ms)
    }
}

fn fill(p: *mut u8, seed: u8) {
    let s = unsafe { std::slice::from_raw_parts_mut(p, SIZE) };
    for (k, b) in s.iter_mut().enumerate() {
        *b = (k as u32).wrapping_mul(2654435761).rotate_left(seed as u32 % 31) as u8 ^ seed;
    }
}

fn probe(rig: &Rig, name: &str, p: *mut u8, section: Option<windows::Win32::Foundation::HANDLE>) -> Result<String, String> {
    unsafe {
        let heap: ID3D12Heap = match section {
            Some(h) => rig.dev.OpenExistingHeapFromFileMapping(h).map_err(|e| format!("OpenExistingHeapFromFileMapping: {e}"))?,
            None => rig.dev.OpenExistingHeapFromAddress(p as *const _).map_err(|e| format!("OpenExistingHeapFromAddress: {e}"))?,
        };
        let hd = heap.GetDesc();
        let mut last = String::new();
        let mut buf: Option<ID3D12Resource> = None;
        for flags in [D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER] {
            match rig.dev.CreatePlacedResource(&heap, 0, &buffer_desc(SIZE as u64, flags), D3D12_RESOURCE_STATE_COMMON, None, &mut buf) {
                Ok(()) => break,
                Err(e) => last = format!("CreatePlacedResource (flags {:#x}): {e}", flags.0),
            }
        }
        let buf = buf.ok_or(last)?;
        fill(p, 1);
        let (seen, ms) = gpu_read(rig, &buf);
        let first_ok = seen == std::slice::from_raw_parts(p, SIZE);
        fill(p, 2);
        let (seen2, _) = gpu_read(rig, &buf);
        let second_ok = seen2 == std::slice::from_raw_parts(p, SIZE);
        Ok(format!(
            "{name}: heap {} MB, type {:?}, CPU page {:?}, pool {:?}, flags {:#x}; bytes the card read equal: first {first_ok}, after a CPU change {second_ok}; 64 MB copy {ms:.2} ms ({:.1} GB/s with submission)",
            hd.SizeInBytes >> 20,
            hd.Properties.Type,
            hd.Properties.CPUPageProperty,
            hd.Properties.MemoryPoolPreference,
            hd.Flags.0,
            SIZE as f64 / (ms / 1000.0) / 1e9
        ))
    }
}

#[test]
fn the_card_reads_cpu_memory_in_place() {
    let Some(rig) = rig() else { return };
    let mut lines = Vec::new();
    unsafe {
        let plain = M::VirtualAlloc(std::ptr::null(), SIZE, M::MEM_RESERVE | M::MEM_COMMIT, M::PAGE_READWRITE) as *mut u8;
        lines.push(probe(&rig, "plain", plain, None));
        let watched = M::VirtualAlloc(std::ptr::null(), SIZE, M::MEM_RESERVE | M::MEM_COMMIT | 0x200000, M::PAGE_READWRITE) as *mut u8;
        lines.push(if watched.is_null() { Err("MEM_WRITE_WATCH allocation failed".into()) } else { probe(&rig, "write-watch", watched, None) });
        let section = M::CreateFileMappingW(windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE, std::ptr::null(), M::PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
        let view = M::MapViewOfFile(section, M::FILE_MAP_ALL_ACCESS, 0, 0, SIZE).Value as *mut u8;
        lines.push(probe(&rig, "section by address", view, None));
        lines.push(probe(&rig, "section by handle", view, Some(windows::Win32::Foundation::HANDLE(section as *mut _))));
        let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
        let ph = M::VirtualAlloc2(process, std::ptr::null(), SIZE, M::MEM_RESERVE | M::MEM_RESERVE_PLACEHOLDER, M::PAGE_NOACCESS, std::ptr::null_mut(), 0) as *mut u8;
        let section2 = M::CreateFileMappingW(windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE, std::ptr::null(), M::PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
        let mapped = M::MapViewOfFile3(section2, process, ph as *const _, 0, SIZE, M::MEM_REPLACE_PLACEHOLDER, M::PAGE_READWRITE, std::ptr::null_mut(), 0).Value as *mut u8;
        lines.push(if mapped.is_null() { Err("MapViewOfFile3 into the placeholder failed".into()) } else { probe(&rig, "placeholder + MapViewOfFile3", mapped, None) });
        for l in &lines {
            match l {
                Ok(s) => println!("OK   {s}"),
                Err(e) => println!("FAIL {e}"),
            }
        }
        M::UnmapViewOfFile2(process, M::MEMORY_MAPPED_VIEW_ADDRESS { Value: mapped as *mut _ }, 0);
        windows_sys::Win32::Foundation::CloseHandle(section2);
        M::UnmapViewOfFile(M::MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ });
        windows_sys::Win32::Foundation::CloseHandle(section);
        M::VirtualFree(plain as *mut _, 0, M::MEM_RELEASE);
        M::VirtualFree(watched as *mut _, 0, M::MEM_RELEASE);
    }
    let plain = lines[0].as_ref().expect("plain memory opens as a heap");
    assert!(plain.contains("first true") && plain.contains("after a CPU change true"), "{plain}");
}
