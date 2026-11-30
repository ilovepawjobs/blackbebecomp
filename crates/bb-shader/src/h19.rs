
use super::{err, is_branch, Error, MRef, MaskFacts, Stage, Tx, S};
use crate::decode::{Format, Instr, Operand};
use std::cell::Cell;

thread_local! {
    static OFF: Cell<bool> = const { Cell::new(false) };
    static STRICT: Cell<bool> = const { Cell::new(false) };
}

fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H19_OFF").as_deref() == Ok("1"))
}

fn stale_quads() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !STRICT.with(|o| o.get()) && *ENV.get_or_init(|| std::env::var("BLACKBEBE_H19_STALE_QUADS").as_deref() != Ok("0"))
}

#[cfg(test)]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    OFF.with(|o| o.set(true));
    let r = f();
    OFF.with(|o| o.set(false));
    r
}

struct Shape {
    at: usize,
    reads: Vec<(u32, u8)>,
    m: u32,
    body: usize,
    select: Option<Vec<u32>>,
}

fn implicit(n: &str) -> bool {
    (n.starts_with("IMAGE_SAMPLE") || n.starts_with("IMAGE_GATHER4")) && !(n.contains("_LZ") || n.ends_with("_L") || n.contains("_L_") || n.contains("_D") || n.contains("_CD"))
}

fn address_regs(i: &Instr) -> Vec<u32> {
    let n = i.name;
    let vaddr = i.bits(39, 32);
    let body = match i.bits(5, 3) {
        0 => 1,
        1 | 4 => 2,
        2 | 5 => 3,
        _ => 4,
    };
    let extra = n.contains("_O") as u32 + n.contains("_B") as u32 + n.contains("_C") as u32 + n.ends_with("_L") as u32 + n.contains("_L_") as u32;
    let grads = if n.contains("_D") || n.contains("_CD") { 6 } else { 0 };
    (0..body + extra + grads).map(|k| super::addr_reg(i, vaddr, k)).collect()
}

