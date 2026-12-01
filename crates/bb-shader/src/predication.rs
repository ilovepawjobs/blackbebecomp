fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

fn arithmetic(line: &str) -> bool {
    let Some(statement) = line.strip_prefix("        ").and_then(|s| s.strip_suffix(";\n")) else { return false };
    let Some((destination, expression)) = statement.split_once(" = ") else { return false };
    if !numbered(destination, "v") || expression.bytes().any(|c| b";{}[]".contains(&c)) {
        return false;
    }
    if ["++", "--", "//", "/*", "*/"].iter().any(|s| expression.contains(s)) {
        return false;
    }
    let bytes = expression.as_bytes();
    for (n, &c) in bytes.iter().enumerate() {
        if c == b'=' && !(n > 0 && b"=!<>".contains(&bytes[n - 1]) || bytes.get(n + 1) == Some(&b'=')) {
            return false;
        }
    }
    expression.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').filter(|s| !s.is_empty()).all(|token| {
        token.as_bytes()[0].is_ascii_digit()
            || numbered(token, "v") || numbered(token, "s") || numbered(token, "lm")
            || matches!(token,
                "bb_ex" | "scc" | "m0" | "true" | "false"
                | "asfloat" | "asuint" | "asint" | "float" | "int" | "uint"
                | "min" | "max" | "mad" | "saturate" | "round" | "trunc" | "isnan"
                | "abs" | "log2" | "exp2" | "floor" | "ceil" | "frac" | "sqrt" | "rsqrt"
                | "rcp" | "sign" | "f16tof32" | "f32tof16" | "bb_fma16" | "bb_f16_rne")
    })
}

pub(super) fn coalesce(body: &str) -> String {
    let mut output = String::with_capacity(body.len());
    let mut lines = body.split_inclusive('\n').peekable();
    let mut open = false;
    while let Some(line) = lines.next() {
        if line == "    if (bb_ex) {\n" {
            let mut next = lines.clone();
            if let (Some(assignment), Some("    }\n")) = (next.next(), next.next()) {
                if arithmetic(assignment) {
                    lines.next();
                    lines.next();
                    if !open {
                        output.push_str(line);
                        open = true;
                    }
                    output.push_str(assignment);
                    continue;
                }
            }
        }
        if open {
            output.push_str("    }\n");
            open = false;
        }
        output.push_str(line);
    }
    if open {
        output.push_str("    }\n");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::coalesce;

    fn guard(statement: &str) -> String {
        format!("    if (bb_ex) {{\n        {statement}\n    }}\n")
    }

    #[test]
    fn register_dependencies_and_mask_changes_stay_in_order() {
        let first = guard("v0 = v0 + 1u;");
        let second = guard("v1 = v0 == 0u ? v2 : v1;");
        let mask = "    bb_ex = lm2;\n";
        let third = guard("v0 = v1 - v0;");
        let input = format!("{first}{second}{mask}{third}");
        let output = coalesce(&input);
        assert_eq!(output, format!("    if (bb_ex) {{\n        v0 = v0 + 1u;\n        v1 = v0 == 0u ? v2 : v1;\n    }}\n{mask}{third}"));
        assert_eq!(coalesce(&output), output);
    }

    #[test]
    fn dependent_half_operations_share_the_same_execution_guard() {
        let first = "v0 = bb_f16_rne(bb_fma16(f16tof32(v1 & 0xFFFFu), f16tof32(v2 & 0xFFFFu), f16tof32(v0 & 0xFFFFu)));";
        let second = "v3 = (v3 & 0xFFFF0000u) | bb_f16_rne(bb_fma16(f16tof32(v0), f16tof32(v2), f16tof32(v3 & 0xFFFFu)));";
        let mask = "    bb_ex = lm2;\n";
        let input = format!("{}{}{mask}{}", guard(first), guard(second), guard(first));
        let output = coalesce(&input);
        assert_eq!(output, format!("    if (bb_ex) {{\n        {first}\n        {second}\n    }}\n{mask}{}", guard(first)));
    }

    #[test]
    fn wave_memory_control_and_local_scopes_are_boundaries() {
        let first = guard("v0 = asuint(asfloat(v1) * 0.5f);");
        let last = guard("v2 = isnan(asfloat(v0)) ? 0u : uint(trunc(asfloat(v0)));");
        for boundary in [
            guard("v3 = WaveActiveSum(v0);"),
            guard("v3 = QuadReadLaneAt(v0, 0u);"),
            guard("v3 = r0.Load(0u);"),
            guard("r0.Store(0u, v0);"),
            guard("DeviceMemoryBarrier();"),
            guard("bb_ex = false;"),
            guard("v0 = v1++ + v2;"),
            guard("v0 = (v1 = v2);"),
            guard("v0 = bb_helper(v1);"),
            "    if (bb_ex) {\n        uint t = v0;\n        v1 = t;\n    }\n".into(),
            "    if (bb_ex) {\n        return;\n    }\n".into(),
            "    lm2 = bb_ex && (v0 < v1);\n".into(),
        ] {
            let input = format!("{first}{boundary}{last}");
            assert_eq!(coalesce(&input), input);
        }
    }
}
