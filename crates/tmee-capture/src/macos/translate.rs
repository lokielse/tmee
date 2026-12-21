//! On-device translation through TmeeKit (Translation framework).
//! The list and translator calls block and need the main thread running its run loop (the
//! framework answers through the main queue): never use them on the main thread.

use std::ffi::{CStr, CString, c_char};
use std::sync::atomic::{AtomicBool, Ordering};

use tmee_model::live::Translator;

use super::ffi;
use super::speech::LanguageOption;

/// Opens System Settings → General → Language & Region, where Translation Languages are downloaded.
pub const TRANSLATION_SETTINGS_URL: &str = "x-apple.systempreferences:com.apple.Localization-Settings.extension";

/// Copies a malloc'd TmeeKit string and frees it. `None` for NULL.
fn take_string(raw: *mut c_char) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is non-null and NUL-terminated.
    let s = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
    // SAFETY: `raw` came from TmeeKit (strdup) and is freed exactly once.
    unsafe { ffi::tmee_string_free(raw) };
    Some(s)
}

fn lang_cstring(lang: &str) -> Result<CString, String> {
    CString::new(lang).map_err(|_| format!("invalid language {lang:?}"))
}

/// The user's first preferred language as language[-script], e.g. `"zh-Hans"` or `"en"`.
pub fn preferred_language() -> String {
    // SAFETY: no arguments; returns a malloc'd string or NULL.
    take_string(unsafe { ffi::tmee_preferred_language() }).filter(|s| !s.is_empty()).unwrap_or_else(|| "en".to_owned())
}

/// Every language the Translation framework knows, with its status for translating from
/// `source`. Empty if the list cannot be read.
pub fn translation_languages(source: &str) -> Vec<LanguageOption> {
    let Ok(c_source) = lang_cstring(source) else { return Vec::new() };
    // SAFETY: `c_source` is NUL-terminated and alive for the call.
    let json = take_string(unsafe { ffi::tmee_translation_languages(c_source.as_ptr()) });
    json.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default()
}

/// Apple's on-device translation for one installed language pair.
#[derive(Debug)]
pub struct AppleTranslator {
    handle: ffi::TmeeHandle,
    /// A translation timed out; TmeeKit fails every later one.
    dead: AtomicBool,
}

// SAFETY: the handle is an opaque id usable from any thread; TmeeKit runs the translations of one
// handle one at a time.
unsafe impl Send for AppleTranslator {}
// SAFETY: as above.
unsafe impl Sync for AppleTranslator {}

impl AppleTranslator {
    /// Fails when the pair is not downloaded (with a message telling the user where to download
    /// it), cannot be translated (including `source == target`), or the framework does not answer.
    pub fn new(source: &str, target: &str) -> Result<AppleTranslator, String> {
        let (c_source, c_target) = (lang_cstring(source)?, lang_cstring(target)?);
        let mut err = ffi::TMEE_OK;
        // SAFETY: both strings are alive for the call; `err` is a valid out-pointer.
        let handle = unsafe { ffi::tmee_translator_new(c_source.as_ptr(), c_target.as_ptr(), &mut err) };
        if !handle.is_null() {
            return Ok(AppleTranslator { handle, dead: AtomicBool::new(false) });
        }
        Err(match err {
            ffi::TMEE_ERR_NOT_INSTALLED => {
                let name = translation_languages(source).into_iter().find(|l| l.id == target).map_or_else(|| target.to_owned(), |l| l.name);
                format!("Download {name} in System Settings → General → Language & Region → Translation Languages")
            }
            ffi::TMEE_ERR_UNSUPPORTED => format!("translation from {source} to {target} is not supported"),
            _ => format!("translation from {source} to {target} is unavailable (code {err})"),
        })
    }
}

impl Translator for AppleTranslator {
    fn translate(&self, text: &str) -> Result<String, String> {
        let c_text = CString::new(text).map_err(|_| "text contains NUL".to_owned())?;
        let mut err = ffi::TMEE_OK;
        // SAFETY: `handle` is live until drop; `c_text` is alive for the call; `err` is a valid
        // out-pointer.
        let out = take_string(unsafe { ffi::tmee_translate(self.handle, c_text.as_ptr(), &mut err) });
        if out.is_none() && err == ffi::TMEE_ERR_UNAVAILABLE {
            self.dead.store(true, Ordering::SeqCst);
        }
        out.ok_or_else(|| match err {
            ffi::TMEE_ERR_UNAVAILABLE => "translation stopped responding".to_owned(),
            ffi::TMEE_ERR_NOT_INSTALLED => "the translation languages are no longer installed".to_owned(),
            ffi::TMEE_ERR_UNSUPPORTED => "the translation language pair is not supported".to_owned(),
            _ => format!("translation failed (code {err})"),
        })
    }

    fn is_unavailable(&self) -> bool {
        self.dead.load(Ordering::SeqCst)
    }
}

impl Drop for AppleTranslator {
    fn drop(&mut self) {
        // SAFETY: `handle` came from tmee_translator_new and is freed exactly once.
        unsafe { ffi::tmee_translator_free(self.handle) };
    }
}
