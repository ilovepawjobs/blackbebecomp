
use super::{ExState, MDef, MRef, MaskFacts, Operand, PathEnd, Stage, Tx, S};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
struct Side {
    k: MRef,
    ex: MRef,
    src: MRef,
    allow: Vec<(usize, u32)>,
}

#[derive(Clone, Debug)]
struct Dom {
    p: u32,
    ex: MRef,
    sides: Vec<Side>,
}

#[derive(Clone, Default)]
pub(super) struct H33 {
    pub(super) on: bool,
    pub(super) joining: bool,
    dom: BTreeMap<u32, Dom>,
    ku: BTreeMap<u32, u32>,
    konst: BTreeMap<u32, bool>,
    short: BTreeMap<(usize, u32), Option<Vec<S>>>,
}

thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

impl H33 {
    pub(super) fn new(h9_on: bool) -> H33 {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let off = OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H33_OFF").is_some());
        H33 { on: h9_on && !off, ..Default::default() }
    }
}

fn trace() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var_os("BLACKBEBE_H33_TRACE").is_some())
}

impl Tx {
    pub(super) fn h33_konst(&self, p: u32) -> Option<bool> {
        self.h33.konst.get(&p).copied()
    }

    fn h33_active(&self) -> bool {
        self.h33.on && self.stage == Stage::Pixel
    }

    pub(super) fn h33_dead_join(&self) -> bool {
        self.h33.joining && self.h33_active()
    }

    pub(super) fn h33_source(&self, s: &[S], n: usize) -> bool {
        matches!(s.get(n), Some(S::Mask(p)) if self.h33.konst.contains_key(p) || self.h33.dom.values().any(|d| d.p == *p))
    }

    pub(super) fn h33_quad(&mut self, p: u32, quad: bool) {
        if quad && self.h33_active() && self.loops.is_empty() && self.mfacts[p as usize].known.is_none() {
            self.mfacts[p as usize].quad = true;
        }
    }

    pub(super) fn h33_skipped_consts(&mut self, written: &[u32], end: &[S], m: u32, lines: &mut Vec<String>) {
        if !self.h33_active() || !self.loops.is_empty() {
            return;
        }
        let width = if self.wave32 { 1 } else { 2 };
        for &n in written {
            let n = n as usize;
            if n + width > 106 || self.s[n] != S::Diverged || !matches!(end[n], S::Const(_)) {
                continue;
            }
            let Some((e, _, _)) = self.mask_in(end, n) else { continue };
            if width == 2 && !(self.s[n + 1] == S::Diverged || self.s[n + 1] == end[n + 1]) {
                continue;
            }
            let p = self.new_mask(false);
            self.mfacts[p as usize] = MaskFacts { known: Some(m), ..MaskFacts::default() };
            lines.push(format!("lm{p} = {e};"));
            self.h33.konst.insert(p, e == "true");
            self.s[n] = S::Mask(p);
            if width == 2 {
                self.s[n + 1] = S::MaskHi(p);
            }
            if trace() {
                eprintln!("h33: s{n} = {e} in skipped code -> lm{p} known only on lm{m}");
            }
        }
    }

    pub(super) fn h33_join(&mut self, paths: &[PathEnd], phis: &[(usize, u32)], ex: &ExState) {
        if !self.h33_dead_join() {
            return;
        }
        let exref = |e: &ExState| if e.ex_poison { MRef::Other } else if !e.masked { MRef::All } else { e.ex_id.map(MRef::Id).unwrap_or(MRef::Other) };
        for &(n, p) in phis {
            if self.s.get(n) != Some(&S::Mask(p)) {
                continue;
            }
            let mut dead = false;
            let mut all = None;
            let mut sides = Vec::new();
            for q in paths {
                let k = match self.mask_in(&q.s, n) {
                    None => {
                        dead = true;
                        MRef::None
                    }
                    Some(_) => {
                        let known = self.facts_in(&q.s, n).known;
                        all = MaskFacts::known_of(all, known);
                        match known {
                            None => MRef::All,
                            Some(u32::MAX) => MRef::None,
                            Some(g) => MRef::Id(g),
                        }
                    }
                };
                sides.push(Side { k, ex: exref(&q.ex), src: self.mref_in(&q.s, n), allow: q.ex.allow.clone() });
            }
            if !(dead || all == Some(u32::MAX)) {
                continue;
            }
            let k = self.new_mask(false);
            if trace() {
                eprintln!("h33: join s{n} -> lm{p} known only on lm{k}: ex {:?} sides {sides:?}", exref(ex));
            }
            self.h33.dom.insert(k, Dom { p, ex: exref(ex), sides });
            let f = &mut self.mfacts[p as usize];
            f.known = Some(k);
            f.within.clear();
            f.none = false;
            f.split = None;
            f.quad = false;
            self.masks[p as usize] = false;
            self.all_lanes[p as usize] = false;
        }
    }

