
use super::{err, Error, Stage, Tx};
use crate::decode::{Format, Instr, Operand};
use std::collections::BTreeMap;

fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H60_OFF").as_deref() == Ok("1"))
}

thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Lo64,
    Low2,
    Mixed,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Tag {
    kind: Kind,
    lanes: Vec<Option<u32>>,
    clean: Vec<u32>,
}

pub(super) type Tags = BTreeMap<u32, Tag>;

#[derive(Clone, Debug, Default)]
pub(super) struct H60 {
    pub(super) tags: Tags,
    pending: Vec<(u32, Kind)>,
    acc: Vec<(usize, u32)>,
}

fn constant(o: Operand) -> Option<u32> {
    match o {
        Operand::Int(v) => Some(v as u32),
        Operand::Literal(v) => Some(v),
        _ => None,
    }
}

fn class_of(u: u32, f16: bool) -> u32 {
    let (e, f, s, emax, q) = if f16 { ((u >> 10) & 0x1F, u & 0x3FF, (u >> 15) & 1, 31, 0x200) } else { ((u >> 23) & 0xFF, u & 0x7FFFFF, u >> 31, 255, 0x400000) };
    if e == emax {
        if f != 0 {
            if f & q != 0 { 1 } else { 0 }
        } else if s != 0 {
            2
        } else {
            9
        }
    } else if e == 0 {
        match (f == 0, s != 0) {
            (true, true) => 5,
            (true, false) => 6,
            (false, true) => 4,
            (false, false) => 7,
        }
    } else if s != 0 {
        3
    } else {
        8
    }
}

impl Tx {
    fn h60_live(&self) -> bool {
        !off() && self.stage == Stage::Pixel
    }

    fn h60_lanes(&self) -> Option<u32> {
        if self.masked && !self.ex_poison { self.ex_id } else { None }
    }

    pub(super) fn h60_mbcnt(&mut self, i: &Instr) -> Result<bool, Error> {
        if !self.h60_live() || !matches!(i.format, Format::Vop3a | Format::Vop3b) {
            return Ok(false);
        }
        let (a, b, d) = (i.src(40, 32), i.src(49, 41), i.bits(7, 0));
        if a != Operand::Int(-1) || i.bits(15, 8) != 0 || i.bits(63, 59) != 0 {
            return Ok(false);
        }
        if !self.loops.is_empty() {
            return err(format!("{} in a pixel shader inside a loop is not written yet (H60: its marks are made outside loops)", i.name));
        }
        let qpos = "((uint(input.pos.x) & 1u) | ((uint(input.pos.y) & 1u) << 1u))";
        let v = self.vgpr(d);
        match i.name {
            "V_MBCNT_LO_U32_B32" => {
                if matches!(b, Operand::Vgpr(n) if self.h60.tags.contains_key(&(n as u32))) {
                    return err(format!("{} of a register holding a quad position is not written yet", i.name));
                }
                let y = self.u(b)?;
                self.line(format!("{v} = {y} + {qpos};"));
                self.h60.pending.push((d, if self.wave32 { Kind::Low2 } else { Kind::Lo64 }));
            }
            "V_MBCNT_HI_U32_B32" => {
                let Operand::Vgpr(n) = b else { return Ok(false) };
                if self.wave32 || self.h60.tags.get(&(n as u32)).map(|t| t.kind) != Some(Kind::Lo64) {
                    return Ok(false);
                }
                let y = self.u(b)?;
                self.line(format!("{v} = {y};"));
                self.h60.pending.push((d, Kind::Low2));
            }
            _ => return Ok(false),
        }
        self.cur_uniform = false;
        Ok(true)
    }

    pub(super) fn h60_reads(&mut self, i: &Instr) -> Result<(), Error> {
        if self.h60.tags.is_empty() || !self.rename.is_empty() {
            return Ok(());
        }
        let u = super::h30::uses(i);
        let mut reads: Vec<u32> = u.reads.clone();
        reads.extend(u.bary);
        for r in reads {
            let Some(t) = self.h60.tags.get(&r).cloned() else { continue };
            if let Some(x) = self.h60_lanes() {
                if t.clean.iter().any(|c| *c == x || self.mask_within(x, *c)) {
                    continue;
                }
            }
            let why = match self.h60_allowed(i, r, &t) {
                Ok(()) => continue,
                Err(w) => w,
            };
            return err(format!("{} reads v{r}, which holds a pixel's quad position (V_MBCNT) exact only in its bits 0 and 1: {why}: not written yet", i.name));
        }
        Ok(())
    }

