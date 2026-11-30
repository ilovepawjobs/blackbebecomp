
use super::{err, Error};
use crate::decode::{Format, Instr, Operand};

pub const BITS: [&str; 16] = [
    "PERSP_SAMPLE_ENA", "PERSP_CENTER_ENA", "PERSP_CENTROID_ENA", "PERSP_PULL_MODEL_ENA", "LINEAR_SAMPLE_ENA", "LINEAR_CENTER_ENA", "LINEAR_CENTROID_ENA", "LINE_STIPPLE_TEX_ENA",
    "POS_X_FLOAT_ENA", "POS_Y_FLOAT_ENA", "POS_Z_FLOAT_ENA", "POS_W_FLOAT_ENA", "FRONT_FACE_ENA", "ANCILLARY_ENA", "SAMPLE_COVERAGE_ENA", "POS_FIXED_PT_ENA",
];

pub fn layout(ena: u32) -> Result<Vec<(u32, u32, u32)>, String> {
    if ena >> 16 != 0 {
        return Err(format!("SPI_PS_INPUT_ENA {ena:#x}: bits above 15 are not measured"));
    }
    if ena & 8 != 0 {
        return Err(format!("SPI_PS_INPUT_ENA {ena:#x}: PERSP_PULL_MODEL_ENA (bit 3): its register count is not measured"));
    }
    let mut out = Vec::new();
    let mut v = 0;
    for bit in 0..16 {
        if ena >> bit & 1 == 1 {
            let n = if matches!(bit, 0 | 1 | 2 | 4 | 5 | 6) { 2 } else { 1 };
            out.push((bit, v, n));
            v += n;
        }
    }
    Ok(out)
}

#[derive(Default, Debug)]
pub struct Uses {
    pub reads: Vec<u32>,
    pub bary: Option<u32>,
    pub whole: Vec<u32>,
    pub part: Vec<u32>,
    pub exact: bool,
}

fn data_count(name: &str) -> u32 {
    if name.ends_with("X4") || name.ends_with("XYZW") { 4 } else if name.ends_with("X3") || name.ends_with("XYZ") { 3 } else if name.ends_with("X2") || name.ends_with("XY") { 2 } else { 1 }
}

