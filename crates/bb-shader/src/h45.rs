
use super::{err, At, Error, Stage, Tx};
use crate::decode::Instr;

#[derive(Clone, Default)]
pub(super) struct H45 {
    loops: Vec<(bool, u32)>,
    ended: Vec<bool>,
}

thread_local! {
    static LOOP_OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn loop_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !LOOP_OFF.with(|o| o.get()) && *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H45_LOOP_OFF").is_none())
}

#[cfg(test)]
fn without_loop<T>(f: impl FnOnce() -> T) -> T {
    let prev = LOOP_OFF.with(|o| o.replace(true));
    let r = f();
    LOOP_OFF.with(|o| o.set(prev));
    r
}

pub fn cube_location(tag: &str, s: &str, t: &str, z: &str) -> (Vec<String>, String) {
    let (k, f, p, d) = (format!("bb_h45k{tag}"), format!("bb_h45f{tag}"), format!("bb_h45p{tag}"), format!("bb_h45d{tag}"));
    let lines = vec![
        format!("float3 {k} = float3({s}, {t}, {z});"),
        format!("float {f} = {k}.z - 8.0f * floor({k}.z * 0.125f);"),
        format!("float2 {p} = 2.0f * {k}.xy - 3.0f;"),
        format!(
            "float3 {d} = {f} < 0.5f ? float3(1.0f, -{p}.y, -{p}.x) : {f} < 1.5f ? float3(-1.0f, -{p}.y, {p}.x) : {f} < 2.5f ? float3({p}.x, 1.0f, {p}.y) : {f} < 3.5f ? float3({p}.x, -1.0f, -{p}.y) : {f} < 4.5f ? float3({p}.x, -{p}.y, 1.0f) : float3(-{p}.x, -{p}.y, -1.0f);"
        ),
    ];
    (lines, format!("float4({d}, floor({k}.z * 0.125f))"))
}

pub(super) fn mimg_addr(i: &Instr) -> Vec<u32> {
    let n = i.name;
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H45_ADDR_OFF").is_some()) {
        let count = 4 + if n.contains("_D") || n.contains("_CD") { 6 } else { 0 } + [n.contains("_O"), n.contains("_B"), n.contains("_C"), n.ends_with("_L") || n.contains("_L_"), n.contains("_CL")].iter().filter(|x| **x).count() as u32;
        return (0..count).map(|k| i.bits(39, 32) + k).collect();
    }
    if n.contains("BVH") {
        return (0..12).map(|k| super::addr_reg(i, i.bits(39, 32), k)).collect();
    }
    let body = match i.bits(5, 3) {
        0 => 1,
        1 | 4 => 2,
        2 | 3 | 5 => 3,
        _ => 4,
    };
    let tokens: Vec<_> = n.split('_').collect();
    let has = |t| tokens.contains(&t);
    let derivatives = has("D") || has("CD");
    let dims: u32 = if matches!(i.bits(5, 3), 4 | 5) { body - 1 } else { body };
    let gradients = if !derivatives { 0 } else if has("G16") { 2 * dims.div_ceil(2) } else { 2 * dims };
    let components = body + [has("O"), has("B"), has("C") || has("CD"), has("L"), has("CL"), has("MIP") || n.contains("RESINFO")].into_iter().filter(|x| *x).count() as u32;
    let count = gradients + if i.bits(62, 62) != 0 { components.div_ceil(2) } else { components };
    (0..count).map(|k| super::addr_reg(i, i.bits(39, 32), k)).collect()
}

