
pub mod decode;
pub mod opcodes;
pub mod translate;
pub mod xbox;

#[cfg(test)]
mod tests {
    #[test]
    #[ignore]
    fn reference_compute() {
        let dir = std::path::PathBuf::from(std::env::var_os("BLACKBEBE_SHADER_PROBES").expect("BLACKBEBE_SHADER_PROBES"));
        let dxc = std::env::var_os("BLACKBEBE_DXC").expect("BLACKBEBE_DXC");
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "dxil") && !p.file_stem().unwrap().to_string_lossy().ends_with(".translated")).collect();
        files.sort();
        assert!(!files.is_empty());
        let mut failures = Vec::new();
        for file in files {
            let result = (|| -> Result<(), String> {
                let bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
                let (code, _) = super::xbox::isa(&bytes)?;
                let ins = super::decode::decode(&code).map_err(|e| e.what)?;
                let (rsrc2, nt, wave32) = super::xbox::compute_info(&bytes)?;
                let t = super::translate::translate_compute_wave(&ins, rsrc2, nt, wave32, true).map_err(|e| e.0)?;
                let hlsl = file.with_extension("translated.hlsl");
                std::fs::write(&hlsl, t.hlsl(0)).map_err(|e| e.to_string())?;
                let output = std::process::Command::new(&dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&hlsl).arg("-Fo").arg(file.with_extension("translated.dxil")).output().map_err(|e| e.to_string())?;
                println!("{} wave{} {:?}", file.display(), if wave32 { 32 } else { 64 }, t.resources);
                if output.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&output.stderr).into_owned()) }
            })();
            if let Err(e) = result {
                failures.push(format!("{}: {e}", file.display()));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    #[ignore]
    fn corpus_dxil() {
        use super::translate::{Stage, translate};
        use std::collections::BTreeMap;
        let Some(dir) = std::env::var_os("BLACKBEBE_CORPUS") else { return };
        let dir = std::path::PathBuf::from(dir);
        let mut by_id: BTreeMap<String, Vec<(String, Vec<u8>)>> = BTreeMap::new();
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let f = e.file_name().to_string_lossy().into_owned();
            let Some((id, kind)) = f.trim_end_matches(".bin").split_once('_') else { continue };
            if kind == "vs" || kind == "ps" || kind == "cs" {
                let b = std::fs::read(e.path()).unwrap();
                if b.starts_with(b"DXBC") {
                    by_id.entry(id.to_string()).or_default().push((kind.to_string(), b));
                }
            }
        }
        let compile = std::env::var_os("BLACKBEBE_CORPUS_COMPILE").is_some();
        let (mut ok, mut bad, mut compile_fail) = (0, 0, 0);
        let mut why: BTreeMap<String, u32> = BTreeMap::new();
        for (n, stages) in &by_id {
            let mut done = Vec::new();
            let mut fail = None;
            for (kind, b) in stages {
                let st = if kind == "vs" { Stage::Vertex } else { Stage::Pixel };
                let r = super::xbox::isa(b).and_then(|(c, _)| super::decode::decode(&c).map_err(|e| format!("decode: {}", e.what))).and_then(|ins| {
                    if kind == "cs" {
                        let (rsrc2, nt, w32) = super::xbox::compute_info(b)?;
                        super::translate::translate_compute_wave(&ins, rsrc2, nt, w32, true).map_err(|e| e.0)
                    } else if kind == "vs" && ins.iter().any(|i| i.name == "S_SWAPPC_B64") {
                        let inputs = [super::translate::VertexInput { vgpr: 4, mask: 3, format: 16, slot: 0, offset: 0, instance_step: None }, super::translate::VertexInput { vgpr: 8, mask: 1, format: 42, slot: 0, offset: 8, instance_step: None }];
                        super::translate::translate_with_inputs(&ins, &inputs).map_err(|e| e.0)
                    } else if kind == "ps" {
                        let r = super::xbox::pixel_registers(b).ok();
                        let ex = r.map(|r| super::translate::Exports { vs_out_cntl: 0, z_format: r.z_format, db_shader_control: r.db_shader_control, ps_input_ena: Some(r.ps_input_addr) });
                        super::translate::translate_exports_wave(st, &ins, &[], ex, r.map(|r| r.wave32)).map_err(|e| e.0)
                    } else {
                        translate(st, &ins, &[]).map_err(|e| e.0)
                    }
                });
                match r {
                    Ok(t) => done.push((kind.clone(), t)),
                    Err(e) => {
                        fail = Some(format!("{kind}: {}", e.split_once(": ").filter(|(a, _)| a.starts_with('+')).map(|(_, b)| b.to_string()).unwrap_or(e.clone())));
                        break;
                    }
                }
            }
            if let Some(e) = fail {
                bad += 1;
                let key = e.split_once(": ").map(|(a, b)| if a.starts_with('+') { b.to_string() } else { e.clone() }).unwrap_or(e.clone());
                *why.entry(key).or_default() += 1;
                continue;
            }
            ok += 1;
            if compile {
                let count = done.iter().flat_map(|(_, t)| t.attributes.iter().map(|a| a + 1)).max().unwrap_or(0);
                for (kind, t) in &done {
                    let file = std::env::temp_dir().join(format!("bb_dxil_{n}.{kind}.hlsl"));
                    std::fs::write(&file, t.hlsl(count)).unwrap();
                    let out = std::process::Command::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe").args(["-nologo", "-T", match kind.as_str() { "vs" => "vs_6_6", "cs" => "cs_6_6", _ => "ps_6_6" }, "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
                    if out.status.success() {
                        let _ = std::fs::remove_file(&file);
                    } else {
                        compile_fail += 1;
                        println!("COMPILE FAIL {n} {kind}: {}", String::from_utf8_lossy(&out.stderr).lines().find(|l| l.contains("error")).unwrap_or(""));
                    }
                    let _ = std::fs::remove_file(file.with_extension("dxil"));
                }
            }
        }
        println!("DXIL shaders (vs/ps/cs containers): {} ({ok} translate, {bad} stopped, {compile_fail} stages failed to compile)", by_id.len());
        let mut v: Vec<_> = why.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        for (k, c) in v.iter().take(25) {
            println!("{c:6}  {k}");
        }
    }

    #[test]
    #[ignore]
    fn corpus() {
        use super::translate::{Stage, translate, translate_compute, user_layout};
        use std::collections::BTreeMap;
        let Some(dir) = std::env::var_os("BLACKBEBE_CORPUS") else { return };
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        files.sort();
        let mut by_id: BTreeMap<String, (bool, Vec<(String, Vec<u8>)>)> = BTreeMap::new();
        for f in &files {
            let Some((id, kind)) = f.trim_end_matches(".bin").split_once('_') else { continue };
            let bytes = std::fs::read(std::path::Path::new(&dir).join(f)).unwrap();
            let e = by_id.entry(id.to_string()).or_insert((false, Vec::new()));
            match kind {
                "sc_packet" => {
                    e.0 = true;
                    e.1.push(("packet".into(), bytes));
                }
                "sg_packet" => e.1.push(("packet".into(), bytes)),
                _ => e.1.push((kind.to_string(), bytes)),
            }
        }
        let pipes: Vec<(String, bool, Vec<(String, Vec<u8>)>)> = by_id.into_iter().filter(|p| p.1.1.iter().any(|(k, _)| k == "packet")).map(|(id, (c, v))| (id, c, v)).collect();
        let mut why: BTreeMap<String, (u32, String)> = BTreeMap::new();
        let (mut ok, mut bad, mut dxil) = (0u32, 0u32, 0u32);
        let (mut compiled, mut compile_fail) = (0u32, 0u32);
        let (mut mesh_total, mut mesh_ok) = (0u32, 0u32);
        let fails = std::env::var_os("BLACKBEBE_CORPUS_FAILS").and_then(|p| std::fs::File::create(p).ok()).map(std::sync::Mutex::new);
        let compile_ids: std::collections::BTreeSet<String> = std::env::var("BLACKBEBE_CORPUS_COMPILE_IDS").ok().and_then(|f| std::fs::read_to_string(f).ok()).map(|l| l.lines().map(|x| x.trim().to_string()).collect()).unwrap_or_default();
        let output_dir = std::env::var_os("BLACKBEBE_CORPUS_OUTPUT").map(std::path::PathBuf::from);
        if let Some(dir) = &output_dir {
            std::fs::create_dir_all(dir).unwrap();
        }
        let (shard, shards) = std::env::var("BLACKBEBE_CORPUS_SHARD").ok().and_then(|v| v.split_once('/').and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))).unwrap_or((0, 1));
        let only: Option<std::collections::BTreeSet<String>> = std::env::var("BLACKBEBE_CORPUS_ONLY").ok().and_then(|f| std::fs::read_to_string(f).ok()).map(|l| l.lines().map(|x| x.trim().to_string()).collect());
        for (n, compute, pieces) in pipes.iter().enumerate().filter(|(i, _)| i % shards == shard).map(|(_, p)| p).filter(|p| only.as_ref().is_none_or(|o| o.contains(&p.0))) {
            let get = |k: &str| pieces.iter().find(|(n, _)| n == k).map(|(_, b)| b.clone());
            let mut fail: Option<String> = None;
            let mut fail_st = "";
            let mut has_dxil = false;
            let mut done: Vec<super::translate::Translation> = Vec::new();
            let mesh = !*compute && get("vs_isa").is_none() && get("gs_isa").is_some();
            let stages: Vec<&str> = if *compute { vec!["cs"] } else if mesh { vec!["gs", "ps"] } else { vec!["vs", "ps"] };
            if mesh {
                mesh_total += 1;
            }
            if !*compute && !mesh && get("vs_isa").is_none() {
                fail = Some("a pipeline with no vertex stage".to_string());
            }
            for st in stages {
                let Some(mut code) = get(&format!("{st}_isa")) else { continue };
                if code.starts_with(b"DXBC") {
                    has_dxil = true;
                    match super::xbox::isa(&code) {
                        Ok((c, _)) if !*compute => code = c,
                        _ => continue,
                    }
                }
                let r = super::decode::decode(&code).map_err(|e| format!("decode: {}", e.what)).and_then(|ins| super::translate::with_code(&code, || {
                    if *compute {
                        let w: Vec<u32> = get("packet").unwrap().chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                        super::translate::translate_compute_wave(&ins, w[6], [w[3] & 0xFFFF, w[3] >> 16, w[4] & 0xFFFF], w[4] & 0x10_0000 != 0, false).map_err(|e| e.0)
                    } else if st == "gs" {
                        let w: Vec<u32> = get("packet").unwrap().chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                        let info = super::translate::MeshInfo::from_packet(&w)?;
                        let meta = get("gs_isameta").unwrap_or_default();
                        super::translate::translate_mesh(&ins, &user_layout(&meta), &info).map_err(|e| e.0)
                    } else {
                        let meta = get(&format!("{st}_isameta")).unwrap_or_default();
                        let stage = if st == "vs" { Stage::Vertex } else { Stage::Pixel };
                        let pw: Vec<u32> = get("packet").unwrap_or_default().chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
                        super::translate::translate_exports_wave(stage, &ins, &user_layout(&meta), super::translate::packet_exports(&pw), super::translate::packet_ps_wave32(&pw)).map_err(|e| e.0)
                    }
                }));
                match r {
                    Ok(t) => done.push(t),
                    Err(e) => {
                        fail = Some(e);
                        fail_st = st;
                        break;
                    }
                }
            }
            let matched = std::env::var("BLACKBEBE_CORPUS_COMPILE_MATCH").ok().is_some_and(|m| fail.is_none() && done.iter().any(|t| {
                let h = t.hlsl(0);
                m.split(',').any(|s| !s.is_empty() && h.contains(s))
            }));
            let matched = matched || (fail.is_none() && compile_ids.contains(n));
            if let (None, Ok(g)) = (&fail, std::env::var("BLACKBEBE_CORPUS_GREP")) {
                for t in &done {
                    let h = t.hlsl(0);
                    for s in g.split(',').filter(|s| !s.is_empty() && h.contains(*s)) {
                        println!("GREP {n} {:?} {s}", t.stage);
                    }
                }
            }
            if fail.is_none() && std::env::var_os("BLACKBEBE_CORPUS_HASH").is_some() {
                for t in &done {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    t.hlsl(0).hash(&mut h);
                    println!("HASH {n} {:?} {:016x}", t.stage, h.finish());
                }
            }
            if fail.is_none() && std::env::var_os("BLACKBEBE_CORPUS_WORDS").is_some() {
                for t in &done {
                    for (k, r) in &t.word_reads {
                        println!("WORDS {n} {:?} {:?} {:x?} {:x?}", t.stage, t.resources[*k], r.bits, r.zero);
                    }
                    for r in t.resources.iter().filter(|r| matches!(r, super::translate::Resource::TableRwTyped { stores, .. } if *stores != 0)) {
                        println!("STORES {n} {:?} {r:?}", t.stage);
                    }
                }
            }
            if std::env::var_os("BLACKBEBE_CORPUS_RESOURCES").is_some() {
                match &fail {
                    None => {
                        for t in &done {
                            for (k, r) in t.resources.iter().enumerate() {
                                println!("RES {n} {:?} r{k} {r:?}", t.stage);
                            }
                        }
                    }
                    Some(e) => println!("RESFAIL {n} {fail_st} {e}"),
                }
            }
            if let (None, false, Some(every)) = (&fail, has_dxil,std::env::var("BLACKBEBE_CORPUS_COMPILE").ok().and_then(|v| v.parse::<u32>().ok())) {
                if (ok % every.max(1) == 0 || matched) && !done.is_empty() {
                    let count = done.iter().flat_map(|t| t.attributes.iter().map(|a| a + 1)).max().unwrap_or(0);
                    let halves: Vec<u32> = done.iter().filter(|t| t.stage == super::translate::Stage::Pixel).flat_map(|t| t.halves()).collect();
                    let tmp = output_dir.as_ref().map(|dir| dir.join(n)).unwrap_or_else(|| std::env::temp_dir().join(format!("bb_corpus_{n}")));
                    let pair = if !mesh {
                        None
                    } else if done.len() > 1 {
                        Some(done[0].hlsl_mesh(&done[1]))
                    } else {
                        Some(done[0].hlsl_mesh_depth().map(|m| (m, String::new())))
                    };
                    if let Some(Err(e)) = &pair {
                        println!("COMPILE FAIL pipeline {n} ms: {e}");
                        compile_fail += 1;
                    }
                    for (k, t) in done.iter().enumerate() {
                        let (profile, name) = match t.stage { super::translate::Stage::Vertex => ("vs_6_6", "vs"), super::translate::Stage::Pixel => ("ps_6_6", "ps"), super::translate::Stage::Compute => ("cs_6_6", "cs"), super::translate::Stage::Mesh => ("ms_6_6", "ms") };
                        let file = tmp.with_extension(format!("{name}.hlsl"));
                        let text = match &pair {
                            Some(Ok((ms, ps))) => if k == 0 { ms.clone() } else { ps.clone() },
                            Some(Err(_)) => continue,
                            None => t.hlsl_with(count, &halves),
                        };
                        std::fs::write(&file, text).unwrap();
                        let out = std::process::Command::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe").args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
                        if !out.status.success() {
                            let msg = String::from_utf8_lossy(&out.stderr).lines().find(|l| l.contains("error")).unwrap_or("").to_string();
                            println!("COMPILE FAIL pipeline {n} {name}: {}  ({})", msg.chars().take(220).collect::<String>(), file.display());
                            compile_fail += 1;
                        } else if output_dir.is_none() {
                            let _ = std::fs::remove_file(&file);
                        }
                        if output_dir.is_none() {
                            let _ = std::fs::remove_file(file.with_extension("dxil"));
                        }
                    }
                    compiled += 1;
                }
            }
            match (fail, has_dxil) {
                (Some(e), _) => {
                    bad += 1;
                    if let Some(f) = &fails {
                        use std::io::Write;
                        let _ = writeln!(f.lock().unwrap(), "{n}\t{fail_st}\t{e}");
                    }
                    let key = e.split_once(": ").map(|(a, b)| if a.starts_with('+') { b.to_string() } else { e.clone() }).unwrap_or(e.clone());
                    let key: String = key.split(|c: char| c == '(' ).next().unwrap_or("").trim().chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
                    let entry = why.entry(key).or_insert((0, String::new()));
                    entry.0 += 1;
                    if entry.1.is_empty() {
                        entry.1 = format!("pipeline {n}: {e}");
                    }
                }
                (None, true) => dxil += 1,
                (None, false) => {
                    ok += 1;
                    if mesh {
                        mesh_ok += 1;
                    }
                }
            }
        }
        let mut v: Vec<_> = why.into_iter().collect();
        v.sort_by(|a, b| b.1.0.cmp(&a.1.0));
        println!("corpus: {} pipelines: {ok} translate, {bad} stopped, {dxil} DXIL; compiled {compiled} of them, {compile_fail} stages failed", pipes.len());
        println!("mesh (NGG, gs-stage) pipelines: {mesh_ok} of {mesh_total} translate");
        for (k, (c, first)) in v.iter().take(60) {
            println!("{c:6}  {k}
        e.g. {}", first.chars().take(200).collect::<String>());
        }
    }

    #[test]
    fn typed_stores_limited_to_16_bits() {
        use super::translate::{Resource, translate_compute_wave, typed_store_ok};
        let sample: [u32; 18] = [
            0xBE820305,
            0xBE850380,
            0xD7460004, 0x04010C02,
            0xF4080102, 0xFA0000A0,
            0x7E040287,
            0x7E060289,
            0x360008FF, 0x0000FFFF,
            0xD5480001, 0x02410704,
            0xBF8CC07F,
            0xE01C2000, 0x80010004,
            0xBF810000,
            0xBF9F0000, 0xBF9F0000,
        ];
        let stores = |w: &[u32]| -> u16 {
            let b: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
            let ins = super::decode::decode(&b).unwrap();
            let t = translate_compute_wave(&ins, 138, [64, 1, 1], false, true).unwrap_or_else(|e| panic!("{}", e.0));
            t.resources.iter().find_map(|r| if let Resource::TableRwTyped { stores, .. } = r { Some(*stores) } else { None }).expect("a typed store")
        };
        let s = stores(&sample);
        assert_eq!(s, 0x208, "XYZW, every component limited to 16 bits");
        assert_eq!(typed_store_ok(62, s) && typed_store_ok(30, s), super::translate::narrow_stores_saturate());
        assert!(typed_store_ok(12, s) && typed_store_ok(57, s) && typed_store_ok(42, s));
        let mut plain: Vec<u32> = sample[..8].to_vec();
        plain.push(0x7E000304);
        plain.extend_from_slice(&sample[10..]);
        let s = stores(&plain);
        assert_eq!(s, 0x308);
        assert!(typed_store_ok(42, s));
        assert_eq!(typed_store_ok(12, s) && typed_store_ok(57, s), super::translate::narrow_stores_saturate());
    }

    #[test]
    fn stop_after_the_code_is_the_one_reported() {
        let sample: [u32; 37] = [
            0xD580F041, 0x03FEAB2E, 0x883AE717, 0xD580E1B4, 0x03FFA17A, 0xE3F320A5,
            0xBFA00003,
            0xBE880305,
            0xBE850380,
            0xD7460000, 0x04010C06,
            0xF4080002, 0xFA000000,
            0xBE890380,
            0xBE84047E,
            0xBF8CC07F,
            0xE030203C, 0x80000500,
            0xE0382000, 0x80000100,
            0xBF8C3F71,
            0x360A0AFF, 0x00FFFFFF,
            0x340A0A85,
            0x7E000505,
            0x7DA40A00,
            0xF4080004, 0x00000000,
            0xBF8C0070, 0xBF800000, 0xBF800000, 0xBF800000,
            0xE01C2000, 0x80000100,
            0xBE843A04,
            0xBF89FFF4,
            0xBF810000,
        ];
        let b: Vec<u8> = sample.iter().flat_map(|x| x.to_le_bytes()).collect();
        let ins = super::decode::decode(&b).unwrap();
        let rsrc2 = 6 << 1 | 1 << 7;
        let e = super::translate::translate_compute_wave(&ins, rsrc2, [64, 1, 1], false, false).map(|_| ()).unwrap_err().0;
        assert_eq!(e, "+0x94 after the last instruction: a descriptor at a run-time address used as a typed buffer written is not written yet");
    }

    #[test]
    #[ignore]
    fn corpus_h30() {
        use super::translate::h30;
        use std::collections::BTreeMap;
        let Some(dir) = std::env::var_os("BLACKBEBE_CORPUS") else { return };
        let dir = std::path::PathBuf::from(dir);
        let mut names: Vec<String> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with("_ps_isa.bin")).collect();
        names.sort();
        let words = |b: Vec<u8>| -> Vec<u32> { b.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect() };
        let (mut values, mut answers, mut fixed, mut face) = (BTreeMap::<u32, u32>::new(), BTreeMap::<String, (u32, String)>::new(), BTreeMap::<String, u32>::new(), BTreeMap::<String, u32>::new());
        let mut bits = [[0u32; 4]; 16];
        let (mut total, mut no_packet, mut beyond) = (0, 0, 0);
        for n in &names {
            let id = &n[..6];
            let Ok(code) = std::fs::read(dir.join(n)) else { continue };
            let Ok(ins) = super::decode::decode(&code) else { continue };
            total += 1;
            let packet = words(std::fs::read(dir.join(format!("{id}_sg_packet.bin"))).unwrap_or_default());
            let Some(ena) = super::translate::packet_exports(&packet).and_then(|e| e.ps_input_ena) else { no_packet += 1; continue };
            *values.entry(ena).or_default() += 1;
            let Ok(lay) = h30::layout(ena) else { continue };
            let reads = h30::entry_reads(&ins);
            let top: u32 = lay.iter().map(|(_, b, c)| b + c).max().unwrap_or(0);
            if reads.iter().any(|r| r.sure && r.exact && r.vgpr >= top) {
                beyond += 1;
                println!("beyond the layout: {id} ena {ena:#x} {:?}", reads.iter().find(|r| r.sure && r.exact && r.vgpr >= top));
            }
            for (bit, base, count) in &lay {
                let mine: Vec<&h30::Read> = reads.iter().filter(|r| r.vgpr >= *base && r.vgpr < base + count).collect();
                let b = &mut bits[*bit as usize];
                b[0] += 1;
                b[1] += mine.iter().any(|r| !r.bary && r.linear && r.exact) as u32;
                b[2] += mine.iter().any(|r| !r.bary && r.sure && r.exact) as u32;
                b[3] += mine.iter().any(|r| r.bary) as u32;
                for r in mine.iter().filter(|r| !r.bary && r.linear && r.exact) {
                    if *bit == 15 {
                        let i = ins.iter().find(|i| i.at == r.at).unwrap();
                        let how = if i.bits(8, 0) == 249 && i.words.len() > 1 { format!("{} SDWA src0_sel {} src1_sel {}", r.name, i.bits(50, 48), i.bits(58, 56)) } else { r.name.to_string() };
                        *fixed.entry(how).or_default() += 1;
                    }
                    if *bit == 12 {
                        *face.entry(format!("{}{}", r.name, if r.zero_test { " with 0" } else { "" })).or_default() += 1;
                    }
                }
            }
            let a = match h30::entry(&ins, ena) {
                Ok(e) => format!("ok, loads {:?}", e.loads.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>()),
                Err(e) => {
                    let mut t = String::new();
                    let mut skip = false;
                    for w in e.0.split(' ') {
                        if skip { skip = false; continue; }
                        if w.starts_with("+0x") || (w.starts_with('v') && w[1..].chars().all(|c| c.is_ascii_digit()) && w.len() > 1) { t.push_str("_ "); continue; }
                        if w == "SPI_PS_INPUT_ENA" { skip = true; }
                        t.push_str(w);
                        t.push(' ');
                    }
                    t
                }
            };
            let e = answers.entry(a).or_insert((0, id.to_string()));
            e.0 += 1;
        }
        println!("pixel shaders {total}, without a measured packet {no_packet}, reading past the layout {beyond}");
        for (v, c) in &values { println!("  ena {v:#06x}: {c}"); }
        println!("bit: enabled / read directly before any write in code order / of those in the straight entry code / read by V_INTERP");
        for (k, b) in bits.iter().enumerate() { if b[0] > 0 { println!("  {:2} {:22} {:6} {:6} {:6} {:6}", k, h30::BITS[k], b[0], b[1], b[2], b[3]); } }
        println!("packed position reads:"); for (k, c) in &fixed { println!("  {c:6} {k}"); }
        println!("front face reads:"); for (k, c) in &face { println!("  {c:6} {k}"); }
        println!("answers:"); for (k, (c, id)) in &answers { println!("  {c:6} (e.g. {id}) {k}"); }
    }

    #[test]
    #[ignore]
    fn corpus_one() {
        use super::translate::{Stage, user_layout};
        let (Some(dir), Ok(list)) = (std::env::var_os("BLACKBEBE_CORPUS"), std::env::var("BLACKBEBE_ONE")) else { return };
        let dir = std::path::PathBuf::from(dir);
        let quiet = std::env::var_os("BLACKBEBE_ONE_QUIET").is_some();
        for n in list.split(',') {
            let get = |k: &str| std::fs::read(dir.join(format!("{n}_{k}.bin"))).ok();
            let words = |b: Vec<u8>| -> Vec<u32> { b.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect() };
            if let Some(b) = get("cs").filter(|b| b.starts_with(b"DXBC")) {
                let r = super::xbox::isa(&b).and_then(|(c, _)| super::decode::decode(&c).map_err(|e| format!("decode: {}", e.what))).and_then(|ins| {
                    if std::env::var_os("BLACKBEBE_ONE_DIS").is_some() {
                        for i in &ins {
                            println!("{:5x}: {} {:x?}", i.at, i.name, i.words);
                        }
                    }
                    let (rsrc2, nt, w32) = super::xbox::compute_info(&b)?;
                    super::translate::translate_compute_wave(&ins, rsrc2, nt, w32, true).map_err(|e| e.0)
                });
                match r {
                    Ok(_) if quiet => println!("==== {n} dxil cs ok"),
                    Ok(t) => println!("==== {n} dxil cs\n{}", t.hlsl(0)),
                    Err(e) => println!("==== {n} dxil cs: {e}"),
                }
                continue;
            }
            let compute = get("sc_packet").is_some();
            let packet = words(get("sc_packet").or_else(|| get("sg_packet")).unwrap_or_default());
            let mesh = !compute && get("vs_isa").is_none() && get("gs_isa").is_some();
            let stages: Vec<&str> = if compute { vec!["cs"] } else if mesh { vec!["gs", "ps"] } else { vec!["vs", "ps"] };
            for st in stages {
                let Some(code) = get(&format!("{st}_isa")) else { continue };
                let r = super::decode::decode(&code).map_err(|e| format!("decode: {}", e.what)).and_then(|ins| super::translate::with_code(&code, || {
                    if compute {
                        super::translate::translate_compute_wave(&ins, packet[6], [packet[3] & 0xFFFF, packet[3] >> 16, packet[4] & 0xFFFF], packet[4] & 0x10_0000 != 0, false).map_err(|e| e.0)
                    } else if st == "gs" {
                        let info = super::translate::MeshInfo::from_packet(&packet)?;
                        super::translate::translate_mesh(&ins, &user_layout(&get("gs_isameta").unwrap_or_default()), &info).map_err(|e| e.0)
                    } else {
                        let stage = if st == "vs" { Stage::Vertex } else { Stage::Pixel };
                        super::translate::translate_exports_wave(stage, &ins, &user_layout(&get(&format!("{st}_isameta")).unwrap_or_default()), super::translate::packet_exports(&packet), super::translate::packet_ps_wave32(&packet)).map_err(|e| e.0)
                    }
                }));
                match r {
                    Ok(_) if quiet => println!("==== {n} {st} ok"),
                    Ok(t) => println!("==== {n} {st}\n{}", t.hlsl(0)),
                    Err(e) => println!("==== {n} {st}: {e}"),
                }
            }
        }
    }

    #[test]
    #[ignore]
    fn decode_file() {
        let Some(f) = std::env::var_os("BLACKBEBE_DECODE_FILE") else { return };
        let code = std::fs::read(f).unwrap();
        let w: Vec<u32> = code.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        match super::decode::decode(&code) {
            Ok(ins) => {
                for i in &ins {
                    println!("{:5x}: {} {:x?}", i.at, i.name, i.words);
                }
            }
            Err(e) => println!("error at +{:#x} (word {:#x}): {}", e.at, w.get(e.at / 4).copied().unwrap_or(0), e.what),
        }
    }

    #[test]
    #[ignore]
    fn corpus_mesh() {
        use super::translate::{MeshInfo, Stage, translate_mesh, user_layout};
        use std::{collections::BTreeMap, io::Write};
        let Some(dir) = std::env::var_os("BLACKBEBE_CORPUS") else { return };
        let dir = std::path::PathBuf::from(dir);
        let mut ids: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap()).filter_map(|e| {
            let file = e.file_name();
            let id = file.to_str()?.strip_suffix("_gs_isa.bin")?;
            (!dir.join(format!("{id}_vs_isa.bin")).exists() && dir.join(format!("{id}_sg_packet.bin")).is_file()).then(|| id.to_string())
        }).collect();
        ids.sort();
        if let Ok(expected) = std::env::var("BLACKBEBE_MESH_EXPECT") {
            assert_eq!(ids.len(), expected.parse::<usize>().expect("positive mesh corpus count"));
        }
        if let Ok(only) = std::env::var("BLACKBEBE_MESH_ONLY") {
            ids.retain(|n| *n == only);
        }
        let every = std::env::var("BLACKBEBE_CORPUS_COMPILE").ok().and_then(|v| v.parse::<usize>().ok());
        let dxc = std::env::var_os("BLACKBEBE_DXC_EXE").unwrap_or_else(|| "C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe".into());
        if every.is_some() {
            assert!(std::path::Path::new(&dxc).is_file(), "DXC not found; set BLACKBEBE_DXC_EXE to its path");
        }
        let mut report = std::env::var_os("BLACKBEBE_MESH_REPORT").map(|p| std::io::BufWriter::new(std::fs::File::create(p).unwrap()));
        let mut case = |id: &str, status: &str, detail: &str| {
            if let Some(report) = &mut report {
                writeln!(report, "{id}\t{status}\t{}", detail.replace(['\t', '\r', '\n'], " ")).unwrap();
            }
        };
        let (mut ok, mut linked, mut compiled, mut failed) = (0usize, 0usize, 0usize, 0usize);
        let mut why: BTreeMap<String, (u32, String)> = BTreeMap::new();
        for n in &ids {
            let read = |k: &str| std::fs::read(dir.join(format!("{n}_{k}.bin"))).unwrap_or_default();
            let words: Vec<u32> = read("sg_packet").chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            let r = (|| -> Result<_, String> {
                let info = MeshInfo::from_packet(&words)?;
                let ms_code = read("gs_isa");
                let ms = super::decode::decode(&ms_code).map_err(|e| format!("decode: {}", e.what))?;
                let ms = super::translate::with_code(&ms_code, || translate_mesh(&ms, &user_layout(&read("gs_isameta")), &info)).map_err(|e| format!("ms: {}", e.0))?;
                let ps_code = read("ps_isa");
                if ps_code.is_empty() {
                    return Ok((ms, None));
                }
                let ps = super::decode::decode(&ps_code).map_err(|e| format!("ps decode: {}", e.what))?;
                let ps = super::translate::with_code(&ps_code, || super::translate::translate_exports_wave(Stage::Pixel, &ps, &user_layout(&read("ps_isameta")), super::translate::packet_exports(&words), super::translate::packet_ps_wave32(&words))).map_err(|e| format!("ps: {}", e.0))?;
                Ok((ms, Some(ps)))
            })();
            match r {
                Ok((ms, ps)) => {
                    ok += 1;
                    let pair = match &ps {
                        Some(ps) => ms.hlsl_mesh(ps),
                        None => ms.hlsl_mesh_depth().map(|m| (m, String::new())),
                    };
                    let (m, p) = match pair {
                        Ok(pair) => pair,
                        Err(e) => {
                            failed += 1;
                            case(n, "link_failed", &e);
                            println!("LINK FAIL {n}: {e}");
                            continue;
                        }
                    };
                    linked += 1;
                    if !every.is_some_and(|e| ok % e.max(1) == 0) {
                        case(n, "linked", "");
                        continue;
                    }
                    let mut errors = Vec::new();
                    for (text, profile, name) in [(m, "ms_6_6", "ms"), (p, "ps_6_6", "ps")] {
                        if text.is_empty() {
                            continue;
                        }
                        let file = std::env::temp_dir().join(format!("bb_mesh_{}_{n}.{name}.hlsl", std::process::id()));
                        let output = file.with_extension("dxil");
                        std::fs::write(&file, text).unwrap();
                        let out = std::process::Command::new(&dxc).args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(&output).output().unwrap();
                        if !out.status.success() || !output.is_file() {
                            let s = String::from_utf8_lossy(&out.stderr);
                            let msg = s.lines().find(|l| l.contains("error")).unwrap_or(s.trim());
                            let detail = format!("{name}: {} ({})", msg.chars().take(240).collect::<String>(), out.status);
                            println!("COMPILE FAIL {n} {detail} ({})", file.display());
                            errors.push(detail);
                        } else if std::env::var_os("BLACKBEBE_MESH_KEEP").is_none() {
                            let _ = std::fs::remove_file(&file);
                        }
                        let _ = std::fs::remove_file(output);
                    }
                    if errors.is_empty() {
                        compiled += 1;
                        case(n, "compiled", "");
                    } else {
                        failed += 1;
                        case(n, "compile_failed", &errors.join("; "));
                    }
                }
                Err(e) => {
                    case(n, "translation_failed", &e);
                    let key = e.split_once(": +").map(|(a, b)| format!("{a}: {}", b.split_once(": ").map(|x| x.1).unwrap_or(b))).unwrap_or(e.clone());
                    let key: String = key.split('(').next().unwrap_or("").trim().chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect();
                    let entry = why.entry(key).or_insert((0, String::new()));
                    entry.0 += 1;
                    if entry.1.is_empty() {
                        entry.1 = format!("{n}: {e}");
                    }
                }
            }
        }
        if let Some(report) = &mut report {
            report.flush().unwrap();
        }
        println!("mesh pipelines: {} ({ok} translated; {linked} linked; {compiled} compiled; {failed} link or compile failures)", ids.len());
        let mut v: Vec<_> = why.into_iter().collect();
        v.sort_by(|a, b| b.1.0.cmp(&a.1.0));
        for (k, (c, first)) in v.iter().take(30) {
            println!("{c:6}  {k}\n        e.g. {}", first.chars().take(220).collect::<String>());
        }
    }

    #[test]
    fn first_screen_compute_translates_and_compiles() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/used");
        let Ok(code) = std::fs::read(dir.join("p003_cs.isa")) else { return };
        let ins = super::decode::decode(&code).unwrap();
        let t = super::translate::translate_compute(&ins, 0xb8c, [8, 8, 1]).unwrap_or_else(|e| panic!("p003: {}", e.0));
        let file = dir.join("p003_cs.hlsl");
        std::fs::write(&file, t.hlsl(0)).unwrap();
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if dxc.exists() {
            let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
            assert!(out.status.success(), "p003: {}", String::from_utf8_lossy(&out.stderr));
        }
        assert_eq!(t.resources.len(), 4, "{:?}", t.resources);
    }

    #[test]
    fn first_screen_pipelines_translate_and_compile() {
        use super::translate::{Stage, translate, user_layout};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/used");
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        for p in ["p000", "p001", "p002", "p004", "p005"] {
            let mut stages = Vec::new();
            for (st, name) in [(Stage::Vertex, "vs"), (Stage::Pixel, "ps")] {
                let (code, meta) = match std::fs::read(dir.join(format!("{p}_{name}.dxbc"))) {
                    Ok(container) => (super::xbox::isa(&container).unwrap().0, Vec::new()),
                    Err(_) => {
                        let Ok(code) = std::fs::read(dir.join(format!("{p}_{name}.isa"))) else { return };
                        (code, std::fs::read(dir.join(format!("{p}_{name}_meta.bin"))).unwrap())
                    }
                };
                let ins = super::decode::decode(&code).unwrap();
                let t = translate(st, &ins, &user_layout(&meta)).unwrap_or_else(|e| panic!("{p} {name}: {}", e.0));
                stages.push((name, t));
            }
            let count = stages.iter().flat_map(|(_, t)| t.attributes.iter().map(|a| a + 1)).max().unwrap_or(0);
            for (name, t) in &stages {
                let file = dir.join(format!("{p}_{name}.hlsl"));
                std::fs::write(&file, t.hlsl(count)).unwrap();
                if dxc.exists() {
                    let profile = if *name == "vs" { "vs_6_6" } else { "ps_6_6" };
                    let out = std::process::Command::new(dxc).args(["-nologo", "-T", profile, "-E", "main"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
                    assert!(out.status.success(), "{p} {name}: {}", String::from_utf8_lossy(&out.stderr));
                }
            }
        }
    }

    #[test]
    fn dumped_shaders_decode_as_the_reference_reader_does() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/used");
        let Ok(entries) = std::fs::read_dir(&dir) else { return };
        let mut checked = 0;
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("isa") {
                continue;
            }
            let code = std::fs::read(&p).unwrap();
            let ins = super::decode::decode(&code).unwrap_or_else(|e| panic!("{}: {e:?}", p.display()));
            assert_eq!(ins.last().unwrap().name, "S_ENDPGM");
            let txt = std::fs::read_to_string(p.with_extension("txt")).unwrap();
            let names: Vec<String> = txt
                .lines()
                .filter(|l| l.len() > 34 && l.as_bytes()[5] == b':')
                .map(|l| l[34..].split_whitespace().next().unwrap_or("").to_uppercase())
                .collect();
            let ours: Vec<String> = ins.iter().map(|i| if i.name == "EXP" { "EXP".into() } else { i.name.to_string() }).collect();
            assert_eq!(ours, names, "{}", p.display());
            checked += 1;
        }
        assert!(checked > 0);
    }
}
