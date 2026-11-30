
use super::{branch_target, err, goes_to, is_branch, At, Error, Operand, Stage, Tx, S};
use crate::decode::{Format, Instr};
use std::cell::Cell;

thread_local! {
    static OFF: Cell<bool> = const { Cell::new(false) };
}

fn on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !OFF.with(|o| o.get()) && !*ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H47_OFF").is_some())
}

#[cfg(test)]
fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

fn xor_regs(i: &Instr) -> Option<(usize, Operand, Operand, usize)> {
    let w = match i.name {
        "S_XOR_B32" => 1,
        "S_XOR_B64" => 2,
        _ => return None,
    };
    Some((i.bits(22, 16) as usize, i.src(7, 0), i.src(15, 8), w))
}

fn reg_of(o: Operand) -> Option<usize> {
    match o {
        Operand::Sgpr(n) => Some(n as usize),
        Operand::VccLo => Some(106),
        Operand::VccHi => Some(107),
        _ => None,
    }
}

fn overlap(n: usize, wn: usize, a: usize, w: usize) -> bool {
    n < a + w && a < n + wn
}

fn inert(i: &Instr, a: usize, b: usize, w: usize) -> bool {
    let hits = |n: usize, wn: usize| overlap(n, wn, a, w) || overlap(n, wn, b, w);
    let apart = |o: Operand, wn: usize| match o {
        Operand::Sgpr(_) | Operand::VccLo | Operand::VccHi => !hits(reg_of(o).unwrap(), wn),
        Operand::Vgpr(_) | Operand::Int(_) | Operand::Float(_) | Operand::Literal(_) | Operand::ExecLo | Operand::ExecHi => true,
        _ => false,
    };
    if let Some((d, s0, s1, wn)) = xor_regs(i) {
        return i.format == Format::Sop2 && !hits(d, wn) && apart(s0, wn) && apart(s1, wn);
    }
    match i.name {
        "S_NOP" | "S_WAITCNT" | "S_CLAUSE" | "S_INST_PREFETCH" => true,
        "S_MOV_B32" => i.format == Format::Sop1 && !hits(i.bits(22, 16) as usize, 1) && apart(i.src(7, 0), 1),
        "S_MOV_B64" => i.format == Format::Sop1 && !hits(i.bits(22, 16) as usize, 2) && apart(i.src(7, 0), 2),
        "V_READLANE_B32" => !hits(i.bits(7, 0) as usize, 2) && apart(i.src(40, 32), 1) && apart(i.src(49, 41), 1),
        "V_MOV_B32" | "V_ADD_F32" | "V_SUB_F32" | "V_SUBREV_F32" | "V_MUL_F32" | "V_FMA_F32" | "V_FMAC_F32" | "V_RCP_F32" | "V_RSQ_F32" | "V_SQRT_F32" | "V_MIN_F32" | "V_MAX_F32" | "V_EXP_F32" | "V_MUL_U32_U24" => match i.format {
            Format::Vop1 | Format::Vop2 => !matches!(i.bits(8, 0), 233 | 234 | 249 | 250) && apart(i.src(8, 0), 1),
            Format::Vop3a => apart(i.src(40, 32), 1) && apart(i.src(49, 41), 1) && apart(i.src(58, 50), 1),
            _ => false,
        },
        _ => false,
    }
}

