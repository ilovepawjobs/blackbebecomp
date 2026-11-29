
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows_sys::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};

const CONTINUE_EXECUTION: i32 = -1;
const CONTINUE_SEARCH: i32 = 0;

pub static CLZERO: AtomicU64 = AtomicU64::new(0);
pub static MONITORX: AtomicU64 = AtomicU64::new(0);
pub static MWAITX: AtomicU64 = AtomicU64::new(0);
pub static SSE4A: AtomicU64 = AtomicU64::new(0);

fn field(len: u64, idx: u64) -> (u32, u32) {
    let len = (len & 63) as u32;
    (if len == 0 { 64 } else { len }, (idx & 63) as u32)
}

fn ones(len: u32) -> u128 {
    (1u128 << len) - 1
}

pub fn extrq(x: u64, len: u32, idx: u32) -> u64 {
    (((x as u128) >> idx) & ones(len)) as u64
}

pub fn insertq(dst: u64, src: u64, len: u32, idx: u32) -> u64 {
    let mask = ones(len) << idx;
    (((dst as u128) & !mask) | (((src as u128) & ones(len)) << idx & mask)) as u64
}

unsafe fn sse4a(rip: *const u8, xmm: &mut [windows_sys::Win32::System::Diagnostics::Debug::M128A; 16]) -> Option<u64> {
    let b = |k: usize| unsafe { rip.add(k).read() };
    let prefix = b(0);
    if prefix != 0x66 && prefix != 0xF2 {
        return None;
    }
    let mut k = 1;
    let rex = if (0x40..=0x4F).contains(&b(1)) {
        k += 1;
        b(1)
    } else {
        0
    };
    if b(k) != 0x0F || !matches!(b(k + 1), 0x78 | 0x79) {
        return None;
    }
    let imm = b(k + 1) == 0x78;
    let modrm = b(k + 2);
    if modrm >> 6 != 3 {
        return None;
    }
    let reg = ((modrm >> 3) & 7 | (rex & 4) << 1) as usize;
    let rm = (modrm & 7 | (rex & 1) << 3) as usize;
    let length = (k + 3 + if imm { 2 } else { 0 }) as u64;
    let lo = |n: usize| xmm[n].Low;
    let hi = |n: usize| xmm[n].High as u64;
    if prefix == 0x66 {
        let (dst, (len, idx)) = if imm {
            if reg & 7 != 0 {
                return None;
            }
            (rm, field(b(k + 3) as u64, b(k + 4) as u64))
        } else {
            (reg, field(lo(rm), lo(rm) >> 8))
        };
        xmm[dst].Low = extrq(lo(dst), len, idx);
    } else {
        let (len, idx) = if imm { field(b(k + 3) as u64, b(k + 4) as u64) } else { field(hi(rm), hi(rm) >> 8) };
        xmm[reg].Low = insertq(lo(reg), lo(rm), len, idx);
    }
    Some(length)
}

#[derive(Default, Clone, Copy)]
struct Waited {
    faults: u64,
    us: u64,
    value: u64,
    target: u64,
}

#[derive(Default)]
struct Census {
    by_address: std::collections::HashMap<u64, Waited>,
    last_fault: std::collections::HashMap<u32, std::time::Instant>,
}

static CENSUS: std::sync::Mutex<Option<Census>> = std::sync::Mutex::new(None);

fn note_wait(address: u64, target: u64) {
    let value = unsafe { (address as *const u64).read_volatile() };
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let now = std::time::Instant::now();
    let mut c = CENSUS.lock().unwrap();
    let c = c.get_or_insert_with(Census::default);
    let since = c.last_fault.insert(thread, now).map(|t| now - t).unwrap_or_default();
    let w = c.by_address.entry(address).or_default();
    w.faults += 1;
    if since < std::time::Duration::from_millis(2) {
        w.us += since.as_micros() as u64;
    }
    w.value = value;
    w.target = target;
}

