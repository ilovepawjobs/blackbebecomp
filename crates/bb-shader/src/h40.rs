
use super::{Error, Stage, Tx, S};
use crate::decode::{Format, Instr, Operand};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

thread_local! {
    static OFF: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H40_OFF").as_deref() == Ok("1"))
}

thread_local! {
    static GROUP: Cell<bool> = const { Cell::new(false) };
}

thread_local! {
    static NO_GROUP: Cell<bool> = const { Cell::new(false) };
}

fn group_off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    NO_GROUP.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H40_GROUP_OFF").as_deref() == Ok("1"))
}

#[cfg(test)]
pub(super) fn without_group<T>(f: impl FnOnce() -> T) -> T {
    NO_GROUP.with(|o| o.set(true));
    let r = f();
    NO_GROUP.with(|o| o.set(false));
    r
}

pub(super) fn retry(first: Result<super::Translation, Error>, again: impl FnOnce() -> Result<super::Translation, Error>) -> Result<super::Translation, Error> {
    let e = match first {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    if off() || group_off() {
        return Err(e);
    }
    let prev = GROUP.with(|m| m.replace(true));
    let r = again();
    GROUP.with(|m| m.set(prev));
    let at = |m: &str| m.strip_prefix("+0x").and_then(|r| usize::from_str_radix(r.split(|c: char| !c.is_ascii_hexdigit()).next().unwrap_or(""), 16).ok());
    match r {
        Ok(t) => Ok(t),
        Err(e2) => Err(if at(&e2.0) > at(&e.0) { e2 } else { e }),
    }
}

#[cfg(test)]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    OFF.with(|o| o.set(true));
    let r = f();
    OFF.with(|o| o.set(false));
    r
}

#[derive(Clone, Debug, Default)]
pub(super) struct H40 {
    run: BTreeMap<u32, u32>,
    any: BTreeMap<u32, (u32, usize)>,
    then: Option<u32>,
    cond: Option<u32>,
    open: Vec<(u32, bool)>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Prov {
    wave: BTreeSet<u32>,
    base: BTreeSet<u32>,
    lo: BTreeSet<u32>,
    tn: BTreeSet<u32>,
}

impl Prov {
    pub(super) fn is_wave(&self, n: u32) -> bool {
        self.wave.contains(&n)
    }

    pub(super) fn join(&mut self, o: &Prov) {
        self.wave.retain(|n| o.wave.contains(n));
        self.base.retain(|n| o.base.contains(n));
        self.lo.retain(|n| o.lo.contains(n));
        self.tn.retain(|n| o.tn.contains(n));
    }
}

pub(super) enum Pre {
    None,
    Wave(u32),
    Base(u32),
    Lo(u32),
    Tn(u32),
    Run { u: u32, exec: bool, d: u32 },
}

enum Side {
    Run(u32),
    All,
    Uniform(String),
    Other,
}

impl Tx {
    fn h40_here(&self) -> bool {
        !off() && self.stage == Stage::Mesh && !self.wave32 && !self.ngg.waterfall && self.discarding == 0 && !self.divergent_here() && self.rename.is_empty() && self.numthreads[0] % 64 == 0
    }

