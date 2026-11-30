
use super::h58::{self, Region, Shape, Tlas};
use crate::decode::{Format, Instr, Operand};
use std::collections::{BTreeSet, HashSet};

pub const V: u32 = 256;
pub const SCC: u32 = 999;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flags {
    Const(u32),
    Reg(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mask {
    Const(u32),
    Shifted(Operand),
    Low8(Operand),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Walk {
    pub region: Region,
    pub emit_at: usize,
    pub exit: usize,
    pub skip: BTreeSet<usize>,
    pub tlas: Tlas,
    pub origin: [Operand; 3],
    pub dir: [Operand; 3],
    pub tmin: Operand,
    pub tmax: Operand,
    pub mask: Mask,
    pub flags: Flags,
    pub t_reg: u32,
    pub status_regs: Vec<u32>,
    pub getters: Vec<(usize, u32, &'static str)>,
    pub after_skip: BTreeSet<usize>,
}

fn op_reg(o: Operand) -> Option<u32> {
    match o {
        Operand::Sgpr(n) => Some(n as u32),
        Operand::VccLo => Some(106),
        Operand::VccHi => Some(107),
        Operand::M0 => Some(124),
        Operand::ExecLo => Some(126),
        Operand::ExecHi => Some(127),
        Operand::Vgpr(n) => Some(V + n as u32),
        Operand::Scc => Some(SCC),
        _ => None,
    }
}

fn wide(n: &str) -> bool {
    n.contains("64")
}

pub fn reads(i: &Instr, wave32: bool) -> Vec<u32> {
    let mut r = Vec::new();
    let mut add = |o: Operand, two: bool, r: &mut Vec<u32>| {
        if let Some(x) = op_reg(o) {
            r.push(x);
            if two && x != SCC {
                r.push(x + 1);
            }
        }
    };
    let n = i.name;
    let w = wide(n);
    let sreg = |c: u32| -> Option<u32> { (c <= 107 || c == 124 || c == 126 || c == 127).then_some(c) };
    let exec = |r: &mut Vec<u32>| {
        r.push(126);
        if !wave32 {
            r.push(127);
        }
    };
    match i.format {
        Format::Sop2 | Format::Sopc => {
            add(i.src(7, 0), w, &mut r);
            add(i.src(15, 8), w && !n.contains("LSHL") && !n.contains("LSHR") && !n.contains("ASHR") && !n.contains("BFE"), &mut r);
            if n.contains("CSELECT") || n.contains("ADDC") || n.contains("SUBB") {
                r.push(SCC);
            }
        }
        Format::Sop1 => {
            add(i.src(7, 0), w, &mut r);
            if n.contains("SAVEEXEC") || n.contains("WREXEC") {
                r.extend([126, 127]);
            }
            if n.contains("CMOV") {
                r.push(SCC);
                r.extend(sreg(i.bits(22, 16)));
            }
            if n.contains("MOVREL") || n.contains("SETPC") || n.contains("SWAPPC") {
                r.extend(0..128);
            }
        }
        Format::Sopk => {
            let d = i.bits(22, 16);
            if n.starts_with("S_CMPK") || n.starts_with("S_ADDK") || n.starts_with("S_MULK") || n.contains("CMOVK") {
                r.extend(sreg(d));
            }
            if n.contains("CMOVK") {
                r.push(SCC);
            }
            if n.contains("SETREG") || n.contains("GETREG") {
                r.extend(sreg(d));
            }
        }
        Format::Sopp => {
            if n.contains("SCC") {
                r.push(SCC);
            }
            if n.contains("VCC") {
                r.extend([106, 107]);
            }
            if n.contains("EXEC") {
                r.extend([126, 127]);
            }
        }
        Format::Smem => {
            let b = i.bits(5, 0) * 2;
            r.extend([b, b + 1]);
            if n.contains("BUFFER") {
                r.extend([b + 2, b + 3]);
            }
            r.extend(sreg(i.bits(63, 57)));
        }
        Format::Vop1 | Format::Vop2 | Format::Vopc => {
            let s0 = i.bits(8, 0);
            if matches!(s0, 233 | 234 | 249 | 250) {
                let x = i.words.get(1).copied().unwrap_or(0) & 0xff;
                r.extend([V + x, x.min(105)]);
            } else {
                add(i.src(8, 0), w, &mut r);
            }
            if i.format != Format::Vop1 {
                let v1 = V + i.bits(16, 9);
                r.push(v1);
                if w {
                    r.push(v1 + 1);
                }
            }
            if n.contains("CNDMASK") || n.contains("_CI_") || n.contains("CO_CI") || n.contains("SUBB") || n.contains("ADDC") {
                r.push(106);
                if !wave32 {
                    r.push(107);
                }
            }
            if n.contains("MADAK") || n.contains("MADMK") || n.contains("FMAAK") || n.contains("FMAMK") || n.contains("FMAC") || n.contains("MAC_") || n.contains("_DOT2C") {
                r.push(V + i.bits(24, 17));
            }
            if n == "V_SWAP_B32" && i.format == Format::Vop1 {
                r.push(V + i.bits(24, 17));
            } else if n.contains("MOVREL") || n.contains("SWAP") {
                r.extend(V..V + 256);
            }
            if n.contains("WRITELANE") || n.contains("READLANE") {
                r.push(124);
            }
            exec(&mut r);
        }
        Format::Vop3a | Format::Vop3b | Format::Vop3p => {
            add(i.src(40, 32), w, &mut r);
            add(i.src(49, 41), w, &mut r);
            add(i.src(58, 50), w || (!wave32 && (n.contains("CNDMASK") || n.contains("CO_CI") || n.contains("ADDC") || n.contains("SUBB"))), &mut r);
            if n.contains("FMAC") || n.contains("MAC_") || n.contains("WRITELANE") {
                r.push(V + i.bits(7, 0));
            }
            if n.contains("MOVREL") || n.contains("SWAP") {
                r.extend(V..V + 256);
            }
            exec(&mut r);
        }
        Format::Ds => {
            let w = if n.contains("B128") { 4 } else if n.contains("B96") { 3 } else if n.contains("64") { 2 } else { 1 };
            r.push(V + i.bits(39, 32));
            let d0 = V + i.bits(47, 40);
            r.extend(d0..d0 + w);
            if n.contains("2") || n.contains("CMPST") || n.contains("MSKOR") || n.contains("CMPSWAP") {
                let d1 = V + i.bits(55, 48);
                r.extend(d1..d1 + w);
            }
            r.push(124);
            exec(&mut r);
        }
        Format::Mubuf | Format::Mtbuf => {
            let a = V + i.bits(39, 32);
            r.extend([a, a + 1]);
            let d = V + i.bits(47, 40);
            r.extend(d..d + 4);
            let s = i.bits(52, 48) * 4;
            r.extend(s..s + 4);
            r.extend(sreg(i.bits(63, 56)));
            exec(&mut r);
        }
        Format::Mimg => {
            r.extend(super::h45::mimg_addr(i).into_iter().map(|x| V + x));
            let d = V + i.bits(47, 40);
            r.extend(d..d + 4);
            let s = i.bits(52, 48) * 4;
            r.extend(s..s + 8);
            let t = i.bits(57, 53) * 4;
            r.extend(t..t + 4);
            exec(&mut r);
        }
        Format::Flat | Format::Global | Format::Scratch => {
            let a = V + i.bits(39, 32);
            r.extend([a, a + 1]);
            let d = V + i.bits(47, 40);
            r.extend(d..d + 4);
            let s = i.bits(54, 48);
            if s < 106 {
                r.extend([s, s + 1]);
            }
            exec(&mut r);
        }
        Format::Exp => {
            for (hi, lo) in [(39, 32), (47, 40), (55, 48), (63, 56)] {
                r.push(V + i.bits(hi, lo));
            }
            exec(&mut r);
        }
        Format::Vintrp => {
            r.push(V + i.bits(7, 0));
            r.push(124);
            exec(&mut r);
        }
    }
    r
}

thread_local! {
    static W32: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn writes(i: &Instr) -> Option<Vec<u32>> {
    use super::h4::{sgpr_writes, vgpr_writes, Wr};
    let mut r = Vec::new();
    if i.format == Format::Sop1 && (i.name.contains("SAVEEXEC") || i.name.contains("WREXEC")) {
        let d = i.bits(22, 16);
        r.extend([d, 126, 127, SCC]);
        if i.name.contains("_B64") {
            r.push(d + 1);
        }
        return Some(r);
    }
    if i.format == Format::Vop1 && i.name == "V_SWAP_B32" && i.bits(8, 0) >= 256 && !matches!(i.bits(8, 0), 233 | 234 | 249 | 250) {
        return Some(vec![V + i.bits(24, 17), V + i.bits(8, 0) - 256]);
    }
    if i.format == Format::Vop3a && i.op < 256 && !i.name.starts_with("V_CMPX") {
        let d = i.bits(7, 0);
        r.push(d);
        if !W32.with(|w| w.get()) {
            r.push(d + 1);
        }
        return Some(r);
    }
    if i.format == Format::Vopc && !i.name.starts_with("V_CMPX") {
        r.push(106);
        if !W32.with(|w| w.get()) {
            r.push(107);
        }
        return Some(r);
    }
    if i.format == Format::Vop3a && i.op < 256 && i.name.starts_with("V_CMPX") {
        let d = i.bits(7, 0);
        r.extend([d, d + 1, 126, 127]);
        return Some(r);
    }
    match sgpr_writes(i) {
        Wr::None => {}
        Wr::Range(a, b) => r.extend(a..=b),
        Wr::All => return None,
    }
    let n = i.name;
    let valu = matches!(i.format, Format::Vop1 | Format::Vop2) || (matches!(i.format, Format::Vop3a | Format::Vop3b) && i.op >= 256);
    let count = |s: &str| match n.trim_start_matches(s) {
        "" => Some(1),
        "X2" => Some(2),
        "X3" => Some(3),
        "X4" => Some(4),
        _ => None,
    };
    if valu && !n.contains("SWAP") && !n.contains("MOVREL") && !n.contains("QSAD") && !n.contains("WRITELANE") && !n.contains("READLANE") && !n.contains("READFIRSTLANE") {
        let d = vdst(i).unwrap();
        r.push(V + d);
        if n.contains("64") {
            r.push(V + d + 1);
        }
    } else if let (Format::Global, true, Some(c)) = (i.format, n.starts_with("GLOBAL_LOAD_DWORD"), count("GLOBAL_LOAD_DWORD")) {
        let d = i.bits(63, 56);
        r.extend(V + d..V + d + c);
    } else if i.format == Format::Ds && n.starts_with("DS_WRITE") && !n.contains("RTN") {
    } else if i.format == Format::Ds && (n.contains("RTN") || n.starts_with("DS_READ")) && !n.contains("ADDTID") {
        let w = if n.contains("B128") { 4 } else if n.contains("B96") { 3 } else if n.contains("64") { 2 } else { 1 };
        let w = if n.contains("READ2") { 2 * w } else { w };
        let d = i.bits(63, 56);
        r.extend(V + d..V + d + w);
    } else if i.format == Format::Mimg && n.starts_with("IMAGE_BVH") {
        let d = i.bits(47, 40);
        r.extend(V + d..V + d + 4);
    } else {
        match vgpr_writes(i) {
            Wr::None => {}
            Wr::Range(a, b) => r.extend(V + a..=V + b),
            Wr::All => return None,
        }
    }
    if matches!(i.format, Format::Sop1 | Format::Sop2 | Format::Sopc | Format::Sopk) {
        r.push(SCC);
    }
    if i.name.starts_with("V_SWAP") || i.name.contains("MOVREL") || i.name.contains("SETPC") || i.name.contains("SWAPPC") {
        return None;
    }
    Some(r)
}

fn kills(i: &Instr, wave32: bool) -> Vec<u32> {
    let n = i.name;
    match i.format {
        Format::Sop1 | Format::Sop2 | Format::Sopk if !n.contains("SAVEEXEC") && !n.contains("WREXEC") && !n.contains("CMOV") && !n.starts_with("S_CMPK") && !n.contains("SETREG") && !n.contains("MOVREL") && !n.contains("PC_B64") => {
            let d = i.bits(22, 16);
            let mut r: Vec<u32> = if wide(n) && !n.contains("BFM_B64") && !n.contains("BCNT") && !n.contains("FF") { vec![d, d + 1] } else if n.contains("BFM_B64") || n == "S_LSHR_B64" || n == "S_LSHL_B64" || n == "S_ASHR_I64" { vec![d, d + 1] } else { vec![d] };
            r.retain(|x| *x <= 127);
            r
        }
        Format::Sopc => vec![SCC],
        Format::Smem if n.starts_with("S_LOAD_DWORD") || n.starts_with("S_BUFFER_LOAD_DWORD") => {
            let c = match n.trim_start_matches("S_BUFFER_LOAD_DWORD").trim_start_matches("S_LOAD_DWORD") {
                "" => 1,
                "X2" => 2,
                "X4" => 4,
                "X8" => 8,
                "X16" => 16,
                _ => 0,
            };
            let d = i.bits(12, 6);
            (d..d + c).collect()
        }
        Format::Vopc if !n.starts_with("V_CMPX") => {
            if wave32 {
                vec![106]
            } else {
                vec![106, 107]
            }
        }
        Format::Vop3a if i.op < 256 && !n.starts_with("V_CMPX") => {
            let d = i.bits(7, 0);
            if wave32 {
                vec![d]
            } else {
                vec![d, d + 1]
            }
        }
        Format::Vop3a if i.op >= 256 && matches!(n, "V_LSHRREV_B64" | "V_LSHLREV_B64" | "V_ASHRREV_I64") && i.bits(63, 59) == 0 => {
            let d = i.bits(7, 0);
            vec![V + d, V + d + 1]
        }
        Format::Vop1 | Format::Vop2 | Format::Vop3a | Format::Vop3b if !n.contains("64") && !n.contains("SWAP") && !n.contains("MOVREL") && !n.contains("QSAD") && !n.contains("READLANE") && !n.contains("WRITELANE") && !(i.format == Format::Vop3a && i.op < 256) && !matches!(i.bits(8, 0), 249) => {
            let d = if matches!(i.format, Format::Vop1 | Format::Vop2) { i.bits(24, 17) } else { i.bits(7, 0) };
            vec![V + d]
        }
        _ => Vec::new(),
    }
}

fn is_branch(n: &str) -> bool {
    n == "S_BRANCH" || n.starts_with("S_CBRANCH_")
}

fn branch_target(code: &[Instr], i: &Instr) -> Option<usize> {
    let at = i.at as i64 + 4 + ((i.bits(15, 0) as u16) as i16 as i64) * 4;
    code.binary_search_by_key(&(at as usize), |c| c.at).ok().or((at as usize == code.last().map_or(0, |l| l.at + 4 * l.words.len())).then_some(code.len()))
}

fn live_after(code: &[Instr], exit: usize, start: usize, wave32: bool) -> (Vec<(u32, usize)>, HashSet<u32>) {
    let targets: HashSet<usize> = code.iter().filter(|c| is_branch(c.name)).filter_map(|c| branch_target(code, c)).collect();
    let mut killed: HashSet<u32> = HashSet::new();
    let mut vkilled: HashSet<u32> = HashSet::new();
    let mut first = Vec::new();
    let mut k = exit;
    while k < code.len() {
        if k > exit && targets.contains(&k) {
            break;
        }
        let i = &code[k];
        if i.name == "S_ENDPGM" || i.name == "S_CODE_END" {
            return (first, HashSet::new());
        }
        for r in reads(i, wave32) {
            if !killed.contains(&r) && !(r >= V && r < SCC && vkilled.contains(&r)) {
                first.push((r, k));
            }
        }
        if is_branch(i.name) {
            k += 1;
            break;
        }
        let ks = kills(i, wave32);
        for r in ks {
            if (V..SCC).contains(&r) {
                vkilled.insert(r);
            } else {
                killed.insert(r);
            }
        }
        if writes(i).is_none_or(|w| w.contains(&126) || w.contains(&127)) {
            vkilled.clear();
        }
        k += 1;
    }
    let mut later = HashSet::new();
    let mut from = k;
    for (j, c) in code.iter().enumerate().skip(exit) {
        if is_branch(c.name) {
            if let Some(t) = branch_target(code, c) {
                if t < from {
                    from = t;
                }
            }
        }
        let _ = j;
    }
    let _ = start;
    for c in &code[from.min(code.len())..] {
        later.extend(reads(c, wave32));
    }
    (first, later)
}

fn vdst(i: &Instr) -> Option<u32> {
    match i.format {
        Format::Vop1 | Format::Vop2 => Some(i.bits(24, 17)),
        Format::Vop3a | Format::Vop3b if i.op >= 256 => Some(i.bits(7, 0)),
        _ => None,
    }
}

fn cndmask(i: &Instr) -> Option<(u32, Operand, Operand, Operand)> {
    if i.name != "V_CNDMASK_B32" {
        return None;
    }
    match i.format {
        Format::Vop2 if !matches!(i.bits(8, 0), 233 | 234 | 249 | 250) => Some((i.bits(24, 17), i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as u8), Operand::VccLo)),
        Format::Vop3a if i.bits(10, 8) == 0 && i.bits(63, 61) == 0 => Some((i.bits(7, 0), i.src(40, 32), i.src(49, 41), i.src(58, 50))),
        _ => None,
    }
}

fn compare(i: &Instr) -> Option<(&'static str, u32, Operand, Operand)> {
    if !i.name.starts_with("V_CMP_") {
        return None;
    }
    match i.format {
        Format::Vopc if !matches!(i.bits(8, 0), 233 | 234 | 249 | 250) => Some((i.name, 106, i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as u8))),
        Format::Vop3a if i.op < 256 && i.bits(10, 8) == 0 && i.bits(63, 61) == 0 => Some((i.name, i.bits(7, 0), i.src(40, 32), i.src(49, 41))),
        _ => None,
    }
}

fn sgpr_of(o: Operand) -> Option<u32> {
    match o {
        Operand::Sgpr(n) => Some(n as u32),
        Operand::VccLo => Some(106),
        _ => None,
    }
}

fn last_writer(code: &[Instr], lo: usize, k: usize, r: u32) -> Option<usize> {
    (lo..k).rev().find(|&j| writes(&code[j]).is_none_or(|w| w.contains(&r)))
}

fn writes_in(code: &[Instr], lo: usize, hi: usize, r: u32) -> bool {
    (lo..hi).any(|j| writes(&code[j]).is_none_or(|w| w.contains(&r)))
}

fn or_leaves(code: &[Instr], lo: usize, k: usize, m: u32, depth: u32, out: &mut Vec<usize>) -> Result<(), String> {
    if depth > 6 {
        return Err("rt walk: the commit mask is a deeper OR than measured".into());
    }
    let Some(d) = last_writer(code, lo, k, m) else { return Err(format!("rt walk: the commit mask s{m} is not written in the loop")) };
    let i = &code[d];
    if compare(i).is_some_and(|c| c.1 == m) {
        out.push(d);
        return Ok(());
    }
    if (i.name == "S_OR_B32" || (i.name == "S_OR_B64" && !W32.with(|w| w.get()))) && i.bits(22, 16) == m {
        for o in [i.src(7, 0), i.src(15, 8)] {
            let Some(s) = sgpr_of(o) else { return Err(format!("+{:#x}: the commit mask ORs a non-register", i.at)) };
            or_leaves(code, lo, d, s, depth + 1, out)?;
        }
        return Ok(());
    }
    Err(format!("+{:#x}: the commit mask is made by {} (an OR of the T, TMin and face tests measured: any-hit or other decision)", i.at, i.name))
}

fn same(a: Operand, b: Operand) -> bool {
    a == b
}

pub fn plan(code: &[Instr], raw: &[u8], wave32: bool) -> Vec<Result<Walk, String>> {
    W32.with(|w| w.set(wave32));
    let regions = h58::regions(code, raw);
    let mut lo = 0;
    let mut out = Vec::new();
    for r in regions {
        let w = match r {
            Ok(g) => {
                let e = g.exit;
                let w = walk(code, g, lo, wave32);
                lo = e;
                w
            }
            Err(e) => Err(e),
        };
        out.push(w);
    }
    out
}

fn walk(code: &[Instr], g: Region, lo: usize, wave32: bool) -> Result<Walk, String> {
    if g.shape != Shape::ShortStack {
        return Err("rt walk (Hybrid): native RayQuery emission written for ShortStack walks only (H59)".into());
    }
    let (head, exit) = (g.head, g.exit);
    let at = code[g.anchors[0]].at;
    let ix = &code[g.anchors[0]];
    let emit_at = if head > 0 && code[head - 1].name == "S_BRANCH" && branch_target(code, &code[head - 1]).is_some_and(|t| t > head && t < exit) { head - 1 } else { head };
    let targets: HashSet<usize> = code.iter().filter(|c| is_branch(c.name)).filter_map(|c| branch_target(code, c)).collect();
    let mut seg = emit_at;
    while seg > lo && !is_branch(code[seg - 1].name) && !targets.contains(&seg) {
        seg -= 1;
    }
    let lp = head..exit;
    let addr = super::h45::mimg_addr(ix);
    let t_reg = addr[2];
    let init = |r: u32, upto: usize| -> Result<(usize, Operand), String> {
        let Some(d) = last_writer(code, seg, emit_at, V + r) else { return Err(format!("+{at:#x}: intersect operand v{r} is not set in the straight code before the walk")) };
        let i = &code[d];
        if r == t_reg && upto == emit_at && vdst(i) == Some(r) && (d + 1..emit_at).all(|j| writes(&code[j]).is_some_and(|w| !w.contains(&(V + r)))) && i.name != "V_MOV_B32" {
            return Ok((d, Operand::Vgpr(r as u8)));
        }
        if i.name != "V_MOV_B32" || vdst(i) != Some(r) || i.format != Format::Vop1 {
            return Err(format!("+{at:#x}: intersect operand v{r} is set by {} at +{:#x}, not a copy", i.name, i.at));
        }
        let x = i.src(8, 0);
        if let Some(xr) = op_reg(x) {
            if let Some(w) = (d + 1..upto).find(|&j| writes(&code[j]).is_none_or(|w| w.contains(&xr))) {
                return Err(format!("+{at:#x}: the source of intersect operand v{r} (+{:#x}) is written again at +{:#x} ({}) before it is read", i.at, code[w].at, code[w].name));
            }
        }
        Ok((d, x))
    };
    let (_, tmax) = init(t_reg, emit_at)?;
    let mut world = [Operand::Int(0); 6];
    for (n, w) in world.iter_mut().enumerate() {
        let r = addr[3 + n];
        let (_, x) = init(r, exit)?;
        let restores = lp.clone().filter(|&k| cndmask(&code[k]).is_some_and(|(d, a, b, _)| d == r && ((a == Operand::Vgpr(r as u8) && same(b, x)) || (b == Operand::Vgpr(r as u8) && same(a, x))))).count();
        if restores == 0 {
            return Err(format!("+{at:#x}: intersect operand v{r} is never restored to its initial value in the loop (no world-ray v_cndmask)"));
        }
        *w = x;
    }
    let tw: Vec<usize> = lp.clone().filter(|&k| writes(&code[k]).is_none_or(|w| w.contains(&(V + t_reg)))).collect();
    let [c] = tw[..] else { return Err(format!("+{at:#x}: the T register v{t_reg} is written {} times in the loop (1, the commit, measured)", tw.len())) };
    let Some((_, cand, keep, m)) = cndmask(&code[c]) else { return Err(format!("+{at:#x}: the T register is written by {} (a v_cndmask commit measured)", code[c].name)) };
    if keep != Operand::Vgpr(t_reg as u8) {
        return Err(format!("+{:#x}: the T commit keeps another register", code[c].at));
    }
    let Operand::Vgpr(cand) = cand else { return Err(format!("+{:#x}: the candidate T is not a VGPR", code[c].at)) };
    let Some(m) = sgpr_of(m) else { return Err(format!("+{:#x}: the commit mask is not an SGPR", code[c].at)) };
    let mut leaves = Vec::new();
    or_leaves(code, head, c, m, 0, &mut leaves)?;
    let (mut ge, mut tmin, mut face) = (0, None, 0);
    for &l in &leaves {
        let (name, _, a, b) = compare(&code[l]).unwrap();
        match name {
            "V_CMP_GE_F32" if a == Operand::Vgpr(cand) && b == Operand::Vgpr(t_reg as u8) => ge += 1,
            "V_CMP_GT_F32" if b == Operand::Vgpr(cand) && tmin.is_none() => tmin = Some(a),
            "V_CMP_LT_F32" if a == Operand::Vgpr(cand) && tmin.is_none() => tmin = Some(b),
            "V_CMP_GT_I32" if a == Operand::Int(0) => face += 1,
            n => return Err(format!("+{:#x}: the commit mask holds {n} (only the T, TMin and face tests measured: any-hit or other decision)", code[l].at)),
        }
    }
    let Some(tmin) = tmin else { return Err(format!("+{at:#x}: no TMin test in the commit mask")) };
    if ge != 1 || face > 1 {
        return Err(format!("+{at:#x}: {ge} T tests and {face} face tests in the commit mask (1 and at most 1 measured)"));
    }
    if let Some(r) = op_reg(tmin) {
        if writes_in(code, emit_at, exit, r) {
            return Err(format!("+{at:#x}: the TMin operand is written in the walk"));
        }
    }
    let mut committed = vec![t_reg];
    for k in c + 1..exit {
        let i = &code[k];
        if writes(i).is_none_or(|w| w.contains(&m)) {
            break;
        }
        if let Some((d, _, b, mm)) = cndmask(i) {
            if sgpr_of(mm) == Some(m) && b == Operand::Vgpr(d as u8) {
                committed.push(d);
            }
        }
    }
    let block_end = (c..exit).find(|&k| is_branch(code[k].name) || writes(&code[k]).is_none_or(|w| w.contains(&126))).unwrap_or(exit);
    let block_start = (head..c).rev().find(|&k| is_branch(code[k].name) || writes(&code[k]).is_none_or(|w| w.contains(&126))).map_or(head, |k| k + 1);
    let bitcmp: Vec<usize> = lp.clone().filter(|&k| code[k].name == "S_BITCMP1_B32" && code[k].src(15, 8) == Operand::Int(2)).collect();
    let flags = if let [b] = bitcmp[..] {
        let Some(r) = sgpr_of(code[b].src(7, 0)) else { return Err(format!("+{:#x}: the flag test reads a non-register", code[b].at)) };
        if writes_in(code, emit_at, exit, r) {
            return Err(format!("+{:#x}: the flag register s{r} is written in the walk", code[b].at));
        }
        Flags::Reg(r)
    } else if !bitcmp.is_empty() {
        return Err(format!("+{at:#x}: {} run-time ACCEPT_FIRST_HIT tests (1 measured)", bitcmp.len()));
    } else {
        let first = (block_start..block_end).any(|k| cndmask(&code[k]).is_some_and(|(_, a, b, mm)| a == Operand::Int(0) && b == Operand::Int(3) && sgpr_of(mm) == Some(m)));
        const_flags(code, head, exit, at)?;
        Flags::Const(if first { 4 } else { 0 })
    };
    let mask = instance_mask(code, head, exit, at)?;
    let (first, later) = live_after(code, exit, g.start, wave32);
    let mut getters = Vec::new();
    let mut after_skip = BTreeSet::new();
    let mut exempt: HashSet<(u32, usize)> = HashSet::new();
    for &(r, k) in &first {
        if r >= V && r < SCC && committed.contains(&(r - V)) && r != V + t_reg {
            if let Some((load, x, what, chain, reads_of)) = getter(code, exit, k, r - V, &g.tlas, &BTreeSet::new(), wave32)? {
                getters.push((load, x, what));
                after_skip.extend(chain);
                exempt.extend(reads_of);
            }
        }
    }
    let gone: HashSet<usize> = after_skip.iter().copied().chain(getters.iter().map(|g: &(usize, u32, &str)| g.0)).collect();
    let by_getter = |r: u32, k: usize| getters.iter().any(|g: &(usize, u32, &str)| r == V + g.1 && k > g.0 && (g.0 + 1..k).all(|q| !is_branch(code[q].name) && writes(&code[q]).is_some_and(|w| !w.contains(&126))));
    let first: Vec<(u32, usize)> = first.into_iter().filter(|x| !exempt.contains(x) && !gone.contains(&x.1) && !by_getter(x.0, x.1)).collect();
    let mut inputs: Vec<u32> = world.iter().chain([&tmax, &tmin]).filter_map(|o| op_reg(*o)).collect();
    if let Mask::Shifted(o) | Mask::Low8(o) = mask {
        inputs.extend(op_reg(o));
    }
    if let Flags::Reg(r) = flags {
        inputs.push(r);
    }
    let live: HashSet<u32> = first.iter().map(|x| x.0).chain(later.iter().copied()).collect();
    let mut walk_set: BTreeSet<usize> = (emit_at..exit).collect();
    for j in (seg..emit_at).rev() {
        let i = &code[j];
        let stack_init = i.name == "DS_WRITE_B32";
        let Some(w) = writes(i) else { continue };
        if w.is_empty() && !stack_init {
            continue;
        }
        if !stack_init && !matches!(i.format, Format::Sop1 | Format::Sop2 | Format::Sopk | Format::Sopc | Format::Vop1 | Format::Vop2 | Format::Vop3a | Format::Vop3b | Format::Vopc | Format::Global | Format::Smem) {
            continue;
        }
        if i.format == Format::Global && !i.name.starts_with("GLOBAL_LOAD") {
            continue;
        }
        let ok = w.iter().all(|&r| {
            if inputs.contains(&r) || (live.contains(&r) && !committed.contains(&r.wrapping_sub(V))) {
                return false;
            }
            for k in j + 1..emit_at {
                if reads(&code[k], wave32).contains(&r) && !walk_set.contains(&k) {
                    return false;
                }
                if kills(&code[k], wave32).contains(&r) && walk_set.contains(&k) == walk_set.contains(&k) && r < V {
                    break;
                }
            }
            true
        });
        if ok {
            walk_set.insert(j);
        }
    }
    let mut wrote: HashSet<u32> = HashSet::new();
    for &k in &walk_set {
        match writes(&code[k]) {
            Some(w) => wrote.extend(w),
            None => return Err(format!("+{:#x}: {} in the walk may write any register", code[k].at, code[k].name)),
        }
    }
    let mut status_regs = Vec::new();
    let mut seen: BTreeSet<u32> = BTreeSet::new();
    for &(r, k) in &first {
        if !wrote.contains(&r) || !seen.insert(r) {
            continue;
        }
        if r == V + t_reg {
            continue;
        }
        if r >= V && r < SCC && committed.contains(&(r - V)) && !later.contains(&r) {
            let uses: Vec<usize> = first.iter().filter(|x| x.0 == r).map(|x| x.1).collect();
            if uses.iter().all(|&u| status_use(&code[u], r - V)) {
                status_regs.push(r - V);
                continue;
            }
            let u = uses.iter().find(|&&u| !status_use(&code[u], r - V)).unwrap();
            return Err(format!("+{:#x}: committed register v{} is read after the walk by {} at +{:#x}: a committed getter, not written yet", at, r - V, code[*u].name, code[*u].at));
        }
        let name = if r >= V && r < SCC { format!("v{}", r - V) } else if r == SCC { "scc".into() } else if r >= 126 { "exec".into() } else { format!("s{r}") };
        return Err(format!("+{at:#x}: {name}, written by the walk, is read after it at +{:#x} ({}): not a value written here", code[k].at, code[k].name));
    }
    for &r in &later {
        if wrote.contains(&r) && r != V + t_reg {
            return Err(format!("+{at:#x}: register {r} written by the walk is read after the walk's straight-line exit"));
        }
    }
    if later.contains(&(V + t_reg)) && false {
        unreachable!();
    }
    if let Some(k) = (0..code.len()).find(|&k| code[k].format == Format::Ds && !walk_set.contains(&k) && !(head..exit).contains(&k)) {
        if !(seg..emit_at).contains(&k) || code[k].name != "DS_WRITE_B32" {
            return Err(format!("+{:#x}: {} outside the walk: the left-out stack's LDS words would differ", code[k].at, code[k].name));
        }
        return Err(format!("+{:#x}: the stack init is not left out (it would be the only LDS write)", code[k].at));
    }
    let skip = skip_of(&walk_set, emit_at);
    Ok(Walk { tlas: g.tlas, emit_at, exit, skip, origin: [world[0], world[1], world[2]], dir: [world[3], world[4], world[5]], tmin, tmax, mask, flags, t_reg, status_regs, getters, after_skip, region: g })
}

fn skip_of(walk_set: &BTreeSet<usize>, emit_at: usize) -> BTreeSet<usize> {
    walk_set.iter().copied().filter(|&k| k < emit_at).collect()
}

#[allow(clippy::type_complexity)]
fn getter(code: &[Instr], exit: usize, k1: usize, vi: u32, tlas: &Tlas, skip: &BTreeSet<usize>, wave32: bool) -> Result<Option<(usize, u32, &'static str, Vec<usize>, Vec<(u32, usize)>)>, String> {
    let Tlas::Root { sgpr: troot } = *tlas else { return Ok(None) };
    let targets: HashSet<usize> = code.iter().filter(|c| is_branch(c.name)).filter_map(|c| branch_target(code, c)).collect();
    let mut end = exit;
    while end < code.len() && !(end > exit && targets.contains(&end)) && !is_branch(code[end].name) && code[end].name != "S_ENDPGM" {
        end += 1;
    }
    let i1 = &code[k1];
    if !(i1.name == "V_LSHRREV_B32" && i1.format == Format::Vop2 && i1.src(8, 0) == Operand::Int(3) && i1.bits(16, 9) == vi) {
        return Ok(None);
    }
    let a = vdst(i1).unwrap();
    let find = |from: usize, f: &dyn Fn(&Instr) -> bool| (from..end).find(|&k| f(&code[k]));
    let Some(k2) = find(k1 + 1, &|i| i.name == "V_LSHLREV_B64" && i.format == Format::Vop3a && i.bits(7, 0) == a && i.src(40, 32) == Operand::Int(6) && i.src(49, 41) == Operand::Vgpr(a as u8)) else { return Ok(None) };
    let Some(km) = (k1 + 1..k2).rev().find(|&k| writes(&code[k]).is_none_or(|w| w.contains(&(V + a + 1)))) else { return Ok(None) };
    if !(code[km].name == "V_MOV_B32" && code[km].format == Format::Vop1 && vdst(&code[km]) == Some(a + 1) && code[km].src(8, 0) == Operand::Int(0)) {
        return Ok(None);
    }
    let Some(k3) = find(k2 + 1, &|i| i.name == "V_ADD_CO_U32" && i.format == Format::Vop3b && i.src(49, 41) == Operand::Vgpr(a as u8) && i.bits(14, 8) == 106) else { return Ok(None) };
    let Operand::Sgpr(sb) = code[k3].src(40, 32) else { return Ok(None) };
    let sb = sb as u32;
    let lo = code[k3].bits(7, 0);
    let Some(k4) = find(k3 + 1, &|i| i.name == "V_ADD_CO_CI_U32" && i.format == Format::Vop2) else { return Ok(None) };
    if !(vdst(&code[k4]) == Some(lo + 1) && code[k4].src(8, 0) == Operand::Sgpr(sb as u8 + 1) && code[k4].bits(16, 9) == a + 1) || (k3 + 1..k4).any(|k| writes(&code[k]).is_none_or(|w| w.contains(&106))) {
        return Ok(None);
    }
    let Some(k5) = find(k4 + 1, &|i| i.name == "GLOBAL_LOAD_DWORD" && i.bits(39, 32) == lo && i.bits(54, 48) == 125) else { return Ok(None) };
    let off = ((code[k5].bits(11, 0) << 20) as i32) >> 20;
    let x = code[k5].bits(63, 56);
    for (from, to, r) in [(k1, k2, V + a), (k2, k3, V + a), (k2, k4, V + a + 1), (k3, k5, V + lo), (k4, k5, V + lo + 1)] {
        if (from + 1..to).any(|k| k != km && writes(&code[k]).is_none_or(|w| w.contains(&r))) {
            return Ok(None);
        }
    }
    let Some(kc) = (exit..k3).rev().find(|&k| writes(&code[k]).is_none_or(|w| w.contains(&sb))) else { return Ok(None) };
    let oc = &code[kc];
    let c = match (oc.name, oc.src(7, 0), oc.src(15, 8)) {
        ("S_OR_B32", Operand::Sgpr(s0), Operand::Literal(c)) if s0 as u32 == sb && oc.bits(22, 16) == sb => c,
        ("S_OR_B32", Operand::Sgpr(s0), Operand::Int(c)) if c >= 0 && s0 as u32 == sb && oc.bits(22, 16) == sb => c as u32,
        _ => return Ok(None),
    };
    if writes_in(code, exit, k4, sb + 1) || writes_in(code, kc + 1, k3, sb) {
        return Ok(None);
    }
    let def = |r: u32, before: usize| last_writer(code, 0, before, r);
    let Some(m1) = def(sb, exit) else { return Ok(None) };
    if !(code[m1].name == "S_MOV_B64" && code[m1].bits(22, 16) == sb && def(sb + 1, exit) == Some(m1)) {
        return Ok(None);
    }
    let Some(sx) = sgpr_of(code[m1].src(7, 0)) else { return Ok(None) };
    let Some(m2) = def(sx, m1) else { return Ok(None) };
    if !(code[m2].name == "S_AND_B64" && code[m2].bits(22, 16) == sx && code[m2].src(7, 0) == Operand::Sgpr(sx as u8) && def(sx + 1, m1) == Some(m2)) {
        return Ok(None);
    }
    let Some(sm) = sgpr_of(code[m2].src(15, 8)) else { return Ok(None) };
    let Some(m3) = def(sm, m2) else { return Ok(None) };
    if !(code[m3].name == "S_BFM_B64" && code[m3].src(7, 0) == Operand::Int(32) && code[m3].src(15, 8) == Operand::Int(8) && def(sm + 1, m2) == Some(m3)) {
        return Ok(None);
    }
    let Some(m4) = def(sx, m2) else { return Ok(None) };
    if !(code[m4].name == "S_MOV_B64" && code[m4].bits(22, 16) == sx && code[m4].src(7, 0) == Operand::Sgpr(troot as u8) && def(sx + 1, m2) == Some(m4) && last_writer(code, 0, m4, troot).is_none() && last_writer(code, 0, m4, troot + 1).is_none()) {
        return Ok(None);
    }
    if c >= 256 {
        return Ok(None);
    }
    let what = match c as i32 + off {
        112 => "CommittedInstanceIndex()",
        f => return Err(format!("+{:#x}: a committed getter at instance node +{f}: not written yet (InstanceIndex +112 only)", code[k5].at)),
    };
    let chain = vec![kc, k1, km, k2, k3, k4];
    let mut tail_reads: HashSet<u32> = HashSet::new();
    for c in &code[end.min(code.len())..] {
        tail_reads.extend(reads(c, wave32));
    }
    for r in [V + a, V + a + 1, V + lo, V + lo + 1, 106, sb] {
        let mut killed = false;
        for k in k5 + 1..end {
            if reads(&code[k], wave32).contains(&r) && !killed {
                return Err(format!("+{:#x}: the getter's register {r} is read again at +{:#x}", code[k5].at, code[k].at));
            }
            if kills(&code[k], wave32).contains(&r) && (r < V || (k5 + 1..k).all(|q| writes(&code[q]).is_some_and(|w| !w.contains(&126)))) {
                killed = true;
            }
        }
        if !killed && tail_reads.contains(&r) {
            return Err(format!("+{:#x}: the getter's register {r} is read after the straight code", code[k5].at));
        }
    }
    let reads_of = vec![(V + vi, k1), (sb, kc), (sb + 1, k4), (106, k4), (107, k4)];
    Ok(Some((k5, x, what, chain, reads_of)))
}

fn status_use(i: &Instr, r: u32) -> bool {
    let Some((n, _, a, b)) = compare(i) else { return false };
    b == Operand::Vgpr(r as u8) && ((n == "V_CMP_EQ_I32" || n == "V_CMP_NE_I32" || n == "V_CMP_EQ_U32" || n == "V_CMP_NE_U32") && a == Operand::Int(0) || n == "V_CMP_CLASS_F32" && a == Operand::Literal(0xff80_0000))
}

fn const_flags(code: &[Instr], head: usize, exit: usize, at: usize) -> Result<(), String> {
    let mut state = None;
    for k in head..exit {
        let i = &code[k];
        if i.name == "V_BFI_B32" && i.src(40, 32) == Operand::Int(60) {
            let Operand::Vgpr(a) = i.src(49, 41) else { continue };
            let Some(d) = last_writer(code, head, k, V + a as u32) else { continue };
            let l = &code[d];
            if l.name == "V_LSHLREV_B32" && vdst(l) == Some(a as u32) && l.src(8, 0) == Operand::Int(2) && l.format == Format::Vop2 && l.bits(16, 9) == a as u32 {
                if let Some(d2) = last_writer(code, head, d, V + a as u32) {
                    let n = &code[d2];
                    if n.name == "V_AND_B32" && n.format == Format::Vop2 && vdst(n) == Some(a as u32) && n.src(8, 0) == Operand::Int(12) {
                        let f = n.bits(16, 9);
                        if let Some(d3) = last_writer(code, head, d2, V + f) {
                            let s = &code[d3];
                            if s.name == "V_LSHRREV_B32" && s.format == Format::Vop2 && vdst(s) == Some(f) && s.src(8, 0) == Operand::Int(24) {
                                state = Some((k, vdst(i).unwrap()));
                            }
                        }
                    }
                }
            }
        }
    }
    let Some((_, st)) = state else { return Err(format!("+{at:#x}: constant ray flags: the instance update is not `(flags & 0xC) << 2` into bits 2..5 (FORCE_OPAQUE / NON_OPAQUE or face-cull flags, or a shape not measured)")) };
    let mut todo = vec![(st, state.unwrap().0)];
    let mut done = BTreeSet::new();
    while let Some((r, def)) = todo.pop() {
        if !done.insert((r, def)) || done.len() > 32 {
            if done.len() > 32 {
                return Err(format!("+{at:#x}: the ray state is copied more often than followed"));
            }
            continue;
        }
        let mut epoch = true;
        let order: Vec<usize> = (def + 1..exit).chain(head..=def).collect();
        for k in order {
            let i = &code[k];
            if reads(i, true).contains(&(V + r)) {
                let src = |hi, lo| i.src(hi, lo) == Operand::Vgpr(r as u8);
                let ok = match i.name {
                    "V_BFE_I32" | "V_BFE_U32" => src(40, 32) && matches!((i.src(49, 41), i.src(58, 50)), (Operand::Int(o), Operand::Int(w)) if o + w <= 4 || o >= 6),
                    "V_BFI_B32" if !src(40, 32) && !src(49, 41) && src(58, 50) => {
                        todo.push((vdst(i).unwrap(), k));
                        true
                    }
                    "V_LSHRREV_B32" => matches!(i.src(8, 0), Operand::Int(s) if s >= 7) || (i.format == Format::Vop3a && matches!(i.src(40, 32), Operand::Int(s) if s >= 7)),
                    "V_MOV_B32" | "V_CNDMASK_B32" => {
                        if let Some(d) = vdst(i) {
                            todo.push((d, k));
                        }
                        true
                    }
                    _ => false,
                };
                if !ok {
                    return Err(format!("+{:#x}: the ray state v{r} is read by {} (IsOpaque's bits 4..5 may be read: CULL_OPAQUE / CULL_NON_OPAQUE flags or a shape not measured)", i.at, i.name));
                }
            }
            if epoch && kills(i, true).contains(&(V + r)) {
                break;
            }
            if (is_branch(i.name) && i.name != "S_CBRANCH_EXECZ") || writes(i).is_none_or(|w| w.contains(&126)) {
                epoch = false;
            }
        }
    }
    Ok(())
}

fn instance_mask(code: &[Instr], head: usize, exit: usize, at: usize) -> Result<Mask, String> {
    let mut found = Vec::new();
    for k in head..exit {
        let i = &code[k];
        if i.name != "GLOBAL_LOAD_DWORDX4" {
            continue;
        }
        let a = i.bits(39, 32);
        let Some(d) = last_writer(code, head, k, V + a) else { continue };
        let o = &code[d];
        if !(o.name == "V_OR_B32" && o.src(8, 0) == Operand::Int(48) && vdst(o) == Some(a)) {
            continue;
        }
        let x = i.bits(63, 56);
        for j in k + 1..exit {
            let u = &code[j];
            if writes(u).is_none_or(|w| w.contains(&(V + x))) {
                break;
            }
            if let Some((n, _, a0, b0)) = compare(u) {
                if n == "V_CMP_LT_U32" && a0 == Operand::Literal(0xffffff) && b0 == Operand::Vgpr(x as u8) {
                    found.push(Mask::Const(0xff));
                }
            }
            if u.name == "V_AND_B32" && u.format == Format::Vop2 && u.bits(16, 9) == x || u.name == "V_AND_B32" && u.format == Format::Vop2 && u.src(8, 0) == Operand::Vgpr(x as u8) {
                let other = if u.bits(16, 9) == x { u.src(8, 0) } else { Operand::Vgpr(u.bits(16, 9) as u8) };
                match other {
                    Operand::Literal(l) if l & 0xffffff == 0 => found.push(Mask::Const(l >> 24)),
                    Operand::Vgpr(r) if !writes_in(code, head, exit, V + r as u32) => found.push(Mask::Shifted(other)),
                    Operand::Vgpr(r) => {
                        if let Some(d) = last_writer(code, head, j, V + r as u32) {
                            let l = &code[d];
                            let same_epoch = (d + 1..j).all(|q| !is_branch(code[q].name) && writes(&code[q]).is_some_and(|w| !w.contains(&126)));
                            if l.name == "V_LSHLREV_B32" && l.format == Format::Vop2 && vdst(l) == Some(r as u32) && l.src(8, 0) == Operand::Int(24) && same_epoch {
                                let m = l.bits(16, 9);
                                if !writes_in(code, head, exit, V + m) {
                                    found.push(Mask::Low8(Operand::Vgpr(m as u8)));
                                }
                            }
                        }
                    }
                    Operand::Sgpr(r) if !writes_in(code, head, exit, r as u32) => found.push(Mask::Shifted(other)),
                    _ => {}
                }
            }
        }
    }
    found.dedup();
    match found[..] {
        [m] => Ok(m),
        [] => Err(format!("+{at:#x}: no instance-mask test of a form measured (0xffffff compare, AND with mask << 24)")),
        _ => Err(format!("+{at:#x}: {} instance-mask tests ({found:?})", found.len())),
    }
}

#[derive(Clone, Default)]
pub(super) struct H59 {
    planned: bool,
    walks: Vec<Walk>,
    errors: Vec<String>,
}

pub const HONOURED_FLAGS: u32 = 0xF7;

impl super::Tx {
    pub(super) fn h59_step(&mut self, code: &[Instr], k: usize) -> Result<Option<usize>, super::Error> {
        if !self.h59.planned {
            self.h59.planned = true;
            if code.iter().any(|i| i.name.starts_with("IMAGE_BVH")) {
                let raw: Vec<u8> = self.h4.raw().map(|b| b.to_vec()).unwrap_or_else(|| code.iter().flat_map(|i| i.words.iter().flat_map(|w| w.to_le_bytes())).collect());
                for p in plan(code, &raw, self.wave32) {
                    match p {
                        Ok(w) => self.h59.walks.push(w),
                        Err(e) => self.h59.errors.push(e),
                    }
                }
            }
        }
        if self.h59.walks.is_empty() && self.h59.errors.is_empty() {
            return Ok(None);
        }
        if let Some(n) = self.h59.walks.iter().position(|w| w.emit_at == k) {
            let w = self.h59.walks[n].clone();
            self.h59_emit(&w, n).map_err(|e| super::Error(format!("+{:#x} rt walk: {}", code[k].at, e.0)))?;
            return Ok(Some(w.exit));
        }
        if self.h59.walks.iter().any(|w| w.skip.contains(&k) || w.after_skip.contains(&k)) {
            return Ok(Some(k + 1));
        }
        if let Some((n, x)) = self.h59.walks.iter().enumerate().find_map(|(n, w)| w.getters.iter().find(|g| g.0 == k).map(|g| (n, g.1))) {
            let v = self.vgpr(x);
            let l = format!("{v} = bb_g{n}_{x};");
            if self.masked {
                self.line(format!("if (bb_ex) {l}"));
            } else {
                self.line(l);
            }
            if let Some(u) = self.uniform.get_mut(x as usize) {
                *u = false;
            }
            return Ok(Some(k + 1));
        }
        if code[k].name.starts_with("IMAGE_BVH") {
            let at = format!("+{:#x}", code[k].at);
            let e = self.h59.errors.iter().find(|e| e.contains(&at)).or(self.h59.errors.first()).cloned().unwrap_or_else(|| "rt walk: an intersect outside the walks planned".into());
            return Err(super::Error(format!("{at} {}: {e}", code[k].name)));
        }
        Ok(None)
    }

    fn h59_emit(&mut self, w: &Walk, n: usize) -> Result<(), super::Error> {
        use super::{Resource, S};
        if !self.loops.is_empty() || self.div_depth > 0 {
            return Err(super::Error("a walk inside a translated loop or divergent code: not written".into()));
        }
        if self.masked {
            self.ex_read()?;
        }
        let r = match w.tlas {
            Tlas::Root { sgpr } => match (self.s[sgpr as usize].clone(), self.s[sgpr as usize + 1].clone()) {
                (S::User(a), S::User(b)) if b == a + 1 => self.res(Resource::RootAccelStruct { user: a }),
                (a, b) => return Err(super::Error(format!("the TLAS s{sgpr}:s{} holds {a:?}, {b:?}, not a root SRV's address", sgpr + 1))),
            },
            Tlas::Table { base, offset } => {
                let _ = (base, offset);
                return Err(super::Error("a TLAS from a descriptor table: the binding of TableAccelStruct is the lead's (not proven here)".into()));
            }
        };
        let mut f = Vec::new();
        for o in w.origin.iter().chain(w.dir.iter()) {
            f.push(self.f(*o)?);
        }
        let (tmin, tmax) = (self.f(w.tmin)?, self.f(w.tmax)?);
        let mask = match w.mask {
            Mask::Const(m) => format!("{m}u"),
            Mask::Shifted(o) => format!("({} >> 24)", self.u(o)?),
            Mask::Low8(o) => format!("({} & 255u)", self.u(o)?),
        };
        let mut b = String::new();
        b.push_str("{\n");
        b.push_str(&format!("    RayDesc bb_rd; bb_rd.Origin = float3({}, {}, {}); bb_rd.Direction = float3({}, {}, {}); bb_rd.TMin = {tmin}; bb_rd.TMax = {tmax};\n", f[0], f[1], f[2], f[3], f[4], f[5]));
        b.push_str("    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> bb_rq;\n");
        match w.flags {
            Flags::Const(c) => {
                let c = (c & HONOURED_FLAGS) | 1;
                b.push_str(&format!("    bb_rq.TraceRayInline(r{r}, {c}u, {mask}, bb_rd);\n    bb_rq.Proceed();\n"));
            }
            Flags::Reg(x) => {
                let v = self.u(Operand::Sgpr(x as u8))?;
                b.push_str(&format!("    uint bb_rf = {v} & {HONOURED_FLAGS}u; if ((bb_rf & 3u) == 3u) bb_rf &= ~1u;\n"));
                b.push_str(&format!("    bb_rq.TraceRayInline(r{r}, bb_rf, {mask}, bb_rd);\n    while (bb_rq.Proceed()) {{ bb_rq.CommitNonOpaqueTriangleHit(); }}\n"));
            }
        }
        b.push_str("    bool bb_hit = bb_rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT;\n");
        let t = self.vgpr(w.t_reg);
        b.push_str(&format!("    {t} = bb_hit ? asuint(bb_rq.CommittedRayT()) : asuint({tmax});\n"));
        for &sr in &w.status_regs {
            let v = self.vgpr(sr);
            b.push_str(&format!("    {v} = bb_hit ? 1u : 0u;\n"));
        }
        for g in &w.getters {
            b.push_str(&format!("    bb_g{n}_{} = bb_rq.{};\n", g.1, g.2));
        }
        b.push_str("}\n");
        for g in &w.getters {
            self.line(format!("uint bb_g{n}_{} = 0u;", g.1));
        }
        let wrap = self.masked;
        if wrap {
            self.line("if (bb_ex)".into());
        }
        for l in b.lines() {
            self.line(l.to_string());
        }
        for d in std::iter::once(w.t_reg).chain(w.status_regs.iter().copied()) {
            if let Some(u) = self.uniform.get_mut(d as usize) {
                *u = false;
            }
        }
        Ok(())
    }
}