    fn h60_allowed(&mut self, i: &Instr, r: u32, t: &Tag) -> Result<(), &'static str> {
        let me = Operand::Vgpr(r as u8);
        let vop3 = matches!(i.format, Format::Vop3a | Format::Vop3b);
        let ext = matches!(i.format, Format::Vop1 | Format::Vop2 | Format::Vopc) && matches!(i.bits(8, 0), 233 | 234 | 249 | 250);
        if ext {
            return Err("a DPP / SDWA form");
        }
        let (a, b, c) = match i.format {
            Format::Vop2 | Format::Vopc => (i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as u8), Operand::Null),
            Format::Vop1 => (i.src(8, 0), Operand::Null, Operand::Null),
            _ if vop3 => (i.src(40, 32), i.src(49, 41), i.src(58, 50)),
            _ => return Err("a memory, image or export instruction"),
        };
        if vop3 && (i.bits(10, 8) != 0 || i.bits(63, 59) != 0 || i.bits(15, 15) != 0) {
            return Err("a VOP3 form with modifiers");
        }
        match t.kind {
            Kind::Lo64 => {
                if i.name == "V_MBCNT_HI_U32_B32" && vop3 && a == Operand::Int(-1) && b == me && !self.wave32 {
                    return Ok(());
                }
                Err("a wave64 V_MBCNT_LO result read other than by its V_MBCNT_HI")
            }
            Kind::Mixed => Err("lanes of both halves of a wave64 count"),
            Kind::Low2 => match i.name {
                "V_AND_B32" => {
                    let other = if a == me { b } else { a };
                    match constant(other) {
                        Some(k) if k <= 3 && (a == me) != (b == me) => Ok(()),
                        _ => Err("an AND keeping bits above 1"),
                    }
                }
                "V_BFE_U32" | "V_BFE_I32" if vop3 && a == me && b != me && c != me => match (constant(b), constant(c)) {
                    (Some(o), Some(w)) if (o & 31) + (w & 31) <= 2 => Ok(()),
                    _ => Err("a bit field beyond bits 0 and 1"),
                },
                "V_CMP_CLASS_F32" | "V_CMP_CLASS_F16" | "V_CMPX_CLASS_F32" | "V_CMPX_CLASS_F16" if b == me && a != me => {
                    let f16 = i.name.ends_with("F16");
                    match constant(a) {
                        Some(k) if class_of(if f16 { k & 0xFFFF } else { k }, f16) <= 1 => Ok(()),
                        _ => Err("a class test reading a mask bit above 1"),
                    }
                }
                "V_ADD_NC_U32" | "V_SUB_NC_U32" | "V_SUBREV_NC_U32" if matches!(i.format, Format::Vop2) || vop3 => {
                    if !self.loops.is_empty() {
                        return Err("a sum made inside a loop");
                    }
                    let d = if vop3 { i.bits(7, 0) } else { i.bits(24, 17) };
                    if !self.h60.pending.iter().any(|(x, _)| *x == d) {
                        self.h60.pending.push((d, Kind::Low2));
                    }
                    Ok(())
                }
                _ => Err("an instruction that may read its bits above 1"),
            },
        }
    }

    pub(super) fn h60_after(&mut self, i: &Instr, ok: bool) {
        if !self.rename.is_empty() {
            return;
        }
        if !ok {
            self.h60.pending.clear();
            return;
        }
        if !self.h60.tags.is_empty() {
            let whole = super::h30::uses(i).whole;
            let e = self.h60_lanes();
            for d in whole {
                let Some(t) = self.h60.tags.get(&d) else { continue };
                let covered = !self.masked || t.lanes.iter().all(|m| match (m, e) {
                    (Some(m), Some(e)) => *m == e || self.mask_within(*m, e),
                    _ => false,
                });
                if covered {
                    self.h60.tags.remove(&d);
                } else if let Some(e) = e {
                    let t = self.h60.tags.get_mut(&d).unwrap();
                    if !t.clean.contains(&e) {
                        t.clean.push(e);
                    }
                }
            }
        }
        let lanes = self.h60_lanes();
        for (d, k) in std::mem::take(&mut self.h60.pending) {
            match self.h60.tags.get_mut(&d) {
                Some(t) => {
                    if t.kind != k {
                        t.kind = Kind::Mixed;
                    }
                    if !t.lanes.contains(&lanes) {
                        t.lanes.push(lanes);
                    }
                    t.clean.clear();
                }
                None => {
                    self.h60.tags.insert(d, Tag { kind: k, lanes: vec![lanes], clean: Vec::new() });
                }
            }
        }
    }

    pub(super) fn h60_andn2(&mut self, op: &str, a: Operand, fx: &super::MaskFacts, fy: &super::MaskFacts, f: &mut super::MaskFacts) {
        if off() || op != "S_ANDN2" || f.split.is_some() || f.known.is_some() || fx.known.is_some() || fy.known.is_some() {
            return;
        }
        let Some((e, u)) = fy.split else { return };
        let Some(w) = self.mask_id(a) else { return };
        if self.mfacts[w as usize].known.is_some() || !(w == e || self.mask_within(w, e)) {
            return;
        }
        let nu = self.new_mask(true);
        self.line(format!("lm{nu} = !lm{u};"));
        f.split = Some((w, nu));
    }

    pub(super) fn h60_or_accumulate(&mut self, op: &str, d: u32, a: Operand, b: Operand, mark: usize) {
        if off() || op != "S_OR" || self.loops.is_empty() || !self.masked || self.ex_poison {
            return;
        }
        let Some(e) = self.ex_id else { return };
        let me = |o: Operand| matches!(o, Operand::Sgpr(n) if n as u32 == d) || (d == 106 && o == Operand::VccLo);
        let other = if me(a) && !me(b) { b } else if me(b) && !me(a) { a } else { return };
        let Some(w) = self.mask_id(other) else { return };
        if self.mfacts[w as usize].known.is_some() || !(w == e || self.mask_within(w, e)) {
            return;
        }
        let n = self.swrites.len();
        let width = if self.wave32 { 1 } else { 2 };
        for p in mark.min(n)..n {
            let r = self.swrites[p];
            if r >= d && r < d + width {
                self.h60.acc.push((p, r));
            }
        }
    }

    pub(super) fn h60_logged(&mut self, p: usize) {
        if !self.h60.acc.is_empty() {
            self.h60.acc.retain(|(q, _)| *q < p);
        }
    }

    pub(super) fn h60_keep(&self, wmark: usize) -> Vec<usize> {
        if off() {
            return Vec::new();
        }
        let log = &self.swrites[wmark.min(self.swrites.len())..];
        let mut regs: Vec<u32> = log.to_vec();
        regs.sort();
        regs.dedup();
        regs.into_iter()
            .filter(|&r| r < 999 && (r as usize) < self.s.len() && matches!(self.s[r as usize], super::S::Mask(_) | super::S::MaskHi(_)))
            .filter(|&r| log.iter().enumerate().filter(|(_, x)| **x == r).all(|(k, _)| self.h60.acc.contains(&(wmark + k, r))))
            .map(|r| r as usize)
            .collect()
    }

    pub(super) fn h60_join(paths: &[Tags]) -> Tags {
        let mut out = Tags::new();
        for p in paths {
            for (r, t) in p {
                match out.get_mut(r) {
                    Some(o) => {
                        if o.kind != t.kind {
                            o.kind = Kind::Mixed;
                        }
                        for l in &t.lanes {
                            if !o.lanes.contains(l) {
                                o.lanes.push(*l);
                            }
                        }
                        o.clean.retain(|c| t.clean.contains(c));
                    }
                    None => {
                        out.insert(*r, t.clone());
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate_exports_wave, Stage};

    fn ps(w: &[u32], wave32: bool) -> Result<String, String> {
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        translate_exports_wave(Stage::Pixel, &ins, &[(11, 0)], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(wave32)).map(|t| t.hlsl(2)).map_err(|e| e.0)
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h60_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    const END: [u32; 4] = [
        0xF800180F, 0x03020100,
        0xBF810000,
        0xBF800000,
    ];

    fn with_end(mut w: Vec<u32>) -> Vec<u32> {
        w.extend(END);
        w
    }

    fn title32() -> Vec<u32> {
        vec![
            0xD7650006, 0x000012C1,
            0x36160C81,
            0xD548000D, 0x02050306,
            0x7D1E0CFF, 0x00007C01,
            0x7D100CC1,
            0x7E000D0B,
            0x7E020D0D,
            0xD5010002, 0x01A9E480,
            0x7E060280,
        ]
    }

    #[test]
    fn quad_position_bits_0_and_1_in_wave32() {
        let w = with_end(title32());
        let h = ps(&w, true).unwrap();
        assert!(h.contains("(uint(input.pos.x) & 1u) | ((uint(input.pos.y) & 1u) << 1u)"), "{h}");
        compiles("w32", &h);
        let e = super::without(|| ps(&w, true)).unwrap_err();
        assert!(e.contains("outside a compute shader"), "{e}");
    }

    #[test]
    fn quad_position_in_wave64() {
        let w = with_end(vec![
            0xD7650005, 0x000100C1,
            0xD7660005, 0x00020AC1,
            0x4A0A0A09,
            0x36000A81,
            0xD5480001, 0x02050305,
            0x7E040280, 0x7E060280,
        ]);
        let h = ps(&w, false).unwrap();
        compiles("w64", &h);
        let e = ps(&with_end(vec![0xD7650005, 0x000100C1, 0x36000A81, 0x7E020280, 0x7E040280, 0x7E060280]), false).unwrap_err();
        assert!(e.contains("V_MBCNT_HI"), "{e}");
    }

    #[test]
    fn other_bits_read_are_refused() {
        let mut w = title32();
        w[2] = 0x36160C84;
        let e = ps(&with_end(w), true).unwrap_err();
        assert!(e.contains("quad position"), "{e}");
        let mut w = title32();
        w[4] = 0x02090306;
        let e = ps(&with_end(w), true).unwrap_err();
        assert!(e.contains("quad position"), "{e}");
        let mut w = title32();
        w[7] = 0x7D100CF2;
        let e = ps(&with_end(w), true).unwrap_err();
        assert!(e.contains("quad position"), "{e}");
        let mut w = title32();
        w[8] = 0x7E000D06;
        let e = ps(&with_end(w), true).unwrap_err();
        assert!(e.contains("quad position"), "{e}");
    }

    #[test]
    fn writes_clear_the_mark_only_in_every_marked_lane() {
        let mut w = vec![0xD7650006, 0x000012C1];
        w.extend([0xD404006A, 0x0001E409 , 0xBE8C3C6A , 0x7E0C0280 , 0xBEFE030C ]);
        w.extend([0x7E000D06 , 0x7E020280, 0x7E040280, 0x7E060280]);
        let e = ps(&with_end(w.clone()), true).unwrap_err();
        assert!(e.contains("quad position"), "{e}");
        let mut w3 = vec![0x7E000280 , 0xD7650006, 0x000012C1, 0xD404006A, 0x0001E409, 0xBE8C3C6A, 0x7E0C0280];
        w3.extend([0x7E000D06 , 0xBEFE030C, 0x7E020280, 0x7E040280, 0x7E060280]);
        let h = ps(&with_end(w3), true).unwrap();
        compiles("clean", &h);
        let mut w2 = vec![0xD7650006, 0x000012C1, 0x7E0C0280];
        w2.extend([0x7E000D06, 0x7E020280, 0x7E040280, 0x7E060280]);
        let h = ps(&with_end(w2), true).unwrap();
        compiles("cleared", &h);
    }

    fn corpus_ps(n: &str) -> Option<Result<String, String>> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/corpus");
        let dir = if dir.exists() { dir } else { std::path::PathBuf::from("runs/corpus") };
        let (Ok(code), Ok(packet), Ok(meta)) = (std::fs::read(dir.join(format!("{n}_ps_isa.bin"))), std::fs::read(dir.join(format!("{n}_sg_packet.bin"))), std::fs::read(dir.join(format!("{n}_ps_isameta.bin")))) else { return None };
        let packet: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let e = crate::translate::packet_exports(&packet);
        let ins = crate::decode::decode(&code).unwrap();
        Some(crate::translate::with_code(&code, || translate_exports_wave(Stage::Pixel, &ins, &crate::translate::user_layout(&meta), e, crate::translate::packet_ps_wave32(&packet))).map(|t| t.hlsl(8)).map_err(|e| e.0))
    }

    fn andn2(x_is_exec: bool) -> Vec<u32> {
        let mut w = vec![
            0xBE8C037E,
            0xC8640700, 0xC8650701,
            0x7C0832F2,
            0x877E7E6A,
        ];
        let tail = [
            0xD40D002C, 0x00010009,
            if x_is_exec { 0x8A372C7E } else { 0x8A372C0C },
            0x930BFDF2,
            0x7E00020B,
            0x7E020319,
        ];
        w.push(0xBF880000 | (tail.len() as u32 + 2));
        w.extend(tail);
        with_end(w)
    }

    #[test]
    fn exec_and_not_a_test_of_a_uniform_value_under_a_wider_exec() {
        let w = andn2(true);
        let h = ps(&w, true).unwrap();
        compiles("andn2", &h);
        let e = super::without(|| ps(&w, true)).unwrap_err();
        assert!(e.contains("SCC of a lane mask"), "{e}");
        let e = ps(&andn2(false), true).unwrap_err();
        assert!(e.contains("SCC of a lane mask"), "{e}");
    }

    #[test]
    fn pipeline_020787_mask_accumulated_in_the_divergent_loop() {
        let Some(r) = corpus_ps("020787") else { return };
        if let Err(e) = r {
            assert!(!e.contains("+0x1438"), "{e}");
        }
        let e = super::without(|| corpus_ps("020787")).unwrap().unwrap_err();
        assert!(e.contains("+0x1438") && e.contains("s10 holds Diverged"), "{e}");
    }

    #[test]
    fn pipeline_020779_past_the_quad_position() {
        let Some(r) = corpus_ps("020779") else { return };
        if let Err(e) = r {
            assert!(!e.contains("+0x518c") && !e.contains("+0x57c4") && !e.contains("+0x57d4"), "{e}");
        }
    }
}
