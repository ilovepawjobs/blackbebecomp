
use super::h4::{sgpr_writes, Wr};
use super::{branch_target, is_branch, Tx};
use crate::decode::{Format, Instr, Operand};
use std::collections::VecDeque;

const M: u64 = 0xFFFF_FFFF;
const W: i128 = 1 << 32;
const NS: usize = 106;
const NF: usize = 128;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Iv {
    pub lo: i64,
    pub hi: i64,
    pub tz: u32,
}

const TOP: Iv = Iv { lo: 0, hi: M as i64, tz: 0 };

fn tz_of(v: u64) -> u32 {
    if v & M == 0 { 32 } else { (v & M).trailing_zeros() }
}

fn top_tz(tz: u32) -> Iv {
    let tz = tz.min(32);
    let hi = if tz >= 32 { 0 } else { (M >> tz) << tz };
    Iv { lo: 0, hi: hi as i64, tz }
}

fn mk(lo: i128, hi: i128, tz: u32) -> Iv {
    if hi - lo >= W {
        return top_tz(tz);
    }
    let b = lo.rem_euclid(W);
    Iv { lo: b as i64, hi: (hi - (lo - b)) as i64, tz: tz.min(32) }
}

fn konst(v: u64) -> Iv {
    mk((v & M) as i128, (v & M) as i128, tz_of(v))
}

fn unsigned(v: Iv) -> Option<(i64, i64)> {
    (v.hi <= M as i64).then_some((v.lo, v.hi))
}

fn signed(v: Iv) -> Option<(i64, i64)> {
    let (lo, hi) = if v.lo >= 1 << 31 { (v.lo - (1 << 32), v.hi - (1 << 32)) } else { (v.lo, v.hi) };
    (hi < 1 << 31).then_some((lo, hi))
}

fn join(a: Iv, b: Iv) -> Iv {
    let tz = a.tz.min(b.tz);
    let mut best: Option<(i128, i128)> = None;
    for k in -1..=1i128 {
        let (lo, hi) = ((a.lo as i128).min(b.lo as i128 + k * W), (a.hi as i128).max(b.hi as i128 + k * W));
        if best.is_none_or(|(l, h)| hi - lo < h - l) {
            best = Some((lo, hi));
        }
    }
    let (lo, hi) = best.unwrap();
    mk(lo, hi, tz)
}

fn add(a: Iv, b: Iv) -> Iv {
    mk(a.lo as i128 + b.lo as i128, a.hi as i128 + b.hi as i128, a.tz.min(b.tz))
}

fn shl(a: Iv, s: u32) -> Iv {
    let s = s & 31;
    mk((a.lo as i128) << s, (a.hi as i128) << s, a.tz + s)
}

