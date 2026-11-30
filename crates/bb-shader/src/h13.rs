
use super::{err, Error, Tx};
use crate::decode::{Format, Instr, Operand};

pub(super) fn d16_sample_default() -> bool {
    std::env::var("BLACKBEBE_D16_SAMPLE").as_deref() != Ok("0")
}

impl Tx {
    pub(super) fn h13_step(&mut self, i: &Instr) -> Option<Result<(), Error>> {
        match i.name {
            "V_ADD_NC_U16" if i.format == Format::Vop3a => Some(self.add_u16(i)),
            "V_RSQ_F16" | "V_SQRT_F16" if i.format == Format::Vop1 => Some(self.root16(i)),
            "V_CVT_PK_U16_U32" | "V_CVT_PK_I16_I32" if i.format == Format::Vop3a => Some(self.cvt_pk16(i)),
            "V_FMA_F16" if i.format == Format::Vop3a && i.bits(14, 11) != 0 && i.bits(60, 59) == 0 => Some(self.fma16_sel(i)),
            "V_MED3_F16" if i.format == Format::Vop3a => Some(self.med3_f16(i)),
            "V_PK_FMA_F16" if [i.src(40, 32), i.src(49, 41), i.src(58, 50)].iter().any(|o| pk_const(*o)) => Some(self.pk_fma16_const(i)),
            _ => None,
        }
    }

    fn add_u16(&mut self, i: &Instr) -> Result<(), Error> {
        if i.bits(10, 8) != 0 || i.bits(13, 13) != 0 || i.bits(63, 59) != 0 {
            return err("V_ADD_NC_U16 with input or output modifiers is not written yet".into());
        }
        let (a, b, _, d) = self.vop_srcs(i);
        let mut operands = Vec::new();
        for (k, operand) in [a, b].into_iter().enumerate() {
            if matches!(operand, Operand::Float(_)) {
                return err("V_ADD_NC_U16 with a floating inline constant is not written yet".into());
            }
            let shift = 16 * i.bits(11 + k as u32, 11 + k as u32);
            if shift != 0 && matches!(operand, Operand::Int(n) if n != 0) {
                return err("V_ADD_NC_U16 with a high-half inline integer is not written yet".into());
            }
            let x = self.u(operand)?;
            operands.push(format!("(({x} >> {shift}) & 0xFFFFu)"));
        }
        let sum = format!("({} + {})", operands[0], operands[1]);
        let value = if i.bits(15, 15) == 1 { format!("min({sum}, 0xFFFFu)") } else { format!("({sum} & 0xFFFFu)") };
        let v = self.vgpr(d);
        if i.bits(14, 14) == 1 {
            self.line(format!("{v} = ({v} & 0x0000FFFFu) | ({value} << 16);"));
        } else {
            self.line(format!("{v} = {value};"));
        }
        Ok(())
    }

    fn root16(&mut self, i: &Instr) -> Result<(), Error> {
        let (a, _, _, d) = self.vop_srcs(i);
        let x = self.h16(a)?;
        let e = if i.name == "V_RSQ_F16" { format!("(1.0f / sqrt({x}))") } else { format!("sqrt({x})") };
        let h = self.to_f16(&e)?;
        let v = self.vgpr(d);
        self.line(format!("{v} = ({v} & 0xFFFF0000u) | {h};"));
        Ok(())
    }

    fn cvt_pk16(&mut self, i: &Instr) -> Result<(), Error> {
        if i.bits(15, 8) != 0 || i.bits(63, 59) != 0 {
            return err(format!("{} with modifiers is not written yet", i.name));
        }
        let (a, b, _, d) = self.vop_srcs(i);
        let (x, y) = (self.u(a)?, self.u(b)?);
        let v = self.vgpr(d);
        if i.name == "V_CVT_PK_U16_U32" {
            self.line(format!("{v} = (min({y}, 0xFFFFu) << 16) | min({x}, 0xFFFFu);"));
        } else {
            self.line(format!("{v} = (uint(clamp(int({y}), -32768, 32767)) << 16) | (uint(clamp(int({x}), -32768, 32767)) & 0xFFFFu);"));
        }
        Ok(())
    }

    fn half_of(&mut self, o: Operand, high: bool) -> Result<String, Error> {
        let u = match o {
            Operand::Float(f) => format!("{}u", super::f16_inline(f)),
            o => self.u(o)?,
        };
        Ok(if high { format!("f16tof32({u} >> 16)") } else { format!("f16tof32({u} & 0xFFFFu)") })
    }

