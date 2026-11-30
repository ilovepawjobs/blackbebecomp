
use super::{branch_target, At, ExState, MDef, PathEnd, Stage, Tx};
use crate::decode::{Instr, Operand};
use std::collections::{BTreeMap, BTreeSet};

thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H34_OFF").as_deref() == Ok("1"))
}

fn trace() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| std::env::var("BLACKBEBE_H34_TRACE").as_deref() == Ok("1"))
}

#[derive(Clone, Default)]
pub(super) struct H34 {
    wqm: BTreeMap<u32, u32>,
    joined: BTreeSet<(u32, u32)>,
    sure: BTreeSet<u32>,
}

impl Tx {
    pub(super) fn h34_wqm(&mut self, from: Option<u32>, made: Option<u32>) {
        if let (Some(x), Some(q), true, Stage::Pixel) = (from, made, self.loops.is_empty(), self.stage) {
            if x != q {
                self.h34.wqm.insert(q, x);
            }
        }
    }

    pub(super) fn h34_quads_of(&self, a: u32) -> bool {
        if off() || self.stage != Stage::Pixel || !self.masked || self.ex_poison || self.divergent_here() {
            return false;
        }
        let Some(e) = self.ex_id else { return false };
        if self.mfacts[a as usize].known.is_some() || self.mfacts[e as usize].known.is_some() {
            return false;
        }
        let ok = self.h34_in_quads(e, a, 0);
        if !ok && trace() {
            let def = |m: u32| match &self.mdef[m as usize] {
                MDef::Opaque => "opaque".to_string(),
                MDef::Phi(s) => format!("phi{s:?}"),
                MDef::And(p, q) => format!("and({p:?}, {q:?})"),
                MDef::Or(p, q) => format!("or({p:?}, {q:?})"),
                MDef::AndNot(p, q) => format!("andnot({p:?}, {q:?})"),
            };
            let _ = std::fs::write(std::env::temp_dir().join("bb_h34_body.hlsl"), &self.body);
            eprintln!("h34 trace: EXEC lm{e} = {} within {:?}; allowed lm{a} = {}; whole quads {:?}", def(e), self.mfacts[e as usize].within, def(a), self.h34.wqm);
        }
        ok
    }
}

impl Tx {
    pub(super) fn h34_exec_or_none32(&mut self, code: &[Instr], index: &At, k: usize) -> bool {
        let i = &code[k];
        if off() || self.stage != Stage::Pixel || !self.wave32 || i.name != "S_CSELECT_B32" || i.bits(22, 16) != 126 || i.src(7, 0) != Operand::ExecLo || i.src(15, 8) != Operand::Int(0) {
            return false;
        }
        let Some(m) = self.scc_mask.filter(|_| self.scc_bad) else { return false };
        if self.mfacts[m as usize].known.is_some() {
            return false;
        }
        let Some(n) = code.get(k + 1) else { return false };
        if n.name != "S_CBRANCH_SCC0" || !branch_target(index, n).is_some_and(|t| t > k + 1) {
            return false;
        }
        self.h23_write(i);
        self.line(format!("// +{:#x}: EXEC = (some lane of lm{m} on) ? EXEC : 0 (wave32); each thread keeps its lane, the jump at +{:#x} decides", i.at, n.at));
        true
    }

    pub(super) fn h34_in_quads(&self, e: u32, a: u32, depth: u32) -> bool {
        if self.mfacts[e as usize].known.is_some() || self.mfacts[a as usize].known.is_some() {
            return false;
        }
        if self.mask_within(e, a) {
            return true;
        }
        if self.mfacts[e as usize].within.iter().any(|&g| g != e && self.mfacts[g as usize].known.is_none() && self.mask_within(g, a)) {
            return true;
        }
        if depth > 4 {
            return false;
        }
        if self.h34.joined.iter().any(|&(g, b)| b == a && self.mask_within(e, g)) {
            return true;
        }
        self.h34.wqm.iter().any(|(&q, &x)| self.mfacts[q as usize].quad && self.mfacts[q as usize].known.is_none() && self.mask_within(e, q) && self.h34_in_quads(x, a, depth + 1))
    }