fn mimg_addr(i: &Instr) -> u32 {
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

pub fn uses(i: &Instr) -> Uses {
    let mut u = Uses::default();
    let k = if i.name.contains("64") { 2 } else { 1 };
    let span = |v: &mut Vec<u32>, base: u32, n: u32| v.extend((0..n).map(|x| (base + x) & 0xFF));
    let acc = i.name.contains("MAC_") || i.name.contains("FMAC") || (i.name.starts_with("V_DOT") && i.name.contains("C_"));
    let part = ["_F16", "_I16", "_U16", "_B16"].iter().any(|t| i.name.ends_with(t)) || i.name.starts_with("V_PK_") || i.name.contains("_F16_") || i.name.contains("MIX");
    if i.name == "V_NOP" {
        return u;
    }
    u.exact = matches!(i.format, Format::Vop1 | Format::Vop2 | Format::Vopc | Format::Vop3a | Format::Vop3b | Format::Vop3p);
    match i.format {
        Format::Vop1 | Format::Vop2 | Format::Vopc => {
            let s0 = i.bits(8, 0);
            let ext = matches!(s0, 233 | 234 | 249 | 250);
            let sdwa = s0 == 249;
            if s0 >= 256 {
                span(&mut u.reads, s0 - 256, k);
            }
            if ext && !(sdwa && i.bits(55, 55) == 1) {
                span(&mut u.reads, i.bits(39, 32), k);
            }
            if i.format != Format::Vop1 && !(sdwa && i.bits(63, 63) == 1) {
                span(&mut u.reads, i.bits(16, 9), k);
            }
            if i.format != Format::Vopc {
                let d = i.bits(24, 17);
                let keeps = if sdwa { i.bits(44, 43) == 2 && i.bits(42, 40) != 6 } else { ext };
                if acc {
                    span(&mut u.reads, d, k);
                }
                if part || keeps {
                    span(&mut u.part, d, k);
                } else {
                    span(&mut u.whole, d, k);
                }
            }
        }
        Format::Vop3a | Format::Vop3b | Format::Vop3p => {
            let f16 = matches!(i.name, "V_INTERP_P1LL_F16" | "V_INTERP_P1LV_F16" | "V_INTERP_P2_F16");
            for (n, b) in [i.bits(40, 32), i.bits(49, 41), i.bits(58, 50)].into_iter().enumerate() {
                if f16 && (n == 0 || (n == 2 && i.name != "V_INTERP_P2_F16")) {
                    continue;
                }
                if b >= 256 {
                    if f16 && n == 1 {
                        u.bary = Some(b - 256);
                    } else {
                        span(&mut u.reads, b - 256, k);
                    }
                }
            }
            if !((i.format != Format::Vop3p && i.op < 256) || matches!(i.name, "V_READLANE_B32" | "V_READFIRSTLANE_B32")) {
                let d = i.bits(7, 0);
                if acc {
                    span(&mut u.reads, d, k);
                }
                if part || f16 || i.name == "V_WRITELANE_B32" {
                    span(&mut u.part, d, k);
                } else {
                    span(&mut u.whole, d, k);
                }
            }
        }
        Format::Vintrp => {
            if i.name != "V_INTERP_MOV_F32" {
                u.bary = Some(i.bits(7, 0));
            }
            u.whole.push(i.bits(25, 18));
        }
        Format::Mubuf | Format::Mtbuf => {
            let n = i.bits(12, 12) + i.bits(13, 13);
            span(&mut u.reads, i.bits(39, 32), n);
            if i.name.contains("LOAD") {
                if !i.name.contains("D16") {
                    span(&mut u.whole, i.bits(47, 40), data_count(i.name));
                }
            } else {
                span(&mut u.reads, i.bits(47, 40), data_count(i.name).max(if i.name.contains("ATOMIC") { 2 } else { 1 }));
            }
        }
        Format::Mimg => {
            let n = mimg_addr(i);
            if i.words.len() > 2 {
                u.reads.push(i.bits(39, 32));
                let bytes: Vec<u32> = i.words.iter().skip(2).flat_map(|x| (0..4).map(move |b| (x >> (8 * b)) & 0xFF)).collect();
                u.reads.extend(bytes.into_iter().take(n.saturating_sub(1) as usize));
            } else {
                span(&mut u.reads, i.bits(39, 32), n);
            }
            let data = if i.name.starts_with("IMAGE_GATHER4") { 4 } else { i.bits(11, 8).count_ones() };
            if i.name == "IMAGE_STORE" || i.name == "IMAGE_STORE_MIP" || i.name.contains("ATOMIC") {
                span(&mut u.reads, i.bits(47, 40), data.max(1));
            } else if i.bits(63, 63) == 0 {
                span(&mut u.whole, i.bits(47, 40), data);
            } else {
                span(&mut u.part, i.bits(47, 40), data.div_ceil(2));
            }
        }
        Format::Ds => {
            u.reads.push(i.bits(39, 32));
            span(&mut u.reads, i.bits(47, 40), 4);
            span(&mut u.reads, i.bits(55, 48), 4);
        }
        Format::Flat | Format::Global | Format::Scratch => {
            span(&mut u.reads, i.bits(39, 32), 2);
            span(&mut u.reads, i.bits(47, 40), 4);
        }
        Format::Exp => {
            let (en, compr) = (i.bits(3, 0), i.bits(10, 10) == 1);
            for (n, (h, l)) in [(39, 32), (47, 40), (55, 48), (63, 56)].into_iter().enumerate() {
                let on = if compr { n < 2 && en >> (2 * n) & 3 != 0 } else { en >> n & 1 == 1 };
                if on {
                    u.reads.push(i.bits(h, l));
                }
            }
        }
        _ => {}
    }
    u
}

fn ends_entry(i: &Instr) -> bool {
    match i.format {
        Format::Sopp => i.name.starts_with("S_BRANCH") || i.name.starts_with("S_CBRANCH"),
        Format::Sop1 | Format::Sop2 => i.name != "S_WQM_B64" && (i.name.contains("SAVEEXEC") || matches!(i.bits(22, 16), 126 | 127)),
        Format::Sopk => matches!(i.bits(22, 16), 126 | 127),
        Format::Vopc => i.name.starts_with("V_CMPX"),
        Format::Vop3a | Format::Vop3b => i.name.starts_with("V_CMPX"),
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    pub vgpr: u32,
    pub at: usize,
    pub name: &'static str,
    pub bary: bool,
    pub exact: bool,
    pub zero_test: bool,
    pub linear: bool,
    pub sure: bool,
}

fn zero_test(i: &Instr, v: u32) -> bool {
    let cmp = ["V_CMP_EQ_U32", "V_CMP_NE_U32", "V_CMP_EQ_I32", "V_CMP_NE_I32", "V_CMPX_EQ_U32", "V_CMPX_NE_U32", "V_CMPX_EQ_I32", "V_CMPX_NE_I32"].contains(&i.name);
    if !cmp {
        return false;
    }
    let (a, b) = match i.format {
        Format::Vopc if !matches!(i.bits(8, 0), 233 | 234 | 249 | 250) => (i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as u8)),
        Format::Vop3a | Format::Vop3b => (i.src(40, 32), i.src(49, 41)),
        _ => return false,
    };
    let reg = Operand::Vgpr(v as u8);
    (a == Operand::Int(0) && b == reg) || (b == Operand::Int(0) && a == reg)
}

pub fn entry_reads(code: &[Instr]) -> Vec<Read> {
    let mut dead = [false; 256];
    let mut written = [false; 256];
    let mut straight = true;
    let mut out = Vec::new();
    for i in code {
        if i.name == "S_ENDPGM" {
            break;
        }
        let u = uses(i);
        let mut note = |v: u32, bary: bool| {
            let v = v & 0xFF;
            if !dead[v as usize] {
                out.push(Read { vgpr: v, at: i.at, name: i.name, bary, exact: u.exact, zero_test: !bary && zero_test(i, v), linear: !written[v as usize], sure: straight && !written[v as usize] });
            }
        };
        for &v in &u.reads {
            note(v, false);
        }
        if let Some(v) = u.bary {
            note(v, true);
        }
        for &v in &u.whole {
            written[v as usize & 0xFF] = true;
            if straight {
                dead[v as usize & 0xFF] = true;
            }
        }
        for &v in &u.part {
            written[v as usize & 0xFF] = true;
        }
        if ends_entry(i) {
            straight = false;
        }
    }
    out
}

#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub loads: Vec<(u32, String)>,
}

