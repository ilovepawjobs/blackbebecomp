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
