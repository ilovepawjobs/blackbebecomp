
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Default, Clone)]
struct Counts {
    batched_calls: u64,
    blas: u64,
    tlas: u64,
    updates: u64,
    geometries: u64,
    triangles: u64,
    aabbs: u64,
    instances: u64,
    flags_or: u32,
    vertex_formats: Vec<u32>,
    index_formats: Vec<u32>,
    rehydrate_calls: u64,
    rehydrated: u64,
    copies: [u64; 8],
    prebuild_calls: u64,
}

static WINDOW: Mutex<(u64, Option<Counts>)> = Mutex::new((u64::MAX, None));
static DETAILED: AtomicU64 = AtomicU64::new(0);

fn with_counts(f: impl FnOnce(&mut Counts)) {
    let frame = crate::present::PRESENTS.load(Relaxed);
    let mut g = WINDOW.lock().unwrap();
    let w = frame / 300;
    if g.0 != w {
        if let (true, Some(c)) = (g.0 != u64::MAX, g.1.take()) {
            report(g.0 * 300, &c);
        }
        g.0 = w;
    }
    f(g.1.get_or_insert_with(Counts::default));
}

fn report(from: u64, c: &Counts) {
    crate::warn(format_args!(
        "rt: frames {from}..{}: {} batched build calls ({} BLAS, {} TLAS, {} updates; {} geometries: {} triangles, {} AABBs; {} instances; build flags seen {:#x}; vertex formats {:?}, index formats {:?}), {} rehydrate calls ({} structures), copies by mode {:?}, {} prebuild queries",
        from + 300,
        c.batched_calls, c.blas, c.tlas, c.updates, c.geometries, c.triangles, c.aabbs, c.instances, c.flags_or, c.vertex_formats, c.index_formats,
        c.rehydrate_calls, c.rehydrated, c.copies, c.prebuild_calls
    ));
}

fn rd32(p: usize) -> u32 {
    unsafe { (p as *const u32).read_unaligned() }
}
fn rd64(p: usize) -> u64 {
    unsafe { (p as *const u64).read_unaligned() }
}

fn count_desc(c: &mut Counts, d: usize, what: &str) {
    let (kind, flags, n, layout, descs) = (rd32(d + 8), rd32(d + 12), rd32(d + 16), rd32(d + 20), rd64(d + 24));
    c.flags_or |= flags;
    if flags & 0x20 != 0 {
        c.updates += 1;
    }
    let detailed = DETAILED.fetch_add(1, Relaxed) < 12;
    if kind == 0 {
        c.tlas += 1;
        c.instances += n as u64;
        if detailed {
            crate::warn(format_args!("rt: {what} TLAS: dest {:#x}, {n} instances at {descs:#x}, flags {flags:#x}, source {:#x}", rd64(d), rd64(d + 32)));
        }
        return;
    }
    c.blas += 1;
    for k in 0..n as usize {
        let g = if layout == 0 { descs as usize + 56 * k } else { rd64(descs as usize + 8 * k) as usize };
        if g == 0 {
            continue;
        }
        c.geometries += 1;
        if rd32(g) == 0 {
            let (ifmt, vfmt, ic, vc) = (rd32(g + 16), rd32(g + 20), rd32(g + 24), rd32(g + 28));
            c.triangles += if ifmt == 0 { vc / 3 } else { ic / 3 } as u64;
            if !c.vertex_formats.contains(&vfmt) && c.vertex_formats.len() < 8 {
                c.vertex_formats.push(vfmt);
            }
            if !c.index_formats.contains(&ifmt) && c.index_formats.len() < 8 {
                c.index_formats.push(ifmt);
            }
            if detailed && k == 0 {
                crate::warn(format_args!("rt: {what} BLAS: dest {:#x}, {n} geometries, first: vertex format {vfmt} x {vc} at {:#x} stride {}, index format {ifmt} x {ic} at {:#x}, transform {:#x}, flags {flags:#x}", rd64(d), rd64(g + 40), rd64(g + 48), rd64(g + 32), rd64(g + 8)));
            }
        } else {
            c.aabbs += rd64(g + 8);
        }
    }
}

pub fn batched2x(n: u32, descs: usize) {
    with_counts(|c| {
        c.batched_calls += 1;
        for k in 0..n as usize {
            count_desc(c, descs + 80 * k, "build");
        }
    });
}

pub fn rehydrate(n: u32, descs: usize) {
    with_counts(|c| {
        c.rehydrate_calls += 1;
        c.rehydrated += n as u64;
        for k in 0..n as usize {
            count_desc(c, descs + 48 * k, "rehydrate");
        }
    });
}

pub fn copy(mode: u32) {
    with_counts(|c| c.copies[(mode as usize).min(7)] += 1);
}

pub fn prebuild() {
    with_counts(|c| c.prebuild_calls += 1);
}