    pub(super) fn h34_not_taken(&mut self, m: u32, t: usize, before: Option<u32>) {
        if off() || self.stage != Stage::Pixel || !self.loops.is_empty() || self.mfacts[m as usize].known.is_some() {
            return;
        }
        let Some(now) = self.allow.iter().find(|(u, _)| *u == t).map(|(_, a)| *a) else { return };
        let sure = match before {
            None => now == m,
            Some(a) => self.mask_within(m, a) || (self.h34.sure.contains(&a) && self.mask_within(a, m)),
        };
        if sure {
            self.h34.sure.insert(now);
        }
    }

    pub(super) fn h34_sure(&self, m: u32) -> bool {
        if off() || self.stage != Stage::Pixel || self.mfacts[m as usize].known.is_some() {
            return false;
        }
        let allowed = self.allow.iter().map(|(_, a)| *a).filter(|a| self.h34.sure.contains(a));
        let on: Vec<u32> = allowed.chain(self.nonempty.iter().copied()).filter(|g| self.mfacts[*g as usize].known.is_none()).collect();
        on.iter().any(|&g| {
            self.mask_within(g, m)
                || self.h34.wqm.iter().any(|(&q, &x)| self.mfacts[q as usize].quad && self.mfacts[q as usize].known.is_none() && self.mfacts[x as usize].known.is_none() && self.mask_within(g, q) && self.mask_within(x, m))
        })
    }

