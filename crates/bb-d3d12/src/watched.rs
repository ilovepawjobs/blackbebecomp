
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub const WATCHED: u64 = 1 << 63;

pub static UNWRITTEN: AtomicU64 = AtomicU64::new(0);
pub static WRITTEN: AtomicU64 = AtomicU64::new(0);
pub static HASHED: AtomicU64 = AtomicU64::new(0);

pub static RING: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

const PAGE: u64 = crate::gpupages::PAGE;

pub fn chunks(va: u64, bytes: u64) -> usize {
    let first = va - va % PAGE;
    (va + bytes - first).div_ceil(PAGE) as usize
}

pub fn chunk(va: u64, bytes: u64, k: usize) -> (u64, u64) {
    let first = va - va % PAGE;
    let a = (first + k as u64 * PAGE).max(va);
    let b = (first + (k as u64 + 1) * PAGE).min(va + bytes);
    (a, b - a)
}

pub fn source(a: u64, n: u64) -> Option<u64> {
    crate::gpupages::translate(a).filter(|&c| c + n <= crate::gpupages::readable_until(c, n))
}

#[derive(Default)]
pub struct Versions {
    hash: Vec<u64>,
    pub ver: Vec<u64>,
    next: u64,
    stamps: Vec<u64>,
}

impl Versions {
    pub fn update(&mut self, va: u64, bytes: u64) {
        let n = chunks(va, bytes);
        self.hash.resize(n, u64::MAX);
        self.ver.resize(n, 0);
        let page0 = va - va % 4096;
        let watched = bb_xmem::watch::enabled() && bb_xmem::watch::stamps(va as usize, bytes as usize, &mut self.stamps);
        for k in 0..n {
            let (a, len) = chunk(va, bytes, k);
            if watched && crate::gpupages::translate(a) == Some(a) {
                let (i, j) = (((a - page0) / 4096) as usize, ((a + len - 1 - page0) / 4096) as usize);
                let v = WATCHED | self.stamps[i..=j].iter().copied().max().unwrap_or(0);
                if v != self.ver[k] {
                    self.ver[k] = v;
                    self.hash[k] = u64::MAX;
                    WRITTEN.fetch_add(len, Relaxed);
                } else {
                    UNWRITTEN.fetch_add(len, Relaxed);
                }
                continue;
            }
            let h = match source(a, len) {
                Some(c) => unsafe { crate::draw::fingerprint(c as *const u8, len as usize) },
                None => 0x5A5A_5A5A_5A5A_5A5A,
            };
            HASHED.fetch_add(len, Relaxed);
            if h != self.hash[k] || self.ver[k] & WATCHED != 0 {
                self.hash[k] = h;
                self.next += 1;
                self.ver[k] = self.next;
            }
        }
    }

    pub unsafe fn bring(&self, va: u64, bytes: u64, dst: *mut u8, held: &mut Vec<u64>) -> u64 {
        let n = chunks(va, bytes);
        held.resize(n, 0);
        let mut copied = 0;
        for k in 0..n {
            if held[k] != self.ver[k] {
                let (a, len) = chunk(va, bytes, k);
                unsafe {
                    let to = dst.add((a - va) as usize);
                    match source(a, len) {
                        Some(c) => std::ptr::copy_nonoverlapping(c as *const u8, to, len as usize),
                        None => std::ptr::write_bytes(to, 0, len as usize),
                    }
                }
                copied += len;
                held[k] = self.ver[k];
            }
        }
        copied
    }
}

pub fn report(frames: u64) {
    let (us, calls, pages, watched) = bb_xmem::watch::take_stats();
    let (unwritten, written, hashed) = (UNWRITTEN.swap(0, Relaxed), WRITTEN.swap(0, Relaxed), HASHED.swap(0, Relaxed));
    let ring = [RING[0].swap(0, Relaxed), RING[1].swap(0, Relaxed)];
    if !bb_xmem::watch::enabled() {
        return;
    }
    let mb = |b: u64| b as f64 / 1048576.0;
    crate::report(format_args!(
        "write tracking over the last {frames} frames: {:.0} MB of resident chunks skipped as unwritten (not read), {:.0} MB in chunks seen written, {:.0} MB fingerprinted (memory Windows cannot watch); {:.1} ms in GetWriteWatch in {calls} calls, {pages} pages reported written; {:.0} MB of the title's memory watched",
        mb(unwritten),
        mb(written),
        mb(hashed),
        us as f64 / 1000.0,
        mb(watched)
    ));
    crate::report(format_args!(
        "ring uploads over the last {frames} frames by source: {:.0} MB from write-watched memory, {:.0} MB from other memory (both uploaded whole at each use, as before)",
        mb(ring[1]),
        mb(ring[0])
    ));
}
