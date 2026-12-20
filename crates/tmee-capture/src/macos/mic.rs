//! Microphone capture via AVAudioEngine.

use std::ffi::CString;

use tmee_model::{FrameBus, TrackKind};

use super::{KitCapture, ffi};
use crate::source::{AudioSource, CaptureError};

/// Publishes `TrackKind::Mic` frames at 48 kHz mono, whatever the input device runs at.
pub struct MicCapture {
    device_uid: Option<String>,
    voice_processing: bool,
    running: Option<KitCapture>,
}

impl MicCapture {
    /// `device_uid`: `None` = system default input. `voice_processing`: echo cancellation, on
    /// for the `SystemAndMic` preset and off for `MicOnly` (spec §6.2).
    pub fn new(device_uid: Option<String>, voice_processing: bool) -> Self {
        Self { device_uid, voice_processing, running: None }
    }
}

impl AudioSource for MicCapture {
    fn kind(&self) -> TrackKind {
        TrackKind::Mic
    }

    fn format(&self) -> (u32, u16) {
        (48_000, 1)
    }

    fn start(&mut self, bus: FrameBus) -> Result<(), CaptureError> {
        if self.running.is_some() {
            return Err(CaptureError::Other("mic capture already started".into()));
        }
        let uid = match &self.device_uid {
            Some(u) => Some(CString::new(u.as_str()).map_err(|_| CaptureError::DeviceUnavailable(format!("invalid device UID {u:?}")))?),
            None => None,
        };
        let uid_ptr = uid.as_ref().map_or(std::ptr::null(), |u| u.as_ptr());
        let vp = self.voice_processing;
        let cap = KitCapture::start(bus, self.kind(), self.format(), |cb, ctx, err| {
            // SAFETY: `uid_ptr` is NULL or a NUL-terminated string alive for the call; `cb`/`ctx`
            // stay valid until `tmee_capture_stop`; `err` is a valid out-pointer.
            unsafe { ffi::tmee_mic_start(uid_ptr, vp, cb, ctx, err) }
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

impl Drop for MicCapture {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
