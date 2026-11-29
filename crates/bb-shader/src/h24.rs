
use super::{At, Flow, Format, Instr, Operand, Stage, Tx, branch_target, err, is_branch, Error};

#[derive(Clone, Default)]
pub(super) struct H24 {
    pub(super) on: bool,
    def: Option<(usize, u32)>,
    cmpx: Vec<usize>,
    def_ran: bool,
    one: Vec<u32>,
    tail: Option<u32>,
}

impl H24 {
    pub(super) fn new(h9_on: bool) -> H24 {
        H24 { on: h9_on && std::env::var_os("BLACKBEBE_H24_OFF").is_none(), ..Default::default() }
    }
}

fn reg(o: Operand) -> Option<u32> {
    if let Operand::Vgpr(n) = o { Some(n as u32) } else { None }
}

impl Tx {
    fn h24_may_write(&self, i: &Instr) -> Vec<u32> {
        if i.name == "V_NOP" {
            return Vec::new();
        }
        if i.name.contains("MOVREL") {
            return (0..256).collect();
        }
        let mut d = self.vgpr_dests(i);
        let alu = matches!(i.format, Format::Vop1 | Format::Vop2 | Format::Vop3a | Format::Vop3b | Format::Vop3p) && !i.name.contains("64") && !i.name.contains("SWAP") && !i.name.contains("QSAD");
        if !alu {
            for r in d.clone() {
                d.extend(r + 1..r + 5);
            }
        }
        if i.name.contains("SWAP") {
            d.extend(reg(i.src(8, 0)));
        }
        d
    }

    pub(super) fn h24_prepare(&mut self, code: &[Instr], index: &At) {
        if !self.h24.on || self.stage != Stage::Compute || self.tid_count < 2 || self.numthreads[2] != 1 {
            return;
        }
        let targets: Vec<(usize, usize)> = code.iter().enumerate().filter(|(_, i)| is_branch(i.name)).filter_map(|(k, i)| branch_target(index, i).map(|t| (k, t))).collect();
        let mut found = None;
        for (k, i) in code.iter().enumerate() {
            if is_branch(i.name) || i.name == "S_ENDPGM" {
                break;
            }
            if i.name == "V_LSHL_ADD_U32" && i.format == Format::Vop3a && i.bits(15, 8) == 0 && i.bits(63, 59) == 0 {
                if let (Some(1), Operand::Int(sh), Some(0)) = (reg(i.src(40, 32)), i.src(49, 41), reg(i.src(58, 50))) {
                    let [x, y, _] = self.numthreads;
                    if (0..32).contains(&sh) && (x as u64) <= 1u64 << sh && ((y as u64) << sh) <= 1u64 << 32 {
                        found = Some((k, i.bits(7, 0)));
                        break;
                    }
                }
            }
            let w = self.h24_may_write(i);
            if w.contains(&0) || w.contains(&1) {
                break;
            }
        }
        if std::env::var_os("BLACKBEBE_H24_TRACE").is_some() {
            eprintln!("h24: tids {} numthreads {:?} def {:?}", self.tid_count, self.numthreads, found);
        }
        let Some((dk, d)) = found else { return };
        if targets.iter().any(|(_, t)| *t <= dk) {
            return;
        }
        self.h24.def = Some((code[dk].at, d));
        for (c, i) in code.iter().enumerate().skip(dk + 1) {
            if matches!(i.name, "V_CMPX_EQ_I32" | "V_CMPX_EQ_U32") && i.format == Format::Vopc && i.bits(16, 9) == d && matches!(i.src(8, 0), Operand::Int(_) | Operand::Literal(_)) && !targets.iter().any(|(b, t)| *b > c && *t <= c) {
                self.h24.cmpx.push(i.at);
            }
            if self.h24_may_write(i).contains(&d) {
                break;
            }
        }
    }

