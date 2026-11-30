
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, PCSTR};

fn on(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

pub fn before_device() {
    if on("BLACKBEBE_DRED") {
        let mut s: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
        if unsafe { D3D12GetDebugInterface(&mut s) }.is_ok() {
            if let Some(s) = s {
                unsafe {
                    s.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                    s.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }
                crate::warn(format_args!("DRED on: breadcrumbs and page faults are kept"));
            }
        }
    }
}

static MESSAGES: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn message(_category: D3D12_MESSAGE_CATEGORY, severity: D3D12_MESSAGE_SEVERITY, id: D3D12_MESSAGE_ID, text: PCSTR, _context: *mut core::ffi::c_void) {
    if severity.0 > D3D12_MESSAGE_SEVERITY_WARNING.0 {
        return;
    }
    static SEEN: std::sync::Mutex<Vec<(i32, u32)>> = std::sync::Mutex::new(Vec::new());
    {
        let mut seen = SEEN.lock().unwrap();
        match seen.iter_mut().find(|(i, _)| *i == id.0) {
            Some((_, n)) if *n >= 3 => return,
            Some((_, n)) => *n += 1,
            None => seen.push((id.0, 1)),
        }
    }
    if MESSAGES.fetch_add(1, Relaxed) >= 300 {
        return;
    }
    let kind = match severity {
        D3D12_MESSAGE_SEVERITY_CORRUPTION => "corruption",
        D3D12_MESSAGE_SEVERITY_ERROR => "error",
        _ => "warning",
    };
    let t = unsafe { text.to_string() }.unwrap_or_default();
    eprintln!("d3d12 debug layer {kind} {}: {t}", id.0);
}

pub fn after_device(device: &ID3D12Device) {
    if !on("BLACKBEBE_D3D12_DEBUG") {
        return;
    }
    if let Ok(q) = device.cast::<ID3D12InfoQueue1>() {
        let mut cookie = 0u32;
        let r = unsafe { q.RegisterMessageCallback(Some(message), D3D12_MESSAGE_CALLBACK_FLAG_NONE, std::ptr::null_mut(), &mut cookie) };
        crate::warn(format_args!("debug layer messages {}", if r.is_ok() { "printed" } else { "not available" }));
    }
}

pub fn report_removed() {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Relaxed) {
        return;
    }
    let Some(d) = crate::device::device() else { return };
    let pc = unsafe { &crate::device::state(d).pc };
    let reason = unsafe { pc.GetDeviceRemovedReason() };
    crate::warn(format_args!("the PC device was removed: {reason:?}"));
    let Ok(dred) = pc.cast::<ID3D12DeviceRemovedExtendedData>() else {
        crate::warn(format_args!("(no DRED data: run with BLACKBEBE_DRED=1 for the last GPU operations)"));
        return;
    };
    unsafe {
        if let Ok(b) = dred.GetAutoBreadcrumbsOutput() {
            let mut node = b.pHeadAutoBreadcrumbNode;
            let mut shown = 0;
            while !node.is_null() && shown < 12 {
                let n = &*node;
                let done = if n.pLastBreadcrumbValue.is_null() { 0 } else { *n.pLastBreadcrumbValue };
                let ops: Vec<String> = (0..n.BreadcrumbCount)
                    .map(|i| {
                        let op = *n.pCommandHistory.add(i as usize);
                        format!("{}{}", if i < done { "" } else { "*" }, op.0)
                    })
                    .collect();
                let list = if !n.pCommandListDebugNameW.is_null() {
                    n.pCommandListDebugNameW.to_string().unwrap_or_default()
                } else if !n.pCommandListDebugNameA.is_null() {
                    PCSTR(n.pCommandListDebugNameA).to_string().unwrap_or_default()
                } else {
                    String::new()
                };
                if done < n.BreadcrumbCount {
                    crate::warn(format_args!("DRED: list {list:?} stopped after {done} of {} operations (D3D12_AUTO_BREADCRUMB_OP numbers, * = not finished): {}", n.BreadcrumbCount, ops.join(" ")));
                    shown += 1;
                    let at = *n.pCommandHistory.add(done as usize);
                    if matches!(at.0, 3 | 4 | 6 | 42) {
                        let k = (0..done).filter(|i| matches!((*n.pCommandHistory.add(*i as usize)).0, 3 | 4 | 6 | 42)).count();
                        let piece = list.strip_prefix("bb-piece-").and_then(|x| x.parse::<u64>().ok());
                        match piece.and_then(|p| piece_entry(p, k)) {
                            Some((compute, pso, bindings)) => {
                                crate::warn(format_args!("DRED: it stopped in {} {k} of that list: pipeline {pso:#x}", if compute { "dispatch" } else { "draw" }));
                                crate::warn(format_args!("DRED: its bindings: {bindings}"));
                                crate::draw::crash_dump(compute, pso);
                            }
                            None => crate::warn(format_args!("DRED: it stopped in draw/dispatch {k} of that list, which Blackbebe has no record of")),
                        }
                    }
                }
                node = n.pNext;
            }
            if shown == 0 {
                crate::warn(format_args!("DRED: every recorded list finished"));
            }
        }
        if let Ok(f) = dred.GetPageFaultAllocationOutput() {
            crate::warn(format_args!("DRED: page fault at GPU address {:#x}", f.PageFaultVA));
            for (what, mut n) in [("live", f.pHeadExistingAllocationNode), ("freed", f.pHeadRecentFreedAllocationNode)] {
                let mut k = 0;
                while !n.is_null() && k < 6 {
                    let a = &*n;
                    let name = if a.ObjectNameA.is_null() { String::new() } else { PCSTR(a.ObjectNameA).to_string().unwrap_or_default() };
                    crate::warn(format_args!("DRED:   {what} allocation near it: type {} {name:?}", a.AllocationType.0));
                    n = a.pNext;
                    k += 1;
                }
            }
        }
    }
}

