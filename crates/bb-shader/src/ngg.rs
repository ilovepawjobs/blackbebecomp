
use super::{err, Error, Stage, Translation, Tx, S};
use crate::decode::{Format, Instr, Operand};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MeshInfo {
    pub group: u32,
    pub lds: u32,
    pub clip: u8,
    pub cull: u8,
    pub topology: u32,
}

impl MeshInfo {
    pub fn from_packet(w: &[u32]) -> Result<MeshInfo, String> {
        if w.len() < 108 || w[81] != u32::MAX || w[107] != u32::MAX {
            return Err(format!("a mesh pipeline packet of another layout ({} dwords) is not written yet", w.len()));
        }
        let pa = w[59];
        if pa & 0xF0F0 != 0 {
            return Err(format!("clip or cull distances 4-7 (PA_CL_VS_OUT_CNTL {pa:#x}, a pos2 export) are not written yet"));
        }
        Ok(MeshInfo { group: w[29], lds: ((w[25] >> 19) & 0xFF) * 512, clip: (pa & 0xF) as u8, cull: ((pa >> 8) & 0xF) as u8, topology: w[34] })
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct NggState {
    pub info: MeshInfo,
    pub inner: bool,
    pub inner_copy: bool,
    pub waterfall: bool,
    pub loads_copy: bool,
    pub moved: BTreeMap<u32, Option<u64>>,
    pub ex_lane0: bool,
    pub lane0_masks: BTreeSet<u32>,
    pub first: BTreeMap<u32, Option<u64>>,
    pub l0_used: BTreeSet<u32>,
    pub epoch: u64,
    pub alloc_pending: bool,
    pub alloc_done: bool,
    pub lds_written: bool,
    pub pos1: bool,
    pub ex_key: (bool, Option<u32>, usize, usize),
    pub h40: super::h40::Prov,
    pub h44: super::h44::Cross,
}

#[derive(Clone, Debug, Default)]
pub(super) struct NggPath(pub NggState);

impl PartialEq for NggPath {
    fn eq(&self, _: &NggPath) -> bool {
        true
    }
}

impl NggState {
    pub fn restore(&mut self, p: &NggState) {
        let used = std::mem::take(&mut self.l0_used);
        let masks = std::mem::take(&mut self.lane0_masks);
        let inner = self.inner;
        *self = p.clone();
        self.l0_used.extend(used);
        self.lane0_masks.extend(masks);
        self.inner = inner;
    }

    pub fn loop_entry(&mut self) -> NggState {
        self.ex_lane0 = false;
        self.first.clear();
        self.moved.clear();
        self.epoch = fresh();
        self.h44.reset();
        self.clone()
    }

    pub fn valid(&self, n: u32, masked: bool) -> bool {
        match self.first.get(&n) {
            Some(None) => !masked || self.ex_lane0,
            Some(Some(e)) => *e == self.epoch,
            None => false,
        }
    }

    pub fn loop_pass(&mut self, entry: &NggState) {
        self.restore(entry);
    }

    pub fn join(&mut self, other: &NggState) {
        self.ex_lane0 &= other.ex_lane0;
        if self.epoch != other.epoch || self.ex_key != other.ex_key {
            self.epoch = fresh();
        }
        self.first = self.first.iter().filter(|(k, v)| other.first.get(k) == Some(v)).map(|(k, v)| (*k, *v)).collect();
        self.moved = self.moved.iter().filter(|(k, v)| other.moved.get(k) == Some(v)).map(|(k, v)| (*k, *v)).collect();
        self.h40.join(&other.h40);
        self.h44.join(&other.h44);
        self.l0_used.extend(other.l0_used.iter().copied());
        self.lane0_masks.extend(other.lane0_masks.iter().copied());
        self.alloc_pending |= other.alloc_pending;
        self.alloc_done |= other.alloc_done;
        self.lds_written |= other.lds_written;
        self.pos1 |= other.pos1;
    }
}

fn fresh() -> u64 {
    static EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[derive(Clone, Debug, Default)]
pub(super) struct NggOut {
    pub info: MeshInfo,
    pub l0: Vec<u32>,
    pub pos1: bool,
}

type Iface = Vec<(u32, bool, bool, bool)>;

pub fn translate_mesh(code: &[Instr], user: &[(u8, u8)], info: &MeshInfo) -> Result<Translation, Error> {
    let h6 = || super::h6::retry(mesh_tx(code, user, info), || mesh_tx(code, user, info));
    let chain = || if super::h18::off() { h6() } else { super::h9::retry(h6(), h6) };
    super::h40::retry(chain(), chain)
}

fn mesh_tx(code: &[Instr], user: &[(u8, u8)], info: &MeshInfo) -> Result<Translation, Error> {
    if info.group == 0 || info.group > 128 {
        return err(format!("a mesh group of {} threads is not written yet (the PC's mesh shaders have at most 128)", info.group));
    }
    if !matches!(info.topology, 1 | 2) {
        return err(format!("mesh output primitive type {} is not written yet", info.topology));
    }
    let mut s = vec![S::Uninit; 108];
    s.resize(128, S::Unknown);
    s[3] = S::WaveInfo;
    for &(sgpr, n) in user {
        for k in 0..n {
            let hw = 8 + sgpr as usize + k as usize;
            if hw < 128 {
                s[hw] = S::User(sgpr + k - 8);
            }
        }
    }
    for n in 16..48u8 {
        if matches!(s[n as usize], S::Unknown | S::Uninit) {
            s[n as usize] = S::User(n - 16);
        }
    }
    let uniform = vec![true; 256];
    let mut tx = super::new_tx(Stage::Mesh, s, uniform, 16);
    tx.numthreads = [info.group.div_ceil(64) * 64, 1, 1];
    tx.vgprs = 6;
    tx.ngg.info = *info;
    tx.lane_vgprs_init(code);
    tx.ngg.loads_copy = super::h36::loads_copy(code);
    let mut index: std::collections::HashMap<usize, usize> = code.iter().enumerate().map(|(k, i)| (i.at, k)).collect();
    if let Some(last) = code.last() {
        index.insert(last.at + 4 * last.words.len(), code.len());
    }
    tx.h4.prepare(code, &index);
    tx.block(code, &index, 0, code.len())?;
    tx.mesh_point();
    if tx.ngg.alloc_pending {
        return err("SetMeshOutputCounts has no place every thread reaches after the GS_ALLOC_REQ (a jump forward some waves may take, or divergent threads, up to the end): not written yet".into());
    }
    if !tx.ngg.alloc_done {
        return err("a mesh shader that sends no GS_ALLOC_REQ (SetMeshOutputCounts) is not written yet".into());
    }
    Ok(super::emit(tx))
}

impl Tx {
    pub(super) fn mesh_step(&mut self, i: &Instr) -> Result<bool, Error> {
        match i.name {
            "S_SENDMSG" => {
                if i.bits(15, 0) != 9 {
                    return err(format!("S_SENDMSG {:#x} in a mesh shader is not written yet", i.bits(15, 0)));
                }
                if self.ngg.alloc_done || self.ngg.alloc_pending {
                    return err("a second GS_ALLOC_REQ is not written yet".into());
                }
                if !self.mesh_wave_level() {
                    return err("a GS_ALLOC_REQ in code the console runs only when some lane of a mask is on (or after lanes left a loop at different passes) is not written yet".into());
                }
                self.line("bb_alloc = m0;".into());
                self.ngg.alloc_pending = true;
            }
            "S_BARRIER" => {
                if self.depth != 0 || !self.mesh_wave_level() {
                    return err("an S_BARRIER inside a branch (other than once in each arm of an if/else) is not written yet".into());
                }
                self.line("GroupMemoryBarrierWithGroupSync();".into());
                self.ngg.lds_written = false;
            }
            "V_READFIRSTLANE_B32" => {
                let (src, d) = (i.src(8, 0), i.bits(24, 17));
                let Operand::Vgpr(n) = src else { return Ok(false) };
                if self.uniform.get(n as usize).copied().unwrap_or(false) {
                    return Ok(false);
                }
                if d >= 106 && !self.h44_vcc_dest(d) {
                    return err(format!("V_READFIRSTLANE_B32 into special register {d} is not written yet"));
                }
                if self.ngg.valid(n as u32, self.masked) {
                    self.line(format!("s{d} = bb_l0_v{n};"));
                    self.declare_s(d);
                } else if self.h36_first_lane_here() {
                    let v = self.vgpr(n as u32);
                    self.line(format!("if ((bb_gidx % 64u) == 0u) {{ bb_h36_x[bb_gidx / 64u] = {v}; }}"));
                    self.line("GroupMemoryBarrierWithGroupSync();".into());
                    self.line(format!("s{d} = bb_h36_x[bb_gidx / 64u];"));
                    self.declare_s(d);
                } else if self.h40_first_lane(n as u32, d) {
                } else {
                    return err("V_READFIRSTLANE_B32 of a value that differs between the lanes of a mesh shader wave is not written yet".into());
                }
            }
            "S_MOV_B64" if i.bits(22, 16) == 126 && matches!(i.src(7, 0), Operand::Int(c) if c > 0) => {
                let Operand::Int(c) = i.src(7, 0) else { unreachable!() };
                let id = self.new_mask(false);
                self.line(format!("lm{id} = (bb_gidx % 64u) < 32u ? ((({c}u >> (bb_gidx % 64u)) & 1u) != 0u) : false;"));
                if c == 1 {
                    self.ngg.lane0_masks.insert(id);
                }
                self.nonempty.push(id);
                self.set_exec(format!("lm{id}"), false, false);
            }
            n if n.starts_with("DS_") => self.mesh_ds(i)?,
            _ if matches!(i.format, Format::Sop1 | Format::Sop2 | Format::Sopk) && i.bits(22, 16) == 124 => self.mesh_m0(i)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn mesh_m0(&mut self, i: &Instr) -> Result<(), Error> {
        let e = match i.name {
            "S_MOV_B32" => self.u(i.src(7, 0))?,
            "S_MOVK_I32" => format!("{}u", i.bits(15, 0) as u16 as i16 as i32 as u32),
            "S_OR_B32" | "S_AND_B32" | "S_ADD_U32" | "S_LSHL_B32" => {
                let (x, y) = (self.u(i.src(7, 0))?, self.u(i.src(15, 8))?);
                match i.name {
                    "S_OR_B32" => format!("({x} | {y})"),
                    "S_AND_B32" => format!("({x} & {y})"),
                    "S_ADD_U32" => format!("({x} + {y})"),
                    _ => format!("({x} << ({y} & 31u))"),
                }
            }
            n => return err(format!("{n} into M0 is not written yet")),
        };
        self.line(format!("m0 = {e};"));
        Ok(())
    }

    pub(super) fn mesh_point(&mut self) {
        if self.depth == 0 && self.ngg.alloc_pending && self.mesh_wave_level() {
            let n = self.numthreads[0];
            self.line("GroupMemoryBarrierWithGroupSync();".into());
            self.ngg.lds_written = false;
            self.line(format!("bb_nv = min(bb_alloc & 0x3FFu, {n}u);"));
            self.line(format!("bb_np = min((bb_alloc >> 12) & 0x7FFu, {n}u);"));
            self.line("SetMeshOutputCounts(bb_nv, bb_np);".into());
            self.ngg.alloc_pending = false;
            self.ngg.alloc_done = true;
        }
    }

    fn mesh_ds(&mut self, i: &Instr) -> Result<(), Error> {
        if i.bits(17, 17) == 1 {
            return err(format!("{} on GDS is not written yet", i.name));
        }
        let (o0, o1, o16) = (i.bits(7, 0), i.bits(15, 8), i.bits(15, 0));
        let (addr, d0, d1, vdst) = (i.bits(39, 32), i.bits(47, 40), i.bits(55, 48), i.bits(63, 56));
        let a = self.vgpr(addr);
        let t = format!("t{}", i.at);
        let name = i.name;
        let write = name.starts_with("DS_WRITE");
        let read = name.starts_with("DS_READ");
        if !write && !read {
            return err(format!("{name} is not written yet"));
        }
        if matches!(name, "DS_WRITE_B8" | "DS_WRITE_B16") {
            let bits = if name == "DS_WRITE_B8" { 8 } else { 16 };
            let v = self.vgpr(d0);
            self.line(format!("bb_lds_stn({a} + {o16}u, {v}, {bits}u);"));
            self.ngg.lds_written = true;
            return Ok(());
        }
        let mut parts: Vec<(u32, u32)> = Vec::new();
        let read_bits = match name { "DS_READ_U8" | "DS_READ_I8" => 8, "DS_READ_U16" | "DS_READ_I16" => 16, _ => 32 };
        let words = |n: &str| -> u32 { if n.ends_with("B128") { 4 } else if n.ends_with("B96") { 3 } else if n.ends_with("B64") { 2 } else { 1 } };
        let body = name.trim_start_matches("DS_WRITE").trim_start_matches("DS_READ");
        match body {
            "_B32" | "_B64" | "_B96" | "_B128" => {
                let reg = if write { d0 } else { vdst };
                for k in 0..words(name) {
                    parts.push((o16 + 4 * k, reg + k));
                }
            }
            "2_B32" | "2ST64_B32" | "2_B64" | "2ST64_B64" => {
                let w = words(name);
                let scale = 4 * w * if body.contains("ST64") { 64 } else { 1 };
                if o0 == o1 {
                    return err(format!("{name} with equal offsets (one access) is not written yet"));
                }
                for (n, off) in [(0u32, o0), (1, o1)] {
                    let reg = if write { if n == 0 { d0 } else { d1 } } else { vdst + n * w };
                    for k in 0..w {
                        parts.push((off * scale + 4 * k, reg + k));
                    }
                }
            }
            "_U8" | "_I8" | "_U16" | "_I16" if read => parts.push((o16, vdst)),
            _ => return err(format!("{name} is not written yet")),
        }
        self.line(format!("uint {t} = {a};"));
        if write {
            for (off, reg) in &parts {
                let v = self.vgpr(*reg);
                self.line(format!("bb_lds_st({t} + {off}u, {v});"));
            }
            self.ngg.lds_written = true;
        } else {
            if self.ngg.lds_written {
                return err("an LDS read after an LDS write with no barrier between (ordering inside one console wave) is not written yet".into());
            }
            let loaded: Vec<String> = parts.iter().map(|(off, _)| {
                if read_bits == 32 {
                    format!("bb_lds_ld({t} + {off}u)")
                } else {
                    let value = format!("bb_lds_ldn({t} + {off}u, {read_bits}u)");
                    if matches!(name, "DS_READ_I8" | "DS_READ_I16") { format!("uint(int({value} << {}u) >> {}u)", 32 - read_bits, 32 - read_bits) } else { value }
                }
            }).collect();
            let names: Vec<String> = (0..parts.len()).map(|k| format!("{t}_{k}")).collect();
            for (n, l) in names.iter().zip(&loaded) {
                self.line(format!("uint {n} = {l};"));
            }
            let u = self.uniform.get(addr as usize).copied().unwrap_or(false);
            for ((_, reg), n) in parts.iter().zip(&names) {
                let v = self.vgpr(*reg);
                self.line(format!("{v} = {n};"));
                if let Some(x) = self.uniform.get_mut(*reg as usize) {
                    *x = u && (!self.masked || (*x && self.ex_uniform));
                }
            }
            self.cur_uniform = u;
        }
        Ok(())
    }

    pub(super) fn mesh_export(&mut self, i: &Instr) -> Result<(), Error> {
        let en = i.bits(3, 0);
        let target = i.bits(9, 4);
        let compr = i.bits(10, 10) == 1;
        let src: Vec<String> = (0..4).map(|k| i.bits(39 + 8 * k, 32 + 8 * k)).map(|n| format!("v{n}")).collect();
        for n in [32, 40, 48, 56] {
            self.vgprs = self.vgprs.max(i.bits(n + 7, n) + 1);
        }
        let comps: [String; 4] = if compr {
            [format!("f16tof32({} & 0xFFFFu)", src[0]), format!("f16tof32({} >> 16)", src[0]), format!("f16tof32({} & 0xFFFFu)", src[1]), format!("f16tof32({} >> 16)", src[1])]
        } else {
            [0, 1, 2, 3].map(|k| if en >> k & 1 == 1 { format!("asfloat({})", src[k]) } else { "0.0f".into() })
        };
        let v4 = format!("float4({}, {}, {}, {})", comps[0], comps[1], comps[2], comps[3]);
        let guard = if self.masked { "if (bb_ex) " } else { "" };
        match target {
            12 => self.line(format!("{guard}{{ bb_o_pos = {v4}; bb_wv = true; }}")),
            13 => {
                if self.ngg.info.clip | self.ngg.info.cull == 0 {
                    return err("a pos1 export with no clip or cull distance enabled in the packet is not written yet".into());
                }
                self.ngg.pos1 = true;
                self.line(format!("{guard}{{ bb_o_pos1 = {v4}; }}"));
            }
            32..=63 => {
                let k = target - 32;
                self.line(format!("{guard}{{ bb_o_p{k} = {v4}; }}"));
                self.params.insert(k, ["x", "y", "z", "w"].map(|c| format!("bb_o_p{k}.{c}")));
            }
            20 => {
                if en != 1 || compr {
                    return err(format!("a primitive export of channels {en:#x} (per-primitive data) is not written yet"));
                }
                self.line(format!("{guard}{{ bb_o_prim = {}; bb_wp = true; }}", src[0]));
            }
            t => return err(format!("Mesh export to target {t} is not written yet")),
        }
        Ok(())
    }

    pub(super) fn wave_info_sop2(&mut self, i: &Instr) -> Option<Result<(), Error>> {
        let (sa, sb) = (self.sval(i.src(7, 0)), self.sval(i.src(15, 8)));
        if !matches!(sa, S::WaveInfo) && !matches!(sb, S::WaveInfo) {
            return None;
        }
        Some((|| {
            let d = i.bits(22, 16);
            let w = "((bb_gidx / 64u) << 24)";
            let other = if matches!(sa, S::WaveInfo) { &sb } else { &sa };
            let e = match (i.name, other) {
                ("S_AND_B32", S::Const(c)) if c & !0x0F00_0000 == 0 => format!("({w} & {c}u)"),
                ("S_BFE_U32", S::Const(c)) if matches!(sa, S::WaveInfo) && (c & 31) >= 24 && (c & 31) + ((c >> 16) & 0x7F) <= 28 => format!("bb_bfe({w}, {}u, {}u)", c & 31, (c >> 16) & 0x7F),
                _ => return err(format!("{} on the merged wave info SGPR with {other:?} (only WaveInSubgroup [27:24] is written)", i.name)),
            };
            if d >= 106 {
                return err(format!("{} into special register {d} is not written yet", i.name));
            }
            self.line(format!("s{d} = {e};"));
            self.line(format!("scc = s{d} != 0u ? 1u : 0u;"));
            self.declare_s(d);
            Ok(())
        })())
    }

    pub(super) fn mesh_exec(&mut self, i: &Instr) -> Result<(), Error> {
        if let Some(n) = super::h36::watch() {
            eprintln!("watch +{:#x} {} s{n} = {:?}", i.at, i.name, self.s[n]);
        }
        let h40_mark = self.swrites.len();
        let h40 = self.h40_pre(i);
        let h44 = self.h44_pre(i);
        self.sync_exec();
        let lane0 = self.ngg.ex_lane0 && self.guards.is_empty() && self.allow.is_empty();
        let mode = (self.masked && !self.ngg.waterfall && self.lane0_sources(i).is_some()).then(|| if lane0 { None } else { Some(self.ngg.epoch) });
        if mode.is_some() {
            self.lane0_copy(i)?;
        }
        let moved = (self.h36_scalar_mov(i) && !self.ngg.waterfall).then(|| self.masked.then_some(self.ngg.epoch));
        self.ngg.inner = true;
        let r = self.exec(i);
        self.ngg.inner = false;
        r?;
        let h40_dests = self.mesh_dests(i);
        self.h40_post(h40, h40_mark, &h40_dests);
        self.h44_post(i, h44, h40_mark, &h40_dests);
        if i.name.starts_with("V_MBCNT") && super::h36::mbcnt_on() {
            for d in self.mesh_dests(i) {
                if let Some(u) = self.uniform.get_mut(d as usize) {
                    *u = false;
                }
            }
        }
        for d in self.mesh_dests(i) {
            match moved {
                Some(m) => {
                    self.ngg.moved.insert(d, m);
                }
                None => {
                    self.ngg.moved.remove(&d);
                }
            }
        }
        for d in self.mesh_dests(i) {
            match mode {
                Some(m) => {
                    self.ngg.first.insert(d, m);
                }
                None => {
                    self.ngg.first.remove(&d);
                }
            }
        }
        self.sync_exec();
        Ok(())
    }

    fn sync_exec(&mut self) {
        let key = (self.masked, if self.masked { self.ex_id } else { None }, self.guards.len(), self.allow.len());
        if key != self.ngg.ex_key {
            self.ngg.epoch = fresh();
            self.ngg.ex_key = key;
        }
        self.ngg.ex_lane0 = self.masked && self.ex_id.is_some_and(|e| self.ngg.lane0_masks.contains(&e));
    }

    pub(super) fn h36_wave_level(&self) -> bool {
        self.mesh_wave_level()
    }

    fn mesh_wave_level(&self) -> bool {
        self.guards.is_empty() && self.allow.is_empty() && self.discarding == 0 && !self.divergent_here()
    }

    pub(super) fn mesh_dests(&self, i: &Instr) -> Vec<u32> {
        if matches!(i.name, "V_READFIRSTLANE_B32" | "V_READLANE_B32") && !super::h36::off() {
            return Vec::new();
        }
        if i.format == Format::Ds && i.name.starts_with("DS_READ") {
            let n = if i.name.ends_with("B128") || i.name.starts_with("DS_READ2_B64") || i.name.starts_with("DS_READ2ST64_B64") { 4 } else if i.name.ends_with("B96") { 3 } else if i.name.ends_with("B64") || i.name.starts_with("DS_READ2") { 2 } else { 1 };
            return (0..n).map(|k| i.bits(63, 56) + k).collect();
        }
        self.vgpr_dests(i)
    }

    fn lane0_sources(&self, i: &Instr) -> Option<Vec<u32>> {
        let known = |n: u32| self.uniform.get(n as usize).copied().unwrap_or(false) || self.ngg.valid(n, self.masked);
        let v = |o: Operand| match o {
            Operand::Vgpr(n) => Some(n as u32),
            _ => None,
        };
        let mut srcs = Vec::new();
        match i.format {
            Format::Vop1 | Format::Vop2 if !matches!(i.bits(8, 0), 249 | 250) => {
                srcs.extend(v(i.src(8, 0)));
                if i.format == Format::Vop2 {
                    srcs.push(i.bits(16, 9));
                }
            }
            Format::Vop3a | Format::Vop3b if i.op >= 256 => {
                srcs.extend([v(i.src(40, 32)), v(i.src(49, 41)), v(i.src(58, 50))].into_iter().flatten());
            }
            Format::Ds if i.name.starts_with("DS_READ") => srcs.push(i.bits(39, 32)),
            Format::Mubuf | Format::Mtbuf if self.ngg.loads_copy && i.name.starts_with("BUFFER_LOAD") => {
                srcs.extend(super::h36::load_address(i));
                if !srcs.iter().all(|&n| self.h36_address_known(n)) {
                    return None;
                }
            }
            _ => return None,
        }
        if i.name == "V_CNDMASK_B32" || i.name.contains("_CO_CI_") || i.name.contains("MAC") || i.name.starts_with("V_READ") || i.name.starts_with("V_WRITELANE") {
            return None;
        }
        srcs.iter().all(|&n| known(n)).then_some(srcs)
    }

    fn lane0_copy(&mut self, i: &Instr) -> Result<(), Error> {
        let Some(srcs) = self.lane0_sources(i) else { return Ok(()) };
        let dests = self.mesh_dests(i);
        let mut regs: Vec<u32> = srcs.iter().chain(&dests).copied().collect();
        regs.sort();
        regs.dedup();
        let keep = (self.s.clone(), self.uniform.clone(), self.masked, self.ex_uniform, self.scc_bad, self.cur_uniform, self.ngg.lds_written);
        self.line("{".into());
        for &n in &regs {
            let val = if (self.uniform.get(n as usize).copied().unwrap_or(false) && !self.h36_copy_first(i, n)) || !self.ngg.valid(n, self.masked) { format!("v{n}") } else { format!("bb_l0_v{n}") };
            self.line(format!("uint bb_q{n} = {val};"));
        }
        self.line("{".into());
        for &n in &regs {
            self.vgprs = self.vgprs.max(n + 1);
            self.line(format!("uint v{n} = bb_q{n};"));
        }
        self.masked = false;
        self.ngg.inner_copy = true;
        let r = self.step(i);
        self.ngg.inner_copy = false;
        (self.s, self.uniform, self.masked, self.ex_uniform, self.scc_bad, self.cur_uniform, self.ngg.lds_written) = keep;
        r?;
        for &d in &dests {
            self.line(format!("bb_l0_v{d} = v{d};"));
            self.ngg.l0_used.insert(d);
        }
        self.line("}".into());
        self.line("}".into());
        Ok(())
    }

    pub(super) fn mesh_diamond(&mut self, code: &[Instr], index: &super::At, k: usize, t: usize, j: usize, cond: &str) -> Result<bool, Error> {
        let one = |lo: usize, hi: usize| -> Option<usize> {
            let bars: Vec<usize> = (lo..hi).filter(|&x| code[x].name == "S_BARRIER").collect();
            let &[b] = bars.as_slice() else { return None };
            let crossed = (lo..hi).any(|x| super::is_branch(code[x].name) && super::branch_target(index, &code[x]).is_some_and(|to| (x < b && to > b) || (x > b && to <= b)));
            (!crossed).then_some(b)
        };
        if t < k + 2 || j <= t {
            return Ok(false);
        }
        let (Some(b1), Some(b2)) = (one(k + 1, t - 1), one(t, j)) else { return Ok(false) };
        self.h44_split(code, index, k, t, j, b1, b2);
        let at = code[k].at;
        let falls = |f: super::Flow| -> Result<(), Error> {
            match f {
                super::Flow::Falls => Ok(()),
                _ => err(format!("+{at:#x}: an arm of an if/else split at its barrier that does not fall through is not written yet")),
            }
        };
        let c = format!("bb_c{at}");
        self.line(format!("bool {c} = {cond};"));
        let entry = self.path();
        self.depth += 1;
        self.line(format!("if ({c}) {{"));
        let f = self.block(code, index, k + 1, b1)?;
        falls(f)?;
        let mut then1 = self.path();
        self.set_path(&entry);
        self.line("} else {".into());
        let f = self.block(code, index, t, b2)?;
        falls(f)?;
        let mut else1 = self.path();
        self.line("}".into());
        self.depth -= 1;
        self.set_path(&else1);
        if !self.mesh_wave_level() {
            return err(format!("+{:#x} S_BARRIER: an S_BARRIER inside a branch (other than once in each arm of an if/else) is not written yet", code[b2].at));
        }
        self.set_path(&then1);
        self.exec(&code[b1]).map_err(|e| Error(format!("+{:#x} S_BARRIER: {}", code[b1].at, e.0)))?;
        then1.ngg.0.lds_written = false;
        else1.ngg.0.lds_written = false;
        self.depth += 1;
        self.set_path(&then1);
        self.line(format!("if ({c}) {{"));
        let f = self.block(code, index, b1 + 1, t - 1)?;
        falls(f)?;
        let then_at = self.body.len();
        let then2 = self.path();
        self.set_path(&else1);
        self.line("} else {".into());
        let f = self.block(code, index, b2 + 1, j)?;
        falls(f)?;
        let else2 = self.path();
        let h44 = (then2.ngg.0.h44.clone(), else2.ngg.0.h44.clone());
        let (_, fix, after) = self.join_n(&[then2, else2], None, None, u32::MAX)?;
        self.h44_split_end(&h44.0, &h44.1);
        if !fix[0].is_empty() {
            let text: String = fix[0].iter().map(|l| format!("    {l}\n")).collect();
            self.body.insert_str(then_at, &text);
        }
        for l in &fix[1] {
            self.line(l.clone());
        }
        self.line("}".into());
        for l in after {
            self.line(l);
        }
        self.depth -= 1;
        Ok(true)
    }
}

impl Translation {
    pub fn hlsl_mesh(&self, ps: &Translation) -> Result<(String, String), String> {
        if self.stage != Stage::Mesh || ps.stage != Stage::Pixel {
            return Err("hlsl_mesh takes a mesh shader and a pixel shader".into());
        }
        let count = self.attributes.iter().chain(&ps.attributes).map(|a| a + 1).max().unwrap_or(0);
        let halves = ps.halves();
        let iface: Iface = (0..count).map(|a| (a, ps.linear.contains(&a), ps.flat.contains(&a), halves.contains(&a))).filter(|e| e.1 || e.2 || e.3).collect();
        let full = self.hlsl_with(count, &halves);
        let at = full.find(MESH_MARK).ok_or("the mesh HLSL has no stage part")?;
        let mut ms = full[..at].to_string();
        self.mesh_hlsl(&mut ms, &iface)?;
        let mut psh = ps.hlsl_with(count, &halves);
        let a = psh.find("struct PsIn {").ok_or("the pixel HLSL has no input struct")?;
        let b = a + psh[a..].find("\n};\n").ok_or("the pixel HLSL's input struct has no end")? + 4;
        psh.replace_range(a..b, &io_struct("PsIn", &iface, None));
        Ok((ms, psh))
    }

    pub fn hlsl_mesh_depth(&self) -> Result<String, String> {
        if self.stage != Stage::Mesh {
            return Err("hlsl_mesh_depth takes a mesh shader".into());
        }
        let full = self.hlsl_with(0, &[]);
        let at = full.find(MESH_MARK).ok_or("the mesh HLSL has no stage part")?;
        let mut ms = full[..at].to_string();
        self.mesh_hlsl(&mut ms, &Vec::new())?;
        Ok(ms)
    }

    pub fn no_pixel_shader() -> Translation {
        Translation {
            stage: Stage::Pixel,
            resources: Vec::new(),
            exprs: Vec::new(),
            attributes: Vec::new(),
            targets: Vec::new(),
            decl: String::new(),
            regs: String::new(),
            body: String::new(),
            position: None,
            params: Default::default(),
            outputs: Default::default(),
            numthreads: [1, 1, 1],
            tid_count: 0,
            halves: Default::default(),
            linear: Vec::new(),
            flat: Vec::new(),
            ngg: None,
            user_dwords: 0,
            sys: Default::default(),
            lds_dwords: 0,
            desc_words: Vec::new(),
            word_reads: Default::default(),
            runs: 0,
            wave_lanes: false,
            device_store_fence: false,
        }
    }

    pub(super) fn mesh_stage(&self, h: &mut String, count: u32, halves: &[u32]) {
        let iface: Iface = (0..count).map(|a| (a, true, true, halves.contains(&a))).collect();
        if let Err(e) = self.mesh_hlsl(h, &iface) {
            let _ = writeln!(h, "#error \"{e}\"");
        }
    }

    fn mesh_hlsl(&self, h: &mut String, iface: &Iface) -> Result<(), String> {
        let Some(m) = &self.ngg else { return Err("not a mesh translation".into()) };
        let info = m.info;
        let n = self.numthreads[0];
        h.push_str(MESH_MARK);
        let words = (info.lds / 4).max(1);
        let _ = writeln!(h, "groupshared uint bb_lds[{words}];\ngroupshared uint bb_alloc;");
        let _ = writeln!(h, "groupshared uint bb_h36_x[{}];", n.div_ceil(64).max(1));
        let _ = writeln!(h, "groupshared uint bb_h40_any[{n}];\ngroupshared uint bb_h40_val[{n}];");
        let _ = writeln!(h, "uint bb_lds_ld(uint a) {{ return a < {}u ? bb_lds[a >> 2] : 0u; }}", info.lds);
        let _ = writeln!(h, "void bb_lds_st(uint a, uint v) {{ if (a < {}u) bb_lds[a >> 2] = v; }}", info.lds);
        if self.body.contains("bb_lds_ldn(") {
            let _ = writeln!(h, "uint bb_lds_ldn(uint a, uint n) {{ return a < {}u && (a & (n / 8u - 1u)) == 0u ? (bb_lds[a >> 2] >> ((a & 3u) * 8u)) & ((1u << n) - 1u) : 0u; }}", info.lds);
        }
        if self.body.contains("bb_lds_stn(") {
            let _ = writeln!(h, "void bb_lds_stn(uint a, uint v, uint n) {{ if (a >= {}u || (a & (n / 8u - 1u)) != 0u) return; uint s = (a & 3u) * 8u, m = ((1u << n) - 1u) << s, o = bb_lds[a >> 2]; [loop] for (;;) {{ uint p; InterlockedCompareExchange(bb_lds[a >> 2], o, (o & ~m) | ((v << s) & m), p); if (p == o) break; o = p; }} }}", info.lds);
        }
        let clip: Vec<usize> = (0..4).filter(|k| info.clip >> k & 1 == 1).collect();
        let cull: Vec<usize> = (0..4).filter(|k| info.cull >> k & 1 == 1).collect();
        let extra = m.pos1 && !(clip.is_empty() && cull.is_empty());
        h.push_str(&io_struct("MsOut", iface, extra.then_some((clip.len(), cull.len()))));
        let per_vertex = 16 * (1 + iface.iter().map(|e| e.1 as u32 + e.2 as u32 + 2 * e.3 as u32).sum::<u32>()) + if extra { 4 * (clip.len() + cull.len()) as u32 } else { 0 };
        if per_vertex * n + 16 * n > 32768 {
            return Err(format!("mesh outputs of {per_vertex} bytes per vertex x {n} (more than the PC's 32 KB) are not written yet"));
        }
        let _ = writeln!(h, "struct MsPrim {{\n    bool cull : SV_CullPrimitive;\n}};");
        let (topo, idx) = if info.topology == 1 { ("line", "uint2") } else { ("triangle", "uint3") };
        let _ = writeln!(
            h,
            "[outputtopology(\"{topo}\")]\n[numthreads({n}, 1, 1)]\nvoid main(uint3 bb_gid : SV_GroupID, uint bb_gidx : SV_GroupIndex, out vertices MsOut bb_verts[{n}], out indices {idx} bb_tris[{n}], out primitives MsPrim bb_prims[{n}]) {{\n{}{}    uint m0 = 0u;",
            self.decl, self.regs
        );
        let _ = writeln!(h, "    uint bb_nv = 0u, bb_np = 0u, bb_o_prim = 0u;\n    bool bb_wv = false, bb_wp = false;\n    float4 bb_o_pos = float4(0.0f, 0.0f, 0.0f, 1.0f), bb_o_pos1 = float4(0.0f, 0.0f, 0.0f, 0.0f);");
        for k in self.params.keys() {
            let _ = writeln!(h, "    float4 bb_o_p{k} = float4(0.0f, 0.0f, 0.0f, 0.0f);");
        }
        for v in &m.l0 {
            let _ = writeln!(h, "    uint bb_l0_v{v} = 0u;");
        }
        let _ = writeln!(h, "    v5 = (bb_gid.x + bb_base_vertex) * {}u;", info.group);
        h.push_str(&self.body);
        let _ = writeln!(h, "    if (bb_wv && bb_gidx < bb_nv) {{\n        MsOut o = (MsOut)0;\n        o.pos = bb_o_pos;");
        for &(a, lin, flat, half) in iface {
            let val = if self.params.contains_key(&a) { format!("bb_o_p{a}") } else { "float4(0.0f, 0.0f, 0.0f, 0.0f)".into() };
            if lin {
                let _ = writeln!(h, "        o.a{a} = {val};");
            }
            if flat {
                let _ = writeln!(h, "        o.f{a} = {val};");
            }
            if half {
                let _ = writeln!(h, "        o.l{a} = f16tof32(asuint({val}) & 0xFFFFu);\n        o.u{a} = f16tof32(asuint({val}) >> 16);");
            }
        }
        if extra {
            let comp = |k: usize| ['x', 'y', 'z', 'w'][k];
            if !clip.is_empty() {
                let v: Vec<String> = clip.iter().map(|&k| format!("bb_o_pos1.{}", comp(k))).collect();
                let _ = writeln!(h, "        o.bb_clip = float{}({});", clip.len(), v.join(", "));
            }
            if !cull.is_empty() {
                let v: Vec<String> = cull.iter().map(|&k| format!("bb_o_pos1.{}", comp(k))).collect();
                let _ = writeln!(h, "        o.bb_cull = float{}({});", cull.len(), v.join(", "));
            }
        }
        let _ = writeln!(h, "        bb_verts[bb_gidx] = o;\n    }}");
        let comps = if info.topology == 1 { 2 } else { 3 };
        let ids: Vec<String> = (0..comps).map(|k| format!("((bb_o_prim >> {}u) & 0x3FFu)", 10 * k)).collect();
        let _ = writeln!(h, "    if (bb_wp && bb_gidx < bb_np) {{\n        {idx} t = {idx}({});\n        bb_tris[bb_gidx] = t;", ids.join(", "));
        let over: Vec<String> = (0..comps).map(|k| format!("t[{k}] >= bb_nv")).collect();
        let _ = writeln!(h, "        MsPrim p;\n        p.cull = (bb_o_prim >> 31) != 0u || {};\n        bb_prims[bb_gidx] = p;\n    }}\n}}", over.join(" || "));
        Ok(())
    }
}

const MESH_MARK: &str = "// mesh stage\n";

fn io_struct(name: &str, iface: &Iface, extra: Option<(usize, usize)>) -> String {
    let mut h = format!("struct {name} {{\n    float4 pos : SV_Position;\n");
    for &(a, lin, flat, half) in iface {
        if lin {
            let _ = writeln!(h, "    float4 a{a} : A{a};");
        }
        if flat {
            let _ = writeln!(h, "    nointerpolation float4 f{a} : F{a};");
        }
        if half {
            let _ = writeln!(h, "    float4 l{a} : L{a};\n    float4 u{a} : U{a};");
        }
    }
    if let Some((clip, cull)) = extra {
        if clip > 0 {
            let _ = writeln!(h, "    float{clip} bb_clip : SV_ClipDistance0;");
        }
        if cull > 0 {
            let _ = writeln!(h, "    float{cull} bb_cull : SV_CullDistance0;");
        }
    }
    h.push_str("};\n");
    h
}

pub(super) fn out(tx: &Tx) -> Option<NggOut> {
    (tx.stage == Stage::Mesh).then(|| NggOut { info: tx.ngg.info, l0: tx.ngg.l0_used.iter().copied().collect(), pos1: tx.ngg.pos1 })
}

#[cfg(test)]
mod tests {
    use super::MeshInfo;
    use crate::translate::{Stage, translate, translate_mesh};

    fn probe_packet() -> Vec<u32> {
        let mut w = vec![0u32; 118];
        for (k, v) in [(17, u32::MAX), (25, 0x9001a), (28, 0x20040080), (29, 0x80), (30, 0x80), (34, 2), (59, 0), (60, 0x80000), (61, 0x201a46), (67, 0x700794), (72, u32::MAX), (81, u32::MAX), (107, u32::MAX)] {
            w[k] = v;
        }
        for k in 73..81 {
            w[k] = 0x8000_0000;
        }
        w
    }

    #[test]
    fn mesh_packet_fields_are_where_the_serializer_put_them() {
        let mut w = probe_packet();
        assert_eq!(MeshInfo::from_packet(&w), Ok(MeshInfo { group: 128, lds: 512, clip: 0, cull: 0, topology: 2 }));
        w[25] = 0x81001a;
        w[29] = 3;
        w[34] = 1;
        w[59] = 0x400201;
        assert_eq!(MeshInfo::from_packet(&w), Ok(MeshInfo { group: 3, lds: 8192, clip: 1, cull: 2, topology: 1 }));
        w[59] = 0x40000f;
        assert_eq!(MeshInfo::from_packet(&w).unwrap().clip, 0xF);
        w[81] = 0;
        assert!(MeshInfo::from_packet(&w).is_err());
    }

    #[test]
    fn ds_opcodes_follow_the_reference_disassembly() {
        let code: Vec<u8> = [0xD834_1100u32, 0x0000_0A0A, 0xD8DC_0302, 0x1500_0008, 0xBF81_0000].iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&code).unwrap();
        assert_eq!(ins.iter().map(|i| i.name).collect::<Vec<_>>(), ["DS_WRITE_B32", "DS_READ2_B32", "S_ENDPGM"]);
    }

    #[test]
    fn a_minimal_mesh_shader_translates_and_compiles() {
        let words = |w: &[u32]| -> Vec<u8> { w.iter().flat_map(|x| x.to_le_bytes()).collect() };
        let ms = crate::decode::decode(&words(&[0xB07C_1001, 0xBF90_0009, 0xF800_08CF, 0x0302_0100, 0xF800_0941, 0x0000_0004, 0xBF81_0000])).unwrap();
        let info = MeshInfo::from_packet(&probe_packet()).unwrap();
        let ms = translate_mesh(&ms, &[], &info).unwrap_or_else(|e| panic!("{}", e.0));
        let ps = crate::decode::decode(&words(&[0xF800_180F, 0x0302_0100, 0xBF81_0000])).unwrap();
        let ps = translate(Stage::Pixel, &ps, &[]).unwrap_or_else(|e| panic!("{}", e.0));
        let (m, p) = ms.hlsl_mesh(&ps).unwrap();
        assert!(m.contains("SetMeshOutputCounts(bb_nv, bb_np);") && m.contains("[numthreads(128, 1, 1)]"), "{m}");
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        for (text, profile) in [(m, "ms_6_6"), (p, "ps_6_6")] {
            let file = std::env::temp_dir().join(format!("bb_ngg_test.{profile}.hlsl"));
            std::fs::write(&file, &text).unwrap();
            let out = std::process::Command::new(dxc).args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
            assert!(out.status.success(), "{profile}: {}\n{text}", String::from_utf8_lossy(&out.stderr));
        }
    }
}
