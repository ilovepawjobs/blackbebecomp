use super::*;
use super::legacy::{Payload, Transition};
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::Dxgi::Common::*;

pub(super) fn device() -> ID3D12Device {
    assert_eq!(unsafe { crate::device::D3D12XboxCreateDevice(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) }, crate::S_OK);
    unsafe { crate::device::state(crate::device::device().unwrap()).pc.clone() }
}

pub(super) fn readback(device: &ID3D12Device, bytes: u64) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes, Height: 1, DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default() };
    let mut resource = None;
    unsafe { device.CreateCommittedResource(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut resource) }.unwrap();
    resource.unwrap()
}

pub(super) fn execute(device: &ID3D12Device, ops: Vec<crate::sched::Op>) {
    let queue: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
    let worker = crate::sched::start_on("barrier-test", queue, device);
    let (send, receive) = std::sync::mpsc::channel();
    worker.send(crate::sched::Work::Ops(ops));
    worker.send(crate::sched::Work::Then(Box::new(move || { send.send(()).unwrap(); })));
    receive.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
    unsafe { device.GetDeviceRemovedReason() }.unwrap();
}

pub(super) fn record(f: impl FnOnce(*mut Header)) -> (Vec<crate::sched::Op>, ID3D12CommandAllocator) {
    crate::list::record_indirect(crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 }, 0, Default::default(), f).unwrap()
}

pub(super) fn copy_texture(list: *mut Header, texture: &ID3D12Resource, output: &ID3D12Resource, footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT, subresource: u32) {
    crate::list::with_current(unsafe { crate::list::state(list) }, |c| unsafe {
        let mut b = crate::present::barrier(texture, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE);
        c.ResourceBarrier(std::slice::from_ref(&b));
        let mut src = D3D12_TEXTURE_COPY_LOCATION { pResource: ManuallyDrop::new(Some(texture.clone())), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource } };
        let mut dst = D3D12_TEXTURE_COPY_LOCATION { pResource: ManuallyDrop::new(Some(output.clone())), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint } };
        c.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        (*b.Anonymous.Transition).StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
        (*b.Anonymous.Transition).StateAfter = D3D12_RESOURCE_STATE_COMMON;
        c.ResourceBarrier(std::slice::from_ref(&b));
        ManuallyDrop::drop(&mut src.pResource);
        ManuallyDrop::drop(&mut dst.pResource);
    }).unwrap();
}

#[test]
#[ignore]
fn color_and_depth_barriers_preserve_cleared_contents() {
    let device = device();
    for depth in [false, true] {
        let desc = crate::resource::ResourceDesc { dimension: 3, width: 8, height: 8, depth_or_array_size: 1, mip_levels: 1, format: if depth { 40 } else { 28 }, sample_count: 1, flags: if depth { 2 } else { 1 }, ..Default::default() };
        let object = crate::resource::internal(if depth { 0x120000 } else { 0x110000 }, desc);
        let texture = resource(object).unwrap();
        let heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: if depth { D3D12_DESCRIPTOR_HEAP_TYPE_DSV } else { D3D12_DESCRIPTOR_HEAP_TYPE_RTV }, NumDescriptors: 1, ..Default::default() }) }.unwrap();
        let handle = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        unsafe {
            if depth {
                let desc = D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT_D32_FLOAT, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() };
                device.CreateDepthStencilView(&texture, Some(&desc), handle);
            } else {
                device.CreateRenderTargetView(&texture, None, handle);
            }
        }
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0;
        unsafe { device.GetCopyableFootprints(&texture.GetDesc(), 0, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes)) };
        let output = readback(&device, bytes);
        let (ops, _allocator) = record(|list| {
            crate::list::with_current(unsafe { crate::list::state(list) }, |c| unsafe {
                let state = if depth { D3D12_RESOURCE_STATE_DEPTH_WRITE } else { D3D12_RESOURCE_STATE_RENDER_TARGET };
                let mut b = crate::present::barrier(&texture, D3D12_RESOURCE_STATE_COMMON, state);
                c.ResourceBarrier(std::slice::from_ref(&b));
                if depth { c.ClearDepthStencilView(handle, D3D12_CLEAR_FLAG_DEPTH, 0.375, 0, None); }
                else { c.ClearRenderTargetView(handle, &[1.0, 0.0, 0.0, 1.0], None); }
                (*b.Anonymous.Transition).StateBefore = state;
                (*b.Anonymous.Transition).StateAfter = D3D12_RESOURCE_STATE_COMMON;
                c.ResourceBarrier(std::slice::from_ref(&b));
                    }).unwrap();
            let b = ResourceBarrier { kind: 0, flags: 0, payload: Payload { transition: Transition { resource: object, subresource: u32::MAX, before: if depth { 16 } else { 4 }, after: 0x80 } } };
            let summary = unsafe { legacy(list, 1, &b, PREVENT_SYNC) }.unwrap();
            assert_ne!(summary.bottom.flags, 0);
            assert_ne!(summary.top.flags, 0);
            assert!(!unsafe { crate::list::state(list) }.rec.lock().unwrap().ops.iter().any(|o| matches!(o, crate::sched::Op::Synchronize)));
            synchronize(list, Pipe::Bottom, summary.bottom).unwrap();
            synchronize(list, Pipe::Top, summary.top).unwrap();
            copy_texture(list, &texture, &output, footprint, 0);
        });
        assert!(ops.iter().any(|op| matches!(op, crate::sched::Op::Retain(resources) if !resources.is_empty())));
        execute(&device, ops);
        unsafe {
            let mut data = std::ptr::null_mut();
            output.Map(0, None, Some(&mut data)).unwrap();
            for y in 0..8usize {
                for x in 0..8usize {
                    let pixel = (data as *const u8).add(y * footprint.Footprint.RowPitch as usize + x * 4);
                    if depth { assert_eq!(pixel.cast::<f32>().read(), 0.375); }
                    else { assert_eq!(std::slice::from_raw_parts(pixel, 4), &[255, 0, 0, 255]); }
                }
            }
            output.Unmap(0, None);
        }
    }
}

