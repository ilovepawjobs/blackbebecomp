
use super::{branch_target, is_branch, At, MRef, MDef, Operand, Stage, Tx, S};
use crate::decode::Instr;
use std::collections::BTreeMap;

thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H70_OFF").is_some())
}

#[cfg(test)]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

#[derive(Clone, Debug, Default)]
pub(super) struct H70 {
    phi: BTreeMap<u32, (MRef, MRef)>,
    park: Option<Park>,
}

#[derive(Clone, Copy, Debug)]
struct Park {
    at: usize,
    d: u32,
    m: u32,
    pos: usize,
}

impl Tx {
    pub(super) fn h70_loop(&mut self, phis: &BTreeMap<usize, u32>, head: &[S], entry: &super::PathEnd, back: &super::PathEnd, ex_phi: Option<u32>) {
        if off() {
            return;
        }
        for (&n, &p) in phis {
            if head.get(n) != Some(&S::Mask(p)) || n >= entry.s.len() || n >= back.s.len() {
                continue;
            }
            let (e, b) = (self.mref_in(&entry.s, n), self.mref_in(&back.s, n));
            self.h70.phi.insert(p, (e, b));
        }
        if let Some(p) = ex_phi {
            let ex = |x: &super::PathEnd| if !x.ex.masked { MRef::All } else if x.ex.ex_poison { MRef::Other } else { x.ex.ex_id.map(MRef::Id).unwrap_or(MRef::Other) };
            self.h70.phi.insert(p, (ex(entry), ex(back)));
        }
    }

    pub(super) fn h70_vcc_copy(&mut self, d: u32, src: Operand) -> bool {
        static R2_OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if off() || *R2_OFF.get_or_init(|| std::env::var_os("BLACKBEBE_H70_R2_OFF").is_some()) || !self.wave32 || !matches!(self.stage, Stage::Pixel | Stage::Compute) || d >= 106 {
            return false;
        }
        let n = match src {
            Operand::VccLo => 106,
            Operand::VccHi => 107,
            _ => return false,
        };
        match self.s[n].clone() {
            v @ (S::Desc { .. } | S::Table(_) | S::DescDerived | S::VbTable(_) | S::RootTable(_)) => {
                self.sset(d, v);
                true
            }
            _ => false,
        }
    }

    pub(super) fn h70_scc_copy(&mut self, code: &[Instr], index: &At, k: usize, hi: usize) -> bool {
        static R3_OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if off() || *R3_OFF.get_or_init(|| std::env::var_os("BLACKBEBE_H70_R3_OFF").is_some()) || self.stage != Stage::Pixel {
            return false;
        }
        let target = |j: usize| code.iter().any(|x| is_branch(x.name) && branch_target(index, x) == Some(j));
        if let Some(p) = self.h70.park.take() {
            if p.at == k {
                let written = self.swrites.get(p.pos..).is_none_or(|w| w.contains(&p.d));
                if !written && self.s[p.d as usize] == S::Unknown {
                    self.h54_scc_written();
                    self.swrites.push(999);
                    self.ex_none_scc = None;
                    self.scc_bad = true;
                    self.scc_mask = Some(p.m);
                    return true;
                }
                return false;
            }
            if p.at > k {
                self.h70.park = Some(p);
            }
        }
        let i = &code[k];
        if i.name != "S_MOV_B32" || i.src(7, 0) != Operand::Scc {
            return false;
        }
        let d = i.bits(22, 16);
        let Some(m) = self.scc_mask.filter(|_| self.scc_bad && d < 106) else { return false };
        let me = Operand::Sgpr(d as u8);
        let mut c = None;
        for j in k + 1..hi.min(k + 17) {
            let x = &code[j];
            if target(j) {
                break;
            }
            if matches!(x.name, "S_CMP_LG_I32" | "S_CMP_LG_U32") && matches!((x.src(7, 0), x.src(15, 8)), (a, Operand::Int(0)) | (Operand::Int(0), a) if a == me) {
                c = Some(j);
                break;
            }
            if is_branch(x.name) || x.name == "S_ENDPGM" {
                break;
            }
        }
        let Some(c) = c else { return false };
        self.sset(d, S::Unknown);
        self.h70.park = Some(Park { at: c, d, m, pos: self.swrites.len() });
        true
    }

    pub(super) fn h70_numbers_into_vcc_lo(&self, i: &Instr) -> bool {
        static R4_OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if off() || *R4_OFF.get_or_init(|| std::env::var_os("BLACKBEBE_H70_R4_OFF").is_some()) || !(self.wave32 && self.stage == Stage::Pixel && i.bits(22, 16) == 106) {
            return false;
        }
        let (a, b) = (i.src(7, 0), i.src(15, 8));
        let konst = |o: Operand| matches!(o, Operand::Int(c) if c != 0 && c != -1) || matches!(o, Operand::Literal(_) | Operand::Float(_));
        let exec = |o: Operand| matches!(o, Operand::ExecLo | Operand::ExecHi);
        (konst(a) || konst(b)) && !self.is_mask(a) && !self.is_mask(b) && !exec(a) && !exec(b)
    }

