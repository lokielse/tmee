//! Non-blocking fan-out of audio frames from capture threads to subscribers.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};

use crate::AudioFrame;

struct Subscriber {
    tx: Sender<AudioFrame>,
    dropped: AtomicU64,
}

/// Cloneable handle; all clones share the same subscriber list.
///
/// `publish` never blocks: a subscriber whose queue is full loses the frame and its
/// dropped counter is incremented, so a slow consumer can never stall capture.
#[derive(Clone, Default)]
pub struct FrameBus {
    subs: Arc<Mutex<Vec<Arc<Subscriber>>>>,
}

impl FrameBus {
    pub fn new() -> FrameBus {
        FrameBus::default()
    }

    /// Adds a subscriber with a queue of `capacity` frames (at least 1).
    /// Subscribers are never removed; `dropped()` indexes follow subscription order.
    pub fn subscribe(&self, capacity: usize) -> Receiver<AudioFrame> {
        let (tx, rx) = bounded(capacity.max(1));
        self.subs.lock().unwrap_or_else(|p| p.into_inner()).push(Arc::new(Subscriber { tx, dropped: AtomicU64::new(0) }));
        rx
    }

    /// `try_send` to every subscriber. Frames are `Arc`-backed, so cloning is cheap.
    pub fn publish(&self, f: AudioFrame) {
        // Snapshot so the lock is not held while sending.
        let subs: Vec<Arc<Subscriber>> = self.subs.lock().unwrap_or_else(|p| p.into_inner()).clone();
        for s in &subs {
            match s.tx.try_send(f.clone()) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    s.dropped.fetch_add(1, Ordering::Relaxed);
                }
                Err(TrySendError::Disconnected(_)) => {} // receiver gone: nothing to deliver to
            }
        }
    }

    /// Frames dropped per subscriber because its queue was full, in subscription order.
    pub fn dropped(&self) -> Vec<u64> {
        self.subs.lock().unwrap_or_else(|p| p.into_inner()).iter().map(|s| s.dropped.load(Ordering::Relaxed)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TrackKind;

    fn frame() -> AudioFrame {
        AudioFrame { track: TrackKind::Mic, host_time_ns: 0, sample_rate: 48_000, channels: 1, samples: vec![0.0; 4].into() }
    }

    #[test]
    fn full_subscriber_drops_without_blocking_others() {
        let bus = FrameBus::new();
        let slow = bus.subscribe(1);
        let fast = bus.subscribe(8);
        for _ in 0..5 {
            bus.publish(frame());
        }
        assert_eq!(bus.dropped(), vec![4, 0]);
        assert_eq!(slow.try_iter().count(), 1);
        assert_eq!(fast.try_iter().count(), 5);
    }

    #[test]
    fn clones_share_subscribers_and_dead_receivers_are_ignored() {
        let bus = FrameBus::new();
        let rx = bus.subscribe(4);
        bus.clone().publish(frame());
        assert_eq!(rx.try_iter().count(), 1);
        drop(rx);
        bus.publish(frame());
        assert_eq!(bus.dropped(), vec![0]);
    }
}