    pub(super) fn h34_join(&mut self, paths: &[PathEnd], ex: &ExState) {
        if off() || self.stage != Stage::Pixel || !self.h33.joining || !self.loops.is_empty() {
            return;
        }
        for (u, a) in &ex.allow {
            if paths.iter().all(|q| q.ex.allow.iter().find(|(v, _)| v == u).is_none_or(|(_, aq)| self.h34.sure.contains(aq))) {
                self.h34.sure.insert(*a);
            }
        }
        if !ex.masked || ex.ex_poison {
            return;
        }
        let Some(e) = ex.ex_id else { return };
        for (u, a) in &ex.allow {
            let ok = paths.iter().all(|q| match q.ex.allow.iter().find(|(v, _)| v == u) {
                None => true,
                Some((_, aq)) => q.ex.masked && !q.ex.ex_poison && q.ex.ex_id.is_some_and(|eq| self.h34_in_quads(eq, *aq, 0)),
            });
            if ok {
                self.h34.joined.insert((e, *a));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::{packet_exports, translate_exports_wave, Stage};

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if dxc.exists() {
            let file = std::env::temp_dir().join(format!("bb_h34_{name}.hlsl"));
            std::fs::write(&file, hlsl).unwrap();
            let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
            assert!(out.status.success(), "{}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(file.with_extension("dxil"));
        }
    }

    fn corpus_dir() -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/corpus");
        if dir.exists() { dir } else { std::path::PathBuf::from("runs/corpus") }
    }

    fn corpus_with(n: &str, edit: impl Fn(&mut Vec<u32>)) -> Option<Result<String, String>> {
        let dir = corpus_dir();
        let (Ok(code), Ok(packet), Ok(meta)) = (std::fs::read(dir.join(format!("{n}_ps_isa.bin"))), std::fs::read(dir.join(format!("{n}_sg_packet.bin"))), std::fs::read(dir.join(format!("{n}_ps_isameta.bin")))) else { return None };
        let mut w: Vec<u32> = code.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        edit(&mut w);
        let code: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        let packet: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let e = packet_exports(&packet);
        let ins = crate::decode::decode(&code).unwrap();
        Some(crate::translate::with_code(&code, || translate_exports_wave(Stage::Pixel, &ins, &crate::translate::user_layout(&meta), e, crate::translate::packet_ps_wave32(&packet))).map(|t| t.hlsl(8)).map_err(|e| e.0))
    }

    #[test]
    fn pipeline_015501_runs_on_in_the_whole_quads_of_the_live_lanes() {
        let Some(r) = corpus_with("015501", |w| {
            assert_eq!(w[0x230 / 4..0x240 / 4], [0x8a8c300c, 0x85fe807e, 0xbf841d5d, 0xbefe0a0c]);
            assert_eq!(w[0x284 / 4], 0xc8280100);
        }) else { return };
        if let Err(e) = r {
            assert!(!e.contains("after a jump forward taken when no lane of it is on") && !e.contains("+0x284"), "{e}");
        }
    }

    #[test]
    fn pipeline_018891_translates_and_compiles() {
        let Some(r) = corpus_with("018891", |_| ()) else { return };
        let h = r.unwrap();
        assert!(h.contains("= bb_quad_any(lm") && h.contains("EXEC = (some lane of lm"), "{h}");
        compiles("018891", &h);
    }

    #[test]
    fn pipeline_014772_exec_within_the_allowed_mask_through_the_else_lanes() {
        let Some(r) = corpus_with("014772", |w| assert_eq!(w[0x7ec / 4..0x800 / 4], [0x8a1e7e1e, 0xbf840011, 0xbefe032d, 0x7c227e2c, 0x7e0e0282])) else { return };
        if let Err(e) = r {
            assert!(!e.contains("+0x7fc"), "{e}");
        }
    }

    #[test]
    fn without_the_whole_quads_of_the_live_lanes_it_is_refused() {
        let Some(r) = corpus_with("015501", |w| w[0x23c / 4] = 0xbefe047e) else { return };
        let e = r.unwrap_err();
        assert!(e.contains("after a jump forward taken when no lane of it is on"), "{e}");
    }

    #[test]
    fn whole_quads_of_another_mask_are_refused() {
        let Some(r) = corpus_with("015501", |w| w[0x23c / 4] = 0xbefe0a2e) else { return };
        let e = r.unwrap_err();
        assert!(e.contains("+0x284") && e.contains("after a jump forward taken when no lane of it is on"), "{e}");
    }

    #[test]
    fn pipeline_014868_wave32_keeps_each_threads_lane() {
        let Some(r) = corpus_with("014868", |w| assert_eq!(w[0x1bc / 4..0x1c8 / 4], [0x8a0a190a, 0x857e807e, 0xbf84005d])) else { return };
        match r {
            Ok(h) => {
                assert!(h.contains("// +0x1c0: EXEC = (some lane of lm"), "{h}");
                compiles("014868", &h);
            }
            Err(e) => assert!(!e.contains("+0x1c0"), "{e}"),
        }
    }

    #[test]
    fn without_the_rule_018891_is_refused() {
        let Some(r) = super::without(|| corpus_with("018891", |_| ())) else { return };
        let e = r.unwrap_err();
        assert!(e.contains("+0x1360") && e.contains("after a jump forward taken when no lane of it is on"), "{e}");
    }

    #[test]
    fn pipeline_018052_scalar_test_where_exec_surely_has_a_lane() {
        let words = |w: &mut Vec<u32>| assert_eq!(w[0xfbc / 4..0xfc4 / 4], [0x87887e6a, 0x85101080]);
        let Some(r) = corpus_with("018052", words) else { return };
        let h = r.unwrap();
        compiles("018052", &h);
        let e = super::without(|| crate::translate::h57::without(|| corpus_with("018052", words))).unwrap().unwrap_err();
        assert!(e.contains("+0xfc0 S_CSELECT_B32") && e.contains("SCC of a lane mask that differs between threads is read"), "{e}");
    }

    #[test]
    fn a_per_lane_test_keeps_the_refusal() {
        let Some(r) = corpus_with("018052", |w| {
            assert_eq!(w[0xf9c / 4..0xfa4 / 4], [0xd402006a, 0x0001e811]);
            w[0xf9c / 4 + 1] = 0x0001e911;
        }) else { return };
        let e = r.unwrap_err();
        assert!(e.contains("SCC of a lane mask that differs between threads is read"), "{e}");
    }

    #[test]
    fn other_selects_on_the_waves_decision_are_refused() {
        let Some(r) = corpus_with("014868", |w| w[0x1c0 / 4] = 0x851980c1) else { return };
        let e = r.unwrap_err();
        assert!(e.contains("+0x1c0 S_CSELECT_B32") && e.contains("SCC of a lane mask that differs between threads is read"), "{e}");
    }
}