    pub(super) fn h24_after(&mut self, i: &Instr) {
        let Some((at, _)) = self.h24.def else { return };
        if i.at == at {
            self.h24.def_ran = !self.masked && self.discarding == 0 && self.loops.is_empty();
        } else if self.h24.def_ran && self.h24.cmpx.contains(&i.at) && self.masked && !self.ex_poison && self.discarding == 0 {
            if let Some(e) = self.ex_id {
                if !self.h24.one.contains(&e) {
                    self.h24.one.push(e);
                }
            }
        }
    }

    fn h24_one(&self, m: u32) -> bool {
        self.h24.one.iter().any(|o| *o == m || self.mask_within(m, *o) || self.mfacts[m as usize].lies_within(*o))
    }

    fn h24_in_tail(&self) -> Option<u32> {
        let e = self.h24.tail?;
        (self.masked && !self.ex_poison && self.ex_id == Some(e) && self.discarding == 0).then_some(e)
    }

    pub(super) fn h24_own(&self, id: u32) -> bool {
        match self.h24_in_tail() {
            Some(e) => self.mfacts[id as usize].known.is_none() && (id == e || self.mask_within(id, e) || self.mfacts[id as usize].lies_within(e)),
            None => false,
        }
    }

    pub(super) fn h24_first_lane(&self) -> bool {
        self.h24_in_tail().is_some()
    }

