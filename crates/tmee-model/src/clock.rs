//! Host clock shared by capture (frame stamps) and the session clock.

/// Nanoseconds on the capture host clock: `CLOCK_UPTIME_RAW` on macOS (the same time base as
/// `mach_absolute_time` converted by the timebase), a process-local monotonic clock elsewhere.
pub fn host_time_now_ns() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: `ts` is a valid out-pointer for the duration of the call.
        let rc = unsafe { libc::clock_gettime(libc::CLOCK_UPTIME_RAW, &mut ts) };
        assert_eq!(rc, 0, "clock_gettime(CLOCK_UPTIME_RAW) failed");
        ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_monotonic() {
        let a = host_time_now_ns();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = host_time_now_ns();
        assert!(b >= a + 4_000_000);
    }
}
