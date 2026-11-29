
use super::{err, Error, Stage, Translation, Tx};
use super::h4::Reg;
use crate::decode::{Format, Instr, Operand};
use std::cell::Cell;
use std::sync::OnceLock;

thread_local! {
    static D16_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
    static MODE: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn mode() -> bool {
    MODE.with(|m| m.get())
}

pub(super) fn retry(first: Result<Translation, Error>, again: impl FnOnce() -> Result<Translation, Error>) -> Result<Translation, Error> {
    let e = match first {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    let prev = MODE.with(|m| m.replace(true));
    let r = again();
    MODE.with(|m| m.set(prev));
    let at = |m: &str| m.strip_prefix("+0x").and_then(|r| usize::from_str_radix(r.split(|c: char| !c.is_ascii_hexdigit()).next().unwrap_or(""), 16).ok());
    match r {
        Ok(t) => Ok(t),
        Err(e2) => Err(if at(&e2.0) > at(&e.0) { e2 } else { e }),
    }
}

pub fn d16_sample_enabled() -> bool {
    static ENV: OnceLock<bool> = OnceLock::new();
    D16_OVERRIDE.with(|o| o.get()).unwrap_or_else(|| *ENV.get_or_init(|| std::env::var("BLACKBEBE_D16_SAMPLE").as_deref() == Ok("1")))
}

pub fn with_d16_sample<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let p = self.0;
            D16_OVERRIDE.with(|o| o.set(p));
        }
    }
    let _restore = Restore(D16_OVERRIDE.with(|o| o.replace(Some(on))));
    f()
}

const F32_RESULT: &[&str] = &[
    "V_ADD_F32", "V_SUB_F32", "V_SUBREV_F32", "V_MUL_F32", "V_MUL_LEGACY_F32", "V_FMA_F32", "V_MAD_F32", "V_MAC_F32", "V_FMAC_F32", "V_MAX_F32", "V_MIN_F32",
    "V_MED3_F32", "V_MAX3_F32", "V_MIN3_F32", "V_RCP_F32", "V_RSQ_F32", "V_SQRT_F32", "V_EXP_F32", "V_LOG_F32", "V_FRACT_F32", "V_FLOOR_F32", "V_CEIL_F32",
    "V_TRUNC_F32", "V_RNDNE_F32", "V_CVT_F32_F16", "V_CVT_F32_U32", "V_CVT_F32_I32", "V_CVT_F32_UBYTE0", "V_CVT_F32_UBYTE1", "V_CVT_F32_UBYTE2",
    "V_CVT_F32_UBYTE3", "V_LDEXP_F32",
];

impl Tx {
    pub(super) fn h6_step(&mut self, i: &Instr) -> Option<Result<(), Error>> {
        match i.name {
            "V_CVT_PK_U8_F32" => Some(self.cvt_pk_u8(i)),
            _ => None,
        }
    }

    fn cvt_pk_u8(&mut self, i: &Instr) -> Result<(), Error> {
        if i.format != Format::Vop3a {
            return err(format!("{} not in VOP3 form is not written yet", i.name));
        }
        if i.bits(10, 8) != 0 || i.bits(15, 15) != 0 || i.bits(63, 59) != 0 {
            return err(format!("{} with source or output modifiers is not written yet", i.name));
        }
        let (a, b, c, d) = self.vop_srcs(i);
        let Some(k) = self.here(i) else { return err(format!("{}: the instruction is not in the prepared code", i.name)) };
        let byte = match self.frange(k, a, 0) {
            Some((lo, hi)) if lo == hi && lo > -1.0 && hi < 256.0 => format!("{}u", lo.trunc() as u32 & 0xFF),
            Some((lo, hi)) if lo >= 0.0 && hi < 256.0 => {
                let x = self.f(a)?;
                format!("(uint({x}) & 0xFFu)")
            }
            r => return err(format!("{} of a value not proved within [0, 256) ({r:?}; the conversion is defined only there) is not written yet", i.name)),
        };
        let sel = self.u(b)?;
        let src = self.u(c)?;
        let t = format!("pk{}", i.at);
        self.line(format!("uint {t} = 8u * ({sel} & 3u);"));
        let v = self.vgpr(d);
        self.line(format!("{v} = ({src} & ~(0xFFu << {t})) | ({byte} << {t});"));
        Ok(())
    }