pub fn report(frames: u64) {
    static LAST: std::sync::Mutex<[u64; 5]> = std::sync::Mutex::new([0; 5]);
    let now = [
        CLZERO.load(Relaxed),
        SSE4A.load(Relaxed),
        MONITORX.load(Relaxed),
        MWAITX.load(Relaxed),
        crate::clwb::CLWB.load(Relaxed),
    ];
    let d: Vec<u64> = {
        let mut last = LAST.lock().unwrap();
        let d = now.iter().zip(last.iter()).map(|(a, b)| a - b).collect();
        *last = now;
        d
    };
    eprintln!(
        "Blackbebe: AMD instruction faults over the last {frames} frames: CLZERO {}, SSE4a {}, MONITORX {}, MWAITX {}, CLWB {} ({} sites rewritten at load)",
        d[0],
        d[1],
        d[2],
        d[3],
        d[4],
        crate::amd_patch::PATCHED.load(Relaxed)
    );
    let mut list: Vec<(u64, Waited)> = {
        let mut c = CENSUS.lock().unwrap();
        c.as_mut().map(|c| c.by_address.drain().collect()).unwrap_or_default()
    };
    list.sort_by_key(|(_, w)| std::cmp::Reverse(w.us));
    let total: u64 = list.iter().map(|(_, w)| w.us).sum();
    let parts: Vec<String> = list
        .iter()
        .take(5)
        .map(|(a, w)| {
            let whose = match bb_d3d12::fence::cell_index(*a) {
                Some(k) => format!("fence #{k}'s cell"),
                None if bb_d3d12::sched::is_write_target(*a) => "a queue memory write's target".into(),
                None => "title memory".into(),
            };
            format!("{a:#x} ({whose}) {:.1} ms in {} faults, value {:#x} wants {:#x}", w.us as f64 / 1000.0, w.faults, w.value, w.target)
        })
        .collect();
    eprintln!(
        "Blackbebe: the game's wait loop over the last {frames} frames: {:.0} ms ({:.1} ms a frame) on {} addresses; {}",
        total as f64 / 1000.0,
        total as f64 / 1000.0 / frames as f64,
        list.len(),
        parts.join("; ")
    );
}

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    let code = record.ExceptionCode as u32;
    if crate::clwb::recover_probe_fault(code, context) {
        return CONTINUE_EXECUTION;
    }
    if code != 0xC000_001D {
        return CONTINUE_SEARCH;
    }
    if crate::clwb::handle(context) {
        return CONTINUE_EXECUTION;
    }
    let rip = context.Rip as *const u8;
    if let Some(n) = unsafe { sse4a(rip, &mut context.Anonymous.FltSave.XmmRegisters) } {
        if SSE4A.fetch_add(1, Relaxed) == 0 {
            eprintln!("Blackbebe: the game uses SSE4a EXTRQ/INSERTQ (AMD); carried out for this CPU");
        }
        context.Rip += n;
        return CONTINUE_EXECUTION;
    }
    let bytes = unsafe { [rip.read(), rip.add(1).read(), rip.add(2).read()] };
    match bytes {
        [0x0F, 0x01, 0xFC] => {
            let line = (context.Rax as usize) & !63;
            unsafe { std::ptr::write_bytes(line as *mut u8, 0, 64) };
            if CLZERO.fetch_add(1, Relaxed) == 0 {
                eprintln!("Blackbebe: the game uses CLZERO (AMD); carried out for this CPU");
            }
            if std::env::var_os("BLACKBEBE_CLZERO_LOG").is_some() {
                let watch: usize = std::env::var("BLACKBEBE_CLZERO_LOG").ok().and_then(|v| usize::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0);
                if line == watch & !63 {
                    eprintln!("Blackbebe: CLZERO of the watched line {line:#x} at {:#x}", context.Rip);
                }
            }
        }
        [0x0F, 0x01, 0xFA] => {
            MONITORX.fetch_add(1, Relaxed);
        }
        [0x0F, 0x01, 0xFB] => {
            MWAITX.fetch_add(1, Relaxed);
            note_wait(context.Rdi, context.Rsi);
            unsafe { windows_sys::Win32::System::Threading::SwitchToThread() };
        }
        _ => return CONTINUE_SEARCH,
    }
    context.Rip += 3;
    CONTINUE_EXECUTION
}

pub fn install() {
    unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_fields() {
        assert_eq!(extrq(0xABCD_1234, 8, 8), 0x12);
        assert_eq!(extrq(u64::MAX, 64, 0), u64::MAX);
        assert_eq!(insertq(0xFFFF_FFFF, 0x1234_5678, 16, 16), 0x5678_FFFF);
        assert_eq!(insertq(0, 0xAB, 4, 60), 0xB000_0000_0000_0000);
        assert_eq!(insertq(7, u64::MAX, 64, 0), u64::MAX);
    }

    #[test]
    fn instructions_run() {
        install();
        let (mut a, mut b): (u64, u64) = (0x1111_2222_3333_4444, 0xAAAA_BBBB_CCCC_DDDD);
        let (mut e, mut r): (u64, u64) = (0, 0);
        unsafe {
            std::arch::asm!(
                "movq xmm0, {a}", "movq xmm1, {b}",
                ".byte 0xf2, 0x0f, 0x78, 0xc1, 0x10, 0x10",
                "movq {a}, xmm0",
                "movq xmm12, {b}",
                ".byte 0x66, 0x41, 0x0f, 0x78, 0xc4, 0x08, 0x04",
                "movq {e}, xmm12",
                "movq xmm2, {b}", "mov {r}, 0x0410", "movq xmm9, {r}", "movhps xmm9, [{p}]",
                ".byte 0xf2, 0x41, 0x0f, 0x79, 0xd1",
                "movq {r}, xmm2",
                a = inout(reg) a, b = inout(reg) b, e = out(reg) e, r = out(reg) r, p = in(reg) &0x0408u64,
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm9") _, out("xmm12") _,
            );
        }
        assert_eq!(a, 0x1111_2222_DDDD_4444);
        assert_eq!(e, extrq(0xAAAA_BBBB_CCCC_DDDD, 8, 4));
        assert_eq!(r, insertq(0xAAAA_BBBB_CCCC_DDDD, 0x0410, 8, 4));
        let _ = b;
    }
}
