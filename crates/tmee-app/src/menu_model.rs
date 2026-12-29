//! What the status item menu's language submenus list; pure, so it can be tested without a menu.

use objc2::AnyThread as _;
use objc2_foundation::{NSLocale, NSString};
use tmee_capture::macos::speech::{LangStatus, LanguageOption};
use tmee_capture::macos::{CaptureTarget, InputDevice};

/// What the menus and the settings list, refreshed off the main thread: listing windows and
/// languages can block.
#[derive(Default)]
pub struct Lists {
    pub devices: Vec<InputDevice>,
    pub targets: Vec<CaptureTarget>,
    /// Speech languages; `None` until loaded.
    pub speech: Option<Vec<LanguageOption>>,
    /// The meeting language these translation languages are for, and the languages; `None` until
    /// loaded.
    pub translation: Option<(String, Vec<LanguageOption>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LangItem {
    /// BCP 47.
    pub id: String,
    pub title: String,
    pub enabled: bool,
    pub checked: bool,
}

/// "Meeting Language": installed languages first, then those whose speech model is downloaded
/// when chosen, each by name. A `selected` language that is not listed (the list is still loading,
/// or macOS dropped it) comes first, disabled; an empty `selected` checks nothing.
pub fn language_items(opts: &[LanguageOption], selected: &str) -> Vec<LangItem> {
    items(opts, selected, " — download")
}

/// "Meeting Language" while the folder the recording goes to has its own language: that language
/// alone, checked. It cannot be changed here: the folder's settings say it.
pub fn folder_language_items(language: &str) -> Vec<LangItem> {
    vec![LangItem { id: language.to_owned(), title: language_label(language), enabled: false, checked: true }]
}

/// What says below a folder's language where it comes from.
pub fn folder_language_note(folder: &str) -> String {
    format!("Set in the settings of “{folder}”")
}

/// "Translate To": like `language_items`, but only the user can download these languages.
/// Languages the meeting's cannot be translated to are last, disabled. When a provider translates
/// (`by_provider`), what macOS has or supports does not matter: every language can be chosen.
pub fn translation_items(opts: &[LanguageOption], selected: &str, by_provider: bool) -> Vec<LangItem> {
    if by_provider {
        let all: Vec<_> = opts.iter().map(|o| LanguageOption { status: LangStatus::Installed, ..o.clone() }).collect();
        return items(&all, selected, "");
    }
    items(opts, selected, " — download in System Settings")
}

fn items(opts: &[LanguageOption], selected: &str, download: &str) -> Vec<LangItem> {
    let rank = |s: LangStatus| match s {
        LangStatus::Installed => 0,
        LangStatus::Downloadable => 1,
        LangStatus::Unsupported => 2,
    };
    let mut opts: Vec<_> = opts.iter().collect();
    opts.sort_by(|a, b| (rank(a.status), &a.name).cmp(&(rank(b.status), &b.name)));
    let mut v = Vec::with_capacity(opts.len() + 1);
    if !selected.is_empty() && !opts.iter().any(|o| o.id == selected) {
        v.push(LangItem { id: selected.to_owned(), title: language_label(selected), enabled: false, checked: true });
    }
    v.extend(opts.into_iter().map(|o| LangItem {
        id: o.id.clone(),
        title: if o.status == LangStatus::Downloadable { format!("{}{download}", o.name) } else { o.name.clone() },
        enabled: o.status != LangStatus::Unsupported,
        checked: o.id == selected,
    }));
    v
}

/// English name of a BCP 47 language: "English (United States)", "Chinese, Simplified". Only
/// Foundation, so quick and safe on the main thread.
pub fn language_label(id: &str) -> String {
    let english = NSLocale::initWithLocaleIdentifier(NSLocale::alloc(), &NSString::from_str("en"));
    english.localizedStringForLocaleIdentifier(&NSString::from_str(id)).to_string()
}
