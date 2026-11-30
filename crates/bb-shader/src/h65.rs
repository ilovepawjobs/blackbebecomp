
use super::{Instr, MDef, MRef, MaskFacts, Stage, Tx, S};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
struct Made {
    plain: bool,
    depth: usize,
    top: u32,
    targets: Vec<usize>,
}

#[derive(Clone, Default)]
pub(super) struct H65 {
    pub(super) on: bool,
    pub(super) joining: bool,
    made: Vec<Made>,
    open: Vec<u32>,
    next_block: u32,
    phi: BTreeMap<u32, (u32, usize)>,
    next_join: u32,
    short: BTreeMap<(usize, u32), Option<Vec<S>>>,
    way: BTreeMap<u32, (u32, usize)>,
}

thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static OFF2: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static OFF3: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static R2_OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn r3_off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF3.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H65_R3_OFF").is_some())
}

#[cfg(test)]
fn without3<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF3.with(|o| o.replace(true));
    let r = f();
    OFF3.with(|o| o.set(prev));
    r
}

#[cfg(test)]
fn without2<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF2.with(|o| o.replace(true));
    let r = f();
    OFF2.with(|o| o.set(prev));
    r
}

#[cfg(test)]
fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

impl H65 {
    pub(super) fn new(h9_on: bool) -> H65 {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let off = OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H65_OFF").is_some());
        H65 { on: h9_on && !off, ..Default::default() }
    }
}

fn trace_regs() -> &'static Option<Vec<usize>> {
    static T: std::sync::OnceLock<Option<Vec<usize>>> = std::sync::OnceLock::new();
    T.get_or_init(|| std::env::var("BLACKBEBE_H65_TRACE").ok().map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect()))
}

fn trace() -> bool {
    trace_regs().is_some()
}

type Way = BTreeMap<u32, usize>;

#[derive(Clone, Default)]
struct Lanes {
    pos: Vec<MRef>,
    neg: Vec<MRef>,
}

impl Lanes {
    fn and(&self, x: MRef, on: bool) -> Lanes {
        let mut l = self.clone();
        if on { l.pos.push(x) } else { l.neg.push(x) }
        l
    }
}

impl Tx {
    fn h65_active(&self) -> bool {
        self.h65.on && self.stage == Stage::Pixel && self.loops.is_empty()
    }

    pub(super) fn h65_trace(&self, i: &Instr) {
        let Some(regs) = trace_regs() else { return };
        if self.stage != Stage::Pixel {
            return;
        }
        let mut line = format!("h65 +{:#x} {:<22} ex {}{}", i.at, i.name, if self.masked { self.ex_id.map(|e| format!("lm{e}")).unwrap_or("?".into()) } else { "all".into() }, if self.ex_poison { " POISON" } else { "" });
        if let Some(e) = self.ex_id.filter(|_| self.masked) {
            line += &format!(" {:?} {:?}", self.mfacts[e as usize], self.mdef[e as usize]);
        }
        for &n in regs {
            match self.s.get(n) {
                Some(S::Mask(m)) => line += &format!(" | s{n}=lm{m} {:?} {:?}", self.mfacts[*m as usize], self.mdef[*m as usize]),
                Some(x) => line += &format!(" | s{n}={x:?}"),
                None => {}
            }
        }
        eprintln!("{line}");
    }

    pub(super) fn h65_made(&mut self) {
        let m = Made {
            plain: self.loops.is_empty() && self.discarding == 0,
            depth: self.h65.open.len(),
            top: self.h65.open.last().copied().unwrap_or(0),
            targets: self.allow.iter().map(|(t, _)| *t).collect(),
        };
        self.h65.made.push(m);
    }

    pub(super) fn h65_block(&mut self, enter: bool) {
        if enter {
            self.h65.next_block += 1;
            let id = self.h65.next_block;
            self.h65.open.push(id);
        } else {
            self.h65.open.pop();
        }
    }

    pub(super) fn h65_join(&mut self, joined: &[u32], sides: usize) {
        if !(self.h65_active() && (self.h33.joining || (self.h65.joining && !r3_off()))) {
            return;
        }
        self.h65.next_join += 1;
        let j = self.h65.next_join;
        for &p in joined {
            self.h65.phi.insert(p, (j, sides));
        }
    }

    pub(super) fn h65_short(&mut self, t: usize, m: u32, s: &[S]) {
        if !self.h65.on {
            return;
        }
        let v = if self.h65.short.contains_key(&(t, m)) || !self.loops.is_empty() { None } else { Some(s.to_vec()) };
        self.h65.short.insert((t, m), v);
    }

