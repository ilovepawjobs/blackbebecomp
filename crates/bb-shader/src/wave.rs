
use super::{err, Error, MDef, MaskFacts, Stage, Tx, S};
use crate::decode::{Format, Instr, Operand};

pub(super) const SREGS: usize = 255;
pub(super) const SLOT_BASE: usize = 128;

impl Tx {
    fn group_threads(&self) -> u32 {
        self.numthreads.iter().product()
    }

    fn wave_width(&self) -> u32 {
        if self.wave32 { 32 } else { 64 }
    }

    pub(super) fn console_lane(&self) -> String {
        format!("(bb_gidx % {}u)", self.wave_width())
    }

    pub(super) fn pc_lanes(&mut self, what: &str) -> Result<(), Error> {
        if self.stage != Stage::Compute {
            return err(format!("{what} outside a compute shader is not written yet"));
        }
        let t = self.group_threads();
        if t % 32 != 0 {
            return err(format!("{what} in a group of {t} threads (not whole waves of 32 lanes) is not written yet"));
        }
        if self.divergent_here() {
            return err(format!("{what} in a loop that lanes leave at different passes (the PC's threads there are divergent) is not written yet"));
        }
        self.wave_lanes = true;
        Ok(())
    }

    pub(super) fn mov64_from_vcc(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        if d >= 106 {
            return err(format!("S_MOV_B64 from VCC into special register {d} is not written yet"));
        }
        let (lo, hi) = (self.s[106].clone(), self.s[107].clone());
        if self.h47_mov64_vcc(&lo, &hi) {
            return self.mov64_values(d, 106, &lo, &hi);
        }
        let carried = |v: &S| !matches!(v, S::Value | S::Mask(_) | S::MaskHi(_));
        if !matches!(lo, S::Mask(_) | S::MaskHi(_)) && !matches!(hi, S::Mask(_) | S::MaskHi(_)) && (lo == S::Value || hi == S::Value) {
            return self.mov64_values(d, 106, &lo, &hi);
        }
        match (&lo, &hi) {
            (S::Mask(id), S::MaskHi(h)) if id == h && !self.wave32 => self.set_mask(d, *id),
            (S::Mask(id), h) if self.wave32 && carried(h) => {
                self.set_mask(d, *id);
                self.sset(d + 1, hi.clone());
            }
            (l, h) if carried(l) && carried(h) => {
                self.sset(d, lo.clone());
                self.sset(d + 1, hi.clone());
            }
            _ => return err(format!("S_MOV_B64 from VCC holding {lo:?}:{hi:?} is not written yet")),
        }
        Ok(())
    }

    pub(super) fn vcc_value(&mut self, o: Operand) -> Result<String, Error> {
        let n = if o == Operand::VccHi { 107 } else { 106 };
        match self.s[n] {
            S::Mask(_) | S::MaskHi(_) => self.mask_bits(Operand::Sgpr(n as u8), false),
            _ => self.u(Operand::Sgpr(n as u8)),
        }
    }

    pub(super) fn saveexec_all(&self, i: &Instr) -> bool {
        matches!(i.name, "S_OR_SAVEEXEC_B64" | "S_OR_SAVEEXEC_B32") && i.name.ends_with("_B32") == self.wave32 && self.all_of(i.src(7, 0))
    }

    pub(super) fn mov64_values(&mut self, d: u32, n: u32, lo: &S, hi: &S) -> Result<(), Error> {
        for (k, v) in [(0u32, lo), (1, hi)] {
            if *v == S::Value {
                let e = self.u(Operand::Sgpr((n + k) as u8))?;
                self.line(format!("s{} = {e};", d + k));
                self.declare_s(d + k);
            } else {
                self.sset(d + k, v.clone());
            }
        }
        Ok(())
    }

    pub(super) fn wrexec(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        if i.name.ends_with("_B32") != self.wave32 {
            return err(format!("{} in {} code is not written yet", i.name, if self.wave32 { "wave32" } else { "wave64" }));
        }
        if d >= 106 && d != 126 {
            return err(format!("{} into special register {d} is not written yet", i.name));
        }
        self.ex_read()?;
        let src = i.src(7, 0);
        let (x, ux, fx) = self.mask_any(src)?;
        let ex = if self.masked { "bb_ex" } else { "true" };
        let fex = self.exec_facts();
        let (rx, rex) = (self.mref(src), self.mref(Operand::ExecLo));
        let n2 = i.name.starts_with("S_ANDN2");
        let (e, f, def) = if n2 {
            (format!("({x} && !{ex})"), MaskFacts::andn2(&fx, &fex), MDef::AndNot(rx, rex))
        } else {
            (format!("(!{x} && {ex})"), MaskFacts::andn2(&fex, &fx), MDef::AndNot(rex, rx))
        };
        let uniform = ux && (!self.masked || self.ex_uniform);
        let id = self.new_mask(uniform);
        self.mfacts[id as usize] = f.clone();
        self.mdef[id as usize] = def;
        self.line(format!("lm{id} = {e};"));
        self.set_exec_f(format!("lm{id}"), uniform, false, f)?;
        if d != 126 {
            self.set_mask(d, id);
        }
        if uniform {
            self.line("scc = bb_ex ? 1u : 0u;".into());
            self.scc_mask = Some(id);
        } else {
            self.scc_of_mask(id);
        }
        Ok(())
    }

    pub(super) fn const_lanes(&self, c: u64) -> String {
        let lane = self.console_lane();
        if self.wave32 {
            format!("(((({}u >> {lane}) & 1u) != 0u))", c as u32)
        } else {
            format!("((((({lane}) < 32u ? {}u : {}u) >> (({lane}) & 31u)) & 1u) != 0u)", c as u32, (c >> 32) as u32)
        }
    }

    pub(super) fn exec_const(&mut self, c: u64, what: &str) -> Result<(), Error> {
        let w = self.wave_width();
        let c = if w == 32 { c & 0xFFFF_FFFF } else { c };
        let all = if w == 32 { 0xFFFF_FFFFu64 } else { u64::MAX };
        if c == 0 {
            return self.set_exec_f("false".into(), true, false, MaskFacts::none());
        }
        if c == all {
            self.set_exec("true".into(), true, true);
            return Ok(());
        }
        if self.stage != Stage::Compute {
            return err(format!("EXEC set from {what} outside a compute shader is not written yet"));
        }
        let rest = self.group_threads() % w;
        if rest != 0 && c >> rest != 0 {
            return err(format!("EXEC set from {what}, lanes a wave of {rest} threads does not have, is not written yet"));
        }
        let e = self.const_lanes(c);
        self.set_exec_f(e, false, false, MaskFacts::default())
    }

    pub(super) fn scalar_exec(&mut self, d: u32, value: &str) -> Result<(), Error> {
        if self.stage != Stage::Compute || !matches!(d, 126 | 127) {
            return err(format!("a scalar write to register {d} in a {:?} shader is not written yet", self.stage));
        }
        if self.wave32 && d == 127 {
            return err("a scalar write to EXEC_HI in wave32 code is not written yet".into());
        }
        let lane = self.console_lane();
        let bits = format!("((({value}) >> ({lane} & 31u)) & 1u) != 0u");
        let e = if self.wave32 {
            bits
        } else {
            self.ex_read()?;
            format!("({lane} {} 32u ? ({bits}) : bb_ex)", if d == 126 { "<" } else { ">=" })
        };
        self.set_exec_f(e, false, false, MaskFacts::default())
    }

