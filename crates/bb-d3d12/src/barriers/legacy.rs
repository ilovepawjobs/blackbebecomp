use super::*;
use std::mem::ManuallyDrop;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Transition {
    pub resource: *mut Header,
    pub subresource: u32,
    pub before: u32,
    pub after: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union Payload {
    pub transition: Transition,
    pub aliasing: [*mut Header; 2],
    pub uav: *mut Header,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ResourceBarrier {
    pub kind: u32,
    pub flags: u32,
    pub payload: Payload,
}

pub(super) fn host_state(state: u32) -> Result<D3D12_RESOURCE_STATES, String> {
    let usage = state & !0x7e00_0000;
    if usage & !(0x3fff | 0x0010_0000 | 0x0040_0000 | 0x0100_0000) != 0 {
        return Err(format!("unsupported resource state {state:#x}"));
    }
    if usage & 0x0010_0000 != 0 {
        if usage != 0x0010_0000 {
            return Err(format!("present state is combined with other accesses: {state:#x}"));
        }
        return Ok(D3D12_RESOURCE_STATE_COMMON);
    }
    if usage == 0xc00 {
        return Ok(D3D12_RESOURCE_STATE_COMMON);
    }
    let writes = usage & (4 | 8 | 16 | 256 | 1024 | 4096);
    if writes != 0 && (writes.count_ones() != 1 || usage != writes) {
        return Err(format!("incompatible resource accesses {state:#x}"));
    }
    Ok(D3D12_RESOURCE_STATES(usage as i32))
}

fn validate_state(c: &ID3D12GraphicsCommandList, r: &ID3D12Resource, state: D3D12_RESOURCE_STATES) -> Result<(), String> {
    let desc = unsafe { r.GetDesc() };
    let flags = desc.Flags.0;
    let bits = state.0;
    if bits & 4 != 0 && flags & 1 == 0 || bits & 8 != 0 && flags & 4 == 0 || bits & 0x30 != 0 && flags & 2 == 0 {
        return Err(format!("host resource flags {flags:#x} do not allow state {bits:#x}"));
    }
    let kind = unsafe { c.GetType() };
    if kind == D3D12_COMMAND_LIST_TYPE_COPY && bits & !0xc00 != 0 {
        return Err(format!("copy list cannot transition to {bits:#x}"));
    }
    if kind == D3D12_COMMAND_LIST_TYPE_COMPUTE && bits & (4 | 16 | 32 | 128 | 256 | 4096 | 8192 | 0x1000000) != 0 {
        return Err(format!("compute list cannot transition to {bits:#x}"));
    }
    if bits & 0x400000 != 0 {
        return Err("acceleration structure barriers require the translated acceleration structure allocation".into());
    }
    Ok(())
}

pub(super) fn record_transition(c: &ID3D12GraphicsCommandList, resource: &ID3D12Resource, state: D3D12_RESOURCE_STATES, subresource: u32) -> Result<(), String> {
    validate_state(c, resource, state)?;
    if subresource != u32::MAX {
        let d = unsafe { resource.GetDesc() };
        let arrays = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { d.DepthOrArraySize as u32 };
        let mut device: Option<ID3D12Device> = None;
        unsafe { c.GetDevice(&mut device) }.map_err(|e| e.to_string())?;
        let mut planes = D3D12_FEATURE_DATA_FORMAT_INFO { Format: d.Format, ..Default::default() };
        if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            planes.PlaneCount = 1;
        } else {
            let device = device.ok_or("command list has no device")?;
            unsafe { device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_INFO, &mut planes as *mut _ as *mut _, std::mem::size_of_val(&planes) as u32) }.map_err(|e| e.to_string())?;
        }
        if subresource >= d.MipLevels as u32 * arrays * planes.PlaneCount as u32 {
            return Err(format!("subresource {subresource} is outside the host allocation"));
        }
    }
    transition(c, resource, state, subresource);
    Ok(())
}

