use super::{
    At, Error, Instr, MaskFacts, Operand, S, Stage, Tx, branch_target, h4, h59, is_branch,
};
use std::collections::HashSet;

type Bits = [u8; 128];
const ZERO: u8 = 1;
const ONE: u8 = 2;
const ANY: u8 = 3;
const EXEC: usize = 126;
const LIMIT: usize = 8192;

fn src(b: &Bits, x: Operand) -> u8 {
    match x {
        Operand::Int(0) => ZERO,
        Operand::Int(-1) => ONE,
        Operand::Sgpr(n) => b[n as usize],
        Operand::VccLo => b[106],
        Operand::ExecLo => b[EXEC],
        _ => ANY,
    }
}

fn writes(i: &Instr) -> Option<(usize, usize)> {
    match i.name {
        "S_AND_SAVEEXEC_B32" | "S_OR_SAVEEXEC_B32" => Some((0, 0)),
        _ => match h4::sgpr_writes(i) {
            h4::Wr::None => Some((0, 0)),
            h4::Wr::Range(a, b) if b < 128 => Some((a as usize, b as usize + 1)),
            _ => None,
        },
    }
}

fn touches(i: &Instr, r: usize) -> bool {
    if matches!(i.name, "S_AND_SAVEEXEC_B32" | "S_OR_SAVEEXEC_B32") {
        return i.bits(22, 16) as usize == r || r == EXEC;
    }
    writes(i).is_none_or(|(a, b)| (a..b).contains(&r))
}

fn flow(code: &[Instr], index: &At, k: usize) -> Option<[Option<usize>; 2]> {
    let n = code[k].name;
    Some(if n == "S_ENDPGM" {
        [None, None]
    } else if is_branch(n) {
        [
            if n == "S_BRANCH" { None } else { Some(k + 1) },
            Some(branch_target(index, &code[k])?),
        ]
    } else {
        [Some(k + 1), None]
    })
}

fn good_seed(code: &[Instr], pred: &[Vec<usize>], k: usize, r: usize) -> bool {
    let mut work = vec![k];
    let mut seen = HashSet::new();
    while let Some(j) = work.pop() {
        if !seen.insert(j) {
            continue;
        }
        if j == 0 || pred[j].is_empty() || seen.len() > LIMIT {
            return false;
        }
        for &p in &pred[j] {
            let i = &code[p];
            if i.name == "S_WQM_B32"
                && i.bits(22, 16) as usize == EXEC
                && i.src(7, 0) == Operand::Sgpr(r as u8)
            {
                continue;
            }
            if touches(i, r) || touches(i, EXEC) {
                return false;
            }
            work.push(p);
        }
    }
    true
}

fn good_paths(
    code: &[Instr],
    index: &At,
    pred: &[Vec<usize>],
    seed: usize,
    k: usize,
    s: usize,
    d: usize,
) -> bool {
    let mut between = HashSet::new();
    let mut todo = vec![k];
    while let Some(j) = todo.pop() {
        if j == seed {
            continue;
        }
        if !between.insert(j) {
            continue;
        }
        if j == 0 || pred[j].is_empty() || between.len() > LIMIT {
            return false;
        }
        todo.extend(pred[j].iter().copied());
    }
    let mut b = [ANY; 128];
    b[EXEC] = ONE;
    b[s] = ONE;
    let mut todo = vec![(seed + 1, b, false)];
    let mut seen = HashSet::new();
    let mut reaches = false;
    while let Some((j, mut b, mut bit_pattern)) = todo.pop() {
        if !between.contains(&j) || !seen.insert((j, b, bit_pattern)) {
            continue;
        }
        if seen.len() > LIMIT {
            return false;
        }
        if j == k {
            reaches = true;
            if !bit_pattern && b[EXEC] != ONE {
                return false;
            }
            continue;
        }
        let i = &code[j];
        let n = i.name;
        if touches(i, s) {
            return false;
        }
        let Some((lo, hi)) = writes(i) else {
            return false;
        };
        let r = i.bits(22, 16) as usize;
        let x = src(&b, i.src(7, 0));
        let y = src(&b, i.src(15, 8));
        let e = b[EXEC];
        b[lo..hi].fill(ANY);
        let and = |a, c| {
            if a == ZERO || c == ZERO {
                ZERO
            } else if a == ONE && c == ONE {
                ONE
            } else {
                ANY
            }
        };
        let or = |a, c| {
            if a == ONE || c == ONE {
                ONE
            } else if a == ZERO && c == ZERO {
                ZERO
            } else {
                ANY
            }
        };
        let not = |a| (a & 1) << 1 | a >> 1;
        if (lo..hi).contains(&d) || (r == d && n.contains("SAVEEXEC")) {
            bit_pattern = n == "S_MOV_B32" && matches!(i.src(7, 0), Operand::Int(0 | -1));
        }
        if n == "S_AND_SAVEEXEC_B32" || n == "S_OR_SAVEEXEC_B32" {
            if r >= 106 {
                return false;
            }
            b[r] = e;
            b[EXEC] = if n == "S_AND_SAVEEXEC_B32" {
                and(e, x)
            } else {
                or(e, x)
            };
        } else if (lo..hi).contains(&r) {
            b[r] = match n {
                "S_MOV_B32" => x,
                "S_WQM_B32" if x == ONE => ONE,
                "S_AND_B32" => and(x, y),
                "S_OR_B32" => or(x, y),
                "S_NOT_B32" => not(x),
                "S_ANDN2_B32" => and(x, not(y)),
                _ => ANY,
            };
        }
        let Some(es) = flow(code, index, j) else {
            return false;
        };
        for (c, to) in es.into_iter().enumerate() {
            if let Some(to) = to {
                let mut z = b;
                if (n == "S_CBRANCH_EXECZ" && c == 1) || (n == "S_CBRANCH_EXECNZ" && c == 0) {
                    if z[EXEC] == ONE {
                        continue;
                    }
                    z[EXEC] = ZERO;
                }
                todo.push((to, z, bit_pattern));
            }
        }
    }
    reaches
}

