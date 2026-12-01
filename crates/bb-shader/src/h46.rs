
use super::{at_view, err, Error, Resource, Stage, Tx, S};
use crate::decode::{Format, Instr, Operand};

const LN2: u32 = 0x3F31_7218;
const INV_FACT: [u32; 6] = [0x3F00_0000, 0x3E2A_AAAB, 0x3D2A_AAAB, 0x3C08_8889, 0x3AB6_0B61, 0x3950_0D01];

pub(super) const F16_RNE_HLSL: &str = "uint bb_f16_rne(float f) { uint b = asuint(f); uint s = (b >> 16) & 0x8000u; uint a = b & 0x7FFFFFFFu; uint e = a >> 23; uint m = (a & 0x7FFFFFu) | 0x800000u; uint sh = max(14u, min(25u, 126u - min(e, 126u))); uint q = m >> sh; uint rem = m & ((1u << sh) - 1u); uint hf = 1u << (sh - 1u); uint sub = q + (uint(rem > hf) | (uint(rem == hf) & (q & 1u))); uint r = a - 0x38000000u; uint q2 = r >> 13; uint rem2 = r & 0x1FFFu; uint normal = q2 + (uint(rem2 > 0x1000u) | (uint(rem2 == 0x1000u) & (q2 & 1u))); uint sub_mask = 0u - uint(a < 0x38800000u); uint h = (normal & ~sub_mask) | (sub & sub_mask); uint overflow_mask = 0u - uint(a >= 0x477FF000u); h = (h & ~overflow_mask) | (0x7C00u & overflow_mask); uint nan_mask = 0u - uint(a > 0x7F800000u); uint nan = 0x7E00u | ((a >> 13) & 0x3FFu); return s | (h & ~nan_mask) | (nan & nan_mask); }";

#[cfg(test)]
fn f16_rne_bits(b: u32) -> u32 {
    let s = (b >> 16) & 0x8000;
    let a = b & 0x7FFF_FFFF;
    if a > 0x7F80_0000 {
        return s | 0x7E00 | ((a >> 13) & 0x3FF);
    }
    if a >= 0x477F_F000 {
        return s | 0x7C00;
    }
    if a < 0x3880_0000 {
        let e = a >> 23;
        if e < 102 {
            return s;
        }
        let m = (a & 0x7F_FFFF) | 0x80_0000;
        let sh = 126 - e;
        let mut q = m >> sh;
        let rem = m & ((1 << sh) - 1);
        let hf = 1 << (sh - 1);
        if rem > hf || (rem == hf && q & 1 != 0) {
            q += 1;
        }
        return s | q;
    }
    let r = a - 0x3800_0000;
    let mut q = r >> 13;
    let rem = r & 0x1FFF;
    if rem > 0x1000 || (rem == 0x1000 && q & 1 != 0) {
        q += 1;
    }
    s | q
}

pub(super) fn exp16_hlsl() -> String {
    let c = |b: u32| format!("asfloat({b:#010x}u)");
    let mut p = c(INV_FACT[5]);
    for k in (0..5).rev() {
        p = format!("({} + t * {p})", c(INV_FACT[k]));
    }
    format!(
        "{F16_RNE_HLSL}
uint bb_exp16(uint h) {{ if ((h & 0x7FFFu) > 0x7C00u) {{ return h | 0x0200u; }} precise float c = min(max(f16tof32(h), -26.0f), 17.0f); precise float n = floor(c + 0.5f); precise float r = c - n; precise float t = r * {}; precise float p = 1.0f + t * (1.0f + t * {p}); precise float s = p * asfloat(uint(int(n) + 127) << 23); return bb_f16_rne(s); }}",
        c(LN2)
    )
}

pub(super) fn stores(code: &[Instr]) -> Vec<usize> {
    code.iter().filter(|i| i.format != Format::Ds && (i.name.contains("_STORE") || i.name.contains("_ATOMIC"))).map(|i| i.at).collect()
}

