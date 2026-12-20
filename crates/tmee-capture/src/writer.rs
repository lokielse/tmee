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
const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub struct TrackWriter {
    paused: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<io::Result<u64>>,
}

impl TrackWriter {
    /// Create the file and start the writer thread. The format is fixed by the caller.
    /// The thread ends when the channel disconnects or `stop` is called; frames already
    /// queued are written first.
    pub fn start(path: &Path, sample_rate: u32, channels: u16, rx: Receiver<AudioFrame>) -> io::Result<TrackWriter> {
        let mut caf = CafWriter::create(path, sample_rate, channels)?;
        let paused = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (p, n, st) = (paused.clone(), frames.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("tmee-track-writer".into()).spawn(move || {
            let mut last_flush = Instant::now();
            let mut handle = |f: AudioFrame, caf: &mut CafWriter| -> io::Result<()> {
                if p.load(Ordering::Relaxed) || f.sample_rate != sample_rate || f.channels != channels {
                    return Ok(());
                }
                caf.write_f32(&f.samples)?;
                n.fetch_add((f.samples.len() / channels as usize) as u64, Ordering::Relaxed);
                Ok(())
            };
            loop {
                if st.load(Ordering::Acquire) {
                    // Drain whatever is already queued, then finish.
                    while let Ok(f) = rx.try_recv() {
                        handle(f, &mut caf)?;
                    }
                    break;
                }
                match rx.recv_timeout(POLL_INTERVAL) {
                    Ok(f) => handle(f, &mut caf)?,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                if last_flush.elapsed() >= FLUSH_INTERVAL {
                    caf.flush()?;
                    last_flush = Instant::now();
                }
            }
            caf.finish()
        })?;
        Ok(TrackWriter { paused, frames, stop, thread })
    }

    /// While paused, received frames are dropped (not written).
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Cloneable counter of frames written so far (for health checks).
    pub fn frames_written(&self) -> Arc<AtomicU64> {
        self.frames.clone()
    }

    /// Drain frames already queued, patch the data size and close the file.
    /// Returns total frames written. Works whether or not senders are still alive.
    pub fn stop(self) -> io::Result<u64> {
        self.stop.store(true, Ordering::Release);
        self.thread.join().map_err(|_| io::Error::other("track writer thread panicked"))?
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
}
