
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc, VirtualProtect};

#[path = "amd_sites.rs"]
mod sites;

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Clzero,
    Insertq { dst: u8, src: u8, len: u8, idx: u8 },
}

pub struct Site {
    pub rva: usize,
    pub op: Op,
    pub original: &'static [u8],
    pub after: &'static [u8],
}

pub static PATCHED: AtomicU32 = AtomicU32::new(0);

pub struct Cpu {
    pub clzero: bool,
    pub sse4a: bool,
    pub bmi2: bool,
    pub sse41: bool,
}

pub fn cpu() -> Cpu {
    use std::arch::x86_64::{__cpuid, __cpuid_count};
    let max_ext = __cpuid(0x8000_0000).eax;
    let max = __cpuid(0).eax;
    Cpu {
        clzero: max_ext >= 0x8000_0008 && __cpuid(0x8000_0008).ebx & 1 != 0,
        sse4a: max_ext >= 0x8000_0001 && __cpuid(0x8000_0001).ecx >> 6 & 1 != 0,
        bmi2: max >= 7 && __cpuid_count(7, 0).ebx >> 8 & 1 != 0,
        sse41: __cpuid(1).ecx >> 19 & 1 != 0,
    }
}

fn routine(site: &Site, at: usize, back: usize) -> Vec<u8> {
    let mut c = Vec::with_capacity(96);
    match site.op {
        Op::Clzero => {
            c.push(0x50);
            c.extend([0x48, 0x83, 0xE0, 0xC0]);
            c.extend([0x48, 0xC7, 0x00, 0, 0, 0, 0]);
            for d in (8..64).step_by(8) {
                c.extend([0x48, 0xC7, 0x40, d as u8, 0, 0, 0, 0]);
            }
            c.push(0x58);
        }
        Op::Insertq { dst, src, len, idx } => {
            let len = if len == 0 { 64 } else { len as u32 };
            let ones = if len == 64 { u64::MAX } else { (1u64 << len) - 1 };
            let mask = ones << idx;
            let rex_r = |x: u8| 0x48 | if x >= 8 { 4 } else { 0 };
            c.extend([0x48, 0x8D, 0x64, 0x24, 0xE8]);
            c.extend([0x48, 0x89, 0x04, 0x24]);
            c.extend([0x48, 0x89, 0x4C, 0x24, 0x08]);
            c.extend([0x48, 0x89, 0x54, 0x24, 0x10]);
            c.extend([0x66, rex_r(dst), 0x0F, 0x7E, 0xC0 | (dst & 7) << 3]);
            c.extend([0x66, rex_r(src), 0x0F, 0x7E, 0xC1 | (src & 7) << 3]);
            c.extend([0x48, 0xBA]);
            c.extend(mask.to_le_bytes());
            c.extend([0xC4, 0xE2, 0xF3, 0xF5, 0xCA]);
            c.extend([0x48, 0xBA]);
            c.extend((!mask).to_le_bytes());
            c.extend([0xC4, 0xE2, 0xFA, 0xF5, 0xC2]);
            c.extend([0xC4, 0xE2, 0xFB, 0xF5, 0xC2]);
            c.extend([0x48, 0x8D, 0x04, 0x08]);
            c.extend([0x66, rex_r(dst), 0x0F, 0x3A, 0x22, 0xC0 | (dst & 7) << 3, 0x00]);
            c.extend([0x48, 0x8B, 0x04, 0x24]);
            c.extend([0x48, 0x8B, 0x4C, 0x24, 0x08]);
            c.extend([0x48, 0x8B, 0x54, 0x24, 0x10]);
            c.extend([0x48, 0x8D, 0x64, 0x24, 0x18]);
        }
    }
    c.extend(site.after);
    let next = at + c.len() + 5;
    c.push(0xE9);
    c.extend(((back as i64 - next as i64) as i32).to_le_bytes());
    c
}

