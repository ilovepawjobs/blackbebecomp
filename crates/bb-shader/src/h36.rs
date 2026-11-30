
use super::Tx;
use crate::decode::{Format, Instr, Operand};
use std::cell::Cell;

thread_local! {
    static OFF: Cell<bool> = const { Cell::new(false) };
    static MBCNT: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn watch() -> Option<usize> {
    static ENV: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| std::env::var("BLACKBEBE_H36_WATCH").ok().and_then(|v| v.parse().ok()).filter(|n| *n < 128))
}

pub(super) fn mbcnt_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    MBCNT.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H36_MBCNT").as_deref() != Ok("0"))
}

#[cfg(test)]
pub(super) fn with_mbcnt<T>(f: impl FnOnce() -> T) -> T {
    MBCNT.with(|o| o.set(true));
    let r = f();
    MBCNT.with(|o| o.set(false));
    r
}

fn rule5_off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| std::env::var("BLACKBEBE_H36_RULE5_OFF").as_deref() == Ok("1"))
}

pub(super) fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H36_OFF").as_deref() == Ok("1"))
}

#[cfg(test)]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    OFF.with(|o| o.set(true));
    let r = f();
    OFF.with(|o| o.set(false));
    r
}

fn implicit(n: &str) -> bool {
    (n.starts_with("IMAGE_SAMPLE") || n.starts_with("IMAGE_GATHER4")) && !(n.contains("_LZ") || n.ends_with("_L") || n.contains("_L_") || n.contains("_D") || n.contains("_CD"))
}

pub(super) fn loads_copy(code: &[Instr]) -> bool {
    !off() && !code.iter().any(|i| matches!(i.format, Format::Mubuf | Format::Mtbuf | Format::Mimg) && (i.name.contains("STORE") || i.name.contains("ATOMIC")))
}

pub(super) fn load_address(i: &Instr) -> Vec<u32> {
    let (vaddr, offen, idxen) = (i.bits(39, 32), i.bits(12, 12), i.bits(13, 13));
    let mut v = Vec::new();
    if idxen == 1 {
        v.push(vaddr);
    }
    if offen == 1 {
        v.push(vaddr + idxen);
    }
    v
}

impl Tx {
    pub(super) fn h36_mesh_waterfall(&self, code: &[Instr], head: usize, latch: usize) -> bool {
        let differs = code[head..latch].iter().find(|i| i.name == "V_READFIRSTLANE_B32").is_some_and(|i| matches!(i.src(8, 0), Operand::Vgpr(n) if !self.uniform.get(n as usize).copied().unwrap_or(false)));
        !off() && differs && !self.wave32 && !code[head..=latch].iter().any(|i| i.format == Format::Mimg && (implicit(i.name) || i.name.starts_with("IMAGE_GATHER4")))
    }

    pub(super) fn h36_body(&mut self, on: bool) {
        self.ngg.waterfall = on;
    }

    pub(super) fn h36_scalar_mov(&self, i: &Instr) -> bool {
        i.name == "V_MOV_B32" && i.format == Format::Vop1 && !matches!(i.src(8, 0), Operand::Vgpr(_)) && !matches!(i.bits(8, 0), 233 | 234 | 249 | 250)
    }

    pub(super) fn h36_address_known(&self, n: u32) -> bool {
        match self.ngg.moved.get(&n) {
            Some(None) => true,
            Some(Some(e)) => self.masked && *e == self.ngg.epoch && self.ngg.valid(n, self.masked),
            None => false,
        }
    }

    pub(super) fn h36_copy_first(&self, i: &Instr, n: u32) -> bool {
        matches!(i.format, Format::Mubuf | Format::Mtbuf) && matches!(self.ngg.moved.get(&n), Some(Some(_)))
    }

    pub(super) fn h36_first_lane_here(&self) -> bool {
        !off() && !rule5_off() && !self.wave32 && !self.masked && self.depth == 0 && self.loops.is_empty() && self.h36_wave_level()
    }

