
use super::{Format, Instr, Operand, PathEnd, Tx, S};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub(super) struct Frame {
    entry: Arc<Vec<S>>,
    changed: Vec<(u32, Option<(u32, bool, S)>)>,
    dead: bool,
    entry_bool: Arc<Vec<u32>>,
    scc: Option<u32>,
}

impl PartialEq for Frame {
    fn eq(&self, o: &Frame) -> bool {
        (Arc::ptr_eq(&self.entry, &o.entry) || self.entry == o.entry) && self.changed == o.changed && self.dead == o.dead && self.entry_bool == o.entry_bool && self.scc == o.scc
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct H54 {
    frames: Vec<Frame>,
    bools: Vec<u32>,
}

thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static CND_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !OFF.with(|o| o.get()) && *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H54_OFF").is_none())
}

#[cfg(test)]
fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

fn plain(s: &S) -> bool {
    !matches!(s, S::Diverged | S::Uninit | S::Unknown | S::Mask(_) | S::MaskHi(_))
}

type Fact = (u32, bool);

fn fact_in(f: &Frame, s: &[S], x: u32) -> Option<Fact> {
    if f.dead {
        return None;
    }
    let cur = s.get(x as usize)?;
    match f.changed.iter().find(|(r, _)| *r == x) {
        Some((_, Some((r, k, st)))) => (st == cur && plain(cur)).then_some((*r, *k)),
        Some((_, None)) => None,
        None => (f.entry.get(x as usize) == Some(cur) && plain(cur)).then_some((x, false)),
    }
}

fn set(f: &mut Frame, x: u32, v: Option<(u32, bool, S)>) {
    if f.dead {
        return;
    }
    match f.changed.iter_mut().find(|(r, _)| *r == x) {
        Some(e) => e.1 = v,
        None => f.changed.push((x, v)),
    }
}

fn is_bool(bools: &[u32], s: &[S], x: u32) -> bool {
    match s.get(x as usize) {
        Some(S::Const(0 | 1)) => true,
        Some(st) => plain(st) && bools.contains(&x),
        None => false,
    }
}

pub(super) struct Pre {
    facts: Vec<Option<Fact>>,
    bool01: bool,
}

impl Tx {
    pub(super) fn h54_cndmask(&self, i: &Instr) -> bool {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if i.name != "V_CNDMASK_B32" || *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H54_CND_OFF").is_some()) || CND_OFF.with(|o| o.get()) {
            return false;
        }
        let m = match i.format {
            Format::Vop2 => Operand::VccLo,
            Format::Vop3a => i.src(58, 50),
            _ => return false,
        };
        matches!(self.mask_expr(m), Ok((_, true)))
    }

    pub(super) fn h54_enter(&mut self) {
        if on() {
            let entry_bool = Arc::new((0..self.s.len() as u32).filter(|x| is_bool(&self.h54.bools, &self.s, *x)).collect());
            self.h54.frames.push(Frame { entry: Arc::new(self.s.clone()), changed: Vec::new(), dead: false, entry_bool, scc: None });
        }
    }

    pub(super) fn h54_write(&mut self, d: u32) {
        for f in &mut self.h54.frames {
            set(f, d, None);
        }
        self.h54.bools.retain(|x| *x != d);
    }

    pub(super) fn h54_scc_written(&mut self) {
        for f in &mut self.h54.frames {
            f.scc = None;
        }
    }

    pub(super) fn h54_cmp(&mut self, i: &Instr) {
        if !matches!(i.name, "S_CMP_LG_I32" | "S_CMP_LG_U32") {
            return;
        }
        let r = match (self.h63_spare_src(i.src(7, 0)), self.h63_spare_src(i.src(15, 8))) {
            (Operand::Sgpr(r), Operand::Int(0)) | (Operand::Int(0), Operand::Sgpr(r)) => r as u32,
            _ => return,
        };
        if self.s.get(r as usize) != Some(&S::Value) {
            return;
        }
        let facts: Vec<Option<u32>> = self.h54.frames.iter().map(|f| fact_in(f, &self.s, r).map(|(q, _)| q)).collect();
        for (f, q) in self.h54.frames.iter_mut().zip(facts) {
            if !f.dead {
                f.scc = q;
            }
        }
    }

    pub(super) fn h54_before_mov(&self, d: u32, src: Operand) -> Option<Pre> {
        if d >= 106 && !self.h63_spare(d) {
            return None;
        }
        match self.h63_spare_src(src) {
            Operand::Sgpr(y) => Some(Pre { facts: self.h54.frames.iter().map(|f| fact_in(f, &self.s, y as u32)).collect(), bool01: is_bool(&self.h54.bools, &self.s, y as u32) }),
            Operand::Scc => Some(Pre { facts: self.h54.frames.iter().map(|f| f.scc.map(|q| (q, true))).collect(), bool01: true }),
            _ => None,
        }
    }