impl Tx {
    pub(super) fn h46_step(&mut self, i: &Instr) -> Option<Result<(), Error>> {
        match i.name {
            "V_EXP_F16" if i.format == Format::Vop1 => Some(self.h46_exp16(i)),
            "V_PK_FMAC_F16" if i.format == Format::Vop2 => Some(self.h46_pk_fmac16(i)),
            "S_WAITCNT_VSCNT" => Some(self.h46_wait_stores(i)),
            "BUFFER_LOAD_UBYTE" | "BUFFER_LOAD_SBYTE" | "BUFFER_LOAD_USHORT" | "BUFFER_LOAD_SSHORT" if i.format == Format::Mubuf => Some(self.h46_load_small(i)),
            "S_BREV_B64" if i.format == Format::Sop1 => Some(self.h46_brev64(i)),
            "V_FFBH_I32" if i.format == Format::Vop1 => Some(self.h46_ffbh_i32(i)),
            "V_PK_LSHRREV_B16" if i.format == Format::Vop3p => Some(self.h46_pk_lshrrev16(i)),
            "V_RCP_IFLAG_F32" if i.format == Format::Vop1 => Some(self.h46_rcp_iflag(i)),
            _ => None,
        }
    }

    fn h46_exp16(&mut self, i: &Instr) -> Result<(), Error> {
        if self.f16_rtz != Some(false) {
            return err("V_EXP_F16 with a rounding mode other than nearest even (the guide gives it no round mode) is not written yet".into());
        }
        let (a, _, _, d) = self.vop_srcs(i);
        let h = match a {
            Operand::Float(f) => format!("{}u", super::f16_inline(f)),
            o => format!("({} & 0xFFFFu)", self.u(o)?),
        };
        let v = self.vgpr(d);
        self.line(format!("{v} = ({v} & 0xFFFF0000u) | bb_exp16({h});"));
        Ok(())
    }

    fn h46_round16(&self, x: &str) -> Result<String, Error> {
        match self.f16_rtz {
            Some(false) => Ok(format!("bb_f16_rne({x})")),
            _ => self.to_f16(x),
        }
    }

    fn h46_pk_fmac16(&mut self, i: &Instr) -> Result<(), Error> {
        if !self.rename.is_empty() {
            return err("V_PK_FMAC_F16 with SDWA is not written yet".into());
        }
        let (a, b, _, d) = self.vop_srcs(i);
        if !matches!(a, Operand::Vgpr(_) | Operand::Sgpr(_)) && !matches!(a, Operand::Literal(l) if l >> 16 == l & 0xFFFF) {
            return err(format!("V_PK_FMAC_F16 with operand {a:?} is not written yet"));
        }
        let (x, y) = (self.u(a)?, self.u(b)?);
        let v = self.vgpr(d);
        let lo = self.h46_round16(&format!("bb_fma16(f16tof32({x} & 0xFFFFu), f16tof32({y} & 0xFFFFu), f16tof32({v} & 0xFFFFu))"))?;
        let hi = self.h46_round16(&format!("bb_fma16(f16tof32({x} >> 16), f16tof32({y} >> 16), f16tof32({v} >> 16))"))?;
        self.line(format!("{v} = {lo} | ({hi} << 16);"));
        self.cur_uniform = self.cur_uniform && self.uniform.get(d as usize).copied().unwrap_or(false);
        Ok(())
    }

    pub(super) fn h46_d_cl(i: &Instr) -> bool {
        i.name == "IMAGE_SAMPLE_D_CL" && i.bits(5, 3) == 1 && i.bits(62, 62) == 0
    }

    pub(super) fn h46_load_root_address(&mut self, user: u8, off: u32, n: u32, d: u32) -> bool {
        if off % 4 != 0 || off + 4 * n > 0x1_0000 || d + n > 104 {
            return false;
        }
        let r = self.res(Resource::RootBuffer { user });
        self.user_dwords = self.user_dwords.max(user as u32 + 2);
        for k in 0..n {
            self.line(format!("s{} = r{r}.Load({});", d + k, at_view(r, format!("{}u", off + 4 * k))));
            self.declare_s(d + k);
        }
        true
    }

    fn h46_rcp_iflag(&mut self, i: &Instr) -> Result<(), Error> {
        let (a, _, _, d) = self.vop_srcs(i);
        let x = self.fmod(i, 0, a)?;
        let e = self.fout(i, format!("1.0f / {x}"));
        let v = self.vgpr(d);
        self.line(format!("{v} = {e};"));
        Ok(())
    }

    fn h46_brev64(&mut self, i: &Instr) -> Result<(), Error> {
        let (src, d) = (i.src(7, 0), i.bits(22, 16));
        if self.is_mask(src) {
            return err("S_BREV_B64 on a lane mask is not written yet".into());
        }
        if d >= 105 {
            return err(format!("S_BREV_B64 into special register {d} is not written yet"));
        }
        if let Operand::Literal(l) = src {
            self.sset(d, S::Const(0));
            self.sset(d + 1, S::Const(l.reverse_bits()));
            return Ok(());
        }
        let (lo, hi) = self.pair(src)?;
        let t = format!("t{}", i.at);
        self.line(format!("uint {t} = reversebits({lo});"));
        self.line(format!("s{d} = reversebits({hi});"));
        self.line(format!("s{} = {t};", d + 1));
        self.declare_s(d);
        self.declare_s(d + 1);
        Ok(())
    }

