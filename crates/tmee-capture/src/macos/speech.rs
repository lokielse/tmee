//! On-device speech recognition through TmeeKit (SpeechAnalyzer + SpeechTranscriber).
//! Every call here may block: never use it on the main thread.

use std::ffi::{CStr, CString, c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Mutex;

use crossbeam_channel::{Receiver, Sender};
use serde::Deserialize;
use tmee_model::live::{SttEngine, SttStream, SttUpdate};

use super::ffi;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LangStatus {
    Installed,
    Downloadable,
    /// Only used by translation language lists.
    Unsupported,
}

/// A language the user can pick: BCP 47 id, English display name, availability.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LanguageOption {
    pub id: String,
    pub name: String,
    pub status: LangStatus,
}

/// Every locale SpeechTranscriber supports. Empty if the list cannot be read.
pub fn speech_locales() -> Vec<LanguageOption> {
    // SAFETY: returns a malloc'd NUL-terminated string (or NULL), freed below with tmee_string_free.
    let raw = unsafe { ffi::tmee_stt_locales() };
    if raw.is_null() {
        return Vec::new();
    }
    // SAFETY: `raw` is non-null and NUL-terminated.
    let parsed = serde_json::from_slice(unsafe { CStr::from_ptr(raw) }.to_bytes()).unwrap_or_default();
    // SAFETY: `raw` came from tmee_stt_locales and is freed exactly once.
    unsafe { ffi::tmee_string_free(raw) };
    parsed
}

fn locale_cstring(locale: &str) -> Result<CString, String> {
    CString::new(locale).map_err(|_| format!("invalid locale {locale:?}"))
}

/// Error text for a TmeeKit speech error code.
fn speech_error(code: i32, locale: &str, what: &str) -> String {
    match code {
        ffi::TMEE_ERR_UNSUPPORTED => format!("speech recognition does not support {locale}"),
        ffi::TMEE_ERR_NOT_INSTALLED => format!("the speech model for {locale} is not installed"),
        _ => format!("{what} failed for {locale} (code {code})"),
    }
}

/// `tmee_progress_cb`: `ctx` is a `&mut &mut dyn FnMut(f64)` alive for the install call.
unsafe extern "C" fn progress_cb(ctx: *mut c_void, fraction: f64) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: see above; TmeeKit never calls it concurrently or after tmee_stt_install returns.
    let progress = unsafe { &mut *(ctx as *mut &mut dyn FnMut(f64)) };
    // A panic must not unwind into Swift.
    let _ = catch_unwind(AssertUnwindSafe(|| progress(fraction)));
}

/// What `tmee_stt_cb` feeds. `None` once the analyzer died, which disconnects `updates`.
type SttCtx = Mutex<Option<Sender<SttUpdate>>>;

/// `tmee_stt_cb`: `ctx` is an `SttCtx` that outlives every callback. A NULL `text` means the
/// analyzer died: the sender is dropped so receivers see a disconnected channel.
unsafe extern "C" fn stt_cb(ctx: *mut c_void, is_final: bool, text: *const c_char, start_s: f64, end_s: f64) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: the context is freed only after tmee_stt_finish / tmee_stt_transcribe_file returned
    // (or tmee_stt_start failed), after which TmeeKit never calls back.
    let ctx = unsafe { &*(ctx as *const SttCtx) };
    // A panic must not unwind into Swift.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut tx = ctx.lock().unwrap_or_else(|e| e.into_inner());
        if text.is_null() {
            tx.take();
            return;
        }
        // SAFETY: `text` is a NUL-terminated string valid during the call.
        let text = unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned();
        if let Some(tx) = tx.as_ref() {
            let _ = tx.send(SttUpdate { is_final, text, start_s, end_s });
        }
    }));
}

/// Apple's on-device speech recognition (macOS 26 SpeechAnalyzer).
#[derive(Debug, Clone, Copy, Default)]
pub struct AppleSpeech;

impl SttEngine for AppleSpeech {
    fn prepare(&self, locale: &str, progress: &mut dyn FnMut(f64)) -> Result<(), String> {
        let c_locale = locale_cstring(locale)?;
        let mut progress = progress;
        let ctx = &mut progress as *mut &mut dyn FnMut(f64) as *mut c_void;
        // SAFETY: `c_locale` is NUL-terminated and `ctx` points at `progress`, both alive for the
        // blocking call; TmeeKit stops calling back before it returns.
        let code = unsafe { ffi::tmee_stt_install(c_locale.as_ptr(), Some(progress_cb), ctx) };
        if code == ffi::TMEE_OK { Ok(()) } else { Err(speech_error(code, locale, "speech model install")) }
    }

