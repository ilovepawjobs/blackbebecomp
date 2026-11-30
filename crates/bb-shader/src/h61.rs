
use crate::decode::{Format, Instr, Operand};
use std::cell::Cell;

thread_local! {
    static OFF: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn off() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OFF.with(|o| o.get()) || *ENV.get_or_init(|| std::env::var("BLACKBEBE_H61_OFF").as_deref() == Ok("1"))
}

#[cfg(test)]
pub(super) fn without<T>(f: impl FnOnce() -> T) -> T {
    let prev = OFF.with(|o| o.replace(true));
    let r = f();
    OFF.with(|o| o.set(prev));
    r
}

pub(super) fn copies(i: &Instr) -> Vec<(u32, u32)> {
    if off() || i.format != Format::Sop1 {
        return Vec::new();
    }
    let (d, s) = (i.bits(22, 16), i.bits(7, 0));
    match i.name {
        "S_MOV_B32" if d < 106 && s < 106 && d != s => vec![(d, s)],
        "S_MOV_B64" if d % 2 == 0 && s % 2 == 0 && d + 1 < 106 && s + 1 < 106 && d != s => vec![(d, s), (d + 1, s + 1)],
        _ => Vec::new(),
    }
}

const LANE_LOCAL: &[(&str, u32)] = &[
    ("V_CVT_F32_U32", 1), ("V_CVT_F32_I32", 1), ("V_CVT_U32_F32", 1), ("V_CVT_I32_F32", 1), ("V_RCP_F32", 1), ("V_RCP_IFLAG_F32", 1),
    ("V_RSQ_F32", 1), ("V_SQRT_F32", 1), ("V_TRUNC_F32", 1), ("V_FLOOR_F32", 1), ("V_CEIL_F32", 1), ("V_FRACT_F32", 1), ("V_NOT_B32", 1),
    ("V_ADD_F32", 2), ("V_SUB_F32", 2), ("V_SUBREV_F32", 2), ("V_MUL_F32", 2), ("V_MIN_F32", 2), ("V_MAX_F32", 2),
    ("V_ADD_NC_U32", 2), ("V_SUB_NC_U32", 2), ("V_SUBREV_NC_U32", 2), ("V_AND_B32", 2), ("V_OR_B32", 2), ("V_XOR_B32", 2),
    ("V_LSHLREV_B32", 2), ("V_LSHRREV_B32", 2), ("V_ASHRREV_I32", 2), ("V_MIN_U32", 2), ("V_MAX_U32", 2), ("V_MIN_I32", 2), ("V_MAX_I32", 2),
    ("V_MUL_U32_U24", 2), ("V_MUL_LO_U32", 2), ("V_MUL_HI_U32", 2),
    ("V_FMA_F32", 3), ("V_MAD_U32_U24", 3), ("V_BFE_U32", 3), ("V_LSHL_ADD_U32", 3), ("V_ADD3_U32", 3), ("V_LSHL_OR_B32", 3), ("V_AND_OR_B32", 3), ("V_OR3_B32", 3),
];

const ACCUMULATE: &[&str] = &["V_FMAC_F32", "V_MAC_F32"];

