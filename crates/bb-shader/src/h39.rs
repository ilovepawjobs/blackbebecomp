
use super::{branch_target, is_branch, At, Error, PathEnd, Stage, Tx, S};
use crate::decode::{Instr, Operand};
use std::cell::Cell;

thread_local! {
    static OFF: Cell<bool> = const { Cell::new(false) };
}

fn on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !OFF.with(|o| o.get()) && !*ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H39_OFF").is_some())
}

#[cfg(test)]
fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

fn shape(code: &[Instr], index: &At, b: usize, t: usize, wave32: bool) -> Option<usize> {
    let (br, nand) = (code.get(b)?, code.get(t)?);
    if br.name != "S_CBRANCH_EXECZ" || t <= b + 1 || branch_target(index, br) != Some(t) {
        return None;
    }
    if nand.name != if wave32 { "S_NAND_B32" } else { "S_NAND_B64" } {
        return None;
    }
    let x = match (nand.src(7, 0), nand.src(15, 8)) {
        (Operand::Sgpr(x), Operand::ExecLo) | (Operand::ExecLo, Operand::Sgpr(x)) => x as usize,
        _ => return None,
    };
    let width = if wave32 { 1 } else { 2 };
    if nand.bits(22, 16) as usize != x || x + width > 106 {
        return None;
    }
    if code[b + 1..t].iter().any(|i| is_branch(i.name)) {
        return None;
    }
    if code.iter().enumerate().any(|(q, i)| q != b && is_branch(i.name) && branch_target(index, i).is_some_and(|j| j > b && j <= t)) {
        return None;
    }
    Some(x)
}

fn swap_shape(code: &[Instr], index: &At, k: usize) -> Option<(usize, usize, usize)> {
    let i = code.get(k)?;
    let w = match i.name {
        "S_XOR_B32" => 1,
        "S_XOR_B64" => 2,
        _ => return None,
    };
    let (i1, i2) = (code.get(k + 1)?, code.get(k + 2)?);
    if i1.name != i.name || i2.name != i.name {
        return None;
    }
    let (a, b) = match (i.src(7, 0), i.src(15, 8)) {
        (Operand::Sgpr(a), Operand::Sgpr(b)) => (a as usize, b as usize),
        _ => return None,
    };
    let a = if i.bits(22, 16) as usize == a { a } else { return None };
    let pair = |x: &Instr| match (x.src(7, 0), x.src(15, 8)) {
        (Operand::Sgpr(p), Operand::Sgpr(q)) => (p as usize, q as usize) == (a, b) || (p as usize, q as usize) == (b, a),
        _ => false,
    };
    if !(pair(i1) && pair(i2) && i1.bits(22, 16) as usize == b && i2.bits(22, 16) as usize == a) {
        return None;
    }
    if a.abs_diff(b) < w || a + w > 106 || b + w > 106 {
        return None;
    }
    if code.iter().any(|x| is_branch(x.name) && branch_target(index, x).is_some_and(|j| j == k + 1 || j == k + 2)) {
        return None;
    }
    Some((a, b, w))
}

impl Tx {
    fn h39_wave32(&self) -> bool {
        on() && self.wave32 && self.stage == Stage::Compute
    }

    pub(super) fn h39_mask_slot(&self) -> bool {
        self.h39_wave32()
    }

    pub(super) fn h39_vcc_dest(&self, d: u32) -> bool {
        (self.h39_wave32() || self.h45_vcc(d)) && (d == 106 || d == 107)
    }

    pub(super) fn h39_vcc_copy(&mut self, d: u32, src: Operand) -> bool {
        if !(self.h39_wave32() || self.h45_vcc(106)) || d >= 106 {
            return false;
        }
        let n = match src {
            Operand::VccLo => 106,
            Operand::VccHi => 107,
            _ => return false,
        };
        match self.s[n].clone() {
            S::Value => {
                self.sgprs_used = self.sgprs_used.max(n as u32 + 1);
                self.line(format!("s{d} = s{n};"));
                self.declare_s(d);
                true
            }
            v @ (S::Const(_) | S::User(_) | S::Lin { .. } | S::UserOr { .. } | S::Group(_)) => {
                self.sset(d, v);
                true
            }
            _ => false,
        }
    }

