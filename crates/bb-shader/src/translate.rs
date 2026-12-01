
use crate::decode::{Format, Instr, Operand};
use std::collections::BTreeMap;
use std::fmt::Write;

#[path = "predication.rs"]
mod predication;

#[path = "ngg.rs"]
mod ngg;
pub use ngg::{MeshInfo, translate_mesh};

#[path = "wave.rs"]
mod wave;
pub use wave::{lane_bad, lane_decls, lane_prologue, packet_ps_wave32};

#[path = "lds_counter.rs"]
mod lds_counter;

#[path = "h4.rs"]
mod h4;
pub use h4::with_code;
#[path = "h6.rs"]
mod h6;
#[path = "h10.rs"]
mod h10;
pub use h6::{d16_sample_enabled, with_d16_sample};
#[path = "h9.rs"]
mod h9;
#[path = "h13.rs"]
mod h13;
#[path = "h15.rs"]
mod h15;
#[path = "h18.rs"]
mod h18;
#[path = "h20.rs"]
mod h20;
#[path = "h23.rs"]
mod h23;
#[path = "h24.rs"]
mod h24;

#[path = "h19.rs"]
mod h19;

#[path = "h25.rs"]
mod h25;

#[path = "h26.rs"]
mod h26;

#[path = "h33.rs"]
mod h33;

#[path = "h35.rs"]
mod h35;
#[path = "h41.rs"]
mod h41;
#[path = "h34.rs"]
mod h34;
#[path = "h36.rs"]
mod h36;
#[path = "h40.rs"]
mod h40;

#[path = "h30.rs"]
pub mod h30;
#[path = "h32.rs"]
pub mod h32;
#[path = "h37.rs"]
pub mod h37;
#[path = "h39.rs"]
mod h39;
#[path = "h43.rs"]
pub mod h43;
#[path = "h47.rs"]
mod h47;
#[path = "h45.rs"]
pub mod h45;
#[path = "h46.rs"]
mod h46;
#[path = "h44.rs"]
mod h44;
#[path = "h54.rs"]
mod h54;
#[path = "h58.rs"]
pub mod h58;
#[path = "h57.rs"]
mod h57;
#[path = "h59.rs"]
pub mod h59;
#[path = "h60.rs"]
mod h60;
#[path = "h61.rs"]
mod h61;
#[path = "h63.rs"]
mod h63;
#[path = "h64.rs"]
pub mod h64;
#[path = "h65.rs"]
mod h65;
#[path = "h70.rs"]
mod h70;
#[path = "mask_projection.rs"]
mod mask_projection;
#[path = "h68.rs"]
mod h68;
#[path = "h71.rs"]
mod h71;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Pixel,
    Compute,
    Mesh,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Resource {
    TableBuffer { user: u8, offset: u32, index: Index },
    TableTexture { user: u8, offset: u32, index: Index, dim: u32, d16: bool },
    TableTextureGather { user: u8, offset: u32, index: Index },
    VertexBuffer { slot: u32 },
    StaticSampler([u32; 4]),
    TableImage { user: u8, offset: u32, dim: u32, uav: bool, index: Index, d16: bool },
    TableSampler { user: u8, offset: u32, index: Index },
    RootBuffer { user: u8 },
    TableRwBuffer { user: u8, offset: u32, index: Index },
    TableTyped { user: u8, offset: u32, index: Index },
    TableRwTyped { user: u8, offset: u32, index: Index, stores: u16 },
    RootRwBuffer { user: u8 },
    TableImageAtomic { user: u8, offset: u32, dim: u32, index: Index, wide: bool },
    StaticSamplerCmp([u32; 4]),
    TableSamplerCmp { user: u8, offset: u32, index: Index },
    TableWords { user: u8, offset: u32, index: Index },
    RootAccelStruct { user: u8 },
    TableAccelStruct { user: u8, offset: u32, index: Index },
}

impl Resource {
    pub fn table_index(&self) -> Option<&Index> {
        match self {
            Resource::TableBuffer { index, .. }
            | Resource::TableTexture { index, .. }
            | Resource::TableTextureGather { index, .. }
            | Resource::TableImage { index, .. }
            | Resource::TableSampler { index, .. }
            | Resource::TableRwBuffer { index, .. }
            | Resource::TableTyped { index, .. }
            | Resource::TableRwTyped { index, .. }
            | Resource::TableImageAtomic { index, .. }
            | Resource::TableSamplerCmp { index, .. }
            | Resource::TableWords { index, .. }
            | Resource::TableAccelStruct { index, .. } => Some(index),
            _ => None,
        }
    }

    pub fn is_dynamic(&self) -> bool {
        self.table_index().is_some_and(is_run)
    }

    pub fn is_sampler(&self) -> bool {
        matches!(self, Resource::StaticSampler(_) | Resource::TableSampler { .. } | Resource::StaticSamplerCmp(_) | Resource::TableSamplerCmp { .. })
    }

    fn is_uav(&self) -> bool {
        matches!(self, Resource::RootRwBuffer { .. } | Resource::TableRwBuffer { .. } | Resource::TableRwTyped { .. } | Resource::TableImage { uav: true, .. } | Resource::TableImageAtomic { .. })
    }
}

pub type Index = Option<(Src, u32)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    User(u8),
    Buffer { res: u16, offset: u32, by: Option<(u8, u32)> },
    BufferSize(u16),
    Expr(u16),
    Run(u16),
    DescWord(u16),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DescWord {
    pub user: u8,
    pub offset: u32,
    pub index: Index,
    pub word: u8,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WordReads {
    pub bits: [u32; 8],
    pub zero: Vec<(u8, u32)>,
}

pub fn is_run(index: &Index) -> bool {
    matches!(index, Some((Src::Run(_), _)))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Const(u32),
    Src(Src),
    Load { res: u16, offset: Box<Expr> },
    LoadOr { res: u16, offset: Box<Expr>, previous: Box<Expr> },
    Op(&'static str, Box<Expr>, Box<Expr>),
}

impl Expr {
    pub fn eval(&self, leaf: &mut dyn FnMut(Src) -> Result<u32, String>, load: &mut dyn FnMut(u16, u32) -> Result<u32, String>) -> Result<u32, String> {
        Ok(match self {
            Expr::Const(c) => *c,
            Expr::Src(s) => leaf(*s)?,
            Expr::Load { res, offset } => {
                let o = offset.eval(leaf, load)?;
                load(*res, o)?
            }
            Expr::LoadOr { res, offset, previous } => {
                let o = offset.eval(leaf, load)?;
                let size = leaf(Src::BufferSize(*res))?;
                if size >= 4 && o <= size - 4 {
                    load(*res, o)?
                } else {
                    previous.eval(leaf, load)?
                }
            }
            Expr::Op(op, a, b) => {
                let (x, y) = (a.eval(leaf, load)?, b.eval(leaf, load)?);
                match *op {
                    "add" => x.wrapping_add(y),
                    "sub" => x.wrapping_sub(y),
                    "mul" => x.wrapping_mul(y),
                    "shl" => x.wrapping_shl(y & 31),
                    "shr" => x.wrapping_shr(y & 31),
                    "ashr" => ((x as i32) >> (y & 31)) as u32,
                    "and" => x & y,
                    "or" => x | y,
                    "xor" => x ^ y,
                    "min_u" => x.min(y),
                    "max_u" => x.max(y),
                    "min_i" => (x as i32).min(y as i32) as u32,
                    "max_i" => (x as i32).max(y as i32) as u32,
                    "bfe_u" | "bfe_i" => {
                        let (o, w) = (y & 31, (y >> 16) & 0x7F);
                        if w == 0 {
                            0
                        } else if *op == "bfe_u" {
                            if w >= 32 { x >> o } else { (x >> o) & ((1u32 << w) - 1) }
                        } else {
                            let w = w.min(32);
                            let sh = 32 - (w + o).min(32);
                            (((x << sh) as i32) >> (32 - w)) as u32
                        }
                    }
                    o => return Err(format!("draw-time operation {o} is not written yet")),
                }
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
enum S {
    Unknown,
    Uninit,
    Const(u32),
    User(u8),
    VbTable(bool),
    Table(u8),
    Desc { table: Box<S>, offset: u32, i: u8, index: Index },
    Lin { src: Src, mul: u32, add: u32 },
    Value,
    DescDerived,
    Mask(u32),
    MaskHi(u32),
    Group(u8),
    UserOr { k: u8, c: u32 },
    RootTable(bool),
    TgSize,
    WaveInfo,
    Diverged,
    Pc(u32),
    PcHi(u32),
}

#[derive(Debug)]
pub struct Error(pub String);

pub struct Translation {
    pub stage: Stage,
    pub resources: Vec<Resource>,
    pub user_dwords: u32,
    pub exprs: Vec<Expr>,
    pub attributes: Vec<u32>,
    pub targets: Vec<u32>,
    decl: String,
    regs: String,
    body: String,
    position: Option<[String; 4]>,
    params: BTreeMap<u32, [String; 4]>,
    outputs: BTreeMap<u32, [String; 4]>,
    numthreads: [u32; 3],
    tid_count: u32,
    halves: std::collections::BTreeSet<u32>,
    pub linear: Vec<u32>,
    pub flat: Vec<u32>,
    ngg: Option<ngg::NggOut>,
    sys: SysOut,
    lds_dwords: u32,
    pub desc_words: Vec<DescWord>,
    pub word_reads: BTreeMap<usize, WordReads>,
    pub runs: u32,
    wave_lanes: bool,
    device_store_fence: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exports {
    pub vs_out_cntl: u32,
    pub z_format: u32,
    pub db_shader_control: u32,
    pub ps_input_ena: Option<u32>,
}

pub fn packet_exports(w: &[u32]) -> Option<Exports> {
    if packet_legacy(w) {
        return Some(Exports { vs_out_cntl: w[38], z_format: w[24], db_shader_control: w[26], ps_input_ena: Some(w[22]) });
    }
    if (116..=130).contains(&w.len()) && w[81] == u32::MAX {
        return Some(Exports { vs_out_cntl: w[59], z_format: w[45], db_shader_control: w[47], ps_input_ena: Some(w[43]) });
    }
    None
}

pub fn packet_legacy(w: &[u32]) -> bool {
    (95..=105).contains(&w.len()) && w[1] == 4 && w[29] == 0x0602_01BC && w[86] == u32::MAX
}

#[derive(Clone, Debug, Default)]
struct SysOut {
    clip: Vec<String>,
    cull: Vec<String>,
    layer: Option<String>,
    viewport: Option<String>,
    depth: Option<(String, &'static str)>,
    stencil: Option<String>,
}

#[derive(Clone)]
struct Tx {
    stage: Stage,
    s: Vec<S>,
    body: String,
    resources: Vec<Resource>,
    exprs: Vec<Expr>,
    vgprs: u32,
    sgprs_used: u32,
    params: BTreeMap<u32, [String; 4]>,
    position: Option<[String; 4]>,
    linear: BTreeMap<u32, ()>,
    flat: BTreeMap<u32, ()>,
    targets: BTreeMap<u32, [String; 4]>,
    p1: BTreeMap<u8, (u32, u32)>,
    p1h: BTreeMap<u32, (u32, u32, u32)>,
    halves: std::collections::BTreeSet<u32>,
    user_dwords: u32,
    masks: Vec<bool>,
    uniform: Vec<bool>,
    h30: h30::Entry,
    h43: h43::Entry,
    numthreads: [u32; 3],
    group_sgprs: Vec<u32>,
    tid_count: u32,
    user_base: u8,
    depth: u32,
    cur_uniform: bool,
    rename: Vec<(u32, String)>,
    masked: bool,
    ex_uniform: bool,
    all_lanes: Vec<bool>,
    scc_bad: bool,
    wrapping: bool,
    inputs: Option<Vec<VertexInput>>,
    f16_rtz: Option<bool>,
    wave32: bool,
    ngg: ngg::NggState,
    exports: Option<Exports>,
    pos_extra: BTreeMap<u32, (u32, [String; 4])>,
    mrtz: Option<(u32, [String; 4])>,
    sys: SysOut,
    lds_bytes: u32,
    lds_used: bool,
    mfacts: Vec<MaskFacts>,
    mdef: Vec<MDef>,
    ex_id: Option<u32>,
    ex_poison: bool,
    scc_mask: Option<u32>,
    swrites: Vec<u32>,
    guards: Vec<u32>,
    loops: Vec<LoopCx>,
    allow: Vec<(usize, u32)>,
    skip_marks: BTreeMap<usize, SkipMark>,
    ex_none_scc: Option<u32>,
    discarding: u32,
    div_depth: u32,
    nonempty: Vec<u32>,
    desc_words: Vec<DescWord>,
    word_reads: BTreeMap<usize, WordReads>,
    runs: Vec<usize>,
    scc_live: std::collections::HashSet<usize>,
    branch_targets: std::collections::HashSet<usize>,
    skip_insns: std::collections::HashSet<usize>,
    wave_lanes: bool,
    lane_vgprs: BTreeMap<u32, u32>,
    slots: BTreeMap<(u32, u32), u32>,
    wave_branches: bool,
    h4: h4::H4,
    h46_stores: Vec<usize>,
    device_store_fence: bool,
    wrap_at: usize,
    h6: bool,
    h9: h9::H9,
    h23: h23::H23,
    h24: h24::H24,
    h25: Vec<h25::Read>,
    h26: h26::H26,
    h33: h33::H33,
    h35: h35::H35,
    h34: h34::H34,
    h40: h40::H40,
    h44: h44::H44,
    h41: h41::H41,
    h45: h45::H45,
    h54: h54::H54,
    h57: h57::H57,
    h60: h60::H60,
    h65: h65::H65,
    h70: h70::H70,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct MaskFacts {
    within: Vec<u32>,
    none: bool,
    known: Option<u32>,
    split: Option<(u32, u32)>,
    quad: bool,
}

impl MaskFacts {
    fn none() -> MaskFacts {
        MaskFacts { within: Vec::new(), none: true, known: None, split: None, quad: false }
    }

    fn lies_within(&self, g: u32) -> bool {
        self.none || self.within.contains(&g)
    }

    fn known_of(a: Option<u32>, b: Option<u32>) -> Option<u32> {
        match (a, b) {
            (None, x) | (x, None) => x,
            (Some(g), Some(h)) => Some(if g == h { g } else { u32::MAX }),
        }
    }

    fn and(a: &MaskFacts, b: &MaskFacts) -> MaskFacts {
        if a.none || b.none {
            return MaskFacts::none();
        }
        let mut within: Vec<u32> = a.within.iter().chain(b.within.iter()).copied().collect();
        within.sort();
        within.dedup();
        let ka = a.known.filter(|g| !b.lies_within(*g));
        let kb = b.known.filter(|g| !a.lies_within(*g));
        MaskFacts { within, none: false, known: MaskFacts::known_of(ka, kb), split: None, quad: false }
    }

    fn or(a: &MaskFacts, b: &MaskFacts) -> MaskFacts {
        if a.none {
            return b.clone();
        }
        if b.none {
            return a.clone();
        }
        let within = a.within.iter().filter(|x| b.within.contains(x)).copied().collect();
        MaskFacts { within, none: false, known: MaskFacts::known_of(a.known, b.known), split: None, quad: false }
    }

    fn andn2(a: &MaskFacts, b: &MaskFacts) -> MaskFacts {
        if a.none {
            return MaskFacts::none();
        }
        let kb = b.known.filter(|g| !a.lies_within(*g));
        MaskFacts { within: a.within.clone(), none: false, known: MaskFacts::known_of(a.known, kb), split: None, quad: false }
    }

    fn orn2(a: &MaskFacts, b: &MaskFacts) -> MaskFacts {
        let ka = a.known.filter(|g| !b.lies_within(*g));
        MaskFacts { within: Vec::new(), none: false, known: MaskFacts::known_of(ka, b.known), split: None, quad: false }
    }

    fn other(a: &MaskFacts, b: &MaskFacts) -> MaskFacts {
        MaskFacts { within: Vec::new(), none: false, known: MaskFacts::known_of(a.known, b.known), split: None, quad: false }
    }
}

impl MaskFacts {
    fn joined(fs: &[MaskFacts], p: u32, cut: u32) -> MaskFacts {
        let live: Vec<&MaskFacts> = fs.iter().filter(|f| !f.none).collect();
        let known = fs.iter().fold(None, |k, f| MaskFacts::known_of(k, f.known));
        let Some(first) = live.first() else { return MaskFacts { within: Vec::new(), none: true, known, split: None, quad: false } };
        let within = first.within.iter().copied().filter(|x| *x < cut && *x != p && live.iter().all(|f| f.within.contains(x))).collect();
        MaskFacts { within, none: false, known, split: None, quad: false }
    }
}

#[derive(Clone, Debug, Default)]
struct LoopCx {
    latch: usize,
    depth: u32,
    out: String,
    exit: Option<usize>,
    breaks: Vec<(String, PathEnd)>,
    nbreaks: Vec<(String, PathEnd)>,
    divergent: bool,
    decisions: Vec<(u32, Option<u32>, Vec<Option<u32>>)>,
    first: Vec<Option<u32>>,
    inner: Vec<(usize, Vec<u32>, u32)>,
    guards_at: usize,
    div_at: u32,
    first_lanes: Vec<(usize, u32)>,
    once: Option<usize>,
}

struct LoopOut {
    normal: Option<PathEnd>,
    latch: PathEnd,
    phis: BTreeMap<usize, u32>,
    head: Vec<S>,
    head_ex: Option<u32>,
    entry: PathEnd,
}

#[derive(Clone, Debug, PartialEq)]
struct ExState {
    masked: bool,
    ex_uniform: bool,
    scc_bad: bool,
    ex_id: Option<u32>,
    ex_poison: bool,
    scc_mask: Option<u32>,
    allow: Vec<(usize, u32)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct PathEnd {
    s: Vec<S>,
    u: Vec<bool>,
    ex: ExState,
    rtz: Option<bool>,
    ngg: ngg::NggPath,
    h23: Vec<(u32, u32, u32)>,
    h54: h54::H54,
    h57: Vec<u32>,
    h60: h60::Tags,
}

impl Default for ExState {
    fn default() -> ExState {
        ExState { masked: false, ex_uniform: true, scc_bad: false, ex_id: None, ex_poison: false, scc_mask: None, allow: Vec::new() }
    }
}

enum Side {
    None,
    All,
    Id(u32),
    Other,
}

enum Cond {
    Uniform(String),
    Any { id: u32, if_some: bool },
}

#[derive(Clone, Debug)]
struct SkipMark {
    mark: usize,
    others: Vec<Vec<S>>,
    within: bool,
    first: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum MRef {
    None,
    All,
    Id(u32),
    Other,
}

#[derive(Clone, Debug, PartialEq)]
enum MDef {
    Opaque,
    Phi(Vec<MRef>),
    And(MRef, MRef),
    Or(MRef, MRef),
    AndNot(MRef, MRef),
}

enum Flow {
    Falls,
    Dead,
    Jumps(usize),
}

impl Flow {
    fn live(self, at: usize) -> Result<bool, Error> {
        match self {
            Flow::Falls => Ok(true),
            Flow::Dead => Ok(false),
            Flow::Jumps(_) => err(format!("+{at:#x}: a jump out of more than one loop is not written yet")),
        }
    }
}

enum Inner {
    Code(usize, usize),
    Loop(usize, usize, usize),
}

type At = std::collections::HashMap<usize, usize>;

fn is_branch(n: &str) -> bool {
    matches!(n, "S_BRANCH" | "S_CBRANCH_SCC0" | "S_CBRANCH_SCC1" | "S_CBRANCH_VCCZ" | "S_CBRANCH_VCCNZ" | "S_CBRANCH_EXECZ" | "S_CBRANCH_EXECNZ")
}

fn goes_to(code: &[Instr], index: &At, at: usize, j: usize) -> bool {
    let mut k = at;
    for _ in 0..4 {
        if k >= code.len() || code[k].name != "S_BRANCH" {
            return false;
        }
        match branch_target(index, &code[k]) {
            Some(t) if t == j => return true,
            Some(t) if t > k => k = t,
            _ => return false,
        }
    }
    false
}

fn branch_target(index: &At, i: &Instr) -> Option<usize> {
    let simm = (i.bits(15, 0) as u16) as i16 as i64;
    let at = i.at as i64 + 4 + simm * 4;
    index.get(&(at as usize)).copied()
}

fn has_branch_into(code: &[Instr], index: &At, lo: usize, hi: usize) -> bool {
    code.iter().any(|i| {
        is_branch(i.name) && branch_target(index, i).is_some_and(|target| lo < target && target < hi)
    })
}

fn branch_latches(code: &[Instr], index: &At, lo: usize, hi: usize) -> Result<Vec<Option<usize>>, Error> {
    if lo >= hi {
        return Ok(Vec::new());
    }
    if hi > code.len() {
        return err(format!("branch latch range {lo}..{hi} exceeds {} instructions", code.len()));
    }
    let mut latches = vec![None; hi - lo];
    for b in lo..hi {
        if is_branch(code[b].name) {
            if let Some(target) = branch_target(index, &code[b]).filter(|&target| (lo..hi).contains(&target) && target <= b) {
                latches[target - lo] = Some(b);
            }
        }
    }
    Ok(latches)
}

#[cfg(test)]
mod branch_latch_tests {
    use super::{branch_latches, At};
    use crate::decode::{Format, Instr};

    fn branch(at: usize, target: usize) -> Instr {
        let displacement = (target as i64 - at as i64 - 4) / 4;
        Instr { at, format: Format::Sopp, op: 2, name: "S_BRANCH", words: vec![displacement as i16 as u16 as u32] }
    }

    fn index(code: &[Instr]) -> At {
        code.iter().enumerate().map(|(n, i)| (i.at, n)).collect()
    }

    #[test]
    fn loop_latches_match_backward_branch_search() {
        for seed in 0..17usize {
            let code: Vec<_> = (0..17usize).map(|n| {
                let target = (n * 5 + seed) % 17;
                let displacement = target as i32 - n as i32 - 1;
                crate::decode::Instr { at: n * 4, format: crate::decode::Format::Sopp, op: 2, name: "S_BRANCH", words: vec![displacement as i16 as u16 as u32] }
            }).collect();
            let index: At = code.iter().enumerate().map(|(n, i)| (i.at, n)).collect();
            for lo in 0..code.len() {
                for hi in lo + 1..=code.len() {
                    let indexed = branch_latches(&code, &index, lo, hi).unwrap();
                    let searched: Vec<_> = (lo..hi).map(|k| (k..hi).rev().find(|&b| super::branch_target(&index, &code[b]) == Some(k))).collect();
                    assert_eq!(indexed, searched, "seed {seed}, block {lo}..{hi}");
                }
            }
        }
    }

    #[test]
    fn empty_and_inverted_ranges_have_no_latches() {
        let code = [];
        let index = At::new();
        assert!(branch_latches(&code, &index, 0, 0).unwrap().is_empty());
        assert!(branch_latches(&code, &index, 1, 0).unwrap().is_empty());
    }

    #[test]
    fn nonempty_ranges_must_fit_the_instruction_stream() {
        let code = [];
        let index = At::new();
        assert!(branch_latches(&code, &index, 0, 1).is_err());
    }

    #[test]
    fn forward_branches_are_not_loop_latches() {
        let code = vec![branch(0, 8), branch(4, 8), branch(8, 12)];
        let index = index(&code);
        let latches = branch_latches(&code, &index, 0, code.len()).unwrap();
        assert_eq!(latches, vec![None, None, None]);
    }

    #[test]
    fn backward_branches_select_the_last_matching_latch() {
        let code = vec![branch(0, 4), branch(4, 8), branch(8, 4), branch(12, 4)];
        let index = index(&code);
        let latches = branch_latches(&code, &index, 0, code.len()).unwrap();
        assert_eq!(latches, vec![None, Some(3), None, None]);
    }

    #[test]
    fn branches_outside_the_block_do_not_become_latches() {
        let code = vec![branch(0, 8), branch(4, 12), branch(8, 4), branch(12, 4)];
        let index = index(&code);
        let latches = branch_latches(&code, &index, 1, 3).unwrap();
        assert_eq!(latches, vec![Some(2), None]);
    }

    #[test]
    fn branch_entry_detection_includes_sources_before_and_after_the_region() {
        let code = vec![branch(0, 8), branch(4, 12), branch(8, 12), branch(12, 8)];
        let index = index(&code);
        assert!(super::has_branch_into(&code, &index, 1, 3));
        for lo in 0..=code.len() {
            for hi in lo..=code.len() {
                let expected = code.iter().any(|i| super::is_branch(i.name) && super::branch_target(&index, i).is_some_and(|target| lo < target && target < hi));
                assert_eq!(super::has_branch_into(&code, &index, lo, hi), expected, "{lo}..{hi}");
            }
        }
    }

    #[test]
    fn branch_latch_index_matches_the_original_reverse_scan() {
        let code = vec![branch(0, 4), branch(4, 4), branch(8, 0), branch(12, 4), branch(16, 12), branch(20, 8), branch(24, 24), branch(28, 32)];
        let index = index(&code);
        for lo in 0..=code.len() {
            for hi in lo..=code.len() {
                let latches = branch_latches(&code, &index, lo, hi).unwrap();
                for k in lo..hi {
                    let expected = (k..hi).rev().find(|&b| super::is_branch(code[b].name) && super::branch_target(&index, &code[b]) == Some(k));
                    assert_eq!(latches[k - lo], expected, "{lo}..{hi} at {k}");
                }
            }
        }
    }
}

fn lane_mask_expr(s: &[S], n: usize, wave32: bool) -> Option<String> {
    let lo = match s.get(n)? {
        S::Value => format!("s{n}"),
        S::Const(c) => format!("{c}u"),
        _ => return None,
    };
    let lane = format!("(bb_gidx % {}u)", if wave32 { 32 } else { 64 });
    if wave32 {
        Some(format!("((({lo} >> {lane}) & 1u) != 0u)"))
    } else {
        let hi = match s.get(n + 1)? {
            S::Value => format!("s{}", n + 1),
            S::Const(c) => format!("{c}u"),
            _ => return None,
        };
        Some(format!("((((({lane}) < 32u ? {lo} : {hi}) >> (({lane}) & 31u)) & 1u) != 0u)"))
    }
}

#[cfg(test)]
mod lane_mask_expr_tests {
    use super::{lane_mask_expr, S};

    #[test]
    fn wave32_reads_the_bit_for_each_lane() {
        assert_eq!(lane_mask_expr(&[S::Value], 0, true), Some("(((s0 >> (bb_gidx % 32u)) & 1u) != 0u)".into()));
    }

    #[test]
    fn wave64_selects_the_low_or_high_word() {
        assert_eq!(lane_mask_expr(&[S::Value, S::Const(7)], 0, false), Some("((((((bb_gidx % 64u)) < 32u ? s0 : 7u) >> (((bb_gidx % 64u)) & 31u)) & 1u) != 0u)".into()));
    }

    #[test]
    fn wave64_requires_a_complete_register_pair() {
        assert_eq!(lane_mask_expr(&[S::Value], 0, false), None);
        assert_eq!(lane_mask_expr(&[S::Value, S::Unknown], 0, false), None);
    }

    #[test]
    fn only_scalar_values_and_constants_can_be_expanded() {
        assert_eq!(lane_mask_expr(&[S::Mask(0), S::MaskHi(0)], 0, false), None);
    }
}

fn err<T>(m: String) -> Result<T, Error> {
    Err(Error(m))
}

fn padding_head(code: &[Instr], index: &At, k: usize, t: usize, hi: usize) -> Option<(usize, usize)> {
    let targeted = |j: usize| code.iter().any(|b| is_branch(b.name) && branch_target(index, b) == Some(j));
    for head in k + 1..t {
        if let Some(latch) = (t..hi).rev().find(|&b| is_branch(code[b].name) && branch_target(index, &code[b]) == Some(head)) {
            return Some((head, latch));
        }
        if code[head].name != "S_NOP" || targeted(head) {
            return None;
        }
    }
    None
}

impl Tx {
    fn res(&mut self, r: Resource) -> usize {
        if let Some(i) = self.resources.iter().position(|x| *x == r) {
            return i;
        }
        if let Resource::TableBuffer { user, offset, index } = &r {
            for other in [Resource::TableRwBuffer { user: *user, offset: *offset, index: *index }, Resource::TableTyped { user: *user, offset: *offset, index: *index }] {
                if let Some(i) = self.resources.iter().position(|x| *x == other) {
                    return i;
                }
            }
            if let Some(i) = self.resources.iter().position(|x| matches!(x, Resource::TableRwTyped { user: u, offset: o, index: ix, .. } if u == user && o == offset && ix == index)) {
                return i;
            }
        }
        if let Resource::RootBuffer { user } = &r {
            if let Some(i) = self.resources.iter().position(|x| *x == Resource::RootRwBuffer { user: *user }) {
                return i;
            }
        }
        self.resources.push(r);
        self.resources.len() - 1
    }

    fn vgpr(&mut self, n: u32) -> String {
        if let Some((_, name)) = self.rename.iter().find(|(r, _)| *r == n) {
            return name.clone();
        }
        self.vgprs = self.vgprs.max(n + 1);
        format!("v{n}")
    }

    fn u(&mut self, o: Operand) -> Result<String, Error> {
        Ok(match o {
            Operand::Vgpr(n) => self.vgpr(n as u32),
            Operand::Sgpr(n) => match self.s[n as usize].clone() {
                S::Const(c) => format!("{c}u"),
                S::Mask(_) | S::MaskHi(_) => self.mask_bits(o, false)?,
                S::Value => {
                    self.sgprs_used = self.sgprs_used.max(n as u32 + 1);
                    format!("s{n}")
                }
                S::User(k) => {
                    self.user_dwords = self.user_dwords.max(k as u32 + 1);
                    format!("bb_user({k})")
                }
                S::Group(c) => format!("bb_gid.{}", ['x', 'y', 'z'][c as usize]),
                S::UserOr { k, c } => {
                    self.user_dwords = self.user_dwords.max(k as u32 + 1);
                    format!("(bb_user({k}) | {c}u)")
                }
                S::Lin { src: Src::User(k), mul, add } => {
                    self.user_dwords = self.user_dwords.max(k as u32 + 1);
                    format!("(bb_user({k}) * {mul}u + {add}u)")
                }
                S::Lin { src: Src::Expr(id), mul, add } => {
                    let x = self.exprs[id as usize].clone();
                    if self.has_desc_words(&x) {
                        self.demand(&x, u32::MAX);
                    }
                    let e = self.render(&x);
                    format!("({e} * {mul}u + {add}u)")
                }
                S::Desc { ref table, offset, i, index } if matches!(**table, S::Table(_)) && !is_run(&index) => {
                    let S::Table(u) = **table else { unreachable!() };
                    let Some(id) = self.desc_word(u, offset, i, index) else { return err(format!("s{n}: dword {i} of a descriptor read as a value is not written yet")) };
                    self.read_desc_value(&Expr::Src(Src::DescWord(id)))
                }
                S::Lin { src: Src::Buffer { res, offset, by }, mul, add } => {
                    let extra = match by {
                        Some((k, m)) => {
                            self.user_dwords = self.user_dwords.max(k as u32 + 1);
                            format!(" + bb_user({k}) * {m}u")
                        }
                        None => String::new(),
                    };
                    format!("(r{res}.Load({}) * {mul}u + {add}u)", at_view(res, format!("{offset}u{extra}")))
                }
                other => return err(format!("s{n} holds {other:?} where a value is read")),
            },
            Operand::Int(i) => format!("{}u", i as u32),
            Operand::Float(f) => format!("asuint({f:?}f)"),
            Operand::Literal(l) => format!("{l}u"),
            Operand::M0 => "m0".into(),
            Operand::Scc => {
                self.check_scc()?;
                "scc".into()
            }
            Operand::ExecLo | Operand::ExecHi => return self.exec_bits(o == Operand::ExecHi),
            Operand::VccLo | Operand::VccHi => return self.vcc_value(o),
            other => return err(format!("operand {other:?} is not written yet")),
        })
    }

    fn f(&mut self, o: Operand) -> Result<String, Error> {
        Ok(match o {
            Operand::Float(f) => format!("{f:?}f"),
            Operand::Int(0) => "0.0f".into(),
            _ => format!("asfloat({})", self.u(o)?),
        })
    }

    fn line(&mut self, l: String) {
        if l.starts_with("scc = ") {
            self.h54_scc_written();
            self.scc_bad = false;
            self.scc_mask = None;
            self.ex_none_scc = None;
            self.swrites.push(999);
        }
        self.body.push_str("    ");
        self.body.push_str(&l);
        self.body.push('\n');
    }

    fn sset(&mut self, d: u32, v: S) {
        if (d as usize) < self.s.len() {
            self.swrites.push(d);
            self.h60_logged(self.swrites.len() - 1);
            self.h54_write(d);
            if let (S::Const(c), true) = (&v, d < 108 || d >= wave::SLOT_BASE as u32) {
                self.body.push_str(&format!("    s{d} = {c}u;\n"));
                self.sgprs_used = self.sgprs_used.max(d + 1);
            }
            self.s[d as usize] = v;
        }
    }

    fn fmod(&mut self, i: &Instr, k: u32, o: Operand) -> Result<String, Error> {
        let mut e = self.f(o)?;
        if matches!(i.format, Format::Vop3a) {
            if i.bits(8 + k, 8 + k) == 1 {
                e = format!("abs({e})");
            }
            if i.bits(61 + k, 61 + k) == 1 {
                e = format!("(-{e})");
            }
        }
        Ok(e)
    }

    fn fout(&self, i: &Instr, e: String) -> String {
        let mut e = e;
        if matches!(i.format, Format::Vop3a) {
            e = match i.bits(60, 59) {
                1 => format!("2.0f * ({e})"),
                2 => format!("4.0f * ({e})"),
                3 => format!("0.5f * ({e})"),
                _ => e,
            };
            if i.bits(15, 15) == 1 {
                e = format!("saturate({e})");
            }
        }
        format!("asuint({e})")
    }

    fn vop_srcs(&self, i: &Instr) -> (Operand, Operand, Operand, u32) {
        match i.format {
            Format::Vop2 => (i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as u8), Operand::Null, i.bits(24, 17)),
            Format::Vop1 => (i.src(8, 0), Operand::Null, Operand::Null, i.bits(24, 17)),
            _ => (i.src(40, 32), i.src(49, 41), i.src(58, 50), i.bits(7, 0)),
        }
    }

    fn step(&mut self, i: &Instr) -> Result<(), Error> {
        if self.stage == Stage::Mesh && self.mesh_step(i)? {
            return Ok(());
        }
        if let Some(r) = self.h4_step(i) {
            return r;
        }
        if let Some(r) = self.h6_step(i) {
            return r;
        }
        if let Some(r) = self.h13_step(i) {
            return r;
        }
        if self.h10_step(i)? {
            return Ok(());
        }
        if let Some(r) = self.h46_step(i) {
            return r;
        }
        match i.name {
            "V_NOP" | "S_NOP" | "S_INST_PREFETCH" | "S_SETPRIO" | "S_WAITCNT" | "S_CLAUSE" | "S_ENDPGM" | "S_WAITCNT_DEPCTR" => {}
            "S_SWAPPC_B64" => self.fetch(i)?,
            n if i.format == Format::Ds || n.starts_with("BUFFER_STORE_FORMAT_") || n.starts_with("BUFFER_ATOMIC_") || n.starts_with("IMAGE_ATOMIC_") || C_OPS.contains(&n) || (n.starts_with("V_CMP") && (n.ends_with("_I64") || n.ends_with("_U64") || n.ends_with("_I16") || n.ends_with("_U16") || (n.ends_with("_F16") && !n.contains("CLASS")))) => self.step_c(i)?,
            "V_SWAP_B32" => {
                let (a, _, _, d) = self.vop_srcs(i);
                let Operand::Vgpr(s0) = a else { return err(format!("V_SWAP_B32 with SRC0 {a:?} (a VGPR expected)")) };
                let (x, y) = (self.vgpr(d), self.vgpr(s0 as u32));
                let t = format!("t{}", i.at);
                self.line(format!("uint {t} = {x};"));
                self.line(format!("{x} = {y};"));
                self.line(format!("{y} = {t};"));
                let (ux, uy) = (self.uniform.get(d as usize).copied().unwrap_or(false), self.uniform.get(s0 as usize).copied().unwrap_or(false));
                if let Some(u) = self.uniform.get_mut(d as usize) {
                    *u = uy;
                }
                if let Some(u) = self.uniform.get_mut(s0 as usize) {
                    *u = ux;
                }
            }
            "V_MAD_U32_U16" | "V_MAD_I32_I16" => {
                let (a, b, c, d) = self.vop_srcs(i);
                if i.bits(15, 15) == 1 {
                    return err(format!("{} with clamp is not written yet", i.name));
                }
                let (x, y, z) = (self.u(a)?, self.u(b)?, self.u(c)?);
                let half = |e: String, hi: bool, signed: bool| {
                    let h = if hi { format!("({e} >> 16)") } else { format!("({e} & 0xFFFFu)") };
                    if signed { format!("(int({h} << 16u) >> 16)") } else { format!("int({h})") }
                };
                let signed = i.name == "V_MAD_I32_I16";
                let (p, q) = (half(x, i.bits(11, 11) == 1, signed), half(y, i.bits(12, 12) == 1, signed));
                let v = self.vgpr(d);
                self.line(format!("{v} = uint({p} * {q}) + {z};"));
            }
            "BUFFER_LOAD_FORMAT_X" | "BUFFER_LOAD_FORMAT_XY" | "BUFFER_LOAD_FORMAT_XYZ" | "BUFFER_LOAD_FORMAT_XYZW" => self.buffer_load_typed(i)?,
            "BUFFER_STORE_DWORD" | "BUFFER_STORE_DWORDX2" | "BUFFER_STORE_DWORDX3" | "BUFFER_STORE_DWORDX4" => self.buffer_store(i)?,
            "S_ROUND_MODE" => {
                let m = i.bits(3, 0);
                if m & 3 != 0 || !matches!(m >> 2, 0 | 3) {
                    return err(format!("S_ROUND_MODE {m:#x} is not written yet"));
                }
                self.f16_rtz = Some(m >> 2 == 3);
            }
            "V_MBCNT_LO_U32_B32" | "V_MBCNT_HI_U32_B32" => {
                if self.h60_mbcnt(i)? {
                    return Ok(());
                }
                if self.stage != Stage::Compute && self.stage != Stage::Mesh {
                    return err(format!("{} outside a compute shader is not written yet", i.name));
                }
                let (a, b, _, d) = self.vop_srcs(i);
                let x = match a {
                    Operand::ExecLo | Operand::ExecHi => self.exec_bits(a == Operand::ExecHi)?,
                    _ if self.is_mask(a) || self.is_mask_hi(a) => self.mask_bits(a, i.name == "V_MBCNT_HI_U32_B32")?,
                    _ => self.u(a)?,
                };
                let y = self.u(b)?;
                let lane = format!("(bb_gidx % {}u)", if self.wave32 { 32 } else { 64 });
                let below = if i.name == "V_MBCNT_LO_U32_B32" {
                    format!("({lane} >= 32u ? 0xFFFFFFFFu : ((1u << {lane}) - 1u))")
                } else {
                    format!("({lane} >= 32u ? ((1u << ({lane} - 32u)) - 1u) : 0u)")
                };
                let v = self.vgpr(d);
                self.line(format!("{v} = {y} + countbits({x} & {below});"));
                if let Some(u) = self.uniform.get_mut(d as usize) {
                    *u = false;
                }
            }
            "S_WQM_B64" | "S_WQM_B32" if i.bits(22, 16) == 126 && matches!(i.src(7, 0), Operand::ExecLo) && !self.masked => {}
            n if n.ends_with("_SAVEEXEC_B64") => self.saveexec(i)?,
            n if self.wave32 && n.ends_with("_SAVEEXEC_B32") => self.saveexec(i)?,
            "S_ANDN1_WREXEC_B64" | "S_ANDN2_WREXEC_B64" | "S_ANDN1_WREXEC_B32" | "S_ANDN2_WREXEC_B32" => self.wrexec(i)?,
            "S_BCNT1_I32_B32" | "S_FF1_I32_B32" if self.wave32 && self.is_mask(i.src(7, 0)) => self.mask_count(i)?,
            "S_FLBIT_I32_B32" if self.h47_flbit32_here(i) => self.h47_flbit32(i)?,
            "S_AND_B32" | "S_OR_B32" | "S_XOR_B32" | "S_ANDN2_B32" | "S_ORN2_B32" | "S_NAND_B32" | "S_NOR_B32" | "S_XNOR_B32"
                if self.wave32 && !self.h47_numbers_into_vcc_lo(i) && !self.h70_numbers_into_vcc_lo(i) && (self.is_mask(i.src(7, 0)) || self.is_mask(i.src(15, 8)) || matches!(i.bits(22, 16), 106 | 126)) =>
            {
                self.mask_op(i)?
            }
            "S_CSELECT_B32" if self.wave32 && !self.h47_numbers_into_vcc_lo(i) && (self.is_mask(i.src(7, 0)) || self.is_mask(i.src(15, 8)) || matches!(i.bits(22, 16), 106 | 126)) => self.cselect_mask(i)?,
            "S_NOT_B32" if self.wave32 && (self.is_mask(i.src(7, 0)) || matches!(i.bits(22, 16), 106 | 126)) => self.not_mask(i)?,
            "S_MOV_B32" if self.wave32 && (i.bits(22, 16) == 126 || matches!(i.src(7, 0), Operand::ExecLo)) => self.mov_mask(i)?,
            "S_MOVK_I32" => {
                let d = i.bits(22, 16);
                let v = i.bits(15, 0) as u16 as i16 as i32 as u32;
                if d == 126 && self.wave32 {
                    match v {
                        0xFFFF_FFFF => self.set_exec("true".into(), true, true),
                        0 => self.set_exec_f("false".into(), true, false, MaskFacts::none())?,
                        _ => {
                            self.pc_lanes("S_MOVK_I32 into EXEC")?;
                            let lane = self.console_lane();
                            self.set_exec(format!("((({v:#x}u >> {lane}) & 1u) != 0u)"), false, false);
                        }
                    }
                } else if matches!(d, 126 | 127) && !self.wave32 {
                    self.scalar_exec(d, &format!("{v}u"))?;
                } else if d >= 108 {
                    return err(format!("S_MOVK_I32 into special register {d} is not written yet"));
                } else {
                    self.sset(d, S::Const(v));
                }
            }
            "S_ADDK_I32" => {
                let d = i.bits(22, 16);
                let k = i.bits(15, 0) as u16 as i16 as i32;
                if d >= 108 {
                    return err(format!("S_ADDK_I32 on special register {d} is not written yet"));
                }
                match self.s[d as usize].clone() {
                    S::Const(c) => {
                        let (v, o) = (c as i32).overflowing_add(k);
                        self.sset(d, S::Const(v as u32));
                        self.line(format!("scc = {}u;", o as u32));
                    }
                    _ => {
                        let x = self.u(Operand::Sgpr(d as u8))?;
                        let t = format!("t{}", i.at);
                        self.line(format!("int {t} = int({x});"));
                        self.line(format!("s{d} = uint({t} + ({k}));"));
                        self.line(format!("scc = (({t} >= 0) == ({k} >= 0) && (int(s{d}) >= 0) != ({t} >= 0)) ? 1u : 0u;"));
                        self.declare_s(d);
                    }
                }
            }
            n if n.starts_with("S_CMPK_") => {
                let d = i.bits(22, 16);
                let signed = n.ends_with("_I32");
                let k = if signed { i.bits(15, 0) as u16 as i16 as i32 as u32 } else { i.bits(15, 0) };
                let x = self.u(Operand::Sgpr(d as u8))?;
                let op = match &n[7..n.len() - 4] { "EQ" => "==", "LG" => "!=", "GT" => ">", "GE" => ">=", "LT" => "<", "LE" => "<=", t => return err(format!("S_CMPK_{t} is not written yet")) };
                let (l, r) = if signed { (format!("int({x})"), format!("int({k}u)")) } else { (x, format!("{k}u")) };
                self.line(format!("scc = ({l} {op} {r}) ? 1u : 0u;"));
            }
            "S_BFM_B64" | "S_BITSET1_B32" | "S_BITSET1_B64" | "S_NOT_B64" | "S_BITREPLICATE_B64_B32" => self.sop_wide(i)?,
            "S_MULK_I32" => {
                let d = i.bits(22, 16);
                let k = i.bits(15, 0) as u16 as i16 as i32 as u32;
                if d >= 106 {
                    return err(format!("S_MULK_I32 on special register {d} is not written yet"));
                }
                match self.s[d as usize].clone() {
                    S::Const(c) => self.sset(d, S::Const(c.wrapping_mul(k))),
                    cur => {
                        let x = self.u(Operand::Sgpr(d as u8))?;
                        self.line(format!("s{d} = {x} * {k}u;"));
                        self.declare_s(d);
                        let lin = match cur {
                            S::User(u) => Some((Src::User(u), 1u32, 0u32)),
                            S::Lin { src, mul, add } => Some((src, mul, add)),
                            _ => None,
                        };
                        if let Some((src, mul, add)) = lin {
                            self.sset(d, S::Lin { src, mul: mul.wrapping_mul(k), add: add.wrapping_mul(k) });
                        }
                    }
                }
            }
            "S_BITCMP0_B32" | "S_BITCMP1_B32" | "S_BITCMP0_B64" | "S_BITCMP1_B64" => {
                let want = if i.name.starts_with("S_BITCMP1") { 1 } else { 0 };
                let b = self.u(i.src(15, 8))?;
                let bit = if i.name.ends_with("_B64") {
                    let (lo, hi) = self.pair(i.src(7, 0))?;
                    format!("((({b} & 63u) < 32u ? {lo} >> ({b} & 31u) : {hi} >> ({b} & 31u)) & 1u)")
                } else {
                    let a = self.u(i.src(7, 0))?;
                    format!("(({a} >> ({b} & 31u)) & 1u)")
                };
                self.line(format!("scc = ({bit} == {want}u) ? 1u : 0u;"));
            }
            "S_CSELECT_B64" => {
                self.check_scc()?;
                let d = i.bits(22, 16);
                let (a, b) = (i.src(7, 0), i.src(15, 8));
                let is_mask = |t: &Tx, o: Operand| match o {
                    Operand::ExecLo => true,
                    Operand::VccLo => matches!(t.s[106], S::Mask(_)),
                    Operand::Sgpr(n) => matches!(t.s[n as usize], S::Mask(_)),
                    _ => false,
                };
                let all_or_none = |o: Operand| matches!(o, Operand::Int(-1) | Operand::Int(0));
                if is_mask(self, a) || is_mask(self, b) || d == 106 || d == 126 || (all_or_none(a) && all_or_none(b)) {
                    self.cselect_mask(i)?;
                } else {
                    if d >= 106 {
                        return err(format!("S_CSELECT_B64 into special register {d} is not written yet"));
                    }
                    let ((alo, ahi), (blo, bhi)) = (self.pair(a)?, self.pair(b)?);
                    self.line(format!("uint2 t{} = scc != 0u ? uint2({alo}, {ahi}) : uint2({blo}, {bhi});", i.at));
                    self.line(format!("s{d} = t{}.x;", i.at));
                    self.line(format!("s{} = t{}.y;", d + 1, i.at));
                    self.declare_s(d);
                    self.declare_s(d + 1);
                }
            }
            "V_CVT_PKRTZ_F16_F32" => {
                if matches!(i.format, Format::Vop3a) && (i.bits(15, 15) != 0 || i.bits(60, 59) != 0) {
                    return err("V_CVT_PKRTZ_F16_F32 with clamp or an output modifier is not written yet".into());
                }
                let (a, b, _, d) = self.vop_srcs(i);
                let x = self.fmod(i, 0, a)?;
                let y = self.fmod(i, 1, b)?;
                let v = self.vgpr(d);
                self.line(format!("{v} = bb_pkrtz({x}, {y});"));
            }
            "V_CVT_PKNORM_U16_F32" | "V_CVT_PKNORM_I16_F32" => {
                if i.bits(15, 15) != 0 || i.bits(60, 59) != 0 {
                    return err(format!("{} with clamp or an output modifier is not written yet", i.name));
                }
                let (a, b, _, d) = self.vop_srcs(i);
                let x = self.fmod(i, 0, a)?;
                let y = self.fmod(i, 1, b)?;
                let v = self.vgpr(d);
                let f = if i.name == "V_CVT_PKNORM_U16_F32" { "bb_pknorm_u16" } else { "bb_pknorm_i16" };
                self.line(format!("{v} = {f}({x}) | ({f}({y}) << 16);"));
            }
            "V_LSHRREV_B64" | "V_LSHLREV_B64" | "V_ASHRREV_I64" => {
                let sh = self.u(i.src(40, 32))?;
                let (lo, hi) = self.pair_signed(i.src(49, 41), i.name == "V_ASHRREV_I64")?;
                let d = i.bits(7, 0);
                let t = format!("t{}", i.at);
                let e = match i.name {
                    "V_LSHRREV_B64" => format!("(uint64_t({hi}) << 32 | uint64_t({lo})) >> ({sh} & 63u)"),
                    "V_LSHLREV_B64" => format!("(uint64_t({hi}) << 32 | uint64_t({lo})) << ({sh} & 63u)"),
                    _ => format!("uint64_t(int64_t(uint64_t({hi}) << 32 | uint64_t({lo})) >> ({sh} & 63u))"),
                };
                self.line(format!("uint64_t {t} = {e};"));
                let (v0, v1) = (self.vgpr(d), self.vgpr(d + 1));
                self.line(format!("{v0} = uint({t});"));
                self.line(format!("{v1} = uint({t} >> 32);"));
            }
            "V_CVT_F32_UBYTE0" | "V_CVT_F32_UBYTE1" | "V_CVT_F32_UBYTE2" | "V_CVT_F32_UBYTE3" => {
                let k = (i.name.as_bytes()[i.name.len() - 1] - b'0') as u32;
                let (a, _, _, d) = self.vop_srcs(i);
                let x = self.u(a)?;
                let v = self.vgpr(d);
                let e = self.fout(i, format!("float(({x} >> {}u) & 0xFFu)", 8 * k));
                self.line(format!("{v} = asuint({e});"));
            }
            "S_WQM_B64" | "S_WQM_B32" if self.h15_wqm_here(i) => {
                let d = i.bits(22, 16);
                let src = i.src(7, 0);
                let (x, ux) = self.mask_expr(src)?;
                let e = format!("bb_quad_any({x})");
                let from = match src {
                    Operand::ExecLo if self.masked => self.ex_id,
                    Operand::VccLo => if let S::Mask(m) = self.s[106] { Some(m) } else { None },
                    Operand::Sgpr(n) => if let S::Mask(m) = self.s[n as usize] { Some(m) } else { None },
                    _ => None,
                };
                let fx = self.facts(src);
                let within: Vec<u32> = fx.within.iter().copied().filter(|g| self.mfacts[*g as usize].quad).collect();
                let f = MaskFacts { within, none: fx.none, known: None, split: None, quad: true };
                let made = if d == 126 {
                    if !matches!(src, Operand::ExecLo) || self.masked {
                        self.set_exec_f(e, ux, false, f)?;
                        self.ex_id
                    } else {
                        None
                    }
                } else {
                    let id = self.new_mask(ux);
                    self.mfacts[id as usize] = f;
                    self.line(format!("lm{id} = {e};"));
                    self.set_mask(d, id);
                    Some(id)
                };
                if let (Some(m), Some(w), true) = (from, made, self.loops.is_empty()) {
                    if !self.mfacts[m as usize].within.contains(&w) {
                        self.mfacts[m as usize].within.push(w);
                        self.mfacts[m as usize].within.sort();
                    }
                }
                self.h34_wqm(from, made);
                self.h57_wqm(from, made);
                self.h15_wqm_scc(i, made);
            }
            "V_READFIRSTLANE_B32" => {
                let src = i.src(8, 0);
                let d = i.bits(24, 17);
                if d >= 108 {
                    return err(format!("V_READFIRSTLANE_B32 into special register {d} is not written yet"));
                }
                let uniform = match src {
                    Operand::Vgpr(n) => self.uniform.get(n as usize).copied().unwrap_or(false),
                    _ => true,
                };
                let x = self.u(src)?;
                if uniform || self.h24_first_lane() {
                    self.line(format!("s{d} = {x};"));
                } else if self.h25_first_lane(i, d)? {
                } else {
                    self.ex_read()?;
                    self.first_lane_read(i, d, &x)?;
                }
                self.declare_s(d);
            }
            "S_MOV_B32" => {
                if self.project_mask_constant(i) {
                    return Ok(());
                }
                let d = i.bits(22, 16);
                let src = i.src(7, 0);
                let v = self.sval(src);
                let h54 = self.h54_before_mov(d, src);
                self.h44_vcc_mov(d, &v);
                match (d, &v) {
                    (124, _) => {}
                    (126, _) | (127, _) => {
                        let e = self.u(src)?;
                        self.scalar_exec(d, &e)?;
                    }
                    (_, _) if self.h18_vcc_copy(d, src) => {}
                    (_, _) if self.h39_vcc_copy(d, src) => {}
                    (_, _) if self.h70_vcc_copy(d, src) => {}
                    (_, _) if (d < 106 || (matches!(d, 106 | 107) && self.stage == Stage::Compute && !self.wave32) || self.h47_scc_into_vcc(d) || self.h45_vcc(d)) && matches!(src, Operand::Scc) => {
                        self.check_scc()?;
                        self.line(format!("s{d} = scc;"));
                        self.declare_s(d);
                    }
                    (_, S::Value | S::Group(_)) if d < 108 => {
                        let e = self.u(src)?;
                        self.line(format!("s{d} = {e};"));
                        self.declare_s(d);
                    }
                    _ => self.sset(d, v),
                }
                self.h54_after_mov(d, h54);
            }
            "S_MOV_B64" => {
                let d = i.bits(22, 16);
                let src = i.src(7, 0);
                if (matches!(src, Operand::ExecLo) && d != 126) || d == 126 {
                    return self.mov_mask(i);
                }
                if matches!(src, Operand::VccLo) {
                    return self.mov64_from_vcc(i);
                }
                let (lo, hi) = match src {
                    Operand::Sgpr(n) => (self.s[n as usize].clone(), self.s[n as usize + 1].clone()),
                    Operand::Int(c) => (S::Const(c as u32), S::Const(if c < 0 { u32::MAX } else { 0 })),
                    Operand::Literal(l) => (S::Const(l), S::Const(0)),
                    o => return err(format!("S_MOV_B64 from {o:?} is not written yet")),
                };
                let h63 = self.h63_before_mov64(d, src);
                if let Operand::Sgpr(n) = src {
                    if d < 108 && (lo == S::Value || hi == S::Value) {
                        self.mov64_values(d, n as u32, &lo, &hi)?;
                        self.h63_after_mov64(d, h63);
                        return Ok(());
                    }
                }
                self.sset(d, lo);
                self.sset(d + 1, hi);
                self.h63_after_mov64(d, h63);
            }
            "S_BFE_U32" if matches!(self.sval(i.src(7, 0)), S::VbTable(true) | S::Table(_)) => {
                let d = i.bits(22, 16);
                let v = self.sval(i.src(7, 0));
                self.sset(d, v);
            }
            "S_AND_B32" | "S_OR_B32" | "S_XOR_B32" | "S_ANDN2_B32" | "S_ORN2_B32" | "S_NAND_B32" | "S_NOR_B32" | "S_XNOR_B32" | "S_ADD_U32" | "S_SUB_U32" | "S_ADD_I32" | "S_SUB_I32" | "S_MUL_I32" | "S_LSHL_B32" | "S_LSHR_B32" | "S_ASHR_I32" | "S_MIN_U32" | "S_MAX_U32" | "S_MIN_I32" | "S_MAX_I32" | "S_BFE_U32" | "S_BFE_I32" | "S_CSELECT_B32" | "S_BFM_B32" | "S_MUL_HI_U32" | "S_MUL_HI_I32" | "S_LSHL1_ADD_U32" | "S_LSHL2_ADD_U32" | "S_LSHL3_ADD_U32" | "S_LSHL4_ADD_U32" | "S_PACK_LL_B32_B16" | "S_PACK_LH_B32_B16" | "S_PACK_HH_B32_B16" => self.sop2(i)?,
            "S_ADDC_U32" | "S_SUBB_U32" => self.scalar_carry(i)?,
            "S_NOT_B32" | "S_BREV_B32" | "S_BCNT1_I32_B32" | "S_FF1_I32_B32" | "S_FLBIT_I32_B32" | "S_SEXT_I32_I8" | "S_SEXT_I32_I16" | "S_ABS_I32" => self.sop1(i)?,
            "S_CMP_EQ_I32" | "S_CMP_LG_I32" | "S_CMP_GT_I32" | "S_CMP_GE_I32" | "S_CMP_LT_I32" | "S_CMP_LE_I32" | "S_CMP_EQ_U32" | "S_CMP_LG_U32" | "S_CMP_GT_U32" | "S_CMP_GE_U32" | "S_CMP_LT_U32" | "S_CMP_LE_U32" => {
                let (sa, sb) = (self.sval(i.src(7, 0)), self.sval(i.src(15, 8)));
                let eq = matches!(&i.name[6..8], "EQ" | "LG");
                let zero_side = match (&sa, &sb) {
                    (x, S::Const(0)) if eq && self.holds_desc_value(x) => Some((x.clone(), true)),
                    (S::Const(0), x) if eq && self.holds_desc_value(x) => Some((x.clone(), false)),
                    _ => None,
                };
                let (a, b) = match zero_side {
                    Some((x, first)) => {
                        let e = self.desc_aware_expr(&x).ok_or_else(|| Error(format!("{}: a descriptor value with no expression", i.name)))?;
                        let t = self.read_zero_test(&e);
                        if first { (t, "0u".to_string()) } else { ("0u".to_string(), t) }
                    }
                    None => match self.h37_null_test(i.name, &sa, &sb) {
                        Some(p) => p,
                        None => (self.u(i.src(7, 0))?, self.u(i.src(15, 8))?),
                    },
                };
                let signed = i.name.ends_with("I32");
                let op = match &i.name[6..8] { "EQ" => "==", "LG" => "!=", "GT" => ">", "GE" => ">=", "LT" => "<", _ => "<=" };
                let e = if signed { format!("int({a}) {op} int({b})") } else { format!("{a} {op} {b}") };
                self.line(format!("scc = ({e}) ? 1u : 0u;"));
                self.h54_cmp(i);
            }
            "S_LOAD_DWORD" | "S_LOAD_DWORDX2" | "S_LOAD_DWORDX4" | "S_LOAD_DWORDX8" | "S_LOAD_DWORDX16" => {
                let n = match i.name { "S_LOAD_DWORD" => 1, "S_LOAD_DWORDX2" => 2, "S_LOAD_DWORDX4" => 4, "S_LOAD_DWORDX8" => 8, _ => 16 };
                let base = i.bits(5, 0) * 2;
                let d = i.bits(12, 6);
                let imm = ((i.bits(52, 32) << 11) as i32 >> 11) as u32;
                let lo = self.s[base as usize].clone();
                let hi = self.s[base as usize + 1].clone();
                if let Some(()) = self.load_run_desc(i, n, d, imm, &lo, &hi)? {
                    return Ok(());
                }
                let (extra, index) = self.soffset(i)?;
                let off = imm.wrapping_add(extra);
                match (&lo, &hi) {
                    (S::RootTable(false), S::RootTable(true)) if index.is_none() && off % 4 == 0 => {
                        for k in 0..n {
                            self.sset(d + k, S::User((off / 4 + k) as u8));
                        }
                    }
                    (S::VbTable(false), S::VbTable(true)) if index.is_none() => {
                        let slot = off / 16;
                        for k in 0..n {
                            self.sset(d + k, S::Desc { table: Box::new(S::VbTable(false)), offset: slot * 16, i: k as u8, index: None });
                        }
                    }
                    (S::User(u), S::Const(0)) | (S::Table(u), S::Const(0)) => {
                        let t = S::Table(*u);
                        for k in 0..n {
                            self.sset(d + k, S::Desc { table: Box::new(t.clone()), offset: off, i: k as u8, index });
                        }
                    }
                    (S::User(u), S::User(h)) if *h == *u + 1 && index.is_none() && self.h46_load_root_address(*u, off, n, d) => {}
                    _ => return err(format!("{} from an address made of {lo:?}:{hi:?} is not written yet", i.name)),
                }
            }
            "S_BUFFER_LOAD_DWORD" | "S_BUFFER_LOAD_DWORDX2" | "S_BUFFER_LOAD_DWORDX4" | "S_BUFFER_LOAD_DWORDX8" | "S_BUFFER_LOAD_DWORDX16" => {
                let n = match i.name { "S_BUFFER_LOAD_DWORD" => 1, "S_BUFFER_LOAD_DWORDX2" => 2, "S_BUFFER_LOAD_DWORDX4" => 4, "S_BUFFER_LOAD_DWORDX8" => 8, _ => 16 };
                let base = i.bits(5, 0) * 2;
                let d = i.bits(12, 6);
                let off = i.bits(52, 32);
                let r = self.table_resource(base, false)?;
                let soff = match i.bits(63, 57) {
                    125 => String::new(),
                    124 => return err(format!("{} with an M0 offset is not written yet", i.name)),
                    n if n < 108 => format!(" + {}", self.u(Operand::Sgpr(n as u8))?),
                    n => return err(format!("{} with offset register {n} is not written yet", i.name)),
                };
                let at_draw: Option<(u32, Option<(u8, u32)>)> = match i.bits(63, 57) {
                    125 => Some((0, None)),
                    n if n < 108 => match self.s[n as usize] {
                        S::Const(c) => Some((c, None)),
                        S::User(k) => Some((0, Some((k, 1)))),
                        S::Lin { src: Src::User(k), mul, add } => Some((add, Some((k, mul)))),
                        _ => None,
                    },
                    _ => None,
                };
                let soff_expr = match (at_draw, i.bits(63, 57)) {
                    (None, n) if n < 106 => self.draw_expr(&self.s[n as usize].clone()),
                    _ => None,
                };
                let address = format!("sa{}", i.at);
                let length = format!("sn{}", i.at);
                self.line(format!("uint {address} = {};", at_view(r, format!("{off}u{soff}"))));
                self.line(format!("uint {length}; r{r}.GetDimensions({length});"));
                for k in 0..n {
                    let reg = d + k;
                    let old = self.s[reg as usize].clone();
                    let previous = self.draw_expr(&old);
                    if let Ok(e) = self.u(Operand::Sgpr(reg as u8)) {
                        if e != format!("s{reg}") {
                            self.line(format!("s{reg} = {e};"));
                        }
                    }
                    self.line(format!("if ({address} <= {length} && {}u <= {length} - {address}) s{reg} = r{r}.Load({address} + {}u);", 4 * (k + 1), 4 * k));
                    self.sgprs_used = self.sgprs_used.max(reg + 1);
                    self.sset(reg, S::Value);
                    let drawable = reg < 106 && r <= u16::MAX as usize && !self.resources[r].is_dynamic();
                    let offset = match (at_draw, &soff_expr) {
                        (Some((c, by)), _) => {
                            let base = Expr::Const((off + 4 * k).wrapping_add(c));
                            Some(match by {
                                Some((u, m)) => Expr::Op("add", Box::new(base), Box::new(Expr::Op("mul", Box::new(Expr::Src(Src::User(u))), Box::new(Expr::Const(m))))),
                                None => base,
                            })
                        }
                        (_, Some(x)) => Some(Expr::Op("add", Box::new(x.clone()), Box::new(Expr::Const(off + 4 * k)))),
                        _ => None,
                    };
                    if let (Some(offset), Some(previous), true) = (offset, previous, drawable) {
                        if let Some(v) = self.intern(Expr::LoadOr { res: r as u16, offset: Box::new(offset), previous: Box::new(previous) }) {
                            self.s[reg as usize] = v;
                        }
                    } else if let (Some((c, by)), true) = (at_draw, drawable) {
                        self.s[reg as usize] = S::Lin { src: Src::Buffer { res: r as u16, offset: (off + 4 * k).wrapping_add(c), by }, mul: 1, add: 0 };
                    } else if let (Some(x), true) = (soff_expr.clone(), drawable) {
                        let e = Expr::Load { res: r as u16, offset: Box::new(Expr::Op("add", Box::new(x), Box::new(Expr::Const(off + 4 * k)))) };
                        if let Some(v) = self.intern(e) {
                            self.s[reg as usize] = v;
                        }
                    }
                }
            }
            "V_MOV_B32" => {
                let (a, _, _, d) = self.vop_srcs(i);
                let e = self.u(a)?;
                let v = self.vgpr(d);
                self.line(format!("{v} = {e};"));
            }
            "V_ADD_NC_U32" => {
                let (a, b, _, d) = self.vop_srcs(i);
                let (x, y) = (self.u(a)?, self.u(b)?);
                let v = self.vgpr(d);
                self.line(format!("{v} = {x} + {y};"));
            }
            "V_ADD_F32" | "V_SUB_F32" | "V_MUL_F32" | "V_MUL_LEGACY_F32" | "V_MIN_F32" | "V_MAX_F32" => {
                let (a, b, _, d) = self.vop_srcs(i);
                let x = self.fmod(i, 0, a)?;
                let y = self.fmod(i, 1, b)?;
                let e = match i.name {
                    "V_ADD_F32" => format!("{x} + {y}"),
                    "V_SUB_F32" => format!("{x} - {y}"),
                    "V_MUL_LEGACY_F32" => format!("(({x}) == 0.0f || ({y}) == 0.0f) ? 0.0f : {x} * {y}"),
                    "V_MIN_F32" => format!("min({x}, {y})"),
                    "V_MAX_F32" => format!("max({x}, {y})"),
                    _ => format!("{x} * {y}"),
                };
                let o = self.fout(i, e);
                let v = self.vgpr(d);
                self.line(format!("{v} = {o};"));
            }
            "V_FMA_F32" | "V_FMAC_F32" => {
                let (a, b, c, d) = self.vop_srcs(i);
                let x = self.fmod(i, 0, a)?;
                let y = self.fmod(i, 1, b)?;
                let z = if i.name == "V_FMAC_F32" { format!("asfloat({})", self.vgpr(d)) } else { self.fmod(i, 2, c)? };
                let o = self.fout(i, format!("mad({x}, {y}, {z})"));
                let v = self.vgpr(d);
                self.line(format!("{v} = {o};"));
            }
            "V_FMA_MIXLO_F16" | "V_FMA_MIXHI_F16" | "V_FMA_MIX_F32" => {
                let (a, b, c) = (i.src(40, 32), i.src(49, 41), i.src(58, 50));
                let d = i.bits(7, 0);
                let opsel = i.bits(13, 11);
        let hi = [i.bits(59, 59), i.bits(60, 60), i.bits(14, 14)];
                let neg = i.bits(63, 61);
                let negh = i.bits(10, 8);
                let mut src = Vec::new();
                for (k, o) in [a, b, c].into_iter().enumerate() {
                    let mut e = if hi[k] == 1 {
                        let u = self.u(o)?;
                        if opsel >> k & 1 == 1 { format!("f16tof32({u} >> 16)") } else { format!("f16tof32({u} & 0xFFFFu)") }
                    } else {
                        self.f(o)?
                    };
                    if negh >> k & 1 == 1 {
                        e = format!("abs({e})");
                    }
                    if neg >> k & 1 == 1 {
                        e = format!("(-{e})");
                    }
                    src.push(e);
                }
                let mut r = format!("mad({}, {}, {})", src[0], src[1], src[2]);
                if i.bits(15, 15) == 1 {
                    r = format!("saturate({r})");
                }
                let v = self.vgpr(d);
                if i.name == "V_FMA_MIX_F32" {
                    self.line(format!("{v} = asuint({r});"));
                } else if i.name == "V_FMA_MIXLO_F16" {
                    let h = self.to_f16(&r)?;
                    self.line(format!("{v} = ({v} & 0xFFFF0000u) | {h};"));
                } else {
                    let h = self.to_f16(&r)?;
                    self.line(format!("{v} = ({v} & 0x0000FFFFu) | ({h} << 16);"));
                }
            }
            "V_CVT_I32_F32" | "V_CVT_U32_F32" | "V_CVT_F32_I32" | "V_CVT_F32_U32" | "V_RCP_F32" | "V_RSQ_F32" | "V_SQRT_F32" | "V_EXP_F32" | "V_LOG_F32" | "V_FLOOR_F32" | "V_CEIL_F32" | "V_TRUNC_F32" | "V_RNDNE_F32" | "V_FRACT_F32" | "V_SIN_F32" | "V_COS_F32" | "V_NOT_B32" | "V_BFREV_B32" | "V_CVT_F32_F16" | "V_CVT_F16_F32" | "V_CVT_FLR_I32_F32" | "V_CVT_RPI_I32_F32" => {
                let (a, _, _, d) = self.vop_srcs(i);
                let x = self.fmod(i, 0, a)?;
                let u = self.u(a)?;
                let e = match i.name {
                    "V_CVT_I32_F32" => format!("(isnan({x}) ? 0u : ({x} >= 2147483648.0f ? 0x7FFFFFFFu : ({x} <= -2147483648.0f ? 0x80000000u : uint(int(trunc({x}))))))"),
                    "V_CVT_U32_F32" => format!("(isnan({x}) || {x} <= 0.0f ? 0u : ({x} >= 4294967296.0f ? 0xFFFFFFFFu : uint(trunc({x}))))"),
                    "V_CVT_FLR_I32_F32" => format!("uint(int(floor({x})))"),
                    "V_CVT_RPI_I32_F32" => format!("uint(int(floor({x} + 0.5f)))"),
                    "V_CVT_F32_I32" => self.fout(i, format!("float(int({u}))")),
                    "V_CVT_F32_U32" => self.fout(i, format!("float({u})")),
                    "V_RCP_F32" => self.fout(i, format!("1.0f / {x}")),
                    "V_RSQ_F32" => self.fout(i, format!("rsqrt({x})")),
                    "V_SQRT_F32" => self.fout(i, format!("sqrt({x})")),
                    "V_EXP_F32" => self.fout(i, format!("exp2({x})")),
                    "V_LOG_F32" => self.fout(i, format!("log2({x})")),
                    "V_FLOOR_F32" => self.fout(i, format!("floor({x})")),
                    "V_CEIL_F32" => self.fout(i, format!("ceil({x})")),
                    "V_TRUNC_F32" => self.fout(i, format!("trunc({x})")),
                    "V_RNDNE_F32" => self.fout(i, format!("round({x})")),
                    "V_FRACT_F32" => self.fout(i, format!("frac({x})")),
                    "V_SIN_F32" => self.fout(i, format!("sin({x} * 6.2831853071795864f)")),
                    "V_COS_F32" => self.fout(i, format!("cos({x} * 6.2831853071795864f)")),
                    "V_NOT_B32" => format!("~{u}"),
                    "V_BFREV_B32" => format!("reversebits({u})"),
                    "V_CVT_F32_F16" => self.fout(i, format!("f16tof32({u} & 0xFFFFu)")),
                    _ => self.to_f16(&x)?,
                };
                let v = self.vgpr(d);
                self.line(format!("{v} = {e};"));
            }
            "V_LSHLREV_B32" | "V_LSHRREV_B32" | "V_ASHRREV_I32" | "V_AND_B32" | "V_OR_B32" | "V_XOR_B32" | "V_SUB_NC_U32" | "V_SUBREV_NC_U32" | "V_MUL_LO_U32" | "V_MUL_HI_U32" | "V_MUL_U32_U24" | "V_MUL_I32_I24" | "V_MIN_U32" | "V_MAX_U32" | "V_MIN_I32" | "V_MAX_I32" | "V_SUBREV_F32" | "V_LSHL_ADD_U32" | "V_ADD_LSHL_U32" | "V_LSHL_OR_B32" | "V_AND_OR_B32" | "V_OR3_B32" | "V_XOR3_B32" | "V_ADD3_U32" | "V_BFE_U32" | "V_BFE_I32" | "V_BFI_B32" | "V_MED3_F32" | "V_MIN3_F32" | "V_MAX3_F32" | "V_FMAMK_F32" | "V_FMAAK_F32" | "V_MED3_I32" | "V_MED3_U32" | "V_MIN3_I32" | "V_MIN3_U32" | "V_MAX3_I32" | "V_MAX3_U32" | "V_MAD_U32_U24" | "V_MAD_I32_I24" | "V_MUL_HI_I32" => {
                let (a, b, c, d) = self.vop_srcs(i);
                let three = matches!(i.name, "V_LSHL_ADD_U32" | "V_ADD_LSHL_U32" | "V_LSHL_OR_B32" | "V_AND_OR_B32" | "V_OR3_B32" | "V_XOR3_B32" | "V_ADD3_U32" | "V_BFE_U32" | "V_BFE_I32" | "V_BFI_B32" | "V_MED3_F32" | "V_MIN3_F32" | "V_MAX3_F32" | "V_MED3_I32" | "V_MED3_U32" | "V_MIN3_I32" | "V_MIN3_U32" | "V_MAX3_I32" | "V_MAX3_U32" | "V_MAD_U32_U24" | "V_MAD_I32_I24");
                let c = if three { c } else { Operand::Null };
                let (x, y) = (self.u(a)?, self.u(b)?);
                let z = if matches!(c, Operand::Null) { "0u".into() } else { self.u(c)? };
                let (fx, fy) = (self.fmod(i, 0, a)?, self.fmod(i, 1, b)?);
                let fz = if matches!(c, Operand::Null) { "0.0f".into() } else { self.fmod(i, 2, c)? };
                let k = i.literal().unwrap_or(0);
                let e = match i.name {
                    "V_LSHLREV_B32" => format!("{y} << ({x} & 31u)"),
                    "V_LSHRREV_B32" => format!("{y} >> ({x} & 31u)"),
                    "V_ASHRREV_I32" => format!("uint(int({y}) >> ({x} & 31u))"),
                    "V_AND_B32" => format!("{x} & {y}"),
                    "V_OR_B32" => format!("{x} | {y}"),
                    "V_XOR_B32" => format!("{x} ^ {y}"),
                    "V_SUB_NC_U32" => format!("{x} - {y}"),
                    "V_SUBREV_NC_U32" => format!("{y} - {x}"),
                    "V_MUL_LO_U32" => format!("{x} * {y}"),
                    "V_MUL_HI_U32" => format!("uint((uint64_t({x}) * uint64_t({y})) >> 32)"),
                    "V_MUL_U32_U24" => format!("({x} & 0xFFFFFFu) * ({y} & 0xFFFFFFu)"),
                    "V_MUL_I32_I24" => format!("uint((int({x} << 8u) >> 8) * (int({y} << 8u) >> 8))"),
                    "V_MIN_U32" => format!("min({x}, {y})"),
                    "V_MAX_U32" => format!("max({x}, {y})"),
                    "V_MIN_I32" => format!("uint(min(int({x}), int({y})))"),
                    "V_MAX_I32" => format!("uint(max(int({x}), int({y})))"),
                    "V_SUBREV_F32" => self.fout(i, format!("{fy} - {fx}")),
                    "V_LSHL_ADD_U32" => format!("({x} << ({y} & 31u)) + {z}"),
                    "V_ADD_LSHL_U32" => format!("({x} + {y}) << ({z} & 31u)"),
                    "V_LSHL_OR_B32" => format!("({x} << ({y} & 31u)) | {z}"),
                    "V_AND_OR_B32" => format!("({x} & {y}) | {z}"),
                    "V_OR3_B32" => format!("{x} | {y} | {z}"),
                    "V_XOR3_B32" => format!("{x} ^ {y} ^ {z}"),
                    "V_ADD3_U32" => format!("{x} + {y} + {z}"),
                    "V_BFE_U32" => format!("bb_bfe({x}, {y} & 31u, {z} & 31u)"),
                    "V_BFE_I32" => format!("bb_bfe_i({x}, {y} & 31u, {z} & 31u)"),
                    "V_BFI_B32" => format!("({x} & {y}) | (~{x} & {z})"),
                    "V_MED3_F32" => self.fout(i, format!("max(min({fx}, {fy}), min(max({fx}, {fy}), {fz}))")),
                    "V_MED3_I32" => format!("uint(max(min(int({x}), int({y})), min(max(int({x}), int({y})), int({z}))))"),
                    "V_MED3_U32" => format!("max(min({x}, {y}), min(max({x}, {y}), {z}))"),
                    "V_MIN3_I32" => format!("uint(min(min(int({x}), int({y})), int({z})))"),
                    "V_MIN3_U32" => format!("min(min({x}, {y}), {z})"),
                    "V_MAX3_I32" => format!("uint(max(max(int({x}), int({y})), int({z})))"),
                    "V_MAX3_U32" => format!("max(max({x}, {y}), {z})"),
                    "V_MAD_U32_U24" => format!("({x} & 0xFFFFFFu) * ({y} & 0xFFFFFFu) + {z}"),
                    "V_MAD_I32_I24" => format!("uint((int({x} << 8u) >> 8u) * (int({y} << 8u) >> 8u)) + {z}"),
                    "V_MUL_HI_I32" => format!("uint((int64_t(int({x})) * int64_t(int({y}))) >> 32)"),
                    "V_MIN3_F32" => self.fout(i, format!("min(min({fx}, {fy}), {fz})")),
                    "V_MAX3_F32" => self.fout(i, format!("max(max({fx}, {fy}), {fz})")),
                    "V_FMAMK_F32" => format!("asuint(mad({fx}, asfloat({k}u), {fy}))"),
                    _ => format!("asuint(mad({fx}, {fy}, asfloat({k}u)))"),
                };
                let v = self.vgpr(d);
                self.line(format!("{v} = {e};"));
            }
            "BUFFER_LOAD_DWORD" | "BUFFER_LOAD_DWORDX2" | "BUFFER_LOAD_DWORDX3" | "BUFFER_LOAD_DWORDX4" | "TBUFFER_LOAD_FORMAT_X" | "TBUFFER_LOAD_FORMAT_XY" | "TBUFFER_LOAD_FORMAT_XYZ" | "TBUFFER_LOAD_FORMAT_XYZW" => {
                self.buffer_load(i)?;
            }
            "GLOBAL_LOAD_DWORD" | "GLOBAL_LOAD_DWORDX2" | "GLOBAL_LOAD_DWORDX3" | "GLOBAL_LOAD_DWORDX4" | "GLOBAL_LOAD_UBYTE" | "GLOBAL_LOAD_SBYTE" | "GLOBAL_LOAD_USHORT" | "GLOBAL_LOAD_SSHORT" | "GLOBAL_STORE_DWORD" | "GLOBAL_STORE_DWORDX2" | "GLOBAL_STORE_DWORDX3" | "GLOBAL_STORE_DWORDX4" => {
                self.global_mem(i)?;
            }
            n if n.starts_with("IMAGE_SAMPLE") || n.starts_with("IMAGE_GATHER4") => self.image_sample(i)?,
            "IMAGE_GET_LOD" => self.image_get_lod(i)?,
            n if (n.starts_with("V_CMP_") || n.starts_with("V_CMPX_")) && (n.ends_with("_F32") || n.ends_with("_I32") || n.ends_with("_U32") || n.ends_with("CLASS_F16")) => {
                let cmpx = n.starts_with("V_CMPX_");
                let (a, b, d) = match i.format {
                    Format::Vopc => (i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as u8), 106),
                    _ => (i.src(40, 32), i.src(49, 41), i.bits(7, 0)),
                };
                let test = &n[if cmpx { 7 } else { 6 }..n.len() - 4];
                let e = if test == "CLASS" {
                    let f16 = n.ends_with("_F16");
                    let mut xs = self.u(a)?;
                    if f16 {
                        xs = format!("({xs} & 0xFFFFu)");
                    }
                    let sign = if f16 { "0x8000u" } else { "0x80000000u" };
                    if matches!(i.format, Format::Vop3a) {
                        if i.bits(8, 8) == 1 {
                            xs = format!("({xs} & ~{sign})");
                        }
                        if i.bits(61, 61) == 1 {
                            xs = format!("({xs} ^ {sign})");
                        }
                    }
                    let m = self.u(b)?;
                    format!("bb_class{}({xs}, {m})", if f16 { 16 } else { 32 })
                } else if n.ends_with("_F32") {
                    let (x, y) = (self.fmod(i, 0, a)?, self.fmod(i, 1, b)?);
                    match test {
                        "F" => "false".to_string(),
                        "LT" => format!("{x} < {y}"),
                        "EQ" => format!("{x} == {y}"),
                        "LE" => format!("{x} <= {y}"),
                        "GT" => format!("{x} > {y}"),
                        "LG" => format!("({x} < {y} || {x} > {y})"),
                        "GE" => format!("{x} >= {y}"),
                        "O" => format!("({x} == {x} && {y} == {y})"),
                        "U" => format!("({x} != {x} || {y} != {y})"),
                        "NGE" => format!("!({x} >= {y})"),
                        "NLG" => format!("!({x} < {y} || {x} > {y})"),
                        "NGT" => format!("!({x} > {y})"),
                        "NLE" => format!("!({x} <= {y})"),
                        "NEQ" => format!("!({x} == {y})"),
                        "NLT" => format!("!({x} < {y})"),
                        "TRU" => "true".to_string(),
                        t => return err(format!("float compare {t} is not written yet")),
                    }
                } else {
                    let (x, y) = (self.u(a)?, self.u(b)?);
                    let (x, y) = if n.ends_with("_I32") { (format!("int({x})"), format!("int({y})")) } else { (x, y) };
                    let op = match test { "LT" => "<", "EQ" => "==", "LE" => "<=", "GT" => ">", "NE" | "LG" => "!=", "GE" => ">=", "F" => "", "T" => "", t => return err(format!("integer compare {t} is not written yet")) };
                    match test { "F" => "false".into(), "T" => "true".into(), _ => format!("{x} {op} {y}") }
                };
                let split = self.masked && self.cur_uniform && !self.ex_uniform && !cmpx && self.ex_id.is_some();
                let mut split_of = None;
                let e = if split {
                    let u = self.new_mask(true);
                    self.line(format!("lm{u} = {e};"));
                    split_of = Some((self.ex_id.unwrap(), u));
                    format!("lm{u}")
                } else {
                    e
                };
                let (e, uniform) = if self.masked { (format!("bb_ex && ({e})"), self.cur_uniform && self.ex_uniform) } else { (e, self.cur_uniform) };
                if self.masked {
                    self.ex_read()?;
                }
                let mut f = if self.masked { self.exec_facts() } else { MaskFacts::default() };
                f.split = split_of;
                if cmpx {
                    self.set_exec_f(format!("({e})"), uniform, false, f)?;
                } else {
                    let id = self.new_mask(uniform);
                    self.mfacts[id as usize] = f;
                    self.line(format!("lm{id} = {e};"));
                    self.set_mask(d, id);
                }
            }
            "V_ADD_CO_U32" | "V_SUB_CO_U32" | "V_SUBREV_CO_U32" | "V_ADD_CO_CI_U32" | "V_SUB_CO_CI_U32" | "V_SUBREV_CO_CI_U32" => {
                let (a, b, c, d) = self.vop_srcs(i);
                if i.format == Format::Vop3b && i.bits(15, 15) == 1 {
                    return err(format!("{} with clamp is not written yet", i.name));
                }
                let ci = i.name.contains("_CI_");
                let (sdst, cin_op) = if i.format == Format::Vop2 { (106u32, Operand::VccLo) } else { (i.bits(14, 8), c) };
                let (x, y) = (self.u(a)?, self.u(b)?);
                let uniform_in = self.cur_uniform;
                let (cin, cu) = if ci {
                    let (m, u) = self.mask_expr(cin_op)?;
                    (format!("({m} ? 1u : 0u)"), u)
                } else {
                    ("0u".to_string(), true)
                };
                let (p, q) = if i.name.starts_with("V_SUBREV") { (y, x) } else { (x, y) };
                let t = format!("t{}", i.at);
                let add = i.name.starts_with("V_ADD");
                if add {
                    self.line(format!("uint64_t {t} = uint64_t({p}) + uint64_t({q}) + uint64_t({cin});"));
                } else {
                    self.line(format!("uint64_t {t} = uint64_t({q}) + uint64_t({cin});"));
                }
                let v = self.vgpr(d);
                if add {
                    self.line(format!("{v} = uint({t});"));
                } else {
                    self.line(format!("{v} = {p} - {q} - {cin};"));
                }
                let carry = if add { format!("(({t} >> 32) != 0)") } else { format!("({t} > uint64_t({p}))") };
                let (carry, uniform) = if self.masked { (format!("(bb_ex && {carry})"), uniform_in && cu && self.ex_uniform) } else { (carry, uniform_in && cu) };
                if sdst == 126 || sdst >= 106 && sdst != 106 && !(self.wave32 && sdst == 107) {
                    return err(format!("{} carry into special register {sdst} is not written yet", i.name));
                }
                let id = self.new_mask(uniform);
                if self.masked {
                    self.ex_read()?;
                    self.mfacts[id as usize] = self.exec_facts();
                }
                self.line(format!("lm{id} = {carry};"));
                self.set_mask(sdst, id);
            }
            "V_CNDMASK_B32" => {
                let (a, b, mask) = match i.format {
                    Format::Vop2 => (i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as u8), Operand::VccLo),
                    _ => (i.src(40, 32), i.src(49, 41), i.src(58, 50)),
                };
                let modified = i.format != Format::Vop2 && (i.bits(9, 8) != 0 || i.bits(62, 61) != 0);
                let m = self.mask_lanes(mask)?;
                let d = if i.format == Format::Vop2 { i.bits(24, 17) } else { i.bits(7, 0) };
                let (x, y) = if modified { (format!("asuint({})", self.fmod(i, 0, a)?), format!("asuint({})", self.fmod(i, 1, b)?)) } else { (self.u(a)?, self.u(b)?) };
                let v = self.vgpr(d);
                self.line(format!("{v} = {m} ? {y} : {x};"));
            }
            "S_AND_B64" | "S_OR_B64" | "S_XOR_B64" | "S_ANDN2_B64" | "S_ORN2_B64" | "S_NAND_B64" | "S_NOR_B64" | "S_XNOR_B64" => self.mask_op(i)?,
            "IMAGE_LOAD" | "IMAGE_STORE" => self.image_load_store(i)?,

            "V_INTERP_P1_F32" => {
                let d = i.bits(25, 18) as u8;
                self.p1.insert(d, (i.bits(15, 10), i.bits(9, 8)));
                self.vgpr(d as u32);
            }
            "V_INTERP_P2_F32" => {
                let d = i.bits(25, 18);
                let (attr, ch) = (i.bits(15, 10), i.bits(9, 8));
                if self.p1.remove(&(d as u8)) != Some((attr, ch)) {
                    return err(format!("V_INTERP_P2 of attr{attr} without its P1 is not written yet"));
                }
                self.linear.insert(attr, ());
                let v = self.vgpr(d);
                self.line(format!("{v} = asuint(input.a{attr}.{});", ['x', 'y', 'z', 'w'][ch as usize]));
            }
            "V_INTERP_P1LL_F16" | "V_INTERP_P1LV_F16" | "V_INTERP_P2_F16" => {
                let f = i.bits(40, 32);
                let (attr, ch, word) = (f & 0x3F, (f >> 6) & 3, (f >> 8) & 1);
                let d = i.bits(7, 0);
                if i.name != "V_INTERP_P2_F16" {
                    self.p1h.insert(d, (attr, ch, word));
                    self.vgpr(d);
                } else {
                    let p1 = i.bits(58, 50);
                    if p1 < 256 || self.p1h.remove(&(p1 - 256)) != Some((attr, ch, word)) {
                        return err(format!("V_INTERP_P2_F16 of attr{attr} without its P1 is not written yet"));
                    }
                    self.halves.insert(attr);
                    let src = format!("input.{}{attr}.{}", if word == 1 { 'u' } else { 'l' }, ['x', 'y', 'z', 'w'][ch as usize]);
                    let v = self.vgpr(d);
                    let (keep, shift) = if i.bits(14, 14) == 1 { (0x0000_FFFFu32, 16) } else { (0xFFFF_0000, 0) };
                    self.line(format!("{v} = ({v} & {keep:#x}u) | ((f32tof16({src}) & 0xFFFFu) << {shift}u);"));
                }
            }
            "V_INTERP_MOV_F32" => {
                let d = i.bits(25, 18);
                let (attr, ch) = (i.bits(15, 10), i.bits(9, 8));
                if i.bits(7, 0) != 2 {
                    return err("V_INTERP_MOV of P10/P20 is not written yet".into());
                }
                self.flat.insert(attr, ());
                let v = self.vgpr(d);
                self.line(format!("{v} = asuint(input.f{attr}.{});", ['x', 'y', 'z', 'w'][ch as usize]));
            }
            "EXP" => self.export(i)?,
            n => return err(format!("{n} is not written yet")),
        }
        Ok(())
    }

    fn scalar_carry(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        if d >= 106 {
            return err(format!("{} into special register {d} is not written yet", i.name));
        }
        self.check_scc()?;
        let (x, y) = (self.u(i.src(7, 0))?, self.u(i.src(15, 8))?);
        let t = format!("sc{}", i.at);
        self.line(format!("uint {t}a = {x};"));
        self.line(format!("uint {t}b = {y};"));
        if i.name == "S_ADDC_U32" {
            self.line(format!("uint {t}sum = {t}a + {t}b;"));
            self.line(format!("uint {t} = {t}sum + scc;"));
            self.line(format!("scc = ({t}sum < {t}a || {t} < {t}sum) ? 1u : 0u;"));
        } else {
            self.line(format!("uint {t}diff = {t}a - {t}b;"));
            self.line(format!("uint {t} = {t}diff - scc;"));
            self.line(format!("scc = ({t}a < {t}b || {t} > {t}diff) ? 1u : 0u;"));
        }
        self.line(format!("s{d} = {t};"));
        self.declare_s(d);
        Ok(())
    }

    fn sop2(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        let (a, b) = (i.src(7, 0), i.src(15, 8));
        let pack_exec = matches!(d, 126 | 127) && matches!(i.name, "S_PACK_LL_B32_B16" | "S_PACK_LH_B32_B16" | "S_PACK_HH_B32_B16");
        if i.name == "S_BFM_B32" && matches!(d, 126 | 127) {
            let (x, y) = (self.u(a)?, self.u(b)?);
            let e = format!("(((1u << ({x} & 31u)) - 1u) << ({y} & 31u))");
            return self.scalar_exec(d, &e);
        }
        let (sa, sb) = (self.sval(a), self.sval(b));
        if let Some(r) = self.h37_field(i, d, &sa, &sb) {
            return r;
        }
        let opaque = |x: &S| matches!(x, S::DescDerived) || matches!(x, S::Desc { index, table, .. } if is_run(index) || !matches!(**table, S::Table(_)));
        if opaque(&sa) || opaque(&sb) {
            self.sset(d, S::DescDerived);
            return Ok(());
        }
        if (self.holds_desc_value(&sa) || self.holds_desc_value(&sb)) && self.desc_sop(i, d, &sa, Some(&sb))? {
            return Ok(());
        }
        if let Some(r) = self.wave_info_sop2(i) {
            return r;
        }
        if matches!(sa, S::TgSize) || matches!(sb, S::TgSize) {
            let other = if matches!(sa, S::TgSize) { &sb } else { &sa };
            let w = if self.wave32 { 32 } else { 64 };
            let total = self.numthreads[0] * self.numthreads[1] * self.numthreads[2];
            let tg = format!("((({total}u + {w}u - 1u) / {w}u) | ((bb_gidx / {w}u) << 6))");
            let e = match (i.name, other) {
                ("S_AND_B32", S::Const(c)) if c & !0xFFF == 0 => format!("({tg} & {c}u)"),
                ("S_BFE_U32", S::Const(c)) if matches!(sa, S::TgSize) && (c & 31) + ((c >> 16) & 0x7F) <= 12 => format!("bb_bfe({tg}, {}u, {}u)", c & 31, (c >> 16) & 0x7F),
                ("S_BFE_U32", S::Const(c)) if matches!(sa, S::TgSize) && (c & 31) >= 20 && (c & 31) + ((c >> 16) & 0x7F) <= 25 => format!("bb_bfe(((bb_gidx / {w}u) & 31u), {}u, {}u)", (c & 31) - 20, (c >> 16) & 0x7F),
                _ => return err(format!("{} on TG_SIZE with {other:?} (only bits [11:0] are written)", i.name)),
            };
            if d >= 108 {
                return err(format!("{} into special register {d} is not written yet", i.name));
            }
            self.line(format!("s{d} = {e};"));
            self.line(format!("scc = s{d} != 0u ? 1u : 0u;"));
            self.declare_s(d);
            return Ok(());
        }
        if let ("S_AND_B32", S::RootTable(h), S::Const(_)) = (i.name, &sa, &sb) {
            self.sset(d, S::RootTable(*h));
            return Ok(());
        }
        if let ("S_OR_B32", S::User(k), S::Const(c)) | ("S_OR_B32", S::Const(c), S::User(k)) = (i.name, &sa, &sb) {
            if c & 0xFFFF == 0 && d < 108 {
                let v = format!("bb_user({k}) | {c}u");
                self.user_dwords = self.user_dwords.max(*k as u32 + 1);
                self.line(format!("scc = ({v}) != 0u ? 1u : 0u;"));
                self.sset(d, S::UserOr { k: *k, c: *c });
                return Ok(());
            }
        }
        if let (S::Const(x), S::Const(y)) = (&sa, &sb) {
            if let Some((v, scc)) = const_sop2(i.name, *x, *y) {
                if pack_exec {
                    return self.scalar_exec(d, &format!("{v}u"));
                }
                if self.h47_const_into_exec(i.name, d) {
                    return self.exec_const(v as u64, &format!("{} {v:#x}", i.name));
                }
                if d >= 108 {
                    return err(format!("{} into special register {d} is not written yet", i.name));
                }
                self.sset(d, S::Const(v));
                if let Some(c) = scc {
                    self.line(format!("scc = {}u;", c as u32));
                }
                return Ok(());
            }
        }
        let (x, y) = (self.u(a)?, self.u(b)?);
        let e = match i.name {
            "S_AND_B32" => format!("{x} & {y}"),
            "S_OR_B32" => format!("{x} | {y}"),
            "S_XOR_B32" => format!("{x} ^ {y}"),
            "S_ANDN2_B32" => format!("{x} & ~{y}"),
            "S_ORN2_B32" => format!("{x} | ~{y}"),
            "S_NAND_B32" => format!("~({x} & {y})"),
            "S_NOR_B32" => format!("~({x} | {y})"),
            "S_XNOR_B32" => format!("~({x} ^ {y})"),
            "S_ADD_U32" | "S_ADD_I32" => format!("{x} + {y}"),
            "S_SUB_U32" | "S_SUB_I32" => format!("{x} - {y}"),
            "S_MUL_I32" => format!("{x} * {y}"),
            "S_MUL_HI_U32" => format!("uint((uint64_t({x}) * uint64_t({y})) >> 32)"),
            "S_MUL_HI_I32" => format!("uint((int64_t(int({x})) * int64_t(int({y}))) >> 32)"),
            "S_LSHL_B32" => format!("{x} << ({y} & 31u)"),
            "S_LSHR_B32" => format!("{x} >> ({y} & 31u)"),
            "S_ASHR_I32" => format!("uint(int({x}) >> ({y} & 31u))"),
            "S_MIN_U32" => format!("min({x}, {y})"),
            "S_MAX_U32" => format!("max({x}, {y})"),
            "S_MIN_I32" => format!("uint(min(int({x}), int({y})))"),
            "S_MAX_I32" => format!("uint(max(int({x}), int({y})))"),
            "S_BFE_U32" => format!("bb_bfe({x}, {y} & 31u, ({y} >> 16) & 0x7Fu)"),
            "S_BFE_I32" => format!("bb_bfe_i({x}, {y} & 31u, ({y} >> 16) & 0x7Fu)"),
            "S_CSELECT_B32" => {
                self.check_scc()?;
                format!("scc != 0u ? {x} : {y}")
            }
            "S_PACK_LL_B32_B16" => format!("({x} & 0xFFFFu) | ({y} << 16u)"),
            "S_PACK_LH_B32_B16" => format!("({x} & 0xFFFFu) | ({y} & 0xFFFF0000u)"),
            "S_PACK_HH_B32_B16" => format!("({x} >> 16u) | ({y} & 0xFFFF0000u)"),
            "S_BFM_B32" => format!("((1u << ({x} & 31u)) - 1u) << ({y} & 31u)"),
            "S_LSHL1_ADD_U32" => format!("({x} << 1u) + {y}"),
            "S_LSHL2_ADD_U32" => format!("({x} << 2u) + {y}"),
            "S_LSHL3_ADD_U32" => format!("({x} << 3u) + {y}"),
            _ => format!("({x} << 4u) + {y}"),
        };
        if pack_exec {
            return self.scalar_exec(d, &e);
        }
        if d >= 108 {
            return err(format!("{} into special register {d} is not written yet", i.name));
        }
        let t = format!("t{}", i.at);
        let scc = match i.name {
            "S_AND_B32" | "S_OR_B32" | "S_XOR_B32" | "S_ANDN2_B32" | "S_ORN2_B32" | "S_NAND_B32" | "S_NOR_B32" | "S_XNOR_B32" | "S_LSHL_B32" | "S_LSHR_B32" | "S_ASHR_I32" | "S_BFE_U32" | "S_BFE_I32" => Some(format!("{t} != 0u")),
            "S_ADD_U32" => Some(format!("{t} < {x}")),
            "S_SUB_U32" => Some(format!("{y} > {x}")),
            "S_ADD_I32" => Some(format!("((~({x} ^ {y}) & ({x} ^ {t})) >> 31u) != 0u")),
            "S_SUB_I32" => Some(format!("((({x} ^ {y}) & ({x} ^ {t})) >> 31u) != 0u")),
            "S_LSHL1_ADD_U32" => Some(format!("((uint64_t({x}) << 1) + uint64_t({y})) >= 0x100000000ull")),
            "S_LSHL2_ADD_U32" => Some(format!("((uint64_t({x}) << 2) + uint64_t({y})) >= 0x100000000ull")),
            "S_LSHL3_ADD_U32" => Some(format!("((uint64_t({x}) << 3) + uint64_t({y})) >= 0x100000000ull")),
            "S_LSHL4_ADD_U32" => Some(format!("((uint64_t({x}) << 4) + uint64_t({y})) >= 0x100000000ull")),
            "S_MIN_U32" => Some(format!("{x} < {y}")),
            "S_MAX_U32" => Some(format!("{x} > {y}")),
            "S_MIN_I32" => Some(format!("int({x}) < int({y})")),
            "S_MAX_I32" => Some(format!("int({x}) > int({y})")),
            _ => None,
        };
        self.line(format!("uint {t} = {e};"));
        if let Some(c) = scc {
            self.line(format!("scc = ({c}) ? 1u : 0u;"));
        }
        self.line(format!("s{d} = {t};"));
        self.declare_s(d);
        let lin = |x: &S| match x {
            S::User(k) => Some((Src::User(*k), 1u32, 0u32)),
            S::Lin { src, mul, add } => Some((*src, *mul, *add)),
            _ => None,
        };
        let r = match (i.name, lin(&sa), lin(&sb), &sa, &sb) {
            ("S_LSHL_B32", Some((k, m, a)), _, _, S::Const(c)) => Some((k, m.wrapping_shl(c & 31), a.wrapping_shl(c & 31))),
            ("S_MUL_I32", Some((k, m, a)), _, _, S::Const(c)) | ("S_MUL_I32", _, Some((k, m, a)), S::Const(c), _) => Some((k, m.wrapping_mul(*c), a.wrapping_mul(*c))),
            ("S_ADD_U32" | "S_ADD_I32", Some((k, m, a)), _, _, S::Const(c)) | ("S_ADD_U32" | "S_ADD_I32", _, Some((k, m, a)), S::Const(c), _) => Some((k, m, a.wrapping_add(*c))),
            _ => None,
        };
        if let Some((src, mul, add)) = r {
            self.sset(d, S::Lin { src, mul, add });
        } else if d < 106 {
            let op = match i.name {
                "S_ADD_U32" | "S_ADD_I32" => Some("add"),
                "S_SUB_U32" | "S_SUB_I32" => Some("sub"),
                "S_MUL_I32" => Some("mul"),
                "S_LSHL_B32" => Some("shl"),
                "S_LSHR_B32" => Some("shr"),
                "S_ASHR_I32" => Some("ashr"),
                "S_AND_B32" => Some("and"),
                "S_OR_B32" => Some("or"),
                "S_XOR_B32" => Some("xor"),
                "S_MIN_U32" => Some("min_u"),
                "S_MAX_U32" => Some("max_u"),
                "S_MIN_I32" => Some("min_i"),
                "S_MAX_I32" => Some("max_i"),
                "S_BFE_U32" => Some("bfe_u"),
                "S_BFE_I32" => Some("bfe_i"),
                "S_LSHL1_ADD_U32" | "S_LSHL2_ADD_U32" | "S_LSHL3_ADD_U32" | "S_LSHL4_ADD_U32" => Some("lshl_add"),
                "S_PACK_LL_B32_B16" | "S_PACK_LH_B32_B16" | "S_PACK_HH_B32_B16" => Some("pack"),
                _ => None,
            };
            if let (Some(op), Some(x), Some(y)) = (op, self.draw_expr(&sa), self.draw_expr(&sb)) {
                let e = if op == "lshl_add" {
                    let n = (i.name.as_bytes()[6] - b'0') as u32;
                    Expr::Op("add", Box::new(Expr::Op("shl", Box::new(x), Box::new(Expr::Const(n)))), Box::new(y))
                } else if let Some(e) = pack_expr(i.name, x.clone(), y.clone()) {
                    e
                } else {
                    Expr::Op(op, Box::new(x), Box::new(y))
                };
                if let Some(v) = self.intern(e) {
                    self.s[d as usize] = v;
                }
            }
        }
        Ok(())
    }

    fn sop1(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        let a = i.src(7, 0);
        if matches!(i.name, "S_BCNT1_I32_B32" | "S_FF1_I32_B32" | "S_FLBIT_I32_B32") && (self.is_mask(a) || self.is_mask_hi(a)) {
            return self.mask_count(i);
        }
        let sa = self.sval(a);
        if matches!(sa, S::DescDerived) || matches!(&sa, S::Desc { index, table, .. } if is_run(index) || !matches!(**table, S::Table(_))) {
            self.sset(d, S::DescDerived);
            return Ok(());
        }
        if self.holds_desc_value(&sa) && self.desc_sop(i, d, &sa, None)? {
            return Ok(());
        }
        if let S::Const(c) = self.sval(a) {
            if let Some((v, scc)) = const_sop1(i.name, c) {
                if self.h37_brev_const(i.name, d, v) {
                    return Ok(());
                }
                if d >= 108 {
                    return err(format!("{} into special register {d} is not written yet", i.name));
                }
                self.sset(d, S::Const(v));
                if let Some(c) = scc {
                    self.line(format!("scc = {}u;", c as u32));
                }
                return Ok(());
            }
        }
        let x = self.u(a)?;
        let e = match i.name {
            "S_NOT_B32" => format!("~{x}"),
            "S_BREV_B32" => format!("reversebits({x})"),
            "S_BCNT1_I32_B32" => format!("countbits({x})"),
            "S_FF1_I32_B32" => format!("firstbitlow({x})"),
            "S_FLBIT_I32_B32" => format!("({x} == 0u ? 0xFFFFFFFFu : 31u - firstbithigh({x}))"),
            "S_SEXT_I32_I8" => format!("uint(int({x} << 24u) >> 24)"),
            "S_SEXT_I32_I16" => format!("uint(int({x} << 16u) >> 16)"),
            _ => format!("uint(abs(int({x})))"),
        };
        if d >= 108 {
            return err(format!("{} into special register {d} is not written yet", i.name));
        }
        self.line(format!("s{d} = {e};"));
        self.declare_s(d);
        if matches!(i.name, "S_NOT_B32" | "S_BCNT1_I32_B32" | "S_ABS_I32") {
            self.line(format!("scc = (s{d} != 0u) ? 1u : 0u;"));
        }
        Ok(())
    }

    fn declare_s(&mut self, d: u32) {
        self.sgprs_used = self.sgprs_used.max(d + 1);
        self.sset(d, S::Value);
    }

    fn new_mask(&mut self, uniform: bool) -> u32 {
        self.all_lanes.push(false);
        self.masks.push(uniform);
        self.mfacts.push(MaskFacts::default());
        self.mdef.push(MDef::Opaque);
        self.h65_made();
        (self.masks.len() - 1) as u32
    }

    fn idfacts(&self, id: u32) -> MaskFacts {
        let mut f = self.mfacts[id as usize].clone();
        if !f.within.contains(&id) {
            f.within.push(id);
            f.within.sort();
        }
        f
    }

    fn facts_in(&self, s: &[S], n: usize) -> MaskFacts {
        match s.get(n) {
            Some(S::Mask(id)) => self.idfacts(*id),
            Some(S::Const(0)) if self.mask_in(s, n).is_some() => MaskFacts::none(),
            _ => MaskFacts::default(),
        }
    }

    fn facts(&self, o: Operand) -> MaskFacts {
        match self.h18_norm(o) {
            Operand::ExecLo => self.exec_facts(),
            Operand::Int(0) => MaskFacts::none(),
            Operand::VccLo => self.facts_in(&self.s, 106),
            Operand::Sgpr(n) => self.facts_in(&self.s, n as usize),
            _ => MaskFacts::default(),
        }
    }

    fn exec_facts(&self) -> MaskFacts {
        match (self.masked, self.ex_id) {
            (true, Some(e)) => self.idfacts(e),
            _ => MaskFacts::default(),
        }
    }

    fn ex_read(&self) -> Result<(), Error> {
        if self.ex_poison {
            return err("EXEC after a loop or skipped block that lanes left differently (it depends on other lanes) is read: not written yet".into());
        }
        Ok(())
    }

    fn ex_state(&self) -> ExState {
        ExState { masked: self.masked, ex_uniform: self.ex_uniform, scc_bad: self.scc_bad, ex_id: self.ex_id, ex_poison: self.ex_poison, scc_mask: self.scc_mask, allow: self.allow.clone() }
    }

    fn set_ex_state(&mut self, e: &ExState) {
        (self.masked, self.ex_uniform, self.scc_bad, self.ex_id, self.ex_poison, self.scc_mask, self.allow) = (e.masked, e.ex_uniform, e.scc_bad, e.ex_id, e.ex_poison, e.scc_mask, e.allow.clone());
    }

    fn mask_any(&self, o: Operand) -> Result<(String, bool, MaskFacts), Error> {
        if matches!(o, Operand::ExecLo) {
            self.ex_read()?;
        }
        let f = self.facts(o);
        let (e, u) = self.mask_expr_raw(o)?;
        Ok((e, u, f))
    }

    fn mask_expr(&self, o: Operand) -> Result<(String, bool), Error> {
        let (e, u, f) = self.mask_any(o)?;
        if f.known.is_some() {
            return err(format!("{o:?} holds a lane mask known only on some lanes (written in a block the console skips when no lane runs it) where it is read whole: not written yet"));
        }
        Ok((e, u))
    }

    fn mask_expr_raw(&self, o: Operand) -> Result<(String, bool), Error> {
        let o = self.h18_norm(o);
        match o {
            Operand::ExecLo => Ok(if self.masked { ("bb_ex".into(), self.ex_uniform) } else { ("true".into(), true) }),
            Operand::Int(0) => Ok(("false".into(), true)),
            Operand::Int(-1) => Ok(("true".into(), true)),
            Operand::Int(c) if matches!(self.stage, Stage::Compute | Stage::Mesh) => Ok((self.const_lanes(c as i64 as u64), false)),
            Operand::Literal(c) if matches!(self.stage, Stage::Compute | Stage::Mesh) => Ok((self.const_lanes(c as u64), false)),
            Operand::Scc if matches!(self.stage, Stage::Compute | Stage::Mesh) && !self.scc_bad => Ok((format!("(scc != 0u && {})", self.const_lanes(1)), false)),
            Operand::VccLo | Operand::Sgpr(_) if self.mask_in(&self.s, if let Operand::Sgpr(n) = o { n as usize } else { 106 }).is_some() => {
                let (e, u, _) = self.mask_in(&self.s, if let Operand::Sgpr(n) = o { n as usize } else { 106 }).unwrap();
                Ok((e, u))
            }
            Operand::VccLo => match self.s[106] {
                S::Mask(id) if self.wave32 || self.h44_vcc_whole(id) => Ok((format!("lm{id}"), self.masks[id as usize])),
                S::Value | S::Const(_) if matches!(self.stage, Stage::Compute | Stage::Mesh) => self.mask_expr_raw(Operand::Sgpr(106)),
                ref other => err(format!("VCC holds {other:?} where a lane mask is read")),
            },
            Operand::VccHi if self.h47_vcc_hi_bits() || (self.wave32 && self.stage == Stage::Compute && matches!(self.s[107], S::Const(_))) => self.mask_expr_raw(Operand::Sgpr(107)),
            Operand::Sgpr(n) => match self.s[n as usize] {
                S::Mask(id) if self.wave32 || self.h51_sgpr_whole(n as u32, id) => Ok((format!("lm{id}"), self.masks[id as usize])),
                S::Value | S::Const(_) if matches!(self.stage, Stage::Compute | Stage::Mesh) => self.mask_value_in(&self.s, n as usize).map(|(e, u, _)| (e, u)).ok_or_else(|| Error(format!("s{n} does not contain a complete lane-mask value"))),
                ref other => err(format!("s{n} holds {other:?} where a lane mask is read")),
            },
            Operand::Int(_) | Operand::Literal(_) if self.h47_const_mask(o).is_some() => Ok((self.h47_const_mask(o).unwrap(), false)),
            o => err(format!("lane mask operand {o:?} is not written yet")),
        }
    }

    fn image_load_store(&mut self, i: &Instr) -> Result<(), Error> {
        let store = i.name == "IMAGE_STORE";
        let srsrc = i.bits(52, 48) * 4;
        let vaddr = i.bits(39, 32);
        let vdata = i.bits(47, 40);
        let dmask = i.bits(11, 8);
        let dim = i.bits(5, 3);
        let a16 = i.bits(62, 62) == 1;
        let d16 = i.bits(63, 63) == 1;
        if i.bits(16, 16) != 0 {
            return err(format!("{} with TFE is not written yet", i.name));
        }
        if d16 && !store && i.name != "IMAGE_LOAD" {
            return err(format!("{} with D16 is not written yet", i.name));
        }
        let coords = match dim {
            0 => 1,
            1 | 4 => 2,
            2 | 3 | 5 => 3,
            d => return err(format!("{} of dimension {d} is not written yet", i.name)),
        };
        let user_offset = match self.s[srsrc as usize].clone() {
            S::Desc { table, offset, i, index } => match *table {
                S::Table(u) => (u, offset + 4 * i as u32, index),
                t => return err(format!("an image descriptor from {t:?} is not written yet")),
            },
            other => return err(format!("s{srsrc} holds {other:?} where an image descriptor is used")),
        };
        let r = self.res(Resource::TableImage { user: user_offset.0, offset: user_offset.1, dim, uav: store, index: user_offset.2, d16 });
        let mut c = Vec::new();
        for k in 0..coords {
            let e = if a16 {
                let v = self.vgpr(addr_reg(i, vaddr, k / 2));
                if k % 2 == 0 { format!("({v} & 0xFFFFu)") } else { format!("({v} >> 16)") }
            } else {
                self.vgpr(addr_reg(i, vaddr, k))
            };
            c.push(e);
        }
        let at = format!("uint{coords}({})", c.join(", "));
        if store {
            let mut comps = Vec::new();
            let mut k = 0;
            for ch in 0..4 {
                if dmask >> ch & 1 == 1 {
                    comps.push(if d16 {
                        let v = self.vgpr(vdata + k / 2);
                        let lane = if k % 2 == 0 { format!("({v} & 0xFFFFu)") } else { format!("({v} >> 16)") };
                        format!("(bb_stride({r}) == 0u ? f16tof32({lane}) : (bb_stride({r}) == 1u ? asfloat({lane}) : asfloat(uint(int({lane} << 16u) >> 16u))))")
                    } else {
                        format!("asfloat({})", self.vgpr(vdata + k))
                    });
                    k += 1;
                } else {
                    comps.push("0.0f".into());
                }
            }
            self.line(format!("r{r}[{at}] = float4({});", comps.join(", ")));
        } else {
            let t = format!("c{}", i.at);
            let level = if i.name == "IMAGE_LOAD_MIP" {
                if a16 {
                    return err("IMAGE_LOAD_MIP with A16 is not written yet".into());
                }
                let reg = addr_reg(i, vaddr, coords);
                if !self.uniform.get(reg as usize).copied().unwrap_or(false) {
                    self.cur_uniform = false;
                }
                self.vgpr(reg)
            } else {
                "0".into()
            };
            let mip = if coords == 1 { format!("int2({at}, {level})") } else { format!("int{}({at}, {level})", coords + 1) };
            self.line(format!("float4 {t} = r{r}.Load({mip});"));
            if d16 {
                return self.d16_pack(&t, vdata, dmask, &user_offset.2);
            }
            let mut k = 0;
            for ch in 0..4 {
                if dmask >> ch & 1 == 1 {
                    let v = self.vgpr(vdata + k);
                    self.line(format!("{v} = asuint({t}.{});", ['x', 'y', 'z', 'w'][ch]));
                    k += 1;
                }
            }
        }
        Ok(())
    }

    fn inst_uniform(&self, i: &Instr) -> bool {
        let v = |n: u32| self.uniform.get(n as usize).copied().unwrap_or(false);
        let op = |o: Operand| match o {
            Operand::Vgpr(n) => v(n as u32),
            _ => true,
        };
        match i.format {
            Format::Vop1 => op(i.src(8, 0)),
            Format::Vop2 | Format::Vopc => {
                let mask = if i.name == "V_CNDMASK_B32" { self.mask_expr(Operand::VccLo).map(|(_, u)| u).unwrap_or(false) } else { true };
                op(i.src(8, 0)) && v(i.bits(16, 9)) && mask
            }
            Format::Vop3a | Format::Vop3b | Format::Vop3p => {
                let mask = if i.name == "V_CNDMASK_B32" { self.mask_expr(i.src(58, 50)).map(|(_, u)| u).unwrap_or(false) } else { true };
                op(i.src(40, 32)) && op(i.src(49, 41)) && op(i.src(58, 50)) && mask
            }
            Format::Mimg => {
                let n = match i.bits(5, 3) { 0 => 1, 1 | 4 => 2, _ => 3 };
                let regs = if i.bits(62, 62) == 1 { (n + 1) / 2 } else { n };
                (0..regs).all(|k| v(i.bits(39, 32) + k))
            }
            Format::Mubuf | Format::Mtbuf => (i.bits(12, 12) == 0 || v(i.bits(39, 32))) && (i.bits(13, 13) == 0 || v(i.bits(39, 32) + i.bits(12, 12))),
            Format::Vintrp | Format::Ds | Format::Flat | Format::Global | Format::Scratch => false,
            _ => true,
        }
    }

    fn vgpr_dests(&self, i: &Instr) -> Vec<u32> {
        let count = |name: &str| -> u32 {
            if name.ends_with("X4") || name.ends_with("XYZW") { 4 } else if name.ends_with("X3") || name.ends_with("XYZ") { 3 } else if name.ends_with("X2") || name.ends_with("XY") { 2 } else { 1 }
        };
        match i.format {
            Format::Vop1 | Format::Vop2 => vec![i.bits(24, 17)],
            Format::Vop3a | Format::Vop3b if i.op >= 256 && (i.name.ends_with("_B64") || i.name.ends_with("_I64") || i.name.ends_with("_U64") || i.name.ends_with("_F64")) => vec![i.bits(7, 0), i.bits(7, 0) + 1],
            Format::Vop3a | Format::Vop3b if i.op >= 256 => vec![i.bits(7, 0)],
            Format::Vop3p => vec![i.bits(7, 0)],
            Format::Vintrp => vec![i.bits(25, 18)],
            Format::Mubuf | Format::Mtbuf if i.name.contains("LOAD") => (0..count(i.name)).map(|k| i.bits(47, 40) + k).collect(),
            Format::Mimg if i.name.starts_with("IMAGE_GATHER4") => (0..4).map(|k| i.bits(47, 40) + k).collect(),
            Format::Mimg if i.name != "IMAGE_STORE" => (0..if i.bits(63, 63) == 1 { i.bits(11, 8).count_ones().div_ceil(2) } else { i.bits(11, 8).count_ones() }).map(|k| i.bits(47, 40) + k).collect(),
            Format::Ds if matches!(i.name, "DS_APPEND" | "DS_CONSUME") => vec![i.bits(63, 56)],
            Format::Ds if i.name.contains("READ") => (0..count(i.name)).map(|k| i.bits(63, 56) + k).collect(),
            _ => Vec::new(),
        }
    }

    fn exec(&mut self, i: &Instr) -> Result<(), Error> {
        if self.stage == Stage::Mesh && !self.ngg.inner {
            return self.mesh_exec(i);
        }
        self.h65_trace(i);
        self.h60_reads(i)?;
        self.h41_dead_check(i)?;
        self.lane_checks(i)?;
        self.h23_write(i);
        if matches!(i.format, Format::Vop1 | Format::Vop2) && i.bits(8, 0) == 250 {
            return self.dpp(i);
        }
        if matches!(i.format, Format::Vop1 | Format::Vop2 | Format::Vopc) && matches!(i.bits(8, 0), 233 | 234) {
            return self.dpp8(i);
        }
        if i.format == Format::Vopc && i.bits(8, 0) == 250 && self.stage == Stage::Compute {
            return self.dpp_compute(i);
        }
        if i.format == Format::Vopc && i.bits(8, 0) == 250 && self.stage == Stage::Pixel {
            return self.dpp_pixel_vopc(i);
        }
        self.lane_vgpr_uses(i)?;
        match i.name {
            "V_PERMLANE16_B32" | "V_PERMLANEX16_B32" => return self.permlane(i),
            "V_WRITELANE_B32" => return self.writelane(i),
            "V_READLANE_B32" => return self.readlane(i),
            _ => {}
        }
        let wrap = self.masked && !self.wrapping && self.lane_op(i);
        let start = self.body.len();
        let before: Vec<bool> = if wrap { self.uniform.clone() } else { Vec::new() };
        if wrap {
            self.wrapping = true;
            self.wrap_at = start;
        }
        let r = if matches!(i.format, Format::Vop1 | Format::Vop2 | Format::Vopc) && i.bits(8, 0) == 249 {
            self.sdwa(i)
        } else {
            self.cur_uniform = self.inst_uniform(i);
            if self.h23_compare(i) {
                self.cur_uniform = true;
            }
            let r = self.step(i).map(|_| {
                let u = self.cur_uniform;
                for d in self.vgpr_dests(i) {
                    if (d as usize) < self.uniform.len() {
                        self.uniform[d as usize] = u;
                    }
                }
            });
            self.h23_compare_end();
            r
        };
        if wrap {
            self.wrapping = false;
            let inner = self.body.split_off(self.wrap_at);
            if !inner.is_empty() {
                self.body.push_str("    if (bb_ex) {\n");
                for l in inner.lines() {
                    self.body.push_str("    ");
                    self.body.push_str(l);
                    self.body.push('\n');
                }
                self.body.push_str("    }\n");
            }
            for d in self.vgpr_dests(i) {
                let d = d as usize;
                if d < self.uniform.len() {
                    self.uniform[d] = self.uniform[d] && before[d] && self.ex_uniform;
                }
            }
        }
        if self.divergent_here() {
            for d in self.vgpr_dests(i) {
                if let Some(u) = self.uniform.get_mut(d as usize) {
                    *u = false;
                }
            }
        }
        self.h60_after(i, r.is_ok());
        r
    }

    fn mask_id_of(&self, o: Operand) -> Option<u32> {
        match o {
            Operand::VccLo => if let S::Mask(id) = self.s[106] { Some(id) } else { None },
            Operand::Sgpr(n) => if let S::Mask(id) = self.s[n as usize] { Some(id) } else { None },
            Operand::ExecLo => if self.masked { self.ex_id } else { None },
            _ => None,
        }
    }

    fn cndmask_within(&self, i: &Instr, g: u32) -> bool {
        if i.name != "V_CNDMASK_B32" {
            return false;
        }
        let (a, d, mask, a_mod) = match i.format {
            Format::Vop2 => (i.src(8, 0), i.bits(24, 17), Operand::VccLo, false),
            _ => (i.src(40, 32), i.bits(7, 0), i.src(58, 50), i.bits(8, 8) != 0 || i.bits(61, 61) != 0),
        };
        if a_mod || a != Operand::Vgpr(d as u8) {
            return false;
        }
        self.mask_id_of(mask).is_some_and(|id| id == g || self.mask_within(id, g) || self.mfacts[id as usize].lies_within(g))
    }

    fn lane_checks(&mut self, i: &Instr) -> Result<(), Error> {
        let gated = self.lane_op(i) || i.format == Format::Exp;
        if gated {
            if self.masked {
                self.ex_read()?;
            }
            let f = self.exec_facts();
            let masked = self.masked;
            if let Some(g) = self.guards.iter().find(|g| !(masked && (f.lies_within(**g) || self.ex_within(**g))) && !self.cndmask_within(i, **g)) {
                let ex = if masked { self.ex_id.map(|e| format!("lm{e}")).unwrap_or("?".into()) } else { "every lane".into() };
                return err(format!("{} runs in lanes outside lm{g}, which a branch on some lane of it may have left (EXEC {ex}): not written yet", i.name));
            }
            if let Some((_, a)) = self.allow.iter().find(|(_, a)| !(masked && (f.lies_within(*a) || self.ex_within(*a) || self.h34_quads_of(*a) || self.h57_quads_in_loop(*a))) && !self.cndmask_within(i, *a)) {
                return err(format!("{} runs in lanes outside lm{a} after a jump forward taken when no lane of it is on: not written yet", i.name));
            }
            if !(masked && f.none) {
                let ex = if masked { self.ex_id } else { None };
                for l in self.loops.iter_mut() {
                    let seen = match l.decisions.last_mut() {
                        Some(d) => &mut d.2,
                        None => &mut l.first,
                    };
                    if !seen.contains(&ex) {
                        seen.push(ex);
                    }
                }
            }
        }
        if self.divergent_here() {
            let n = i.name;
            let implicit = (n.starts_with("IMAGE_SAMPLE") || n.starts_with("IMAGE_GATHER4")) && !(n.contains("_LZ") || n.ends_with("_L") || n.contains("_L_") || n.contains("_D") || n.contains("_CD"));
            let mut first_lane = n == "V_READFIRSTLANE_B32" && matches!(i.src(8, 0), Operand::Vgpr(v) if !self.uniform.get(v as usize).copied().unwrap_or(false));
            if first_lane && self.wave32 && self.masked && self.discarding == 0 && self.allow.is_empty() {
                let n_loops = self.loops.len();
                if let (Some(e), Some(l)) = (self.ex_id, self.loops.last()) {
                    if l.divergent && self.div_depth == l.div_at && self.loops[..n_loops - 1].iter().all(|o| !o.divergent) && !self.ex_poison {
                        let k = l.decisions.len();
                        self.loops.last_mut().unwrap().first_lanes.push((k, e));
                        first_lane = false;
                    }
                }
            }
            let cross = matches!(i.format, Format::Vop1 | Format::Vop2 | Format::Vopc) && matches!(i.bits(8, 0), 250 | 233 | 234)
                || n.starts_with("S_WQM")
                || n == "IMAGE_GET_LOD"
                || first_lane
                || matches!(n, "V_READLANE_B32" | "V_WRITELANE_B32" | "DS_SWIZZLE_B32" | "DS_PERMUTE_B32" | "DS_BPERMUTE_B32");
            if implicit || cross {
                return err(format!("{n} in a loop that lanes leave at different passes (the PC's threads there are divergent) is not written yet"));
            }
        }
        Ok(())
    }

    fn divergent_here(&self) -> bool {
        self.div_depth > 0 || self.loops.iter().any(|l| l.divergent)
    }

    fn lane_op(&self, i: &Instr) -> bool {
        match i.format {
            Format::Vopc => false,
            Format::Vop3a | Format::Vop3b if i.op < 256 => false,
            Format::Vop1 | Format::Vop2 | Format::Vop3a | Format::Vop3b | Format::Vop3p | Format::Vintrp | Format::Mubuf | Format::Mtbuf | Format::Mimg | Format::Ds | Format::Flat | Format::Global | Format::Scratch => !matches!(i.name, "V_READFIRSTLANE_B32" | "V_READLANE_B32"),
            _ => false,
        }
    }

    fn sop_wide(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        if matches!(d, 106 | 126) && matches!(i.name, "S_BFM_B64" | "S_BITREPLICATE_B64_B32") {
            return self.wide_into_mask(i);
        }
        if d >= 106 && !(i.name == "S_NOT_B64" && d == 126) {
            return err(format!("{} into special register {d} is not written yet", i.name));
        }
        let t = format!("t{}", i.at);
        let c32 = |tx: &Tx, o: Operand| match tx.sval(o) { S::Const(c) => Some(c as u64), _ => None };
        let c64 = |tx: &Tx, o: Operand| -> Option<u64> {
            match o {
                Operand::Sgpr(n) => match (tx.s[n as usize].clone(), tx.s[n as usize + 1].clone()) {
                    (S::Const(lo), S::Const(hi)) => Some((hi as u64) << 32 | lo as u64),
                    _ => None,
                },
                Operand::Int(v) => Some(v as i64 as u64),
                Operand::Literal(l) => Some(l as u64),
                _ => None,
            }
        };
        let folded: Option<u64> = match i.name {
            "S_BFM_B64" => match (c32(self, i.src(7, 0)), c32(self, i.src(15, 8))) {
                (Some(a), Some(b)) => Some(((1u64 << (a & 63)).wrapping_sub(1)) << (b & 63)),
                _ => None,
            },
            "S_BITSET1_B64" => match (c32(self, i.src(7, 0)), c64(self, Operand::Sgpr(d as u8))) {
                (Some(b), Some(x)) => Some(x | 1u64 << (b & 63)),
                _ => None,
            },
            "S_NOT_B64" if !self.is_mask(i.src(7, 0)) && d != 126 => c64(self, i.src(7, 0)).map(|x| !x),
            "S_BITREPLICATE_B64_B32" => c32(self, i.src(7, 0)).map(|x| (0..32).fold(0u64, |acc, k| if x >> k & 1 == 1 { acc | 3u64 << (2 * k) } else { acc })),
            _ => None,
        };
        if let Some(v) = folded {
            self.sset(d, S::Const(v as u32));
            self.sset(d + 1, S::Const((v >> 32) as u32));
            if i.name == "S_NOT_B64" {
                self.line(format!("scc = {}u;", (v != 0) as u32));
            }
            return Ok(());
        }
        if i.name == "S_BITSET1_B32" {
            if let (Some(b), S::Const(x)) = (c32(self, i.src(7, 0)), self.s[d as usize].clone()) {
                self.sset(d, S::Const(x | 1 << (b & 31)));
                return Ok(());
            }
        }
        let pair = |tx: &mut Tx, e: String| {
            tx.line(format!("uint64_t {t} = {e};"));
            tx.line(format!("s{d} = uint({t});"));
            tx.line(format!("s{} = uint({t} >> 32);", d + 1));
            tx.declare_s(d);
            tx.declare_s(d + 1);
        };
        match i.name {
            "S_BFM_B64" => {
                let (a, b) = (self.u(i.src(7, 0))?, self.u(i.src(15, 8))?);
                pair(self, format!("((uint64_t(1) << ({a} & 63u)) - uint64_t(1)) << ({b} & 63u)"));
            }
            "S_BITSET1_B32" => {
                let b = self.u(i.src(7, 0))?;
                let x = self.u(Operand::Sgpr(d as u8))?;
                self.line(format!("s{d} = {x} | (1u << ({b} & 31u));"));
                self.declare_s(d);
            }
            "S_BITSET1_B64" => {
                let b = self.u(i.src(7, 0))?;
                let (lo, hi) = self.pair(Operand::Sgpr(d as u8))?;
                pair(self, format!("(uint64_t({hi}) << 32 | uint64_t({lo})) | (uint64_t(1) << ({b} & 63u))"));
            }
            "S_NOT_B64" => {
                let src = i.src(7, 0);
                if self.is_mask(src) || d == 126 {
                    return self.not_mask(i);
                }
                let (lo, hi) = self.pair(src)?;
                pair(self, format!("~(uint64_t({hi}) << 32 | uint64_t({lo}))"));
                self.line(format!("scc = {t} != 0 ? 1u : 0u;"));
            }
            _ => {
                let x = self.u(i.src(7, 0))?;
                self.line(format!("uint64_t {t} = uint64_t({x});"));
                for (sh, m) in [(16, "0x0000FFFF0000FFFF"), (8, "0x00FF00FF00FF00FF"), (4, "0x0F0F0F0F0F0F0F0F"), (2, "0x3333333333333333"), (1, "0x5555555555555555")] {
                    self.line(format!("{t} = ({t} | ({t} << {sh})) & {m}ull;"));
                }
                self.line(format!("{t} = {t} | ({t} << 1);"));
                self.line(format!("s{d} = uint({t});"));
                self.line(format!("s{} = uint({t} >> 32);", d + 1));
                self.declare_s(d);
                self.declare_s(d + 1);
            }
        }
        Ok(())
    }

    fn mask_op(&mut self, i: &Instr) -> Result<(), Error> {
        if self.project_mask_outside_exec(i)? {
            return Ok(());
        }
        let h60_mark = self.swrites.len();
        let d = i.bits(22, 16);
        let (a, b) = (i.src(7, 0), i.src(15, 8));
        let (x, ux, fx) = self.mask_any(a)?;
        let (y, uy, fy) = self.mask_any(b)?;
        let (ra, rb) = (self.mref(a), self.mref(b));
        let op = i.name.trim_end_matches("_B64").trim_end_matches("_B32");
        let e = match op {
            "S_AND" => format!("({x} && {y})"),
            "S_OR" => format!("({x} || {y})"),
            "S_XOR" => format!("({x} != {y})"),
            "S_ANDN2" => format!("({x} && !{y})"),
            "S_ORN2" => format!("({x} || !{y})"),
            "S_NAND" => format!("!({x} && {y})"),
            "S_NOR" => format!("!({x} || {y})"),
            _ => format!("({x} == {y})"),
        };
        let f = match op {
            "S_AND" => MaskFacts::and(&fx, &fy),
            "S_OR" | "S_XOR" => MaskFacts::or(&fx, &fy),
            "S_ANDN2" => MaskFacts::andn2(&fx, &fy),
            "S_NAND" => MaskFacts { known: MaskFacts::and(&fx, &fy).known, ..MaskFacts::default() },
            "S_ORN2" => MaskFacts::orn2(&fx, &fy),
            _ => MaskFacts::other(&fx, &fy),
        };
        let f = self.h33_refine(op, b, ra, rb, &fx, &fy, f);
        let f = self.h35_refine(op, ra, rb, &fx, &fy, f);
        let mut f = f;
        if f.known.is_none() && matches!(op, "S_AND" | "S_OR") {
            let mut uniform_test: Option<(u32, String)> = None;
            match (fx.split, fy.split) {
                (Some((e1, u1)), Some((e2, u2))) if e1 == e2 => {
                    let o = if op == "S_AND" { "&&" } else { "||" };
                    uniform_test = Some((e1, format!("lm{u1} {o} lm{u2}")));
                }
                _ if op == "S_AND" => {
                    for (fs, other, other_e, other_u) in [(&fx, b, &y, uy), (&fy, a, &x, ux)] {
                        if let Some((e, u)) = fs.split {
                            if let Some(w) = self.mask_id(other).filter(|w| self.mask_within(*w, e)) {
                                let sure = |t: &Tx, m: u32| t.nonempty.iter().any(|g| t.mask_within(*g, m));
                                if self.h6 && f.split.is_some_and(|(e0, _)| sure(self, e0)) && !sure(self, w) {
                                    continue;
                                }
                                f.split = Some((w, u));
                            } else if other_u {
                                uniform_test = Some((e, format!("lm{u} && {other_e}")));
                            }
                        }
                    }
                    if self.h6 && f.split.is_none() && uniform_test.is_none() {
                        for (side_u, side_e, side_f, other, other_u) in [(ux, &x, &fx, b, uy), (uy, &y, &fy, a, ux)] {
                            let w = self.mask_id(other).filter(|w| !other_u && self.mfacts[*w as usize].known.is_none());
                            if let (true, None, None, Some(w)) = (side_u, side_f.known, side_f.split, w) {
                                uniform_test = Some((w, side_e.clone()));
                                break;
                            }
                        }
                    }
                }
                _ => {}
            }
            if let Some((e, t)) = uniform_test {
                let u = self.new_mask(true);
                self.line(format!("lm{u} = {t};"));
                f.split = Some((e, u));
            }
        }
        self.h60_andn2(op, a, &fx, &fy, &mut f);
        self.h65_refine(op, ra, rb, &fx, &fy, &mut f);
        let all = match op {
            "S_OR" => self.all_of(a) || self.all_of(b),
            "S_AND" => self.all_of(a) && self.all_of(b),
            _ => false,
        };
        let uniform = ux && uy;
        let id = self.new_mask(uniform);
        self.all_lanes[id as usize] = all;
        self.mfacts[id as usize] = f.clone();
        self.mdef[id as usize] = match op {
            "S_AND" => MDef::And(ra, rb),
            "S_OR" => MDef::Or(ra, rb),
            "S_ANDN2" => MDef::AndNot(ra, rb),
            _ => MDef::Opaque,
        };
        self.line(format!("lm{id} = {e};"));
        if uniform && f.known.is_none() {
            self.line(format!("scc = lm{id} ? 1u : 0u;"));
            self.scc_mask = Some(id);
        } else {
            self.scc_of_mask(id);
        }
        if d == 126 {
            return self.set_exec_f(format!("lm{id}"), uniform, all, f);
        }
        if d >= 106 && d != 106 && !(self.wave32 && d == 107 && i.name.ends_with("_B32")) {
            return err(format!("{} into special register {d} is not written yet", i.name));
        }
        self.set_mask(d, id);
        self.h60_or_accumulate(op, d, a, b, h60_mark);
        Ok(())
    }

    fn some_lane(&self, id: u32) -> Option<Option<u32>> {
        let sure = |m: u32| self.nonempty.iter().any(|g| self.mask_within(*g, m)) || self.h34_sure(m) || self.h57_sure(m);
        if sure(id) {
            return Some(None);
        }
        match self.mfacts[id as usize].split {
            Some((e, u)) if sure(e) => Some(Some(u)),
            _ => self.h40_some_lane(id),
        }
    }

    fn scc_of_mask(&mut self, id: u32) {
        match (self.mfacts[id as usize].known, self.some_lane(id)) {
            (None, Some(None)) => self.line("scc = 1u;".into()),
            (None, Some(Some(u))) => self.line(format!("scc = lm{u} ? 1u : 0u;")),
            (None, None) if self.wave_any_here() => {
                let e = self.wave_any(id);
                self.line(format!("scc = {e} ? 1u : 0u;"));
            }
            (None, None) if self.h24_own(id) => self.line(format!("scc = lm{id} ? 1u : 0u;")),
            (known, _) => {
                self.h57_trace("scc_of_mask", id);
                self.scc_bad = true;
                self.scc_mask = if known.is_none() { Some(id) } else { None };
            }
        }
    }

    fn mask_within(&self, x: u32, y: u32) -> bool {
        self.within_at(MRef::Id(x), MRef::Id(y), 0)
    }

    fn within_at(&self, x: MRef, y: MRef, depth: u32) -> bool {
        if let MRef::Id(k) = y {
            if let Some(true) = self.h35_within(x, k, depth) {
                return true;
            }
        }
        match (x, y) {
            (MRef::None, _) | (_, MRef::All) => return true,
            (MRef::Id(a), MRef::Id(b)) if a == b || self.all_lanes[b as usize] || self.idfacts(a).lies_within(b) => return true,
            (_, MRef::Id(b)) if self.all_lanes[b as usize] => return true,
            (MRef::Id(_), MRef::Id(_)) => {}
            _ => return false,
        }
        if depth > 6 {
            return false;
        }
        let (MRef::Id(a), MRef::Id(b)) = (x, y) else { return false };
        let w = |p: MRef, q: MRef| self.within_at(p, q, depth + 1);
        let (da, db) = (self.mdef[a as usize].clone(), self.mdef[b as usize].clone());
        if let MDef::AndNot(p2, q2) = &db {
            if self.mfacts[a as usize].known.is_none() && self.mfacts[a as usize].within.iter().copied().any(|parent| {
                self.mfacts[parent as usize].known.is_none() && match self.mdef[parent as usize] {
                    MDef::AndNot(p, q) => w(p, *p2) && w(*q2, q),
                    _ => false,
                }
            }) {
                return true;
            }
        }
        if let (MDef::AndNot(p, q), MDef::AndNot(p2, q2)) = (&da, &db) {
            if w(*p, *p2) && w(*q2, *q) {
                return true;
            }
        }
        match db {
            MDef::And(p, q) if w(x, p) && w(x, q) => return true,
            MDef::Or(p, q) if w(x, p) || w(x, q) => return true,
            _ => {}
        }
        match da {
            MDef::And(p, q) => w(p, y) || w(q, y),
            MDef::Or(p, q) => w(p, y) && w(q, y),
            MDef::AndNot(p, _) => w(p, y),
            MDef::Phi(sides) => sides.iter().all(|s| w(*s, y)),
            MDef::Opaque => false,
        }
    }

    fn ex_within(&self, g: u32) -> bool {
        if self.masked {
            self.exec_facts().none || self.ex_id.is_some_and(|e| self.mask_within(e, g))
        } else {
            self.within_at(MRef::All, MRef::Id(g), 0)
        }
    }

    fn mref(&self, o: Operand) -> MRef {
        match self.h18_norm(o) {
            Operand::Int(0) => MRef::None,
            Operand::Int(-1) => MRef::All,
            Operand::ExecLo => if self.masked { self.ex_id.map(MRef::Id).unwrap_or(MRef::Other) } else { MRef::All },
            Operand::VccLo => self.mref_in(&self.s, 106),
            Operand::Sgpr(n) => self.mref_in(&self.s, n as usize),
            _ => MRef::Other,
        }
    }

    fn mref_in(&self, s: &[S], n: usize) -> MRef {
        match (self.mask_in(s, n), s.get(n)) {
            (Some(_), Some(S::Mask(id))) => MRef::Id(*id),
            (Some((_, _, true)), _) => MRef::All,
            (Some(_), _) => MRef::None,
            _ => MRef::Other,
        }
    }

    fn outside_phi(&self, r: MRef, m: u32, phi: u32, first: u32, depth: u32) -> MRef {
        let MRef::Id(c) = r else { return r };
        if c == m || self.idfacts(c).lies_within(m) {
            return MRef::None;
        }
        if c == phi || c < first {
            return MRef::Id(c);
        }
        if depth > 8 {
            return MRef::Other;
        }
        let o = |x| self.outside_phi(x, m, phi, first, depth + 1);
        match self.mdef[c as usize].clone() {
            MDef::Phi(sides) => {
                let v: Vec<MRef> = sides.iter().map(|x| o(*x)).collect();
                if v.iter().all(|x| *x == v[0]) { v[0] } else { MRef::Other }
            }
            MDef::And(a, b) => match (o(a), o(b)) {
                (MRef::None, _) | (_, MRef::None) => MRef::None,
                (MRef::All, x) | (x, MRef::All) => x,
                (x, y) if x == y => x,
                _ => MRef::Other,
            },
            MDef::Or(a, b) => match (o(a), o(b)) {
                (MRef::None, x) | (x, MRef::None) => x,
                (MRef::All, _) | (_, MRef::All) => MRef::All,
                (x, y) if x == y => x,
                _ => MRef::Other,
            },
            MDef::AndNot(a, b) => match (o(a), o(b)) {
                (MRef::None, _) | (_, MRef::All) => MRef::None,
                (x, MRef::None) => x,
                _ => MRef::Other,
            },
            MDef::Opaque => MRef::Other,
        }
    }

    fn outside(&self, r: MRef, m: u32, first: u32, depth: u32) -> MRef {
        let MRef::Id(c) = r else { return r };
        if c == m || self.idfacts(c).lies_within(m) {
            return MRef::None;
        }
        if c < first {
            return MRef::Id(c);
        }
        if depth > 8 {
            return MRef::Other;
        }
        if let Some(v) = self.h70_outside(c, m, first, depth) {
            return v;
        }
        let o = |x| self.outside(x, m, first, depth + 1);
        match self.mdef[c as usize].clone() {
            MDef::Phi(sides) => {
                let v: Vec<MRef> = sides.iter().map(|x| o(*x)).collect();
                if v.iter().all(|x| *x == v[0]) { v[0] } else { MRef::Other }
            }
            MDef::And(a, b) => match (o(a), o(b)) {
                (MRef::None, _) | (_, MRef::None) => MRef::None,
                (MRef::All, x) | (x, MRef::All) => x,
                (x, y) if x == y => x,
                _ => MRef::Other,
            },
            MDef::Or(a, b) => match (o(a), o(b)) {
                (MRef::None, x) | (x, MRef::None) => x,
                (MRef::All, _) | (_, MRef::All) => MRef::All,
                (x, y) if x == y => x,
                _ => MRef::Other,
            },
            MDef::AndNot(a, b) => match (o(a), o(b)) {
                (MRef::None, _) | (_, MRef::All) => MRef::None,
                (x, MRef::None) => x,
                _ => MRef::Other,
            },
            MDef::Opaque => MRef::Other,
        }
    }

    fn mask_id(&self, o: Operand) -> Option<u32> {
        match self.h18_norm(o) {
            Operand::ExecLo if self.masked => self.ex_id,
            Operand::VccLo => if let S::Mask(m) = self.s[106] { Some(m) } else { None },
            Operand::Sgpr(n) => if let S::Mask(m) = self.s[n as usize] { Some(m) } else { None },
            _ => None,
        }
    }

    fn all_of(&self, o: Operand) -> bool {
        match self.h18_norm(o) {
            Operand::ExecLo => !self.masked,
            Operand::Int(-1) => true,
            Operand::VccLo => self.mask_in(&self.s, 106).is_some_and(|m| m.2),
            Operand::Sgpr(n) => self.mask_in(&self.s, n as usize).is_some_and(|m| m.2),
            _ => false,
        }
    }

    fn cselect_mask(&mut self, i: &Instr) -> Result<(), Error> {
        self.check_scc()?;
        let d = i.bits(22, 16);
        let (x, ux, fx) = self.mask_any(i.src(7, 0))?;
        let (y, uy, fy) = self.mask_any(i.src(15, 8))?;
        let id = self.new_mask(ux && uy);
        let f = MaskFacts::or(&fx, &fy);
        self.mfacts[id as usize] = f.clone();
        self.line(format!("lm{id} = scc != 0u ? {x} : {y};"));
        if d == 126 {
            self.set_exec_f(format!("lm{id}"), ux && uy, false, f)?;
            self.ex_none_scc = match (i.src(7, 0), i.src(15, 8)) {
                (_, Operand::Int(0)) => Some(0),
                (Operand::Int(0), _) => Some(1),
                _ => None,
            };
        } else {
            self.set_mask(d, id);
        }
        Ok(())
    }

    fn not_mask(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        let (x, u, fx) = self.mask_any(i.src(7, 0))?;
        let id = self.new_mask(u);
        let f = MaskFacts::other(&fx, &fx);
        self.mfacts[id as usize] = f.clone();
        self.line(format!("lm{id} = !{x};"));
        if u && f.known.is_none() {
            self.line(format!("scc = lm{id} ? 1u : 0u;"));
            self.scc_mask = Some(id);
        } else {
            self.scc_of_mask(id);
        }
        if d == 126 {
            self.set_exec_f(format!("lm{id}"), u, false, f)?;
        } else if d >= 106 && d != 106 {
            return err(format!("{} into special register {d} is not written yet", i.name));
        } else {
            self.set_mask(d, id);
        }
        Ok(())
    }

    fn mask_lanes(&self, o: Operand) -> Result<String, Error> {
        let (e, _, f) = self.mask_any(o)?;
        if let Some(g) = f.known {
            if !(g != u32::MAX && self.ex_within(g)) && !self.h65_read(o, true) {
                self.h35_trace_read(o, g);
                return err(format!("{o:?} holds a lane mask known only on some lanes where a vector instruction reads it in other lanes: not written yet"));
            }
        }
        Ok(e)
    }

    fn mov_mask(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        let src = self.h18_norm(i.src(7, 0));
        if matches!(src, Operand::ExecLo) && d != 126 {
            self.ex_read()?;
            if let (true, Some(e)) = (self.masked, self.ex_id) {
                self.set_mask(d, e);
                return Ok(());
            }
            let id = self.new_mask(!self.masked || self.ex_uniform);
            self.all_lanes[id as usize] = !self.masked;
            self.line(format!("lm{id} = bb_ex;"));
            self.set_mask(d, id);
            return Ok(());
        }
        match src {
            Operand::ExecLo => {}
            Operand::Int(-1) => self.set_exec("true".into(), true, true),
            Operand::Int(0) => self.set_exec_f("false".into(), true, false, MaskFacts::none())?,
            Operand::Literal(0xFFFF_FFFF) if self.wave32 => self.set_exec("true".into(), true, true),
            Operand::VccLo | Operand::Sgpr(_) if self.is_mask(src) && self.mask_in(&self.s, if let Operand::Sgpr(n) = src { n as usize } else { 106 }).is_some() => {
                let id = match src {
                    Operand::VccLo => match self.s[106] {
                        S::Mask(id) => id,
                        _ => unreachable!(),
                    },
                    Operand::Sgpr(n) => match self.s[n as usize] {
                        S::Mask(id) => id,
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                };
                let all = self.all_lanes[id as usize];
                let f = self.mfacts[id as usize].clone();
                self.set_exec_f(format!("lm{id}"), self.masks[id as usize], all, f)?;
            }
            Operand::Sgpr(n) if self.mask_in(&self.s, n as usize).is_some() => {
                let (e, u, all) = self.mask_in(&self.s, n as usize).unwrap();
                let f = self.facts_in(&self.s, n as usize);
                self.set_exec_f(e, u, all, f)?;
            }
            o if self.exec_source_const(i).is_some() => {
                let c = self.exec_source_const(i).unwrap_or(0);
                self.exec_const(c, &format!("{o:?}"))?
            }
            Operand::VccLo | Operand::Sgpr(_) if !self.wave32 && self.stage == Stage::Compute => {
                self.pc_lanes("EXEC set from scalar register halves")?;
                let (lo, hi) = self.pair(src)?;
                let value = format!("em{}", i.at);
                self.line(format!("uint2 {value} = uint2({lo}, {hi});"));
                let lane = self.console_lane();
                self.set_exec_f(format!("((((({lane} < 32u) ? {value}.x : {value}.y) >> ({lane} & 31u)) & 1u) != 0u)"), false, false, MaskFacts::default())?;
            }
            Operand::Sgpr(n) => return err(format!("EXEC set from {:?} is not written yet", self.s[n as usize])),
            o => return err(format!("EXEC set from {o:?} is not written yet")),
        }
        Ok(())
    }

    fn draw_expr(&self, v: &S) -> Option<Expr> {
        Some(match v {
            S::Const(c) => Expr::Const(*c),
            S::User(k) => Expr::Src(Src::User(*k)),
            S::Lin { src, mul: 1, add: 0 } => Expr::Src(*src),
            S::Lin { src, mul, add } => Expr::Op("add", Box::new(Expr::Op("mul", Box::new(Expr::Src(*src)), Box::new(Expr::Const(*mul)))), Box::new(Expr::Const(*add))),
            _ => return None,
        })
    }

    fn intern(&mut self, e: Expr) -> Option<S> {
        fn size(e: &Expr) -> usize {
            match e {
                Expr::Const(_) | Expr::Src(_) => 1,
                Expr::Load { offset, .. } => 1 + size(offset),
                Expr::LoadOr { offset, previous, .. } => 1 + size(offset) + size(previous),
                Expr::Op(_, a, b) => 1 + size(a) + size(b),
            }
        }
        if size(&e) > 64 || self.exprs.len() >= u16::MAX as usize {
            return None;
        }
        self.exprs.push(e);
        Some(S::Lin { src: Src::Expr((self.exprs.len() - 1) as u16), mul: 1, add: 0 })
    }

    fn render(&mut self, e: &Expr) -> String {
        match e {
            Expr::Const(c) => format!("{c}u"),
            Expr::Src(Src::User(k)) => {
                self.user_dwords = self.user_dwords.max(*k as u32 + 1);
                format!("bb_user({k})")
            }
            Expr::Src(Src::Buffer { res, offset, by }) => {
                let extra = match by {
                    Some((k, m)) => {
                        self.user_dwords = self.user_dwords.max(*k as u32 + 1);
                        format!(" + bb_user({k}) * {m}u")
                    }
                    None => String::new(),
                };
                format!("r{res}.Load({})", at_view(res, format!("{offset}u{extra}")))
            }
            Expr::Src(Src::Expr(id)) => {
                let inner = self.exprs[*id as usize].clone();
                self.render(&inner)
            }
            Expr::Src(Src::DescWord(id)) => {
                let k = self.words_resource(*id);
                format!("r{k}.Load({}u)", 4 * self.desc_words[*id as usize].word as u32)
            }
            Expr::Src(Src::Run(n)) => format!("bb_dyn{n}"),
            Expr::Src(Src::BufferSize(res)) => format!("bb_size(r{res})"),
            Expr::LoadOr { res, offset, previous } => {
                let (o, p) = (self.render(offset), self.render(previous));
                format!("bb_sload(r{res}, {}, {p})", at_view(res, o))
            }
            Expr::Load { res, offset } => {
                let o = self.render(offset);
                format!("r{res}.Load({})", at_view(res, o))
            }
            Expr::Op(op, a, b) => {
                let (x, y) = (self.render(a), self.render(b));
                match *op {
                    "add" => format!("({x} + {y})"),
                    "sub" => format!("({x} - {y})"),
                    "mul" => format!("({x} * {y})"),
                    "shl" => format!("({x} << ({y} & 31u))"),
                    "shr" => format!("({x} >> ({y} & 31u))"),
                    "ashr" => format!("uint(int({x}) >> ({y} & 31u))"),
                    "and" => format!("({x} & {y})"),
                    "or" => format!("({x} | {y})"),
                    "xor" => format!("({x} ^ {y})"),
                    "min_u" => format!("min({x}, {y})"),
                    "max_u" => format!("max({x}, {y})"),
                    "min_i" => format!("uint(min(int({x}), int({y})))"),
                    "max_i" => format!("uint(max(int({x}), int({y})))"),
                    "bfe_u" => format!("bb_bfe({x}, {y} & 31u, ({y} >> 16) & 0x7Fu)"),
                    _ => format!("bb_bfe_i({x}, {y} & 31u, ({y} >> 16) & 0x7Fu)"),
                }
            }
        }
    }

    fn desc_word(&mut self, user: u8, offset: u32, i: u8, index: Index) -> Option<u16> {
        if is_run(&index) {
            return None;
        }
        let byte_off = offset.checked_add(4 * i as u32)?;
        let desc_off = byte_off & !31;
        let word = ((byte_off & 31) / 4) as u8;
        let w = DescWord { user, offset: desc_off, index, word };
        if let Some(p) = self.desc_words.iter().position(|x| *x == w) {
            return Some(p as u16);
        }
        if self.desc_words.len() >= u16::MAX as usize {
            return None;
        }
        self.desc_words.push(w);
        Some((self.desc_words.len() - 1) as u16)
    }

    fn words_resource(&mut self, id: u16) -> usize {
        let w = self.desc_words[id as usize];
        let k = self.res(Resource::TableWords { user: w.user, offset: w.offset, index: w.index });
        self.word_reads.entry(k).or_default();
        k
    }

    fn desc_aware_expr(&mut self, v: &S) -> Option<Expr> {
        match v {
            S::Desc { table, offset, i, index } => match **table {
                S::Table(u) => self.desc_word(u, *offset, *i, *index).map(|id| Expr::Src(Src::DescWord(id))),
                _ => None,
            },
            other => self.draw_expr(other),
        }
    }

    fn has_desc_words(&self, e: &Expr) -> bool {
        match e {
            Expr::Src(Src::DescWord(_)) => true,
            Expr::Src(Src::Expr(id)) => self.exprs.get(*id as usize).is_some_and(|x| self.has_desc_words(x)),
            Expr::Load { offset, .. } => self.has_desc_words(offset),
            Expr::LoadOr { offset, previous, .. } => self.has_desc_words(offset) || self.has_desc_words(previous),
            Expr::Op(_, a, b) => self.has_desc_words(a) || self.has_desc_words(b),
            _ => false,
        }
    }

    fn holds_desc_value(&self, v: &S) -> bool {
        match v {
            S::Desc { table, index, .. } => matches!(**table, S::Table(_)) && !is_run(index),
            S::Lin { src: Src::Expr(id), .. } => self.exprs.get(*id as usize).is_some_and(|x| self.has_desc_words(x)),
            _ => false,
        }
    }

    fn demand(&mut self, e: &Expr, m: u32) {
        if m == 0 {
            return;
        }
        let konst = |x: &Expr| if let Expr::Const(c) = x { Some(*c) } else { None };
        let below = |m: u32| if m == 0 { 0 } else { u32::MAX >> m.leading_zeros() };
        match e {
            Expr::Const(_) | Expr::Src(Src::User(_)) | Expr::Src(Src::Buffer { .. }) | Expr::Src(Src::BufferSize(_)) | Expr::Src(Src::Run(_)) => {}
            Expr::Src(Src::DescWord(id)) => {
                let k = self.words_resource(*id);
                let w = self.desc_words[*id as usize].word as usize;
                if let Some(r) = self.word_reads.get_mut(&k) {
                    r.bits[w] |= m;
                }
            }
            Expr::Src(Src::Expr(id)) => {
                let inner = self.exprs[*id as usize].clone();
                self.demand(&inner, m);
            }
            Expr::Load { offset, .. } => {
                let o = (**offset).clone();
                self.demand(&o, u32::MAX);
            }
            Expr::LoadOr { offset, previous, .. } => {
                let (o, p) = ((**offset).clone(), (**previous).clone());
                self.demand(&o, u32::MAX);
                self.demand(&p, m);
            }
            Expr::Op(op, a, b) => {
                let (a, b) = ((**a).clone(), (**b).clone());
                match (*op, konst(&a), konst(&b)) {
                    ("and", _, Some(c)) => self.demand(&a, m & c),
                    ("and", Some(c), _) => self.demand(&b, m & c),
                    ("or", _, Some(c)) => self.demand(&a, m & !c),
                    ("or", Some(c), _) => self.demand(&b, m & !c),
                    ("and" | "or" | "xor", _, _) => {
                        self.demand(&a, m);
                        self.demand(&b, m);
                    }
                    ("shr", _, Some(n)) => self.demand(&a, ((m as u64) << (n & 31)) as u32),
                    ("shl", _, Some(n)) => self.demand(&a, m >> (n & 31)),
                    ("bfe_u", _, Some(c)) => {
                        let (o, w) = (c & 31, (c >> 16) & 0x7F);
                        let field = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
                        self.demand(&a, (((m & field) as u64) << o) as u32);
                    }
                    ("bfe_i", _, Some(c)) => {
                        let (o, w) = (c & 31, (c >> 16) & 0x7F);
                        let field = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
                        self.demand(&a, ((field as u64) << o) as u32);
                    }
                    ("add" | "sub" | "mul", _, _) => {
                        self.demand(&a, below(m));
                        self.demand(&b, below(m));
                    }
                    _ => {
                        self.demand(&a, u32::MAX);
                        self.demand(&b, u32::MAX);
                    }
                }
            }
        }
    }

    fn selection(&self, e: &Expr) -> Option<(u16, u32)> {
        let konst = |x: &Expr| if let Expr::Const(c) = x { Some(*c) } else { None };
        match e {
            Expr::Src(Src::DescWord(id)) => Some((*id, u32::MAX)),
            Expr::Src(Src::Expr(id)) => self.selection(self.exprs.get(*id as usize)?),
            Expr::Op(op, a, b) => {
                let (s, c) = match (konst(a), konst(b)) {
                    (None, Some(c)) => (self.selection(a)?, c),
                    (Some(c), None) if *op == "and" => (self.selection(b)?, c),
                    _ => return None,
                };
                let (id, m) = s;
                Some((id, match *op {
                    "and" => m & c,
                    "shr" => m & (u32::MAX << (c & 31)),
                    "shl" => m & (u32::MAX >> (c & 31)),
                    "bfe_u" => {
                        let (o, w) = (c & 31, (c >> 16) & 0x7F);
                        let field = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
                        m & (((field as u64) << o) as u32)
                    }
                    _ => return None,
                }))
            }
            _ => None,
        }
    }

    fn read_desc_value(&mut self, e: &Expr) -> String {
        self.demand(e, u32::MAX);
        self.render(e)
    }

    fn read_zero_test(&mut self, e: &Expr) -> String {
        match self.selection(e) {
            Some((id, m)) => {
                let k = self.words_resource(id);
                let w = self.desc_words[id as usize].word;
                if let Some(r) = self.word_reads.get_mut(&k) {
                    if !r.zero.contains(&(w, m)) {
                        r.zero.push((w, m));
                    }
                }
                self.render(e)
            }
            None => self.read_desc_value(e),
        }
    }

    fn desc_sop(&mut self, i: &Instr, d: u32, a: &S, b: Option<&S>) -> Result<bool, Error> {
        if d >= 106 {
            return Ok(false);
        }
        let Some(x) = self.desc_aware_expr(a) else { return Ok(false) };
        let y = match b {
            Some(b) => match self.desc_aware_expr(b) {
                Some(y) => Some(y),
                None => return Ok(false),
            },
            None => None,
        };
        let not = |e: Expr| Expr::Op("xor", Box::new(e), Box::new(Expr::Const(u32::MAX)));
        let bx = |e: Expr| Box::new(e);
        let e = match (i.name, y) {
            ("S_NOT_B32", None) => not(x),
            (_, None) => return Ok(false),
            ("S_AND_B32", Some(y)) => Expr::Op("and", bx(x), bx(y)),
            ("S_OR_B32", Some(y)) => Expr::Op("or", bx(x), bx(y)),
            ("S_XOR_B32", Some(y)) => Expr::Op("xor", bx(x), bx(y)),
            ("S_ANDN2_B32", Some(y)) => Expr::Op("and", bx(x), bx(not(y))),
            ("S_ORN2_B32", Some(y)) => Expr::Op("or", bx(x), bx(not(y))),
            ("S_NAND_B32", Some(y)) => not(Expr::Op("and", bx(x), bx(y))),
            ("S_NOR_B32", Some(y)) => not(Expr::Op("or", bx(x), bx(y))),
            ("S_XNOR_B32", Some(y)) => not(Expr::Op("xor", bx(x), bx(y))),
            ("S_ADD_U32" | "S_ADD_I32", Some(y)) => Expr::Op("add", bx(x), bx(y)),
            ("S_SUB_U32" | "S_SUB_I32", Some(y)) => Expr::Op("sub", bx(x), bx(y)),
            ("S_MUL_I32", Some(y)) => Expr::Op("mul", bx(x), bx(y)),
            ("S_LSHL_B32", Some(y)) => Expr::Op("shl", bx(x), bx(y)),
            ("S_LSHR_B32", Some(y)) => Expr::Op("shr", bx(x), bx(y)),
            ("S_ASHR_I32", Some(y)) => Expr::Op("ashr", bx(x), bx(y)),
            ("S_MIN_U32", Some(y)) => Expr::Op("min_u", bx(x), bx(y)),
            ("S_MAX_U32", Some(y)) => Expr::Op("max_u", bx(x), bx(y)),
            ("S_MIN_I32", Some(y)) => Expr::Op("min_i", bx(x), bx(y)),
            ("S_MAX_I32", Some(y)) => Expr::Op("max_i", bx(x), bx(y)),
            ("S_BFE_U32", Some(y)) => Expr::Op("bfe_u", bx(x), bx(y)),
            ("S_BFE_I32", Some(y)) => Expr::Op("bfe_i", bx(x), bx(y)),
            ("S_LSHL1_ADD_U32" | "S_LSHL2_ADD_U32" | "S_LSHL3_ADD_U32" | "S_LSHL4_ADD_U32", Some(y)) => {
                let n = (i.name.as_bytes()[6] - b'0') as u32;
                Expr::Op("add", bx(Expr::Op("shl", bx(x), bx(Expr::Const(n)))), bx(y))
            }
            ("S_PACK_LL_B32_B16" | "S_PACK_LH_B32_B16" | "S_PACK_HH_B32_B16", Some(y)) => match pack_expr(i.name, x, y) {
                Some(e) => e,
                None => return Ok(false),
            },
            _ => return Ok(false),
        };
        let scc_nonzero = matches!(i.name, "S_AND_B32" | "S_OR_B32" | "S_XOR_B32" | "S_ANDN2_B32" | "S_ORN2_B32" | "S_NAND_B32" | "S_NOR_B32" | "S_XNOR_B32" | "S_LSHL_B32" | "S_LSHR_B32" | "S_ASHR_I32" | "S_BFE_U32" | "S_BFE_I32" | "S_NOT_B32");
        let scc_set = scc_nonzero || matches!(i.name, "S_ADD_U32" | "S_SUB_U32" | "S_ADD_I32" | "S_SUB_I32" | "S_MIN_U32" | "S_MAX_U32" | "S_MIN_I32" | "S_MAX_I32" | "S_LSHL1_ADD_U32" | "S_LSHL2_ADD_U32" | "S_LSHL3_ADD_U32" | "S_LSHL4_ADD_U32");
        let live = scc_set && self.scc_live.contains(&i.at);
        if live && !scc_nonzero {
            return Ok(false);
        }
        let Some(v) = self.intern(e.clone()) else { return Ok(false) };
        if live {
            let t = self.read_zero_test(&e);
            self.line(format!("scc = ({t}) != 0u ? 1u : 0u;"));
        }
        self.sset(d, v);
        Ok(true)
    }

    fn to_f16(&self, x: &str) -> Result<String, Error> {
        match self.f16_rtz {
            Some(true) => Ok(format!("bb_f16_rtz({x})")),
            Some(false) => Ok(format!("bb_f16_rne({x})")),
            None => err("an f16 result where the paths before it set different rounding modes is not written yet".into()),
        }
    }

    fn set_mask(&mut self, d: u32, id: u32) {
        self.sset(d, S::Mask(id));
        if !self.wave32 {
            self.sset(d + 1, S::MaskHi(id));
        }
    }

    fn is_mask(&self, o: Operand) -> bool {
        match self.h18_norm(o) {
            Operand::ExecLo => true,
            Operand::VccLo => matches!(self.s[106], S::Mask(_)),
            Operand::Sgpr(n) => matches!(self.s[n as usize], S::Mask(id) if self.h51_sgpr_whole(n as u32, id)),
            _ => false,
        }
    }

    fn set_exec(&mut self, e: String, uniform: bool, all: bool) {
        let _ = self.set_exec_f(e, uniform, all, MaskFacts::default());
    }

    fn set_exec_f(&mut self, e: String, uniform: bool, all: bool, f: MaskFacts) -> Result<(), Error> {
        if f.known.is_some() && !all {
            return err("EXEC set from a lane mask known only on some lanes (written in a block the console skips when no lane runs it) is not written yet".into());
        }
        self.ex_poison = false;
        self.ex_none_scc = None;
        self.ex_uniform = uniform;
        if all {
            self.line(format!("bb_ex = {e};"));
            self.masked = false;
            self.ex_id = None;
            return Ok(());
        }
        let id = match e.strip_prefix("lm").and_then(|x| x.parse::<u32>().ok()) {
            Some(id) => id,
            None => {
                let id = self.new_mask(uniform);
                self.mfacts[id as usize] = f;
                self.line(format!("lm{id} = {e};"));
                id
            }
        };
        self.line(format!("bb_ex = lm{id};"));
        self.masked = true;
        self.ex_id = Some(id);
        Ok(())
    }

    fn check_scc(&mut self) -> Result<(), Error> {
        if self.scc_bad && self.scc_wave_read() {
            return Ok(());
        }
        if self.scc_bad && self.h40_scc() {
            return Ok(());
        }
        if self.scc_bad {
            return err("SCC of a lane mask that differs between threads is read: not written yet".into());
        }
        Ok(())
    }

    fn saveexec(&mut self, i: &Instr) -> Result<(), Error> {
        let d = i.bits(22, 16);
        self.ex_read()?;
        let (x, ux, fx) = self.mask_any(i.src(7, 0))?;
        let ex = if self.masked { "bb_ex" } else { "true" };
        let fex = self.exec_facts();
        let (e, f) = match i.name.trim_end_matches("_SAVEEXEC_B64").trim_end_matches("_SAVEEXEC_B32") {
            "S_AND" => (format!("{x} && {ex}"), MaskFacts::and(&fx, &fex)),
            "S_OR" => (format!("{x} || {ex}"), MaskFacts::or(&fx, &fex)),
            "S_XOR" => (format!("{x} != {ex}"), MaskFacts::or(&fx, &fex)),
            "S_ANDN2" => (format!("{x} && !{ex}"), MaskFacts::andn2(&fx, &fex)),
            "S_ORN2" => (format!("{x} || !{ex}"), MaskFacts::orn2(&fx, &fex)),
            "S_NAND" => (format!("!({x} && {ex})"), MaskFacts { known: MaskFacts::and(&fx, &fex).known, ..MaskFacts::default() }),
            "S_NOR" => (format!("!({x} || {ex})"), MaskFacts::other(&fx, &fex)),
            "S_XNOR" => (format!("{x} == {ex}"), MaskFacts::other(&fx, &fex)),
            "S_ANDN1" => (format!("!{x} && {ex}"), MaskFacts::andn2(&fex, &fx)),
            "S_ORN1" => (format!("!{x} || {ex}"), MaskFacts::other(&fx, &fex)),
            o => return err(format!("{o}_SAVEEXEC_B64 is not written yet")),
        };
        let save_op = i.name.trim_end_matches("_SAVEEXEC_B64").trim_end_matches("_SAVEEXEC_B32");
        let f = if matches!(save_op, "S_AND" | "S_ANDN2" | "S_ANDN1" | "S_ORN2") {
            self.h35_refine(save_op, self.mref(i.src(7, 0)), self.mref(Operand::ExecLo), &fx, &fex, f)
        } else {
            f
        };
        let b32 = i.name.ends_with("_B32");
        if d >= 106 && !(d == 106 || (d == 107 && b32 && self.wave32)) {
            return err(format!("{} into special register {d} is not written yet", i.name));
        }
        let saved = match (self.masked, self.ex_id) {
            (true, Some(id)) => id,
            _ => {
                let saved = self.new_mask(!self.masked || self.ex_uniform);
                self.all_lanes[saved as usize] = !self.masked;
                self.line(format!("lm{saved} = bb_ex;"));
                saved
            }
        };
        let uniform = ux && (!self.masked || self.ex_uniform);
        let (rx, rex) = (self.mref(i.src(7, 0)), if self.masked { MRef::Id(saved) } else { MRef::All });
        let id = self.new_mask(uniform);
        self.mfacts[id as usize] = f.clone();
        self.mdef[id as usize] = match i.name.trim_end_matches("_SAVEEXEC_B64").trim_end_matches("_SAVEEXEC_B32") {
            "S_AND" => MDef::And(rx, rex),
            "S_OR" => MDef::Or(rx, rex),
            "S_ANDN2" => MDef::AndNot(rx, rex),
            "S_ANDN1" => MDef::AndNot(rex, rx),
            _ => MDef::Opaque,
        };
        self.line(format!("lm{id} = ({e});"));
        let all = self.saveexec_all(i);
        self.set_exec_f(format!("lm{id}"), uniform || all, all, f)?;
        self.set_mask(d, saved);
        if all {
            self.line("scc = 1u;".into());
        } else if uniform {
            self.line("scc = bb_ex ? 1u : 0u;".into());
            self.scc_mask = Some(id);
        } else {
            self.scc_of_mask(id);
        }
        Ok(())
    }

    pub(super) fn try_xor_swap(&mut self, code: &[Instr], k: usize, hi: usize) -> bool {
        if self.skip_insns.remove(&k) {
            return true;
        }
        let i0 = &code[k];
        if !matches!(i0.name, "S_XOR_B32" | "S_XOR_B64") {
            return false;
        }
        let wide = i0.name == "S_XOR_B64";
        let max_reg = if wide { 106 } else { 107 };
        let regs = |ins: &Instr| (ins.bits(22, 16), ins.bits(7, 0), ins.bits(15, 8));
        let (a, a0, a1) = regs(i0);
        if a > max_reg || a0 > max_reg || a1 > max_reg {
            return false;
        }
        let b = if a0 == a { a1 } else if a1 == a { a0 } else { return false };
        if a == b || (wide && a.abs_diff(b) < 2) {
            return false;
        }
        let pair_ab = |x: u32, y: u32| (x == a && y == b) || (x == b && y == a);
        let touches = |ins: &Instr| -> bool {
            let hit = |r: u32, n: u32| -> bool {
                let (lo, hi_r) = (r, r + n);
                (lo <= a && a < hi_r)
                    || (lo <= b && b < hi_r)
                    || (wide && ((lo <= a + 1 && a + 1 < hi_r) || (lo <= b + 1 && b + 1 < hi_r)))
            };
            let op_hit = |o: Operand, n: u32| -> bool {
                match o {
                    Operand::Sgpr(r) => hit(r as u32, n),
                    Operand::VccLo => hit(106, n),
                    Operand::VccHi => hit(107, 1),
                    Operand::Scc => true,
                    _ => false,
                }
            };
            if is_branch(ins.name) || matches!(ins.name, "S_ENDPGM" | "S_BARRIER" | "S_CSELECT_B32" | "S_CSELECT_B64" | "S_ADDC_U32" | "S_SUBB_U32" | "S_CMOV_B32" | "S_CMOV_B64" | "S_CMOVK_I32") {
                return true;
            }
            match ins.format {
                Format::Sop1 => {
                    let n = if ins.name.ends_with("_B64") { 2 } else { 1 };
                    hit(ins.bits(22, 16), n) || op_hit(ins.src(7, 0), n)
                }
                Format::Sop2 => {
                    let n = if ins.name.ends_with("_B64") || ins.name.ends_with("_U64") || ins.name.ends_with("_I64") { 2 } else { 1 };
                    hit(ins.bits(22, 16), n) || op_hit(ins.src(7, 0), n) || op_hit(ins.src(15, 8), n)
                }
                Format::Sopc => {
                    let n = if ins.name.ends_with("64") { 2 } else { 1 };
                    op_hit(ins.src(7, 0), n) || op_hit(ins.src(15, 8), n)
                }
                Format::Sopk => hit(ins.bits(22, 16), 1),
                Format::Sopp => false,
                Format::Vop1 | Format::Vop2 | Format::Vopc => op_hit(ins.src(8, 0), 2) || (ins.format == Format::Vopc && hit(106, 2)) || (ins.name.contains("_CO_") && hit(106, 2)),
                Format::Vop3a | Format::Vop3b | Format::Vop3p => {
                    op_hit(ins.src(40, 32), 2)
                        || op_hit(ins.src(49, 41), 2)
                        || op_hit(ins.src(58, 50), 2)
                        || (ins.format == Format::Vop3b && hit(ins.bits(14, 8), 2))
                        || (ins.name.starts_with("V_CMP") && hit(ins.bits(7, 0), 2))
                        || (ins.name == "V_READLANE_B32" && hit(ins.bits(7, 0), 1))
                }
                Format::Smem => {
                    let sdata = ins.bits(12, 6);
                    let sbase = ins.bits(5, 0) * 2;
                    let soff = ins.src(63, 57);
                    hit(sdata, 16) || hit(sbase, 4) || op_hit(soff, 1)
                }
                Format::Mubuf | Format::Mtbuf => {
                    let srsrc = ins.bits(52, 48) * 4;
                    hit(srsrc, 4) || op_hit(ins.src(63, 56), 1)
                }
                Format::Mimg => {
                    let srsrc = ins.bits(52, 48) * 4;
                    let ssamp = ins.bits(57, 53) * 4;
                    hit(srsrc, 8) || hit(ssamp, 4)
                }
                Format::Ds | Format::Vintrp | Format::Exp => false,
                _ => true,
            }
        };
        let end = hi.min(k + 24);
        let mut k1 = None;
        let mut k2 = None;
        for j in (k + 1)..end {
            if self.branch_targets.contains(&j) {
                break;
            }
            let ins = &code[j];
            if ins.name == i0.name {
                let (dj, j0, j1) = regs(ins);
                if k1.is_none() && dj == b && pair_ab(j0, j1) {
                    k1 = Some(j);
                    continue;
                }
                if k1.is_some() && dj == a && pair_ab(j0, j1) {
                    k2 = Some(j);
                    break;
                }
            }
            if touches(ins) {
                return false;
            }
        }
        let (Some(j1), Some(j2)) = (k1, k2) else { return false };
        if self.scc_live.contains(&code[j2].at) {
            return false;
        }
        let lanes = if wide { 2u32 } else { 1u32 };
        for lane in 0..lanes {
            let (ra, rb) = (a + lane, b + lane);
            let (sa, sb) = (self.s[ra as usize].clone(), self.s[rb as usize].clone());
            match (&sa, &sb) {
                (S::Value, S::Value) => {
                    let t = format!("sw{}_{lane}", i0.at);
                    self.line(format!("uint {t} = s{ra}; s{ra} = s{rb}; s{rb} = {t};"));
                    self.declare_s(ra);
                    self.declare_s(rb);
                }
                (S::Value, _) => {
                    self.line(format!("s{rb} = s{ra};"));
                    self.declare_s(rb);
                }
                (_, S::Value) => {
                    self.line(format!("s{ra} = s{rb};"));
                    self.declare_s(ra);
                }
                _ => {}
            }
            self.sset(ra, sb);
            self.sset(rb, sa);
            self.ngg.h44.reset();
        }
        self.skip_insns.insert(j1);
        self.skip_insns.insert(j2);
        self.scc_mask = None;
        true
    }

    fn pair(&mut self, o: Operand) -> Result<(String, String), Error> {
        self.pair_signed(o, false)
    }

    fn pair_signed(&mut self, o: Operand, signed: bool) -> Result<(String, String), Error> {
        match o {
            Operand::Sgpr(n) => Ok((self.u(Operand::Sgpr(n))?, self.u(Operand::Sgpr(n + 1))?)),
            Operand::VccLo => Ok((self.u(Operand::VccLo)?, self.u(Operand::VccHi)?)),
            Operand::ExecLo => Ok((self.exec_bits(false)?, self.exec_bits(true)?)),
            Operand::Vgpr(n) => Ok((self.vgpr(n as u32), self.vgpr(n as u32 + 1))),
            Operand::Int(c) => Ok((format!("{}u", c as u32), format!("{}u", if c < 0 { u32::MAX } else { 0 }))),
            Operand::Literal(l) => Ok((format!("{l}u"), format!("{}u", if signed && (l as i32) < 0 { u32::MAX } else { 0 }))),
            o => err(format!("64-bit operand {o:?} is not written yet")),
        }
    }

    fn dpp(&mut self, i: &Instr) -> Result<(), Error> {
        let ctrl = i.bits(48, 40);
        if self.stage == Stage::Compute {
            return self.dpp_compute(i);
        }
        if self.stage != Stage::Pixel {
            return err(format!("{} with DPP outside a pixel shader is not written yet", i.name));
        }
        if i.bits(63, 60) != 0xF || i.bits(59, 56) != 0xF {
            return err(format!("{} with DPP row/bank masks {:#x}/{:#x} is not written yet", i.name, i.bits(63, 60), i.bits(59, 56)));
        }
        let fi = i.bits(50, 50) == 1;
        let bc = i.bits(51, 51) == 1;
        if self.masked && !fi && ctrl < 0x100 {
            return err(format!("{} with DPP while EXEC is masked (fetch-inactive off) is not written yet", i.name));
        }
        let (src, vdst) = (i.bits(39, 32), i.bits(24, 17));
        let src1 = if i.format == Format::Vop2 { Some(i.bits(16, 9)) } else { None };
        if src1 == Some(255) || vdst == 255 {
            return err(format!("{} with DPP on v255 is not written yet", i.name));
        }
        let x = self.vgpr(src);
        let at = i.at;
        let read = if ctrl < 0x100 {
            let perm = [ctrl & 3, ctrl >> 2 & 3, ctrl >> 4 & 3, ctrl >> 6 & 3];
            if perm.iter().all(|p| *p == perm[0]) {
                format!("QuadReadLaneAt({x}, {}u)", perm[0])
            } else if perm == [1, 0, 3, 2] {
                format!("QuadReadAcrossX({x})")
            } else if perm == [2, 3, 0, 1] {
                format!("QuadReadAcrossY({x})")
            } else if perm == [3, 2, 1, 0] {
                format!("QuadReadAcrossDiagonal({x})")
            } else if perm == [0, 1, 2, 3] {
                x.clone()
            } else {
                format!("bb_qperm({x}, uint4({}u, {}u, {}u, {}u))", perm[0], perm[1], perm[2], perm[3])
            }
        } else {
            let src_lane = match ctrl {
                0x140 => "(WaveGetLaneIndex() ^ 15u)".into(),
                0x141 => "(WaveGetLaneIndex() ^ 7u)".into(),
                0x121..=0x12F => format!("((WaveGetLaneIndex() & ~15u) | (((WaveGetLaneIndex() & 15u) + {}u) & 15u))", 16 - (ctrl & 15)),
                _ => return err(format!("{} with DPP control {ctrl:#x} (a row operation) is not written yet", i.name)),
            };
            if self.masked && !fi {
                if !bc {
                    return err(format!("{} with DPP control {ctrl:#x} while EXEC is masked (fetch-inactive off, bound control 0) is not written yet", i.name));
                }
                self.line(format!("uint dr{at} = WaveReadLaneAt({x}, {src_lane});"));
                self.line(format!("uint de{at} = WaveReadLaneAt(bb_ex ? 1u : 0u, {src_lane});"));
                format!("(de{at} != 0u ? dr{at} : 0u)")
            } else {
                format!("WaveReadLaneAt({x}, {src_lane})")
            }
        };
        let float = i.name.ends_with("_F32");
        let mods = |e: String, abs: bool, neg: bool| -> Result<String, Error> {
            if !abs && !neg {
                return Ok(e);
            }
            if !float {
                return err(format!("{} DPP with NEG/ABS on a non-f32 operation is not written yet", i.name));
            }
            let e = if abs { format!("({e} & 0x7FFFFFFFu)") } else { e };
            Ok(if neg { format!("({e} ^ 0x80000000u)") } else { e })
        };
        let a = mods(read, i.bits(53, 53) == 1, i.bits(52, 52) == 1)?;
        self.line(format!("uint dp{at} = {a};"));
        let src1_mod = i.bits(55, 54);
        if src1_mod != 0 {
            let Some(s1) = src1 else { return err(format!("{} DPP with SRC1 modifiers on a VOP1 is not written yet", i.name)) };
            let y = self.vgpr(s1);
            let b = mods(y, i.bits(55, 55) == 1, i.bits(54, 54) == 1)?;
            self.line(format!("uint dq{at} = {b};"));
        }
        let mut w = (i.words[0] & !0x1FF) | (256 + 255);
        if src1_mod != 0 {
            if vdst == 254 {
                return err(format!("{} with DPP into v254 is not written yet", i.name));
            }
            w = (w & !(0xFF << 9)) | (254 << 9);
        }
        let plain = Instr { at, format: i.format, op: i.op, name: i.name, words: vec![w] };
        let saved = (self.uniform[255], self.uniform[254]);
        self.uniform[255] = false;
        if src1_mod != 0 {
            self.uniform[254] = src1.map(|s1| self.uniform[s1 as usize]).unwrap_or(true);
        }
        self.rename = vec![(255, format!("dp{at}")), (254, format!("dq{at}"))];
        let r = self.exec(&plain);
        self.rename.clear();
        (self.uniform[255], self.uniform[254]) = saved;
        r
    }

    fn sdwa(&mut self, i: &Instr) -> Result<(), Error> {
        let field = |sel: u32| -> Result<(u32, u32), Error> {
            match sel {
                0..=3 => Ok((8 * sel, 8)),
                4 => Ok((0, 16)),
                5 => Ok((16, 16)),
                6 => Ok((0, 32)),
                s => err(format!("SDWA select {s} is reserved")),
            }
        };
        let select = |x: String, sel: u32, sext: bool| -> Result<String, Error> {
            let (shift, width) = field(sel)?;
            Ok(if width == 32 {
                x
            } else if sext {
                format!("uint(int({x} << {}u) >> {}u)", 32 - shift - width, 32 - width)
            } else {
                format!("(({x} >> {shift}u) & {:#x}u)", (1u32 << width) - 1)
            })
        };
        let sign = if i.name.contains("_F16") { Some(15) } else if i.name.contains("_F32") { Some(31) } else { None };
        let dest_f32 = match i.name.strip_prefix("V_CVT_") {
            Some(r) => r.starts_with("F32_"),
            None => sign == Some(31),
        };
        let dest_f16 = match i.name.strip_prefix("V_CVT_") {
            Some(r) => r.starts_with("F16_"),
            None => sign == Some(15),
        };
        let mods = |x: String, abs: bool, neg: bool| -> Result<String, Error> {
            if !abs && !neg {
                return Ok(x);
            }
            let Some(b) = sign else { return err(format!("{} SDWA with NEG/ABS on a non-float operation is not written yet", i.name)) };
            let x = if abs { format!("({x} & ~{:#x}u)", 1u32 << b) } else { x };
            Ok(if neg { format!("({x} ^ {:#x}u)", 1u32 << b) } else { x })
        };
        let uniform_of = |t: &Tx, o: Operand| match o {
            Operand::Vgpr(n) => t.uniform.get(n as usize).copied().unwrap_or(false),
            _ => true,
        };
        let at = i.at;
        let vopc = i.format == Format::Vopc;
        let src0 = if i.bits(55, 55) == 1 { super::decode::operand(i.bits(39, 32) as u16, None) } else { Operand::Vgpr(i.bits(39, 32) as u8) };
        let x = self.u(src0)?;
        let a = mods(select(x, i.bits(50, 48), i.bits(51, 51) == 1)?, i.bits(53, 53) == 1, i.bits(52, 52) == 1)?;
        let mut u = [uniform_of(self, src0), true];
        self.line(format!("uint sa{at} = {a};"));
        if i.format != Format::Vop1 {
            let src1 = if i.bits(63, 63) == 1 { super::decode::operand(i.bits(16, 9) as u16, None) } else { Operand::Vgpr(i.bits(16, 9) as u8) };
            let y = self.u(src1)?;
            let b = mods(select(y, i.bits(58, 56), i.bits(59, 59) == 1)?, i.bits(61, 61) == 1, i.bits(60, 60) == 1)?;
            u[1] = uniform_of(self, src1);
            self.line(format!("uint sb{at} = {b};"));
        }
        if !vopc {
            if i.bits(47, 46) != 0 && !dest_f32 && !dest_f16 {
                return err(format!("{} SDWA with an output modifier is not written yet", i.name));
            }
            self.line(format!("uint sd{at} = 0u;"));
        }
        let w = i.words[0];
        let w = match i.format {
            Format::Vop1 => (w & !0x1FF & !(0xFF << 17)) | 256 | (2 << 17),
            Format::Vop2 => (w & !0x1FF & !(0xFF << 9) & !(0xFF << 17)) | 256 | (1 << 9) | (2 << 17),
            _ => (w & !0x1FF & !(0xFF << 9)) | 256 | (1 << 9),
        };
        let plain = Instr { at, format: i.format, op: i.op, name: i.name, words: vec![w] };
        let saved = (self.uniform[0], self.uniform[1], self.uniform[2], self.s[106].clone(), self.s[107].clone());
        self.uniform[0] = u[0];
        self.uniform[1] = u[1];
        self.rename = vec![(0, format!("sa{at}")), (1, format!("sb{at}")), (2, format!("sd{at}"))];
        let r = self.exec(&plain);
        self.rename.clear();
        let result_uniform = self.cur_uniform;
        (self.uniform[0], self.uniform[1], self.uniform[2]) = (saved.0, saved.1, saved.2);
        r?;
        if vopc {
            if i.bits(47, 47) == 1 {
                let sdst = i.bits(46, 40);
                let m = self.s[106].clone();
                let mh = self.s[107].clone();
                self.s[106] = saved.3;
                self.s[107] = saved.4;
                if sdst >= 106 {
                    return err(format!("{} SDWA into special register {sdst} is not written yet", i.name));
                }
                self.sset(sdst, m);
                if !self.wave32 {
                    self.sset(sdst + 1, mh);
                }
            }
            return Ok(());
        }
        let d = i.bits(24, 17);
        let clamp = i.bits(45, 45) == 1;
        let scaled = if dest_f16 {
            match i.bits(47, 46) {
                1 => format!("f32tof16(2.0f * f16tof32(sd{at} & 0xFFFFu))"),
                2 => format!("f32tof16(4.0f * f16tof32(sd{at} & 0xFFFFu))"),
                3 => format!("f32tof16(0.5f * f16tof32(sd{at} & 0xFFFFu))"),
                _ => format!("sd{at}"),
            }
        } else {
            match i.bits(47, 46) {
                1 => format!("asuint(2.0f * asfloat(sd{at}))"),
                2 => format!("asuint(4.0f * asfloat(sd{at}))"),
                3 => format!("asuint(0.5f * asfloat(sd{at}))"),
                _ => format!("sd{at}"),
            }
        };
        let r = if clamp {
            if dest_f32 {
                format!("asuint(saturate(asfloat({scaled})))")
            } else if dest_f16 {
                format!("f32tof16(saturate(f16tof32({scaled} & 0xFFFFu)))")
            } else {
                return err(format!("{} SDWA with clamp is not written yet", i.name));
            }
        } else {
            scaled
        };
        let (shift, width) = field(i.bits(42, 40))?;
        let v = self.vgpr(d);
        let preserve = i.bits(44, 43) == 2;
        if width == 32 {
            self.line(format!("{v} = {r};"));
        } else {
            let mask = ((1u64 << width) - 1) as u32;
            let val = format!("(({r} & {mask:#x}u) << {shift}u)");
            match i.bits(44, 43) {
                0 => self.line(format!("{v} = {val};")),
                1 => self.line(format!("{v} = uint(int({val} << {k}u) >> {k}u);", k = 32 - shift - width)),
                2 => self.line(format!("{v} = ({v} & ~{:#x}u) | {val};", mask << shift)),
                _ => return err("SDWA DST_U 3 is reserved".into()),
            }
        }
        if (d as usize) < self.uniform.len() {
            self.uniform[d as usize] = result_uniform && (!preserve || self.uniform[d as usize]);
        }
        Ok(())
    }

    fn block(&mut self, code: &[Instr], index: &At, lo: usize, hi: usize) -> Result<Flow, Error> {
        let latches = branch_latches(code, index, lo, hi)?;
        let mut k = lo;
        while k < hi {
            self.close_skip(k)?;
            if self.stage == Stage::Mesh {
                self.mesh_point();
            }
            if let Some(latch) = latches[k - lo] {
                self.h25_loop(code, index, k, latch);
                match self.h19_waterfall(code, k, latch) {
                    Ok(Some(next)) => k = next,
                    Ok(None) => k = self.lp(code, index, k, k, latch, hi)?,
                    Err(mine) => {
                        let snap = self.clone();
                        match self.lp(code, index, k, k, latch, hi) {
                            Ok(next) => k = next,
                            Err(_) => {
                                *self = snap;
                                return Err(mine);
                            }
                        }
                    }
                }
                continue;
            }
            let i = &code[k];
            if i.name == "S_BRANCH" {
                match branch_target(index, i) {
                    Some(t) if t == k + 1 => {
                        k += 1;
                        continue;
                    }
                    Some(t) if t == hi || (t > hi && goes_to(code, index, hi, t)) => {
                        return Ok(Flow::Falls);
                    }
                    Some(t) if t > k + 1 && t <= hi => match padding_head(code, index, k, t, hi) {
                        Some((head, latch)) => {
                            k = self.lp(code, index, head, t, latch, hi)?;
                            continue;
                        }
                        None => {
                            let targeted = has_branch_into(code, index, k, t);
                            if !targeted {
                                k = t;
                                continue;
                            }
                            return err(format!("+{:#x} S_BRANCH outside an if/else is not written yet", i.at));
                        }
                    },
                    Some(t) if t > hi && self.loops.last().is_some_and(|l| t > l.latch) => {
                        self.jump_out(t, None, i)?;
                        if k + 1 != hi {
                            return err(format!("+{:#x} code after an unconditional jump out of a loop is not written yet", i.at));
                        }
                        return Ok(Flow::Dead);
                    }
                    Some(t) if t > hi && k + 1 == hi && goes_to(code, index, hi, t) => {
                        k += 1;
                        continue;
                    }
                    Some(t) if t > hi && k + 1 == hi && (t >= code.len() || code[t].name == "S_ENDPGM") && self.stage == Stage::Compute => {
                        self.line("return;".into());
                        return Ok(Flow::Dead);
                    }
                    Some(t) if t > hi => {
                        return Ok(Flow::Jumps(t));
                    }
                    _ => return err(format!("+{:#x} S_BRANCH outside an if/else is not written yet", i.at)),
                }
            }
            self.h60_reads(i).map_err(|e| Error(format!("+{:#x} {}: {}", i.at, i.name, e.0)))?;
            if self.h32_exec_or_none(code, index, k) || self.h34_exec_or_none32(code, index, k) {
                k += 1;
                continue;
            }
            if self.try_xor_swap(code, k, hi) {
                k += 1;
                continue;
            }
            if self.h41_step(code, index, k).map_err(|e| Error(format!("+{:#x} {}: {}", i.at, i.name, e.0)))? {
                k += 1;
                continue;
            }
            if self.h47_xor_spread(code, index, k).map_err(|e| Error(format!("+{:#x} {}: {}", i.at, i.name, e.0)))? {
                k += 1;
                continue;
            }
            if self.h70_scc_copy(code, index, k, hi) {
                k += 1;
                continue;
            }
            if self.h39_xor_swap(code, index, k).map_err(|e| Error(format!("+{:#x} {}: {}", i.at, i.name, e.0)))? {
                k += 3;
                continue;
            }
            if !is_branch(i.name) {
                self.exec(i).map_err(|e| Error(format!("+{:#x} {}: {}", i.at, i.name, e.0)))?;
                self.h24_after(i);
                k += 1;
                continue;
            }
            let Some(mut t) = branch_target(index, i) else { return err(format!("+{:#x} {}: its target is not an instruction", i.at, i.name)) };
            if t > hi && goes_to(code, index, hi, t) {
                t = hi;
            }
            if t > k && t <= hi {
                if let Some(x) = self.h20_block(code, index, k, t, hi)? {
                    k = x;
                    continue;
                }
            }
            if let Some(x) = self.h24_tail(code, index, k, t, hi)? {
                k = x;
                continue;
            }
            if t > k && t <= hi {
                if let Some(x) = self.h40_block(code, index, k, t, hi)? {
                    k = x;
                    continue;
                }
            }
            let cond = self.classify(i)?;
            if t > k && t <= hi {
                let far = (t > k + 1 && code[t - 1].name == "S_BRANCH").then(|| branch_target(index, &code[t - 1])).flatten().filter(|f| *f > t);
                let alt_mask = match (&cond, i.name) {
                    (Cond::Any { id, if_some: true }, _) => Some(*id),
                    (Cond::Uniform(_), "S_CBRANCH_SCC1") => self.scc_mask,
                    (Cond::Uniform(_), "S_CBRANCH_EXECNZ") if self.masked => self.ex_id,
                    (Cond::Uniform(_), "S_CBRANCH_VCCNZ") => if let S::Mask(id) = self.s[106] { Some(id) } else { None },
                    _ => None,
                };
                if let (Some(f), Some(m), true) = (far, alt_mask, self.loops.is_empty()) {
                    if matches!(cond, Cond::Any { .. }) || (f > hi && !goes_to(code, index, hi, f)) {
                        self.alt_then_jump(code, index, k, t, f, m, i)?;
                        k = t;
                        continue;
                    }
                }
                let has_else = t > k + 1 && code[t - 1].name == "S_BRANCH" && branch_target(index, &code[t - 1]).is_some_and(|j| j > t && (j <= hi || goes_to(code, index, hi, j)));
                let (c, skip) = match cond {
                    Cond::Uniform(c) => (c, None),
                    Cond::Any { id, if_some: false } if self.mfacts[id as usize].split.is_some() => {
                        let (e, u) = self.mfacts[id as usize].split.unwrap();
                        (format!("lm{u}"), Some(e))
                    }
                    Cond::Any { id, if_some: false } if has_else => ("true".into(), Some(id)),
                    Cond::Any { id, if_some: false } => {
                        let b = k;
                        k = self.maybe_skipped(code, index, Inner::Code(k + 1, t), id, None, i)?;
                        self.h39_nand_skipped(code, index, b, t, id);
                        self.h26_landed(code, index, b, t);
                        continue;
                    }
                    Cond::Any { .. } => return err(format!("+{:#x} {}: a forward branch taken when some lane of a mask is on (the code it skips runs only when none is) is not written yet", i.at, i.name)),
                };
                if let (Stage::Mesh, None, true) = (self.stage, skip, has_else) {
                    if let Some(j) = branch_target(index, &code[t - 1]).filter(|j| *j <= hi) {
                        if self.mesh_diamond(code, index, k, t, j, &c)? {
                            k = j;
                            continue;
                        }
                    }
                }
                k = match self.if_else(code, index, k, t, hi, c, skip)? {
                    Some(next) => next,
                    None => return Ok(Flow::Dead),
                };
                continue;
            }
            if t > hi && self.loops.last().is_some_and(|l| t > l.latch) {
                self.jump_out(t, Some(cond), i)?;
                k += 1;
                continue;
            }
            if t > hi && self.loops.is_empty() {
                if let Cond::Any { id, if_some: false } = cond {
                    self.skip_until(id, t);
                    k += 1;
                    continue;
                }
            }
            let to_end = t >= code.len() || code[t].name == "S_ENDPGM";
            let none_when_taken = match (i.name, self.ex_none_scc) {
                ("S_CBRANCH_SCC0", Some(0)) | ("S_CBRANCH_SCC1", Some(1)) | ("S_CBRANCH_EXECZ", _) => true,
                _ => false,
            };
            if let (true, true, Cond::Uniform(c), Stage::Pixel | Stage::Compute) = (t > hi && to_end, none_when_taken || self.stage == Stage::Compute, &cond, self.stage) {
                let end = if self.stage == Stage::Pixel { "discard; return (PsOut)0;" } else { "return;" };
                let fell = self.h57_fall_mask(i);
                self.line(format!("if (!({c})) {{ {end} }}"));
                self.h57_fell(fell);
                k += 1;
                continue;
            }
            if self.h9_end_jump(code, t, hi, &cond) {
                k += 1;
                continue;
            }
            return err(format!("+{:#x} {}: a branch outside its region (backward or out) is not written yet", i.at, i.name));
        }
        Ok(if k > hi { Flow::Jumps(k) } else { Flow::Falls })
    }

    fn classify(&mut self, i: &Instr) -> Result<Cond, Error> {
        let c = self.classify_raw(i)?;
        self.h9_note(i, &c);
        Ok(match c {
            Cond::Any { id, if_some } => match self.some_lane(id) {
                Some(None) => Cond::Uniform(if if_some { "false".into() } else { "true".into() }),
                Some(Some(u)) => Cond::Uniform(if if_some { format!("!lm{u}") } else { format!("lm{u}") }),
                None if self.wave_any_here() && self.mfacts[id as usize].known.is_none() => {
                    let e = self.wave_any(id);
                    Cond::Uniform(if if_some { format!("!{e}") } else { e })
                }
                None if self.h24_own(id) => Cond::Uniform(if if_some { format!("!lm{id}") } else { format!("lm{id}") }),
                None => {
                    self.h57_trace("branch", id);
                    Cond::Any { id, if_some }
                }
            },
            c => c,
        })
    }

    fn classify_raw(&mut self, i: &Instr) -> Result<Cond, Error> {
        let at = i.at;
        Ok(match i.name {
            "S_CBRANCH_SCC0" | "S_CBRANCH_SCC1" => {
                let if_some = i.name == "S_CBRANCH_SCC1";
                if self.scc_bad {
                    match self.scc_mask {
                        Some(id) => Cond::Any { id, if_some },
                        None => return err(format!("+{at:#x} {} on the SCC of a lane mask that differs between threads is not written yet", i.name)),
                    }
                } else if if_some {
                    Cond::Uniform("scc == 0u".into())
                } else {
                    Cond::Uniform("scc != 0u".into())
                }
            }
            "S_CBRANCH_VCCZ" | "S_CBRANCH_VCCNZ" => {
                let if_some = i.name == "S_CBRANCH_VCCNZ";
                let (m, uniform) = self.mask_expr(Operand::VccLo).map_err(|e| Error(format!("+{at:#x}: {}", e.0)))?;
                if uniform {
                    Cond::Uniform(if if_some { format!("!{m}") } else { m })
                } else {
                    match self.s[106] {
                        S::Mask(id) => Cond::Any { id, if_some },
                        _ => return err(format!("+{at:#x} {} on a lane mask that differs between lanes is not written yet", i.name)),
                    }
                }
            }
            "S_CBRANCH_EXECZ" | "S_CBRANCH_EXECNZ" => {
                let if_some = i.name == "S_CBRANCH_EXECNZ";
                if !self.masked {
                    Cond::Uniform(if if_some { "false".into() } else { "true".into() })
                } else {
                    self.ex_read().map_err(|e| Error(format!("+{at:#x} {}: {}", i.name, e.0)))?;
                    match self.ex_id {
                        _ if self.ex_uniform => Cond::Uniform(if if_some { "!bb_ex".into() } else { "bb_ex".into() }),
                        Some(id) => Cond::Any { id, if_some },
                        None => return err(format!("+{at:#x} {} while EXEC is not held by a mask is not written yet", i.name)),
                    }
                }
            }
            n => return err(format!("+{at:#x} {n} is not a conditional branch")),
        })
    }

    fn path(&self) -> PathEnd {
        PathEnd { s: self.s.clone(), u: self.uniform.clone(), ex: self.ex_state(), rtz: self.f16_rtz, ngg: ngg::NggPath(self.ngg.clone()), h23: self.h23.cur.clone(), h54: self.h54.clone(), h57: self.h57.on.clone(), h60: self.h60.tags.clone() }
    }

    fn set_path(&mut self, p: &PathEnd) {
        self.ngg.restore(&p.ngg.0);
        self.ex_none_scc = None;
        self.s = p.s.clone();
        self.uniform = p.u.clone();
        self.h23.cur = p.h23.clone();
        self.h54 = p.h54.clone();
        self.h57.on = p.h57.clone();
        self.h60.tags = p.h60.clone();
        self.set_ex_state(&p.ex);
        self.f16_rtz = p.rtz;
    }

    fn execz_and_join(&self, code: &[Instr], index: &At, k: usize, t: usize, hi: usize) -> Option<u32> {
        if t <= k + 1 || t >= hi || code[k].name != "S_CBRANCH_EXECZ" || !self.wave_any_here() || self.ex_id.is_none() {
            return None;
        }
        let and = &code[t];
        let (a, b) = (and.src(7, 0), and.src(15, 8));
        let d = and.bits(22, 16);
        let width = if self.wave32 { 1 } else { 2 };
        if and.name != if self.wave32 { "S_AND_B32" } else { "S_AND_B64" }
            || d + width > 106 || self.scc_live.contains(&and.at)
            || !matches!((a, b), (Operand::ExecLo, Operand::Sgpr(0..=104)) | (Operand::Sgpr(0..=104), Operand::ExecLo))
            || self.h4.program().is_none_or(|(_, _, indirect)| indirect)
        {
            return None;
        }
        for (src, i) in code.iter().enumerate() {
            if !is_branch(i.name) { continue; }
            let target = branch_target(index, i)?;
            let body = k + 1..t;
            if (src != k && target == t) || body.contains(&src) != body.contains(&target) {
                return None;
            }
        }
        Some(d)
    }

    fn if_else(&mut self, code: &[Instr], index: &At, k: usize, t: usize, hi: usize, cond: String, skip: Option<u32>) -> Result<Option<usize>, Error> {
        let mut else_end = (t > k + 1 && code[t - 1].name == "S_BRANCH").then(|| branch_target(index, &code[t - 1])).flatten().map(|j| if j > hi && goes_to(code, index, hi, j) { hi } else { j }).filter(|j| *j >= t && (*j <= hi || self.loops.last().is_some_and(|l| *j <= l.latch)));
        let execz_and = if else_end.is_none() && skip.is_none() { self.execz_and_join(code, index, k, t, hi) } else { None };
        let then_end = if execz_and.is_some() { t + 1 } else if else_end.is_some() && t <= hi { t - 1 } else { hi.min(t) };
        let before = self.path();
        let h33_plain = skip.is_none() && self.loops.is_empty() && !self.h24_first_lane() && !self.wave_branches;
        let fell = if skip.is_none() { self.h57_fall_mask(&code[k]) } else { None };
        self.depth += 1;
        let cond = self.h40_cond(cond, skip.is_none());
        self.h44_if(&code[k], skip.is_none());
        self.line(format!("if ({cond}) {{"));
        self.h57_fell(fell);
        let h40 = self.h40_then();
        let then_live = match skip {
            None => match self.block(code, index, k + 1, then_end)? {
                Flow::Falls => true,
                Flow::Dead => false,
                Flow::Jumps(j) if else_end.is_none() && j >= t && (j <= hi || self.loops.last().is_some_and(|l| j <= l.latch) || j == t || (j > hi && goes_to(code, index, hi, j))) => {
                    else_end = Some(if j > hi && goes_to(code, index, hi, j) { hi } else { j });
                    true
                }
                Flow::Jumps(j) if else_end.is_some_and(|end| j == end || (j > end && goes_to(code, index, end, j))) => true,
                Flow::Jumps(j) if else_end.is_none() && self.h47_jump_to_end(code, index, t, hi, j) => {
                    else_end = Some(hi);
                    true
                }
                Flow::Jumps(j) if else_end.is_some_and(|end| {
                    j > end && j <= hi && code.iter().enumerate().all(|(source, i)| {
                        (t..j).contains(&source) || source == t - 1 || !is_branch(i.name)
                            || !branch_target(index, i).is_some_and(|target| (end..j).contains(&target))
                    })
                }) => {
                    else_end = Some(j);
                    true
                }
                Flow::Jumps(j) if self.can_propagate_loop_exit(j) => {
                    self.jump_out(j, None, &code[k])?;
                    false
                }
                Flow::Jumps(j) => {
                    let target = code.get(j).map_or_else(|| code.last().map_or(0, |i| i.at + 4 * i.words.len()), |i| i.at);
                    return err(format!("+{:#x}: a then arm jumps to +{target:#x} beyond its supported join", code[k].at));
                }
            },
            Some(m) => {
                self.maybe_skipped(code, index, Inner::Code(k + 1, then_end), m, else_end.map(|j| (t, j)), &code[k])?;
                true
            }
        };
        self.h40_then_end(h40);
        let then_at = self.body.len();
        let after_then = self.path();
        self.set_path(&before);
        let mut here_live = true;
        if let Some(d) = execz_and {
            self.line("} else {".into());
            let m = self.new_mask(true);
            self.mfacts[m as usize] = MaskFacts::none();
            self.mdef[m as usize] = MDef::And(MRef::None, MRef::None);
            self.line(format!("lm{m} = false;"));
            self.line("scc = 0u;".into());
            self.set_mask(d, m);
        } else if let Some(j) = else_end {
            self.line("} else {".into());
            here_live = self.block(code, index, t, j)?.live(code[k].at)?;
        }
        let here = self.path();
        self.h44_else_end();
        let next = if execz_and.is_some() { t + 1 } else { else_end.unwrap_or(t) };
        match (then_live, here_live) {
            (true, true) => {
                let (after_then, here) = self.h9_one_sided(code[k].at, after_then, here);
                let here = self.h39_nand_join(code, index, k, t, skip.is_none() && else_end.is_none(), &after_then, here);
                self.h33.joining = h33_plain;
                self.h65.joining = skip.is_some() && self.loops.is_empty() && !self.h24_first_lane() && !self.wave_branches;
                let joined = self.join_n(&[after_then, here], None, None, u32::MAX);
                self.h33.joining = false;
                self.h65.joining = false;
                let (_, fix, after) = joined?;
                if !fix[0].is_empty() {
                    let text: String = fix[0].iter().map(|l| format!("    {l}\n")).collect();
                    self.body.insert_str(then_at, &text);
                }
                if !fix[1].is_empty() {
                    if else_end.is_none() && execz_and.is_none() {
                        self.line("} else {".into());
                    }
                    for l in &fix[1] {
                        self.line(l.clone());
                    }
                }
                self.line("}".into());
                for l in after {
                    self.line(l);
                }
            }
            (true, false) => {
                self.line("}".into());
                self.set_path(&after_then);
            }
            (false, true) => self.line("}".into()),
            (false, false) => {
                self.line("}".into());
                self.depth -= 1;
                self.h40_if_end(h40);
                if next != hi {
                    return err(format!("+{:#x} code after an if whose paths both jump out of a loop is not written yet", code[k].at));
                }
                return Ok(None);
            }
        }
        self.depth -= 1;
        self.h40_if_end(h40);
        Ok(Some(next))
    }

    fn maybe_skipped(&mut self, code: &[Instr], index: &At, inner: Inner, m: u32, alt: Option<(usize, usize)>, i: &Instr) -> Result<usize, Error> {
        let start = self.path();
        self.h54_enter();
        let start_within = self.ex_within(m);
        let wmark = self.swrites.len();
        self.h26_enter(index, &inner, i);
        let first = self.masks.len() as u32;
        let glen = self.guards.len();
        self.guards.push(m);
        self.h65_block(true);
        let nlen = self.nonempty.len();
        self.nonempty.push(m);
        self.depth += 1;
        self.line("{".into());
        let r = match inner {
            Inner::Code(lo, hi) => self.block(code, index, lo, hi).and_then(|f| f.live(i.at)).map(|live| (live, hi)),
            Inner::Loop(head, latch, hi) => self.lp(code, index, head, head, latch, hi).map(|next| (true, next)),
        };
        self.guards.truncate(glen);
        self.h65_block(false);
        self.nonempty.truncate(nlen);
        let (live, next) = r?;
        if !live {
            return err(format!("+{:#x} {}: a jump out of a loop from code the console runs only when some lane of a mask is on is not written yet", i.at, i.name));
        }
        let mut alt_end: Option<PathEnd> = None;
        if let Some((lo, hi)) = alt {
            let end = self.path();
            let mark = self.body.len();
            self.set_path(&start);
            self.guards.push(m);
            self.discarding += 1;
            let r = self.block(code, index, lo, hi);
            self.discarding -= 1;
            self.guards.truncate(glen);
            self.body.truncate(mark);
            alt_end = Some(self.path());
            self.set_path(&end);
            if !r?.live(i.at)? {
                return err(format!("+{:#x} {}: a jump out of a loop from code the console runs only when no lane of a mask is on is not written yet", i.at, i.name));
            }
        }
        let mut written: Vec<u32> = self.swrites[wmark..].to_vec();
        written.sort();
        written.dedup();
        let mut copies: BTreeMap<u32, u32> = BTreeMap::new();
        let mut lines = Vec::new();
        let mut h26_last = Vec::new();
        let h33_end = self.s.clone();
        let mut h54_kept = Vec::new();
        for &n in &written {
            let n = n as usize;
            if n >= self.s.len() {
                continue;
            }
            let (a, b) = (start.s[n].clone(), self.s[n].clone());
            if a == b && !matches!(b, S::Value) && alt_end.as_ref().is_none_or(|e| e.s[n] == a) {
                continue;
            }
            if self.h54_restored(n, &a, &b, alt_end.is_some()) {
                h54_kept.push(n);
                continue;
            }
            self.s[n] = match b {
                S::Mask(c) | S::MaskHi(c) => {
                    let lo = if matches!(b, S::Mask(_)) { n } else { n - 1 };
                    let before = self.outside(self.mref_in(&start.s, lo), m, first, 0);
                    let same = |tx: &Tx, x: MRef| before != MRef::Other && tx.outside(x, m, first, 0) == before;
                    let alt_same = alt_end.as_ref().is_none_or(|e| e.s[lo] == start.s[lo] || same(self, self.mref_in(&e.s, lo)));
                    if same(self, MRef::Id(c)) && alt_same {
                        b
                    } else {
                        let h35 = if alt.is_none() { self.h35_skipped(c, self.mref_in(&start.s, lo), m, first, &mut lines) } else { None };
                        let p = match (h35, copies.get(&c)) {
                            (Some(p), _) => p,
                            (None, Some(p)) => *p,
                            (None, None) => {
                                let p = self.new_mask(false);
                                self.mfacts[p as usize] = MaskFacts { within: Vec::new(), none: false, known: self.h35_known_of(self.mfacts[c as usize].known, Some(m)), split: None, quad: false };
                                lines.push(format!("lm{p} = lm{c};"));
                                copies.insert(c, p);
                                p
                            }
                        };
                        if matches!(b, S::Mask(_)) { S::Mask(p) } else { S::MaskHi(p) }
                    }
                }
                _ => {
                    if n < 106 && b != S::Diverged {
                        h26_last.push((n, b.clone()));
                    }
                    S::Diverged
                }
            };
        }
        self.h33_skipped_consts(&written, &h33_end, m, &mut lines);
        self.h26.last = if alt.is_none() { h26_last } else { Vec::new() };
        if written.contains(&999) {
            self.scc_bad = true;
            self.scc_mask = None;
        }
        let same_ex = self.masked == start.ex.masked && self.ex_id == start.ex.ex_id;
        let end_within = self.ex_within(m);
        let alt_ok = alt_end.as_ref().is_none_or(|e| (e.ex.masked == start.ex.masked && e.ex.ex_id == start.ex.ex_id && same_ex) || (e.ex.masked && e.ex.ex_id.is_some_and(|x| self.mask_within(x, m)) && start_within));
        if !((same_ex || (start_within && end_within)) && alt_ok) {
            self.ex_poison = true;
            self.masked = true;
        }
        if self.f16_rtz != start.rtz {
            self.f16_rtz = None;
        }
        for l in lines {
            self.line(l);
        }
        self.line("}".into());
        self.depth -= 1;
        self.h54_close(&start, &written, &h54_kept);
        self.h57_skipped_end(&start, &h33_end, &written, alt_end.as_ref());
        Ok(next)
    }

    fn skip_until(&mut self, m: u32, t: usize) {
        let within = self.ex_within(m);
        let (mark, first, s) = (self.swrites.len(), self.masks.len() as u32, self.s.clone());
        self.h33_short(t, m, &s);
        self.h65_short(t, m, &s);
        let before = self.allow.iter().find(|(u, _)| *u == t).map(|(_, a)| *a);
        self.skip_to(m, t, SkipMark { mark, others: vec![s], within, first });
        self.h57_not_taken(m);
        self.h34_not_taken(m, t, before);
    }

    fn skip_to(&mut self, m: u32, t: usize, sm: SkipMark) {
        self.h57_jump(t);
        let a = match self.allow.iter().position(|(u, _)| *u == t) {
            None => m,
            Some(p) => {
                let a = self.allow.remove(p).1;
                let c = self.new_mask(false);
                self.mfacts[c as usize] = MaskFacts::and(&self.idfacts(a), &self.idfacts(m));
                self.mdef[c as usize] = MDef::And(MRef::Id(a), MRef::Id(m));
                self.line(format!("lm{c} = lm{a} && lm{m};"));
                c
            }
        };
        self.allow.push((t, a));
        self.allow.sort();
        match self.skip_marks.get_mut(&t) {
            Some(e) => {
                e.mark = e.mark.min(sm.mark);
                e.others.extend(sm.others);
                e.within &= sm.within;
                e.first = e.first.min(sm.first);
            }
            None => {
                self.skip_marks.insert(t, sm);
            }
        }
    }

    fn alt_then_jump(&mut self, code: &[Instr], index: &At, k: usize, t: usize, far: usize, m: u32, i: &Instr) -> Result<(), Error> {
        let (mark, first) = (self.swrites.len(), self.masks.len() as u32);
        let start = self.path();
        let body = self.body.len();
        let glen = self.guards.len();
        self.guards.push(m);
        self.discarding += 1;
        let r = self.block(code, index, k + 1, t - 1);
        self.discarding -= 1;
        self.guards.truncate(glen);
        self.body.truncate(body);
        let end = self.path();
        self.set_path(&start);
        if !r?.live(i.at)? {
            return err(format!("+{:#x} {}: a jump out of a loop from code run when no lane of a mask is on is not written yet", i.at, i.name));
        }
        let within = end.ex.masked && end.ex.ex_id.is_some_and(|e| self.mask_within(e, m));
        self.h33_short(far, m, &end.s);
        self.h65_short(far, m, &end.s);
        self.skip_to(m, far, SkipMark { mark, others: vec![end.s], within, first });
        Ok(())
    }

    fn close_skip(&mut self, k: usize) -> Result<(), Error> {
        self.h57_close(k);
        let Some(p) = self.allow.iter().position(|(u, _)| *u == k) else { return Ok(()) };
        if !self.loops.is_empty() || self.discarding > 0 {
            return err(format!("instruction {k}: a jump forward on no lane of a mask to code inside a loop is not written yet"));
        }
        let a = self.allow.remove(p).1;
        let Some(sm) = self.skip_marks.remove(&k) else { return Ok(()) };
        let mut written: Vec<u32> = self.swrites[sm.mark.min(self.swrites.len())..].to_vec();
        written.sort();
        written.dedup();
        let mut copies: BTreeMap<u32, Option<u32>> = BTreeMap::new();
        let mut lines = Vec::new();
        for &n in &written {
            let n = n as usize;
            if n >= self.s.len() || (sm.others.iter().all(|o| o[n] == self.s[n]) && !matches!(self.s[n], S::Value)) {
                continue;
            }
            let cur = self.s[n].clone();
            self.s[n] = match cur {
                S::Mask(c) | S::MaskHi(c) => {
                    let lo = if matches!(cur, S::Mask(_)) { n } else { n - 1 };
                    let here = self.outside(MRef::Id(c), a, sm.first, 0);
                    let same = here != MRef::Other && sm.others.iter().all(|o| self.outside(self.mref_in(o, lo), a, sm.first, 0) == here);
                    let same = same || self.h33_close(k, lo, c);
                    if !same && !copies.contains_key(&c) {
                        if let Some(p) = self.h65_close(k, lo, c, a, &mut lines) {
                            copies.insert(c, Some(p));
                        }
                    }
                    let p = match copies.get(&c) {
                        Some(p) => *p,
                        None => {
                            let p = if same {
                                None
                            } else {
                                let p = self.new_mask(false);
                                self.mfacts[p as usize] = MaskFacts { known: MaskFacts::known_of(self.mfacts[c as usize].known, Some(a)), ..MaskFacts::default() };
                                lines.push(format!("lm{p} = lm{c};"));
                                Some(p)
                            };
                            copies.insert(c, p);
                            p
                        }
                    };
                    match (p, matches!(cur, S::Mask(_))) {
                        (None, _) => cur,
                        (Some(p), true) => S::Mask(p),
                        (Some(p), false) => S::MaskHi(p),
                    }
                }
                _ => S::Diverged,
            };
        }
        for l in lines {
            self.line(l);
        }
        if written.contains(&999) {
            self.scc_bad = true;
            self.scc_mask = None;
        }
        if !(sm.within && self.ex_within(a)) {
            self.ex_poison = true;
            self.masked = true;
        }
        Ok(())
    }

    fn can_propagate_loop_exit(&self, target: usize) -> bool {
        self.discarding == 0 && self.allow.is_empty() && self.loops.last().is_some_and(|l| {
            l.once.is_none() && target > l.latch && self.div_depth == l.div_at && self.guards.len() == l.guards_at
        })
    }

    fn jump_out(&mut self, t: usize, cond: Option<Cond>, i: &Instr) -> Result<(), Error> {
        self.h20_jump(t, &cond, i)?;
        let l = self.loops.last().unwrap();
        let normal = t == l.latch + 1;
        if !normal && l.exit.is_some_and(|e| e != t) {
            return err(format!("+{:#x} {}: jumps out of a loop to two places past it are not written yet", i.at, i.name));
        }
        let top = self.depth == l.depth;
        let inner = (!top).then(|| self.guards[l.guards_at.min(self.guards.len())..].to_vec());
        let taken = match cond {
            None => None,
            Some(Cond::Uniform(ref c)) => Some(format!("!({c})")),
            Some(Cond::Any { id, if_some: false }) => {
                if !top && (self.discarding > 0 || self.div_depth != l.div_at) {
                    return err(format!("+{:#x} {}: a jump out of a loop on no lane of a mask from inside an if is not written yet", i.at, i.name));
                }
                Some(format!("!lm{id}"))
            }
            Some(Cond::Any { .. }) => return err(format!("+{:#x} {}: a jump out of a loop taken when some lane of a mask is on is not written yet", i.at, i.name)),
        };
        let ex = if self.masked { self.ex_id } else { None };
        let state = self.path();
        let l = self.loops.last_mut().unwrap();
        if let Some(Cond::Any { id, .. }) = cond {
            if let Some(gs) = inner {
                l.inner.push((l.decisions.len(), gs, self.depth - l.depth));
            }
            l.decisions.push((id, ex, Vec::new()));
            l.divergent = true;
        }
        let marker = format!("/*{}_{}{}*/", l.out, if normal { "n" } else { "" }, l.breaks.len() + l.nbreaks.len());
        if normal {
            l.nbreaks.push((marker.clone(), state));
        } else {
            l.exit = Some(t);
            l.breaks.push((marker.clone(), state));
        }
        let out = l.out.clone();
        if let Some(c) = &taken {
            self.line(format!("if ({c}) {{"));
        }
        self.line(marker);
        if !normal {
            self.line(format!("{out} = 1u;"));
        }
        self.line("break;".into());
        if taken.is_some() {
            self.line("}".into());
        }
        Ok(())
    }

    fn lp(&mut self, code: &[Instr], index: &At, head: usize, entry: usize, latch: usize, hi: usize) -> Result<usize, Error> {
        if entry != head {
            let snap = self.clone();
            match self.lp_rotated(code, index, head, entry, latch, hi) {
                Err(_) => *self = snap,
                ok => return ok,
            }
            return self.h45_lp_at(code, index, head, entry, latch, hi);
        }
        self.h45_lp_at(code, index, head, head, latch, hi)
    }

    fn lp_at(&mut self, code: &[Instr], index: &At, head: usize, entry: usize, latch: usize, hi: usize) -> Result<usize, Error> {
        let cut = self.masks.len() as u32;
        self.h23.cur.clear();
        self.loops.push(LoopCx { latch, depth: self.depth + 1, out: format!("bb_out{latch}_{cut}"), guards_at: self.guards.len(), div_at: self.div_depth, ..Default::default() });
        let wmark = self.swrites.len();
        let r = self.lp_in(code, index, head, entry, latch, cut);
        let l = self.loops.pop().unwrap();
        self.h45_loop_end(l.divergent);
        let out = r?;
        let b = &code[latch];
        if l.divergent {
            self.check_divergent(&l, &out, b)?;
        }
        let exit = match l.exit {
            Some(e) if e > hi && goes_to(code, index, hi, e) => hi,
            Some(e) => e,
            None => latch + 1,
        };
        let mut normal: Vec<(String, PathEnd)> = l.nbreaks.clone();
        if let Some(n) = out.normal.clone() {
            normal.push((format!("/*{}_latch*/", l.out), n));
        }
        let outer_exit = exit > hi && !normal.is_empty() && !l.breaks.is_empty();
        if outer_exit && (l.divergent || !self.can_propagate_loop_exit(exit)) {
            return err(format!("+{:#x}: a jump past the loop region without a supported enclosing break", b.at));
        }
        if normal.is_empty() && l.breaks.is_empty() {
            return err(format!("+{:#x}: a loop with no way out", b.at));
        }
        let mut normal_after = Vec::new();
        let mut exit_mark: Option<usize> = None;
        let mut normal_end: Option<PathEnd> = None;
        let normal_state = match normal.len() {
            0 => None,
            1 => Some(normal[0].1.clone()),
            _ => {
                let paths: Vec<PathEnd> = normal.iter().map(|(_, p)| p.clone()).collect();
                let (j, fix, after) = self.join_n(&paths, None, None, u32::MAX)?;
                for ((marker, _), f) in normal.iter().zip(fix) {
                    let text: String = f.iter().map(|l| format!("    {l}\n")).collect();
                    self.body = self.body.replacen(&format!("    {marker}\n"), &text, 1);
                }
                normal_after = after;
                Some(j)
            }
        };
        if outer_exit {
            let paths: Vec<PathEnd> = l.breaks.iter().map(|(_, p)| p.clone()).collect();
            let (_, fix, after) = self.join_n(&paths, None, None, u32::MAX)?;
            for ((marker, _), f) in l.breaks.iter().zip(fix) {
                let text: String = f.iter().map(|l| format!("    {l}\n")).collect();
                self.body = self.body.replacen(&format!("    {marker}\n"), &text, 1);
            }
            self.line(format!("if ({} != 0u) {{", l.out));
            self.depth += 1;
            for a in after {
                self.line(a);
            }
            self.jump_out(exit, None, b)?;
            self.line("}".into());
            self.depth -= 1;
            self.set_path(&normal_state.unwrap());
            for a in normal_after {
                self.line(a);
            }
            return Ok(latch + 1);
        }
        if l.breaks.is_empty() {
            self.set_path(&normal_state.unwrap());
            for a in normal_after {
                self.line(a);
            }
        } else {
            let mut paths: Vec<PathEnd> = l.breaks.iter().map(|(_, p)| p.clone()).collect();
            let mut normal_at = None;
            if let Some(n) = normal_state {
                self.set_path(&n);
                self.line(format!("if ({} == 0u) {{", l.out));
                self.depth += 1;
                for a in normal_after {
                    self.line(a);
                }
                if exit > latch + 1 {
                    let glen = self.guards.len();
                    if l.divergent {
                        if let Some(d) = l.decisions.last() {
                            self.guards.push(d.0);
                        }
                        self.div_depth += 1;
                    }
                    if l.divergent {
                        exit_mark = Some(self.swrites.len());
                    }
                    let r = self.block(code, index, latch + 1, exit);
                    if l.divergent {
                        self.div_depth -= 1;
                        normal_end = Some(self.path());
                    }
                    self.guards.truncate(glen);
                    if !r?.live(b.at)? {
                        return err(format!("+{:#x}: code after a loop that jumps out of an outer loop is not written yet", b.at));
                    }
                }
                normal_at = Some(self.body.len());
                paths.insert(0, self.path());
            }
            let (_, fix, after) = self.join_n(&paths, None, None, u32::MAX)?;
            let mut fix = fix.into_iter();
            if let Some(at) = normal_at {
                let text: String = fix.next().unwrap().iter().map(|l| format!("    {l}\n")).collect();
                self.body.insert_str(at, &text);
                self.line("}".into());
                self.depth -= 1;
            }
            for ((marker, _), f) in l.breaks.iter().zip(fix) {
                let text: String = f.iter().map(|l| format!("    {l}\n")).collect();
                self.body = self.body.replacen(&format!("    {marker}\n"), &text, 1);
            }
            for a in after {
                self.line(a);
            }
        }
        if l.divergent {
            let mut written: Vec<u32> = self.swrites[wmark.min(self.swrites.len())..].to_vec();
            written.sort();
            written.dedup();
            let mut keep = self.exit_masks(&l, &out, wmark, exit_mark, normal_end.as_ref(), cut);
            keep.extend(self.h60_keep(wmark));
            for &n in &written {
                let n = n as usize;
                if n < self.s.len() && matches!(self.s[n], S::Value | S::Mask(_) | S::MaskHi(_)) && !keep.contains(&n) {
                    self.s[n] = S::Diverged;
                }
            }
            if written.contains(&999) {
                self.scc_bad = true;
                self.scc_mask = None;
            }
            if !l.decisions.iter().all(|(m, ex, _)| ex.is_some_and(|e| self.mask_within(e, *m))) {
                self.ex_poison = true;
                self.masked = true;
            }
        }
        Ok(exit)
    }

    fn exit_masks(&self, l: &LoopCx, out: &LoopOut, wmark: usize, exit_mark: Option<usize>, normal_end: Option<&PathEnd>, cut: u32) -> Vec<usize> {
        let mut keep = Vec::new();
        if let Some(loop_ex) = out.head_ex {
            if self.mfacts[loop_ex as usize].known.is_none() {
                for (&lo, &phi) in &out.phis {
                    let ok_dst = match (self.wave32, self.s.get(lo), self.s.get(lo + 1)) {
                        (true, Some(S::Mask(c)), _) => self.mfacts[*c as usize].known.is_none(),
                        (false, Some(S::Mask(c)), Some(S::MaskHi(h))) if c == h => self.mfacts[*c as usize].known.is_none(),
                        _ => false,
                    };
                    if !ok_dst {
                        continue;
                    }
                    let preserved = |s: &[S]| self.outside_phi(self.mref_in(s, lo), loop_ex, phi, cut, 0) == MRef::Id(phi);
                    if preserved(&out.latch.s)
                        && out.normal.as_ref().is_none_or(|p| preserved(&p.s))
                        && l.breaks.iter().all(|(_, p)| preserved(&p.s))
                        && l.nbreaks.iter().all(|(_, p)| preserved(&p.s))
                        && normal_end.as_ref().is_none_or(|p| preserved(&p.s))
                    {
                        keep.push(lo);
                        if !self.wave32 {
                            keep.push(lo + 1);
                        }
                    }
                }
            }
        }
        let (Some(em), Some(ne), Some(last)) = (exit_mark, normal_end, l.decisions.last()) else { return keep };
        let body: Vec<u32> = self.swrites[wmark.min(em)..em.min(self.swrites.len())].to_vec();
        for &n in &self.swrites[em.min(self.swrites.len())..] {
            let n = n as usize;
            if n >= self.s.len() || body.contains(&(n as u32)) || keep.contains(&n) {
                continue;
            }
            let lo = match self.s[n] {
                S::Mask(_) => n,
                S::MaskHi(_) if n > 0 && !body.contains(&(n as u32 - 1)) => n - 1,
                _ => continue,
            };
            let before = self.mref_in(&out.entry.s, lo);
            if before == MRef::Other || ne.s.get(n).is_none() {
                continue;
            }
            let jumps_same = l.breaks.iter().all(|(_, p)| p.s[lo] == out.entry.s[lo] && p.s[n] == out.entry.s[n]);
            if jumps_same && self.outside(self.mref_in(&ne.s, lo), last.0, cut, 0) == before {
                keep.push(n);
            }
        }
        keep
    }

    fn lp_in(&mut self, code: &[Instr], index: &At, head: usize, enter_at: usize, latch: usize, cut: u32) -> Result<LoopOut, Error> {
        let b = &code[latch];
        let uncond = b.name == "S_BRANCH";
        self.h40_loop(code, head, latch);
        let ngg_entry = self.ngg.loop_entry();
        let entry = self.path();
        let mut phis: BTreeMap<usize, u32> = BTreeMap::new();
        let mut ex_phi: Option<u32> = None;
        let mut head_lines: Vec<String> = Vec::new();
        let mut settled = false;
        for _ in 0..12 {
            self.ngg.loop_pass(&ngg_entry);
            let h = self.path();
            let flags = self.phi_flags(&phis, ex_phi);
            let mark = self.body.len();
            let wm = self.swrites.len();
            self.loop_pass_reset();
            self.depth += 1;
            let r = self.block(code, index, enter_at, latch);
            self.depth -= 1;
            let r = r.and_then(|f| f.live(b.at)).and_then(|live| {
                if !live {
                    err(format!("+{:#x}: a loop whose body always jumps out of it is not written yet", b.at))
                } else if uncond {
                    Ok(None)
                } else {
                    self.classify(b).map(Some)
                }
            });
            let r = r.and_then(|cond| self.latch_decision(&cond, b)).and_then(|_| {
                self.depth += 1;
                let t = self.loop_tail(code, index, head, enter_at, latch);
                self.depth -= 1;
                t
            });
            self.body.truncate(mark);
            self.swrites.truncate(wm);
            r?;
            let a = self.path();
            let (_, _, after) = self.join_n(&[h.clone(), a], Some(&mut phis), Some(&mut ex_phi), cut)?;
            head_lines = after;
            if self.loops.last().unwrap().divergent {
                self.ex_uniform = false;
            }
            if self.path() == h && self.phi_flags(&phis, ex_phi) == flags {
                settled = true;
                break;
            }
        }
        if !settled {
            return err(format!("+{:#x}: the loop's register state did not settle", b.at));
        }
        let head_s = self.s.clone();
        let head_ex = if self.masked { self.ex_id } else { None };
        for l in self.fixups_to(&entry.s, &head_s)? {
            self.line(l);
        }
        let l = self.loops.last().unwrap();
        if l.exit.is_some() {
            let out = l.out.clone();
            self.line(format!("uint {out} = 0u;"));
        }
        self.depth += 1;
        self.ngg.loop_pass(&ngg_entry);
        let guard = format!("bb_guard_{:x}_{}", b.at, self.depth);
        self.line(format!("uint {guard} = 0u;"));
        self.line("[loop] for (;;) {".into());
        self.line(format!("if (++{guard} > 65536u) {{ bb_loop_cut(); break; }}"));
        for l in head_lines {
            self.line(l);
        }
        self.loop_pass_reset();
        if !self.block(code, index, enter_at, latch)?.live(b.at)? {
            return err(format!("+{:#x}: a loop whose body always jumps out of it is not written yet", b.at));
        }
        let cond = if uncond { None } else { Some(self.classify(b)?) };
        self.latch_decision(&cond, b)?;
        let latch_state = self.path();
        let latch_marker = format!("/*{}_latch*/", self.loops.last().unwrap().out);
        let leave = match &cond {
            None => None,
            Some(Cond::Uniform(c)) => Some(c.clone()),
            Some(Cond::Any { id, .. }) => Some(format!("!lm{id}")),
        };
        let leave = self.h68_leave(leave, &cond, b.at, latch);
        if let Some(c) = leave {
            self.line(format!("if ({c}) {{"));
            self.line(latch_marker);
            self.line("break;".into());
            self.line("}".into());
        }
        self.loop_tail(code, index, head, enter_at, latch)?;
        let back = self.path();
        self.h70_loop(&phis, &head_s, &entry, &back, ex_phi);
        for l in self.fixups_to(&back.s, &head_s)? {
            self.line(l);
        }
        self.line("}".into());
        self.depth -= 1;
        Ok(LoopOut { normal: if uncond { None } else { Some(latch_state) }, latch: back, phis, head: head_s, head_ex, entry })
    }

    fn loop_tail(&mut self, code: &[Instr], index: &At, head: usize, entry: usize, latch: usize) -> Result<(), Error> {
        if entry == head {
            return Ok(());
        }
        if !self.block(code, index, head, entry)?.live(code[latch].at)? {
            return err(format!("+{:#x}: a loop entered past its head that jumps out before its entry is not written yet", code[latch].at));
        }
        Ok(())
    }

    fn loop_pass_reset(&mut self) {
        self.h23.cur.clear();
        let l = self.loops.last_mut().unwrap();
        l.breaks.clear();
        l.nbreaks.clear();
        l.decisions.clear();
        l.inner.clear();
        l.first_lanes.clear();
        l.first.clear();
    }

    fn latch_decision(&mut self, cond: &Option<Cond>, b: &Instr) -> Result<(), Error> {
        self.h23.cur.clear();
        match cond {
            Some(Cond::Any { id, if_some: true }) => {
                let ex = if self.masked { self.ex_id } else { None };
                let l = self.loops.last_mut().unwrap();
                l.decisions.push((*id, ex, Vec::new()));
                l.divergent = true;
                Ok(())
            }
            Some(Cond::Any { .. }) => err(format!("+{:#x} {}: a loop repeated while no lane of a mask is on is not written yet", b.at, b.name)),
            _ => Ok(()),
        }
    }

    fn phi_flags(&self, phis: &BTreeMap<usize, u32>, ex_phi: Option<u32>) -> Vec<(bool, bool, MaskFacts)> {
        phis.values().copied().chain(ex_phi).map(|p| (self.masks[p as usize], self.all_lanes[p as usize], self.mfacts[p as usize].clone())).collect()
    }

    fn check_divergent(&self, l: &LoopCx, out: &LoopOut, b: &Instr) -> Result<(), Error> {
        let at = b.at;
        let Some(first) = l.decisions.first() else { return Ok(()) };
        let last = l.decisions.last().unwrap();
        for w in l.decisions.windows(2) {
            if !self.mask_within(w[1].0, w[0].0) {
                return err(format!("+{at:#x}: a loop whose later decision's mask lm{} does not lie within the one before (lm{}) is not written yet", w[1].0, w[0].0));
            }
        }
        let all_within = |seen: &[Option<u32>], m: u32| seen.iter().all(|e| e.is_some_and(|e| self.mask_within(e, m)));
        for (m, _, seg) in &l.decisions {
            if !all_within(seg, *m) {
                return err(format!("+{at:#x}: a vector instruction after a loop decision runs outside its mask lm{m} (lanes that left would run): not written yet"));
            }
        }
        let mut carriers: Vec<(u32, MRef)> = Vec::new();
        for (&n, &p) in &out.phis {
            if out.head.get(n) == Some(&S::Mask(p)) && self.mask_in(&out.latch.s, n).is_some() {
                carriers.push((p, self.mref_in(&out.latch.s, n)));
            }
        }
        if let Some(g) = out.head_ex {
            let back = if out.latch.ex.masked { out.latch.ex.ex_id.map(MRef::Id).unwrap_or(MRef::Other) } else { MRef::All };
            carriers.push((g, back));
        }
        let inner_ok = |carrier: u32| {
            l.inner.iter().all(|(k, gs, _)| {
                let prior = if *k == 0 { carrier } else { l.decisions[*k - 1].0 };
                gs.iter().all(|g| self.outside(MRef::Id(l.decisions[*k].0), *g, prior + 1, 0) == MRef::Id(prior))
            })
        };
        let first_lanes_ok = |p: u32, back: MRef, entry: Option<MRef>| {
            if l.first_lanes.is_empty() {
                return true;
            }
            let entry_on = match entry {
                Some(MRef::All) => true,
                Some(MRef::Id(e)) => self.some_lane(e) == Some(None),
                _ => false,
            };
            let made_always = |k: usize| l.inner.iter().all(|(j, gs, deep)| *j > k || *deep as usize == gs.len());
            let back_on = back == MRef::Id(p) || back == MRef::All || l.decisions.iter().enumerate().any(|(k, d)| back == MRef::Id(d.0) && made_always(k));
            entry_on && back_on && l.first_lanes.iter().all(|(k, e)| if *k == 0 { *e == p } else { *e == l.decisions[*k - 1].0 && made_always(*k - 1) })
        };
        let mut entries: Vec<Option<MRef>> = Vec::new();
        for (&n, &p) in &out.phis {
            if out.head.get(n) == Some(&S::Mask(p)) && self.mask_in(&out.latch.s, n).is_some() {
                entries.push(self.mask_in(&out.entry.s, n).map(|_| self.mref_in(&out.entry.s, n)));
            }
        }
        if out.head_ex.is_some() {
            entries.push(Some(if out.entry.ex.masked { out.entry.ex.ex_id.map(MRef::Id).unwrap_or(MRef::Other) } else { MRef::All }));
        }
        let base = |p: u32, back: MRef| all_within(&l.first, p) && self.mask_within(first.0, p) && self.within_at(back, MRef::Id(last.0), 0) && inner_ok(p);
        let ok = carriers.iter().zip(entries.iter()).any(|((p, back), entry)| base(*p, *back) && first_lanes_ok(*p, *back, *entry));
        if !ok && carriers.iter().any(|(p, back)| base(*p, *back)) {
            return err(format!("+{at:#x}: V_READFIRSTLANE_B32 in a loop that lanes leave at different passes, where EXEC is not proved to be the lanes still in it with a lane on, is not written yet"));
        }
        if !ok && !l.inner.is_empty() && carriers.iter().any(|(p, back)| all_within(&l.first, *p) && self.mask_within(first.0, *p) && self.within_at(*back, MRef::Id(last.0), 0)) {
            return err(format!("+{at:#x}: a loop decision inside code run only when some lane of a mask is on may leave lanes outside that mask: not written yet"));
        }
        if !ok {
            return err(format!("+{at:#x}: a loop lanes leave at different passes, with no mask it carries proved to hold the lanes still in it, is not written yet"));
        }
        Ok(())
    }

    fn lp_rotated(&mut self, code: &[Instr], index: &At, head: usize, entry: usize, latch: usize, hi: usize) -> Result<usize, Error> {
        let b = &code[latch];
        if b.name == "S_BRANCH" {
            return err(format!("+{:#x} an unconditional backward S_BRANCH to a loop entered past its head is not written yet", b.at));
        }
        if !self.block(code, index, entry, latch)?.live(b.at)? {
            return err(format!("+{:#x}: a loop entered past its head whose first part jumps out is not written yet", b.at));
        }
        match self.classify(b)? {
            Cond::Uniform(c) => {
                let before = self.path();
                self.depth += 1;
                self.line(format!("if (!({c})) {{"));
                let next = self.lp(code, index, head, head, latch, hi)?;
                if next != latch + 1 {
                    return err(format!("+{:#x}: a loop entered past its head with jumps out of it is not written yet", b.at));
                }
                let then_at = self.body.len();
                let after = self.path();
                self.set_path(&before);
                let (_, fix, lines) = self.join_n(&[after, before], None, None, u32::MAX)?;
                if !fix[0].is_empty() {
                    let text: String = fix[0].iter().map(|l| format!("    {l}\n")).collect();
                    self.body.insert_str(then_at, &text);
                }
                if !fix[1].is_empty() {
                    self.line("} else {".into());
                    for l in &fix[1] {
                        self.line(l.clone());
                    }
                }
                self.line("}".into());
                for l in lines {
                    self.line(l);
                }
                self.depth -= 1;
                Ok(next)
            }
            Cond::Any { id, if_some: true } => {
                let next = self.maybe_skipped(code, index, Inner::Loop(head, latch, hi), id, None, b)?;
                if next != latch + 1 {
                    return err(format!("+{:#x}: a loop entered past its head with jumps out of it is not written yet", b.at));
                }
                Ok(next)
            }
            Cond::Any { .. } => err(format!("+{:#x} {}: a loop repeated while no lane of a mask is on is not written yet", b.at, b.name)),
        }
    }

    fn join_n(&mut self, paths: &[PathEnd], phis: Option<&mut BTreeMap<usize, u32>>, ex_phi: Option<&mut Option<u32>>, cut: u32) -> Result<(PathEnd, Vec<Vec<String>>, Vec<String>), Error> {
        let mut local = BTreeMap::new();
        let phis = match phis {
            Some(p) => p,
            None => &mut local,
        };
        self.s = paths[0].s.clone();
        self.uniform = paths[0].u.clone();
        self.h23_join(&paths.iter().map(|p| p.h23.clone()).collect::<Vec<_>>());
        for p in &paths[1..] {
            self.merge_into(&p.s, &p.u, Some(&mut *phis));
        }
        self.h54_join(paths);
        let side = |tx: &Tx, s: &[S], n: usize| -> Side {
            match (tx.mask_in(s, n), &s[n]) {
                (Some(_), S::Mask(id)) => Side::Id(*id),
                (Some((_, _, true)), _) => Side::All,
                (Some(_), _) => Side::None,
                (None, _) => Side::Other,
            }
        };
        let mut joined: Vec<(u32, Vec<Side>)> = Vec::new();
        for (&n, &p) in phis.iter() {
            if self.s.get(n) != Some(&S::Mask(p)) {
                continue;
            }
            let fs: Vec<MaskFacts> = paths.iter().map(|q| self.facts_in(&q.s, n)).collect();
            self.mfacts[p as usize] = MaskFacts::joined(&fs, p, cut);
            joined.push((p, paths.iter().map(|q| side(self, &q.s, n)).collect()));
        }
        let mut after = Vec::new();
        let any_masked = paths.iter().any(|p| p.ex.masked);
        let ex_id = if !any_masked {
            None
        } else if paths.iter().all(|p| p.ex.masked && p.ex.ex_id.is_some() && p.ex.ex_id == paths[0].ex.ex_id) {
            paths[0].ex.ex_id
        } else if let Some(&(_, p)) = phis.iter().find(|(n, p)| self.s.get(**n) == Some(&S::Mask(**p)) && paths.iter().all(|q| q.ex.masked && q.ex.ex_id.is_some_and(|e| q.s.get(**n) == Some(&S::Mask(e))))).map(|(n, p)| (*n, *p)).as_ref() {
            Some(p)
        } else {
            let e = match ex_phi {
                Some(slot) => match *slot {
                    Some(e) => e,
                    None => {
                        let e = self.new_mask(false);
                        *slot = Some(e);
                        e
                    }
                },
                None => self.new_mask(false),
            };
            let fs: Vec<MaskFacts> = paths.iter().map(|q| if q.ex.masked { q.ex.ex_id.map(|x| self.idfacts(x)).unwrap_or_default() } else { MaskFacts::default() }).collect();
            self.mfacts[e as usize] = MaskFacts::joined(&fs, e, cut);
            self.masks[e as usize] = paths.iter().all(|p| p.ex.ex_uniform);
            after.push(format!("lm{e} = bb_ex;"));
            joined.push((e, paths.iter().map(|q| if !q.ex.masked { Side::All } else { q.ex.ex_id.map(Side::Id).unwrap_or(Side::Other) }).collect()));
            Some(e)
        };
        let mut until: Vec<usize> = paths.iter().flat_map(|p| p.ex.allow.iter().map(|(u, _)| *u)).collect();
        until.sort();
        until.dedup();
        let mut allow: Vec<(usize, u32)> = Vec::new();
        let mut allow_fix: Vec<(u32, usize)> = Vec::new();
        let of = |q: &PathEnd, u: usize| q.ex.allow.iter().find(|(v, _)| *v == u).map(|(_, a)| *a);
        for u in until {
            let first = of(&paths[0], u);
            if first.is_some() && paths.iter().all(|q| of(q, u) == first) {
                allow.push((u, first.unwrap()));
                continue;
            }
            let a = self.new_mask(false);
            let fs: Vec<MaskFacts> = paths.iter().map(|q| of(q, u).map(|x| self.idfacts(x)).unwrap_or_default()).collect();
            self.mfacts[a as usize] = MaskFacts::joined(&fs, a, cut);
            joined.push((a, paths.iter().map(|q| of(q, u).map(Side::Id).unwrap_or(Side::All)).collect()));
            allow.push((u, a));
            allow_fix.push((a, u));
        }
        for (p, sides) in &joined {
            self.mdef[*p as usize] = MDef::Phi(sides.iter().map(|x| match x {
                Side::None => MRef::None,
                Side::All => MRef::All,
                Side::Id(i) => MRef::Id(*i),
                Side::Other => MRef::Other,
            }).collect());
        }
        self.h65_join(&joined.iter().map(|(p, _)| *p).collect::<Vec<_>>(), paths.len());
        for (p, sides) in &joined {
            let quad = sides.iter().all(|x| match x {
                Side::None | Side::All => true,
                Side::Id(i) => self.mfacts[*i as usize].quad && self.mfacts[*i as usize].known.is_none(),
                Side::Other => false,
            });
            self.h33_quad(*p, quad);
        }
        let within = |tx: &Tx, x: &Side, y: &Side| match (x, y) {
            (Side::None, _) | (_, Side::All) => true,
            (Side::Id(a), Side::Id(b)) => tx.mask_within(*a, *b),
            _ => false,
        };
        for (p, sp) in &joined {
            for (q, sq) in &joined {
                if p != q && sp.iter().zip(sq).all(|(x, y)| within(self, x, y)) && !self.mfacts[*p as usize].within.contains(q) {
                    self.mfacts[*p as usize].within.push(*q);
                    self.mfacts[*p as usize].within.sort();
                }
            }
        }
        self.h57_join(paths, &joined);
        self.h60.tags = Tx::h60_join(&paths.iter().map(|p| p.h60.clone()).collect::<Vec<_>>());
        let first = &paths[0].ex;
        let ex = ExState {
            masked: any_masked,
            ex_uniform: paths.iter().all(|p| p.ex.ex_uniform),
            scc_bad: paths.iter().any(|p| p.ex.scc_bad),
            ex_id,
            ex_poison: paths.iter().any(|p| p.ex.ex_poison),
            scc_mask: if paths.iter().all(|p| p.ex.scc_mask == first.scc_mask) { first.scc_mask } else { None },
            allow,
        };
        let h33_phis: Vec<(usize, u32)> = phis.iter().map(|(n, p)| (*n, *p)).collect();
        self.h33_join(paths, &h33_phis, &ex);
        self.h34_join(paths, &ex);
        let rtz = if paths.iter().all(|p| p.rtz == paths[0].rtz) { paths[0].rtz } else { None };
        let mut ngg = paths[0].ngg.0.clone();
        for p in &paths[1..] {
            ngg.join(&p.ngg.0);
        }
        let out = PathEnd { s: self.s.clone(), u: self.uniform.clone(), ex, rtz, ngg: ngg::NggPath(ngg), h23: self.h23.cur.clone(), h54: self.h54.clone(), h57: self.h57.on.clone(), h60: self.h60.tags.clone() };
        let mut fix = Vec::new();
        for p in paths {
            let mut f = self.fixups_to(&p.s, &out.s)?;
            for (a, u) in &allow_fix {
                f.push(format!("lm{a} = {};", of(p, *u).map(|x| format!("lm{x}")).unwrap_or("true".into())));
            }
            fix.push(f);
        }
        self.set_path(&out);
        Ok((out, fix, after))
    }

    fn mask_in(&self, s: &[S], n: usize) -> Option<(String, bool, bool)> {
        let hi = |v: &S| self.wave32 || s.get(n + 1) == Some(v);
        match s.get(n)? {
            S::Mask(id) if hi(&S::MaskHi(*id)) => Some((format!("lm{id}"), self.masks[*id as usize], self.all_lanes[*id as usize])),
            S::Const(c) if (*c == 0 || *c == u32::MAX) && hi(&S::Const(*c)) => Some(((if *c == 0 { "false" } else { "true" }).to_string(), true, *c != 0)),
            _ => None,
        }
    }

    fn mask_value_in(&self, s: &[S], n: usize) -> Option<(String, bool, bool)> {
        if !matches!(self.stage, Stage::Compute | Stage::Mesh) {
            return None;
        }
        lane_mask_expr(s, n, self.wave32).map(|e| (e, false, false))
    }

    fn merge_into(&mut self, other: &[S], other_uniform: &[bool], mut phis: Option<&mut BTreeMap<usize, u32>>) {
        let width = if self.wave32 { 1 } else { 2 };
        let mut n = 0;
        while n < self.s.len() {
            if matches!(self.s[n], S::Mask(_)) || matches!(other[n], S::Mask(_)) {
                let end = (n + width).min(self.s.len());
                if self.s[n..end] != other[n..end] {
                    let left = self.mask_in(&self.s, n).or_else(|| self.mask_value_in(&self.s, n));
                    let right = self.mask_in(other, n).or_else(|| self.mask_value_in(other, n));
                    match (left, right) {
                        (Some((_, ua, la)), Some((_, ub, lb))) => {
                            let p = match phis.as_ref().and_then(|m| m.get(&n).copied()) {
                                Some(p) => p,
                                None => {
                                    let p = self.new_mask(true);
                                    self.all_lanes[p as usize] = true;
                                    if let Some(m) = phis.as_mut() {
                                        m.insert(n, p);
                                    }
                                    p
                                }
                            };
                            self.masks[p as usize] &= ua && ub;
                            self.all_lanes[p as usize] &= la && lb;
                            self.s[n] = S::Mask(p);
                            if width == 2 && n + 1 < self.s.len() {
                                self.s[n + 1] = S::MaskHi(p);
                            }
                        }
                        (a, b) if self.h33_dead_join() && (a.is_some() || b.is_some()) && n + width <= 106 && phis.is_some() && (self.h33_source(&self.s, n) || self.h33_source(other, n)) => {
                            let p = match phis.as_ref().and_then(|m| m.get(&n).copied()) {
                                Some(p) => p,
                                None => {
                                    let p = self.new_mask(false);
                                    if let Some(m) = phis.as_mut() {
                                        m.insert(n, p);
                                    }
                                    p
                                }
                            };
                            self.masks[p as usize] = false;
                            self.all_lanes[p as usize] = false;
                            self.s[n] = S::Mask(p);
                            if width == 2 {
                                self.s[n + 1] = S::MaskHi(p);
                            }
                        }
                        _ => {
                            for k in n..end {
                                if self.s[k] != other[k] {
                                    self.s[k] = S::Unknown;
                                }
                            }
                        }
                    }
                }
                n = end;
                continue;
            }
            if self.s[n] != other[n] {
                let carried = |x: &S| matches!(x, S::Const(_) | S::Value | S::User(_) | S::Lin { .. } | S::UserOr { .. } | S::Group(_));
                let ok_side = |x: &S| matches!(x, S::Uninit) || carried(x);
                self.s[n] = if (n < 108 || n >= wave::SLOT_BASE)
                    && (carried(&self.s[n]) || carried(&other[n]))
                    && ok_side(&self.s[n])
                    && ok_side(&other[n])
                {
                    self.sgprs_used = self.sgprs_used.max(n as u32 + 1);
                    S::Value
                } else {
                    S::Unknown
                };
            }
            n += 1;
        }
        for n in 0..self.uniform.len() {
            self.uniform[n] = self.uniform[n] && other_uniform[n];
        }
    }

    fn fixups_to(&mut self, from: &[S], to: &[S]) -> Result<Vec<String>, Error> {
        let mut masks: Vec<(u32, String)> = Vec::new();
        let mut lines = Vec::new();
        for n in 0..to.len() {
            if to[n] == from[n] {
                continue;
            }
            match &to[n] {
                S::Mask(p) => {
                    let Some((e, _, _)) = self.mask_in(from, n).or_else(|| self.mask_value_in(from, n)) else {
                        if self.h33_dead_join() {
                            masks.push((*p, "false".into()));
                            continue;
                        }
                        return err(format!("s{n}: a joined lane mask from {:?}", from[n]));
                    };
                    if e != format!("lm{p}") {
                        masks.push((*p, e));
                    }
                }
                S::Value => match &from[n] {
                    S::Const(_) | S::Value | S::Uninit => {}
                    _ => {
                        let saved = std::mem::replace(&mut self.s, from.to_vec());
                        let e = self.u(Operand::Sgpr(n as u8));
                        self.s = saved;
                        lines.push(format!("s{n} = {};", e?));
                    }
                },
                S::Unknown | S::Uninit | S::MaskHi(_) => {}
                other => return err(format!("s{n}: a join to {other:?} from {:?}", from[n])),
            }
        }
        let clash = masks.iter().any(|(_, e)| masks.iter().any(|(p, _)| *e == format!("lm{p}")));
        if clash {
            let at = self.body.len();
            for (p, e) in &masks {
                lines.push(format!("bool bb_j{p}_{at} = {e};"));
            }
            for (p, _) in &masks {
                lines.push(format!("lm{p} = bb_j{p}_{at};"));
            }
        } else {
            for (p, e) in masks {
                lines.push(format!("lm{p} = {e};"));
            }
        }
        Ok(lines)
    }

    fn sval(&self, o: Operand) -> S {
        match o {
            Operand::Sgpr(n) => self.s[n as usize].clone(),
            Operand::VccLo | Operand::VccHi => match &self.s[if o == Operand::VccLo { 106 } else { 107 }] {
                S::Mask(_) | S::MaskHi(_) => S::Unknown,
                value => value.clone(),
            },
            Operand::Int(c) => S::Const(c as u32),
            Operand::Literal(l) => S::Const(l),
            Operand::Float(f) => S::Const(f.to_bits()),
            _ => S::Unknown,
        }
    }

    fn sampler(&mut self, samp: &[S]) -> Result<usize, Error> {
        self.sampler_kind(samp, false)
    }

    fn sampler_kind(&mut self, samp: &[S], cmp: bool) -> Result<usize, Error> {
        if let [S::Const(a), S::Const(b), S::Const(c), S::Const(d)] = samp[..] {
            return Ok(self.res(if cmp { Resource::StaticSamplerCmp([a, b, c, d]) } else { Resource::StaticSampler([a, b, c, d]) }));
        }
        if let S::Desc { table, offset, i: first, index } = &samp[0] {
            let whole = samp.iter().enumerate().all(|(k, x)| matches!(x, S::Desc { table: t, offset: o, i, index: ix } if t == table && o == offset && *i as usize == *first as usize + k && ix == index));
            if let (S::Table(u), true) = (&**table, whole) {
                let (user, offset, index) = (*u, *offset + 4 * *first as u32, *index);
                return Ok(self.res(if cmp { Resource::TableSamplerCmp { user, offset, index } } else { Resource::TableSampler { user, offset, index } }));
            }
        }
        err(format!("a sampler from {:?} is not written yet", samp[0]))
    }

    fn load_run_desc(&mut self, i: &Instr, count: u32, d: u32, imm: u32, lo: &S, hi: &S) -> Result<Option<()>, Error> {
        let so = i.bits(63, 57);
        let soff_run = so < 108 && matches!(self.s[so as usize], S::Value);
        let base = i.bits(5, 0) * 2;
        let (user, lo_e, hi_e) = match (lo, hi) {
            (S::User(u) | S::Table(u), S::Const(0)) if soff_run => {
                self.user_dwords = self.user_dwords.max(*u as u32 + 1);
                (*u, format!("bb_user({u})"), "0u".to_string())
            }
            (S::Lin { src: Src::User(_), .. }, S::Const(0)) if so == 125 || so < 108 => {
                (255u8, self.u(Operand::Sgpr(base as u8))?, "0u".to_string())
            }
            (S::Value, S::Value) if so == 125 || so < 108 => (255u8, self.u(Operand::Sgpr(base as u8))?, self.u(Operand::Sgpr(base as u8 + 1))?),
            _ => return Ok(None),
        };
        let soff = if so == 125 { "0u".to_string() } else { self.u(Operand::Sgpr(so as u8))? };
        let id = match self.runs.iter().position(|a| *a == i.at) {
            Some(p) => p,
            None => {
                self.runs.push(i.at);
                self.runs.len() - 1
            }
        };
        if id > u16::MAX as usize {
            return err("too many descriptors at run-time addresses".into());
        }
        let t = format!("bb_a{}", i.at);
        self.line(format!("uint64_t {t} = ((uint64_t({hi_e}) << 32) | uint64_t({lo_e})) + uint64_t(int64_t(int({}))) + uint64_t({soff});", imm as i32));
        self.line(format!("bb_dyn{id} = uint({t});"));
        self.line(format!("bb_dynh{id} = uint({t} >> 32);"));
        let run = Some((Src::Run(id as u16), 1));
        for r in 0..self.s.len() as u32 {
            if (r < d || r >= d + count) && matches!(&self.s[r as usize], S::Desc { index, .. } if *index == run) {
                self.s[r as usize] = S::Unknown;
            }
        }
        for k in 0..count {
            self.sset(d + k, S::Desc { table: Box::new(S::Table(user)), offset: 0, i: k as u8, index: run });
        }
        Ok(Some(()))
    }

    fn soffset(&self, i: &Instr) -> Result<(u32, Index), Error> {
        let n = i.bits(63, 57);
        if n == 125 {
            return Ok((0, None));
        }
        if n >= 108 {
            return err(format!("{} with offset register {n} is not written yet", i.name));
        }
        match self.s[n as usize].clone() {
            S::Const(c) => Ok((c, None)),
            S::User(k) => Ok((0, Some((Src::User(k), 1)))),
            S::Lin { src, mul, add } => Ok((add, Some((src, mul)))),
            other => {
                let base = i.bits(5, 0) * 2;
                let kind = match self.s[base as usize] {
                    S::User(k) | S::Table(k) => format!("user dword {k}"),
                    ref o => format!("{o:?}"),
                };
                err(format!("{} with an offset of {other:?} from {kind} is not written yet", i.name))
            }
        }
    }

    fn table_resource(&mut self, base: u32, texture: bool) -> Result<usize, Error> {
        match self.s[base as usize].clone() {
            S::Desc { table, offset, i, index } => match *table {
                S::Table(u) => {
                    let offset = offset + 4 * i as u32;
                    Ok(self.res(if texture { Resource::TableTexture { user: u, offset, index, dim: 1, d16: false } } else { Resource::TableBuffer { user: u, offset, index } }))
                }
                S::VbTable(_) if index.is_none() => Ok(self.res(Resource::VertexBuffer { slot: (offset + 4 * i as u32) / 16 })),
                t => err(format!("a descriptor from {t:?} is not written yet")),
            },
            S::User(k) if !texture && matches!(self.s[base as usize + 1], S::User(h) | S::UserOr { k: h, .. } if h == k + 1) => {
                if let S::UserOr { c, .. } = self.s[base as usize + 1] {
                    if c >> 30 != 0 {
                        return err(format!("a root buffer V# with dword 1 bits 31:30 = {} (swizzle/cache swizzle) is not written yet", c >> 30));
                    }
                }
                Ok(self.res(Resource::RootBuffer { user: k }))
            }
            other => err(format!("s{base} holds {other:?} where a descriptor is used")),
        }
    }

    fn fetch(&mut self, i: &Instr) -> Result<(), Error> {
        let (d, src) = (i.bits(22, 16), i.bits(7, 0));
        let Some(inputs) = self.inputs.clone() else { return err("S_SWAPPC_B64 (a subroutine call) is not written yet".into()) };
        if (d, src) != (4, 4) || self.depth != 0 {
            return err(format!("S_SWAPPC_B64 s[{d}..], s[{src}..] is not the fetch shader call (s[4:5], at the top level)"));
        }
        for (k, inp) in inputs.iter().enumerate() {
            let Some((comps, bgra)) = vertex_format(inp.format) else { return err(format!("vertex input format {} is not written yet", inp.format)) };
            let r = self.res(Resource::VertexBuffer { slot: inp.slot });
            let a = format!("ia{}_{k}", i.at);
            let index = match inp.instance_step {
                None => "(vertex + bb_base_vertex)".to_string(),
                Some(0) => "bb_base_instance".to_string(),
                Some(step) => format!("(bb_base_instance + instance / {step}u)"),
            };
            self.line(format!("uint {a} = {};", at_view(r, format!("{index} * bb_stride({r}) + {}u", inp.offset))));
            let float = comps.iter().any(|(_, _, kind)| matches!(kind, 'f' | 'h' | 'u' | 's'));
            for c in 0..4u32 {
                if inp.mask >> c & 1 == 0 {
                    continue;
                }
                let from = if bgra && c < 3 { 2 - c } else { c };
                let e = match comps.get(from as usize) {
                    None if c == 3 => if float { "asuint(1.0f)".to_string() } else { "1u".to_string() },
                    None => "0u".to_string(),
                    Some(&(o, bits, kind)) => {
                        let raw = if bits % 8 == 0 { format!("bb_bits(r{r}, {a} + {}u, {bits}u)", o / 8) } else { format!("bb_bfe(bb_bits(r{r}, {a}, 32u), {o}u, {bits}u)") };
                        let max = ((1u64 << bits) - 1) as u32;
                        let sext = format!("(int({raw} << {}u) >> {}u)", 32 - bits, 32 - bits);
                        match kind {
                            'f' => raw,
                            'h' => format!("asuint(f16tof32({raw}))"),
                            'u' => format!("asuint(float({raw}) / {max}.0f)"),
                            's' => format!("asuint(max(float({sext}) / {}.0f, -1.0f))", (max >> 1)),
                            'S' => format!("uint({sext})"),
                            _ => raw,
                        }
                    }
                };
                let v = self.vgpr(inp.vgpr + c);
                self.line(format!("{v} = {e};"));
                if let Some(u) = self.uniform.get_mut((inp.vgpr + c) as usize) {
                    *u = false;
                }
            }
        }
        Ok(())
    }

    fn buffer_store(&mut self, i: &Instr) -> Result<(), Error> {
        let n = match i.name { "BUFFER_STORE_DWORD" => 1, "BUFFER_STORE_DWORDX2" => 2, "BUFFER_STORE_DWORDX3" => 3, _ => 4 };
        let srsrc = i.bits(52, 48) * 4;
        let (vaddr, vdata, offset) = (i.bits(39, 32), i.bits(47, 40), i.bits(11, 0));
        let (offen, idxen) = (i.bits(12, 12), i.bits(13, 13));
        if i.bits(54, 54) == 1 {
            return err(format!("{} with TFE is not written yet", i.name));
        }
        let soff = self.u(i.src(63, 56))?;
        let r = self.table_resource(srsrc, false)?;
        let rw = match self.resources[r].clone() {
            Resource::TableBuffer { user, offset, index } | Resource::TableRwBuffer { user, offset, index } => Resource::TableRwBuffer { user, offset, index },
            Resource::TableTyped { user, offset, index } => Resource::TableRwTyped { user, offset, index, stores: 0 },
            t @ Resource::TableRwTyped { .. } => t,
            Resource::RootBuffer { user } | Resource::RootRwBuffer { user } => Resource::RootRwBuffer { user },
            other => return err(format!("{} to {other:?} is not written yet", i.name)),
        };
        self.resources[r] = rw;
        let a = self.mubuf_rw_address(i, r, srsrc, vaddr, offen, idxen, soff, offset);
        let vals: Vec<String> = (0..n).map(|k| self.vgpr(vdata + k)).collect();
        let call = match n {
            1 => format!("r{r}.Store({a}, {});", vals[0]),
            k => format!("r{r}.Store{k}({a}, uint{k}({}));", vals.join(", ")),
        };
        self.line(call);
        Ok(())
    }

    fn global_vector_root(&self, i: &Instr) -> Option<u8> {
        if self.stage != Stage::Compute {
            return None;
        }
        let (code, index, indirect) = self.h4.program()?;
        if indirect {
            return None;
        }
        let k = *index.get(&i.at)?;
        let v = i.bits(39, 32);
        if v >= 255 {
            return None;
        }
        let lo = self.def_of_exact(k, h4::Reg::V(v))?;
        let hi = self.def_of_exact(k, h4::Reg::V(v + 1))?;
        if lo >= hi || (lo + 1..=k).any(|n| self.branch_targets.contains(&n)) {
            return None;
        }
        if (lo + 1..k).any(|n| n != hi && !matches!(code[n].format, Format::Sop1 | Format::Sop2 | Format::Sopk | Format::Sopc | Format::Sopp | Format::Smem)) {
            return None;
        }
        let (low, high) = (&code[lo], &code[hi]);
        let (a, off, _, dl) = self.vop_srcs(low);
        let (b, zero, cin, dh) = self.vop_srcs(high);
        if dl != v || dh != v + 1 {
            return None;
        }
        match (low.name, low.format, high.name, high.format) {
            ("V_MOV_B32", Format::Vop1, "V_MOV_B32", Format::Vop1) => {}
            ("V_ADD_CO_U32", Format::Vop3b, "V_ADD_CO_CI_U32", Format::Vop3a | Format::Vop3b)
                if low.bits(15, 15) == 0 && low.bits(14, 8) == 106
                    && matches!(off, Operand::Vgpr(_))
                    && matches!(zero, Operand::Int(0))
                    && matches!(cin, Operand::VccLo)
                    && self.def_of(hi, h4::Reg::S(106)) == Some(lo)
                    && self.def_of(hi, h4::Reg::S(107)) == Some(lo)
                    && high.bits(15, 15) == 0 => {}
            _ => return None,
        }
        let (Operand::Sgpr(a), Operand::Sgpr(b)) = (a, b) else { return None };
        if a >= 106 || b >= 106 {
            return None;
        }
        let unchanged = |from: usize, reg: u8| code[from + 1..k].iter().all(|i| match h4::sgpr_writes(i) {
            h4::Wr::None => true,
            h4::Wr::Range(first, last) => u32::from(reg) < first || u32::from(reg) > last,
            h4::Wr::All => false,
        });
        if !unchanged(lo, a) || !unchanged(hi, b) {
            return None;
        }
        match (&self.s[a as usize], &self.s[b as usize]) {
            (S::User(lo), S::User(hi)) if lo.checked_add(1) == Some(*hi) => Some(*lo),
            _ => None,
        }
    }

    fn global_mem(&mut self, i: &Instr) -> Result<(), Error> {
        if i.bits(12, 12) == 1 {
            return err(format!("{} with LDS is not written yet", i.name));
        }
        let saddr = i.bits(54, 48);
        let vector_root = if saddr == 125 && i.name.contains("_DWORD") { self.global_vector_root(i) } else { None };
        if saddr >= 106 && vector_root.is_none() {
            return err(format!("{} with SADDR {saddr} (no proven buffer address) is not written yet", i.name));
        }
        let store = i.name.starts_with("GLOBAL_STORE_");
        let (r, extra_off) = if let Some(user) = vector_root {
            (self.res(Resource::RootBuffer { user }), 0u32)
        } else { match self.s[saddr as usize].clone() {
            S::User(k) if matches!(self.s[saddr as usize + 1], S::User(h) | S::UserOr { k: h, .. } if h == k + 1) => {
                (self.res(Resource::RootBuffer { user: k }), 0u32)
            }
            S::Lin { src: Src::User(k), mul: 1, add } if matches!(self.s[saddr as usize + 1], S::User(h) | S::UserOr { k: h, .. } if h == k + 1) => {
                (self.res(Resource::RootBuffer { user: k }), add)
            }
            S::Table(k) => {
                (self.res(Resource::RootBuffer { user: k }), 0u32)
            }
            S::Desc { table, offset, i: 0, index } => {
                if !matches!(&self.s[saddr as usize + 1], S::Desc { table: t, offset: o, i, index: ix } if *t == table && offset.checked_add(4).is_some_and(|next| o.checked_add(4 * *i as u32) == Some(next)) && *ix == index) {
                    return err(format!("{} with an incomplete or mismatched descriptor pair in s[{saddr}:{}] is not written yet", i.name, saddr + 1));
                }
                match *table {
                    S::Table(u) => (self.res(Resource::TableBuffer { user: u, offset, index }), 0u32),
                    t => return err(format!("{} from descriptor table {t:?} is not written yet", i.name)),
                }
            }
            other => return err(format!("{} with s{saddr} holding {other:?} is not written yet", i.name)),
        } };
        if store {
            let rw = match self.resources[r].clone() {
                Resource::TableBuffer { user, offset, index } | Resource::TableRwBuffer { user, offset, index } => Resource::TableRwBuffer { user, offset, index },
                Resource::RootBuffer { user } | Resource::RootRwBuffer { user } => Resource::RootRwBuffer { user },
                other => return err(format!("{} to {other:?} is not written yet", i.name)),
            };
            self.resources[r] = rw;
        }
        let v = i.bits(39, 32);
        let vaddr = self.vgpr(v);
        let inst_off = ((i.bits(11, 0) << 20) as i32) >> 20;
        let a = format!("g{}", i.at);
        let valid = vector_root.map(|user| {
            let hi = user + 1;
            let source_hi = self.vgpr(v + 1);
            self.user_dwords = self.user_dwords.max(u32::from(user) + 2);
            let imm = if inst_off < 0 { format!("- uint64_t({}u)", -inst_off) } else { format!("+ uint64_t({inst_off}u)") };
            self.line(format!("uint64_t {a}va = ((uint64_t({source_hi}) << 32) | uint64_t({vaddr})) {imm};"));
            self.line(format!("uint64_t {a}base = (uint64_t(bb_user({hi}) & 65535u) << 32) | uint64_t(bb_user({user}));"));
            self.line(format!("uint64_t {a}delta = {a}va - {a}base;"));
            self.line(format!("uint {a}bytes; r{r}.GetDimensions({a}bytes);"));
            let count = match i.name.as_bytes().last() { Some(b'2') => 8, Some(b'3') => 12, Some(b'4') => 16, _ => 4 };
            self.line(format!("uint {a} = {};", at_view(r, format!("uint({a}delta)"))));
            format!("{a}delta <= uint64_t(0xFFFFFFE0u) && ({a} & 3u) == 0u && uint64_t({a}) + {count}u <= uint64_t({a}bytes)")
        });
        if valid.is_none() {
            let total_off = i64::from(extra_off) + i64::from(inst_off);
            let addr_expr = if total_off == 0 {
                vaddr
            } else if total_off > 0 {
                format!("({vaddr} + {}u)", total_off as u32)
            } else {
                format!("({vaddr} - {}u)", (-total_off) as u32)
            };
            self.line(format!("uint {a} = {};", at_view(r, addr_expr)));
        }
        if store {
            let n = match i.name {
                "GLOBAL_STORE_DWORD" => 1,
                "GLOBAL_STORE_DWORDX2" => 2,
                "GLOBAL_STORE_DWORDX3" => 3,
                "GLOBAL_STORE_DWORDX4" => 4,
                _ => return err(format!("{} is not written yet", i.name)),
            };
            let vdata = i.bits(47, 40);
            let vals: Vec<String> = (0..n).map(|k| self.vgpr(vdata + k)).collect();
            let call = match n {
                1 => format!("r{r}.Store({a}, {});", vals[0]),
                k => format!("r{r}.Store{k}({a}, uint{k}({}));", vals.join(", ")),
            };
            if let Some(valid) = valid {
                self.line(format!("if ({valid}) {{ {call} }}"));
            } else {
                self.line(call);
            }
        } else {
            let vdst = i.bits(63, 56);
            match i.name {
                "GLOBAL_LOAD_DWORD" | "GLOBAL_LOAD_DWORDX2" | "GLOBAL_LOAD_DWORDX3" | "GLOBAL_LOAD_DWORDX4" => {
                    let n = match i.name {
                        "GLOBAL_LOAD_DWORD" => 1,
                        "GLOBAL_LOAD_DWORDX2" => 2,
                        "GLOBAL_LOAD_DWORDX3" => 3,
                        _ => 4,
                    };
                    if n == 1 {
                        let v = self.vgpr(vdst);
                        if let Some(valid) = &valid {
                            self.line(format!("{v} = 0u; if ({valid}) {{ {v} = r{r}.Load({a}); }}"));
                        } else {
                            self.line(format!("{v} = r{r}.Load({a});"));
                        }
                        if let Some(u) = self.uniform.get_mut(vdst as usize) {
                            *u = false;
                        }
                    } else {
                        let t = format!("gl{}", i.at);
                        if let Some(valid) = &valid {
                            self.line(format!("uint{n} {t} = 0u; if ({valid}) {{ {t} = r{r}.Load{n}({a}); }}"));
                        } else {
                            self.line(format!("uint{n} {t} = r{r}.Load{n}({a});"));
                        }
                        for k in 0..n {
                            let v = self.vgpr(vdst + k);
                            self.line(format!("{v} = {t}.{};", ['x', 'y', 'z', 'w'][k as usize]));
                            if let Some(u) = self.uniform.get_mut((vdst + k) as usize) {
                                *u = false;
                            }
                        }
                    }
                }
                "GLOBAL_LOAD_UBYTE" | "GLOBAL_LOAD_SBYTE" | "GLOBAL_LOAD_USHORT" | "GLOBAL_LOAD_SSHORT" => {
                    let bits = if i.name.ends_with("BYTE") { 8 } else { 16 };
                    let raw = format!("bb_bits(r{r}, {a}, {bits}u)");
                    let val = if i.name.contains("_S") {
                        format!("uint(int({raw} << {}u) >> {}u)", 32 - bits, 32 - bits)
                    } else {
                        raw
                    };
                    let v = self.vgpr(vdst);
                    self.line(format!("{v} = {val};"));
                    if let Some(u) = self.uniform.get_mut(vdst as usize) {
                        *u = false;
                    }
                }
                _ => return err(format!("{} is not written yet", i.name)),
            }
        }
        Ok(())
    }

    fn buffer_load_typed(&mut self, i: &Instr) -> Result<(), Error> {
        let n = match i.name { "BUFFER_LOAD_FORMAT_X" => 1, "BUFFER_LOAD_FORMAT_XY" => 2, "BUFFER_LOAD_FORMAT_XYZ" => 3, _ => 4 };
        let srsrc = i.bits(52, 48) * 4;
        let (vaddr, vdata, offset) = (i.bits(39, 32), i.bits(47, 40), i.bits(11, 0));
        let (offen, idxen) = (i.bits(12, 12), i.bits(13, 13));
        if i.bits(54, 54) == 1 {
            return err(format!("{} with TFE is not written yet", i.name));
        }
        let soff = self.u(i.src(63, 56))?;
        let r = self.table_resource(srsrc, false)?;
        let typed = match self.resources[r].clone() {
            Resource::TableBuffer { user, offset, index } | Resource::TableTyped { user, offset, index } => Resource::TableTyped { user, offset, index },
            Resource::TableRwBuffer { user, offset, index } => Resource::TableRwTyped { user, offset, index, stores: 0 },
            t @ Resource::TableRwTyped { .. } => t,
            other => return err(format!("{} from {other:?} is not written yet", i.name)),
        };
        self.resources[r] = typed;
        let index = if idxen == 1 { self.vgpr(vaddr) } else { "0u".into() };
        let voff = if offen == 1 { self.vgpr(vaddr + idxen) } else { "0u".into() };
        let a = format!("a{}", i.at);
        let t = format!("e{}", i.at);
        if self.resources[r].is_dynamic() {
            self.line(format!("uint {a} = {index} * (bb_stride({r}) & 0xFFFFu) + {voff} + {soff} + {offset}u;"));
            self.line(format!("uint4 {t} = ({a} < bb_rsize({r})) ? bb_typed(r{r}, {}, bb_stride({r}) >> 16) : uint4(0u, 0u, 0u, 0u);", at_view(r, a.clone())));
        } else {
            self.line(format!("uint {a} = {};", at_view(r, format!("{index} * (bb_stride({r}) & 0xFFFFu) + {voff} + {soff} + {offset}u"))));
            self.line(format!("uint4 {t} = bb_typed(r{r}, {a}, bb_stride({r}) >> 16);"));
        }
        for k in 0..n {
            let v = self.vgpr(vdata + k);
            self.line(format!("{v} = {t}.{};", ['x', 'y', 'z', 'w'][k as usize]));
        }
        Ok(())
    }

    fn buffer_load(&mut self, i: &Instr) -> Result<(), Error> {
        let mt = i.format == Format::Mtbuf;
        let srsrc = i.bits(52, 48) * 4;
        let vaddr = i.bits(39, 32);
        let vdata = i.bits(47, 40);
        let offset = i.bits(11, 0);
        let (offen, idxen) = (i.bits(12, 12), i.bits(13, 13));
        let soff = self.u(i.src(63, 56))?;
        let r = self.table_resource(srsrc, false)?;
        let vb = matches!(self.resources[r], Resource::VertexBuffer { .. });
        let root_stride = match (&self.resources[r], &self.s[srsrc as usize + 1]) {
            (Resource::RootBuffer { .. } | Resource::RootRwBuffer { .. }, S::UserOr { c, .. }) => Some((c >> 16) & 0x3FFF),
            (Resource::RootBuffer { .. } | Resource::RootRwBuffer { .. }, _) => Some(0),
            _ => None,
        };
        let index = if idxen == 1 { self.vgpr(vaddr) } else { "0u".into() };
        let voff = if offen == 1 { self.vgpr(vaddr + idxen) } else { "0u".into() };
        let stride = match root_stride {
            Some(s) => format!("{s}u"),
            None if vb => format!("bb_stride({r})"),
            None => "0u".into(),
        };
        let a = format!("a{}", i.at);
        self.line(format!("uint {a} = {};", at_view(r, format!("{index} * {stride} + {voff} + {soff} + {offset}u"))));
        let n = match i.name {
            "BUFFER_LOAD_DWORD" | "TBUFFER_LOAD_FORMAT_X" => 1,
            "BUFFER_LOAD_DWORDX2" | "TBUFFER_LOAD_FORMAT_XY" => 2,
            "BUFFER_LOAD_DWORDX3" | "TBUFFER_LOAD_FORMAT_XYZ" => 3,
            _ => 4,
        };
        if !mt {
            for k in 0..n {
                let v = self.vgpr(vdata + k);
                self.line(format!("{v} = r{r}.Load({a} + {}u);", 4 * k));
            }
            return Ok(());
        }
        let fmt = i.bits(25, 19);
        if let Some(dxgi) = mtbuf_as_dxgi(fmt) {
            return self.mtbuf_packed(i, r, &a, vdata, n, dxgi);
        }
        let Some((bits, count, kind)) = buffer_format(fmt) else { return err(format!("buffer format {fmt} is not written yet")) };
        let comps: Vec<String> = (0..count)
            .map(|k| {
                let raw = format!("bb_bits(r{r}, {a} + {}u, {bits}u)", k * bits / 8);
                let max = (1u64 << bits) - 1;
                let half = (1u64 << (bits - 1)) - 1;
                let sext = format!("(int({raw} << {}u) >> {}u)", 32 - bits, 32 - bits);
                match kind {
                    Num::Unorm => format!("asuint(float({raw}) / {max}.0f)"),
                    Num::Snorm => format!("asuint(max(float({sext}) / {half}.0f, -1.0f))"),
                    Num::Uint => raw,
                    Num::Sint => format!("uint({sext})"),
                    Num::Float if bits == 16 => format!("asuint(f16tof32({raw}))"),
                    Num::Float => raw,
                }
            })
            .collect();
        let int = matches!(kind, Num::Uint | Num::Sint);
        for k in 0..n {
            let v = self.vgpr(vdata + k);
            let e = comps.get(k as usize).cloned().unwrap_or_else(|| match (k, int) {
                (3, false) => "asuint(1.0f)".into(),
                (3, true) => "1u".into(),
                _ => "0u".into(),
            });
            self.line(format!("{v} = {e};"));
        }
        Ok(())
    }

    fn image_get_lod(&mut self, i: &Instr) -> Result<(), Error> {
        if self.stage != Stage::Pixel {
            return err("IMAGE_GET_LOD outside a pixel shader is not written yet".into());
        }
        let (srsrc, ssamp) = (i.bits(52, 48) * 4, i.bits(57, 53) * 4);
        let (vaddr, vdata, dmask, dim) = (i.bits(39, 32), i.bits(47, 40), i.bits(11, 8), i.bits(5, 3));
        if i.bits(62, 62) != 0 || i.bits(63, 63) != 0 || i.bits(16, 16) != 0 || i.bits(17, 17) != 0 {
            return err("IMAGE_GET_LOD with A16, D16, TFE or LWE is not written yet".into());
        }
        let n = match dim {
            0 | 4 => 1,
            1 | 5 => 2,
            2 => 3,
            d => return err(format!("IMAGE_GET_LOD of dimension {d} is not written yet")),
        };
        let parts: Vec<String> = (0..n).map(|k| format!("asfloat({})", self.vgpr(addr_reg(i, vaddr, k)))).collect();
        let c = format!("{}({})", ["float", "float2", "float3"][n as usize - 1], parts.join(", "));
        let t = self.table_texture(srsrc, dim, false)?;
        let samp: Vec<S> = (0..4).map(|k| self.s[(ssamp + k) as usize].clone()).collect();
        let sm = self.sampler(&samp)?;
        let coord = c;
        let out = format!("c{}", i.at);
        self.line(format!("float4 {out} = float4(r{t}.CalculateLevelOfDetail(r{sm}, {coord}), r{t}.CalculateLevelOfDetailUnclamped(r{sm}, {coord}), 0.0f, 0.0f);"));
        let mut k = 0;
        for ch in 0..4 {
            if dmask >> ch & 1 == 1 {
                let v = self.vgpr(vdata + k);
                self.line(format!("{v} = asuint({out}.{});", ['x', 'y', 'z', 'w'][ch]));
                k += 1;
            }
        }
        Ok(())
    }

    fn image_sample(&mut self, i: &Instr) -> Result<(), Error> {
        let (gather, suffix) = match i.name.strip_prefix("IMAGE_GATHER4") {
            Some(r) => (true, r),
            None => (false, i.name.strip_prefix("IMAGE_SAMPLE").unwrap_or("?")),
        };
        let (suffix, g16) = suffix.strip_suffix("_G16").map(|s| (s, true)).unwrap_or((suffix, false));
        if !matches!((gather, suffix), (false, "" | "_LZ" | "_L" | "_B" | "_C" | "_C_LZ" | "_D" | "_D_CL") | (true, "_L" | "_L_O" | "_LZ" | "_LZ_O")) {
            return err(format!("{} is not written yet", i.name));
        }
        if gather && matches!(suffix, "_L" | "_L_O") {
            return self.image_gather_explicit_lod(i, g16, suffix.ends_with("_O"));
        }
        let offs = suffix.ends_with("_O");
        if offs && (i.bits(62, 62) == 1 || i.bits(5, 3) != 1) {
            return err(format!("{} with A16 or of dimension {} is not written yet", i.name, i.bits(5, 3)));
        }
        let cmp = suffix.starts_with("_C");
        let grad = matches!(suffix, "_D" | "_D_CL");
        let srsrc = i.bits(52, 48) * 4;
        let ssamp = i.bits(57, 53) * 4;
        let vaddr = i.bits(39, 32);
        let vdata = i.bits(47, 40);
        let dmask = i.bits(11, 8);
        let dim = i.bits(5, 3);
        let a16 = i.bits(62, 62) == 1;
        let d16 = i.bits(63, 63) == 1 && i.bits(16, 16) == 0 && i.bits(17, 17) == 0 && !gather && d16_sample_enabled();
        if (i.bits(63, 63) != 0 && !d16) || i.bits(16, 16) != 0 || i.bits(17, 17) != 0 {
            return err(format!("{} with D16, TFE or LWE is not written yet", i.name));
        }
        if a16 && (cmp || grad) {
            return err(format!("{} with A16 is not written yet", i.name));
        }
        let body = match dim {
            0 => 1,
            1 | 4 => 2,
            2 | 5 => 3,
            3 => {
                self.h45_cube_check(i, suffix, gather, a16)?;
                3
            }
            d => return err(format!("{} of dimension {d} is not written yet", i.name)),
        };
        if dim == 3 && (grad || gather) {
            return err(format!("{} of dimension {dim} is not written yet", i.name));
        }
        let gdims: u32 = if matches!(dim, 4 | 5) { body - 1 } else { body };
        if gather && !matches!(dim, 1 | 5) {
            return err(format!("{} of dimension {dim} is not written yet", i.name));
        }
        let off_n = offs as u32;
        let bias_n = off_n + if suffix == "_B" { 1 } else { 0 };
        let cmp_at = bias_n;
        let grad_at = bias_n + cmp as u32;
        let grad_words = if g16 { 2 * gdims.div_ceil(2) } else { 2 * gdims };
        let before = grad_at + if grad { grad_words } else { 0 };
        let before = if a16 && suffix == "_B" { 2 } else { before };
        let comp = |t: &mut Tx, k: u32| -> String {
            if a16 {
                let v = t.vgpr(addr_reg(i, vaddr, k / 2));
                if k % 2 == 0 { format!("f16tof32({v} & 0xFFFFu)") } else { format!("f16tof32({v} >> 16)") }
            } else {
                let v = t.vgpr(addr_reg(i, vaddr, k));
                format!("asfloat({v})")
            }
        };
        let vecn = |n: u32, parts: Vec<String>| format!("{}({})", ["float", "float2", "float3"][n as usize - 1], parts.join(", "));
        let coords: Vec<String> = (before..before + body).map(|k| comp(self, k)).collect();
        let c = if dim == 3 { self.h45_cube(i, &coords) } else { vecn(body, coords) };
        let t = self.table_texture(srsrc, dim, d16)?;
        let samp: Vec<S> = (0..4).map(|k| self.s[(ssamp + k) as usize].clone()).collect();
        let sm = self.sampler_kind(&samp, cmp)?;
        let call = match (gather, suffix) {
            (false, "") if self.stage == Stage::Vertex => format!("r{t}.SampleLevel(r{sm}, {c}, 0.0f)"),
            (false, "") => format!("r{t}.Sample(r{sm}, {c})"),
            (false, "_LZ") => format!("r{t}.SampleLevel(r{sm}, {c}, 0.0f)"),
            (false, "_L") => {
                let lod = comp(self, before + body);
                format!("r{t}.SampleLevel(r{sm}, {c}, {lod})")
            }
            (false, "_C") | (false, "_C_LZ") => {
                let z = comp(self, cmp_at);
                let f = if suffix == "_C" && self.stage == Stage::Pixel { "SampleCmp" } else { "SampleCmpLevelZero" };
                format!("(r{t}.{f}(r{sm}, {c}, {z})).xxxx")
            }
            (false, "_D" | "_D_CL") => {
                let derivative = |t: &mut Tx, direction: u32, k: u32| {
                    let slot = grad_at + if g16 { direction * gdims.div_ceil(2) + k / 2 } else { direction * gdims + k };
                    let v = t.vgpr(addr_reg(i, vaddr, slot));
                    if g16 {
                        if k % 2 == 0 { format!("f16tof32({v} & 0xFFFFu)") } else { format!("f16tof32({v} >> 16)") }
                    } else {
                        format!("asfloat({v})")
                    }
                };
                let dx: Vec<String> = (0..gdims).map(|k| derivative(self, 0, k)).collect();
                let dy: Vec<String> = (0..gdims).map(|k| derivative(self, 1, k)).collect();
                let clamp = if suffix == "_D_CL" {
                    let lod = comp(self, before + body);
                    let offset = ["0", "int2(0, 0)", "int3(0, 0, 0)"][gdims as usize - 1];
                    format!(", {offset}, {lod}")
                } else {
                    String::new()
                };
                format!("r{t}.SampleGrad(r{sm}, {c}, {}, {}{clamp})", vecn(gdims, dx), vecn(gdims, dy))
            }
            (false, _) => {
                let bias = comp(self, 0);
                if self.stage == Stage::Vertex { format!("r{t}.SampleLevel(r{sm}, {c}, {bias})") } else { format!("r{t}.SampleBias(r{sm}, {c}, {bias})") }
            }
            (true, _) => {
                if dmask.count_ones() != 1 {
                    return err(format!("{} with DMASK {dmask:#x} (one component expected)", i.name));
                }
                let ch = ["Red", "Green", "Blue", "Alpha"][dmask.trailing_zeros() as usize];
                if offs {
                    let o = self.vgpr(addr_reg(i, vaddr, 0));
                    format!("r{t}.Gather{ch}(r{sm}, {c}, int2(int({o} << 26u) >> 26u, int({o} << 18u) >> 26u))")
                } else {
                    format!("r{t}.Gather{ch}(r{sm}, {c})")
                }
            }
        };
        let out = format!("c{}", i.at);
        self.line(format!("float4 {out} = {call};"));
        if gather {
            for k in 0..4 {
                let v = self.vgpr(vdata + k);
                self.line(format!("{v} = asuint({out}.{});", ['x', 'y', 'z', 'w'][k as usize]));
            }
        } else if d16 {
            self.d16_sample_pack(&out, vdata, dmask);
        } else {
            let mut k = 0;
            for ch in 0..4 {
                if dmask >> ch & 1 == 1 {
                    let v = self.vgpr(vdata + k);
                    self.line(format!("{v} = asuint({out}.{});", ['x', 'y', 'z', 'w'][ch]));
                    k += 1;
                }
            }
        }
        Ok(())
    }

    fn image_gather_explicit_lod(&mut self, i: &Instr, g16: bool, offs: bool) -> Result<(), Error> {
        if self.stage != Stage::Compute || i.bits(5, 3) != 1 || g16 || i.bits(12, 12) != 0 || i.bits(17, 16) != 0 || i.bits(63, 62) != 0 {
            return err(format!("{} only supports normalized 2D compute gathers without A16, D16, TFE or LWE", i.name));
        }
        let dmask = i.bits(11, 8);
        if dmask.count_ones() != 1 {
            return err(format!("{} with DMASK {dmask:#x} (one component expected)", i.name));
        }
        let ssamp = (i.bits(57, 53) * 4) as usize;
        let [S::Const(0x1b6), S::Const(bounds), S::Const(0x1850_0000), S::Const(0)] = self.s[ssamp..ssamp + 4] else {
            return err(format!("{} requires a static unbiased normalized transparent-border sampler with linear mip filtering", i.name));
        };
        let (min_lod, max_lod) = (bounds & 0xfff, (bounds >> 12) & 0xfff);
        if bounds >> 24 != 0 || min_lod > max_lod {
            return err(format!("{} has unverified sampler LOD bounds or performance flags", i.name));
        }
        let srsrc = (i.bits(52, 48) * 4) as usize;
        let S::Desc { table, offset, i: part, index } = self.s[srsrc].clone() else {
            return err(format!("{} requires a tracked texture table descriptor", i.name));
        };
        let S::Table(user) = *table else {
            return err(format!("{} requires a tracked texture table descriptor", i.name));
        };
        if is_run(&index) {
            return err(format!("{} requires a CPU-resolvable texture table index", i.name));
        }
        let t = self.res(Resource::TableTextureGather { user, offset: offset + 4 * part as u32, index });
        let at = i.at;
        let vaddr = i.bits(39, 32);
        let x = self.vgpr(addr_reg(i, vaddr, offs as u32));
        let y = self.vgpr(addr_reg(i, vaddr, offs as u32 + 1));
        let lod = self.vgpr(addr_reg(i, vaddr, offs as u32 + 2));
        let offset = if offs {
            let w = self.vgpr(addr_reg(i, vaddr, 0));
            format!("int2(int({w} << 26u) >> 26u, int({w} << 18u) >> 26u)")
        } else {
            "int2(0, 0)".into()
        };
        let prefix = format!("g{at}");
        let min = format!("bb_strides[{}][{}] & 4095u", t / 4, t % 4);
        self.line(format!("float4 {prefix}out = 0.0f;"));
        self.line(format!("uint2 {prefix}size; uint {prefix}mips; r{t}.GetDimensions(0u, {prefix}size.x, {prefix}size.y, {prefix}mips);"));
        self.line(format!("float2 {prefix}uv = float2(asfloat({x}), asfloat({y}));"));
        self.line(format!("if ({prefix}mips != 0u && all(isfinite({prefix}uv))) {{"));
        self.line(format!("precise float {prefix}q8 = max(clamp(asfloat({lod}), {min_lod}.0f / 256.0f, {max_lod}.0f / 256.0f) * 256.0f, float({min}));"));
        self.line(format!("uint {prefix}whole = uint({prefix}q8);"));
        self.line(format!("uint {prefix}level = min(({prefix}whole + ({prefix}q8 - float({prefix}whole) >= 0.5f ? 1u : 0u) + 128u) >> 8u, {prefix}mips - 1u);"));
        self.line(format!("r{t}.GetDimensions({prefix}level, {prefix}size.x, {prefix}size.y, {prefix}mips);"));
        self.line(format!("precise float2 {prefix}coord = {prefix}uv * float2({prefix}size) - 0.5f;"));
        self.line(format!("int2 {prefix}base = (int2(round(clamp({prefix}coord, -34.0f, float2({prefix}size) + 34.0f) * 256.0f)) >> 8) + {offset};"));
        let ch = ['x', 'y', 'z', 'w'][dmask.trailing_zeros() as usize];
        for (k, (dx, dy)) in [(0, 1), (1, 1), (1, 0), (0, 0)].into_iter().enumerate() {
            let c = ['x', 'y', 'z', 'w'][k];
            self.line(format!("int2 {prefix}tap{c} = {prefix}base + int2({dx}, {dy});"));
            self.line(format!("if (all(uint2({prefix}tap{c}) < {prefix}size)) {prefix}out.{c} = r{t}.Load(int3({prefix}tap{c}, int({prefix}level))).{ch};"));
        }
        self.line("}".into());
        let vdata = i.bits(47, 40);
        for (k, c) in ['x', 'y', 'z', 'w'].into_iter().enumerate() {
            let v = self.vgpr(vdata + k as u32);
            self.line(format!("{v} = asuint({prefix}out.{c});"));
        }
        Ok(())
    }

    fn table_texture(&mut self, base: u32, dim: u32, d16: bool) -> Result<usize, Error> {
        match self.s[base as usize].clone() {
            S::Desc { table, offset, i, index } => match *table {
                S::Table(u) => Ok(self.res(Resource::TableTexture { user: u, offset: offset + 4 * i as u32, index, dim, d16 })),
                t => err(format!("a texture descriptor from {t:?} is not written yet")),
            },
            other => err(format!("s{base} holds {other:?} where a texture descriptor is used")),
        }
    }

    fn export(&mut self, i: &Instr) -> Result<(), Error> {
        if self.stage == Stage::Mesh {
            return self.mesh_export(i);
        }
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
        if self.masked {
            match self.stage {
                Stage::Pixel => {
                    if i.bits(12, 12) == 1 {
                        self.line("if (!bb_ex) discard;".into());
                    }
                }
                s => return err(format!("{s:?} export while EXEC is masked is not written yet")),
            }
        }
        match (self.stage, target) {
            (Stage::Vertex, 12) => self.position = Some(comps),
            (Stage::Vertex, 32..=63) => {
                self.params.insert(target - 32, comps);
            }
            (Stage::Pixel, 0..=7) => {
                self.targets.insert(target, comps);
            }
            (Stage::Vertex, 13..=15) | (Stage::Pixel, 8) if compr => return err(format!("{:?} export to target {target} compressed (16-bit) is not written yet", self.stage)),
            (Stage::Vertex, 13..=15) => {
                self.pos_extra.insert(target, (en, comps));
            }
            (Stage::Pixel, 8) => {
                if self.mrtz.is_some() {
                    return err("a second MRTZ export is not written yet".into());
                }
                self.mrtz = Some((en, comps));
            }
            (_, 9) => {}
            (s, t) => return err(format!("{s:?} export to target {t} is not written yet")),
        }
        Ok(())
    }
}

const C_OPS: &[&str] = &[
    "V_MAD_F32", "V_MAC_F32", "V_MADAK_F32", "V_PACK_B32_F16", "S_BARRIER", "V_BFM_B32", "V_FFBL_B32", "V_FFBH_U32", "V_FFBH_I32", "V_CUBEID_F32", "V_CUBESC_F32", "V_CUBETC_F32", "V_CUBEMA_F32", "V_LDEXP_F32",
    "V_ADD_F16", "V_SUB_F16", "V_SUBREV_F16", "V_MUL_F16", "V_MAX_F16", "V_MIN_F16", "V_RCP_F16", "V_PK_MUL_F16", "V_PK_ADD_F16", "V_PK_MAX_F16", "V_PK_MIN_F16",
    "S_SETREG_IMM32_B32", "S_LSHL_B64", "S_LSHR_B64", "S_ASHR_I64", "S_BCNT1_I32_B64", "S_FF1_I32_B64", "S_FLBIT_I32_B64",
    "V_BCNT_U32_B32", "S_BITSET0_B32", "IMAGE_LOAD_MIP", "V_XAD_U32", "V_ALIGNBIT_B32", "V_ALIGNBYTE_B32", "V_PERM_B32", "S_CMOVK_I32", "S_ABSDIFF_I32",
];

impl Tx {
    fn h16(&mut self, o: Operand) -> Result<String, Error> {
        Ok(match o {
            Operand::Float(f) if f == 0.159_154_94 => "f16tof32(0x3118u)".into(),
            Operand::Float(f) => format!("{f:?}f"),
            o => format!("f16tof32({} & 0xFFFFu)", self.u(o)?),
        })
    }

    fn step_c(&mut self, i: &Instr) -> Result<(), Error> {
        match i.name {
            "V_BFM_B32" | "V_FFBL_B32" | "V_FFBH_U32" | "V_FFBH_I32" => {
                let (a, b, _, d) = self.vop_srcs(i);
                let x = self.u(a)?;
                let e = match i.name {
                    "V_BFM_B32" => {
                        let y = self.u(b)?;
                        format!("((1u << ({x} & 31u)) - 1u) << ({y} & 31u)")
                    }
                    "V_FFBL_B32" => format!("firstbitlow({x})"),
                    "V_FFBH_I32" => {
                        let t = format!("f{}", i.at);
                        self.line(format!("uint {t} = int({x}) < 0 ? ~({x}) : ({x});"));
                        format!("({t} == 0u ? 0xFFFFFFFFu : 31u - firstbithigh({t}))")
                    }
                    _ => format!("({x} == 0u ? 0xFFFFFFFFu : 31u - firstbithigh({x}))"),
                };
                let v = self.vgpr(d);
                self.line(format!("{v} = {e};"));
            }
            "V_CUBEID_F32" | "V_CUBESC_F32" | "V_CUBETC_F32" | "V_CUBEMA_F32" => {
                let (a, b, c, d) = self.vop_srcs(i);
                let (x, y, z) = (self.fmod(i, 0, a)?, self.fmod(i, 1, b)?, self.fmod(i, 2, c)?);
                let t = format!("q{}", i.at);
                self.line(format!("float3 {t} = float3({x}, {y}, {z});"));
                let zm = format!("(abs({t}.z) >= abs({t}.x) && abs({t}.z) >= abs({t}.y))");
                let ym = format!("(abs({t}.y) >= abs({t}.x))");
                let e = match i.name {
                    "V_CUBEID_F32" => format!("({zm} ? ({t}.z < 0.0f ? 5.0f : 4.0f) : ({ym} ? ({t}.y < 0.0f ? 3.0f : 2.0f) : ({t}.x < 0.0f ? 1.0f : 0.0f)))"),
                    "V_CUBESC_F32" => format!("({zm} ? ({t}.z < 0.0f ? -{t}.x : {t}.x) : ({ym} ? {t}.x : ({t}.x < 0.0f ? {t}.z : -{t}.z)))"),
                    "V_CUBETC_F32" => format!("({zm} ? -{t}.y : ({ym} ? ({t}.y < 0.0f ? -{t}.z : {t}.z) : -{t}.y))"),
                    _ => format!("2.0f * ({zm} ? {t}.z : ({ym} ? {t}.y : {t}.x))"),
                };
                let o = self.fout(i, e);
                let v = self.vgpr(d);
                self.line(format!("{v} = {o};"));
            }
            "V_LDEXP_F32" => {
                let (a, b, _, d) = self.vop_srcs(i);
                let x = self.fmod(i, 0, a)?;
                let y = self.u(b)?;
                let t = format!("e{}", i.at);
                self.line(format!("int {t} = clamp(int({y}), -300, 300);"));
                let o = self.fout(i, format!("{x} * exp2(float({t} / 3)) * exp2(float({t} / 3)) * exp2(float({t} - 2 * ({t} / 3)))"));
                let v = self.vgpr(d);
                self.line(format!("{v} = {o};"));
            }
            "V_ADD_F16" | "V_SUB_F16" | "V_SUBREV_F16" | "V_MUL_F16" | "V_MAX_F16" | "V_MIN_F16" | "V_RCP_F16" => {
                if matches!(i.format, Format::Vop3a) && i.bits(14, 11) != 0 {
                    return err(format!("{} with OP_SEL is not written yet", i.name));
                }
                let (a, b, _, d) = self.vop_srcs(i);
                let mut x = self.h16(a)?;
                let mut y = if i.name == "V_RCP_F16" { String::new() } else { self.h16(b)? };
                if matches!(i.format, Format::Vop3a) {
                    for (k, e) in [&mut x, &mut y].into_iter().enumerate() {
                        if i.bits(8 + k as u32, 8 + k as u32) == 1 {
                            *e = format!("abs({e})");
                        }
                        if i.bits(61 + k as u32, 61 + k as u32) == 1 {
                            *e = format!("(-{e})");
                        }
                    }
                }
                let e = match i.name {
                    "V_ADD_F16" => format!("{x} + {y}"),
                    "V_SUB_F16" => format!("{x} - {y}"),
                    "V_SUBREV_F16" => format!("{y} - {x}"),
                    "V_MUL_F16" => format!("{x} * {y}"),
                    "V_MAX_F16" => format!("max({x}, {y})"),
                    "V_MIN_F16" => format!("min({x}, {y})"),
                    _ => format!("1.0f / {x}"),
                };
                let o = self.fout(i, e);
                let h = self.to_f16(&format!("asfloat({o})"))?;
                let v = self.vgpr(d);
                self.line(format!("{v} = ({v} & 0xFFFF0000u) | {h};"));
            }
            "V_PK_MUL_F16" | "V_PK_ADD_F16" | "V_PK_MAX_F16" | "V_PK_MIN_F16" => {
                let (a, b) = (i.src(40, 32), i.src(49, 41));
                for o in [a, b] {
                    if !matches!(o, Operand::Vgpr(_) | Operand::Sgpr(_) | Operand::Int(0) | Operand::Float(_) | Operand::Literal(_)) {
                        return err(format!("{} with operand {o:?} is not written yet", i.name));
                    }
                }
                let d = i.bits(7, 0);
                let (opsel, hi) = (i.bits(13, 11), [i.bits(59, 59), i.bits(60, 60)]);
                let (neg_lo, neg_hi) = (i.bits(63, 61), i.bits(10, 8));
                let mut halves = Vec::new();
                for which in 0..2u32 {
                    let mut s = Vec::new();
                    for (k, o) in [a, b].into_iter().enumerate() {
                        let u = match o {
                            Operand::Float(f) => format!("{}u", f16_inline(f)),
                            o => self.u(o)?,
                        };
                        let high = if which == 0 { opsel >> k & 1 == 1 } else { hi[k] == 1 };
                        let mut e = if high { format!("f16tof32({u} >> 16)") } else { format!("f16tof32({u} & 0xFFFFu)") };
                        if (if which == 0 { neg_lo } else { neg_hi }) >> k & 1 == 1 {
                            e = format!("(-{e})");
                        }
                        s.push(e);
                    }
                    let mut r = match i.name {
                        "V_PK_MUL_F16" => format!("{} * {}", s[0], s[1]),
                        "V_PK_ADD_F16" => format!("{} + {}", s[0], s[1]),
                        "V_PK_MAX_F16" => format!("max({}, {})", s[0], s[1]),
                        _ => format!("min({}, {})", s[0], s[1]),
                    };
                    if i.bits(15, 15) == 1 {
                        r = format!("saturate({r})");
                    }
                    halves.push(self.to_f16(&format!("({r})"))?);
                }
                let v = self.vgpr(d);
                self.line(format!("{v} = {} | ({} << 16);", halves[0], halves[1]));
            }
            n if n.starts_with("BUFFER_ATOMIC_") => self.buffer_atomic(i)?,
            n if n.starts_with("IMAGE_ATOMIC_") => self.image_atomic(i)?,
            "IMAGE_LOAD_MIP" => self.image_load_store(i)?,
            "V_PERM_B32" => {
                if i.format != Format::Vop3a || i.bits(15, 8) != 0 || i.bits(63, 59) != 0 {
                    return err("V_PERM_B32 with nonzero modifiers is not written yet".into());
                }
                let (a, b, c, d) = self.vop_srcs(i);
                let (x, y, z) = (self.u(a)?, self.u(b)?, self.u(c)?);
                let v = self.vgpr(d);
                let at = i.at;
                self.line(format!("uint bp{at} = 0u;"));
                self.line(format!("[unroll] for (uint bi{at} = 0u; bi{at} < 32u; bi{at} += 8u) {{"));
                self.line(format!("uint bs{at} = ({z} >> bi{at}) & 255u;"));
                self.line(format!("uint bb{at} = bs{at} < 8u ? ((bs{at} < 4u ? {y} : {x}) >> ((bs{at} & 3u) * 8u)) & 255u : (bs{at} < 12u ? (((bs{at} < 10u ? {y} : {x}) >> (15u + (bs{at} & 1u) * 16u)) & 1u) * 255u : (bs{at} == 12u ? 0u : 255u));"));
                self.line(format!("bp{at} |= bb{at} << bi{at};"));
                self.line("}".into());
                self.line(format!("{v} = bp{at};"));
            }
            "V_XAD_U32" | "V_ALIGNBIT_B32" | "V_ALIGNBYTE_B32" => {
                let (a, b, c, d) = self.vop_srcs(i);
                if i.bits(14, 11) != 0 {
                    return err(format!("{} with OP_SEL is not written yet", i.name));
                }
                if i.name == "V_ALIGNBYTE_B32" && (i.bits(10, 8) != 0 || i.bits(15, 15) != 0 || i.bits(63, 59) != 0) {
                    return err(format!("{} with ABS/NEG/OMOD/clamp is not written yet", i.name));
                }
                let (x, y, z) = (self.u(a)?, self.u(b)?, self.u(c)?);
                let e = match i.name {
                    "V_XAD_U32" => format!("({x} ^ {y}) + {z}"),
                    "V_ALIGNBYTE_B32" => format!("uint(((uint64_t({x}) << 32) | uint64_t({y})) >> (({z} & 3u) * 8u))"),
                    _ => format!("uint(((uint64_t({x}) << 32) | uint64_t({y})) >> ({z} & 31u))"),
                };
                let v = self.vgpr(d);
                self.line(format!("{v} = {e};"));
            }
            "S_CMOVK_I32" | "S_ABSDIFF_I32" => {
                let d = i.bits(22, 16);
                if d >= 106 {
                    return err(format!("{} into special register {d} is not written yet", i.name));
                }
                if i.name == "S_CMOVK_I32" {
                    self.check_scc()?;
                    let k = i.bits(15, 0) as u16 as i16 as i32 as u32;
                    let x = self.u(Operand::Sgpr(d as u8))?;
                    self.line(format!("s{d} = scc != 0u ? {k}u : {x};"));
                } else {
                    let (x, y) = (self.u(i.src(7, 0))?, self.u(i.src(15, 8))?);
                    self.line(format!("s{d} = uint(abs(int({x}) - int({y})));"));
                    self.line(format!("scc = s{d} != 0u ? 1u : 0u;"));
                }
                self.declare_s(d);
            }
            "V_BCNT_U32_B32" => {
                let (a, b, _, d) = self.vop_srcs(i);
                let (x, y) = (self.u(a)?, self.u(b)?);
                let v = self.vgpr(d);
                self.line(format!("{v} = countbits({x}) + {y};"));
            }
            "S_BITSET0_B32" => {
                let d = i.bits(22, 16);
                if d >= 106 {
                    return err(format!("S_BITSET0_B32 into special register {d} is not written yet"));
                }
                if let (S::Const(b), S::Const(x)) = (self.sval(i.src(7, 0)), self.s[d as usize].clone()) {
                    self.sset(d, S::Const(x & !(1 << (b & 31))));
                } else {
                    let b = self.u(i.src(7, 0))?;
                    let x = self.u(Operand::Sgpr(d as u8))?;
                    self.line(format!("s{d} = {x} & ~(1u << ({b} & 31u));"));
                    self.declare_s(d);
                }
            }
            n if n.starts_with("V_CMP") => {
                let cmpx = n.starts_with("V_CMPX_");
                let wide = n.ends_with("64");
                let (a, b, d) = match i.format {
                    Format::Vopc => (i.src(8, 0), Operand::Vgpr(i.bits(16, 9) as u8), 106),
                    _ => (i.src(40, 32), i.src(49, 41), i.bits(7, 0)),
                };
                if !wide && i.format == Format::Vop3a && i.bits(14, 11) != 0 {
                    return err(format!("{n} with OP_SEL is not written yet"));
                }
                let test = &n[if cmpx { 7 } else { 6 }..n.len() - 4];
                let e = if n.ends_with("_F16") {
                    let (mut x, mut y) = (self.h16(a)?, self.h16(b)?);
                    if i.format == Format::Vop3a {
                        for (k, e) in [&mut x, &mut y].into_iter().enumerate() {
                            if i.bits(8 + k as u32, 8 + k as u32) == 1 {
                                *e = format!("abs({e})");
                            }
                            if i.bits(61 + k as u32, 61 + k as u32) == 1 {
                                *e = format!("(-{e})");
                            }
                        }
                    }
                    match test {
                        "F" => "false".to_string(),
                        "LT" => format!("{x} < {y}"),
                        "EQ" => format!("{x} == {y}"),
                        "LE" => format!("{x} <= {y}"),
                        "GT" => format!("{x} > {y}"),
                        "LG" => format!("({x} < {y} || {x} > {y})"),
                        "GE" => format!("{x} >= {y}"),
                        "O" => format!("({x} == {x} && {y} == {y})"),
                        "U" => format!("({x} != {x} || {y} != {y})"),
                        "NGE" => format!("!({x} >= {y})"),
                        "NLG" => format!("!({x} < {y} || {x} > {y})"),
                        "NGT" => format!("!({x} > {y})"),
                        "NLE" => format!("!({x} <= {y})"),
                        "NEQ" => format!("!({x} == {y})"),
                        "NLT" => format!("!({x} < {y})"),
                        "TRU" => "true".to_string(),
                        t => return err(format!("f16 compare {t} is not written yet")),
                    }
                } else {
                    let op = match test { "LT" => "<", "EQ" => "==", "LE" => "<=", "GT" => ">", "NE" | "LG" => "!=", "GE" => ">=", t => return err(format!("integer compare {t} is not written yet")) };
                    let signed = n.ends_with("_I64") || n.ends_with("_I16");
                    if wide {
                        let ((xl, xh), (yl, yh)) = (self.pair_signed(a, signed)?, self.pair_signed(b, signed)?);
                        let t = if signed { "int64_t" } else { "uint64_t" };
                        format!("{t}(uint64_t({xh}) << 32 | uint64_t({xl})) {op} {t}(uint64_t({yh}) << 32 | uint64_t({yl}))")
                    } else {
                        let (x, y) = (self.u(a)?, self.u(b)?);
                        let h = |e: String| if signed { format!("(int({e} << 16u) >> 16)") } else { format!("({e} & 0xFFFFu)") };
                        format!("{} {op} {}", h(x), h(y))
                    }
                };
                let regs = if wide { 2 } else { 1 };
                let uni = |tx: &Tx, o: Operand| match o {
                    Operand::Vgpr(v) => (0..regs).all(|k| tx.uniform.get(v as usize + k).copied().unwrap_or(false)),
                    _ => true,
                };
                let u = uni(self, a) && uni(self, b);
                let (e, uniform) = if self.masked { (format!("bb_ex && ({e})"), u && self.ex_uniform) } else { (e, u) };
                let h65 = self.h65_cmp_facts()?;
                if cmpx {
                    match h65 {
                        Some(f) => self.set_exec_f(format!("({e})"), uniform, false, f)?,
                        None => self.set_exec(format!("({e})"), uniform, false),
                    }
                } else {
                    if d >= 106 && d != 106 {
                        return err(format!("{n} into special register {d} is not written yet"));
                    }
                    let id = self.new_mask(uniform);
                    if let Some(f) = h65 {
                        self.mfacts[id as usize] = f;
                    }
                    self.line(format!("lm{id} = {e};"));
                    self.set_mask(d, id);
                }
            }
            "S_SETREG_IMM32_B32" => {
                let id = i.bits(5, 0);
                if !matches!(id, 20 | 21) {
                    return err(format!("S_SETREG_IMM32_B32 to hardware register {id} is not written yet"));
                }
            }
            "S_LSHL_B64" | "S_LSHR_B64" | "S_ASHR_I64" | "S_BCNT1_I32_B64" | "S_FF1_I32_B64" | "S_FLBIT_I32_B64" => {
                let src = i.src(7, 0);
                if self.is_mask(src) {
                    if matches!(i.name, "S_BCNT1_I32_B64" | "S_FF1_I32_B64" | "S_FLBIT_I32_B64") {
                        return self.mask_count(i);
                    }
                    if let Some(r) = self.h47_flbit(i) {
                        return r;
                    }
                    return err(format!("{} on a lane mask is not written yet", i.name));
                }
                let d = i.bits(22, 16);
                if d >= 106 {
                    return err(format!("{} into special register {d} is not written yet", i.name));
                }
                let (lo, hi) = self.pair_signed(src, i.name == "S_ASHR_I64")?;
                let t = format!("t{}", i.at);
                self.line(format!("uint64_t {t} = uint64_t({hi}) << 32 | uint64_t({lo});"));
                if i.name.starts_with("S_LSHL") || i.name.starts_with("S_LSHR") || i.name.starts_with("S_ASHR") {
                    let sh = self.u(i.src(15, 8))?;
                    let e = match i.name {
                        "S_LSHL_B64" => format!("{t} << ({sh} & 63u)"),
                        "S_LSHR_B64" => format!("{t} >> ({sh} & 63u)"),
                        _ => format!("uint64_t(int64_t({t}) >> ({sh} & 63u))"),
                    };
                    self.line(format!("{t} = {e};"));
                    self.line(format!("s{d} = uint({t});"));
                    self.line(format!("s{} = uint({t} >> 32);", d + 1));
                    self.line(format!("scc = {t} != 0 ? 1u : 0u;"));
                    self.declare_s(d);
                    self.declare_s(d + 1);
                } else {
                    let e = match i.name {
                        "S_BCNT1_I32_B64" => format!("countbits(uint({t})) + countbits(uint({t} >> 32))"),
                        "S_FF1_I32_B64" => format!("(uint({t}) != 0u ? firstbitlow(uint({t})) : (uint({t} >> 32) != 0u ? 32u + firstbitlow(uint({t} >> 32)) : 0xFFFFFFFFu))"),
                        _ => format!("(uint({t} >> 32) != 0u ? 31u - firstbithigh(uint({t} >> 32)) : (uint({t}) != 0u ? 63u - firstbithigh(uint({t})) : 0xFFFFFFFFu))"),
                    };
                    self.line(format!("s{d} = {e};"));
                    if i.name == "S_BCNT1_I32_B64" {
                        self.line(format!("scc = s{d} != 0u ? 1u : 0u;"));
                    }
                    self.declare_s(d);
                }
            }
            "V_MAD_F32" | "V_MAC_F32" | "V_MADAK_F32" => {
                let (a, b, c, d) = self.vop_srcs(i);
                let (x, y) = (self.fmod(i, 0, a)?, self.fmod(i, 1, b)?);
                let z = if i.name == "V_MAC_F32" {
                    if i.format != Format::Vop2 && i.bits(10, 10) | i.bits(63, 63) != 0 {
                        return err("V_MAC_F32 with a modifier on its accumulator is not written yet".into());
                    }
                    format!("asfloat({})", self.vgpr(d))
                } else if i.name == "V_MADAK_F32" {
                    format!("asfloat({}u)", i.literal().unwrap_or(0))
                } else {
                    self.fmod(i, 2, c)?
                };
                let t = format!("t{}", i.at);
                self.line(format!("precise float {t}m = {x} * {y};"));
                self.line(format!("precise float {t} = {t}m + {z};"));
                let o = self.fout(i, t);
                let v = self.vgpr(d);
                self.line(format!("{v} = {o};"));
            }
            "V_PACK_B32_F16" => {
                if i.bits(15, 15) != 0 || i.bits(60, 59) != 0 || i.bits(14, 13) != 0 {
                    return err("V_PACK_B32_F16 with clamp, an output modifier or OP_SEL[2:3] is not written yet".into());
                }
                let (a, b, _, d) = self.vop_srcs(i);
                let half = |tx: &mut Tx, o: Operand, k: u32| -> Result<String, Error> {
                    let u = tx.u(o)?;
                    let mut h = if i.bits(11 + k, 11 + k) == 1 { format!("({u} >> 16)") } else { format!("({u} & 0xFFFFu)") };
                    if i.bits(8 + k, 8 + k) == 1 {
                        h = format!("({h} & 0x7FFFu)");
                    }
                    if i.bits(61 + k, 61 + k) == 1 {
                        h = format!("({h} ^ 0x8000u)");
                    }
                    Ok(h)
                };
                let (lo, hi) = (half(self, a, 0)?, half(self, b, 1)?);
                let v = self.vgpr(d);
                self.line(format!("{v} = {lo} | ({hi} << 16);"));
            }
            "S_BARRIER" => {
                if self.stage != Stage::Compute {
                    return err(format!("S_BARRIER in a {:?} shader is not written yet", self.stage));
                }
                self.line("GroupMemoryBarrierWithGroupSync();".into());
            }
            n if n.starts_with("BUFFER_STORE_FORMAT_") => self.buffer_store_typed(i)?,
            _ => self.ds(i)?,
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn mubuf_rw_address(&mut self, i: &Instr, r: usize, srsrc: u32, vaddr: u32, offen: u32, idxen: u32, soff: String, offset: u32) -> String {
        let index = if idxen == 1 { self.vgpr(vaddr) } else { "0u".into() };
        let voff = if offen == 1 { self.vgpr(vaddr + idxen) } else { "0u".into() };
        let stride = match (&self.resources[r], &self.s[srsrc as usize + 1]) {
            (Resource::RootRwBuffer { .. }, S::UserOr { c, .. }) => format!("{}u", (c >> 16) & 0x3FFF),
            (Resource::RootRwBuffer { .. }, _) => "0u".into(),
            _ => format!("(bb_stride({r}) & 0xFFFFu)"),
        };
        let a = format!("a{}", i.at);
        self.line(format!("uint {a} = {};", at_view(r, format!("{index} * {stride} + {voff} + {soff} + {offset}u"))));
        a
    }

    fn buffer_atomic(&mut self, i: &Instr) -> Result<(), Error> {
        let f = match i.name {
            "BUFFER_ATOMIC_ADD" | "BUFFER_ATOMIC_SUB" => "InterlockedAdd",
            "BUFFER_ATOMIC_SMIN" | "BUFFER_ATOMIC_UMIN" => "InterlockedMin",
            "BUFFER_ATOMIC_SMAX" | "BUFFER_ATOMIC_UMAX" => "InterlockedMax",
            "BUFFER_ATOMIC_AND" => "InterlockedAnd",
            "BUFFER_ATOMIC_OR" => "InterlockedOr",
            "BUFFER_ATOMIC_XOR" => "InterlockedXor",
            "BUFFER_ATOMIC_SWAP" => "InterlockedExchange",
            "BUFFER_ATOMIC_CMPSWAP" => "InterlockedCompareExchange",
            n => return err(format!("{n} is not written yet")),
        };
        let srsrc = i.bits(52, 48) * 4;
        let (vaddr, vdata, offset) = (i.bits(39, 32), i.bits(47, 40), i.bits(11, 0));
        let (offen, idxen, glc) = (i.bits(12, 12), i.bits(13, 13), i.bits(14, 14));
        if i.bits(54, 54) == 1 {
            return err(format!("{} with TFE is not written yet", i.name));
        }
        let soff = self.u(i.src(63, 56))?;
        let r = self.table_resource(srsrc, false)?;
        let rw = match self.resources[r].clone() {
            Resource::TableBuffer { user, offset, index } | Resource::TableRwBuffer { user, offset, index } => Resource::TableRwBuffer { user, offset, index },
            Resource::TableTyped { user, offset, index } => Resource::TableRwTyped { user, offset, index, stores: 0 },
            t @ Resource::TableRwTyped { .. } => t,
            Resource::RootBuffer { user } | Resource::RootRwBuffer { user } => Resource::RootRwBuffer { user },
            other => return err(format!("{} on {other:?} is not written yet", i.name)),
        };
        self.resources[r] = rw;
        let a = self.mubuf_rw_address(i, r, srsrc, vaddr, offen, idxen, soff, offset);
        let x = self.vgpr(vdata);
        let o = format!("o{}", i.at);
        self.line(format!("uint {o} = 0u;"));
        let call = match i.name {
            "BUFFER_ATOMIC_SUB" => format!("r{r}.{f}({a}, 0u - {x}, {o});"),
            "BUFFER_ATOMIC_SMIN" | "BUFFER_ATOMIC_SMAX" => format!("int {o}i = 0; r{r}.{f}({a}, int({x}), {o}i); {o} = uint({o}i);"),
            "BUFFER_ATOMIC_CMPSWAP" => {
                let cmp = self.vgpr(vdata + 1);
                format!("r{r}.{f}({a}, {cmp}, {x}, {o});")
            }
            _ => format!("r{r}.{f}({a}, {x}, {o});"),
        };
        self.line(call);
        if glc == 1 {
            self.line(format!("{x} = {o};"));
            if let Some(u) = self.uniform.get_mut(vdata as usize) {
                *u = false;
            }
        }
        Ok(())
    }

    fn image_atomic(&mut self, i: &Instr) -> Result<(), Error> {
        let f = match i.name {
            "IMAGE_ATOMIC_ADD" | "IMAGE_ATOMIC_SUB" => "InterlockedAdd",
            "IMAGE_ATOMIC_SMIN" | "IMAGE_ATOMIC_UMIN" => "InterlockedMin",
            "IMAGE_ATOMIC_SMAX" | "IMAGE_ATOMIC_UMAX" => "InterlockedMax",
            "IMAGE_ATOMIC_AND" => "InterlockedAnd",
            "IMAGE_ATOMIC_OR" => "InterlockedOr",
            "IMAGE_ATOMIC_XOR" => "InterlockedXor",
            "IMAGE_ATOMIC_SWAP" => "InterlockedExchange",
            "IMAGE_ATOMIC_CMPSWAP" => "InterlockedCompareExchange",
            n => return err(format!("{n} is not written yet")),
        };
        let srsrc = i.bits(52, 48) * 4;
        let (vaddr, vdata, dmask, dim) = (i.bits(39, 32), i.bits(47, 40), i.bits(11, 8), i.bits(5, 3));
        let (glc, a16) = (i.bits(13, 13), i.bits(62, 62) == 1);
        let cmpswap = i.name == "IMAGE_ATOMIC_CMPSWAP";
        let wide = match (dmask, cmpswap) {
            (0x1, false) | (0x3, true) => false,
            (0x3, false) => true,
            _ => return err(format!("{} with DMASK {dmask:#x} is not written yet", i.name)),
        };
        if i.bits(63, 63) != 0 || i.bits(16, 16) != 0 {
            return err(format!("{} with D16 or TFE is not written yet", i.name));
        }
        let coords = match dim {
            0 => 1,
            1 | 4 => 2,
            2 | 5 => 3,
            d => return err(format!("{} of dimension {d} is not written yet", i.name)),
        };
        let (user, offset, index) = match self.s[srsrc as usize].clone() {
            S::Desc { table, offset, i: k, index } => match *table {
                S::Table(u) => (u, offset + 4 * k as u32, index),
                t => return err(format!("an image descriptor from {t:?} is not written yet")),
            },
            other => return err(format!("s{srsrc} holds {other:?} where an image descriptor is used")),
        };
        let r = self.res(Resource::TableImageAtomic { user, offset, dim, index, wide });
        let c: Vec<String> = (0..coords)
            .map(|k| {
                if a16 {
                    let v = self.vgpr(addr_reg(i, vaddr, k / 2));
                    if k % 2 == 0 { format!("({v} & 0xFFFFu)") } else { format!("({v} >> 16)") }
                } else {
                    self.vgpr(addr_reg(i, vaddr, k))
                }
            })
            .collect();
        let at = format!("uint{coords}({})", c.join(", "));
        if matches!(i.name, "IMAGE_ATOMIC_SMIN" | "IMAGE_ATOMIC_SMAX") {
            return err(format!("{} (signed, on an unsigned view) is not written yet", i.name));
        }
        let x = self.vgpr(vdata);
        let o = format!("o{}", i.at);
        let (ty, data) = if wide {
            let y = self.vgpr(vdata + 1);
            ("uint64_t", format!("(uint64_t({y}) << 32 | uint64_t({x}))"))
        } else {
            ("uint", x.clone())
        };
        self.line(format!("{ty} {o} = 0;"));
        let call = match i.name {
            "IMAGE_ATOMIC_SUB" => format!("{f}(r{r}[{at}], 0u - {data}, {o});"),
            "IMAGE_ATOMIC_CMPSWAP" => {
                let cmp = self.vgpr(vdata + 1);
                format!("{f}(r{r}[{at}], {cmp}, {x}, {o});")
            }
            _ => format!("{f}(r{r}[{at}], {data}, {o});"),
        };
        self.line(call);
        if glc == 1 {
            if wide {
                let y = self.vgpr(vdata + 1);
                self.line(format!("{x} = uint({o});"));
                self.line(format!("{y} = uint({o} >> 32);"));
            } else {
                self.line(format!("{x} = {o};"));
            }
            for k in 0..if wide { 2 } else { 1 } {
                if let Some(u) = self.uniform.get_mut((vdata + k) as usize) {
                    *u = false;
                }
            }
        }
        Ok(())
    }

    fn buffer_store_typed(&mut self, i: &Instr) -> Result<(), Error> {
        let d16 = i.name.contains("_D16_");
        let n: u32 = match i.name.rsplit('_').next() { Some("X") => 1, Some("XY") => 2, Some("XYZ") => 3, Some("XYZW") => 4, _ => return err(format!("{} is not written yet", i.name)) };
        let srsrc = i.bits(52, 48) * 4;
        let (vaddr, vdata, offset) = (i.bits(39, 32), i.bits(47, 40), i.bits(11, 0));
        let (offen, idxen) = (i.bits(12, 12), i.bits(13, 13));
        if i.bits(54, 54) == 1 {
            return err(format!("{} with TFE is not written yet", i.name));
        }
        let soff = self.u(i.src(63, 56))?;
        let r = self.table_resource(srsrc, false)?;
        let zero_fill = d16 && n < 4 && (0..n.div_ceil(2)).all(|k| self.vgpr_bound(i, vdata + k) == Some(0)) && !std::env::var_os("BLACKBEBE_ZERO_STORES").is_some_and(|v| v == "0");
        let n = if zero_fill { 4 } else { n };
        let mut bit = 1u16 << (n - 1 + if d16 { 4 } else { 0 });
        if !d16 && (0..n).any(|k| self.vgpr_bound(i, vdata + k).is_none_or(|m| m > 0xFFFF)) {
            bit |= 0x100;
        }
        let vgprs = if d16 { n.div_ceil(2) } else { n };
        if !zero_fill && (0..vgprs).any(|k| self.vgpr_bound(i, vdata + k).is_none_or(|m| m > 0xFF)) {
            bit |= 0x200;
        }
        let rw = match self.resources[r].clone() {
            Resource::TableBuffer { user, offset, index } | Resource::TableTyped { user, offset, index } | Resource::TableRwBuffer { user, offset, index } => Resource::TableRwTyped { user, offset, index, stores: bit },
            Resource::TableRwTyped { user, offset, index, stores } => Resource::TableRwTyped { user, offset, index, stores: stores | bit },
            other => return err(format!("{} to {other:?} is not written yet", i.name)),
        };
        self.resources[r] = rw;
        let index = if idxen == 1 { self.vgpr(vaddr) } else { "0u".into() };
        let voff = if offen == 1 { self.vgpr(vaddr + idxen) } else { "0u".into() };
        let a = format!("a{}", i.at);
        let comps: Vec<String> = (0..4)
            .map(|k| {
                if k >= n || zero_fill {
                    "0u".to_string()
                } else if d16 {
                    let v = self.vgpr(vdata + k / 2);
                    if k % 2 == 0 { format!("({v} & 0xFFFFu)") } else { format!("({v} >> 16)") }
                } else {
                    self.vgpr(vdata + k)
                }
            })
            .collect();
        if self.resources[r].is_dynamic() {
            self.line(format!("uint {a} = {index} * (bb_stride({r}) & 0xFFFFu) + {voff} + {soff} + {offset}u;"));
            self.line(format!("if ({a} < bb_rsize({r})) bb_typed_store(r{r}, {}, bb_stride({r}) >> 16, uint4({}), {n}u, {});", at_view(r, a.clone()), comps.join(", "), if d16 { "true" } else { "false" }));
        } else {
            self.line(format!("uint {a} = {};", at_view(r, format!("{index} * (bb_stride({r}) & 0xFFFFu) + {voff} + {soff} + {offset}u"))));
            self.line(format!("bb_typed_store(r{r}, {a}, bb_stride({r}) >> 16, uint4({}), {n}u, {});", comps.join(", "), if d16 { "true" } else { "false" }));
        }
        Ok(())
    }

    fn ds(&mut self, i: &Instr) -> Result<(), Error> {
        let (off0, off1) = (i.bits(7, 0), i.bits(15, 8));
        let off = off1 << 8 | off0;
        let (addr, d0, d1, vdst) = (i.bits(39, 32), i.bits(47, 40), i.bits(55, 48), i.bits(63, 56));
        if i.name == "DS_SWIZZLE_B32" {
            self.pc_lanes("DS_SWIZZLE_B32")?;
            let src = self.vgpr(addr);
            let vd = self.vgpr(vdst);
            let t = format!("sw{}", i.at);
            let sl = if off & 0x8000 != 0 {
                format!("bb_pcl(((bb_gidx & 31u) & ~3u) | (({off}u >> ((bb_gidx & 3u) * 2u)) & 3u))")
            } else {
                let (and_m, or_m, xor_m) = (off & 0x1F, (off >> 5) & 0x1F, (off >> 10) & 0x1F);
                format!("bb_pcl((((bb_gidx & 31u) & {and_m}u) | {or_m}u) ^ {xor_m}u)")
            };
            let ex = if self.masked { "bb_ex" } else { "true" };
            self.pair_line(format!("uint {t}l = {sl};"));
            self.pair_line(format!("uint {t}e = WaveReadLaneAt({ex} ? 1u : 0u, {t}l);"));
            self.pair_line(format!("uint {t}v = WaveReadLaneAt({src}, {t}l);"));
            self.line(format!("{vd} = {t}e != 0u ? {t}v : 0u;"));
            if let Some(u) = self.uniform.get_mut(vdst as usize) {
                *u = false;
            }
            return Ok(());
        }
        if i.name == "DS_BPERMUTE_B32" {
            self.pc_lanes("DS_BPERMUTE_B32")?;
            let a = self.vgpr(addr);
            let src = self.vgpr(d0);
            let vd = self.vgpr(vdst);
            let ex = if self.masked { "bb_ex" } else { "true" };
            let t = format!("bp{}", i.at);
            self.pair_line(format!("uint {t}l = bb_pcl((({a} + {off}u) >> 2u) & 31u);"));
            self.pair_line(format!("uint {t}e = WaveReadLaneAt({ex} ? 1u : 0u, {t}l);"));
            self.pair_line(format!("uint {t}v = WaveReadLaneAt({src}, {t}l);"));
            self.line(format!("{vd} = {t}e != 0u ? {t}v : 0u;"));
            if let Some(u) = self.uniform.get_mut(vdst as usize) {
                *u = false;
            }
            return Ok(());
        }
        if i.name == "DS_PERMUTE_B32" {
            self.pc_lanes("DS_PERMUTE_B32")?;
            let a = self.vgpr(addr);
            let src = self.vgpr(d0);
            let vd = self.vgpr(vdst);
            let ex = if self.masked { "bb_ex" } else { "true" };
            let t = format!("sp{}", i.at);
            self.pair_line(format!("uint {t} = bb_scatter(bb_gidx, (({a} + {off}u) >> 2u) & 31u, {src}, {ex});"));
            self.line(format!("{vd} = {t};"));
            if let Some(u) = self.uniform.get_mut(vdst as usize) {
                *u = false;
            }
            return Ok(());
        }
        if matches!(i.name, "DS_APPEND" | "DS_CONSUME") {
            return self.lds_counter(i);
        }
        if i.name == "DS_ORDERED_COUNT" || i.name.starts_with("DS_GWS_") {
            return err(format!("{} (a cross-lane or wave counter operation) is not written yet", i.name));
        }
        if self.stage != Stage::Compute {
            return err(format!("{} outside a compute shader is not written yet", i.name));
        }
        if i.bits(17, 16) != 0 {
            return err(format!("{} with bit 16/17 (GDS) set is not written yet", i.name));
        }
        if self.lds_bytes == 0 {
            return err(format!("{} in a shader with no LDS (COMPUTE_PGM_RSRC2.LDS_SIZE 0)", i.name));
        }
        self.lds_used = true;
        let a = self.vgpr(addr);
        let t = format!("l{}", i.at);
        let non_uniform = |tx: &mut Tx, first: u32, n: u32| {
            for k in first..first + n {
                if let Some(u) = tx.uniform.get_mut(k as usize) {
                    *u = false;
                }
            }
        };
        let name = i.name;
        match name {
            "DS_NOP" => {}
            "DS_WRITE_B32" | "DS_WRITE_B64" | "DS_WRITE_B96" | "DS_WRITE_B128" => {
                let n = match name { "DS_WRITE_B32" => 1, "DS_WRITE_B64" => 2, "DS_WRITE_B96" => 3, _ => 4 };
                self.line(format!("uint {t} = {a} + {off}u;"));
                for k in 0..n {
                    let v = self.vgpr(d0 + k);
                    self.line(format!("bb_lds_st({t} + {}u, {v});", 4 * k));
                }
            }
            "DS_WRITE_B8" | "DS_WRITE_B16" => {
                let bits = if name == "DS_WRITE_B8" { 8 } else { 16 };
                let v = self.vgpr(d0);
                self.line(format!("bb_lds_stn({a} + {off}u, {v}, {bits}u);"));
            }
            "DS_WRITE2_B32" | "DS_WRITE2ST64_B32" | "DS_WRITE2_B64" | "DS_WRITE2ST64_B64" => {
                let wide = name.ends_with("_B64");
                let adj = if wide { 8 } else { 4 } * if name.contains("ST64") { 64 } else { 1 };
                let n = if wide { 2 } else { 1 };
                let pairs: Vec<(u32, u32)> = if off0 == off1 { vec![(off0, d0)] } else { vec![(off0, d0), (off1, d1)] };
                for (o, data) in pairs {
                    for k in 0..n {
                        let v = self.vgpr(data + k);
                        self.line(format!("bb_lds_st({a} + {}u, {v});", o * adj + 4 * k));
                    }
                }
            }
            "DS_READ_B32" | "DS_READ_B64" | "DS_READ_B96" | "DS_READ_B128" => {
                let n = match name { "DS_READ_B32" => 1, "DS_READ_B64" => 2, "DS_READ_B96" => 3, _ => 4 };
                self.line(format!("uint {t} = {a} + {off}u;"));
                for k in 0..n {
                    let v = self.vgpr(vdst + k);
                    self.line(format!("{v} = bb_lds_ld({t} + {}u);", 4 * k));
                }
                non_uniform(self, vdst, n);
            }
            "DS_READ2_B32" | "DS_READ2ST64_B32" | "DS_READ2_B64" | "DS_READ2ST64_B64" => {
                if off0 == off1 {
                    return err(format!("{name} with equal offsets (one read, guide 10.4) is not written yet"));
                }
                let wide = name.ends_with("_B64");
                let adj = if wide { 8 } else { 4 } * if name.contains("ST64") { 64 } else { 1 };
                let n = if wide { 2 } else { 1 };
                self.line(format!("uint {t} = {a};"));
                let mut k = 0;
                let mut vals = Vec::new();
                for o in [off0, off1] {
                    for j in 0..n {
                        let r = format!("{t}_{k}");
                        self.line(format!("uint {r} = bb_lds_ld({t} + {}u);", o * adj + 4 * j));
                        vals.push(r);
                        k += 1;
                    }
                }
                for (k, r) in vals.iter().enumerate() {
                    let v = self.vgpr(vdst + k as u32);
                    self.line(format!("{v} = {r};"));
                }
                non_uniform(self, vdst, 2 * n);
            }
            "DS_READ_U8" | "DS_READ_I8" | "DS_READ_U16" | "DS_READ_I16" | "DS_READ_U16_D16" | "DS_READ_U16_D16_HI" | "DS_READ_U8_D16" | "DS_READ_U8_D16_HI" => {
                let bits = if name.contains("8") { 8 } else { 16 };
                let r = format!("bb_lds_ldn({a} + {off}u, {bits}u)");
                let v = self.vgpr(vdst);
                let e = if name.ends_with("_D16_HI") {
                    format!("({v} & 0xFFFFu) | ({r} << 16)")
                } else if name.ends_with("_D16") {
                    format!("({v} & 0xFFFF0000u) | {r}")
                } else if name.contains("_I") {
                    format!("uint(int({r} << {s}u) >> {s}u)", s = 32 - bits)
                } else {
                    r
                };
                self.line(format!("{v} = {e};"));
                non_uniform(self, vdst, 1);
            }
            _ => {
                let rtn = name.contains("_RTN_");
                let base = name.replace("_RTN", "");
                let f = match base.as_str() {
                    "DS_ADD_U32" => "InterlockedAdd",
                    "DS_MIN_U32" | "DS_MIN_I32" => "InterlockedMin",
                    "DS_MAX_U32" | "DS_MAX_I32" => "InterlockedMax",
                    "DS_AND_B32" => "InterlockedAnd",
                    "DS_OR_B32" => "InterlockedOr",
                    "DS_XOR_B32" => "InterlockedXor",
                    "DS_WRXCHG_B32" if rtn => "InterlockedExchange",
                    "DS_SUB_U32" => "sub",
                    _ => return err(format!("{name} is not written yet")),
                };
                if base.ends_with("_I32") {
                    return err(format!("{name} (a signed LDS atomic) is not written yet"));
                }
                let x = self.vgpr(d0);
                self.line(format!("uint {t} = {a} + {off}u;"));
                self.line(format!("uint {t}o = 0u;"));
                let body = if f == "sub" { format!("InterlockedAdd(bb_lds[{t} >> 2], 0u - {x}, {t}o);") } else { format!("{f}(bb_lds[{t} >> 2], {x}, {t}o);") };
                self.line(format!("if (bb_lds_ok({t}, 3u)) {{ {body} }}"));
                if rtn {
                    let v = self.vgpr(vdst);
                    self.line(format!("{v} = {t}o;"));
                    non_uniform(self, vdst, 1);
                }
            }
        }
        Ok(())
    }

    fn finish_exports(&mut self) -> Result<(), Error> {
        if !self.pos_extra.is_empty() {
            let Some(ex) = self.exports else { return err("Vertex export to target 13-15 without the pipeline's PA_CL_VS_OUT_CNTL (not known for this pipeline)".into()) };
            let c = ex.vs_out_cntl;
            let known = 0xFFFF | 1 << 18 | 1 << 19 | 1 << 21 | 1 << 22 | 1 << 23 | 1 << 24;
            if c & !known != 0 {
                return err(format!("PA_CL_VS_OUT_CNTL {c:#x}: fields {:#x} (point size, edge flag, kill flag, line width or shading rate) are not written yet", c & !known));
            }
            let mut vectors = Vec::new();
            for (bit, what) in [(21, "misc"), (22, "cc0"), (23, "cc1")] {
                if c >> bit & 1 == 1 {
                    vectors.push(what);
                }
            }
            let mut misc = None;
            let mut cc: [Option<(u32, [String; 4])>; 2] = [None, None];
            for (t, v) in std::mem::take(&mut self.pos_extra) {
                let Some(what) = vectors.get((t - 13) as usize) else { return err(format!("Vertex export to pos{} where PA_CL_VS_OUT_CNTL {c:#x} enables {} vectors", t - 12, vectors.len())) };
                match *what {
                    "misc" => misc = Some(v),
                    "cc0" => cc[0] = Some(v),
                    _ => cc[1] = Some(v),
                }
            }
            for k in 0..8u32 {
                let (clip, cull) = (c >> k & 1 == 1, c >> (8 + k) & 1 == 1);
                if !clip && !cull {
                    continue;
                }
                let Some((en, comps)) = &cc[(k / 4) as usize] else { return err(format!("distance {k} enabled (PA_CL_VS_OUT_CNTL {c:#x}) without its export")) };
                if en >> (k % 4) & 1 == 0 {
                    return err(format!("distance {k} enabled (PA_CL_VS_OUT_CNTL {c:#x}) but its export channel is off"));
                }
                let e = comps[(k % 4) as usize].clone();
                if clip {
                    self.sys.clip.push(e.clone());
                }
                if cull {
                    self.sys.cull.push(e);
                }
            }
            if self.sys.clip.len() + self.sys.cull.len() > 8 {
                return err(format!("{} clip and {} cull distances (D3D12 allows 8 together)", self.sys.clip.len(), self.sys.cull.len()));
            }
            let (rt, vp) = (c >> 18 & 1 == 1, c >> 19 & 1 == 1);
            if rt || vp {
                let Some((en, comps)) = &misc else { return err(format!("render target / viewport index enabled (PA_CL_VS_OUT_CNTL {c:#x}) without the misc vector export")) };
                if en >> 2 & 1 == 0 {
                    return err("the misc vector export's z (render target / viewport index) is off".into());
                }
                let z = format!("asuint({})", comps[2]);
                if rt {
                    self.sys.layer = Some(if vp { format!("({z} & 0xFFFFu)") } else { z.clone() });
                }
                if vp {
                    self.sys.viewport = Some(format!("({z} >> 16)"));
                }
            }
        }
        if let Some((en, comps)) = self.mrtz.take() {
            let Some(ex) = self.exports else { return err("Pixel export to target 8 (MRTZ) without the pipeline's DB_SHADER_CONTROL (not known for this pipeline)".into()) };
            let db = ex.db_shader_control;
            if !matches!(ex.z_format, 1 | 2 | 9) {
                return err(format!("MRTZ with SPI_SHADER_Z_FORMAT {} (1, 2 and 9 measured) is not written yet", ex.z_format));
            }
            if db >> 8 & 1 == 1 && (en >> 2 & 1 == 1 || mrtz_mask_refused()) {
                return err("MRTZ sample mask export (DB_SHADER_CONTROL.MASK_EXPORT_ENABLE: the hardware's sample order) is not written yet".into());
            }
            if db >> 2 & 1 == 1 {
                return err(format!("DB_SHADER_CONTROL {db:#x} bit 2 (stencil operation value export) is not written yet"));
            }
            if db & 1 == 1 {
                if en & 1 == 0 {
                    return err("depth export enabled but MRTZ x is off".into());
                }
                let sem = match (db >> 13) & 3 {
                    0 => "SV_Depth",
                    1 => "SV_DepthLessEqual",
                    2 => "SV_DepthGreaterEqual",
                    m => return err(format!("DB_SHADER_CONTROL.CONSERVATIVE_Z_EXPORT {m} is not written yet")),
                };
                self.sys.depth = Some((comps[0].clone(), sem));
            }
            if db >> 1 & 1 == 1 {
                if en >> 1 & 1 == 0 {
                    return err("stencil export enabled but MRTZ y is off".into());
                }
                self.sys.stencil = Some(format!("asuint({})", comps[1]));
            }
        }
        Ok(())
    }
}

fn mrtz_mask_refused() -> bool {
    static ENV: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENV.get_or_init(|| std::env::var("BLACKBEBE_MRTZ_MASK").as_deref() == Ok("refuse"))
}

pub fn view_offsets_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("BLACKBEBE_VIEW_OFFSET").map(|v| v.trim() != "0").unwrap_or(VIEW_OFFSETS_DEFAULT))
}

pub const VIEW_OFFSET_HLSL: &str = "uint bb_stride(uint r) { return bb_strides[r >> 2][r & 3] & 0xFFFFFFu; }\nuint bb_at(uint r, uint a) { return min(a, 0xFFFFFFE0u) + (bb_strides[r >> 2][r & 3] >> 24); }\n";

pub const VIEW_OFFSETS_DEFAULT: bool = true;

fn at_view(r: impl std::fmt::Display, e: String) -> String {
    if view_offsets_on() { format!("bb_at({r}, {e})") } else { e }
}

fn mtbuf_as_dxgi(f: u32) -> Option<u32> {
    match f {
        50 => Some(24),
        _ => None,
    }
}

impl Tx {
    fn mtbuf_packed(&mut self, _i: &Instr, r: usize, a: &str, vdata: u32, n: u32, dxgi: u32) -> Result<(), Error> {
        let Some((comps, false)) = vertex_format(dxgi) else { return err(format!("buffer format for DXGI {dxgi} is not written yet")) };
        let float = comps.iter().any(|(_, _, k)| matches!(k, 'f' | 'h' | 'u' | 's'));
        for k in 0..n {
            let e = match comps.get(k as usize) {
                None if k == 3 => if float { "asuint(1.0f)".to_string() } else { "1u".to_string() },
                None => "0u".to_string(),
                Some(&(o, bits, kind)) => {
                    let raw = format!("bb_bfe(bb_bits(r{r}, {a}, 32u), {o}u, {bits}u)");
                    let max = ((1u64 << bits) - 1) as u32;
                    match kind {
                        'u' => format!("asuint(float({raw}) / {max}.0f)"),
                        'U' => raw,
                        k => return err(format!("buffer format component kind {k} is not written yet")),
                    }
                }
            };
            let v = self.vgpr(vdata + k);
            self.line(format!("{v} = {e};"));
        }
        Ok(())
    }
}

fn f16_inline(f: f32) -> u32 {
    let a = f.abs();
    let mag = if a == 0.5 { 0x3800 } else if a == 1.0 { 0x3C00 } else if a == 2.0 { 0x4000 } else if a == 4.0 { 0x4400 } else { 0x3118 };
    if f < 0.0 { mag | 0x8000 } else { mag }
}

fn pack_expr(name: &str, x: Expr, y: Expr) -> Option<Expr> {
    let op = |o: &'static str, a: Expr, b: Expr| Expr::Op(o, Box::new(a), Box::new(b));
    let k = Expr::Const;
    Some(match name {
        "S_PACK_LL_B32_B16" => op("or", op("and", x, k(0xFFFF)), op("shl", y, k(16))),
        "S_PACK_LH_B32_B16" => op("or", op("and", x, k(0xFFFF)), op("and", y, k(0xFFFF_0000))),
        "S_PACK_HH_B32_B16" => op("or", op("shr", x, k(16)), op("and", y, k(0xFFFF_0000))),
        _ => return None,
    })
}

fn const_sop2(name: &str, x: u32, y: u32) -> Option<(u32, Option<bool>)> {
    let nz = |v: u32| (v, Some(v != 0));
    let (xi, yi) = (x as i32, y as i32);
    Some(match name {
        "S_AND_B32" => nz(x & y),
        "S_OR_B32" => nz(x | y),
        "S_XOR_B32" => nz(x ^ y),
        "S_ANDN2_B32" => nz(x & !y),
        "S_ORN2_B32" => nz(x | !y),
        "S_NAND_B32" => nz(!(x & y)),
        "S_NOR_B32" => nz(!(x | y)),
        "S_XNOR_B32" => nz(!(x ^ y)),
        "S_ADD_U32" => (x.wrapping_add(y), Some(x.checked_add(y).is_none())),
        "S_SUB_U32" => (x.wrapping_sub(y), Some(y > x)),
        "S_ADD_I32" => (x.wrapping_add(y), Some(xi.checked_add(yi).is_none())),
        "S_SUB_I32" => (x.wrapping_sub(y), Some(xi.checked_sub(yi).is_none())),
        "S_MUL_I32" => (x.wrapping_mul(y), None),
        "S_MUL_HI_U32" => (((x as u64 * y as u64) >> 32) as u32, None),
        "S_MUL_HI_I32" => (((xi as i64 * yi as i64) >> 32) as u32, None),
        "S_LSHL_B32" => nz(x << (y & 31)),
        "S_LSHR_B32" => nz(x >> (y & 31)),
        "S_ASHR_I32" => nz((xi >> (y & 31)) as u32),
        "S_MIN_U32" => (x.min(y), Some(x < y)),
        "S_MAX_U32" => (x.max(y), Some(x > y)),
        "S_MIN_I32" => (xi.min(yi) as u32, Some(xi < yi)),
        "S_MAX_I32" => (xi.max(yi) as u32, Some(xi > yi)),
        "S_BFE_U32" => {
            let (o, w) = (y & 31, (y >> 16) & 0x7F);
            nz(if w == 0 { 0 } else if w >= 32 { x >> o } else { (x >> o) & ((1u32 << w) - 1) })
        }
        "S_BFM_B32" => ((((1u64 << (x & 31)) - 1) as u32) << (y & 31), None),
        "S_LSHL1_ADD_U32" | "S_LSHL2_ADD_U32" | "S_LSHL3_ADD_U32" | "S_LSHL4_ADD_U32" => {
            let n = (name.as_bytes()[6] - b'0') as u32;
            let wide = ((x as u64) << n) + y as u64;
            (wide as u32, Some(wide >= 1 << 32))
        }
        "S_PACK_LL_B32_B16" => ((x & 0xFFFF) | (y << 16), None),
        "S_PACK_LH_B32_B16" => ((x & 0xFFFF) | (y & 0xFFFF_0000), None),
        "S_PACK_HH_B32_B16" => ((x >> 16) | (y & 0xFFFF_0000), None),
        _ => return None,
    })
}

fn const_sop1(name: &str, x: u32) -> Option<(u32, Option<bool>)> {
    Some(match name {
        "S_NOT_B32" => (!x, Some(!x != 0)),
        "S_BREV_B32" => (x.reverse_bits(), None),
        "S_BCNT1_I32_B32" => (x.count_ones(), Some(x != 0)),
        "S_FF1_I32_B32" => (if x == 0 { u32::MAX } else { x.trailing_zeros() }, None),
        "S_FLBIT_I32_B32" => (if x == 0 { u32::MAX } else { x.leading_zeros() }, None),
        "S_SEXT_I32_I8" => (x as u8 as i8 as i32 as u32, None),
        "S_SEXT_I32_I16" => (x as u16 as i16 as i32 as u32, None),
        "S_ABS_I32" => ((x as i32).wrapping_abs() as u32, Some(x != 0)),
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum Num {
    Unorm,
    Snorm,
    Uint,
    Sint,
    Float,
}

fn buffer_format(f: u32) -> Option<(u32, u32, Num)> {
    use Num::*;
    Some(match f {
        1 => (8, 1, Unorm), 2 => (8, 1, Snorm), 5 => (8, 1, Uint), 6 => (8, 1, Sint),
        7 => (16, 1, Unorm), 8 => (16, 1, Snorm), 11 => (16, 1, Uint), 12 => (16, 1, Sint), 13 => (16, 1, Float),
        14 => (8, 2, Unorm), 15 => (8, 2, Snorm), 18 => (8, 2, Uint), 19 => (8, 2, Sint),
        20 => (32, 1, Uint), 21 => (32, 1, Sint), 22 => (32, 1, Float),
        23 => (16, 2, Unorm), 24 => (16, 2, Snorm), 27 => (16, 2, Uint), 28 => (16, 2, Sint), 29 => (16, 2, Float),
        56 => (8, 4, Unorm), 57 => (8, 4, Snorm), 60 => (8, 4, Uint), 61 => (8, 4, Sint),
        62 => (32, 2, Uint), 63 => (32, 2, Sint), 64 => (32, 2, Float),
        65 => (16, 4, Unorm), 66 => (16, 4, Snorm), 69 => (16, 4, Uint), 70 => (16, 4, Sint), 71 => (16, 4, Float),
        72 => (32, 3, Uint), 73 => (32, 3, Sint), 74 => (32, 3, Float),
        75 => (32, 4, Uint), 76 => (32, 4, Sint), 77 => (32, 4, Float),
        _ => return None,
    })
}

#[cfg(test)]
mod explicit_gather_tests {
    use super::{Resource, translate_compute_wave};

    const INPUT: [u32; 13] = [
        0xbe8a0304, 0xbe8b0380, 0xf40c0805, 0xfa000040,
        0xb01c01b6, 0x921d9682, 0xbe9e04ff, 0x18500000,
        0xf1100108, 0x00e80413, 0xf150010a, 0x00e80801, 0x00151413,
    ];

    fn run(input: &[u32]) -> Result<super::Translation, String> {
        let bytes = input.iter().copied().chain([0xbf810000]).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        let ins = crate::decode::decode(&bytes).unwrap();
        translate_compute_wave(&ins, 0x90, [64, 1, 1], false, false).map_err(|e| e.0)
    }

    #[test]
    fn exact_encoded_gather_reads_the_explicit_mip_and_signed_offsets() {
        let t = run(&INPUT).unwrap();
        assert_eq!(t.resources, [Resource::TableTextureGather { user: 0, offset: 64, index: None }]);
        let h = t.hlsl(0);
        assert!(h.contains("g32uv = float2(asfloat(v19), asfloat(v20))"), "{h}");
        assert!(h.contains("clamp(asfloat(v21), 0.0f / 256.0f, 3072.0f / 256.0f) * 256.0f, float(bb_strides[0][0] & 4095u))"), "{h}");
        assert!(h.contains("g32q8 - float(g32whole) >= 0.5f ? 1u : 0u) + 128u) >> 8u"), "{h}");
        assert!(h.contains("r0.GetDimensions(g32level") && h.contains("g40base = (int2(round(clamp(g40coord, -34.0f, float2(g40size) + 34.0f) * 256.0f)) >> 8) + int2(int(v1 << 26u) >> 26u, int(v1 << 18u) >> 26u);"), "{h}");
        for (c, x, y) in [('x', 0, 1), ('y', 1, 1), ('z', 1, 0), ('w', 0, 0)] {
            assert!(h.contains(&format!("g40tap{c} = g40base + int2({x}, {y})")), "{h}");
            assert!(h.contains(&format!("g40out.{c} = r0.Load(int3(g40tap{c}, int(g40level))).x;")), "{h}");
        }
        assert!(!h.contains(".Gather") && !h.contains(".SampleLevel"), "{h}");
    }

    #[test]
    fn nearest_even_subtexel_and_round_up_mip_boundaries_are_distinct() {
        let footprint_base = |x: f32| ((x * 256.0).round_ties_even() as i32) >> 8;
        let lo = -1.0f32 / 512.0;
        assert_eq!(footprint_base(f32::from_bits(lo.to_bits() + 1)), -1);
        assert_eq!(footprint_base(lo), 0);
        assert_eq!(footprint_base(-0.00000006), 0);
        assert_eq!(footprint_base(1.0 - 1.0 / 512.0), 1);

        let nearest_lod = |x: f32, texture_min_q8: u32, mip_count: u32| {
            let q8 = (x.clamp(0.0, 12.0) * 256.0).max(texture_min_q8 as f32);
            let whole = q8 as u32;
            ((whole + u32::from(q8 - whole as f32 >= 0.5) + 128) >> 8).min(mip_count - 1)
        };
        let tie = 127.5f32 / 256.0;
        assert_eq!(nearest_lod(f32::from_bits(tie.to_bits() - 1), 0, 8), 0);
        assert_eq!(nearest_lod(tie, 0, 8), 1);
        assert_eq!(nearest_lod(0.499, 0, 8), 1);
        assert_eq!(nearest_lod(2.5, 0, 8), 3);
        assert_eq!(nearest_lod(0.0, 3 * 256 + 128, 8), 4);
        assert_eq!(nearest_lod(99.0, 0, 6), 5);
    }

    #[test]
    fn unknown_sampler_non_normalized_and_ambiguous_component_are_refused() {
        let mut words = INPUT;
        words[4] = 0xbe9c0304;
        assert!(run(&words).err().unwrap().contains("requires a static unbiased normalized transparent-border sampler"));
        words = INPUT;
        words[8] |= 1 << 12;
        assert!(run(&words).err().unwrap().contains("only supports normalized 2D compute gathers"));
        words = INPUT;
        words[8] |= 2 << 8;
        assert!(run(&words).err().unwrap().contains("one component expected"));
    }
}

fn addr_reg(i: &Instr, vaddr: u32, k: u32) -> u32 {
    if i.bits(2, 1) == 0 || k == 0 {
        return vaddr + k;
    }
    let b = (k - 1) as usize;
    (i.words.get(2 + b / 4).copied().unwrap_or(0) >> (8 * (b % 4))) & 0xFF
}

pub fn translate(stage: Stage, code: &[Instr], user: &[(u8, u8)]) -> Result<Translation, Error> {
    translate_exports(stage, code, user, None)
}

pub fn translate_exports(stage: Stage, code: &[Instr], user: &[(u8, u8)], exports: Option<Exports>) -> Result<Translation, Error> {
    exports_tx(stage, code, user, exports, false)
}

pub fn translate_exports_wave(stage: Stage, code: &[Instr], user: &[(u8, u8)], exports: Option<Exports>, ps_wave32: Option<bool>) -> Result<Translation, Error> {
    let ps32 = stage == Stage::Pixel && ps_wave32 == Some(true);
    let chain = || {
        let first = exports_tx(stage, code, user, exports, false);
        let r = match first {
            Err(e) if ps32 => exports_tx(stage, code, user, exports, true).map_err(|e2| if e2.0 == e.0 { e } else { e2 }),
            r => r,
        };
        let r = h4::aon_retry(r, ps32, || exports_tx_opts(stage, code, user, exports, true, true, false));
        match r {
            Err(e) if ps32 => exports_tx_opts(stage, code, user, exports, true, false, true)
                .or_else(|_| exports_tx_opts(stage, code, user, exports, true, true, true))
                .map_err(|e2| if e2.0 == e.0 { e } else { e2 }),
            r => r,
        }
    };
    let h6 = || h6::retry(chain(), chain);
    let h9 = || h9::retry(h6(), h6);
    h20::retry(h9(), h9)
}

fn exports_tx(stage: Stage, code: &[Instr], user: &[(u8, u8)], exports: Option<Exports>, wave32: bool) -> Result<Translation, Error> {
    exports_tx_opts(stage, code, user, exports, wave32, false, false)
}

fn exports_tx_opts(stage: Stage, code: &[Instr], user: &[(u8, u8)], exports: Option<Exports>, wave32: bool, aon: bool, wave_branches: bool) -> Result<Translation, Error> {
    let mut s = vec![S::Uninit; 108];
    s.resize(128, S::Unknown);
    if stage == Stage::Vertex {
        s[0] = S::VbTable(false);
        s[1] = S::VbTable(true);
        s[2] = S::Value;
        s[3] = S::Value;
    }
    let user_base = user.iter().filter(|(_, n)| *n != 0).map(|(sgpr, _)| *sgpr).min().unwrap_or(8).min(8);
    for &(sgpr, n) in user {
        if sgpr as usize + n as usize > 106 {
            return err(format!("user register range s{sgpr} + {n} exceeds the scalar register file"));
        }
        for k in 0..n {
            s[(sgpr + k) as usize] = S::User(sgpr + k - user_base);
        }
    }
    for n in 8..32u8 {
        if matches!(s[n as usize], S::Unknown | S::Uninit) {
            s[n as usize] = S::User(n - 8);
        }
    }
    let mut uniform = vec![true; 256];
    uniform[0] = false;
    uniform[1] = false;
    let mut entry = h30::Entry::default();
    if stage == Stage::Pixel {
        match exports.and_then(|e| e.ps_input_ena) {
            Some(ena) => entry = h30::entry(code, ena)?,
            None => h30::entry_unknown(code)?,
        }
        for (v, _) in &entry.loads {
            uniform[*v as usize] = false;
        }
    }
    let entry43 = if stage == Stage::Vertex { h43::entry(code)? } else { h43::Entry::default() };
    if entry43.instance {
        uniform[3] = false;
    }
    let mut tx = new_tx(stage, s, uniform, 8);
    tx.exports = exports;
    tx.wave32 = wave32;
    tx.h4.aon = aon;
    tx.vgprs = entry.loads.iter().map(|(v, _)| v + 1).max().unwrap_or(0).max(if entry43.instance { 4 } else { 0 });
    tx.h30 = entry;
    tx.wave_branches = wave_branches;
    tx.h43 = entry43;
    run(tx, code)
}

#[derive(Clone, Debug, PartialEq)]
pub struct VertexInput {
    pub vgpr: u32,
    pub mask: u8,
    pub format: u32,
    pub slot: u32,
    pub offset: u32,
    pub instance_step: Option<u32>,
}

pub fn translate_with_inputs(code: &[Instr], inputs: &[VertexInput]) -> Result<Translation, Error> {
    let mut s = vec![S::Uninit; 108];
    s.resize(128, S::Unknown);
    s[0] = S::VbTable(false);
    s[1] = S::VbTable(true);
    s[2] = S::Value;
    for n in 8..32u8 {
        s[n as usize] = S::User(n - 8);
    }
    let mut uniform = vec![true; 256];
    uniform[0] = false;
    uniform[1] = false;
    let entry43 = h43::entry_fetch(code)?;
    if entry43.instance {
        uniform[3] = false;
    }
    let mut tx = new_tx(Stage::Vertex, s, uniform, 8);
    tx.inputs = Some(inputs.to_vec());
    if entry43.instance {
        tx.vgprs = tx.vgprs.max(4);
    }
    tx.h43 = entry43;
    run(tx, code)
}

fn vertex_format(format: u32) -> Option<(Vec<(u32, u32, char)>, bool)> {
    let same = |n: u32, bits: u32, k: char| (0..n).map(|c| (c * bits, bits, k)).collect::<Vec<_>>();
    Some(match format {
        2 => (same(4, 32, 'f'), false),
        3 => (same(4, 32, 'U'), false),
        4 => (same(4, 32, 'S'), false),
        6 => (same(3, 32, 'f'), false),
        7 => (same(3, 32, 'U'), false),
        8 => (same(3, 32, 'S'), false),
        10 => (same(4, 16, 'h'), false),
        11 => (same(4, 16, 'u'), false),
        12 => (same(4, 16, 'U'), false),
        13 => (same(4, 16, 's'), false),
        14 => (same(4, 16, 'S'), false),
        16 => (same(2, 32, 'f'), false),
        17 => (same(2, 32, 'U'), false),
        18 => (same(2, 32, 'S'), false),
        24 => (vec![(0, 10, 'u'), (10, 10, 'u'), (20, 10, 'u'), (30, 2, 'u')], false),
        25 => (vec![(0, 10, 'U'), (10, 10, 'U'), (20, 10, 'U'), (30, 2, 'U')], false),
        28 => (same(4, 8, 'u'), false),
        30 => (same(4, 8, 'U'), false),
        31 => (same(4, 8, 's'), false),
        32 => (same(4, 8, 'S'), false),
        34 => (same(2, 16, 'h'), false),
        35 => (same(2, 16, 'u'), false),
        36 => (same(2, 16, 'U'), false),
        37 => (same(2, 16, 's'), false),
        38 => (same(2, 16, 'S'), false),
        41 => (same(1, 32, 'f'), false),
        42 => (same(1, 32, 'U'), false),
        43 => (same(1, 32, 'S'), false),
        49 => (same(2, 8, 'u'), false),
        50 => (same(2, 8, 'U'), false),
        51 => (same(2, 8, 's'), false),
        52 => (same(2, 8, 'S'), false),
        54 => (same(1, 16, 'h'), false),
        56 => (same(1, 16, 'u'), false),
        57 => (same(1, 16, 'U'), false),
        58 => (same(1, 16, 's'), false),
        59 => (same(1, 16, 'S'), false),
        61 => (same(1, 8, 'u'), false),
        62 => (same(1, 8, 'U'), false),
        63 => (same(1, 8, 's'), false),
        64 => (same(1, 8, 'S'), false),
        87 => (same(4, 8, 'u'), true),
        _ => return None,
    })
}

pub fn typed_format_ok(format: u32) -> bool {
    vertex_format(format).is_some()
}

fn typed_hlsl() -> String {
    let mut h = String::from("uint4 bb_typed(ByteAddressBuffer b, uint a, uint f) {\n    switch (f) {\n");
    for f in 0..=132u32 {
        let Some((comps, bgra)) = vertex_format(f) else { continue };
        let float = comps.iter().any(|(_, _, k)| matches!(k, 'f' | 'h' | 'u' | 's'));
        let mut parts = Vec::new();
        for c in 0..4usize {
            let from = if bgra && c < 3 { 2 - c } else { c };
            parts.push(match comps.get(from) {
                None if c == 3 => if float { "asuint(1.0f)".to_string() } else { "1u".to_string() },
                None => "0u".to_string(),
                Some(&(o, bits, kind)) => {
                    let raw = if bits % 8 == 0 { format!("bb_bits(b, a + {}u, {bits}u)", o / 8) } else { format!("bb_bfe(bb_bits(b, a, 32u), {o}u, {bits}u)") };
                    let max = ((1u64 << bits) - 1) as u32;
                    let sext = format!("(int({raw} << {}u) >> {}u)", 32 - bits, 32 - bits);
                    match kind {
                        'f' => raw,
                        'h' => format!("asuint(f16tof32({raw}))"),
                        'u' => format!("asuint(float({raw}) / {max}.0f)"),
                        's' => format!("asuint(max(float({sext}) / {}.0f, -1.0f))", max >> 1),
                        'S' => format!("uint({sext})"),
                        _ => raw,
                    }
                }
            });
        }
        h.push_str(&format!("    case {f}u: return uint4({});\n", parts.join(", ")));
    }
    h.push_str("    default: return uint4(0u, 0u, 0u, 0u);\n    }\n}\n");
    h
}

fn typed_rw_hlsl() -> String {
    let mut h = typed_hlsl().replace("bb_typed(ByteAddressBuffer b", "bb_typed(RWByteAddressBuffer b");
    h.push_str("void bb_store16(RWByteAddressBuffer b, uint a, uint v) { uint s = (a & 2u) * 8u, m = 0xFFFFu << s, o = b.Load(a & ~3u); [loop] for (;;) { uint p; b.InterlockedCompareExchange(a & ~3u, o, (o & ~m) | ((v << s) & m), p); if (p == o) break; o = p; } }\n");
    let mut wide_f: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut wide_u: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut wide_s: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut half_f: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut half_u: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut half_s: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    h.push_str("void bb_store8(RWByteAddressBuffer b, uint a, uint v) { uint s = (a & 3u) * 8u, m = 0xFFu << s, o = b.Load(a & ~3u); [loop] for (;;) { uint p; b.InterlockedCompareExchange(a & ~3u, o, (o & ~m) | ((v << s) & m), p); if (p == o) break; o = p; } }\n");
    let mut byte: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for f in 0..=132u32 {
        let Some((comps, false)) = vertex_format(f) else { continue };
        if comps.iter().all(|c| c.1 == 32 && c.2 == 'f') {
            wide_f.entry(comps.len()).or_default().push(format!("case {f}u:"));
        } else if comps.iter().all(|c| c.1 == 32 && c.2 == 'U') {
            wide_u.entry(comps.len()).or_default().push(format!("case {f}u:"));
        } else if comps.iter().all(|c| c.1 == 32 && c.2 == 'S') {
            wide_s.entry(comps.len()).or_default().push(format!("case {f}u:"));
        } else if comps.iter().all(|c| c.1 == 16 && c.2 == 'h') {
            half_f.entry(comps.len()).or_default().push(format!("case {f}u:"));
        } else if comps.iter().all(|c| c.1 == 16 && c.2 == 'U') {
            half_u.entry(comps.len()).or_default().push(format!("case {f}u:"));
        } else if comps.iter().all(|c| c.1 == 16 && c.2 == 'S') {
            half_s.entry(comps.len()).or_default().push(format!("case {f}u:"));
        } else if comps.iter().all(|c| c.1 == 8 && c.2 == 'U') {
            byte.entry(comps.len()).or_default().push(format!("case {f}u:"));
        }
    }
    let mut cases = String::new();
    for (m, fs) in &wide_f {
        cases.push_str(&format!("    {} {{ for (uint k = 0u; k < {m}u; k++) {{ uint x = k < n ? v[k] : (k == 3u ? 0x3F800000u : 0u); b.Store(a + 4u * k, x); }} return; }}\n", fs.join(" ")));
    }
    for (m, fs) in &wide_u {
        cases.push_str(&format!("    {} {{ for (uint k = 0u; k < {m}u; k++) {{ uint x = k < n ? v[k] : (k == 3u ? 1u : 0u); b.Store(a + 4u * k, x); }} return; }}\n", fs.join(" ")));
    }
    for (m, fs) in &wide_s {
        cases.push_str(&format!("    {} {{ for (uint k = 0u; k < {m}u; k++) {{ uint x = k < n ? (d16 ? uint(int(v[k] << 16u) >> 16u) : v[k]) : (k == 3u ? 1u : 0u); b.Store(a + 4u * k, x); }} return; }}\n", fs.join(" ")));
    }
    for (m, fs) in &half_f {
        cases.push_str(&format!("    {} {{ for (uint k = 0u; k < {m}u; k++) {{ uint x = k < n ? (d16 ? v[k] : f32tof16(asfloat(v[k]))) : (k == 3u ? 0x3C00u : 0u); bb_store16(b, a + 2u * k, x); }} return; }}\n", fs.join(" ")));
    }
    for (m, fs) in &half_u {
        cases.push_str(&format!("    {} {{ for (uint k = 0u; k < {m}u; k++) {{ uint x = k < n ? min(v[k], 0xFFFFu) : (k == 3u ? 1u : 0u); bb_store16(b, a + 2u * k, x); }} return; }}\n", fs.join(" ")));
    }
    for (m, fs) in &half_s {
        cases.push_str(&format!("    {} {{ for (uint k = 0u; k < {m}u; k++) {{ uint x = k < n ? (d16 ? v[k] : uint(clamp(int(v[k]), -32768, 32767)) & 0xFFFFu) : (k == 3u ? 1u : 0u); bb_store16(b, a + 2u * k, x); }} return; }}\n", fs.join(" ")));
    }
    for (m, fs) in &byte {
        cases.push_str(&format!("    {} {{ for (uint k = 0u; k < {m}u; k++) {{ uint x = k < n ? min(v[k], 0xFFu) : (k == 3u ? 1u : 0u); bb_store8(b, a + k, x); }} return; }}\n", fs.join(" ")));
    }
    h.push_str(&format!("void bb_typed_store(RWByteAddressBuffer b, uint a, uint f, uint4 v, uint n, bool d16) {{\n    switch (f) {{\n{cases}    default: return;\n    }}\n}}\n"));
    h
}

pub fn typed_store_ok(f: u32, stores: u16) -> bool {
    let Some((comps, bgra)) = vertex_format(f) else { return false };
    let narrow_ok = stores & 0x100 == 0 || narrow_stores_saturate();
    let byte_ok = stores & 0x300 == 0 || narrow_stores_saturate();
    (0..8u32).filter(|b| stores >> b & 1 == 1).all(|b| {
        let d16 = b >= 4;
        let same = |bits: u32, kinds: &[char]| comps.iter().all(|c| c.1 == bits && kinds.contains(&c.2));
        let fits = (byte_ok && same(8, &['U'])) || if d16 { same(16, &['h', 'U', 'S']) || same(32, &['U', 'S']) } else { same(32, &['f', 'U', 'S']) || same(16, &['h']) || (narrow_ok && same(16, &['U', 'S'])) };
        !bgra && fits
    })
}

pub fn narrow_stores_saturate() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("BLACKBEBE_NARROW_STORES").is_some_and(|v| v == "0"))
}

pub fn vertex_format_bytes(format: u32) -> Option<u32> {
    vertex_format(format).map(|(c, _)| c.iter().map(|(o, b, _)| o + b).max().unwrap_or(0) / 8)
}

pub fn translate_compute(code: &[Instr], rsrc2: u32, numthreads: [u32; 3]) -> Result<Translation, Error> {
    translate_compute_wave(code, rsrc2, numthreads, false, false)
}

pub fn translate_compute_wave(code: &[Instr], rsrc2: u32, numthreads: [u32; 3], wave32: bool, root_table: bool) -> Result<Translation, Error> {
    let chain = || {
        let first = compute_tx(code, rsrc2, numthreads, wave32, root_table, false);
        wave::wave_level(first, wave32, numthreads, || compute_tx(code, rsrc2, numthreads, wave32, root_table, true))
    };
    let h6 = || h6::retry(chain(), chain);
    let h9 = || h9::retry(h6(), h6);
    h20::retry(h9(), h9)
}

fn compute_tx(code: &[Instr], rsrc2: u32, numthreads: [u32; 3], wave32: bool, root_table: bool, wave_branches: bool) -> Result<Translation, Error> {
    let user_sgprs = (rsrc2 >> 1) & 0x1F;
    let mut s = vec![S::Uninit; 108];
    s.resize(128, S::Unknown);
    for n in 4..user_sgprs {
        s[n as usize] = S::User((n - 4) as u8);
    }
    let mut group = Vec::new();
    let mut next = user_sgprs;
    for c in 0..3u32 {
        if rsrc2 >> (7 + c) & 1 == 1 {
            s[next as usize] = S::Group(c as u8);
            group.push(next);
            next += 1;
        }
    }
    if rsrc2 >> 10 & 1 == 1 {
        s[next as usize] = S::TgSize;
    }
    let tids = ((rsrc2 >> 11) & 3) + 1;
    let mut uniform = vec![true; 256];
    for k in 0..tids {
        uniform[k as usize] = false;
    }
    if root_table {
        s[0] = S::RootTable(false);
        s[1] = S::RootTable(true);
    }
    let mut tx = new_tx(Stage::Compute, s, uniform, 4);
    tx.wave32 = wave32;
    tx.numthreads = numthreads;
    tx.group_sgprs = group;
    tx.tid_count = tids;
    tx.vgprs = tids;
    tx.lds_bytes = ((rsrc2 >> 15) & 0x1FF) * 512;
    tx.wave_branches = wave_branches;
    if wave_branches && !wave32 && tx.lds_bytes / 4 + 64 / 16 + 1 > 8192 {
        return err("wave-level branches in wave64 code with no room for the halves' slots in 32 KB of groupshared memory are not written yet".into());
    }
    run(tx, code)
}

fn new_tx(stage: Stage, s: Vec<S>, uniform: Vec<bool>, user_base: u8) -> Tx {
    let mut s = s;
    s.resize(s.len().max(wave::SREGS), S::Unknown);
    Tx {
        stage,
        s,
        body: String::new(),
        resources: Vec::new(),
        exprs: Vec::new(),
        vgprs: 0,
        sgprs_used: 0,
        params: BTreeMap::new(),
        position: None,
        linear: BTreeMap::new(),
        flat: BTreeMap::new(),
        targets: BTreeMap::new(),
        p1: BTreeMap::new(),
        p1h: BTreeMap::new(),
        halves: Default::default(),
        user_dwords: 0,
        masks: Vec::new(),
        uniform,
        h30: h30::Entry::default(),
        h43: h43::Entry::default(),
        h44: h44::H44::default(),
        numthreads: [1, 1, 1],
        group_sgprs: Vec::new(),
        tid_count: 0,
        user_base,
        depth: 0,
        cur_uniform: true,
        rename: Vec::new(),
        masked: false,
        ex_uniform: true,
        all_lanes: Vec::new(),
        scc_bad: false,
        wrapping: false,
        inputs: None,
        f16_rtz: Some(false),
        wave32: false,
        ngg: Default::default(),
        exports: None,
        pos_extra: BTreeMap::new(),
        mrtz: None,
        sys: SysOut::default(),
        lds_bytes: 0,
        lds_used: false,
        mfacts: Vec::new(),
        mdef: Vec::new(),
        ex_id: None,
        ex_poison: false,
        scc_mask: None,
        swrites: Vec::new(),
        guards: Vec::new(),
        loops: Vec::new(),
        allow: Vec::new(),
        skip_marks: BTreeMap::new(),
        ex_none_scc: None,
        discarding: 0,
        div_depth: 0,
        nonempty: Vec::new(),
        desc_words: Vec::new(),
        word_reads: BTreeMap::new(),
        runs: Vec::new(),
        scc_live: Default::default(),
        branch_targets: Default::default(),
        skip_insns: Default::default(),
        wave_lanes: false,
        lane_vgprs: BTreeMap::new(),
        slots: BTreeMap::new(),
        wave_branches: false,
        h4: Default::default(),
        h46_stores: Vec::new(),
        device_store_fence: false,
        wrap_at: 0,
        h6: h6::mode(),
        h9: h9::H9::new(),
        h23: h23::H23::new(h9::H9::new().on),
        h24: h24::H24::new(h9::H9::new().on),
        h25: Vec::new(),
        h26: h26::H26::new(h9::H9::new().on),
        h33: h33::H33::new(h9::H9::new().on),
        h35: h35::H35::new(h9::H9::new().on),
        h34: h34::H34::default(),
        h40: h40::H40::default(),
        h41: h41::H41::new(),
        h45: h45::H45::default(),
        h54: h54::H54::default(),
        h57: h57::H57::default(),
        h60: h60::H60::default(),
        h65: h65::H65::new(h9::H9::new().on),
        h70: h70::H70::default(),
    }
}

fn run(mut tx: Tx, code: &[Instr]) -> Result<Translation, Error> {
    let mut index: std::collections::HashMap<usize, usize> = code.iter().enumerate().map(|(k, i)| (i.at, k)).collect();
    if let Some(last) = code.last() {
        index.insert(last.at + 4 * last.words.len(), code.len());
    }
    tx.scc_live = scc_live_set(code, &index);
    tx.branch_targets = code.iter().filter(|i| is_branch(i.name)).filter_map(|i| branch_target(&index, i)).collect();
    tx.lane_vgprs_init(code);
    tx.h4.prepare(code, &index);
    tx.h46_stores = h46::stores(code);
    tx.h9.prepare(code);
    tx.h24_prepare(code, &index);
    let what = format!("{:?} wave32 {} wave_branches {} h6 {} h9 {}", tx.stage, tx.wave32, tx.wave_branches, tx.h6, tx.h9.on);
    let end = code.last().map_or(0, |l| l.at + 4 * l.words.len());
    let after = |e: Error| Error(format!("+{end:#x} after the last instruction: {}", e.0));
    let r = (|| {
        tx.block(code, &index, 0, code.len())?;
        tx.finish_exports().map_err(after)?;
        check_dynamic(&tx.resources).map_err(after)?;
        Ok(emit(tx))
    })();
    h9::trace(&what, &r);
    r
}

fn check_dynamic(resources: &[Resource]) -> Result<(), Error> {
    const KINDS: [&str; 5] = ["a typed buffer written", "a buffer written", "a typed buffer", "an image written", "an image with atomics"];
    let mut used = [false; 5];
    let mut other = false;
    for r in resources {
        if !r.is_dynamic() {
            continue;
        }
        match r {
            Resource::TableBuffer { .. } | Resource::TableTexture { .. } | Resource::TableSampler { .. } | Resource::TableSamplerCmp { .. } => {}
            Resource::TableImage { uav: false, .. } => {}
            Resource::TableWords { .. } => {}
            Resource::TableTyped { .. } | Resource::TableRwTyped { .. } | Resource::TableRwBuffer { .. } => {}
            Resource::TableImage { .. } => used[3] = true,
            Resource::TableImageAtomic { .. } => used[4] = true,
            _ => other = true,
        }
    }
    let mut kinds: Vec<&str> = KINDS.iter().zip(used).filter(|(_, u)| *u).map(|(k, _)| *k).collect();
    if other {
        kinds.push("this resource");
    }
    if !kinds.is_empty() {
        return err(format!("a descriptor at a run-time address used as {} is not written yet", kinds.join(" and as ")));
    }
    Ok(())
}

fn scc_live_set(code: &[Instr], index: &At) -> std::collections::HashSet<usize> {
    let reads = |i: &Instr| -> bool {
        if matches!(i.name, "S_CSELECT_B32" | "S_CSELECT_B64" | "S_ADDC_U32" | "S_SUBB_U32" | "S_CMOV_B32" | "S_CMOV_B64" | "S_CMOVK_I32" | "S_CBRANCH_SCC0" | "S_CBRANCH_SCC1") {
            return true;
        }
        let ops: Vec<Operand> = match i.format {
            Format::Sop2 | Format::Sopc => vec![i.src(7, 0), i.src(15, 8)],
            Format::Sop1 => vec![i.src(7, 0)],
            Format::Vop1 | Format::Vop2 | Format::Vopc => vec![i.src(8, 0)],
            Format::Vop3a | Format::Vop3b | Format::Vop3p => vec![i.src(40, 32), i.src(49, 41), i.src(58, 50)],
            _ => Vec::new(),
        };
        ops.contains(&Operand::Scc)
    };
    let writes = |i: &Instr| -> bool {
        i.format == Format::Sopc
            || i.name.contains("_SAVEEXEC_")
            || i.name.contains("_WREXEC_")
            || matches!(
                i.name,
                "S_AND_B32" | "S_OR_B32" | "S_XOR_B32" | "S_ANDN2_B32" | "S_ORN2_B32" | "S_NAND_B32" | "S_NOR_B32" | "S_XNOR_B32" | "S_LSHL_B32" | "S_LSHR_B32" | "S_ASHR_I32" | "S_BFE_U32" | "S_BFE_I32" | "S_ADD_U32" | "S_SUB_U32" | "S_ADDC_U32" | "S_SUBB_U32" | "S_ADD_I32" | "S_SUB_I32" | "S_MIN_U32" | "S_MAX_U32" | "S_MIN_I32" | "S_MAX_I32" | "S_LSHL1_ADD_U32" | "S_LSHL2_ADD_U32" | "S_LSHL3_ADD_U32" | "S_LSHL4_ADD_U32" | "S_NOT_B32" | "S_BCNT1_I32_B32" | "S_ABS_I32" | "S_AND_B64" | "S_OR_B64" | "S_XOR_B64" | "S_ANDN2_B64" | "S_ORN2_B64" | "S_NAND_B64" | "S_NOR_B64" | "S_XNOR_B64" | "S_NOT_B64"
            )
    };
    let keeps = |i: &Instr| -> bool {
        match i.format {
            Format::Smem | Format::Vop1 | Format::Vop2 | Format::Vopc | Format::Vop3a | Format::Vop3b | Format::Vop3p | Format::Vintrp | Format::Ds | Format::Mtbuf | Format::Mubuf | Format::Mimg | Format::Flat | Format::Global | Format::Scratch | Format::Exp => true,
            _ => matches!(i.name, "S_MOV_B32" | "S_MOV_B64" | "S_MOVK_I32" | "S_NOP" | "S_WAITCNT" | "S_WAITCNT_DEPCTR" | "S_WAITCNT_VSCNT" | "S_WAITCNT_VMCNT" | "S_WAITCNT_EXPCNT" | "S_WAITCNT_LGKMCNT" | "S_CLAUSE" | "S_INST_PREFETCH" | "S_SETPRIO" | "S_PACK_LL_B32_B16" | "S_PACK_LH_B32_B16" | "S_PACK_HH_B32_B16" | "S_BFM_B32" | "S_MUL_I32" | "S_MUL_HI_U32" | "S_MUL_HI_I32" | "S_BREV_B32" | "S_FF1_I32_B32" | "S_FLBIT_I32_B32" | "S_SEXT_I32_I8" | "S_SEXT_I32_I16"),
        }
    };
    let mut live = std::collections::HashSet::new();
    for (k, i) in code.iter().enumerate() {
        if !matches!(i.format, Format::Sop2 | Format::Sop1) {
            continue;
        }
        let mut read = false;
        let mut seen = std::collections::HashSet::new();
        let mut todo = vec![k + 1];
        while let Some(j) = todo.pop() {
            if read || j >= code.len() || !seen.insert(j) {
                continue;
            }
            if seen.len() > 256 {
                read = true;
                break;
            }
            let c = &code[j];
            if reads(c) {
                read = true;
            } else if writes(c) || c.name == "S_ENDPGM" {
            } else if c.name == "S_BRANCH" {
                match branch_target(index, c) {
                    Some(t) => todo.push(t),
                    None => read = true,
                }
            } else if matches!(c.name, "S_CBRANCH_VCCZ" | "S_CBRANCH_VCCNZ" | "S_CBRANCH_EXECZ" | "S_CBRANCH_EXECNZ") {
                match branch_target(index, c) {
                    Some(t) => {
                        todo.push(t);
                        todo.push(j + 1);
                    }
                    None => read = true,
                }
            } else if keeps(c) {
                todo.push(j + 1);
            } else {
                read = true;
            }
        }
        if read {
            live.insert(i.at);
        }
    }
    live
}

fn emit(tx: Tx) -> Translation {
    let mut decl = String::new();
    for (k, r) in tx.resources.iter().enumerate() {
        let idx = format!("bb_index[{}][{}]", k / 4, k % 4);
        if r.is_dynamic() {
            continue;
        }
        let coherent = if tx.device_store_fence && r.is_uav() { "globallycoherent " } else { "" };
        let _ = match r {
            Resource::TableWords { .. } => writeln!(decl, "    ByteAddressBuffer r{k} = ResourceDescriptorHeap[{idx}]; // bb_words: a descriptor's console dwords"),
            Resource::RootAccelStruct { .. } | Resource::TableAccelStruct { .. } => writeln!(decl, "    RaytracingAccelerationStructure r{k} = ResourceDescriptorHeap[{idx}]; // bb_as: the PC structure for the console TLAS (h59.rs)"),
            Resource::TableRwBuffer { .. } | Resource::TableRwTyped { .. } | Resource::RootRwBuffer { .. } => writeln!(decl, "    {coherent}RWByteAddressBuffer r{k} = ResourceDescriptorHeap[{idx}];"),
            Resource::TableTyped { .. } => writeln!(decl, "    ByteAddressBuffer r{k} = ResourceDescriptorHeap[{idx}];"),
            Resource::TableBuffer { .. } | Resource::VertexBuffer { .. } | Resource::RootBuffer { .. } => writeln!(decl, "    ByteAddressBuffer r{k} = ResourceDescriptorHeap[{idx}];"),
            Resource::TableTexture { dim, .. } => {
                let shape = match dim { 0 => "1D", 2 => "3D", 3 => "CubeArray", 4 => "1DArray", 5 => "2DArray", _ => "2D" };
                writeln!(decl, "    Texture{shape}<float4> r{k} = ResourceDescriptorHeap[{idx}];")
            }
            Resource::TableTextureGather { .. } => writeln!(decl, "    Texture2D<float4> r{k} = ResourceDescriptorHeap[{idx}];"),
            Resource::StaticSampler(_) | Resource::TableSampler { .. } => writeln!(decl, "    SamplerState r{k} = SamplerDescriptorHeap[{idx}];"),
            Resource::StaticSamplerCmp(_) | Resource::TableSamplerCmp { .. } => writeln!(decl, "    SamplerComparisonState r{k} = SamplerDescriptorHeap[{idx}];"),
            Resource::TableImage { dim, uav, .. } => {
                let shape = match dim { 0 => "1D", 1 => "2D", 2 => "3D", 3 => "Cube", 4 => "1DArray", _ => "2DArray" };
                writeln!(decl, "    {coherent}{}Texture{shape}<float4> r{k} = ResourceDescriptorHeap[{idx}];", if *uav { "RW" } else { "" })
            }
            Resource::TableImageAtomic { dim, wide, .. } => {
                let shape = match dim { 0 => "1D", 1 => "2D", 2 => "3D", 4 => "1DArray", _ => "2DArray" };
                writeln!(decl, "    {coherent}RWTexture{shape}<{}> r{k} = ResourceDescriptorHeap[{idx}];", if *wide { "uint64_t" } else { "uint" })
            }
        };
    }
    let mut regs: String = (0..tx.vgprs).map(|n| format!("    uint v{n} = 0u;
")).collect();
    regs.push_str(&(0..tx.sgprs_used.max(3)).map(|n| format!("    uint s{n} = 0u;
")).collect::<String>());
    regs.push_str(&(0..tx.h23.made).map(|n| format!("    uint hu{n} = 0u;
")).collect::<String>());
    regs.push_str("    uint scc = 0u;
");
    regs.push_str(&tx.h30.hlsl());
    regs.push_str(&tx.h43.hlsl(&tx.body));
    let mut named = vec![false; tx.masks.len()];
    let b = tx.body.as_bytes();
    for (k, _) in tx.body.match_indices("lm") {
        if k > 0 && (b[k - 1].is_ascii_alphanumeric() || b[k - 1] == b'_') {
            continue;
        }
        let digits: String = tx.body[k + 2..].chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<usize>() {
            if n < named.len() {
                named[n] = true;
            }
        }
    }
    regs.push_str(&(0..tx.masks.len()).filter(|n| named[*n]).map(|n| format!("    bool lm{n} = false;\n")).collect::<String>());
    regs.push_str("    bool bb_ex = true;\n");
    regs.push_str(&tx.h4.decl());
    let attributes: Vec<u32> = match tx.stage {
        Stage::Compute => Vec::new(),
        Stage::Vertex | Stage::Mesh => tx.params.keys().copied().collect(),
        Stage::Pixel => {
            let mut all: Vec<u32> = tx.linear.keys().chain(tx.flat.keys()).chain(tx.halves.iter()).copied().collect();
            all.sort();
            all.dedup();
            all
        }
    };
    let ngg = ngg::out(&tx);
    Translation {
        linear: tx.linear.keys().copied().collect(),
        flat: tx.flat.keys().copied().collect(),
        ngg,
        stage: tx.stage,
        user_dwords: tx.user_dwords,
        resources: tx.resources,
        exprs: tx.exprs,
        attributes,
        targets: tx.targets.keys().copied().collect(),
        decl,
        regs,
        body: predication::coalesce(&tx.body),
        position: tx.position,
        params: tx.params,
        outputs: tx.targets,
        numthreads: tx.numthreads,
        tid_count: tx.tid_count,
        halves: tx.halves,
        sys: tx.sys,
        lds_dwords: if tx.lds_used { tx.lds_bytes / 4 } else { 0 },
        desc_words: tx.desc_words,
        word_reads: tx.word_reads,
        runs: tx.runs.len() as u32,
        wave_lanes: tx.wave_lanes,
        device_store_fence: tx.device_store_fence,
    }
}

fn hlsl_type(r: &Resource) -> String {
    let tex = |dim: u32| match dim { 0 => "1D", 2 => "3D", 3 => "Cube", 4 => "1DArray", 5 => "2DArray", _ => "2D" };
    match r {
        Resource::TableRwBuffer { .. } | Resource::TableRwTyped { .. } | Resource::RootRwBuffer { .. } => "RWByteAddressBuffer".into(),
        Resource::TableTyped { .. } | Resource::TableBuffer { .. } | Resource::VertexBuffer { .. } | Resource::RootBuffer { .. } | Resource::TableWords { .. } => "ByteAddressBuffer".into(),
        Resource::TableTexture { dim, .. } => format!("Texture{}<float4>", if *dim == 3 { "CubeArray" } else { tex(*dim) }),
        Resource::TableTextureGather { .. } => "Texture2D<float4>".into(),
        Resource::StaticSampler(_) | Resource::TableSampler { .. } => "SamplerState".into(),
        Resource::StaticSamplerCmp(_) | Resource::TableSamplerCmp { .. } => "SamplerComparisonState".into(),
        Resource::TableImage { dim, uav, .. } => format!("{}Texture{}<float4>", if *uav { "RW" } else { "" }, tex(*dim)),
        Resource::TableImageAtomic { dim, wide, .. } => format!("RWTexture{}<{}>", tex(*dim), if *wide { "uint64_t" } else { "uint" }),
        Resource::RootAccelStruct { .. } | Resource::TableAccelStruct { .. } => "RaytracingAccelerationStructure".into(),
    }
}

impl Translation {
    pub fn dynamic(&self) -> bool {
        self.runs > 0
    }

    fn has_dynamic_buffers(&self) -> bool {
        self.dynamic()
            && self.resources.iter().any(|r| {
                r.is_dynamic()
                    && matches!(
                        r,
                        Resource::TableBuffer { .. }
                            | Resource::TableRwBuffer { .. }
                            | Resource::TableTyped { .. }
                            | Resource::TableRwTyped { .. }
                    )
            })
    }

    fn dynamic_hlsl(&self) -> String {
        let mut h = String::new();
        for n in 0..self.runs {
            let _ = writeln!(h, "static uint bb_dyn{n};\nstatic uint bb_dynh{n};");
        }
        let _ = writeln!(h, "uint bb_slot(uint lo, uint hi, uint t, uint none) {{ uint4 m = bb_heap[t]; uint o = lo - m.x; uint sh = t == 0u ? 5u : 4u; if (hi != 0u || lo < m.x || (o >> sh) >= m.y) return none; if (t != 0u) return m.z + (o >> 4); ByteAddressBuffer pt = ResourceDescriptorHeap[m.w]; uint b = pt.Load((o >> 16) << 2); return b == 0xFFFFFFFFu ? none : b + ((o & 0xFFFFu) >> 5); }}");
        let dyn_bufs = self.has_dynamic_buffers();
        if dyn_bufs {
            let _ = writeln!(h, "uint bb_meta(uint s) {{ ByteAddressBuffer mt = ResourceDescriptorHeap[bb_heap[1].w]; uint first = mt.Load(0); uint count = mt.Load(4); uint q = s - first; if (s < first || q >= count) return 0u; return mt.Load(16u + (q << 3)); }}");
            let _ = writeln!(h, "uint bb_meta_size(uint s) {{ ByteAddressBuffer mt = ResourceDescriptorHeap[bb_heap[1].w]; uint first = mt.Load(0); uint count = mt.Load(4); uint q = s - first; if (s < first || q >= count) return 0u; return mt.Load(20u + (q << 3)); }}");
        }
        let mut buf_cases = String::new();
        let mut size_cases = String::new();
        for (k, r) in self.resources.iter().enumerate() {
            let Some(Some((Src::Run(n), _))) = r.table_index() else { continue };
            let off = match r {
                Resource::TableBuffer { offset, .. }
                | Resource::TableTexture { offset, .. }
                | Resource::TableImage { offset, .. }
                | Resource::TableSampler { offset, .. }
                | Resource::TableSamplerCmp { offset, .. }
                | Resource::TableRwBuffer { offset, .. }
                | Resource::TableTyped { offset, .. }
                | Resource::TableRwTyped { offset, .. }
                | Resource::TableImageAtomic { offset, .. }
                | Resource::TableWords { offset, .. } => *offset,
                _ => continue,
            };
            if let Resource::TableWords { .. } = r {
                h.push_str(&h37::words_hlsl(k, *n, off));
                continue;
            }

            let (heap, t) = if r.is_sampler() { ("SamplerDescriptorHeap", 1) } else { ("ResourceDescriptorHeap", 0) };
            let none = format!("bb_index[{}][{}]", k / 4, k % 4);
            let _ = writeln!(h, "uint bb_rs{k}() {{ uint a = bb_dyn{n} + {off}u; return bb_slot(a, bb_dynh{n} + (a < bb_dyn{n} ? 1u : 0u), {t}u, {none}); }}");
            let resource_type = hlsl_type(r);
            if self.device_store_fence && r.is_uav() {
                let _ = writeln!(h, "{resource_type} bb_rf{k}() {{ globallycoherent {resource_type} resource = {heap}[NonUniformResourceIndex(bb_rs{k}())]; return resource; }}");
            } else {
                let _ = writeln!(h, "{resource_type} bb_rf{k}() {{ return {heap}[NonUniformResourceIndex(bb_rs{k}())]; }}");
            }
            let _ = writeln!(h, "#define r{k} bb_rf{k}()");
            if matches!(r, Resource::TableBuffer { .. } | Resource::TableRwBuffer { .. } | Resource::TableTyped { .. } | Resource::TableRwTyped { .. }) {
                let _ = writeln!(buf_cases, "    case {k}u: return bb_meta(bb_rs{k}());");
                let _ = writeln!(size_cases, "    case {k}u: return bb_meta_size(bb_rs{k}());");
            }
        }
        if dyn_bufs {
            let _ = writeln!(h, "uint bb_word(uint r) {{\n    switch (r) {{\n{buf_cases}    default: return bb_strides[r >> 2][r & 3];\n    }}\n}}");
            let _ = writeln!(h, "uint bb_rsize(uint r) {{\n    switch (r) {{\n{size_cases}    default: return 0xFFFFFFFFu;\n    }}\n}}");
            if view_offsets_on() {
                let _ = writeln!(h, "uint bb_stride(uint r) {{ return bb_word(r) & 0xFFFFFFu; }}");
                let _ = writeln!(h, "uint bb_at(uint r, uint a) {{ return min(a, 0xFFFFFFE0u) + (bb_word(r) >> 24); }}");
            } else {
                let _ = writeln!(h, "uint bb_stride(uint r) {{ return bb_word(r) & 0xFFFFFFu; }}");
            }
        }
        h
    }
}

impl Translation {
    pub fn numthreads(&self) -> [u32; 3] {
        self.numthreads
    }

    pub fn format_bindings(&self) -> Vec<usize> {
        self.resources.iter().enumerate().filter_map(|(k, r)| {
            (!r.is_dynamic() && matches!(r, Resource::TableTyped { .. } | Resource::TableRwTyped { .. })).then_some(k)
        }).collect()
    }

    pub fn specialize_formats(&self, formats: &[(usize, u32)]) -> Result<String, Error> {
        if self.stage != Stage::Compute || formats.iter().map(|(k, _)| *k).collect::<Vec<_>>() != self.format_bindings() {
            return err("compute format constants do not match the shader's static typed bindings".into());
        }
        let mut h = self.hlsl(0);
        for &(k, f) in formats {
            let null_read = f == 0 && matches!(self.resources[k], Resource::TableTyped { .. });
            if (!null_read && !typed_format_ok(f)) || matches!(self.resources[k], Resource::TableRwTyped { stores, .. } if !typed_store_ok(f, stores)) {
                return err(format!("compute format {f} is not supported by resource {k}"));
            }
            h = h.replace(&format!("bb_stride({k}) >> 16"), &format!("{f}u"));
        }
        Ok(h)
    }

    pub fn table_rows(&self) -> (u32, u32) {
        ((self.resources.len() as u32).div_ceil(4).max(1), self.user_dwords.div_ceil(4).max(1))
    }

    pub fn writes_depth_or_stencil(&self) -> bool {
        self.sys.depth.is_some() || self.sys.stencil.is_some()
    }

    pub fn writes_system_values(&self) -> bool {
        let s = &self.sys;
        !s.clip.is_empty() || !s.cull.is_empty() || s.layer.is_some() || s.viewport.is_some()
    }

    fn sys_fields(&self) -> String {
        let mut h = String::new();
        for (name, sem, v) in [("bb_clip", "SV_ClipDistance", &self.sys.clip), ("bb_cull", "SV_CullDistance", &self.sys.cull)] {
            for (g, part) in v.chunks(4).enumerate() {
                let ty = if part.len() == 1 { "float".to_string() } else { format!("float{}", part.len()) };
                let _ = writeln!(h, "    {ty} {name}{g} : {sem}{g};");
            }
        }
        if self.sys.layer.is_some() {
            let _ = writeln!(h, "    uint bb_layer : SV_RenderTargetArrayIndex;");
        }
        if self.sys.viewport.is_some() {
            let _ = writeln!(h, "    uint bb_viewport : SV_ViewportArrayIndex;");
        }
        if let Some((_, sem)) = &self.sys.depth {
            let _ = writeln!(h, "    float bb_depth : {sem};");
        }
        if self.sys.stencil.is_some() {
            let _ = writeln!(h, "    uint bb_stencil : SV_StencilRef;");
        }
        h
    }

    fn sys_assign(&self) -> String {
        let mut h = String::new();
        for (name, v) in [("bb_clip", &self.sys.clip), ("bb_cull", &self.sys.cull)] {
            for (g, part) in v.chunks(4).enumerate() {
                let e = if part.len() == 1 { part[0].clone() } else { format!("float{}({})", part.len(), part.join(", ")) };
                let _ = writeln!(h, "    o.{name}{g} = {e};");
            }
        }
        if let Some(e) = &self.sys.layer {
            let _ = writeln!(h, "    o.bb_layer = {e};");
        }
        if let Some(e) = &self.sys.viewport {
            let _ = writeln!(h, "    o.bb_viewport = {e};");
        }
        if let Some((e, _)) = &self.sys.depth {
            let _ = writeln!(h, "    o.bb_depth = {e};");
        }
        if let Some(e) = &self.sys.stencil {
            let _ = writeln!(h, "    o.bb_stencil = {e};");
        }
        h
    }

    pub fn halves(&self) -> Vec<u32> {
        self.halves.iter().copied().collect()
    }

    pub fn hlsl(&self, count: u32) -> String {
        let own = self.halves();
        self.hlsl_with(count, &own)
    }

    pub fn hlsl_with(&self, count: u32, halves: &[u32]) -> String {
        let mut h = String::new();
        let _ = writeln!(h, "// Translated by Blackbebe from RDNA 2 machine code (bb-shader).");
        let reg = if self.stage == Stage::Pixel { 1 } else { 0 };
        let (rr, ur) = self.table_rows();
        let heap_rows = if self.dynamic() { " uint4 bb_heap[2];" } else { "" };
        let _ = writeln!(h, "cbuffer BbDraw : register(b{reg}, space99) {{ uint4 bb_index[{rr}]; uint4 bb_strides[{rr}]; uint4 bb_user_data[{ur}]; uint bb_base_vertex; uint bb_base_instance;{heap_rows} }};");
        let _ = writeln!(h, "uint bb_user(uint k) {{ return bb_user_data[k >> 2][k & 3]; }}");
        if !self.has_dynamic_buffers() {
            if view_offsets_on() {
                h.push_str(VIEW_OFFSET_HLSL);
            } else {
                let _ = writeln!(h, "uint bb_stride(uint r) {{ return bb_strides[r >> 2][r & 3]; }}");
            }
        }
        let _ = writeln!(h, "uint bb_bfe(uint x, uint o, uint w) {{ return w == 0u ? 0u : (w >= 32u ? x >> o : (x >> o) & ((1u << w) - 1u)); }}");
        if self.body.contains("bb_loop_cut") {
            let _ = writeln!(h, "#ifndef BB_ID\n#define BB_ID 0u\n#endif");
            let _ = writeln!(h, "void bb_loop_cut() {{ RWByteAddressBuffer d = ResourceDescriptorHeap[15]; uint o; d.InterlockedAdd(0u, 1u, o); d.Store(4u, BB_ID); uint k = 8u + (BB_ID % 31u) * 8u; d.Store(k, BB_ID); d.InterlockedAdd(k + 4u, 1u, o); }}");
        }
        let _ = writeln!(h, "uint bb_f16_rtz(float x) {{ uint h = f32tof16(x) & 0xFFFFu; float r = f16tof32(h); if (!isnan(x) && abs(r) > abs(x)) h -= 1u; return h; }}");
        let _ = writeln!(h, "uint bb_pkrtz(float a, float b) {{ return bb_f16_rtz(a) | (bb_f16_rtz(b) << 16); }}");
        if self.body.contains("bb_sload(") || self.body.contains("bb_size(") {
            h.push_str("uint bb_size(ByteAddressBuffer b) { uint n; b.GetDimensions(n); return n; }\nuint bb_sload(ByteAddressBuffer b, uint a, uint previous) { uint n = bb_size(b); if (n < 4u || a > n - 4u) return previous; return b.Load(a); }\n");
            h.push_str("uint bb_size(RWByteAddressBuffer b) { uint n; b.GetDimensions(n); return n; }\nuint bb_sload(RWByteAddressBuffer b, uint a, uint previous) { uint n = bb_size(b); if (n < 4u || a > n - 4u) return previous; return b.Load(a); }\n");
        }
        if self.body.contains("bb_cube_dir(") {
            let _ = writeln!(h, "float3 bb_cube_dir(float3 stf) {{ float a = 2.0f * (stf.x - 1.5f), b = 2.0f * (stf.y - 1.5f); uint f = uint(floor(stf.z)) % 6u; if (f == 0u) return float3(1.0f, -b, -a); if (f == 1u) return float3(-1.0f, -b, a); if (f == 2u) return float3(a, 1.0f, b); if (f == 3u) return float3(a, -1.0f, -b); if (f == 4u) return float3(a, -b, 1.0f); return float3(-a, -b, -1.0f); }}");
        }
        if self.body.contains("bb_fma16(") {
            let _ = writeln!(h, "{}", h10::FMA16_HLSL);
        }
        if self.body.contains("bb_exp16(") {
            let _ = writeln!(h, "{}", h46::exp16_hlsl());
        } else if self.body.contains("bb_f16_rne(") {
            let _ = writeln!(h, "{}", h46::F16_RNE_HLSL);
        }
        if self.body.contains("bb_pknorm") {
            let _ = writeln!(h, "uint bb_norm16(uint b, uint k) {{ uint e = (b >> 23) & 0xFFu, s = 150u - e; if (e == 255u && (b & 0x7FFFFFu) != 0u) return 0u; if (e >= 127u) return k; if (e == 0u || s > 63u) return 0u; uint64_t X = uint64_t((b & 0x7FFFFFu) | 0x800000u) * uint64_t(k); return uint((X + (uint64_t(1) << (s - 1u))) >> s); }}");
            let _ = writeln!(h, "uint bb_pknorm_u16(float x) {{ uint b = asuint(x); return (b >> 31) != 0u ? 0u : bb_norm16(b, 65535u); }}");
            let _ = writeln!(h, "uint bb_pknorm_i16(float x) {{ uint b = asuint(x), r = bb_norm16(b & 0x7FFFFFFFu, 32767u); return ((b >> 31) != 0u ? 0u - r : r) & 0xFFFFu; }}");
        }
        if self.body.contains("bb_h16(") {
            h.push_str(h4::H16_HLSL);
        }
        let _ = writeln!(h, "bool bb_class32(uint u, uint m) {{ uint e = (u >> 23) & 0xFFu, f = u & 0x7FFFFFu, s = u >> 31; uint c = e == 255u ? (f != 0u ? ((f & 0x400000u) != 0u ? 1u : 0u) : (s != 0u ? 2u : 9u)) : (e == 0u ? (f == 0u ? (s != 0u ? 5u : 6u) : (s != 0u ? 4u : 7u)) : (s != 0u ? 3u : 8u)); return ((m >> c) & 1u) != 0u; }}");
        let _ = writeln!(h, "bool bb_class16(uint u, uint m) {{ uint e = (u >> 10) & 0x1Fu, f = u & 0x3FFu, s = (u >> 15) & 1u; uint c = e == 31u ? (f != 0u ? ((f & 0x200u) != 0u ? 1u : 0u) : (s != 0u ? 2u : 9u)) : (e == 0u ? (f == 0u ? (s != 0u ? 5u : 6u) : (s != 0u ? 4u : 7u)) : (s != 0u ? 3u : 8u)); return ((m >> c) & 1u) != 0u; }}");
        let _ = writeln!(h, "uint bb_qperm(uint x, uint4 p) {{ uint a = QuadReadLaneAt(x, 0u), b = QuadReadLaneAt(x, 1u), c = QuadReadLaneAt(x, 2u), d = QuadReadLaneAt(x, 3u); uint q = p[WaveGetLaneIndex() & 3u]; return q == 0u ? a : (q == 1u ? b : (q == 2u ? c : d)); }}");
        let _ = writeln!(h, "bool bb_quad_any(bool b) {{ uint u = b ? 1u : 0u; return (u | QuadReadAcrossX(u) | QuadReadAcrossY(u) | QuadReadAcrossDiagonal(u)) != 0u; }}");
        let _ = writeln!(h, "uint bb_bfe_i(uint x, uint o, uint w) {{ return w == 0u ? 0u : uint(int(x << (32u - min(w + o, 32u))) >> (32u - min(w, 32u))); }}");
        let _ = writeln!(h, "uint bb_bits(ByteAddressBuffer b, uint a, uint n) {{ uint w = b.Load(a & ~3u) >> ((a & 3u) * 8u); if (n < 32u && (a & 3u) * 8u + n > 32u) w |= b.Load((a & ~3u) + 4u) << (32u - (a & 3u) * 8u); return n == 32u ? w : (w & ((1u << n) - 1u)); }}");
        if self.dynamic() {
            h.push_str(&self.dynamic_hlsl());
        }
        if self.resources.iter().any(|r| matches!(r, Resource::TableTyped { .. })) {
            h.push_str(&typed_hlsl());
        }
        if self.resources.iter().any(|r| matches!(r, Resource::TableRwTyped { .. } | Resource::TableRwBuffer { .. } | Resource::RootRwBuffer { .. })) {
            h.push_str("uint bb_bits(RWByteAddressBuffer b, uint a, uint n) { uint w = b.Load(a & ~3u) >> ((a & 3u) * 8u); if (n < 32u && (a & 3u) * 8u + n > 32u) w |= b.Load((a & ~3u) + 4u) << (32u - (a & 3u) * 8u); return n == 32u ? w : (w & ((1u << n) - 1u)); }\n");
        }
        if self.resources.iter().any(|r| matches!(r, Resource::TableRwTyped { .. })) {
            h.push_str(&typed_rw_hlsl());
        }
        let io = |h: &mut String, name: &str| {
            let _ = writeln!(h, "struct {name} {{
    float4 pos : SV_Position;");
            for a in 0..count {
                let _ = writeln!(h, "    float4 a{a} : A{a};
    nointerpolation float4 f{a} : F{a};");
                if halves.contains(&a) {
                    let _ = writeln!(h, "    float4 l{a} : L{a};
    float4 u{a} : U{a};");
                }
            }
            let _ = writeln!(h, "}};");
        };
        match self.stage {
            Stage::Mesh => self.mesh_stage(&mut h, count, halves),
            Stage::Compute => {
                if self.lds_dwords > 0 {
                    let n = self.lds_dwords * 4;
                    let _ = writeln!(h, "groupshared uint bb_lds[{}];", self.lds_dwords);
                    let _ = writeln!(h, "bool bb_lds_ok(uint a, uint al) {{ return (a & al) == 0u && a < {n}u; }}");
                    let _ = writeln!(h, "uint bb_lds_ld(uint a) {{ return bb_lds_ok(a, 3u) ? bb_lds[a >> 2] : 0u; }}");
                    let _ = writeln!(h, "void bb_lds_st(uint a, uint v) {{ if (bb_lds_ok(a, 3u)) bb_lds[a >> 2] = v; }}");
                    let _ = writeln!(h, "uint bb_lds_ldn(uint a, uint n) {{ return bb_lds_ok(a, n / 8u - 1u) ? (bb_lds[a >> 2] >> ((a & 3u) * 8u)) & ((1u << n) - 1u) : 0u; }}");
                    let _ = writeln!(h, "void bb_lds_stn(uint a, uint v, uint n) {{ if (!bb_lds_ok(a, n / 8u - 1u)) return; uint s = (a & 3u) * 8u, m = ((1u << n) - 1u) << s, o = bb_lds[a >> 2]; [loop] for (;;) {{ uint p; InterlockedCompareExchange(bb_lds[a >> 2], o, (o & ~m) | ((v << s) & m), p); if (p == o) break; o = p; }} }}");
                }
                let [x, y, z] = self.numthreads;
                let threads = x * y * z;
                let pairs = self.wave_lanes && self.body.contains("bb_x2(");
                if pairs {
                    let _ = writeln!(h, "groupshared uint bb_xw[{}];\ngroupshared uint bb_xbad;", 2 * threads.div_ceil(32));
                    let _ = writeln!(h, "uint4 bb_x2(uint g, uint a, uint b) {{ GroupMemoryBarrierWithGroupSync(); uint w = g >> 5; if (WaveIsFirstLane()) {{ bb_xw[2u * w] = a; bb_xw[2u * w + 1u] = b; }} GroupMemoryBarrierWithGroupSync(); uint p = (w & ~1u) * 2u; return uint4(bb_xw[p], bb_xw[p + 1u], bb_xw[p + 2u], bb_xw[p + 3u]); }}");
                }
                let scatter = self.wave_lanes && self.body.contains("bb_scatter(");
                let (lmap, lballot) = (self.wave_lanes && (self.body.contains("bb_pcl(") || scatter), self.wave_lanes && self.body.contains("bb_ballot("));
                if self.wave_lanes {
                    h.push_str(&wave::lane_decls(lmap, lballot));
                    if scatter {
                        h.push_str("uint bb_scatter(uint g, uint target, uint value, bool active) { uint result = 0u; [unroll] for (uint k = 0u; k < 32u; ++k) { uint lane = bb_pcl(k); uint dst = WaveReadLaneAt(target, lane); uint live = WaveReadLaneAt(active ? 1u : 0u, lane); uint src = WaveReadLaneAt(value, lane); if (live != 0u && dst == (g & 31u)) result = src; } return result; }\n");
                    }
                    h.push_str("[WaveSize(32)]\n");
                }
                let (params, quad) = h64::entry(&self.body, self.numthreads).unwrap_or_else(|| ("uint3 bb_gid : SV_GroupID, uint3 bb_tid : SV_GroupThreadID, uint bb_gidx : SV_GroupIndex".into(), String::new()));
                let _ = writeln!(h, "[numthreads({x}, {y}, {z})]\nvoid main({params}) {{\n{quad}{}{}    uint m0 = 0u;", self.decl, self.regs);
                if self.wave_lanes {
                    h.push_str(&wave::lane_prologue(lmap, lballot));
                    let bad = wave::lane_bad(threads);
                    if pairs {
                        let _ = writeln!(h, "    if (bb_gidx == 0u) bb_xbad = 0u;\n    GroupMemoryBarrierWithGroupSync();\n    if ({bad}) InterlockedOr(bb_xbad, 1u);\n    GroupMemoryBarrierWithGroupSync();\n    if (bb_xbad != 0u) return;");
                    } else {
                        let _ = writeln!(h, "    if ({bad}) return;");
                    }
                }
                for k in 0..self.tid_count {
                    let _ = writeln!(h, "    v{k} = bb_tid.{};", ['x', 'y', 'z'][k as usize]);
                }
                h.push_str(&self.body);
                let _ = writeln!(h, "}}");
            }
            Stage::Vertex => {
                io(&mut h, "VsOut");
                let extra = self.sys_fields();
                if !extra.is_empty() {
                    let cut = h.rfind("};").unwrap_or(h.len());
                    h.insert_str(cut, &extra);
                }
                let _ = writeln!(h, "VsOut main(uint vertex : SV_VertexID, uint instance : SV_InstanceID) {{
{}{}    s2 = bb_base_vertex;
    v0 = vertex;
    uint m0 = 0u;", self.decl, self.regs);
                h.push_str(&self.body);
                let _ = writeln!(h, "    VsOut o = (VsOut)0;");
                let p = self.position.clone().unwrap_or_else(|| ["0.0f".into(), "0.0f".into(), "0.0f".into(), "1.0f".into()]);
                let _ = writeln!(h, "    o.pos = float4({}, {}, {}, {});", p[0], p[1], p[2], p[3]);
                for (a, c) in &self.params {
                    if *a < count {
                        let _ = writeln!(h, "    o.a{a} = float4({}, {}, {}, {});
    o.f{a} = o.a{a};", c[0], c[1], c[2], c[3]);
                        if halves.contains(a) {
                            let lo = |k: usize| format!("f16tof32(asuint({}) & 0xFFFFu)", c[k]);
                            let hi = |k: usize| format!("f16tof32(asuint({}) >> 16)", c[k]);
                            let _ = writeln!(h, "    o.l{a} = float4({}, {}, {}, {});
    o.u{a} = float4({}, {}, {}, {});", lo(0), lo(1), lo(2), lo(3), hi(0), hi(1), hi(2), hi(3));
                        }
                    }
                }
                h.push_str(&self.sys_assign());
                let _ = writeln!(h, "    return o;
}}");
            }
            Stage::Pixel => {
                io(&mut h, "PsIn");
                if matches!(&self.sys.depth, Some((_, s)) if *s != "SV_Depth") {
                    let at = h.rfind("    float4 pos : SV_Position;").unwrap_or(0);
                    h.insert_str(at + 4, "noperspective centroid ");
                }
                let _ = writeln!(h, "struct PsOut {{");
                for t in self.outputs.keys() {
                    let _ = writeln!(h, "    float4 t{t} : SV_Target{t};");
                }
                h.push_str(&self.sys_fields());
                let face = if self.regs.contains("bb_face") { ", bool bb_face : SV_IsFrontFace" } else { "" };
                let _ = writeln!(h, "}};
PsOut main(PsIn input{face}) {{
{}{}    uint m0 = 0u;", self.decl, self.regs);
                h.push_str(&self.body);
                let _ = writeln!(h, "    PsOut o;");
                for (t, c) in &self.outputs {
                    let _ = writeln!(h, "    o.t{t} = float4({}, {}, {}, {});", c[0], c[1], c[2], c[3]);
                }
                h.push_str(&self.sys_assign());
                let _ = writeln!(h, "    return o;
}}");
            }
        }
        h
    }
}

pub fn user_layout(meta: &[u8]) -> Vec<(u8, u8)> {
    let w: Vec<u32> = meta.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    let mut out = Vec::new();
    let mut k = 4;
    while k + 5 < w.len() {
        match w[k] {
            0x41 => {
                let loc = w[k + 5];
                let (sgpr, n) = (((loc >> 8) & 0xFF) as u8, (((loc >> 16) & 0xFF) + 1) as u8);
                if sgpr >= 8 && !out.iter().any(|(s, _)| *s == sgpr) {
                    out.push((sgpr, n));
                }
                k += 8;
            }
            0x42 => k += 8,
            _ => break,
        }
    }
    out
}

#[cfg(test)]
mod expr_tests {
    use super::{Expr, Src};
    #[test]
    fn draw_time_expressions_evaluate_as_the_guide_defines() {
        let c = |v: u32| Box::new(Expr::Const(v));
        let mut leaf = |s: Src| -> Result<u32, String> { if let Src::User(k) = s { Ok(10 + k as u32) } else { Err("no".into()) } };
        let mut load = |res: u16, off: u32| -> Result<u32, String> { Ok(res as u32 * 1000 + off) };
        assert_eq!(Expr::Op("bfe_u", c(0xABCD), c(4 | 8 << 16)).eval(&mut leaf, &mut load), Ok(0xBC));
        assert_eq!(Expr::Op("bfe_i", c(0xF0), c(4 | 4 << 16)).eval(&mut leaf, &mut load), Ok(0xFFFF_FFFF));
        let first = Expr::Load { res: 0, offset: Box::new(Expr::Op("shl", Box::new(Expr::Src(Src::User(3))), c(3))) };
        let idx = Expr::Op("shl", Box::new(Expr::Op("bfe_u", Box::new(first), c(8 << 16))), c(2));
        let second = Expr::Op("shl", Box::new(Expr::Load { res: 1, offset: Box::new(idx) }), c(5));
        assert_eq!(second.eval(&mut leaf, &mut load), Ok(45312));
    }
}

#[cfg(test)]
mod nsa_tests {
    #[test]
    fn nsa_address_registers_follow_the_reference_disassembly() {
        let code: Vec<u8> = [0xF080_080Au32, 0x0044_0103, 0x0000_0016, 0xBF81_0000].iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&code).unwrap();
        assert_eq!(ins[0].name, "IMAGE_SAMPLE");
        assert_eq!(ins[0].words.len(), 3);
        let vaddr = ins[0].bits(39, 32);
        assert_eq!((super::addr_reg(&ins[0], vaddr, 0), super::addr_reg(&ins[0], vaddr, 1)), (3, 22));
    }
}

#[cfg(test)]
mod export_tests {
    use super::{Exports, Stage, translate_compute, translate_exports};

    fn code(w: &[u32]) -> Vec<crate::decode::Instr> {
        let b: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        crate::decode::decode(&b).unwrap()
    }

    fn compiles(hlsl: &str, profile: &str, name: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_test_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", profile, "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn vertex_fetch_uses_instance_rates() {
        use super::{VertexInput, Resource, translate_with_inputs};
        let c = code(&[0xBE84_2104, 0xF800_08CF, 0x0706_0504, 0xBF81_0000]);
        for step in [None, Some(0), Some(1), Some(3)] {
            let input = VertexInput { vgpr: 4, mask: 15, format: 2, slot: 2, offset: 16, instance_step: step };
            let t = translate_with_inputs(&c, &[input]).unwrap();
            assert_eq!(t.resources, vec![Resource::VertexBuffer { slot: 2 }]);
            let h = t.hlsl(0);
            let index = match step {
                None => "(vertex + bb_base_vertex)".to_string(),
                Some(0) => "bb_base_instance".to_string(),
                Some(n) => format!("(bb_base_instance + instance / {n}u)"),
            };
            assert!(h.contains(&format!("{index} * bb_stride(0) + 16u")), "{h}");
            assert!(h.contains("instance : SV_InstanceID"));
            compiles(&h, "vs_6_6", &format!("instance_{step:?}"));
        }
    }

    #[test]
    fn position_exports_follow_the_measured_vs_out_cntl() {
        let ex = |c: u32| Some(Exports { vs_out_cntl: c, z_format: 0, db_shader_control: 0x10, ps_input_ena: None });
        let t = translate_exports(Stage::Vertex, &code(&[0xF80000CF, 0x03050001, 0xF80008DF, 0x07060608, 0xBF810000]), &[], ex(0x400001)).unwrap_or_else(|e| panic!("{}", e.0));
        let h = t.hlsl(0);
        assert!(h.contains("float bb_clip0 : SV_ClipDistance0;") && h.contains("o.bb_clip0 = asfloat(v8);"), "{h}");
        compiles(&h, "vs_6_6", "clip1");
        let t = translate_exports(Stage::Vertex, &code(&[0xF80000CF, 0x03050002, 0xF80000DF, 0x07060707, 0xF80008EF, 0x08070701, 0xBF810000]), &[], ex(0x16c0001)).unwrap_or_else(|e| panic!("{}", e.0));
        let h = t.hlsl(0);
        assert!(h.contains("o.bb_layer = (asuint(asfloat(v6)) & 0xFFFFu);") && h.contains("o.bb_viewport = (asuint(asfloat(v6)) >> 16);") && h.contains("o.bb_clip0 = asfloat(v1);"), "{h}");
        compiles(&h, "vs_6_6", "rtvpclip");
        let t = translate_exports(Stage::Vertex, &code(&[0xF80000CF, 0x03050002, 0xF80008D3, 0x80800706, 0xBF810000]), &[], ex(0x1400303)).unwrap_or_else(|e| panic!("{}", e.0));
        let h = t.hlsl(0);
        assert!(h.contains("float2 bb_clip0 : SV_ClipDistance0;") && h.contains("float2 bb_cull0 : SV_CullDistance0;"), "{h}");
        compiles(&h, "vs_6_6", "clipcull");
        assert!(translate_exports(Stage::Vertex, &code(&[0xF80008DF, 0x07060608, 0xBF810000]), &[], None).is_err());
    }

    #[test]
    fn mrtz_follows_the_measured_db_shader_control() {
        let ex = |db: u32, z: u32| Some(Exports { vs_out_cntl: 0, z_format: z, db_shader_control: db, ps_input_ena: None });
        let c = code(&[0xF8000081, 0x00000001, 0xF8001C0F, 0x00000100, 0xBF810000]);
        let h = translate_exports(Stage::Pixel, &c, &[], ex(0x11, 1)).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("float bb_depth : SV_Depth;") && h.contains("o.bb_depth = asfloat(v1);"), "{h}");
        compiles(&h, "ps_6_6", "depth");
        let h = translate_exports(Stage::Pixel, &c, &[], ex(0x4011, 1)).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("SV_DepthGreaterEqual"), "{h}");
        compiles(&h, "ps_6_6", "depthge");
        assert!(translate_exports(Stage::Pixel, &code(&[0xF8000085, 0x00010002, 0xBF810000]), &[], ex(0x910, 9)).is_err());
    }


    #[test]
    fn mrtz_mask_enable_without_a_mask_channel_is_depth_and_discard() {
        if super::mrtz_mask_refused() {
            return;
        }
        let ex = |db: u32, z: u32| Some(Exports { vs_out_cntl: 0, z_format: z, db_shader_control: db, ps_input_ena: None });
        let c = code(&[0xF8001881, 0x80808001, 0xBF810000]);
        let h = translate_exports(Stage::Pixel, &c, &[], ex(0x151, 1)).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("float bb_depth : SV_Depth;") && h.contains("o.bb_depth = asfloat(v1);") && !h.contains("SV_Coverage"), "{h}");
        compiles(&h, "ps_6_6", "h16_depth");
        let h = translate_exports(Stage::Pixel, &c, &[], ex(0x4151, 1)).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("SV_DepthGreaterEqual"), "{h}");
        let c = code(&[0x7C3A0280, 0xBF880003, 0xF8001881, 0x80808001, 0xBF810000, 0xF8001890, 0x80808080, 0xBF810000]);
        let h = translate_exports(Stage::Pixel, &c, &[], ex(0x151, 1)).unwrap_or_else(|e| panic!("{}", e.0)).hlsl(0);
        assert!(h.contains("SV_Depth") && h.contains("discard"), "{h}");
        compiles(&h, "ps_6_6", "h16_kill_depth");
        assert!(translate_exports(Stage::Pixel, &code(&[0xF8000085, 0x00000001, 0xBF810000]), &[], ex(0x911, 1)).is_err());
        assert!(translate_exports(Stage::Pixel, &code(&[0xF8001885, 0x80018002, 0xBF810000]), &[], ex(0x151, 1)).is_err());
    }

    #[test]
    fn lds_is_groupshared() {
        let c = code(&[0xD8340000, 0x00000E06, 0xBF8A0000, 0xD8DC0100, 0x0E000007, 0xBF810000]);
        let t = translate_compute(&c, 1 << 15 | 1 << 11, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        let h = t.hlsl(0);
        assert!(h.contains("groupshared uint bb_lds[128];") && h.contains("bb_lds_st(l0 + 0u, v14);") && h.contains("GroupMemoryBarrierWithGroupSync();"), "{h}");
        assert!(h.contains("uint l12_0 = bb_lds_ld(l12 + 0u);") && h.contains("uint l12_1 = bb_lds_ld(l12 + 4u);"), "{h}");
        compiles(&h, "cs_6_6", "lds");
        assert!(translate_compute(&c, 1 << 11, [64, 1, 1]).is_err());
    }
}

#[cfg(test)]
mod cf_tests {
    use super::translate_compute_wave;

    const RSRC2: u32 = 8 << 1 | 1 << 7;

    fn run(words: &[u32], wave32: bool) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        let t = translate_compute_wave(&ins, RSRC2, [64, 1, 1], wave32, false).map_err(|e| e.0)?;
        Ok(t.hlsl(0))
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_cf_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn scalar_addc_consumes_and_replaces_scc_before_destination_write() {
        let w = [
            0x80048104,
            0x82050605,
            0x82058005,
            0x85078081,
            0x7e000205,
            0x7e020207,
            0xbf810000,
        ];
        let h = run(&w, true).unwrap();
        let body = h.split("void main(").nth(1).unwrap();
        let lines = [
            "scc = (t0 < bb_user(0)) ? 1u : 0u;",
            "uint sc4a = bb_user(1);",
            "uint sc4b = bb_user(2);",
            "uint sc4sum = sc4a + sc4b;",
            "uint sc4 = sc4sum + scc;",
            "scc = (sc4sum < sc4a || sc4 < sc4sum) ? 1u : 0u;",
            "s5 = sc4;",
            "uint sc8a = s5;",
            "uint sc8b = 0u;",
            "uint sc8sum = sc8a + sc8b;",
            "uint sc8 = sc8sum + scc;",
            "scc = (sc8sum < sc8a || sc8 < sc8sum) ? 1u : 0u;",
            "s5 = sc8;",
            "scc != 0u ? 1u : 0u",
        ];
        let mut tail = body;
        for line in lines {
            tail = tail.split_once(line).unwrap_or_else(|| panic!("missing {line}: {body}")).1;
        }
        compiles("scalar_addc", &h);
    }

    #[test]
    fn divergent_loop_with_exec_carried_in_a_register() {
        let w = [
            0xbe9a047e,
            0x7d280004,
            0xbf880007,
            0xbe9c047e,
            0xbefe041c,
            0x4a0000ff, 0x00000400,
            0x7d260004,
            0x8a9c7e1c,
            0xbf85fffa,
            0xbefe041a,
            0xbf810000,
        ];
        let h = run(&w, false).unwrap();
        assert!(h.contains("[loop] for (;;)") && h.contains("break;"), "{h}");
        compiles("divergent_loop", &h);
    }

    #[test]
    fn divergent_loop_entered_past_its_head() {
        let w = [
            0xbe9a047e,
            0x7d280004,
            0xbf880008,
            0xbe9c047e,
            0xbf820001,
            0xbefe041c,
            0x4a0000ff, 0x00000400,
            0x7d260004,
            0x8a9c7e1c,
            0xbf85fffa,
            0xbefe041a,
            0xbf810000,
        ];
        let h = run(&w, false).unwrap();
        compiles("rotated_loop", &h);
    }

    #[test]
    fn divergent_jump_out_with_a_tail() {
        let w = [
            0xd7460000, 0x04010a08,
            0xbf018007,
            0xbf840014,
            0xbe8b0380,
            0x80100b06,
            0x9311ff10, 0x000000b0,
            0x7d860010,
            0x80131105,
            0xd4c40013, 0x00020013,
            0x8713136a,
            0xbe933c13,
            0x7e020210,
            0x8a137e13,
            0xbf840005,
            0xbefe0313,
            0x800b810b,
            0xbf09070b,
            0xbf84fff0,
            0x7e0202c1,
            0xbefe03c1,
            0xbf820001,
            0x7e0202c1,
            0x7e000301,
            0xbf810000,
        ];
        let h = run(&w, true).unwrap();
        assert!(h.contains("bb_out"), "{h}");
        compiles("jump_out_tail", &h);
    }

    #[test]
    fn jump_forward_on_no_lane_of_a_mask() {
        let w = [
            0xbe88047e,
            0x7d280004,
            0xbf880008,
            0xbe8e047e,
            0x7d2a0080,
            0x8a8e7e0e,
            0x8a887e08,
            0xbf840004,
            0xbefe040e,
            0x4a0000ff, 0x00000400,
            0x8afe7e08,
            0xbefe04c1,
            0xbf810000,
        ];
        let h = run(&w, false).unwrap();
        compiles("jump_forward", &h);
    }

    #[test]
    fn uniform_test_under_a_mask_with_an_else_part() {
        let w = [
            0x7d280004,
            0xd40d006a, 0x00000a04,
            0xbf860003,
            0x4a0000ff, 0x00000400,
            0xbf820002,
            0x4a0000ff, 0x00000800,
            0xbefe04c1,
            0xbf810000,
        ];
        let h = run(&w, false).unwrap();
        compiles("uniform_test_else", &h);
    }

    #[test]
    fn byte_permute_keeps_operand_order_and_all_selector_classes() {
        let w = [
            0x7e0202ff, 0x06f48281, 0x7e0402ff, 0x8e7c6503,
            0xd7440003, 0x04020501, 0xbf810000,
        ];
        let h = run(&w, true).unwrap();
        assert!(h.contains("bs16 < 4u ? v2 : v1"), "{h}");
        assert!(h.contains("bs16 < 10u ? v2 : v1") && h.contains("15u + (bs16 & 1u) * 16u"), "{h}");
        assert!(h.contains("bs16 == 12u ? 0u : 255u") && h.contains("v3 = bp16;"), "{h}");
        let mut bad = w;
        bad[4] |= 1 << 15;
        assert!(run(&bad, true).unwrap_err().contains("nonzero modifiers"));
        compiles("byte_permute", &h);
    }

    #[test]
    fn wave64_scc_copy_changes_vcc_lo_without_clobbering_hi() {
        let w = [
            0xbeeb0385, 0xbf000504, 0xbeea03fd, 0xbf01806a,
            0x7e0002fd, 0x7e02026b, 0xbf810000,
        ];
        let h = run(&w, false).unwrap();
        assert!(h.contains("s106 = scc;") && h.contains("int(s106)") && h.contains("v1 = 5u;"), "{h}");
        compiles("wave64_vcc_lo_scc", &h);
    }

    #[test]
    fn wave64_scc_copy_changes_vcc_hi_without_clobbering_lo() {
        let w = [
            0xbeea0385, 0xbf000504, 0xbeeb03fd, 0xbf01806b,
            0x7e00026a, 0x7e02026b, 0xbf810000,
        ];
        let h = run(&w, false).unwrap();
        assert!(h.contains("s107 = scc;") && h.contains("int(s107)") && h.contains("v0 = 5u;"), "{h}");
        compiles("wave64_vcc_hi_scc", &h);
    }

    #[test]
    fn inner_loop_exit_breaks_outer_without_executing_either_tail() {
        let w = [
            0xbe880380, 0x80088108, 0xbe890380, 0x80098109,
            0xbf000408, 0xbf850006, 0xbf000509, 0xbf84fffb,
            0x7e000209, 0xbf000608, 0xbf84fff6, 0x7e020208,
            0x7e040209, 0xbf810000,
        ];
        let h = run(&w, true).unwrap();
        let outward = h.find("if (bb_out7_").expect(&h);
        let rest = &h[outward..];
        assert!(rest.starts_with("if (bb_out7_") && rest.contains(" != 0u) {"), "{h}");
        let propagated_break = rest.find("break;").unwrap();
        let inner_tail = rest.find("v0 = ").unwrap();
        let outer_normal = rest.find("v1 = ").unwrap();
        let common = rest.find("v2 = ").unwrap();
        assert!(propagated_break < inner_tail && inner_tail < outer_normal && outer_normal < common, "{h}");
        compiles("nested_outward_break", &h);
    }

    #[test]
    fn uniform_then_jump_can_rejoin_after_the_inferred_else_tail() {
        let w = [
            0xbf000504, 0xbf850003, 0x7e000281, 0xbf820004,
            0xbf820002, 0x7e000282, 0x7e020283, 0x7e040284,
            0x7e060285, 0xbf810000,
        ];
        let h = run(&w, true).unwrap();
        assert!(h.contains("if (scc == 0u) {\n    v0 = 1u;\n    } else {\n    v0 = 2u;\n    v1 = 3u;\n    v2 = 4u;\n    }\n    v3 = 5u;"), "{h}");
        compiles("else_tail_then_join", &h);
    }

    #[test]
    fn loop_left_to_two_places() {
        let w = [
            0xbe890380,
            0x80098109,
            0xbf000409,
            0xbf850003,
            0xbf0a0905,
            0xbf850002,
            0xbf82fffa,
            0x7e000281,
            0x7e020300,
            0xbf810000,
        ];
        let h = run(&w, false).unwrap();
        assert!(h.contains("== 0u) {"), "{h}");
        compiles("two_ways_out", &h);
    }

    #[test]
    fn wave_level_branch_is_refused() {
        let w = [
            0x7d080004,
            0xbf860002,
            0x4a0000ff, 0x00000400,
            0xbf810000,
        ];
        let h = run(&w, false).unwrap();
        assert!(h.contains("bb_x2("), "{h}");
        let bytes: Vec<u8> = w.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).unwrap();
        let e = translate_compute_wave(&ins, RSRC2, [128, 1, 1], false, false).map(|_| ()).unwrap_err().0;
        assert!(e.contains("lanes outside"), "{e}");
    }
}

#[cfg(test)]
mod fold_tests {
    use super::{const_sop1, const_sop2};

    #[test]
    fn folds_follow_the_guide() {
        assert_eq!(const_sop2("S_BFM_B32", 2, 22), Some((0x00C0_0000, None)));
        assert_eq!(const_sop2("S_ADD_U32", 0xFFFF_FFFF, 1), Some((0, Some(true))));
        assert_eq!(const_sop2("S_ADD_I32", 0x7FFF_FFFF, 1), Some((0x8000_0000, Some(true))));
        assert_eq!(const_sop2("S_ADD_I32", 0xFFFF_FFFF, 1), Some((0, Some(false))));
        assert_eq!(const_sop2("S_SUB_U32", 1, 2), Some((0xFFFF_FFFF, Some(true))));
        assert_eq!(const_sop2("S_SUB_I32", 0x8000_0000, 1), Some((0x7FFF_FFFF, Some(true))));
        assert_eq!(const_sop2("S_ANDN2_B32", 0xF0, 0x30), Some((0xC0, Some(true))));
        assert_eq!(const_sop2("S_ASHR_I32", 0x8000_0000, 4), Some((0xF800_0000, Some(true))));
        assert_eq!(const_sop2("S_MIN_I32", 0xFFFF_FFFF, 1), Some((0xFFFF_FFFF, Some(true))));
        assert_eq!(const_sop2("S_BFE_U32", 0xABCD, 4 | (8 << 16)), Some((0xBC, Some(true))));
        assert_eq!(const_sop2("S_LSHL2_ADD_U32", 0x4000_0000, 1), Some((1, Some(true))));
        assert_eq!(const_sop2("S_PACK_LH_B32_B16", 0x1111_2222, 0x3333_4444), Some((0x3333_2222, None)));
        assert_eq!(const_sop1("S_BREV_B32", 1), Some((0x8000_0000, None)));
        assert_eq!(const_sop1("S_NOT_B32", 0xFFFF_FFFF), Some((0, Some(false))));
        assert_eq!(const_sop1("S_FF1_I32_B32", 0), Some((u32::MAX, None)));
        assert_eq!(const_sop1("S_FLBIT_I32_B32", 1), Some((31, None)));
        assert_eq!(const_sop1("S_SEXT_I32_I8", 0x80), Some((0xFFFF_FF80, None)));
    }
}

#[cfg(test)]
mod h3_tests {
    use super::{translate_compute_wave, typed_store_ok};

    const RSRC2: u32 = 8 << 1 | 1 << 7;

    fn run(words: &[u32], wave32: bool) -> Result<String, String> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let ins = crate::decode::decode(&bytes).map_err(|e| e.what)?;
        let t = translate_compute_wave(&ins, RSRC2, [64, 1, 1], wave32, false).map_err(|e| e.0)?;
        Ok(t.hlsl(0))
    }

    fn compiles(name: &str, hlsl: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h3_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("dxil"));
    }

    #[test]
    fn loop_entered_over_padding_with_a_jump_out() {
        let w = [
            0xd7460000, 0x04010a08,
            0xbf018007,
            0xbf840019,
            0xbe8b0380,
            0xbf820005,
            0xbf800000, 0xbf800000, 0xbf800000, 0xbf800000,
            0xbf018011,
            0xbe9103fd,
            0x80100b06,
            0x7d860010,
            0x80131005,
            0xd4c40013, 0x00020013,
            0x8713136a,
            0xbe933c13,
            0x7e020210,
            0x8a137e13,
            0xbf840005,
            0xbefe0313,
            0x800b810b,
            0xbf09070b,
            0xbf84fff0,
            0x7e0202c1,
            0xbefe03c1,
            0xbf820001,
            0x7e0202c1,
            0x7e000301,
            0xbf810000,
        ];
        let h = run(&w, true).unwrap();
        assert!(h.contains("[loop] for (;;)") && h.contains("bb_out"), "{h}");
        compiles("padding_loop", &h);
    }

    #[test]
    fn decision_inside_skipped_code_and_first_lane_read() {
        let w = [
            0xbea1037e,
            0x7da80004,
            0xbf880017,
            0xbea7037e,
            0xbea20380,
            0xbea00380,
            0x7e160c05,
            0x7e4a050b,
            0x7d0a0025,
            0x87237e6a,
            0xbefe0327,
            0xbea40723,
            0x877e7e24,
            0xbf880003,
            0x4a000081,
            0x8a277e27,
            0xbf840006,
            0xbefe0327,
            0x80228122,
            0xbf098422,
            0xbf84fff1,
            0x87237e23,
            0x88202320,
            0xbefe0321,
            0x877e7e20,
            0x7e000280,
            0xbf810000,
        ];
        let h = run(&w, true).unwrap();
        assert!(h.contains("bb_ballot(bb_ex)") && h.contains(", bb_pcl(") && !h.contains("WaveActiveBallot(") && h.contains("break;"), "{h}");
        compiles("inner_decision", &h);
    }

    #[test]
    fn decision_inside_skipped_code_that_drops_other_lanes_is_refused() {
        let w = [
            0xbea1037e,
            0x7da80004,
            0xbf880010,
            0xbea7037e,
            0xbea20380,
            0xbefe0327,
            0x7d0a0080,
            0x877e7e6a,
            0xbf880003,
            0x4a000081,
            0x87277e27,
            0xbf840005,
            0xbefe0327,
            0x80228122,
            0xbf098422,
            0xbf84fff5,
            0xbf800000,
            0xbefe0321,
            0x7e000280,
            0xbf810000,
        ];
        match run(&w, true) {
            Err(e) => assert!(e.contains("not written yet"), "{e}"),
            Ok(h) => assert!(h.contains("[WaveSize(32)]") && h.contains("WaveActiveBitOr(1u << (bb_gidx & 31u)) != 0xFFFFFFFFu") && h.contains("WaveActiveAnyTrue("), "{h}"),
        }
    }

    #[test]
    fn gather_with_offsets() {
        let w = [
            0xbe8c0304,
            0xbe8d0380,
            0xf40c0406, 0xfa000000,
            0xb0180092,
            0x92199682,
            0xbe9a04ff, 0x14000000,
            0x7e0202ff, 0x00000202,
            0x7e040d00,
            0x7e0602f0,
            0xbf8cc07f,
            0xf15c0108, 0x00c41401,
            0xbf810000,
        ];
        let h = run(&w, false).unwrap();
        assert!(h.contains("GatherRed") && h.contains("int2(int(v1 << 26u) >> 26u, int(v1 << 18u) >> 26u)"), "{h}");
        compiles("gather_o", &h);
    }

    #[test]
    fn pknorm() {
        let w = [
            0x7e020d00,
            0xd7690002, 0x00020301,
            0xd7680003, 0x00020301,
            0xbf810000,
        ];
        let h = run(&w, false).unwrap();
        assert!(h.contains("bb_pknorm_u16(") && h.contains("bb_pknorm_i16(") && h.contains("bb_norm16(b, 65535u)"), "{h}");
        compiles("pknorm", &h);
    }

    fn pknorm_ref(f: f32, signed: bool) -> u32 {
        if signed {
            let c = if (f as f64) > 1.0 { 1.0 } else if (f as f64) < -1.0 { -1.0 } else { f as f64 };
            let n = c * ((1u32 << 15) - 1) as f64;
            ((if n >= 0.0 { n + 0.5 } else { n - 0.5 }) as i32 as i16 as u16) as u32
        } else {
            let c = if (f as f64) > 1.0 { 1.0 } else if (f as f64) < 0.0 { 0.0 } else { f as f64 };
            ((c * ((1u32 << 16) - 1) as f64 + 0.5) as u32 as u16) as u32
        }
    }

    fn pknorm_hlsl(f: f32, signed: bool) -> u32 {
        let norm16 = |b: u32, k: u32| -> u32 {
            let (e, m) = ((b >> 23) & 0xFF, b & 0x7F_FFFF);
            let s = 150u32.wrapping_sub(e);
            if e == 255 && m != 0 {
                return 0;
            }
            if e >= 127 {
                return k;
            }
            if e == 0 || s > 63 {
                return 0;
            }
            let x = (m | 0x80_0000) as u64 * k as u64;
            ((x + (1u64 << (s - 1))) >> s) as u32
        };
        let b = f.to_bits();
        if signed {
            let r = norm16(b & 0x7FFF_FFFF, 32767);
            (if b >> 31 != 0 { 0u32.wrapping_sub(r) } else { r }) & 0xFFFF
        } else if b >> 31 != 0 {
            0
        } else {
            norm16(b, 65535)
        }
    }

    #[test]
    fn norm16_is_the_reference_formula() {
        let check = |f: f32| {
            if !f.is_nan() {
                for signed in [false, true] {
                    assert_eq!(pknorm_hlsl(f, signed), pknorm_ref(f, signed), "{f:e} ({:#x}) signed {signed}", f.to_bits());
                }
            }
        };
        let mut b: u64 = 0;
        while b < 1 << 32 {
            check(f32::from_bits(b as u32));
            b += 61;
        }
        for k in [65535.0f64, 32767.0] {
            for n in 0..(k as u32) {
                let t = ((n as f64 + 0.5) / k) as f32;
                for d in -2i32..=2 {
                    let f = f32::from_bits((t.to_bits() as i32 + d) as u32);
                    check(f);
                    check(-f);
                }
            }
        }
        assert_eq!(pknorm_hlsl(f32::NAN, false), 0);
        assert_eq!(pknorm_hlsl(f32::INFINITY, false), 65535);
        assert_eq!(pknorm_hlsl(f32::NEG_INFINITY, true), 0x8001);
    }

    #[test]
    fn typed_stores() {
        for (f, s) in [(42, 0x108), (42, 0x10), (42, 0x18), (42, 0x90), (41, 0x108), (43, 0x108), (57, 0x10), (57, 0x80), (2, 0x108)] {
            assert!(typed_store_ok(f, s), "{f} {s:#x}");
        }
        for (f, s) in [(12, 0x08), (57, 0x08), (57, 0x01), (36, 0x02), (12, 0x88)] {
            assert!(typed_store_ok(f, s), "{f} {s:#x}");
        }
        for (f, s) in [(62, 0x10), (62, 0x80), (62, 0x08), (62, 0x01), (50, 0x20), (30, 0x08), (30, 0x80), (57, 0x208), (12, 0x208), (42, 0x308), (42, 0x210)] {
            assert!(typed_store_ok(f, s), "{f} {s:#x}");
        }
        for (f, s) in [(62, 0x210), (62, 0x280), (62, 0x308), (62, 0x208), (30, 0x201), (30, 0x04), (50, 0x10), (43, 0x10), (43, 0x80), (10, 0x04), (10, 0x304), (10, 0x08), (14, 0x08)] {
            assert!(typed_store_ok(f, s), "{f} {s:#x}");
        }
        for (f, s) in [(61, 0x10), (63, 0x10), (64, 0x10), (28, 0x08), (41, 0x10)] {
            assert!(!typed_store_ok(f, s), "{f} {s:#x}");
        }
        for (f, s) in [(12, 0x108), (57, 0x108), (12, 0x308)] {
            assert_eq!(typed_store_ok(f, s), super::narrow_stores_saturate(), "{f} {s:#x}");
        }
    }
}

#[cfg(test)]
mod h1_tests {
    use super::{Resource, Src, translate_compute};

    fn code(w: &[u32]) -> Vec<crate::decode::Instr> {
        let b: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        crate::decode::decode(&b).unwrap()
    }

    fn compiles(hlsl: &str, name: &str) {
        let dxc = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin/10.0.26100.0/x64/dxc.exe");
        if !dxc.exists() {
            return;
        }
        let file = std::env::temp_dir().join(format!("bb_h1_{name}.hlsl"));
        std::fs::write(&file, hlsl).unwrap();
        let out = std::process::Command::new(dxc).args(["-nologo", "-T", "cs_6_6", "-E", "main", "-HV", "2021"]).arg(&file).arg("-Fo").arg(file.with_extension("dxil")).output().unwrap();
        assert!(out.status.success(), "{name}: {}\n{hlsl}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn execz_join_masks_only_the_taken_zero_wave_edge() {
        let words = [0x7daa_0080u32, 0xbf88_0002, 0xd4c5_0046, 0x0202_0080, 0x8796_467e, 0x87fe_167e, 0xbf81_0000];
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = crate::decode::decode(&bytes).unwrap();
        let t = super::compute_tx(&code, 0, [64, 1, 1], false, false, true).unwrap();
        let hlsl = t.hlsl(0);
        let (live, empty) = hlsl.split_once("} else {").unwrap();
        assert!(live.contains("&&") && live.contains("!= 0u"), "{hlsl}");
        assert!(empty.contains(" = false;") && empty.contains("scc = 0u;"), "{hlsl}");
        let mut edge = vec![0xbf84_0004u32];
        edge.extend(words);
        let bytes: Vec<_> = edge.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = crate::decode::decode(&bytes).unwrap();
        assert!(super::compute_tx(&code, 0, [64, 1, 1], false, false, true).is_err());
    }

    #[test]
    fn execz_join_refuses_a_second_entry_into_the_live_body() {
        let words = [0xbf84_0002u32, 0x7daa_0080, 0xbf88_0002, 0xd4c5_0046, 0x0202_0080, 0x8796_467e, 0x87fe_167e, 0xbf81_0000];
        let mut tx = super::new_tx(super::Stage::Compute, vec![super::S::Unknown; 128], vec![true; 256], 4);
        tx.wave_branches = true;
        tx.ex_id = Some(tx.new_mask(false));
        for (incoming, expected) in [(words[0], None), (0xbf84_0000, Some(22))] {
            let code = code(&[&[incoming], &words[1..]].concat());
            let index = code.iter().enumerate().map(|(n, i)| (i.at, n)).collect();
            tx.h4.prepare(&code, &index);
            assert_eq!(tx.execz_and_join(&code, &index, 2, 4, code.len()), expected);
        }
    }

    #[test]
    fn global_vector_root_load_keeps_the_native_address_and_view_bounds() {
        let words = [0x7e04_0204u32, 0x7e06_0205, 0xdc30_8010, 0x047d_0002, 0xbf81_0000];
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = crate::decode::decode(&bytes).unwrap();
        let t = super::translate_compute_wave(&code, 6 << 1, [32, 1, 1], true, false).unwrap();
        assert_eq!(t.resources, [super::Resource::RootBuffer { user: 0 }]);
        let hlsl = t.hlsl(0);
        assert!(hlsl.contains("uint64_t(v3) << 32") && hlsl.contains("+ uint64_t(16u)"), "{hlsl}");
        assert!(hlsl.contains("g8delta = g8va - g8base") && hlsl.contains("GetDimensions(g8bytes)") && hlsl.contains("uint64_t(g8) + 4u <= uint64_t(g8bytes)"), "{hlsl}");
    }

    #[test]
    fn global_vector_root_tracks_scheduled_copies_from_the_root_table() {
        let words = [
            0xbe82_0300u32, 0x8703_ff01, 0x0000_00ff,
            0xf408_0301, 0xfa00_0018, 0xbf8c_c07f,
            0x7e00_020c, 0x7e02_020d, 0xbe88_0304, 0xbf07_810e,
            0xdc30_8004, 0x007d_0000, 0xbf81_0000,
        ];
        let code = code(&words);
        let t = super::translate_compute_wave(&code, 6 << 1, [1, 1, 1], true, true).unwrap();
        assert_eq!(t.resources, [super::Resource::RootBuffer { user: 6 }]);
        let hlsl = t.hlsl(0);
        assert!(hlsl.contains("uint64_t(v1) << 32") && hlsl.contains("+ uint64_t(4u)"), "{hlsl}");
        assert!(hlsl.contains("bb_user(7) & 65535u") && hlsl.contains("GetDimensions("), "{hlsl}");
    }

    #[test]
    fn global_vector_root_refuses_overwritten_sources_and_carry() {
        for words in [
            vec![0x7e04_0204u32, 0x7e06_0205, 0xbe84_0306, 0xbe85_0307, 0xdc30_8010, 0x047d_0002, 0xbf81_0000],
            vec![0x7e04_0204, 0x7e06_0205, 0x7e04_0206, 0xdc30_8010, 0x047d_0002, 0xbf81_0000],
            vec![0x7e10_0204, 0x7e12_0205, 0xdc30_8000, 0x087d_0008, 0xdc30_8000, 0x0a7d_0008, 0xbf81_0000],
            vec![0x7e08_0291, 0xd70f_6a02, 0x0202_0004, 0xbeea_0480, 0xd528_6a03, 0x01a9_0005, 0xdc30_8000, 0x047d_0002, 0xbf81_0000],
        ] {
            let err = super::translate_compute_wave(&code(&words), 8 << 1, [32, 1, 1], true, false).err().unwrap().0;
            assert!(err.contains("SADDR 125 (no proven buffer address)"), "{err}");
        }
    }

    #[test]
    fn global_vector_root_store_keeps_the_carry_and_negative_offset() {
        let words = [0x7e08_0291u32, 0x7e0a_0297, 0x7e0c_029f, 0x7e0e_02aa, 0xd70f_6a02, 0x0202_0004, 0xd528_6a03, 0x01a9_0005, 0xdc78_8ff0, 0x007d_0402, 0xbf81_0000];
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let code = crate::decode::decode(&bytes).unwrap();
        let t = super::translate_compute_wave(&code, 6 << 1, [32, 1, 1], true, false).unwrap();
        assert_eq!(t.resources, [super::Resource::RootRwBuffer { user: 0 }]);
        let hlsl = t.hlsl(0);
        assert!(hlsl.contains("uint64_t(v3) << 32") && hlsl.contains("- uint64_t(16u)"), "{hlsl}");
        assert!(hlsl.contains("uint64_t(g32) + 16u <= uint64_t(g32bytes)") && hlsl.contains(".Store4(g32, uint4("), "{hlsl}");
    }

    #[test]
    fn global_vector_root_refuses_a_mixed_or_branch_bypassed_address_pair() {
        for words in [
            vec![0x7e04_0204u32, 0x7e06_0206, 0xdc30_8010, 0x047d_0002, 0xbf81_0000],
            vec![0xbf82_0001, 0x7e04_0204, 0x7e06_0205, 0xdc30_8010, 0x047d_0002, 0xbf81_0000],
        ] {
            let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
            let code = crate::decode::decode(&bytes).unwrap();
            let err = super::translate_compute_wave(&code, 8 << 1, [32, 1, 1], true, false).err().unwrap().0;
            assert!(err.contains("SADDR 125 (no proven buffer address)"), "{err}");
        }
    }

    #[test]
    fn descriptor_dwords_read_as_values_record_their_bits() {
        let c = code(&[
            0xBE89_0380,
            0xBE88_0305,
            0xF40C_0E04, 0xFA00_0000,
            0xBF8C_C07F,
            0x938D_FF39, 0x0002_001E,
            0xBF00_8039,
            0x851A_0D80,
            0x7E02_021A,
            0xBF81_0000,
        ]);
        let t = translate_compute(&c, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        let k = t.resources.iter().position(|r| *r == Resource::TableWords { user: 1, offset: 0, index: None }).expect("a words resource");
        let r = &t.word_reads[&k];
        assert_eq!(r.bits[1], 0xC000_0000, "{r:?}");
        assert_eq!(r.zero, vec![(1, u32::MAX)]);
        assert_eq!(r.bits.iter().enumerate().filter(|(w, _)| *w != 1).map(|(_, b)| *b).sum::<u32>(), 0);
        compiles(&t.hlsl(0), "words");
    }

    #[test]
    fn descriptor_edits_read_nothing() {
        let c = code(&[
            0xBE89_0380,
            0xBE88_0305,
            0xF408_0F04, 0xFA00_0000,
            0xBF8C_C07F,
            0x8741_FF3D, 0xC000_FFFF,
            0xBEC0_033C,
            0xBEC2_033E,
            0xBEC3_033F,
            0xF420_07A0, 0xFA00_0000,
            0xBF8C_C07F,
            0x7E02_021E,
            0xBF81_0000,
        ]);
        let t = translate_compute(&c, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        assert!(t.resources.iter().any(|r| matches!(r, Resource::TableBuffer { user: 1, offset: 0, index: None })), "{:?}", t.resources);
        assert!(t.word_reads.values().all(|r| r.bits == [0; 8] && r.zero.is_empty()), "{:?}", t.word_reads);
        compiles(&t.hlsl(0), "edits");
    }

    #[test]
    fn descriptors_at_run_time_offsets_index_the_mirror() {
        let c = code(&[
            0xBE89_0380,
            0xBE88_0305,
            0x7E28_0500,
            0x8F14_8514,
            0xF408_0F04, 0x2800_0000,
            0xBF8C_C07F,
            0xF420_079E, 0xFA00_0000,
            0xBF8C_C07F,
            0x7E02_021E,
            0xBF81_0000,
        ]);
        let t = translate_compute(&c, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        assert_eq!(t.runs, 1);
        assert!(t.dynamic());
        assert!(matches!(t.resources[0], Resource::TableBuffer { user: 1, offset: 0, index: Some((Src::Run(0), 1)) }), "{:?}", t.resources);
        let h = t.hlsl(0);
        assert!(h.contains("bb_rf0()") && h.contains("#define r0 bb_rf0()") && h.contains("uint4 bb_heap[2];") && h.contains("bb_dyn0 = "), "{h}");
        compiles(&h, "dynamic");
    }

    #[test]
    fn xor_swaps_and_vcc_saveexec_translate_without_losing_provenance() {
        let swap = code(&[
            0xBE84_0304,
            0xBE86_0305,
            0x8984_0604,
            0x7E00_0281,
            0x8986_0604,
            0x8984_0604,
            0x7E02_0204,
            0x7E04_0206,
            0xBF81_0000,
        ]);
        let t = translate_compute(&swap, 8 << 1, [32, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        let h = t.hlsl(0);
        assert!(h.contains("v1 = bb_user(1);") && h.contains("v2 = bb_user(0);"), "{h}");

        let swap_val = code(&[
            0x8004_8104,
            0x8006_8205,
            0x8984_0604,
            0x8986_0604,
            0x8984_0604,
            0x7E02_0204,
            0x7E04_0206,
            0xBF81_0000,
        ]);
        let tv = translate_compute(&swap_val, 8 << 1, [32, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        let hv = tv.hlsl(0);
        assert!(hv.contains("v1 = (bb_user(1) * 1u + 2u);") && hv.contains("v2 = (bb_user(0) * 1u + 1u);"), "{hv}");

        let vcc_se = code(&[
            0x7D84_0281,
            0xBEEA_246A,
            0xBF88_0002,
            0x7E02_0282,
            0xBEFE_046A,
            0xBF81_0000,
        ]);
        let ts = translate_compute(&vcc_se, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        let hs = ts.hlsl(0);
        assert!(hs.contains("bb_ex ="), "{hs}");
    }

    #[test]
    fn loop_exec_gated_masks_and_partial_uninit_sgprs_follow_sound_rules() {
        let gated_loop = code(&[
            0xBE8A_047E,
            0xBE8C_0480,
            0xBE8E_047E,
            0x7DA2_0082,
            0x888C_7E0C,
            0x8A8E_7E0E,
            0xBF84_0002,
            0xBE8E_3A0E,
            0xBF85_FFFA,
            0xBEFE_040A,
            0xBE8C_080C,
            0x87FE_7E0C,
            0xBF81_0000,
        ]);
        let tg = translate_compute(&gated_loop, 8 << 1, [128, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        assert!(tg.hlsl(0).contains("[loop] for (;;)"));

        let ungated_loop = code(&[
            0xBE8A_047E,
            0x7D02_0081,
            0xBE8C_046A,
            0xBE8E_047E,
            0x7DA2_0082,
            0xBE8C_080C,
            0x8A8E_7E0E,
            0xBF84_0002,
            0xBE8E_3A0E,
            0xBF85_FFFA,
            0xBEFE_040A,
            0xBE8C_080C,
            0x87FE_7E0C,
            0xBF81_0000,
        ]);
        assert!(translate_compute(&ungated_loop, 8 << 1, [128, 1, 1]).err().expect("ungated").0.contains("Diverged"));

        let uninit_join = code(&[
            0xBF00_8004,
            0xBF84_0001,
            0xBEAC_0305,
            0x7E02_022C,
            0xBF81_0000,
        ]);
        let tu = translate_compute(&uninit_join, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        assert!(tu.hlsl(0).contains("v1 = s44;"));

        let direct_uninit = code(&[0x7E02_022C, 0xBF81_0000]);
        assert!(translate_compute(&direct_uninit, 8 << 1, [64, 1, 1]).is_err());

        let vcchi_cselect = code(&[
            0xBF0C_8008,
            0x856B_80C1,
            0xD501_0000, 0x01AE_0301,
            0xF800_080F, 0x0000_0000,
            0xBF81_0000,
        ]);
        let tv = super::translate_exports_wave(super::Stage::Pixel, &vcchi_cselect, &[], None, Some(true)).unwrap_or_else(|e| panic!("{}", e.0));
        assert!(tv.hlsl(0).contains("scc != 0u ?"));
    }

    #[test]
    fn scalar_vcc_immediates_preserve_constants_and_reject_special_destinations() {
        for wave32 in [false, true] {
            for d in [106u32, 107] {
                let c = code(&[
                    0xBE8003FF | (d << 16), 0x7FFFFFFF,
                    0xB7800001 | (d << 16),
                    0xBE940300 | d,
                    0x7E020214, 0x7E0402FD, 0xBF810000,
                ]);
                let h = super::translate_compute_wave(&c, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap().hlsl(0);
                assert!(h.contains("v1 = 2147483648u;") && h.contains("scc = 1u;"), "{h}");
            }
            for d in [108u32, 124, 125, 126, 127] {
                let c = code(&[0xB7800001 | (d << 16), 0xBF810000]);
                assert!(super::translate_compute_wave(&c, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).is_err(), "destination {d}");
            }
        }
    }

    #[test]
    fn dynamic_views_preserve_descriptor_offsets() {
        let index = Some((Src::Run(0), 1));
        let mut t = translate_compute(&code(&[0xBF81_0000]), 8 << 1, [1, 1, 1]).unwrap();
        t.runs = 1;
        t.resources = vec![
            Resource::TableBuffer { user: 0, offset: 96, index },
            Resource::TableTexture { user: 0, offset: 96, index, dim: 1, d16: false },
            Resource::TableImage { user: 0, offset: 96, index, dim: 1, uav: true, d16: false },
            Resource::TableSampler { user: 0, offset: 96, index },
            Resource::TableSamplerCmp { user: 0, offset: 96, index },
            Resource::TableRwBuffer { user: 0, offset: 96, index },
            Resource::TableTyped { user: 0, offset: 96, index },
            Resource::TableRwTyped { user: 0, offset: 96, index, stores: 1 },
            Resource::TableImageAtomic { user: 0, offset: 96, index, dim: 1, wide: false },
            Resource::TableWords { user: 0, offset: 96, index },
        ];
        let h = t.dynamic_hlsl();
        assert_eq!(h.matches("uint a = bb_dyn0 + 96u;").count(), t.resources.len(), "{h}");
        assert_eq!(h.matches("bb_dynh0 + (a < bb_dyn0 ? 1u : 0u)").count(), t.resources.len());
        for k in 0..t.resources.len() - 1 {
            assert!(h.contains(&format!("#define r{k} bb_rf{k}()")));
        }
        assert!(h.contains("uint bb_rw9(uint i)"));
    }

    #[test]
    fn descriptors_at_run_time_addresses_index_the_mirror() {
        let c = code(&[
            0x7E32_0500,
            0x801E_1905,
            0x801F_FD80,
            0xF408_0F0F, 0xFA00_0000,
            0xBF8C_C07F,
            0xF420_079E, 0xFA00_0000,
            0xBF8C_C07F,
            0x7E02_021E,
            0xBF81_0000,
        ]);
        let t = translate_compute(&c, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        assert_eq!(t.runs, 1);
        assert!(matches!(t.resources[0], Resource::TableBuffer { user: 255, offset: 0, index: Some((Src::Run(0), 1)) }), "{:?}", t.resources);
        compiles(&t.hlsl(0), "address");
    }

    #[test]
    fn descriptor_addresses_keep_low_word_arithmetic_before_widening() {
        let c = code(&[
            0x800A_FF05, 128,
            0xBE8B_0380,
            0xF408_0F05, 0xFA00_0000,
            0xBF8C_C07F,
            0xF420_079E, 0xFA00_0000,
            0xBF8C_C07F,
            0x7E02_021E,
            0xBF81_0000,
        ]);
        let t = translate_compute(&c, 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        assert_eq!(t.runs, 1);
        assert!(matches!(t.resources[0], Resource::TableBuffer { user: 255, offset: 0, index: Some((Src::Run(0), 1)) }));
        let h = t.hlsl(0);
        assert!(h.contains("uint64_t((bb_user(1) * 1u + 128u))"), "{h}");
        compiles(&h, "low_word_address");
    }

    #[test]
    fn run_time_descriptor_dwords_as_values_stay_refused() {
        let with = |cmp: u32| {
            code(&[
                0xBE89_0380, 0xBE88_0305, 0x7E28_0500, 0x8F14_8514,
                0xF40C_0E04, 0x2800_0000,
                0xBF8C_C07F,
                cmp,
                0xBF81_0000,
            ])
        };
        assert!(translate_compute(&with(0xBF00_803A), 8 << 1, [64, 1, 1]).is_err());
        assert!(translate_compute(&with(0xBF00_803C), 8 << 1, [64, 1, 1]).is_err());
        let t = translate_compute(&with(0xBF00_8039), 8 << 1, [64, 1, 1]).unwrap_or_else(|e| panic!("{}", e.0));
        assert!(t.resources.contains(&Resource::TableWords { user: 1, offset: 0, index: Some((Src::Run(0), 1)) }), "{:?}", t.resources);
    }
}

#[cfg(test)]
mod scalar_buffer_tests {
    use super::{Expr, Src};

    #[test]
    fn range_checks_preserve_each_previous_dword() {
        for offset in [0u32, 12, 16, u32::MAX] {
            let e = Expr::LoadOr { res: 3, offset: Box::new(Expr::Const(offset)), previous: Box::new(Expr::Const(0xA123_4567)) };
            let mut reads = 0;
            let value = e.eval(&mut |src| match src {
                Src::BufferSize(3) => Ok(16),
                _ => Err("unexpected source".into()),
            }, &mut |res, at| {
                assert_eq!(res, 3);
                assert!(at <= 12);
                reads += 1;
                Ok(at + 200)
            }).unwrap();
            assert_eq!(value, if offset <= 12 { offset + 200 } else { 0xA123_4567 });
            assert_eq!(reads, u32::from(offset <= 12));
        }
    }

    #[test]
    fn invalid_buffer_bindings_are_not_previous_values() {
        let e = Expr::LoadOr { res: 3, offset: Box::new(Expr::Const(16)), previous: Box::new(Expr::Const(7)) };
        assert_eq!(e.eval(&mut |_| Err("missing descriptor".into()), &mut |_, _| unreachable!()).unwrap_err(), "missing descriptor");
    }
}

#[cfg(test)]
mod mask_subset_tests {
    use super::{new_tx, MDef, MRef, S, Stage};

    #[test]
    fn opaque_mask_bounds_compose_with_boolean_definitions() {
        let mut tx = new_tx(Stage::Compute, vec![S::Unknown; 128], vec![true; 256], 4);
        for _ in 0..7 {
            tx.new_mask(false);
        }
        tx.mdef[3] = MDef::And(MRef::Id(0), MRef::Id(2));
        tx.mfacts[3].within = vec![0, 2];
        tx.mdef[4] = MDef::AndNot(MRef::Id(3), MRef::Id(1));
        tx.mfacts[4].within = vec![0, 2, 3];
        tx.mdef[5] = MDef::AndNot(MRef::Id(0), MRef::Id(1));
        tx.mfacts[5].within = vec![0];
        tx.mfacts[6].within = vec![4];
        assert!(tx.mask_within(6, 5));
        let a = 0xAAAAu16;
        let b = 0xCCCCu16;
        let t = 0xF0F0u16;
        let r = 0xFF00u16;
        let values = [a, b, t, a & t, a & t & !b, a & !b, a & t & !b & r];
        for x in 0..values.len() {
            for y in 0..values.len() {
                if tx.mask_within(x as u32, y as u32) {
                    assert_eq!(values[x] & !values[y], 0, "{x} within {y}");
                }
            }
        }
        tx.mfacts[6].known = Some(4);
        assert!(!tx.mask_within(6, 5));
        tx.mfacts[6].known = None;
        tx.mfacts[4].known = Some(3);
        assert!(!tx.mask_within(6, 5));
    }

    #[test]
    fn cyclic_mask_bounds_do_not_prove_an_unrelated_subset() {
        let mut tx = new_tx(Stage::Compute, vec![S::Unknown; 128], vec![true; 256], 4);
        for _ in 0..3 {
            tx.new_mask(false);
        }
        tx.mfacts[0].within = vec![1];
        tx.mfacts[1].within = vec![0];
        assert!(!tx.mask_within(0, 2));
    }
}

#[cfg(test)]
mod scalar_condition_mask_tests {
    use super::{new_tx, Operand, S, Stage};

    #[test]
    fn scalar_condition_masks_use_only_the_low_numeric_bit() {
        for stage in [Stage::Compute, Stage::Mesh] {
            for wave32 in [false, true] {
                let mut tx = new_tx(stage, vec![S::Unknown; 128], vec![true; 256], 4);
                tx.wave32 = wave32;
                let (expression, uniform) = tx.mask_expr_raw(Operand::Scc).unwrap();
                assert_eq!(expression, format!("(scc != 0u && {})", tx.const_lanes(1)));
                assert!(!uniform);
                tx.scc_bad = true;
                assert!(tx.mask_expr_raw(Operand::Scc).is_err());
            }
        }
        let tx = new_tx(Stage::Pixel, vec![S::Unknown; 128], vec![true; 256], 4);
        assert!(tx.mask_expr_raw(Operand::Scc).is_err());
    }

    #[test]
    fn scalar_condition_masks_translate_the_original_operand_encoding() {
        for wave32 in [false, true] {
            let words = [0xBF00_8080u32, if wave32 { 0x8716_FD7E } else { 0x8796_FD7E }, 0xBF81_0000];
            let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            let code = crate::decode::decode(&bytes).unwrap();
            assert_eq!(code[1].src(15, 8), Operand::Scc);
            let t = super::translate_compute_wave(&code, 0, [64, 1, 1], wave32, true).unwrap();
            assert!(t.hlsl(0).contains("scc != 0u &&"));
        }
    }
}

#[cfg(test)]
mod control_flow_tests {
    #[test]
    fn scalar_masks_join_with_comparison_masks() {
        for wave32 in [false, true] {
            let words = [
                0x7e0602a0u32, 0xbf008004, 0xbf840003,
                0x7d820700, if wave32 { 0xbe8a036a } else { 0xbe8a046a }, 0xbf820002,
                0x850a0505, 0x850b0606, 0xd5010002, (10 << 18) | (129 << 9) | 128, 0xbf810000,
            ];
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let code = crate::decode::decode(&bytes).unwrap();
            let select = code.iter().find(|i| i.name == "V_CNDMASK_B32").unwrap();
            assert_eq!(select.src(49, 41), crate::decode::Operand::Int(1));
            assert_eq!(select.src(58, 50), crate::decode::Operand::Sgpr(10));
            let t = super::translate_compute_wave(&code, 8 << 1 | 1 << 7, [64, 1, 1], wave32, false).unwrap();
            let h = t.hlsl(0);
            assert!(h.contains("s10 >>") || h.contains("? s10 : s11"), "{h}");
            assert!(h.contains("v2 = lm"), "{h}");
        }
    }

    #[test]
    fn masked_region_keeps_the_fallthrough_after_a_wave_return() {
        let words: [u32; 15] = [
            0x7e220300, 0xb0090007, 0xbe94037e, 0x7c222280,
            0xbf880006, 0x7e225511, 0x8a147e14, 0xbf840006,
            0xb009003c, 0xbefe0314, 0x101c230e, 0xbefe03c1,
            0xbf018009, 0x7e040209, 0xbf810000,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let code = crate::decode::decode(&bytes).unwrap();
        let t = super::translate_compute_wave(&code, 8 << 1 | 1 << 7, [32, 1, 1], true, false).unwrap();
        let h = t.hlsl(0);
        assert!(h.contains("{ return; }"), "{h}");
        assert!(h.contains("v2 = s9;"), "{h}");
        assert!(h.contains("s9 = 60u;"), "{h}");
    }
}
