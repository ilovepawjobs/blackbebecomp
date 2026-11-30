
use super::{err, h30, Error};
use crate::decode::Instr;

#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub vertex: bool,
    pub instance: bool,
}

pub const INSTANCE: &str = "instance";
pub const START: &str = "bb_base_instance";

impl Entry {
    pub fn hlsl(&self, body: &str) -> String {
        let mut h = String::new();
        if self.vertex && names(body, "s3") {
            h.push_str(&format!("    s3 = {START};\n"));
        }
        if self.instance {
            h.push_str(&format!("    v3 = {INSTANCE};\n"));
        }
        h
    }
}

fn names(body: &str, name: &str) -> bool {
    let b = body.as_bytes();
    let part = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    body.match_indices(name).any(|(k, _)| !(k > 0 && part(b[k - 1])) && !b.get(k + name.len()).is_some_and(|c| part(*c)))
}

pub fn entry(code: &[Instr]) -> Result<Entry, Error> {
    let mut e = Entry { vertex: true, instance: false };
    for r in h30::entry_reads(code) {
        match r.vgpr {
            3 => e.instance = true,
            1 | 2 if r.sure && r.exact => {
                return err(format!("vertex entry: {} at +{:#x} reads v{} before anything writes it: what the register holds at a vertex shader's entry is not known (v0 = the vertex index, v3 = the instance number are measured)", r.name, r.at, r.vgpr));
            }
            _ => {}
        }
    }
    Ok(e)
}

pub fn entry_fetch(code: &[Instr]) -> Result<Entry, Error> {
    let mut e = Entry { vertex: false, instance: false };
    for r in h30::entry_reads(code) {
        match r.vgpr {
            3 => e.instance = true,
            1 | 2 if r.sure && r.exact => {
                return err(format!("vertex entry: {} at +{:#x} reads v{} before anything writes it in a shader that calls the fetch shader: what the register holds at its entry is not known (v3 = the instance number is measured)", r.name, r.at, r.vgpr));
            }
            _ => {}
        }
    }
    Ok(e)
}

pub fn packet_instance_field(w: &[u32]) -> Option<u32> {
    super::packet_legacy(w).then(|| (w[14] >> 24) & 3)
}

#[cfg(test)]
mod tests {
    use crate::translate::{translate_exports, Stage};

