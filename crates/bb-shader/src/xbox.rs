
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

pub fn part<'a>(container: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    if !container.starts_with(b"DXBC") {
        return None;
    }
    let n = u32_at(container, 28)? as usize;
    for k in 0..n.min(64) {
        let o = u32_at(container, 32 + 4 * k)? as usize;
        if container.get(o..o + 4)? == name {
            let size = u32_at(container, o + 4)? as usize;
            return container.get(o + 8..o + 8 + size);
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcoCompute<'a> {
    pub packet: &'a [u8],
    pub pso_metadata: Option<&'a [u8]>,
    pub isa: &'a [u8],
    pub shader_metadata: Option<&'a [u8]>,
}

fn aco_dxbc_part(container: &[u8]) -> Result<&[u8], &'static str> {
    let count = u32_at(container, 28).ok_or("short ACCC DXBC header")? as usize;
    if count > 64 || u32_at(container, 24).map(|total| total as usize) != Some(container.len()) {
        return Err("invalid ACCC DXBC size or part count");
    }
    let table_end = 32 + 4 * count;
    if table_end > container.len() {
        return Err("short ACCC DXBC part table");
    }
    let mut accc = None;
    let mut bounds = [(0usize, 0usize); 64];
    for n in 0..count {
        let start = u32_at(container, 32 + 4 * n).unwrap() as usize;
        let head = start.checked_add(8).filter(|end| *end <= container.len()).ok_or("ACCC DXBC part header past the container")?;
        if start < table_end || start % 4 != 0 {
            return Err("misplaced ACCC DXBC part");
        }
        let size = u32_at(container, start + 4).unwrap() as usize;
        let end = head.checked_add(size).filter(|end| *end <= container.len()).ok_or("ACCC DXBC part past the container")?;
        if bounds[..n].iter().any(|&(a, b)| start < b && a < end) {
            return Err("overlapping ACCC DXBC parts");
        }
        bounds[n] = (start, end);
        if &container[start..start + 4] == b"ACCC" && accc.replace(&container[head..end]).is_some() {
            return Err("duplicate ACCC DXBC part");
        }
    }
    accc.ok_or("no ACCC DXBC part")
}

pub fn aco_compute(blob: &[u8]) -> Result<AcoCompute<'_>, &'static str> {
    let p = if blob.starts_with(b"DXBC") { aco_dxbc_part(blob)? } else { blob };
    if !p.starts_with(b"FSPX") || u32_at(p, 4) != Some(1) {
        return Err("not a supported ACO compute cook payload");
    }
    let count = u32_at(p, 8).ok_or("short ACO cook header")? as usize;
    if count > 64 || u32_at(p, 12).map(|total| total as usize) != Some(p.len()) {
        return Err("invalid ACO cook size or entry count");
    }
    let table_end = 16 + 16 * count;
    if table_end > p.len() {
        return Err("short ACO cook entry table");
    }
    let mut slots = [None; 4];
    let mut bounds = [(0usize, 0usize); 64];
    for n in 0..count {
        let e = 16 + 16 * n;
        let kind = u32_at(p, e).unwrap();
        let start = u32_at(p, e + 4).unwrap() as usize;
        let size = u32_at(p, e + 8).unwrap() as usize;
        if u32_at(p, e + 12) != Some(0) || start < table_end {
            return Err("misplaced or unsupported ACO cook entry");
        }
        let end = start.checked_add(size).filter(|end| *end <= p.len()).ok_or("ACO cook entry past the payload")?;
        if size != 0 && bounds[..n].iter().any(|&(a, b)| a < b && start < b && a < end) {
            return Err("overlapping ACO cook entries");
        }
        bounds[n] = (start, end);
        let slot = match kind {
            0 => 0,
            1 => 1,
            6 => 2,
            7 => 3,
            _ => continue,
        };
        if slots[slot].replace(&p[start..end]).is_some() {
            return Err("duplicate ACO cook entry");
        }
    }
    let [Some(packet), pso_metadata, Some(isa), shader_metadata] = slots else {
        return Err("ACO cook payload is missing the packet or compute ISA");
    };
    if packet.is_empty() || isa.is_empty() || packet.len() % 4 != 0 || isa.len() % 4 != 0 {
        return Err("invalid ACO cook packet or compute ISA size");
    }
    Ok(AcoCompute { packet, pso_metadata, isa, shader_metadata })
}

#[derive(Clone, Debug, PartialEq)]
pub struct SigElement {
    pub name: String,
    pub index: u32,
    pub system_value: u32,
    pub register: u32,
    pub mask: u8,
}

pub fn input_signature(container: &[u8]) -> Vec<SigElement> {
    let Some(p) = part(container, b"ISG1") else { return Vec::new() };
    let (Some(n), Some(first)) = (u32_at(p, 0), u32_at(p, 4)) else { return Vec::new() };
    (0..n.min(64) as usize)
        .filter_map(|k| {
            let e = first as usize + 32 * k;
            let name_at = u32_at(p, e + 4)? as usize;
            let name = p.get(name_at..)?.split(|b| *b == 0).next()?;
            Some(SigElement { name: String::from_utf8_lossy(name).into_owned(), index: u32_at(p, e + 8)?, system_value: u32_at(p, e + 12)?, register: u32_at(p, e + 20)?, mask: *p.get(e + 24)? })
        })
        .collect()
}