    pub(super) fn exec_source_const(&self, i: &Instr) -> Option<u64> {
        let src = i.src(7, 0);
        let b64 = i.name.ends_with("_B64");
        match src {
            Operand::Int(k) => Some(if b64 { k as i64 as u64 } else { k as u32 as u64 }),
            Operand::Literal(l) => Some(l as u64),
            Operand::Sgpr(n) => match (self.s[n as usize].clone(), self.s.get(n as usize + 1).cloned()) {
                (S::Const(lo), Some(S::Const(hi))) if b64 => Some((hi as u64) << 32 | lo as u64),
                (S::Const(lo), _) if !b64 || self.wave32 => Some(lo as u64),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn wide_into_mask(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        let c32 = |tx: &Tx, o: Operand| match tx.sval(o) { S::Const(c) => Some(c as u64), _ => None };
        let v = match i.name {
            "S_BFM_B64" => match (c32(self, i.src(7, 0)), c32(self, i.src(15, 8))) {
                (Some(a), Some(b)) => Some(((1u64 << (a & 63)).wrapping_sub(1)) << (b & 63)),
                _ => None,
            },
            _ => c32(self, i.src(7, 0)).map(|x| (0..32).fold(0u64, |acc, k| if x >> k & 1 == 1 { acc | 3u64 << (2 * k) } else { acc })),
        };
        let Some(v) = v else { return err(format!("{} of a run-time value into special register {d} is not written yet", i.name)) };
        match d {
            126 => self.exec_const(v, &format!("{} {v:#x}", i.name)),
            106 => {
                let w = self.wave_width();
                let all = if w == 32 { 0xFFFF_FFFFu64 } else { u64::MAX };
                if self.wave32 {
                    self.sset(107, S::Const((v >> 32) as u32));
                }
                let v = if w == 32 { v & all } else { v };
                if v == 0 || v == all {
                    self.sset(106, S::Const(if v == 0 { 0 } else { u32::MAX }));
                    if !self.wave32 {
                        self.sset(107, S::Const(if v == 0 { 0 } else { u32::MAX }));
                    }
                    return Ok(());
                }
                if self.stage != Stage::Compute {
                    return err(format!("{} into VCC outside a compute shader is not written yet", i.name));
                }
                let e = self.const_lanes(v);
                let id = self.new_mask(false);
                self.line(format!("lm{id} = {e};"));
                self.set_mask(106, id);
                Ok(())
            }
            _ => err(format!("{} into special register {d} is not written yet", i.name)),
        }
    }

    pub(super) fn mask_count(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        if d >= 106 {
            return err(format!("{} into special register {d} is not written yet", i.name));
        }
        let complete = match i.src(7, 0) {
            Operand::Sgpr(n) => self.mask_in(&self.s, n as usize).is_some(),
            Operand::VccLo => self.mask_in(&self.s, 106).is_some(),
            _ => true,
        };
        if i.name.ends_with("_B64") == self.wave32 || self.is_mask_hi(i.src(7, 0)) || (!self.wave32 && !complete) {
            let wide = i.name.ends_with("_B64");
            let src = i.src(7, 0);
            let (lo, hi) = if wide { self.pair(src)? } else { (self.u(src)?, "0u".into()) };
            let t = format!("t{}", i.at);
            self.line(format!("uint2 {t} = uint2({lo}, {hi});"));
            let e = if i.name.starts_with("S_BCNT1") {
                format!("countbits({t}.x) + countbits({t}.y)")
            } else if i.name.starts_with("S_FLBIT") {
                if wide {
                    format!("{t}.y != 0u ? 31u - firstbithigh({t}.y) : ({t}.x != 0u ? 63u - firstbithigh({t}.x) : 0xFFFFFFFFu)")
                } else {
                    format!("{t}.x != 0u ? 31u - firstbithigh({t}.x) : 0xFFFFFFFFu")
                }
            } else {
                format!("{t}.x != 0u ? firstbitlow({t}.x) : ({t}.y != 0u ? 32u + firstbitlow({t}.y) : 0xFFFFFFFFu)")
            };
            self.line(format!("s{d} = {e};"));
            if i.name.starts_with("S_BCNT1") {
                self.line(format!("scc = s{d} != 0u ? 1u : 0u;"));
            }
            self.declare_s(d);
            return Ok(());
        }
        let (e, _) = self.mask_expr(i.src(7, 0))?;
        if !self.wave32 {
            self.pair_lanes(i.name)?;
            let r = self.pair_ballot(&e);
            if i.name.starts_with("S_BCNT1") {
                self.line(format!("s{d} = countbits({r}.x) + countbits({r}.z);"));
                self.line(format!("scc = s{d} != 0u ? 1u : 0u;"));
            } else if i.name.starts_with("S_FLBIT") {
                self.line(format!("s{d} = {r}.z != 0u ? 31u - firstbithigh({r}.z) : ({r}.x != 0u ? 63u - firstbithigh({r}.x) : 0xFFFFFFFFu);"));
            } else {
                self.line(format!("s{d} = {r}.x != 0u ? firstbitlow({r}.x) : ({r}.z != 0u ? 32u + firstbitlow({r}.z) : 0xFFFFFFFFu);"));
            }
            self.declare_s(d);
            return Ok(());
        }
        self.pc_lanes(i.name)?;
        if i.name.starts_with("S_BCNT1") {
            self.line(format!("s{d} = WaveActiveCountBits({e});"));
            self.line(format!("scc = s{d} != 0u ? 1u : 0u;"));
        } else if i.name.starts_with("S_FLBIT") {
            let t = format!("t{}", i.at);
            self.line(format!("uint {t} = bb_ballot({e});"));
            self.line(format!("s{d} = {t} != 0u ? 31u - firstbithigh({t}) : 0xFFFFFFFFu;"));
        } else {
            let t = format!("t{}", i.at);
            self.line(format!("uint {t} = bb_ballot({e});"));
            self.line(format!("s{d} = {t} != 0u ? firstbitlow({t}) : 0xFFFFFFFFu;"));
        }
        self.declare_s(d);
        Ok(())
    }

    pub(super) fn exec_bits(&mut self, high: bool) -> Result<String, Error> {
        self.ex_read()?;
        let t = self.group_threads();
        if !self.masked && t % self.wave_width() == 0 {
            return Ok(if high && self.wave32 { "0u".into() } else { "0xFFFFFFFFu".into() });
        }
        if !self.wave32 {
            self.pair_lanes("EXEC read as a value")?;
            let r = self.pair_ballot("bb_ex");
            return Ok(format!("{r}.{}", if high { "z" } else { "x" }));
        }
        if high {
            return Ok("0u".into());
        }
        self.pc_lanes("EXEC read as a value")?;
        Ok("bb_ballot(bb_ex)".into())
    }

    pub(super) fn mask_bits(&mut self, o: Operand, high: bool) -> Result<String, Error> {
        if !self.wave32 {
            let Some((id, upper)) = self.mask_half(o) else { return err(format!("{o:?} is not a lane mask")) };
            if self.mfacts[id as usize].known.is_some() {
                return err(format!("{o:?} holds a lane mask known only on some lanes (written in a block the console skips when no lane runs it) where it is read whole: not written yet"));
            }
            self.pair_lanes("a lane mask read as a value")?;
            let r = self.pair_ballot(&format!("lm{id}"));
            return Ok(format!("{r}.{}", if upper { "z" } else { "x" }));
        }
        let (e, _) = self.mask_expr(o)?;
        if high {
            return Ok("0u".into());
        }
        self.pc_lanes("a lane mask read as a value")?;
        Ok(format!("bb_ballot({e})"))
    }

    pub(super) fn dpp_compute(&mut self, i: &Instr) -> Result<(), Error> {
        let ctrl = i.bits(48, 40);
        let (fi, bc) = (i.bits(50, 50) == 1, i.bits(51, 51) == 1);
        self.pc_lanes(&format!("{} with DPP", i.name))?;
        let r = "(bb_gidx & 15u)";
        let (src, bound): (String, Option<String>) = match ctrl {
            0x00..=0xFF => (format!("(({r} & 12u) | (({ctrl}u >> (({r} & 3u) << 1)) & 3u))"), None),
            0x101..=0x10F => {
                let k = ctrl & 15;
                (format!("(({r} + {k}u) & 15u)"), Some(format!("({r} < {}u)", 16 - k)))
            }
            0x111..=0x11F => {
                let k = ctrl & 15;
                (format!("(({r} - {k}u) & 15u)"), Some(format!("({r} >= {k}u)")))
            }
            0x121..=0x12F => (format!("(({r} + {}u) & 15u)", 16 - (ctrl & 15)), None),
            0x140 => (format!("(15u - {r})"), None),
            0x141 => (format!("(({r} & 8u) | (7u - ({r} & 7u)))"), None),
            c => return err(format!("{} with DPP control {c:#x} (not in the guide's DPP_CTRL table) is not written yet", i.name)),
        };
        let mut write = if bc { None } else { bound.clone() };
        let lane = self.console_lane();
        let (rows, banks) = (i.bits(63, 60), i.bits(59, 56));
        let rows_used = if self.wave32 { 3 } else { 15 };
        if rows & rows_used != rows_used {
            let c = format!("((({rows}u >> ({lane} >> 4)) & 1u) != 0u)");
            write = Some(write.map(|w| format!("{w} && {c}")).unwrap_or(c));
        }
        if banks != 0xF {
            let c = format!("((({banks}u >> (({lane} >> 2) & 3u)) & 1u) != 0u)");
            write = Some(write.map(|w| format!("{w} && {c}")).unwrap_or(c));
        }
        let (read, valid) = self.dpp_read(i, format!("bb_pcl((bb_gidx & 16u) | {src})"), fi);
        if !bc {
            if let Some(valid) = valid {
                write = Some(write.map(|w| format!("{w} && {valid}")).unwrap_or(valid));
            }
        }
        let read = match (bc, bound) {
            (true, Some(b)) => format!("({b} ? {read} : 0u)"),
            _ => read,
        };
        self.dpp_apply(i, read, write, true)
    }

    pub(super) fn dpp8(&mut self, i: &Instr) -> Result<(), Error> {
        let fi = i.bits(8, 0) == 234;
        self.pc_lanes(&format!("{} with DPP8", i.name))?;
        let sel = i.bits(63, 40);
        let (read, _) = self.dpp_read(i, format!("bb_pcl((bb_gidx & 24u) | (({sel}u >> ((bb_gidx & 7u) * 3u)) & 7u))"), fi);
        self.dpp_apply(i, read, None, false)
    }

    fn dpp_read(&mut self, i: &Instr, lane: String, fetch_inactive: bool) -> (String, Option<String>) {
        let x = self.vgpr(i.bits(39, 32));
        if !self.masked || fetch_inactive {
            return (format!("WaveReadLaneAt({x}, {lane})"), None);
        }
        let at = i.at;
        self.line(format!("uint dr{at} = WaveReadLaneAt({x}, {lane});"));
        self.line(format!("uint de{at} = WaveReadLaneAt(bb_ex ? 1u : 0u, {lane});"));
        (format!("(de{at} != 0u ? dr{at} : 0u)"), Some(format!("de{at} != 0u")))
    }

    fn dpp_apply(&mut self, i: &Instr, read: String, write: Option<String>, mods: bool) -> Result<(), Error> {
        let vopc = i.format == Format::Vopc;
        let vdst = if vopc { 0 } else { i.bits(24, 17) };
        let src1 = if matches!(i.format, Format::Vop2 | Format::Vopc) { Some(i.bits(16, 9)) } else { None };
        if src1 == Some(255) || vdst == 255 || (write.is_some() && vdst == 253) {
            return err(format!("{} with DPP on v253-v255 is not written yet", i.name));
        }
        if write.is_some() && (vopc || i.name.contains("_CO_")) {
            return err(format!("{} with DPP lanes that are not written (bound or row/bank masks) and a mask result is not written yet", i.name));
        }
        let float = i.name.ends_with("_F32");
        let modify = |e: String, abs: bool, neg: bool| -> Result<String, Error> {
            if !abs && !neg {
                return Ok(e);
            }
            if !float {
                return err(format!("{} DPP with NEG/ABS on a non-f32 operation is not written yet", i.name));
            }
            let e = if abs { format!("({e} & 0x7FFFFFFFu)") } else { e };
            Ok(if neg { format!("({e} ^ 0x80000000u)") } else { e })
        };
        let (a, src1_mod) = if mods { (modify(read, i.bits(53, 53) == 1, i.bits(52, 52) == 1)?, i.bits(55, 54)) } else { (read, 0) };
        let at = i.at;
        self.line(format!("uint dp{at} = {a};"));
        if src1_mod != 0 {
            let Some(s1) = src1 else { return err(format!("{} DPP with SRC1 modifiers on a VOP1 is not written yet", i.name)) };
            let y = self.vgpr(s1);
            let b = modify(y, i.bits(55, 55) == 1, i.bits(54, 54) == 1)?;
            self.line(format!("uint dq{at} = {b};"));
        }
        let mut w = (i.words[0] & !0x1FF) | (256 + 255);
        if src1_mod != 0 {
            if vdst == 254 {
                return err(format!("{} with DPP into v254 is not written yet", i.name));
            }
            w = (w & !(0xFF << 9)) | (254 << 9);
        }
        let mut rename = vec![(255, format!("dp{at}"))];
        if src1_mod != 0 {
            rename.push((254, format!("dq{at}")));
        }
        let old = if write.is_some() {
            let v = self.vgpr(vdst);
            self.line(format!("uint dw{at} = {v};"));
            rename.push((vdst, format!("dw{at}")));
            Some(v)
        } else {
            None
        };
        let plain = Instr { at, format: i.format, op: i.op, name: i.name, words: vec![w] };
        let saved = (self.uniform[255], self.uniform[254]);
        self.uniform[255] = false;
        if src1_mod != 0 {
            self.uniform[254] = src1.map(|s1| self.uniform[s1 as usize]).unwrap_or(true);
        }
        self.rename = rename;
        let r = self.exec(&plain);
        self.rename.clear();
        (self.uniform[255], self.uniform[254]) = saved;
        r?;
        if let (Some(v), Some(c)) = (old, write) {
            self.line(format!("if ({c}) {v} = dw{at};"));
            if let Some(u) = self.uniform.get_mut(vdst as usize) {
                *u = false;
            }
        }
        Ok(())
    }

    pub(super) fn permlane(&mut self, i: &Instr) -> Result<(), Error> {
        if i.bits(10, 8) != 0 || i.bits(63, 59) != 0 || i.bits(15, 15) != 0 {
            return err(format!("{} with ABS/NEG/OMOD/clamp is not written yet", i.name));
        }
        let fi = i.bits(11, 11) == 1;
        let bc = i.bits(12, 12) == 1;
        let pixel = match self.stage {
            Stage::Compute => {
                self.pc_lanes(i.name)?;
                false
            }
            Stage::Pixel if self.wave32 => {
                if self.divergent_here() {
                    return err(format!("{} in a loop that lanes leave at different passes (the PC's threads there are divergent) is not written yet", i.name));
                }
                true
            }
            Stage::Pixel => return err(format!("{} in a wave64 pixel shader is not written yet", i.name)),
            _ => return err(format!("{} outside a compute shader is not written yet", i.name)),
        };
        let Operand::Vgpr(v) = i.src(40, 32) else { return err(format!("{} from {:?} (a VGPR expected)", i.name, i.src(40, 32))) };
        let (o1, o2) = (i.src(49, 41), i.src(58, 50));
        if matches!(o1, Operand::Vgpr(_)) || matches!(o2, Operand::Vgpr(_)) {
            return err(format!("{} with lane selects in VGPRs is not written yet", i.name));
        }
        let (s1, s2) = (self.u(o1)?, self.u(o2)?);
        let x = self.vgpr(v as u32);
        let at = i.at;
        let src_lane = if pixel {
            self.line(format!("uint pll{at} = WaveGetLaneIndex();"));
            let r = format!("(pll{at} & 15u)");
            let sel = format!("((({r} < 8u ? ({s1} >> ({r} * 4u)) : ({s2} >> (({r} - 8u) * 4u)))) & 15u)");
            let row = if i.name == "V_PERMLANEX16_B32" { format!("((pll{at} & ~15u) ^ 16u)") } else { format!("(pll{at} & ~15u)") };
            format!("({row} | {sel})")
        } else {
            let r = "(bb_gidx & 15u)";
            let sel = format!("((({r} < 8u ? ({s1} >> ({r} * 4u)) : ({s2} >> (({r} - 8u) * 4u)))) & 15u)");
            let row = if i.name == "V_PERMLANEX16_B32" { "((bb_gidx & 16u) ^ 16u)" } else { "(bb_gidx & 16u)" };
            format!("bb_pcl({row} | {sel})")
        };
        self.line(format!("uint pl{at} = WaveReadLaneAt({x}, {src_lane});"));
        let d = i.bits(7, 0);
        let vd = self.vgpr(d);
        if self.masked && !fi {
            self.line(format!("uint pe{at} = WaveReadLaneAt(bb_ex ? 1u : 0u, {src_lane});"));
            if bc {
                self.line(format!("if (bb_ex) {vd} = pe{at} != 0u ? pl{at} : 0u;"));
            } else {
                self.line(format!("if (bb_ex && pe{at} != 0u) {vd} = pl{at};"));
            }
        } else if self.masked {
            self.line(format!("if (bb_ex) {vd} = pl{at};"));
        } else {
            self.line(format!("{vd} = pl{at};"));
        }
        if let Some(u) = self.uniform.get_mut(d as usize) {
            *u = false;
        }
        Ok(())
    }

    fn lane_const(&self, o: Operand) -> Option<u32> {
        let w = self.wave_width();
        match o {
            Operand::Int(k) => Some(k as u32 % w),
            Operand::Literal(l) => Some(l % w),
            Operand::Sgpr(n) => match self.s[n as usize] {
                S::Const(c) => Some(c % w),
                _ => None,
            },
            _ => None,
        }
    }

    fn slot(&mut self, v: u32, k: u32, make: bool) -> Option<u32> {
        if let Some(s) = self.slots.get(&(v, k)) {
            return Some(*s);
        }
        let base = SLOT_BASE + self.lane_vgprs.len();
        if !make || base + self.slots.len() >= SREGS {
            return None;
        }
        let s = (base + self.slots.len()) as u32;
        self.slots.insert((v, k), s);
        Some(s)
    }

    pub(super) fn lane_vgprs_init(&mut self, code: &[Instr]) {
        let mut vs: Vec<u32> = code.iter().filter(|i| i.name == "V_WRITELANE_B32").map(|i| i.bits(7, 0)).collect();
        vs.sort();
        vs.dedup();
        vs.truncate(16);
        for (k, v) in vs.into_iter().enumerate() {
            let m = (SLOT_BASE + k) as u32;
            self.lane_vgprs.insert(v, m);
            self.s[m as usize] = S::Const(0);
        }
    }

    fn lanes_differ(&self, v: u32) -> bool {
        self.lane_vgprs.get(&v).is_some_and(|m| self.s[*m as usize] != S::Const(0))
    }

    pub(super) fn lane_vgpr_uses(&mut self, i: &Instr) -> Result<(), Error> {
        if self.lane_vgprs.is_empty() || matches!(i.name, "V_WRITELANE_B32" | "V_READLANE_B32" | "V_NOP") {
            return Ok(());
        }
        let (srcs, dsts) = vgpr_fields(i);
        let has = |r: &[(u32, u32)], v: u32| r.iter().any(|(b, n)| v >= *b && v < b + n);
        for (v, m) in self.lane_vgprs.clone() {
            let (r, w) = (has(&srcs, v), has(&dsts, v));
            if !r && !w {
                continue;
            }
            if r && self.lanes_differ(v) && !self.local_spill_overwrite(i, v) {
                return err(format!("{} reads v{v} while lanes of it hold SGPR spills (V_WRITELANE) the PC keeps apart: not written yet", i.name));
            }
            if w {
                let slots: Vec<u32> = self.slots.iter().filter(|((sv, _), _)| *sv == v).map(|(_, s)| *s).collect();
                for s in slots {
                    self.sset(s, S::Unknown);
                }
                if !self.masked && whole_write(i) {
                    self.sset(m, S::Const(0));
                }
            }
        }
        Ok(())
    }

    fn local_spill_overwrite(&self, i: &Instr, register: u32) -> bool {
        if self.stage != Stage::Pixel || !(local_arithmetic(i) || local_accumulate(i)) {
            return false;
        }
        let Some((code, index, false)) = self.h4.program() else { return false };
        let Some(&k) = index.get(&i.at) else { return false };
        local_overwrite(&code, k, register, &self.branch_targets)
    }

    pub(super) fn writelane(&mut self, i: &Instr) -> Result<(), Error> {
        let v = i.bits(7, 0);
        let (src, sel) = (i.src(40, 32), i.src(49, 41));
        let k = self.lane_const(sel);
        if let Some(k) = k {
            let Some(slot) = self.slot(v, k, true) else { return err("V_WRITELANE_B32: more spill slots than written".into()) };
            let val = match src {
                Operand::Sgpr(n) => self.s[n as usize].clone(),
                Operand::VccLo => self.s[106].clone(),
                Operand::VccHi => self.s[107].clone(),
                Operand::Int(c) => S::Const(c as u32),
                Operand::Literal(l) => S::Const(l),
                Operand::Float(f) => S::Const(f.to_bits()),
                _ => S::Unknown,
            };
            match val {
                S::Value | S::Group(_) => {
                    let e = self.u(src)?;
                    self.line(format!("s{slot} = {e};"));
                    self.declare_s(slot);
                }
                other => self.sset(slot, other),
            }
        } else {
            let slots: Vec<u32> = self.slots.iter().filter(|((sv, _), _)| *sv == v).map(|(_, s)| *s).collect();
            for s in slots {
                self.sset(s, S::Unknown);
            }
        }
        if let Some(u) = self.uniform.get_mut(v as usize) {
            *u = false;
        }
        let per_lane = self.stage == Stage::Compute && self.guards.is_empty() && self.allow.is_empty() && !self.lanes_differ(v);
        let x = if per_lane { self.u(src).ok() } else { None };
        match x {
            Some(x) => {
                let l = self.u(sel)?;
                let vd = self.vgpr(v);
                let lane = self.console_lane();
                self.line(format!("if ({lane} == ({l} % {}u)) {vd} = {x};", self.wave_width()));
            }
            None => {
                if k.is_none() {
                    return err("V_WRITELANE_B32 at a run-time lane where the VGPR cannot be written per lane is not written yet".into());
                }
                let Some(m) = self.lane_vgprs.get(&v).copied() else { return err("V_WRITELANE_B32 into a VGPR not seen".into()) };
                self.sset(m, S::Const(1));
            }
        }
        Ok(())
    }

    pub(super) fn readlane(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(7, 0);
        if d >= 106 && !matches!(d, 106 | 107) {
            return err(format!("V_READLANE_B32 into special register {d} is not written yet"));
        }
        let Operand::Vgpr(v) = i.src(40, 32) else { return err(format!("V_READLANE_B32 from {:?} is not written yet", i.src(40, 32))) };
        let v = v as u32;
        let sel = i.src(49, 41);
        let k = self.lane_const(sel);
        if let Some(slot) = k.and_then(|k| self.slot(v, k, false)) {
            match self.s[slot as usize].clone() {
                S::Value | S::Group(_) => {
                    let e = self.u(Operand::Sgpr(slot as u8))?;
                    self.line(format!("s{d} = {e};"));
                    self.declare_s(d);
                    return Ok(());
                }
                S::Mask(_) | S::MaskHi(_) => {
                    let m = self.s[slot as usize].clone();
                    self.sset(d, m);
                    return Ok(());
                }
                S::Unknown | S::Uninit | S::Diverged => {}
                other => {
                    self.sset(d, other);
                    return Ok(());
                }
            }
        }
        if d >= 108 {
            return err(format!("V_READLANE_B32 into special register {d} is not written yet"));
        }
        if self.lanes_differ(v) {
            return err(format!("V_READLANE_B32 of v{v} lane {k:?}, whose lanes hold SGPR spills the PC keeps apart, is not written yet"));
        }
        if self.stage == Stage::Pixel && self.wave32 {
            if self.divergent_here() {
                return err("V_READLANE_B32 in a loop that lanes leave at different passes (the PC's threads there are divergent) is not written yet".into());
            }
            let x = self.vgpr(v);
            let l = self.u(sel)?;
            self.line(format!("s{d} = WaveReadLaneAt({x}, ({l}) & 31u);"));
            self.declare_s(d);
            return Ok(());
        }
        if self.stage != Stage::Compute {
            return err(format!("V_READLANE_B32 of a vector value in a {:?} shader (the console lane of a thread is not known there) is not written yet", self.stage));
        }
        let rest = self.group_threads() % self.wave_width();
        let exists = rest == 0 || k.is_some_and(|k| k < rest);
        if self.uniform.get(v as usize).copied().unwrap_or(false) && exists {
            let x = self.vgpr(v);
            self.line(format!("s{d} = {x};"));
            self.declare_s(d);
            return Ok(());
        }
        if !self.wave32 {
            self.pair_lanes("V_READLANE_B32 of a value that differs between lanes in wave64 code")?;
            let x = self.vgpr(v);
            let l = self.u(sel)?;
            let r = self.pair_post(&format!("WaveReadLaneAt({x}, bb_pcl({l} & 31u))"), "0u");
            self.line(format!("s{d} = (({l} & 32u) != 0u) ? {r}.z : {r}.x;"));
            self.declare_s(d);
            return Ok(());
        }
        self.pc_lanes("V_READLANE_B32")?;
        let x = self.vgpr(v);
        let l = self.u(sel)?;
        self.line(format!("s{d} = WaveReadLaneAt({x}, bb_pcl({l} & 31u));"));
        self.declare_s(d);
        Ok(())
    }

    pub(super) fn dpp_pixel_vopc(&mut self, i: &Instr) -> Result<(), Error> {
        let ctrl = i.bits(48, 40);
        if ctrl >= 0x100 {
            return err(format!("{} with DPP control {ctrl:#x} (a row operation) is not written yet", i.name));
        }
        if i.bits(63, 60) != 0xF || i.bits(59, 56) != 0xF {
            return err(format!("{} with DPP row/bank masks {:#x}/{:#x} is not written yet", i.name, i.bits(63, 60), i.bits(59, 56)));
        }
        if self.masked && i.bits(50, 50) == 0 {
            return err(format!("{} with DPP while EXEC is masked (fetch-inactive off) is not written yet", i.name));
        }
        let x = self.vgpr(i.bits(39, 32));
        let perm = [ctrl & 3, ctrl >> 2 & 3, ctrl >> 4 & 3, ctrl >> 6 & 3];
        let read = if perm.iter().all(|p| *p == perm[0]) {
            format!("QuadReadLaneAt({x}, {}u)", perm[0])
        } else if perm == [1, 0, 3, 2] {
            format!("QuadReadAcrossX({x})")
        } else if perm == [2, 3, 0, 1] {
            format!("QuadReadAcrossY({x})")
        } else if perm == [3, 2, 1, 0] {
            format!("QuadReadAcrossDiagonal({x})")
        } else if perm == [0, 1, 2, 3] {
            x.clone()
        } else {
            format!("bb_qperm({x}, uint4({}u, {}u, {}u, {}u))", perm[0], perm[1], perm[2], perm[3])
        };
        self.dpp_apply(i, read, None, true)
    }
}

impl Tx {
    pub(super) fn pair_lanes(&mut self, what: &str) -> Result<(), Error> {
        if self.stage != Stage::Compute {
            return err(format!("{what} outside a compute shader is not written yet"));
        }
        let t = self.group_threads();
        if t % 64 != 0 {
            return err(format!("{what} in a group of {t} threads (not whole console waves of 64 lanes) is not written yet"));
        }
        if self.divergent_here() {
            return err(format!("{what} in a loop that lanes leave at different passes (the PC's threads there are divergent) is not written yet"));
        }
        if t > 64 && (brace_depth(&self.body) != 0 || self.body.contains("return;")) {
            return err(format!("{what} inside a branch or loop of a group of {t} threads (several console waves, which may take different ways: the group barrier where the halves meet may not be reached by all) is not written yet"));
        }
        if self.lds_bytes / 4 + t / 16 + 1 > 8192 {
            return err(format!("{what} with {} bytes of LDS (no room for the halves' slots in 32 KB of groupshared memory) is not written yet", self.lds_bytes));
        }
        self.wave_lanes = true;
        Ok(())
    }

    pub(super) fn pair_line(&mut self, l: String) {
        if self.wrapping {
            let text = format!("    {l}\n");
            self.body.insert_str(self.wrap_at, &text);
            self.wrap_at += text.len();
        } else {
            self.line(l);
        }
    }

    pub(super) fn pair_post(&mut self, a: &str, b: &str) -> String {
        let n = format!("xw{}", self.body.len());
        self.pair_line(format!("uint4 {n} = bb_x2(bb_gidx, {a}, {b});"));
        n
    }

    fn pair_ballot(&mut self, e: &str) -> String {
        self.pair_post(&format!("bb_ballot({e})"), "0u")
    }

    fn mask_half(&self, o: Operand) -> Option<(u32, bool)> {
        let n = match o {
            Operand::VccLo => 106usize,
            Operand::VccHi => 107,
            Operand::Sgpr(n) => n as usize,
            _ => return None,
        };
        match self.s[n] {
            S::Mask(id) if o != Operand::VccHi => Some((id, false)),
            S::MaskHi(id) => Some((id, true)),
            _ => None,
        }
    }

    pub(super) fn is_mask_hi(&self, o: Operand) -> bool {
        !self.wave32 && self.mask_half(o).is_some_and(|(_, hi)| hi)
    }

    pub(super) fn first_lane_read(&mut self, i: &Instr, d: u32, x: &str) -> Result<(), Error> {
        let t = format!("t{}", i.at);
        if self.stage == Stage::Compute && !self.wave32 {
            self.pair_lanes("V_READFIRSTLANE_B32 of a value that differs between lanes in wave64 code")?;
            let b = format!("b{}_{}", i.at, self.body.len());
            self.line(format!("uint {b} = bb_ballot(bb_ex);"));
            let r = self.pair_post(&b, &format!("WaveReadLaneAt({x}, bb_pcl({b} != 0u ? firstbitlow({b}) : 0u))"));
            self.line(format!("s{d} = {r}.x != 0u ? {r}.y : ({r}.z != 0u ? {r}.w : {r}.y);"));
            return Ok(());
        }
        if self.stage == Stage::Compute {
            self.wave_lanes = true;
        }
        if self.stage == Stage::Compute {
            self.line(format!("uint {t} = bb_ballot(bb_ex);"));
            self.line(format!("s{d} = WaveReadLaneAt({x}, bb_pcl({t} != 0u ? firstbitlow({t}) : 0u));"));
            return Ok(());
        }
        self.line(format!("uint4 {t} = WaveActiveBallot(bb_ex);"));
        self.line(format!("s{d} = WaveReadLaneAt({x}, {t}.x != 0u ? firstbitlow({t}.x) : ({t}.y != 0u ? 32u + firstbitlow({t}.y) : 0u));"));
        Ok(())
    }
}

pub fn lane_decls(map: bool, ballot: bool) -> String {
    let mut h = String::new();
    if map || ballot {
        h.push_str("static uint bb_cb;\n");
    }
    if map {
        h.push_str("static uint bb_pm0, bb_pm1, bb_pm2, bb_pm3, bb_pm4;\n");
        h.push_str("uint bb_pcl(uint c) { return ((bb_pm0 >> c) & 1u) | (((bb_pm1 >> c) & 1u) << 1) | (((bb_pm2 >> c) & 1u) << 2) | (((bb_pm3 >> c) & 1u) << 3) | (((bb_pm4 >> c) & 1u) << 4); }\n");
    }
    if ballot {
        h.push_str("uint bb_ballot(bool b) { return WaveActiveBitOr(b ? bb_cb : 0u); }\n");
    }
    h
}

pub fn lane_prologue(map: bool, ballot: bool) -> String {
    let mut h = String::new();
    if map || ballot {
        h.push_str("    bb_cb = 1u << (bb_gidx & 31u);\n");
    }
    if map {
        h.push_str("    uint bb_pl = WaveGetLaneIndex();\n");
        for b in 0..5 {
            h.push_str(&format!("    bb_pm{b} = WaveActiveBitOr(((bb_pl >> {b}u) & 1u) != 0u ? bb_cb : 0u);\n"));
        }
    }
    h
}

pub fn lane_bad(threads: u32) -> String {
    let n = format!("min(32u, {threads}u - (bb_gidx & ~31u))");
    let mask = if threads % 32 == 0 { "0xFFFFFFFFu".to_string() } else { format!("(0xFFFFFFFFu >> (32u - {n}))") };
    format!("WaveActiveBitOr(1u << (bb_gidx & 31u)) != {mask} || !WaveActiveAllEqual(bb_gidx >> 5) || !all(WaveActiveAllEqual(bb_gid)) || WaveActiveCountBits(true) != {n}")
}

fn brace_depth(h: &str) -> usize {
    let mut open: Vec<bool> = Vec::new();
    for l in h.lines() {
        let plain = l.trim() == "{";
        for c in l.bytes() {
            match c {
                b'{' => open.push(!plain),
                b'}' => {
                    open.pop();
                }
                _ => {}
            }
        }
    }
    open.iter().filter(|c| **c).count()
}

impl Tx {
    pub(super) fn wave_any(&mut self, id: u32) -> String {
        if self.stage == Stage::Compute {
            self.wave_lanes = true;
        }
        if !self.wave32 {
            let r = self.pair_post(&format!("(WaveActiveAnyTrue(lm{id}) ? 1u : 0u)"), "0u");
            return format!("(({r}.x | {r}.z) != 0u)");
        }
        format!("WaveActiveAnyTrue(lm{id})")
    }

    pub(super) fn wave_any_here(&self) -> bool {
        self.wave_branches && (self.wave32 || !self.divergent_here())
    }
}

pub(super) fn wave_level(first: Result<super::Translation, Error>, wave32: bool, numthreads: [u32; 3], again: impl FnOnce() -> Result<super::Translation, Error>) -> Result<super::Translation, Error> {
    let e = match first {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    let t = numthreads.iter().product::<u32>();
    if (wave32 && t % 32 != 0) || (!wave32 && t != 64) {
        return Err(e);
    }
    let at = |m: &str| m.strip_prefix("+0x").and_then(|r| usize::from_str_radix(r.split(|c: char| !c.is_ascii_hexdigit()).next().unwrap_or(""), 16).ok());
    match again() {
        Ok(t) => Ok(t),
        Err(e2) => Err(if at(&e2.0) > at(&e.0) { e2 } else { e }),
    }
}

pub fn packet_ps_wave32(w: &[u32]) -> Option<bool> {
    if super::packet_legacy(w) {
        return Some(w[23] >> 15 & 1 == 1);
    }
    if (116..=130).contains(&w.len()) && w[81] == u32::MAX {
        return Some(w[44] >> 15 & 1 == 1);
    }
    None
}

fn vgpr_fields(i: &Instr) -> (Vec<(u32, u32)>, Vec<(u32, u32)>) {
    let (mut r, mut w) = (Vec::new(), Vec::new());
    let src9 = |b: u32| if b >= 256 { Some(b - 256) } else { None };
    let k = if i.name.contains("64") { 2 } else { 1 };
    let acc = i.name.contains("MAC_") || i.name.contains("FMAC") || (i.name.starts_with("V_DOT") && i.name.contains("C_"));
    match i.format {
        Format::Vop1 | Format::Vop2 | Format::Vopc => {
            if let Some(v) = src9(i.bits(8, 0)) {
                r.push((v, k));
            }
            if matches!(i.bits(8, 0), 233 | 234 | 249 | 250) {
                r.push((i.bits(39, 32), k));
            }
            if i.format != Format::Vop1 {
                r.push((i.bits(16, 9), k));
            }
            if i.format != Format::Vopc {
                w.push((i.bits(24, 17), k));
                if acc || matches!(i.bits(8, 0), 249 | 250 | 233 | 234) {
                    r.push((i.bits(24, 17), k));
                }
            }
        }
        Format::Vop3a | Format::Vop3b | Format::Vop3p => {
            for b in [i.bits(40, 32), i.bits(49, 41), i.bits(58, 50)] {
                if let Some(v) = src9(b) {
                    r.push((v, k));
                }
            }
            if !(i.op < 256 || matches!(i.name, "V_READLANE_B32" | "V_READFIRSTLANE_B32")) {
                w.push((i.bits(7, 0), k));
                if acc {
                    r.push((i.bits(7, 0), k));
                }
            }
        }
        _ => {
            let mut all = Vec::new();
            match i.format {
                Format::Vintrp => {
                    all.push((i.bits(7, 0), 1));
                    all.push((i.bits(25, 18), 1));
                }
                Format::Mubuf | Format::Mtbuf => {
                    all.push((i.bits(39, 32), 2));
                    all.push((i.bits(47, 40), 5));
                }
                Format::Mimg => {
                    if i.words.len() > 2 {
                        r.push((i.bits(39, 32), 1));
                        for x in i.words.iter().skip(2) {
                            for b in 0..4 {
                                r.push(((x >> (8 * b)) & 0xFF, 1));
                            }
                        }
                    } else {
                        r.push((i.bits(39, 32), mimg_addr_count(i)));
                    }
                    let comps = if i.name.starts_with("IMAGE_GATHER4") { 4 } else { i.bits(11, 8).count_ones().max(1) };
                    let dwords = (if i.bits(63, 63) == 1 { comps.div_ceil(2) } else { comps }) + i.bits(16, 16);
                    let vdata = (i.bits(47, 40), dwords);
                    if i.name.starts_with("IMAGE_STORE") {
                        r.push(vdata);
                    } else if i.name.starts_with("IMAGE_ATOMIC") {
                        r.push(vdata);
                        w.push(vdata);
                    } else {
                        w.push(vdata);
                    }
                    return (r, w);
                }
                Format::Ds if matches!(i.name, "DS_APPEND" | "DS_CONSUME") => {
                    w.push((i.bits(63, 56), 1));
                    return (r, w);
                }
                Format::Ds => {
                    all.push((i.bits(39, 32), 1));
                    all.push((i.bits(47, 40), 4));
                    all.push((i.bits(55, 48), 4));
                    all.push((i.bits(63, 56), 4));
                }
                Format::Flat | Format::Global | Format::Scratch => {
                    all.push((i.bits(39, 32), 2));
                    all.push((i.bits(47, 40), 4));
                    all.push((i.bits(63, 56), 4));
                }
                Format::Exp => {
                    for (h, l) in [(39, 32), (47, 40), (55, 48), (63, 56)] {
                        all.push((i.bits(h, l), 1));
                    }
                }
                _ => {}
            }
            r.extend(all.iter().copied());
            w.extend(all);
        }
    }
    (r, w)
}

fn mimg_addr_count(i: &Instr) -> u32 {
    let n = i.name;
    let coords = [1, 2, 3, 3, 2, 3, 3, 4][i.bits(5, 3) as usize];
    let has = |t: &str| n.split('_').skip(2).any(|p| p == t);
    let mut c = coords;
    for t in ["O", "B", "C", "CL", "L"] {
        if has(t) {
            c += 1;
        }
    }
    if has("D") || has("CD") {
        let gradients: u32 = if matches!(i.bits(5, 3), 4 | 5) { coords - 1 } else { coords.min(3) };
        c += 2 * if has("G16") { gradients.div_ceil(2) } else { gradients };
    }
    if n.contains("_MIP") {
        c += 1;
    }
    if n.starts_with("IMAGE_BVH") {
        c = 12;
    }
    c
}

fn local_arithmetic(i: &Instr) -> bool {
    matches!(i.format, Format::Vop1 | Format::Vop2 | Format::Vop3a)
        && whole_write(i)
        && matches!(i.name,
            "V_ADD_F32" | "V_SUB_F32" | "V_SUBREV_F32" | "V_MUL_F32" |
            "V_FLOOR_F32" | "V_FRACT_F32" | "V_SIN_F32" | "V_COS_F32" |
            "V_FMA_F32" | "V_MIN_F32" | "V_MAX_F32" | "V_SQRT_F32" |
            "V_CNDMASK_B32" | "V_MOV_B32"
        )
}

fn local_accumulate(i: &Instr) -> bool {
    i.format == Format::Vop2 && i.name == "V_FMAC_F32" && !matches!(i.bits(8, 0), 233 | 234 | 249 | 250)
}

fn local_exec_unchanged(i: &Instr) -> bool {
    local_arithmetic(i) || matches!(i.name,
        "S_WAITCNT" | "S_CLAUSE" | "V_FMAC_F32" | "V_LSHRREV_B64" | "IMAGE_SAMPLE_D"
    )
}

fn local_overwrite(code: &[Instr], k: usize, register: u32, targets: &std::collections::HashSet<usize>) -> bool {
    if targets.contains(&k) {
        return false;
    }
    for j in (k.saturating_sub(64)..k).rev() {
        let i = &code[j];
        if !local_exec_unchanged(i) || i.at + 4 * i.words.len() != code[j + 1].at {
            return false;
        }
        if local_arithmetic(i) && match i.format { Format::Vop3a => i.bits(7, 0), _ => i.bits(24, 17) } == register {
            return true;
        }
        if targets.contains(&j) {
            return false;
        }
    }
    false
}

fn whole_write(i: &Instr) -> bool {
    let n = i.name;
    let sixteen = ["_F16", "_I16", "_U16", "_B16"].iter().any(|t| n.ends_with(t)) || n.starts_with("V_PK_") || n.contains("_F16_") || n.contains("MIX");
    let plain = match i.format {
        Format::Vop1 | Format::Vop2 => !matches!(i.bits(8, 0), 233 | 234 | 249 | 250),
        Format::Vop3a | Format::Vop3b => i.op >= 256 && i.bits(14, 11) == 0,
        _ => false,
    };
    let wide = ["_B64", "_F64", "_U64", "_I64"].iter().any(|t| n.ends_with(t));
    plain && !sixteen && !wide && !(n.contains("MAC_") || n.contains("FMAC"))
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate, translate_compute_wave, Stage};

    const RSRC2: u32 = 8 << 1 | 1 << 7 | 1 << 11;

    fn run(words: &[u32], group: [u32; 3], wave32: bool) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        let t = translate_compute_wave(&ins, RSRC2, group, wave32, false).map_err(|e| e.0)?;
        Ok(t.hlsl(0))
    }

    fn pixel(words: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        crate::translate::translate_exports(Stage::Pixel, &ins, &[], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) })).map(|t| t.hlsl(0)).map_err(|e| e.0)
    }

    fn compiles(name: &str, hlsl: &str, profile: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h2_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    #[test]
    fn image_array_gradients_exclude_the_slice() {
        for (dim, coords, gradients) in [(0, 1, 1), (1, 2, 2), (2, 3, 3), (4, 2, 1), (5, 3, 2)] {
            for (op, clamp) in [(0xF0880F00, 0), (0xF08C0F00, 1), (0xF0880F01, 0), (0xF08C0F01, 1)] {
                let words: [u32; 3] = [op | dim << 3, 0x00820414, 0xBF810000];
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                let ins = crate::decode::decode(&bytes).unwrap();
                let (reads, _) = super::vgpr_fields(&ins[0]);
                let gradients: u32 = gradients;
                let words = if op & 1 == 1 { gradients.div_ceil(2) } else { gradients };
                assert_eq!(reads, vec![(20, coords + 2 * words + clamp)]);
            }
        }
    }

    #[test]
    fn box_sum_of_000066() {
        let w = [
            0x7e100300,
            0x060e10fa, 0xff08b108,
            0x060e0efa, 0xff092808,
            0xbe8803ff, 0x67452301,
            0xd7771008, 0x0021ff08, 0xefcdab89,
            0x060e1107,
            0xbf810000,
        ];
        let h = run(&w, [8, 8, 1], false).unwrap();
        assert!(h.contains("[WaveSize(32)]") && h.contains("WaveActiveBitOr(1u << (bb_gidx & 31u)) != 0xFFFFFFFFu") && !h.contains("WaveGetLaneIndex() =="), "{h}");
        assert!(h.contains("uint dp4 = WaveReadLaneAt(v8, bb_pcl((bb_gidx & 16u) | (((bb_gidx & 15u) & 12u) | ((177u >> (((bb_gidx & 15u) & 3u) << 1)) & 3u))));"), "{h}");
        assert!(h.contains("uint dp12 = WaveReadLaneAt(v8, bb_pcl((bb_gidx & 16u) | (((bb_gidx & 15u) + 8u) & 15u)));"), "{h}");
        assert!(h.contains("WaveReadLaneAt(v8, bb_pcl((bb_gidx & 16u) | ((((bb_gidx & 15u) < 8u ? (4023233417u >> ((bb_gidx & 15u) * 4u)) : (s8 >> (((bb_gidx & 15u) - 8u) * 4u)))) & 15u)));") || h.contains("1732584193u >> (((bb_gidx"), "{h}");
        compiles("box_sum", &h, "cs_6_6");
        assert!(run(&w, [6, 8, 1], false).unwrap_err().contains("not whole waves"));
    }

    #[test]
    fn prefix_sum_row_shr() {
        let w = [
            0x7e5e0300,
            0x4a5e5efa, 0xff05112f,
            0x4a5e5efa, 0xff05122f,
            0x4a5e5efa, 0xff05142f,
            0x4a5e5efa, 0xff05182f,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], true).unwrap();
        assert!(h.contains("uint dw4 = v47;") && h.contains("if (((bb_gidx & 15u) >= 1u)) v47 = dw4;"), "{h}");
        compiles("prefix_sum", &h, "cs_6_6");
        let mut bc1 = w;
        bc1[2] |= 1 << 19;
        let h_bc1 = run(&bc1, [64, 1, 1], true).unwrap();
        assert!(h_bc1.contains("(((bb_gidx & 15u) >= 1u) ? WaveReadLaneAt(v47, bb_pcl((bb_gidx & 16u) | (((bb_gidx & 15u) - 1u) & 15u))) : 0u)"), "{h_bc1}");
        compiles("prefix_sum_bc1", &h_bc1, "cs_6_6");
    }

    #[test]
    fn permlane_masked_fi0() {
        let make = |bc: bool| [
            0x7e020300,
            0x7d840281,
            0xbe823c6a,
            0xd7780000 | if bc { 1 << 12 } else { 0 }, 0x02010101,
            0xbefe0302,
            0xbf810000,
        ];
        let h0 = run(&make(false), [32, 1, 1], true).unwrap();
        assert!(h0.contains("if (bb_ex && pe12 != 0u) v0 = pl12;"), "{h0}");
        compiles("permlane_fi0_bc0", &h0, "cs_6_6");
        let h1 = run(&make(true), [32, 1, 1], true).unwrap();
        assert!(h1.contains("if (bb_ex) v0 = pe12 != 0u ? pl12 : 0u;"), "{h1}");
        compiles("permlane_fi0_bc1", &h1, "cs_6_6");
    }

    #[test]
    fn permlane_reserved_opsel_bits_preserve_the_defined_controls() {
        for opcode in [0xd7770000, 0xd7780000] {
            for controls in 0..4 {
                let make = |reserved: u32| [
                    0x7e020300,
                    0x7d840281,
                    0xbe823c6a,
                    opcode | controls << 11 | reserved << 13, 0x02010101,
                    0xbefe0302,
                    0xbf810000,
                ];
                let expected = run(&make(0), [32, 1, 1], true).unwrap();
                for reserved in 1..4 {
                    assert_eq!(run(&make(reserved), [32, 1, 1], true).unwrap(), expected);
                }
                let pixel32 = |reserved: u32| {
                    let words = [
                        0x7e020285, 0x7e000289,
                        opcode | controls << 11 | reserved << 13, 0x02010101,
                        0xf800080f, 0x00000000, 0xbf810000,
                    ];
                    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
                    let code = crate::decode::decode(&bytes).unwrap();
                    crate::translate::translate_exports_wave(Stage::Pixel, &code, &[], None, Some(true)).unwrap().hlsl(0)
                };
                let expected = pixel32(0);
                for reserved in 1..4 {
                    assert_eq!(pixel32(reserved), expected);
                }
                for wave32 in [false, true] {
                    let make = |reserved: u32| [
                        0x7e040300,
                        opcode | 3 | controls << 11 | reserved << 13, 0x03058302,
                        0xbf810000,
                    ];
                    let expected = run(&make(0), [64, 1, 1], wave32).unwrap();
                    for reserved in 1..4 {
                        assert_eq!(run(&make(reserved), [64, 1, 1], wave32).unwrap(), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn permlane_keeps_data_modifiers_refused() {
        for opcode in [0xd7770000, 0xd7780000] {
            for bit in [8, 9, 10, 15, 59, 60, 61, 62, 63] {
                let modifier = 1u64 << bit;
                let words = [
                    0x7e020300,
                    opcode | 0x7800 | modifier as u32,
                    0x02010101 | (modifier >> 32) as u32,
                    0xbf810000,
                ];
                let error = run(&words, [32, 1, 1], true).unwrap_err();
                assert!(error.contains("with ABS/NEG/OMOD/clamp"), "{error}");
            }
        }
    }

    #[test]
    fn permlane_pixel_wave32() {
        let make = |op: u32, flags: u32, masked: bool| {
            let mut w = vec![0x7e020285, 0x7e000289];
            if masked {
                w.extend([0x7d840281, 0xbe823c6a]);
            }
            w.extend([op | flags, 0x02010101]);
            if masked {
                w.push(0xbefe0302);
            }
            w.extend([0xf800080f, 0x00000000, 0xbf810000]);
            w
        };
        let tr = |w: &[u32], ps32: Option<bool>| {
            let bytes: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
            let ins = crate::decode::decode(&bytes).unwrap();
            crate::translate::translate_exports_wave(Stage::Pixel, &ins, &[], None, ps32).map(|t| t.hlsl(0)).map_err(|e| e.0)
        };
        for (op, expect_row) in [(0xd7770000u32, "(pll8 & ~15u)"), (0xd7780000u32, "((pll8 & ~15u) ^ 16u)")] {
            let w = make(op, 0, false);
            assert!(tr(&w, Some(false)).is_err());
            assert!(tr(&w, None).is_err());
            let h = tr(&w, Some(true)).unwrap();
            assert!(h.contains("WaveGetLaneIndex()") && h.contains(expect_row) && h.contains("WaveReadLaneAt(v1,"), "{h}");
            compiles("ps_permlane", &h, "ps_6_6");
        }
        let h_fi0_bc0 = tr(&make(0xd7780000, 0, true), Some(true)).unwrap();
        assert!(h_fi0_bc0.contains("if (bb_ex && pe16 != 0u) v0 = pl16;"), "{h_fi0_bc0}");
        let h_fi0_bc1 = tr(&make(0xd7780000, 1 << 12, true), Some(true)).unwrap();
        assert!(h_fi0_bc1.contains("if (bb_ex) v0 = pe16 != 0u ? pl16 : 0u;"), "{h_fi0_bc1}");
        let h_fi1_bc0 = tr(&make(0xd7780000, 1 << 11, true), Some(true)).unwrap();
        assert!(h_fi1_bc0.contains("if (bb_ex) v0 = pl16;") && !h_fi1_bc0.contains("pe16"), "{h_fi1_bc0}");
        let h_reserved = tr(&make(0xd7780000, 1 << 13, false), Some(true)).unwrap();
        assert_eq!(h_reserved, tr(&make(0xd7780000, 0, false), Some(true)).unwrap());
        let rl = [0x7e020285, 0xd7780000, 0x02010101, 0xd7600008, 0x00013f00, 0x7e000208, 0xf800080f, 0x00000000, 0xbf810000];
        assert!(tr(&rl, Some(false)).is_err());
        assert!(tr(&rl, None).is_err());
        let h_rl = tr(&rl, Some(true)).unwrap();
        assert!(h_rl.contains("s8 = WaveReadLaneAt(v0, (31u) & 31u);"), "{h_rl}");
        compiles("ps_permlane_readlane", &h_rl, "ps_6_6");
    }

    #[test]
    fn pixel_dpp_row_half_mirror() {
        let w: [u32; 7] = [
            0x7e000281,
            0x7e020282,
            0x260000fa, 0xff014101,
            0xf800080f, 0x00000000,
            0xbf810000,
        ];
        let raw: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        let ins = crate::decode::decode(&raw).unwrap();
        let out = translate(Stage::Pixel, &ins, &[]).unwrap();
        let h = out.hlsl(0);
        assert!(h.contains("WaveReadLaneAt(v1, (WaveGetLaneIndex() ^ 7u))"), "{h}");
        compiles("pixel_dpp_0x141", &h, "ps_6_6");
    }

    #[test]
    fn global_address_requires_matching_descriptor_halves() {
        for op in [0xdc30_8000, 0xdc70_8000] {
            let last = if op == 0xdc30_8000 { 0x0208_0000 } else { 0x0008_0200 };
            let valid = [0xbe85_0380, 0xf404_0202, 0xfa00_0000, op, last, 0xbf81_0000];
            let h = run(&valid, [32, 1, 1], true).unwrap();
            compiles("global_desc_pair", &h, "cs_6_6");
            let separate = [0xbe85_0380, 0xf400_0202, 0xfa00_0000, 0xf400_0242, 0xfa00_0004, op, last, 0xbf81_0000];
            let h = run(&separate, [32, 1, 1], true).unwrap();
            compiles("global_desc_separate_halves", &h, "cs_6_6");
            for bad in [vec![0xbe89_0380], vec![0xf400_0242, 0xfa00_0024]] {
                let mut words = valid[..3].to_vec();
                words.extend(bad);
                words.extend_from_slice(&valid[3..]);
                let e = run(&words, [32, 1, 1], true).expect_err("mismatched address halves must not bind a resource");
                assert!(e.contains("descriptor pair"), "{e}");
            }
        }
    }

    #[test]
    fn global_load_and_store_root_buffer() {
        let w = [
            0xdc308010, 0x00040000,
            0xdc788040, 0x00040000,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], true).unwrap();
        assert!(h.contains("r0.Load(") && h.contains("r0.Store4("), "{h}");
        compiles("global_mem", &h, "cs_6_6");
    }

    #[test]
    fn dpp8_mirror_and_row_masks() {
        let w = [
            0x7e040300,
            0x060404e9, 0xde54c102,
            0x060404e9, 0x93601202,
            0x060404e9, 0x00092402,
            0x060404fa, 0xff094002,
            0xbf810000,
        ];
        let h = run(&w, [256, 1, 1], true).unwrap();
        assert!(h.contains("WaveReadLaneAt(v2, bb_pcl((bb_gidx & 24u) | ((14570689u >> ((bb_gidx & 7u) * 3u)) & 7u)))"), "{h}");
        assert!(h.contains("WaveReadLaneAt(v2, bb_pcl((bb_gidx & 16u) | (15u - (bb_gidx & 15u))))"), "{h}");
        compiles("dpp8_mirror", &h, "cs_6_6");
        let w = [
            0x7e180300,
            0x7e4202fa, 0xcf04e40c,
            0x7e0a02fa, 0x3f04e421,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], false).unwrap();
        assert!(h.contains("if ((((12u >> ((bb_gidx % 64u) >> 4)) & 1u) != 0u)) v33 = dw4;"), "{h}");
        compiles("row_mask", &h, "cs_6_6");
    }

    #[test]
    fn wrexec_loop() {
        let w = [
            0xbe90047e,
            0x4a000081,
            0x7d0400c0,
            0xbe92246a,
            0xbe923a12,
            0xbf85fffb,
            0xbefe0410,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], false).unwrap();
        assert!(h.contains("[loop] for (;;)") && h.contains("&& !bb_ex)"), "{h}");
        compiles("wrexec_loop", &h, "cs_6_6");
        pixel(&w).unwrap();
    }

    #[test]
    fn exec_from_constants() {
        let w = [
            0xbefe0481,
            0x7e0202ff, 0x00000005,
            0xbefe3bff, 0x0f0f0f0f,
            0x7e020281,
            0x92fe80a0,
            0x7e020282,
            0xbefe04c1,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], false).unwrap();
        assert!(h.contains("? 1u : 0u) >> "), "{h}");
        assert!(h.contains("? 16711935u : 16711935u)"), "{h}");
        assert!(h.contains("? 4294967295u : 0u)"), "{h}");
        compiles("exec_consts", &h, "cs_6_6");
        let w3 = [0xbefe04ff, 0x00ff0000, 0x7e020281, 0xbf810000];
        assert!(run(&w3, [16, 1, 1], false).unwrap_err().contains("does not have"));
        assert!(run(&w3, [32, 1, 1], false).is_ok());
    }

    #[test]
    fn mask_counts() {
        let w = [
            0x7d040004,
            0xbe850f6a,
            0xbe86137e,
            0xd7650001, 0x0001007e,
            0x7e040205,
            0x7e060206,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], true).unwrap();
        assert!(h.contains("s5 = WaveActiveCountBits(lm0);") && h.contains("bb_ballot(true)") && h.contains("uint bb_ballot(bool b)") && h.contains("countbits(0xFFFFFFFFu &"), "{h}");
        compiles("mask_counts", &h, "cs_6_6");
        let w64 = [0x7d040004, 0xbe85106a, 0x7e040205, 0xbf810000];
        assert!(run(&w64, [32, 1, 1], false).unwrap_err().contains("not whole console waves"));
    }

    #[test]
    fn spills_and_lanes() {
        let w = [
            0xd761007f, 0x00010005,
            0x7e0c0500,
            0xd761007f, 0x00010206,
            0xbe860380,
            0xd7600007, 0x0001037f,
            0xd7600008, 0x0001017f,
            0x7e020207,
            0x7e040208,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], false).unwrap();
        assert!(h.contains("s130 = s6;") && h.contains("s7 = s130;") && h.contains("v2 = bb_user(1);") && !h.contains("WaveReadLaneAt(v127"), "{h}");
        assert!(h.contains("if ((bb_gidx % 64u) == (1u % 64u)) v127 = s6;"), "{h}");
        compiles("spills", &h, "cs_6_6");
        let mut wp = w;
        wp[1] = 0x00010085;
        let h = pixel(&wp).unwrap();
        assert!(h.contains("s130 = s6;") && h.contains("s7 = s130;") && h.contains("v2 = 5u;") && !h.contains("v127 ="), "{h}");
        let w = [
            0x7e060300,
            0xd7610003, 0x00010405,
            0xd7600007, 0x00000d03,
            0x7e020207,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], true).unwrap();
        assert!(h.contains("if ((bb_gidx % 32u) == (2u % 32u)) v3 = bb_user(1);") && h.contains("s7 = WaveReadLaneAt(v3, bb_pcl(bb_user(2) & 31u));"), "{h}");
        compiles("lanes", &h, "cs_6_6");
        assert!(pixel(&w).is_err());
    }

    #[test]
    fn spill_vgpr_reused() {
        let w = [
            0xd761007f, 0x00010085,
            0xd7600008, 0x0001017f,
            0x7efe0300,
            0x0602ff7f,
            0xbf810000,
        ];
        let h = pixel(&w).unwrap();
        assert!(h.contains("v127 = v0;") && h.contains("asfloat(v127)"), "{h}");
        compiles("spill_reuse", &h, "ps_6_6");
        let early = [0xd761007f, 0x00010085, 0x0602ff7f, 0xbf810000];
        assert!(pixel(&early).unwrap_err().contains("hold SGPR spills"));
    }

    #[test]
    fn spill_overwrite_proof_stays_in_one_lane_local_block() {
        let words = [
            0x107e7cffu32, 0x3ef47644,
            0x067c7cf2,
            0x7e7e6b3f,
            0xbf810000,
        ];
        let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = crate::decode::decode(&bytes).unwrap();
        assert!(super::local_overwrite(&code, 2, 63, &Default::default()));
        assert!(!super::local_overwrite(&code, 2, 63, &[1].into_iter().collect()));
        assert!(!super::local_overwrite(&code, 2, 63, &[2].into_iter().collect()));
        assert!(!super::local_overwrite(&code, 2, 61, &Default::default()));
        let mut code = code;
        code[1].at += 4;
        assert!(!super::local_overwrite(&code, 2, 63, &Default::default()));
    }

    #[test]
    fn spill_slot_join() {
        let w = [
            0xbf068008,
            0xbf850003,
            0xd761007f, 0x00010085,
            0xbf820002,
            0xd761007f, 0x00010086,
            0xd7600009, 0x0001017f,
            0x7e020209,
            0xbf810000,
        ];
        let h = pixel(&w).unwrap();
        assert!(h.contains("s129 = 5u;") && h.contains("s129 = 6u;") && h.contains("s9 = s129;"), "{h}");
        compiles("slot_join", &h, "ps_6_6");
    }

    #[test]
    fn vcc_as_a_value() {
        let w = [
            0xbeea0385,
            0x0a34066a,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], false).unwrap();
        assert!(h.contains("5u"), "{h}");
        compiles("vcc_value", &h, "cs_6_6");
        let r = [0x7e0c0500, 0xbeea0306, 0x0a34066a, 0xbf810000];
        let h = run(&r, [64, 1, 1], false).unwrap();
        assert!(h.contains("s106 = s6;") && h.contains("asfloat(s106)"), "{h}");
        compiles("vcc_value2", &h, "cs_6_6");
        let m = [0x7d040004, 0x0a34066a, 0xbf810000];
        let h = run(&m, [64, 1, 1], false).unwrap();
        assert!(h.contains("bb_x2(bb_gidx, bb_ballot(lm0), 0u)"), "{h}");
        compiles("vcc_mask_value", &h, "cs_6_6");
    }

    #[test]
    fn pixel_compare_with_quad_dpp() {
        let w = [0x7c0816fa, 0xff4c4e0b, 0xd5010001, 0x01a9e4f3, 0xbf810000];
        let h = pixel(&w).unwrap();
        assert!(h.contains("uint dp0 = QuadReadAcrossY(v11);") && h.contains("uint dq0 = (v11 ^ 0x80000000u);"), "{h}");
        compiles("ps_cmp_dpp", &h, "ps_6_6");
    }

    #[test]
    fn or_saveexec_every_lane() {
        let w = [
            0x7d280004,
            0xbe8e25c1,
            0xd7780016, 0x02010117,
            0xbefe040e,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], false).unwrap();
        assert!(h.contains("WaveReadLaneAt(v23, bb_pcl(((bb_gidx & 16u) ^ 16u)"), "{h}");
        compiles("or_saveexec", &h, "cs_6_6");
    }

    #[test]
    fn wave_level_if_any() {
        let w = [
            0x7e220300,
            0x7c022280,
            0xbf860002,
            0x7e225511,
            0x101c230e,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], true).unwrap();
        assert!(h.contains("WaveActiveAnyTrue(lm0)") && h.contains("[WaveSize(32)]"), "{h}");
        compiles("wave_if_any", &h, "cs_6_6");
        let h = run(&w, [64, 1, 1], false).unwrap();
        assert!(h.contains("bb_x2(bb_gidx, (WaveActiveAnyTrue(lm0) ? 1u : 0u), 0u)") && h.contains(".x | xw"), "{h}");
        compiles("wave_if_any64", &h, "cs_6_6");
        assert!(run(&w, [128, 1, 1], false).unwrap_err().contains("runs in lanes outside"));
        assert!(run(&w, [48, 1, 1], true).unwrap_err().contains("runs in lanes outside"));
    }

    #[test]
    fn wave32_pixel_shader() {
        let w = [
            0x7c020280u32,
            0xbe803c6a,
            0xbf880001,
            0x7e0202f2,
            0xbefe0300,
            0xbf810000,
        ];
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        assert!(crate::translate::translate_exports_wave(Stage::Pixel, &ins, &[], None, Some(false)).is_err());
        let h = crate::translate::translate_exports_wave(Stage::Pixel, &ins, &[], None, Some(true)).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("bb_ex = lm"), "{h}");
        compiles("ps_wave32", &h, "ps_6_6");
        let mut p = vec![0u32; 100];
        (p[1], p[29], p[86], p[60]) = (4, 0x0602_01BC, u32::MAX, 0x50005);
        p[23] = 1 << 15;
        assert_eq!(super::packet_ps_wave32(&p), Some(true));
        let mut p = vec![0u32; 120];
        p[81] = u32::MAX;
        assert_eq!(super::packet_ps_wave32(&p), Some(false));
        assert_eq!(super::packet_ps_wave32(&[0; 40]), None);
    }

    #[test]
    fn mov64_of_vcc() {
        let w = [
            0x7d040004,
            0xbe8a046a,
            0xd5010001, 0x00290280,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1], false).unwrap();
        assert!(h.contains("lm0 ?"), "{h}");
        compiles("mov64_vcc", &h, "cs_6_6");
    }
}