    fn h65_ran(&self, c: u32, extra: &[usize]) -> bool {
        let Some(m) = self.h65.made.get(c as usize) else { return false };
        m.plain
            && m.depth <= self.h65.open.len()
            && (m.depth == 0 || self.h65.open[m.depth - 1] == m.top)
            && m.targets.iter().all(|t| extra.contains(t) || self.allow.iter().any(|(u, _)| u == t))
    }

    fn h65_joins(&self, r: MRef, out: &mut BTreeMap<u32, usize>, seen: &mut Vec<u32>) {
        let MRef::Id(c) = r else { return };
        if seen.contains(&c) || seen.len() > 200 {
            return;
        }
        seen.push(c);
        if let Some(&(j, n)) = self.h65.phi.get(&c) {
            out.insert(j, n);
        }
        if let Some(&(x, _)) = self.mfacts[c as usize].known.and_then(|k| self.h65.way.get(&k)) {
            self.h65_joins(MRef::Id(x), out, seen);
        }
        match &self.mdef[c as usize] {
            MDef::And(a, b) | MDef::Or(a, b) | MDef::AndNot(a, b) => {
                self.h65_joins(*a, out, seen);
                self.h65_joins(*b, out, seen);
            }
            MDef::Phi(sides) => {
                for s in sides.clone() {
                    self.h65_joins(s, out, seen);
                }
            }
            MDef::Opaque => {}
        }
    }

    fn h65_ways(joins: &BTreeMap<u32, usize>) -> Option<Vec<Way>> {
        let mut ways: Vec<Way> = vec![Way::new()];
        for (&j, &n) in joins {
            if ways.len() * n > 512 {
                return None;
            }
            ways = ways.into_iter().flat_map(|w| (0..n).map(move |k| {
                let mut w = w.clone();
                w.insert(j, k);
                w
            })).collect();
        }
        Some(ways)
    }

    fn h65_side(&self, r: MRef, w: &Way) -> MRef {
        let mut r = r;
        for _ in 0..64 {
            let MRef::Id(c) = r else { return r };
            let (Some(&(j, _)), MDef::Phi(sides)) = (self.h65.phi.get(&c), &self.mdef[c as usize]) else { return r };
            let Some(&k) = w.get(&j) else { return r };
            r = sides[k];
        }
        MRef::Other
    }

    fn h65_val(&self, r: MRef, w: &Way, m: u32, depth: u32) -> MRef {
        let r = self.h65_side(r, w);
        let MRef::Id(c) = r else { return r };
        if depth > 24 {
            return MRef::Other;
        }
        if c == m || self.idfacts(c).lies_within(m) {
            return MRef::None;
        }
        if let Some(b) = self.h33_konst(c) {
            return if b { MRef::All } else { MRef::None };
        }
        if self.all_lanes[c as usize] {
            return MRef::All;
        }
        let v = |x| self.h65_val(x, w, m, depth + 1);
        match self.mdef[c as usize].clone() {
            MDef::And(p, q) => match (v(p), v(q)) {
                (MRef::None, _) | (_, MRef::None) => MRef::None,
                (MRef::All, x) | (x, MRef::All) => x,
                _ => MRef::Other,
            },
            MDef::Or(p, q) => match (v(p), v(q)) {
                (MRef::All, _) | (_, MRef::All) => MRef::All,
                (MRef::None, x) | (x, MRef::None) => x,
                _ => MRef::Other,
            },
            MDef::AndNot(p, q) => match (v(p), v(q)) {
                (MRef::None, _) | (_, MRef::All) => MRef::None,
                (x, MRef::None) => x,
                _ => MRef::Other,
            },
            MDef::Phi(sides) => {
                let vs: Vec<MRef> = sides.iter().map(|s| v(*s)).collect();
                if vs.iter().all(|x| *x == vs[0]) { vs[0] } else { MRef::Other }
            }
            MDef::Opaque => MRef::Other,
        }
    }

