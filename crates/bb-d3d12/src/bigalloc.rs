
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Mutex;

pub const BIG: usize = 1 << 20;
const DEPTH: usize = 6;

pub struct Tracking;

static LIVE: Mutex<Option<HashMap<usize, (usize, [usize; DEPTH])>>> = Mutex::new(None);

thread_local! {
    static INSIDE: Cell<bool> = const { Cell::new(false) };
    static PENDING: Cell<(i64, u32)> = const { Cell::new((0, 0)) };
}

static TOTAL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

static SAMPLES: Mutex<Option<HashMap<[usize; 12], u64>>> = Mutex::new(None);

#[cold]
fn sample() {
    if INSIDE.try_with(|i| i.replace(true)).unwrap_or(true) {
        return;
    }
    let mut frames = [std::ptr::null_mut(); 12];
    unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(3, 12, frames.as_mut_ptr(), std::ptr::null_mut()) };
    if let Ok(mut g) = SAMPLES.lock() {
        *g.get_or_insert_with(HashMap::new).entry(frames.map(|f| f as usize)).or_insert(0) += 1;
    }
    let _ = INSIDE.try_with(|i| i.set(false));
}

#[inline]
fn count(delta: i64) {
    let _ = PENDING.try_with(|p| {
        let (b, n) = p.get();
        if n >= 1023 {
            TOTAL.fetch_add(b + delta, std::sync::atomic::Ordering::Relaxed);
            CALLS.fetch_add(n as u64 + 1, std::sync::atomic::Ordering::Relaxed);
            p.set((0, 0));
            sample();
        } else {
            p.set((b + delta, n + 1));
        }
    });
}

