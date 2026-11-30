
use crate::decode::{Format, Instr};

pub const KIT_BVH_DWORD3: u32 = 0x890003ff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    ShortStack,
    Hybrid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tlas {
    Table { base: u32, offset: u32 },
    Root { sgpr: u32 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub start: usize,
    pub head: usize,
    pub exit: usize,
    pub anchors: Vec<usize>,
    pub shape: Shape,
    pub tlas: Tlas,
    pub loops: usize,
    pub after: Vec<(usize, i32)>,
}

impl Region {
    pub fn refusal(&self) -> String {
        let what = match self.shape {
            Shape::ShortStack => "ShortStack",
            Shape::Hybrid => "Hybrid",
        };
        format!("rt walk ({what}, {} intersects, {} getter loads after): native RayQuery emission not written (H58: ray inputs and committed getters by data flow pending)", self.anchors.len(), self.after.len())
    }
}

fn index_of(code: &[Instr], at: usize) -> Option<usize> {
    code.binary_search_by_key(&at, |i| i.at).ok()
}

fn target(code: &[Instr], raw: &[u8], i: &Instr) -> Option<usize> {
    let mut at = i.at as i64 + 4 + ((i.bits(15, 0) as u16) as i16 as i64) * 4;
    for _ in 0..5 {
        if let Some(k) = index_of(code, at as usize) {
            return Some(k);
        }
        let w = raw.get(at as usize..at as usize + 4)?;
        let w = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        if w >> 16 != 0xbf82 {
            return None;
        }
        at = at + 4 + ((w & 0xffff) as u16 as i16 as i64) * 4;
    }
    None
}

fn is_branch(n: &str) -> bool {
    n == "S_BRANCH" || n.starts_with("S_CBRANCH_")
}

fn last_writer(code: &[Instr], before: usize, r: u32) -> Option<usize> {
    use super::h4::{sgpr_writes, Wr};
    (0..before).rev().find(|&k| {
        let i = &code[k];
        if i.format == Format::Sop1 && (i.name.contains("SAVEEXEC") || i.name.contains("WREXEC")) {
            let d = i.bits(22, 16);
            let hi = d + i.name.contains("_B64") as u32;
            return (d..=hi).contains(&r) || r == 126 || r == 127;
        }
        if i.format == Format::Vop3a && i.op < 256 && i.name.starts_with("V_CMPX") {
            let d = i.bits(7, 0);
            return r == d || r == d + 1 || r == 126 || r == 127;
        }
        match sgpr_writes(i) {
            Wr::None => false,
            Wr::Range(lo, hi) => (lo..=hi).contains(&r),
            Wr::All => true,
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Origin {
    Load { at: usize, dword: u32 },
    User(u32),
}

fn origin(code: &[Instr], mut before: usize, mut r: u32, high: bool) -> Result<Origin, String> {
    for _ in 0..16 {
        let Some(d) = last_writer(code, before, r) else {
            return if r < 16 { Ok(Origin::User(r)) } else { Err(format!("s{r} is never written")) };
        };
        let w = &code[d];
        let sdst = w.bits(22, 16);
        match w.name {
            "S_LOAD_DWORDX4" | "S_LOAD_DWORDX2" if w.bits(16, 16) == 0 && w.bits(12, 6) <= r => return Ok(Origin::Load { at: d, dword: r - w.bits(12, 6) }),
            "S_MOV_B32" if sdst == r && w.bits(7, 0) <= 104 => {
                r = w.bits(7, 0);
                before = d;
            }
            "S_AND_B32" if high && sdst == r && w.bits(7, 0) <= 104 && w.bits(15, 8) == 255 && w.literal() == Some(0xffff) => {
                r = w.bits(7, 0);
                before = d;
            }
            "S_PACK_LL_B32_B16" if high && sdst == r && w.bits(7, 0) <= 104 && w.bits(15, 8) == 128 => {
                r = w.bits(7, 0);
                before = d;
            }
            "S_MOV_B64" if (sdst..=sdst + 1).contains(&r) && w.bits(7, 0) <= 104 => {
                r = w.bits(7, 0) + (r - sdst);
                before = d;
            }
            n => return Err(format!("s{r} comes from {n} at +{:#x}", w.at)),
        }
    }
    Err(format!("s{r}: more than 16 copies"))
}

fn mov_const(i: &Instr) -> Option<u32> {
    if i.name != "S_MOV_B32" {
        return None;
    }
    match i.bits(7, 0) {
        255 => i.literal(),
        193 => Some(u32::MAX),
        c @ 128..=192 => Some(c - 128),
        _ => None,
    }
}

fn kit_descriptor(code: &[Instr], k: usize) -> Result<(), String> {
    let i = &code[k];
    let base = i.bits(52, 48) * 4;
    for (w, want) in [(2, u32::MAX), (3, KIT_BVH_DWORD3)] {
        let r = base + w;
        let Some(d) = last_writer(code, k, r) else { return Err(format!("+{:#x}: intersect descriptor word {w} (s{r}) is never written", i.at)) };
        if mov_const(&code[d]) != Some(want) {
            return Err(format!("+{:#x}: intersect descriptor word {w} (s{r}) is not the reference constant {want:#x} (written at +{:#x} by {})", i.at, code[d].at, code[d].name));
        }
    }
    Ok(())
}

fn is_start(i: &Instr) -> bool {
    i.name == "V_MBCNT_LO_U32_B32" && i.bits(40, 32) == 193 && i.bits(49, 41) == 128
}

fn tlas(code: &[Instr], head: usize) -> Result<Tlas, String> {
    let Some(k) = (0..head).rev().find(|&k| code[k].name == "S_LSHR_B64" && code[k].bits(15, 8) == 136) else {
        return Err("rt walk: no `s_lshr_b64 s, s, 8` (Tlas256BAligned) before the walk".into());
    };
    let src = code[k].bits(7, 0);
    if src > 104 {
        return Err(format!("+{:#x}: Tlas256BAligned from operand {src}, not an SGPR pair", code[k].at));
    }
    let e = |m: String| format!("+{:#x}: the TLAS pair s{src}: {m}", code[k].at);
    let (lo, hi) = (origin(code, k, src, false).map_err(e)?, origin(code, k, src + 1, true).map_err(e)?);
    match (lo, hi) {
        (Origin::Load { at: a, dword: 0 }, Origin::Load { at: b, dword: 1 }) if a == b => Ok(Tlas::Table { base: code[a].bits(5, 0) * 2, offset: code[a].bits(52, 32) }),
        (Origin::User(a), Origin::User(b)) if b == a + 1 => Ok(Tlas::Root { sgpr: a }),
        (a, b) => Err(e(format!("dwords from {a:?} and {b:?}, not one descriptor's base address"))),
    }
}

pub fn regions(code: &[Instr], raw: &[u8]) -> Vec<Result<Region, String>> {
    let anchors: Vec<usize> = (0..code.len()).filter(|&k| code[k].name.starts_with("IMAGE_BVH")).collect();
    let mut back: Vec<(usize, usize)> = Vec::new();
    let mut lost: Vec<usize> = Vec::new();
    for b in 0..code.len() {
        if is_branch(code[b].name) {
            match target(code, raw, &code[b]) {
                Some(t) if t <= b => back.push((t, b)),
                Some(_) => {}
                None => lost.push(b),
            }
        }
    }
    let mut out = Vec::new();
    let mut lo = 0usize;
    let mut n = 0;
    while n < anchors.len() {
        let si = (lo..anchors[n]).rev().find(|&k| code[k].name == "DS_WRITE_B32" || code[k].name == "V_WRITELANE_B32").unwrap_or(lo);
        let (mut first, mut last) = (anchors[n], anchors[n]);
        loop {
            let (f0, l0) = (first, last);
            for &(t, b) in &back {
                if t > lo && t > si && t <= last && b >= first && anchors.iter().any(|&a| a >= t && a <= b) {
                    first = first.min(t);
                    last = last.max(b);
                }
            }
            if (first, last) == (f0, l0) {
                break;
            }
        }
        let group: Vec<usize> = anchors.iter().copied().filter(|&a| a >= first && a <= last).collect();
        let next = anchors.iter().position(|&a| a > last).unwrap_or(anchors.len());
        let end = anchors.get(next).copied().unwrap_or(code.len());
        let r = region(code, raw, &back, &lost, lo, si, first, last, group, end);
        lo = match &r {
            Ok(g) => g.exit,
            Err(_) => last + 1,
        };
        out.push(r);
        n = next.max(n + 1);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn region(code: &[Instr], raw: &[u8], back: &[(usize, usize)], lost: &[usize], lo: usize, si: usize, head: usize, last: usize, anchors: Vec<usize>, end: usize) -> Result<Region, String> {
    let at = code[anchors[0]].at;
    let Some(s) = (0..anchors[0]).rev().find(|&k| is_start(&code[k])) else { return Err(format!("+{at:#x}: no lane number (v_mbcnt_lo -1, 0) before the intersect")) };
    if !(lo..anchors[0]).any(|k| code[k].name == "DS_WRITE_B32" || code[k].name == "V_WRITELANE_B32") {
        return Err(format!("+{at:#x}: no stack init (ds_write_b32 / v_writelane_b32) before the intersect"));
    }
    if anchors.len() == 1 && !back.iter().any(|&(t, b)| t <= anchors[0] && b >= anchors[0]) {
        return Err(format!("+{at:#x}: an intersect in no loop"));
    }
    if let Some(&b) = lost.iter().find(|&&b| b >= lo && b <= last) {
        return Err(format!("+{:#x}: a branch into no instruction (not a branch island) in or before the walk", code[b].at));
    }
    for b in 0..code.len() {
        if b >= lo && b <= last || !is_branch(code[b].name) {
            continue;
        }
        if let Some(t) = target(code, raw, &code[b]) {
            if t > head && t <= last {
                return Err(format!("+{:#x}: a branch from outside into the walk's loop (+{:#x}..+{:#x})", code[b].at, code[head].at, code[last].at));
            }
        }
    }
    for &a in &anchors {
        kit_descriptor(code, a)?;
    }
    let n64 = anchors.iter().filter(|&&a| code[a].name == "IMAGE_BVH64_INTERSECT_RAY").count();
    let n32 = anchors.iter().filter(|&&a| code[a].name == "IMAGE_BVH_INTERSECT_RAY").count();
    let shape = match (n64, n32) {
        (1, 0) => Shape::ShortStack,
        (0, 2) => Shape::Hybrid,
        _ => return Err(format!("+{at:#x}: {n64} 64-bit and {n32} 32-bit intersects in one walk: no reference shape measured")),
    };
    let tlas = tlas(code, head.min(s))?;
    let exit = last + 1;
    let loops = back.iter().filter(|x| x.0 >= head && x.0 > si && x.1 <= last).count();
    let plain = match shape {
        Shape::ShortStack => 1,
        Shape::Hybrid => 3,
    };
    let foreign = (head..=last).filter(|&k| matches!(code[k].format, Format::Mubuf | Format::Mtbuf) || code[k].name.starts_with("S_BUFFER_LOAD") || (code[k].format == Format::Mimg && !code[k].name.starts_with("IMAGE_BVH"))).count();
    if foreign > 0 {
        return Err(format!("+{at:#x}: any-hit code inside the walk ({foreign} texture / buffer reads in its loop, {loops} loops): InlineAHS, not written"));
    }
    if loops != plain {
        return Err(format!("+{at:#x}: {loops} loops in the walk ({plain} in the reference's walk without a candidate loop): a `while (Proceed())` candidate loop or more, not written"));
    }
    let after = (exit..end).filter(|&k| code[k].format == Format::Global && code[k].name.starts_with("GLOBAL_LOAD")).map(|k| (k, ((code[k].bits(11, 0) << 20) as i32) >> 20)).collect();
    Ok(Region { start: s.max(lo).min(head), head, exit, anchors, shape, tlas, loops, after })
}