impl Entry {
    pub fn hlsl(&self) -> String {
        self.loads.iter().map(|(v, e)| format!("    v{v} = {e};\n")).collect()
    }
}

pub fn entry(code: &[Instr], ena: u32) -> Result<Entry, Error> {
    let lay = layout(ena).map_err(Error)?;
    let slot = |v: u32| lay.iter().find(|(_, base, n)| v >= *base && v < base + n).map(|(bit, base, _)| (*bit, v - base));
    let mut e = Entry::default();
    for (bit, base, _) in &lay {
        let load = match bit {
            8 => "asuint(input.pos.x)",
            9 => "asuint(input.pos.y)",
            10 => "asuint(input.pos.z)",
            11 => "asuint(input.pos.w)",
            12 => super::h32::face_load(code),
            15 => "((uint(input.pos.y) << 16u) | (uint(input.pos.x) & 0xFFFFu))",
            _ => continue,
        };
        e.loads.push((*base, load.to_string()));
    }
    for r in entry_reads(code) {
        let Some((bit, k)) = slot(r.vgpr) else { continue };
        let name = BITS[bit as usize];
        if r.bary {
            if !r.linear {
                continue;
            }
            if bit != 1 {
                return err(format!("pixel entry: {} at +{:#x} interpolates with v{} = {name} (SPI_PS_INPUT_ENA {ena:#x} bit {bit}): only PERSP_CENTER attributes are written (the PC interpolant would differ)", r.name, r.at, r.vgpr));
            }
            let want = match r.name { "V_INTERP_P1_F32" => Some(0), "V_INTERP_P2_F32" => Some(1), _ => None };
            if want.is_some_and(|w| w != k) {
                return err(format!("pixel entry: {} at +{:#x} reads v{}, the {} of the PERSP_CENTER pair: not the measured I / J order", r.name, r.at, r.vgpr, if k == 0 { "first" } else { "second" }));
            }
            continue;
        }
        if !(r.exact && r.linear) {
            continue;
        }
        match bit {
            8..=11 | 15 => {}
            12 => {
                if let Err(why) = super::h32::face_read(code, r.name, r.zero_test) {
                    return err(format!("pixel entry: {} at +{:#x} reads v{} = FRONT_FACE_ENA (SPI_PS_INPUT_ENA {ena:#x} bit 12) {why}", r.name, r.at, r.vgpr));
                }
            }
            _ if !r.sure => {}
            _ => {
                let why = match bit {
                    0..=6 => "a barycentric register read other than by V_INTERP has no exact PC source",
                    7 => "what the register holds is not known",
                    13 => "only its sample index field [11:8] is measured, and the title's pipelines do not enable it",
                    14 => "the console's per-sample-count mask order is not written, and the title's pipelines do not enable it",
                    _ => "not measured",
                };
                return err(format!("pixel entry: {} at +{:#x} reads v{} = {name} (SPI_PS_INPUT_ENA {ena:#x} bit {bit}): {why}", r.name, r.at, r.vgpr));
            }
        }
    }
    Ok(e)
}