pub fn compute_info(container: &[u8]) -> Result<(u32, [u32; 3], bool), String> {
    let f = fssm(container)?;
    let w = |o: usize| u32_at(&f, o).ok_or("a short FSSM object");
    let wave = *f.get(0xd4).ok_or("a short FSSM object")?;
    if wave != 0 && wave != 32 {
        return Err(format!("FSSM wave size byte {wave} (32 or 0 measured)"));
    }
    Ok((w(0x138)?, [w(0x13c)?, w(0x140)?, w(0x144)?], wave == 32))
}

fn stage_record(f: &[u8]) -> Result<(usize, usize), String> {
    let live: Vec<(usize, u64)> = (0..12).filter_map(|j| u64_at(f, 0x18 + 8 * j).map(|v| (j, v))).filter(|(_, v)| *v != 0xDEAD_BEEF_DEAD_BEEF).collect();
    let [(slot, record)] = live[..] else { return Err(format!("{} FSSM stage slots present (1 measured)", live.len())) };
    Ok((slot, 0x10 + record as usize))
}

pub fn isa(container: &[u8]) -> Result<(Vec<u8>, usize), String> {
    let f = fssm(container)?;
    let (slot, r) = stage_record(&f)?;
    let (code_off, code_size) = (u64_at(&f, r).ok_or("a short stage record")?, u64_at(&f, r + 8).ok_or("a short stage record")?);
    let at = 0x10 + code_off as usize;
    let code = f.get(at..at + code_size as usize).ok_or("the stage's code runs past the FSSM object")?;
    Ok((code.to_vec(), slot))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRegisters {
    pub z_format: u32,
    pub db_shader_control: u32,
    pub cb_shader_mask: u32,
    pub wave32: bool,
    pub ps_input_addr: u32,
}

pub fn pixel_registers(container: &[u8]) -> Result<PixelRegisters, String> {
    let f = fssm(container)?;
    let (slot, r) = stage_record(&f)?;
    if slot != 5 {
        return Err(format!("the shader is in FSSM slot {slot}, not the pixel slot 5"));
    }
    if r != 0xc0 {
        return Err(format!("the pixel stage record is at FSSM+{r:#x} (0xc0 measured)"));
    }
    let code_at = 0x10 + u64_at(&f, r).ok_or("a short stage record")? as usize;
    if code_at < r + 0x194 {
        return Err(format!("the pixel stage's code starts at FSSM+{code_at:#x}, inside the measured register block"));
    }
    let w = |o: usize| u32_at(&f, r + o).ok_or("a short FSSM object");
    let wave = *f.get(r + 0x14).ok_or("a short FSSM object")?;
    if wave != 0 && wave != 32 {
        return Err(format!("FSSM wave size byte {wave} (32 or 0 measured)"));
    }
    Ok(PixelRegisters { z_format: w(0x180)?, db_shader_control: w(0x18c)?, cb_shader_mask: w(0x190)?, wave32: wave == 32, ps_input_addr: w(0x188)? })
}

fn fssm(container: &[u8]) -> Result<Vec<u8>, String> {
    let p = part(container, b"DXIL").ok_or("no DXIL part")?;
    if p.get(0x18..0x1c) != Some(b"XDAT") {
        return Err("the DXIL part has no XDAT table (not an Xbox container)".into());
    }
    let count = u32_at(p, 0x1c).ok_or("a short XDAT table")? as usize;
    let mut fssm: Option<Vec<u8>> = None;
    for k in 0..count.min(64) {
        let e = 0x24 + 12 * k;
        let (kind, off, size) = (u32_at(p, e), u32_at(p, e + 4), u32_at(p, e + 8));
        let (Some(kind), Some(off), Some(size)) = (kind, off, size) else { return Err("a short XDAT entry".into()) };
        let d = p.get(off as usize..(off + size) as usize).ok_or("an XDAT entry past the part's end")?;
        match kind {
            0x0d => {
                if d.get(0..4) != Some(b"XBCH") || u32_at(d, 4) != Some(3) {
                    return Err("an XDAT 0x0d entry that is not XBCH version 3".into());
                }
                let raw = u32_at(d, 16).ok_or("a short XBCH header")? as usize;
                let f = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&d[24..], raw.max(1) * 2).map_err(|e| format!("the XBCH stream does not inflate: {e:?}"))?;
                if f.len() != raw {
                    return Err(format!("the XBCH stream inflated to {} bytes, its header says {raw}", f.len()));
                }
                fssm = Some(f);
            }
            0x0c => fssm = Some(d.to_vec()),
            _ => {}
        }
    }
    let f = fssm.ok_or("no FSSM shader object in the container")?;
    if !f.starts_with(b"FSSM") {
        return Err("the shader object is not FSSM".into());
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    fn put(dst: &mut [u8], at: usize, word: u32) {
        dst[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }

    fn aco_payload() -> Vec<u8> {
        let mut p = vec![0; 320];
        p[..4].copy_from_slice(b"FSPX");
        put(&mut p, 4, 1);
        put(&mut p, 8, 4);
        put(&mut p, 12, 320);
        for (i, (kind, start, size)) in [(0, 80, 28), (1, 112, 20), (6, 256, 4), (7, 260, 60)].into_iter().enumerate() {
            put(&mut p, 16 + 16 * i, kind);
            put(&mut p, 20 + 16 * i, start);
            put(&mut p, 24 + 16 * i, size);
        }
        put(&mut p, 256, 0xbf81_0000);
        p
    }

    fn aco_container(payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0; 44];
        p[..4].copy_from_slice(b"DXBC");
        put(&mut p, 24, 44 + payload.len() as u32);
        put(&mut p, 28, 1);
        put(&mut p, 32, 36);
        p[36..40].copy_from_slice(b"ACCC");
        put(&mut p, 40, payload.len() as u32);
        p.extend_from_slice(payload);
        p
    }

    #[test]
    fn aco_compute_reads_the_same_spans_from_cooked_and_wrapped_payloads() {
        let payload = aco_payload();
        let container = aco_container(&payload);
        let direct = super::aco_compute(&payload).unwrap();
        let wrapped = super::aco_compute(&container).unwrap();
        assert_eq!(direct, wrapped);
        assert_eq!(direct.packet, &payload[80..108]);
        assert_eq!(direct.pso_metadata, Some(&payload[112..132]));
        assert_eq!(direct.isa, &payload[256..260]);
        assert_eq!(direct.shader_metadata, Some(&payload[260..320]));
        let decoded = crate::decode::decode(direct.isa).unwrap();
        assert_eq!(decoded[0].name, "S_ENDPGM");
    }

    #[test]
    fn aco_compute_refuses_overlaps_duplicates_offsets_and_partial_words() {
        for (at, word) in [(4, 2), (8, 65), (12, 321), (20, 76), (36, 104), (48, 0), (52, u32::MAX), (56, 3), (60, 1)] {
            let mut payload = aco_payload();
            put(&mut payload, at, word);
            assert!(super::aco_compute(&payload).is_err(), "{at:#x}: {word:#x}");
        }
        for (at, word) in [(24, 363), (28, 65), (32, u32::MAX), (40, u32::MAX)] {
            let mut container = aco_container(&aco_payload());
            put(&mut container, at, word);
            assert!(super::aco_compute(&container).is_err(), "{at:#x}: {word:#x}");
        }
        let mut container = aco_container(&aco_payload());
        container[36..40].copy_from_slice(b"DXIL");
        assert_eq!(super::aco_compute(&container), Err("no ACCC DXBC part"));
    }

    #[test]
    fn aco_compute_rejects_all_truncations_and_accepts_absent_metadata() {
        let mut payload = aco_payload();
        for n in 0..payload.len() {
            assert!(super::aco_compute(&payload[..n]).is_err(), "{n}");
        }
        put(&mut payload, 32, 99);
        put(&mut payload, 64, 100);
        let x = super::aco_compute(&payload).unwrap();
        assert_eq!(x.pso_metadata, None);
        assert_eq!(x.shader_metadata, None);
    }

    #[test]
    fn fetch_shader_vertex_shader_translates() {
        use crate::translate::{VertexInput, translate_with_inputs};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/corpus");
        let Ok(b) = std::fs::read(dir.join("010021_vs.bin")) else { return };
        let sig = super::input_signature(&b);
        let got: Vec<(&str, u32, u32, u8)> = sig.iter().map(|e| (e.name.as_str(), e.index, e.register, e.mask)).collect();
        assert_eq!(got, vec![("POSITION", 0, 0, 3), ("COLOR", 1, 1, 1)]);
        let (code, _) = super::isa(&b).unwrap();
        let ins = crate::decode::decode(&code).unwrap();
        let inputs = [VertexInput { vgpr: 4, mask: 3, format: 16, slot: 0, offset: 0, instance_step: None }, VertexInput { vgpr: 8, mask: 1, format: 30, slot: 0, offset: 8, instance_step: None }];
        let t = translate_with_inputs(&ins, &inputs).unwrap_or_else(|e| panic!("{}", e.0));
        let file = std::env::temp_dir().join("bb_fetch_vs.hlsl");
        std::fs::write(&file, t.hlsl(t.attributes.iter().map(|a| a + 1).max().unwrap_or(0))).unwrap();
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if dxc.exists() {
            let out = std::process::Command::new(dxc).args(["-nologo", "-T", "vs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
    }

    #[test]
    fn p000_code_matches_the_reference_dump() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/used");
        for (file, size, slot, first) in [("p000_vs.dxbc", 384, 4, 0xD580_267Fu32), ("p000_ps.dxbc", 256, 5, 0xD580_C63D)] {
            let Ok(b) = std::fs::read(dir.join(file)) else { return };
            let (code, s) = super::isa(&b).unwrap();
            assert_eq!((code.len(), s), (size, slot), "{file}");
            assert_eq!(u32::from_le_bytes(code[0..4].try_into().unwrap()), first, "{file}");
        }
    }


}
