
use super::{MRef, PathEnd, Side, Stage, Tx};
use std::collections::{BTreeMap, BTreeSet};

fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H57_OFF").as_deref() == Ok("1"))
}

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

fn trace() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| std::env::var("BLACKBEBE_H57_TRACE").as_deref() == Ok("1"))
}

#[derive(Clone, Debug, Default)]
pub(super) struct H57 {
    pub(super) on: Vec<u32>,
    jumps: BTreeMap<usize, Vec<u32>>,
    wqm: BTreeMap<u32, u32>,
}

fn meet(a: &[u32], b: &[u32]) -> Vec<u32> {
    a.iter().copied().filter(|x| b.contains(x)).collect()
}

impl Tx {
    fn h57_live(&self) -> bool {
        !off() && self.stage == Stage::Pixel
    }

    fn h57_plain(&self, m: u32) -> bool {
        let f = &self.mfacts[m as usize];
        f.known.is_none() && !f.none
    }

    fn h57_sure_in(&self, set: &[u32], m: u32) -> bool {
        if !self.h57_live() || !self.h57_plain(m) {
            return false;
        }
        let mut sure: BTreeSet<u32> = set.iter().chain(self.nonempty.iter()).copied().filter(|g| self.h57_plain(*g)).collect();
        let mut todo: Vec<u32> = sure.iter().copied().collect();
        while let Some(g) = todo.pop() {
            if sure.len() > 256 {
                break;
            }
            let mut next: Vec<u32> = self.mfacts[g as usize].within.clone();
            for (&q, &x) in &self.h57.wqm {
                if q == g {
                    next.push(x);
                }
                if x == g {
                    next.push(q);
                }
            }
            for y in next {
                if (y as usize) < self.mfacts.len() && self.h57_plain(y) && sure.insert(y) {
                    todo.push(y);
                }
            }
        }
        sure.iter().any(|&g| g == m || self.mask_within(g, m))
    }

    pub(super) fn h57_sure(&self, m: u32) -> bool {
        self.h57_sure_in(&self.h57.on, m)
    }

    pub(super) fn h57_not_taken(&mut self, m: u32) {
        if self.h57_live() && self.loops.is_empty() && self.h57_plain(m) && !self.h57.on.contains(&m) {
            self.h57.on.push(m);
            self.h57.on.sort();
        }
    }

    pub(super) fn h57_fall_mask(&self, i: &super::Instr) -> Option<u32> {
        if !self.h57_live() {
            return None;
        }
        let m = match i.name {
            "S_CBRANCH_EXECZ" if self.masked && !self.ex_poison => self.ex_id,
            "S_CBRANCH_VCCZ" => match self.s[106] {
                super::S::Mask(id) if self.mask_in(&self.s, 106).is_some() => Some(id),
                _ => None,
            },
            _ => None,
        };
        m.filter(|m| self.h57_plain(*m))
    }

    pub(super) fn h57_fell(&mut self, m: Option<u32>) {
        if let Some(m) = m.filter(|m| self.h57_live() && self.h57_plain(*m) && !self.h57.on.contains(m)) {
            self.h57.on.push(m);
            self.h57.on.sort();
        }
    }

    pub(super) fn h57_jump(&mut self, t: usize) {
        let here = self.h57.on.clone();
        let e = self.h57.jumps.entry(t).or_insert_with(|| here.clone());
        *e = meet(e, &here);
    }

    pub(super) fn h57_close(&mut self, k: usize) {
        if let Some(j) = self.h57.jumps.get(&k) {
            self.h57.on = meet(&self.h57.on, j);
        }
    }

    pub(super) fn h57_skipped_end(&mut self, start: &PathEnd, end_s: &[super::S], written: &[u32], alt: Option<&PathEnd>) {
        let mut add = Vec::new();
        if self.h57_live() {
            let mask = |s: &[super::S], n: usize| if let Some(super::S::Mask(m)) = s.get(n) { Some(*m) } else { None };
            for &n in written {
                let n = n as usize;
                let (Some(p), Some(a), Some(c)) = (mask(&self.s, n), mask(&start.s, n), mask(end_s, n)) else { continue };
                if !self.h57_plain(p) || !self.h57_sure_in(&start.h57, a) || !self.h57_sure_in(&self.h57.on, c) {
                    continue;
                }
                if let Some(e) = alt {
                    if !mask(&e.s, n).is_some_and(|x| self.h57_sure_in(&e.h57, x)) {
                        continue;
                    }
                }
                add.push(p);
            }
        }
        let mut on = meet(&self.h57.on, &start.h57);
        if let Some(a) = alt {
            on = meet(&on, &a.h57);
        }
        for p in add {
            if !on.contains(&p) {
                on.push(p);
            }
        }
        on.sort();
        self.h57.on = on;
    }

    pub(super) fn h57_wqm(&mut self, from: Option<u32>, made: Option<u32>) {
        if let (Some(x), Some(q), true) = (from, made, self.loops.is_empty()) {
            if x != q {
                self.h57.wqm.insert(q, x);
            }
        }
    }