fn spread_from(code: &[Instr], targets: &std::collections::HashSet<usize>, k1: usize, wave32: bool) -> Option<(usize, usize, usize, usize, usize)> {
    let i = code.get(k1)?;
    let (d, s0, s1, w) = xor_regs(i)?;
    let (p, q) = (reg_of(s0)?, reg_of(s1)?);
    let (a, b) = if d == p { (d, q) } else if d == q { (d, p) } else { return None };
    let top = if wave32 { 108 } else { 106 };
    if overlap(a, w, b, w) || a + w > top || b + w > top {
        return None;
    }
    let is = |x: &Instr, into: usize| x.name == i.name && matches!(xor_regs(x), Some((d, s0, s1, _)) if d == into && matches!((reg_of(s0), reg_of(s1)), (Some(p), Some(q)) if (p, q) == (a, b) || (p, q) == (b, a)));
    let mut k2 = None;
    let mut k3 = None;
    for j in k1 + 1..code.len().min(k1 + 40) {
        let x = &code[j];
        match k2 {
            None if is(x, b) => k2 = Some(j),
            Some(_) if is(x, a) => {
                k3 = Some(j);
                break;
            }
            _ if inert(x, a, b, w) => {}
            _ => return None,
        }
    }
    let (k2, k3) = (k2?, k3?);
    if (k1 + 1..=k3).any(|t| targets.contains(&t)) {
        return None;
    }
    Some((k2, k3, a, b, w))
}

fn spread_at(code: &[Instr], index: &At, k: usize, wave32: bool) -> Option<(usize, usize, usize, usize, usize, usize)> {
    xor_regs(code.get(k)?)?;
    let targets: std::collections::HashSet<usize> = code.iter().filter(|x| is_branch(x.name)).filter_map(|x| branch_target(index, x)).collect();
    let mut claimed = std::collections::HashSet::new();
    for k1 in 0..=k {
        if claimed.contains(&k1) || xor_regs(&code[k1]).is_none() {
            continue;
        }
        if let Some((k2, k3, a, b, w)) = spread_from(code, &targets, k1, wave32) {
            if k == k1 || k == k2 || k == k3 {
                return Some((k1, k2, k3, a, b, w));
            }
            claimed.insert(k2);
            claimed.insert(k3);
        }
    }
    None
}