    fn h46_ffbh_i32(&mut self, i: &Instr) -> Result<(), Error> {
        let (a, _, _, d) = self.vop_srcs(i);
        let x = self.u(a)?;
        let t = format!("t{}", i.at);
        self.line(format!("uint {t} = {x} ^ uint(int({x}) >> 31);"));
        let v = self.vgpr(d);
        self.line(format!("{v} = ({t} == 0u ? 0xFFFFFFFFu : 31u - firstbithigh({t}));"));
        Ok(())
    }

    fn h46_pk_lshrrev16(&mut self, i: &Instr) -> Result<(), Error> {
        if i.bits(15, 15) != 0 || i.bits(10, 8) != 0 || i.bits(63, 61) != 0 {
            return err("V_PK_LSHRREV_B16 with clamp or NEG is not written yet".into());
        }
        let srcs = [i.src(40, 32), i.src(49, 41)];
        for o in srcs {
            if !matches!(o, Operand::Vgpr(_) | Operand::Sgpr(_) | Operand::Literal(_) | Operand::Int(0..=64)) {
                return err(format!("V_PK_LSHRREV_B16 with operand {o:?} is not written yet"));
            }
        }
        let (x, y) = (self.u(srcs[0])?, self.u(srcs[1])?);
        let half = |u: &str, high: bool| if high { format!("({u} >> 16)") } else { format!("({u} & 0xFFFFu)") };
        let lo = format!("({} >> ({} & 15u))", half(&y, i.bits(12, 12) == 1), half(&x, i.bits(11, 11) == 1));
        let hi = format!("({} >> ({} & 15u))", half(&y, i.bits(60, 60) == 1), half(&x, i.bits(59, 59) == 1));
        let v = self.vgpr(i.bits(7, 0));
        self.line(format!("{v} = {lo} | ({hi} << 16);"));
        Ok(())
    }

    fn h46_wait_stores(&mut self, i: &Instr) -> Result<(), Error> {
        if self.stage != Stage::Compute {
            return err(format!("S_WAITCNT_VSCNT in a {:?} shader (no thread group of the PC's to wait on) is not written yet", self.stage));
        }
        if !self.h46_stores.iter().any(|s| *s < i.at) && (self.loops.is_empty() || self.h46_stores.is_empty()) {
            return Ok(());
        }
        if self.wave32 && i.bits(22, 16) == 125 && i.bits(15, 0) == 0 {
            self.device_store_fence = true;
            self.line("DeviceMemoryBarrier();".into());
            return Ok(());
        }
        if self.depth != 0 || !self.loops.is_empty() || !self.h36_wave_level() {
            return err("S_WAITCNT_VSCNT after a store, inside a branch or loop (the PC's group barrier must be reached by every thread), is not written yet".into());
        }
        if self.body.contains("return;") {
            return err("S_WAITCNT_VSCNT after a store, where threads may have returned before it (the PC's group barrier must be reached by every thread), is not written yet".into());
        }
        self.line("AllMemoryBarrierWithGroupSync(); // S_WAITCNT_VSCNT: the wave's stores before this have landed".into());
        Ok(())
    }

