
use super::{branch_target, is_branch, At, Format, Instr, Operand, Stage, Tx, S};

pub(super) type Read = (usize, u32, u32);

fn sgpr(o: Operand) -> Option<u32> {
    match o {
        Operand::Sgpr(n) => Some(n as u32),
        _ => None,
    }
}

fn int(o: Operand) -> Option<i64> {
    match o {
        Operand::Int(v) => Some(v as i64),
        _ => None,
    }
}

fn sdest(i: &Instr) -> Option<u32> {
    match i.format {
        Format::Sop1 | Format::Sop2 | Format::Sopk if !i.name.starts_with("S_CMPK_") => Some(i.bits(22, 16)),
        _ => None,
    }
}

fn ds_offset(i: &Instr) -> u32 {
    i.bits(15, 8) << 8 | i.bits(7, 0)
}

impl Tx {
    pub(super) fn h25_loop(&mut self, code: &[Instr], index: &At, head: usize, latch: usize) {
        if std::env::var_os("BLACKBEBE_H25_OFF").is_some() || self.stage != Stage::Compute {
            return;
        }
        if let Some(found) = self.h25_shape(code, index, head, latch) {
            for r in found {
                if !self.h25.contains(&r) {
                    self.h25.push(r);
                }
            }
        }
    }

    fn h25_shape(&self, code: &[Instr], index: &At, head: usize, latch: usize) -> Option<Vec<Read>> {
        if code[latch].name != "S_CBRANCH_SCC0" || latch < head + 4 {
            return None;
        }
        let body = &code[head..latch];
        let odd = |n: &str| n.contains("EXEC") || n.contains("MOVREL") || n.contains("GPR_IDX") || n.contains("GETPC") || n.contains("SWAPPC");
        if body.iter().any(|i| is_branch(i.name) || i.name == "S_ENDPGM" || i.name == "S_BARRIER" || i.name.starts_with("V_CMPX") || odd(i.name) || sdest(i).is_some_and(|d| d >= 105)) {
            return None;
        }
        let cmp = &code[latch - 1];
        if cmp.name != "S_CMPK_EQ_I32" {
            return None;
        }
        let (c, n) = (cmp.bits(22, 16), cmp.bits(15, 0));
        if !(1..=2048).contains(&n) || !matches!(self.s.get(c as usize), Some(S::Const(0))) {
            return None;
        }
        let writes = |r: u32| body.iter().enumerate().filter(|(_, i)| sdest(i).is_some_and(|d| d == r || (d + 1 == r && i.name.contains("64")))).map(|(k, _)| k).collect::<Vec<_>>();
        let [add] = writes(c)[..] else { return None };
        let i = &body[add];
        let one = |x: Operand, y: Operand| sgpr(x) == Some(c) && int(y) == Some(1);
        if !(i.name == "S_ADD_U32" && (one(i.src(7, 0), i.src(15, 8)) || one(i.src(15, 8), i.src(7, 0)))) {
            return None;
        }
        let (k_a, a) = body[..add].iter().enumerate().find_map(|(k, i)| (i.name == "S_LSHL_B32" && sgpr(i.src(7, 0)) == Some(c) && int(i.src(15, 8)) == Some(2)).then(|| (k, i.bits(22, 16))))?;
        if a == c || a >= 106 || writes(a) != [k_a] {
            return None;
        }
        let mut holds: Vec<u32> = Vec::new();
        let mut read: Vec<(u32, u32)> = Vec::new();
        let (mut reads, mut wrote, mut found) = (Vec::new(), Vec::new(), Vec::new());
        for (k, i) in body.iter().enumerate() {
            let scalar = matches!(i.format, Format::Sop1 | Format::Sop2 | Format::Sopk | Format::Sopc | Format::Sopp);
            match i.name {
                _ if scalar => {}
                "V_MOV_B32" if i.format == Format::Vop1 && !matches!(i.bits(8, 0), 233 | 234 | 249 | 250) => {
                    let d = i.bits(24, 17);
                    holds.retain(|v| *v != d);
                    read.retain(|(v, _)| *v != d);
                    if k > k_a && sgpr(i.src(8, 0)) == Some(a) {
                        holds.push(d);
                    }
                }
                "DS_READ_B32" if i.bits(17, 16) == 0 => {
                    let (addr, d) = (i.bits(39, 32), i.bits(63, 56));
                    let at_a = holds.contains(&addr);
                    holds.retain(|v| *v != d);
                    read.retain(|(v, _)| *v != d);
                    if at_a {
                        read.push((d, ds_offset(i)));
                        reads.push(ds_offset(i));
                    }
                }
                "DS_WRITE_B32" if i.bits(17, 16) == 0 => {
                    if !holds.contains(&i.bits(39, 32)) {
                        return None;
                    }
                    wrote.push(ds_offset(i));
                }
                "V_READFIRSTLANE_B32" if i.format == Format::Vop1 => {
                    if matches!(i.bits(24, 17), d if d == c || d == a || d >= 106) {
                        return None;
                    }
                    if let Operand::Vgpr(v) = i.src(8, 0) {
                        if let Some((_, r)) = read.iter().find(|(b, _)| *b == v as u32) {
                            found.push((i.at, a, *r));
                        }
                    }
                }
                _ => return None,
            }
        }
        if found.is_empty() {
            return None;
        }
        let span = 4 * n;
        if reads.iter().any(|r| r + span > self.lds_bytes) || reads.iter().any(|r| wrote.iter().any(|w| r.abs_diff(*w) < span)) {
            return None;
        }
        let lo = (0..head).rev().find(|&k| code[k].name == "S_BARRIER").map_or(0, |k| k + 1);
        let hi = (latch..code.len()).find(|&k| code[k].name == "S_BARRIER").unwrap_or(code.len());
        let inside = |k: usize| (lo..hi).contains(&k);
        for (k, i) in code.iter().enumerate() {
            if i.format == Format::Ds && inside(k) && !(head..latch).contains(&k) && !(i.name.starts_with("DS_READ") || i.name == "DS_NOP") {
                return None;
            }
            if is_branch(i.name) {
                let t = branch_target(index, i)?;
                if inside(k) != inside(t) {
                    return None;
                }
            }
        }
        Some(found)
    }

