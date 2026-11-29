use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, FlushInstructionCache};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_NOACCESS,
    VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

pub static CLWB: AtomicU64 = AtomicU64::new(0);
pub static CLWB_PATCHED: AtomicU64 = AtomicU64::new(0);
static PATCH_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decoded {
    pub length: u64,
    pub address: u64,
    pub modrm_offset: usize,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Registers {
    pub gpr: [u64; 16],
    pub rip: u64,
}

impl Registers {
    pub fn from_context(c: &CONTEXT) -> Self {
        Self {
            gpr: [
                c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi,
                c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14, c.R15,
            ],
            rip: c.Rip,
        }
    }
}

pub fn cpu_has_clwb() -> bool {
    use std::arch::x86_64::{__cpuid, __cpuid_count};
    __cpuid(0).eax >= 7 && (__cpuid_count(7, 0).ebx >> 24) & 1 != 0
}

pub fn cpu_has_clflush() -> bool {
    use std::arch::x86_64::__cpuid;
    __cpuid(0).eax >= 1 && (__cpuid(1).edx >> 19) & 1 != 0
}

pub fn cpu_has_clflushopt() -> bool {
    use std::arch::x86_64::{__cpuid, __cpuid_count};
    __cpuid(0).eax >= 7 && (__cpuid_count(7, 0).ebx >> 23) & 1 != 0
}

pub fn is_canonical(addr: u64) -> bool {
    ((addr as i64) << 16) >> 16 == addr as i64
}

fn is_readable_region(addr: usize) -> Option<(usize, usize)> {
    if !is_canonical(addr as u64) {
        return None;
    }
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let ret = unsafe {
        VirtualQuery(
            addr as *const c_void,
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if ret == 0 || mbi.State != MEM_COMMIT {
        return None;
    }
    if mbi.Protect == 0 || (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) != 0 {
        return None;
    }
    let base = mbi.BaseAddress as usize;
    let end = base.checked_add(mbi.RegionSize)?;
    if addr >= base && addr < end {
        Some((base, end))
    } else {
        None
    }
}

pub fn decode_with<F>(regs: &Registers, mut read_byte: F) -> Option<Decoded>
where
    F: FnMut(usize) -> Option<u8>,
{
    let mut pos = 0usize;
    let mut has_66 = false;
    let mut addr32 = false;

    let mut peek = |offset: usize| -> Option<u8> {
        if offset >= 15 {
            return None;
        }
        read_byte(offset)
    };

    loop {
        let b = peek(pos)?;
        match b {
            0x66 => {
                has_66 = true;
                pos += 1;
            }
            0x67 => {
                addr32 = true;
                pos += 1;
            }
            0x26 | 0x2E | 0x36 | 0x3E => {
                pos += 1;
            }
            0x64 | 0x65 | 0xF0 | 0xF2 | 0xF3 => {
                return None;
            }
            _ => break,
        }
    }

    if !has_66 {
        return None;
    }

    let first = peek(pos)?;
    let rex = if (0x40..=0x4F).contains(&first) {
        pos += 1;
        first
    } else {
        0
    };

    if peek(pos)? != 0x0F {
        return None;
    }
    pos += 1;
    if peek(pos)? != 0xAE {
        return None;
    }
    pos += 1;

    let modrm_offset = pos;
    let modrm = peek(pos)?;
    pos += 1;
    let mod_bits = modrm >> 6;
    let reg = (modrm >> 3) & 7;
    let rm = modrm & 7;
    if reg != 6 || mod_bits == 3 {
        return None;
    }

    let rex_b = ((rex & 1) << 3) as usize;
    let rex_x = ((rex & 2) << 2) as usize;

    let read_disp8 = |peek: &mut dyn FnMut(usize) -> Option<u8>, p: &mut usize| -> Option<u64> {
        let b = peek(*p)?;
        *p += 1;
        Some(b as i8 as i64 as u64)
    };
    let read_disp32 = |peek: &mut dyn FnMut(usize) -> Option<u8>, p: &mut usize| -> Option<u64> {
        let b0 = peek(*p)?;
        let b1 = peek(*p + 1)?;
        let b2 = peek(*p + 2)?;
        let b3 = peek(*p + 3)?;
        *p += 4;
        Some(i32::from_le_bytes([b0, b1, b2, b3]) as i64 as u64)
    };

    let address = if rm == 4 {
        let sib = peek(pos)?;
        pos += 1;
        let scale = 1u64 << ((sib >> 6) & 3);
        let index_code = (((sib >> 3) & 7) as usize) | rex_x;
        let index_val = if index_code == 4 { 0 } else { regs.gpr[index_code] };
        let sib_base = (sib & 7) as usize;
        let (base_val, disp) = if mod_bits == 0 && sib_base == 5 {
            (0u64, read_disp32(&mut peek, &mut pos)?)
        } else {
            let base = regs.gpr[sib_base | rex_b];
            let disp = match mod_bits {
                0 => 0,
                1 => read_disp8(&mut peek, &mut pos)?,
                2 => read_disp32(&mut peek, &mut pos)?,
                _ => return None,
            };
            (base, disp)
        };
        if addr32 {
            (base_val as u32)
                .wrapping_add((index_val as u32).wrapping_mul(scale as u32))
                .wrapping_add(disp as u32) as u64
        } else {
            base_val
                .wrapping_add(index_val.wrapping_mul(scale))
                .wrapping_add(disp)
        }
    } else if mod_bits == 0 && rm == 5 {
        let disp = read_disp32(&mut peek, &mut pos)?;
        let next_rip = regs.rip.wrapping_add(pos as u64);
        if addr32 {
            (next_rip as u32).wrapping_add(disp as u32) as u64
        } else {
            next_rip.wrapping_add(disp)
        }
    } else {
        let base_val = regs.gpr[(rm as usize) | rex_b];
        let disp = match mod_bits {
            0 => 0,
            1 => read_disp8(&mut peek, &mut pos)?,
            2 => read_disp32(&mut peek, &mut pos)?,
            _ => return None,
        };
        if addr32 {
            (base_val as u32).wrapping_add(disp as u32) as u64
        } else {
            base_val.wrapping_add(disp)
        }
    };

    Some(Decoded {
        length: pos as u64,
        address,
        modrm_offset,
    })
}

pub fn decode_from_memory(context: &CONTEXT) -> Option<Decoded> {
    let regs = Registers::from_context(context);
    let mut region: Option<(usize, usize)> = None;
    decode_with(&regs, |offset| {
        let addr = (regs.rip as usize).checked_add(offset)?;
        let ok = match region {
            Some((base, end)) if addr >= base && addr < end => true,
            _ => {
                region = is_readable_region(addr);
                region.is_some()
            }
        };
        if !ok {
            return None;
        }
        Some(unsafe { (addr as *const u8).read() })
    })
}

core::arch::global_asm!(
    ".global bb_clflush_at",
    ".global bb_clflush_insn",
    ".global bb_clflush_recover",
    "bb_clflush_at:",
    "bb_clflush_insn:",
    "clflush [rcx]",
    "xor eax, eax",
    "ret",
    "bb_clflush_recover:",
    "mov eax, 1",
    "ret",
);

unsafe extern "C" {
    fn bb_clflush_at(addr: *const u8) -> u32;
    static bb_clflush_insn: u8;
    static bb_clflush_recover: u8;
}

pub fn recover_probe_fault(code: u32, context: &mut CONTEXT) -> bool {
    if !matches!(code, 0xC000_0005 | 0x8000_0001 | 0xC000_0006) {
        return false;
    }
    let insn = std::ptr::addr_of!(bb_clflush_insn) as u64;
    if context.Rip == insn {
        context.Rip = std::ptr::addr_of!(bb_clflush_recover) as u64;
        return true;
    }
    false
}

pub fn flush_line(address: u64) -> bool {
    if is_readable_region(address as usize).is_none() {
        return false;
    }
    unsafe { bb_clflush_at(address as *const u8) == 0 }
}

fn patch_enabled() -> bool {
    !std::env::var_os("BLACKBEBE_AMD_PATCH").is_some_and(|v| v == "0")
}

fn patch_to_clflushopt(rip: u64, decoded: Decoded) {
    if !cpu_has_clflushopt() || !patch_enabled() {
        return;
    }
    let Some(modrm_addr) = (rip as usize).checked_add(decoded.modrm_offset) else {
        return;
    };
    let _guard = PATCH_LOCK.lock().unwrap();
    if is_readable_region(modrm_addr).is_none() {
        return;
    }
    let byte = unsafe { (modrm_addr as *const u8).read_volatile() };
    if (byte >> 3) & 7 != 6 {
        return;
    }
    let mut old = 0u32;
    unsafe {
        if VirtualProtect(modrm_addr as *const c_void, 1, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return;
        }
        (modrm_addr as *mut u8).write_volatile(byte | 0x08);
        VirtualProtect(modrm_addr as *const c_void, 1, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), rip as *const c_void, decoded.length as usize);
    }
    CLWB_PATCHED.fetch_add(1, Relaxed);
}

pub fn handle(context: &mut CONTEXT) -> bool {
    if cpu_has_clwb() || !cpu_has_clflush() {
        return false;
    }
    let Some(decoded) = decode_from_memory(context) else {
        return false;
    };
    if !flush_line(decoded.address) {
        return false;
    }
    patch_to_clflushopt(context.Rip, decoded);
    if CLWB.fetch_add(1, Relaxed) == 0 {
        eprintln!("Blackbebe: the game uses CLWB; carried out with CLFLUSH for this CPU");
    }
    context.Rip = context.Rip.wrapping_add(decoded.length);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect,
    };

    fn decode_slice(regs: &Registers, bytes: &[u8]) -> Option<Decoded> {
        decode_with(regs, |i| bytes.get(i).copied())
    }

    #[test]
    fn decode_addressing_forms() {
        let mut regs = Registers {
            gpr: [
                0x1000_0000_0010,
                0x2000_0000_0020,
                0x3000_0000_0030,
                0x4000_0000_0040,
                0x5000_0000_0050,
                0x6000_0000_0060,
                0x7000_0000_0070,
                0x8000_0000_0080,
                0x9000_0000_0090,
                0x0000_0000_8000_0000,
                0xA000_0000_00A0,
                0xB000_0000_00B0,
                0x0000_0000_0000_0100,
                0xD000_0000_00D0,
                0xE000_0000_00E0,
                0xF000_0000_00F0,
            ],
            rip: 0x0000_0001_4000_1000,
        };

        assert_eq!(
            decode_slice(&regs, &[0x66, 0x41, 0x0F, 0xAE, 0x31]),
            Some(Decoded { length: 5, address: 0x8000_0000, modrm_offset: 4 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0x30]),
            Some(Decoded { length: 4, address: regs.gpr[0], modrm_offset: 3 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x41, 0x0F, 0xAE, 0x37]),
            Some(Decoded { length: 5, address: regs.gpr[15], modrm_offset: 4 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0x73, 0x40]),
            Some(Decoded { length: 5, address: regs.gpr[3] + 0x40, modrm_offset: 3 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x41, 0x0F, 0xAE, 0x75, 0xF0]),
            Some(Decoded { length: 6, address: regs.gpr[13].wrapping_sub(0x10), modrm_offset: 4 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0xB1, 0x56, 0x34, 0x12, 0x00]),
            Some(Decoded { length: 8, address: regs.gpr[1] + 0x0012_3456, modrm_offset: 3 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0x34, 0x24]),
            Some(Decoded { length: 5, address: regs.gpr[4], modrm_offset: 3 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x41, 0x0F, 0xAE, 0x34, 0x24]),
            Some(Decoded { length: 6, address: regs.gpr[12], modrm_offset: 4 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x43, 0x0F, 0xAE, 0x74, 0xE0, 0x40]),
            Some(Decoded { length: 7, address: regs.gpr[8] + regs.gpr[12] * 8 + 0x40, modrm_offset: 4 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x42, 0x0F, 0xAE, 0x34, 0x65, 0x00, 0x02, 0x00, 0x00]),
            Some(Decoded { length: 10, address: regs.gpr[12] * 2 + 0x200, modrm_offset: 4 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0x34, 0x25, 0x80, 0x00, 0x00, 0x00]),
            Some(Decoded { length: 9, address: 0x80, modrm_offset: 3 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0x35, 0x10, 0x00, 0x00, 0x00]),
            Some(Decoded { length: 8, address: regs.rip + 8 + 0x10, modrm_offset: 3 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x66, 0x41, 0x0F, 0xAE, 0x35, 0xF0, 0xFF, 0xFF, 0xFF]),
            Some(Decoded { length: 9, address: regs.rip + 9 - 0x10, modrm_offset: 4 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x67, 0x66, 0x0F, 0xAE, 0x70, 0x10]),
            Some(Decoded { length: 6, address: (regs.gpr[0] as u32).wrapping_add(0x10) as u64, modrm_offset: 4 })
        );
        regs.rip = 0x0000_0001_FFFF_FFFC;
        assert_eq!(
            decode_slice(&regs, &[0x67, 0x66, 0x0F, 0xAE, 0x35, 0x04, 0x00, 0x00, 0x00]),
            Some(Decoded { length: 9, address: ((regs.rip + 9) as u32).wrapping_add(4) as u64, modrm_offset: 4 })
        );
        assert_eq!(
            decode_slice(&regs, &[0x3E, 0x66, 0x4C, 0x0F, 0xAE, 0x30]),
            Some(Decoded { length: 6, address: regs.gpr[0], modrm_offset: 5 })
        );
        let mut max_len = [0x66u8; 15];
        max_len[11] = 0x41;
        max_len[12] = 0x0F;
        max_len[13] = 0xAE;
        max_len[14] = 0x31;
        assert_eq!(
            decode_slice(&regs, &max_len),
            Some(Decoded { length: 15, address: 0x8000_0000, modrm_offset: 14 })
        );
        let mut too_long = [0x66u8; 16];
        too_long[12] = 0x41;
        too_long[13] = 0x0F;
        too_long[14] = 0xAE;
        too_long[15] = 0x31;
        assert_eq!(decode_slice(&regs, &too_long), None);
    }

    #[test]
    fn reject_invalid_and_unrelated_encodings() {
        let regs = Registers::default();
        assert_eq!(decode_slice(&regs, &[0x0F, 0xAE, 0x31]), None);
        assert_eq!(decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0xF0]), None);
        assert_eq!(decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0x39]), None);
        assert_eq!(decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0x29]), None);
        assert_eq!(decode_slice(&regs, &[0xF0, 0x66, 0x0F, 0xAE, 0x31]), None);
        assert_eq!(decode_slice(&regs, &[0xF2, 0x66, 0x0F, 0xAE, 0x31]), None);
        assert_eq!(decode_slice(&regs, &[0xF3, 0x66, 0x0F, 0xAE, 0x31]), None);
        assert_eq!(decode_slice(&regs, &[0x64, 0x66, 0x0F, 0xAE, 0x31]), None);
        assert_eq!(decode_slice(&regs, &[0x65, 0x66, 0x0F, 0xAE, 0x31]), None);
        assert_eq!(decode_slice(&regs, &[0x41, 0x66, 0x0F, 0xAE, 0x31]), None);
        assert_eq!(decode_slice(&regs, &[0x66, 0x0F, 0xAE]), None);
        assert_eq!(decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0x34]), None);
        assert_eq!(decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0x70]), None);
        assert_eq!(decode_slice(&regs, &[0x66, 0x0F, 0xAE, 0xB0, 0x01, 0x02]), None);
        assert_eq!(decode_slice(&regs, &[0x0F, 0x0B]), None);
        assert_eq!(decode_slice(&regs, &[0x0F, 0x01, 0xFC]), None);
    }

    #[test]
    fn page_boundary_and_memory_validation() {
        crate::amd::install();
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) as usize;
            assert!(base != 0);
            let mut old = 0u32;
            assert!(VirtualProtect((base + 4096) as *const c_void, 4096, PAGE_NOACCESS, &mut old) != 0);

            let valid_at = base + 4096 - 5;
            std::ptr::copy_nonoverlapping([0x66, 0x41, 0x0F, 0xAE, 0x31].as_ptr(), valid_at as *mut u8, 5);
            let mut ctx: CONTEXT = std::mem::zeroed();
            ctx.Rip = valid_at as u64;
            ctx.R9 = base as u64;
            assert_eq!(
                decode_from_memory(&ctx),
                Some(Decoded { length: 5, address: base as u64, modrm_offset: 4 })
            );

            let truncated_at = base + 4096 - 3;
            std::ptr::copy_nonoverlapping([0x66, 0x41, 0x0F].as_ptr(), truncated_at as *mut u8, 3);
            ctx.Rip = truncated_at as u64;
            assert_eq!(decode_from_memory(&ctx), None);

            assert!(!flush_line(0));
            assert!(!flush_line(0x0001_0000_0000_0000));
            assert!(!flush_line((base + 4096) as u64));
            assert_eq!(bb_clflush_at((base + 4096) as *const u8), 1);

            assert!(VirtualProtect((base + 4096) as *const c_void, 4096, PAGE_READWRITE | PAGE_GUARD, &mut old) != 0);
            assert!(!flush_line((base + 4096) as u64));
            let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            assert!(VirtualQuery((base + 4096) as *const c_void, &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) != 0);
            assert!(mbi.Protect & PAGE_GUARD != 0);

            assert!(flush_line(base as u64));
            VirtualFree(base as *mut c_void, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn execute_real_clwb_preserves_registers_and_flags() {
        crate::amd::install();
        let before = CLWB.load(Relaxed);
        let mut buf = [0xA5u8; 256];
        let ptr = buf.as_mut_ptr();
        let expected_r8 = 0x1122_3344_5566_7788u64;
        let expected_r10 = 0x99AA_BBCC_DDEE_FF01u64;
        let expected_r11 = 0x0123_4567_89AB_CDEFu64;
        let expected_xmm = [0xDEAD_BEEF_CAFE_BABEu64, 0x0123_4567_89AB_CDEFu64];

        for flag_pattern in [0x0000u64, 0x08D5u64] {
            let mut out_r8: u64;
            let mut out_r9: u64;
            let mut out_r10: u64;
            let mut out_r11: u64;
            let mut out_flags: u64;
            let mut out_xmm = [0u64; 2];
            unsafe {
                std::arch::asm!(
                    "movdqu xmm5, [{xmm_in}]",
                    "pushfq",
                    "pop rax",
                    "and rax, ~0x8D5",
                    "or rax, {flags_in}",
                    "push rax",
                    "popfq",
                    ".byte 0x66, 0x41, 0x0f, 0xae, 0x31",
                    ".byte 0x66, 0x41, 0x0f, 0xae, 0x71, 0x40",
                    "pushfq",
                    "pop {flags_out}",
                    "movdqu [{xmm_out}], xmm5",
                    flags_in = in(reg) flag_pattern,
                    flags_out = out(reg) out_flags,
                    xmm_in = in(reg) expected_xmm.as_ptr(),
                    xmm_out = in(reg) out_xmm.as_mut_ptr(),
                    inout("r8") expected_r8 => out_r8,
                    inout("r9") ptr as u64 => out_r9,
                    inout("r10") expected_r10 => out_r10,
                    inout("r11") expected_r11 => out_r11,
                    out("rax") _,
                    out("xmm5") _,
                );
            }
            assert_eq!(out_flags & 0x8D5, flag_pattern);
            assert_eq!(out_r8, expected_r8);
            assert_eq!(out_r9, ptr as u64);
            assert_eq!(out_r10, expected_r10);
            assert_eq!(out_r11, expected_r11);
            assert_eq!(out_xmm, expected_xmm);
        }

        assert!(buf.iter().all(|&b| b == 0xA5));
        if !cpu_has_clwb() {
            assert!(CLWB.load(Relaxed) >= before + 2);
        }
    }

    #[test]
    fn clwb_patches_once_to_clflushopt() {
        if cpu_has_clwb() || !cpu_has_clflushopt() {
            return;
        }
        crate::amd::install();
        unsafe {
            let code = VirtualAlloc(std::ptr::null(), 4096, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!code.is_null());
            let bytes = [0x66u8, 0x0F, 0xAE, 0x31, 0xC3];
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), code, bytes.len());
            let mut data = [0x5Au8; 64];
            let f: unsafe extern "C" fn(*const u8) = std::mem::transmute(code);
            let before_faults = CLWB.load(Relaxed);
            f(data.as_ptr());
            let after_first = CLWB.load(Relaxed);
            assert_eq!(after_first, before_faults + 1);
            assert_eq!(code.add(3).read(), 0x39);
            for _ in 0..100 {
                f(data.as_ptr());
            }
            assert_eq!(CLWB.load(Relaxed), after_first);
            VirtualFree(code as *mut c_void, 0, MEM_RELEASE);
        }
    }
}