    fn h65_inside(&self, l: &Lanes, g: Option<u32>, w: &Way) -> bool {
        let (mut pos, mut neg): (Vec<MRef>, Vec<MRef>) = (Vec::new(), Vec::new());
        let mut todo: Vec<(MRef, bool, u32)> = l.pos.iter().map(|x| (*x, true, 0)).chain(l.neg.iter().map(|x| (*x, false, 0))).collect();
        while let Some((x, on, d)) = todo.pop() {
            let y = self.h65_side(x, w);
            if y != x {
                todo.push((y, on, d + 1));
            }
            let list = if on { &mut pos } else { &mut neg };
            if list.contains(&x) || list.len() > 64 {
                continue;
            }
            list.push(x);
            let MRef::Id(c) = x else { continue };
            if d > 8 {
                continue;
            }
            match (&self.mdef[c as usize], on) {
                (MDef::And(a, b), true) | (MDef::Or(a, b), false) => {
                    todo.push((*a, on, d + 1));
                    todo.push((*b, on, d + 1));
                }
                _ => {}
            }
        }
        let within = |x: MRef, y: MRef| x != MRef::Other && y != MRef::Other && (x == y || self.within_at(x, y, 0));
        if pos.contains(&MRef::None) || neg.contains(&MRef::All) {
            return true;
        }
        if !r3_off() && pos.iter().any(|p| neg.iter().any(|n| matches!(n, MRef::Id(_)) && within(*p, *n))) {
            return true;
        }
        let Some(g) = g else { return false };
        let gi = MRef::Id(g);
        if pos.iter().any(|p| within(*p, gi)) {
            return true;
        }
        if trace() {
            eprintln!("h65:   inside lm{g}? spread +{pos:?} -{:?}", neg.iter().map(|n| (*n, if let MRef::Id(c) = n { self.mdef[*c as usize].clone() } else { MDef::Opaque })).collect::<Vec<_>>());
        }
        neg.iter().any(|n| match n {
            MRef::Id(c) => match self.mdef[*c as usize] {
                MDef::AndNot(a, b) => (within(b, gi) || within(self.h65_side(b, w), gi)) && pos.iter().any(|p| within(*p, a) || within(*p, self.h65_side(a, w))),
                _ => false,
            },
            _ => false,
        })
    }

    fn h65_good(&self, r: MRef, l: &Lanes, w: &Way, extra: &mut Vec<usize>, depth: u32) -> bool {
        let MRef::Id(c) = r else { return r != MRef::Other || (!r3_off() && self.h65_inside(l, None, w)) };
        if depth > 24 {
            return false;
        }
        if self.mfacts[c as usize].known.is_none() {
            return true;
        }
        if let (Some(&(j, _)), MDef::Phi(sides)) = (self.h65.phi.get(&c), &self.mdef[c as usize]) {
            if let Some(&k) = w.get(&j) {
                if self.h65_ran(c, extra) {
                    return self.h65_good(sides[k], l, w, extra, depth + 1);
                }
            }
        }
        let f = &self.mfacts[c as usize];
        let Some(g) = f.known else { return true };
        if let Some(&(x, t)) = self.h65.way.get(&g) {
            let n = extra.len();
            extra.push(t);
            let ok = self.h65_good(MRef::Id(x), l, w, extra, depth + 1);
            extra.truncate(n);
            return ok;
        }
        if self.h65_ran(c, extra) {
            let good = |x: MRef, l: &Lanes| self.h65_good(x, l, w, &mut extra.clone(), depth + 1);
            let split = match self.mdef[c as usize] {
                MDef::And(a, b) => (good(a, l) && good(b, &l.and(a, true))) || (good(b, l) && good(a, &l.and(b, true))),
                MDef::Or(a, b) => (good(a, l) && good(b, &l.and(a, false))) || (good(b, l) && good(a, &l.and(b, false))),
                MDef::AndNot(a, b) => good(b, l) && good(a, &l.and(b, false)),
                _ => false,
            };
            if split {
                return true;
            }
        }
        let ok = self.h65_inside(l, (g != u32::MAX).then_some(g), w);
        if trace() && !ok {
            eprintln!("h65:   not good: lm{c} {:?} known on lm{g}, lanes +{:?} -{:?}, way {w:?}", self.mdef[c as usize], l.pos, l.neg);
        }
        ok
    }

