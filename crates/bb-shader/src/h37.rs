
use super::*;

pub const SERVED: [u32; 4] = [0, 0xC000_0000, 0x3FFF_FFFF, 0x000F_F000];

pub const HEADER: u32 = 16;
pub const SLOT: u32 = 16;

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

fn on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !OFF.with(|o| o.get()) && !*ENV.get_or_init(|| std::env::var("BLACKBEBE_H37_OFF").as_deref() == Ok("1"))
}

fn selected(name: &str, c: u32) -> Option<u32> {
    match name {
        "S_AND_B32" => Some(c),
        "S_BFE_U32" => {
            let (o, w) = (c & 31, (c >> 16) & 0x7F);
            (w >= 1 && o + w <= 32).then(|| (((1u64 << w) - 1) << o) as u32)
        }
        _ => None,
    }
}

fn run_dword(v: &S) -> Option<(u8, u16, u8)> {
    match v {
        S::Desc { table, offset: 0, i, index: Some((Src::Run(id), 1)) } if (1..=3).contains(i) => match **table {
            S::Table(u) => Some((u, *id, *i)),
            _ => None,
        },
        _ => None,
    }
}

impl Tx {
    fn h37_word(&mut self, user: u8, id: u16, i: u8) -> String {
        let k = self.res(Resource::TableWords { user, offset: 0, index: Some((Src::Run(id), 1)) });
        format!("bb_rw{k}({i}u)")
    }

    pub(super) fn h37_field(&mut self, i: &Instr, d: u32, sa: &S, sb: &S) -> Option<Result<(), Error>> {
        if d >= 106 || !on() {
            return None;
        }
        let ((user, id, w), c, first) = match (run_dword(sa), sb, run_dword(sb), sa) {
            (Some(x), S::Const(c), _, _) => (x, *c, true),
            (_, _, Some(x), S::Const(c)) if i.name == "S_AND_B32" => (x, *c, false),
            _ => return None,
        };
        let bits = selected(i.name, c)?;
        if bits == 0 || bits & !SERVED[w as usize] != 0 {
            return None;
        }
        let x = self.h37_word(user, id, w);
        let e = match (i.name, first) {
            ("S_AND_B32", _) => format!("{x} & {c}u"),
            _ => format!("bb_bfe({x}, {}u, {}u)", c & 31, (c >> 16) & 0x7F),
        };
        let t = format!("t{}", i.at);
        self.line(format!("uint {t} = {e};"));
        self.line(format!("scc = ({t} != 0u) ? 1u : 0u;"));
        self.line(format!("s{d} = {t};"));
        self.declare_s(d);
        Some(Ok(()))
    }

    pub(super) fn h37_brev_const(&mut self, name: &str, d: u32, v: u32) -> bool {
        if name != "S_BREV_B32" || !matches!(d, 106 | 107) || !on() {
            return false;
        }
        self.sset(d, S::Const(v));
        true
    }

    pub(super) fn h37_null_test(&mut self, name: &str, sa: &S, sb: &S) -> Option<(String, String)> {
        if !on() || !matches!(&name[6..8], "EQ" | "LG") {
            return None;
        }
        let (x, first) = match (run_dword(sa), sb, run_dword(sb), sa) {
            (Some(x), S::Const(0), _, _) => (x, true),
            (_, _, Some(x), S::Const(0)) => (x, false),
            _ => return None,
        };
        let (user, id, 1) = x else { return None };
        let t = format!("({} & 1u)", self.h37_word(user, id, 0));
        Some(if first { (t, "0u".to_string()) } else { ("0u".to_string(), t) })
    }
}

pub(super) fn words_hlsl(k: usize, n: u16) -> String {
    format!(
        "uint bb_rw{k}(uint i) {{ uint s = bb_slot(bb_dyn{n}, bb_dynh{n}, 0u, 0xFFFFFFFFu); if (s == 0xFFFFFFFFu) return 0u; ByteAddressBuffer w = ResourceDescriptorHeap[bb_index[{}][{}]]; uint q = s - w.Load(0); if (s < w.Load(0) || q >= w.Load(4)) return 0u; return w.Load({HEADER}u + q * {SLOT}u + (i << 2)); }}\n",
        k / 4,
        k % 4
    )
}

#[cfg(test)]
mod tests {
    use super::without;
    use crate::translate::{translate_compute, Resource, Src};

    fn code(w: &[u32]) -> Vec<crate::decode::Instr> {
        let b: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        crate::decode::decode(&b).unwrap()
    }

