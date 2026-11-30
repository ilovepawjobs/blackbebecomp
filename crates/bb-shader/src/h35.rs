
use super::{MDef, MRef, MaskFacts, Tx};
use std::collections::BTreeMap;

#[derive(Clone, Default)]
pub(super) struct H35 {
    pub(super) on: bool,
    cover: BTreeMap<u32, (u32, u32)>,
    joined: BTreeMap<(u32, u32), u32>,
    orn2: BTreeMap<u32, MRef>,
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

impl H35 {
    pub(super) fn new(h9_on: bool) -> H35 {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let off = OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H35_OFF").is_some());
        H35 { on: h9_on && !off, ..Default::default() }
    }
}

fn trace() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var_os("BLACKBEBE_H35_TRACE").is_some())
}

impl Tx {
    pub(super) fn h35_refine(&mut self, op: &str, ra: MRef, rb: MRef, fx: &MaskFacts, fy: &MaskFacts, f: MaskFacts) -> MaskFacts {
        if !self.h35.on || fx.none || fy.none {
            return f;
        }
        let real = |g: u32| g != u32::MAX;
        if op == "S_ORN2" {
            self.h35.orn2.insert(self.masks.len() as u32, rb);
        }
        if trace() && (fx.known.is_some() || fy.known.is_some()) {
            eprintln!("h35: {op} {ra:?} (known {:?}) {rb:?} (known {:?}) -> known {:?}", fx.known, fy.known, f.known);
        }
        if let (Some(g), Some(h), Some(u32::MAX)) = (fx.known, fy.known, f.known) {
            if let Some(k) = self.h35_known_of(Some(g), Some(h)).filter(|k| real(*k)) {
                return MaskFacts { known: Some(k), ..f };
            }
        }
        match (op, fx.known, fy.known) {
            ("S_AND", Some(g), None) | ("S_ANDN1", Some(g), None) if real(g) && f.known == Some(g) && self.within_at(rb, MRef::Id(g), 0) => MaskFacts { known: None, ..f },
            ("S_AND", None, Some(g)) | ("S_ANDN2", None, Some(g)) if real(g) && f.known == Some(g) && self.within_at(ra, MRef::Id(g), 0) => MaskFacts { known: None, ..f },
            ("S_AND", Some(g), Some(h)) if real(g) && real(h) && self.within_at(rb, MRef::Id(g), 0) && self.within_at(ra, MRef::Id(h), 0) => MaskFacts { known: None, ..f },
            ("S_ANDN2", Some(g), None) if real(g) && f.known == Some(g) => {
                let MRef::Id(e) = rb else { return f };
                if self.mfacts[e as usize].known.is_some() {
                    return f;
                }
                let k = self.new_mask(false);
                self.h35.cover.insert(k, (g, e));
                if trace() {
                    eprintln!("h35: lm{g}-known & ~lm{e} -> known on lm{k} = lm{g} or lm{e}");
                }
                MaskFacts { known: Some(k), ..f }
            }
            _ => f,
        }
    }

    pub(super) fn h35_skipped(&mut self, c: u32, before: MRef, m: u32, first: u32, lines: &mut Vec<String>) -> Option<u32> {
        if !self.h35.on {
            return None;
        }
        let MRef::Id(p0) = before else { return None };
        if trace() {
            eprintln!("h35: skipped code on lm{m}: lm{c} (known {:?}, outside {:?}) over lm{p0} (known {:?}, const {:?})", self.mfacts[c as usize].known, self.outside(MRef::Id(c), m, first, 0), self.mfacts[p0 as usize].known, self.h33_konst(p0));
        }
        let konst = self.h33_konst(p0)?;
        if self.mfacts[m as usize].known.is_some() {
            return None;
        }
        let g = self.mfacts[p0 as usize].known.filter(|g| *g != u32::MAX)?;
        let out = match self.outside(MRef::Id(c), m, first, 0) {
            MRef::None => Some(false),
            MRef::All => Some(true),
            _ => self.h35.orn2.get(&c).filter(|b| self.within_at(**b, MRef::Id(m), 0)).map(|_| true),
        };
        if out != Some(konst) {
            return None;
        }
        if self.mfacts[c as usize].known.is_some_and(|k| k == u32::MAX || !self.within_at(MRef::Id(m), MRef::Id(k), 0)) {
            return None;
        }
        if let Some(p) = self.h35.joined.get(&(c, p0)) {
            return Some(*p);
        }
        let k = self.new_mask(false);
        self.h35.cover.insert(k, (g, m));
        let p = self.new_mask(false);
        self.mfacts[p as usize] = MaskFacts { known: Some(k), ..MaskFacts::default() };
        if konst {
            lines.push(format!("lm{p} = lm{c} || !lm{m};"));
        } else {
            self.mdef[p as usize] = MDef::And(MRef::Id(c), MRef::Id(m));
            lines.push(format!("lm{p} = lm{c} && lm{m};"));
        }
        self.h35.joined.insert((c, p0), p);
        Some(p)
    }

    pub(super) fn h35_known_of(&self, a: Option<u32>, b: Option<u32>) -> Option<u32> {
        let k = MaskFacts::known_of(a, b);
        let (Some(g), Some(h), Some(u32::MAX), true) = (a, b, k, self.h35.on) else { return k };
        if g == u32::MAX || h == u32::MAX {
            return k;
        }
        if self.within_at(MRef::Id(g), MRef::Id(h), 0) {
            Some(g)
        } else if self.within_at(MRef::Id(h), MRef::Id(g), 0) {
            Some(h)
        } else {
            k
        }
    }