    pub(super) fn h36_after(&mut self, body: &[Instr]) {
        for i in body {
            for d in self.vgpr_dests(i) {
                self.ngg.first.remove(&d);
                self.ngg.moved.remove(&d);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{translate_mesh, MeshInfo};

    fn info() -> MeshInfo {
        MeshInfo { group: 128, lds: 512, clip: 0, cull: 0, topology: 2 }
    }

    fn run(words: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        super::with_mbcnt(|| translate_mesh(&ins, &[], &info())).map_err(|e| e.0)?.hlsl_mesh_depth()
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h36_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ms_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn program(middle: &[u32]) -> Vec<u32> {
        let mut w = vec![
            0xB07C_1001,
            0xBF90_0009,
            0xBEFE_04C1,
            0x9392_FF03, 0x0004_0018,
            0x8F16_8612,
            0xD765_0000, 0x0000_2CC1,
            0xD766_0000, 0x0002_00C1,
        ];
        w.extend(middle);
        w.extend([
            0xBEFE_04C1,
            0xF800_08CF, 0x0302_0100,
            0xF800_0941, 0x0000_0004,
            0xBF81_0000,
        ]);
        w
    }

    fn waterfall(sample: [u32; 2]) -> Vec<u32> {
        let mut w = vec![
            0xBE8A_0311,
            0xBE8B_0380,
            0xF408_0905, 0xFA00_0410,
            0x7E14_0300,
            0x7E40_0280,
            0x7E42_0280,
            0xBEAC_0317,
            0xBEAD_0380,
            0xBEAE_047E,
            0xBEB0_047E,
            0xBF8C_3F70,
            0x7E1E_050A,
            0x7D24_140F,
            0x8F0F_850F,
            0xF40C_0E16, 0x1E00_0000,
            0xBF8C_C07F,
        ];
        w.extend(sample);
        w.extend([
            0xBEB0_3A30,
            0xBF85_FFF5,
            0xBEFE_042E,
        ]);
        program(&w)
    }

    #[test]
    fn a_mesh_waterfall_is_each_threads_own_index() {
        let lz = [0xF09C_0208, 0x012E_2020];
        let h = run(&waterfall(lz)).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("s15 = v10; // waterfall: this thread's own index"), "{h}");
        assert!(!h.contains("bb_l0_v32 = v32;") && !h.contains("for (;;)"), "{h}");
        compiles("waterfall", &h);
        let old = super::without(|| run(&waterfall(lz))).expect_err("refused without the rule");
        assert!(old.contains("V_READFIRSTLANE_B32 of a value that differs between the lanes"), "{old}");
    }

    #[test]
    fn a_mesh_waterfall_around_a_derivative_sample_is_refused() {
        let words = waterfall([0xF080_0208, 0x012E_2020]);
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        assert!(crate::decode::decode(&bytes).unwrap().iter().any(|i| i.name == "IMAGE_SAMPLE"));
        let e = run(&words).expect_err("refused");
        assert!(e.contains("V_READFIRSTLANE_B32 of a value that differs between the lanes"), "{e}");
    }

    #[test]
    fn a_lane_read_into_s25_keeps_the_copy_of_v25() {
        let w = program(&[
            0xBF8A_0000,
            0xBEFE_0481,
            0x7E32_0280,
            0xD8D8_0000, 0x1A00_0019,
            0xD8D8_0004, 0x1900_0019,
            0xBF8C_C17F,
            0x7E32_051A,
            0xBF8C_C07F,
            0x7E30_0519,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("s25 = bb_l0_v26;") && h.contains("s24 = bb_l0_v25;"), "{h}");
        compiles("counts", &h);
        let old = super::without(|| run(&w)).expect_err("refused without the rule");
        assert!(old.contains("V_READFIRSTLANE_B32 of a value that differs between the lanes"), "{old}");
    }

    fn load(mov: u32) -> Vec<u32> {
        program(&[
            0xBE91_0380,
            0xF408_0D08, 0xFA00_0680,
            0x7DA8_002A,
            mov,
            0xE004_2000, 0x800D_1002,
            0xBF8C_3F70,
            0x7E26_0510,
        ])
    }

    #[test]
    fn a_first_lane_read_of_a_word_loaded_at_a_scalar_address() {
        let h = run(&load(0x7E04_0210)).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("s19 = bb_l0_v16;") && h.contains("uint bb_q2 = bb_l0_v2;"), "{h}");
        compiles("load", &h);
        let old = super::without(|| run(&load(0x7E04_0210))).expect_err("refused without the rule");
        assert!(old.contains("V_READFIRSTLANE_B32 of a value that differs between the lanes"), "{old}");
    }

    #[test]
    fn a_word_loaded_at_an_address_that_differs_between_lanes_is_refused() {
        let e = run(&load(0x7E04_0300)).expect_err("refused");
        assert!(e.contains("V_READFIRSTLANE_B32 of a value that differs between the lanes"), "{e}");
    }
    #[test]
    fn a_first_lane_read_at_the_top_level_goes_through_group_memory() {
        let w = program(&[
            0x7E04_0300,
            0x7E26_0502,
            0x7E08_0213,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("if ((bb_gidx % 64u) == 0u) { bb_h36_x[bb_gidx / 64u] = v2; }") && h.contains("s19 = bb_h36_x[bb_gidx / 64u];"), "{h}");
        assert!(h.contains("groupshared uint bb_h36_x[2];"), "{h}");
        compiles("top", &h);
        let old = super::without(|| run(&w)).expect_err("refused without the rule");
        assert!(old.contains("V_READFIRSTLANE_B32 of a value that differs between the lanes"), "{old}");
    }
}