    pub(super) fn h40_pre(&mut self, i: &Instr) -> Pre {
        if !self.h40_here() {
            return Pre::None;
        }
        let sop2 = || (i.src(7, 0), i.src(15, 8), i.bits(22, 16));
        match i.name {
            "S_BFE_U32" if i.format == Format::Sop2 => {
                let (a, b, d) = sop2();
                if matches!(self.sval(a), S::WaveInfo) && self.sval(b) == S::Const(0x0004_0018) && d < 106 {
                    return Pre::Wave(d);
                }
            }
            "S_LSHL_B32" if i.format == Format::Sop2 => {
                let (a, b, d) = sop2();
                if matches!(a, Operand::Sgpr(n) if self.ngg.h40.wave.contains(&(n as u32))) && self.sval(b) == S::Const(6) && d < 106 {
                    return Pre::Base(d);
                }
            }
            "S_MOV_B32" if i.format == Format::Sop1 => {
                let (a, d) = (i.src(7, 0), i.bits(22, 16));
                if let (Operand::Sgpr(n), true) = (a, d < 106) {
                    if self.ngg.h40.wave.contains(&(n as u32)) {
                        return Pre::Wave(d);
                    }
                    if self.ngg.h40.base.contains(&(n as u32)) {
                        return Pre::Base(d);
                    }
                }
            }
            "S_MOV_B64" if i.format == Format::Sop1 => {
                if let Some((d, n)) = super::h61::copies(i).first().copied() {
                    if self.ngg.h40.wave.contains(&n) {
                        return Pre::Wave(d);
                    }
                }
            }
            "V_MBCNT_LO_U32_B32" | "V_MBCNT_HI_U32_B32" if !self.masked && matches!(i.format, Format::Vop3a | Format::Vop3b) => {
                let (a, b, d) = (i.src(40, 32), i.src(49, 41), i.bits(7, 0));
                if a != Operand::Int(-1) {
                    return Pre::None;
                }
                if i.name == "V_MBCNT_LO_U32_B32" {
                    let small = match b {
                        Operand::Sgpr(n) => self.ngg.h40.base.contains(&(n as u32)) || matches!(self.s[n as usize], S::Const(c) if c <= 0x1_0000),
                        Operand::Int(c) => (0..=64).contains(&c),
                        Operand::Literal(c) => c <= 0x1_0000,
                        _ => false,
                    };
                    if small {
                        return Pre::Lo(d);
                    }
                } else if matches!(b, Operand::Vgpr(n) if self.ngg.h40.lo.contains(&(n as u32))) {
                    return Pre::Tn(d);
                }
            }
            "V_MOV_B32" if !self.masked && i.format == Format::Vop1 => {
                if matches!(i.src(8, 0), Operand::Vgpr(n) if self.ngg.h40.tn.contains(&(n as u32))) {
                    return Pre::Tn(i.bits(24, 17));
                }
            }
            n if (n.starts_with("V_CMP_") || n.starts_with("V_CMPX_")) && (n.ends_with("_U32") || n.ends_with("_I32")) => return self.h40_compare(i),
            "S_AND_B64" | "S_OR_B64" if i.format == Format::Sop2 => return self.h40_mask_op(i),
            _ => {}
        }
        Pre::None
    }

    fn h40_compare(&mut self, i: &Instr) -> Pre {
        let n = i.name;
        let cmpx = n.starts_with("V_CMPX_");
        let (a, b, d) = match i.format {
            Format::Vopc if !matches!(i.bits(8, 0), 233 | 234 | 249 | 250) => (i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as u8), 106),
            Format::Vop3a | Format::Vop3b if i.op < 256 => (i.src(40, 32), i.src(49, 41), i.bits(7, 0)),
            _ => return Pre::None,
        };
        let test = &n[if cmpx { 7 } else { 6 }..n.len() - 4];
        let tn = |o: Operand| match o {
            Operand::Vgpr(v) if self.ngg.h40.tn.contains(&(v as u32)) => Some(v as u32),
            _ => None,
        };
        let scalar = |o: Operand| matches!(o, Operand::Sgpr(k) if k < 106) || matches!(o, Operand::Int(_) | Operand::Literal(_));
        let (s, v, first) = match (tn(a), tn(b), test) {
            (None, Some(v), "GT" | "GE") if scalar(a) => (a, v, true),
            (Some(v), None, "LT" | "LE") if scalar(b) => (b, v, false),
            _ => return Pre::None,
        };
        let under = match (self.masked, self.ex_id) {
            (false, _) => None,
            (true, Some(e)) if !self.ex_poison => match self.h40.run.get(&e) {
                Some(u) => Some(*u),
                None => return Pre::None,
            },
            _ => return Pre::None,
        };
        if let Operand::Sgpr(k) = s {
            if !matches!(self.s[k as usize], S::Value | S::Const(_) | S::User(_) | S::Lin { .. } | S::UserOr { .. } | S::Group(_)) {
                return Pre::None;
            }
        }
        let Ok(x) = self.u(s) else { return Pre::None };
        let b0 = format!("({} - (bb_gidx % 64u))", self.vgpr(v));
        let (x, b0) = if n.ends_with("_I32") { (format!("int({x})"), format!("int({b0})")) } else { (x, b0) };
        let op = match test {
            "GT" => ">",
            "GE" => ">=",
            "LT" => "<",
            _ => "<=",
        };
        let e = if first { format!("{x} {op} {b0}") } else { format!("{b0} {op} {x}") };
        let e = match under {
            Some(u) => format!("lm{u} && ({e})"),
            None => e,
        };
        let u = self.new_mask(true);
        self.line(format!("lm{u} = {e}; // some lane of the wave's thread-number mask"));
        self.h44_count(u, s, v, n, first, test, under.is_some());
        Pre::Run { u, exec: cmpx, d }
    }