    fn compiles(hlsl: &str, name: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h37_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    const HEAD: [u32; 7] = [
        0xBEA9_0380,
        0xBEA8_0305,
        0x7E14_0500,
        0x8F0A_850A,
        0xF408_0714, 0x1400_0000,
        0xBF8C_C07F,
    ];

    fn with(rest: &[u32]) -> Vec<crate::decode::Instr> {
        let mut w = HEAD.to_vec();
        w.extend_from_slice(rest);
        w.push(0xBF81_0000);
        code(&w)
    }

    const WIDTH: [u32; 12] = [
        0x938A_FF1D, 0x0002_001E,
        0x800A_810A,
        0x871E_FF1E, 0x0000_3FFF,
        0x979E_0A1E,
        0x939F_FF1F, 0x0004_000C,
        0x901E_1F1E,
        0xBF00_801D,
        0x851E_1E80,
        0x7E0E_021E,
    ];

    #[test]
    fn the_width_of_a_texture_at_a_run_time_index_reads_the_served_words() {
        let t = translate_compute(&with(&WIDTH), 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        let words = Resource::TableWords { user: 1, offset: 0, index: Some((Src::Run(0), 1)) };
        let k = t.resources.iter().position(|r| *r == words).expect("the words resource");
        assert!(t.dynamic() && t.resources[k].is_dynamic());
        let h = t.hlsl(0);
        for part in [format!("bb_bfe(bb_rw{k}(1u), 30u, 2u)"), format!("bb_rw{k}(2u) & 16383u"), format!("bb_bfe(bb_rw{k}(3u), 12u, 4u)"), format!("int((bb_rw{k}(0u) & 1u)) == int(0u)")] {
            assert!(h.contains(&part), "{part}\n{h}");
        }
        assert_eq!(h.matches(&format!("bb_rw{k}(")).count(), 5, "{h}");
        assert!(h.contains(&format!("uint bb_rw{k}(uint i)")) && !h.contains(&format!("bb_rf{k}")), "{h}");
        compiles(&h, "width");
    }

    #[test]
    fn the_height_field_is_served() {
        let t = translate_compute(&with(&[0x938A_FF1E, 0x0010_000E, 0x7E0E_020A]), 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        let h = t.hlsl(0);
        assert!(h.contains("(2u), 14u, 16u)"), "{h}");
        compiles(&h, "height");
    }

    #[test]
    fn the_last_level_field_is_served() {
        let t = translate_compute(&with(&[0x939F_FF1F, 0x0004_0010, 0x7E0E_021F]), 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        let h = t.hlsl(0);
        assert!(h.contains("(3u), 16u, 4u)"), "{h}");
        compiles(&h, "levels");
    }

    #[test]
    fn fields_not_served_stay_refused() {
        let refused = |rest: &[u32], what: &str| {
            let r = translate_compute(&with(rest), 8 << 1, [64, 1, 1]);
            assert!(r.is_err(), "{what}: {}", r.map(|t| t.hlsl(0)).unwrap_or_default());
            let e = r.err().unwrap().0;
            assert!(e.contains("where a value is read") && (e.contains("DescDerived") || e.contains("Desc {")), "{what}: {e}");
        };
        refused(&[0x938A_FF1D, 0x000E_0010, 0x7E0E_020A], "dword 1 bits 29:16");
        refused(&[0x871E_FF1E, 0xFFFF_FFFF, 0x7E0E_021E], "dword 2 whole");
        refused(&[0x939F_FF1F, 0x0004_0014, 0x7E0E_021F], "dword 3 bits 23:20");
        refused(&[0x7E0E_021D], "dword 1 whole");
        refused(&[0xBF00_811D, 0x851E_1E80, 0x7E0E_021E], "dword 1 == 1");
        refused(&[0xBF00_801E, 0x850A_0A80, 0x7E0E_020A], "dword 2 == 0");
        refused(&[0x938A_FF1C, 0x0002_001E, 0x7E0E_020A], "dword 0");
    }

    #[test]
    fn a_constant_bit_reversed_into_vcc_hi_is_the_move_of_the_reversed_constant() {
        let tail = [0x7E02_026B, 0xBF81_0000];
        let hlsl = |first: &[u32]| {
            let w: Vec<u32> = first.iter().chain(tail.iter()).copied().collect();
            translate_compute(&code(&w), 8 << 1, [64, 1, 1]).map(|t| t.hlsl(0)).map_err(|e| e.0)
        };
        let brev = hlsl(&[0xBEEB_0B81]).unwrap_or_else(|e| panic!("{e}"));
        let mov = hlsl(&[0xBEEB_03FF, 0x8000_0000]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(brev, mov);
        assert!(brev.contains("2147483648u"), "{brev}");
        compiles(&brev, "brev");
        assert!(hlsl(&[0xBEFE_0BD0]).unwrap_err().contains("special register 126"));
        let off = without(|| hlsl(&[0xBEEB_0B81])).unwrap_err();
        assert!(off.contains("special register 107"), "{off}");
    }

    #[test]
    fn off_is_the_old_stop() {
        let e = without(|| translate_compute(&with(&WIDTH), 8 << 1, [64, 1, 1])).err().expect("refused").0;
        assert!(e.contains("where a value is read"), "{e}");
    }

    #[test]
    fn edits_of_a_run_time_descriptor_are_not_reads() {
        let t = translate_compute(
            &with(&[
                0x871D_FF1D, 0xC000_FFFF,
                0xF420_028E, 0xFA00_0000,
                0xBF8C_C07F,
                0x7E0E_020A,
            ]),
            8 << 1,
            [64, 1, 1],
        );
        match t {
            Ok(t) => assert!(!t.resources.iter().any(|r| matches!(r, Resource::TableWords { .. })), "{:?}", t.resources),
            Err(e) => assert!(!e.0.contains("bb_rw"), "{}", e.0),
        }
    }
}
