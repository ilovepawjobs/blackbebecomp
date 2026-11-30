
use super::{Format, Instr, Operand, Stage, Tx};

#[derive(Clone, Default)]
pub(super) struct H23 {
    pub(super) on: bool,
    pub(super) cur: Vec<(u32, u32, u32)>,
    pub(super) made: u32,
    pub(super) cmp: bool,
}

impl H23 {
    pub(super) fn new(h9_on: bool) -> H23 {
        H23 { on: h9_on && std::env::var_os("BLACKBEBE_H23_OFF").is_none(), ..Default::default() }
    }
}

const PLAIN: &[&str] = &["V_MOV_B32", "V_ADD_F32", "V_SUB_F32", "V_SUBREV_F32", "V_MUL_F32", "V_FMA_F32", "V_FMAC_F32", "V_RCP_F32", "V_RSQ_F32", "V_SQRT_F32", "V_MIN_F32", "V_MAX_F32"];

impl Tx {
    fn h23_reads(&self, i: &Instr) -> Option<Vec<u32>> {
        let ops: Vec<Operand> = match i.format {
            Format::Vop1 | Format::Vop2 | Format::Vopc if matches!(i.bits(8, 0), 233 | 234 | 249 | 250) => return None,
            Format::Vop1 => vec![i.src(8, 0)],
            Format::Vop2 | Format::Vopc => vec![i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as _)],
            Format::Vop3a => vec![i.src(40, 32), i.src(49, 41), i.src(58, 50)],
            _ => return None,
        };
        Some(ops.into_iter().filter_map(|o| if let Operand::Vgpr(n) = o { Some(n as u32) } else { None }).collect())
    }

    fn h23_here(&self) -> bool {
        self.h23.on && (self.stage == Stage::Compute || self.h41_h23()) && self.masked && !self.ex_uniform && !self.ex_poison && self.ex_id.is_some() && !self.wrapping && self.rename.is_empty() && (self.loops.is_empty() || self.h45_loop_ok()) && !self.divergent_here()
    }

    fn h23_names(&self, regs: &[u32]) -> Option<Vec<(u32, String)>> {
        let f = self.exec_facts();
        let mut map = Vec::new();
        for &r in regs {
            if self.uniform.get(r as usize).copied().unwrap_or(false) || map.iter().any(|(m, _)| *m == r) {
                continue;
            }
            let (_, k, e) = *self.h23.cur.iter().find(|(c, _, _)| *c == r)?;
            if !(self.ex_id == Some(e) || f.lies_within(e) || self.ex_within(e)) {
                return None;
            }
            map.push((r, format!("hu{k}")));
        }
        Some(map)
    }

    pub(super) fn h23_write(&mut self, i: &Instr) {
        if !self.h23.on {
            return;
        }
        if (!self.loops.is_empty() && !self.h45_loop_ok()) || self.divergent_here() {
            self.h23.cur.clear();
            return;
        }
        let scalar = matches!(i.format, Format::Sop1 | Format::Sop2 | Format::Sopk | Format::Sopc | Format::Sopp | Format::Smem | Format::Exp | Format::Vopc) || (matches!(i.format, Format::Vop3a | Format::Vop3b) && i.op < 256);
        let alu = matches!(i.format, Format::Vop1 | Format::Vop2 | Format::Vop3a | Format::Vop3b | Format::Vop3p) && !i.name.contains("64") && !i.name.contains("SWAP") && !i.name.contains("MOVREL") && !i.name.contains("QSAD");
        if !scalar && !alu {
            self.h23.cur.clear();
            return;
        }
        let dests = self.vgpr_dests(i);
        let new = if self.h23_here() && self.discarding == 0 && (PLAIN.contains(&i.name) || self.h41_h23() && i.name.starts_with("V_CVT_F32_UBYTE") || self.h45_plain(i) || self.h54_cndmask(i)) && dests.len() == 1 && self.lane_op(i) { self.h23_copy(i, dests[0]) } else { None };
        self.h23.cur.retain(|(r, _, _)| !dests.contains(r));
        self.h23.cur.extend(new);
    }

    fn h23_copy(&mut self, i: &Instr, d: u32) -> Option<(u32, u32, u32)> {
        let e = self.ex_id?;
        let mut reads = self.h23_reads(i)?;
        if i.name == "V_FMAC_F32" {
            reads.push(d);
        }
        let mut map = self.h23_names(&reads)?;
        let name = format!("hu{}", self.h23.made);
        let mark = self.body.len();
        if reads.contains(&d) {
            let old = match map.iter().position(|(r, _)| *r == d) {
                Some(p) => map.remove(p).1,
                None => self.vgpr(d),
            };
            self.line(format!("{name} = {old};"));
        }
        map.push((d, name));
        self.rename = map;
        let r = self.step(i);
        self.rename.clear();
        if r.is_err() {
            self.body.truncate(mark);
            return None;
        }
        self.h23.made += 1;
        Some((d, self.h23.made - 1, e))
    }

    pub(super) fn h23_compare(&mut self, i: &Instr) -> bool {
        let cmp = (i.format == Format::Vopc || (i.format == Format::Vop3a && i.op < 256)) && i.name.starts_with("V_CMP_") && (i.name.ends_with("_F32") || i.name.ends_with("_I32") || i.name.ends_with("_U32"));
        if !(cmp && self.h23_here()) {
            return false;
        }
        match self.h23_reads(i).and_then(|r| self.h23_names(&r)) {
            Some(map) if !map.is_empty() => {
                self.rename = map;
                self.h23.cmp = true;
                true
            }
            _ => false,
        }
    }

    pub(super) fn h23_compare_end(&mut self) {
        if self.h23.cmp {
            self.h23.cmp = false;
            self.rename.clear();
        }
    }

    pub(super) fn h23_join(&mut self, paths: &[Vec<(u32, u32, u32)>]) {
        self.h23.cur = paths.first().cloned().unwrap_or_default();
        self.h23.cur.retain(|c| paths[1..].iter().all(|p| p.contains(c)));
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::translate_compute_wave;

    const RSRC2: u32 = 8 << 1 | 1 << 7 | 1 << 11;

    fn run(words: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        let t = translate_compute_wave(&ins, RSRC2, [128, 1, 1], false, false).map_err(|e| e.0)?;
        Ok(t.hlsl(0))
    }

    #[test]
    fn test_of_scalars_in_a_vgpr_under_a_masked_exec() {
        let w = [
            0x7c220080,
            0xbf880006,
            0xd5040002, 0x00000805,
            0x7c020480,
            0xbf860002,
            0x7e065500,
            0x101c070e,
            0xbefe03c1,
            0xbf810000,
        ];
        let h = run(&w).unwrap();
        assert!(h.contains("hu0 = ") && !h.contains("WaveSize"), "{h}");
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if dxc.exists() {
            let file = std::env::temp_dir().join("bb_h23_uniform_copy.hlsl");
            std::fs::write(&file, &h).unwrap();
            let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
            assert!(out.status.success(), "{}\n{h}", String::from_utf8_lossy(&out.stderr));
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(file.with_extension("dxil"));
        }
        let per_lane = [0x7c220080, 0xbf880005, 0x08040005, 0x7c020480, 0xbf860002, 0x7e065500, 0x101c070e, 0xbefe03c1, 0xbf810000];
        let e = run(&per_lane).unwrap_err();
        assert!(e.contains("runs in lanes outside"), "{e}");
    }
}
