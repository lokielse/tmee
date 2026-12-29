//! The General tab: what a recording starts with, and the global shortcut.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::{KeyBinding, Modifiers, TestAppContext, VisualTestContext, actions};
use tmee_capture::macos::speech::{LangStatus, LanguageOption};

use super::super::general::{app_language_name, refine_hint};
use super::super::{Now, Tab, capturing_shortcut, install, open, set_now, set_updates};
use super::{T, deps, pick, window_at};
use crate::ai::test_support::FakeAi;
use crate::l10n::Language;
use crate::menu_action::MenuAction;
use crate::settings::{DEFAULT_HOTKEY, Settings, StartView, Whisper};
use crate::shortcut::NEEDS_MODIFIER;
use crate::updates::{UNREACHABLE, Updates, Version};

actions!(settings_general_tests, [Bound]);

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let b = cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}"));
    cx.simulate_click(b.center(), Modifiers::default());
    cx.run_until_parked();
}

/// The settings as they are now, which is also what the file says.
fn saved(t: &T, cx: &mut VisualTestContext) -> Settings {
    let now = t.deps.state.read_with(cx, |s, _| s.settings().clone());
    assert_eq!(Settings::load(&t.dir.path().join("settings.json")), now, "it is saved");
    now
}

fn language(id: &str, name: &str, status: LangStatus) -> LanguageOption {
    LanguageOption { id: id.into(), name: name.into(), status }
}