fn dead(code: &[Instr], index: &At, at: usize, r: u32) -> bool {
    use crate::decode::Format;
    let mut seen = HashSet::new();
    let mut todo = vec![(at, false)];
    while let Some((k, mut scalar_load_pending)) = todo.pop() {
        if k >= code.len() || !seen.insert((k, scalar_load_pending)) {
            continue;
        }
        if seen.len() > LIMIT {
            return false;
        }
        let i = &code[k];
        if i.format == Format::Smem
            && !i.name.starts_with("S_LOAD_DWORD")
            && !i.name.starts_with("S_BUFFER_LOAD_DWORD")
        {
            return false;
        }
        if h59::reads(i, true).contains(&r) {
            return false;
        }
        if i.name == "S_MOV_B32" && i.bits(22, 16) == r {
            continue;
        }
        if i.format == Format::Smem && touches(i, r as usize) {
            scalar_load_pending = true;
        }
        if scalar_load_pending && i.name == "S_WAITCNT" && i.bits(13, 8) == 0 {
            continue;
        }
        let Some(es) = flow(code, index, k) else {
            return false;
        };
        todo.extend(es.into_iter().flatten().map(|j| (j, scalar_load_pending)));
    }
    true
}

pub(super) fn prove(code: &[Instr], index: &At, k: usize) -> Option<u32> {
    if code.len() > LIMIT {
        return None;
    }
    let [a, b, c, n, u] = code.get(k..k + 5)? else {
        return None;
    };
    if a.name != "S_ANDN2_B32"
        || b.name != "S_AND_B32"
        || c.name != "S_OR_B32"
        || n.name != "S_NOT_B32"
        || u.name != "S_ANDN2_B32"
    {
        return None;
    }
    let d = a.bits(22, 16) as u8;
    let t = b.bits(22, 16) as u8;
    let s = u.bits(22, 16) as u8;
    let (do_, to, so) = (Operand::Sgpr(d), Operand::Sgpr(t), Operand::Sgpr(s));
    if [d, t, s].into_iter().any(|r| r >= 106)
        || d == t
        || d == s
        || t == s
        || a.src(7, 0) != do_
        || a.src(15, 8) != Operand::ExecLo
        || !matches!(
            (b.src(7, 0), b.src(15, 8)),
            (Operand::ExecLo, Operand::VccLo) | (Operand::VccLo, Operand::ExecLo)
        )
        || c.bits(22, 16) != d as u32
        || !matches!((c.src(7,0),c.src(15,8)),(x,y) if (x==do_ && y==to) || (x==to && y==do_))
        || n.bits(22, 16) != d as u32
        || n.src(7, 0) != do_
        || u.src(7, 0) != so
        || u.src(15, 8) != do_
    {
        return None;
    }
    let mut pred = vec![vec![]; code.len() + 1];
    for p in 0..code.len() {
        for j in flow(code, index, p)?.into_iter().flatten() {
            pred.get_mut(j)?.push(p);
        }
    }
    if [k + 1, k + 2, k + 4]
        .into_iter()
        .any(|j| pred[j] != [j - 1])
        || !dead(code, index, k + 5, d as u32)
    {
        return None;
    }
    for seed in (0..k).rev().filter(|&j| touches(&code[j], s as usize)) {
        let i = &code[seed];
        if i.name != "S_MOV_B32" || i.bits(22, 16) != s as u32 {
            continue;
        }
        let Operand::Sgpr(origin) = i.src(7, 0) else {
            continue;
        };
        if good_seed(code, &pred, seed, origin as usize)
            && good_paths(code, index, &pred, seed, k, s as usize, d as usize)
        {
            return Some(d as u32);
        }
    }
    None
}

