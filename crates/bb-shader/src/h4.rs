
use super::{branch_target, err, is_branch, At, Error, Translation, Tx, S};
use crate::decode::{Format, Instr, Operand};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

thread_local! {
    static CODE: std::cell::RefCell<Option<Arc<Vec<u8>>>> = const { std::cell::RefCell::new(None) };
}

pub fn with_code<R>(bytes: &[u8], f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<Vec<u8>>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let p = self.0.take();
            CODE.with(|c| *c.borrow_mut() = p);
        }
    }
    let _restore = Restore(CODE.with(|c| c.replace(Some(Arc::new(bytes.to_vec())))));
    f()
}

#[derive(Clone, Default)]
pub(super) struct H4 {
    pub(super) aon: bool,
    bytes: Option<Arc<Vec<u8>>>,
    code: Option<Arc<Vec<Instr>>>,
    at: Arc<HashMap<usize, usize>>,
    targets: Arc<HashSet<usize>>,
    indirect: bool,
    used: Option<(u32, u32)>,
}

impl H4 {
    pub(super) fn prepare(&mut self, code: &[Instr], index: &At) {
        self.bytes = CODE.with(|c| c.borrow().clone());
        let mut t = HashSet::new();
        let mut indirect = false;
        for c in code {
            if is_branch(c.name) {
                match branch_target(index, c) {
                    Some(k) => {
                        t.insert(k);
                    }
                    None => indirect = true,
                }
            } else if c.format == Format::Sopp && c.name.starts_with("S_CBRANCH") || matches!(c.name, "S_SETPC_B64" | "S_SWAPPC_B64" | "S_CALL_B64" | "S_RFE_B64") || c.name.starts_with("S_SUBVECTOR") {
                indirect = true;
            }
        }
        self.targets = Arc::new(t);
        self.indirect = indirect;
        self.at = Arc::new(index.clone());
        self.code = Some(Arc::new(code.to_vec()));
    }

    pub(super) fn raw(&self) -> Option<Arc<Vec<u8>>> {
        self.bytes.clone()
    }

    pub(super) fn program(&self) -> Option<(Arc<Vec<Instr>>, Arc<HashMap<usize, usize>>, bool)> {
        Some((self.code.clone()?, self.at.clone(), self.indirect))
    }

    pub(super) fn decl(&self) -> String {
        let (Some((lo, hi)), Some(b)) = (self.used, self.bytes.as_ref()) else { return String::new() };
        let words: Vec<String> = (lo..hi).map(|k| {
            let o = 4 * k as usize;
            format!("{}u", u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]))
        }).collect();
        format!("    static const uint bb_pcd0 = {lo}u;\n    static const uint bb_pcd[{}] = {{ {} }};\n", hi - lo, words.join(", "))
    }

    fn word(&self, byte: u32) -> Option<u32> {
        let b = self.bytes.as_ref()?;
        let o = byte as usize;
        (o % 4 == 0 && o + 4 <= b.len()).then(|| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]))
    }

    fn len(&self) -> u32 {
        self.bytes.as_ref().map(|b| b.len() as u32 & !3).unwrap_or(0)
    }

    fn use_range(&mut self, a: u32, b: u32) {
        let (lo, hi) = (a / 4, b.div_ceil(4));
        self.used = Some(match self.used {
            Some((l, h)) => (l.min(lo), h.max(hi)),
            None => (lo, hi),
        });
    }
}

