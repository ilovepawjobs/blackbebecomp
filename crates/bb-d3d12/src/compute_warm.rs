use std::sync::Mutex;

pub(crate) struct Budget {
    state: Mutex<(usize, usize)>,
    jobs: usize,
    bytes: usize,
}

impl Budget {
    pub(crate) const fn new(jobs: usize, bytes: usize) -> Self {
        Self { state: Mutex::new((0, 0)), jobs, bytes }
    }

    pub(crate) fn reserve(&self, bytes: usize) -> Option<Reservation<'_>> {
        let mut state = self.state.lock().unwrap();
        let total = state.1.checked_add(bytes)?;
        if state.0 >= self.jobs || total > self.bytes {
            return None;
        }
        state.0 += 1;
        state.1 = total;
        Some(Reservation { budget: self, bytes })
    }
}

pub(crate) struct Reservation<'a> {
    budget: &'a Budget,
    bytes: usize,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut state = self.budget.state.lock().unwrap();
        state.0 -= 1;
        state.1 -= self.bytes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservations_bound_jobs_and_bytes_until_completion() {
        let budget = Budget::new(2, 16);
        let first = budget.reserve(12).unwrap();
        assert!(budget.reserve(5).is_none());
        let second = budget.reserve(4).unwrap();
        assert!(budget.reserve(0).is_none());
        drop(first);
        assert!(budget.reserve(13).is_none());
        drop(second);
        assert!(budget.reserve(16).is_some());
        let disabled = Budget::new(0, usize::MAX);
        assert!(disabled.reserve(0).is_none());
    }

    #[test]
    fn reservation_byte_totals_do_not_wrap() {
        let budget = Budget::new(2, usize::MAX);
        let held = budget.reserve(usize::MAX).unwrap();
        assert!(budget.reserve(1).is_none());
        drop(held);
        assert!(budget.reserve(1).is_some());
    }
}