impl Tx {
    pub(super) fn h47_xor_spread(&mut self, code: &[Instr], index: &At, k: usize) -> Result<bool, Error> {
        if !on() || self.stage != Stage::Compute {
            return Ok(false);
        }
        let Some((k1, _, k3, a, b, w)) = spread_at(code, index, k, self.wave32) else { return Ok(false) };
        let number = |v: &S| matches!(v, S::User(_) | S::Lin { .. } | S::UserOr { .. } | S::Group(_) | S::Table(_) | S::Desc { .. });
        let moved = |v: &S| number(v) || matches!(v, S::Const(_) | S::Value | S::Unknown);
        let pair = |v: &[S]| matches!((&v[0], v.get(1)), (S::Mask(i), Some(S::MaskHi(j))) if i == j);
        let side = |t: &Tx, base: usize| -> Option<Vec<S>> {
            let v: Vec<S> = t.s[base..base + w].to_vec();
            let ok = if t.wave32 { v.iter().all(|x| moved(x) || matches!(x, S::Mask(_))) } else { (w == 2 && pair(&v)) || v.iter().all(moved) };
            ok.then_some(v)
        };
        let (Some(va), Some(vb)) = (side(self, a), side(self, b)) else { return Ok(false) };
        let is_mask = |v: &[S]| matches!(v[0], S::Mask(_));
        let refused = if w == 1 { self.wave32 && ((is_mask(&va) && number(&vb[0])) || (is_mask(&vb) && number(&va[0]))) } else { number(&va[0]) || number(&vb[0]) };
        let masks = |v: &[S]| v.iter().filter(|x| matches!(x, S::Mask(_) | S::MaskHi(_))).count();
        let mixed = masks(&va) + masks(&vb) != 0 && masks(&va) + masks(&vb) != 2 * w;
        let h39_form = k3 == k1 + 2 && a + w <= 106 && b + w <= 106 && code[k1].src(7, 0) == Operand::Sgpr(a as u8);
        let unknown = va.iter().chain(vb.iter()).any(|x| matches!(x, S::Unknown));
        let numbers = masks(&va) + masks(&vb) == 0 && ((self.wave32 && (a >= 106 || b >= 106)) || unknown);
        if if refused { h39_form } else { !mixed && !numbers } {
            return Ok(false);
        }
        let live = self.scc_live.contains(&code[k3].at);
        let readable = |v: &S| number(v) || matches!(v, S::Const(_) | S::Value);
        let scc_mask = match &vb[0] {
            S::Mask(id) if (self.wave32 && w == 1) || (!self.wave32 && pair(&vb)) => Some(*id),
            _ => None,
        };
        if live && scc_mask.is_none() && !vb.iter().all(readable) {
            return Ok(false);
        }
        let i = &code[k];
        self.lane_checks(i)?;
        self.h23_write(i);
        if k != k3 {
            self.line(format!("// +{:#x}: an S_XOR of the exchange of s{a} and s{b} written at +{:#x}", i.at, code[k3].at));
            self.h24_after(i);
            return Ok(true);
        }
        self.line(format!("// +{:#x}: three S_XORs exchange s{a} and s{b} (the first at +{:#x})", i.at, code[k1].at));
        let mut temps: Vec<Vec<Option<String>>> = Vec::new();
        for (q, (base, v)) in [(a, &va), (b, &vb)].into_iter().enumerate() {
            let mut ts = Vec::new();
            for (j, x) in v.iter().enumerate() {
                if matches!(x, S::Value | S::Group(_)) {
                    let e = self.u(Operand::Sgpr((base + j) as u8))?;
                    let t = format!("t{}_{q}{j}", i.at);
                    self.line(format!("uint {t} = {e};"));
                    ts.push(Some(t));
                } else {
                    ts.push(None);
                }
            }
            temps.push(ts);
        }
        for (dst, v, ts) in [(a, vb, &temps[1]), (b, va, &temps[0])] {
            for (j, x) in v.into_iter().enumerate() {
                let d = (dst + j) as u32;
                match &ts[j] {
                    Some(t) => {
                        self.line(format!("s{d} = {t};"));
                        self.declare_s(d);
                    }
                    None => self.sset(d, x),
                }
            }
        }
        if live {
            match scc_mask {
                Some(id) => self.scc_of_mask(id),
                None => {
                    let lo = self.u(Operand::Sgpr(a as u8))?;
                    let e = if w == 2 { format!("({lo} | {})", self.u(Operand::Sgpr(a as u8 + 1))?) } else { lo };
                    self.line(format!("scc = ({e}) != 0u ? 1u : 0u;"));
                }
            }
        }
        self.h24_after(i);
        Ok(true)
    }

    pub(super) fn h47_vcc_offset(&self, n: u32) -> bool {
        on() && self.wave32 && self.stage == Stage::Compute && matches!(n, 106 | 107) && !matches!(self.s[n as usize], S::Mask(_) | S::MaskHi(_))
    }

    pub(super) fn h47_const_into_exec(&self, name: &str, d: u32) -> bool {
        on() && self.wave32 && self.stage == Stage::Compute && d == 126 && name == "S_BFM_B32"
    }

    pub(super) fn h47_flbit(&mut self, i: &Instr) -> Option<Result<(), Error>> {
        if !(on() && self.stage == Stage::Compute && !self.wave32 && i.name == "S_FLBIT_I32_B64") {
            return None;
        }
        let d = i.bits(22, 16);
        if d >= 106 {
            return Some(err(format!("{} into special register {d} is not written yet", i.name)));
        }
        Some((|| {
            let (e, _) = self.mask_expr(i.src(7, 0))?;
            self.pair_lanes(i.name)?;
            let r = self.pair_post(&format!("bb_ballot({e})"), "0u");
            self.line(format!("s{d} = {r}.z != 0u ? 31u - firstbithigh({r}.z) : ({r}.x != 0u ? 63u - firstbithigh({r}.x) : 0xFFFFFFFFu);"));
            self.declare_s(d);
            Ok(())
        })())
    }