    pub(super) fn h39_xor_swap(&mut self, code: &[Instr], index: &At, k: usize) -> Result<bool, Error> {
        if !on() || self.stage != Stage::Compute {
            return Ok(false);
        }
        let Some((a, b, w)) = swap_shape(code, index, k) else { return Ok(false) };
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
        if !refused {
            return Ok(false);
        }
        let live = self.scc_live.contains(&code[k + 2].at);
        let readable = |v: &S| number(v) || matches!(v, S::Const(_) | S::Value);
        let scc_mask = match &vb[0] {
            S::Mask(id) if (self.wave32 && w == 1) || (!self.wave32 && pair(&vb)) => Some(*id),
            _ => None,
        };
        if live && scc_mask.is_none() && !vb.iter().all(readable) {
            return Ok(false);
        }
        for i in &code[k..k + 3] {
            self.lane_checks(i)?;
            self.h23_write(i);
        }
        self.line(format!("// +{:#x}: three S_XORs exchange s{a} and s{b}", code[k].at));
        let mut temps: Vec<Vec<Option<String>>> = Vec::new();
        for (q, (base, v)) in [(a, &va), (b, &vb)].into_iter().enumerate() {
            let mut ts = Vec::new();
            for (j, x) in v.iter().enumerate() {
                if matches!(x, S::Value | S::Group(_)) {
                    let e = self.u(Operand::Sgpr((base + j) as u8))?;
                    let t = format!("t{}_{q}{j}", code[k].at);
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
        for i in &code[k..k + 3] {
            self.h24_after(i);
        }
        Ok(true)
    }

    pub(super) fn h39_nand_skipped(&mut self, code: &[Instr], index: &At, b: usize, t: usize, m: u32) {
        if !on() || self.stage != Stage::Compute || self.discarding != 0 {
            return;
        }
        let Some(x) = shape(code, index, b, t, self.wave32) else { return };
        if !(self.masked && self.ex_id == Some(m) && !self.ex_poison) {
            return;
        }
        if !self.wave32 || self.s[x] != S::Diverged {
            return;
        }
        let Some((_, end)) = self.h26.last.iter().find(|(n, _)| *n == x).cloned() else { return };
        if matches!(end, S::Value | S::Const(_)) {
            self.s[x] = end;
        }
    }

    pub(super) fn h39_nand_join(&self, code: &[Instr], index: &At, b: usize, t: usize, plain: bool, then: &PathEnd, here: PathEnd) -> PathEnd {
        if !on() || self.stage != Stage::Compute || !plain || self.discarding != 0 {
            return here;
        }
        let Some(x) = shape(code, index, b, t, self.wave32) else { return here };
        let same_ex = then.ex.masked == here.ex.masked && then.ex.ex_id == here.ex.ex_id && !then.ex.ex_poison && !here.ex.ex_poison && here.ex.masked;
        if !same_ex {
            return here;
        }
        let width = if self.wave32 { 1 } else { 2 };
        let readable = match &then.s[x] {
            S::Value | S::Const(_) => self.wave32 || matches!(then.s[x + 1], S::Value | S::Const(_)),
            S::Mask(_) => self.mask_in(&then.s, x).is_some() && self.facts_in(&then.s, x).known.is_none(),
            _ => false,
        };
        let carried = |v: &S| matches!(v, S::Const(_) | S::Value | S::User(_) | S::Lin { .. } | S::UserOr { .. } | S::Group(_));
        let would_join = (0..width).all(|k| carried(&here.s[x + k]) && carried(&then.s[x + k])) || here.s[x..x + width] == then.s[x..x + width];
        if !readable || would_join {
            return here;
        }
        let mut here = here;
        for k in 0..width {
            here.s[x + k] = then.s[x + k].clone();
        }
        here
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
        let file = std::env::temp_dir().join(format!("bb_h39_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn words() -> Vec<u32> {
        vec![
            0x7e220300,
            0x7e1c0300,
            0xbe92037e,
            0x7c222280,
            0xbf880002,
            0xbf0a8308,
            0x851c80c1,
            0x8c1c7e1c,
            0xbefe0312,
            0x877e7e1c,
            0x101c230e,
            0xbefe0312,
            0xbf810000,
        ]
    }

    #[test]
    fn nand_at_the_target_of_the_jump_per_thread() {
        let w = words();
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("lm2 = !((((s28 >> (bb_gidx % 32u)) & 1u) != 0u) && bb_ex);") && !h.contains("WaveActiveAnyTrue("), "{h}");
        compiles("per_thread", &h);
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_NAND_B32: s28 holds Diverged where a lane mask is read"), "{e}");
    }

    #[test]
    fn three_xors_exchange_a_mask_and_a_number() {
        let w = [
            0x7e220300,
            0x7e1c0300,
            0xbe92037e,
            0x7c022280,
            0x871c7e6a,
            0x891c051c,
            0x8905051c,
            0x891c051c,
            0xbefe0305,
            0x7e1c021c,
            0xbefe0312,
            0xbf810000,
        ];
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("three S_XORs exchange s28 and s5") && h.contains("v14 = bb_user(1);"), "{h}");
        compiles("xor_swap", &h);
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("S_XOR_B32: s5 holds User(1) where a lane mask is read"), "{e}");
        let mut j = w.to_vec();
        j.insert(5, 0xbf850001);
        assert!(run(&j, [48, 1, 1], true).is_err());
        let mut two = w.to_vec();
        two[7] = 0xbf800000;
        assert!(run(&two, [48, 1, 1], true).is_err());
    }

    #[test]
    fn a_lane_mask_through_a_spill_slot_and_vcc() {
        let w = [
            0x7e220300,
            0x7e1c0300,
            0x7c022280,
            0x873f7e6a,
            0xd761008e, 0x00012c3f,
            0xb03f0000,
            0xd760004f, 0x00012d8e,
            0xd760006b, 0x00012d8e,
            0x876b6b4f,
            0xbeea3c6b,
            0x101c230e,
            0xbefe036a,
            0xbf810000,
        ];
        let h = run(&w, [48, 1, 1], true).unwrap();
        assert!(h.contains("if (bb_ex) {") && !h.contains("WaveActiveAnyTrue("), "{h}");
        compiles("mask_spill", &h);
        let e = super::without(|| run(&w, [48, 1, 1], true)).unwrap_err();
        assert!(e.contains("V_READLANE_B32"), "{e}");
        let n = [0xbeeb0305u32, 0xbec9036b, 0x7e1c0249, 0xbf810000];
        let h = run(&n, [48, 1, 1], true).unwrap();
        assert!(h.contains("v14 = bb_user(1);"), "{h}");
        assert!(super::without(|| run(&n, [48, 1, 1], true)).unwrap_err().contains("s73 holds Unknown"));
        assert!(run(&w, [64, 1, 1], false).is_err());
    }

    #[test]
    fn other_readers_at_the_target_stay_refused() {
        let mut w = words();
        w[7] = 0x8c1d7e1c;
        w[9] = 0x877e7e1d;
        assert!(run(&w, [48, 1, 1], true).is_err());
        let mut w = words();
        w[7] = 0x881c7e1c;
        assert!(run(&w, [48, 1, 1], true).is_err());
        let mut w = words();
        w.insert(7, 0x7c222280);
        w[4] = 0xbf880003;
        assert!(run(&w, [48, 1, 1], true).is_err());
        let mut w = words();
        w[3] = 0x7c022280;
        w[4] = 0xbf860002;
        assert!(run(&w, [48, 1, 1], true).is_err());
    }
}
