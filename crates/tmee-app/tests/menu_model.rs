//! The language submenus' items.
#![cfg(target_os = "macos")]

use tmee_app::menu_model::{LangItem, folder_language_items, folder_language_note, language_items, translation_items};
use tmee_capture::macos::speech::{LangStatus, LanguageOption};

fn option(id: &str, name: &str, status: LangStatus) -> LanguageOption {
    LanguageOption { id: id.into(), name: name.into(), status }
}

fn options() -> Vec<LanguageOption> {
    vec![
        option("de", "German", LangStatus::Downloadable),
        option("en", "English", LangStatus::Unsupported),
        option("ja", "Japanese", LangStatus::Installed),
        option("zh-Hans", "Chinese, Simplified", LangStatus::Installed),
    ]
}

fn item(id: &str, title: &str, enabled: bool, checked: bool) -> LangItem {
    LangItem { id: id.into(), title: title.into(), enabled, checked }
}

#[test]
fn language_items_mark_downloadable_and_disable_unsupported() {
    assert_eq!(
        language_items(&options(), ""),
        vec![
            item("zh-Hans", "Chinese, Simplified", true, false),
            item("ja", "Japanese", true, false),
            item("de", "German — download", true, false),
            item("en", "English", false, false),
        ]
    );
    assert_eq!(translation_items(&options(), "", false)[2], item("de", "German — download in System Settings", true, false));
}

#[test]
fn selected_language_is_checked() {
    let checked = |items: Vec<LangItem>| items.into_iter().filter(|i| i.checked).collect::<Vec<_>>();
    assert_eq!(checked(language_items(&options(), "ja")), vec![item("ja", "Japanese", true, true)]);
    assert_eq!(checked(translation_items(&options(), "de", false)), vec![item("de", "German — download in System Settings", true, true)]);
    // Same language as the meeting: still shown as the choice.
    assert_eq!(checked(translation_items(&options(), "en", false)), vec![item("en", "English", false, true)]);
}

/// What macOS has downloaded or supports says nothing about a provider.
#[test]
fn a_provider_translates_to_every_language_without_a_download() {
    assert_eq!(
        translation_items(&options(), "de", true),
        vec![item("zh-Hans", "Chinese, Simplified", true, false), item("en", "English", true, false), item("de", "German", true, true), item("ja", "Japanese", true, false)]
    );
}

#[test]
fn a_choice_that_is_not_listed_stays_visible() {
    // Also what the submenu shows until the list is loaded.
    assert_eq!(language_items(&[], "en-US"), vec![item("en-US", "English (United States)", false, true)]);
    let items = language_items(&options(), "fr-FR");
    assert_eq!((items.len(), &items[0]), (5, &item("fr-FR", "French (France)", false, true)));
}

#[test]
fn a_folders_language_is_shown_alone_and_cannot_be_changed() {
    assert_eq!(folder_language_items("de-DE"), vec![item("de-DE", "German (Germany)", false, true)]);
    assert_eq!(folder_language_note("Kunden"), "Set in the settings of “Kunden”");
}