    pub(super) fn h33_refine(&mut self, op: &str, b: Operand, ra: MRef, rb: MRef, fx: &MaskFacts, fy: &MaskFacts, f: MaskFacts) -> MaskFacts {
        if !self.h33_active() || self.h33.dom.is_empty() || !self.loops.is_empty() {
            return f;
        }
        let mut f = f;
        match op {
            "S_AND" if !(fx.none || fy.none) => {
                let ka = fx.known.filter(|g| !fy.lies_within(*g) && !self.h33_within(rb, *g));
                let kb = fy.known.filter(|g| !fx.lies_within(*g) && !self.h33_within(ra, *g));
                f.known = MaskFacts::known_of(ka, kb);
            }
            "S_ANDN2" if !fx.none => {
                let kb = fy.known.filter(|g| !fx.lies_within(*g) && !self.h33_within(ra, *g));
                let mut ka = fx.known;
                if let (Some(k), Operand::ExecLo, None) = (ka, self.h18_norm(b), fy.known) {
                    if self.h33.dom.get(&k).is_some_and(|d| d.ex != MRef::Other && d.ex == rb) {
                        let u = self.new_mask(false);
                        self.h33.ku.insert(u, k);
                        ka = Some(u);
                        if trace() {
                            eprintln!("h33: lm{k}-known & ~EXEC -> known on lm{u}");
                        }
                    }
                }
                f.known = MaskFacts::known_of(ka, kb);
            }
            _ => {}
        }
        f
    }

    fn h33_within(&self, x: MRef, g: u32) -> bool {
        let Some(k) = self.h33.ku.get(&g) else { return false };
        let r = self.h33_within_k(x, *k, 0);
        if trace() {
            eprintln!("h33: {x:?} within lm{g}: {r}");
        }
        r
    }

    fn h33_within_k(&self, x: MRef, k: u32, depth: u32) -> bool {
        let Some(d) = self.h33.dom.get(&k) else { return false };
        if depth > 6 || !matches!(x, MRef::Id(_) | MRef::None) {
            return false;
        }
        d.sides.iter().all(|w| {
            let (kw, ew) = (w.k, w.ex);
            if kw == MRef::All || (ew != MRef::Other && self.within_at(x, ew, 0)) {
                return true;
            }
            let MRef::Id(g) = kw else { return false };
            if self.within_at(x, kw, 0) {
                return true;
            }
            if self.h33.dom.get(&g).is_some_and(|inner| inner.ex != MRef::Other && inner.ex == ew) && self.h33_within_k(x, g, depth + 1) {
                return true;
            }
            self.h33_cover(x, g, ew, 0)
        })
    }

    fn h33_cover(&self, x: MRef, g: u32, e: MRef, depth: u32) -> bool {
        let MRef::Id(id) = e else { return e == MRef::All };
        if self.within_at(x, e, 0) {
            return true;
        }
        if depth > 4 {
            return false;
        }
        match self.mdef[id as usize] {
            MDef::AndNot(a, MRef::Id(b)) => b == g && self.within_at(x, a, 0),
            MDef::Or(p, q) => self.h33_cover(x, g, p, depth + 1) || self.h33_cover(x, g, q, depth + 1),
            _ => false,
        }
    }

    pub(super) fn h33_short(&mut self, t: usize, m: u32, s: &[S]) {
        if !self.h33_active() {
            return;
        }
        let v = if self.h33.short.contains_key(&(t, m)) { None } else { Some(s.to_vec()) };
        self.h33.short.insert((t, m), v);
    }

    pub(super) fn h33_close(&self, t: usize, n: usize, c: u32) -> bool {
        if !self.h33_active() || !self.loops.is_empty() {
            return false;
        }
        let Some(u) = self.mfacts[c as usize].known else { return false };
        let Some(&k) = self.h33.ku.get(&u) else { return false };
        let Some(d) = self.h33.dom.get(&k) else { return false };
        let mut seen = Vec::new();
        let r = self.h33_close_k(t, n, c, d, (d.p, d.ex), 0, &mut seen) && self.h33.short.keys().all(|(x, m)| *x != t || seen.contains(m));
        if trace() {
            eprintln!("h33: close at {t}: s{n} = lm{c} known on lm{u}: {r}");
        }
        r
    }

    fn h33_close_k(&self, t: usize, n: usize, c: u32, d: &Dom, top: (u32, MRef), depth: u32, seen: &mut Vec<u32>) -> bool {
        if depth > 6 {
            return false;
        }
        d.sides.iter().all(|w| {
            if let MRef::Id(g) = w.k {
                if let Some(inner) = self.h33.dom.get(&g) {
                    if inner.ex != MRef::Other && inner.ex == w.ex && w.src == MRef::Id(inner.p) {
                        return self.h33_close_k(t, n, c, inner, top, depth + 1, seen);
                    }
                }
            }
            let Some(&(_, a)) = w.allow.iter().find(|(x, _)| *x == t) else { return true };
            let Some(Some(other)) = self.h33.short.get(&(t, a)) else { return false };
            seen.push(a);
            let here = self.h33_val(MRef::Id(c), w, top, a, 0);
            matches!(here, MRef::All | MRef::None) && self.mref_in(other, n) == here
        })
    }