thread_local! {
    static CUBE_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn cube_on() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    CUBE_ON.with(|c| c.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H45_CUBE").map_or(true, |v| v != "0"))
}

pub fn cube_force(on: bool) {
    CUBE_ON.with(|c| c.set(on));
}

impl Tx {
    pub(super) fn h45_loop_ok(&self) -> bool {
        self.h45.loops.len() == self.loops.len() && self.h45.loops.iter().all(|l| l.0)
    }

    pub(super) fn h45_plain(&self, i: &Instr) -> bool {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.h41_h23() && matches!(i.name, "V_CVT_F32_U32" | "V_CVT_F32_I32") && *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H45_CVT_OFF").is_none())
    }

    pub(super) fn h45_vcc(&self, d: u32) -> bool {
        static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.stage == Stage::Pixel && self.wave32 && (d == 106 || d == 107) && *ENV.get_or_init(|| std::env::var_os("BLACKBEBE_H45_VCC_OFF").is_none())
    }

    pub(super) fn h45_lp_at(&mut self, code: &[Instr], index: &At, head: usize, entry: usize, latch: usize, hi: usize) -> Result<usize, Error> {
        let try_on = loop_on() && self.stage == Stage::Pixel && self.h23.on && self.h41_h23() && self.h45.loops.iter().all(|l| l.0) && self.h45.loops.len() == self.loops.len();
        let mut stop = None;
        if try_on {
            let snap = self.clone();
            self.h45.loops.push((true, self.h23.made));
            let r = self.lp_at(code, index, head, entry, latch, hi);
            let bad = self.h45.ended.pop().unwrap_or(true);
            self.h23.cur.clear();
            match r {
                Ok(next) if !bad => return Ok(next),
                Ok(_) => {}
                Err(e) => stop = Some(e),
            }
            *self = snap;
        }
        self.h45.loops.push((false, self.h23.made));
        let r = self.lp_at(code, index, head, entry, latch, hi);
        self.h45.ended.pop();
        self.h23.cur.clear();
        match (r, stop) {
            (Err(_), Some(e)) => Err(e),
            (r, _) => r,
        }
    }

    pub(super) fn h45_loop_end(&mut self, divergent: bool) {
        let (on, made) = self.h45.loops.pop().unwrap_or((false, 0));
        self.h45.ended.push(on && divergent && self.h23.made != made);
    }

    pub(super) fn h45_cube_check(&self, i: &Instr, suffix: &str, gather: bool, a16: bool) -> Result<(), Error> {
        if !cube_on() || gather {
            return err(format!("{} of dimension 3 is not written yet", i.name));
        }
        if suffix == "_D" {
            return err(format!("{} of dimension 3 (a cube sample with derivatives: the face derivatives are not turned back into the direction's) is not written yet", i.name));
        }
        if a16 || i.bits(63, 63) != 0 {
            return err(format!("{} of dimension 3 with A16 or D16 is not written yet", i.name));
        }
        Ok(())
    }

    pub(super) fn h45_cube(&mut self, i: &Instr, c: &[String]) -> String {
        let (lines, at) = cube_location(&i.at.to_string(), &c[0], &c[1], &c[2]);
        for l in lines {
            self.line(l);
        }
        at
    }
}

#[cfg(test)]
mod loop_tests {
    use crate::translate::{translate_exports_wave, Stage};

    fn ps_wave(w: &[u32], wave32: bool) -> Result<String, String> {
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        translate_exports_wave(Stage::Pixel, &ins, &[(11, 0)], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(wave32)).map(|t| t.hlsl(2)).map_err(|e| e.0)
    }

    fn ps(w: &[u32]) -> Result<String, String> {
        ps_wave(w, true)
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h45_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}
{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    const PRE: [u32; 5] = [
        0xC8640700, 0xC8650701, 0x7E320F19,
        0xBE8D037E,
        0xBEAB0385,
    ];
    const HEAD: [u32; 8] = [
        0xBEA4132B,
        0x8F262481,
        0xD548001A, 0x02044919,
        0x892A2B26,
        0xBEDB0324,
        0x7D2A3480,
        0xBF88000A,
    ];
    const MAKE: [u32; 3] = [
        0x7E34285B,
        0x103434FF, 0x3B808081,
    ];
    const TEST: [u32; 7] = [
        0xD401002D, 0x00023480,
        0x872D7E2D,
        0xBF840002,
        0x083A16F2,
        0xBF820001,
        0x7E3A0317,
    ];
    const END: [u32; 8] = [
        0xBEFE030D,
        0xBEAB032A,
        0xBF01802A,
        0xBF85FFEA,
        0x7E00031D,
        0xF800180F, 0x03020100,
        0xBF810000,
    ];

    fn title() -> Vec<u32> {
        [&PRE[..], &HEAD, &MAKE, &TEST, &END].concat()
    }

    #[test]
    fn test_of_scalars_inside_a_loop_every_thread_runs_alike() {
        let h = ps(&title()).unwrap();
        let l = h.find("[loop] for").expect("a loop");
        assert!(!h[..l].contains(" = 0.0f < asfloat(hu") && h[l..].contains(" = 0.0f < asfloat(hu"), "{h}");
        compiles("loop", &h);
        let e = super::without_loop(|| ps(&title())).unwrap_err();
        assert!(e.contains("V_SUB_F32 runs in lanes outside"), "{e}");
    }

    #[test]
    fn test_of_an_integer_register_as_a_float() {
        let mut w = title();
        w[13] = 0x7E340C5B;
        let h = ps(&w).unwrap();
        assert!(h.contains(" = 0.0f < asfloat(hu"), "{h}");
        compiles("cvt", &h);
    }

    #[test]
    fn scc_kept_in_vcc_hi_of_wave32_code() {
        let w = [
            0xC99C0700, 0xC99D0701, 0x7ECE0F67,
            0xBEAB0385,
            0xBF01802B,
            0xBEEB03FD,
            0xBF01806B,
            0x854A80C1,
            0x7E00024A,
            0xF800180F, 0x03020100,
            0xBF810000,
        ];
        let h = ps(&w).unwrap();
        assert!(h.contains("s107 = scc;") && h.contains("int(s107) != int(0u)"), "{h}");
        compiles("vcc", &h);
        let mut w = w.to_vec();
        w.insert(6, 0x7D0ACE81);
        let h = ps(&w).unwrap();
        let (m, r) = (h.find(" = int(1u) != int(v103)").expect("the compare"), h.find("int(s107) != int(0u)").expect("the read"));
        assert!(m < r && h.contains("s107 = scc;"), "{h}");
        assert!(ps_wave(&w, false).is_err() || !ps_wave(&w, false).unwrap().contains("s107 = scc;"));
    }

    #[test]
    fn carry_into_vcc_hi_of_wave32_code() {
        let w = [
            0xC8640700, 0xC8650701, 0x7E320F19,
            0x7D0A3281,
            0xD5286B19, 0x01AA3280,
            0x7E000319,
            0xF800180F, 0x03020100,
            0xBF810000,
        ];
        let h = ps(&w).unwrap();
        assert!(h.contains("uint64_t t") && h.contains("v25 = uint(t"), "{h}");
        compiles("carry", &h);
        let e = ps_wave(&w, false).unwrap_err();
        assert!(e.contains("carry into special register 107"), "{e}");
    }

    #[test]
    fn address_registers_of_an_image_instruction() {
        let one = |w: &[u32]| {
            let bytes: Vec<u8> = w.iter().chain(&[0xBF810000]).flat_map(|w| w.to_le_bytes()).collect();
            super::mimg_addr(&crate::decode::decode(&bytes).unwrap_or_else(|e| panic!("{}", e.what))[0])
        };
        assert_eq!(one(&[0xF0900718, 0x02755679]), vec![121, 122, 123, 124]);
        assert_eq!(one(&[0xF090071A, 0x02F8655B, 0x00514961]), vec![91, 97, 73, 81]);
        assert_eq!(one(&[0xF0BC0108, 0x01F65855]), vec![85, 86, 87]);
    }

    #[test]
    fn copies_end_at_the_loops_boundaries() {
        let mut w = title();
        w[13] = 0x7E342919;
        let e = ps(&w).unwrap_err();
        assert!(e.contains("runs in lanes outside"), "{e}");
        let mut w: Vec<u32> = vec![0xC8640700, 0xC8650701, 0x7E320F19, 0xBE8D037E, 0xBEAB0385, 0xBEDB032B, 0x7D2A3280];
        w.extend(MAKE);
        w.extend([0xBEA4132B, 0x8F262481, 0x892A2B26]);
        w.extend(TEST);
        w.extend([0xBEAB032A, 0xBF01802A, 0xBF85FFF3, 0xBEFE030D, 0x7E00031D, 0xF800180F, 0x03020100, 0xBF810000]);
        let e = ps(&w).unwrap_err();
        assert!(e.contains("runs in lanes outside"), "{e}");
        let mut w: Vec<u32> = vec![0xC8640700, 0xC8650701, 0x7E320F19, 0xBE8D037E, 0xBEAB0385, 0xBEDB032B, 0x7D2A3280];
        w.extend(MAKE);
        w.extend([0xBEA4132B, 0x8F262481, 0x892A2B26]);
        w.extend(TEST);
        w.extend(MAKE);
        w.extend([0xBEAB032A, 0xBF01802A, 0xBF85FFF0, 0xBEFE030D, 0x7E00031D, 0xF800180F, 0x03020100, 0xBF810000]);
        let e = ps(&w).unwrap_err();
        assert!(e.contains("runs in lanes outside"), "{e}");
    }
}

#[cfg(test)]
mod tests {
    use crate::translate::translate_compute;

    const RSRC2: u32 = 0x10 << 1 | 1 << 7;

    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn dxc(h: &str, profile: &str, name: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h45_{name}.hlsl"));
        std::fs::write(&file, h).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{}\n{h}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    pub(crate) const CUBE_LZ: [u32; 21] = [
        0xBE850380,
        0xF40C0202, 0xFA000000,
        0xF4080402, 0xFA000020,
        0xD5470004, 0x040A0103,
        0xD5450005, 0x040A0103,
        0xD5460006, 0x040A0103,
        0xD5440009, 0x040A0103,
        0xD5AA0104, 0x00000104,
        0x5A0E0905, 0x3FC00000,
        0x5A100906, 0x3FC00000,
        0xF09C0F18, 0x00820007,
    ];

    fn cs(code: &[u32]) -> Result<crate::translate::Translation, String> {
        super::cube_force(true);
        let mut c = code.to_vec();
        c.push(0xBF810000);
        let ins = crate::decode::decode(&words(&c)).map_err(|e| e.what)?;
        translate_compute(&ins, RSRC2, [64, 1, 1]).map_err(|e| e.0)
    }

    #[test]
    fn cube_sample_is_a_cube_array_sample_of_the_direction() {
        let t = cs(&CUBE_LZ).unwrap();
        assert!(t.resources.iter().any(|r| matches!(r, crate::translate::Resource::TableTexture { dim: 3, .. })), "{:?}", t.resources);
        let h = t.hlsl(0);
        assert!(h.contains("TextureCubeArray<float4> r"), "{h}");
        assert!(h.contains("float3 bb_h45k") && h.contains(".SampleLevel(r") && h.contains("float4(bb_h45d"), "{h}");
        dxc(&h, "cs_6_6", "cube_lz");
        for (w0, w1, what) in [(0xF0900F18u32, 0x00820007u32, ".SampleLevel("), (0xF0BC0118, 0x00820007, ".SampleCmpLevelZero(")] {
            let mut c = CUBE_LZ.to_vec();
            let n = c.len();
            c[n - 2] = w0;
            c[n - 1] = w1;
            let h = cs(&c).unwrap().hlsl(0);
            assert!(h.contains(what) && h.contains("float4(bb_h45d"), "{h}");
            dxc(&h, "cs_6_6", "cube_variant");
        }
    }

    #[test]
    fn cube_forms_not_written_stay_refused() {
        let with = |w0: u32, w1: u32| {
            let mut c = CUBE_LZ.to_vec();
            let n = c.len();
            c[n - 2] = w0;
            c[n - 1] = w1;
            cs(&c).map(|t| t.hlsl(0))
        };
        assert!(with(0xF0880F18, 0x00820007).unwrap_err().contains("with derivatives"));
        assert!(with(0xF09C0F18, 0x40820007).unwrap_err().contains("A16 or D16"));
        assert!(with(0xF11C0118, 0x00820007).unwrap_err().contains("of dimension 3 is not written yet"));
    }
}