    fn h40_mask_op(&mut self, i: &Instr) -> Pre {
        let (a, b, d) = (i.src(7, 0), i.src(15, 8), i.bits(22, 16));
        if d > 106 && d != 126 {
            return Pre::None;
        }
        let side = |tx: &Tx, o: Operand| -> Side {
            if matches!(o, Operand::ExecLo) && tx.ex_poison {
                return Side::Other;
            }
            if let Some(u) = tx.mask_id(o).and_then(|m| tx.h40.run.get(&m).copied().filter(|_| tx.mfacts[m as usize].known.is_none())) {
                return Side::Run(u);
            }
            if tx.all_of(o) {
                return Side::All;
            }
            match tx.mask_any(o) {
                Ok((e, true, f)) if f.known.is_none() => Side::Uniform(e),
                _ => Side::Other,
            }
        };
        let (x, y) = (side(self, a), side(self, b));
        let e = match (i.name, x, y) {
            ("S_AND_B64", Side::Run(p), Side::Run(q)) => format!("lm{p} && lm{q}"),
            ("S_AND_B64", Side::Run(p), Side::All) | ("S_AND_B64", Side::All, Side::Run(p)) => format!("lm{p}"),
            ("S_AND_B64", Side::Run(p), Side::Uniform(w)) | ("S_AND_B64", Side::Uniform(w), Side::Run(p)) => format!("lm{p} && {w}"),
            ("S_OR_B64", Side::Run(p), Side::Run(q)) => format!("lm{p} || lm{q}"),
            _ => return Pre::None,
        };
        let u = self.new_mask(true);
        self.line(format!("lm{u} = {e}; // some lane of the wave's thread-number mask"));
        Pre::Run { u, exec: d == 126, d }
    }

    pub(super) fn h40_post(&mut self, pre: Pre, wmark: usize, vdests: &[u32]) {
        let p = &mut self.ngg.h40;
        for n in &self.swrites[wmark.min(self.swrites.len())..] {
            p.wave.remove(n);
            p.base.remove(n);
        }
        for d in vdests {
            p.lo.remove(d);
            p.tn.remove(d);
        }
        match pre {
            Pre::None => {}
            Pre::Wave(d) => {
                p.wave.insert(d);
            }
            Pre::Base(d) => {
                p.base.insert(d);
            }
            Pre::Lo(d) => {
                p.lo.insert(d);
            }
            Pre::Tn(d) => {
                p.tn.insert(d);
            }
            Pre::Run { u, exec, d } => {
                let id = if exec {
                    self.ex_id.filter(|_| self.masked)
                } else {
                    match self.s.get(d as usize) {
                        Some(S::Mask(id)) => Some(*id),
                        _ => None,
                    }
                };
                if let Some(id) = id.filter(|id| *id > u) {
                    self.h40.run.insert(id, u);
                }
            }
        }
    }

    pub(super) fn h40_loop(&mut self, code: &[Instr], head: usize, latch: usize) {
        if self.stage != Stage::Mesh {
            return;
        }
        self.ngg.h40.wave.clear();
        self.ngg.h40.base.clear();
        for i in &code[head.min(code.len())..(latch + 1).min(code.len())] {
            for d in self.mesh_dests(i) {
                self.ngg.h40.lo.remove(&d);
                self.ngg.h40.tn.remove(&d);
            }
            if i.name == "V_WRITELANE_B32" {
                let d = i.bits(7, 0);
                self.ngg.h40.lo.remove(&d);
                self.ngg.h40.tn.remove(&d);
            }
        }
    }

