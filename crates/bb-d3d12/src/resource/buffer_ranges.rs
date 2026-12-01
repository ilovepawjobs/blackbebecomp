use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct BufferRanges {
    ends: BTreeMap<(u64, usize), u64>,
    widths: BTreeMap<u64, usize>,
}

impl BufferRanges {
    pub(super) const fn new() -> Self {
        Self { ends: BTreeMap::new(), widths: BTreeMap::new() }
    }

    pub(super) fn insert(&mut self, start: u64, ptr: usize, width: u64) {
        if start == 0 || width == 0 { return; }
        let Some(end) = start.checked_add(width) else { return };
        self.remove(start, ptr);
        self.ends.insert((start, ptr), end);
        *self.widths.entry(width).or_default() += 1;
    }

    pub(super) fn remove(&mut self, start: u64, ptr: usize) {
        let Some(end) = self.ends.remove(&(start, ptr)) else { return };
        let width = end - start;
        let count = self.widths.get_mut(&width).unwrap();
        *count -= 1;
        if *count == 0 { self.widths.remove(&width); }
    }

    pub(super) fn unique_covering(&self, va: u64, bytes: u64, mut authored: impl FnMut(usize) -> bool) -> Result<Option<(usize, u64)>, &'static str> {
        let end = va.checked_add(bytes).ok_or("indirect buffer range overflows")?;
        if bytes == 0 { return Ok(None); }
        let max_width = self.widths.last_key_value().map_or(0, |(&w, _)| w);
        if max_width == 0 { return Ok(None); }
        let earliest = va.saturating_sub(max_width - 1);
        let mut found = None;
        for (i, (&(start, ptr), &stop)) in self.ends.range((earliest, 0)..(end, 0)).enumerate() {
            if i == 65_536 { return Err("indirect buffer alias search exceeds its bound"); }
            if stop <= va || !authored(ptr) { continue; }
            if start > va || stop < end { return Err("GPU-written indirect buffer alias only partially covers the read"); }
            if found.replace((ptr, va - start)).is_some() { return Err("ambiguous GPU-written indirect buffer aliases"); }
        }
        Ok(found)
    }

    pub(super) fn unique(&self, va: u64) -> Result<Option<(usize, u64, u64)>, &'static str> {
        let max_width = self.widths.last_key_value().map_or(0, |(&w, _)| w);
        if max_width == 0 { return Ok(None); }
        let earliest = va.saturating_sub(max_width - 1);
        let mut matches = self.ends.range((earliest, 0)..=(va, usize::MAX))
            .filter(|&(_, end)| *end > va)
            .map(|(&(start, ptr), &end)| (ptr, start, end - start));
        let result = matches.next();
        if matches.next().is_some() { Err("ambiguous overlapping buffer resources") } else { Ok(result) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_owner_is_not_hidden_behind_64_smaller_buffers() {
        let mut ranges = BufferRanges::new();
        ranges.insert(4096, 1, 8192);
        for i in 1..=128 {
            ranges.insert(4096 + i * 32, (1 + i) as usize, 16);
        }
        assert_eq!(ranges.unique(8192 + 16), Ok(Some((1, 4096, 8192))));
        assert_eq!(ranges.unique(8192 + 15), Err("ambiguous overlapping buffer resources"));
        assert_eq!(ranges.unique(4096), Ok(Some((1, 4096, 8192))));
        assert_eq!(ranges.unique(12288), Ok(None));
    }

    #[test]
    fn identical_start_aliases_and_large_range_removal() {
        let mut ranges = BufferRanges::new();
        ranges.insert(64, 1, 128);
        ranges.insert(64, 2, 32);
        assert!(ranges.unique(64).is_err());
        assert_eq!(ranges.unique(96), Ok(Some((1, 64, 128))));
        ranges.remove(64, 1);
        assert_eq!(ranges.unique(64), Ok(Some((2, 64, 32))));
        assert_eq!(ranges.unique(96), Ok(None));
        ranges.remove(64, 2);
        assert_eq!(ranges.unique(64), Ok(None));
        assert!(ranges.widths.is_empty());
    }

    #[test]
    fn indirect_alias_requires_one_authoritative_full_range() {
        let mut ranges = BufferRanges::new();
        ranges.insert(0x1000, 1, 0x100);
        ranges.insert(0x1080, 2, 0x100);
        ranges.insert(0x1098, 3, 0x40);
        ranges.insert(0x109c, 4, 0x04);
        assert_eq!(ranges.unique_covering(0x1090, 12, |p| p == 2), Ok(Some((2, 16))));
        assert_eq!(ranges.unique_covering(0x1090, 12, |p| p == 4), Ok(None));
        assert_eq!(ranges.unique_covering(0x1090, 12, |p| p == 1 || p == 2), Err("ambiguous GPU-written indirect buffer aliases"));
        assert_eq!(ranges.unique_covering(0x1090, 12, |p| p == 2 || p == 3), Err("GPU-written indirect buffer alias only partially covers the read"));
        assert_eq!(ranges.unique_covering(0x117c, 12, |p| p == 2), Err("GPU-written indirect buffer alias only partially covers the read"));
        assert_eq!(ranges.unique_covering(u64::MAX - 3, 4, |_| false), Err("indirect buffer range overflows"));
    }

    #[test]
    fn overflow_and_missing_addresses_do_not_become_writable() {
        let mut ranges = BufferRanges::new();
        ranges.insert(u64::MAX - 7, 1, 8);
        ranges.insert(0, 2, 128);
        ranges.insert(64, 3, 0);
        assert_eq!(ranges.unique(u64::MAX), Ok(None));
        assert_eq!(ranges.unique(0), Ok(None));
        assert_eq!(ranges.unique(64), Ok(None));
    }
}