    pub(super) fn h54_after_mov(&mut self, d: u32, pre: Option<Pre>) {
        let Some(pre) = pre else { return };
        let st = match self.s.get(d as usize) {
            Some(st) if plain(st) => st.clone(),
            _ => return,
        };
        for (f, r) in self.h54.frames.iter_mut().zip(pre.facts) {
            set(f, d, r.map(|(r, k)| (r, k, st.clone())));
        }
        if pre.bool01 && !self.h54.bools.contains(&d) {
            self.h54.bools.push(d);
        }
    }

    pub(super) fn h54_loop(&mut self) {
        for f in &mut self.h54.frames {
            *f = Frame { dead: true, ..Frame::default() };
        }
    }

    pub(super) fn h54_join(&mut self, paths: &[PathEnd]) {
        let bools: Vec<u32> = (0..self.s.len() as u32).filter(|x| plain(&self.s[*x as usize]) && paths.iter().all(|p| is_bool(&p.h54.bools, &p.s, *x))).collect();
        self.h54.bools = bools;
        let n = self.h54.frames.len();
        if paths.iter().any(|p| p.h54.frames.len() != n) {
            self.h54_loop();
            return;
        }
        let mut out = Vec::with_capacity(n);
        for k in 0..n {
            let f0 = &paths[0].h54.frames[k];
            if paths.iter().any(|p| p.h54.frames[k].dead || !Arc::ptr_eq(&p.h54.frames[k].entry, &f0.entry)) {
                out.push(Frame { dead: true, ..Frame::default() });
                continue;
            }
            let mut regs: Vec<u32> = paths.iter().flat_map(|p| p.h54.frames[k].changed.iter().map(|(r, _)| *r)).collect();
            regs.sort();
            regs.dedup();
            let scc = if paths.iter().all(|p| p.h54.frames[k].scc == f0.scc) { f0.scc } else { None };
            let mut f = Frame { entry: f0.entry.clone(), changed: Vec::new(), dead: false, entry_bool: f0.entry_bool.clone(), scc };
            for x in regs {
                let first = fact_in(&paths[0].h54.frames[k], &paths[0].s, x);
                let same = first.is_some() && paths[1..].iter().all(|p| fact_in(&p.h54.frames[k], &p.s, x) == first);
                let st = self.s.get(x as usize).cloned().filter(plain);
                f.changed.push((x, if same { first.zip(st).map(|((r, b), st)| (r, b, st)) } else { None }));
            }
            out.push(f);
        }
        self.h54.frames = out;
    }

    pub(super) fn h54_restored(&self, n: usize, a: &S, b: &S, alt: bool) -> bool {
        let n = n as u32;
        !alt && a == b && plain(b) && self.h54.frames.last().is_some_and(|f| match fact_in(f, &self.s, n) {
            Some((r, false)) => r == n,
            Some((r, true)) => r == n && f.entry_bool.contains(&n),
            None => false,
        })
    }

