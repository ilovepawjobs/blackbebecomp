
use crate::opcodes;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Sop2,
    Sopk,
    Sop1,
    Sopc,
    Sopp,
    Smem,
    Vop2,
    Vop1,
    Vopc,
    Vop3a,
    Vop3b,
    Vop3p,
    Vintrp,
    Ds,
    Mtbuf,
    Mubuf,
    Mimg,
    Flat,
    Global,
    Scratch,
    Exp,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Operand {
    Sgpr(u8),
    VccLo,
    VccHi,
    Ttmp(u8),
    M0,
    Null,
    ExecLo,
    ExecHi,
    Int(i32),
    Float(f32),
    Vccz,
    Execz,
    Scc,
    Literal(u32),
    Vgpr(u8),
    Special(u16),
}

pub fn operand(code: u16, literal: Option<u32>) -> Operand {
    match code {
        0..=105 => Operand::Sgpr(code as u8),
        106 => Operand::VccLo,
        107 => Operand::VccHi,
        108..=123 => Operand::Ttmp((code - 108) as u8),
        124 => Operand::M0,
        125 => Operand::Null,
        126 => Operand::ExecLo,
        127 => Operand::ExecHi,
        128 => Operand::Int(0),
        129..=192 => Operand::Int(code as i32 - 128),
        193..=208 => Operand::Int(-(code as i32 - 192)),
        240 => Operand::Float(0.5),
        241 => Operand::Float(-0.5),
        242 => Operand::Float(1.0),
        243 => Operand::Float(-1.0),
        244 => Operand::Float(2.0),
        245 => Operand::Float(-2.0),
        246 => Operand::Float(4.0),
        247 => Operand::Float(-4.0),
        248 => Operand::Float(0.159_154_94),
        251 => Operand::Vccz,
        252 => Operand::Execz,
        253 => Operand::Scc,
        255 => Operand::Literal(literal.unwrap_or(0)),
        256..=511 => Operand::Vgpr((code - 256) as u8),
        _ => Operand::Special(code),
    }
}

#[derive(Clone, Debug)]
pub struct Instr {
    pub at: usize,
    pub format: Format,
    pub op: u16,
    pub name: &'static str,
    pub words: Vec<u32>,
}

impl Instr {
    pub fn bits(&self, hi: u32, lo: u32) -> u32 {
        let v = self.words[0] as u64 | (self.words.get(1).copied().unwrap_or(0) as u64) << 32;
        ((v >> lo) & ((1u64 << (hi - lo + 1)) - 1)) as u32
    }

    pub fn literal(&self) -> Option<u32> {
        let base = match self.format {
            Format::Vop3a | Format::Vop3b | Format::Vop3p => 2,
            _ => 1,
        };
        self.words.get(base).copied()
    }

    pub fn src(&self, hi: u32, lo: u32) -> Operand {
        operand(self.bits(hi, lo) as u16, self.literal())
    }
}

#[derive(Debug)]
pub struct Error {
    pub at: usize,
    pub word: u32,
    pub what: String,
}

fn name(table: &'static [(u16, &'static str)], op: u16) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == op).map(|(_, n)| *n)
}

fn vop3_name(op: u16) -> Option<&'static str> {
    if let Some(n) = name(opcodes::VOP3A, op).or_else(|| name(opcodes::VOP3B, op)) {
        return Some(n);
    }
    match op {
        0..=255 => name(opcodes::VOPC, op),
        256..=383 => name(opcodes::VOP2, op - 256),
        384..=511 => name(opcodes::VOP1, op - 384),
        _ => None,
    }
    .or_else(|| name(EXTRA_VOP3, op))
    .or_else(|| if (256..=383).contains(&op) { name(EXTRA_VOP2, op - 256) } else { None })
}

const EXTRA_VOP3: &[(u16, &str)] = &[(321, "V_MAD_F32")];

const EXTRA_VOP2: &[(u16, &str)] = &[(31, "V_MAC_F32"), (33, "V_MADAK_F32")];

fn is_vop3b(n: &str) -> bool {
    opcodes::VOP3B.iter().any(|(_, m)| *m == n)
}

