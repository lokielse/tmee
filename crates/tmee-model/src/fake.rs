//! Scripted fakes for tests (feature `test-util`).

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crossbeam_channel::{Receiver, Sender};

use crate::live::{SttEngine, SttStream, SttUpdate, Translator};

#[derive(Default)]
pub struct FakeStt {
    prepare_error: Option<String>,
    script: Vec<SttUpdate>,
    /// Scripts of the streams with this many channels, instead of `script`.
    scripts: Vec<(u16, Vec<SttUpdate>)>,
    file_result: Vec<SttUpdate>,
    /// Per-file overrides of `file_result`, matched on the file name.
    file_results: Vec<(String, Result<Vec<SttUpdate>, String>)>,
    pushed: Arc<AtomicU64>,
    die_after_script: bool,
    /// Reports progress 0.5 and sleeps this long before preparing succeeds or fails.
    install: Option<std::time::Duration>,
    /// Streams' `finish` sleeps this long first.
    finish_delay: Option<std::time::Duration>,
}

impl FakeStt {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fail_prepare(mut self, msg: &str) -> Self {
        self.prepare_error = Some(msg.into());
        self
    }

    /// Updates emitted one per pushed 100 ms of audio.
    pub fn script(mut self, updates: Vec<SttUpdate>) -> Self {
        self.script = updates;
        self
    }

    /// Like `script`, for the streams that are started with `channels` channels: a way to tell
    /// the tracks of a recording apart.
    pub fn script_for(mut self, channels: u16, updates: Vec<SttUpdate>) -> Self {
        self.scripts.push((channels, updates));
        self
    }

    /// `prepare` behaves like an asset install: reports progress 0.5, then blocks for `d`.
    pub fn slow_prepare(mut self, d: std::time::Duration) -> Self {
        self.install = Some(d);
        self
    }

    /// Streams behave like a dead analyzer once their script is spent: `updates` disconnects
    /// and `finish` fails.
    pub fn die_after_script(mut self) -> Self {
        self.die_after_script = true;
        self
    }

    /// Streams' `finish` blocks for `d` before flushing, like a busy analyzer.
    pub fn slow_finish(mut self, d: std::time::Duration) -> Self {
        self.finish_delay = Some(d);
        self
    }

    pub fn file_result(mut self, updates: Vec<SttUpdate>) -> Self {
        self.file_result = updates;
        self
    }

    /// `transcribe_file` of the file named `file_name` returns `result` instead of the default.
    pub fn file_result_for(mut self, file_name: &str, result: Result<Vec<SttUpdate>, String>) -> Self {
        self.file_results.push((file_name.into(), result));
        self
    }

    /// Frames (samples per channel) pushed to all streams so far.
    pub fn pushed_frames(&self) -> u64 {
        self.pushed.load(Ordering::SeqCst)
    }
}

impl SttEngine for FakeStt {
    fn prepare(&self, _locale: &str, progress: &mut dyn FnMut(f64)) -> Result<(), String> {
        if let Some(d) = self.install {
            progress(0.5);
            std::thread::sleep(d);
        }
        if let Some(e) = &self.prepare_error {
            return Err(e.clone());
        }
        progress(1.0);
        Ok(())
    }

    fn start(&self, _locale: &str, sample_rate: u32, channels: u16) -> Result<Box<dyn SttStream>, String> {
        let (tx, rx) = crossbeam_channel::unbounded();
        Ok(Box::new(FakeStream {
            tx: Some(tx),
            die_after_script: self.die_after_script,
            rx,
            script: self.scripts.iter().find(|(c, _)| *c == channels).map_or(&self.script, |(_, s)| s).iter().cloned().collect(),
            pushed: self.pushed.clone(),
            frames_per_step: (sample_rate as u64 / 10).max(1),
            channels: channels.max(1) as u64,
            carry: 0,
            tail: None,
            finish_delay: self.finish_delay,
        }))
    }

    fn transcribe_file(&self, path: &Path, _locale: &str) -> Result<Vec<SttUpdate>, String> {
        let name = path.file_name().and_then(|n| n.to_str());
        match self.file_results.iter().find(|(n, _)| Some(n.as_str()) == name) {
            Some((_, r)) => r.clone(),
            None => Ok(self.file_result.clone()),
        }
    }
}

