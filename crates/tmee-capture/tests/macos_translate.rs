//! On-device translation (Translation framework) tests. The ignored ones need the en → zh-Hans
//! pair downloaded: `cargo test -p tmee-capture --test macos_translate -- --include-ignored`
//!
//! The framework answers through the main queue, which libtest's main thread never services, so
//! this file has its own harness (`harness = false`): the tests run in order on a worker thread
//! while the main thread runs `dispatch_main`. Arguments: an optional name filter, `--ignored`,
//! `--include-ignored`; other flags are accepted and ignored.

#[cfg(target_os = "macos")]
mod common;

#[cfg(target_os = "macos")]
mod tests {
    use tmee_capture::macos::speech::LangStatus;
    use tmee_capture::macos::translate::{AppleTranslator, preferred_language, translation_languages};
    use tmee_model::live::Translator;

    /// (name, ignored, test)
    pub const ALL: &[(&str, bool, fn())] = &[
        ("preferred_language_is_not_empty", false, preferred_language_is_not_empty),
        ("translation_languages_list_chinese", false, translation_languages_list_chinese),
        ("same_language_pair_is_rejected", false, same_language_pair_is_rejected),
        // Needs the en → zh-Hans translation languages downloaded.
        ("translates_a_sentence", true, translates_a_sentence),
        // Same, and blocks the main queue until the process exits: keep it last. Takes 30 s.
        ("a_hung_service_makes_the_translator_unavailable", true, a_hung_service_makes_the_translator_unavailable),
    ];

    fn preferred_language_is_not_empty() {
        let lang = preferred_language();
        assert!(!lang.is_empty());
        assert!(!lang.contains('_'), "expected a BCP 47 language[-script], got {lang:?}");
    }

    fn translation_languages_list_chinese() {
        let list = translation_languages("en");
        assert!(list.iter().any(|l| l.id.starts_with("zh")), "no Chinese in {list:?}");
        assert!(list.iter().all(|l| !l.name.is_empty()));
    }

    fn same_language_pair_is_rejected() {
        let err = AppleTranslator::new("en", "en").expect_err("en → en must be rejected");
        assert!(err.contains("not supported"), "expected an unsupported-pair error, got {err:?}");
    }

    fn chinese_installed() -> bool {
        let installed = translation_languages("en").iter().any(|l| l.id == "zh-Hans" && l.status == LangStatus::Installed);
        if !installed {
            println!("note: skipped, en → zh-Hans is not downloaded on this Mac (System Settings → General → Language & Region → Translation Languages)");
        }
        installed
    }

    fn translates_a_sentence() {
        if !chinese_installed() {
            return;
        }
        let t = AppleTranslator::new("en", "zh-Hans").expect("translator");
        let out = t.translate("We moved the release to Monday because the API is not ready.").expect("translate");
        println!("translation: {out}");
        assert!(!out.is_empty());
        assert!(out.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)), "no CJK in {out:?}");
        assert!(!t.is_unavailable());
    }

    fn a_hung_service_makes_the_translator_unavailable() {
        use std::ffi::c_void;
        use std::time::{Duration, Instant};

        unsafe extern "C" {
            static _dispatch_main_q: c_void;
            fn dispatch_async_f(queue: *const c_void, ctx: *mut c_void, work: extern "C" fn(*mut c_void));
        }
        extern "C" fn block(_: *mut c_void) {
            std::thread::sleep(Duration::from_secs(120));
        }

        if !chinese_installed() {
            return;
        }
        let t = AppleTranslator::new("en", "zh-Hans").expect("translator");
        // The framework answers through the main queue.
        // SAFETY: the main queue is a static object and `block` ignores its context.
        unsafe { dispatch_async_f(&raw const _dispatch_main_q, std::ptr::null_mut(), block) };
        let err = t.translate("The first sentence waits for the timeout.").expect_err("nothing can answer");
        assert!(err.contains("stopped responding"), "{err}");
        assert!(t.is_unavailable());
        let at = Instant::now();
        let again = t.translate("The next one does not.").expect_err("the translator is dead");
        assert!(again.contains("stopped responding"), "{again}");
        assert!(at.elapsed() < Duration::from_secs(1), "took {:?}", at.elapsed());
    }
}

#[cfg(target_os = "macos")]
fn main() {
    common::run(tests::ALL)
}

#[cfg(not(target_os = "macos"))]
fn main() {}