#[test]
#[ignore]
fn split_uav_aliasing_and_sync_record_real_commands() {
    let device = device();
    let object = crate::resource::internal(0x130000, crate::resource::ResourceDesc { dimension: 1, width: 256, height: 1, depth_or_array_size: 1, mip_levels: 1, sample_count: 1, layout: 1, flags: 4, ..Default::default() });
    let (ops, _allocator) = record(|list| {
        let mut b = ResourceBarrier { kind: 0, flags: 1, payload: Payload { transition: Transition { resource: object, subresource: u32::MAX, before: 8, after: 0x40 } } };
        unsafe { legacy(list, 1, &b, 0) }.unwrap();
        b.flags = 2;
        let summary = unsafe { legacy(list, 1, &b, 0) }.unwrap();
        assert_eq!(summary.supplemental, 0x2000);
        b.kind = 2;
        b.flags = 0;
        b.payload = Payload { uav: object };
        unsafe { legacy(list, 1, &b, 0) }.unwrap();
        b.payload = Payload { uav: std::ptr::null_mut() };
        unsafe { legacy(list, 1, &b, 0) }.unwrap();
        b.kind = 1;
        b.payload = Payload { aliasing: [object, std::ptr::null_mut()] };
        unsafe { legacy(list, 1, &b, 0) }.unwrap();
        let flush_slot = crate::slots::D3D12_GRAPHICS_COMMAND_LIST8.iter().position(|s| *s == "FlushPipelineX").unwrap();
        let f: unsafe extern "system" fn(*mut Header, u32, u64, usize) = unsafe { std::mem::transmute(*(*list).table.add(flush_slot)) };
        unsafe { f(list, 0x0042_0004, 0x1234_5678_0000, 0x9876) };
        assert!(unsafe { crate::list::state(list) }.rec.lock().unwrap().barriers.error.is_none());
    });
    execute(&device, ops);
}

#[test]
#[ignore]
fn invalid_flush_range_reaches_close_through_the_public_slot() {
    let _device = device();
    let result = crate::list::record_indirect(crate::list::ListDesc { list_type: 0, flags: 0, node_mask: 0, resource_barrier_batch_size: 0 }, 0, Default::default(), |list| {
        let slot = crate::slots::D3D12_GRAPHICS_COMMAND_LIST8.iter().position(|s| *s == "FlushPipelineX").unwrap();
        let flush: unsafe extern "system" fn(*mut Header, u32, u64, usize) = unsafe { std::mem::transmute(*(*list).table.add(slot)) };
        unsafe { flush(list, 1, u64::MAX - 4, 8) };
        let s = unsafe { crate::list::state(list) };
        assert!(s.rec.lock().unwrap().barriers.error.as_ref().unwrap().contains("range overflows"));
    });
    assert!(result.is_err());
}
