
use super::{branch_target, is_branch, At, Inner, Instr, Stage, Tx, S};

#[derive(Clone, Default)]
pub(super) struct H26 {
    pub(super) on: bool,
    pub(super) last: Vec<(usize, S)>,
    pending: Option<(usize, Vec<(usize, S)>, usize)>,
}

impl H26 {
    pub(super) fn new(h9_on: bool) -> H26 {
        H26 { on: h9_on && std::env::var_os("BLACKBEBE_H26_OFF").is_none(), ..Default::default() }
    }
}

impl Tx {
    pub(super) fn h26_landed(&mut self, code: &[Instr], index: &At, b: usize, t: usize) {
        let last = std::mem::take(&mut self.h26.last);
        self.h26.pending = None;
        if !self.h26.on || self.stage != Stage::Compute || last.is_empty() || !self.loops.is_empty() || self.divergent_here() || self.discarding != 0 {
            return;
        }
        if t >= code.len() || code[b].name != "S_CBRANCH_EXECZ" || code[t].name != "S_CBRANCH_EXECZ" || branch_target(index, &code[b]) != Some(t) {
            return;
        }
        let Some(k) = branch_target(index, &code[t]).filter(|k| *k > t + 1) else { return };
        for (j, x) in code.iter().enumerate() {
            if !is_branch(x.name) {
                continue;
            }
            let Some(y) = branch_target(index, x) else { return };
            if (y == t && j != b) || y == t + 1 || ((t + 1..k).contains(&y) && !(t + 1..k).contains(&j)) {
                return;
            }
        }
        self.h26.pending = Some((t, last, self.swrites.len()));
    }

    pub(super) fn h26_enter(&mut self, index: &At, inner: &Inner, i: &Instr) {
        let Some((t, regs, mark)) = self.h26.pending.take() else { return };
        let Inner::Code(lo, _) = inner else { return };
        if *lo != t + 1 || index.get(&i.at) != Some(&t) || i.name != "S_CBRANCH_EXECZ" || self.swrites.len() != mark || !self.loops.is_empty() || self.divergent_here() || self.discarding != 0 {
            return;
        }
        for (n, b) in regs {
            if self.s[n] == S::Diverged {
                self.s[n] = b;
                self.swrites.push(n as u32);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::translate_compute_wave;

    const RSRC2: u32 = 8 << 1 | 1 << 7 | 1 << 11;

    fn run(words: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        let t = translate_compute_wave(&ins, RSRC2, [16, 16, 1], false, false).map_err(|e| e.0)?;
        Ok(t.hlsl(0))
    }

    const MOVK_10: u32 = 0xb0090010;
    const CMPX: u32 = 0x7c220080;
    const EXECZ_1: u32 = 0xbf880001;
    const MOVK_60: u32 = 0xb0090060;
    const READ: u32 = 0x800a0909;
    const ALL: u32 = 0xbefe04c1;
    const END: u32 = 0xbf810000;

    #[test]
    fn a_skip_that_lands_on_a_skip() {
        let h = run(&[MOVK_10, CMPX, EXECZ_1, MOVK_60, EXECZ_1, READ, ALL, END]).unwrap();
        assert!(h.contains("s9 = 96u;") && !h.contains("WaveSize"), "{h}");
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if dxc.exists() {
            let file = std::env::temp_dir().join("bb_h26_skip_skip.hlsl");
            std::fs::write(&file, &h).unwrap();
            let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
            assert!(out.status.success(), "{}\n{h}", String::from_utf8_lossy(&out.stderr));
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(file.with_extension("dxil"));
        }
    }

    #[test]
    fn the_read_after_both_skips_is_refused() {
        let e = run(&[MOVK_10, CMPX, EXECZ_1, MOVK_60, EXECZ_1, READ, ALL, READ, END]).unwrap_err();
        assert!(e.contains("Diverged"), "{e}");
    }

    #[test]
    fn a_skip_that_lands_before_an_exec_write_is_refused() {
        let save = 0xbe8e047e;
        let andn2 = 0x8afe7e0e;
        let e = run(&[MOVK_10, save, CMPX, EXECZ_1, MOVK_60, andn2, EXECZ_1, READ, ALL, END]).unwrap_err();
        assert!(e.contains("Diverged"), "{e}");
    }

    #[test]
    fn a_second_way_to_the_second_skip_is_refused() {
        let cmp = 0xbf000504;
        let scc1_3 = 0xbf850003;
        let e = run(&[MOVK_10, cmp, scc1_3, CMPX, EXECZ_1, MOVK_60, EXECZ_1, READ, ALL, END]).unwrap_err();
        assert!(e.contains("S_ADD_U32: s9 holds"), "{e}");
    }

    #[test]
    fn a_second_branch_on_another_mask_is_refused() {
        let vcc = 0x7c020280;
        let vccz_1 = 0xbf860001;
        let e = run(&[MOVK_10, vcc, CMPX, EXECZ_1, MOVK_60, vccz_1, READ, ALL, END]).unwrap_err();
        assert!(e.contains("Diverged"), "{e}");
    }
}
