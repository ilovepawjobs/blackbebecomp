use super::{err, Error, Stage, Tx};
use crate::decode::Instr;

impl Tx {
    pub(super) fn lds_counter(&mut self, i: &Instr) -> Result<(), Error> {
        if self.stage != Stage::Compute {
            return err(format!("{} outside a compute shader is not written yet", i.name));
        }
        if i.bits(17, 16) != 0 {
            return err(format!("{} with bit 16/17 (GDS) set is not written yet", i.name));
        }
        let address = i.bits(15, 0);
        if address & 3 != 0 || address.checked_add(4).is_none_or(|end| end > self.lds_bytes) {
            return err(format!("{} at LDS byte address {address:#x} requires an aligned counter inside {} bytes", i.name, self.lds_bytes));
        }
        if self.wave32 {
            self.pc_lanes(i.name)?;
        } else {
            self.pair_lanes(i.name)?;
        }
        self.lds_used = true;
        let t = format!("lc{}", i.at);
        let ex = if self.masked { "bb_ex" } else { "true" };
        self.pair_line(format!("uint {t}m = bb_ballot({ex});"));
        let (count, leader) = if self.wave32 {
            (format!("countbits({t}m)"), format!("({t}m != 0u ? firstbitlow({t}m) : 0u)"))
        } else {
            let pair = self.pair_post(&format!("{t}m"), "0u");
            (format!("countbits({pair}.x) + countbits({pair}.z)"), format!("({pair}.x != 0u ? firstbitlow({pair}.x) : 32u + ({pair}.z != 0u ? firstbitlow({pair}.z) : 0u))"))
        };
        self.pair_line(format!("uint {t}n = {count};"));
        self.pair_line(format!("uint {t}l = {leader};"));
        self.pair_line(format!("uint {t}v = 0u;"));
        let width = if self.wave32 { 32 } else { 64 };
        let delta = if i.name == "DS_CONSUME" { format!("0u - {t}n") } else { format!("{t}n") };
        self.pair_line(format!("if ({t}n != 0u && (bb_gidx % {width}u) == {t}l) InterlockedAdd(bb_lds[{}], {delta}, {t}v);", address / 4));
        let old = if self.wave32 {
            self.pair_line(format!("uint {t}r = WaveReadLaneAt({t}v, bb_pcl({t}l));"));
            format!("{t}r")
        } else {
            let pair = self.pair_post(&format!("WaveActiveBitOr({t}v)"), "0u");
            format!("({pair}.x | {pair}.z)")
        };
        let destination = i.bits(63, 56);
        let v = self.vgpr(destination);
        self.line(format!("{v} = {old};"));
        self.cur_uniform = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{decode::decode, translate::{h59, translate_compute_wave}};

    fn counter(op: u32, address: u32, threads: u32, wave32: bool) -> Result<String, String> {
        let words = [0x7e0402ff, 0xdeadbeef, 0xbefe03ff, if threads < 32 { 2 } else { 0x80000002 }, op | address, 0x02000000, 0xbf810000];
        let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let instructions = decode(&bytes).unwrap();
        translate_compute_wave(&instructions, 0x8080, [threads, 1, 1], wave32, false).map(|t| t.hlsl(0)).map_err(|e| e.0)
    }

    #[test]
    fn lds_counters_use_immediate_addresses_and_one_reservation() {
        for wave32 in [true, false] {
            for opcode in [0xd8f80000, 0xd8f40000] {
                let h = counter(opcode, 8, 64, wave32).unwrap();
                assert_eq!(h.matches("InterlockedAdd(bb_lds[2]").count(), 1, "{h}");
                assert!(h.contains("bb_ballot(bb_ex)"), "{h}");
                assert!(h.contains("if (bb_ex) {\n        v2 = "), "{h}");
                assert!(!h.contains("m0 +"), "{h}");
                if wave32 {
                    assert!(h.contains("WaveReadLaneAt(lc16v, bb_pcl(lc16l))"), "{h}");
                } else {
                    assert_eq!(h.matches("= bb_x2(").count(), 2, "{h}");
                }
                assert_eq!(h.contains("0u - lc16n"), opcode == 0xd8f40000, "{h}");
            }
        }
    }

    #[test]
    fn counter_fields_have_no_vector_or_lds_m0_inputs() {
        for opcode in [0xd8f80000u32, 0xd8f40000] {
            let bytes: Vec<u8> = [opcode | 8, 0x0eabcdef, 0xbf810000].into_iter().flat_map(u32::to_le_bytes).collect();
            let i = decode(&bytes).unwrap().remove(0);
            assert_eq!(h59::reads(&i, true), [126]);
            assert_eq!(h59::reads(&i, false), [126, 127]);
            assert_eq!(h59::writes(&i), Some(vec![h59::V + 14]));
            let bytes: Vec<u8> = [opcode | 1 << 17, 0x0eabcdef, 0xbf810000].into_iter().flat_map(u32::to_le_bytes).collect();
            let i = decode(&bytes).unwrap().remove(0);
            assert_eq!(h59::reads(&i, true), [124, 126]);
        }
    }

    #[test]
    fn counters_reject_unrepresented_and_invalid_storage() {
        for wave32 in [true, false] {
            assert!(counter(0xd8f80000, 2, 64, wave32).unwrap_err().contains("aligned counter"));
            assert!(counter(0xd8f80000, 512, 64, wave32).unwrap_err().contains("inside 512 bytes"));
            assert!(counter(0xd8f80000 | 1 << 17, 0, 64, wave32).unwrap_err().contains("GDS"));
        }
        assert!(counter(0xd8f80000, 0, 32, false).unwrap_err().contains("not whole console waves"));
        assert!(counter(0xd8f80000, 0, 16, true).unwrap_err().contains("not whole waves"));
    }
}
