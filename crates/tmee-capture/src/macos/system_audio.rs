//! System audio (everything played on the Mac except Tmee itself) via a Core Audio process tap.

use tmee_model::{FrameBus, TrackKind};

use super::{KitCapture, ffi};
use crate::source::{AudioSource, CaptureError};

/// Publishes `TrackKind::System` frames at 48 kHz stereo, whatever the output device runs at.
/// Without the System Audio Recording permission it starts fine but delivers silence.
#[derive(Default)]
pub struct SystemAudioCapture {
    running: Option<KitCapture>,
}

impl SystemAudioCapture {
    pub fn new() -> Self {
        Self::default()
    }
}

impl AudioSource for SystemAudioCapture {
    fn kind(&self) -> TrackKind {
        TrackKind::System
    }

    fn format(&self) -> (u32, u16) {
        (48_000, 2)
    }

    fn start(&mut self, bus: FrameBus) -> Result<(), CaptureError> {
        if self.running.is_some() {
            return Err(CaptureError::Other("system audio capture already started".into()));
        }
        let cap = KitCapture::start(bus, self.kind(), self.format(), |cb, ctx, err| {
            // SAFETY: `cb`/`ctx` stay valid until `tmee_capture_stop`; `err` is a valid out-pointer.
            unsafe { ffi::tmee_system_audio_start(cb, ctx, err) }
        })?;
        self.running = Some(cap);
        Ok(())
    }

    /// Idempotent.
    fn stop(&mut self) -> Result<(), CaptureError> {
        if let Some(cap) = self.running.take() {
            cap.stop();
        }
        Ok(())
    }
}

impl Drop for SystemAudioCapture {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
