//! Track writer: drains an `AudioFrame` channel into a crash-safe CAF file on its own thread.
//!
//! Timeline rule: the file is a continuous timeline starting at the first written frame's host
//! time, with paused time cut out. The writer tracks where the next frame is expected
//! (`first + frames written / rate + paused time since the first frame`). A frame whose host time is
//! more than [`GAP_TOLERANCE`] after that (capture restarted, Bluetooth profile switch, frames lost
//! on the bus) is preceded by silence filling the gap, so later audio stays at its real time. A
//! frame more than [`GAP_TOLERANCE`] early is written anyway and only counted (`late_frames`).
//!
//! Pause rule: pauses are host-time intervals (`pause_at` / `resume_at`). A frame whose host time
//! falls inside a pause is dropped, whenever it is dequeued, and paused time is not a gap.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError};
use tmee_model::AudioFrame;
use tmee_model::clock::host_time_now_ns;

use crate::caf::CafWriter;

const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const SYNC_INTERVAL: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Timeline differences up to this are capture jitter, not gaps.
pub const GAP_TOLERANCE: Duration = Duration::from_millis(50);
/// A gap longer than this is logged (it is still filled, in chunks of one second).
const LONG_GAP: Duration = Duration::from_secs(600);
/// A frame stamped this far in the future cannot be real; it is written without a gap fill.
const FUTURE_SLACK_NS: u64 = 1_000_000_000;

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

/// Pause intervals `[start, end)` on the host clock; the last one may still be open.
#[derive(Default)]
struct PauseLog {
    intervals: Vec<(u64, Option<u64>)>,
}

impl PauseLog {
    fn contains(&self, t: u64) -> bool {
        self.intervals.iter().any(|&(s, e)| t >= s && e.is_none_or(|e| t < e))
    }

    /// Total length of the closed pauses that lie within `[from, to]`.
    fn paused_between(&self, from: u64, to: u64) -> u64 {
        self.intervals.iter().filter_map(|&(s, e)| e.filter(|&e| s >= from && e <= to).map(|e| e - s)).sum()
    }
}

pub struct TrackWriter {
    pauses: Arc<Mutex<PauseLog>>,
    frames: Arc<AtomicU64>,
    dropped_mismatch: Arc<AtomicU64>,
    silence_frames: Arc<AtomicU64>,
    late_frames: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<io::Result<u64>>,
}