    fn fma16_sel(&mut self, i: &Instr) -> Result<(), Error> {
        let (a, b, c, d) = self.vop_srcs(i);
        let mut s = Vec::new();
        for (k, o) in [a, b, c].into_iter().enumerate() {
            let k = k as u32;
            if !matches!(o, Operand::Vgpr(_) | Operand::Sgpr(_) | Operand::Int(0)) {
                return err(format!("{} with OP_SEL and operand {o:?} is not written yet", i.name));
            }
            let mut e = self.half_of(o, i.bits(11 + k, 11 + k) == 1)?;
            if i.bits(8 + k, 8 + k) == 1 {
                e = format!("abs({e})");
            }
            if i.bits(61 + k, 61 + k) == 1 {
                e = format!("(-{e})");
            }
            s.push(e);
        }
        let mut e = format!("bb_fma16({}, {}, {})", s[0], s[1], s[2]);
        if i.bits(15, 15) == 1 {
            e = format!("saturate({e})");
        }
        let h = self.to_f16(&e)?;
        let v = self.vgpr(d);
        if i.bits(14, 14) == 1 {
            self.line(format!("{v} = ({v} & 0x0000FFFFu) | ({h} << 16);"));
        } else {
            self.line(format!("{v} = ({v} & 0xFFFF0000u) | {h};"));
        }
        Ok(())
    }

    fn med3_f16(&mut self, i: &Instr) -> Result<(), Error> {
        if i.bits(14, 14) != 0 || i.bits(60, 59) != 0 {
            return err("V_MED3_F16 with OP_SEL[3] or an output modifier is not written yet".into());
        }
        let (a, b, c, d) = self.vop_srcs(i);
        let mut s = Vec::new();
        for (k, o) in [a, b, c].into_iter().enumerate() {
            let k = k as u32;
            let high = i.bits(11 + k, 11 + k) == 1;
            let mut e = match o {
                Operand::Vgpr(_) | Operand::Sgpr(_) => self.half_of(o, high)?,
                _ if !high => self.h16(o)?,
                _ => return err(format!("V_MED3_F16 with OP_SEL and operand {o:?} is not written yet")),
            };
            if i.bits(8 + k, 8 + k) == 1 {
                e = format!("abs({e})");
            }
            if i.bits(61 + k, 61 + k) == 1 {
                e = format!("(-{e})");
            }
            s.push(e);
        }
        let m = format!("md{}", i.at);
        self.line(format!("float3 {m} = float3({}, {}, {});", s[0], s[1], s[2]));
        self.line(format!("float {m}x = max(max({m}.x, {m}.y), {m}.z);"));
        let mut e = format!("(any(isnan({m})) ? min(min({m}.x, {m}.y), {m}.z) : ({m}x == {m}.x ? max({m}.y, {m}.z) : ({m}x == {m}.y ? max({m}.x, {m}.z) : max({m}.x, {m}.y))))");
        if i.bits(15, 15) == 1 {
            e = format!("saturate({e})");
        }
        let h = self.to_f16(&e)?;
        let v = self.vgpr(d);
        self.line(format!("{v} = ({v} & 0xFFFF0000u) | {h};"));
        Ok(())
    }

    fn pk_fma16_const(&mut self, i: &Instr) -> Result<(), Error> {
        let srcs = [i.src(40, 32), i.src(49, 41), i.src(58, 50)];
        for o in srcs {
            if !matches!(o, Operand::Vgpr(_) | Operand::Sgpr(_)) && !pk_const(o) {
                return err(format!("V_PK_FMA_F16 with operand {o:?} is not written yet"));
            }
        }
        let d = i.bits(7, 0);
        let (opsel, hi) = (i.bits(13, 11), [i.bits(59, 59), i.bits(60, 60), i.bits(14, 14)]);
        let (neg_lo, neg_hi) = (i.bits(63, 61), i.bits(10, 8));
        let mut halves = Vec::new();
        for which in 0..2u32 {
            let mut s = Vec::new();
            for (k, o) in srcs.into_iter().enumerate() {
                let high = if which == 0 { opsel >> k & 1 == 1 } else { hi[k] == 1 };
                let mut e = self.half_of(o, high)?;
                if (if which == 0 { neg_lo } else { neg_hi }) >> k & 1 == 1 {
                    e = format!("(-{e})");
                }
                s.push(e);
            }
            let mut r = format!("bb_fma16({}, {}, {})", s[0], s[1], s[2]);
            if i.bits(15, 15) == 1 {
                r = format!("saturate({r})");
            }
            halves.push(self.to_f16(&r)?);
        }
        let v = self.vgpr(d);
        self.line(format!("{v} = {} | ({} << 16);", halves[0], halves[1]));
        Ok(())
    }
}

