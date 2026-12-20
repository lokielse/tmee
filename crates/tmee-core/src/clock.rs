//! Session clock: maps capture host times to offsets from the session start, and the media clock
//! that also cuts paused time out (media time = playback position).

use std::sync::{Arc, Mutex};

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

#[derive(Debug)]
struct MediaState {
    start_host_ns: u64,
    /// Closed pauses `[from, to)` in host nanoseconds, in order.
    pauses: Vec<(u64, u64)>,
    paused_since: Option<u64>,
}

/// Maps host times to the media timeline: session time with paused time cut out.
/// Clones share state, so the session updates it while the live pipeline reads it.
#[derive(Debug, Clone)]
pub struct MediaClock {
    state: Arc<Mutex<MediaState>>,
}

impl MediaClock {
    pub fn new(start_host_ns: u64) -> MediaClock {
        MediaClock { state: Arc::new(Mutex::new(MediaState { start_host_ns, pauses: Vec::new(), paused_since: None })) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, MediaState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Starts a pause at `host_ns`; no-op when already paused.
    pub fn pause_at(&self, host_ns: u64) {
        let mut s = self.state();
        if s.paused_since.is_none() {
            s.paused_since = Some(host_ns);
        }
    }

    /// Ends the pause at `host_ns`; no-op when not paused.
    pub fn resume_at(&self, host_ns: u64) {
        let mut s = self.state();
        if let Some(from) = s.paused_since.take() {
            s.pauses.push((from, host_ns.max(from)));
        }
    }

    /// Media milliseconds at `host_ns`; `None` inside a pause, negative before the start.
    pub fn media_ms(&self, host_ns: u64) -> Option<i64> {
        let s = self.state();
        let mut cut: u128 = 0;
        for &(from, to) in &s.pauses {
            if host_ns < from {
                break;
            }
            if host_ns < to {
                return None;
            }
            cut += (to - from) as u128;
        }
        if let Some(from) = s.paused_since
            && host_ns >= from
        {
            return None;
        }
        let ns = host_ns as i128 - s.start_host_ns as i128 - cut as i128;
        Some(ns.div_euclid(1_000_000) as i64)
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

    #[test]
    fn media_ms_cuts_pauses() {
        const S: u64 = 1_000_000_000;
        let c = MediaClock::new(0);
        c.pause_at(2 * S);
        assert_eq!(c.media_ms(3 * S), None, "open pause");
        c.pause_at(2 * S + 1); // no-op
        c.resume_at(5 * S);
        c.resume_at(6 * S); // no-op
        assert_eq!(c.media_ms(S), Some(1000));
        assert_eq!(c.media_ms(3 * S), None);
        assert_eq!(c.media_ms(6 * S), Some(3000));
    }

    #[test]
    fn media_ms_before_start_is_negative() {
        let c = MediaClock::new(5_000_000_000);
        assert_eq!(c.media_ms(4_000_000_000), Some(-1000));
    }
}