    fn h33_val(&self, r: MRef, w: &Side, top: (u32, MRef), a: u32, depth: u32) -> MRef {
        let MRef::Id(c) = r else { return r };
        if depth > 8 {
            return MRef::Other;
        }
        if c == top.0 {
            return match w.src {
                MRef::Id(p) => match self.h33.konst.get(&p) {
                    Some(true) => MRef::All,
                    Some(false) => MRef::None,
                    None => MRef::Other,
                },
                MRef::All | MRef::None => w.src,
                MRef::Other => MRef::Other,
            };
        }
        if r == top.1 {
            return if w.ex != MRef::Other && self.within_at(w.ex, MRef::Id(a), 0) { MRef::None } else { MRef::Other };
        }
        let v = |x| self.h33_val(x, w, top, a, depth + 1);
        match self.mdef[c as usize].clone() {
            MDef::And(p, q) => match (v(p), v(q)) {
                (MRef::None, _) | (_, MRef::None) => MRef::None,
                (MRef::All, x) | (x, MRef::All) => x,
                _ => MRef::Other,
            },
            MDef::Or(p, q) => match (v(p), v(q)) {
                (MRef::None, x) | (x, MRef::None) => x,
                (MRef::All, _) | (_, MRef::All) => MRef::All,
                _ => MRef::Other,
            },
            MDef::AndNot(p, q) => match (v(p), v(q)) {
                (MRef::None, _) | (_, MRef::All) => MRef::None,
                (x, MRef::None) => x,
                _ => MRef::Other,
            },
            _ => MRef::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::without;
    use crate::translate::{translate_exports_wave, Stage};

    fn decode(w: &[u32]) -> Vec<crate::decode::Instr> {
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        crate::decode::decode(&bytes).unwrap()
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h33_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn ps(w: &[u32]) -> Result<String, String> {
        translate_exports_wave(Stage::Pixel, &decode(w), &[(11, 0)], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(false)).map(|t| t.hlsl(2)).map_err(|e| e.0)
    }

    fn words() -> Vec<u32> {
        let mut w = vec![
            0xc8140700,
            0xc8150701,
        ];
        w.extend([
            0xbe8c047e,
            0x7c080a80,
            0xbf00830b,
            0xbf84000b,
            0xbea0086a,
            0xbea02420,
            0xbf880005,
            0x8aa07e20,
            0xbf850002,
            0xbea004c1,
            0xbf820008,
            0xbea204c1,
            0xbefe0420,
            0x7c1a1680,
            0xbf820001,
            0xbeea04c1,
            0x8aa07e22,
            0x87a27e6a,
            0x88a02220,
            0xbe9a0820,
            0x8a8c1a0c,
            0xbefe040c,
            0xbf810000,
        ]);
        w
    }

    const AT: usize = 2;

    #[test]
    fn a_bool_register_written_on_one_way_only() {
        let w = words();
        let h = ps(&w).unwrap_or_else(|e| panic!("{e}"));
        compiles("one_way", &h);
        let e = without(|| ps(&w)).expect_err("translated without the rule");
        assert!(e.contains("S_ANDN2_B64: s34 holds Unknown where a lane mask is read"), "{e}");
    }

    #[test]
    fn a_dead_way_whose_exec_does_not_cover_the_reader_is_refused() {
        let mut w = words();
        w[AT + 15] = 0xbefe046a;
        let e = ps(&w).expect_err("translated");
        assert!(e.contains("known only on some lanes"), "{e}");
    }

    #[test]
    fn a_jump_past_the_join_with_another_constant_is_refused() {
        let mut w = words();
        w[AT + 9] = 0xbea00480;
        let e = ps(&w).expect_err("translated");
        assert!(e.contains("known only on some lanes"), "{e}");
    }

    #[test]
    fn a_discard_inside_an_if_then_another() {
        let w = [
            0xc8140700u32,
            0xc8150701,
            0xbe8c047e,
            0x7c080a80,
            0xbf00830b,
            0xbf840003,
            0x8a8c6a0c,
            0xbefe0a0c,
            0xbf880005,
            0x7c1a0a80,
            0x8a8c6a0c,
            0xbefe0a0c,
            0x7e000280,
            0xbf810000,
            0xbf810000,
        ];
        let h = ps(&w).unwrap_or_else(|e| panic!("{e}"));
        compiles("two_discards", &h);
        let e = without(|| super::super::h34::without(|| ps(&w))).expect_err("translated without the rules");
        assert!(e.contains("after a jump forward taken when no lane of it is on"), "{e}");
    }

    #[test]
    fn exec_changed_after_the_join_is_refused() {
        let mut w = words();
        w.insert(AT + 16, 0xbefe040c);
        w[AT + 10] = 0xbf820009;
        let e = ps(&w).expect_err("translated");
        assert!(e.contains("known only on some lanes"), "{e}");
    }
}