    fn h46_load_small(&mut self, i: &Instr) -> Result<(), Error> {
        if i.bits(16, 16) != 0 || i.bits(55, 55) != 0 {
            return err(format!("{} with LDS or TFE is not written yet", i.name));
        }
        let srsrc = i.bits(52, 48) * 4;
        let vaddr = i.bits(39, 32);
        let vdata = i.bits(47, 40);
        let offset = i.bits(11, 0);
        let (offen, idxen) = (i.bits(12, 12), i.bits(13, 13));
        let soff = self.u(i.src(63, 56))?;
        let r = self.table_resource(srsrc, false)?;
        let vb = matches!(self.resources[r], Resource::VertexBuffer { .. });
        let root_stride = match (&self.resources[r], &self.s[srsrc as usize + 1]) {
            (Resource::RootBuffer { .. } | Resource::RootRwBuffer { .. }, S::UserOr { c, .. }) => Some((c >> 16) & 0x3FFF),
            (Resource::RootBuffer { .. } | Resource::RootRwBuffer { .. }, _) => Some(0),
            _ => None,
        };
        let index = if idxen == 1 { self.vgpr(vaddr) } else { "0u".into() };
        let voff = if offen == 1 { self.vgpr(vaddr + idxen) } else { "0u".into() };
        let stride = match root_stride {
            Some(s) => format!("{s}u"),
            None if vb => format!("bb_stride({r})"),
            None => "0u".into(),
        };
        let a = format!("a{}", i.at);
        self.line(format!("uint {a} = {};", at_view(r, format!("{index} * {stride} + {voff} + {soff} + {offset}u"))));
        let (bits, signed) = match i.name {
            "BUFFER_LOAD_UBYTE" => (8, false),
            "BUFFER_LOAD_SBYTE" => (8, true),
            "BUFFER_LOAD_USHORT" => (16, false),
            _ => (16, true),
        };
        let w = format!("w{}", i.at);
        self.line(format!("uint {w} = r{r}.Load({a} & ~3u) >> (({a} & 3u) * 8u);"));
        if bits == 16 {
            self.line(format!("if (({a} & 3u) == 3u) {{ {w} |= r{r}.Load(({a} & ~3u) + 4u) << 8u; }}"));
        }
        let v = self.vgpr(vdata);
        if signed {
            self.line(format!("{v} = uint(int({w} << {}u) >> {}u);", 32 - bits, 32 - bits));
        } else {
            self.line(format!("{v} = {w} & {:#x}u;", (1u32 << bits) - 1));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{INV_FACT, LN2};
    use crate::translate::{translate_compute, translate_compute_wave};

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn dxc(h: &str, name: &str) {
        let dir = std::env::temp_dir().join(format!("bb_h46_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("t.hlsl");
        std::fs::write(&f, h).unwrap();
        let out = std::process::Command::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe").args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&f).arg("-Fo").arg(dir.join("t.dxil")).output().unwrap();
        assert!(out.status.success(), "{}\n{h}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_dir_all(&dir);
    }

    const RSRC2: u32 = 0x10 << 1 | 1 << 7;

    fn cs(code: &[u32]) -> String {
        let ins = crate::decode::decode(&words(code)).unwrap();
        translate_compute(&ins, RSRC2, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0)
    }

    fn refused(code: &[u32]) -> String {
        let ins = crate::decode::decode(&words(code)).unwrap();
        translate_compute(&ins, RSRC2, [64, 1, 1]).err().expect("refused").0
    }

    fn f16_to_f64(h: u16) -> f64 {
        let (s, e, m) = (h >> 15, (h >> 10) & 31, (h & 0x3FF) as f64);
        let v = match e {
            0 => m * 2f64.powi(-24),
            31 => if m == 0.0 { f64::INFINITY } else { f64::NAN },
            e => (1024.0 + m) * 2f64.powi(e as i32 - 25),
        };
        if s == 1 { -v } else { v }
    }

    fn f32_to_f16(x: f32) -> u16 {
        let x = x as f64;
        assert!(x >= 0.0);
        if x >= 65520.0 {
            return 0x7C00;
        }
        let (mut lo, mut hi) = (0u16, 0x7BFFu16);
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            if f16_to_f64(mid) <= x { lo = mid } else { hi = mid - 1 }
        }
        let (a, b) = (f16_to_f64(lo), if lo == 0x7BFF { 65536.0 } else { f16_to_f64(lo + 1) });
        let up = x - a > b - x || (x - a == b - x && lo & 1 == 1);
        if up { lo + 1 } else { lo }
    }

    fn exp16(h: u16) -> u16 {
        if h & 0x7FFF > 0x7C00 {
            return h | 0x0200;
        }
        let c = (f16_to_f64(h) as f32).max(-26.0).min(17.0);
        let n = (c + 0.5).floor();
        let r = c - n;
        let t = r * f32::from_bits(LN2);
        let mut p = f32::from_bits(INV_FACT[5]);
        for k in (0..5).rev() {
            p = f32::from_bits(INV_FACT[k]) + t * p;
        }
        let p = 1.0 + t * (1.0 + t * p);
        super::f16_rne_bits((p * f32::from_bits(((n as i32 + 127) as u32) << 23)).to_bits()) as u16
    }

    #[test]
    fn f16_rne_on_the_bits() {
        let check = |b: u32| {
            let x = f32::from_bits(b & 0x7FFF_FFFF);
            let want = f32_to_f16(x) as u32 | ((b >> 16) & 0x8000);
            assert_eq!(super::f16_rne_bits(b), want, "{b:#010x}");
        };
        let mut b = 0u32;
        while b <= 0x477F_F000 {
            check(b);
            b += 97;
        }
        assert_eq!((super::f16_rne_bits(0x7FC0_0000), super::f16_rne_bits(0xFF80_0001), super::f16_rne_bits(0x7F80_0000), super::f16_rne_bits(0xFF80_0000)), (0x7E00, 0xFE00, 0x7C00, 0xFC00));
        for h in 0..0x7C00u16 {
            let lo = f16_to_f64(h);
            let hi = if h == 0x7BFF { 65536.0 } else { f16_to_f64(h + 1) };
            let mid = ((lo + hi) / 2.0) as f32;
            for d in [-2i64, -1, 0, 1, 2] {
                for v in [lo as f32, mid] {
                    let bb = (v.to_bits() as i64 + d).max(0) as u32;
                    check(bb);
                    check(bb | 0x8000_0000);
                }
            }
        }
    }

    #[test]
    fn exp16_every_input() {
        assert_eq!((exp16(0xFC00), exp16(0x8000), exp16(0x7C00), exp16(0x0000)), (0x0000, 0x3C00, 0x7C00, 0x3C00));
        assert_eq!((exp16(0x3C00), exp16(0xBC00), exp16(0x4900), exp16(0xC900)), (0x4000, 0x3800, 0x6400, 0x1400));
        let mut worst = 0.0f64;
        for h in 0..=0xFFFFu16 {
            let x = f16_to_f64(h);
            if x.is_nan() {
                assert_eq!(exp16(h), h | 0x0200);
                continue;
            }
            let (exact, got) = (x.exp2(), exp16(h));
            if exact >= 65520.0 {
                assert_eq!(got, 0x7C00, "{h:#x}");
                continue;
            }
            let ulp = if exact < 2f64.powi(-14) { 2f64.powi(-24) } else { 2f64.powi(exact.log2().floor() as i32 - 10) };
            let e = (f16_to_f64(got) - exact).abs() / ulp;
            assert!(e <= 0.51, "{h:#x}: 2^{x} = {exact}, got {got:#x}, {e} ULP");
            worst = worst.max(e);
        }
        println!("V_EXP_F16 as bb_exp16: the worst error over the 65,536 inputs is {worst} ULP");
        assert!(worst < 0.502, "{worst}");
    }

    #[test]
    fn exp_f16() {
        let h = cs(&[0x7E06B0F9, 0x00051502, 0x7E06B102, 0xBF810000]);
        assert!(h.contains("v3 = (v3 & 0xFFFF0000u) | bb_exp16((v2 & 0xFFFFu));"), "{h}");
        assert!(h.contains("bb_exp16((sa0 & 0xFFFFu))") && h.contains("uint bb_exp16(uint h)"), "{h}");
        dxc(&h, "exp");
        let e = refused(&[0xBFA4000C, 0x7E06B102, 0xBF810000]);
        assert!(e.contains("V_EXP_F16 with a rounding mode other than nearest even"), "{e}");
    }

    #[test]
    fn pk_fmac_f16() {
        let h = cs(&[0x780C08FF, 0x31D731D7, 0x78060F07, 0xBF810000]);
        assert!(h.contains("v6 = bb_f16_rne(bb_fma16(f16tof32(836186583u & 0xFFFFu), f16tof32(v4 & 0xFFFFu), f16tof32(v6 & 0xFFFFu))) | (bb_f16_rne(bb_fma16(f16tof32(836186583u >> 16), f16tof32(v4 >> 16), f16tof32(v6 >> 16))) << 16);"), "{h}");
        assert!(h.contains("v3 = bb_f16_rne(bb_fma16(f16tof32(v7 & 0xFFFFu), f16tof32(v7 & 0xFFFFu), f16tof32(v3 & 0xFFFFu))) | (bb_f16_rne(bb_fma16(f16tof32(v7 >> 16), f16tof32(v7 >> 16), f16tof32(v3 >> 16))) << 16);"), "{h}");
        assert!(h.contains("float bb_fma16(float a, float b, float c)"), "{h}");
        assert!(h.contains("uint bb_f16_rne(float f)") && !h.contains("bb_exp16"), "{h}");
        dxc(&h, "pkfmac");
        let e = refused(&[0x78060EF2, 0xBF810000]);
        assert!(e.contains("V_PK_FMAC_F16 with operand"), "{e}");
        let e = refused(&[0x780C08FF, 0x31D735D7, 0xBF810000]);
        assert!(e.contains("V_PK_FMAC_F16 with operand"), "{e}");
    }

    const BUILDER_COPY: [u32; 77] = [
        0xBFA00003, 0x8703FF01, 0x000000FF, 0xBE820300, 0xD7460000, 0x04010A04, 0xF4100201, 0xFA000010, 0xBF8CC07F, 0xF4080401, 0xFA000000, 0xBE8303FF, 0x11014FAC, 0xBE8E03C1, 0xBE8F0303, 0x34020084, 0xBE8203C1, 0xBE84037E,
        0xBF8CC07F, 0x8801FF13, 0x00010000, 0x880DFF11, 0x00010000, 0xBE8C0310, 0xBE800312, 0xF4200146, 0xFA000004, 0xBF8CC07F, 0x8F058605, 0x8105C005, 0x7DA80205, 0xBF880012, 0x8F078408, 0xBE86037E, 0xBE88037E, 0xBF820002,
        0x877E080A, 0xBF800000, 0xBF800000, 0xBF800000, 0xE0381000, 0x80030201, 0xBE8A037E, 0xBF8C3F70, 0xE0781000, 0x80000201, 0x4A020207, 0x7DA60205, 0x8A087E08, 0xBF85FFF2, 0xBEFE0304, 0x7D8A0080, 0xBF068009, 0xBF8C0070,
        0x8504807E, 0xBBFD0000, 0x8804046A, 0x8904C104, 0xBE843C04, 0xBF880010, 0x7E0002FF, 0x7F7FFFFF, 0x7E0202FF, 0x7F7FFFFF, 0x7E0402FF, 0x7F7FFFFF, 0x7E0602FF, 0xFF7FFFFF, 0x7E0802FF, 0xFF7FFFFF, 0x7E0A02FF, 0xFF7FFFFF,
        0xE07C0010, 0x80000000, 0xE07C001C, 0x80000300, 0xBF810000,
    ];

    #[test]
    fn wave32_store_wait_orders_device_memory_without_group_sync() {
        let code = BUILDER_COPY;
        let ins = crate::decode::decode(&words(&code)).unwrap();
        let h = translate_compute_wave(&ins, 0x88, [32, 1, 1], true, true).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        if std::env::var_os("BLACKBEBE_H46_PRINT").is_some() {
            println!("{h}");
        }
        let lines: Vec<&str> = h.lines().collect();
        let at = lines.iter().position(|l| l.trim_start() == "DeviceMemoryBarrier();").unwrap_or_else(|| panic!("{h}"));
        assert!(lines[at].starts_with("    D") && !h.contains("AllMemoryBarrierWithGroupSync();"), "{h}");
        assert!(h.contains("globallycoherent RWByteAddressBuffer r"), "{h}");
        let store = |l: &&str| l.contains(".Store");
        assert!(lines[..at].iter().any(store) && lines[at..].iter().any(store), "{h}");
        dxc(&h, "wait");
    }

    #[test]
    fn load_small() {
        let head = [0xBE820300, 0x8703FF01, 0x000000FF, 0xBE8003FF, 0x11014FAC, 0xF4080201, 0xFA000020, 0x8805FF0B, 0x00200000, 0xBE84030A, 0xBE8603C1, 0xBE870300];
        let mut code = head.to_vec();
        code.extend([0xE028201E, 0x80011B06, 0xE020201E, 0x80011C06, 0xE024201E, 0x80011D06, 0xE02C201E, 0x80011E06, 0xBF810000]);
        let ins = crate::decode::decode(&words(&code)).unwrap();
        let t = translate_compute_wave(&ins, 0x88, [32, 1, 1], true, true).unwrap_or_else(|e| panic!("{}", e.0));
        assert_eq!(t.resources, vec![crate::translate::Resource::RootBuffer { user: 10 }]);
        let h = t.hlsl(0);
        assert!(h.contains("uint a48 = bb_at(0, v6 * 32u + 0u + 0u + 30u);"), "{h}");
        assert!(h.contains("uint w48 = r0.Load(a48 & ~3u) >> ((a48 & 3u) * 8u);") && h.contains("if ((a48 & 3u) == 3u) { w48 |= r0.Load((a48 & ~3u) + 4u) << 8u; }") && h.contains("v27 = w48 & 0xffffu;"), "{h}");
        assert!(h.contains("v28 = w56 & 0xffu;") && h.contains("v29 = uint(int(w64 << 24u) >> 24u);") && h.contains("v30 = uint(int(w72 << 16u) >> 16u);"), "{h}");
        assert!(!h.contains("if ((a56 & 3u) == 3u)") && h.contains("if ((a72 & 3u) == 3u)"), "{h}");
        dxc(&h, "small");
        let mut lds = head.to_vec();
        lds.extend([0xE029201E, 0x80011B06, 0xBF810000]);
        let ins = crate::decode::decode(&words(&lds)).unwrap();
        let e = translate_compute_wave(&ins, 0x88, [32, 1, 1], true, true).err().expect("refused").0;
        assert!(e.contains("BUFFER_LOAD_USHORT with LDS or TFE"), "{e}");
    }

    #[test]
    fn load_small_bytes() {
        let bytes: Vec<u8> = (0..16u8).map(|k| k.wrapping_mul(37).wrapping_add(0x81)).collect();
        let load = |a: usize| u32::from_le_bytes(bytes[a..a + 4].try_into().unwrap());
        for a in 0..10usize {
            let mut w = load(a & !3) >> ((a & 3) * 8);
            assert_eq!(w & 0xFF, bytes[a] as u32);
            assert_eq!(((w << 24) as i32 >> 24) as u32, bytes[a] as i8 as i32 as u32);
            if a & 3 == 3 {
                w |= load((a & !3) + 4) << 8;
            }
            let short = u16::from_le_bytes([bytes[a], bytes[a + 1]]);
            assert_eq!(w & 0xFFFF, short as u32);
            assert_eq!(((w << 16) as i32 >> 16) as u32, short as i16 as i32 as u32);
        }
    }

    #[test]
    fn brev_b64() {
        assert_eq!(0x50EB_C4BCu32.reverse_bits(), 0x3D23_D70A);
        let h = cs(&[0xBE900CFF, 0x50EBC4BC, 0xBE820385, 0xBE830386, 0xBE920C02, 0x7E000210, 0x7E020211, 0x7E040212, 0x7E060213, 0xBF810000]);
        assert!(h.contains("s16 = 0u;") && h.contains(&format!("s17 = {}u;", 0x3D23_D70Au32)), "{h}");
        assert!(h.contains("= reversebits(5u);") && h.contains("s18 = reversebits(6u);") && h.contains("s19 = t"), "{h}");
        dxc(&h, "brev64");
    }

    #[test]
    fn ffbh_i32() {
        let h = cs(&[0x7E1A770D, 0xBF810000]);
        assert!(h.contains("= v13 ^ uint(int(v13) >> 31);") && h.contains("v13 = (t0 == 0u ? 0xFFFFFFFFu : 31u - firstbithigh(t0));"), "{h}");
        dxc(&h, "ffbh");
    }

    #[test]
    fn ffbh_i32_examples() {
        let f = |x: u32| {
            let t = x ^ ((x as i32) >> 31) as u32;
            if t == 0 { u32::MAX } else { 31 - (31 - t.leading_zeros()) }
        };
        assert_eq!([f(0), f(0x4000_0000), f(0x8000_0000), f(0x0FFF_FFFF), f(0xFFFF_0000), f(0xFFFF_FFFE), f(0xFFFF_FFFF)], [u32::MAX, 1, 1, 4, 16, 31, u32::MAX]);
    }

    #[test]
    fn pk_lshrrev_b16() {
        let h = cs(&[0xCC050804, 0x00020888, 0xBF810000]);
        assert!(h.contains("v4 = ((v4 & 0xFFFFu) >> ((8u >> 16) & 15u)) | (((v4 & 0xFFFFu) >> ((8u & 0xFFFFu) & 15u)) << 16);"), "{h}");
        dxc(&h, "pkshr");
        let e = refused(&[0xCC058804, 0x00020888, 0xBF810000]);
        assert!(e.contains("V_PK_LSHRREV_B16 with clamp or NEG"), "{e}");
    }

    #[test]
    fn s_load_from_a_root_constant_address() {
        let code = [0x8703FF01, 0x000000FF, 0xBE820300, 0xF4080201, 0xFA000038, 0xF4000104, 0xFA00000C, 0x7E000204, 0xBF810000];
        let ins = crate::decode::decode(&words(&code)).unwrap();
        let t = translate_compute_wave(&ins, 0x88, [32, 1, 1], true, true).unwrap_or_else(|e| panic!("{}", e.0));
        assert!(t.resources.contains(&crate::translate::Resource::RootBuffer { user: 14 }), "{:?}", t.resources);
        let h = t.hlsl(0);
        assert!(h.contains("s4 = r0.Load(bb_at(0, 12u));"), "{h}");
        dxc(&h, "sload");
        let far = [0x8703FF01, 0x000000FF, 0xBE820300, 0xF4080201, 0xFA000038, 0xF4000104, 0xFA010000, 0x7E000204, 0xBF810000];
        let ins = crate::decode::decode(&words(&far)).unwrap();
        let e = translate_compute_wave(&ins, 0x88, [32, 1, 1], true, true).err().expect("refused").0;
        assert!(e.contains("S_LOAD_DWORD from an address made of User(14):User(15)"), "{e}");
    }

    #[test]
    fn sample_d_cl() {
        let head = [0xBE850380, 0xF40C0202, 0xFA000000, 0xF4080402, 0xFA000020];
        let mut code = head.to_vec();
        code.extend([0xF08C0F08, 0x00820801, 0xBF810000]);
        let h = cs(&code);
        assert!(h.contains(".SampleGrad(") && h.contains(", float2(asfloat(v5), asfloat(v6)), float2(asfloat(v1), asfloat(v2)), float2(asfloat(v3), asfloat(v4)), int2(0, 0), asfloat(v7));"), "{h}");
        dxc(&h, "dcl");
        let mut code = head.to_vec();
        code.extend([0xF08C0F10, 0x00820801, 0xBF810000]);
        let e = refused(&code);
        assert!(e.contains("IMAGE_SAMPLE_D_CL is not written yet"), "{e}");
    }

    #[test]
    fn rcp_iflag_f32() {
        let h = cs(&[0x7E18570C, 0x7E1A5512, 0xBF810000]);
        assert!(h.contains("v12 = asuint(1.0f / asfloat(v12));") && h.contains("v13 = asuint(1.0f / asfloat(v18));"), "{h}");
        dxc(&h, "rcpiflag");
    }

    #[test]
    fn wait_for_stores_elsewhere() {
        let h = cs(&[0xBBFD0000, 0xBF810000]);
        assert!(!h.contains("AllMemoryBarrier"), "{h}");
        let mut code = BUILDER_COPY.to_vec();
        assert_eq!((code[39], code[55]), (0xBF800000, 0xBBFD0000));
        code.swap(39, 55);
        let ins = crate::decode::decode(&words(&code)).unwrap();
        let h = translate_compute_wave(&ins, 0x88, [32, 1, 1], true, true).unwrap().hlsl(0);
        assert!(h.contains("DeviceMemoryBarrier();") && !h.contains("AllMemoryBarrierWithGroupSync();"), "{h}");
        assert!(h.contains("globallycoherent RWByteAddressBuffer r"), "{h}");
    }

    #[test]
    fn store_wait_in_a_branch_keeps_split_wave64_refused() {
        let code = [
            0x7e080287,
            0x7e040204, 0x7e060205,
            0xdc708000, 0x007d0402,
            0xbf068006, 0xbf840001,
            0xbbfd0000,
            0xbf810000,
        ];
        let ins = crate::decode::decode(&words(&code)).unwrap();
        let h = translate_compute_wave(&ins, 8 << 1, [64, 1, 1], true, false).unwrap().hlsl(0);
        assert!(h.contains("DeviceMemoryBarrier();") && !h.contains("AllMemoryBarrierWithGroupSync();"), "{h}");
        let error = translate_compute_wave(&ins, 8 << 1, [64, 1, 1], false, false).err().expect("split wave64 wait refused").0;
        assert!(error.contains("S_WAITCNT_VSCNT after a store, inside a branch or loop"), "{error}");
    }

    #[test]
    fn store_wait_keeps_dynamic_uav_handles_globally_coherent() {
        use super::Resource;
        use crate::translate::Src;
        let code = [
            0x7e080287,
            0x7e040204, 0x7e060205,
            0xdc708000, 0x007d0402,
            0xbbfd0000, 0xbf810000,
        ];
        let ins = crate::decode::decode(&words(&code)).unwrap();
        let mut translation = translate_compute_wave(&ins, 6 << 1, [64, 1, 1], true, false).unwrap();
        assert!(translation.resources[0].is_uav());
        translation.runs = 1;
        let index = Some((Src::Run(0), 1));
        for resource in [
            Resource::TableRwBuffer { user: 0, offset: 0, index },
            Resource::TableRwTyped { user: 0, offset: 0, index, stores: 128 },
            Resource::TableImage { user: 0, offset: 0, index, dim: 1, uav: true, d16: false },
            Resource::TableImageAtomic { user: 0, offset: 0, index, dim: 1, wide: false },
        ] {
            translation.resources[0] = resource;
            let h = translation.dynamic_hlsl();
            assert!(h.contains("globallycoherent ") && h.contains("resource = ResourceDescriptorHeap[NonUniformResourceIndex(bb_rs0())]; return resource;"), "{h}");
        }
    }
}