    pub(super) fn h65_close(&mut self, t: usize, n: usize, c: u32, a: u32, lines: &mut Vec<String>) -> Option<u32> {
        if !self.h65_active() {
            return None;
        }
        let jumps: Vec<(u32, Option<Vec<S>>)> = self.h65.short.iter().filter(|((x, _), _)| *x == t).map(|((_, m), s)| (*m, s.clone())).collect();
        if jumps.is_empty() {
            return None;
        }
        let mut joins = BTreeMap::new();
        let mut seen = Vec::new();
        self.h65_joins(MRef::Id(c), &mut joins, &mut seen);
        self.h65_joins(MRef::Id(a), &mut joins, &mut seen);
        let ways = Self::h65_ways(&joins)?;
        for (m, s) in &jumps {
            let s = s.as_ref()?;
            if self.mfacts[*m as usize].known.is_some() {
                return None;
            }
            let want = match self.mask_in(s, n) {
                Some((_, _, true)) => MRef::All,
                Some(_) if s.get(n) == Some(&S::Const(0)) => MRef::None,
                _ => return None,
            };
            let mut placed = false;
            for w in &ways {
                if self.h65_side(MRef::Id(a), w) != MRef::Id(*m) {
                    continue;
                }
                placed = true;
                let v = self.h65_val(MRef::Id(c), w, *m, 0);
                if trace() {
                    eprintln!("h65: close at {t}: s{n} = lm{c}, jump on no lane of lm{m}, way {w:?}: {v:?} (arrives {want:?})");
                }
                if v != want {
                    return None;
                }
            }
            if !placed {
                return None;
            }
        }
        let k = self.new_mask(false);
        self.mfacts[k as usize] = MaskFacts { known: Some(u32::MAX), ..MaskFacts::default() };
        let p = self.new_mask(false);
        self.mfacts[p as usize] = MaskFacts { known: Some(k), ..MaskFacts::default() };
        self.h65.way.insert(k, (c, t));
        lines.push(format!("lm{p} = lm{c};"));
        if trace() {
            eprintln!("h65: close at {t}: s{n} = lm{c} -> lm{p} known on K lm{k}");
        }
        Some(p)
    }

    pub(super) fn h65_cmp_facts(&self) -> Result<Option<MaskFacts>, super::Error> {
        if !(self.h65.on && self.stage == Stage::Pixel) || OFF2.with(|o| o.get()) || *R2_OFF.get_or_init(|| std::env::var_os("BLACKBEBE_H65_R2_OFF").is_some()) {
            return Ok(None);
        }
        if !self.masked {
            return Ok(Some(MaskFacts::default()));
        }
        self.ex_read()?;
        Ok(Some(self.exec_facts()))
    }

    pub(super) fn h65_read(&self, o: super::Operand, lanes: bool) -> bool {
        if !self.h65_active() || r3_off() || (lanes && self.masked && (self.ex_poison || self.ex_id.is_none())) {
            return false;
        }
        let y = self.mref(o);
        let x = if lanes && self.masked { self.ex_id.map(MRef::Id).unwrap_or(MRef::Other) } else { MRef::All };
        let mut joins = BTreeMap::new();
        let mut seen = Vec::new();
        self.h65_joins(x, &mut joins, &mut seen);
        self.h65_joins(y, &mut joins, &mut seen);
        let Some(ways) = Self::h65_ways(&joins) else { return false };
        let l = Lanes { pos: if x == MRef::All { Vec::new() } else { vec![x] }, neg: Vec::new() };
        let ok = ways.iter().all(|w| self.h65_good(y, &l, w, &mut Vec::new(), 0));
        if trace() {
            eprintln!("h65: read {o:?} = {y:?} in lanes {x:?}: whole on {} ways: {ok}", ways.len());
        }
        ok
    }

