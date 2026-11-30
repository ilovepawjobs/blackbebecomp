
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery};

type Groups = HashMap<u32, (u64, u64)>;

static LAST: Mutex<Option<Groups>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);

fn walk() -> (Groups, HashMap<u32, Vec<usize>>, u64, u64) {
    let mut groups: Groups = HashMap::new();
    let mut samples: HashMap<u32, Vec<usize>> = HashMap::new();
    let (mut private, mut mapped) = (0u64, 0u64);
    let mut at = 0x10000usize;
    let mut cur: (usize, u64, u64) = (0, 0, 0);
    let mut flush = |cur: &mut (usize, u64, u64)| {
        if cur.2 > 0 {
            let class = 63 - cur.1.max(1).leading_zeros();
            let g = groups.entry(class).or_insert((0, 0));
            g.0 += 1;
            g.1 += cur.2;
            let s = samples.entry(class).or_default();
            if s.len() < 3 {
                s.push(cur.0);
            }
        }
        *cur = (0, 0, 0);
    };
    while at < 0x7FFF_FFFF_0000 {
        let mut m = MEMORY_BASIC_INFORMATION { BaseAddress: std::ptr::null_mut(), AllocationBase: std::ptr::null_mut(), AllocationProtect: 0, PartitionId: 0, RegionSize: 0, State: 0, Protect: 0, Type: 0 };
        let got = unsafe { VirtualQuery(at as *const _, &mut m, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
        if got == 0 || m.RegionSize == 0 {
            break;
        }
        let base = m.AllocationBase as usize;
        if base != cur.0 {
            flush(&mut cur);
            cur.0 = base;
        }
        if base != 0 {
            cur.1 += m.RegionSize as u64;
            if m.State == MEM_COMMIT {
                if m.Type == MEM_PRIVATE {
                    cur.2 += m.RegionSize as u64;
                    private += m.RegionSize as u64;
                } else {
                    mapped += m.RegionSize as u64;
                }
            }
        }
        at = m.BaseAddress as usize + m.RegionSize;
    }
    flush(&mut cur);
    (groups, samples, private, mapped)
}

fn size(class: u32) -> String {
    let b = 1u64 << class;
    if b >= 1 << 30 { format!("{}-{} GB", b >> 30, b >> 29) } else if b >= 1 << 20 { format!("{}-{} MB", b >> 20, b >> 19) } else { format!("{}-{} KB", b >> 10, b >> 9) }
}

pub fn at_frame(n: u64) {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *OFF.get_or_init(|| std::env::var_os("BLACKBEBE_MEM_CENSUS").is_some_and(|v| v == "0")) || RUNNING.swap(true, Relaxed) {
        return;
    }
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let (groups, samples, private, mapped) = walk();
        let mut last = LAST.lock().unwrap();
        let mut grew: Vec<(i64, u32)> = groups
            .iter()
            .map(|(c, (_, bytes))| (*bytes as i64 - last.as_ref().and_then(|l| l.get(c)).map_or(0, |p| p.1 as i64), *c))
            .filter(|(d, _)| d.abs() >= 64 << 20)
            .collect();
        grew.sort_by_key(|(d, _)| -d.abs());
        let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
        let mut text = format!("memory census at frame {n}: {:.2} GB committed private in {} allocations, {:.2} GB committed mapped; walked in {} ms", gb(private), groups.values().map(|g| g.0).sum::<u64>(), gb(mapped), started.elapsed().as_millis());
        if last.is_some() {
            text += "; size classes that changed by 64 MB or more since the last census:";
            for (d, c) in grew.iter().take(6) {
                let (count, bytes) = groups[c];
                let before = last.as_ref().and_then(|l| l.get(c)).map_or(0, |p| p.0);
                text += &format!(" [{}: {:+.2} GB to {:.2} GB, {} allocations (was {}), e.g. {:x?}]", size(*c), *d as f64 / (1u64 << 30) as f64, gb(bytes), count, before, samples.get(c).cloned().unwrap_or_default());
            }
            if grew.is_empty() {
                text += " none";
            }
        } else {
            let mut top: Vec<(&u32, &(u64, u64))> = groups.iter().collect();
            top.sort_by_key(|(_, g)| std::cmp::Reverse(g.1));
            text += "; largest size classes:";
            for (c, (count, bytes)) in top.into_iter().take(6) {
                text += &format!(" [{}: {:.2} GB in {count}]", size(*c), gb(*bytes));
            }
        }
        crate::warn(format_args!("{text}"));
        *last = Some(groups);
        RUNNING.store(false, Relaxed);
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_committed_allocation_shows_in_its_size_class() {
        let before = super::walk();
        let v = std::hint::black_box(vec![1u8; 300 << 20]);
        let started = std::time::Instant::now();
        let after = super::walk();
        println!("walk: {} ms, {} classes, {:.2} GB private", started.elapsed().as_millis(), after.0.len(), after.2 as f64 / (1u64 << 30) as f64);
        let grew = after.0.get(&28).map_or(0, |g| g.1) as i64 - before.0.get(&28).map_or(0, |g| g.1) as i64;
        assert!(grew >= 290 << 20, "class 28 grew by {grew}");
        assert_eq!(std::hint::black_box(&v)[12345], 1);
        drop(v);
    }
}
