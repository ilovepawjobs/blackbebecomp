
use super::{branch_target, err, is_branch, At, Cond, Error, LoopCx, Translation, Tx};
use crate::decode::Instr;
use std::cell::Cell;

thread_local! {
    static MODE: Cell<bool> = const { Cell::new(false) };
    static OFF: Cell<bool> = const { Cell::new(false) };
}

fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || super::h9::off() || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H20_OFF").as_deref() == Ok("1"))
}

#[cfg(test)]
fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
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

fn escape_end(code: &[Instr], index: &At, k: usize, t: usize, hi: usize) -> Option<usize> {
    let mut end = t;
    if t > k + 1 && code[t - 1].name == "S_BRANCH" {
        match branch_target(index, &code[t - 1]) {
            Some(j) if j > t && j <= hi => end = j,
            Some(j) if j > hi => return None,
            _ => {}
        }
    }
    let mut x = end;
    loop {
        let far = (k + 1..x).filter(|&b| is_branch(code[b].name)).filter_map(|b| branch_target(index, &code[b])).max().unwrap_or(0);
        if far <= x {
            break;
        }
        x = far;
        if x > hi {
            return None;
        }
    }
    if x == end {
        return None;
    }
    if code[k..x].iter().any(|i| i.name == "S_BARRIER") {
        return None;
    }
    let into = code.iter().enumerate().any(|(b, i)| (b < k || b >= x) && is_branch(i.name) && branch_target(index, i).is_some_and(|j| j > k && j < x));
    (!into).then_some(x)
}

impl Tx {
    pub(super) fn h20_block(&mut self, code: &[Instr], index: &At, k: usize, t: usize, hi: usize) -> Result<Option<usize>, Error> {
        if !MODE.with(|m| m.get()) || self.loops.last().is_some_and(|l| l.once == Some(k)) {
            return Ok(None);
        }
        if !self.allow.is_empty() || self.discarding != 0 {
            return Ok(None);
        }
        let Some(x) = escape_end(code, index, k, t, hi) else { return Ok(None) };
        let snap = self.clone();
        match self.h20_write(code, index, k, x) {
            Ok(()) => Ok(Some(x)),
            Err(e) => {
                if std::env::var_os("BLACKBEBE_H9_TRACE").is_some() {
                    eprintln!("h20 trace: block +{:#x}..+{:#x} refused: {}", code[k].at, code.get(x).map_or(0, |i| i.at), e.0);
                }
                *self = snap;
                Ok(None)
            }
        }
    }

    fn h20_write(&mut self, code: &[Instr], index: &At, k: usize, x: usize) -> Result<(), Error> {
        let at = code[k].at;
        let out = format!("bb_esc{x}_{}", self.body.len());
        self.loops.push(LoopCx { latch: x - 1, depth: self.depth + 1, out, guards_at: self.guards.len(), div_at: self.div_depth, once: Some(k), ..Default::default() });
        self.line("do {".into());
        self.depth += 1;
        let r = self.block(code, index, k, x);
        self.depth -= 1;
        let l = self.loops.pop().unwrap();
        let live = r?.live(at)?;
        if l.divergent || l.exit.is_some() || !l.breaks.is_empty() || !l.decisions.is_empty() {
            return err(format!("+{at:#x}: a jump out of a block that is not on a value the same in every thread, or goes past its end, is not written yet"));
        }
        let mut paths: Vec<_> = l.nbreaks.iter().map(|(_, p)| p.clone()).collect();
        if live {
            paths.push(self.path());
        }
        if paths.is_empty() {
            return err(format!("+{at:#x}: a block that no way leaves"));
        }
        let (_, fix, after) = self.join_n(&paths, None, None, u32::MAX)?;
        let mut fix = fix.into_iter();
        for (marker, _) in &l.nbreaks {
            let text: String = fix.next().unwrap().iter().map(|l| format!("    {l}\n")).collect();
            let marker = format!("    {marker}\n");
            if !self.body.contains(&marker) {
                return err(format!("+{at:#x}: a block's jump is not in the text"));
            }
            self.body = self.body.replacen(&marker, &text, 1);
        }
        if live {
            for l in fix.next().unwrap() {
                self.line(l);
            }
        }
        self.line("} while (false);".into());
        for a in after {
            self.line(a);
        }
        Ok(())
    }

    pub(super) fn h20_jump(&self, t: usize, cond: &Option<Cond>, i: &Instr) -> Result<(), Error> {
        let Some(l) = self.loops.last().filter(|l| l.once.is_some()) else { return Ok(()) };
        let plain = matches!(cond, None | Some(Cond::Uniform(_)));
        if t != l.latch + 1 || !plain || self.guards.len() != l.guards_at || self.div_depth != l.div_at || self.discarding != 0 || !self.allow.is_empty() {
            return err(format!("+{:#x} {}: this jump out of a block is not written yet (not to its end, on some lane of a mask, or from code the console may skip)", i.at, i.name));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::translate_compute_wave;

    const RSRC2: u32 = 8 << 1 | 1 << 7 | 1 << 11;

    fn run(words: &[u32]) -> Result<String, String> {
        run_group(words, [8, 8, 1], false)
    }

    fn run_group(words: &[u32], group: [u32; 3], wave32: bool) -> Result<String, String> {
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
        let file = std::env::temp_dir().join(format!("bb_h20_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn shape() -> Vec<u32> {
        vec![
            0x7e220300,
            0x7e1c0300,
            0xbf018004,
            0xbf840008,
            0x101c230e,
            0xbf018005,
            0xbf840002,
            0x7e1c5511,
            0xbf820005,
            0x101c230e,
            0x101c230e,
            0xbf820001,
            0x7e220300,
            0x101c230e,
            0x101c230e,
            0xbf810000,
        ]
    }

    #[test]
    fn jump_past_the_end_of_an_if() {
        let w = shape();
        let h = run(&w).unwrap();
        assert!(h.contains("do {") && h.contains("} while (false);") && h.matches("break;").count() == 1, "{h}");
        compiles("escape", &h);
        let e = super::without(|| run(&w)).unwrap_err();
        assert!(e.contains("S_BRANCH outside an if/else"), "{e}");
    }

    #[test]
    fn a_jump_on_a_lane_mask_stays_refused() {
        let mut w = shape();
        w[5] = 0x7c022280;
        w[6] = 0xbf860002;
        assert!(run_group(&w, [48, 1, 1], true).is_err());
    }
}