    pub(super) fn h40_some_lane(&self, id: u32) -> Option<Option<u32>> {
        if off() || self.stage != Stage::Mesh || self.mfacts[id as usize].known.is_some() {
            return None;
        }
        self.h40.run.get(&id).copied().or(self.h40.any.get(&id).map(|a| a.0)).map(Some)
    }

    fn h40_group_here(&self) -> bool {
        GROUP.with(|g| g.get()) && !self.wave32 && self.depth as usize == self.h40.open.len() && self.loops.is_empty() && self.h36_wave_level() && !self.ngg.waterfall && self.numthreads[0] % 64 == 0
    }

    fn h40_reduce(&mut self, id: u32) -> u32 {
        let u = self.new_mask(true);
        let open = self.h40.open.clone();
        let mut bit = format!("lm{id}");
        for (c, neg) in open.iter().rev() {
            self.line("}".into());
            bit = format!("{}lm{c} && {bit}", if *neg { "!" } else { "" });
        }
        self.line(format!("bb_h40_any[bb_gidx] = ({bit}) ? 1u : 0u;"));
        self.line("GroupMemoryBarrierWithGroupSync();".into());
        self.line(format!("lm{u} = false;"));
        self.line(format!("{{ for (uint bb_k = 0u; bb_k < 64u; bb_k++) {{ lm{u} = lm{u} || bb_h40_any[(bb_gidx / 64u) * 64u + bb_k] != 0u; }} }} // some lane of the wave's mask, through group memory"));
        self.line("GroupMemoryBarrierWithGroupSync();".into());
        for (c, neg) in &open {
            self.line(format!("if ({}lm{c}) {{", if *neg { "!" } else { "" }));
        }
        self.h40.any.insert(id, (u, open.len()));
        u
    }

    pub(super) fn h40_scc(&mut self) -> bool {
        if off() || self.stage != Stage::Mesh || !self.scc_bad || self.wrapping || self.ngg.inner_copy {
            return false;
        }
        let Some(id) = self.scc_mask else { return false };
        if self.mfacts[id as usize].known.is_some() {
            return false;
        }
        let u = match self.some_lane(id) {
            Some(Some(u)) => u,
            Some(None) => {
                self.line("scc = 1u;".into());
                return true;
            }
            None if self.h40_group_here() => self.h40_reduce(id),
            None => return false,
        };
        self.line(format!("scc = lm{u} ? 1u : 0u;"));
        true
    }

    pub(super) fn h40_first_lane(&mut self, n: u32, d: u32) -> bool {
        if off() || super::h36::off() || !self.h40_group_here() || self.stage != Stage::Mesh || self.ex_poison {
            return false;
        }
        let mut bit = match (self.masked, self.ex_id) {
            (false, _) => "true".to_string(),
            (true, Some(e)) if self.mfacts[e as usize].known.is_none() && self.some_lane(e) == Some(None) => format!("lm{e}"),
            _ => return false,
        };
        let v = self.vgpr(n);
        let open = self.h40.open.clone();
        for (c, neg) in open.iter().rev() {
            self.line("}".into());
            bit = format!("{}lm{c} && {bit}", if *neg { "!" } else { "" });
        }
        self.line(format!("bb_h40_any[bb_gidx] = ({bit}) ? 1u : 0u;"));
        self.line(format!("bb_h40_val[bb_gidx] = {v};"));
        self.line("GroupMemoryBarrierWithGroupSync();".into());
        self.line(format!("{{ for (uint bb_k = 64u; bb_k > 0u; bb_k--) {{ uint bb_j = (bb_gidx / 64u) * 64u + bb_k - 1u; if (bb_h40_any[bb_j] != 0u) {{ s{d} = bb_h40_val[bb_j]; }} }} }} // the wave's first lane on, through group memory"));
        self.line("GroupMemoryBarrierWithGroupSync();".into());
        for (c, neg) in &open {
            self.line(format!("if ({}lm{c}) {{", if *neg { "!" } else { "" }));
        }
        self.declare_s(d);
        true
    }