struct FakeStream {
    /// `None` once the stream died.
    tx: Option<Sender<SttUpdate>>,
    die_after_script: bool,
    rx: Receiver<SttUpdate>,
    script: VecDeque<SttUpdate>,
    pushed: Arc<AtomicU64>,
    frames_per_step: u64,
    channels: u64,
    carry: u64,
    /// The last emitted update while it is volatile; `finish` sends it again as a final.
    tail: Option<SttUpdate>,
    finish_delay: Option<std::time::Duration>,
}

impl SttStream for FakeStream {
    fn push(&mut self, interleaved: &[f32]) {
        let frames = interleaved.len() as u64 / self.channels;
        self.pushed.fetch_add(frames, Ordering::SeqCst);
        self.carry += frames;
        while self.carry >= self.frames_per_step {
            self.carry -= self.frames_per_step;
            if let Some(u) = self.script.pop_front() {
                self.tail = (!u.is_final).then(|| u.clone());
                if let Some(tx) = &self.tx {
                    let _ = tx.send(u);
                }
            }
            if self.die_after_script && self.script.is_empty() {
                self.tx = None;
            }
        }
    }

    fn updates(&self) -> Receiver<SttUpdate> {
        self.rx.clone()
    }

    /// Like the real engine, a trailing volatile result becomes a final.
    fn finish(self: Box<Self>) -> Result<(), String> {
        if let Some(d) = self.finish_delay {
            std::thread::sleep(d);
        }
        let Some(tx) = self.tx else { return Err("speech analyzer died".into()) };
        if let Some(u) = self.tail {
            let _ = tx.send(SttUpdate { is_final: true, ..u });
        }
        Ok(())
    }
}

pub struct FakeTranslator {
    /// Calls that fail before the translator starts working (`usize::MAX` = always).
    fail_first: usize,
    calls: AtomicUsize,
}

impl FakeTranslator {
    pub fn new() -> Self {
        Self::failing_first(0)
    }

    pub fn failing() -> Self {
        Self::failing_first(usize::MAX)
    }

    /// Fails the first `n` calls, then translates.
    pub fn failing_first(n: usize) -> Self {
        Self { fail_first: n, calls: AtomicUsize::new(0) }
    }
}

impl Default for FakeTranslator {
    fn default() -> Self {
        Self::new()
    }
}

impl Translator for FakeTranslator {
    fn translate(&self, text: &str) -> Result<String, String> {
        if self.calls.fetch_add(1, Ordering::SeqCst) < self.fail_first { Err("translation unavailable".into()) } else { Ok(format!("[zh] {text}")) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_emits_one_update_per_100ms() {
        let u = |t: &str| SttUpdate { is_final: true, text: t.into(), start_s: 0.0, end_s: 1.0 };
        let stt = FakeStt::new().script(vec![u("a"), u("b")]);
        let mut s = stt.start("en-US", 1000, 1).unwrap();
        let rx = s.updates();
        s.push(&[0.0; 250]);
        assert_eq!(rx.try_iter().count(), 2);
        assert_eq!(stt.pushed_frames(), 250);
        assert_eq!(FakeTranslator::new().translate("hi").unwrap(), "[zh] hi");
        assert!(FakeTranslator::failing().translate("hi").is_err());
        let t = FakeTranslator::failing_first(1);
        assert!(t.translate("hi").is_err());
        assert!(t.translate("hi").is_ok());
    }

    #[test]
    fn finish_turns_a_trailing_volatile_into_a_final() {
        let v = SttUpdate { is_final: false, text: "tail".into(), start_s: 0.0, end_s: 1.0 };
        let stt = FakeStt::new().script(vec![v.clone()]);
        let mut s = stt.start("en-US", 1000, 1).unwrap();
        let rx = s.updates();
        s.push(&[0.0; 100]);
        s.finish().unwrap();
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![v.clone(), SttUpdate { is_final: true, ..v }]);
    }
}
