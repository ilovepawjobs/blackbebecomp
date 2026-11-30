
use super::{Operand, Tx};

fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H63_OFF").as_deref() == Ok("1"))
}

thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

pub(super) struct Pre64(Option<super::h54::Pre>, Option<super::h54::Pre>);

impl Tx {
    pub(super) fn h63_spare(&self, d: u32) -> bool {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        !off() && !*ENV.get_or_init(|| std::env::var("BLACKBEBE_H63_R2_OFF").as_deref() == Ok("1")) && self.h45_vcc(d)
    }

    pub(super) fn h63_mask_slot(&self) -> bool {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        !off() && self.wave32 && self.stage == super::Stage::Pixel && !*ENV.get_or_init(|| std::env::var("BLACKBEBE_H63_R3_OFF").as_deref() == Ok("1"))
    }

    pub(super) fn h63_spare_src(&self, o: Operand) -> Operand {
        match o {
            Operand::VccLo if self.h63_spare(106) => Operand::Sgpr(106),
            Operand::VccHi if self.h63_spare(107) => Operand::Sgpr(107),
            o => o,
        }
    }

    pub(super) fn h63_before_mov64(&self, d: u32, src: Operand) -> Option<Pre64> {
        let Operand::Sgpr(y) = src else { return None };
        let y = y as u32;
        if off() || d + 1 >= 106 || y + 1 >= 106 || (y != d && y + 1 >= d && y <= d + 1) {
            return None;
        }
        Some(Pre64(self.h54_before_mov(d, Operand::Sgpr(y as u8)), self.h54_before_mov(d + 1, Operand::Sgpr(y as u8 + 1))))
    }

    pub(super) fn h63_after_mov64(&mut self, d: u32, pre: Option<Pre64>) {
        let Some(Pre64(lo, hi)) = pre else { return };
        self.h54_after_mov(d, lo);
        self.h54_after_mov(d + 1, hi);
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate_exports_wave, Stage};

    fn ps(w: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        translate_exports_wave(Stage::Pixel, &ins, &[(11, 0)], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(true)).map(|t| t.hlsl(2)).map_err(|e| e.0)
    }