fn near(base: usize, size: usize, bytes: usize) -> Option<usize> {
    let granule = 64 * 1024;
    let mut at = (base + size).next_multiple_of(granule);
    while at + bytes - base < 0x7000_0000 {
        let p = unsafe { VirtualAlloc(at as *const _, bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        if p != 0 {
            return Some(p);
        }
        at += granule;
    }
    None
}

fn fits(from: usize, to: usize) -> bool {
    i32::try_from(to as i64 - from as i64).is_ok()
}

pub unsafe fn apply(base: usize, size: usize, table: &[Site], cpu: &Cpu) -> u32 {
    let wanted = |s: &Site| match s.op {
        Op::Clzero => !cpu.clzero,
        Op::Insertq { .. } => !cpu.sse4a && cpu.bmi2 && cpu.sse41,
    };
    let todo: Vec<&Site> = table.iter().filter(|s| wanted(s) && s.rva + s.original.len() <= size).collect();
    if todo.is_empty() {
        return 0;
    }
    let Some(block) = near(base, size, 64 * 1024) else {
        eprintln!("Blackbebe: no memory near the game for its AMD-instruction routines; they stay on the fault path");
        return 0;
    };
    let mut used = 0usize;
    let mut done = 0u32;
    for s in todo {
        let site = base + s.rva;
        let now = unsafe { std::slice::from_raw_parts(site as *const u8, s.original.len()) };
        if now != s.original {
            continue;
        }
        let at = block + used;
        let code = routine(s, at, site + s.original.len());
        if used + code.len() > 64 * 1024 || !fits(site + 5, at) {
            break;
        }
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len()) };
        used += code.len().next_multiple_of(16);
        let mut jump = vec![0xE9u8];
        jump.extend(((at as i64 - (site + 5) as i64) as i32).to_le_bytes());
        jump.resize(s.original.len(), 0xCC);
        let mut old = 0u32;
        unsafe {
            if VirtualProtect(site as *const _, jump.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                continue;
            }
            std::ptr::copy_nonoverlapping(jump.as_ptr(), site as *mut u8, jump.len());
            VirtualProtect(site as *const _, jump.len(), old, &mut old);
        }
        done += 1;
    }
    let mut old = 0u32;
    unsafe {
        VirtualProtect(block as *const _, 64 * 1024, PAGE_EXECUTE_READ, &mut old);
        windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache(windows_sys::Win32::System::Threading::GetCurrentProcess(), std::ptr::null(), 0);
    }
    done
}