#[gpui_kit::test]
fn switches_change_what_the_next_recording_starts_with(cx: &mut TestAppContext) {
    let (t, view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    let before = Settings::default();
    assert!(before.live_transcript && before.reminder_enabled && !before.identify_speakers);
    click("live-transcript", cx);
    click("reminder", cx);
    click("identify-speakers", cx);
    let s = saved(&t, cx);
    assert!(!s.live_transcript && !s.reminder_enabled && s.identify_speakers);
    click("live-transcript", cx);
    assert!(saved(&t, cx).live_transcript);

    view.update(cx, |v, cx| v.set_start_view(StartView::MenuBarOnly, cx));
    assert_eq!(saved(&t, cx).start_view, StartView::MenuBarOnly);
}

#[gpui_kit::test]
fn the_model_that_refines_new_recordings_is_picked_from_a_menu(cx: &mut TestAppContext) {
    let (t, _view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    assert_eq!(saved(&t, cx).refine_after_recording, None);
    // Off, then the models, the more accurate one first.
    pick("refine-after-recording", 2, cx);
    assert_eq!(saved(&t, cx).refine_after_recording, Some(Whisper::Turbo));
    pick("refine-after-recording", 3, cx);
    assert_eq!(saved(&t, cx).refine_after_recording, Some(Whisper::Small));
    pick("refine-after-recording", 1, cx);
    assert_eq!(saved(&t, cx).refine_after_recording, None);
    // Settings written before there was such a choice.
    let old: Settings = serde_json::from_str(r#"{"identify_speakers":true}"#).unwrap();
    assert_eq!((old.refine_after_recording, old.identify_speakers), (None, true));
    let kept: Settings = serde_json::from_str(r#"{"refine_after_recording":"turbo"}"#).unwrap();
    assert_eq!(kept.refine_after_recording, Some(Whisper::Turbo));
}

#[gpui_kit::test]
fn a_chosen_model_that_is_not_on_this_mac_is_pointed_out(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("review-models");
    crate::library_window::keep_review_models_in(&root);
    let (t, _view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    let missing = |cx: &mut VisualTestContext| cx.debug_bounds("refine-model-missing").is_some();
    assert!(!missing(cx), "nothing is chosen, so nothing is missing");
    pick("refine-after-recording", 3, cx);
    assert!(missing(cx));
    for file in crate::library_window::review_files_of(Whisper::Small) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }
    // Chosen again, the page is drawn again: it is here now. The other model is not.
    pick("refine-after-recording", 3, cx);
    assert!(!missing(cx) && saved(&t, cx).refine_after_recording == Some(Whisper::Small));
    pick("refine-after-recording", 2, cx);
    assert!(missing(cx) && saved(&t, cx).refine_after_recording == Some(Whisper::Turbo));
    pick("refine-after-recording", 1, cx);
    assert!(!missing(cx));
}

#[test]
fn the_refinement_says_what_it_does_and_what_it_still_needs() {
    assert!(refine_hint(None, true).starts_with("With a model, each new recording is transcribed again on this Mac"));
    assert_eq!(refine_hint(None, false), refine_hint(None, true));
    assert_eq!(refine_hint(Some(Whisper::Small), true), "Each new recording is transcribed again on this Mac with Whisper Small. That takes a while, and replaces the live transcript.");
    // Not there yet: it is not fetched by itself, and this is how to get it.
    let missing = refine_hint(Some(Whisper::Turbo), false);
    assert_eq!(
        missing,
        "Whisper Turbo is not on this Mac yet, and Tmee does not download it by itself. Choose Refine with Whisper Turbo once in the Review menu of a meeting (595 MB); new recordings are refined from then on."
    );
    assert!(refine_hint(Some(Whisper::Small), false).contains("Choose Refine with Whisper Small once") && refine_hint(Some(Whisper::Small), false).contains("(670 MB)"));
}

#[gpui_kit::test]
fn a_new_shortcut_is_taken_from_the_keyboard(cx: &mut TestAppContext) {
    let (t, view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    assert!(cx.debug_bounds("reset-shortcut").is_none(), "nothing to go back to");
    click("shortcut", cx);
    assert!(view.read_with(cx, |v, _| v.capturing()));

    // Typing must stay possible everywhere: a letter alone is not taken.
    cx.simulate_keystrokes("k");
    assert_eq!(view.read_with(cx, |v, _| (v.capturing(), v.shortcut_error)), (true, Some(NEEDS_MODIFIER)));
    assert_eq!(saved(&t, cx).hotkey, DEFAULT_HOTKEY);

    // Also keys the app has a use for: they are the shortcut now, and do nothing else.
    let used = Rc::new(Cell::new(0));
    cx.update(|_, cx| {
        let used = used.clone();
        cx.on_action(move |_: &Bound, _| used.set(used.get() + 1));
        cx.bind_keys([KeyBinding::new("cmd-shift-9", Bound, None)]);
    });
    cx.simulate_keystrokes("cmd-shift-9");
    assert_eq!(saved(&t, cx).hotkey, "Shift+Cmd+9");
    assert_eq!(view.read_with(cx, |v, _| (v.capturing(), v.shortcut_error)), (false, None));
    assert_eq!(used.get(), 0);

    // Then keys are the app's again.
    cx.simulate_keystrokes("cmd-shift-9");
    assert_eq!((saved(&t, cx).hotkey.as_str(), used.get()), ("Shift+Cmd+9", 1));

    click("reset-shortcut", cx);
    assert_eq!(saved(&t, cx).hotkey, DEFAULT_HOTKEY);
}

#[gpui_kit::test]
fn the_shortcut_stays_when_the_user_turns_away(cx: &mut TestAppContext) {
    let (t, view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    click("shortcut", cx);
    cx.simulate_keystrokes("escape");
    assert!(!view.read_with(cx, |v, _| v.capturing()));

    click("shortcut", cx);
    click("shortcut", cx);
    assert!(!view.read_with(cx, |v, _| v.capturing()), "a second click gives up as well");

    click("shortcut", cx);
    view.update(cx, |v, cx| v.show(Tab::Ai, cx));
    assert!(!view.read_with(cx, |v, _| v.capturing()), "another tab");

    view.update(cx, |v, cx| v.show(Tab::General, cx));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    click("shortcut", cx);
    assert!(view.read_with(cx, |v, _| v.capturing()));
    cx.deactivate_window();
    assert!(!view.read_with(cx, |v, _| v.capturing()), "another app: its keys are not Tmee's to take");
    assert_eq!(saved(&t, cx).hotkey, DEFAULT_HOTKEY);
}

#[gpui_kit::test]
fn the_saved_shortcut_is_off_while_the_open_window_waits_for_a_new_one(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let t = deps(cx, FakeAi::default());
    cx.update(|cx| {
        install(t.deps.clone(), cx);
        assert!(!capturing_shortcut(cx), "no window");
        open(Tab::General, cx);
    });
    cx.run_until_parked();
    assert_eq!(t.actions.try_iter().collect::<Vec<_>>(), [MenuAction::Opened], "the lists of languages are refreshed");
    let window = cx.update(|cx| cx.windows()[0]);
    let mut cx = VisualTestContext::from_window(window, cx);
    assert!(!cx.update(|_, cx| capturing_shortcut(cx)));
    click("shortcut", &mut cx);
    assert!(cx.update(|_, cx| capturing_shortcut(cx)));
    cx.simulate_keystrokes("alt-f6");
    assert!(!cx.update(|_, cx| capturing_shortcut(cx)));
    assert_eq!(saved(&t, &mut cx).hotkey, "Alt+F6");

    // Closed while waiting: nothing is left waiting.
    click("shortcut", &mut cx);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(!cx.cx.update(|cx| capturing_shortcut(cx)));
}

#[gpui_kit::test]
fn languages_are_chosen_from_those_macos_offers(cx: &mut TestAppContext) {
    let (t, view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    {
        let mut l = t.deps.lists.lock().unwrap();
        l.speech = Some(vec![language("en-US", "English (United States)", LangStatus::Installed), language("de-DE", "German (Germany)", LangStatus::Downloadable)]);
        l.translation = Some(("en-US".into(), vec![language("zh-Hans", "Chinese, Simplified", LangStatus::Installed)]));
    }
    let titles = |items: Vec<crate::menu_model::LangItem>| items.into_iter().map(|i| (i.title, i.checked)).collect::<Vec<_>>();
    let meeting = view.read_with(cx, |v, cx| v.meeting_languages(cx));
    assert_eq!(titles(meeting.items), [("English (United States)".to_owned(), true), ("German (Germany) — download".to_owned(), false)]);
    let to = view.read_with(cx, |v, cx| v.translation_languages(cx));
    assert_eq!(to.note, None);
    assert_eq!(titles(to.items).iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(), ["Chinese, Simplified"]);

    view.update(cx, |v, cx| v.set_meeting_language("de-DE".into(), cx));
    assert_eq!(saved(&t, cx).meeting_language, "de-DE");
    // The app downloads the speech model. Choosing the language again is how to try that again.
    view.update(cx, |v, cx| v.set_meeting_language("de-DE".into(), cx));
    let download = MenuAction::SetMeetingLanguage("de-DE".into());
    assert_eq!(t.actions.try_iter().collect::<Vec<_>>(), [download.clone(), download]);
    // The list is still the one for English.
    assert_eq!(view.read_with(cx, |v, cx| v.translation_languages(cx)).note, Some("Loading…"));

    view.update(cx, |v, cx| v.set_translation(None, cx));
    let s = saved(&t, cx);
    assert!(!s.translation_enabled);
    view.update(cx, |v, cx| v.set_translation(Some("zh-Hans".into()), cx));
    let s = saved(&t, cx);
    assert_eq!((s.translation_enabled, s.user_language.as_deref()), (true, Some("zh-Hans")));
}

#[gpui_kit::test]
fn a_folder_with_its_own_language_is_named_and_translated_from(cx: &mut TestAppContext) {
    let (t, view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    let lib = t.deps.state.read_with(cx, |s, _| s.library().clone());
    let folder = lib.create_folder("Kunden").unwrap();
    lib.set_folder_language(&folder, Some("de-DE")).unwrap();
    t.deps.lists.lock().unwrap().translation = Some(("de-DE".into(), vec![language("zh-Hans", "Chinese, Simplified", LangStatus::Installed)]));
    // Recordings go to the Inbox, which has no language: they are in English, and the list for
    // German is not theirs.
    assert!(cx.debug_bounds("folder-language-note").is_none());
    assert_eq!(view.read_with(cx, |v, cx| v.translation_languages(cx)).note, Some("Loading…"));

    t.deps.state.update(cx, |s, cx| {
        s.set_folder(Some(folder)).unwrap();
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("folder-language-note").is_some());
    let to = view.read_with(cx, |v, cx| v.translation_languages(cx));
    assert_eq!((to.note, to.items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>()), (None, vec!["Chinese, Simplified"]));
    assert_eq!(saved(&t, cx).meeting_language, "en-US", "what the other recordings are in stays");
    assert_eq!(
        super::super::general::folder_language_hint("Kunden", "de-DE"),
        "Recordings saved to “Kunden” are in German (Germany): the folder has its own language."
    );
}

#[gpui_kit::test]
fn what_a_recording_started_with_waits_for_its_end(cx: &mut TestAppContext) {
    let (t, view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    cx.update(|_, cx| set_now(Now { recording: true, shortcut_unavailable: false }, cx));
    cx.run_until_parked();
    view.update(cx, |v, cx| {
        v.set_meeting_language("de-DE".into(), cx);
        v.set_translation(None, cx);
    });
    click("live-transcript", cx);
    assert_eq!(saved(&t, cx), Settings::default());
    assert!(t.actions.try_recv().is_err(), "nothing is downloaded either");
    // The rest is not the recording's.
    click("reminder", cx);
    assert!(!saved(&t, cx).reminder_enabled);

    cx.update(|_, cx| set_now(Now::default(), cx));
    cx.run_until_parked();
    click("live-transcript", cx);
    assert!(!saved(&t, cx).live_transcript);
}

#[gpui_kit::test]
fn a_shortcut_macos_refused_is_pointed_out(cx: &mut TestAppContext) {
    let (_t, view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    assert!(view.read_with(cx, |v, cx| v.shortcut_note(cx)).is_none());
    cx.update(|_, cx| set_now(Now { recording: false, shortcut_unavailable: true }, cx));
    cx.run_until_parked();
    let (text, warn) = view.read_with(cx, |v, cx| v.shortcut_note(cx)).unwrap();
    assert!(warn && text.contains("⌃⌥⌘R"), "{text}");
}

#[gpui_kit::test]
fn updates_are_checked_for_when_asked_and_downloaded_from_their_page(cx: &mut TestAppContext) {
    let (t, _view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    assert!(saved(&t, cx).check_for_updates, "until it is turned off");
    click("check-for-updates", cx);
    assert!(!saved(&t, cx).check_for_updates);
    click("check-for-updates", cx);
    assert!(saved(&t, cx).check_for_updates);

    // The app asks GitHub, also while the daily check is off.
    assert!(cx.debug_bounds("download-update").is_none(), "nothing is known yet");
    click("check-updates", cx);
    assert_eq!(t.actions.try_iter().collect::<Vec<_>>(), [MenuAction::CheckForUpdates]);
    cx.update(|_, cx| set_updates(&Updates { checking: true, ..Updates::default() }, cx));
    cx.run_until_parked();
    click("check-updates", cx);
    assert!(t.actions.try_recv().is_err(), "one check at a time");

    let new = Version { major: 99, minor: 1, patch: 0 };
    cx.update(|_, cx| set_updates(&Updates { checking: false, available: Some(new), last: Some(Err(UNREACHABLE.into())) }, cx));
    cx.run_until_parked();
    assert_eq!(cx.opened_url(), None, "Tmee opens and installs nothing by itself");
    click("download-update", cx);
    assert_eq!(cx.opened_url().as_deref(), Some("https://github.com/lokielse/tmee/releases/tag/v99.1.0"));

    cx.update(|_, cx| set_updates(&Updates { checking: false, available: None, last: Some(Ok(())) }, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("download-update").is_none(), "the window follows what the app finds out");
}

#[gpui_kit::test]
fn the_language_of_the_app_is_chosen_for_its_next_launch(cx: &mut TestAppContext) {
    let (t, view, cx) = window_at(cx, FakeAi::default(), Tab::General);
    assert_eq!(saved(&t, cx).app_language, None, "the language for the user's macOS");
    assert!(cx.debug_bounds("app-language").is_some());
    assert_eq!([None, Some(Language::English), Some(Language::ChineseSimplified)].map(app_language_name), ["System default", "English", "简体中文"]);

    view.update(cx, |v, cx| v.set_app_language(Some(Language::ChineseSimplified), cx));
    assert_eq!(saved(&t, cx).app_language.as_deref(), Some("zh-Hans"));
    // Only a launch changes what Tmee speaks: half of a window in another language helps nobody.
    assert_eq!(crate::l10n::language(), Language::English);
    view.update(cx, |v, cx| v.set_app_language(None, cx));
    assert_eq!(saved(&t, cx).app_language, None);
}
