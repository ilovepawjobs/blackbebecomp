
use super::{Cond, Stage, Tx};

fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H68_OFF").as_deref() == Ok("1"))
}

thread_local! {
    static OFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

impl Tx {
    pub(super) fn h68_leave(&mut self, leave: Option<String>, cond: &Option<Cond>, at: usize, latch: usize) -> Option<String> {
        let c = leave?;
        if off() || !self.wave32 || self.stage != Stage::Pixel || !matches!(cond, Some(Cond::Uniform(_))) || self.divergent_here() {
            return Some(c);
        }
        let m = match self.guards.last() {
            Some(m) => *m,
            None => match self.allow.iter().filter(|(t, _)| *t > latch).min_by_key(|(t, _)| *t) {
                Some((_, m)) => *m,
                None => return Some(c),
            },
        };
        if !self.body.contains(&format!("lm{m} = ")) {
            return Some(c);
        }
        let n = format!("{at:x}_{}", self.depth);
        self.line(format!("uint bb_h68r{n} = WaveActiveAnyTrue(bb_quad_any(lm{m}) && !IsHelperLane()) ? 1u : 0u;"));
        self.line(format!("uint bb_h68h{n} = IsHelperLane() ? 1u : 0u;"));
        self.line(format!("uint bb_h68_{n} = bb_h68h{n} == 0u ? bb_h68r{n} : QuadReadAcrossX(bb_h68h{n}) == 0u ? QuadReadAcrossX(bb_h68r{n}) : QuadReadAcrossY(bb_h68h{n}) == 0u ? QuadReadAcrossY(bb_h68r{n}) : QuadReadAcrossDiagonal(bb_h68r{n});"));
        Some(format!("({c}) || bb_h68_{n} == 0u"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::translate::{translate_exports_wave, Stage};

    pub(crate) fn ps(w: &[u32]) -> Result<String, String> {
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        translate_exports_wave(Stage::Pixel, &ins, &[(11, 0)], Some(crate::translate::Exports { vs_out_cntl: 0, z_format: 0, db_shader_control: 0x10, ps_input_ena: Some(0) }), Some(true)).map(|t| t.hlsl(2)).map_err(|e| e.0)
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h68_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "ps_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    pub(crate) fn cut_down() -> Vec<u32> {
        let mut w = vec![
            0xC8640700, 0xC8650701, 0x7E320F19,
            0x7E020280,
            0x8747FF0B, 0x0000FFFF,
            0x9048900B,
            0xD485004A, 0x00023280,
            0xBF094748,
            0x854980C1,
            0x87494A49,
            0xBE8C037E,
            0xBEC93C49,
        ];
        let body: Vec<u32> = vec![
            0xD761007F, 0x00010048,
            0xBF820001,
            0x80478147,
            0x4A020281,
            0xD760000D, 0x0001017F,
            0xBF000D47,
            0xBF84FFFA,
        ];
        w.push(0xBF880000 | body.len() as u32);
        w.extend(body);
        w.extend([
            0xBEFE030C,
            0x7E000319,
            0x7E040280, 0x7E060280,
            0xF800180F, 0x03020100,
            0xBF810000,
            0xBF800000,
        ]);
        w
    }

    pub(crate) fn undo(h: &str) -> String {
        let mut out = String::new();
        for l in h.split_inclusive('\n') {
            let t = l.trim_start();
            if t.starts_with("uint bb_h68") {
                continue;
            }
            match (l.find("if (("), l.find(") || bb_h68_")) {
                (Some(a), Some(b)) => out.push_str(&format!("{}if ({}) {{\n", &l[..a], &l[a + 5..b])),
                _ => out.push_str(l),
            }
        }
        out
    }

    #[test]
    fn the_light_loop_is_left_when_no_lane_of_its_guard_is_on() {
        let w = cut_down();
        let h = ps(&w).unwrap();
        assert!(h.contains("bb_guard_") && h.contains("WaveActiveAnyTrue(bb_quad_any(lm") && h.contains("|| bb_h68_"), "{h}");
        compiles("light_loop", &h);
        if let Ok(p) = std::env::var("BLACKBEBE_H68_DUMP") {
            std::fs::write(format!("{p}.cut.hlsl"), &h).unwrap();
        }
        let h0 = super::without(|| ps(&w)).unwrap();
        assert!(h0.contains("bb_guard_") && !h0.contains("bb_h68"), "{h0}");
        assert_eq!(undo(&h), h0);
    }

    #[test]
    fn loops_outside_guarded_code_and_divergent_loops_are_left_as_they_were() {
        let mut w = cut_down();
        let at = w.iter().position(|x| x & 0xFFFF_0000 == 0xBF88_0000).unwrap();
        w.remove(at);
        let h = ps(&w).unwrap();
        assert!(!h.contains("bb_h68"), "{h}");
        let w = [
            0xC8640700, 0xC8650701, 0x7E320F19,
            0x7E020280,
            0xBE8C037E,
            0x7D2A3280,
            0xBF880005,
            0x4A020281,
            0x4A323281,
            0x7DA832FF, 0x00000010,
            0xBF89FFFB,
            0xBEFE030C,
            0x7E000319, 0x7E040280, 0x7E060280,
            0xF800180F, 0x03020100,
            0xBF810000, 0xBF800000,
        ];
        let h = ps(&w).unwrap();
        assert!(h.contains("bb_guard_") && !h.contains("bb_h68"), "{h}");
    }

    #[test]
    fn pipeline_020779_light_loop() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runs/corpus");
        let dir = if dir.join("020779_ps_isa.bin").exists() { dir } else { std::path::PathBuf::from("runs/corpus") };
        let (Ok(code), Ok(packet), Ok(meta)) = (std::fs::read(dir.join("020779_ps_isa.bin")), std::fs::read(dir.join("020779_sg_packet.bin")), std::fs::read(dir.join("020779_ps_isameta.bin"))) else { return };
        let packet: Vec<u32> = packet.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        let e = crate::translate::packet_exports(&packet);
        let ins = crate::decode::decode(&code).unwrap();
        let run = || crate::translate::with_code(&code, || translate_exports_wave(Stage::Pixel, &ins, &crate::translate::user_layout(&meta), e, crate::translate::packet_ps_wave32(&packet))).map(|t| t.hlsl(8)).map_err(|e| e.0);
        let h = run().unwrap();
        let h0 = super::without(run).unwrap();
        if let Ok(p) = std::env::var("BLACKBEBE_H68_DUMP") {
            std::fs::write(format!("{p}.hlsl"), &h).unwrap();
            std::fs::write(format!("{p}.off.hlsl"), &h0).unwrap();
        }
        assert!(!h0.contains("bb_h68"));
        assert_eq!(undo(&h), h0);
        assert!(h.contains("|| bb_h68_4e48_"), "no rule at +0x4e48");
        let latches: Vec<&str> = h.lines().filter(|l| l.contains("|| bb_h68_")).collect();
        println!("020779: {} latches with the rule: {:?}", latches.len(), latches);
    }
}