    fn start(&self, locale: &str, sample_rate: u32, channels: u16) -> Result<Box<dyn SttStream>, String> {
        let c_locale = locale_cstring(locale)?;
        let (tx, rx) = crossbeam_channel::unbounded();
        let ctx: *mut SttCtx = Box::into_raw(Box::new(Mutex::new(Some(tx))));
        let mut err = ffi::TMEE_OK;
        // SAFETY: `c_locale` is alive for the call; `ctx` stays valid until tmee_stt_finish
        // returned (freed in `AppleSttStream::finish`); `err` is a valid out-pointer.
        let handle = unsafe { ffi::tmee_stt_start(c_locale.as_ptr(), sample_rate, channels as u32, stt_cb, ctx as *mut c_void, &mut err) };
        if handle.is_null() {
            // SAFETY: start failed, so TmeeKit holds no reference to `ctx`.
            drop(unsafe { Box::from_raw(ctx) });
            return Err(speech_error(err, locale, "speech stream start"));
        }
        Ok(Box::new(AppleSttStream { handle, ctx, rx, channels: channels.max(1) as usize, locale: locale.to_owned() }))
    }

    fn transcribe_file(&self, path: &Path, locale: &str) -> Result<Vec<SttUpdate>, String> {
        let c_locale = locale_cstring(locale)?;
        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| format!("path contains NUL: {}", path.display()))?;
        let (tx, rx) = crossbeam_channel::unbounded();
        let ctx: SttCtx = Mutex::new(Some(tx));
        // SAFETY: both strings and `ctx` are alive for the blocking call; TmeeKit stops calling
        // back before it returns.
        let code = unsafe { ffi::tmee_stt_transcribe_file(c_path.as_ptr(), c_locale.as_ptr(), stt_cb, &ctx as *const SttCtx as *mut c_void) };
        drop(ctx);
        if code != ffi::TMEE_OK {
            return Err(speech_error(code, locale, &format!("transcribing {}", path.display())));
        }
        Ok(rx.into_iter().collect())
    }
}

/// A live TmeeKit stream plus the sender its callback feeds. `updates` disconnects when the
/// stream finishes or the analyzer dies mid-stream (then `finish` returns `Err`).
struct AppleSttStream {
    handle: ffi::TmeeHandle,
    ctx: *mut SttCtx,
    rx: Receiver<SttUpdate>,
    channels: usize,
    locale: String,
}

// SAFETY: the handle is an opaque id usable from any thread; `ctx` is only freed in `close`, after
// TmeeKit stopped calling back, and is otherwise only read by the callback.
unsafe impl Send for AppleSttStream {}

impl AppleSttStream {
    /// Finishes the TmeeKit stream once and frees the sender (closing `updates`).
    fn close(&mut self) -> Result<(), String> {
        if self.handle.is_null() {
            return Ok(());
        }
        // SAFETY: `handle` came from a successful start and is finished exactly once.
        let code = unsafe { ffi::tmee_stt_finish(self.handle) };
        self.handle = std::ptr::null_mut();
        // SAFETY: tmee_stt_finish returned, so no callback is running or will run with `ctx`.
        let ctx = unsafe { Box::from_raw(self.ctx) };
        let died = ctx.lock().unwrap_or_else(|e| e.into_inner()).is_none();
        match code {
            ffi::TMEE_OK => Ok(()),
            _ if died => Err(format!("the speech analyzer for {} stopped with an error mid-stream", self.locale)),
            _ => Err(format!("finishing the speech stream for {} failed (code {code})", self.locale)),
        }
    }
}

impl SttStream for AppleSttStream {
    fn push(&mut self, interleaved: &[f32]) {
        let frames = interleaved.len() / self.channels;
        if self.handle.is_null() || frames == 0 {
            return;
        }
        // SAFETY: `interleaved` holds at least `frames * channels` samples; TmeeKit copies them.
        unsafe { ffi::tmee_stt_push(self.handle, interleaved.as_ptr(), frames as u32) };
    }

    fn updates(&self) -> Receiver<SttUpdate> {
        self.rx.clone()
    }

    fn finish(mut self: Box<Self>) -> Result<(), String> {
        self.close()
    }
}

impl Drop for AppleSttStream {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_text_disconnects_updates() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let ctx: SttCtx = Mutex::new(Some(tx));
        let ctx_ptr = &ctx as *const SttCtx as *mut c_void;
        let text = CString::new("hello").unwrap();
        // SAFETY: `ctx` and `text` are alive for both calls.
        unsafe {
            stt_cb(ctx_ptr, true, text.as_ptr(), 0.0, 1.0);
            stt_cb(ctx_ptr, false, std::ptr::null(), 0.0, 0.0);
        }
        assert_eq!(rx.recv().unwrap().text, "hello");
        assert!(rx.recv().is_err(), "updates must disconnect when the analyzer dies");
        assert!(ctx.lock().unwrap().is_none());
    }
}