pub unsafe fn record(list: *mut Header, count: u32, barriers: *const ResourceBarrier, flags: u32) -> Result<SummaryActions, String> {
    if flags & !PREVENT_SYNC != 0 {
        return Err(format!("unsupported shared barrier flags {flags:#x}"));
    }
    if count == 0 { return Ok(SummaryActions::default()); }
    if barriers.is_null() { return Err("null resource barrier array".into()); }
    let mut summary = SummaryActions::default();
    let mut sync = false;
    for b in unsafe { std::slice::from_raw_parts(barriers, count as usize) } {
        if b.flags & !(PREVENT_SYNC | 3) != 0 || b.flags & 3 == 3 || b.kind != 0 && b.flags & 3 != 0 {
            return Err(format!("invalid flags {:#x} for barrier type {}", b.flags, b.kind));
        }
        let synchronize = (flags | b.flags) & PREVENT_SYNC == 0;
        match b.kind {
            0 => {
                let t = unsafe { b.payload.transition };
                host_state(t.before)?;
                let after = host_state(t.after)?;
                let r = resource(t.resource)?;
                let key = (r.as_raw() as usize, t.subresource);
                {
                    let s = unsafe { crate::list::state(list) };
                    let mut recording = s.rec.lock().unwrap();
                    if b.flags & 2 != 0 {
                        if let Some(pair) = recording.barriers.pending.remove(&key) {
                            if pair != (t.before, t.after) {
                                return Err("split transition end does not match its beginning".into());
                            }
                        }
                        summary.supplemental |= 0x2000;
                    } else if recording.barriers.pending.contains_key(&key) {
                        return Err("a resource has an unfinished split transition".into());
                    }
                    if b.flags & 1 != 0 {
                        recording.barriers.pending.insert(key, (t.before, t.after));
                    }
                }
                emit(list, std::slice::from_ref(&r), |c| record_transition(c, &r, after, t.subresource))?;
                sync |= synchronize;
            }
            1 => {
                let [before, after] = unsafe { b.payload.aliasing };
                let (before, after) = (optional_resource(before)?, optional_resource(after)?);
                let resources: Vec<_> = before.iter().chain(after.iter()).cloned().collect();
                emit(list, &resources, |c| {
                    let mut b = D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 { Aliasing: ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER { pResourceBefore: ManuallyDrop::new(before), pResourceAfter: ManuallyDrop::new(after) }) },
                        ..Default::default()
                    };
                    unsafe {
                        c.ResourceBarrier(std::slice::from_ref(&b));
                        ManuallyDrop::drop(&mut (*b.Anonymous.Aliasing).pResourceBefore);
                        ManuallyDrop::drop(&mut (*b.Anonymous.Aliasing).pResourceAfter);
                    }
                    Ok(())
                })?;
                sync |= synchronize;
            }
            2 => {
                let r = optional_resource(unsafe { b.payload.uav })?;
                let resources: Vec<_> = r.iter().cloned().collect();
                emit(list, &resources, |c| {
                    if unsafe { c.GetType() } == D3D12_COMMAND_LIST_TYPE_COPY { return Ok(()); }
                    let mut b = D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: ManuallyDrop::new(r) }) },
                        ..Default::default()
                    };
                    unsafe {
                        c.ResourceBarrier(std::slice::from_ref(&b));
                        ManuallyDrop::drop(&mut (*b.Anonymous.UAV).pResource);
                    }
                    Ok(())
                })?;
                sync |= synchronize;
            }
            kind => return Err(format!("unknown resource barrier type {kind}")),
        }
    }
    let list_type = unsafe { crate::list::state(list) }.desc.list_type;
    let compute = list_type == 2;
    let copy = list_type == 3 || list_type == crate::queue::TYPE_DMA;
    summary.bottom = SyncParams { flags: if copy { 0x8000_0000 } else { 0x0010_c330 | if compute { 0 } else { 0x18ec_0000 } }, bytes: RANGE_ALL, ..Default::default() };
    summary.top = SyncParams { flags: if copy { 0 } else { 0x0000_4380 | if compute { 0 } else { 0x6700_0000 } }, bytes: if copy { 0 } else { RANGE_ALL }, ..Default::default() };
    if sync {
        dependency(list)?;
    }
    Ok(summary)
}

pub fn actions(summary: SummaryActions) -> u64 {
    let mut result = (summary.supplemental as u64) << 32;
    let bottom = [
        (0x0004_0000, 0x0000_0004), (0x0008_0000, 0x0000_0008),
        (0x0800_0000, 0x0000_0010), (0x1000_0000, 0x0000_0020),
        (0x0000_0100, 0x0000_1000), (0x0000_4000, 0x0000_2000),
        (0x0000_8000, 0x0000_0800), (0x0010_0000, 0x0002_0000),
        (0x0020_0000, 0x0010_0000), (0x0040_0000, 0x0100_0000),
        (0x0080_0000, 0x0000_0400), (0x8000_0000, 0x0020_0000),
    ];
    let top = [
        (0x0100_0000, 0x0000_0001), (0x4000_0000, 0x0000_0040),
        (0x2000_0000, 0x0000_4000), (0x0200_0000, 0x0200_0000),
        (0x0400_0000, 0x0400_0000), (0x0000_0100, 0x0040_0000),
        (0x0000_4000, 0x0080_0000), (0x0000_8000, 0x0004_0000),
        (0x0000_0080, 0x0800_0000), (0x0000_0001, 0x2000_0000),
        (0x0000_0040, 0x4000_0000),
    ];
    for (flag, action) in bottom {
        if summary.bottom.flags & flag != 0 { result |= action; }
    }
    for (flag, action) in top {
        if summary.top.flags & flag != 0 { result |= action; }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_barrier_abi_and_state_domains() {
        assert_eq!(std::mem::size_of::<ResourceBarrier>(), 32);
        assert_eq!(std::mem::offset_of!(ResourceBarrier, payload), 8);
        assert_eq!(host_state(0x0010_0000).unwrap(), D3D12_RESOURCE_STATE_COMMON);
        assert_eq!(host_state(0x7200_0080).unwrap(), D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
        assert_eq!(host_state(0xc00).unwrap(), D3D12_RESOURCE_STATE_COMMON);
        assert!(host_state(0x8000_0000).is_err());
        assert!(host_state(0x84).is_err());
        assert!(host_state(0x0010_0080).is_err());
    }
}