    pub(super) fn h57_join(&mut self, paths: &[PathEnd], joined: &[(u32, Vec<Side>)]) {
        if !self.h57_live() || paths.is_empty() {
            self.h57.on = paths.first().map(|p| p.h57.clone()).unwrap_or_default();
            return;
        }
        let mut on = paths[0].h57.clone();
        for p in &paths[1..] {
            on = meet(&on, &p.h57);
        }
        let mut add = Vec::new();
        for (p, sides) in joined {
            let all = sides.len() == paths.len()
                && sides.iter().zip(paths).all(|(s, q)| match s {
                    Side::Id(i) => self.h57_sure_in(&q.h57, *i),
                    _ => false,
                });
            if all {
                add.push(*p);
            }
        }
        if let Some(e) = paths[0].ex.ex_id.filter(|_| paths.iter().all(|q| q.ex.masked && !q.ex.ex_poison && q.ex.ex_id == paths[0].ex.ex_id)) {
            if paths.iter().all(|q| self.h57_sure_in(&q.h57, e)) {
                add.push(e);
            }
        }
        for p in add {
            if self.h57_plain(p) && !on.contains(&p) {
                on.push(p);
            }
        }
        on.sort();
        self.h57.on = on;
    }

    pub(super) fn h57_quads_in_loop(&self, a: u32) -> bool {
        if off() || self.stage != Stage::Pixel || !self.masked || self.ex_poison || self.div_depth > 0 || self.loops.is_empty() {
            return false;
        }
        let Some(e) = self.ex_id else { return false };
        if self.mfacts[a as usize].known.is_some() || self.mfacts[e as usize].known.is_some() {
            return false;
        }
        self.h34_in_quads(e, a, 0)
    }

    pub(super) fn h57_trace(&self, what: &str, id: u32) {
        if !trace() {
            return;
        }
        let mut seen = BTreeSet::new();
        let mut todo = vec![id];
        if let Some(e) = self.ex_id {
            todo.push(e);
        }
        todo.extend(self.nonempty.iter().copied());
        todo.extend(self.h57.on.iter().copied());
        let mut out = String::new();
        while let Some(m) = todo.pop() {
            if !seen.insert(m) || seen.len() > 60 {
                continue;
            }
            let d = &self.mdef[m as usize];
            let refs: Vec<MRef> = match d {
                super::MDef::Phi(v) => v.clone(),
                super::MDef::And(a, b) | super::MDef::Or(a, b) | super::MDef::AndNot(a, b) => vec![*a, *b],
                super::MDef::Opaque => vec![],
            };
            for r in refs {
                if let MRef::Id(x) = r {
                    todo.push(x);
                }
            }
            let f = &self.mfacts[m as usize];
            out += &format!("  lm{m} = {d:?} within {:?} known {:?} split {:?} quad {} sure {}\n", f.within, f.known, f.split, f.quad, self.h57_sure(m));
        }
        let _ = std::fs::write(std::env::temp_dir().join(format!("bb_h57_body_{id}.hlsl")), &self.body);
        eprintln!("h57 trace {what} lm{id}: EXEC {:?} masked {} poison {} nonempty {:?} on {:?} allow {:?}\n{out}", self.ex_id, self.masked, self.ex_poison, self.nonempty, self.h57.on, self.allow);
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate_exports_wave, Stage};