    pub(super) fn h35_within(&self, x: MRef, k: u32, depth: u32) -> Option<bool> {
        let (g, e) = *self.h35.cover.get(&k)?;
        if depth > 6 {
            return Some(false);
        }
        let w = |p: MRef, q: MRef| self.within_at(p, q, depth + 1);
        if w(x, MRef::Id(g)) || w(x, MRef::Id(e)) {
            return Some(true);
        }
        for (p, q) in [(g, e), (e, g)] {
            if let MDef::AndNot(a, b) = self.mdef[q as usize] {
                if w(x, a) && (w(b, MRef::Id(p)) || self.h35_and_within(a, b, p, depth + 1)) {
                    return Some(true);
                }
            }
        }
        if trace() && depth == 0 {
            eprintln!("h35: {x:?} not within lm{k} = lm{g} ({:?}) or lm{e} ({:?}); x is {:?}", self.mdef[g as usize], self.mdef[e as usize], if let MRef::Id(i) = x { Some(self.mdef[i as usize].clone()) } else { None });
        }
        Some(false)
    }

    fn h35_and_within(&self, a: MRef, b: MRef, p: u32, depth: u32) -> bool {
        if depth > 6 {
            return false;
        }
        match self.mdef[p as usize] {
            MDef::And(u, v) => {
                let w = |x: MRef, y: MRef| self.within_at(x, y, depth + 1);
                (w(a, u) && w(b, v)) || (w(a, v) && w(b, u))
            }
            MDef::Or(u, v) => {
                let check = |r: MRef| match r {
                    MRef::Id(id) => self.h35_and_within(a, b, id, depth + 1),
                    MRef::All => true,
                    _ => false,
                };
                check(u) || check(v)
            }
            _ => false,
        }
    }
}

impl Tx {
    pub(super) fn h35_trace_read(&self, o: super::Operand, g: u32) {
        if trace() {
            eprintln!("h35: read of {o:?} refused: known on {} (EXEC {:?}, masked {})", if g == u32::MAX { "no lane".to_string() } else { format!("lm{g}") }, self.ex_id, self.masked);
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
        let file = std::env::temp_dir().join(format!("bb_h35_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn ps(w: &[u32]) -> Result<String, String> {
        translate_exports_wave(Stage::Pixel, &decode(w), &[(11, 0)], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(true)).map(|t| t.hlsl(2)).map_err(|e| e.0)
    }

    const PRE: usize = 3;

    fn words() -> Vec<u32> {
        vec![
            0xc8140700,
            0xc8150701,
            0xd4060033, 0x00020a80,
            0xbeb53c33,
            0xd4060032, 0x00020a80,
            0xbeb43c32,
            0xbf880003,
            0xd401000b, 0x00020a80,
            0xbeb0030b,
            0x8a7e7e34,
            0xbf880005,
            0xd401002f, 0x00020a80,
            0x8a307e30,
            0x872f7e2f,
            0x88302f30,
            0xbefe0334,
            0xd501002b, 0x00c1e480,
            0xbf810000,
        ]
    }

    #[test]
    fn a_bool_joined_in_the_else_arm_is_read_in_every_lane_of_the_if() {
        let w = words();
        let h = ps(&w).unwrap_or_else(|e| panic!("{e}"));
        compiles("else_join", &h);
        let e = without(|| ps(&w)).expect_err("translated without the rule");
        assert!(e.contains("known only on some lanes where a vector instruction reads it in other lanes"), "{e}");
    }

    #[test]
    fn a_join_under_a_mask_that_is_not_known_in_every_lane_is_refused() {
        let mut w = words();
        w[PRE + 13] = 0x8a302f30;
        let e = ps(&w).expect_err("translated");
        assert!(e.contains("known only on some lanes"), "{e}");
    }

    #[test]
    fn a_read_in_lanes_outside_the_if_is_refused() {
        let mut w = words();
        w[PRE + 16] = 0xbefe0335;
        let e = ps(&w).expect_err("translated");
        assert!(e.contains("known only on some lanes"), "{e}");
    }

    fn konst_words(k: u32) -> Vec<u32> {
        vec![
            0xc8140700,
            0xc8150701,
            0xd4060033, 0x00020a80,
            0xbeb53c33,
            0xd4060032, 0x00020a80,
            0xbeb43c32,
            0xbf880001,
            k,
            0x8a7e7e34,
            0xbf880003,
            0xd401002e, 0x00020a80,
            0x872f7e2e,
            0xbefe0334,
            0xd501002b, 0x00bde480,
            0xbf810000,
        ]
    }

    #[test]
    fn a_constant_zero_in_one_arm_and_a_mask_in_the_other() {
        let w = konst_words(0xbeaf0380);
        let h = ps(&w).unwrap_or_else(|e| panic!("{e}"));
        compiles("konst", &h);
        let e = without(|| ps(&w)).expect_err("translated without the rule");
        assert!((e.contains("known only on some lanes") || e.contains("s47 holds Unknown")), "{e}");
    }

    #[test]
    fn a_constant_the_other_arm_does_not_keep_is_refused() {
        let w = konst_words(0xbeaf03c1);
        let e = ps(&w).expect_err("translated");
        assert!((e.contains("known only on some lanes") || e.contains("s47 holds Unknown")), "{e}");
    }
}