pub unsafe fn patch_game(base: usize, size: usize) {
    if std::env::var_os("BLACKBEBE_AMD_PATCH").is_some_and(|v| v == "0") {
        eprintln!("Blackbebe: AMD instruction sites left to the fault path (BLACKBEBE_AMD_PATCH=0)");
        return;
    }
    let cpu = cpu();
    let n = unsafe { apply(base, size, sites::SITES, &cpu) };
    PATCHED.store(n, Relaxed);
    eprintln!(
        "Blackbebe: {n} of {} AMD instruction sites rewritten for this CPU (CLZERO {}, SSE4a {}, BMI2 {}, SSE4.1 {})",
        sites::SITES.len(),
        if cpu.clzero { "native" } else { "missing" },
        if cpu.sse4a { "native" } else { "missing" },
        cpu.bmi2,
        cpu.sse41
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn run(code: usize, x: &mut [[u64; 2]; 16], g: &mut [u64; 7]) -> u64 {
        let flags: u64;
        unsafe {
            std::arch::asm!(
                "movdqu xmm0, [rsi]", "movdqu xmm1, [rsi+16]", "movdqu xmm2, [rsi+32]", "movdqu xmm3, [rsi+48]",
                "movdqu xmm4, [rsi+64]", "movdqu xmm5, [rsi+80]", "movdqu xmm6, [rsi+96]", "movdqu xmm7, [rsi+112]",
                "movdqu xmm8, [rsi+128]", "movdqu xmm9, [rsi+144]", "movdqu xmm10, [rsi+160]", "movdqu xmm11, [rsi+176]",
                "movdqu xmm12, [rsi+192]", "movdqu xmm13, [rsi+208]", "movdqu xmm14, [rsi+224]", "movdqu xmm15, [rsi+240]",
                "push rsi", "push rdi",
                "mov rax, [rdi]", "mov rcx, [rdi+8]", "mov rdx, [rdi+16]", "mov r8, [rdi+24]", "mov r9, [rdi+32]", "mov r10, [rdi+40]", "mov r11, [rdi+48]",
                "lea rsp, [rsp-8]", "cmp rsp, rsp", "call r12", "lea rsp, [rsp+8]", "pushfq", "pop r13",
                "mov rdi, [rsp]",
                "mov [rdi], rax", "mov [rdi+8], rcx", "mov [rdi+16], rdx", "mov [rdi+24], r8", "mov [rdi+32], r9", "mov [rdi+40], r10", "mov [rdi+48], r11",
                "pop rdi", "pop rsi",
                "movdqu [rsi], xmm0", "movdqu [rsi+16], xmm1", "movdqu [rsi+32], xmm2", "movdqu [rsi+48], xmm3",
                "movdqu [rsi+64], xmm4", "movdqu [rsi+80], xmm5", "movdqu [rsi+96], xmm6", "movdqu [rsi+112], xmm7",
                "movdqu [rsi+128], xmm8", "movdqu [rsi+144], xmm9", "movdqu [rsi+160], xmm10", "movdqu [rsi+176], xmm11",
                "movdqu [rsi+192], xmm12", "movdqu [rsi+208], xmm13", "movdqu [rsi+224], xmm14", "movdqu [rsi+240], xmm15",
                in("rsi") x.as_mut_ptr(), in("rdi") g.as_mut_ptr(), in("r12") code,
                out("r13") flags, out("rax") _, out("rcx") _, out("rdx") _, out("r8") _, out("r9") _, out("r10") _, out("r11") _,
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _, out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _,
                out("xmm8") _, out("xmm9") _, out("xmm10") _, out("xmm11") _, out("xmm12") _, out("xmm13") _, out("xmm14") _, out("xmm15") _,
            );
        }
        flags & 0x8D5
    }

    fn page() -> usize {
        unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) as usize }
    }

    #[test]
    fn every_rewritten_site_matches_the_instruction() {
        crate::amd::install();
        let mut rng = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let all = Cpu { clzero: false, sse4a: false, bmi2: true, sse41: true };
        assert!(cpu().bmi2 && cpu().sse41, "this test needs BMI2 and SSE4.1");
        for (k, s) in sites::SITES.iter().enumerate() {
            let (a, b) = (page(), page());
            for p in [a, b] {
                unsafe {
                    std::ptr::copy_nonoverlapping(s.original.as_ptr(), p as *mut u8, s.original.len());
                    *((p + s.original.len()) as *mut u8) = 0xC3;
                }
            }
            let one = [Site { rva: 0, op: s.op, original: s.original, after: s.after }];
            assert_eq!(unsafe { apply(b, 4096, &one, &all) }, 1, "site {k} rewritten");
            let (d1, d2) = (page(), page());
            for _ in 0..50 {
                let mut x = [[0u64; 2]; 16];
                for r in x.iter_mut() {
                    *r = [next(), next()];
                }
                let (m1, m2) = unsafe { (std::slice::from_raw_parts_mut(d1 as *mut u8, 4096), std::slice::from_raw_parts_mut(d2 as *mut u8, 4096)) };
                m1.fill(0xA5);
                m2.fill(0xA5);
                let mut g1 = [0u64; 7];
                for v in g1.iter_mut() {
                    *v = next() & 0xFFFF;
                }
                let (mut x1, mut x2, mut g2) = (x, x, g1);
                let at = 64 + next() % 3900;
                g1[0] = d1 as u64 + at;
                g2[0] = d2 as u64 + at;
                let (f1, f2) = unsafe { (run(a, &mut x1, &mut g1), run(b, &mut x2, &mut g2)) };
                assert_eq!(f1, f2, "site {k} ({:?}): flags", s.op);
                assert_eq!(g1[0] - d1 as u64, g2[0] - d2 as u64, "site {k}: rax");
                assert_eq!(g1[1..], g2[1..], "site {k}: integer registers");
                for r in 0..16 {
                    assert_eq!(x1[r][0], x2[r][0], "site {k} ({:?}): xmm{r} low", s.op);
                    if !matches!(s.op, Op::Insertq { dst, .. } if dst as usize == r) {
                        assert_eq!(x1[r][1], x2[r][1], "site {k}: xmm{r} high");
                    }
                }
                assert!(m1 == m2, "site {k}: memory");
                if matches!(s.op, Op::Clzero) {
                    let line = (at & !63) as usize;
                    assert!(m1[line..line + 64].iter().all(|&b| b == 0) && m1[line - 1] == 0xA5 && m1.get(line + 64).is_none_or(|&b| b == 0xA5), "site {k}: exactly one line cleared");
                }
            }
        }
    }
}