pub(super) fn pk_const(o: Operand) -> bool {
    matches!(o, Operand::Float(_) | Operand::Int(0) | Operand::Literal(_))
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate_compute, with_d16_sample, Resource};

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn dxc(h: &str, profile: &str, name: &str) {
        let dir = std::env::temp_dir().join(format!("bb_h13_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("t.hlsl");
        std::fs::write(&f, h).unwrap();
        let out = std::process::Command::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe").args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021"]).arg(&f).arg("-Fo").arg(dir.join("t.dxil")).output().unwrap();
        assert!(out.status.success(), "{}\n{h}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_dir_all(&dir);
    }

    const RSRC2: u32 = 0x10 << 1 | 1 << 7;

    fn cs(code: &[u32]) -> String {
        let ins = crate::decode::decode(&words(code)).unwrap();
        translate_compute(&ins, RSRC2, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0)
    }

    #[test]
    fn rsq_and_sqrt_f16() {
        let h = cs(&[0x7E04AD00, 0x7E06AB00, 0x7E04AAF9, 0x00051500, 0xBF810000]);
        assert!(h.contains("v2 = (v2 & 0xFFFF0000u) | (f32tof16((1.0f / sqrt(f16tof32(v0 & 0xFFFFu)))) & 0xFFFFu);"), "{h}");
        assert!(h.contains("v3 = (v3 & 0xFFFF0000u) | (f32tof16(sqrt(f16tof32(v0 & 0xFFFFu))) & 0xFFFFu);"), "{h}");
        assert!(h.contains("sqrt(f16tof32(sa8 & 0xFFFFu))"), "{h}");
        dxc(&h, "cs_6_6", "roots");
    }

    #[test]
    fn cvt_pk_u16_u32_saturates() {
        let h = cs(&[0xD76A0009, 0x00010109, 0xD76B0001, 0x00020B04, 0xBF810000]);
        assert!(h.contains("v9 = (min(0u, 0xFFFFu) << 16) | min(v9, 0xFFFFu);"), "{h}");
        assert!(h.contains("v1 = (uint(clamp(int(v5), -32768, 32767)) << 16) | (uint(clamp(int(v4), -32768, 32767)) & 0xFFFFu);"), "{h}");
        dxc(&h, "cs_6_6", "pk16");
    }

    #[test]
    fn fma_f16_with_op_sel() {
        let h = cs(&[0xD74B0816, 0x045A3F21, 0xD74B7816, 0x045A3F21, 0xBF810000]);
        assert!(h.contains("v22 = (v22 & 0xFFFF0000u) | (f32tof16(bb_fma16(f16tof32(v33 >> 16), f16tof32(v31 & 0xFFFFu), f16tof32(v22 & 0xFFFFu))) & 0xFFFFu);"), "{h}");
        assert!(h.contains("v22 = (v22 & 0x0000FFFFu) | ((f32tof16(bb_fma16(f16tof32(v33 >> 16), f16tof32(v31 >> 16), f16tof32(v22 >> 16))) & 0xFFFFu) << 16);"), "{h}");
        dxc(&h, "cs_6_6", "fmasel");
        let ins = crate::decode::decode(&words(&[0xD74B0816, 0x0C5A3F21, 0xBF810000])).unwrap();
        let e = translate_compute(&ins, RSRC2, [64, 1, 1]).err().expect("refused").0;
        assert!(e.contains("with OP_SEL or an output modifier"), "{e}");
    }

    #[test]
    fn med3_f16_and_fma_with_zero() {
        let h = cs(&[0xD7570001, 0x03C9E700, 0xD7570800, 0x03C9E700, 0xD74B2808, 0x049D0127, 0xBF810000]);
        assert!(h.contains("float3 md0 = float3(f16tof32(v0 & 0xFFFFu), -1.0f, 1.0f);"), "{h}");
        assert!(h.contains("(any(isnan(md0)) ? min(min(md0.x, md0.y), md0.z) : (md0x == md0.x ? max(md0.y, md0.z) : (md0x == md0.y ? max(md0.x, md0.z) : max(md0.x, md0.y))))"), "{h}");
        assert!(h.contains("float3 md8 = float3(f16tof32(v0 >> 16), -1.0f, 1.0f);"), "{h}");
        assert!(h.contains("bb_fma16(f16tof32(v39 >> 16), f16tof32(0u & 0xFFFFu), f16tof32(v39 >> 16))"), "{h}");
        dxc(&h, "cs_6_6", "med3");
    }

    #[test]
    fn packed_f16_with_constants() {
        let h = cs(&[0xCC0E0000, 0x0BCDE900, 0xBF810000]);
        assert!(h.contains("v0 = (f32tof16(bb_fma16(f16tof32(v0 & 0xFFFFu), f16tof32(16384u & 0xFFFFu), f16tof32(48128u & 0xFFFFu))) & 0xFFFFu) | ((f32tof16(bb_fma16(f16tof32(v0 >> 16), f16tof32(16384u & 0xFFFFu), f16tof32(48128u & 0xFFFFu))) & 0xFFFFu) << 16);"), "{h}");
        dxc(&h, "cs_6_6", "pkfmac");
        let h = cs(&[0xBE8003F0, 0xCC0E0000, 0x100200FF, 0x00004200, 0xCC110000, 0x100200FF, 0x00007BFF, 0xBF810000]);
        assert!(h.contains("bb_fma16(f16tof32(16896u & 0xFFFFu), f16tof32(v0 & 0xFFFFu),") && h.contains("bb_fma16(f16tof32(16896u & 0xFFFFu), f16tof32(v0 >> 16),"), "{h}");
        assert!(h.contains("min(f16tof32(31743u & 0xFFFFu), f16tof32(v0 & 0xFFFFu))") && h.contains("min(f16tof32(31743u & 0xFFFFu), f16tof32(v0 >> 16))"), "{h}");
        dxc(&h, "cs_6_6", "pklit");
    }

    #[test]
    fn d16_sample_is_on_and_flags_the_texture() {
        let code = words(&[
            0xBE850380,
            0xF40C0202, 0xFA000000,
            0xF4080402, 0xFA000020,
            0xF09C0F08, 0x80820400,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&code).unwrap();
        let t = with_d16_sample(true, || translate_compute(&ins, RSRC2, [64, 1, 1])).unwrap_or_else(|e| panic!("{}", e.0));
        assert!(t.resources.iter().any(|r| matches!(r, Resource::TableTexture { d16: true, .. })), "{:?}", t.resources);
        let h = t.hlsl(0);
        assert!(h.contains("v4 = (f32tof16(c20.x) & 0xFFFFu) | ((f32tof16(c20.y) & 0xFFFFu) << 16);"), "{h}");
        dxc(&h, "cs_6_6", "d16on");
        assert!(super::d16_sample_default() || std::env::var("BLACKBEBE_D16_SAMPLE").as_deref() == Ok("0"));
    }

    #[test]
    fn unsigned_short_add_handles_literals_and_rejects_modifiers() {
        let h = cs(&[0x7E0002FF, 0xDEADBEEF, 0xD7030000, 0x000100FF, 0x3000, 0xBF810000]);
        assert!(!h.contains("v0 & 0xFFFF0000u") && h.contains("((12288u >> 0) & 0xFFFFu)"), "{h}");
        dxc(&h, "cs_6_6", "u16_add_literal");
        for (first, second) in [(0xD7030100, 0x02020702), (0xD7030000, 0x22020702), (0xD7030000, 0x020206F2)] {
            let ins = crate::decode::decode(&words(&[first, second, 0xBF810000])).unwrap();
            let e = translate_compute(&ins, RSRC2, [64, 1, 1]).err().expect("unsupported unsigned short modifier").0;
            assert!(e.contains("V_ADD_NC_U16 with"), "{e}");
        }
        for constant in [129, 192, 193, 208] {
            for (first, second) in [(0xD7030800, 0x00020000 | constant), (0xD7031000, 0x00000100 | constant << 9)] {
                let ins = crate::decode::decode(&words(&[first, second, 0xBF810000])).unwrap();
                let e = translate_compute(&ins, RSRC2, [64, 1, 1]).err().expect("unsupported inline integer half").0;
                assert!(e.contains("high-half inline integer"), "{e}");
            }
        }
    }

    #[test]
    fn sample_half_gradients_keep_vector_padding() {
        for (dim, coords, gradients) in [(0, 1, 1u32), (1, 2, 2), (2, 3, 3), (4, 2, 1), (5, 3, 2)] {
            for clamp in [false, true] {
                let code = words(&[
                    0xBE850380,
                    0xF40C0202, 0xFA000000,
                    0xF4080402, 0xFA000020,
                    (if clamp { 0xF08C0F01 } else { 0xF0880F01 }) | dim << 3, 0x00820414,
                    0xBF810000,
                ]);
                let ins = crate::decode::decode(&code).unwrap();
                assert_eq!(ins[3].name, if clamp { "IMAGE_SAMPLE_D_CL_G16" } else { "IMAGE_SAMPLE_D_G16" });
                let registers = 2 * gradients.div_ceil(2);
                assert_eq!(crate::translate::h30::uses(&ins[3]).reads, (20..20 + registers + coords + clamp as u32).collect::<Vec<_>>());
                let h = translate_compute(&ins, RSRC2, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
                assert!(h.contains("f16tof32(v20 & 0xFFFFu)") && h.contains(&format!("f16tof32(v{} & 0xFFFFu)", 20 + gradients.div_ceil(2))), "{h}");
                if gradients == 3 {
                    assert!(h.contains("f16tof32(v21 & 0xFFFFu)") && !h.contains("f16tof32(v21 >> 16)"), "{h}");
                }
                dxc(&h, "cs_6_6", &format!("half_grad_{dim}_{clamp}"));
            }
        }
    }

    #[test]
    fn sample_grad_clamp_rejects_unimplemented_modifiers() {
        for (sample, operands, expected) in [
            (0xF08C0F08, vec![0x40820414], "with A16"),
            (0xF08C0F09, vec![0x40820414], "with A16"),
            (0xF08D0F08, vec![0x00820414], "with D16, TFE or LWE"),
            (0xF08E0F08, vec![0x00820414], "with D16, TFE or LWE"),
            (0xF08C0F18, vec![0x00820414], "of dimension 3"),
            (0xF0AC0F0B, vec![0x00820403, 0x01020004], "IMAGE_SAMPLE_C_D_CL_G16 is not written yet"),
        ] {
            let mut w = vec![0xBE850380, 0xF40C0202, 0xFA000000, 0xF4080402, 0xFA000020, sample];
            w.extend(operands);
            w.push(0xBF810000);
            let ins = crate::decode::decode(&words(&w)).unwrap();
            let e = translate_compute(&ins, RSRC2, [64, 1, 1]).err().expect("unsupported sample").0;
            assert!(e.contains(expected), "{e}");
        }
    }

    #[test]
    fn sample_grad_clamp_uses_the_trailing_operand() {
        for (dim, body, gradients) in [(0, 1, 1), (1, 2, 2), (2, 3, 3), (4, 2, 1), (5, 3, 2)] {
            let code = words(&[
                0xBE850380,
                0xF40C0202, 0xFA000000,
                0xF4080402, 0xFA000020,
                0xF08C0F00 | dim << 3, 0x00820414,
                0xBF810000,
            ]);
            let ins = crate::decode::decode(&code).unwrap();
            assert_eq!(ins[3].name, "IMAGE_SAMPLE_D_CL");
            let uses = crate::translate::h30::uses(&ins[3]);
            assert_eq!(uses.reads, (20..20 + body + 2 * gradients + 1).collect::<Vec<_>>());
            let h = translate_compute(&ins, RSRC2, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
            let clamp = 20 + 2 * gradients + body;
            let offset = ["0", "int2(0, 0)", "int3(0, 0, 0)"][gradients as usize - 1];
            assert!(h.contains(".SampleGrad(") && h.contains(&format!(", {offset}, asfloat(v{clamp}))")), "{h}");
            dxc(&h, "cs_6_6", &format!("grad_clamp_{dim}"));
        }
        let code = words(&[
            0xBE850380,
            0xF40C0202, 0xFA000000,
            0xF4080402, 0xFA000020,
            0xF08C0F0C, 0x00820405, 0x00040306, 0x00000102,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&code).unwrap();
        let h = translate_compute(&ins, RSRC2, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("float2(asfloat(v0), asfloat(v2)), float2(asfloat(v5), asfloat(v6)), float2(asfloat(v3), asfloat(v4)), int2(0, 0), asfloat(v1))"), "{h}");
        dxc(&h, "cs_6_6", "grad_clamp_nsa");
    }

    #[test]
    fn sample_b_with_a16() {
        let code = words(&[
            0xBE850380,
            0xF40C0202, 0xFA000000,
            0xF4080402, 0xFA000020,
            0xF0940F08, 0x40820401,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&code).unwrap();
        let h = translate_compute(&ins, RSRC2, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("SampleBias(") && h.contains("float2(f16tof32(v2 & 0xFFFFu), f16tof32(v2 >> 16)), f16tof32(v1 & 0xFFFFu))"), "{h}");
    }
}
