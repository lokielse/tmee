//! Scripted fakes for tests (feature `test-util`).

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crossbeam_channel::{Receiver, Sender};

use crate::live::{SttEngine, SttStream, SttUpdate, Translator};

#[derive(Default)]
pub struct FakeStt {
    prepare_error: Option<String>,
    script: Vec<SttUpdate>,
    file_result: Vec<SttUpdate>,
    pushed: Arc<AtomicU64>,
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

    pub fn file_result(mut self, updates: Vec<SttUpdate>) -> Self {
        self.file_result = updates;
        self
    }

    /// Frames (samples per channel) pushed to all streams so far.
    pub fn pushed_frames(&self) -> u64 {
        self.pushed.load(Ordering::SeqCst)
    }
}

impl SttEngine for FakeStt {
    fn prepare(&self, _locale: &str, progress: &mut dyn FnMut(f64)) -> Result<(), String> {
        if let Some(e) = &self.prepare_error {
            return Err(e.clone());
        }
        progress(1.0);
        Ok(())
    }

    fn start(&self, _locale: &str, sample_rate: u32, channels: u16) -> Result<Box<dyn SttStream>, String> {
        let (tx, rx) = crossbeam_channel::unbounded();
        Ok(Box::new(FakeStream {
            tx,
            rx,
            script: self.script.iter().cloned().collect(),
            pushed: self.pushed.clone(),
            frames_per_step: (sample_rate as u64 / 10).max(1),
            channels: channels.max(1) as u64,
            carry: 0,
        }))
    }

    fn transcribe_file(&self, _path: &Path, _locale: &str) -> Result<Vec<SttUpdate>, String> {
        Ok(self.file_result.clone())
    }
}

struct FakeStream {
    tx: Sender<SttUpdate>,
    rx: Receiver<SttUpdate>,
    script: VecDeque<SttUpdate>,
    pushed: Arc<AtomicU64>,
    frames_per_step: u64,
    channels: u64,
    carry: u64,
}

impl SttStream for FakeStream {
    fn push(&mut self, interleaved: &[f32]) {
        let frames = interleaved.len() as u64 / self.channels;
        self.pushed.fetch_add(frames, Ordering::SeqCst);
        self.carry += frames;
        while self.carry >= self.frames_per_step {
            self.carry -= self.frames_per_step;
            if let Some(u) = self.script.pop_front() {
                let _ = self.tx.send(u);
            }
        }
    }

    fn updates(&self) -> Receiver<SttUpdate> {
        self.rx.clone()
    }

    fn finish(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

pub struct FakeTranslator {
    fail: bool,
}

impl FakeTranslator {
    pub fn new() -> Self {
        Self { fail: false }
    }

    pub fn failing() -> Self {
        Self { fail: true }
    }
}

impl Default for FakeTranslator {
    fn default() -> Self {
        Self::new()
    }
}

impl Translator for FakeTranslator {
    fn translate(&self, text: &str) -> Result<String, String> {
        if self.fail { Err("translation unavailable".into()) } else { Ok(format!("[zh] {text}")) }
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
    }
}