    pub(super) fn h70_outside(&self, c: u32, m: u32, first: u32, depth: u32) -> Option<MRef> {
        if off() || !self.h70.phi.contains_key(&c) {
            return None;
        }
        Some(self.h70_out(MRef::Id(c), m, first, &mut Vec::new(), depth))
    }

    fn h70_out(&self, r: MRef, m: u32, first: u32, hyp: &mut Vec<(u32, MRef)>, depth: u32) -> MRef {
        let MRef::Id(c) = r else { return r };
        if let Some((_, x)) = hyp.iter().find(|(p, _)| *p == c) {
            return *x;
        }
        if c == m || self.idfacts(c).lies_within(m) {
            return MRef::None;
        }
        if c < first {
            return MRef::Id(c);
        }
        if depth > 16 {
            return MRef::Other;
        }
        if let Some(&(e, b)) = self.h70.phi.get(&c) {
            let x = self.h70_out(e, m, first, hyp, depth + 1);
            if x == MRef::Other {
                return MRef::Other;
            }
            hyp.push((c, x));
            let y = self.h70_out(b, m, first, hyp, depth + 1);
            hyp.pop();
            return if y == x { x } else { MRef::Other };
        }
        let mut o = |x: MRef| self.h70_out(x, m, first, hyp, depth + 1);
        match self.mdef[c as usize].clone() {
            MDef::Phi(sides) => {
                let v: Vec<MRef> = sides.iter().map(|x| o(*x)).collect();
                if v.iter().all(|x| *x == v[0]) { v[0] } else { MRef::Other }
            }
            MDef::And(a, b) => match (o(a), o(b)) {
                (MRef::None, _) | (_, MRef::None) => MRef::None,
                (MRef::All, x) | (x, MRef::All) => x,
                (x, y) if x == y => x,
                _ => MRef::Other,
            },
            MDef::Or(a, b) => match (o(a), o(b)) {
                (MRef::None, x) | (x, MRef::None) => x,
                (MRef::All, _) | (_, MRef::All) => MRef::All,
                (x, y) if x == y => x,
                _ => MRef::Other,
            },
            MDef::AndNot(a, b) => match (o(a), o(b)) {
                (MRef::None, _) | (_, MRef::All) => MRef::None,
                (x, MRef::None) => x,
                _ => MRef::Other,
            },
            MDef::Opaque => MRef::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::without;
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
        let file = std::env::temp_dir().join(format!("bb_h70_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    fn loop_words() -> Vec<u32> {
        vec![
            0xc8140700,
            0xc8150701,
            0xbe8c047e,
            0xbe8a0480,
            0xbe8e0380,
            0xbf820002,
            0xbefe0418,
            0x060a0af2,
            0x800e810e,
            0xd4010012, 0x00020af2,
            0xbf0a840e,
            0x859880c1,
            0x8c981812,
            0xbe982418,
            0x87927e12,
            0x888a120a,
            0x8a987e18,
            0xbf85fff3,
            0xbefe040c,
            0xbe8a080a,
            0x87fe7e0a,
            0x7e000280, 0x7e020280, 0x7e040280, 0x7e060280,
            0xF800180F, 0x03020100,
            0xBF810000,
        ]
    }

    #[test]
    fn a_mask_or_accumulated_in_a_loop_entered_past_its_head() {
        let w = loop_words();
        let h = ps(&w, false).unwrap_or_else(|e| panic!("{e}"));
        compiles("loop", &h);
        let e = without(|| ps(&w, false)).expect_err("translated without the rule");
        assert!(e.contains("EXEC set from a lane mask known only on some lanes"), "{e}");
    }

    fn masks() -> crate::translate::Tx {
        let mut tx = crate::translate::new_tx(Stage::Pixel, vec![crate::translate::S::Unknown; 128], vec![false; 128], 0);
        for _ in 0..2 {
            tx.new_mask(false);
        }
        tx
    }

    #[test]
    fn the_induction_over_passes() {
        use crate::translate::{MDef, MRef};
        for y_within in [true, false] {
            let mut tx = masks();
            let p = tx.new_mask(false);
            let y = tx.new_mask(false);
            if y_within {
                tx.mfacts[y as usize].within = vec![0];
            }
            let b = tx.new_mask(false);
            tx.mdef[b as usize] = MDef::Or(MRef::Id(p), MRef::Id(y));
            tx.mdef[p as usize] = MDef::Phi(vec![MRef::Id(p), MRef::Id(b)]);
            tx.h70.phi.insert(p, (MRef::Id(1), MRef::Id(b)));
            let want = if y_within { MRef::Id(1) } else { MRef::Other };
            assert_eq!(tx.outside(MRef::Id(b), 0, 2, 0), want);
            assert_eq!(tx.outside(MRef::Id(p), 0, 2, 0), want);
            assert_eq!(without(|| tx.outside(MRef::Id(b), 0, 2, 0)), MRef::Other);
        }
    }

    #[test]
    fn two_masks_proved_together() {
        use crate::translate::{MDef, MRef};
        for same in [true, false] {
            let mut tx = masks();
            let first = 3;
            tx.new_mask(false);
            let e2 = if same { 1 } else { 2 };
            let (p, q, y) = (tx.new_mask(false), tx.new_mask(false), tx.new_mask(false));
            tx.mfacts[y as usize].within = vec![0];
            let (bp, bq) = (tx.new_mask(false), tx.new_mask(false));
            tx.mdef[bp as usize] = MDef::Or(MRef::Id(q), MRef::Id(y));
            tx.mdef[bq as usize] = MDef::Or(MRef::Id(p), MRef::Id(y));
            tx.h70.phi.insert(p, (MRef::Id(1), MRef::Id(bp)));
            tx.h70.phi.insert(q, (MRef::Id(e2), MRef::Id(bq)));
            let want = if same { MRef::Id(1) } else { MRef::Other };
            assert_eq!(tx.outside(MRef::Id(p), 0, first, 0), want);
        }
    }

    fn scc_words() -> Vec<u32> {
        vec![
            0xc8140700,
            0xc8150701,
            0x7e000280,
            0xbe8c047e,
            0x7c080a80,
            0xbe8a046a,
            0x8a8a0a7e,
            0xbead03fd,
            0xbf01802d,
            0xbf840003,
            0xbefe040a,
            0x7e0002f2,
            0xbefe040c,
            0x7e020280, 0x7e040280, 0x7e060280,
            0xF800180F, 0x03020100,
            0xBF810000,
        ]
    }

    #[test]
    fn scc_of_a_mask_parked_and_compared_back() {
        let w = scc_words();
        let h = ps(&w, false).unwrap_or_else(|e| panic!("{e}"));
        compiles("scc", &h);
        let e = without(|| ps(&w, false)).expect_err("translated without the rule");
        assert!(e.contains("SCC of a lane mask that differs between threads"), "{e}");
        let mut w1 = scc_words();
        w1[8] = 0xbf01812d;
        let e = ps(&w1, false).expect_err("translated");
        assert!(e.contains("SCC of a lane mask that differs between threads"), "{e}");
        let mut w2 = scc_words();
        w2[13] = 0x7e02022d;
        let e = ps(&w2, false).expect_err("translated");
        assert!(e.contains("s45 holds Unknown"), "{e}");
        let mut w3 = scc_words();
        w3.insert(8, 0x87947e0a);
        let h = ps(&w3, false).unwrap_or_else(|e| panic!("{e}"));
        compiles("scc_between", &h);
        let mut w4 = scc_words();
        w4.insert(8, 0xbead0314);
        let h = ps(&w4, false).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("scc = (int(bb_user(12)) != int(0u))"), "{h}");
    }

    fn vcc_words(read_as_mask: bool) -> Vec<u32> {
        vec![
            0x876aff14, 0x00003fff,
            0x7e00026a,
            if read_as_mask { 0x02020080 } else { 0x7e020280 },
            0x7e040280, 0x7e060280,
            0xF800180F, 0x03020100,
            0xBF810000,
        ]
    }

    #[test]
    fn a_number_anded_into_vcc_lo() {
        let h = ps(&vcc_words(false), true).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("16383u"), "{h}");
        compiles("vcc_number", &h);
        let e = without(|| ps(&vcc_words(false), true)).expect_err("translated without the rule");
        assert!(e.contains("S_AND_B32"), "{e}");
        assert!(ps(&vcc_words(true), true).is_err());
    }

    #[test]
    fn the_title_021186_past_the_number_in_vcc_lo() {
        let Some(r) = corpus_ps("021186") else { return };
        if let Err(e) = r {
            assert!(!e.contains("+0x17a4"), "{e}");
        }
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

    #[test]
    fn the_title_020787_past_the_loop() {
        let Some(r) = corpus_ps("020787") else { return };
        if let Err(e) = r {
            assert!(!e.contains("+0x1440"), "{e}");
        }
        let e = without(|| corpus_ps("020787")).unwrap().unwrap_err();
        assert!(e.contains("+0x1440") && e.contains("EXEC set from a lane mask known only on some lanes"), "{e}");
    }

    #[test]
    fn the_title_022094_descriptor_dword_in_vcc_hi() {
        let Some(r) = corpus_ps("022094") else { return };
        if let Err(e) = r {
            assert!(!e.contains("+0x555c"), "{e}");
        }
        let e = without(|| corpus_ps("022094")).unwrap().unwrap_err();
        assert!(e.contains("+0x555c") && e.contains("s87 holds Unknown"), "{e}");
    }
}