#[derive(Clone)]
struct Shared {
    pauses: Arc<Mutex<PauseLog>>,
    frames: Arc<AtomicU64>,
    dropped_mismatch: Arc<AtomicU64>,
    silence_frames: Arc<AtomicU64>,
    late_frames: Arc<AtomicU64>,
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
            pauses: Arc::default(),
            frames: Arc::new(AtomicU64::new(0)),
            dropped_mismatch: Arc::new(AtomicU64::new(0)),
            silence_frames: Arc::new(AtomicU64::new(0)),
            late_frames: Arc::new(AtomicU64::new(0)),
            failed: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let thread_sh = sh.clone();
        let thread = std::thread::Builder::new()
            .name("tmee-track-writer".into())
            .spawn(move || run(sink, sample_rate, channels, rx, thread_sh))?;
        Ok(TrackWriter {
            pauses: sh.pauses,
            frames: sh.frames,
            dropped_mismatch: sh.dropped_mismatch,
            silence_frames: sh.silence_frames,
            late_frames: sh.late_frames,
            failed: sh.failed,
            stop: sh.stop,
            thread,
        })
    }

    fn pauses(&self) -> std::sync::MutexGuard<'_, PauseLog> {
        self.pauses.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Starts a pause at `host_ns`: frames stamped from then on are dropped. No-op while paused.
    pub fn pause_at(&self, host_ns: u64) {
        let mut p = self.pauses();
        if p.intervals.last().is_none_or(|(_, e)| e.is_some()) {
            p.intervals.push((host_ns, None));
        }
    }

    /// Ends the current pause at `host_ns`. No-op when not paused.
    pub fn resume_at(&self, host_ns: u64) {
        if let Some((s, e @ None)) = self.pauses().intervals.last_mut() {
            *e = Some(host_ns.max(*s));
        }
    }

    /// Cloneable counter of frames written so far, silence fills included (for health checks).
    pub fn frames_written(&self) -> Arc<AtomicU64> {
        self.frames.clone()
    }

    /// Cloneable counter of frames dropped because their sample rate or channel count
    /// differs from the writer's fixed format (a capture-layer bug the health monitor should surface).
    pub fn dropped_mismatch(&self) -> Arc<AtomicU64> {
        self.dropped_mismatch.clone()
    }

    /// Cloneable counter of silent frames inserted to fill capture gaps.
    pub fn silence_frames(&self) -> Arc<AtomicU64> {
        self.silence_frames.clone()
    }

    /// Cloneable counter of frames that arrived earlier than the timeline expected (written anyway).
    pub fn late_frames(&self) -> Arc<AtomicU64> {
        self.late_frames.clone()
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

/// Where the track's timeline stands: its first frame and what was written since.
struct Timeline {
    rate: u64,
    channels: usize,
    first_ns: Option<u64>,
    written: u64,
    late_logged: bool,
}

impl Timeline {
    /// Host time at which the next frame is expected.
    fn expected_ns(&self, first: u64, t: u64, pauses: &PauseLog) -> u64 {
        first + (self.written as u128 * 1_000_000_000 / self.rate as u128) as u64 + pauses.paused_between(first, t)
    }
}

fn run<S: Sink>(mut sink: S, sample_rate: u32, channels: u16, rx: Receiver<AudioFrame>, sh: Shared) -> io::Result<u64> {
    let mut last_flush = Instant::now();
    let mut last_sync = Instant::now();
    let mut tl = Timeline { rate: sample_rate.max(1) as u64, channels: channels.max(1) as usize, first_ns: None, written: 0, late_logged: false };
    let tolerance = GAP_TOLERANCE.as_nanos() as u64;
    let result = (|| -> io::Result<()> {
        let handle = |f: AudioFrame, sink: &mut S, tl: &mut Timeline| -> io::Result<()> {
            let t = f.host_time_ns;
            let pauses = sh.pauses.lock().unwrap_or_else(|p| p.into_inner());
            if pauses.contains(t) {
                return Ok(());
            }
            if f.sample_rate != sample_rate || f.channels != channels {
                sh.dropped_mismatch.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            match tl.first_ns {
                None => tl.first_ns = Some(t),
                Some(first) => {
                    let expected = tl.expected_ns(first, t, &pauses);
                    if t > expected + tolerance {
                        if t > host_time_now_ns() + FUTURE_SLACK_NS {
                            eprintln!("tmee: writer: frame stamped in the future ({t} ns); not filling a gap");
                        } else {
                            drop(pauses);
                            fill_silence(sink, tl, &sh, t - expected)?;
                        }
                    } else if t + tolerance < expected {
                        sh.late_frames.fetch_add(1, Ordering::Relaxed);
                        if !std::mem::replace(&mut tl.late_logged, true) {
                            eprintln!("tmee: writer: a frame arrived {} ms ahead of the track timeline; writing it anyway", (expected - t) / 1_000_000);
                        }
                    }
                }
            }
            let n = sink.write_f32(&f.samples)?;
            tl.written += n;
            sh.frames.fetch_add(n, Ordering::Relaxed);
            Ok(())
        };
        loop {
            if sh.stop.load(Ordering::Acquire) {
                while let Ok(f) = rx.try_recv() {
                    handle(f, &mut sink, &mut tl)?;
                }
                return Ok(());
            }
            match rx.recv_timeout(POLL_INTERVAL) {
                Ok(f) => handle(f, &mut sink, &mut tl)?,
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

/// Writes `gap_ns` of silence, one second at a time.
fn fill_silence<S: Sink>(sink: &mut S, tl: &mut Timeline, sh: &Shared, gap_ns: u64) -> io::Result<()> {
    if gap_ns > LONG_GAP.as_nanos() as u64 {
        eprintln!("tmee: writer: capture gap of {} s; filling it with silence", gap_ns / 1_000_000_000);
    }
    let mut left = (gap_ns as u128 * tl.rate as u128 / 1_000_000_000) as u64;
    let chunk = vec![0.0f32; tl.rate as usize * tl.channels];
    while left > 0 {
        let frames = left.min(tl.rate) as usize;
        let n = sink.write_f32(&chunk[..frames * tl.channels])?;
        tl.written += n;
        left -= n.min(left);
        sh.frames.fetch_add(n, Ordering::Relaxed);
        sh.silence_frames.fetch_add(n, Ordering::Relaxed);
        if n == 0 {
            break;
        }
    }
    Ok(())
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
    fn stop_drains_queue() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("w.caf");
        let (tx, rx) = crossbeam_channel::bounded(16);
        let w = TrackWriter::start(&path, 48_000, 1, rx).unwrap();
        for _ in 0..3 {
            tx.send(frame(10)).unwrap();
        }
        assert_eq!(w.stop().unwrap(), 30);
        assert_eq!(read_caf(&path).unwrap().samples.len(), 30);
    }

    const RATE: u64 = 48_000;
    const MS: u64 = 1_000_000;

    /// A fixed base far enough in the past that no test stamp is "in the future".
    fn base() -> u64 {
        static BASE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        *BASE.get_or_init(|| host_time_now_ns().saturating_sub(60_000 * MS))
    }

    /// `n` frames of 0.25 stamped `at_ms` after `base()`.
    fn frame_at(at_ms: u64, n: usize) -> AudioFrame {
        AudioFrame { host_time_ns: base() + at_ms * MS, ..frame(n) }
    }

    #[test]
    fn gap_in_host_time_is_filled_with_silence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("g.caf");
        let (tx, rx) = crossbeam_channel::unbounded();
        let w = TrackWriter::start(&path, 48_000, 1, rx).unwrap();
        let (silence, late) = (w.silence_frames(), w.late_frames());
        // 0.5 s, then the capture skips 1 s, then 0.5 s more.
        for i in 0..50 {
            tx.send(frame_at(i * 10, 480)).unwrap();
        }
        for i in 0..50 {
            tx.send(frame_at(1_500 + i * 10, 480)).unwrap();
        }
        let total = w.stop().unwrap();
        assert_eq!(total, 2 * RATE, "frames match the wall time");
        assert_eq!(silence.load(Ordering::Relaxed), RATE);
        assert_eq!(late.load(Ordering::Relaxed), 0);
        let s = read_caf(&path).unwrap().samples;
        assert!(s[..24_000].iter().all(|&v| v != 0));
        assert!(s[24_000..72_000].iter().all(|&v| v == 0), "the skipped second is silent");
        assert!(s[72_000..].iter().all(|&v| v != 0));
    }

    #[test]
    fn jitter_below_tolerance_is_not_a_gap_and_early_frames_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.caf");
        let (tx, rx) = crossbeam_channel::unbounded();
        let w = TrackWriter::start(&path, 48_000, 1, rx).unwrap();
        let (silence, late) = (w.silence_frames(), w.late_frames());
        tx.send(frame_at(0, 480)).unwrap();
        tx.send(frame_at(40, 480)).unwrap(); // 30 ms late: jitter
        tx.send(frame_at(20, 480)).unwrap(); // expected at 20 ms
        tx.send(frame_at(0, 480)).unwrap(); // 30 ms early: jitter
        tx.send(frame_at(40, 4_800)).unwrap(); // on time; the timeline is now at 140 ms
        tx.send(frame_at(60, 480)).unwrap(); // 80 ms early: counted, still written
        assert_eq!(w.stop().unwrap(), 5 * 480 + 4_800);
        assert_eq!(silence.load(Ordering::Relaxed), 0);
        assert_eq!(late.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn pause_by_host_time_drops_frames_and_is_not_a_gap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.caf");
        let (tx, rx) = crossbeam_channel::unbounded();
        let w = TrackWriter::start(&path, 48_000, 1, rx).unwrap();
        let silence = w.silence_frames();
        let b = base();
        w.pause_at(b + 1_000 * MS);
        w.pause_at(b + 1_100 * MS); // already paused: ignored
        w.resume_at(b + 2_000 * MS);
        w.resume_at(b + 2_500 * MS); // not paused: ignored
        // 3 s of 100 ms frames; the second in the middle falls inside the pause.
        for i in 0..30 {
            tx.send(frame_at(i * 100, 4_800)).unwrap();
        }
        assert_eq!(w.stop().unwrap(), 2 * RATE);
        assert_eq!(silence.load(Ordering::Relaxed), 0);
        assert!(read_caf(&path).unwrap().samples.iter().all(|&v| v != 0), "no silence inserted for the pause");
    }

    #[test]
    fn open_pause_drops_frames_queued_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("o.caf");
        let (tx, rx) = crossbeam_channel::unbounded();
        let w = TrackWriter::start(&path, 48_000, 1, rx).unwrap();
        w.pause_at(base() + 100 * MS);
        tx.send(frame_at(0, 480)).unwrap(); // before the pause: kept
        tx.send(frame_at(100, 480)).unwrap();
        tx.send(frame_at(200, 480)).unwrap();
        assert_eq!(w.stop().unwrap(), 480);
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