pub(super) fn aon_retry(r: Result<Translation, Error>, wave32: bool, again: impl FnOnce() -> Result<Translation, Error>) -> Result<Translation, Error> {
    match r {
        Err(e) if wave32 && e.0.contains("holds Value where a lane mask is read") => again().map_err(|e2| if e2.0 == e.0 { e } else { e2 }),
        r => r,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Reg {
    S(u32),
    V(u32),
}

pub(super) enum Wr {
    None,
    Range(u32, u32),
    All,
}

pub(super) fn sgpr_writes(i: &Instr) -> Wr {
    let wide = |n: &str| n.contains("_B64") || n.contains("_I64") || n.contains("_U64") || n.contains("SAVEEXEC") || n.contains("WREXEC");
    match i.format {
        Format::Sopp | Format::Sopc | Format::Exp | Format::Ds | Format::Mubuf | Format::Mtbuf | Format::Mimg | Format::Flat | Format::Global | Format::Scratch | Format::Vintrp | Format::Vop3p => Wr::None,
        Format::Sop1 | Format::Sop2 | Format::Sopk => {
            if i.name.starts_with("S_CMPK") || i.name == "S_SETREG_B32" || i.name == "S_SETREG_IMM32_B32" {
                return Wr::None;
            }
            if matches!(i.name, "S_SETPC_B64" | "S_SWAPPC_B64" | "S_CALL_B64" | "S_RFE_B64") || i.name.contains("MOVREL") {
                return Wr::All;
            }
            let d = i.bits(22, 16);
            let hi = d + if wide(i.name) { 1 } else { 0 };
            if i.name.contains("SAVEEXEC") || i.name.contains("WREXEC") {
                return Wr::All;
            }
            Wr::Range(d, hi)
        }
        Format::Smem => {
            let n = match i.name {
                "S_LOAD_DWORD" | "S_BUFFER_LOAD_DWORD" => 1,
                "S_LOAD_DWORDX2" | "S_BUFFER_LOAD_DWORDX2" | "S_MEMTIME" | "S_MEMREALTIME" => 2,
                "S_LOAD_DWORDX4" | "S_BUFFER_LOAD_DWORDX4" => 4,
                "S_LOAD_DWORDX8" | "S_BUFFER_LOAD_DWORDX8" => 8,
                "S_LOAD_DWORDX16" | "S_BUFFER_LOAD_DWORDX16" => 16,
                "S_DCACHE_INV" | "S_GL1_INV" => 0,
                _ => return Wr::All,
            };
            if n == 0 {
                return Wr::None;
            }
            let d = i.bits(12, 6);
            Wr::Range(d, d + n - 1)
        }
        Format::Vopc if i.name.starts_with("V_CMPX") => Wr::Range(126, 127),
        Format::Vopc => Wr::Range(106, 107),
        Format::Vop1 if i.name == "V_READFIRSTLANE_B32" => {
            let d = i.bits(24, 17);
            Wr::Range(d, d)
        }
        Format::Vop1 => Wr::None,
        Format::Vop2 if i.name.contains("_CO_") => Wr::Range(106, 107),
        Format::Vop2 => Wr::None,
        Format::Vop3a if i.op < 256 && i.name.starts_with("V_CMPX") => Wr::All,
        Format::Vop3a if i.op < 256 => {
            let d = i.bits(7, 0);
            Wr::Range(d, d + 1)
        }
        Format::Vop3a if matches!(i.name, "V_READLANE_B32" | "V_READFIRSTLANE_B32") => {
            let d = i.bits(7, 0);
            Wr::Range(d, d)
        }
        Format::Vop3a => Wr::None,
        Format::Vop3b => {
            let d = i.bits(14, 8);
            Wr::Range(d, d + 1)
        }
    }
}

pub(super) fn vgpr_writes(i: &Instr) -> Wr {
    match i.format {
        Format::Sop1 | Format::Sop2 | Format::Sopk | Format::Sopc | Format::Sopp | Format::Smem | Format::Exp | Format::Vopc => Wr::None,
        Format::Vop3a | Format::Vop3b if i.op < 256 => Wr::None,
        Format::Vop1 | Format::Vop2 => {
            let d = i.bits(24, 17);
            Wr::Range(d, d + 1)
        }
        Format::Vop3a | Format::Vop3b | Format::Vop3p => {
            let d = i.bits(7, 0);
            Wr::Range(d, d + 1)
        }
        Format::Vintrp => {
            let d = i.bits(25, 18);
            Wr::Range(d, d)
        }
        Format::Mubuf | Format::Mtbuf | Format::Mimg | Format::Flat | Format::Global | Format::Scratch => {
            let d = i.bits(47, 40);
            Wr::Range(d, d + 5)
        }
        Format::Ds if matches!(i.name, "DS_APPEND" | "DS_CONSUME") => {
            let d = i.bits(63, 56);
            Wr::Range(d, d)
        }
        Format::Ds => {
            let d = i.bits(63, 56);
            Wr::Range(d, d + 4)
        }
    }
}

fn vgpr_writes_exact(i: &Instr) -> Wr {
    let single = !i.name.contains("64") && !i.name.contains("QSAD") && !i.name.contains("SWAP") && !i.name.contains("MOVREL");
    match i.format {
        Format::Vop1 | Format::Vop2 if single => {
            let d = i.bits(24, 17);
            Wr::Range(d, d)
        }
        Format::Vop3a | Format::Vop3b if i.op >= 256 && single => {
            let d = i.bits(7, 0);
            Wr::Range(d, d)
        }
        _ => vgpr_writes(i),
    }
}

fn covers(w: &Wr, n: u32) -> Option<bool> {
    match w {
        Wr::None => Some(false),
        Wr::Range(a, b) => Some(*a <= n && n <= *b),
        Wr::All => None,
    }
}

fn plain(i: &Instr) -> bool {
    match i.format {
        Format::Vop2 | Format::Vop1 => !matches!(i.bits(8, 0), 233 | 234 | 249 | 250),
        Format::Vop3a => i.bits(10, 8) == 0 && i.bits(63, 59) == 0 && i.bits(15, 15) == 0,
        _ => false,
    }
}

fn konst(o: Operand) -> Option<u32> {
    match o {
        Operand::Int(v) => Some(v as u32),
        Operand::Literal(l) => Some(l),
        _ => None,
    }
}

impl Tx {
    pub(super) fn def_of(&self, k: usize, r: Reg) -> Option<usize> {
        self.def_walk(k, r, false)
    }

    pub(super) fn def_of_exact(&self, k: usize, r: Reg) -> Option<usize> {
        self.def_walk(k, r, true)
    }

    fn def_walk(&self, k: usize, r: Reg, exact: bool) -> Option<usize> {
        let code = self.h4.code.as_ref()?;
        if self.h4.indirect {
            return None;
        }
        let mut j = k;
        for _ in 0..128 {
            if j == 0 || self.h4.targets.contains(&j) {
                return None;
            }
            j -= 1;
            let c = &code[j];
            if matches!(c.name, "S_BRANCH" | "S_ENDPGM" | "S_CODE_END") {
                return None;
            }
            match r {
                Reg::S(n) => match covers(&sgpr_writes(c), n) {
                    Some(true) => return Some(j),
                    Some(false) => {}
                    None => return None,
                },
                Reg::V(n) => {
                    let w = if exact { vgpr_writes_exact(c) } else { vgpr_writes(c) };
                    match covers(&w, n) {
                        Some(true) => return Some(j),
                        Some(false) => {}
                        None => return None,
                    }
                    if covers(&sgpr_writes(c), 126) != Some(false) || covers(&sgpr_writes(c), 127) != Some(false) {
                        return None;
                    }
                }
            }
        }
        None
    }

    fn bound(&self, k: usize, r: Reg, depth: u32) -> Option<(u64, u32)> {
        if depth > 6 {
            return None;
        }
        let code = self.h4.code.as_ref()?;
        let mut j = self.def_of(k, r)?;
        if let Reg::V(n) = r {
            let odd = |c: &Instr| c.name.contains("MOVREL") || c.name.starts_with("V_SWAP");
            loop {
                let c = &code[j];
                if c.format == Format::Mubuf && c.name.starts_with("BUFFER_STORE_") && c.bits(54, 54) == 0 {
                    j = self.def_of(j, r)?;
                    continue;
                }
                if c.format == Format::Mubuf && c.bits(54, 54) == 0 {
                    let cnt = match c.name { "BUFFER_LOAD_DWORD" => 1, "BUFFER_LOAD_DWORDX2" => 2, "BUFFER_LOAD_DWORDX3" => 3, "BUFFER_LOAD_DWORDX4" => 4, _ => 0 };
                    let d = c.bits(47, 40);
                    if cnt != 0 && !(d <= n && n < d + cnt) {
                        j = self.def_of(j, r)?;
                        continue;
                    }
                }
                let vop = matches!(c.format, Format::Vop1 | Format::Vop2) || (c.format == Format::Vop3a && c.op >= 256);
                let dst = if c.format == Format::Vop3a { c.bits(7, 0) } else { c.bits(24, 17) };
                if odd(c) {
                    return None;
                }
                if !vop || dst == n {
                    break;
                }
                let single = !c.name.contains("64") && ["_B32", "_U32", "_I32", "_F32", "_U24", "_I24", "_B16", "_U16", "_I16", "_F16"].iter().any(|s| c.name.ends_with(s));
                if !single {
                    return None;
                }
                j = self.def_of(j, r)?;
            }
            for c in &code[j + 1..k] {
                if odd(c) && !(c.name == "V_SWAP_B32" && c.format == Format::Vop1 && c.bits(8, 0) != 256 + n && c.bits(24, 17) != n) {
                    return None;
                }
            }
        }
        let c = &code[j];
        let tz = |v: u64| if v == 0 { 32 } else { v.trailing_zeros().min(32) };
        let of = |o: Operand| -> Option<(u64, u32)> {
            match o {
                Operand::Sgpr(m) => self.bound(j, Reg::S(m as u32), depth + 1),
                Operand::Vgpr(m) => self.bound(j, Reg::V(m as u32), depth + 1),
                o => konst(o).map(|v| (v as u64, tz(v as u64))),
            }
        };
        let any = (u32::MAX as u64, 0u32);
        let shl = |(m, z): (u64, u32), s: u32| -> (u64, u32) {
            let s = s & 31;
            let m = if (m << s) <= u32::MAX as u64 { m << s } else { (u32::MAX as u64) & !((1u64 << s) - 1) };
            (m, (z + s).min(32))
        };
        let bfe = |off_w: u32| -> (u64, u32) {
            let w = (off_w >> 16) & 0x7F;
            if w == 0 { (0, 32) } else if w < 32 { ((1u64 << w) - 1, 0) } else { any }
        };
        match r {
            Reg::S(_) => match c.name {
                "S_MOVK_I32" => {
                    let v = c.bits(15, 0) as u16 as i16 as i32 as u32 as u64;
                    Some((v, tz(v)))
                }
                "S_MOV_B32" => of(c.src(7, 0)),
                "S_BFE_U32" => konst(c.src(15, 8)).map(bfe),
                "S_AND_B32" => match (konst(c.src(7, 0)), konst(c.src(15, 8))) {
                    (Some(v), _) | (_, Some(v)) => Some((v as u64, tz(v as u64))),
                    _ => None,
                },
                "S_LSHL_B32" => {
                    let s = konst(c.src(15, 8))?;
                    Some(shl(of(c.src(7, 0)).unwrap_or(any), s))
                }
                "S_LSHR_B32" => {
                    let s = konst(c.src(15, 8))? & 31;
                    let (m, _) = of(c.src(7, 0)).unwrap_or(any);
                    Some((m >> s, 0))
                }
                _ => None,
            },
            Reg::V(n) => {
                if !plain(c) {
                    return None;
                }
                let dst = if c.format == Format::Vop3a { c.bits(7, 0) } else { c.bits(24, 17) };
                if dst != n {
                    return None;
                }
                let (a, b, cc, _) = self.vop_srcs(c);
                match c.name {
                    "V_MOV_B32" => of(a),
                    "V_LSHRREV_B64" if konst(b) == Some(0) => Some((0, 32)),
                    "V_LSHLREV_B32" => Some(shl(of(b).unwrap_or(any), konst(a)?)),
                    "V_AND_B32" => match (konst(a), konst(b)) {
                        (Some(v), _) | (_, Some(v)) => Some((v as u64, tz(v as u64))),
                        _ => None,
                    },
                    "V_BFE_U32" => {
                        let w = konst(cc)? & 31;
                        let _ = konst(b)?;
                        Some(if w == 0 { (0, 32) } else { ((1u64 << w) - 1, 0) })
                    }
                    _ => None,
                }
            }
        }
    }

    pub(super) fn here(&self, i: &Instr) -> Option<usize> {
        self.h4.at.get(&i.at).copied()
    }

    pub(super) fn code_at(&self, j: usize) -> Option<Instr> {
        self.h4.code.as_ref().and_then(|c| c.get(j).cloned())
    }

    pub(super) fn vgpr_bound(&self, i: &Instr, v: u32) -> Option<u64> {
        let k = self.here(i)?;
        self.bound(k, Reg::V(v), 0).map(|b| b.0)
    }

    pub(super) fn h4_step(&mut self, i: &Instr) -> Option<Result<(), Error>> {
        let pc = |t: &Tx, n: u32| matches!(t.s.get(n as usize), Some(S::Pc(_)));
        match i.name {
            "S_GETPC_B64" => Some(self.getpc(i)),
            "S_ADD_U32" if matches!(self.sval(i.src(7, 0)), S::Pc(_)) || matches!(self.sval(i.src(15, 8)), S::Pc(_)) => Some(self.pc_add(i)),
            "S_ADDC_U32" if matches!(self.sval(i.src(7, 0)), S::PcHi(_)) || matches!(self.sval(i.src(15, 8)), S::PcHi(_)) => Some(self.pc_addc(i)),
            "S_LOAD_DWORD" | "S_LOAD_DWORDX2" | "S_LOAD_DWORDX4" | "S_LOAD_DWORDX8" | "S_LOAD_DWORDX16" if pc(self, i.bits(5, 0) * 2) => Some(self.pc_smem(i, false)),
            "S_BUFFER_LOAD_DWORD" | "S_BUFFER_LOAD_DWORDX2" | "S_BUFFER_LOAD_DWORDX4" | "S_BUFFER_LOAD_DWORDX8" | "S_BUFFER_LOAD_DWORDX16" if pc(self, i.bits(5, 0) * 2) => Some(self.pc_smem(i, true)),
            "BUFFER_LOAD_DWORD" | "BUFFER_LOAD_DWORDX2" | "BUFFER_LOAD_DWORDX3" | "BUFFER_LOAD_DWORDX4" if pc(self, i.bits(52, 48) * 4) => Some(self.pc_mubuf(i)),
            "S_CSELECT_B32" if self.h4.aon && self.wave32 && i.bits(22, 16) < 108 && matches!(i.src(7, 0), Operand::Int(-1) | Operand::Int(0)) && matches!(i.src(15, 8), Operand::Int(-1) | Operand::Int(0)) => {
                Some(self.cselect_mask(i))
            }
            _ => None,
        }
    }

    fn getpc(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        if d + 1 >= 106 {
            return err(format!("S_GETPC_B64 into special register {d} is not written yet"));
        }
        if self.h4.bytes.is_none() {
            return err("S_GETPC_B64 without the shader's code bytes (bb_shader::translate::with_code) is not written yet".into());
        }
        let n = (i.at + 4) as u32;
        self.sset(d, S::Pc(n));
        self.sset(d + 1, S::PcHi(n));
        Ok(())
    }

    fn pc_add(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        let (x, y) = (self.sval(i.src(7, 0)), self.sval(i.src(15, 8)));
        let (n, k) = match (x, y) {
            (S::Pc(n), S::Const(k)) | (S::Const(k), S::Pc(n)) => (n, k),
            (a, b) => return err(format!("S_ADD_U32 of a code address and {:?} is not written yet", if matches!(a, S::Pc(_)) { b } else { a })),
        };
        if d >= 106 {
            return err(format!("S_ADD_U32 of a code address into special register {d} is not written yet"));
        }
        self.sset(d, S::Pc(n.wrapping_add(k)));
        Ok(())
    }

    fn pc_addc(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        let (x, y) = (self.sval(i.src(7, 0)), self.sval(i.src(15, 8)));
        let n = match (x, y) {
            (S::PcHi(n), S::Const(0)) | (S::Const(0), S::PcHi(n)) => n,
            _ => return err("S_ADDC_U32 of a code address's high dword and a value is not written yet".into()),
        };
        let k = self.here(i);
        let prev = k.and_then(|k| k.checked_sub(1)).and_then(|p| self.h4.code.as_ref().map(|c| c[p].clone()));
        let Some(p) = prev else { return err("S_ADDC_U32 on a code address with no S_ADD_U32 before it is not written yet".into()) };
        let lo_reg = p.bits(22, 16);
        let ok = p.name == "S_ADD_U32" && lo_reg + 1 == d && !self.h4.targets.contains(&k.unwrap()) && matches!(self.s[lo_reg as usize], S::Pc(_));
        if !ok || d >= 106 {
            return err("S_ADDC_U32 on a code address not right after the S_ADD_U32 of its low dword is not written yet".into());
        }
        let S::Pc(m) = self.s[lo_reg as usize] else { unreachable!() };
        let _ = n;
        self.sset(d, S::PcHi(m));
        Ok(())
    }

    fn pc_pair(&self, base: u32) -> Result<u32, Error> {
        match (&self.s[base as usize], &self.s[base as usize + 1]) {
            (S::Pc(n), S::PcHi(_)) => Ok(*n),
            (a, b) => err(format!("a code address made of {a:?}:{b:?} is not written yet")),
        }
    }

    fn pc_smem(&mut self, i: &Instr, buffer: bool) -> Result<(), Error> {
        let n = match i.name.trim_start_matches("S_BUFFER").trim_start_matches("S") {
            "_LOAD_DWORD" => 1,
            "_LOAD_DWORDX2" => 2,
            "_LOAD_DWORDX4" => 4,
            "_LOAD_DWORDX8" => 8,
            _ => 16,
        };
        let base = i.bits(5, 0) * 2;
        let d = i.bits(12, 6);
        if d + n > 108 {
            return err(format!("{} from a code address into special registers is not written yet", i.name));
        }
        let a = self.pc_pair(base)?;
        let num = if buffer {
            match self.s[base as usize + 2] {
                S::Const(c) => Some(c),
                ref o => return err(format!("{} from a code address with num_records {o:?} is not written yet", i.name)),
            }
        } else {
            None
        };
        let imm = ((i.bits(52, 32) << 11) as i32 >> 11) as u32;
        let soff_reg = i.bits(63, 57);
        let mut h71_clamp = false;
        let (soff, run): (u64, Option<(Operand, u64)>) = match soff_reg {
            125 => (0, None),
            r if r < 106 => match self.s[r as usize] {
                S::Const(c) => (c as u64, None),
                _ => {
                    let k = self.here(i).ok_or_else(|| Error(format!("{}: no index", i.name)))?;
                    let (b, clamp) = super::h71::sharpen(self, k, r, self.bound(k, Reg::S(r), 0), imm, n, num);
                    h71_clamp = clamp;
                    match b {
                        Some((m, z)) if z >= 2 => (0, Some((Operand::Sgpr(r as u8), m))),
                        _ => return err(format!("{} from a code address with a run-time offset not bounded by the code before it is not written yet", i.name)),
                    }
                }
            },
            r => return err(format!("{} from a code address with offset register {r} is not written yet", i.name)),
        };
        if buffer && (imm as i32) < 0 {
            return err(format!("{} with a negative offset is not written yet", i.name));
        }
        let off = (imm as i32 as i64) + soff as i64;
        let max = off + run.map(|r| r.1 as i64).unwrap_or(0);
        if off < 0 || (off % 4 != 0 && run.is_some()) {
            return err(format!("{} from a code address at an offset of {off} is not written yet", i.name));
        }
        if let Some(num) = num {
            if max + 4 * n as i64 > num as i64 {
                return err(format!("{} from a code address may read past num_records {num} (offset up to {max}): not written yet", i.name));
            }
        }
        let first = (a as i64 + off) & !3;
        let last = (a as i64 + max) & !3;
        if first < 0 || last + 4 * n as i64 > self.h4.len() as i64 {
            return err(format!("{} reads outside the shader's code bytes (+{first:#x}..) : not written yet", i.name));
        }
        match run {
            None => {
                for k in 0..n {
                    let w = self.h4.word(first as u32 + 4 * k).ok_or_else(|| Error(format!("{}: code bytes", i.name)))?;
                    self.sset(d + k, S::Const(w));
                }
            }
            Some((o, _)) => {
                self.h4.use_range(first as u32, last as u32 + 4 * n);
                let x = self.u(o)?;
                let x = if h71_clamp { format!("min({x}, {}u)", run.map(|r| r.1).unwrap_or(0)) } else { x };
                for k in 0..n {
                    self.line(format!("s{} = bb_pcd[(({}u + {x}) >> 2) + {k}u - bb_pcd0];", d + k, first));
                    self.sgprs_used = self.sgprs_used.max(d + k + 1);
                    self.sset(d + k, S::Value);
                }
            }
        }
        Ok(())
    }

    fn pc_mubuf(&mut self, i: &Instr) -> Result<(), Error> {
        let n = match i.name { "BUFFER_LOAD_DWORD" => 1, "BUFFER_LOAD_DWORDX2" => 2, "BUFFER_LOAD_DWORDX3" => 3, _ => 4 };
        let srsrc = i.bits(52, 48) * 4;
        let (vaddr, vdata, inst) = (i.bits(39, 32), i.bits(47, 40), i.bits(11, 0));
        let (offen, idxen, lds, tfe) = (i.bits(12, 12), i.bits(13, 13), i.bits(16, 16), i.bits(55, 55));
        let a = self.pc_pair(srsrc)?;
        let (S::Const(num), S::Const(w3)) = (self.s[srsrc as usize + 2].clone(), self.s[srsrc as usize + 3].clone()) else {
            return err(format!("{} through a code-address V# whose dwords 2-3 are not constants is not written yet", i.name));
        };
        let fmt = (w3 >> 12) & 0x7F;
        if w3 & 0xFFF != 0xFAC || !matches!(fmt, 20 | 21 | 22) || (w3 >> 23) & 1 != 0 || (w3 >> 28) & 3 != 3 || w3 >> 30 != 0 {
            return err(format!("{} through a code-address V# with dword 3 {w3:#x} is not written yet", i.name));
        }
        if idxen != 0 || lds != 0 || tfe != 0 || konst(i.src(63, 56)) != Some(0) {
            return err(format!("{} through a code-address V# with an index, LDS, TFE or an SGPR offset is not written yet", i.name));
        }
        if inst % 4 != 0 || num % 4 != 0 {
            return err(format!("{} through a code-address V# with offset {inst} and num_records {num} (not whole dwords) is not written yet", i.name));
        }
        let with_inst = std::env::var_os("BLACKBEBE_H23_OFF").is_none();
        let (voff, max, checked) = if offen == 1 {
            let k = self.here(i).ok_or_else(|| Error(format!("{}: no index", i.name)))?;
            match self.bound(k, Reg::V(vaddr), 0) {
                Some((m, z)) if z >= 2 && inst as u64 + m + 4 * n as u64 <= num as u64 => (Some(self.vgpr(vaddr)), m, false),
                Some((_, z)) if z >= 2 && (inst == 0 || with_inst) => (Some(self.vgpr(vaddr)), (num as u64).saturating_sub(inst as u64 + 4 * n as u64), true),
                Some((m, z)) if z >= 2 => return err(format!("{} through a code-address V# may read past num_records {num} (offset {inst} + up to {m}): not written yet", i.name)),
                _ => return err(format!("{} through a code-address V# with a VGPR offset not proved dword-aligned by the code before it is not written yet", i.name)),
            }
        } else {
            (None, 0, false)
        };
        if !checked && inst as u64 + max + 4 * n as u64 > num as u64 {
            return err(format!("{} through a code-address V# reads past num_records {num}: not written yet", i.name));
        }
        let first = a as u64 + inst as u64;
        let end = if checked { a as u64 + num as u64 } else { first + max + 4 * n as u64 };
        if a % 4 != 0 || end > self.h4.len() as u64 {
            return err(format!("{} reads outside the shader's code bytes: not written yet", i.name));
        }
        if end <= first {
            return err(format!("{} through a code-address V# with num_records {num} and offset {inst} (nothing in range) is not written yet", i.name));
        }
        self.h4.use_range(first as u32, end as u32);
        for k in 0..n {
            let v = self.vgpr(vdata + k);
            match &voff {
                Some(o) if checked => {
                    let lim = (num as i64) - inst as i64 - 4 * (k as i64 + 1);
                    let ok = if lim < 0 { "false".to_string() } else { format!("({o} <= {lim}u)") };
                    let t = format!("o{}_{k}", i.at);
                    self.line(format!("bool {t} = {ok};"));
                    self.line(format!("{v} = {t} ? bb_pcd[{t} ? ((({}u + {o}) >> 2) - bb_pcd0) : 0u] : 0u;", first + 4 * k as u64));
                }
                Some(o) => self.line(format!("{v} = bb_pcd[(({}u + {o}) >> 2) - bb_pcd0];", first + 4 * k as u64)),
                None => self.line(format!("{v} = bb_pcd[{}u - bb_pcd0];", (first + 4 * k as u64) / 4)),
            }
        }
        Ok(())
    }

    pub(super) fn d16_pack(&mut self, t: &str, vdata: u32, dmask: u32, index: &super::Index) -> Result<(), Error> {
        if super::is_run(index) {
            return err("IMAGE_LOAD with D16 at a run-time descriptor address (the view's format is not checked there) is not written yet".into());
        }
        let comps: Vec<char> = (0..4).filter(|c| dmask >> c & 1 == 1).map(|c| ['x', 'y', 'z', 'w'][c as usize]).collect();
        for (k, pair) in comps.chunks(2).enumerate() {
            let v = self.vgpr(vdata + k as u32);
            let lo = format!("bb_f16_rne({t}.{})", pair[0]);
            match pair.get(1) {
                Some(c) => self.line(format!("{v} = {lo} | (bb_f16_rne({t}.{c}) << 16);")),
                None => self.line(format!("{v} = ({v} & 0xFFFF0000u) | {lo};")),
            }
        }
        Ok(())
    }
}

pub(super) const H16_HLSL: &str = "uint bb_h16(float f) { uint x = asuint(f); uint s = (x >> 16) & 0x8000u; uint e = (x >> 23) & 0xFFu; uint m = x & 0x7FFFFFu; if (e == 0xFFu) return s | 0x7C00u | (m >> 13) | ((m != 0u && (m >> 13) == 0u) ? 1u : 0u); if (e >= 113u) return s | ((e - 112u) << 10) | (m >> 13); if (e >= 103u) return s | ((m | 0x800000u) >> (126u - e)); return s; }\n";

#[cfg(test)]
fn h16(f: f32) -> u32 {
    let x = f.to_bits();
    let s = (x >> 16) & 0x8000;
    let e = (x >> 23) & 0xFF;
    let m = x & 0x7F_FFFF;
    if e == 0xFF {
        return s | 0x7C00 | (m >> 13) | if m != 0 && (m >> 13) == 0 { 1 } else { 0 };
    }
    if e >= 113 {
        return s | ((e - 112) << 10) | (m >> 13);
    }
    if e >= 103 {
        return s | ((m | 0x80_0000) >> (126 - e));
    }
    s
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate_compute, translate_exports_wave, with_code, Stage};

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn dxc(h: &str, profile: &str, name: &str) {
        let dir = std::env::temp_dir().join(format!("bb_h4_{name}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("t.hlsl");
        std::fs::write(&f, h).unwrap();
        let out = std::process::Command::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe").args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021"]).arg(&f).arg("-Fo").arg(dir.join("t.dxil")).output().unwrap();
        assert!(out.status.success(), "{}\n{h}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn h16_round_trips_every_half() {
        for h in 0u32..0x10000 {
            let e = (h >> 10) & 0x1F;
            let m = h & 0x3FF;
            let s = if h & 0x8000 != 0 { -1.0f64 } else { 1.0 };
            let f = match e {
                0 => (s * m as f64 * 2f64.powi(-24)) as f32,
                31 if m == 0 => (s * f64::INFINITY) as f32,
                31 => f32::from_bits((h & 0x8000) << 16 | 0x7F80_0000 | m << 13),
                _ => (s * (1.0 + m as f64 / 1024.0) * 2f64.powi(e as i32 - 15)) as f32,
            };
            assert_eq!(super::h16(f), h, "half {h:#06x}");
        }
    }

    #[test]
    fn code_loads_reject_destinations_past_vcc() {
        for (d, op) in [(108u32, 0u32), (107, 1), (106, 2), (104, 3), (96, 4)] {
            let bytes = words(&[0xBE941F00, 0xF400000A | (op << 18) | (d << 6), 0xFA000000, 0xBF810000]);
            let ins = crate::decode::decode(&bytes).unwrap();
            let e = with_code(&bytes, || translate_compute(&ins, 8 << 1 | 1 << 7, [64, 1, 1])).err().expect("special destination rejected");
            assert!(e.0.contains("into special registers"), "{d}, {op}: {}", e.0);
        }
    }

    #[test]
    fn pc_relative_constants() {
        let code = [
            0xBE9C1F00,
            0xB0260060,
            0xBEA703FF, 0x31016FAC,
            0x801CFF1C, 0x00000044,
            0xBEA4041C,
            0xD5480046, 0x020D1100,
            0x348C8C82,
            0xE0301040, 0x80094746,
            0x938DFF04, 0x00030008,
            0x8F0D820D,
            0xF4200952, 0x1A000040,
            0xBF810000,
        ];
        let mut all = code.to_vec();
        all.extend((0..24).map(|k| 0x1000 + k));
        let bytes = words(&all);
        let ins = crate::decode::decode(&bytes).unwrap();
        let t = with_code(&bytes, || translate_compute(&ins, 0x10 << 1 | 1 << 7, [64, 1, 1])).unwrap_or_else(|e| panic!("{}", e.0));
        let h = t.hlsl(0);
        assert!(h.contains("s37 = bb_pcd[((136u + (bb_bfe(bb_user(0)") && h.contains(")) >> 2) + 0u - bb_pcd0];"), "{h}");
        assert!(h.contains("v71 = bb_pcd[((136u + v70) >> 2) - bb_pcd0];"), "{h}");
        assert!(h.contains("static const uint bb_pcd0 = 34u;") && h.contains("bb_pcd[8] = { 4112u,"), "{h}");
        dxc(&h, "cs_6_6", "pc");
        assert!(translate_compute(&ins, 0x10 << 1 | 1 << 7, [64, 1, 1]).is_err());
        let mut wide = all.clone();
        wide[13] = 0x00040008;
        let b2 = words(&wide);
        let i2 = crate::decode::decode(&b2).unwrap();
        assert!(with_code(&b2, || translate_compute(&i2, 0x10 << 1 | 1 << 7, [64, 1, 1])).is_err());
        let mut fixed = all.clone();
        fixed[16] = 0xFA000044;
        let b3 = words(&fixed);
        let i3 = crate::decode::decode(&b3).unwrap();
        let h3 = with_code(&b3, || translate_compute(&i3, 0x10 << 1 | 1 << 7, [64, 1, 1])).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h3.contains("s37 = 4113u;"), "{h3}");
    }

    #[test]
    fn wave32_cselect_all_or_none() {
        let code = words(&[
            0xBF0C910A,
            0x852B80C1,
            0x7C020280,
            0x882B2B6A,
            0xD501_0002, 0x00AD_E480,
            0xF800180F, 0x02020202,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&code).unwrap();
        let h = translate_exports_wave(Stage::Pixel, &ins, &[], None, Some(true)).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("scc != 0u ? true : false;"), "{h}");
        dxc(&h, "ps_6_6", "aon");
        assert!(translate_exports_wave(Stage::Pixel, &ins, &[], None, Some(false)).is_err());
    }

    #[test]
    fn d16_image_load() {
        let code = words(&[
            0xBE850380,
            0xF40C0202, 0xFA000000,
            0xF0001700, 0x80020400,
            0xBF810000,
        ]);
        let ins = crate::decode::decode(&code).unwrap();
        let t = translate_compute(&ins, 0x10 << 1 | 1 << 7, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        assert!(t.resources.iter().any(|r| matches!(r, crate::translate::Resource::TableImage { d16: true, uav: false, dim: 0, .. })));
        let h = t.hlsl(0);
        assert!(h.contains("v4 = bb_f16_rne(c12.x) | (bb_f16_rne(c12.y) << 16);") && h.contains("v5 = (v5 & 0xFFFF0000u) | bb_f16_rne(c12.z);"), "{h}");
        dxc(&h, "cs_6_6", "d16");
    }
}
