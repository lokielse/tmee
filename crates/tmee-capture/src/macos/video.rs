//! Screen or window video via ScreenCaptureKit, written by TmeeKit as an H.264 fragmented MP4.

use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use serde::Deserialize;
use tmee_model::VideoTargetKind;

use super::ffi;
use crate::source::{CaptureError, VideoSource};

/// Something `ScreenRecorder` can record: a display (`id` = CGDirectDisplayID) or a window
/// (`id` = CGWindowID). `app` is empty for displays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureTarget {
    pub kind: VideoTargetKind,
    pub id: u32,
    pub title: String,
    pub app: String,
}

#[derive(Deserialize)]
struct RawTarget {
    kind: String,
    id: u32,
    title: String,
    app: String,
}

/// Displays are always listed; windows only when Screen Recording is granted. Empty on failure.
pub fn list_capture_targets() -> Vec<CaptureTarget> {
    // SAFETY: returns a malloc'd NUL-terminated string (or NULL), freed below with tmee_string_free.
    let raw = unsafe { ffi::tmee_list_capture_targets() };
    if raw.is_null() {
        return Vec::new();
    }
    // SAFETY: `raw` is non-null and NUL-terminated.
    let parsed: Vec<RawTarget> = serde_json::from_slice(unsafe { CStr::from_ptr(raw) }.to_bytes()).unwrap_or_default();
    // SAFETY: `raw` came from tmee_list_capture_targets and is freed exactly once.
    unsafe { ffi::tmee_string_free(raw) };
    parsed
        .into_iter()
        .filter_map(|t| Some(CaptureTarget { kind: t.kind.parse().ok()?, id: t.id, title: t.title, app: t.app }))
        .collect()
}

fn c_path(path: &Path) -> Option<CString> {
    CString::new(path.as_os_str().as_bytes()).ok()
}

/// Playable duration of a media file, `None` if it is missing or unreadable.
pub fn media_duration_ms(path: &Path) -> Option<u64> {
    let p = c_path(path)?;
    // SAFETY: `p` is a NUL-terminated string alive for the call.
    let ms = unsafe { ffi::tmee_media_duration_ms(p.as_ptr()) };
    u64::try_from(ms).ok()
}

fn error_for(code: i32, what: String) -> CaptureError {
    match code {
        ffi::TMEE_ERR_PERMISSION => CaptureError::PermissionDenied(what),
        ffi::TMEE_ERR_DEVICE_UNAVAILABLE => CaptureError::DeviceUnavailable(what),
        _ => CaptureError::Other(format!("{what} (code {code})")),
    }
}

/// Records one `CaptureTarget` at 15 fps with the cursor; Tmee's own windows are left out of
/// display recordings.
pub struct ScreenRecorder {
    target: CaptureTarget,
    handle: Option<ffi::TmeeHandle>,
    /// First-frame host time, captured right before the handle is released by `stop`.
    first_frame_ns: Option<u64>,
}

// SAFETY: the handle is an opaque never-reused id that TmeeKit accepts from any thread.
unsafe impl Send for ScreenRecorder {}

impl ScreenRecorder {
    pub fn new(target: CaptureTarget) -> Self {
        Self { target, handle: None, first_frame_ns: None }
    }

    pub fn target(&self) -> &CaptureTarget {
        &self.target
    }
}

impl VideoSource for ScreenRecorder {
    fn start(&mut self, out: &Path) -> Result<(), CaptureError> {
        if self.handle.is_some() {
            return Err(CaptureError::Other("screen recording already started".into()));
        }
        let path = c_path(out).ok_or_else(|| CaptureError::Other(format!("invalid output path {}", out.display())))?;
        let kind = match self.target.kind {
            VideoTargetKind::Display => ffi::TMEE_TARGET_DISPLAY,
            VideoTargetKind::Window => ffi::TMEE_TARGET_WINDOW,
        };
        let mut err = ffi::TMEE_OK;
        // SAFETY: `path` is NUL-terminated and alive for the call; `err` is a valid out-pointer.
        let h = unsafe { ffi::tmee_video_start(kind, self.target.id, path.as_ptr(), &mut err) };
        if h.is_null() {
            let what = format!("screen recording of {} {} failed to start", self.target.kind.as_str(), self.target.id);
            return Err(error_for(err, what));
        }
        self.handle = Some(h);
        self.first_frame_ns = None;
        Ok(())
    }

    /// Finishes the file. Idempotent.
    fn stop(&mut self) -> Result<(), CaptureError> {
        if let Some(h) = self.handle {
            // Read first: the handle (and TmeeKit's copy of the value) is gone after the stop.
            self.first_frame_ns = self.first_frame_host_ns();
            self.handle = None;
            // SAFETY: `h` came from a successful start and is stopped exactly once here.
            unsafe { ffi::tmee_capture_stop(h) };
        }
        Ok(())
    }

    fn failed(&self) -> Option<String> {
        let h = self.handle?;
        // SAFETY: `h` is a live handle (stop takes it before stopping).
        let code = unsafe { ffi::tmee_video_status(h) };
        (code != ffi::TMEE_OK).then(|| error_for(code, "screen recording stopped".into()).to_string())
    }

    fn recorded_duration_ms(&self, out: &Path) -> Option<u64> {
        media_duration_ms(out)
    }

    fn set_paused(&mut self, paused: bool) {
        if let Some(h) = self.handle {
            // SAFETY: `h` is a live handle.
            unsafe { ffi::tmee_video_set_paused(h, paused) };
        }
    }

    fn first_frame_host_ns(&self) -> Option<u64> {
        let Some(h) = self.handle else { return self.first_frame_ns };
        // SAFETY: `h` is a live handle.
        let ns = unsafe { ffi::tmee_video_first_frame_host_ns(h) };
        (ns != 0).then_some(ns)
    }
}

impl Drop for ScreenRecorder {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
