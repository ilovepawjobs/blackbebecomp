
use super::{Stage, Tx};
use crate::decode::Instr;

fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| std::env::var("BLACKBEBE_H15_OFF").as_deref() == Ok("1"))
}

fn scc64() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| std::env::var("BLACKBEBE_H15_SCC64").as_deref() == Ok("1"))
}

impl Tx {
    pub(super) fn h15_wqm_here(&self, i: &Instr) -> bool {
        if self.stage != Stage::Pixel {
            return false;
        }
        match i.name {
            "S_WQM_B64" => true,
            "S_WQM_B32" => self.wave32 && !off(),
            _ => false,
        }
    }

    pub(super) fn h15_wqm_scc(&mut self, i: &Instr, made: Option<u32>) {
        if i.name != "S_WQM_B32" && !scc64() {
            return;
        }
        let Some(id) = made else { return };
        if self.masks[id as usize] && self.mfacts[id as usize].known.is_none() {
            self.line(format!("scc = lm{id} ? 1u : 0u;"));
            self.scc_mask = Some(id);
        } else {
            self.scc_of_mask(id);
        }
    }
}

#[cfg(test)]
mod tests {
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
        let file = std::env::temp_dir().join(format!("bb_h15_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    const TITLE: [u32; 9] = [
        0xbe8a037e,
        0xbefe097e,
        0x7c0802f2,
        0x8a0a6a0a,
        0xbefe090a,
        0xbf880001,
        0x7e0202f2,
        0xbefe030a,
        0xbf810000,
    ];

    #[test]
    fn wqm_b32_of_the_live_mask_in_a_wave32_pixel_shader() {
        let ins = decode(&TITLE);
        let h = translate_exports_wave(Stage::Pixel, &ins, &[], None, Some(true)).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("= bb_quad_any(lm"), "{h}");
        assert!(h.contains("QuadReadAcrossDiagonal"), "{h}");
        compiles("title", &h);
    }

    #[test]
    fn wqm_b32_stays_refused_outside_pixel_shaders() {
        let ins = decode(&[
            0x7c0802f2,
            0xbe8a096a,
            0xbf810000,
        ]);
        for stage in [Stage::Compute, Stage::Mesh] {
            let e = match translate_exports_wave(stage, &ins, &[], None, Some(true)) {
                Err(e) => e.0,
                Ok(_) => panic!("{stage:?} translated"),
            };
            assert!(e.contains("S_WQM_B32"), "{stage:?}: {e}");
        }
    }

    #[test]
    fn kit_discard_gets_past_wqm_b32() {
        let ins = decode(&[
            0xBE8E037E,
            0xBEFE097E,
            0xBE80037E,
            0x7C280480,
            0x8A0E7E0E,
            0xBE81090E,
            0x877E0100,
            0x7E0202F2,
            0x877E0E7E,
            0xBF810000,
        ]);
        match translate_exports_wave(Stage::Pixel, &ins, &[], None, Some(true)) {
            Ok(t) => {
                let h = t.hlsl(0);
                assert!(h.contains("= bb_quad_any(lm"), "{h}");
                compiles("kit_discard", &h);
            }
            Err(e) => assert!(!e.0.contains("S_WQM_B32"), "{}", e.0),
        }
    }
}
