
use super::{err, Error, Tx, S};
use crate::decode::{Format, Instr, Operand};

pub(super) const FMA16_HLSL: &str = "float bb_fma16(float a, float b, float c) { precise float p = a * b; precise float s = p + c; precise float bv = s - p; precise float av = s - bv; precise float eb = c - bv; precise float ea = p - av; precise float e = ea + eb; uint u = asuint(s); uint mask = 0u - (uint(e != 0.0f) & uint((u & 0x7F800000u) != 0x7F800000u)); uint rounded = (u - uint((e < 0.0f) != (s < 0.0f))) | 1u; return asfloat((u & ~mask) | (rounded & mask)); }";

impl Tx {
    pub(super) fn h10_step(&mut self, i: &Instr) -> Result<bool, Error> {
        match i.name {
            "S_BITSET1_B32" => {
                let d = i.bits(22, 16);
                let S::Const(b) = self.sval(i.src(7, 0)) else { return Ok(false) };
                let bit = 1u32 << (b & 31);
                if d >= 106 || bit & 0xFFFF != 0 {
                    return Ok(false);
                }
                let v = match self.s[d as usize].clone() {
                    S::User(k) => S::UserOr { k, c: bit },
                    S::UserOr { k, c } => S::UserOr { k, c: c | bit },
                    _ => return Ok(false),
                };
                if let S::UserOr { k, .. } = v {
                    self.user_dwords = self.user_dwords.max(k as u32 + 1);
                }
                self.sset(d, v);
                Ok(true)
            }
            "V_FMA_F16" | "V_FMAC_F16" => {
                let vop3 = matches!(i.format, Format::Vop3a);
                let fmac = i.name == "V_FMAC_F16";
                if vop3 && (i.bits(14, 11) != 0 || i.bits(60, 59) != 0) {
                    return err(format!("{} with OP_SEL or an output modifier is not written yet", i.name));
                }
                if vop3 && fmac && (i.bits(10, 10) == 1 || i.bits(63, 63) == 1) {
                    return err("V_FMAC_F16 with a modifier on its accumulator is not written yet".into());
                }
                let (a, b, c, d) = self.vop_srcs(i);
                let x = self.h16(a)?;
                let y = self.h16(b)?;
                let z = if fmac { format!("f16tof32({} & 0xFFFFu)", self.vgpr(d)) } else { self.h16(c)? };
                let mut s = [x, y, z];
                if vop3 {
                    for (k, e) in s.iter_mut().enumerate() {
                        if i.bits(8 + k as u32, 8 + k as u32) == 1 {
                            *e = format!("abs({e})");
                        }
                        if i.bits(61 + k as u32, 61 + k as u32) == 1 {
                            *e = format!("(-{e})");
                        }
                    }
                }
                let mut e = format!("bb_fma16({}, {}, {})", s[0], s[1], s[2]);
                if vop3 && i.bits(15, 15) == 1 {
                    e = format!("saturate({e})");
                }
                let h = self.to_f16(&e)?;
                let v = self.vgpr(d);
                self.line(format!("{v} = ({v} & 0xFFFF0000u) | {h};"));
                Ok(true)
            }
            "V_PK_FMAC_F16" => {
                let d = i.bits(24, 17);
                let src0 = i.src(8, 0);
                let src1 = Operand::Vgpr(i.bits(16, 9) as u8);
                let v = self.vgpr(d);
                let half_of = |tx: &mut Tx, o: Operand, hi: bool| -> Result<String, Error> {
                    match o {
                        Operand::Float(f) => Ok(format!("float({f:?})")),
                        Operand::Int(0) => Ok("0.0f".into()),
                        Operand::Vgpr(_) | Operand::Sgpr(_) | Operand::Literal(_) => {
                            let u = tx.u(o)?;
                            Ok(if hi { format!("f16tof32({u} >> 16)") } else { format!("f16tof32({u} & 0xFFFFu)") })
                        }
                        _ => err(format!("V_PK_FMAC_F16 with operand {o:?} is not written yet")),
                    }
                };
                let (a0, a1) = (half_of(self, src0, false)?, half_of(self, src0, true)?);
                let (b0, b1) = (half_of(self, src1, false)?, half_of(self, src1, true)?);
                let lo = self.to_f16(&format!("bb_fma16({a0}, {b0}, f16tof32({v} & 0xFFFFu))"))?;
                let hi = self.to_f16(&format!("bb_fma16({a1}, {b1}, f16tof32({v} >> 16))"))?;
                self.line(format!("{v} = {lo} | ({hi} << 16);"));
                Ok(true)
            }
            "V_PK_FMA_F16" => {
                let srcs = [i.src(40, 32), i.src(49, 41), i.src(58, 50)];
                for o in srcs {
                    if !matches!(o, Operand::Vgpr(_) | Operand::Sgpr(_)) {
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
                        let u = self.u(o)?;
                        let high = if which == 0 { opsel >> k & 1 == 1 } else { hi[k] == 1 };
                        let mut e = if high { format!("f16tof32({u} >> 16)") } else { format!("f16tof32({u} & 0xFFFFu)") };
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
                Ok(true)
            }
            "S_CMP_EQ_U64" | "S_CMP_LG_U64" => {
                let (al, ah) = self.pair(i.src(7, 0))?;
                let (bl, bh) = self.pair(i.src(15, 8))?;
                let e = if i.name == "S_CMP_EQ_U64" { format!("{al} == {bl} && {ah} == {bh}") } else { format!("{al} != {bl} || {ah} != {bh}") };
                self.line(format!("scc = ({e}) ? 1u : 0u;"));
                Ok(true)
            }
            "S_NOT_B64" if !self.wave32 && i.bits(22, 16) == 106 && self.is_mask(i.src(7, 0)) => {
                self.not_mask(i)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate_compute_wave, Resource};

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn dxc(h: &str, name: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("bb_h10_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("t.hlsl");
        std::fs::write(&f, h).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&f).arg("-Fo").arg(dir.join("t.dxil")).output().unwrap();
        assert!(out.status.success(), "{}\n{h}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bitset_builds_a_root_descriptor() {
        let code = words(&[
            0x8703FF01, 0x000000FF,
            0xBE820300,
            0xD7460000, 0x04010A04,
            0xF4100201, 0xFA000010,
            0xBF8CC07F,
            0x7DA80009,
            0xBF88000E,
            0xF4040001, 0xFA000008,
            0x34080084,
            0x7E00020A,
            0x7E02020A,
            0x7E04020A,
            0x7E06020A,
            0xBE8203C1,
            0xBE8303FF, 0x11014FAC,
            0xBF8CC07F,
            0xBE811D90,
            0xE0781000, 0x80000004,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&code).unwrap();
        let t = translate_compute_wave(&ins, 136, [32, 1, 1], true, true).unwrap_or_else(|e| panic!("{}", e.0));
        assert!(t.resources.iter().any(|r| matches!(r, Resource::RootRwBuffer { user: 2 })), "{:?}", t.resources);
        dxc(&t.hlsl(0), "bitset");
    }

    #[test]
    fn f16_fused_multiply_adds() {
        let code = words(&[
            0x2C040290,
            0x6C060501,
            0xCC0E4001, 0x1C0A0300,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&code).unwrap();
        let h = translate_compute_wave(&ins, 138, [64, 1, 1], false, false).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("v3 = (v3 & 0xFFFF0000u) | bb_f16_rne(bb_fma16(f16tof32(v1 & 0xFFFFu), f16tof32(v2 & 0xFFFFu), f16tof32(v3 & 0xFFFFu)));"), "{h}");
        assert!(h.contains("bb_fma16(f16tof32(v0 >> 16), f16tof32(v1 >> 16), f16tof32(v2 >> 16))"), "{h}");
        assert!(h.contains("float bb_fma16(float a, float b, float c)"), "{h}");
        dxc(&h, "fma16");
    }

    #[test]
    fn fma16_is_one_rounding() {
        fn f16_to_f32(h: u16) -> f32 {
            let (s, e, m) = ((h >> 15) as u32, ((h >> 10) & 31) as i32, (h & 0x3FF) as u32);
            let v = if e == 0 { m as f32 * 2f32.powi(-24) } else if e == 31 { if m == 0 { f32::INFINITY } else { f32::NAN } } else { (m | 0x400) as f32 * 2f32.powi(e - 25) };
            if s == 1 { -v } else { v }
        }
        fn f16_int(h: u16) -> i128 {
            let (s, e, m) = ((h >> 15) as i128, ((h >> 10) & 31) as u32, (h & 0x3FF) as i128);
            let v = if e == 0 { m } else { (m | 0x400) << (e - 1) };
            if s == 1 { -v } else { v }
        }
        fn round_ref(n: i128, rtz: bool) -> u16 {
            let (neg, mut best) = (n < 0, 0u16);
            let a = n.unsigned_abs();
            let val = |h: u16| (f16_int(h) as u128) << 48;
            let (mut lo, mut hi) = (0u16, 0x7BFFu16);
            while lo < hi {
                let mid = lo + (hi - lo + 1) / 2;
                if val(mid) <= a { lo = mid } else { hi = mid - 1 }
            }
            best |= lo;
            if !rtz && val(lo) != a {
                let up = if lo == 0x7BFF { 1u128 << (16 + 72) } else { val(lo + 1) };
                let (dl, du) = (a - val(lo), up.saturating_sub(a));
                if du < dl || (du == dl && lo & 1 == 1) {
                    best = lo + 1;
                }
            }
            best | if neg { 0x8000 } else { 0 }
        }
        fn fma16(a: f32, b: f32, c: f32) -> f32 {
            let p = a * b;
            let s = p + c;
            let bv = s - p;
            let av = s - bv;
            let eb = c - bv;
            let ea = p - av;
            let e = ea + eb;
            let mut u = s.to_bits();
            if e != 0.0 && (u & 0x7F80_0000) != 0x7F80_0000 {
                if (e < 0.0) != (s < 0.0) {
                    u -= 1;
                }
                u |= 1;
            }
            f32::from_bits(u)
        }
        fn to_f16(x: f32, rtz: bool) -> u16 {
            let (m, e) = { let b = x.to_bits(); (((b & 0x7F_FFFF) | 0x80_0000) as i128, ((b >> 23) & 255) as i32) };
            if x.abs() >= 131072.0 {
                return (if rtz { 0x7BFF } else { 0x7C00 }) | if x < 0.0 { 0x8000 } else { 0 };
            }
            let sh = e - 78;
            assert!(sh >= 0 && sh < 100, "an f32 outside the range tested");
            let n = m << sh;
            round_ref(if x < 0.0 { -n } else { n }, rtz)
        }
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let edge = [0u16, 0x8000, 1, 0x8001, 0x03FF, 0x0400, 0x3C00, 0xBC00, 0x3C01, 0x7BFF, 0xFBFF, 0x3BFF, 0x0401, 0x4000, 0x3800];
        let mut checked = 0u32;
        for n in 0..400_000u32 {
            let pick = |r: u64| -> u16 {
                let h = if r & 7 == 0 { edge[(r >> 8) as usize % edge.len()] } else { (r >> 16) as u16 };
                if (h >> 10) & 31 == 31 { h & 0x83FF | 0x3C00 } else { h }
            };
            let (a, b) = (pick(next()), pick(next()));
            let mut c = pick(next());
            if n % 3 == 0 {
                let p = f16_to_f32(a) * f16_to_f32(b);
                let near = to_f16_checked(-p);
                if let Some(h) = near {
                    c = h.wrapping_add((next() % 5) as u16).wrapping_sub(2);
                    if (c >> 10) & 31 == 31 {
                        c = h;
                    }
                }
            }
            let exact = (f16_int(a) * f16_int(b) + (f16_int(c) << 24)) << 24;
            let got = fma16(f16_to_f32(a), f16_to_f32(b), f16_to_f32(c));
            for rtz in [false, true] {
                let want = round_ref(exact, rtz);
                let have = if got == 0.0 { if exact == 0 { want & 0x7FFF } else { panic!("zero from a nonzero sum") } } else if got.is_infinite() { panic!("infinite f32") } else { to_f16(got, rtz) };
                if exact == 0 {
                    assert_eq!(have & 0x7FFF, 0);
                } else {
                    assert_eq!(have, want, "a {a:#x} b {b:#x} c {c:#x} rtz {rtz}: f32 {got:e}");
                }
            }
            checked += 1;
        }
        assert_eq!(checked, 400_000);

        fn to_f16_checked(x: f32) -> Option<u16> {
            if x == 0.0 || !x.is_finite() || x.abs() >= 65000.0 || x.abs() < 1e-6 {
                return None;
            }
            let b = x.to_bits();
            let (m, e) = (((b & 0x7F_FFFF) | 0x80_0000) as i128, ((b >> 23) & 255) as i32);
            let sh = e - 78;
            if !(0..100).contains(&sh) {
                return None;
            }
            let n = m << sh;
            Some(round_ref(if x < 0.0 { -n } else { n }, false))
        }
    }

    #[test]
    fn not_of_a_mask_into_vcc() {
        let code = |mask: bool| {
            words(&[
                0x7D840080,
                if mask { 0xBE8A046A } else { 0xBE8A0480 },
                0xBEEA080A,
                0x02020280,
                0xBF810000,
            ])
        };
        let ins = crate::decode::decode(&code(true)).unwrap();
        let h = translate_compute_wave(&ins, 138, [64, 1, 1], false, false).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("= !lm"), "{h}");
        dxc(&h, "notvcc");
        let ins = crate::decode::decode(&code(false)).unwrap();
        let e = translate_compute_wave(&ins, 138, [64, 1, 1], false, false).err().expect("refused").0;
        assert!(e.contains("S_NOT_B64 into special register 106"), "{e}");
    }

    #[test]
    fn scalar_64_bit_compare() {
        let code = words(&[
            0xBE8E0309,
            0xBE890308,
            0xBE8F030A,
            0xBE880307,
            0xBF130E08,
            0x85038081,
            0x7E020203,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&code).unwrap();
        let h = translate_compute_wave(&ins, 152, [64, 1, 1], false, false).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("scc = (bb_user(3) != bb_user(5) || bb_user(4) != bb_user(6)) ? 1u : 0u;"), "{h}");
        dxc(&h, "cmp64");
    }
}