    pub(super) fn h40_cond(&mut self, cond: String, plain: bool) -> String {
        self.h40.cond = None;
        if off() || self.stage != Stage::Mesh || !plain || !self.loops.is_empty() || !GROUP.with(|g| g.get()) {
            return cond;
        }
        let u = self.new_mask(true);
        self.line(format!("lm{u} = {cond};"));
        self.h40.cond = Some(u);
        format!("lm{u}")
    }

    pub(super) fn h40_block(&mut self, code: &[Instr], index: &super::At, k: usize, t: usize, hi: usize) -> Result<Option<usize>, Error> {
        if off() || self.stage != Stage::Mesh || !self.loops.is_empty() && self.divergent_here() {
            return Ok(None);
        }
        let i = &code[k];
        let id = match i.name {
            "S_CBRANCH_EXECZ" if self.masked && !self.ex_poison && !self.ex_uniform => self.ex_id,
            "S_CBRANCH_VCCZ" => match self.s[106] {
                S::Mask(m) if !self.masks[m as usize] => Some(m),
                _ => None,
            },
            "S_CBRANCH_SCC0" if self.scc_bad => self.scc_mask.filter(|m| !self.masks[*m as usize]),
            _ => None,
        };
        let Some(id) = id else { return Ok(None) };
        let has_else = t > k + 1 && code[t - 1].name == "S_BRANCH" && super::branch_target(index, &code[t - 1]).is_some_and(|j| j > t);
        if self.mfacts[id as usize].known.is_some() {
            return Ok(None);
        }
        if self.some_lane(id).is_none() && self.h40_group_here() {
            self.h40_reduce(id);
        }
        if has_else {
            return Ok(None);
        }
        if self.h40_some_lane(id).is_none() || self.some_lane(id) == Some(None) {
            return Ok(None);
        }
        let super::Cond::Uniform(c) = self.classify(i)? else { return Ok(None) };
        self.h40.then = Some(id);
        self.h44_block(self.h40.run.get(&id).copied(), &c);
        let next = self.if_else(code, index, k, t, hi, c, None);
        self.h40.then = None;
        self.h44_block_end();
        match next? {
            Some(x) => Ok(Some(x)),
            None => super::err(format!("+{:#x} {}: a wave-level block on a thread-number mask that ends in jumps out of a loop is not written yet", i.at, i.name)),
        }
    }

    pub(super) fn h40_then(&mut self) -> (Option<usize>, bool) {
        self.h44_then();
        let opened = match self.h40.cond.take() {
            Some(u) => {
                self.h40.open.push((u, false));
                true
            }
            None => false,
        };
        let n = self.h40.then.take().map(|id| {
            let n = self.nonempty.len();
            self.nonempty.push(id);
            n
        });
        (n, opened)
    }

    pub(super) fn h40_then_end(&mut self, t: (Option<usize>, bool)) {
        self.h44_then_end();
        if let Some(n) = t.0 {
            self.nonempty.truncate(n);
        }
        if t.1 {
            let n = self.h40.open.len();
            self.h40.any.retain(|_, a| a.1 < n);
            if let Some(o) = self.h40.open.last_mut() {
                o.1 = true;
            }
        }
    }