    pub(super) fn h25_first_lane(&mut self, i: &Instr, d: u32) -> Result<bool, super::Error> {
        let Some(&(_, a, r)) = self.h25.iter().find(|(at, _, _)| *at == i.at) else { return Ok(false) };
        let on = !self.masked || self.ex_id.is_some_and(|e| self.nonempty.iter().any(|g| self.mask_within(*g, e)));
        if !on || self.ex_poison || self.divergent_here() || !matches!(self.s.get(a as usize), Some(S::Value | S::Const(_))) {
            return Ok(false);
        }
        let x = self.u(Operand::Sgpr(a as _))?;
        self.line(format!("s{d} = bb_lds_ld({x} + {r}u);"));
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::translate_compute_wave;

    fn run(write: [u32; 2], threads: u32) -> Result<String, String> {
        let words = [
            0x340e0082,
            0x7d040080,
            0xd8340000, 0x00000007,
            0xbf8a0000,
            0xbefe046a,
            0xbf880012,
            0xbe8a0480,
            0xbf800000, 0xbf800000, 0xbf800000, 0xbf800000,
            0x8f0c820a,
            0x7e00020c,
            0xd8d80000, 0x01000000,
            0x7e04020b,
            write[0], write[1],
            0x800a810a,
            0xbf8cc17f,
            0x7e1a0501,
            0x800b0b0d,
            0xb18a0100,
            0xbf84fff3,
            0xbefe04c1,
            0xbf8a0000,
            0xbf810000,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        translate_compute_wave(&ins, 0x8018c, [threads, 1, 1], false, false).map(|t| t.hlsl(0)).map_err(|e| e.0)
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h25_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    const REFUSAL: &str = "V_READFIRSTLANE_B32 of a value that differs between lanes in wave64 code inside a branch or loop of a group of 256 threads";

    #[test]
    fn first_lane_of_a_word_read_at_a_scalar_address() {
        let h = run([0xd8340400, 0x00000200], 256).unwrap();
        assert!(h.contains("s13 = bb_lds_ld(s12 + 0u);"), "{h}");
        assert!(!h.contains("[WaveSize(32)]") && !h.contains("bb_x2(") && !h.contains("WaveReadLaneAt("), "{h}");
        compiles("prefix", &h);
    }

    #[test]
    fn a_write_that_may_reach_the_words_read_is_refused() {
        for write in [[0xd8340000, 0x00000200], [0xd8340200, 0x00000200], [0xd83403fc, 0x00000200]] {
            let e = run(write, 256).unwrap_err();
            assert!(e.contains(REFUSAL), "{write:x?}: {e}");
        }
        assert!(run([0xd8340400, 0x00000200], 256).is_ok());
    }

    #[test]
    fn a_write_at_another_address_is_refused() {
        let e = run([0xd8340400, 0x00000207], 256).unwrap_err();
        assert!(e.contains(REFUSAL), "{e}");
    }
}