    fn ps(w: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        translate_exports_wave(Stage::Pixel, &ins, &[(11, 0)], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(false)).map(|t| t.hlsl(2)).map_err(|e| e.0)
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h57_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    const PRE: [u32; 8] = [
        0xBE8C047E,
        0xBEFE0A7E,
        0xC8640700, 0xC8650701,
        0xD404006A, 0x0001E409,
        0x8A8C6A0C,
        0xBEFE0A0C,
    ];
    const PRE_LANES: [u32; 7] = [0xBE8C047E, 0xBEFE0A7E, 0xC8640700, 0xC8650701, 0x7C0832F2, 0x8A8C6A0C, 0xBEFE0A0C];
    const TEST: [u32; 8] = [
        0xBEB00309,
        0xD40E006A, 0x0001FE30, 0x3D25AEE6,
        0x878E7E6A,
        0x930BFDF2,
        0x7E00020B,
        0x7E020319,
    ];
    const END: [u32; 4] = [
        0xF800180F, 0x03020100,
        0xBF810000,
        0xBF800000,
    ];

    fn shader(mid: &[u32]) -> Vec<u32> {
        shader_from(&PRE, mid)
    }

    fn shader_from(pre: &[u32], mid: &[u32]) -> Vec<u32> {
        let mut w = pre.to_vec();
        let n = (mid.len() + TEST.len() + 2) as u32;
        w.push(0xBF880000 | n);
        w.extend(mid);
        w.extend(TEST);
        w.extend(END);
        w
    }

    #[test]
    fn the_forms_answered_before() {
        assert!(super::without(|| ps(&shader(&[]))).is_ok());
        assert!(super::without(|| ps(&shader_from(&PRE_LANES, &[]))).is_ok());
    }

    #[test]
    fn exec_with_a_lane_on_through_a_discard_and_a_join() {
        let disc = |end_off: u32| -> Vec<u32> {
            vec![
                0xBF018009,
                0xBF840006,
                0xD4040022, 0x000232F2,
                0x87A27E22,
                0x8A8C220C,
                0x85FE807E,
                0xBF840000 | end_off,
                0xBEFE0A0C,
            ]
        };
        let mid = disc(1 + TEST.len() as u32 + 2);
        let w = shader(&mid);
        let h = ps(&w).unwrap();
        compiles("join", &h);
        let e = super::without(|| ps(&w)).unwrap_err();
        assert!(e.contains("SCC of a lane mask"), "{e}");
    }

    fn corpus_ps(n: &str) -> Option<(Vec<u32>, Result<String, String>)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/corpus");
        let dir = if dir.exists() { dir } else { std::path::PathBuf::from("runs/corpus") };
        let (Ok(code), Ok(packet), Ok(meta)) = (std::fs::read(dir.join(format!("{n}_ps_isa.bin"))), std::fs::read(dir.join(format!("{n}_sg_packet.bin"))), std::fs::read(dir.join(format!("{n}_ps_isameta.bin")))) else { return None };
        let w: Vec<u32> = code.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let packet: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let e = crate::translate::packet_exports(&packet);
        let ins = crate::decode::decode(&code).unwrap();
        let r = crate::translate::with_code(&code, || translate_exports_wave(Stage::Pixel, &ins, &crate::translate::user_layout(&meta), e, crate::translate::packet_ps_wave32(&packet))).map(|t| t.hlsl(8)).map_err(|e| e.0);
        Some((w, r))
    }

    #[test]
    fn pipeline_020779_allowed_lanes_inside_the_divergent_loop() {
        let Some((w, r)) = corpus_ps("020779") else { return };
        assert_eq!(w[0x50c0 / 4..0x50d0 / 4], [0xbea93c29, 0x7e1e020a, 0x8a297e29, 0xbf85ffd5]);
        assert_eq!(w[0x5024 / 4], 0xbefe0329);
        if let Err(e) = r {
            assert!(!e.contains("+0x5054") && !e.contains("after a jump forward taken when no lane of it is on"), "{e}");
        }
        let (_, r0) = super::without(|| corpus_ps("020779")).unwrap();
        let e = r0.unwrap_err();
        assert!(e.contains("+0x5054 V_FMA_F32") && e.contains("after a jump forward taken when no lane of it is on"), "{e}");
    }

    #[test]
    fn a_mask_sure_on_both_ways_of_skipped_code() {
        let mid = |after: &[u32]| -> Vec<u32> {
            let disc = [0xD4040022, 0x000232F2, 0x87A27E22, 0x8A8C220C, 0x85FE807E, 0xBF840000 | (after.len() as u32 + 1 + TEST.len() as u32 + 2)];
            let mut m = vec![0x7C2232F2 , 0xBF880000 | disc.len() as u32 ];
            m.extend(disc);
            m.extend(after);
            m.push(0xBEFE0A0C);
            m
        };
        let w = shader_from(&PRE_LANES, &mid(&[]));
        let h = ps(&w).unwrap();
        compiles("skipped", &h);
        if let Some((_, r)) = corpus_ps("026322") {
            if let Err(e) = r {
                assert!(!e.contains("+0x1a28"), "{e}");
            }
            let e = super::without(|| corpus_ps("026322")).unwrap().1.unwrap_err();
            assert!(e.contains("+0x1a28") && e.contains("s62 holds Unknown"), "{e}");
        }
        let e = ps(&shader_from(&PRE_LANES, &mid(&[0x8A8C6A0C ]))).unwrap_err();
        assert!(e.contains("SCC of a lane mask"), "{e}");
    }

    #[test]
    fn exec_not_known_to_have_a_lane_on_stays_refused() {
        let mut w = PRE_LANES.to_vec();
        w.extend(TEST);
        w.extend(END);
        let e = ps(&w).unwrap_err();
        assert!(e.contains("SCC of a lane mask"), "{e}");
        let w = shader_from(&PRE_LANES, &[0x7C2232F2 ]);
        let e = ps(&w).unwrap_err();
        assert!(e.contains("SCC of a lane mask"), "{e}");
        let w = shader(&[0xBF018009 , 0xBF840001 , 0x7C2232F2]);
        let e = ps(&w).unwrap_err();
        assert!(e.contains("SCC of a lane mask"), "{e}");
        let mid = [0xBF018009, 0xBF840006, 0xD4040022, 0x000232F2, 0x87A27E22, 0x8A8C220C, 0x85FE807E, 0xBF840000 | (1 + TEST.len() as u32 + 2), 0xBEFE0A6A ];
        let e = ps(&shader(&mid)).unwrap_err();
        assert!(e.contains("SCC of a lane mask") || e.contains("not written"), "{e}");
    }
}