fn mul(a: Iv, b: Iv) -> Iv {
    let c = [a.lo as i128 * b.lo as i128, a.lo as i128 * b.hi as i128, a.hi as i128 * b.lo as i128, a.hi as i128 * b.hi as i128];
    mk(*c.iter().min().unwrap(), *c.iter().max().unwrap(), a.tz + b.tz)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Rel {
    Eq,
    Lg,
    Gt,
    Ge,
    Lt,
    Le,
}

impl Rel {
    fn not(self) -> Rel {
        match self {
            Rel::Eq => Rel::Lg,
            Rel::Lg => Rel::Eq,
            Rel::Gt => Rel::Le,
            Rel::Ge => Rel::Lt,
            Rel::Lt => Rel::Ge,
            Rel::Le => Rel::Gt,
        }
    }
    fn swap(self) -> Rel {
        match self {
            Rel::Gt => Rel::Lt,
            Rel::Ge => Rel::Le,
            Rel::Lt => Rel::Gt,
            Rel::Le => Rel::Ge,
            r => r,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Cond {
    reg: usize,
    rel: Rel,
    c: u32,
    signed: bool,
}

impl Cond {
    fn not(self) -> Cond {
        Cond { rel: self.rel.not(), ..self }
    }
}

#[derive(Clone, PartialEq, Debug, Default)]
struct Fact {
    wide: bool,
    conds: Vec<Cond>,
}

#[derive(Clone, PartialEq, Debug)]
struct St {
    r: Vec<Iv>,
    scc_t: Vec<Cond>,
    scc_f: Vec<Cond>,
    nz: Vec<Option<Fact>>,
    facts_on: bool,
}

fn cut(v: Iv, rel: Rel, c: u32, sgn: bool) -> Option<Iv> {
    let eqlike = matches!(rel, Rel::Eq | Rel::Lg);
    let (lo, hi, c) = if eqlike {
        match (unsigned(v), signed(v)) {
            (Some((l, h)), _) => (l, h, c as i64),
            (None, Some((l, h))) => (l, h, c as i32 as i64),
            _ => return Some(v),
        }
    } else if sgn {
        match signed(v) {
            Some((l, h)) => (l, h, c as i32 as i64),
            None => return Some(v),
        }
    } else {
        match unsigned(v) {
            Some((l, h)) => (l, h, c as i64),
            None => return Some(v),
        }
    };
    let (lo, hi) = match rel {
        Rel::Lt => (lo, hi.min(c - 1)),
        Rel::Le => (lo, hi.min(c)),
        Rel::Gt => (lo.max(c + 1), hi),
        Rel::Ge => (lo.max(c), hi),
        Rel::Eq => (lo.max(c), hi.min(c)),
        Rel::Lg => {
            if lo == c && hi == c {
                return None;
            } else if lo == c {
                (lo + 1, hi)
            } else if hi == c {
                (lo, hi - 1)
            } else {
                (lo, hi)
            }
        }
    };
    let m = 1i64 << v.tz.min(32);
    let (lo, hi) = ((lo + m - 1).div_euclid(m) * m, hi.div_euclid(m) * m);
    (lo <= hi).then(|| mk(lo as i128, hi as i128, v.tz))
}

#[derive(Clone, Copy)]
enum Map {
    Shl(u32),
    Add(u32),
}

fn transport(c: Cond, old: Iv, g: Map) -> Option<Cond> {
    let eqlike = matches!(c.rel, Rel::Eq | Rel::Lg);
    let readings: &[bool] = if eqlike { &[false, true] } else if c.signed { &[true] } else { &[false] };
    for &sg in readings {
        let Some((lo, hi)) = if sg { signed(old) } else { unsigned(old) }.map(|(l, h)| (l as i128, h as i128)) else { continue };
        let (blo, bhi): (i128, i128) = if sg { (-(1 << 31), (1 << 31) - 1) } else { (0, M as i128) };
        let cv: i128 = if sg { c.c as i32 as i128 } else { c.c as i128 };
        let inb = |x: i128| blo <= x && x <= bhi;
        let ok = |nc: i128| Some(Cond { c: nc as i64 as u32, signed: if eqlike { c.signed } else { sg }, ..c });
        match g {
            Map::Shl(s) => {
                let s = s & 31;
                let (l2, h2, c2) = (lo << s, hi << s, cv << s);
                if inb(l2) && inb(h2) && inb(c2) {
                    return ok(c2);
                }
            }
            Map::Add(k) => {
                for delta in [k as i128, k as i128 - W] {
                    let (l2, h2, c2) = (lo + delta, hi + delta, cv + delta);
                    if inb(l2) && inb(h2) && inb(c2) {
                        return ok(c2);
                    }
                }
            }
        }
    }
    None
}

fn cmp_of(name: &str) -> Option<(Rel, bool)> {
    let rest = name.strip_prefix("S_CMP_")?;
    let (r, t) = rest.split_once('_')?;
    let rel = match r {
        "EQ" => Rel::Eq,
        "LG" => Rel::Lg,
        "GT" => Rel::Gt,
        "GE" => Rel::Ge,
        "LT" => Rel::Lt,
        "LE" => Rel::Le,
        _ => return None,
    };
    match t {
        "I32" => Some((rel, true)),
        "U32" => Some((rel, false)),
        _ => None,
    }
}

fn opk(o: Operand) -> Option<u64> {
    match o {
        Operand::Int(v) => Some(v as u32 as u64),
        Operand::Literal(l) => Some(l as u64),
        _ => None,
    }
}

fn freg(o: Operand) -> Option<usize> {
    match o {
        Operand::Sgpr(m) => Some(m as usize),
        Operand::VccLo => Some(106),
        Operand::ExecLo => Some(126),
        _ => None,
    }
}

fn meet(a: &[Cond], b: &[Cond]) -> Vec<Cond> {
    a.iter().filter(|c| b.contains(c)).copied().collect()
}

impl St {
    fn top(facts_on: bool) -> St {
        St { r: vec![TOP; NS], scc_t: vec![], scc_f: vec![], nz: vec![None; NF], facts_on }
    }

    fn val(&self, o: Operand) -> Iv {
        match o {
            Operand::Sgpr(m) if (m as usize) < NS => self.r[m as usize],
            o => opk(o).map(konst).unwrap_or(TOP),
        }
    }

    fn facts(&self, o: Operand, wide: bool) -> Vec<Cond> {
        let Some(r) = freg(o) else { return vec![] };
        let at = |k: usize| self.nz.get(k).cloned().flatten();
        match at(r) {
            Some(f) if f.wide || !wide => f.conds,
            _ if !wide && r > 0 => match at(r - 1) {
                Some(f) if f.wide => f.conds,
                _ => vec![],
            },
            _ => vec![],
        }
    }

    fn kill_map(&mut self, r: u32, g: Option<(Map, Iv)>) {
        let r = r as usize;
        if r < NF {
            self.nz[r] = None;
            if r > 0 && self.nz[r - 1].as_ref().is_some_and(|f| f.wide) {
                self.nz[r - 1] = None;
            }
        }
        let fix = |v: &mut Vec<Cond>| {
            *v = v.iter().filter_map(|c| if c.reg != r { Some(*c) } else { g.and_then(|(g, old)| transport(*c, old, g)) }).collect();
        };
        fix(&mut self.scc_t);
        fix(&mut self.scc_f);
        for f in self.nz.iter_mut() {
            if let Some(x) = f {
                fix(&mut x.conds);
                if x.conds.is_empty() {
                    *f = None;
                }
            }
        }
    }

    fn kill(&mut self, r: u32) {
        self.kill_map(r, None);
    }

    fn set(&mut self, d: u32, v: Iv) {
        self.kill(d);
        if (d as usize) < NS {
            self.r[d as usize] = v;
        }
    }

    fn fact(&mut self, d: u32, wide: bool, conds: Vec<Cond>) {
        if !self.facts_on {
            return;
        }
        let conds: Vec<Cond> = conds.into_iter().filter(|c| c.reg != d as usize && !(wide && c.reg == d as usize + 1)).collect();
        if (d as usize) < NF && !conds.is_empty() && !(wide && d as usize + 1 >= NF) {
            self.nz[d as usize] = Some(Fact { wide, conds });
        }
    }

    fn step(&mut self, i: &Instr) {
        let salu = matches!(i.format, Format::Sop1 | Format::Sop2 | Format::Sopk | Format::Sopc)
            && !matches!(i.name, "S_MOV_B32" | "S_MOV_B64" | "S_MOVK_I32" | "S_GETPC_B64" | "S_CSELECT_B32" | "S_CSELECT_B64");
        let d = i.bits(22, 16);
        let (o0, o1) = (i.src(7, 0), i.src(15, 8));
        let (a, b) = (self.val(o0), self.val(o1));
        let (st, sf) = (self.scc_t.clone(), self.scc_f.clone());
        let nonzero = |o: Operand| opk(o).is_some_and(|v| v != 0);
        let and_facts: Vec<Cond> = if i.format == Format::Sop2 && matches!(i.name, "S_AND_B32" | "S_AND_B64") {
            let wide = i.name.ends_with("B64");
            let mut c = self.facts(o0, wide);
            c.extend(self.facts(o1, wide).into_iter().filter(|x| !c.contains(x)).collect::<Vec<_>>());
            c.into_iter().filter(|x| x.reg != d as usize && !(i.name.ends_with("B64") && x.reg == d as usize + 1)).collect()
        } else {
            Vec::new()
        };
        let zero = |o: Operand| opk(o) == Some(0);
        let v = match (i.format, i.name) {
            (Format::Sop1, "S_MOV_B32") if o0 == Operand::Scc => Some(Iv { lo: 0, hi: 1, tz: 0 }),
            (Format::Sop1, "S_MOV_B32") => Some(a),
            (Format::Sopk, "S_MOVK_I32") => Some(konst(i.bits(15, 0) as u16 as i16 as i32 as u32 as u64)),
            (Format::Sop2, "S_CSELECT_B32") => Some(join(a, b)),
            (Format::Sop2, "S_ADD_U32" | "S_ADD_I32") => Some(add(a, b)),
            (Format::Sop2, "S_LSHL1_ADD_U32") => Some(add(shl(a, 1), b)),
            (Format::Sop2, "S_LSHL2_ADD_U32") => Some(add(shl(a, 2), b)),
            (Format::Sop2, "S_LSHL3_ADD_U32") => Some(add(shl(a, 3), b)),
            (Format::Sop2, "S_LSHL4_ADD_U32") => Some(add(shl(a, 4), b)),
            (Format::Sop2, "S_MUL_I32") => Some(mul(a, b)),
            (Format::Sop2, "S_LSHL_B32") => Some(match opk(o1) {
                Some(s) => shl(a, s as u32),
                None => TOP,
            }),
            (Format::Sop2, "S_LSHR_B32") => Some(match (opk(o1), unsigned(a)) {
                (Some(s), Some((lo, hi))) => {
                    let s = s as u32 & 31;
                    mk((lo >> s) as i128, (hi >> s) as i128, a.tz.saturating_sub(s))
                }
                (Some(s), None) => mk(0, (M >> (s & 31)) as i128, 0),
                _ => TOP,
            }),
            (Format::Sop2, "S_AND_B32") => Some(if a.lo == a.hi && b.lo == b.hi {
                konst((a.lo & b.lo) as u64)
            } else {
                let h = |v: Iv| unsigned(v).map(|x| x.1).unwrap_or(M as i64);
                mk(0, h(a).min(h(b)) as i128, a.tz.max(b.tz))
            }),
            _ => None,
        };
        if salu {
            self.scc_t.clear();
            self.scc_f.clear();
        }
        let same = |o: Operand| o == Operand::Sgpr(d as u8) && (d as usize) < NS;
        let map = match (i.format, i.name) {
            (Format::Sop2, "S_LSHL_B32") if same(o0) => opk(o1).map(|k| (Map::Shl(k as u32), a)),
            (Format::Sop2, "S_ADD_U32" | "S_ADD_I32") if same(o0) => opk(o1).map(|k| (Map::Add(k as u32), a)),
            (Format::Sop2, "S_ADD_U32" | "S_ADD_I32") if same(o1) => opk(o0).map(|k| (Map::Add(k as u32), b)),
            _ => None,
        };
        match v {
            Some(v) if map.is_some() => {
                self.kill_map(d, map);
                self.r[d as usize] = v;
            }
            Some(v) => self.set(d, v),
            None => {
                let w = if i.format == Format::Sop1 && (i.name.contains("SAVEEXEC") || i.name.contains("WREXEC")) {
                    self.kill(126);
                    self.kill(127);
                    Wr::Range(d, d + u32::from(i.name.ends_with("_B64")))
                } else if i.format == Format::Vop3a && i.op < 256 && i.name.starts_with("V_CMPX") {
                    self.kill(126);
                    self.kill(127);
                    let sd = i.bits(7, 0);
                    Wr::Range(sd, sd + 1)
                } else {
                    sgpr_writes(i)
                };
                match w {
                    Wr::None => {}
                    Wr::Range(lo, hi) => {
                        for r in lo..=hi {
                            self.set(r, TOP);
                        }
                    }
                    Wr::All => *self = St::top(self.facts_on),
                }
            }
        }
        match (i.format, i.name) {
            (Format::Sop1, "S_MOV_B32") if o0 == Operand::Scc => self.fact(d, false, st),
            (Format::Sop2, "S_CSELECT_B32" | "S_CSELECT_B64") => {
                let wide = i.name.ends_with("B64");
                if nonzero(o0) && zero(o1) {
                    self.fact(d, wide, st);
                } else if zero(o0) && nonzero(o1) {
                    self.fact(d, wide, sf);
                }
            }
            (Format::Sop2, "S_AND_B32" | "S_AND_B64") => {
                self.fact(d, i.name.ends_with("B64"), and_facts.clone());
                self.scc_t = and_facts;
            }
            _ => {}
        }
        if i.format == Format::Sopc {
            if let Some((rel, sgn)) = cmp_of(i.name) {
                let mut t = Vec::new();
                match (o0, o1) {
                    (Operand::Sgpr(m), o) if (m as usize) < NS && opk(o).is_some() => t.push(Cond { reg: m as usize, rel, c: opk(o).unwrap() as u32, signed: sgn }),
                    (o, Operand::Sgpr(m)) if (m as usize) < NS && opk(o).is_some() => t.push(Cond { reg: m as usize, rel: rel.swap(), c: opk(o).unwrap() as u32, signed: sgn }),
                    _ => {}
                }
                let mut f: Vec<Cond> = t.iter().map(|c| c.not()).collect();
                if rel == Rel::Lg || rel == Rel::Eq {
                    let r = match (o0, o1) {
                        (x, y) if zero(y) => Some(x),
                        (x, y) if zero(x) => Some(y),
                        _ => None,
                    };
                    if let Some(r) = r {
                        let rf = self.facts(r, false);
                        if rel == Rel::Lg { t.extend(rf) } else { f.extend(rf) }
                    }
                }
                self.scc_f = f;
                self.scc_t = t;
            }
        }
    }
}

impl St {
    fn with(&self, conds: &[Cond]) -> Option<St> {
        let mut s = self.clone();
        for c in conds {
            s.r[c.reg] = cut(s.r[c.reg], c.rel, c.c, c.signed)?;
        }
        Some(s)
    }

    fn join_in(&mut self, o: &St, grown: &mut [u8]) -> bool {
        let mut ch = false;
        for r in 0..NS {
            let u = join(self.r[r], o.r[r]);
            if u != self.r[r] {
                grown[r] = grown[r].saturating_add(1);
                self.r[r] = if grown[r] > 64 { TOP } else { u };
                ch = true;
            }
        }
        for (mine, theirs) in [(&mut self.scc_t, &o.scc_t), (&mut self.scc_f, &o.scc_f)] {
            let m = meet(mine, theirs);
            if m.len() != mine.len() {
                *mine = m;
                ch = true;
            }
        }
        for k in 0..NF {
            let n = match (&self.nz[k], &o.nz[k]) {
                (Some(a), Some(b)) if a.wide == b.wide => {
                    let m = meet(&a.conds, &b.conds);
                    (!m.is_empty()).then_some(Fact { wide: a.wide, conds: m })
                }
                _ => None,
            };
            if n != self.nz[k] {
                self.nz[k] = n;
                ch = true;
            }
        }
        ch
    }
}

pub(super) fn sgpr_range(code: &[Instr], index: &super::At, indirect: bool, k: usize, reg: u32, facts: bool) -> Option<Iv> {
    if indirect || reg as usize >= NS || k >= code.len() {
        return None;
    }
    let n = code.len();
    let mut ins: Vec<Option<St>> = vec![None; n];
    let mut grown = vec![0u8; n * NS];
    ins[0] = Some(St::top(facts));
    let mut work = VecDeque::from([0usize]);
    let mut queued = vec![false; n];
    queued[0] = true;
    let mut budget = 400_000usize;
    while let Some(j) = work.pop_front() {
        queued[j] = false;
        budget = budget.checked_sub(1)?;
        let st = ins[j].clone()?;
        let c = &code[j];
        let mut outs: Vec<(usize, St)> = Vec::new();
        if c.name == "S_TRAP" {
            return None;
        }
        if c.name.starts_with("S_ENDPGM") || c.name == "S_CODE_END" {
        } else if is_branch(c.name) {
            let t = branch_target(index, c)?;
            let nzc = |r: usize| st.nz[r].as_ref().filter(|f| f.wide).map(|f| f.conds.clone()).unwrap_or_default();
            let (tc, fc) = match c.name {
                "S_BRANCH" => {
                    outs.push((t, st.clone()));
                    (None, None)
                }
                "S_CBRANCH_SCC1" => (Some(st.scc_t.clone()), Some(st.scc_f.clone())),
                "S_CBRANCH_SCC0" => (Some(st.scc_f.clone()), Some(st.scc_t.clone())),
                "S_CBRANCH_EXECZ" => (Some(vec![]), Some(nzc(126))),
                "S_CBRANCH_EXECNZ" => (Some(nzc(126)), Some(vec![])),
                "S_CBRANCH_VCCZ" => (Some(vec![]), Some(nzc(106))),
                "S_CBRANCH_VCCNZ" => (Some(nzc(106)), Some(vec![])),
                _ => return None,
            };
            if let (Some(tc), Some(fc)) = (tc, fc) {
                if let Some(s) = st.with(&tc) {
                    outs.push((t, s));
                }
                if let Some(s) = st.with(&fc) {
                    outs.push((j + 1, s));
                }
            }
        } else {
            let mut s = st;
            s.step(c);
            outs.push((j + 1, s));
        }
        for (t, s) in outs {
            if t >= n {
                return None;
            }
            let changed = match &mut ins[t] {
                None => {
                    ins[t] = Some(s);
                    true
                }
                Some(old) => old.join_in(&s, &mut grown[t * NS..(t + 1) * NS]),
            };
            if changed && !queued[t] {
                queued[t] = true;
                work.push_back(t);
            }
        }
    }
    ins[k].as_ref().map(|s| s.r[reg as usize])
}

pub(super) fn sharpen(t: &Tx, k: usize, r: u32, b: Option<(u64, u32)>, imm: u32, n: u32, num: Option<u32>) -> (Option<(u64, u32)>, bool) {
    let fits = |m: u64| num.is_none_or(|num| imm as i32 as i64 + m as i64 + 4 * n as i64 <= num as i64);
    if matches!(b, Some((m, z)) if z >= 2 && fits(m)) || std::env::var_os("BLACKBEBE_H71_OFF").is_some() {
        return (b, false);
    }
    let Some((code, index, indirect)) = t.h4.program() else { return (b, false) };
    match sgpr_range(&code, &index, indirect, k, r, true).and_then(|v| unsigned(v).map(|(_, hi)| (hi as u64, v.tz))) {
        Some((hi, tz)) if tz >= 2 && fits(hi) => (Some((hi, tz)), true),
        _ => (b, false),
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate_compute, with_code};

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn dxc(h: &str, name: &str) {
        let exe = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !exe.exists() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("bb_h71_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("t.hlsl");
        std::fs::write(&f, h).unwrap();
        let out = std::process::Command::new(exe).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&f).arg("-Fo").arg(dir.join("t.dxil")).output().unwrap();
        assert!(out.status.success(), "{}\n{h}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fog(cmp_lt: u32, limit: u32) -> Vec<u32> {
        let mut w = vec![
            0xBE8B0380,
            0x870D8104,
            0xBF04000B | cmp_lt << 8,
            0xBF84000A,
            0x930F910D,
            0xBE901F00,
            0xB0120190,
            0x800F0F0B,
            0x8F0F830F,
            0x8010FF10, 0x0000_0000,
            0xF4200508, 0x1E000080,
        ];
        w.push(0xBF820000);
        let b_at = w.len() * 4;
        w.extend([
            0x980F0B0D,
            0xBE941F00,
            0xB0160080,
            0x9810FF0F, 0xFFFFFF78,
            0x8014FF14, 0x0000_0000,
            0xF420050A, 0x20000000,
        ]);
        let l_at = w.len() * 4;
        w.extend([
            0x7E000214,
            0x800B810B,
            0xBF03000B | limit << 8,
            0,
            0xBF810000,
        ]);
        let pos = |b: usize| b / 4;
        let br_at = 0x34usize;
        assert_eq!(b_at, 0x38);
        w[pos(br_at)] = 0xBF820000 | (((l_at as i64 - (br_at as i64 + 4)) / 4) as u16 as u32);
        let back = l_at + 12;
        w[pos(back)] = 0xBF840000 | (((0x08i64 - (back as i64 + 4)) / 4) as u16 as u32);
        let table = w.len() * 4;
        w[pos(0x28)] = (table - 0x18) as u32;
        let getpc2 = b_at + 4;
        w[pos(b_at + 24)] = (table - (getpc2 + 4)) as u32;
        w.extend((0..100).map(|k| 0x5000 + k));
        w
    }

    const RSRC2: u32 = 0x10 << 1 | 1 << 7;

    #[test]
    fn fog_table_offsets_from_a_loop_counter() {
        let run = |w: Vec<u32>| {
            let bytes = words(&w);
            let ins = crate::decode::decode(&bytes).unwrap();
            with_code(&bytes, || translate_compute(&ins, RSRC2, [64, 1, 1])).map(|t| t.hlsl(0)).map_err(|e| e.0)
        };
        {
            let bytes = words(&fog(0x91, 0x99));
            let ins = crate::decode::decode(&bytes).unwrap();
            let index: super::super::At = ins.iter().enumerate().map(|(k, i)| (i.at, k)).collect();
            let at = |b: usize| ins.iter().position(|i| i.at == b).unwrap();
            let r = |b: usize, s: u32| super::sgpr_range(&ins, &index, false, at(b), s, false).map(|v| (v.lo, v.hi, v.tz));
            assert_eq!(r(0x08, 11), Some((0, 24, 0)));
            assert_eq!(r(0x10, 11), Some((0, 16, 0)));
            assert_eq!(r(0x38, 11), Some((17, 24, 0)));
            assert_eq!(r(0x2c, 15), Some((0, 264, 3)));
            assert_eq!(r(0x54, 16), Some((0, 120, 3)));
            assert_eq!(r(0x6c, 11), Some((25, 25, 0)));
        }
        let h = run(fog(0x91, 0x99)).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("s20 = bb_pcd["), "{h}");
        assert!(h.contains("+ min(s15, 264u)) >> 2)") && h.contains("+ min(s16, 120u)) >> 2)"), "{h}");
        dxc(&h, "fog");
        let e = run(fog(0x92, 0x99)).unwrap_err();
        assert!(e.contains("may read past num_records 400"), "{e}");
        let e = run(fog(0x91, 0x9B)).unwrap_err();
        assert!(e.contains("+0x54") && e.contains("not bounded by the code before it"), "{e}");
        let e = run(fog(0x91, 0x0C)).unwrap_err();
        assert!(e.contains("may read past num_records"), "{e}");
    }

    fn guard(cmp_k: u32, execz: u32, cmp2: u32) -> Vec<u32> {
        let mut w = vec![
            0xBE8C047E,
            0xD4010018, 0x00010004,
            0xBE8E03C1,
            0xBF078005,
            0xBF840001,
            0xBE8E0385,
            0xBF040E00 | cmp_k,
            0x859080C1,
            0x87FE100C,
            execz | 0x0011,
            0xBF040E00 | cmp2,
            0xBE901F00,
            0xBE920398,
            0xBE8F03FD,
            0x8F0E820E,
            0x8010FF10, 0,
            0xF4200508, 0x1C000000,
            0xBF01800F,
            0x859680C1,
            0x87961618,
            0x87EA1618,
            0x87967E6A,
            0xBF840003,
            0x800EC40E,
            0xF4200388, 0x1C000000,
            0xBF810000,
        ];
        let end = 0x68usize;
        w[3 + 0x1c / 4] = execz | ((end - 0x20) / 4) as u32;
        w[3 + 0x58 / 4] = 0xBF840000 | ((end - 0x5c) / 4) as u32;
        let table = w.len() * 4;
        w[3 + 0x38 / 4] = (table - (0x28 + 12)) as u32;
        w.extend((0..6).map(|k| 0x7000 + k));
        w
    }

    #[test]
    fn exec_mask_guard_011368() {
        let run = |w: Vec<u32>| {
            let bytes = words(&w);
            let ins = crate::decode::decode(&bytes).unwrap();
            with_code(&bytes, || translate_compute(&ins, RSRC2, [64, 1, 1])).map(|t| t.hlsl(0)).map_err(|e| e.0)
        };
        let h = run(guard(0xC1, 0xBF880000, 0x80)).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("s20 = bb_pcd[") && h.contains("s14 = bb_pcd["), "{h}");
        assert!(h.contains(", 20u)) >> 2)") && h.contains(", 16u)) >> 2)"), "{h}");
        dxc(&h, "guard");
        {
            let bytes = words(&guard(0xC1, 0xBF880000, 0x80));
            let ins = crate::decode::decode(&bytes).unwrap();
            let index: super::super::At = ins.iter().enumerate().map(|(k, i)| (i.at, k)).collect();
            let at = |b: usize| ins.iter().position(|i| i.at == b).unwrap();
            let r = |b: usize| super::sgpr_range(&ins, &index, false, at(b), 14, true).map(|v| (v.lo, v.hi, v.tz));
            assert_eq!(r(0x48), Some((0, 20, 2)));
            assert_eq!(r(0x6c), Some((0, 16, 2)));
        }
        let e = run(guard(0xC2, 0xBF880000, 0x80)).unwrap_err();
        assert!(e.contains("+0x48") && e.contains("may read past num_records 24"), "{e}");
        let e = run(guard(0xC1, 0xBF890000, 0x80)).unwrap_err();
        assert!(e.contains("+0x48"), "{e}");
        let e = run(guard(0xC1, 0xBF880000, 0xC1)).unwrap_err();
        assert!(e.contains("+0x6c") && e.contains("S_BUFFER_LOAD_DWORD from a code address"), "{e}");
    }

    fn counted(limit: u32) -> Vec<u32> {
        let mut w = vec![
            0xBEA20380,
            0xBEAC1F00,
            0xB02E0188,
            0x9823FF22, 0x48,
            0x802CFF2C, 0,
            0xF42008D6, 0x46000000,
            0xBEA8047E,
            0xD416017E, 0x00020100,
            0xBEFE0428,
            0x80228122,
            0xBF000022 | limit << 8,
            0xBF84FFF1,
            0x7E020223,
            0xBF810000,
        ];
        let table = w.len() * 4;
        w[0x18 / 4] = (table - 0x08) as u32;
        w.extend((0..98).map(|k| 0x9000 + k));
        w
    }

    #[test]
    fn counter_with_an_exec_compare_011073() {
        let run = |w: Vec<u32>| {
            let bytes = words(&w);
            let ins = crate::decode::decode(&bytes).unwrap();
            with_code(&bytes, || translate_compute(&ins, RSRC2, [64, 1, 1])).map(|t| t.hlsl(0)).map_err(|e| e.0)
        };
        {
            let bytes = words(&counted(0x90));
            let ins = crate::decode::decode(&bytes).unwrap();
            let index: super::super::At = ins.iter().enumerate().map(|(k, i)| (i.at, k)).collect();
            let at = |b: usize| ins.iter().position(|i| i.at == b).unwrap();
            let r = |b: usize, s: u32| super::sgpr_range(&ins, &index, false, at(b), s, false).map(|v| (v.lo, v.hi, v.tz));
            assert_eq!(r(0x0c, 34), Some((0, 15, 0)));
            assert_eq!(r(0x1c, 35), Some((72, 192, 3)));
            assert_eq!(r(0x40, 34), Some((16, 16, 0)));
        }
        let h = run(counted(0x90)).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("+ min(s35, 192u)) >> 2)"), "{h}");
        dxc(&h, "counted");
        let e = run(counted(0xB2)).unwrap_err();
        assert!(e.contains("+0x1c"), "{e}");
    }

    #[test]
    fn ranges() {
        use super::*;
        let iv = |lo: i64, hi: i64, tz: u32| Iv { lo, hi, tz };
        let top = iv(0, M as i64, 0);
        assert_eq!(add(iv(136, 256, 3), konst(0xFFFF_FF78)), iv(0, 120, 3));
        let a = add(iv(100, 200, 0), konst(0xFFFF_FF78));
        assert_eq!((unsigned(a), signed(a)), (None, Some((-36, 64))));
        let j = join(konst(u32::MAX as u64), iv(0, 5, 0));
        assert_eq!(signed(j), Some((-1, 5)));
        assert_eq!(cut(iv(0, 24, 0), Rel::Lt, 17, true), Some(iv(0, 16, 0)));
        assert_eq!(cut(iv(0, 24, 0), Rel::Ge, 17, true), Some(iv(17, 24, 0)));
        assert_eq!(cut(iv(0, 16, 0), Rel::Ge, 17, true), None);
        assert_eq!(cut(j, Rel::Gt, u32::MAX, true), Some(iv(0, 5, 0)));
        assert_eq!(cut(top, Rel::Lt, 17, true), Some(top));
        assert_eq!(cut(top, Rel::Lt, 17, false), Some(iv(0, 16, 0)));
        assert_eq!(cut(iv(0, 5, 0), Rel::Lt, u32::MAX, true), None);
        assert_eq!(cut(iv(0, 20, 2), Rel::Gt, 0, true), Some(iv(4, 20, 2)));
        assert_eq!(mul(iv(0, 1, 0), konst(17)), iv(0, 17, 0));
        let c = Cond { reg: 14, rel: Rel::Gt, c: 0, signed: true };
        assert_eq!(transport(c, iv(0, 5, 0), Map::Shl(2)).map(|c| c.c), Some(0));
        assert_eq!(transport(c, iv(0, 5, 0), Map::Add(u32::MAX - 3)).map(|c| c.c), Some((-4i32) as u32));
        assert_eq!(transport(c, iv(0, 5, 0), Map::Shl(30)), None);
    }
}