    fn corpus_ps(n: &str) -> Option<Result<String, String>> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/corpus");
        let dir = if dir.exists() { dir } else { std::path::PathBuf::from("runs/corpus") };
        let (Ok(code), Ok(packet), Ok(meta)) = (std::fs::read(dir.join(format!("{n}_ps_isa.bin"))), std::fs::read(dir.join(format!("{n}_sg_packet.bin"))), std::fs::read(dir.join(format!("{n}_ps_isameta.bin")))) else { return None };
        let packet: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let e = crate::translate::packet_exports(&packet);
        let ins = crate::decode::decode(&code).unwrap();
        Some(crate::translate::with_code(&code, || translate_exports_wave(Stage::Pixel, &ins, &crate::translate::user_layout(&meta), e, crate::translate::packet_ps_wave32(&packet))).map(|t| t.hlsl(8)).map_err(|e| e.0))
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h63_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}
{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    const PRE: [u32; 8] = [
        0xC8640700, 0xC8650701, 0x7E320F19,
        0xBEAB0385,
        0xBF01802B,
        0xBEE003FD,
        0xBE8D037E,
        0x7D2A3280,
    ];
    const SAVE64: u32 = 0xBEC60460;
    const USE: [u32; 2] = [
        0xBEE003FD,
        0x7E3A0260,
    ];
    const RESTORE: u32 = 0xBEE00346;
    const END: [u32; 9] = [
        0xBEFE030D,
        0x8760FF60, 0x000001FF,
        0x7E000260,
        0x7E02031D,
        0xF800180F, 0x03020100,
        0xBF810000,
        0xBF800000,
    ];

    fn shader(body: &[u32]) -> Vec<u32> {
        let mut w = PRE.to_vec();
        w.push(0xBF880000 | body.len() as u32);
        w.extend(body);
        w.extend(END);
        w
    }

    #[test]
    fn a_register_saved_with_a_64_bit_copy_and_put_back() {
        let w = shader(&[SAVE64, USE[0], USE[1], RESTORE]);
        let h = ps(&w).unwrap();
        assert!(h.contains("s70 = s96;") && h.contains("s96 = s70;"), "{h}");
        compiles("mov64", &h);
        let e = super::without(|| ps(&w)).unwrap_err();
        assert!(e.contains("s96 holds Diverged"), "{e}");
        let mut w = shader(&[SAVE64, 0xBEE103FD , 0x7E3A0261 , 0xBEE10347 ]);
        w.insert(6, 0xBEE103FD);
        let at = w.iter().position(|x| *x == 0x7E000260).unwrap();
        w[at] = 0x7E000261;
        let h = ps(&w).unwrap();
        compiles("mov64hi", &h);
        assert!(super::without(|| ps(&w)).unwrap_err().contains("s97 holds Diverged"));
    }

    #[test]
    fn copies_that_are_not_restores_stay_refused() {
        let e = ps(&shader(&[0xBEC60462, USE[0], USE[1], RESTORE])).unwrap_err();
        assert!(e.contains("s96 holds Diverged"), "{e}");
        let e = ps(&shader(&[0xBEC604C1, USE[0], USE[1], RESTORE])).unwrap_err();
        assert!(e.contains("s96 holds Diverged"), "{e}");
        let e = ps(&shader(&[SAVE64, USE[0], USE[1], 0xBEE00347 ])).unwrap_err();
        assert!(e.contains("s96 holds"), "{e}");
        let e = ps(&shader(&[SAVE64, USE[0], 0xBEC60480 , USE[1], RESTORE])).unwrap_err();
        assert!(e.contains("s96 holds Diverged"), "{e}");
    }

    fn vcc_shader(body: &[u32]) -> Vec<u32> {
        let mut w = vec![
            0xC8640700, 0xC8650701, 0x7E320F19,
            0xBEAB0385,
            0xBF01802B,
            0xBEEB03FD,
            0xBE8D037E,
            0x7D2A3280,
        ];
        w.push(0xBF880000 | body.len() as u32);
        w.extend(body);
        w.extend([
            0xBEFE030D,
            0xBF01806B,
            0x854A80C1,
            0x7E00024A,
            0x7E02031D,
            0xF800180F, 0x03020100,
            0xBF810000,
            0xBF800000,
        ]);
        w
    }

    const BODY_S33: [u32; 7] = [
        0xBF01806B,
        0xBF840002,
        0xBEA103FD,
        0xBF820001,
        0xBEA103FD,
        0xBEEB0321,
        0x7E3A026B,
    ];

    #[test]
    fn a_zero_or_one_in_vcc_hi_put_back_through_scc() {
        let w = vcc_shader(&BODY_S33);
        let h = ps(&w).unwrap();
        assert!(h.contains("s107 = s33;"), "{h}");
        compiles("vcc_s33", &h);
        let e = super::without(|| ps(&w)).unwrap_err();
        assert!(e.contains("s107 holds"), "{e}");
        let w = vcc_shader(&[0xBF01806B, 0xBF840002, 0xBEEB03FD, 0xBF820001, 0xBEEB03FD, 0x7E3A026B]);
        let h = ps(&w).unwrap();
        compiles("vcc_self", &h);
        assert!(super::without(|| ps(&w)).unwrap_err().contains("s107 holds"));
    }

    #[test]
    fn vcc_hi_facts_that_do_not_hold_stay_refused() {
        let mut b = BODY_S33;
        b[0] = 0xBF00806B;
        let e = ps(&vcc_shader(&b)).unwrap_err();
        assert!(e.contains("s107 holds"), "{e}");
        let mut w = vcc_shader(&BODY_S33);
        w.insert(6, 0x806B856B);
        let e = ps(&w).unwrap_err();
        assert!(e.contains("s107 holds"), "{e}");
        let mut b = BODY_S33;
        b[5] = 0xBEEB0322;
        let e = ps(&vcc_shader(&b)).unwrap_err();
        assert!(e.contains("s107 holds") || e.contains("s34 holds"), "{e}");
        let mut b = BODY_S33.to_vec();
        b.insert(6, 0xD482006B);
        b.insert(7, 0x00023281);
        let e = ps(&vcc_shader(&b)).unwrap_err();
        assert!(e.contains("s107") || e.contains("VccHi"), "{e}");
    }

    fn spill(between: &[u32]) -> Vec<u32> {
        let mut w = vec![
            0xC8640700, 0xC8650701, 0x7E320F19,
            0xD401000E, 0x00023280,
            0xD761007F, 0x0001000E,
            0xBE8E0380,
        ];
        w.extend(between);
        w.extend([
            0xD760000E, 0x0001017F,
            0xD5010000, 0x0039E480,
            0x7E020280, 0x7E040280, 0x7E060280,
            0xF800180F, 0x03020100,
            0xBF810000,
            0xBF800000,
        ]);
        w
    }

    #[test]
    fn a_lane_mask_spilled_and_read_back_in_wave32_pixel_code() {
        let w = spill(&[]);
        let h = ps(&w).unwrap();
        compiles("spill", &h);
        let e = super::without(|| ps(&w)).unwrap_err();
        assert!(e.contains("keeps apart"), "{e}");
        let e = ps(&spill(&[0x7EFE0280])).unwrap_err();
        assert!(e.contains("V_READLANE_B32"), "{e}");
        let e = ps(&spill(&[0xBEAB0385, 0xD761007F, 0x0001002B])).unwrap_err();
        assert!(e.contains("s14") || e.contains("Sgpr(14)") || e.contains("Const"), "{e}");
    }

    #[test]
    fn pipeline_026322_past_the_outer_loop_head() {
        let Some(r) = corpus_ps("026322") else { return };
        if let Err(e) = r {
            assert!(!e.contains("+0x33d4"), "{e}");
        }
        let e = super::without(|| corpus_ps("026322")).unwrap().unwrap_err();
        assert!(e.contains("+0x33d4") && e.contains("s68 holds Unknown"), "{e}");
    }
}