impl Tx {
    pub(super) fn project_mask_outside_exec(&mut self, i: &Instr) -> Result<bool, Error> {
        let d = i.bits(22, 16);
        if self.stage != Stage::Pixel
            || !self.wave32
            || self.ex_poison
            || i.name != "S_ANDN2_B32"
            || i.src(15, 8) != Operand::ExecLo
            || !matches!(self.s.get(d as usize), Some(S::Value))
            || self.scc_live.contains(&i.at)
        {
            return Ok(false);
        }
        let Some((code, index, false)) = self.h4.program() else {
            return Ok(false);
        };
        let Some(&k) = index.get(&i.at) else {
            return Ok(false);
        };
        if prove(&code, &index, k) != Some(d) {
            return Ok(false);
        }
        let x = self.u(i.src(7, 0))?;
        let (e, _) = self.mask_expr(Operand::ExecLo)?;
        let id = self.new_mask(false);
        self.line(format!("lm{id} = ({x} == 0xffffffffu) && !{e};"));
        self.set_mask(d, id);
        Ok(true)
    }

    pub(super) fn project_mask_constant(&mut self, i: &Instr) -> bool {
        if self.stage != Stage::Pixel || !self.wave32 {
            return false;
        }
        let Operand::Int(c @ (0 | -1)) = i.src(7, 0) else {
            return false;
        };
        let d = i.bits(22, 16);
        let Some((code, index, false)) = self.h4.program() else {
            return false;
        };
        let Some(&k) = index.get(&i.at) else {
            return false;
        };
        let Some(j) = code
            .get(k + 1)
            .filter(|b| b.name == "S_BRANCH")
            .and_then(|b| branch_target(&index, b))
        else {
            return false;
        };
        if j.checked_sub(3).and_then(|p| prove(&code, &index, p)) != Some(d) {
            return false;
        }
        let id = self.new_mask(true);
        if c == 0 {
            self.mfacts[id as usize] = MaskFacts::none();
        }
        self.all_lanes[id as usize] = c != 0;
        self.line(format!("lm{id} = {};", c != 0));
        self.set_mask(d, id);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RAW: [u32; 13] = [
        0xbefe090b, 0xbe93030b, 0xbe8b3c6a, 0xbf880002, 0xbe9803c1, 0xbf820001, 0xbefe030b,
        0x8a187e18, 0x870b7e6a, 0x88180b18, 0xbe980718, 0x8a131813, 0xbf810000,
    ];

    fn probe(w: &[u32], k: usize) -> Option<u32> {
        let bytes: Vec<_> = w.iter().copied().flat_map(u32::to_le_bytes).collect();
        let code = crate::decode::decode(&bytes).unwrap();
        let mut index: At = code.iter().enumerate().map(|(k, i)| (i.at, k)).collect();
        index.insert(bytes.len(), code.len());
        prove(&code, &index, k)
    }

    #[test]
    fn projection_keeps_exact_mask_constants_and_proves_dynamic_path() {
        assert_eq!(probe(&RAW, 7), Some(24));
        let mut zero = RAW;
        zero[4] = 0xbe980380;
        assert_eq!(probe(&zero, 7), Some(24));
        let mut live = RAW;
        live[11] = 0x8a131818;
        assert_eq!(probe(&live, 7), None);
    }

    #[test]
    fn projection_refuses_raw_dynamic_bits_when_exec_zero_path_cannot_restore() {
        let mut unsafe_words = RAW;
        unsafe_words[6] = 0xbe8a030b;
        assert_eq!(probe(&unsafe_words, 7), None);

        let mut other_const = RAW;
        other_const[4] = 0xbe980381;
        assert_eq!(probe(&other_const, 7), None);
    }

    #[test]
    fn projection_refuses_non_dominating_entry() {
        let words: Vec<_> = std::iter::once(0xbf840007).chain(RAW).collect();
        assert_eq!(probe(&words, 8), None);
    }

    #[test]
    fn projection_requires_scalar_memory_completion_before_new_word_is_read() {
        let words: Vec<_> = RAW[..12]
            .iter()
            .copied()
            .chain([0xf4080606, 0xfa000080, 0xbf8cc07f, 0xbf008018, 0xbf810000])
            .collect();
        assert_eq!(probe(&words, 7), Some(24));
        let mut early = words;
        early[14] = 0xbf8cc17f;
        assert_eq!(probe(&early, 7), None);
    }

    #[test]
    fn projected_mask_matches_a_four_lane_exhaustive_oracle() {
        let mut distinguish = 0;
        for s in 0u8..16 {
            for e in 0u8..16 {
                for v in 0u8..16 {
                    for d in 0u8..16 {
                        let original = s & ((d & !e) | (e & v));
                        let projected = s & (((if d == 15 { 15 } else { 0 }) & !e) | (e & v));
                        if d == 0 || d == 15 || (s & !e) == 0 {
                            assert_eq!(original, projected, "S={s:b} E={e:b} V={v:b} D={d:b}");
                        } else if original != projected {
                            distinguish += 1;
                        }
                    }
                }
            }
        }
        assert!(distinguish > 0);
    }
}