    pub(super) fn h54_close(&mut self, start: &PathEnd, written: &[u32], kept: &[usize]) {
        if !on() {
            return;
        }
        let dead = self.h54.frames.last().is_none_or(|f| f.dead);
        self.h54 = start.h54.clone();
        if dead {
            self.h54_loop();
        }
        for &x in written {
            if x == 999 {
                self.h54_scc_written();
            } else if !kept.contains(&(x as usize)) {
                self.h54_write(x);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate_exports_wave, Stage};

    fn ps(w: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        translate_exports_wave(Stage::Pixel, &ins, &[(11, 0)], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(true)).map(|t| t.hlsl(2)).map_err(|e| e.0)
    }

    pub(crate) fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h54_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    const PRE: [u32; 8] = [
        0xC8640700, 0xC8650701, 0x7E320F19,
        0xBEAB0385,
        0xBF01802B,
        0xBEE003FD,
        0xBE8D037E,
        0x7D2A3280,
    ];
    const SAVE: u32 = 0xBEC60360;
    const USE: [u32; 2] = [
        0xBEE003FD,
        0x7E3A0260,
    ];
    const RESTORE: u32 = 0xBEE00346;
    const END: [u32; 9] = [
        0xBEFE030D,
        0x8760FF60, 0x000001FF,
        0x7E000260,
        0x7E02031D,
        0xF800180F, 0x03020100,
        0xBF810000,
        0xBF800000,
    ];

    fn shader(body: &[u32]) -> Vec<u32> {
        let mut w = PRE.to_vec();
        w.push(0xBF880000 | body.len() as u32);
        w.extend(body);
        w.extend(END);
        w
    }

    #[test]
    fn a_register_saved_and_put_back_in_skipped_code() {
        let w = shader(&[SAVE, USE[0], USE[1], RESTORE]);
        let h = ps(&w).unwrap();
        assert!(h.contains("s70 = s96;") && h.contains("s96 = s70;"), "{h}");
        compiles("restore", &h);
        let e = super::without(|| ps(&w)).unwrap_err();
        assert!(e.contains("s96 holds Diverged"), "{e}");
    }

    #[test]
    fn a_zero_or_one_put_back_through_scc() {
        let body = [0xBF018060 , 0xBF840002 , 0xBEE003FD , 0xBF820001 , 0xBEE003FD , 0x7E3A0260 ];
        let h = ps(&shader(&body)).unwrap();
        assert!(h.contains("s96 = scc;"), "{h}");
        compiles("scc", &h);
        assert!(super::without(|| ps(&shader(&body))).unwrap_err().contains("s96 holds"));
        let mut w = shader(&body);
        w.insert(6, 0x80608560);
        let e = ps(&w).unwrap_err();
        assert!(e.contains("s96 holds"), "{e}");
        let mut b2 = body;
        b2[0] = 0xBF068060;
        let e = ps(&shader(&b2)).unwrap_err();
        assert!(e.contains("s96 holds"), "{e}");
    }

    #[test]
    fn a_save_kept_through_a_loop() {
        let w = shader(&[SAVE, 0xBEAB0382 , 0x80AB812B , 0xBF01802B, 0xBF85FFFD , USE[0], USE[1], RESTORE]);
        let h = ps(&w).unwrap();
        assert!(h.contains("[loop] for") && h.contains("s96 = s70;"), "{h}");
        compiles("loop", &h);
    }

    #[test]
    fn a_select_on_a_mask_the_same_in_every_lane_is_copied() {
        let mut w: Vec<u32> = vec![
            0xC8640700, 0xC8650701, 0x7E320F19, 0xBE8D037E, 0xBEAB0385,
            0xBEA4132B, 0x8F262481, 0xD548001A, 0x02044919, 0x892A2B26, 0xBEDB0324, 0x7D2A3480, 0xBF88000A,
            0x7E34285B, 0x103434FF, 0x3B808081,
            0xD401002D, 0x00023480, 0x872D7E2D, 0xBF840002, 0x083A16F2, 0xBF820001, 0x7E3A0317,
            0xBEFE030D, 0xBEAB032A, 0xBF01802A, 0xBF85FFEA, 0x7E00031D, 0xF800180F, 0x03020100, 0xBF810000,
        ];
        let at = w.iter().position(|x| *x == 0x3B808081).unwrap() + 1;
        w.splice(at..at, [0xBF01805B, 0x854080C1, 0xD501001A, 0x0101E71A]);
        w[12] = 0xBF88000E;
        let back = w.iter().position(|x| *x == 0xBF85FFEA).unwrap();
        w[back] = 0xBF85FFE6;
        let h = ps(&w).unwrap();
        assert!(h.contains("? asuint(-1.0f) : hu") || h.contains(": asuint(-1.0f)") || h.contains("-1.0f"), "{h}");
        compiles("cnd", &h);
        super::CND_OFF.with(|o| o.set(true));
        let r = ps(&w);
        super::CND_OFF.with(|o| o.set(false));
        assert!(r.unwrap_err().contains("runs in lanes outside"));
        let mut w2 = w.clone();
        w2.splice(at..at + 2, [0xD4010040, 0x00023280]);
        assert!(ps(&w2).unwrap_err().contains("runs in lanes outside"));
    }

    #[test]
    fn saves_that_are_not_restores_stay_refused() {
        let e = ps(&shader(&[SAVE, USE[0], 0xBEC603FD , USE[1], RESTORE])).unwrap_err();
        assert!(e.contains("s96 holds Diverged"), "{e}");
        let e = ps(&shader(&[SAVE, USE[0], USE[1], 0xBEE00347 ])).unwrap_err();
        assert!(e.contains("s96 holds"), "{e}");
        let e = ps(&shader(&[USE[0], SAVE, 0xBEE00380 , USE[1], RESTORE])).unwrap_err();
        assert!(e.contains("s96 holds Diverged"), "{e}");
        let e = ps(&shader(&[0xBF018060, 0xBF840001 , SAVE, USE[0], USE[1], RESTORE])).unwrap_err();
        assert!(e.contains("s96 holds"), "{e}");
        let e = ps(&shader(&[SAVE, 0xBEAB0382 , 0x80AB812B , 0xBEC6032B , 0xBF01802B, 0xBF85FFFC , USE[0], USE[1], RESTORE])).unwrap_err();
        assert!(e.contains("s96 holds"), "{e}");
    }
}