    pub(super) fn h40_if_end(&mut self, t: (Option<usize>, bool)) {
        self.h44_if_end();
        if t.1 {
            let n = self.h40.open.len();
            self.h40.any.retain(|_, a| a.1 < n);
            self.h40.open.pop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{translate_mesh, MeshInfo};

    fn info() -> MeshInfo {
        MeshInfo { group: 128, lds: 512, clip: 0, cull: 0, topology: 2 }
    }

    fn run(words: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        translate_mesh(&ins, &[], &info()).map_err(|e| e.0)?.hlsl_mesh_depth()
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h40_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ms_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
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

    fn block(cmp: u32) -> Vec<u32> {
        program(&[
            cmp,
            0xBF88_0002,
            0xBE91_0380,
            0x7E04_0210,
            0xBEFE_04C1,
            0x7E08_0211,
        ])
    }

    #[test]
    fn a_jump_on_no_vertex_lane_is_the_waves_own_if() {
        let h = run(&block(0x7DA8_002A)).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("> (v0 - (bb_gidx % 64u)); // some lane of the wave's thread-number mask"), "{h}");
        let wave = h.lines().find(|l| l.contains("some lane of the wave's thread-number mask")).unwrap().trim().split(' ').next().unwrap().to_string();
        assert!(h.contains(&format!("if ({wave}) {{")), "{h}");
        assert!(h.contains("v4 = s17;"), "{h}");
        compiles("block", &h);
        let old = super::without(|| run(&block(0x7DA8_002A))).expect_err("refused without the rule");
        assert!(old.contains("s17 holds Diverged"), "{old}");
    }

    #[test]
    fn a_top_level_mask_that_is_not_a_thread_number_run_goes_through_group_memory() {
        let mut w = block(0x7DA8_042A);
        let at = w.iter().position(|x| *x == 0x7DA8_042A).unwrap();
        w.splice(at..at, [0x7E04_0300, 0x3404_0482]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(!h.contains("thread-number mask"), "{h}");
        assert!(h.contains("bb_h40_any[bb_gidx] = (lm") && h.contains("through group memory") && h.contains("v4 = s17;"), "{h}");
        compiles("group", &h);
    }

    #[test]
    fn a_thread_number_written_under_a_mask_is_not_one() {
        let w = program(&[
            0x7DA8_002A,
            0x7E00_0210,
            0xBEFE_04C1,
            0x7DA8_002B,
            0xBF88_0002,
            0xBE91_0380,
            0x7E04_0210,
            0xBEFE_04C1,
            0x7E08_0211,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(h.matches("thread-number mask").count(), 1, "{h}");
        assert!(h.contains("through group memory"), "{h}");
    }

    #[test]
    fn a_jump_inside_a_wave_level_block_closes_the_if_around_the_group_barrier() {
        let w = program(&[
            0x7DA8_002A,
            0xBF88_0006,
            0x7E04_0300,
            0x3404_0482,
            0x7DA8_042B,
            0xBF88_0002,
            0xBE91_0380,
            0x7E04_0210,
            0xBEFE_04C1,
            0x7E08_0211,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        let lines: Vec<&str> = h.lines().map(|l| l.trim()).collect();
        let store = lines.iter().position(|l| l.starts_with("bb_h40_any[bb_gidx] = (lm")).unwrap_or_else(|| panic!("{h}"));
        assert_eq!(lines[store - 1], "}", "{h}");
        let outer = lines[store].trim_start_matches("bb_h40_any[bb_gidx] = (").split(' ').next().unwrap();
        assert!(lines[store + 1] == "GroupMemoryBarrierWithGroupSync();" && lines[store + 4] == format!("if ({outer}) {{"), "{h}");
        assert!(h.contains("v4 = s17;"), "{h}");
        compiles("split", &h);
        let old = super::without_group(|| run(&w)).expect_err("refused without the second rule");
        assert!(old.contains("s17 holds"), "{old}");
    }

    #[test]
    fn a_first_lane_read_inside_the_vertex_block_goes_through_group_memory() {
        let w = program(&[
            0x7DA8_002A,
            0xBF88_0003,
            0x7E04_0300,
            0x7E26_0502,
            0x7E08_0213,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("bb_h40_val[bb_gidx] = v2;") && h.contains("s19 = bb_h40_val[bb_j];"), "{h}");
        compiles("first", &h);
        let old = super::without_group(|| run(&w)).expect_err("refused without the second rule");
        assert!(old.contains("V_READFIRSTLANE_B32 of a value that differs between the lanes"), "{old}");
    }

    #[test]
    fn a_second_compare_under_the_first_is_the_shorter_run() {
        let w = program(&[
            0x7DA8_002A,
            0x7DA8_002B,
            0xBF88_0002,
            0xBE91_0380,
            0x7E04_0210,
            0xBEFE_04C1,
            0x7E08_0211,
        ]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        let lines: Vec<&str> = h.lines().filter(|l| l.contains("some lane of the wave's thread-number mask")).collect();
        assert_eq!(lines.len(), 2, "{h}");
        let first = lines[0].trim().split(' ').next().unwrap();
        assert!(lines[1].contains(&format!("= {first} && (")), "{h}");
        compiles("nested", &h);
    }
}
