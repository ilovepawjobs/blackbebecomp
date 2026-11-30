
use super::{branch_target, err, is_branch, At, Error, Stage, Tx, S};
use crate::decode::{Format, Instr, Operand};
use std::collections::BTreeMap;

thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

#[derive(Clone, Debug)]
enum Act {
    Reduce { key: usize, op: &'static str, ident: u32, x: u32, n: u32, t: u32 },
    Skip { t: u32 },
    Half { a: u32 },
    Result { key: usize, d: u32 },
    Refuse(&'static str),
}

#[derive(Clone, Default)]
pub(super) struct H41 {
    on: bool,
    plan: BTreeMap<usize, Act>,
    made: BTreeMap<usize, String>,
    dead: Vec<u32>,
    count: u32,
}

impl H41 {
    pub(super) fn new() -> H41 {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let off = OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H41_OFF").as_deref() == Ok("1"));
        H41 { on: !off, ..Default::default() }
    }
}

fn scalar(i: &Instr) -> bool {
    matches!(i.format, Format::Sop2 | Format::Sopk | Format::Sop1 | Format::Sopc | Format::Sopp | Format::Smem)
}

fn scalar_dests(i: &Instr) -> Vec<u32> {
    match i.format {
        Format::Sop2 | Format::Sopk | Format::Sop1 => {
            let d = i.bits(22, 16);
            if i.name.ends_with("_B64") || i.name.ends_with("_I64") || i.name.ends_with("_U64") { vec![d, d + 1] } else { vec![d] }
        }
        Format::Smem => (0..16).map(|k| i.bits(12, 6) + k).collect(),
        _ => Vec::new(),
    }
}

fn plain_scalar(i: &Instr, keep: &[u32]) -> bool {
    if !scalar(i) || is_branch(i.name) || i.name.contains("SAVEEXEC") || i.name.contains("WQM") {
        return false;
    }
    if i.format == Format::Sopp && !(i.name == "S_NOP" || i.name.starts_with("S_WAITCNT") || i.name == "S_INST_PREFETCH" || i.name == "S_CLAUSE") {
        return false;
    }
    let ops: Vec<Operand> = match i.format {
        Format::Sop2 | Format::Sopc => vec![i.src(7, 0), i.src(15, 8)],
        Format::Sop1 => vec![i.src(7, 0)],
        _ => Vec::new(),
    };
    if ops.iter().any(|o| matches!(o, Operand::ExecLo | Operand::ExecHi | Operand::Execz)) {
        return false;
    }
    scalar_dests(i).iter().all(|d| !keep.contains(d) && !matches!(d, 126 | 127))
}

fn reads_v(i: &Instr, v: u32) -> bool {
    let is = |o: Operand| o == Operand::Vgpr(v as u8);
    let near = |lo: u32, n: u32| (lo..lo + n).contains(&v);
    match i.format {
        Format::Vop1 | Format::Vop2 | Format::Vopc => {
            let s0 = i.bits(8, 0);
            is(i.src(8, 0)) || (i.format != Format::Vop1 && i.bits(16, 9) == v) || (matches!(s0, 233 | 234 | 249 | 250) && i.bits(39, 32) == v)
        }
        Format::Vop3a | Format::Vop3b | Format::Vop3p => is(i.src(40, 32)) || is(i.src(49, 41)) || is(i.src(58, 50)),
        Format::Vintrp => i.bits(7, 0) == v,
        Format::Mubuf | Format::Mtbuf | Format::Flat | Format::Global | Format::Scratch => near(i.bits(39, 32), 1) || near(i.bits(47, 40), 4),
        Format::Mimg => {
            let n = i.name;
            super::h45::mimg_addr(i).contains(&v) || (n.contains("STORE") || n.contains("ATOMIC")) && near(i.bits(47, 40), 4)
        }
        Format::Ds => i.bits(39, 32) == v || i.bits(47, 40) == v || i.bits(55, 48) == v,
        Format::Exp => i.bits(39, 32) == v || i.bits(47, 40) == v || i.bits(55, 48) == v || i.bits(63, 56) == v,
        _ => false,
    }
}

fn kind(name: &str, ident: Operand) -> Option<(&'static str, u32)> {
    match (name, ident) {
        ("V_OR_B32", Operand::Int(0)) => Some(("WaveActiveBitOr", 0)),
        ("V_MAX_U32", Operand::Int(0)) => Some(("WaveActiveMax", 0)),
        ("V_MIN_U32", Operand::Int(-1)) => Some(("WaveActiveMin", u32::MAX)),
        ("V_AND_B32", Operand::Int(-1)) => Some(("WaveActiveBitAnd", u32::MAX)),
        _ => None,
    }
}

fn scan(code: &[Instr], index: &At, k: usize, wave32: bool) -> Option<Vec<(usize, Act)>> {
    let save = &code[k];
    if save.name != if wave32 { "S_OR_SAVEEXEC_B32" } else { "S_OR_SAVEEXEC_B64" } || save.src(7, 0) != Operand::Int(-1) {
        return None;
    }
    let n = save.bits(22, 16);
    if n >= 106 {
        return None;
    }
    let mut keep = vec![n];
    if !wave32 {
        keep.push(n + 1);
    }
    const CTRL: [u32; 4] = [0xb1, 0x4e, 0x141, 0x140];
    let mut acts: Vec<(usize, Act)> = Vec::new();
    let mut step = 0;
    let (mut t, mut u, mut a, mut op) = (0u32, 0u32, 0u32, "");
    let (mut restored, mut result) = (false, false);
    let mut end = k;
    for j in k + 1..code.len().min(k + 64) {
        let c = &code[j];
        end = j;
        let last_step = if wave32 { 7 } else { 9 };
        if step < last_step || !restored {
            if step >= last_step && c.name == if wave32 { "S_MOV_B32" } else { "S_MOV_B64" } && c.bits(22, 16) == 126 && c.src(7, 0) == Operand::Sgpr(n as u8) {
                restored = true;
            } else if step >= last_step && !result && c.name == "V_READLANE_B32" && c.src(40, 32) == Operand::Vgpr(t as u8) {
                if c.src(49, 41) != Operand::Int(if wave32 { 31 } else { 63 }) || c.bits(7, 0) >= 106 {
                    return None;
                }
                acts.push((c.at, Act::Result { key: acts[0].0, d: c.bits(7, 0) }));
                result = true;
            } else if scalar(c) {
                if !plain_scalar(c, &keep) {
                    return None;
                }
            } else if step == 0 && c.name == "V_READLANE_B32" && c.bits(7, 0) < 106 && !keep.contains(&c.bits(7, 0)) {
            } else {
                match step {
                    0 => {
                        if c.name != "V_CNDMASK_B32" || c.src(58, 50) != Operand::Sgpr(n as u8) {
                            return None;
                        }
                        let Operand::Vgpr(x) = c.src(49, 41) else { return None };
                        t = c.bits(7, 0);
                        acts.push((c.at, Act::Reduce { key: c.at, op: "", ident: 0, x: x as u32, n, t }));
                    }
                    1..=4 => {
                        if step == 1 {
                            op = c.name;
                        }
                        if c.format != Format::Vop2 || c.name != op || c.bits(8, 0) != 250 || c.bits(24, 17) != t || c.bits(16, 9) != t || c.words.get(1) != Some(&(0xff04_0000 | CTRL[step - 1] << 8 | t)) {
                            return None;
                        }
                        acts.push((c.at, Act::Skip { t }));
                    }
                    5 => {
                        u = c.bits(7, 0);
                        if c.name != "V_PERMLANEX16_B32" || u == t || c.words.get(1) != Some(&(0x0201_0100 | t)) {
                            return None;
                        }
                        acts.push((c.at, Act::Skip { t: u }));
                    }
                    6 => {
                        let srcs = (c.src(8, 0), c.bits(16, 9));
                        if c.format != Format::Vop2 || c.name != op || c.bits(24, 17) != t || !(srcs == (Operand::Vgpr(t as u8), u) || srcs == (Operand::Vgpr(u as u8), t)) {
                            return None;
                        }
                        acts.push((c.at, Act::Skip { t }));
                    }
                    7 => {
                        a = c.bits(7, 0);
                        if c.name != "V_READLANE_B32" || c.src(40, 32) != Operand::Vgpr(t as u8) || c.src(49, 41) != Operand::Int(0) || a >= 106 || keep.contains(&a) {
                            return None;
                        }
                        keep.push(a);
                        acts.push((c.at, Act::Half { a }));
                    }
                    8 => {
                        if c.format != Format::Vop2 || c.name != op || c.bits(24, 17) != t || c.src(8, 0) != Operand::Sgpr(a as u8) || c.bits(16, 9) != t {
                            return None;
                        }
                        acts.push((c.at, Act::Skip { t }));
                    }
                    _ => return None,
                }
                step += 1;
            }
        } else if c.name == "V_READLANE_B32" && c.src(40, 32) == Operand::Vgpr(t as u8) {
            if c.src(49, 41) != Operand::Int(if wave32 { 31 } else { 63 }) || c.bits(7, 0) >= 106 {
                return None;
            }
            acts.push((c.at, Act::Result { key: acts[0].0, d: c.bits(7, 0) }));
            result = true;
        } else if is_branch(c.name) || c.name == "S_ENDPGM" {
            return None;
        } else if !scalar(c) && (reads_v(c, t) || vdest(c) == Some(t)) {
            return None;
        }
        if restored && result {
            break;
        }
    }
    if !(restored && result) {
        return None;
    }
    let Some((_, Act::Reduce { x, .. })) = acts.first().cloned() else { return None };
    let cnd = code.iter().find(|c| c.at == acts[0].0)?;
    let (hl, ident) = kind(op, cnd.src(40, 32))?;
    let before = (k.saturating_sub(12)..k).rev().find(|&j| !scalar(&code[j]))?;
    let b = &code[before];
    let b_ident = match ident {
        0 => Operand::Int(0),
        _ => Operand::Int(-1),
    };
    let vop3 = b.format == Format::Vop3a && b.bits(7, 0) == x && b.src(49, 41) == b_ident && matches!(b.src(58, 50), Operand::Sgpr(h) if (h as u32) < 106);
    let sdwa = b.format == Format::Vop2 && b.bits(8, 0) == 249 && b.bits(24, 17) == x && b.bits(63, 63) == 1 && b.bits(16, 9) == if ident == 0 { 128 } else { 193 };
    if b.name != "V_CNDMASK_B32" || !(vop3 || sdwa) {
        return None;
    }
    if (before + 1..k).any(|j| !plain_scalar(&code[j], &[])) {
        return None;
    }
    if code.iter().any(|c| is_branch(c.name) && branch_target(index, c).is_some_and(|tg| tg > before && tg <= end)) {
        return None;
    }
    if let Some((_, Act::Reduce { op, ident: id, .. })) = acts.first_mut() {
        *op = hl;
        *id = ident;
    }
    Some(acts)
}

fn vdest(i: &Instr) -> Option<u32> {
    match i.format {
        Format::Vop1 | Format::Vop2 => Some(i.bits(24, 17)),
        Format::Vop3a | Format::Vop3b | Format::Vop3p if i.op >= 256 => Some(i.bits(7, 0)),
        _ => None,
    }
}

impl Tx {
    pub(super) fn h41_step(&mut self, code: &[Instr], index: &At, k: usize) -> Result<bool, Error> {
        if !self.h41.on || self.stage != Stage::Pixel {
            return Ok(false);
        }
        let i = &code[k];
        if i.name.starts_with("S_OR_SAVEEXEC") {
            self.h41_plan(code, index, k);
            return Ok(false);
        }
        let Some(act) = self.h41.plan.get(&i.at).cloned() else { return Ok(false) };
        match act {
            Act::Refuse(why) => err(format!("a whole-wave reduction in a pixel shader {why}: not written yet")),
            Act::Skip { t } => {
                self.h41_kill(t);
                Ok(true)
            }
            Act::Half { a } => {
                self.sset(a, S::Unknown);
                Ok(true)
            }
            Act::Reduce { key, op, ident, x, n, t } => {
                let (m, _) = self.mask_expr(Operand::Sgpr(n as u8))?;
                let v = self.vgpr(x);
                let id = self.h41.count;
                self.h41.count += 1;
                self.line(format!("uint bb_h41r{id} = {op}((({m}) && !IsHelperLane()) ? {v} : {ident}u);"));
                self.line(format!("uint bb_h41h{id} = IsHelperLane() ? 1u : 0u;"));
                self.line(format!("uint bb_h41_{id} = bb_h41h{id} == 0u ? bb_h41r{id} : QuadReadAcrossX(bb_h41h{id}) == 0u ? QuadReadAcrossX(bb_h41r{id}) : QuadReadAcrossY(bb_h41h{id}) == 0u ? QuadReadAcrossY(bb_h41r{id}) : QuadReadAcrossDiagonal(bb_h41r{id});"));
                self.h41.made.insert(key, format!("bb_h41_{id}"));
                self.h41_kill(t);
                Ok(true)
            }
            Act::Result { key, d } => {
                let Some(name) = self.h41.made.get(&key).cloned() else { return err("a whole-wave reduction's result with no reduction before it: not written yet".into()) };
                self.line(format!("s{d} = {name};"));
                self.declare_s(d);
                Ok(true)
            }
        }
    }

    fn h41_plan(&mut self, code: &[Instr], index: &At, k: usize) {
        if !self.wave32 { return; }
        let Some(mut acts) = scan(code, index, k, self.wave32) else { return };
        for (at, _) in &acts {
            self.h41.plan.remove(at);
        }
        let f = self.exec_facts();
        let masked = self.masked;
        let why = if self.ex_read().is_err() {
            Some("after a loop or skipped block that lanes left differently")
        } else if self.divergent_here() {
            Some("where the PC's threads are divergent")
        } else if self.guards.iter().any(|g| !(masked && (f.lies_within(*g) || self.ex_within(*g)))) {
            Some("over lanes outside a mask a branch tested")
        } else if self.allow.iter().any(|(_, a)| !(masked && (f.lies_within(*a) || self.ex_within(*a) || self.h34_quads_of(*a)))) {
            Some("over lanes outside a mask a jump forward tested")
        } else {
            None
        };
        if let Some(why) = why {
            let at = acts[0].0;
            acts = vec![(at, Act::Refuse(why))];
        }
        for (at, act) in acts {
            self.h41.plan.insert(at, act);
        }
    }

    pub(super) fn h41_h23(&self) -> bool {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.h41.on && self.stage == Stage::Pixel && !*ENV.get_or_init(|| std::env::var("BLACKBEBE_H41_H23_OFF").as_deref() == Ok("1"))
    }

    fn h41_kill(&mut self, v: u32) {
        if !self.h41.dead.contains(&v) {
            self.h41.dead.push(v);
        }
        if let Some(u) = self.uniform.get_mut(v as usize) {
            *u = false;
        }
    }

    pub(super) fn h41_dead_check(&mut self, i: &Instr) -> Result<(), Error> {
        if self.h41.dead.is_empty() {
            return Ok(());
        }
        if let Some(v) = self.h41.dead.iter().find(|v| reads_v(i, **v)) {
            return err(format!("v{v} is read after a whole-wave reduction used it for the console's lane walk: not written yet"));
        }
        let dests = self.vgpr_dests(i);
        self.h41.dead.retain(|v| !dests.contains(v));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::without;
    use crate::translate::{translate_exports_wave, Stage};

    fn decode(w: &[u32]) -> Vec<crate::decode::Instr> {
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        crate::decode::decode(&bytes).unwrap()
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h41_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        if std::env::var_os("BLACKBEBE_H41_KEEP").is_some() {
            return;
        }
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn ps(w: &[u32], wave32: bool) -> Result<String, String> {
        translate_exports_wave(Stage::Pixel, &decode(w), &[(11, 0)], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(wave32)).map(|t| t.hlsl(2)).map_err(|e| e.0)
    }

    fn or64(edit: impl Fn(&mut Vec<u32>)) -> Vec<u32> {
        let mut body = vec![
            0xbeba0480,
            0xd5010036, 0x00e90136,
            0xbeba25c1,
            0xd501003d, 0x00ea6c80,
            0x387a7afa, 0xff04b13d,
            0x387a7afa, 0xff044e3d,
            0x387a7afa, 0xff05413d,
            0x387a7afa, 0xff05403d,
            0xd778003e, 0x0201013d,
            0x387a7d3d,
            0xd7600053, 0x0001013d,
            0x387a7a53,
            0xbefe043a,
            0xd7600053, 0x00017f3d,
            0xbf018053,
            0x7e040253,
        ];
        edit(&mut body);
        let mut w = vec![
            0xc8d80700, 0xc8d90701,
            0x7e6c0f36,
            0xc8140600, 0xc8150601,
            0xd4060033, 0x00020a80,
            0xbeb52433,
            0xbf880000 | body.len() as u32,
        ];
        w.extend(body);
        w.extend([0xbefe0435, 0xbf810000]);
        w
    }

    #[test]
    fn the_wave_or_of_014712_is_the_pc_waves_or_and_exec_is_put_back() {
        let w = or64(|_| {});
        let h = ps(&w, false).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("= WaveActiveBitOr(((lm") && h.contains("&& !IsHelperLane()) ? v54 : 0u);") && h.contains("s83 = bb_h41_0;") && h.contains("QuadReadAcrossDiagonal(bb_h41r0)"), "{h}");
        assert!(!h.contains("v61 =") && !h.contains("v62 ="), "{h}");
        compiles("or64", &h);
        let e = without(|| ps(&w, false)).expect_err("translated without the rule");
        assert!(e.contains("V_CNDMASK_B32 runs in lanes outside"), "{e}");
    }

    fn minmax32() -> Vec<u32> {
        vec![
            0xbe92037e,
            0xbefe097e,
            0xc8580700, 0xc8590701, 0x7e2c0f16,
            0xc85c0600, 0xc85d0601, 0x7e2e0f17,
            0x8a41127e,
            0xd5010016, 0x01058316,
            0xbec33dc1,
            0xd501006e, 0x010e2cc1,
            0x26dcdcfa, 0xff04b16e,
            0x26dcdcfa, 0xff044e6e,
            0x26dcdcfa, 0xff05416e,
            0x26dcdcfa, 0xff05406e,
            0xd778006f, 0x0201016e,
            0x26dcdd6f,
            0xbefe0343,
            0xd5010017, 0x01050117,
            0xbec53dc1,
            0xd7600042, 0x00013f6e,
            0xd501006e, 0x01162e80,
            0x90468542,
            0x28dcdcfa, 0xff04b16e,
            0x28dcdcfa, 0xff044e6e,
            0x28dcdcfa, 0xff05416e,
            0x28dcdcfa, 0xff05406e,
            0xd778006f, 0x0201016e,
            0x28dcdd6f,
            0xbefe0345,
            0xbf8c3f70,
            0xd7600044, 0x00013f6e,
            0x90478544,
            0x7e040246,
            0x7e060247,
            0xbf810000,
        ]
    }

    #[test]
    fn the_wave_min_and_max_of_017791_overlap_and_both_are_written() {
        let w = minmax32();
        let h = ps(&w, true).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("= WaveActiveMin(((lm") && h.contains("? v22 : 4294967295u);") && h.contains("= WaveActiveMax(((lm") && h.contains("? v23 : 0u);"), "{h}");
        assert!(h.contains("s66 = bb_h41_0;") && h.contains("s68 = bb_h41_1;") && !h.contains("v110 =") && !h.contains("v111 ="), "{h}");
        compiles("minmax32", &h);
        assert!(without(|| ps(&w, true)).is_err());
    }

    #[test]
    fn other_sequences_stay_refused() {
        let w = or64(|b| {
            b[1] = 0x7e6c0336;
            b[2] = 0xbf800000;
        });
        let e = ps(&w, false).expect_err("translated with no helper-lane step");
        assert!(e.contains("V_CNDMASK_B32 runs in lanes outside"), "{e}");
        let w = or64(|b| b[7] = 0xff04e43d);
        assert!(ps(&w, false).is_err());
        let w = or64(|b| b[5] = 0x00ea6cc1);
        assert!(ps(&w, false).is_err());
        let w = or64(|b| b[22] = 0x00017d3d);
        assert!(ps(&w, false).is_err());
        let w = or64(|b| b[20] = 0xbefe043c);
        assert!(ps(&w, false).is_err());
    }

    #[test]
    fn a_read_of_the_lane_walk_register_afterwards_is_refused() {
        let w = or64(|b| b[24] = 0x7e04033d);
        let e = ps(&w, false).expect_err("translated a read of the lane walk register");
        assert!(e.contains("is read after a whole-wave reduction"), "{e}");
    }
}