    pub(super) fn h65_refine(&self, op: &str, ra: MRef, rb: MRef, fx: &MaskFacts, fy: &MaskFacts, f: &mut MaskFacts) {
        if !self.h65_active() || (self.h65.way.is_empty() && r3_off()) || f.known.is_none() {
            return;
        }
        let k_of = |fz: &MaskFacts| fz.known.filter(|k| self.h65.way.contains_key(k) || !r3_off());
        let (x, y) = match op {
            "S_AND" | "S_ANDN2" if fx.known.is_none() && k_of(fy).is_some() => (ra, rb),
            "S_AND" if fy.known.is_none() && k_of(fx).is_some() => (rb, ra),
            _ => return,
        };
        let mut joins = BTreeMap::new();
        let mut seen = Vec::new();
        self.h65_joins(x, &mut joins, &mut seen);
        self.h65_joins(y, &mut joins, &mut seen);
        let Some(ways) = Self::h65_ways(&joins) else { return };
        let l = Lanes { pos: vec![x], neg: Vec::new() };
        let ok = ways.iter().all(|w| self.h65_good(y, &l, w, &mut Vec::new(), 0));
        if trace() {
            eprintln!("h65: {op} {x:?} {y:?}: whole on {} ways: {ok}", ways.len());
        }
        if ok {
            f.known = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{without, without2, without3};
    use crate::translate::{translate_exports_wave, Stage};

    fn ps(w: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        translate_exports_wave(Stage::Pixel, &ins, &[(11, 0)], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(true)).map(|t| t.hlsl(2)).map_err(|e| e.0)
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h65_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn words() -> Vec<u32> {
        vec![
            0xc8140700,
            0xc8150701,
            0xbe93037e,
            0x7c080a80,
            0xbe8f036a,
            0xbf01820b,
            0xbf84001b,
            0xbf00830b,
            0xbf84000b,
            0xbe8c076a,
            0xbe8c3c0c,
            0xbf880005,
            0x8a0c7e0c,
            0xbf850002,
            0xbe8f03c1,
            0xbf820016,
            0xbe8f03c1,
            0xbefe030c,
            0x7c1a0a80,
            0xbf82000f,
            0xbf00810b,
            0xbf84000a,
            0xbe8c3c6a,
            0xbf880005,
            0x8a0c7e0c,
            0xbf850002,
            0xbe8f0380,
            0xbf82000a,
            0xbe8f0380,
            0xbefe030c,
            0x7c1a0a80,
            0xbf820003,
            0xbeea03c1,
            0xbf820001,
            0xbeea03c1,
            0x8a0f7e0f,
            0x870c7e6a,
            0x880f0c0f,
            0xbe8f070f,
            0x8a130f13,
            0xbefe0913,
            0x7e000280,
            0xbf810000,
        ]
    }

    #[test]
    fn a_discard_switch_with_jumps_to_its_end() {
        let w = words();
        let h = ps(&w).unwrap_or_else(|e| panic!("{e}"));
        compiles("switch", &h);
        let e = without(|| ps(&w)).expect_err("translated without the rule");
        assert!(e.contains("S_WQM_B32: Sgpr(19) holds a lane mask known only on some lanes"), "{e}");
    }

    #[test]
    fn a_jump_with_another_constant_is_refused() {
        let mut w = words();
        w[14] = 0xbe8f0380;
        let e = ps(&w).expect_err("translated");
        assert!(e.contains("known only on some lanes"), "{e}");
    }

    #[test]
    fn a_reader_outside_the_switch_exec_is_refused() {
        let mut w = words();
        w.insert(5, 0xbefe036a);
        let e = ps(&w).expect_err("translated");
        assert!(e.contains("known only on some lanes"), "{e}");
    }

    #[test]
    fn a_half_compare_lies_within_exec() {
        let w = [
            0xc8140700u32,
            0xc8150701,
            0x7c280a80,
            0xbf880003,
            0x7db20a80,
            0x7e000280,
            0xbf810000,
            0xbf810000,
        ];
        let h = ps(&w).unwrap_or_else(|e| panic!("{e}"));
        compiles("half_cmpx", &h);
        let e = without2(|| ps(&w)).expect_err("translated without the rule");
        assert!(e.contains("runs in lanes outside"), "{e}");
    }

    fn corpus_ps(n: &str) -> Option<Result<String, String>> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/corpus");
        let dir = if dir.exists() { dir } else { std::path::PathBuf::from("runs/corpus") };
        let (Ok(code), Ok(packet), Ok(meta)) = (std::fs::read(dir.join(format!("{n}_ps_isa.bin"))), std::fs::read(dir.join(format!("{n}_sg_packet.bin"))), std::fs::read(dir.join(format!("{n}_ps_isameta.bin")))) else { return None };
        let packet: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let e = crate::translate::packet_exports(&packet);
        let ins = crate::decode::decode(&code).unwrap();
        Some(crate::translate::with_code(&code, || translate_exports_wave(Stage::Pixel, &ins, &crate::translate::user_layout(&meta), e, crate::translate::packet_ps_wave32(&packet))).map(|t| t.hlsl(8)).map_err(|e| e.0))
    }

    #[test]
    fn the_title_021179_switch() {
        let Some(r) = corpus_ps("021179") else { return };
        let h = r.unwrap_or_else(|e| panic!("{e}"));
        compiles("t021179", &h);
        let e = without3(|| corpus_ps("021179").unwrap()).expect_err("translated without rule 3");
        assert!(e.contains("S_WQM_B32: Sgpr(19) holds a lane mask known only on some lanes"), "{e}");
    }
}
