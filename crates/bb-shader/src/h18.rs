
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
    fn wave64_copies_stay_refused() {
        let e = translate_exports_wave(Stage::Pixel, &decode(&SAVED[..8]), &[], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(false)).map(|_| ()).expect_err("translated");
        assert!(e.0.contains("holds Unknown"), "{}", e.0);
    }
}
