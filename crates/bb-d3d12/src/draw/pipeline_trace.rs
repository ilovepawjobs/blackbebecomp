use std::time::{Instant, SystemTime, UNIX_EPOCH};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(super) struct PipelineTrace {
    id: u64,
    thread: u32,
    pso: usize,
    kind: &'static str,
    phase: &'static str,
    action: &'static str,
    codes: String,
    started: Instant,
}

impl PipelineTrace {
    pub(super) fn start(pso: usize, kind: &'static str, phase: &'static str, action: &'static str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let trace = Self {
            id: NEXT.fetch_add(1, Relaxed),
            thread: unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() },
            pso,
            kind,
            phase,
            action,
            codes: super::stage_codes(pso),
            started: Instant::now(),
        };
        trace.log("start", "pending");
        trace
    }

    fn log(&self, event: &str, status: &str) {
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros();
        let frame = crate::present::PRESENTS.load(Relaxed);
        crate::warn(format_args!(
            "pipeline {} {} id={} thread={} pso={:#x} kind={} phase={} frame={} time_us={} elapsed_ms={:.3} status={}{}",
            self.action, event, self.id, self.thread, self.pso, self.kind, self.phase,
            frame, time, self.started.elapsed().as_secs_f64() * 1000.0, status, self.codes
        ));
    }

    pub(super) fn begin(mut self) -> Self {
        self.thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        self.action = "work";
        self.started = Instant::now();
        self.log("start", "pending");
        self
    }

    pub(super) fn end<T, E: std::fmt::Display>(&self, result: &Result<T, E>) {
        match result {
            Ok(_) => self.log("end", "ready"),
            Err(error) => self.log("end", &format!("error:{error}")),
        }
    }
}
