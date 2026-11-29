use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

unsafe fn buffer(dev: &ID3D12Device, bytes: u64, heap: D3D12_HEAP_TYPE) -> ID3D12Resource {
    let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let state = if heap == D3D12_HEAP_TYPE_READBACK { D3D12_RESOURCE_STATE_COPY_DEST } else { D3D12_RESOURCE_STATE_GENERIC_READ };
    let mut r: Option<ID3D12Resource> = None;
    unsafe { dev.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }.expect("a buffer");
    r.unwrap()
}

#[test]
fn the_cards_copy_equals_the_titles_memory_after_random_writes() {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE};
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("no Direct3D 12 device: skipped");
            return;
        }
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let mut fence_value = 0u64;

        bb_xmem::watch::set_enabled(true);
        let region = 4usize << 20;
        let watched = bb_xmem::XMemVirtualAlloc(std::ptr::null_mut(), region, bb_xmem::MEM_2MB_PAGES | MEM_RESERVE | MEM_COMMIT, bb_xmem::XMEM_GRAPHICS, PAGE_READWRITE | bb_xmem::PAGE_GRAPHICS_READWRITE) as usize;
        let plain = bb_xmem::XMemVirtualAlloc(std::ptr::null_mut(), region, MEM_RESERVE | MEM_COMMIT, bb_xmem::XMEM_CPU, PAGE_READWRITE) as usize;
        assert!(watched != 0 && plain != 0);
        assert!(bb_xmem::watch::covers(watched) && !bb_xmem::watch::covers(plain));

        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for (label, base) in [("write-watched graphics memory", watched), ("memory that is not watched (fingerprints)", plain)] {
            let va = (base + 0x4600) as u64;
            let bytes = (2u64 << 20) + 0x1234;
            let room = bytes.next_multiple_of(65536);
            let copies: Vec<(ID3D12Resource, *mut u8)> = (0..4)
                .map(|_| {
                    let r = buffer(&dev, room, D3D12_HEAP_TYPE_UPLOAD);
                    let mut p = std::ptr::null_mut();
                    r.Map(0, None, Some(&mut p)).unwrap();
                    (r, p as *mut u8)
                })
                .collect();
            let mut held: Vec<Vec<u64>> = vec![Vec::new(); 4];
            let read_back = buffer(&dev, room, D3D12_HEAP_TYPE_READBACK);
            let mut versions = bb_d3d12::watched::Versions::default();
            let (mut copied, mut rounds_without_copy) = (0u64, 0);
            let rounds = 300;
            for round in 0..rounds {
                let writes = if round % 5 == 4 { 0 } else { rnd() % 13 };
                for _ in 0..writes {
                    let len = 1 + (rnd() % 6000) as usize;
                    let at = base + (rnd() as usize % (region - len));
                    for i in 0..len {
                        ((at + i) as *mut u8).write_volatile(rnd() as u8);
                    }
                }
                versions.update(va, bytes);
                let k = round % 4;
                let n = versions.bring(va, bytes, copies[k].1, &mut held[k]);
                copied += n;
                rounds_without_copy += usize::from(n == 0);
                list.CopyBufferRegion(&read_back, 0, &copies[k].0, 0, room);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
                fence_value += 1;
                queue.Signal(&fence, fence_value).unwrap();
                if fence.GetCompletedValue() < fence_value {
                    fence.SetEventOnCompletion(fence_value, windows::Win32::Foundation::HANDLE::default()).unwrap();
                }
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
                let mut p = std::ptr::null_mut();
                read_back.Map(0, None, Some(&mut p)).unwrap();
                let card = std::slice::from_raw_parts(p as *const u8, bytes as usize);
                let memory = std::slice::from_raw_parts(va as *const u8, bytes as usize);
                if card != memory {
                    let at = card.iter().zip(memory).position(|(a, b)| a != b).unwrap();
                    panic!("{label}, round {round}: the card's copy differs from the title's memory at byte {at:#x} of the view");
                }
                read_back.Unmap(0, None);
            }
            use std::sync::atomic::Ordering::Relaxed;
            println!(
                "{label}: {rounds} rounds, the card's copy equal every round; {:.1} MB copied of {:.0} MB a copy-everything bridge would move; {rounds_without_copy} rounds copied nothing; chunks: {:.0} MB skipped unread, {:.0} MB seen written, {:.0} MB fingerprinted",
                copied as f64 / 1048576.0,
                (bytes * rounds as u64) as f64 / 1048576.0,
                bb_d3d12::watched::UNWRITTEN.swap(0, Relaxed) as f64 / 1048576.0,
                bb_d3d12::watched::WRITTEN.swap(0, Relaxed) as f64 / 1048576.0,
                bb_d3d12::watched::HASHED.swap(0, Relaxed) as f64 / 1048576.0
            );
        }
        let (us, calls, pages, bytes) = bb_xmem::watch::take_stats();
        println!("GetWriteWatch: {calls} calls, {:.2} ms in all, {pages} pages reported written; {} MB watched", us as f64 / 1000.0, bytes >> 20);
        assert!(dev.GetDeviceRemovedReason().is_ok());
    }
}