pub fn dred_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on("BLACKBEBE_DRED"))
}

struct Pieces {
    by_list: std::collections::HashMap<usize, u64>,
    records: std::collections::BTreeMap<u64, Vec<(bool, usize, String)>>,
    next: u64,
}

static PIECES: std::sync::Mutex<Option<Pieces>> = std::sync::Mutex::new(None);

pub fn new_piece(list: usize) -> u64 {
    let mut g = PIECES.lock().unwrap();
    let p = g.get_or_insert_with(|| Pieces { by_list: Default::default(), records: Default::default(), next: 1 });
    let n = p.next;
    p.next += 1;
    p.by_list.insert(list, n);
    p.records.insert(n, Vec::new());
    while p.records.len() > 4096 {
        let first = *p.records.keys().next().unwrap();
        p.records.remove(&first);
    }
    n
}

pub fn piece_record(list: usize, compute: bool, pso: usize, bindings: String) {
    crate::sched::piece_op(list, compute, pso);
    removed_in_operation(compute, pso, &bindings);
    if !dred_on() {
        return;
    }
    let mut g = PIECES.lock().unwrap();
    if let Some(p) = g.as_mut() {
        if let Some(n) = p.by_list.get(&list).copied() {
            if let Some(v) = p.records.get_mut(&n) {
                v.push((compute, pso, bindings));
            }
        }
    }
}

pub fn removed_at(what: impl FnOnce() -> String) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if SAID.load(Relaxed) {
        return;
    }
    let Some(d) = crate::device::device() else { return };
    let reason = unsafe { crate::device::state(d).pc.GetDeviceRemovedReason() };
    if reason.is_err() && !SAID.swap(true, Relaxed) {
        let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        crate::warn(format_args!("the PC device was first seen removed right after {} (thread {thread}, frame {}): {reason:?}", what(), crate::present::PRESENTS.load(Relaxed) + 1));
    }
}

fn removed_in_operation(compute: bool, pso: usize, bindings: &str) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if SAID.load(Relaxed) {
        return;
    }
    let Some(d) = crate::device::device() else { return };
    let reason = unsafe { crate::device::state(d).pc.GetDeviceRemovedReason() };
    if reason.is_err() && !SAID.swap(true, Relaxed) {
        crate::warn(format_args!(
            "the PC device was first seen removed right after recording a {} with pipeline {pso:#x} (frame {}): {reason:?}",
            if compute { "dispatch" } else { "draw" },
            crate::present::PRESENTS.load(Relaxed) + 1
        ));
        crate::warn(format_args!("its bindings: {bindings}"));
        crate::draw::crash_dump(compute, pso);
    }
}

fn piece_entry(piece: u64, k: usize) -> Option<(bool, usize, String)> {
    PIECES.lock().unwrap().as_ref()?.records.get(&piece)?.get(k).cloned()
}

pub fn removed_after(site: &str) {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SAID.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Some(d) = crate::device::device() else { return };
    let reason = unsafe { crate::device::state(d).pc.GetDeviceRemovedReason() };
    if reason.is_err() && !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        crate::warn(format_args!("the PC device was first seen removed right after: {site} (thread {:?}): {reason:?}", std::thread::current().name()));
    }
}
