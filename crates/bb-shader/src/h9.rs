
use super::{Cond, Error, MaskFacts, PathEnd, Stage, Translation, Tx, S};
use crate::decode::Instr;
use std::cell::Cell;
use std::collections::BTreeMap;

thread_local! {
    static MODE: Cell<bool> = const { Cell::new(false) };
    static OFF: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H9_OFF").as_deref() == Ok("1"))
}

#[cfg(test)]
fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

#[derive(Clone, Default)]
pub(super) struct H9 {
    pub on: bool,
    barrier: bool,
    any: BTreeMap<usize, (u32, bool)>,
}

impl H9 {
    pub(super) fn new() -> H9 {
        H9 { on: MODE.with(|m| m.get()), barrier: false, any: BTreeMap::new() }
    }

    pub(super) fn prepare(&mut self, code: &[Instr]) {
        self.barrier = code.iter().any(|i| i.name == "S_BARRIER");
    }
}

pub(super) fn retry(first: Result<Translation, Error>, again: impl FnOnce() -> Result<Translation, Error>) -> Result<Translation, Error> {
    let e = match first {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    if off() {
        return Err(e);
    }
    let prev = MODE.with(|m| m.replace(true));
    let r = again();
    MODE.with(|m| m.set(prev));
    let at = |m: &str| m.strip_prefix("+0x").and_then(|r| usize::from_str_radix(r.split(|c: char| !c.is_ascii_hexdigit()).next().unwrap_or(""), 16).ok());
    match r {
        Ok(t) => Ok(t),
        Err(e2) => Err(if at(&e2.0) > at(&e.0) { e2 } else { e }),
    }
}

pub(super) fn trace(what: &str, r: &Result<Translation, Error>) {
    if std::env::var_os("BLACKBEBE_H9_TRACE").is_some() {
        match r {
            Ok(_) => eprintln!("h9 trace: {what}: ok"),
            Err(e) => eprintln!("h9 trace: {what}: {}", e.0),
        }
    }
}

impl Tx {
    pub(super) fn h9_end_jump(&mut self, code: &[Instr], t: usize, hi: usize, cond: &Cond) -> bool {
        let Cond::Uniform(c) = cond else { return false };
        let to_end = t > hi && (t >= code.len() || code[t].name == "S_ENDPGM");
        let one_wave = self.numthreads.iter().product::<u32>() <= if self.wave32 { 32 } else { 64 };
        if !(self.h9.on && self.stage == Stage::Compute && to_end) || !self.guards.is_empty() || !self.allow.is_empty() || self.discarding != 0 || !self.loops.is_empty() || self.divergent_here() || (self.h9.barrier && !one_wave) {
            return false;
        }
        self.line(format!("if (!({c})) {{ return; }}"));
        true
    }

    pub(super) fn h9_note(&mut self, i: &Instr, c: &Cond) {
        if !self.h9.on {
            return;
        }
        let m = match (c, i.name) {
            (Cond::Any { id, if_some }, _) => Some((*id, *if_some)),
            (_, "S_CBRANCH_EXECZ" | "S_CBRANCH_EXECNZ") if self.masked && !self.ex_poison => self.ex_id.map(|e| (e, i.name == "S_CBRANCH_EXECNZ")),
            (_, "S_CBRANCH_VCCZ" | "S_CBRANCH_VCCNZ") => match self.s[106] {
                S::Mask(id) if self.mask_in(&self.s, 106).is_some() => Some((id, i.name == "S_CBRANCH_VCCNZ")),
                _ => None,
            },
            _ => None,
        };
        match m {
            Some(m) => self.h9.any.insert(i.at, m),
            None => self.h9.any.remove(&i.at),
        };
    }

    pub(super) fn h9_one_sided(&mut self, at: usize, then: PathEnd, other: PathEnd) -> (PathEnd, PathEnd) {
        let (mut then, mut other) = (then, other);
        let Some(&(m, if_some)) = self.h9.any.get(&at) else { return (then, other) };
        if !self.h9.on || !self.loops.is_empty() || self.mfacts[m as usize].known.is_some() {
            return (then, other);
        }
        let (some, none) = if if_some { (&other, &mut then) } else { (&then, &mut other) };
        let width = if self.wave32 { 1 } else { 2 };
        let mut n = 0;
        while n + width <= 108 && n + width <= some.s.len() {
            let is_mask = |x: &S| matches!(x, S::Mask(_) | S::MaskHi(_));
            if let (S::Mask(_), Some(_)) = (&some.s[n], self.mask_in(&some.s, n)) {
                if self.mask_in(&none.s, n).is_none() && !none.s[n..n + width].iter().any(is_mask) {
                    let q = self.new_mask(false);
                    self.mfacts[q as usize] = MaskFacts { within: Vec::new(), none: false, known: Some(m), split: None, quad: false };
                    none.s[n] = S::Mask(q);
                    if width == 2 {
                        none.s[n + 1] = S::MaskHi(q);
                    }
                }
                n += width;
            } else {
                n += 1;
            }
        }
        (then, other)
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
        let file = std::env::temp_dir().join(format!("bb_h9_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    #[test]
    fn jump_to_the_end_when_no_lane_is_left() {
        let w = [
            0x7e220300,
            0xbe94037e,
            0x7c222280,
            0xbf880005,
            0x7e225511,
            0x8a147e14,
            0xbf840004,
            0xbefe0314,
            0x101c230e,
            0xbefe03c1,
            0x101c230e,
            0xbf810000,
        ];
        let h = run(&w, [32, 1, 1], true).unwrap();
        assert!(h.contains(")) { return; }") && h.contains("WaveActiveAnyTrue(") && h.contains("[WaveSize(32)]"), "{h}");
        compiles("end_jump", &h);
        let e = super::without(|| run(&w, [32, 1, 1], true)).unwrap_err();
        assert!(e.contains("runs in lanes outside"), "{e}");
        assert!(run(&w, [48, 1, 1], true).is_err());
    }

    #[test]
    fn mask_made_on_one_way_only() {
        let mut w = vec![
            0x7e220300,
            0x7c022280,
            0xbf860002,
            0x7e225511,
            0x101c230e,
            0xbe95037e,
            0x7c222280,
            0xbf880003,
            0x7e225511,
            0x7c022280,
            0x87187e6a,
            0x87187e18,
            0xbefe0315,
            0xd501000e, 0x0062230e,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], true).unwrap();
        assert!(h.contains("WaveActiveAnyTrue("), "{h}");
        compiles("one_sided", &h);
        assert!(super::without(|| run(&w, [64, 1, 1], true)).unwrap_err().contains("s24 holds Unknown where a lane mask is read"));
        w[11] = 0xbf800000;
        let e = run(&w, [64, 1, 1], true).unwrap_err();
        assert!(e.contains("known only on some lanes") || e.contains("Unknown"), "{e}");
    }
}