fn note(p: *mut u8, size: usize) {
    if p.is_null() || INSIDE.try_with(|i| i.replace(true)).unwrap_or(true) {
        return;
    }
    let mut frames = [std::ptr::null_mut(); DEPTH];
    unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(2, DEPTH as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    if let Ok(mut g) = LIVE.lock() {
        g.get_or_insert_with(HashMap::new).insert(p as usize, (size, frames.map(|f| f as usize)));
    }
    let _ = INSIDE.try_with(|i| i.set(false));
}

fn forget(p: *mut u8) {
    if INSIDE.try_with(|i| i.replace(true)).unwrap_or(true) {
        return;
    }
    if let Ok(mut g) = LIVE.lock() {
        if let Some(m) = g.as_mut() {
            m.remove(&(p as usize));
        }
    }
    let _ = INSIDE.try_with(|i| i.set(false));
}

unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        count(l.size() as i64);
        if l.size() >= BIG {
            note(p, l.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        count(l.size() as i64);
        if l.size() >= BIG {
            note(p, l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        count(-(l.size() as i64));
        if l.size() >= BIG {
            forget(p);
        }
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        if l.size() >= BIG {
            forget(p);
        }
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            count(new as i64 - l.size() as i64);
        }
        if q.is_null() {
            if l.size() >= BIG {
                note(p, l.size());
            }
        } else if new >= BIG {
            note(q, new);
        }
        q
    }
}

pub fn live() -> (usize, u64) {
    let g = LIVE.lock().unwrap();
    g.as_ref().map_or((0, 0), |m| (m.len(), m.values().map(|v| v.0 as u64).sum()))
}

fn own_base() -> usize {
    let mut module = std::ptr::null_mut();
    unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleExW(0x4 | 0x2, own_base as *const u16, &mut module) };
    module as usize
}

pub fn report(n: u64) {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *OFF.get_or_init(|| std::env::var_os("BLACKBEBE_BIG_ALLOCS").is_some_and(|v| v == "0")) {
        return;
    }
    let snapshot: Vec<(usize, [usize; DEPTH])> = {
        let g = LIVE.lock().unwrap();
        g.as_ref().map(|m| m.values().copied().collect()).unwrap_or_default()
    };
    let (all, calls) = (TOTAL.load(std::sync::atomic::Ordering::Relaxed), CALLS.load(std::sync::atomic::Ordering::Relaxed));
    crate::warn(format_args!("this layer's heap at frame {n}: {:.2} GB live in all its allocations ({calls} allocation calls so far)", all as f64 / (1u64 << 30) as f64));
    let samples: Vec<([usize; 12], u64)> = SAMPLES.lock().unwrap().take().map(|m| m.into_iter().collect()).unwrap_or_default();
    if !samples.is_empty() {
        let base = own_base();
        let all: u64 = samples.iter().map(|s| s.1).sum();
        let mut top = samples;
        top.sort_by_key(|s| std::cmp::Reverse(s.1));
        let mut text = format!("allocator calls since the last report: {} sampled (1 in 1,024); core base {base:#x}; top callers (share, return addresses as core+offset):", all);
        for (stack, k) in top.iter().take(10) {
            let names: Vec<String> = stack.iter().filter(|a| **a != 0).map(|a| if *a >= base && *a < base + (64 << 20) { format!("+{:#x}", a - base) } else { format!("{a:#x}") }).collect();
            text += &format!(" [{:.1} %: {}]", *k as f64 * 100.0 / all as f64, names.join(" "));
        }
        crate::warn(format_args!("{text}"));
    }
    if snapshot.is_empty() {
        return;
    }
    let mut by: HashMap<[usize; DEPTH], (u64, u64)> = HashMap::new();
    for (size, stack) in &snapshot {
        let e = by.entry(*stack).or_insert((0, 0));
        e.0 += 1;
        e.1 += *size as u64;
    }
    let mut top: Vec<_> = by.into_iter().collect();
    top.sort_by_key(|(_, v)| std::cmp::Reverse(v.1));
    let base = own_base();
    let total: u64 = snapshot.iter().map(|s| s.0 as u64).sum();
    let mut text = format!("large allocations at frame {n}: {} live, {:.2} GB; core base {base:#x}; top holders (count, GB, return addresses as core+offset):", snapshot.len(), total as f64 / (1u64 << 30) as f64);
    for (stack, (count, bytes)) in top.iter().take(6) {
        let names: Vec<String> = stack.iter().filter(|a| **a != 0).map(|a| if *a >= base && *a < base + (64 << 20) { format!("+{:#x}", a - base) } else { format!("{a:#x}") }).collect();
        text += &format!(" [{count} x, {:.2} GB: {}]", *bytes as f64 / (1u64 << 30) as f64, names.join(" "));
    }
    crate::warn(format_args!("{text}"));
}

#[cfg(test)]
mod tests {
    use std::alloc::{GlobalAlloc, Layout};

    #[test]
    fn large_blocks_are_recorded_while_live() {
        let t = super::Tracking;
        let (n0, _) = super::live();
        let big = Layout::from_size_align(3 << 20, 16).unwrap();
        let small = Layout::from_size_align(4096, 16).unwrap();
        unsafe {
            let p = t.alloc(big);
            let q = t.alloc(small);
            assert!(super::LIVE.lock().unwrap().as_ref().unwrap().get(&(p as usize)).is_some_and(|r| r.0 == 3 << 20 && r.1[0] != 0));
            assert!(super::LIVE.lock().unwrap().as_ref().unwrap().get(&(q as usize)).is_none());
            let p2 = t.realloc(p, big, 5 << 20);
            assert!(super::LIVE.lock().unwrap().as_ref().unwrap().get(&(p2 as usize)).is_some_and(|r| r.0 == 5 << 20));
            t.dealloc(p2, Layout::from_size_align(5 << 20, 16).unwrap());
            t.dealloc(q, small);
            assert!(super::LIVE.lock().unwrap().as_ref().unwrap().get(&(p2 as usize)).is_none());
        }
        assert!(super::live().0 >= n0.saturating_sub(1));
        super::report(0);
    }
}
