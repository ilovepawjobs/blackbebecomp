
use super::{branch_target, At, Stage, Tx};
use crate::decode::{Instr, Operand};

const ACO_NOP: [u32; 3] = [0xd580_0000, 0x03fe_0100, 0x0000_0ac0];

pub fn second_compiler(code: &[Instr]) -> bool {
    code.iter().take(3).any(|i| i.name == "V_NOP" && i.words == ACO_NOP)
}

pub fn face_load(code: &[Instr]) -> &'static str {
    if second_compiler(code) {
        "(bb_face ? 0x3F800000u : 0xBF800000u)"
    } else {
        "(bb_face ? 0xFFFFFFFFu : 0u)"
    }
}

pub fn face_read(code: &[Instr], name: &str, zero_test: bool) -> Result<(), String> {
    if !second_compiler(code) {
        return if zero_test { Ok(()) } else { Err("other than by a compare with 0: the register's value for a front face is not known for a shader of the first compiler".into()) };
    }
    let float = (name.starts_with("V_CMP_") && name.ends_with("_F32")) || matches!(name, "V_MUL_F32" | "V_FMA_MIX_F32" | "V_FMA_MIXLO_F16" | "V_FMA_MIXHI_F16");
    if float {
        Ok(())
    } else {
        Err("other than as a 32-bit float (the register is +1.0 / -1.0 in a shader of the second compiler; no measured code reads it this way)".into())
    }
}

impl Tx {
    pub(super) fn h32_exec_or_none(&mut self, code: &[Instr], index: &At, k: usize) -> bool {
        let i = &code[k];
        if self.stage != Stage::Pixel || self.wave32 || i.name != "S_CSELECT_B64" || i.bits(22, 16) != 126 || i.src(7, 0) != Operand::ExecLo || i.src(15, 8) != Operand::Int(0) {
            return false;
        }
        let Some(m) = self.scc_mask.filter(|_| self.scc_bad) else { return false };
        if self.mfacts[m as usize].known.is_some() {
            return false;
        }
        let Some(n) = code.get(k + 1) else { return false };
        if n.name != "S_CBRANCH_SCC0" || !branch_target(index, n).is_some_and(|t| t > k + 1) {
            return false;
        }
        self.h23_write(i);
        self.line(format!("// +{:#x}: EXEC = (some lane of lm{m} on) ? EXEC : 0; each thread keeps its lane, the jump at +{:#x} decides\n", i.at, n.at));
        true
    }
}

