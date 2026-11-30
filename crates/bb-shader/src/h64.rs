
pub fn takes_derivatives(body: &str) -> bool {
    body.contains(".Sample(") || body.contains(".SampleBias(") || body.contains(".CalculateLevelOfDetail(")
}

pub fn console_thread(n: [u32; 3], p: [u32; 3]) -> u32 {
    let [x, y, _] = n;
    4 * (((p[2] * (y / 2) + p[1] / 2) * (x / 2)) + p[0] / 2) + (p[0] & 1) + 2 * (p[1] & 1)
}

pub fn shape_ok(n: [u32; 3]) -> bool {
    let [x, y, _] = n;
    x.is_power_of_two() && (2..=16).contains(&x) && y % 2 == 0
}

pub fn entry(body: &str, n: [u32; 3]) -> Option<(String, String)> {
    if !takes_derivatives(body) || !shape_ok(n) {
        return None;
    }
    let [x, y, _] = n;
    let params = "uint3 bb_gid : SV_GroupID, uint3 bb_tid_pc : SV_GroupThreadID".to_string();
    let lines = format!(
        "    // The console thread whose derivative quad the PC's quad of this thread is (h64.rs).\n    uint bb_gidx = 4u * (((bb_tid_pc.z * {}u + (bb_tid_pc.y >> 1)) * {}u) + (bb_tid_pc.x >> 1)) + (bb_tid_pc.x & 1u) + 2u * (bb_tid_pc.y & 1u);\n    uint3 bb_tid = uint3(bb_gidx % {x}u, (bb_gidx / {x}u) % {y}u, bb_gidx / {}u);\n",
        y / 2,
        x / 2,
        x * y
    );
    Some((params, lines))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pcs_quads_are_the_consoles() {
        let mut shapes = 0;
        for x in [2u32, 4, 6, 8, 10, 12, 14, 16, 32, 64, 3, 1] {
            for y in [1u32, 2, 4, 6, 8, 16, 3] {
                for z in [1u32, 2, 4] {
                    let n = [x, y, z];
                    if x * y * z > 1024 || !shape_ok(n) {
                        continue;
                    }
                    shapes += 1;
                    let t = x * y * z;
                    let mut seen = vec![false; t as usize];
                    for pz in 0..z {
                        for py in 0..y {
                            for px in 0..x {
                                let g = console_thread(n, [px, py, pz]);
                                assert!(g < t && !seen[g as usize], "{n:?}: not a bijection at {px},{py},{pz}");
                                seen[g as usize] = true;
                                let corner = console_thread(n, [px & !1, py & !1, pz]);
                                assert_eq!(corner % 4, 0, "{n:?}");
                                assert_eq!(g, corner + (px & 1) + 2 * (py & 1), "{n:?}");
                                let pc = (pz * y + py) * x + px;
                                assert_eq!(g / 32, pc / 32, "{n:?}: PC thread {pc} plays console thread {g} of another block");
                            }
                        }
                    }
                }
            }
        }
        assert!(shapes > 20, "{shapes}");
        for n in [[32u32, 2, 1], [64, 2, 1], [8, 3, 1], [3, 4, 1], [256, 2, 1]] {
            assert!(!shape_ok(n), "{n:?}");
        }
    }

    #[test]
    fn only_shaders_with_derivative_samples_change() {
        assert!(entry("    float4 c = r1.SampleLevel(r2, float2(0.0f, 0.0f), 0.0f);\n", [8, 8, 1]).is_none());
        assert!(entry("    float4 c = r1.Sample(r2, float2(0.0f, 0.0f));\n", [64, 1, 1]).is_none());
        assert!(entry("    float4 c = r1.Sample(r2, float2(0.0f, 0.0f));\n", [32, 2, 1]).is_none());
        let (p, l) = entry("    float4 c = r1.Sample(r2, float2(0.0f, 0.0f));\n", [8, 8, 1]).unwrap();
        assert!(p.contains("bb_tid_pc : SV_GroupThreadID") && !p.contains("SV_GroupIndex"), "{p}");
        assert!(l.contains("uint bb_gidx = 4u * (((bb_tid_pc.z * 4u + (bb_tid_pc.y >> 1)) * 4u) + (bb_tid_pc.x >> 1)) + (bb_tid_pc.x & 1u) + 2u * (bb_tid_pc.y & 1u);"), "{l}");
        assert!(l.contains("uint3 bb_tid = uint3(bb_gidx % 8u, (bb_gidx / 8u) % 8u, bb_gidx / 64u);"), "{l}");
        assert!(entry("    float l = r1.CalculateLevelOfDetail(r2, float2(0.0f, 0.0f));\n", [4, 4, 2]).is_some());
        assert!(entry("    float4 c = r1.SampleBias(r2, float2(0.0f, 0.0f), 1.0f);\n", [8, 4, 1]).is_some());
    }
}