pub fn decode(code: &[u8]) -> Result<Vec<Instr>, Error> {
    let w: Vec<u32> = code.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    let b = |hi: u32, lo: u32, v: u32| if hi - lo == 31 { v } else { (v >> lo) & ((1u32 << (hi - lo + 1)) - 1) };
    while i < w.len() {
        let a = w[i];
        let err = |what: String| Error { at: i * 4, word: a, what };
        let lit_if = |codes: &[u32]| codes.iter().any(|c| *c == 255);
        let (format, op, n): (Format, u16, usize);
        let mut nm: Option<&'static str>;
        if b(31, 23, a) == 0b1_0111_1111 {
            format = Format::Sopp;
            op = b(22, 16, a) as u16;
            nm = name(opcodes::SOPP, op);
            n = 1;
        } else if b(31, 23, a) == 0b1_0111_1110 {
            format = Format::Sopc;
            op = b(22, 16, a) as u16;
            nm = name(opcodes::SOPC, op);
            n = 1 + lit_if(&[b(7, 0, a), b(15, 8, a)]) as usize;
        } else if b(31, 23, a) == 0b1_0111_1101 {
            format = Format::Sop1;
            op = b(15, 8, a) as u16;
            nm = name(opcodes::SOP1, op);
            n = 1 + lit_if(&[b(7, 0, a)]) as usize;
        } else if b(31, 28, a) == 0b1011 {
            format = Format::Sopk;
            op = b(27, 23, a) as u16;
            nm = name(opcodes::SOPK, op);
            n = if nm == Some("S_SETREG_IMM32_B32") { 2 } else { 1 };
        } else if b(31, 30, a) == 0b10 {
            format = Format::Sop2;
            op = b(29, 23, a) as u16;
            nm = name(opcodes::SOP2, op);
            n = 1 + lit_if(&[b(7, 0, a), b(15, 8, a)]) as usize;
        } else if b(31, 26, a) == 0b11_1101 {
            format = Format::Smem;
            op = b(25, 18, a) as u16;
            nm = name(opcodes::SMEM, op);
            n = 2;
        } else if b(31, 25, a) == 0b011_1111 || b(31, 25, a) == 0b011_1110 || b(31, 31, a) == 0 {
            let s0 = b(8, 0, a);
            let extra = matches!(s0, 233 | 234 | 249 | 250) as usize;
            if b(31, 25, a) == 0b011_1111 {
                format = Format::Vop1;
                op = b(16, 9, a) as u16;
                nm = name(opcodes::VOP1, op);
            } else if b(31, 25, a) == 0b011_1110 {
                format = Format::Vopc;
                op = b(24, 17, a) as u16;
                nm = name(opcodes::VOPC, op);
            } else {
                format = Format::Vop2;
                op = b(30, 25, a) as u16;
                nm = name(opcodes::VOP2, op).or_else(|| name(EXTRA_VOP2, op));
            }
            let mk = matches!(nm, Some("V_FMAMK_F32" | "V_FMAAK_F32" | "V_FMAMK_F16" | "V_FMAAK_F16" | "V_MADAK_F32"));
            n = 1 + (extra | (s0 == 255) as usize | mk as usize).min(1);
        } else if b(31, 26, a) == 0b11_0101 {
            op = b(25, 16, a) as u16;
            nm = vop3_name(op);
            format = if nm.is_some_and(is_vop3b) { Format::Vop3b } else { Format::Vop3a };
            let c = w.get(i + 1).copied().unwrap_or(0);
            n = 2 + lit_if(&[b(8, 0, c), b(17, 9, c), b(26, 18, c)]) as usize;
        } else if b(31, 26, a) == 0b11_0011 {
            format = Format::Vop3p;
            op = b(22, 16, a) as u16;
            nm = name(opcodes::VOP3P, op);
            let c = w.get(i + 1).copied().unwrap_or(0);
            n = 2 + lit_if(&[b(8, 0, c), b(17, 9, c), b(26, 18, c)]) as usize;
        } else if b(31, 26, a) == 0b11_0010 {
            format = Format::Vintrp;
            op = b(17, 16, a) as u16;
            nm = name(opcodes::VINTRP, op);
            n = 1;
        } else if b(31, 26, a) == 0b11_0110 {
            format = Format::Ds;
            op = b(25, 18, a) as u16;
            nm = name(opcodes::DS, op);
            n = 2;
        } else if b(31, 26, a) == 0b11_1000 {
            format = Format::Mubuf;
            op = b(25, 18, a) as u16;
            nm = name(opcodes::MUBUF, op);
            n = 2;
        } else if b(31, 26, a) == 0b11_1010 {
            format = Format::Mtbuf;
            let c = w.get(i + 1).copied().unwrap_or(0);
            op = (b(18, 16, a) | (b(21, 21, c) << 3)) as u16;
            nm = name(opcodes::MTBUF, op);
            n = 2;
        } else if b(31, 26, a) == 0b11_1100 {
            format = Format::Mimg;
            op = (b(24, 18, a) | (b(0, 0, a) << 7)) as u16;
            nm = name(opcodes::MIMG, op);
            n = 2 + b(2, 1, a) as usize;
        } else if b(31, 26, a) == 0b11_0111 {
            op = b(24, 18, a) as u16;
            let (f, t) = match b(15, 14, a) {
                0 => (Format::Flat, opcodes::FLAT),
                1 => (Format::Scratch, opcodes::SCRATCH),
                2 => (Format::Global, opcodes::GLOBAL),
                s => return Err(err(format!("FLAT segment {s} is not in the guide"))),
            };
            format = f;
            nm = name(t, op);
            n = 2;
        } else if b(31, 26, a) == 0b11_1110 {
            format = Format::Exp;
            op = 0;
            nm = Some("EXP");
            n = 2;
        } else {
            return Err(err("no RDNA 2 format has this encoding".into()));
        }
        let Some(name) = nm.take() else { return Err(err(format!("{format:?} opcode {op} is not in the guide"))) };
        if i + n > w.len() {
            return Err(err(format!("{name} runs past the end")));
        }
        out.push(Instr { at: i * 4, format, op, name, words: w[i..i + n].to_vec() });
        i += n;
        if name == "S_ENDPGM" || name == "S_CODE_END" {
            return Ok(out);
        }
    }
    Err(Error { at: code.len(), word: 0, what: "no S_ENDPGM".into() })
}