impl Tx {
    fn h19_shape(&self, code: &[Instr], head: usize, latch: usize) -> Option<Shape> {
        if off() || latch < head + 3 || (self.stage == Stage::Mesh && !self.h36_mesh_waterfall(code, head, latch)) {
            return None;
        }
        if !matches!(code[latch].name, "S_CBRANCH_SCC1" | "S_CBRANCH_EXECNZ") {
            return None;
        }
        let w = &code[latch - 1];
        let m = w.bits(22, 16);
        if w.name != (if self.wave32 { "S_ANDN2_WREXEC_B32" } else { "S_ANDN2_WREXEC_B64" }) || m >= 105 || w.src(7, 0) != Operand::Sgpr(m as u8) {
            return None;
        }
        let mut k = head;
        while k < latch && matches!(code[k].name, "S_WAITCNT" | "S_NOP") {
            k += 1;
        }
        if k + 2 >= latch || code[k].name != "V_READFIRSTLANE_B32" {
            return None;
        }
        let at = code[k].at;
        #[derive(Clone, Copy, PartialEq)]
        enum Reg {
            Index(usize),
            Cover(u32),
        }
        let mut regs: std::collections::BTreeMap<u32, Reg> = std::collections::BTreeMap::new();
        let mut reads: Vec<(u32, u8)> = Vec::new();
        let mut select: Option<Vec<u32>> = None;
        let (and, save) = if self.wave32 { ("S_AND_B32", "S_AND_SAVEEXEC_B32") } else { ("S_AND_B64", "S_AND_SAVEEXEC_B64") };
        let is_index = |regs: &std::collections::BTreeMap<u32, Reg>, d: u32| matches!(regs.get(&d), Some(Reg::Index(_))) || (!self.wave32 && matches!(regs.get(&(d + 1)), Some(Reg::Index(_))));
        let mask_reg = |o: Operand| match o {
            Operand::Sgpr(n) => Some(n as u32),
            Operand::VccLo => Some(106),
            _ => None,
        };
        let body_at;
        loop {
            if k + 1 >= latch {
                return None;
            }
            let i = &code[k];
            k += 1;
            match i.name {
                "S_WAITCNT" | "S_NOP" => {}
                "V_READFIRSTLANE_B32" => {
                    let Operand::Vgpr(x) = i.src(8, 0) else { return None };
                    let si = i.bits(24, 17);
                    if si >= 106 || reads.len() >= 2 || regs.contains_key(&si) || (!self.wave32 && si > 0 && matches!(regs.get(&(si - 1)), Some(Reg::Cover(_)))) {
                        return None;
                    }
                    regs.insert(si, Reg::Index(reads.len()));
                    reads.push((si, x));
                }
                "V_CMPX_EQ_I32" | "V_CMPX_EQ_U32" => {
                    if reads.len() != 1 || regs.len() != 1 || i.format != Format::Vopc || i.src(8, 0) != Operand::Sgpr(reads[0].0 as u8) || i.bits(16, 9) != reads[0].1 as u32 || reads[0].0 == m || (!self.wave32 && reads[0].0 == m + 1) {
                        return None;
                    }
                    body_at = k;
                    break;
                }
                "V_CMP_EQ_I32" | "V_CMP_EQ_U32" => {
                    let ops = if i.format == Format::Vopc { (i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as u8), 106) } else { (i.src(40, 32), i.src(49, 41), i.bits(7, 0)) };
                    let (Operand::Sgpr(a), Operand::Vgpr(x), d) = ops else { return None };
                    let Some(Reg::Index(j)) = regs.get(&(a as u32)).copied() else { return None };
                    if reads[j].1 != x || (d >= 105 && d != 106) || is_index(&regs, d) {
                        return None;
                    }
                    regs.insert(d, Reg::Cover(1 << j));
                }
                n if n == and => {
                    let (Some(a), Some(b), d) = (mask_reg(i.src(7, 0)), mask_reg(i.src(15, 8)), i.bits(22, 16)) else { return None };
                    let (Some(Reg::Cover(ca)), Some(Reg::Cover(cb))) = (regs.get(&a).copied(), regs.get(&b).copied()) else { return None };
                    if d >= 105 || is_index(&regs, d) {
                        return None;
                    }
                    regs.insert(d, Reg::Cover(ca | cb));
                }
                n if n == save => {
                    let Operand::Sgpr(a) = i.src(7, 0) else { return None };
                    let all = (1u32 << reads.len()) - 1;
                    if regs.get(&(a as u32)).copied() != Some(Reg::Cover(all)) || i.bits(22, 16) != m || is_index(&regs, m) {
                        return None;
                    }
                    select = Some(regs.iter().filter(|(_, r)| matches!(r, Reg::Cover(_))).map(|(n, _)| *n).collect());
                    body_at = k;
                    break;
                }
                _ => return None,
            }
        }
        if body_at >= latch {
            return None;
        }
        let body = &code[body_at..latch - 1];
        let allowed = |i: &Instr| {
            let n = i.name;
            !is_branch(n)
                && (matches!(n, "S_WAITCNT" | "S_NOP" | "S_CLAUSE" | "S_LSHL_B32" | "S_ADD_U32" | "S_LOAD_DWORDX4" | "S_LOAD_DWORDX8")
                    || (n == "V_MOV_B32" && i.format == Format::Vop1 && !matches!(i.bits(8, 0), 233 | 234 | 249 | 250))
                    || (i.format == Format::Mimg && (n.starts_with("IMAGE_SAMPLE") || n.starts_with("IMAGE_GATHER4")))
                    || n == (if self.wave32 { "S_AND_SAVEEXEC_B32" } else { "S_AND_SAVEEXEC_B64" })
                    || n == (if self.wave32 { "S_OR_SAVEEXEC_B32" } else { "S_OR_SAVEEXEC_B64" }))
        };
        if !body.iter().all(allowed) {
            return None;
        }
        Some(Shape { at, reads, m, body: body_at, select })
    }

    fn h19_written_address(&self, code: &[Instr], sh: &Shape, latch: usize) -> Option<(usize, u32)> {
        let body = &code[sh.body..latch - 1];
        let written: Vec<u32> = body.iter().flat_map(|i| self.vgpr_dests(i)).collect();
        body.iter().filter(|i| implicit(i.name)).find_map(|i| address_regs(i).into_iter().find(|r| written.contains(r)).map(|r| (i.at, r)))
    }

    pub(super) fn h19_waterfall(&mut self, code: &[Instr], head: usize, latch: usize) -> Result<Option<usize>, Error> {
        let Some(sh) = self.h19_shape(code, head, latch) else { return Ok(None) };
        let r = self.h19_write(code, head, latch, sh);
        if let (Err(e), true) = (&r, std::env::var_os("BLACKBEBE_H19_TRACE").is_some()) {
            eprintln!("h19: {}", e.0);
        }
        r
    }

    fn h19_write(&mut self, code: &[Instr], head: usize, latch: usize, sh: Shape) -> Result<Option<usize>, Error> {
        let at = sh.at;
        if let (Some((s, r)), false) = (self.h19_written_address(code, &sh, latch), stale_quads()) {
            return err(format!("+{at:#x}: a waterfall loop whose sample at +{s:#x} takes its level of detail from the quad's v{r}, which the loop writes (other lanes of the quad hold another pass's value there), is not written yet"));
        }
        if self.allow.iter().any(|(u, _)| *u > head && *u <= latch) {
            return err(format!("+{at:#x}: a jump forward on no lane of a mask into a waterfall loop is not written yet"));
        }
        let snap = self.clone();
        let mark = self.swrites.len();
        if let Err(e) = self.h19_body(code, &sh, latch) {
            *self = snap;
            return Err(e);
        }
        let mut written: Vec<u32> = self.swrites[mark.min(self.swrites.len())..].to_vec();
        written.sort();
        written.dedup();
        *self = snap.clone();
        for &n in &written {
            if n != 999 && !sh.reads.iter().any(|r| r.0 == n) && (n as usize) < self.s.len() {
                self.s[n as usize] = S::Diverged;
            }
        }
        let r = self.h19_body(code, &sh, latch).and_then(|entry| self.h19_end(code, &sh, latch, entry, &written));
        if self.stage == Stage::Mesh {
            self.h36_after(&code[sh.body..latch - 1]);
        }
        if let Err(e) = r {
            *self = snap;
            return Err(Error(format!("{} (in the waterfall loop at +{at:#x})", e.0)));
        }
        Ok(Some(latch + 1))
    }

    fn h19_same(&self, a: MRef, b: MRef) -> bool {
        a != MRef::Other && b != MRef::Other && (a == b || (self.within_at(a, b, 0) && self.within_at(b, a, 0)))
    }

    fn h19_body(&mut self, code: &[Instr], sh: &Shape, latch: usize) -> Result<MRef, Error> {
        let at = sh.at;
        self.ex_read()?;
        let entry = self.mref(Operand::ExecLo);
        if !matches!(entry, MRef::Id(_) | MRef::All) {
            return err(format!("+{at:#x}: a waterfall loop entered with an EXEC that is not a known mask is not written yet"));
        }
        if sh.select.is_none() && !self.h19_same(self.mref(Operand::Sgpr(sh.m as u8)), entry) {
            return err(format!("+{at:#x}: a waterfall loop entered with s{} not proved to hold EXEC (the lanes not done) is not written yet", sh.m));
        }
        for &(si, x) in &sh.reads {
            let x = self.u(Operand::Vgpr(x))?;
            self.line(format!("s{si} = {x}; // waterfall: this thread's own index"));
            self.declare_s(si);
        }
        if let Some(scratch) = &sh.select {
            let saved = match (self.masked, self.ex_id) {
                (true, Some(id)) => id,
                _ => {
                    let saved = self.new_mask(true);
                    self.all_lanes[saved as usize] = true;
                    self.line(format!("lm{saved} = bb_ex;"));
                    saved
                }
            };
            for &n in scratch {
                for r in [n, n + 1] {
                    if (r == n || !self.wave32) && (r as usize) < self.s.len() {
                        self.swrites.push(r);
                        self.s[r as usize] = S::Diverged;
                    }
                }
            }
            self.set_mask(sh.m, saved);
            self.scc_bad = true;
            self.scc_mask = None;
            self.swrites.push(999);
        }
        let glen = self.guards.len();
        if let MRef::Id(e) = entry {
            self.guards.push(e);
        }
        let mut r = Ok(());
        self.h36_body(true);
        let mut k = sh.body;
        while k < latch - 1 {
            if self.try_xor_swap(code, k, latch - 1) {
                k += 1;
                continue;
            }
            let i = &code[k];
            r = self.exec(i).map_err(|e| Error(format!("+{:#x} {}: {}", i.at, i.name, e.0)));
            if r.is_err() {
                break;
            }
            k += 1;
        }
        self.h36_body(false);
        self.guards.truncate(glen);
        r?;
        Ok(entry)
    }

    fn h19_end(&mut self, code: &[Instr], sh: &Shape, latch: usize, entry: MRef, written: &[u32]) -> Result<(), Error> {
        let at = code[latch - 1].at;
        let now = self.mref(Operand::ExecLo);
        if self.ex_poison || !self.h19_same(now, entry) {
            return err(format!("+{at:#x}: a waterfall loop whose body does not leave EXEC as it found it is not written yet"));
        }
        if !self.h19_same(self.mref(Operand::Sgpr(sh.m as u8)), entry) {
            return err(format!("+{at:#x}: a waterfall loop whose body writes s{} (the lanes not done) is not written yet", sh.m));
        }
        self.set_exec_f("false".into(), true, false, MaskFacts::none())?;
        let Some(none) = self.ex_id else { return err(format!("+{at:#x}: EXEC after a waterfall loop")) };
        self.set_mask(sh.m, none);
        self.line("scc = 0u;".into());
        for &n in written {
            let keep = n == sh.m || (!self.wave32 && n == sh.m + 1);
            if n != 999 && !keep && (n as usize) < self.s.len() {
                self.s[n as usize] = S::Diverged;
            }
        }
        for &(si, _) in &sh.reads {
            self.s[si as usize] = S::Diverged;
        }
        for i in &code[sh.body..latch - 1] {
            for d in self.vgpr_dests(i) {
                if let Some(u) = self.uniform.get_mut(d as usize) {
                    *u = false;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{translate, Stage};

    fn run(words: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        translate(Stage::Pixel, &ins, &[(4, 4)]).map(|t| t.hlsl(0)).map_err(|e| e.0)
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h19_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}
{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn program(sample: [u32; 3]) -> Vec<u32> {
        vec![
            0xBEB3_0380,
            0xBEB2_0305,
            0xBE8F_0380,
            0xBE8E_0306,
            0xF408_0E07, 0xFA00_0000,
            0xBF8C_C07F,
            0x7E18_0300,
            0x7E1A_0300,
            0x7E20_0300,
            0xBEC0_047E,
            0xBEBC_047E,
            0xBF8C_3F70,
            0x7E16_050C,
            0x7D24_180B,
            0x8F0B_850B,
            0xF40C_1219, 0x1600_0000,
            0xBF8C_C07F,
            sample[0], sample[1], sample[2],
            0xBEBC_3A3C,
            0xBF85_FFF4,
            0xBEFE_0440,
            0x7E02_031E,
            0xBF81_0000,
        ]
    }

    #[test]
    fn waterfall_is_each_threads_own_pass() {
        let w = program([0xF080_050A, 0x01D2_1E0D, 0x0000_0010]);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("s11 = v12; // waterfall") && !h.contains("for (;;)") && h.contains(".Sample("), "{h}");
        compiles("own_pass", &h);
        let e = super::without(|| run(&w)).expect_err("stops without the rule");
        assert!(e.contains("in a loop that lanes leave at different passes"), "{e}");
    }

    #[test]
    fn waterfall_with_the_sample_under_a_narrower_exec() {
        let w = [
            0xBEB9_0380,
            0xBEB8_0305,
            0xBE8F_0380,
            0xBE8E_0306,
            0xF408_1107, 0xFA00_0000,
            0xBF8C_C07F,
            0x7E34_0300,
            0x7E44_0300,
            0x7E46_0300,
            0x7D08_0004,
            0xBE8C_046A,
            0xBEBA_047E,
            0x7D28_0007,
            0xBEC0_047E,
            0x7E1E_051A,
            0x7D24_340F,
            0x8F0F_850F,
            0xF40C_121C, 0x1E00_0000,
            0xBEC2_240C,
            0xBF8C_C07F,
            0xF080_0308, 0x0232_1A22,
            0xBED0_2542,
            0xBEC0_3A40,
            0xBF85_FFF4,
            0xBEFE_043A,
            0x7E02_031A,
            0xBF81_0000,
        ];
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("s15 = v26; // waterfall") && !h.contains("for (;;)") && h.contains(".Sample("), "{h}");
        compiles("narrower_exec", &h);
        let e = super::without(|| run(&w)).expect_err("stops without the rule");
        assert!(e.contains("in a loop that lanes leave at different passes"), "{e}");
    }

    #[test]
    fn waterfall_over_two_indexes() {
        let w = [
            0xBEB3_0380,
            0xBEB2_0305,
            0xBE91_0380,
            0xBE90_0306,
            0x7E48_0300,
            0x7E36_0300,
            0x7E2C_0300,
            0x7E3A_0300,
            0x7D08_0004,
            0xBE8C_046A,
            0xBEBA_047E,
            0x7D28_0007,
            0x7E4C_0524,
            0xD482_0044, 0x0002_4826,
            0xBF8C_3F70,
            0x7E1C_051B,
            0xD482_003E, 0x0002_360E,
            0x87BE_443E,
            0xBEBE_243E,
            0x8F26_8426,
            0x8F0E_850E,
            0xBFA1_0001,
            0xF408_1108, 0x4C00_0000,
            0xF40C_1219, 0x1C00_0000,
            0xBEA6_240C,
            0xBF8C_C07F,
            0xF080_010A, 0x0232_3816, 0x0000_001D,
            0xBED0_2526,
            0xBEBE_3A3E,
            0xBF85_FFE8,
            0xBEFE_043A,
            0x7E02_0338,
            0xBF81_0000,
        ];
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("s38 = v36; // waterfall") && h.contains("s14 = v27; // waterfall") && !h.contains("for (;;)") && h.contains(".Sample("), "{h}");
        compiles("two_indexes", &h);
        let e = super::without(|| run(&w)).expect_err("stops without the rule");
        assert!(e.contains("in a loop that lanes leave at different passes"), "{e}");
    }

    #[test]
    fn waterfall_writing_a_derivative_address_is_refused() {
        let w = program([0xF080_050A, 0x01D2_0D0D, 0x0000_0010]);
        super::STRICT.with(|o| o.set(true));
        let e = run(&w).expect_err("refused");
        super::STRICT.with(|o| o.set(false));
        assert!(e.contains("waterfall loop whose sample"), "{e}");
        assert!(run(&w).is_ok());
    }
}
