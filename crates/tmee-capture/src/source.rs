//! Capture source traits and a fake audio source for tests.

use std::path::Path;

use tmee_model::{FrameBus, TrackKind};

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("device unavailable: {0}")]
    DeviceUnavailable(String),
    #[error("{0}")]
    Other(String),
}

/// A live audio producer. Every frame it publishes must match `format()`.
pub trait AudioSource: Send {
    fn kind(&self) -> TrackKind;
    /// Fixed `(sample_rate, channels)` of the frames this source publishes, known before `start`
    /// so the track file can be created up front.
    fn format(&self) -> (u32, u16);
    fn start(&mut self, bus: FrameBus) -> Result<(), CaptureError>;
    fn stop(&mut self) -> Result<(), CaptureError>;
}

/// Screen video recorder writing to `out`. Failure must never affect audio.
pub trait VideoSource: Send {
    fn start(&mut self, out: &Path) -> Result<(), CaptureError>;
    fn stop(&mut self) -> Result<(), CaptureError>;
    /// `Some(reason)` once the source died after starting (window closed, encoder error...).
    fn failed(&self) -> Option<String>;
    /// Playable duration of what this source wrote to `out`, `None` if missing or unreadable.
    /// The session calls it after `stop` to decide whether the video is kept. It lives on the
    /// trait (instead of the session calling `media_duration_ms` directly) so the session stays
    /// platform-agnostic and tests can fake a recording without a real mp4.
    fn recorded_duration_ms(&self, out: &Path) -> Option<u64>;
    /// While paused the source records nothing and the paused time is cut from the file, so the
    /// video timeline matches the (equally cut) audio timeline. Called only on state changes.
    fn set_paused(&mut self, paused: bool);
    /// Host time (`host_time_now_ns` timeline) of the file's time zero, i.e. its first frame, once
    /// one was written. The session derives the screen track's `start_offset_ms` from it.
    fn first_frame_host_ns(&self) -> Option<u64>;
}

#[cfg(any(test, feature = "test-util"))]
pub use fake::FakeAudioSource;

#[cfg(any(test, feature = "test-util"))]
mod fake {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use super::{AudioSource, CaptureError};
    use tmee_model::clock::host_time_now_ns;
    use tmee_model::{AudioFrame, FrameBus, TrackKind};

    /// Publishes a sine (440 Hz by default), `frames_per_tick` frames every `tick`, from its own thread.
    /// Host times start at `host_time_now_ns()` when `start` is called and advance by the audio duration.
    /// The frames cover the time from `start` to `stop`, also when the thread is woken up late.
    pub struct FakeAudioSource {
        kind: TrackKind,
        sample_rate: u32,
        channels: u16,
        frames_per_tick: usize,
        tick: Duration,
        frequency: f32,
        amplitude: f32,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl FakeAudioSource {
        pub fn new(kind: TrackKind, sample_rate: u32, channels: u16, frames_per_tick: usize, tick: Duration) -> Self {
            Self { kind, sample_rate, channels, frames_per_tick, tick, frequency: 440.0, amplitude: 0.25, stop: Arc::new(AtomicBool::new(false)), thread: None }
        }
    }

    impl FakeAudioSource {
        /// Sine frequency in Hz (default 440), to tell tracks apart in tests.
        pub fn with_frequency(mut self, hz: f32) -> Self {
            self.frequency = hz;
            self
        }

        /// Peak amplitude (default 0.25); 0.0 publishes exact zeros (digital silence).
        pub fn with_amplitude(mut self, amplitude: f32) -> Self {
            self.amplitude = amplitude;
            self
        }
    }

    impl Drop for FakeAudioSource {
        fn drop(&mut self) {
            let _ = AudioSource::stop(self);
        }
    }

    impl AudioSource for FakeAudioSource {
        fn kind(&self) -> TrackKind {
            self.kind
        }

        fn format(&self) -> (u32, u16) {
            (self.sample_rate, self.channels)
        }

        fn start(&mut self, bus: FrameBus) -> Result<(), CaptureError> {
            if self.thread.is_some() {
                return Err(CaptureError::Other("already started".into()));
            }
            self.stop.store(false, Ordering::Relaxed);
            let (kind, rate, ch, n, tick, hz, amp) =
                (self.kind, self.sample_rate, self.channels, self.frames_per_tick, self.tick, self.frequency, self.amplitude);
            let stop = self.stop.clone();
            let (t0, base) = (Instant::now(), host_time_now_ns());
            self.thread = Some(
                std::thread::Builder::new()
                    .name("tmee-fake-audio".into())
                    .spawn(move || {
                        let mut emitted: u64 = 0;
                        let mut ticks: u32 = 0;
                        // When stopped, only the frames that are overdue at that moment are still published.
                        let mut end = None;
                        loop {
                            if end.is_none() && stop.load(Ordering::Relaxed) {
                                end = Some(Instant::now());
                            }
                            if end.is_some_and(|end| tick.is_zero() || t0 + tick * ticks >= end) {
                                break;
                            }
                            let mut samples = Vec::with_capacity(n * ch as usize);
                            for i in 0..n as u64 {
                                let t = (emitted + i) as f32 / rate as f32;
                                let v = amp * (2.0 * std::f32::consts::PI * hz * t).sin();
                                samples.extend(std::iter::repeat_n(v, ch as usize));
                            }
                            bus.publish(AudioFrame {
                                track: kind,
                                host_time_ns: base + emitted * 1_000_000_000 / rate as u64,
                                sample_rate: rate,
                                channels: ch,
                                samples: samples.into(),
                            });
                            emitted += n as u64;
                            ticks += 1;
                            // Absolute deadlines: no drift from per-iteration overhead.
                            let deadline = t0 + tick * ticks;
                            if let Some(wait) = deadline.checked_duration_since(Instant::now()) {
                                std::thread::sleep(wait);
                            }
                        }
                    })
                    .map_err(|e| CaptureError::Other(e.to_string()))?,
            );
            Ok(())
        }

        fn stop(&mut self) -> Result<(), CaptureError> {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                t.join().map_err(|_| CaptureError::Other("fake source thread panicked".into()))?;
            }
            Ok(())
        }
    }
}
