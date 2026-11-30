
use bb_d3d12::rtpc::TitleMemory;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const KB64: usize = 64 << 10;

fn copy_back(dev: &ID3D12Device, queue: &ID3D12CommandQueue, src: &ID3D12Resource, offset: u64, bytes: u64) -> Vec<u8> {
    unsafe {
        let d = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
        let mut back: Option<ID3D12Resource> = None;
        dev.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back).unwrap();
        let back = back.unwrap();
        let alloc: ID3D12CommandAllocator = dev.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = dev.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        list.CopyBufferRegion(&back, 0, src, offset, bytes);
        list.Close().unwrap();
        queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>().unwrap())]);
        let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
        let mut p = std::ptr::null_mut();
        back.Map(0, None, Some(&mut p)).unwrap();
        let v = std::slice::from_raw_parts(p as *const u8, bytes as usize).to_vec();
        back.Unmap(0, None);
        v
    }
}

fn pattern(p: *mut u8, n: usize, seed: u32) {
    for k in 0..n {
        unsafe { p.add(k).write((k as u32).wrapping_mul(2654435761).rotate_left(seed) as u8 ^ seed as u8) };
    }
}

fn card_read(dev: &ID3D12Device, queue: &ID3D12CommandQueue, w: &bb_d3d12::titlemem::TitleWindows, va: usize, n: usize) -> Vec<u8> {
    let win = w.window(va as u64).expect("a window holds the address");
    assert!(win.pc_of(va as u64, n as u64).is_some(), "the range lies in one window");
    let (buf, off) = w.buffer_at(va as u64).expect("the window's buffer");
    copy_back(dev, queue, &buf, off, n as u64)
}

#[test]
fn the_card_reads_title_memory_in_place() {
    unsafe {
        let mut dev: Option<ID3D12Device> = None;
        if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut dev).is_err() {
            println!("skipped: no device");
            return;
        }
        let dev = dev.unwrap();
        let queue: ID3D12CommandQueue = dev.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let w = bb_d3d12::titlemem::TitleWindows::new(&dev).unwrap();

        let n = 4 << 20;
        let v = bb_xmem::XMemVirtualAlloc(std::ptr::null_mut(), n, 0x3000, 0x2, 0x4) as *mut u8;
        assert!(!v.is_null(), "XMemVirtualAlloc");
        pattern(v, n, 3);
        let at = v as usize + 123_456;
        let got = card_read(&dev, &queue, &w, at, 300_000);
        assert!(got == std::slice::from_raw_parts(at as *const u8, 300_000), "virtual: the card read the CPU's bytes");
        pattern(v, n, 9);
        let got = card_read(&dev, &queue, &w, at, 300_000);
        assert!(got == std::slice::from_raw_parts(at as *const u8, 300_000), "virtual: the card saw the CPU's change");
        println!("XMemVirtualAlloc: 300,000 bytes read in place by the card, before and after a CPU change");

        let mut count = 8usize;
        let mut pages = [0usize; 8];
        assert_eq!(bb_xmem::physical::XMemAllocatePhysicalPages(0x2, &mut count, pages.as_mut_ptr()), 1, "XMemAllocatePhysicalPages");
        let res = bb_xmem::XMemVirtualAlloc(std::ptr::null_mut(), 8 * KB64, bb_xmem::MEM_64K_PAGES | 0x2000, 0x2 | bb_xmem::XMEM_MAPPABLE, 0x4) as *mut u8;
        assert!(!res.is_null(), "the mappable reservation");
        let order = [pages[3], pages[2], pages[1], pages[0], pages[4], pages[5], pages[6], pages[7]];
        assert!(!bb_xmem::physical::XMemMapPhysicalPages(res as *mut _, 8, order.as_ptr()).is_null(), "XMemMapPhysicalPages");
        pattern(res, 8 * KB64, 5);
        for (va, len) in [(res as usize + 4 * KB64 + 1000, 3 * KB64 - 2000), (res as usize + 100, KB64 - 200), (res as usize + 2 * KB64 + 7, 999)] {
            let got = card_read(&dev, &queue, &w, va, len);
            assert!(got == std::slice::from_raw_parts(va as *const u8, len), "physical at {va:#x}: the card read the CPU's bytes");
        }
        pattern(res, 8 * KB64, 11);
        let va = res as usize + 5 * KB64;
        let got = card_read(&dev, &queue, &w, va, KB64);
        assert!(got == std::slice::from_raw_parts(va as *const u8, KB64), "physical: the card saw the CPU's change");
        println!("physical pages (mapped out of order): every range read in place by the card, before and after a CPU change");
    }
}
