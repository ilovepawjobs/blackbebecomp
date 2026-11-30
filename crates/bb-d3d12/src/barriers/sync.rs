use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pipe {
    Top,
    Bottom,
}

const CACHE: u32 = 0x0000_dfbf;
const ORDER: u32 = 0x0002_0040;
const COLOR: u32 = 0x4a04_0000;
const DEPTH: u32 = 0x3408_0000;
const PARTIAL: u32 = 0x00f0_0000;
const IDLE: u32 = 0x8000_0000;
const CONTROL: u32 = 0xe103_0000;

pub fn synchronize(list: *mut Header, pipe: Pipe, params: SyncParams) -> Result<(), String> {
    let known = CACHE | ORDER | COLOR | DEPTH | PARTIAL | IDLE | 0x0100_0000;
    if params.flags & !known != 0 || params.control & !CONTROL != 0 {
        return Err(format!("unsupported synchronization flags {:#x}, control {:#x}", params.flags, params.control));
    }
    if params.control & 0x30000 == 0x30000 {
        return Err("conflicting cache sequence controls".into());
    }
    if params.flags == 0 {
        return Ok(());
    }
    if params.address != 0 && params.address.checked_add(params.bytes).is_none() {
        return Err("synchronization address range overflows".into());
    }
    let flags = params.flags;
    let memory = flags & (CACHE | COLOR | DEPTH | 0x0100_0000) != 0;
    let mut scope = D3D12_BARRIER_SYNC_NONE;
    if flags & 0x0010_0000 != 0 { scope |= D3D12_BARRIER_SYNC_COMPUTE_SHADING; }
    if flags & 0x0020_0000 != 0 { scope |= D3D12_BARRIER_SYNC_VERTEX_SHADING; }
    if flags & 0x0040_0000 != 0 { scope |= D3D12_BARRIER_SYNC_PIXEL_SHADING; }
    if flags & 0x0080_0000 != 0 { scope |= D3D12_BARRIER_SYNC_VERTEX_SHADING; }
    let stall = flags & (ORDER | IDLE | 3) != 0 || params.control != 0;
    let mut emitted = false;
    emit(list, &[], |c| {
        if unsafe { c.GetType() } == D3D12_COMMAND_LIST_TYPE_COPY {
            return Ok(());
        }
        let access = if memory { D3D12_BARRIER_ACCESS_COMMON } else { D3D12_BARRIER_ACCESS_NO_ACCESS };
        if memory || scope == D3D12_BARRIER_SYNC_NONE {
            scope = D3D12_BARRIER_SYNC_ALL;
        }
        let after = if pipe == Pipe::Top || memory { D3D12_BARRIER_SYNC_ALL } else { scope };
        emitted = global(c, scope, after, access, access)?;
        Ok(())
    })?;
    if stall || !emitted {
        drain(list);
    }
    Ok(())
}

pub fn flush(list: *mut Header, flags: u32, address: u64, bytes: u64) -> Result<(), String> {
    let (bottom, top) = flush_params(flags, address, bytes)?;
    synchronize(list, Pipe::Bottom, bottom)?;
    synchronize(list, Pipe::Top, top)
}

fn flush_params(flags: u32, address: u64, bytes: u64) -> Result<(SyncParams, SyncParams), String> {
    let mapping = [
        (0x0000_0001, 0x0100_0000, Pipe::Top),
        (0x0000_0040, 0x4000_0000, Pipe::Top),
        (0x0000_4000, 0x2000_0000, Pipe::Top),
        (0x0200_0000, 0x0200_0000, Pipe::Top),
        (0x0400_0000, 0x0400_0000, Pipe::Top),
        (0x0040_0000, 0x0000_0100, Pipe::Top),
        (0x0080_0000, 0x0000_4000, Pipe::Top),
        (0x0004_0000, 0x0000_8000, Pipe::Top),
        (0x0800_0000, 0x0000_0080, Pipe::Top),
        (0x2000_0000, 0x0000_0001, Pipe::Top),
        (0x4000_0000, 0x0000_0040, Pipe::Top),
        (0x0000_0004, 0x0004_0000, Pipe::Bottom),
        (0x0000_0008, 0x0008_0000, Pipe::Bottom),
        (0x0000_0010, 0x0800_0000, Pipe::Bottom),
        (0x0000_0020, 0x1000_0000, Pipe::Bottom),
        (0x0000_1000, 0x0000_0100, Pipe::Bottom),
        (0x0000_2000, 0x0000_4000, Pipe::Bottom),
        (0x0000_0800, 0x0000_8000, Pipe::Bottom),
        (0x0002_0000, 0x0010_0000, Pipe::Bottom),
        (0x0010_0000, 0x0020_0000, Pipe::Bottom),
        (0x0100_0000, 0x0040_0000, Pipe::Bottom),
        (0x0000_0400, 0x0080_0000, Pipe::Bottom),
        (0x0020_0000, 0x8000_0000, Pipe::Bottom),
    ];
    let mut bottom = SyncParams { address, bytes, ..Default::default() };
    let mut top = bottom;
    let mut known = 0x8008_0000;
    for (source, target, pipe) in mapping {
        known |= source;
        if flags & source != 0 {
            match pipe { Pipe::Top => top.flags |= target, Pipe::Bottom => bottom.flags |= target }
        }
    }
    if flags & !known != 0 {
        return Err(format!("unsupported pipeline flush flags {flags:#x}"));
    }
    if flags & 0x8000_0000 != 0 {
        top.control |= 0x8000_0000;
        bottom.control |= 0x2000_0000;
    }
    if flags & 0x0008_0000 != 0 {
        top.control |= 0x4000_0000;
        bottom.control |= 0x4000_0000;
    }
    Ok((bottom, top))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flush_masks_have_separate_domains_and_preserve_the_range() {
        let (bottom, top) = flush_params(0x0042_0004, 0x1234_5678_0000, 0x9876).unwrap();
        assert_eq!(bottom.flags, 0x0014_0000);
        assert_eq!(top.flags, 0x100);
        assert_eq!(bottom.address, 0x1234_5678_0000);
        assert_eq!(top.bytes, 0x9876);
        assert!(flush_params(2, 0, RANGE_ALL).is_err());
    }
}
