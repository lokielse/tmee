//! Session clock: maps capture host times to offsets from the session start.

/// All track offsets are measured against one start instant, expressed in host-clock nanoseconds.
#[derive(Debug, Clone, Copy)]
pub struct SessionClock {
    start_host_ns: u64,
}

impl SessionClock {
    pub fn new(start_host_ns: u64) -> SessionClock {
        SessionClock { start_host_ns }
    }

    /// Milliseconds from the session start to `host_ns`; negative if it is earlier.
    pub fn offset_ms(&self, host_ns: u64) -> i64 {
        (host_ns as i128 - self.start_host_ns as i128).div_euclid(1_000_000) as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets() {
        let c = SessionClock::new(5_000_000_000);
        assert_eq!(c.offset_ms(5_000_000_000), 0);
        assert_eq!(c.offset_ms(5_250_000_000), 250);
        assert_eq!(c.offset_ms(4_000_000_000), -1000);
    }
}
