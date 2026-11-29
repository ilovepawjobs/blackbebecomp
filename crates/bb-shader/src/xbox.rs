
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
