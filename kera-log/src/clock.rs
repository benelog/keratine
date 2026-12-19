use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Where a logger reads the time of its records, in milliseconds since 1970 (UTC).
pub trait Clock: Send + Sync {
    fn now_millis(&self) -> u64;
}

/// The system's clock. A clock set before 1970 reads as 1970.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_millis(&self) -> u64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(elapsed) => millis_of(elapsed.as_secs(), elapsed.subsec_nanos()),
            Err(_) => 0,
        }
    }
}

pub(crate) fn millis_of(seconds: u64, nanos: u32) -> u64 {
    seconds.saturating_mul(1000).saturating_add((nanos / 1_000_000) as u64)
}

/// A clock that tests set and move by hand. Its clones share the time.
#[derive(Clone, Debug, Default)]
pub struct ManualClock {
    millis: Arc<AtomicU64>,
}

impl ManualClock {
    pub fn new(millis: u64) -> ManualClock {
        ManualClock { millis: Arc::new(AtomicU64::new(millis)) }
    }

    pub fn set(&self, millis: u64) {
        self.millis.store(millis, Ordering::Release);
    }

    pub fn advance(&self, millis: u64) {
        self.millis.fetch_add(millis, Ordering::AcqRel);
    }
}

impl Clock for ManualClock {
    fn now_millis(&self) -> u64 {
        self.millis.load(Ordering::Acquire)
    }
}