    pub(super) fn h47_flbit32_here(&self, i: &Instr) -> bool {
        on() && self.wave32 && self.stage == Stage::Compute && i.name == "S_FLBIT_I32_B32" && self.is_mask(i.src(7, 0))
    }

    pub(super) fn h47_flbit32(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        if d >= 106 {
            return err(format!("{} into special register {d} is not written yet", i.name));
        }
        let (e, _) = self.mask_expr(i.src(7, 0))?;
        self.pc_lanes(i.name)?;
        let t = format!("t{}", i.at);
        self.line(format!("uint {t} = bb_ballot({e});"));
        self.line(format!("s{d} = ({t} == 0u ? 0xFFFFFFFFu : 31u - firstbithigh({t}));"));
        self.declare_s(d);
        Ok(())
    }

    pub(super) fn h47_mov64_vcc(&self, lo: &S, hi: &S) -> bool {
        on() && self.wave32 && self.stage == Stage::Compute && !matches!(lo, S::MaskHi(_)) && !matches!(hi, S::MaskHi(_)) && (matches!(hi, S::Mask(_)) || (matches!(lo, S::Mask(_)) && *hi == S::Value))
    }

    pub(super) fn h47_scc_into_vcc(&self, d: u32) -> bool {
        on() && self.wave32 && self.stage == Stage::Compute && matches!(d, 106 | 107)
    }

    pub(super) fn h47_vcc_hi_bits(&self) -> bool {
        on() && self.wave32 && self.stage == Stage::Compute && matches!(self.s[107], S::Value | S::Const(_))
    }

    pub(super) fn h47_numbers_into_vcc_lo(&self, i: &Instr) -> bool {
        if !(on() && self.wave32 && self.stage == Stage::Compute && i.bits(22, 16) == 106) {
            return false;
        }
        let (a, b) = (i.src(7, 0), i.src(15, 8));
        let scalar = |o| matches!(self.sval(o), S::Const(_) | S::Value | S::User(_) | S::Lin { .. });
        let boolean = |o| matches!(o, Operand::Int(0 | -1));
        scalar(a) && scalar(b) && !(boolean(a) && boolean(b)) && !self.is_mask(a) && !self.is_mask(b)
    }

    pub(super) fn h47_const_mask(&self, o: Operand) -> Option<String> {
        if !(on() && self.wave32 && self.stage == Stage::Compute) {
            return None;
        }
        let c = match o {
            Operand::Int(c) => c as u32,
            Operand::Literal(l) => l,
            _ => return None,
        };
        Some(format!("((({c}u >> (bb_gidx % 32u)) & 1u) != 0u)"))
    }

