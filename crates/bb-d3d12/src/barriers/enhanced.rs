use super::*;
use std::ffi::c_void;
use std::mem::ManuallyDrop;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Group {
    pub kind: u32,
    pub count: u32,
    pub barriers: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Texture {
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
    layout_before: u32,
    layout_after: u32,
    resource: *mut Header,
    subresources: D3D12_BARRIER_SUBRESOURCE_RANGE,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Buffer {
    sync_before: u32,
    sync_after: u32,
    access_before: u32,
    access_after: u32,
    resource: *mut Header,
    offset: u64,
    size: u64,
}

fn validate_scope(before: u32, after: u32, access_before: u32, access_after: u32) -> Result<(), String> {
    if (before | after) & !0x81f0_ffff != 0 || (access_before | access_after) & !0x807f_ffff != 0 {
        return Err("unsupported enhanced barrier synchronization or access mask".into());
    }
    if before == 0x8000_0000 && after == 0x8000_0000 {
        return Err("both halves of an enhanced barrier are split".into());
    }
    Ok(())
}

fn layout(layout: u32) -> Result<D3D12_BARRIER_LAYOUT, String> {
    match layout {
        u32::MAX => Ok(D3D12_BARRIER_LAYOUT_UNDEFINED),
        0..=30 => Ok(D3D12_BARRIER_LAYOUT(layout as i32)),
        31 => Ok(D3D12_BARRIER_LAYOUT_PRESENT),
        32 => Ok(D3D12_BARRIER_LAYOUT_GENERIC_READ),
        _ => Err(format!("unknown enhanced barrier layout {layout:#x}")),
    }
}

fn validate_texture(b: &Texture) -> Result<(), String> {
    validate_scope(b.sync_before, b.sync_after, b.access_before, b.access_after)?;
    let before = layout(b.layout_before)?;
    let after = layout(b.layout_after)?;
    if b.flags & !1 != 0 {
        return Err(format!("unsupported enhanced texture barrier flags {:#x}", b.flags));
    }
    if before != after {
        if before == D3D12_BARRIER_LAYOUT_UNDEFINED && b.access_before != D3D12_BARRIER_ACCESS_NO_ACCESS.0 as u32 {
            return Err("an undefined previous layout requires no previous access".into());
        }
        if after == D3D12_BARRIER_LAYOUT_UNDEFINED && b.access_after != D3D12_BARRIER_ACCESS_NO_ACCESS.0 as u32 {
            return Err("an undefined destination layout requires no subsequent access".into());
        }
    }
    if b.flags & 1 != 0 && before != D3D12_BARRIER_LAYOUT_UNDEFINED {
        return Err("texture discard requires an undefined previous layout".into());
    }
    Ok(())
}

fn subresources(range: D3D12_BARRIER_SUBRESOURCE_RANGE, mips: u32, arrays: u32, planes: u32) -> Result<Vec<u32>, String> {
    let total = mips.checked_mul(arrays).and_then(|n| n.checked_mul(planes)).ok_or("subresource count overflows")?;
    if range.NumMipLevels == 0 {
        return match range.IndexOrFirstMipLevel {
            u32::MAX => Ok(vec![u32::MAX]),
            sub if sub < total => Ok(vec![sub]),
            _ => Err("enhanced barrier subresource is outside the allocation".into()),
        };
    }
    let end = |start: u32, count: u32, max: u32| start.checked_add(count).filter(|n| count != 0 && *n <= max).ok_or("enhanced barrier subresource range is outside the allocation");
    let mip_end = end(range.IndexOrFirstMipLevel, range.NumMipLevels, mips)?;
    let array_end = end(range.FirstArraySlice, range.NumArraySlices, arrays)?;
    let plane_end = end(range.FirstPlane, range.NumPlanes, planes)?;
    let mut result = Vec::new();
    for plane in range.FirstPlane..plane_end {
        for array in range.FirstArraySlice..array_end {
            for mip in range.IndexOrFirstMipLevel..mip_end {
                result.push(mip + array * mips + plane * mips * arrays);
            }
        }
    }
    Ok(result)
}

pub unsafe fn record(list: *mut Header, count: u32, groups: *const Group) -> Result<(), String> {
    if count == 0 { return Ok(()); }
    if groups.is_null() { return Err("null enhanced barrier group array".into()); }
    let mut fallback = false;
    for group in unsafe { std::slice::from_raw_parts(groups, count as usize) } {
        if group.count == 0 { continue; }
        if group.barriers.is_null() { return Err("null enhanced barrier array".into()); }
        match group.kind {
            0 => {
                for b in unsafe { std::slice::from_raw_parts(group.barriers.cast::<D3D12_GLOBAL_BARRIER>(), group.count as usize) } {
                    validate_scope(b.SyncBefore.0 as u32, b.SyncAfter.0 as u32, b.AccessBefore.0 as u32, b.AccessAfter.0 as u32)?;
                    emit(list, &[], |c| {
                        if unsafe { c.GetType() } == D3D12_COMMAND_LIST_TYPE_COPY {
                            fallback = true;
                        } else {
                            fallback |= !global(c, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COMMON)?;
                        }
                        Ok(())
                    })?;
                }
            }
            1 => {
                for b in unsafe { std::slice::from_raw_parts(group.barriers.cast::<Texture>(), group.count as usize) } {
                    validate_texture(b).map_err(|error| format!("{error}; resource {:p}, layouts {:#x}->{:#x}, access {:#x}->{:#x}, sync {:#x}->{:#x}, flags {:#x}", b.resource, b.layout_before, b.layout_after, b.access_before, b.access_after, b.sync_before, b.sync_after, b.flags))?;
                    let before = layout(b.layout_before)?;
                    let r = resource(b.resource)?;
                    emit(list, std::slice::from_ref(&r), |c| {
                        let d = unsafe { r.GetDesc() };
                        if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER { return Err("texture barrier references a buffer".into()); }
                        let mut device: Option<ID3D12Device> = None;
                        unsafe { c.GetDevice(&mut device) }.map_err(|e| e.to_string())?;
                        let mut info = D3D12_FEATURE_DATA_FORMAT_INFO { Format: d.Format, ..Default::default() };
                        unsafe { device.ok_or("no host device")?.CheckFeatureSupport(D3D12_FEATURE_FORMAT_INFO, &mut info as *mut _ as *mut _, std::mem::size_of_val(&info) as u32) }.map_err(|e| e.to_string())?;
                        let arrays = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { d.DepthOrArraySize as u32 };
                        let subs = subresources(b.subresources, d.MipLevels as u32, arrays, info.PlaneCount as u32)?;
                        if enhanced_supported(c) && unsafe { c.GetType() } != D3D12_COMMAND_LIST_TYPE_COPY {
                            let c7: ID3D12GraphicsCommandList7 = c.cast().map_err(|e| e.to_string())?;
                            let discard = b.flags & 1 != 0;
                            let mut host = D3D12_TEXTURE_BARRIER {
                                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                                AccessBefore: if discard { D3D12_BARRIER_ACCESS_NO_ACCESS } else { D3D12_BARRIER_ACCESS_COMMON },
                                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                                LayoutBefore: if discard { D3D12_BARRIER_LAYOUT_UNDEFINED } else { D3D12_BARRIER_LAYOUT_COMMON },
                                LayoutAfter: D3D12_BARRIER_LAYOUT_COMMON,
                                pResource: ManuallyDrop::new(Some(r.clone())),
                                Subresources: b.subresources,
                                Flags: D3D12_TEXTURE_BARRIER_FLAGS(b.flags as i32),
                            };
                            let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &host } };
                            unsafe {
                                c7.Barrier(&[group]);
                                ManuallyDrop::drop(&mut host.pResource);
                            }
                        } else {
                            fallback = true;
                            if b.flags & 1 != 0 && before != D3D12_BARRIER_LAYOUT_UNDEFINED {
                                return Err("discard barriers without an undefined previous layout require enhanced barrier support".into());
                            }
                            for sub in subs {
                                if b.flags & 1 != 0 {
                                    let region = D3D12_DISCARD_REGION { FirstSubresource: if sub == u32::MAX { 0 } else { sub }, NumSubresources: if sub == u32::MAX { d.MipLevels as u32 * arrays * info.PlaneCount as u32 } else { 1 }, ..Default::default() };
                                    unsafe { c.DiscardResource(&r, Some(&region)) };
                                }
                            }
                        }
                        Ok(())
                    })?;
                }
            }
            2 => {
                for b in unsafe { std::slice::from_raw_parts(group.barriers.cast::<Buffer>(), group.count as usize) } {
                    validate_scope(b.sync_before, b.sync_after, b.access_before, b.access_after)?;
                    let r = resource(b.resource)?;
                    emit(list, std::slice::from_ref(&r), |c| {
                        let d = unsafe { r.GetDesc() };
                        if d.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER { return Err("buffer barrier references a texture".into()); }
                        if b.offset > d.Width || b.size != u64::MAX && b.size > d.Width - b.offset {
                            return Err("enhanced buffer barrier range is outside the allocation".into());
                        }
                        if enhanced_supported(c) && unsafe { c.GetType() } != D3D12_COMMAND_LIST_TYPE_COPY {
                            let c7: ID3D12GraphicsCommandList7 = c.cast().map_err(|e| e.to_string())?;
                            let mut host = D3D12_BUFFER_BARRIER {
                                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                                pResource: ManuallyDrop::new(Some(r.clone())),
                                Offset: b.offset,
                                Size: b.size,
                            };
                            let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_BUFFER, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &host } };
                            unsafe {
                                c7.Barrier(&[group]);
                                ManuallyDrop::drop(&mut host.pResource);
                            }
                        } else {
                            fallback = true;
                        }
                        Ok(())
                    })?;
                }
            }
            kind => return Err(format!("unknown enhanced barrier group type {kind}")),
        }
    }
    if fallback { drain(list); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enhanced_abi_and_present_layout_are_distinct() {
        assert_eq!(std::mem::size_of::<Group>(), 16);
        assert_eq!(std::mem::size_of::<Texture>(), 64);
        assert_eq!(std::mem::size_of::<Buffer>(), 40);
        assert_eq!(std::mem::offset_of!(Texture, resource), 24);
        assert_eq!(layout(31).unwrap(), D3D12_BARRIER_LAYOUT_PRESENT);
        assert_ne!(layout(31).unwrap().0, 31);
        assert!(layout(33).is_err());
    }

    #[test]
    fn mip_array_and_plane_ranges_preserve_subresource_identity() {
        let range = D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: 1, NumMipLevels: 2, FirstArraySlice: 1, NumArraySlices: 2, FirstPlane: 1, NumPlanes: 1 };
        assert_eq!(subresources(range, 4, 3, 2).unwrap(), vec![17, 18, 21, 22]);
        assert!(subresources(range, 4, 2, 2).is_err());
        assert!(subresources(range, 2, 3, 2).is_err());
        assert!(subresources(range, 4, 3, 1).is_err());
    }

    #[test]
    fn undefined_layouts_support_memory_barriers_and_resource_retirement() {
        let mut b = Texture { sync_before: 0x40, sync_after: 0x80, access_before: 8, access_after: 0x80, layout_before: u32::MAX, layout_after: u32::MAX, resource: std::ptr::null_mut(), subresources: Default::default(), flags: 0 };
        assert!(validate_texture(&b).is_ok());
        b.layout_before = 2;
        assert!(validate_texture(&b).is_err());
        b.access_after = 0x8000_0000;
        assert!(validate_texture(&b).is_ok());
        b.layout_before = u32::MAX;
        b.layout_after = 6;
        assert!(validate_texture(&b).is_err());
        b.access_before = 0x8000_0000;
        b.access_after = 0x80;
        b.flags = 1;
        assert!(validate_texture(&b).is_ok());
        b.layout_before = 0;
        assert!(validate_texture(&b).is_err());
        b.layout_before = u32::MAX;
        b.flags = 2;
        assert!(validate_texture(&b).is_err());
    }

    #[test]
    #[ignore]
    fn enhanced_texture_range_preserves_mip_contents() {
        use super::super::gpu_tests::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let device = device();
        let object = crate::resource::internal(0x150000, crate::resource::ResourceDesc { dimension: 3, width: 8, height: 8, depth_or_array_size: 1, mip_levels: 2, format: 28, sample_count: 1, flags: 1, ..Default::default() });
        let texture = resource(object).unwrap();
        let heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() }) }.unwrap();
        let handle = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        let rtv = D3D12_RENDER_TARGET_VIEW_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D, Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_RTV { MipSlice: 1, PlaneSlice: 0 } } };
        unsafe { device.CreateRenderTargetView(&texture, Some(&rtv), handle) };
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0;
        unsafe { device.GetCopyableFootprints(&texture.GetDesc(), 1, 1, 0, Some(&mut footprint), None, None, Some(&mut bytes)) };
        let output = readback(&device, bytes);
        let (ops, _allocator) = super::super::gpu_tests::record(|list| {
            crate::list::with_current(unsafe { crate::list::state(list) }, |c| unsafe {
                let mut b = crate::present::barrier(&texture, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET);
                c.ResourceBarrier(std::slice::from_ref(&b));
                c.ClearRenderTargetView(handle, &[0.0, 1.0, 0.0, 1.0], None);
                (*b.Anonymous.Transition).StateBefore = D3D12_RESOURCE_STATE_RENDER_TARGET;
                (*b.Anonymous.Transition).StateAfter = D3D12_RESOURCE_STATE_COMMON;
                c.ResourceBarrier(std::slice::from_ref(&b));
            }).unwrap();
            let barrier = Texture { sync_before: 0x40, sync_after: 0x80, access_before: 8, access_after: 0x80, layout_before: 2, layout_after: 6, resource: object, subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: 1, NumMipLevels: 1, NumArraySlices: 1, NumPlanes: 1, ..Default::default() }, flags: 0 };
            let global = D3D12_GLOBAL_BARRIER { SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING, SyncAfter: D3D12_BARRIER_SYNC_COPY, AccessBefore: D3D12_BARRIER_ACCESS_SHADER_RESOURCE, AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE };
            let groups = [Group { kind: 1, count: 1, barriers: &barrier as *const _ as *const _ }, Group { kind: 0, count: 1, barriers: &global as *const _ as *const _ }];
            unsafe { super::record(list, groups.len() as u32, groups.as_ptr()) }.unwrap();
            let memory = Texture { layout_before: u32::MAX, layout_after: u32::MAX, sync_before: 0x80, sync_after: 0x200, access_before: 0x80, access_after: 0x800, ..barrier };
            let retire = Texture { layout_before: 7, layout_after: u32::MAX, sync_before: 0x200, sync_after: 0, access_before: 0x800, access_after: 0x8000_0000, ..barrier };
            let barriers = [memory, retire];
            let group = Group { kind: 1, count: barriers.len() as u32, barriers: barriers.as_ptr().cast() };
            unsafe { super::record(list, 1, &group) }.unwrap();
            copy_texture(list, &texture, &output, footprint, 1);
        });
        execute(&device, ops);
        unsafe {
            let mut data = std::ptr::null_mut();
            output.Map(0, None, Some(&mut data)).unwrap();
            for y in 0..4usize {
                for x in 0..4usize {
                    assert_eq!(std::slice::from_raw_parts((data as *const u8).add(y * footprint.Footprint.RowPitch as usize + x * 4), 4), &[0, 255, 0, 255]);
                }
            }
            output.Unmap(0, None);
        }
    }
}