#[cfg(test)]
mod pair_tests {
    use crate::translate::translate_compute_wave;

    const RSRC2: u32 = 8 << 1 | 1 << 7 | 1 << 11;

    fn run(words: &[u32], group: [u32; 3]) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        let t = translate_compute_wave(&ins, RSRC2, group, false, false).map_err(|e| e.0)?;
        Ok(t.hlsl(0))
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h5_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    #[test]
    fn wave64_mask_counts() {
        let w = [
            0x7d040004,
            0xbe85106a,
            0xbe86146a,
            0x7e040205,
            0x7e060206,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1]).unwrap();
        assert!(h.contains("[WaveSize(32)]") && h.contains("groupshared uint bb_xw[4];") && h.contains("if (bb_xbad != 0u) return;"), "{h}");
        assert!(h.contains("= bb_x2(bb_gidx, bb_ballot(lm0), 0u);") && h.contains("s5 = countbits(xw"), "{h}");
        assert!(h.contains(".z != 0u ? 32u + firstbitlow("), "{h}");
        compiles("w64_counts", &h);
        let h = run(&w, [256, 1, 1]).unwrap();
        assert!(h.contains("groupshared uint bb_xw[16];"), "{h}");
        compiles("w64_counts_256", &h);
        assert!(run(&w, [96, 1, 1]).unwrap_err().contains("not whole console waves"));
    }

    #[test]
    fn wave64_count_inside_a_branch() {
        let w = [
            0x7d040004,
            0xbf068005,
            0xbf850002,
            0xbe85106a,
            0x7e040205,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1]).unwrap();
        assert!(h.contains("bb_x2("), "{h}");
        compiles("w64_branch", &h);
        assert!(run(&w, [128, 1, 1]).unwrap_err().contains("inside a branch or loop"));
        let w = [
            0x7d040004,
            0xbe8a246a,
            0xbf880001,
            0xbe85106a,
            0xbefe040a,
            0xbf810000,
        ];
        let h = run(&w, [128, 1, 1]).unwrap();
        assert!(h.contains("bb_x2("), "{h}");
        compiles("w64_skipped", &h);
    }

    #[test]
    fn dpp_on_v254() {
        let h = run(&[0x7efc0300, 0x4bfdfcfa, 0xff04b1fe, 0xbf810000], [64, 1, 1]).unwrap();
        assert!(h.contains("v254 = dp4 + v254;") && !h.contains("dq4"), "{h}");
        compiles("dpp_v254", &h);
    }

    #[test]
    fn wave64_mbcnt_of_a_mask_half() {
        let w = [
            0x7d880005,
            0x87887e6a,
            0xd7650001, 0x00010008,
            0xbe881008,
            0xd7660001, 0x00020209,
            0x7e040208,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1]).unwrap();
        assert!(h.matches("bb_x2(bb_gidx, bb_ballot(lm").count() == 3 && h.contains(".z & ((bb_gidx % 64u) >= 32u ?"), "{h}");
        compiles("w64_mbcnt_half", &h);
    }

    #[test]
    fn wave64_readlane() {
        let w = [
            0x7e060300,
            0xd7600007, 0x00000d03,
            0x7e020207,
            0xbf810000,
        ];
        let h = run(&w, [8, 8, 1]).unwrap();
        assert!(h.contains("bb_x2(bb_gidx, WaveReadLaneAt(v3, bb_pcl(bb_user(2) & 31u)), 0u);") && h.contains("s7 = ((bb_user(2) & 32u) != 0u) ? xw"), "{h}");
        compiles("w64_readlane", &h);
    }

    #[test]
    fn wave64_readfirstlane() {
        let w = [
            0x7d040004,
            0xbe88246a,
            0x7e0c0500,
            0xbefe0408,
            0x7e020206,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1]).unwrap();
        assert!(h.contains("= bb_ballot(bb_ex);") && h.contains("bb_pcl(b") && h.contains(".x != 0u ? xw") && h.contains(".z != 0u ? xw"), "{h}");
        compiles("w64_first", &h);
        let bytes: Vec<u8> = [0x7c040004u32, 0xbe883c6a, 0x7e0c0500, 0xbefe0308, 0x7e020206, 0xbf810000].iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        let h = translate_compute_wave(&ins, RSRC2, [48, 1, 1], true, false).map_err(|e| e.0).unwrap().hlsl(0);
        assert!(h.contains("[WaveSize(32)]") && h.contains("WaveActiveCountBits(true) != min(32u, 48u - (bb_gidx & ~31u))") && !h.contains("bb_x2"), "{h}");
        compiles("w32_first", &h);
    }

    #[test]
    fn wave64_mbcnt_of_exec() {
        let w = [
            0x7d040004,
            0xbe88246a,
            0xd7650001, 0x0001007e,
            0xd7660001, 0x0002027f,
            0xbefe0408,
            0xbf810000,
        ];
        let h = run(&w, [64, 1, 1]).unwrap();
        let x = h.find("bb_x2(bb_gidx, bb_ballot(bb_ex), 0u)").expect(&h);
        let wrap = h[x..].find("if (bb_ex) {").expect(&h);
        assert!(!h[x..x + wrap].contains('{'), "{h}");
        assert!(h.contains(".z & ((bb_gidx % 64u) >= 32u ?"), "{h}");
        compiles("w64_mbcnt", &h);
    }
}