    fn h24_tail_stop(code: &[Instr], lo: usize, hi: usize) -> Option<&'static str> {
        let ex = |v: u32| v == 126 || v == 127;
        for i in &code[lo..hi] {
            let n = i.name;
            if n == "S_BARRIER" {
                return Some("a barrier");
            }
            if n.starts_with("V_CMPX") || n.contains("SAVEEXEC") || n == "S_WQM_B64" || n == "S_WQM_B32" {
                return Some("EXEC written");
            }
            if (n.contains("READLANE") && n != "V_READFIRSTLANE_B32") || n.contains("WRITELANE") || n.contains("PERMLANE") || n.contains("MBCNT") {
                return Some("another lane read or written");
            }
            match i.format {
                Format::Sop1 | Format::Sopk if ex(i.bits(22, 16)) => return Some("EXEC written"),
                Format::Sop1 if ex(i.bits(7, 0)) => return Some("EXEC read as a number"),
                Format::Sop2 if ex(i.bits(22, 16)) => return Some("EXEC written"),
                Format::Sop2 if (ex(i.bits(7, 0)) || ex(i.bits(15, 8))) && !matches!(n, "S_AND_B64" | "S_ANDN2_B64") => return Some("EXEC read as a number"),
                Format::Sopc if ex(i.bits(7, 0)) || ex(i.bits(15, 8)) => return Some("EXEC read as a number"),
                Format::Vop1 | Format::Vop2 | Format::Vopc if matches!(i.bits(8, 0), 233 | 234 | 250) => return Some("another lane read or written"),
                Format::Vop1 | Format::Vop2 | Format::Vopc if ex(i.bits(8, 0)) => return Some("EXEC read as a number"),
                Format::Vop3a | Format::Vop3b if i.op < 256 && ex(i.bits(7, 0)) => return Some("EXEC written"),
                Format::Vop3a | Format::Vop3b | Format::Vop3p if ex(i.bits(40, 32)) || ex(i.bits(49, 41)) || ex(i.bits(58, 50)) => return Some("EXEC read as a number"),
                _ => {}
            }
        }
        None
    }

    pub(super) fn h24_tail(&mut self, code: &[Instr], index: &At, k: usize, t: usize, hi: usize) -> Result<Option<usize>, Error> {
        let i = &code[k];
        if !self.h24.on || i.name != "S_CBRANCH_EXECZ" || self.stage != Stage::Compute || self.wave_branches || !self.masked || self.ex_poison || self.h24.tail.is_some() {
            return Ok(None);
        }
        let Some(e) = self.ex_id else { return Ok(None) };
        if std::env::var_os("BLACKBEBE_H24_TRACE").is_some() {
            eprintln!("h24: +{:#x} EXECZ e lm{e} one {:?} cmpx {:x?} def_ran {} t {t} hi {hi} len {} loops {} guards {} allow {} disc {} stop {:?}", i.at, self.h24.one, self.h24.cmpx, self.h24.def_ran, code.len(), self.loops.len(), self.guards.len(), self.allow.len(), self.discarding, if t <= code.len() { Tx::h24_tail_stop(code, k + 1, t.min(code.len())) } else { None });
        }
        if !self.h24_one(e) || !(t > k && t < code.len() && t <= hi && code[t].name == "S_ENDPGM") {
            return Ok(None);
        }
        if !self.loops.is_empty() || !self.guards.is_empty() || !self.allow.is_empty() || self.discarding != 0 || self.divergent_here() {
            return Ok(None);
        }
        if Tx::h24_tail_stop(code, k + 1, t).is_some() {
            return Ok(None);
        }
        if (k + 1..t).any(|b| is_branch(code[b].name) && !branch_target(index, &code[b]).is_some_and(|x| x > k && x <= t)) {
            return Ok(None);
        }
        self.depth += 1;
        self.line("if (bb_ex) {".into());
        self.h24.tail = Some(e);
        let nlen = self.nonempty.len();
        self.nonempty.push(e);
        let r = self.block(code, index, k + 1, t);
        self.nonempty.truncate(nlen);
        self.h24.tail = None;
        match r? {
            Flow::Falls => {}
            _ => return err(format!("+{:#x} {}: a jump out of the code a one-lane EXEC runs to the program's end is not written yet", i.at, i.name)),
        }
        self.line("}".into());
        self.depth -= 1;
        Ok(Some(t))
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::translate_compute_wave;

    const RSRC2: u32 = 8 << 1 | 1 << 7 | 1 << 11;

    fn run(words: &[u32], group: [u32; 3]) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        let t = translate_compute_wave(&ins, RSRC2, group, false, false).map_err(|e| e.0)?;
        Ok(t.hlsl(0))
    }

    fn code(first: [u32; 2], between: Option<u32>) -> Vec<u32> {
        let mut w = vec![first[0], first[1]];
        w.extend(between);
        w.extend([
            0x7d240480,
            0xbf880005,
            0x7e0e0d02,
            0x7c160eff, 0x358637bd,
            0xbf860001,
            0x7e0e5507,
            0xbf810000,
        ]);
        w
    }

    const FLAT: [u32; 2] = [0xd7460002, 0x04010901];

    #[test]
    fn tail_under_an_exec_of_one_lane() {
        let h = run(&code(FLAT, None), [16, 16, 1]).unwrap();
        assert!(h.contains("if (lm") && !h.contains("WaveSize"), "{h}");
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if dxc.exists() {
            let file = std::env::temp_dir().join("bb_h24_one_lane.hlsl");
            std::fs::write(&file, &h).unwrap();
            let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
            assert!(out.status.success(), "{}\n{h}", String::from_utf8_lossy(&out.stderr));
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(file.with_extension("dxil"));
        }
    }

    #[test]
    fn a_mask_not_proved_to_hold_one_lane_stays_refused() {
        let refused = |w: Vec<u32>, group: [u32; 3], what: &str| {
            let e = run(&w, group).unwrap_err();
            assert!(e.contains("runs in lanes outside"), "{what}: {e}");
        };
        refused(code(FLAT, None), [16, 16, 2], "z = 2");
        refused(code(FLAT, None), [32, 8, 1], "x = 32");
        refused(code([0xd7460002, 0x04010701], None), [16, 16, 1], "shift 3");
        refused(code(FLAT, Some(0x7e040300)), [16, 16, 1], "v2 written again");
        let mut w = code(FLAT, None);
        w[2] = 0x7d200080;
        refused(w, [16, 16, 1], "v0 compared");
    }
}