    pub(super) fn h47_jump_to_end(&self, code: &[Instr], index: &At, t: usize, hi: usize, j: usize) -> bool {
        on() && self.stage == Stage::Compute && j > hi && hi > t && goes_to(code, index, hi, j)
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::translate_compute_wave;

    const RSRC2: u32 = 8 << 1 | 1 << 7 | 1 << 11;

    fn run(words: &[u32], group: [u32; 3], wave32: bool) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        let t = translate_compute_wave(&ins, RSRC2, group, wave32, false).map_err(|e| e.0)?;
        Ok(t.hlsl(0))
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h47_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn words() -> Vec<u32> {
        vec![
            0x7e520300,
            0x7e740301,
            0xbeeb0305,
            0xbf00826b,
            0x856b80c1,
            0xd501003a, 0x01ae533a,
            0xbf810000,
        ]
    }

    #[test]
    fn a_number_in_vcc_hi_read_as_a_lane_mask() {
        let w = words();
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("s107 = t") && h.contains("v58 = (((s107 >> (bb_gidx % 32u)) & 1u) != 0u) ? v41 : v58;"), "{h}");
        compiles("vcc_hi_bits", &h);
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("V_CNDMASK_B32: lane mask operand VccHi is not written yet"), "{e}");
        let mut c = w.clone();
        c.splice(2..5, [0xbeeb0385]);
        let h = run(&c, [48, 1, 1], true).unwrap();
        assert!(h.contains("v58 = (((5u >> (bb_gidx % 32u)) & 1u) != 0u) ? v41 : v58;"), "{h}");
        compiles("vcc_hi_const", &h);
    }

    #[test]
    fn numbers_into_vcc_lo() {
        let w = [
            0xbeb10305,
            0x876a8731,
            0x81eb6a88,
            0x90316b31,
            0x7e1c0231,
            0xbf810000,
        ];
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("= bb_user(1) & 7u;") && h.contains("= 8u - s106;") && h.contains("= bb_user(1) >> (s107 & 31u);") && h.contains("v14 = s49;"), "{h}");
        compiles("numbers_and", &h);
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_AND_B32: s49 holds User(1) where a lane mask is read"), "{e}");
        let c = [
            0xbed60305,
            0xbf008006,
            0x856a56ff, 0x38d1b717,
            0xd5080065, 0x0001e86a,
            0xbf810000,
        ];
        let h = run(&c, [48, 1, 1], true).unwrap();
        assert!(h.contains("= scc != 0u ? 953267991u : bb_user(1);") && h.contains("v101 = asuint(asfloat(s106) * 2.0f);"), "{h}");
        compiles("numbers_cselect", &h);
        let e = super::without(|| run(&c, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_CSELECT_B32: lane mask operand Literal(953267991) is not written yet"), "{e}");
        assert!(run(&w, [64, 1, 1], false).is_err());
    }

    #[test]
    fn an_inline_constant_as_a_lane_mask() {
        let w = [
            0x7e220300,
            0x7e3a0301,
            0x7c022280,
            0x870cc26a,
            0xd5010012, 0x00323a80,
            0xbf810000,
        ];
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("lm1 = (lm0 && (((4294967294u >> (bb_gidx % 32u)) & 1u) != 0u));") && h.contains("v18 = lm1 ? v29 : 0u;"), "{h}");
        compiles("const_mask", &h);
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_AND_B32: lane mask operand Int(-2) is not written yet"), "{e}");
        let m = [
            0x7e220300,
            0x7c022280,
            0x876a876a,
            0xbf810000,
        ];
        let h = run(&m, [48, 1, 1], true).unwrap();
        assert!(h.contains("(lm0 && (((7u >> (bb_gidx % 32u)) & 1u) != 0u))"), "{h}");
        assert!(run(&w, [64, 1, 1], false).is_err());
    }

    fn loop_words() -> Vec<u32> {
        vec![
            0x7e060300,
            0xbe890305,
            0xbf018004,
            0xbf84000a,
            0xbf018006,
            0xbf840006,
            0x8014c109,
            0x4a060682,
            0xbf030981,
            0xbf850005,
            0xbe890314,
            0xbf82fffa,
            0x7e060280,
            0xbf820001,
            0x7e060280,
            0x7e260303,
            0xbf810000,
        ]
    }

    #[test]
    fn a_loop_left_to_where_the_enclosing_region_goes_on() {
        let w = loop_words();
        for (group, wave32) in [([64, 1, 1], false), ([48, 1, 1], true)] {
            let h = run(&w, group, wave32).unwrap();
            assert!(h.matches("} else {
    v3 = 0u;").count() == 2 && h.contains("v3 = 2u + v3;") && h.contains("    }
    v19 = v3;"), "{h}");
            compiles("loop_to_end", &h);
            let e = super::without(|| run(&w, group, wave32)).unwrap_err();
            assert!(e.contains("a jump out of more than one loop is not written yet"), "{e}");
        }
        let mut o = w.clone();
        o[9] = 0xbf850006;
        let e = run(&o, [64, 1, 1], false).unwrap_err();
        assert!(e.contains("a jump out of more than one loop is not written yet"), "{e}");
    }

    fn spread_words() -> Vec<u32> {
        vec![
            0x7e220300,
            0xbe92037e,
            0xbeab0305,
            0x7c022280,
            0x87577e6a,
            0x89572b57,
            0x10f07b78,
            0x10ea8575,
            0x10f28179,
            0x892b2b57,
            0x56f0d956,
            0x89572b57,
            0xbefe032b,
            0x7e1c0257,
            0xbefe0312,
            0xbf810000,
        ]
    }

    #[test]
    fn three_xors_with_instructions_between_exchange_a_mask_and_a_number() {
        let w = spread_words();
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("exchange s87 and s43") && h.contains("v14 = bb_user(1);") && h.contains("v120 = asuint(asfloat(v120) * asfloat(v61));"), "{h}");
        let (m, x) = (h.find("v121 = ").unwrap(), h.find("three S_XORs").unwrap());
        assert!(m < x, "{h}");
        compiles("xor_spread", &h);
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_XOR_B32: s43 holds User(1) where a lane mask is read"), "{e}");
        let mut r = w.clone();
        r[6] = 0x10f07a2b;
        assert!(run(&r, [48, 1, 1], true).is_err());
        let mut c = w.clone();
        c[10] = 0xbee703fd;
        assert!(run(&c, [48, 1, 1], true).is_err());
        let mut a = w.clone();
        a[10] = 0xbed70305;
        assert!(run(&a, [48, 1, 1], true).is_err());
        let mut two = w.clone();
        two[11] = 0xbf800000;
        assert!(run(&two, [48, 1, 1], true).is_err());
        let mut five = w.clone();
        five.splice(12..12, [0x892b2b57, 0x89572b57]);
        let e = run(&five, [48, 1, 1], true).unwrap_err();
        assert!(e.contains("S_XOR_B32: s87 holds User(1) where a lane mask is read"), "{e}");
    }

    #[test]
    fn three_xors_exchange_a_mask_and_a_run_time_value_in_vcc_hi() {
        let w = [
            0x7e220300,
            0xbe92037e,
            0x806b0605,
            0x7c022280,
            0x87637e6a,
            0x896b636b,
            0x8963636b,
            0x896b636b,
            0x7e1c0263,
            0xbefe036b,
            0x7e220301,
            0xbefe0312,
            0xbf810000,
        ];
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("exchange s107 and s99") && h.contains("v14 = s99;") && h.contains("if (bb_ex) {"), "{h}");
        compiles("xor_vcc_hi", &h);
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_XOR_B32: lane mask operand VccHi is not written yet"), "{e}");
        assert!(run(&w, [64, 1, 1], false).is_err());
    }

    #[test]
    fn vcc_lo_as_the_offset_register_of_a_buffer_load() {
        let w = [
            0x806a06ff, 0x00000108,
            0xf4201ac2, 0xd4000000,
            0x7e1c026b,
            0xbf810000,
        ];
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("s107 = r0.Load(") && h.contains(" + (bb_user(2) * 1u + 264u)") && h.contains("v14 = s107;"), "{h}");
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_BUFFER_LOAD_DWORD with offset register 106 is not written yet"), "{e}");
        let mut m = w.to_vec();
        m.splice(0..2, [0x7c020080]);
        let e = run(&m, [48, 1, 1], true).unwrap_err();
        assert!(e.contains("with offset register 106"), "{e}");
        assert!(run(&w, [64, 1, 1], false).is_err());
    }

    #[test]
    fn a_bit_field_mask_of_constants_into_exec() {
        let w = [
            0x7e1c0300,
            0x927e9090,
            0x7e1c0301,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], true).unwrap();
        assert!(h.contains("4294901760u >> (bb_gidx % 32u)") && h.contains("if (bb_ex) {"), "{h}");
        compiles("bfm_exec", &h);
        let e = super::without(|| run(&w, [64, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_BFM_B32 into special register 126 is not written yet"), "{e}");
        assert!(run(&w, [48, 1, 1], true).is_err());
        assert!(run(&w, [64, 1, 1], false).is_err());
    }

    #[test]
    fn the_highest_lane_of_a_lane_mask_in_wave64_code() {
        let w = [
            0x7e220300,
            0x7c222280,
            0xbe9a167e,
            0x819a1abf,
            0x7e1c021a,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], false).unwrap();
        assert!(h.contains("bb_x2(bb_gidx, bb_ballot(bb_ex), 0u)") && h.contains(".z != 0u ? 31u - firstbithigh(") && h.contains(".x != 0u ? 63u - firstbithigh("), "{h}");
        compiles("flbit", &h);
        let e = super::without(|| run(&w, [64, 1, 1], false)).unwrap_err();
        assert!(e.contains("S_FLBIT_I32_B64 on a lane mask is not written yet"), "{e}");
        assert!(run(&w, [48, 1, 1], false).is_err());
        assert!(run(&w, [64, 1, 1], true).is_err());
    }

    #[test]
    fn scc_kept_in_vcc_hi() {
        let w = [
            0x7ed40300,
            0xbf008006,
            0xbeeb03fd,
            0x7c08d4f2,
            0xbf01806b,
            0x85140605,
            0x7e1c0214,
            0xbf810000,
        ];
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("s107 = scc;") && h.contains("scc = (int(s107) != int(0u)) ? 1u : 0u;"), "{h}");
        compiles("scc_vcc_hi", &h);
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_CMP_LG_I32: s107 holds Unknown where a value is read"), "{e}");
        assert!(run(&w, [64, 1, 1], false).is_err());
    }

    #[test]
    fn three_xors_exchange_two_numbers_through_vcc_lo() {
        let w = [
            0x806a0605,
            0xbedd0304,
            0x896a5d6a,
            0x895d5d6a,
            0x896a5d6a,
            0x7e1c025d,
            0x7e1e026a,
            0xbf810000,
        ];
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("exchange s106 and s93") && h.contains("v15 = bb_user(0);") && h.contains("s93 = t") && h.contains("v14 = s93;"), "{h}");
        compiles("xor_vcc_numbers", &h);
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_XOR_B32") && e.contains("where a lane mask is read"), "{e}");
        assert!(run(&w, [64, 1, 1], false).is_err());
    }

    #[test]
    fn three_xors_exchange_a_number_and_a_register_nothing_is_known_of() {
        let w = [
            0xbee20305,
            0x89636263,
            0x89626263,
            0x89636263,
            0x7e1c0263,
            0xbf810000,
        ];
        for (group, wave32) in [([48, 1, 1], true), ([64, 1, 1], false)] {
            let h = run(&w, group, wave32).unwrap();
            assert!(h.contains("exchange s99 and s98") && h.contains("v14 = bb_user(1);"), "{h}");
            compiles("xor_unknown", &h);
            let e = super::without(|| run(&w, group, wave32)).unwrap_err();
            assert!(e.contains("s99 holds Unknown where a value is read"), "{e}");
            let mut r = w.to_vec();
            r.insert(5, 0x7e1e0262);
            let e = run(&r, group, wave32).unwrap_err();
            assert!(e.contains("s98 holds Unknown"), "{e}");
            let s = [0xbee20305, 0x89626362, 0x89636362, 0x89626362, 0x85140605, 0x7e1c0214, 0xbf810000];
            assert!(run(&s, group, wave32).is_err());
            let s = [0xbee20305, 0x89636263, 0x89626263, 0x89636263, 0x85140605, 0x7e1c0214, 0xbf810000];
            let h = run(&s, group, wave32).unwrap();
            assert!(h.contains("scc = (bb_user(1)) != 0u ? 1u : 0u;"), "{h}");
            compiles("xor_unknown_scc", &h);
        }
    }

    #[test]
    fn the_highest_lane_of_a_lane_mask_in_wave32_code() {
        let w = [
            0x7e220300,
            0x7c222280,
            0xbe9f157e,
            0x819f1f9f,
            0x7e1c021f,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], true).unwrap();
        assert!(h.contains(" = bb_ballot(bb_ex);") && h.contains("s31 = (t") && h.contains(" == 0u ? 0xFFFFFFFFu : 31u - firstbithigh(t"), "{h}");
        compiles("flbit32", &h);
        let e = super::without(|| run(&w, [64, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_FLBIT_I32_B32: operand ExecLo is not written yet"), "{e}");
        assert!(run(&w, [48, 1, 1], true).is_err());
        let mut n = w;
        n[2] = 0xbe9f1505;
        let h = run(&n, [64, 1, 1], true).unwrap();
        assert!(h.contains("31u - firstbithigh(bb_user(1))"), "{h}");
    }

    #[test]
    fn vcc_hi_as_the_offset_register_of_a_descriptor_load() {
        let w = [
            0xbe890380,
            0xbe880305,
            0x7e280500,
            0x8f6b8514,
            0xf4080f04, 0xd6000000,
            0xbf8cc07f,
            0xf420079e, 0xfa000000,
            0xbf8cc07f,
            0x7e02021e,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], true).unwrap();
        assert!(h.contains("bb_dyn0 = ") && h.contains("+ uint64_t(s107);"), "{h}");
        compiles("vcc_hi_desc_run", &h);
        let e = super::without(|| run(&w, [64, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_LOAD_DWORDX4 with offset register 107 is not written yet"), "{e}");
        let mut s = w;
        s[3] = 0x8f148514;
        s[5] = 0x28000000;
        let hs = run(&s, [64, 1, 1], true).unwrap();
        assert!(hs.contains("bb_dyn0 = ") && hs.contains("+ uint64_t(s20);"), "{hs}");
        let mut d = w;
        d[3] = 0x8f6b8506;
        let hd = run(&d, [64, 1, 1], true).unwrap();
        assert!(!hd.contains("bb_dyn0 = "), "{hd}");
        compiles("vcc_hi_desc_draw", &hd);
        assert!(run(&w, [64, 1, 1], false).is_err());
    }

    #[test]
    fn a_pair_of_wave32_masks_copied_out_of_vcc() {
        let w = vec![
            0x7e220300,
            0x7e240301,
            0x7c022280,
            0xd401006b, 0x00022480,
            0xbe94046a,
            0xd501000e, 0x00560280,
            0xd501000f, 0x00520280,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], true).unwrap();
        assert!(h.contains("lm0 = ") && h.contains("lm1 = ") && h.contains("v14 = lm1 ? v1 : 0u;") && h.contains("v15 = lm0 ? v1 : 0u;"), "{h}");
        compiles("mov64_masks", &h);
        let e = super::without(|| run(&w, [64, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_MOV_B64 from VCC holding Mask("), "{e}");
        let mut v = w.clone();
        v.splice(3..5, [0x806b0605]);
        v.splice(5..7, [0x7e1c0215]);
        let h = run(&v, [64, 1, 1], true).unwrap();
        assert!(h.contains("s21 = s107;") && h.contains("v14 = s21;") && h.contains("v15 = lm0 ? v1 : 0u;"), "{h}");
        compiles("mov64_mask_value", &h);
        let e = super::without(|| run(&v, [64, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_MOV_B64 from VCC holding Mask(0):Value"), "{e}");
    }

    #[test]
    fn other_contents_of_vcc_hi_stay_refused() {
        assert!(run(&words(), [64, 1, 1], false).is_err());
        let mut w = words();
        w.drain(2..5);
        let e = run(&w, [48, 1, 1], true).unwrap_err();
        assert!(e.contains("VccHi"), "{e}");
    }
}
