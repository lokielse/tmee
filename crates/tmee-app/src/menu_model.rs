//! What the status item menu's language submenus list; pure, so it can be tested without a menu.

use std::cmp::Ordering;

use objc2::AnyThread as _;
use objc2::rc::Retained;
use objc2_foundation::{NSLocale, NSRange, NSString, NSStringCompareOptions};
use tmee_capture::macos::speech::{LangStatus, LanguageOption};
use tmee_capture::macos::{CaptureTarget, InputDevice};

use crate::l10n::{Language, language, tr};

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
    items(opts, selected, tr(" — download"))
}

/// "Meeting Language" while the folder the recording goes to has its own language: that language
/// alone, checked. It cannot be changed here: the folder's settings say it.
pub fn folder_language_items(language: &str) -> Vec<LangItem> {
    vec![LangItem { id: language.to_owned(), title: language_label(language), enabled: false, checked: true }]
}

/// What says below a folder's language where it comes from.
pub fn folder_language_note(folder: &str) -> String {
    trf!("Set in the settings of “{folder}”", folder = folder)
}

/// "Translate To": like `language_items`, but only the user can download these languages.
/// Languages the meeting's cannot be translated to are last, disabled. When a provider translates
/// (`by_provider`), what macOS has or supports does not matter: every language can be chosen.
pub fn translation_items(opts: &[LanguageOption], selected: &str, by_provider: bool) -> Vec<LangItem> {
    if by_provider {
        let all: Vec<_> = opts.iter().map(|o| LanguageOption { status: LangStatus::Installed, ..o.clone() }).collect();
        return items(&all, selected, "");
    }
    items(opts, selected, tr(" — download in System Settings"))
}

fn items(opts: &[LanguageOption], selected: &str, download: &str) -> Vec<LangItem> {
    let rank = |s: LangStatus| match s {
        LangStatus::Installed => 0,
        LangStatus::Downloadable => 1,
        LangStatus::Unsupported => 2,
    };
    // The lists come with English names; in another language the app names and orders them itself.
    let english = language() == Language::English;
    let mut opts: Vec<_> = opts.iter().map(|o| (o, if english { o.name.clone() } else { language_label(&o.id) })).collect();
    let locale = app_locale();
    opts.sort_by(|(a, a_name), (b, b_name)| {
        rank(a.status).cmp(&rank(b.status)).then_with(|| if english { a_name.cmp(b_name) } else { in_locale_order(a_name, b_name, &locale) })
    });
    let mut v = Vec::with_capacity(opts.len() + 1);
    if !selected.is_empty() && !opts.iter().any(|(o, _)| o.id == selected) {
        v.push(LangItem { id: selected.to_owned(), title: language_label(selected), enabled: false, checked: true });
    }
    v.extend(opts.into_iter().map(|(o, name)| LangItem {
        id: o.id.clone(),
        title: if o.status == LangStatus::Downloadable { format!("{name}{download}") } else { name },
        enabled: o.status != LangStatus::Unsupported,
        checked: o.id == selected,
    }));
    v
}

fn app_locale() -> Retained<NSLocale> {
    NSLocale::initWithLocaleIdentifier(NSLocale::alloc(), &NSString::from_str(language().id()))
}

/// As a reader of `locale` expects names in a list: Chinese by its pronunciation.
fn in_locale_order(a: &str, b: &str, locale: &NSLocale) -> Ordering {
    let (a, b) = (NSString::from_str(a), NSString::from_str(b));
    // SAFETY: the locale of this method is an `NSLocale`, and the range is all of `a`.
    unsafe { a.compare_options_range_locale(&b, NSStringCompareOptions(0), NSRange::new(0, a.length()), Some(locale)) }.into()
}

/// Name of a BCP 47 language in the app's language: "English (United States)",
/// "Chinese, Simplified". Only Foundation, so quick and safe on the main thread.
pub fn language_label(id: &str) -> String {
    app_locale().localizedStringForLocaleIdentifier(&NSString::from_str(id)).to_string()
}