pub fn entry_unknown(code: &[Instr]) -> Result<(), Error> {
    for r in entry_reads(code) {
        if r.sure && r.exact && !r.bary && r.vgpr >= 2 {
            return err(format!("pixel entry: {} at +{:#x} reads v{} before anything writes it, without the pipeline's SPI_PS_INPUT_ENA (not known for this pipeline)", r.name, r.at, r.vgpr));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::translate::{packet_exports, translate_exports, translate_exports_wave, Exports, Stage};

    fn ex(ena: Option<u32>) -> Option<Exports> {
        Some(Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: ena })
    }

    fn run(words: &[u32], ena: Option<u32>) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        translate_exports(Stage::Pixel, &ins, &[], ex(ena)).map(|t| t.hlsl(0)).map_err(|e| e.0)
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if dxc.exists() {
            let file = std::env::temp_dir().join(format!("bb_h30_{name}.hlsl"));
            std::fs::write(&file, hlsl).unwrap();
            let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
            assert!(out.status.success(), "{}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(file.with_extension("dxil"));
        }
    }

    #[test]
    fn the_layout_is_the_kits() {
        let l = |e| super::layout(e).unwrap();
        assert_eq!(l(0x0007), [(0, 0, 2), (1, 2, 2), (2, 4, 2)]);
        assert_eq!(l(0x0022), [(1, 0, 2), (5, 2, 2)]);
        assert_eq!(l(0x1302), [(1, 0, 2), (8, 2, 1), (9, 3, 1), (12, 4, 1)]);
        assert_eq!(l(0x7f22), [(1, 0, 2), (5, 2, 2), (8, 4, 1), (9, 5, 1), (10, 6, 1), (11, 7, 1), (12, 8, 1), (13, 9, 1), (14, 10, 1)]);
        assert_eq!(l(0x8080), [(7, 0, 1), (15, 1, 1)]);
        assert!(super::layout(0x8).is_err() && super::layout(0x10000).is_err());
    }

    const X: [u32; 2] = [0x7e000cf9, 0x00040601];
    const Y: [u32; 2] = [0x7e040cf9, 0x00050601];
    const HALF_X: u32 = 0x060000f0;
    const HALF_Y: u32 = 0x060404f0;
    const PK4: u32 = 0x5e080500;
    const PK5: u32 = 0x5e0a0500;
    const EXP: [u32; 2] = [0xf8001c0f, 0x00000504];
    const END: u32 = 0xbf810000;

    fn title() -> Vec<u32> {
        vec![X[0], X[1], Y[0], Y[1], HALF_X, HALF_Y, PK4, PK5, EXP[0], EXP[1], END]
    }

    #[test]
    fn the_packed_position_is_the_pixel() {
        let h = run(&title(), Some(0x8080)).unwrap();
        assert!(h.contains("    v1 = ((uint(input.pos.y) << 16u) | (uint(input.pos.x) & 0xFFFFu));\n"), "{h}");
        assert!(!h.contains("bb_face"), "{h}");
        compiles("packed", &h);
    }

    #[test]
    fn a_register_without_a_source_is_refused() {
        let e = run(&title(), Some(0x0002)).unwrap_err();
        assert!(e.contains("PERSP_CENTER_ENA") && e.contains("bit 1") && e.contains("v1"), "{e}");
        let e = run(&title(), Some(0x2080)).unwrap_err();
        assert!(e.contains("ANCILLARY_ENA") && e.contains("bit 13"), "{e}");
        let e = run(&title(), Some(0x4080)).unwrap_err();
        assert!(e.contains("SAMPLE_COVERAGE_ENA"), "{e}");
        let e = run(&[0x7e000cf9, 0x00040603, PK4, PK5, EXP[0], EXP[1], END], None).unwrap_err();
        assert!(e.contains("without the pipeline's SPI_PS_INPUT_ENA") && e.contains("v3"), "{e}");
        let e = run(&title(), Some(0x8088)).unwrap_err();
        assert!(e.contains("PERSP_PULL_MODEL_ENA"), "{e}");
    }

    fn probe(b: &[u8], attributes: u32) -> (u32, Result<String, String>) {
        let r = crate::xbox::pixel_registers(b).unwrap();
        let (code, _) = crate::xbox::isa(b).unwrap();
        let ins = crate::decode::decode(&code).unwrap();
        let e = Some(Exports { vs_out_cntl: 0, z_format: r.z_format, db_shader_control: r.db_shader_control, ps_input_ena: Some(r.ps_input_addr) });
        (r.ps_input_addr, translate_exports_wave(Stage::Pixel, &ins, &[], e, Some(r.wave32)).map(|t| t.hlsl(attributes)).map_err(|e| e.0))
    }


    #[test]
    fn pipeline_027256_takes_x_and_y_from_the_position() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/corpus");
        let dir = if dir.exists() { dir } else { std::path::PathBuf::from("runs/corpus") };
        let (Ok(code), Ok(packet), Ok(meta)) = (std::fs::read(dir.join("027256_ps_isa.bin")), std::fs::read(dir.join("027256_sg_packet.bin")), std::fs::read(dir.join("027256_ps_isameta.bin"))) else { return };
        let packet: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let e = packet_exports(&packet);
        assert_eq!(e.and_then(|e| e.ps_input_ena), Some(0x8080));
        let ins = crate::decode::decode(&code).unwrap();
        let t = crate::translate::with_code(&code, || translate_exports_wave(Stage::Pixel, &ins, &crate::translate::user_layout(&meta), e, crate::translate::packet_ps_wave32(&packet))).map_err(|e| e.0).unwrap();
        let h = t.hlsl(0);
        assert!(h.contains("    v1 = ((uint(input.pos.y) << 16u) | (uint(input.pos.x) & 0xFFFFu));\n"), "{h}");
        compiles("027256", &h);
    }
}