    fn code(words: &[u32]) -> Vec<crate::decode::Instr> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        crate::decode::decode(&bytes).unwrap()
    }

    fn run(words: &[u32]) -> Result<String, String> {
        translate_exports(Stage::Vertex, &code(words), &[], None).map(|t| t.hlsl(0)).map_err(|e| e.0)
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if dxc.exists() {
            let file = std::env::temp_dir().join(format!("bb_h43_{name}.hlsl"));
            std::fs::write(&file, hlsl).unwrap();
            let out = std::process::Command::new(dxc).args(["-nologo", "-T", "vs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
            assert!(out.status.success(), "{}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
            let _ = std::fs::remove_file(&file);
            let _ = std::fs::remove_file(file.with_extension("dxil"));
        }
    }

    const END: u32 = 0xbf810000;
    const EXP_V3: [u32; 2] = [0xf80008cf, 0x01000003];
    const I_INST: [u32; 7] = [0x7e060d03, 0x7e000280, 0x7e0202f2, 0x10060608, EXP_V3[0], EXP_V3[1], END];
    const I_VERT: [u32; 7] = [0x7e000d00, 0x7e020280, 0x7e0402f2, 0x10000008, 0xf80008cf, 0x02010100, END];
    const I_ALL: [u32; 11] = [0x7e000d00, 0x7e060d03, 0x7e020c02, 0x7e040c03, 0x10000008, 0x10060609, 0x1002020a, 0x1004040b, 0xf80008cf, 0x02010300, END];

    #[test]
    fn the_instance_register_is_loaded() {
        let h = run(&I_INST).unwrap();
        assert!(h.contains("VsOut main(uint vertex : SV_VertexID, uint instance : SV_InstanceID)"), "{h}");
        assert!(h.contains("    v3 = instance;\n"), "{h}");
        assert!(!h.contains("    s3 = bb_base_instance;"), "{h}");
        compiles("i_inst", &h);
    }

    #[test]
    fn a_shader_without_instances_is_unchanged() {
        let h = run(&I_VERT).unwrap();
        assert!(h.contains("VsOut main(uint vertex : SV_VertexID, uint instance : SV_InstanceID) {"), "{h}");
        assert!(!h.contains("    v3 = instance;"), "{h}");
        compiles("i_vert", &h);
    }

    #[test]
    fn the_start_instance_is_a_draw_constant() {
        let h = run(&I_ALL).unwrap();
        assert!(h.contains("uint bb_base_vertex; uint bb_base_instance;"), "{h}");
        assert!(h.contains("    s3 = bb_base_instance;\n") && h.contains("    v3 = instance;\n") && h.contains("    s2 = bb_base_vertex;\n"), "{h}");
        assert!(h.contains("float(s3)") || h.contains("s3"), "{h}");
        compiles("i_all", &h);
    }

    #[test]
    fn the_per_instance_index_is_instance_plus_start() {
        let h = run(&[0x4a060603, 0x7e060d03, 0x7e000280, 0x7e0202f2, EXP_V3[0], EXP_V3[1], END]).unwrap();
        assert!(h.contains("    s3 = bb_base_instance;\n") && h.contains("    v3 = instance;\n"), "{h}");
        compiles("i_fetch", &h);
    }

    #[test]
    fn the_start_instance_is_loaded_only_where_s3_is_named() {
        assert!(super::names("    v1 = s3;
", "s3") && super::names("s3 = 1u;", "s3") && super::names("f(s3)", "s3"));
        assert!(!super::names("    v1 = s30 + ls3 + bb_s3 + s3x;
", "s3"));
        let h = run(&I_VERT).unwrap();
        assert!(!h.contains("    s3 = bb_base_instance;"), "{h}");
    }

    #[test]
    fn a_read_of_an_unknown_entry_register_is_refused() {
        for (w, v) in [(0x7e060d01u32, "v1"), (0x7e060d02, "v2")] {
            let e = run(&[w, 0x7e000280, 0x7e0202f2, EXP_V3[0], EXP_V3[1], END]).unwrap_err();
            assert!(e.contains("vertex entry") && e.contains(v) && e.contains("not known"), "{e}");
        }
        let h = run(&[0x7e020280, 0x7e060d01, 0x7e000280, 0x7e0202f2, EXP_V3[0], EXP_V3[1], END]).unwrap();
        assert!(!h.contains("instance"), "{h}");
    }

    #[test]
    #[ignore]
    fn census() {
        let Some(dir) = std::env::var_os("BLACKBEBE_CORPUS") else { return };
        let dir = std::path::PathBuf::from(dir);
        let mut ids: Vec<String> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.ends_with("_vs_isa.bin") || n.ends_with("_vs.bin")).collect();
        ids.sort();
        let (mut total, mut dxil, mut reads3, mut sure3, mut field3, mut field_only, mut read_only, mut v12, mut sure12, mut s3_any, mut fetch_add, mut scaled, mut other_field) = (0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0);
        let mut first: std::collections::BTreeMap<String, (u32, String)> = Default::default();
        let mut samples: Vec<String> = Vec::new();
        for f in &ids {
            let n = &f[..6];
            let Ok(mut b) = std::fs::read(dir.join(f)) else { continue };
            let is_dxil = b.starts_with(b"DXBC");
            if is_dxil {
                match crate::xbox::isa(&b) {
                    Ok((c, _)) => b = c,
                    Err(_) => continue,
                }
            }
            let Ok(ins) = crate::decode::decode(&b) else { continue };
            total += 1;
            let rd = super::h30::entry_reads(&ins);
            let r3: Vec<_> = rd.iter().filter(|r| r.vgpr == 3).collect();
            let r12: Vec<_> = rd.iter().filter(|r| r.vgpr == 1 || r.vgpr == 2).collect();
            let s3: Vec<_> = ins.iter().take_while(|i| i.name != "S_ENDPGM").filter(|i| matches!(i.format, crate::decode::Format::Vop1 | crate::decode::Format::Vop2) && i.bits(8, 0) == 3).collect();
            let add = s3.iter().any(|i| i.name == "V_ADD_NC_U32" && i.bits(16, 9) == 3);
            let pw: Vec<u32> = std::fs::read(dir.join(format!("{n}_sg_packet.bin"))).unwrap_or_default().chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            let field = super::packet_instance_field(&pw);
            if is_dxil {
                dxil += 1;
                if r3.iter().chain(&r12).any(|r| r.sure && r.exact) {
                    println!("DXIL {n}: a certain entry read of v1..v3");
                }
                continue;
            }
            match field {
                Some(3) => field3 += 1,
                Some(0) | None => {}
                Some(_) => other_field += 1,
            }
            let sure = r3.iter().any(|r| r.sure && r.exact);
            if !r3.is_empty() {
                reads3 += 1;
                let r = r3[0];
                let e = first.entry(r.name.to_string()).or_insert((0, n.to_string()));
                e.0 += 1;
                if samples.len() < 12 {
                    samples.push(n.to_string());
                }
            }
            if sure {
                sure3 += 1;
            }
            if field == Some(3) && !sure {
                field_only += 1;
                if field_only <= 5 {
                    println!("field 3 without a certain read of v3: {n} (any read {})", !r3.is_empty());
                }
            }
            if sure && field != Some(3) {
                read_only += 1;
                if read_only <= 5 {
                    println!("a certain read of v3 with field {field:?}: {n} {} at +{:#x}", r3[0].name, r3[0].at);
                }
            }
            if !r12.is_empty() {
                v12 += 1;
            }
            if r12.iter().any(|r| r.sure && r.exact) {
                sure12 += 1;
                if sure12 <= 5 {
                    println!("a certain read of v1 / v2: {n} {} at +{:#x} v{}", r12[0].name, r12[0].at, r12[0].vgpr);
                }
            }
            if !s3.is_empty() {
                s3_any += 1;
            }
            if add {
                fetch_add += 1;
            }
            if r3.first().is_some_and(|r| r.name.contains("LSHL") || r.name.contains("MUL")) {
                scaled += 1;
            }
        }
        println!("h43 census: {total} vertex shaders ({dxil} DXIL); v3 entry reads possible {reads3}, certain {sure3}; packet field 3: {field3} (other non-zero {other_field}); field 3 without a certain read {field_only}; a certain read without field 3 {read_only}");
        println!("h43 census: v1 / v2 entry reads possible {v12}, certain {sure12}; s3 read by a vector instruction {s3_any}, v3 + s3 (per-instance fetch index) {fetch_add}; first use a shift or multiply {scaled}");
        println!("h43 census: first instruction reading v3 (count, a sample): {first:?}");
        println!("h43 census: samples {samples:?}");
    }

    const F_INST: [u32; 23] = [
        0xd58031ad, 0x03ff29b4, 0xb4c5ff9e, 0xd580ea8d, 0x03ffc525, 0x94db4301, 0xbe842104, 0xbfa00003, 0x7e020d03, 0xbf8c3f70, 0x0e000808, 0x0e040a09,
        0x0e060c0a, 0x0e0a0e0b, 0x5600020c, 0x7e0202f2, 0xf80008cf, 0x05030200, 0xbf8cff0f, 0x7e000280, 0xf800020f, 0x01000000, 0xbf810000,
    ];

    #[test]
    fn the_first_compilers_instance_register_is_loaded() {
        use crate::translate::{translate_with_inputs, VertexInput};
        let inputs = [VertexInput { vgpr: 4, mask: 15, format: 2, slot: 0, offset: 0, instance_step: None }];
        let t = translate_with_inputs(&code(&F_INST), &inputs).unwrap_or_else(|e| panic!("{}", e.0));
        let h = t.hlsl(0);
        assert!(h.contains("uint instance : SV_InstanceID") && h.contains("    v3 = instance;
"), "{h}");
        assert!(!h.contains("    s3 = bb_base_instance;"), "{h}");
        compiles("f_inst", &h);
        let mut w = F_INST;
        w[8] = 0x7e020d01;
        let e = translate_with_inputs(&code(&w), &inputs).map(|_| ()).expect_err("v1 is not known");
        assert!(e.0.contains("reads v1 before anything writes it in a shader that calls the fetch shader"), "{}", e.0);
    }
}