pub(super) fn lane_local_uniform(i: &Instr, uniform: impl Fn(Operand) -> bool, gv: impl Fn(u32) -> bool) -> bool {
    if off() {
        return false;
    }
    let acc = ACCUMULATE.contains(&i.name);
    let Some(n) = LANE_LOCAL.iter().find(|(m, _)| *m == i.name).map(|(_, n)| *n).or(acc.then_some(2)) else { return false };
    let ok = |o: Operand| match o {
        Operand::Vgpr(v) => gv(v as u32),
        o => uniform(o),
    };
    match i.format {
        Format::Vop1 => n == 1 && !matches!(i.bits(8, 0), 249 | 250) && ok(i.src(8, 0)),
        Format::Vop2 => {
            if matches!(i.bits(8, 0), 249 | 250) {
                return false;
            }
            n == 2 && ok(i.src(8, 0)) && gv(i.bits(16, 9)) && (!acc || gv(i.bits(24, 17)))
        }
        Format::Vop3a => {
            let srcs = [i.src(40, 32), i.src(49, 41), i.src(58, 50)];
            let n = if acc { 2 } else { n };
            srcs[..n as usize].iter().all(|o| ok(*o)) && (!acc || gv(i.bits(7, 0)))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode;

    fn one(words: &[u32]) -> Instr {
        let bytes: Vec<u8> = words.iter().chain(&[0xbf810000u32]).flat_map(|w| w.to_le_bytes()).collect();
        decode(&bytes).unwrap().remove(0)
    }

    #[test]
    fn the_divisions_vector_operations_of_uniform_sources_are_uniform() {
        let uni = |o: Operand| matches!(o, Operand::Sgpr(21) | Operand::Literal(_) | Operand::Int(_) | Operand::Float(_));
        let gv = |v: u32| v == 1;
        for w in [&[0x7e020c15u32][..], &[0x7e025501], &[0x100202ff, 0x4f7ffffe], &[0x7e020f01]] {
            assert!(lane_local_uniform(&one(w), uni, gv), "{w:x?}");
        }
        assert!(!lane_local_uniform(&one(&[0x7e020c16]), uni, gv));
        assert!(!lane_local_uniform(&one(&[0x7e025502]), uni, gv));
        let w = [0xd5080013u32, 0x0000821c];
        assert!(!lane_local_uniform(&one(&w), uni, gv));
        assert!(lane_local_uniform(&one(&w), |o| matches!(o, Operand::Sgpr(28 | 65)), gv));
        let w = [0x56240b05u32];
        assert!(!lane_local_uniform(&one(&w), uni, |v| v == 5));
        assert!(lane_local_uniform(&one(&w), uni, |v| v == 5 || v == 18));
        assert!(!lane_local_uniform(&one(&[0xd5010011, 0x01a9e4f3]), |_| true, |_| true));
        assert!(!lane_local_uniform(&one(&[0xd7650000, 0x00005ac1]), |_| true, |_| true));
        assert!(!lane_local_uniform(&one(&[0x7e4c02f9, 0x0004150d]), |_| true, |_| true));
        without(|| assert!(!lane_local_uniform(&one(&[0x7e020c15]), uni, gv)));
    }

    fn count(src: u32) -> Vec<u32> {
        vec![
            0xBF0C_9C15,
            0xBF84_0007,
            src,
            0x7E02_5501,
            0x7E02_0F01,
            0x7E54_0501,
            0x872A_FF2A, 0x0000_007F,
            0xBF82_0002,
            0x872A_FF15, 0x0000_003F,
        ]
    }

    #[test]
    fn a_count_made_on_the_vector_unit_from_the_groups_number_is_the_same_in_every_wave() {
        use super::super::h44::tests::{compiles, cross, run, BLOCK, COPY, EXPORT};
        let w = cross(&count(0x7E02_0C15), &BLOCK, COPY, EXPORT);
        let h = run(&w).unwrap_or_else(|e| panic!("{e}"));
        assert!(h.contains("v13 = s49;"), "{h}");
        compiles("h61_count", &h);
        let old = without(|| run(&w)).expect_err("refused without the rule");
        assert!(old.contains("s49 holds"), "{old}");
        let e = run(&cross(&count(0x7E02_0C26), &BLOCK, COPY, EXPORT)).expect_err("a count of the wave");
        assert!(e.contains("s49 holds"), "{e}");
        let mut c = count(0x7E02_0C15);
        c[3] = 0x7E02_7101;
        let e = run(&cross(&c, &BLOCK, COPY, EXPORT)).expect_err("an operation off the list");
        assert!(e.contains("s49 holds"), "{e}");
    }

    #[test]
    fn a_count_parked_and_put_back_in_the_vertex_block_keeps_its_facts() {
        use super::super::h44::tests::{compiles, cross, run, BLOCK, COPY, EXPORT};
        const COUNT: [u32; 2] = [0x872A_FF15, 0x0000_007F];
        let block = |park: u32, back: u32| [park, BLOCK[0], BLOCK[1], back];
        for (park, back) in [(0xBE94_032D, 0xBEAD_0314), (0xBE94_042C, 0xBEAC_0414), (0xBE94_0426, 0xBEA6_0414)] {
            let w = cross(&COUNT, &block(park, back), COPY, EXPORT);
            let h = run(&w).unwrap_or_else(|e| panic!("{park:x}: {e}"));
            assert!(h.contains("v13 = s49;"), "{h}");
            compiles("h61_park", &h);
            let old = without(|| run(&w)).expect_err("refused without the rule");
            assert!(old.contains("s49 holds"), "{old}");
        }
        let e = run(&cross(&COUNT, &block(0xBE94_032D, 0xBEAD_0315), COPY, EXPORT)).expect_err("another value");
        assert!(e.contains("s49 holds"), "{e}");
        let mut b = block(0xBE94_032D, 0xBEAD_0314).to_vec();
        b.insert(1, 0x8014_8114);
        let e = run(&cross(&COUNT, &b, COPY, EXPORT)).expect_err("a changed copy");
        assert!(e.contains("s49 holds"), "{e}");
    }
}
