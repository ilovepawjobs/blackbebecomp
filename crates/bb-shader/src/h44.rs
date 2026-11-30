
use super::{Stage, Tx, S};
use crate::decode::{Format, Instr, Operand};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

thread_local! {
    static OFF: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H44_OFF").as_deref() == Ok("1"))
}

#[cfg(test)]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

thread_local! {
    static NO_CROSS: Cell<bool> = const { Cell::new(false) };
}

fn cross_off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_CROSS.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H44_CROSS_OFF").as_deref() == Ok("1"))
}

#[cfg(test)]
pub(super) fn without_cross<T>(f: impl FnOnce() -> T) -> T {
    let prev = NO_CROSS.with(|o| o.replace(true));
    let r = f();
    NO_CROSS.with(|o| o.set(prev));
    r
}

fn fresh() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Src0 {
    Sgpr(u32, u64),
    Vgpr(u32, u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VSrc {
    Const(u32),
    Sgpr(u32, u64),
}

#[derive(Clone, Debug, Default)]
pub(super) struct Cross {
    ver: BTreeMap<u32, u64>,
    vver: BTreeMap<u32, u64>,
    g: BTreeSet<u32>,
    scc_g: bool,
    gv: BTreeSet<u32>,
    sel: BTreeMap<u32, (u32, u64)>,
    vsrc: BTreeMap<u32, VSrc>,
    vld: BTreeMap<u32, Src0>,
    under: BTreeMap<u32, (u32, S)>,
}

impl Cross {
    fn ver(&self, n: u32) -> u64 {
        self.ver.get(&n).copied().unwrap_or(0)
    }

    fn vver(&self, n: u32) -> u64 {
        self.vver.get(&n).copied().unwrap_or(0)
    }

    fn wrote(&mut self, n: u32) {
        self.ver.insert(n, fresh());
        self.g.remove(&n);
        self.sel.remove(&n);
        self.under.remove(&n);
    }

    fn vwrote(&mut self, n: u32) {
        self.vver.insert(n, fresh());
        self.gv.remove(&n);
        self.vsrc.remove(&n);
        self.vld.remove(&n);
    }

    pub(super) fn copied(&mut self, d: u32, s: u32) {
        self.ver.insert(d, self.ver(s));
        if self.g.contains(&s) {
            self.g.insert(d);
        }
        if let Some(f) = self.sel.get(&s).copied() {
            self.sel.insert(d, f);
        }
    }

    pub(super) fn join(&mut self, o: &Cross) {
        let me = self.clone();
        let same = |n: u32| me.ver(n) == o.ver(n);
        let vsame = |n: u32| me.vver(n) == o.vver(n);
        self.g.retain(|n| o.g.contains(n) && same(*n));
        self.sel.retain(|n, f| o.sel.get(n) == Some(f) && same(*n));
        self.under.retain(|n, u| o.under.get(n) == Some(u) && same(*n));
        self.gv.retain(|n| o.gv.contains(n) && vsame(*n));
        self.vsrc.retain(|n, f| o.vsrc.get(n) == Some(f) && vsame(*n));
        self.vld.retain(|n, f| o.vld.get(n) == Some(f) && vsame(*n));
        self.scc_g &= o.scc_g;
        let f = fresh();
        let keys: BTreeSet<u32> = me.ver.keys().chain(o.ver.keys()).copied().collect();
        for n in keys {
            if !same(n) {
                self.ver.insert(n, f);
            }
        }
        let keys: BTreeSet<u32> = me.vver.keys().chain(o.vver.keys()).copied().collect();
        for n in keys {
            if !vsame(n) {
                self.vver.insert(n, f);
            }
        }
    }

    pub(super) fn reset(&mut self) {
        let f = fresh();
        *self = Cross::default();
        for n in 0..128 {
            self.ver.insert(n, f);
        }
        for n in 0..256 {
            self.vver.insert(n, f);
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Count {
    c: (u32, u64),
    v: (u32, u64),
    signed: bool,
    exact: bool,
    sel: Option<(u32, u64)>,
}

#[derive(Clone, Debug, Default)]
struct Split {
    then1: (usize, usize),
    else2: (usize, usize),
    sure: BTreeSet<usize>,
    lds: BTreeMap<u32, Src0>,
    ok: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct H44 {
    cnt: BTreeMap<u32, Count>,
    split: Option<Split>,
    next_u: Option<u32>,
    next_uni: bool,
    stack: Vec<Open>,
    after: Option<(u32, Vec<(u32, S)>)>,
}

#[derive(Clone, Debug, Default)]
struct Open {
    u: Option<u32>,
    uni: bool,
    then: Option<(BTreeSet<u32>, BTreeSet<u32>)>,
    here: Option<(BTreeSet<u32>, BTreeSet<u32>)>,
}

pub(super) struct Pre {
    s: Vec<S>,
    pure: bool,
    scc: Option<bool>,
    lane0: bool,
    only0: bool,
    level: bool,
    same: Option<u32>,
    gv: bool,
    before: Option<Cross>,
}

const PURE_SOP2: &[&str] = &[
    "S_ADD_U32", "S_SUB_U32", "S_ADD_I32", "S_SUB_I32", "S_MIN_I32", "S_MIN_U32", "S_MAX_I32", "S_MAX_U32", "S_AND_B32", "S_OR_B32", "S_XOR_B32", "S_ANDN2_B32", "S_ORN2_B32", "S_NAND_B32", "S_NOR_B32",
    "S_XNOR_B32", "S_LSHL_B32", "S_LSHR_B32", "S_ASHR_I32", "S_BFM_B32", "S_MUL_I32", "S_BFE_U32", "S_BFE_I32", "S_MUL_HI_U32", "S_MUL_HI_I32", "S_LSHL1_ADD_U32", "S_LSHL2_ADD_U32", "S_LSHL3_ADD_U32",
    "S_LSHL4_ADD_U32", "S_PACK_LL_B32_B16", "S_PACK_LH_B32_B16", "S_PACK_HH_B32_B16",
];

impl Tx {
    fn h44_on(&self) -> bool {
        !off() && !cross_off() && self.stage == Stage::Mesh && !self.wave32
    }

    fn h44_uniform(&self, o: Operand) -> bool {
        match o {
            Operand::Int(_) | Operand::Literal(_) | Operand::Float(_) => true,
            Operand::Sgpr(n) if n < 106 => self.h44_uniform_reg(n as u32),
            Operand::Scc => self.ngg.h44.scc_g && !self.scc_bad,
            _ => false,
        }
    }

    fn h44_uniform_reg(&self, n: u32) -> bool {
        match &self.s[n as usize] {
            S::Const(_) | S::User(_) | S::UserOr { .. } | S::Table(_) | S::Lin { .. } => true,
            S::Desc { table, index, .. } => matches!(**table, S::Table(_)) && !super::is_run(index),
            S::Value => self.ngg.h44.g.contains(&n),
            _ => false,
        }
    }

    pub(super) fn h44_pre(&mut self, i: &Instr) -> Option<Pre> {
        if !self.h44_on() {
            return None;
        }
        let level = self.h36_wave_level() && self.loops.is_empty() && !self.ngg.waterfall && self.rename.is_empty();
        let top = level && self.depth as usize == self.h44.stack.len() && self.h44.stack.iter().all(|o| o.uni);
        let lane0 = !self.masked || self.ngg.ex_lane0;
        let only0 = self.masked && self.ngg.ex_lane0;
        let mut scc = Some(false);
        let pure = match (i.format, i.name) {
            (Format::Sop2, "S_CSELECT_B32") => {
                scc = None;
                top && self.ngg.h44.scc_g && self.h44_uniform(i.src(7, 0)) && self.h44_uniform(i.src(15, 8))
            }
            (Format::Sop2, n) if PURE_SOP2.contains(&n) => top && self.h44_uniform(i.src(7, 0)) && self.h44_uniform(i.src(15, 8)),
            (Format::Sopc, n) if (n.starts_with("S_CMP_") && (n.ends_with("_I32") || n.ends_with("_U32"))) || matches!(n, "S_BITCMP0_B32" | "S_BITCMP1_B32") => {
                let p = top && self.h44_uniform(i.src(7, 0)) && self.h44_uniform(i.src(15, 8));
                scc = Some(p);
                p
            }
            (Format::Sop1, "S_MOV_B32") => {
                scc = None;
                top && self.h44_uniform(i.src(7, 0))
            }
            (Format::Sopk, "S_MOVK_I32") => {
                scc = None;
                top
            }
            (Format::Smem, n) if n.starts_with("S_LOAD_DWORD") || n.starts_with("S_BUFFER_LOAD_DWORD") => {
                scc = None;
                let base = i.bits(5, 0) * 2;
                let off = match i.bits(63, 57) {
                    125 => true,
                    r if r < 106 => self.h44_uniform_reg(r),
                    _ => false,
                };
                top && self.ngg.loads_copy && base + 1 < 106 && self.h44_uniform_reg(base) && self.h44_uniform_reg(base + 1) && off
            }
            (Format::Vop1, "V_READFIRSTLANE_B32") => {
                scc = None;
                top && !self.masked && matches!(i.src(8, 0), Operand::Vgpr(v) if self.ngg.h44.gv.contains(&(v as u32)))
            }
            (_, "S_WAITCNT" | "S_NOP" | "S_CLAUSE" | "S_WAITCNT_DEPCTR" | "S_INST_PREFETCH") => {
                scc = None;
                false
            }
            (Format::Vop1 | Format::Vop2 | Format::Vop3a | Format::Vop3b | Format::Vop3p | Format::Vopc | Format::Ds | Format::Mubuf | Format::Mtbuf | Format::Mimg | Format::Exp, _) => {
                scc = None;
                false
            }
            _ => false,
        };
        let gv = top && lane0 && match (i.format, i.name) {
            (Format::Vop1, "V_MOV_B32") if !matches!(i.bits(8, 0), 249 | 250) => match i.src(8, 0) {
                Operand::Vgpr(v) => self.ngg.h44.gv.contains(&(v as u32)),
                o => self.h44_uniform(o),
            },
            (Format::Mubuf | Format::Mtbuf, n) if n.contains("LOAD") && self.ngg.loads_copy => {
                let srsrc = i.bits(52, 48) * 4;
                let off = match i.bits(63, 56) {
                    125 | 128 => true,
                    r if r < 106 => self.h44_uniform_reg(r),
                    _ => false,
                };
                off && srsrc + 3 < 106 && (srsrc..srsrc + 4).all(|r| self.h44_uniform_reg(r)) && super::h36::load_address(i).iter().all(|v| self.ngg.h44.gv.contains(v))
            }
            (Format::Vop1 | Format::Vop2 | Format::Vop3a, _) => super::h61::lane_local_uniform(i, |o| self.h44_uniform(o), |v| self.ngg.h44.gv.contains(&v)),
            _ => false,
        };
        let mut same = None;
        if let (Format::Vop1, "V_READFIRSTLANE_B32", Operand::Vgpr(v), true, true) = (i.format, i.name, i.src(8, 0), lane0, level) {
            let d = i.bits(24, 17);
            if let Some(Src0::Sgpr(n, ver)) = self.ngg.h44.vld.get(&(v as u32)).copied() {
                if n == d && self.ngg.h44.ver(n) == ver && self.s[n as usize] == S::Value && self.ngg.h44.g.contains(&n) {
                    same = Some(d);
                }
            }
        }
        let before = (i.format == Format::Ds).then(|| self.ngg.h44.clone());
        Some(Pre { s: self.s.clone(), pure, scc, lane0, only0, level, same, gv, before })
    }

    pub(super) fn h44_post(&mut self, i: &Instr, pre: Option<Pre>, wmark: usize, vdests: &[u32]) {
        let Some(pre) = pre else { return };
        let mut written: BTreeSet<u32> = self.swrites[wmark.min(self.swrites.len())..].iter().copied().filter(|n| *n < 128).collect();
        for n in 0..pre.s.len().min(self.s.len()).min(128) {
            if pre.s[n] != self.s[n] {
                written.insert(n as u32);
            }
        }
        if let Some(d) = pre.same {
            if self.s[d as usize] == S::Value {
                written.remove(&d);
            }
        }
        for &n in &written {
            self.ngg.h44.wrote(n);
            if pre.pure && n < 106 && self.s[n as usize] == S::Value {
                self.ngg.h44.g.insert(n);
            }
        }
        if pre.level {
            for (d, s) in super::h61::copies(i) {
                if written.contains(&d) && !written.contains(&s) {
                    self.ngg.h44.copied(d, s);
                }
            }
        }
        if let Some(c) = pre.scc {
            self.ngg.h44.scc_g = c;
        }
        if let (Format::Sop2, "S_CSELECT_B32", true) = (i.format, i.name, pre.level) {
            let d = i.bits(22, 16);
            let c = match (i.src(7, 0), i.src(15, 8)) {
                (Operand::Int(0), Operand::Sgpr(c)) | (Operand::Sgpr(c), Operand::Int(0)) => Some(c as u32),
                _ => None,
            };
            if let Some(c) = c.filter(|c| *c != d && *c < 106 && d < 106 && self.s[d as usize] == S::Value) {
                let ver = self.ngg.h44.ver(c);
                self.ngg.h44.sel.insert(d, (c, ver));
            }
        }
        let mut vd: Vec<u32> = vdests.to_vec();
        if i.name == "V_WRITELANE_B32" {
            vd.push(i.bits(7, 0));
        }
        for &v in &vd {
            self.ngg.h44.vwrote(v);
            if pre.gv {
                self.ngg.h44.gv.insert(v);
            }
        }
        if !pre.level {
            if i.format == Format::Ds && !i.name.starts_with("DS_READ") {
                if let Some(sp) = self.h44.split.as_mut() {
                    sp.ok = false;
                }
            }
            return;
        }
        if i.format == Format::Vop1 && i.name == "V_MOV_B32" && pre.lane0 && !matches!(i.bits(8, 0), 249 | 250) {
            let d = i.bits(24, 17);
            let f = match i.src(8, 0) {
                Operand::Int(c) => Some(VSrc::Const(c as u32)),
                Operand::Literal(c) => Some(VSrc::Const(c)),
                Operand::Sgpr(n) if n < 106 => match pre.s[n as usize] {
                    S::Const(c) => Some(VSrc::Const(c)),
                    S::Value => Some(VSrc::Sgpr(n as u32, self.ngg.h44.ver(n as u32))),
                    _ => None,
                },
                _ => None,
            };
            if let Some(f) = f {
                self.ngg.h44.vsrc.insert(d, f);
            }
        }
        if let (Format::Ds, Some(cross)) = (i.format, pre.before.as_ref()) {
            let (addr, d0, vdst, off) = (i.bits(39, 32), i.bits(47, 40), i.bits(63, 56), i.bits(15, 0));
            let lds = self.ngg.info.lds;
            let at = match cross.vsrc.get(&addr) {
                Some(VSrc::Const(b)) => b.checked_add(off).filter(|a| *a % 4 == 0 && a.checked_add(4).is_some_and(|e| e <= lds)),
                _ => None,
            };
            let at_code = i.at;
            let in_range = |r: (usize, usize)| at_code >= r.0 && at_code < r.1;
            if !i.name.starts_with("DS_READ") {
                let src = match cross.vsrc.get(&d0) {
                    Some(VSrc::Sgpr(n, ver)) if cross.ver(*n) == *ver && pre.s[*n as usize] == S::Value && cross.g.contains(n) => Src0::Sgpr(*n, *ver),
                    _ => Src0::Vgpr(d0, cross.vver(d0)),
                };
                if let Some(sp) = self.h44.split.as_mut() {
                    match at {
                        Some(a) if i.name == "DS_WRITE_B32" && in_range(sp.then1) && sp.sure.contains(&at_code) && pre.only0 => {
                            sp.lds.insert(a, src);
                        }
                        _ => sp.ok = false,
                    }
                }
            } else if i.name == "DS_READ_B32" && pre.lane0 {
                if let (Some(sp), Some(a)) = (self.h44.split.as_ref(), at) {
                    if sp.ok && in_range(sp.else2) {
                        if let Some(src) = sp.lds.get(&a).copied() {
                            self.ngg.h44.vld.insert(vdst, src);
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn h44_count(&mut self, u: u32, count: Operand, v: u32, name: &str, first: bool, test: &str, under: bool) {
        if !self.h44_on() || !first || test != "GT" {
            return;
        }
        let Operand::Sgpr(c) = count else { return };
        let c = c as u32;
        let x = &self.ngg.h44;
        let f = Count { c: (c, x.ver(c)), v: (v, x.vver(v)), signed: name.ends_with("_I32"), exact: !under, sel: x.sel.get(&c).copied() };
        self.h44.cnt.insert(u, f);
    }

    fn h44_implies(&self, a: u32, b: u32) -> bool {
        if a == b {
            return true;
        }
        let (Some(x), Some(y)) = (self.h44.cnt.get(&a), self.h44.cnt.get(&b)) else { return false };
        y.exact && x.v == y.v && (x.signed || !y.signed) && (x.c == y.c || x.sel == Some(y.c))
    }

    pub(super) fn h44_block(&mut self, u: Option<u32>, cond: &str) {
        self.h44.next_u = u.filter(|u| self.h44_on() && cond == format!("lm{u}"));
    }

    pub(super) fn h44_then(&mut self) {
        let u = self.h44.next_u.take();
        let uni = std::mem::take(&mut self.h44.next_uni);
        self.h44.stack.push(Open { u, uni, then: None, here: None });
        let Some(u) = u else { return };
        let notes: Vec<(u32, (u32, S))> = self.ngg.h44.under.iter().map(|(n, f)| (*n, f.clone())).collect();
        let gone = |tx: &Tx, n: u32| matches!(tx.s[n as usize], S::Unknown | S::Diverged);
        for (n, (u1, what)) in notes {
            if !self.h44_implies(u, u1) || !gone(self, n) {
                continue;
            }
            match what {
                S::Mask(id) => {
                    let hi = matches!(self.ngg.h44.under.get(&(n + 1)), Some((u2, S::MaskHi(j))) if *u2 == u1 && *j == id) && gone(self, n + 1);
                    if hi {
                        self.s[n as usize] = S::Mask(id);
                        self.s[n as usize + 1] = S::MaskHi(id);
                    }
                }
                S::MaskHi(_) => {}
                what => {
                    self.s[n as usize] = what;
                    self.sgprs_used = self.sgprs_used.max(n + 1);
                }
            }
        }
    }

    pub(super) fn h44_then_end(&mut self) {
        let ends = (self.ngg.h44.g.clone(), self.ngg.h44.gv.clone());
        let Some(open) = self.h44.stack.last_mut() else { return };
        if open.uni {
            open.then = Some(ends);
        }
        if let Some(u) = open.u {
            let keep = |v: &S| match v {
                S::Value | S::Const(_) | S::User(_) | S::UserOr { .. } | S::Lin { .. } | S::Table(_) | S::Desc { .. } => true,
                S::Mask(id) | S::MaskHi(id) => self.mfacts[*id as usize].known.is_none(),
                _ => false,
            };
            let regs: Vec<(u32, S)> = (0..108u32).filter(|n| keep(&self.s[*n as usize])).map(|n| (n, self.s[n as usize].clone())).collect();
            self.h44.after = Some((u, regs));
        }
    }

    pub(super) fn h44_if(&mut self, i: &Instr, plain: bool) {
        self.h44.next_uni = false;
        if !self.h44_on() || !plain {
            return;
        }
        let level = self.h36_wave_level() && self.loops.is_empty() && !self.ngg.waterfall && self.rename.is_empty();
        let inside = self.depth as usize == self.h44.stack.len() + 1 && self.h44.stack.iter().all(|o| o.uni);
        self.h44.next_uni = level && inside && matches!(i.name, "S_CBRANCH_SCC0" | "S_CBRANCH_SCC1") && self.ngg.h44.scc_g && !self.scc_bad;
    }

    pub(super) fn h44_else_end(&mut self) {
        let ends = (self.ngg.h44.g.clone(), self.ngg.h44.gv.clone());
        if let Some(open) = self.h44.stack.last_mut().filter(|o| o.uni) {
            open.here = Some(ends);
        }
    }

    pub(super) fn h44_if_end(&mut self) {
        let Some(open) = self.h44.stack.pop() else { return };
        let (true, Some(a), Some(b)) = (open.uni, open.then, open.here) else { return };
        for n in a.0.intersection(&b.0) {
            if self.s[*n as usize] == S::Value {
                self.ngg.h44.g.insert(*n);
            }
        }
        for v in a.1.intersection(&b.1) {
            self.ngg.h44.gv.insert(*v);
        }
    }

    pub(super) fn h44_block_end(&mut self) {
        let Some((u, regs)) = self.h44.after.take() else { return };
        for (n, what) in regs {
            if matches!(self.s[n as usize], S::Unknown | S::Diverged) && !self.ngg.h44.under.contains_key(&n) {
                self.ngg.h44.under.insert(n, (u, what));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn h44_split(&mut self, code: &[Instr], index: &super::At, k: usize, t: usize, j: usize, b1: usize, b2: usize) {
        self.h44.split = None;
        if !self.h44_on() || k == 0 || self.ngg.lds_written || self.depth != 0 || !self.h36_wave_level() || !self.loops.is_empty() {
            return;
        }
        let (c, p) = (&code[k], &code[k - 1]);
        let wave0 = match (c.name, p.name, p.format) {
            ("S_CBRANCH_SCC0", "S_CMP_EQ_I32", Format::Sopc) => match (p.src(7, 0), p.src(15, 8)) {
                (Operand::Sgpr(w), Operand::Int(0)) | (Operand::Int(0), Operand::Sgpr(w)) => self.ngg.h40.is_wave(w as u32),
                _ => false,
            },
            ("S_CBRANCH_SCC1", "S_AND_B32", Format::Sop2) => {
                let field = |a: Operand, b: Operand| matches!(a, Operand::Sgpr(n) if self.s[n as usize] == S::WaveInfo) && b == Operand::Literal(0x0F00_0000);
                field(p.src(7, 0), p.src(15, 8)) || field(p.src(15, 8), p.src(7, 0))
            }
            _ => false,
        };
        let target = |x: usize| super::branch_target(index, &code[x]);
        let branches: Vec<usize> = (0..code.len()).filter(|x| super::is_branch(code[*x].name)).collect();
        if !wave0 || branches.iter().any(|x| target(*x) == Some(k)) {
            return;
        }
        let ds_write = |x: usize| code[x].format == Format::Ds && !code[x].name.starts_with("DS_READ");
        if (t..b2).any(ds_write) || (b1 + 1..t).any(ds_write) || (b2 + 1..j.min(code.len())).any(ds_write) {
            return;
        }
        let exec_write = |x: usize| {
            let i = &code[x];
            i.name.starts_with("V_CMPX") || i.name.contains("SAVEEXEC") || (matches!(i.format, Format::Sop1 | Format::Sop2 | Format::Sopk) && matches!(i.bits(22, 16), 126 | 127)) || (matches!(i.format, Format::Vop3a | Format::Vop3b) && i.name.starts_with("V_CMP") && matches!(i.bits(7, 0), 126 | 127))
        };
        let mut sure = BTreeSet::new();
        for w in (k + 1..b1).filter(|x| ds_write(*x)) {
            let over = (k + 1..w).filter(|x| super::is_branch(code[*x].name)).all(|x| match target(x) {
                Some(to) if to > w => code[x].name == "S_CBRANCH_EXECZ" && !(x + 1..w).any(exec_write),
                Some(to) => to > x,
                None => false,
            });
            let into = branches.iter().any(|x| (*x <= k || *x > w) && target(*x).is_some_and(|to| to > k + 1 && to <= w));
            if over && !into {
                sure.insert(code[w].at);
            }
        }
        let end = |x: usize| code.get(x).map(|i| i.at).unwrap_or(usize::MAX);
        self.h44.split = Some(Split { then1: (end(k + 1), end(b1)), else2: (end(b2 + 1), end(j)), sure, lds: BTreeMap::new(), ok: true });
    }

    pub(super) fn h44_split_end(&mut self, then: &Cross, other: &Cross) {
        let Some(sp) = self.h44.split.take() else { return };
        if !sp.ok {
            return;
        }
        for (v, src) in &other.vld {
            if let Src0::Vgpr(w, ver) = src {
                if w == v && then.vver(*v) == *ver && sp.lds.values().any(|s| s == src) {
                    self.ngg.h44.gv.insert(*v);
                }
            }
        }
    }

    pub(super) fn h44_vcc_dest(&mut self, d: u32) -> bool {
        if off() || self.stage != Stage::Mesh || self.wave32 || !(d == 106 || d == 107) {
            return false;
        }
        let other = d ^ 1;
        if matches!(self.s[other as usize], S::Mask(_) | S::MaskHi(_)) {
            self.sset(other, S::Unknown);
        }
        true
    }

    pub(super) fn h44_vcc_mov(&mut self, d: u32, v: &S) {
        if off() || !matches!(self.stage, Stage::Mesh | Stage::Vertex) || self.wave32 || !(d == 106 || d == 107) {
            return;
        }
        let other = d ^ 1;
        let pair = match (&self.s[other as usize], v) {
            (S::MaskHi(a), S::Mask(b)) | (S::Mask(a), S::MaskHi(b)) => a == b && (d == 106) == matches!(v, S::Mask(_)),
            _ => false,
        };
        if !pair && matches!(self.s[other as usize], S::Mask(_) | S::MaskHi(_)) {
            self.sset(other, S::Unknown);
        }
    }

    pub(super) fn h51_sgpr_whole(&self, n: u32, id: u32) -> bool {
        off() || self.wave32 || !matches!(self.stage, Stage::Mesh | Stage::Vertex) || self.s.get(n as usize + 1) == Some(&S::MaskHi(id))
    }

    pub(super) fn h44_vcc_slot(&self) -> bool {
        !off() && self.stage == Stage::Mesh && !self.wave32
    }

    pub(super) fn h44_vcc_whole(&self, id: u32) -> bool {
        off() || self.wave32 || self.s[107] == S::MaskHi(id)
    }
}

#[cfg(test)]
pub(in crate::translate) mod tests {
    use super::super::{translate_mesh, MeshInfo};

    pub(in crate::translate) fn run(words: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        translate_mesh(&ins, &[], &MeshInfo { group: 128, lds: 512, clip: 0, cull: 0, topology: 2 }).map_err(|e| e.0)?.hlsl_mesh_depth()
    }

    pub(in crate::translate) fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h44_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ms_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}
{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn program(middle: &[u32]) -> Vec<u32> {
        let mut w = vec![
            0xB07C_1001,
            0xBF90_0009,
            0xBEFE_04C1,
            0x938B_FF03, 0x0004_0018,
            0x8F0C_860B,
            0xD765_0000, 0x0000_18C1,
            0xD766_0000, 0x0002_00C1,
        ];
        w.extend(middle);
        w.extend([
            0xBEFE_04C1,
            0xF800_08CF, 0x0302_0100,
            0xF800_0941, 0x0000_0004,
            0xBF81_0000,
        ]);
        w
    }

    pub(in crate::translate) fn cross(count: &[u32], block: &[u32], lds_copy: u32, export: u32) -> Vec<u32> {
        let mut w = vec![
            0xBEFE_0481,
            0xBE88_047E,
            0x870A_FF03, 0x0F00_0000,
            0xBF85_0007,
            0x2C0A_0A87,
            0x7E00_0280,
            0xD834_0008, 0x0000_0500,
            0xBFA3_FFE3,
            0xBF8A_0000,
            0xBF82_0004,
            0xBF8A_0000,
            0x7E00_0280,
            0xD8D8_0008, 0x0500_0000,
            0xBEFE_04C1,
            0x7E2A_0505,
            0x93A6_FF03, 0x0004_0018,
            0x8F27_8626,
            0xD765_0000, 0x0000_4EC1,
            0xD766_0000, 0x0002_00C1,
        ];
        w.extend(count);
        w.extend([
            0x802A_812A,
            0x93AB_FF15, 0x0007_0007,
            0x7DA8_002A,
            0x802B_812B,
            0x83AC_2B2A,
            0xBF00_802C,
            0x852D_2A80,
            0x852E_2B80,
            0xBF88_0000 | block.len() as u32,
        ]);
        w.extend(block);
        w.extend([
            0xBEFE_04C1,
            0xBF8A_0000,
            0xBF00_8026,
            0xBF84_0010,
            0xBEFE_0408,
            0xBF88_0007,
            0x7E1A_022E,
            0x7E22_0280,
            lds_copy,
            0xD834_0000, 0x0000_0D11,
            0xD834_0004, 0x0000_1311,
            0xBEFE_04C1,
            0xBFA3_FFE3,
            0xBF8A_0000,
            0x8F08_8C2E,
            0x887C_2D08,
            0xBF90_0009,
            0xBF82_000D,
            0xBF8A_0000,
            0xBEFE_0408,
            0xBF88_0009,
            0x7E1A_0280,
            0xD8D8_0000, 0x1100_000D,
            0xD8D8_0004, 0x0D00_000D,
            0xBF8C_C17F,
            0x7E5C_0511,
            0xBF8C_C07F,
            0x7E5A_050D,
            0xBEFE_04C1,
            export,
            0xBF88_0003,
            0x7E1A_0231,
            0xF800_08CF, 0x0302_010D,
            0xBEFE_04C1,
            0xF800_0941, 0x0000_0004,
            0xBF81_0000,
        ]);
        w
    }

    const COUNT: [u32; 2] = [0x872A_FF15, 0x0000_007F];
    pub(in crate::translate) const BLOCK: [u32; 2] = [
        0x8F31_822A,
        0x7E04_0231,
    ];
    pub(in crate::translate) const COPY: u32 = 0x7E26_022D;
    pub(in crate::translate) const EXPORT: u32 = 0x7D28_002D;

    #[test]
    fn a_register_of_the_vertex_block_is_read_in_the_export_block() {
        let w = cross(&COUNT, &BLOCK, COPY, EXPORT);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("v13 = s49;"), "{h}");
        compiles("cross", &h);
        let old = super::without_cross(|| run(&w)).expect_err("refused without the rule");
        assert!(old.contains("s49 holds"), "{old}");
    }

    #[test]
    fn a_lane_mask_of_the_vertex_block_is_read_in_the_export_block() {
        let block = [
            0x8F31_822A,
            0x7D88_0010,
            0x878A_7E6A,
        ];
        let mut w = cross(&COUNT, &block, COPY, EXPORT);
        let at = w.iter().rposition(|x| *x == 0x7E1A_0231).unwrap();
        w.splice(at..at + 1, [0xD501_0007, 0x0029_E480]);
        let jump = w.iter().rposition(|x| *x == 0xBF88_0003).unwrap();
        w[jump] = 0xBF88_0004;
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        compiles("cross_mask", &h);
        let old = super::without_cross(|| run(&w)).expect_err("refused without the rule");
        assert!(old.contains("s10 holds"), "{old}");
    }

    #[test]
    fn a_count_made_in_an_if_every_wave_decides_alike_is_the_same_in_every_wave() {
        let count = |cmp: u32| {
            vec![
                cmp,
                0xBF84_0003,
                0x872A_FF15, 0x0000_007F,
                0xBF82_0002,
                0x872A_FF15, 0x0000_003F,
            ]
        };
        let h = run(&cross(&count(0xBF0A_1015), &BLOCK, COPY, EXPORT)).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("v13 = s49;"), "{h}");
        compiles("cross_if", &h);
        let e = run(&cross(&count(0xBF0A_1026), &BLOCK, COPY, EXPORT)).expect_err("an if of the wave");
        assert!(e.contains("s49 holds"), "{e}");
    }

    #[test]
    fn a_number_in_vcc_is_spilled_and_read_back() {
        let w = program(&[
            0x876A_FF10, 0x0000_3FFF,
            0xD761_00FF, 0x0001_0E6A,
            0xB06A_0005,
            0xD760_006A, 0x0001_0FFF,
            0x7E04_026A,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("v2 = s106;"), "{h}");
        compiles("vcc_spill", &h);
        let old = super::without(|| run(&w)).expect_err("refused without the rule");
        assert!(old.contains("into special register 106"), "{old}");
    }

    #[test]
    fn the_export_block_reads_nothing_of_the_vertex_block_without_the_proof() {
        let e = run(&cross(&COUNT, &BLOCK, COPY, 0x7D28_002E)).expect_err("another count");
        assert!(e.contains("s49 holds"), "{e}");
        let e = run(&cross(&COUNT, &BLOCK, 0x7E26_022B, EXPORT)).expect_err("another register in the dword");
        assert!(e.contains("s49 holds"), "{e}");
        let e = run(&cross(&[0x872A_FF26, 0x0000_007F], &BLOCK, COPY, EXPORT)).expect_err("a count of the wave");
        assert!(e.contains("s49 holds"), "{e}");
        let mut w = cross(&COUNT, &BLOCK, COPY, EXPORT);
        let at = w.iter().rposition(|x| *x == 0xBFA3_FFE3).unwrap();
        w[at] = 0x8F2D_8C2E;
        let e = run(&w).expect_err("the count written in one arm");
        assert!(e.contains("s49 holds"), "{e}");
    }

    #[test]
    fn a_scalar_operation_writes_vcc_lo_as_a_spare_register() {
        let w = program(&[
            0x876A_FF10, 0x0000_3FFF,
            0x9791_116A,
            0x7E08_0211,
            0x7E04_026A,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("s106 = t") && h.contains("(s106 << 2u) + ") && h.contains("v2 = s106;"), "{h}");
        compiles("vcc_lo", &h);
        let old = super::without(|| run(&w)).expect_err("refused without the rule");
        assert!(old.contains("S_AND_B32 into special register 106"), "{old}");
    }

    #[test]
    fn half_of_a_lane_mask_in_vcc_is_not_read_as_the_mask() {
        let w = program(&[
            0x7D88_002A,
            0x876B_FF10, 0x0000_3FFF,
            0x0208_0702,
        ]);
        let e = run(&w).expect_err("half a mask is not the mask");
        assert!(e.contains("VCC holds Unknown where a lane mask is read"), "{e}");
        let w = program(&[
            0x7D88_002A,
            0x8711_FF10, 0x0000_3FFF,
            0xBEEB_0311,
            0x0208_0702,
        ]);
        let e = run(&w).expect_err("half a mask is not the mask");
        assert!(e.contains("where a lane mask is read"), "{e}");
        let w = program(&[
            0x7D88_002A,
            0x0208_0702,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        compiles("vcc_mask", &h);
    }

    #[test]
    fn half_of_a_lane_mask_in_an_sgpr_pair_is_not_read_as_the_mask() {
        let w = program(&[
            0x7D88_002A,
            0xBE8A_046A,
            0xBE8B_0310,
            0xD501_0004, 0x002A_0702,
        ]);
        let e = run(&w).expect_err("half a mask is not the mask");
        assert!(e.contains("s10 holds Mask("), "{e}");
        super::without(|| run(&w)).unwrap_or_else(|e| panic!("{e}"));
        let w = program(&[
            0x7D88_002A,
            0xBE8A_046A,
            0xBE8B_0310,
            0xBEFE_040A,
            0x7E08_0210,
        ]);
        run(&w).expect_err("half a mask is not EXEC");
        let w = program(&[
            0x7D88_002A,
            0xBE8A_046A,
            0xD501_0004, 0x002A_0702,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        compiles("sgpr_pair", &h);
    }

    #[test]
    fn a_move_into_half_of_vcc_leaves_no_whole_mask_in_a_vertex_shader() {
        let w: [u32; 8] = [
            0x7D88_0008,
            0xBEEB_0309,
            0xBF86_0001,
            0x7E02_0208,
            0xF800_08CF, 0x0100_0100,
            0xBF81_0000,
            0xBF81_0000,
        ];
        let bytes: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        let vs = || crate::translate::translate_exports(crate::translate::Stage::Vertex, &ins, &[], None).map(|t| t.hlsl(0)).map_err(|e| e.0);
        let e = vs().expect_err("half a mask is not the mask");
        assert!(e.contains("VCC holds Unknown where a lane mask is read"), "{e}");
        let old = super::without(vs).expect_err("the skipped code is refused in a vertex shader");
        assert!(old.contains("+0xc V_MOV_B32"), "{old}");
    }

    #[test]
    fn a_move_into_half_of_vcc_leaves_no_whole_mask_for_a_branch() {
        let w = program(&[
            0x7D88_002A,
            0x8711_FF10, 0x0000_3FFF,
            0xBEEB_0311,
            0xBF86_0001,
            0x7E08_0210,
        ]);
        let e = run(&w).expect_err("half a mask is not the mask");
        assert!(e.contains("+0x38: VCC holds Unknown where a lane mask is read"), "{e}");
        let old = super::without(|| run(&w)).unwrap_or_else(|e| panic!("{e}"));
        assert!(old.contains("if ("), "{old}");
        let w = program(&[
            0x7D88_002A,
            0xBE8A_046A,
            0x7D88_002B,
            0xBEEA_030A,
            0xBEEB_030B,
            0x0208_0702,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        compiles("vcc_pair", &h);
    }
}