    fn frange(&self, k: usize, o: Operand, depth: u32) -> Option<(f32, f32)> {
        if depth > 6 {
            return None;
        }
        let fin = |f: f32| f.is_finite().then_some((f, f));
        match o {
            Operand::Float(f) => fin(f),
            Operand::Int(n) => fin(f32::from_bits(n as u32)),
            Operand::Literal(l) => fin(f32::from_bits(l)),
            Operand::Sgpr(n) => {
                let j = self.def_of_exact(k, Reg::S(n as u32))?;
                let c = self.code_at(j)?;
                match c.name {
                    "S_MOV_B32" if c.bits(22, 16) == n as u32 => match c.src(7, 0) {
                        s @ (Operand::Literal(_) | Operand::Int(_) | Operand::Float(_)) => self.frange(j, s, depth + 1),
                        _ => None,
                    },
                    _ => None,
                }
            }
            Operand::Vgpr(n) => {
                let j = self.def_of_exact(k, Reg::V(n as u32))?;
                let c = self.code_at(j)?;
                let dst = match c.format {
                    Format::Vop1 | Format::Vop2 => c.bits(24, 17),
                    Format::Vop3a | Format::Vop3b if c.op >= 256 => c.bits(7, 0),
                    _ => return None,
                };
                if dst != n as u32 || c.name.contains("64") {
                    return None;
                }
                if c.format == Format::Vop3a && c.op >= 256 && c.bits(15, 15) == 1 && F32_RESULT.contains(&c.name) {
                    return Some((0.0, 1.0));
                }
                let plain = match c.format {
                    Format::Vop1 | Format::Vop2 => !matches!(c.bits(8, 0), 233 | 234 | 249 | 250),
                    Format::Vop3a => c.op >= 256 && c.bits(10, 8) == 0 && c.bits(63, 59) == 0 && c.bits(15, 15) == 0,
                    _ => false,
                };
                if !plain {
                    return None;
                }
                let (a, b, _, _) = self.vop_srcs(&c);
                match c.name {
                    "V_MOV_B32" => self.frange(j, a, depth + 1),
                    "V_MUL_F32" => {
                        let (la, ha) = self.frange(j, a, depth + 1)?;
                        let (lb, hb) = self.frange(j, b, depth + 1)?;
                        if la < 0.0 || lb < 0.0 {
                            return None;
                        }
                        let hi = ha * hb;
                        hi.is_finite().then_some((0.0, hi))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn scc_wave_read(&mut self) -> bool {
        let Some(id) = self.scc_mask.filter(|_| self.h6) else { return false };
        if self.stage != Stage::Compute || self.mfacts[id as usize].known.is_some() || self.divergent_here() {
            return false;
        }
        let t: u32 = self.numthreads.iter().product();
        if self.wave32 {
            if t % 32 != 0 {
                return false;
            }
            self.wave_lanes = true;
            self.pair_line(format!("scc = WaveActiveAnyTrue(lm{id}) ? 1u : 0u;"));
        } else {
            if self.pair_lanes("SCC of a lane mask read as a value").is_err() {
                return false;
            }
            let r = self.pair_post(&format!("(WaveActiveAnyTrue(lm{id}) ? 1u : 0u)"), "0u");
            self.pair_line(format!("scc = (({r}.x | {r}.z) != 0u) ? 1u : 0u;"));
        }
        self.scc_bad = false;
        self.scc_mask = None;
        self.swrites.push(999);
        true
    }

    pub(super) fn d16_sample_pack(&mut self, out: &str, vdata: u32, dmask: u32) {
        let comps: Vec<char> = (0..4).filter(|c| dmask >> c & 1 == 1).map(|c| ['x', 'y', 'z', 'w'][c as usize]).collect();
        for (k, pair) in comps.chunks(2).enumerate() {
            let v = self.vgpr(vdata + k as u32);
            let lo = format!("(f32tof16({out}.{}) & 0xFFFFu)", pair[0]);
            match pair.get(1) {
                Some(c) => self.line(format!("{v} = {lo} | ((f32tof16({out}.{c}) & 0xFFFFu) << 16);")),
                None => self.line(format!("{v} = ({v} & 0xFFFF0000u) | {lo};")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate_compute, translate_compute_wave, translate_exports_wave, with_d16_sample, Stage};

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn dxc(h: &str, profile: &str, name: &str) {
        let dir = std::env::temp_dir().join(format!("bb_h6_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("t.hlsl");
        std::fs::write(&f, h).unwrap();
        let out = std::process::Command::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe").args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021"]).arg(&f).arg("-Fo").arg(dir.join("t.dxil")).output().unwrap();
        assert!(out.status.success(), "{}\n{h}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_dir_all(&dir);
    }

    const RSRC2: u32 = 0x10 << 1 | 1 << 7;

    #[test]
    fn cvt_pk_u8_of_a_clamped_value() {
        let code = |clamp: bool| {
            words(&[
                0x7E020D00,
                if clamp { 0xD5038001 } else { 0xD5030001 }, 0x00010101,
                0x100202FF, 0x437F0000,
                0xD55E0002, 0x02010101,
                0xD55E0002, 0x040906FF, 0x42FE0000,
                0xBF810000,
            ])
        };
        let ins = crate::decode::decode(&code(true)).unwrap();
        let h = translate_compute(&ins, RSRC2, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("(uint(asfloat(v1)) & 0xFFu) << pk20") && h.contains("(127u << pk28)"), "{h}");
        dxc(&h, "cs_6_6", "pk");
        let ins = crate::decode::decode(&code(false)).unwrap();
        let e = translate_compute(&ins, RSRC2, [64, 1, 1]).err().expect("refused").0;
        assert!(e.contains("not proved within [0, 256)"), "{e}");
    }

    #[test]
    fn scc_of_a_mask_read_as_a_value() {
        let w32 = words(&[
            0x7D840080,
            0x87027E6A,
            0x85038081,
            0x7E020203,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&w32).unwrap();
        let h = translate_compute_wave(&ins, RSRC2, [32, 1, 1], true, false).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("scc = WaveActiveAnyTrue(lm") && h.contains("[WaveSize(32)]"), "{h}");
        dxc(&h, "cs_6_6", "scc32");
        assert!(translate_compute_wave(&ins, RSRC2, [48, 1, 1], true, false).is_err());
        let w64 = words(&[
            0x7D840080,
            0x87827E6A,
            0x85048081,
            0x7E020204,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&w64).unwrap();
        for n in [64, 128] {
            let h = translate_compute_wave(&ins, RSRC2, [n, 1, 1], false, false).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
            assert!(h.contains("bb_x2(") && h.contains(".x | xw"), "{h}");
            dxc(&h, "cs_6_6", &format!("scc64_{n}"));
        }
        let e = translate_exports_wave(Stage::Pixel, &ins, &[], None, Some(false)).err().expect("refused").0;
        assert!(e.contains("SCC of a lane mask"), "{e}");
    }

    #[test]
    fn d16_sample_behind_the_switch() {
        let code = words(&[
            0xBE850380,
            0xF40C0202, 0xFA000000,
            0xF4080402, 0xFA000020,
            0xF09C0F08, 0x80820400,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&code).unwrap();
        let e = with_d16_sample(false, || translate_compute(&ins, RSRC2, [64, 1, 1])).err().expect("refused").0;
        assert!(e.contains("with D16, TFE or LWE is not written yet"), "{e}");
        let h = with_d16_sample(true, || translate_compute(&ins, RSRC2, [64, 1, 1])).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("v4 = (f32tof16(c20.x) & 0xFFFFu) | ((f32tof16(c20.y) & 0xFFFFu) << 16);") && h.contains("v5 = (f32tof16(c20.z) & 0xFFFFu) | ((f32tof16(c20.w) & 0xFFFFu) << 16);"), "{h}");
        dxc(&h, "cs_6_6", "d16s");
    }

    #[test]
    fn sdwa_cvt_f32_f16_clamp() {
        let code = words(&[
            0x7E020300,
            0x7E0216F9, 0x00052601,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&code).unwrap();
        let h = translate_compute(&ins, RSRC2, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("((v1 >> 16u) & 0xffffu)") && h.contains("asuint(saturate(asfloat(sd4)))"), "{h}");
        dxc(&h, "cs_6_6", "sdwa");
    }
}
