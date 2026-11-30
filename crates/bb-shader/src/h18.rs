
use super::{Operand, Tx, S};

thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H18_OFF").as_deref() == Ok("1"))
}

#[cfg(test)]
fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

impl Tx {
    pub(super) fn h18_vcc_copy(&mut self, d: u32, src: Operand) -> bool {
        if !self.wave32 || off() || d >= 108 {
            return false;
        }
        let n = match src {
            Operand::VccLo => 106,
            Operand::VccHi => 107,
            _ => return false,
        };
        let S::Mask(id) = self.s[n] else { return false };
        self.sset(d, S::Mask(id));
        true
    }

    pub(super) fn h18_norm(&self, o: Operand) -> Operand {
        if o == Operand::VccHi && self.wave32 && !off() && matches!(self.s[107], S::Mask(_)) {
            Operand::Sgpr(107)
        } else {
            o
        }
    }
}

#[cfg(test)]
mod tests {
    use super::without;
    use crate::translate::{translate_exports_wave, Stage};

    fn decode(w: &[u32]) -> Vec<crate::decode::Instr> {
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        crate::decode::decode(&bytes).unwrap()
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h18_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}
{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn ps(w: &[u32]) -> Result<String, String> {
        translate_exports_wave(Stage::Pixel, &decode(w), &[], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(true)).map(|t| t.hlsl(0)).map_err(|e| e.0)
    }

    const SAVED: [u32; 9] = [
        0x7c025480,
        0xbee3036a,
        0x7c0802f2,
        0xbeea0363,
        0xd401002b, 0x00020080,
        0x872b2b6a,
        0xbf810000,
        0,
    ];

    #[test]
    fn a_mask_saved_from_vcc_lo_and_put_back() {
        let w = &SAVED[..8];
        let h = ps(w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("(lm0 && lm2)"), "{h}");
        compiles("saved", &h);
        let e = without(|| ps(w)).expect_err("translated without the rule");
        assert!(e.contains("VCC holds Unknown where a lane mask is read"), "{e}");
    }

    #[test]
    fn a_mask_in_vcc_hi() {
        let w = [
            0xd4010037, 0x00020080,
            0xd401006b, 0x0002291a,
            0x8737376b,
            0xbf810000,
        ];
        let h = ps(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("(lm1 && lm0)"), "{h}");
        compiles("vcc_hi", &h);
        let e = without(|| ps(&w)).expect_err("translated without the rule");
        assert!(e.contains("VccHi"), "{e}");
    }

    #[test]
    fn carry_masks_in_vcc_hi_can_be_read_and_copied() {
        for op in [783u32, 784, 793, 296, 297, 298] {
            let w = [
                0x7d8e0080,
                0xd4000000 | op << 16 | 107 << 8 | 4, 257 | 258 << 9 | 106 << 18,
                0xbe8a036b,
                0xd5010005, 128 | 129 << 9 | 107 << 18,
                0xd5010006, 128 | 129 << 9 | 10 << 18,
                0xbf810000,
            ];
            let h = ps(&w).unwrap_or_else(|e| panic!("op {op}: {e}"));
            assert!(h.contains("v5 = lm1 ? 1u : 0u;") && h.contains("v6 = lm1 ? 1u : 0u;"), "{h}");
            compiles(&format!("carry_hi_{op}"), &h);
            let e = translate_exports_wave(Stage::Pixel, &decode(&w), &[], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(false)).map(|_| ()).expect_err("translated wave64 carry destination");
            assert!(e.0.contains("special register 107"), "{}", e.0);
        }
    }

    #[test]
    fn carry_in_can_read_the_previous_vcc_hi_mask() {
        let w = [
            0x7d8e0080,
            0xd5286b04, 257 | 258 << 9 | 106 << 18,
            0xd5286b04, 257 | 258 << 9 | 107 << 18,
            0xbf810000,
        ];
        let h = ps(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("uint64_t((lm1 ? 1u : 0u))"), "{h}");
        compiles("carry_hi_input", &h);
        let e = without(|| ps(&w)).expect_err("translated unnormalized VCC_HI carry input");
        assert!(e.contains("VccHi"), "{e}");
    }

    #[test]
    fn carry_masks_in_vcc_hi_can_be_intersected() {
        let w = [
            0x7d8e0080,
            0xd5286b04, 257 | 258 << 9 | 106 << 18,
            0x876b6a6b,
            0xbe8a036b,
            0xd5010005, 128 | 129 << 9 | 107 << 18,
            0xd5010006, 128 | 129 << 9 | 10 << 18,
            0xbf810000,
        ];
        let h = ps(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("lm2 = (lm1 && lm0);") && h.contains("v5 = lm2 ? 1u : 0u;") && h.contains("v6 = lm2 ? 1u : 0u;"), "{h}");
        compiles("carry_hi_intersection", &h);
    }

    #[test]
    fn mask_operations_keep_vcc_hi_to_one_wave32_word() {
        use crate::translate::{new_tx, S};
        for (wave32, word) in [(true, 0x876b8014u32), (false, 0x876b8014), (true, 0x87eb8014)] {
            let mut tx = new_tx(Stage::Compute, vec![S::Unknown; 128], vec![true; 256], 4);
            tx.wave32 = wave32;
            let id = tx.new_mask(false);
            tx.set_mask(20, id);
            let result = tx.mask_op(&decode(&[word, 0xbf810000])[0]);
            if wave32 && word == 0x876b8014 {
                result.unwrap();
                assert!(matches!(tx.s[107], S::Mask(_)));
                assert_eq!(tx.s[108], S::Unknown);
            } else {
                assert!(result.unwrap_err().0.contains("special register 107"));
            }
        }
    }

    #[test]
    fn constant_vcc_hi_bits_can_supply_compute_carry_in() {
        use crate::translate::{new_tx, translate_compute_wave, S};
        let code = decode(&[0xbeeb03ff, 0xFC000000, 0xd5280a04, 128 | 257 << 9 | 107 << 18, 0xbf810000]);
        let h = translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], true, false).unwrap().hlsl(0);
        assert!(h.contains("4227858432u >> (bb_gidx % 32u)"), "{h}");
        assert!(translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], false, false).is_err());
        let mut tx = new_tx(Stage::Compute, vec![S::Unknown; 128], vec![true; 256], 4);
        tx.wave32 = true;
        tx.s[107] = S::Const(0xFC000000);
        tx.mask_expr(crate::decode::Operand::VccHi).unwrap();
        assert_eq!(tx.s[107], S::Const(0xFC000000));
        tx.s[107] = S::Value;
        assert!(tx.mask_expr(crate::decode::Operand::VccHi).is_err());
    }

    #[test]
    fn an_integer_in_vcc_hi_is_not_a_carry_mask() {
        let w = [0xbeeb0381, 0xd5010005, 128 | 129 << 9 | 107 << 18, 0xbf810000];
        let e = ps(&w).expect_err("translated integer VCC_HI as a lane mask");
        assert!(e.contains("VccHi"), "{e}");
    }

    #[test]
    fn carry_destinations_keep_other_special_registers_refused() {
        for destination in [108u32, 124, 125, 126, 127] {
            let w = [0xd70f0004 | destination << 8, 257 | 258 << 9, 0xbf810000];
            let e = ps(&w).expect_err("translated unsupported carry destination");
            assert!(e.contains(&format!("special register {destination}")), "{e}");
        }
    }

    #[test]
    fn wave64_copies_stay_refused() {
        let e = translate_exports_wave(Stage::Pixel, &decode(&SAVED[..8]), &[], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(false)).map(|_| ()).expect_err("translated");
        assert!(e.0.contains("holds Unknown"), "{}", e.0);
    }
}