pub fn pc_builds_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("BLACKBEBE_RT_PC").is_ok_and(|v| v.trim() == "1"))
}

struct Pc {
    builder: crate::rtpc::Builder,
    windows: crate::titlemem::TitleWindows,
}

unsafe impl Send for Pc {}

static PC: Mutex<Option<Result<Pc, String>>> = Mutex::new(None);

fn with_pc<T>(f: impl FnOnce(&mut Pc) -> T) -> Result<T, String> {
    let mut g = PC.lock().unwrap();
    if g.is_none() {
        let made = (|| {
            let device = crate::device::device().ok_or("no device")?;
            let dev = unsafe { &crate::device::state(device).pc };
            Ok(Pc { builder: crate::rtpc::Builder::new(dev)?, windows: crate::titlemem::TitleWindows::new(dev)? })
        })();
        if let Err(e) = &made {
            crate::warn(format_args!("rt: the PC builder could not be made: {e}"));
        }
        *g = Some(made);
    }
    match g.as_mut().unwrap() {
        Ok(pc) => Ok(f(pc)),
        Err(e) => Err(e.clone()),
    }
}

pub unsafe fn pc_build(list: *mut crate::object::Header, n: u32, descs: usize, rehydrate: bool) -> bool {
    if !crate::list::is_list(list) {
        return false;
    }
    let state = unsafe { crate::list::state(list) };
    let outcome = with_pc(|pc| {
        crate::list::with_current(state, |c| {
            use windows::core::Interface;
            let l4: windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList4 = c.cast().ok()?;
            Some(unsafe { if rehydrate { pc.builder.rehydrate(&l4, n, descs as *const u8, &pc.windows) } else { pc.builder.build_batched2(&l4, n, descs as *const u8, &pc.windows) } })
        })
        .flatten()
    });
    let Ok(Some(out)) = outcome else { return false };
    for r in out.refused.iter().take(4) {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            crate::warn(format_args!("rt: a description not built on the PC: {r}"));
        }
    }
    for w in out.writes {
        crate::list::push(list, crate::sched::Op::ReadBack { from: w.from, bytes: w.bytes, dst: w.title_dst });
    }
    true
}

pub unsafe fn pc_copy(list: *mut crate::object::Header, dest: u64, source: u64, mode: u32) -> bool {
    if !crate::list::is_list(list) {
        return false;
    }
    let state = unsafe { crate::list::state(list) };
    let r = with_pc(|pc| {
        crate::list::with_current(state, |c| {
            use windows::core::Interface;
            let l4: windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList4 = c.cast().ok()?;
            Some(pc.builder.copy(&l4, dest, source, mode))
        })
        .flatten()
    });
    match r {
        Ok(Some(Ok(()))) => true,
        Ok(Some(Err(e))) => {
            crate::warn(format_args!("rt: a copy not made on the PC: {e}"));
            true
        }
        _ => false,
    }
}

pub fn pc_tlas(console_va: u64) -> Option<u64> {
    let g = PC.lock().unwrap();
    let pc = g.as_ref()?.as_ref().ok()?;
    pc.builder.lookup(console_va).filter(|a| a.kind == crate::rtpc::Kind::Top).map(|a| a.gpu_va)
}

pub fn pc_gpu_done() {
    if let Some(Ok(pc)) = PC.lock().unwrap().as_mut() {
        pc.builder.gpu_done();
    }
}

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};
    use windows::Win32::Graphics::Direct3D12::*;

    #[test]
    fn the_offsets_read_are_the_pc_structures() {
        type B = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC;
        type I = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS;
        type G = D3D12_RAYTRACING_GEOMETRY_DESC;
        type T = D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC;
        assert_eq!(size_of::<B>(), 48);
        assert_eq!((offset_of!(B, DestAccelerationStructureData), offset_of!(B, Inputs), offset_of!(B, SourceAccelerationStructureData), offset_of!(B, ScratchAccelerationStructureData)), (0, 8, 32, 40));
        assert_eq!((offset_of!(I, Type), offset_of!(I, Flags), offset_of!(I, NumDescs), offset_of!(I, DescsLayout), offset_of!(I, Anonymous)), (0, 4, 8, 12, 16));
        assert_eq!(size_of::<G>(), 56);
        assert_eq!((offset_of!(G, Type), offset_of!(G, Flags), offset_of!(G, Anonymous)), (0, 4, 8));
        assert_eq!((offset_of!(T, Transform3x4), offset_of!(T, IndexFormat), offset_of!(T, VertexFormat), offset_of!(T, IndexCount), offset_of!(T, VertexCount), offset_of!(T, IndexBuffer), offset_of!(T, VertexBuffer)), (0, 8, 12, 16, 20, 24, 32));
        assert_eq!(size_of::<D3D12_RAYTRACING_INSTANCE_DESC>(), 64);
        assert_eq!(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL.0, 0);
        assert_eq!(D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0, 0x20);
    }
}
