use std::sync::{Arc, Condvar, Mutex};

#[derive(Default)]
pub(super) struct State {
    pub(super) used: usize,
    pub(super) closed: bool,
}

pub(super) struct Admission {
    pub(super) limit: usize,
    pub(super) state: Mutex<State>,
    pub(super) available: Condvar,
}

impl Admission {
    pub(super) fn new(capacity: u16) -> Self {
        Self { limit: usize::from(capacity) - 1, state: Mutex::new(State::default()), available: Condvar::new() }
    }

    pub(super) fn empty(&self) -> u16 {
        (self.limit - self.state.lock().unwrap().used) as u16
    }

    pub(super) fn complete(&self) {
        self.state.lock().unwrap().used -= 1;
        self.available.notify_one();
    }

    pub(super) fn close(&self) {
        self.state.lock().unwrap().closed = true;
        self.available.notify_all();
    }
}

pub(super) struct WorkerExit(pub(super) Arc<Admission>);

impl Drop for WorkerExit {
    fn drop(&mut self) {
        self.0.close();
    }
}
