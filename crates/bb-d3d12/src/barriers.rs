mod enhanced;
mod legacy;
mod sync;
#[cfg(test)]
mod gpu_tests;

pub use enhanced::{Group, record as enhanced};
pub use legacy::{ResourceBarrier, actions, record as legacy};
pub use sync::{flush, synchronize, Pipe};

use crate::object::Header;
use std::collections::HashMap;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

pub const RANGE_ALL: u64 = 0xffffffffff00;
pub const PREVENT_SYNC: u32 = 0x10000;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncParams {
    pub flags: u32,
    pub control: u32,
    pub address: u64,
    pub bytes: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SummaryActions {
    pub bottom: SyncParams,
    pub top: SyncParams,
    pub supplemental: u32,
}

#[derive(Default)]
pub struct Recording {
    pending: HashMap<(usize, u32), (u32, u32)>,
    pub resources: Vec<ID3D12Resource>,
    pub error: Option<String>,
}

impl Recording {
    pub(crate) fn has_open_transition(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn retain(&mut self, resource: &ID3D12Resource) {
        if !self.resources.iter().any(|r| r.as_raw() == resource.as_raw()) {
            self.resources.push(resource.clone());
        }
    }
}

pub fn fail(list: *mut Header, error: String) {
    crate::warn(format_args!("barrier on list {list:p}: {error}"));
    unsafe { crate::list::state(list) }.rec.lock().unwrap().barriers.error.get_or_insert(error);
}

fn resource(object: *mut Header) -> Result<ID3D12Resource, String> {
    if crate::resource::with_live(object as usize, |_| ()).is_none() {
        return Err(format!("resource {object:p} is not live"));
    }
    unsafe { crate::resource::pc_resource(object) }.ok_or_else(|| format!("resource {object:p} has no host allocation"))
}

fn optional_resource(object: *mut Header) -> Result<Option<ID3D12Resource>, String> {
    if object.is_null() { Ok(None) } else { resource(object).map(Some) }
}

fn emit(list: *mut Header, resources: &[ID3D12Resource], f: impl FnOnce(&ID3D12GraphicsCommandList) -> Result<(), String>) -> Result<(), String> {
    let s = unsafe { crate::list::state(list) };
    let mut r = s.rec.lock().unwrap();
    let c = r.current.as_ref().ok_or("no host command list is recording")?;
    f(c)?;
    for resource in resources {
        r.barriers.retain(resource);
    }
    Ok(())
}

fn enhanced_supported(c: &ID3D12GraphicsCommandList) -> bool {
    let mut device: Option<ID3D12Device> = None;
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    unsafe {
        c.GetDevice(&mut device).is_ok() && device.is_some_and(|d| {
            d.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, &mut options as *mut _ as *mut _, std::mem::size_of_val(&options) as u32).is_ok() && options.EnhancedBarriersSupported.as_bool()
        })
    }
}

fn global(c: &ID3D12GraphicsCommandList, before: D3D12_BARRIER_SYNC, after: D3D12_BARRIER_SYNC, access_before: D3D12_BARRIER_ACCESS, access_after: D3D12_BARRIER_ACCESS) -> Result<bool, String> {
    if !enhanced_supported(c) {
        return Ok(false);
    }
    let c7: ID3D12GraphicsCommandList7 = c.cast().map_err(|e| e.to_string())?;
    let barrier = D3D12_GLOBAL_BARRIER { SyncBefore: before, SyncAfter: after, AccessBefore: access_before, AccessAfter: access_after };
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &barrier } };
    unsafe { c7.Barrier(&[group]) };
    Ok(true)
}

fn drain(list: *mut Header) {
    crate::list::push(list, crate::sched::Op::Synchronize);
}

fn dependency(list: *mut Header) -> Result<(), String> {
    let mut native = false;
    emit(list, &[], |c| {
        if unsafe { c.GetType() } != D3D12_COMMAND_LIST_TYPE_COPY {
            native = global(c, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COMMON)?;
        }
        Ok(())
    })?;
    if !native { drain(list); }
    Ok(())
}

fn transition(c: &ID3D12GraphicsCommandList, resource: &ID3D12Resource, state: D3D12_RESOURCE_STATES, subresource: u32) {
    if state == D3D12_RESOURCE_STATE_COMMON {
        return;
    }
    let mut b = crate::present::barrier(resource, D3D12_RESOURCE_STATE_COMMON, state);
    unsafe {
        (*b.Anonymous.Transition).Subresource = subresource;
        c.ResourceBarrier(std::slice::from_ref(&b));
        (*b.Anonymous.Transition).StateBefore = state;
        (*b.Anonymous.Transition).StateAfter = D3D12_RESOURCE_STATE_COMMON;
        c.ResourceBarrier(std::slice::from_ref(&b));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_matches_the_command_list_abi() {
        assert_eq!(std::mem::size_of::<SyncParams>(), 24);
        assert_eq!(std::mem::offset_of!(SyncParams, address), 8);
        assert_eq!(std::mem::offset_of!(SummaryActions, top), 24);
        assert_eq!(std::mem::offset_of!(SummaryActions, supplemental), 48);
        assert_eq!(std::mem::size_of::<SummaryActions>(), 56);
    }
}
