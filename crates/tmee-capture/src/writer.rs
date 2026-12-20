//! Track writer: drains an `AudioFrame` channel into a crash-safe CAF file on its own thread.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError};
use tmee_model::AudioFrame;

use crate::caf::CafWriter;

const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const SYNC_INTERVAL: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Destination for the writer loop; `CafWriter` in production, a failing mock in tests.
trait Sink: Send + 'static {
    fn write_f32(&mut self, samples: &[f32]) -> io::Result<u64>;
    fn flush(&mut self) -> io::Result<()>;
    fn sync(&mut self) -> io::Result<()>;
    fn finish(self) -> io::Result<u64>;
}

impl Sink for CafWriter {
    fn write_f32(&mut self, samples: &[f32]) -> io::Result<u64> {
        CafWriter::write_f32(self, samples)
    }
    fn flush(&mut self) -> io::Result<()> {
        CafWriter::flush(self)
    }
    fn sync(&mut self) -> io::Result<()> {
        CafWriter::sync(self)
    }
    fn finish(self) -> io::Result<u64> {
        CafWriter::finish(self)
    }
}

pub struct TrackWriter {
    paused: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    dropped_mismatch: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<io::Result<u64>>,
}

struct Shared {
    paused: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    dropped_mismatch: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl TrackWriter {
    /// Create the file and start the writer thread. The format is fixed by the caller.
    /// The thread ends when the channel disconnects or `stop` is called; frames already
    /// queued are written first.
    pub fn start(path: &Path, sample_rate: u32, channels: u16, rx: Receiver<AudioFrame>) -> io::Result<TrackWriter> {
        Self::start_with(CafWriter::create(path, sample_rate, channels)?, sample_rate, channels, rx)
    }

    fn start_with<S: Sink>(sink: S, sample_rate: u32, channels: u16, rx: Receiver<AudioFrame>) -> io::Result<TrackWriter> {
        let sh = Shared {
            paused: Arc::new(AtomicBool::new(false)),
            frames: Arc::new(AtomicU64::new(0)),
            dropped_mismatch: Arc::new(AtomicU64::new(0)),
            failed: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let me = TrackWriter {
            paused: sh.paused.clone(),
            frames: sh.frames.clone(),
            dropped_mismatch: sh.dropped_mismatch.clone(),
            failed: sh.failed.clone(),
            stop: sh.stop.clone(),
            thread: std::thread::Builder::new()
                .name("tmee-track-writer".into())
                .spawn(move || run(sink, sample_rate, channels, rx, sh))?,
        };
        Ok(me)
    }

    /// While paused, frames are dropped. Pause is evaluated when the writer thread
    /// dequeues a frame, not when it was sent, so frames queued before `set_paused(true)`
    /// but not yet dequeued are dropped too.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Cloneable counter of frames written so far (for health checks).
    pub fn frames_written(&self) -> Arc<AtomicU64> {
        self.frames.clone()
    }

    /// Cloneable counter of frames dropped because their sample rate or channel count
    /// differs from the writer's fixed format (a capture-layer bug the health monitor should surface).
    pub fn dropped_mismatch(&self) -> Arc<AtomicU64> {
        self.dropped_mismatch.clone()
    }

    /// True once a write/flush/sync failed (e.g. disk full). The writer stops consuming;
    /// the error itself is returned by `stop()`.
    pub fn is_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    /// Cloneable failure flag for health checks.
    pub fn failed_flag(&self) -> Arc<AtomicBool> {
        self.failed.clone()
    }

    /// Drain frames already queued, patch the data size and close the file.
    /// Returns total frames written, or the first I/O error. Works whether or not senders are still alive.
    pub fn stop(self) -> io::Result<u64> {
        self.stop.store(true, Ordering::Release);
        self.thread.join().map_err(|_| io::Error::other("track writer thread panicked"))?
    }
}

fn run<S: Sink>(mut sink: S, sample_rate: u32, channels: u16, rx: Receiver<AudioFrame>, sh: Shared) -> io::Result<u64> {
    let mut last_flush = Instant::now();
    let mut last_sync = Instant::now();
    let result = (|| -> io::Result<()> {
        let handle = |f: AudioFrame, sink: &mut S| -> io::Result<()> {
            if sh.paused.load(Ordering::Relaxed) {
                return Ok(());
            }
            if f.sample_rate != sample_rate || f.channels != channels {
                sh.dropped_mismatch.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            let n = sink.write_f32(&f.samples)?;
            sh.frames.fetch_add(n, Ordering::Relaxed);
            Ok(())
        };
        loop {
            if sh.stop.load(Ordering::Acquire) {
                while let Ok(f) = rx.try_recv() {
                    handle(f, &mut sink)?;
                }
                return Ok(());
            }
            match rx.recv_timeout(POLL_INTERVAL) {
                Ok(f) => handle(f, &mut sink)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            if last_sync.elapsed() >= SYNC_INTERVAL {
                sink.sync()?;
                last_sync = Instant::now();
                last_flush = last_sync;
            } else if last_flush.elapsed() >= FLUSH_INTERVAL {
                sink.flush()?;
                last_flush = Instant::now();
            }
        }
    })();
    match result {
        Ok(()) => sink.finish(),
        Err(e) => {
            sh.failed.store(true, Ordering::Release);
            let _ = sink.finish(); // best-effort size patch
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caf::read_caf;
    use tmee_model::TrackKind;

    fn frame(n: usize) -> AudioFrame {
        AudioFrame { track: TrackKind::Mic, host_time_ns: 0, sample_rate: 48_000, channels: 1, samples: vec![0.25; n].into() }
    }

    #[test]
    fn stop_drains_queue_and_pause_drops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("w.caf");
        let (tx, rx) = crossbeam_channel::bounded(16);
        let w = TrackWriter::start(&path, 48_000, 1, rx).unwrap();
        tx.send(frame(100)).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        w.set_paused(true);
        tx.send(frame(50)).unwrap(); // dropped
        std::thread::sleep(Duration::from_millis(200));
        w.set_paused(false);
        for _ in 0..3 {
            tx.send(frame(10)).unwrap();
        }
        assert_eq!(w.stop().unwrap(), 130);
        let audio = read_caf(&path).unwrap();
        assert_eq!(audio.samples.len(), 130);
    }

    #[test]
    fn mismatched_frames_are_counted_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.caf");
        let (tx, rx) = crossbeam_channel::bounded(16);
        let w = TrackWriter::start(&path, 48_000, 1, rx).unwrap();
        let mut bad = frame(10);
        bad.sample_rate = 44_100;
        tx.send(bad).unwrap();
        tx.send(frame(10)).unwrap();
        let dropped = w.dropped_mismatch();
        assert_eq!(w.stop().unwrap(), 10);
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn partial_frame_is_trimmed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.caf");
        let mut f = frame(5);
        f.channels = 2;
        let (tx, rx) = crossbeam_channel::bounded(4);
        let w = TrackWriter::start(&path, 48_000, 2, rx).unwrap();
        tx.send(f).unwrap(); // 5 samples, 2 channels -> 2 frames, 1 sample dropped
        assert_eq!(w.stop().unwrap(), 2);
        assert_eq!(read_caf(&path).unwrap().samples.len(), 4);
    }

    struct FailSink {
        finished: Arc<AtomicBool>,
    }
    impl Sink for FailSink {
        fn write_f32(&mut self, _: &[f32]) -> io::Result<u64> {
            Err(io::Error::other("disk full"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn sync(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn finish(self) -> io::Result<u64> {
            self.finished.store(true, Ordering::SeqCst);
            Ok(0)
        }
    }

    #[test]
    fn write_failure_sets_failed_attempts_finish_and_stop_errs() {
        let finished = Arc::new(AtomicBool::new(false));
        let (tx, rx) = crossbeam_channel::bounded(4);
        let w = TrackWriter::start_with(FailSink { finished: finished.clone() }, 48_000, 1, rx).unwrap();
        tx.send(frame(10)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !w.is_failed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(w.is_failed());
        assert!(finished.load(Ordering::SeqCst));
        assert_eq!(w.stop().unwrap_err().to_string(), "disk full");
    }
}
