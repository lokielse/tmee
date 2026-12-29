//! The General tab: the global shortcuts, what a recording starts with, and where recordings are.
//!
//! The status item menu offers the same choices for the next recording; here they can be found
//! without knowing the menu. Changes are saved at once; the app registers a new shortcut when it
//! sees it on its next tick.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_capture::macos::speech::LanguageOption;

use super::{Now, SettingsView, column, field, hint};
use crate::app_state::translation_target;
use crate::l10n::{Language, tr};
use crate::menu_action::MenuAction;
use crate::menu_model::{LangItem, language_items, language_label, translation_items};
use crate::settings::{Settings, StartView, Whisper};
use crate::shortcut::{self, Role};
use crate::updates::{Updates, Version};

const START_VIEWS: [(StartView, &str); 3] = [(StartView::Captions, t!("Show captions")), (StartView::MainWindow, t!("Open main window")), (StartView::MenuBarOnly, t!("Menu bar only"))];
/// What can write the transcript of a new recording again; `None`: nothing does.
const REFINERS: [Option<Whisper>; 3] = [None, Some(Whisper::Turbo), Some(Whisper::Small)];

fn refiner_name(model: Option<Whisper>) -> SharedString {
    match model {
        None => tr("Off").into(),
        Some(Whisper::Turbo) => "Whisper Turbo".into(),
        Some(Whisper::Small) => "Whisper Small".into(),
    }
}

/// What the picker of the refinement after a recording says below it. `installed`: the files of
/// the chosen model are on this Mac.
pub(super) fn refine_hint(model: Option<Whisper>, installed: bool) -> String {
    let Some(model) = model else {
        return tr("With a model, each new recording is transcribed again on this Mac, before its speakers are identified and it is summarized.").into();
    };
    let name = refiner_name(Some(model));
    if installed {
        return trf!("Each new recording is transcribed again on this Mac with {model}. That takes a while, and replaces the live transcript.", model = name);
    }
    let item = match model {
        Whisper::Turbo => tr("Refine with Whisper Turbo"),
        Whisper::Small => tr("Refine with Whisper Small"),
    };
    let size = crate::library_window::review_download_mb(Some(model));
    trf!("{model} is not on this Mac yet, and Tmee does not download it by itself. Choose {item} once in the Review menu of a meeting ({size} MB); new recordings are refined from then on.", model = name, item = item, size = size)
}

/// What a shortcut is for, below its keys.
pub(super) fn shortcut_about(role: Role, s: &Settings) -> String {
    match role {
        Role::StartStop => tr("Starts and stops a recording from any app.").into(),
        Role::Pause => trf!("Pauses a recording and goes on with it, from any app. {shortcut} stops it, paused or not.", shortcut = shortcut::symbols(&s.hotkey)),
    }
}

/// What a language picker lists.
pub(super) struct Languages {
    pub items: Vec<LangItem>,
    /// What the list says below its items: it is still loading, or macOS gave none.
    pub note: Option<&'static str>,
}

fn languages(options: Option<&[LanguageOption]>, items: Vec<LangItem>) -> Languages {
    let note = match options {
        None => Some(tr("Loading…")),
        Some([]) => Some(tr("Languages couldn't be loaded")),
        Some(_) => None,
    };
    Languages { items, note }
}

/// What tells that the next recording is not in the language chosen here: it goes to a folder
/// with its own.
pub(super) fn folder_language_hint(folder: &str, language: &str) -> String {
    trf!("Recordings saved to “{folder}” are in {language}: the folder has its own language.", folder = folder, language = language_label(language))
}

/// A choice of Tmee's own language: each language by its own name, so that it is found by who
/// cannot read the others. `None`: the language for the user's macOS.
pub(super) fn app_language_name(language: Option<Language>) -> &'static str {
    language.map_or(tr("System default"), Language::name)
}

/// `list`'s items in `menu`; `pick` gets the id of the chosen one.
fn language_menu(mut menu: PopupMenu, list: Languages, this: &WeakEntity<SettingsView>, pick: fn(&mut SettingsView, String, &mut Context<SettingsView>)) -> PopupMenu {
    for i in list.items {
        let (this, id) = (this.clone(), i.id);
        menu = menu.item(PopupMenuItem::new(i.title).checked(i.checked).disabled(!i.enabled).on_click(move |_, _, cx| {
            let id = id.clone();
            let _ = this.update(cx, |v, cx| pick(v, id, cx));
        }));
    }
    match list.note {
        Some(note) => menu.item(PopupMenuItem::new(note).disabled(true)),
        None => menu,
    }
}

impl SettingsView {
    // ---- the shortcuts ----

    /// The window waits for a key press as the new keys of a shortcut.
    pub(super) fn capturing(&self) -> bool {
        self.capture.is_some()
    }

    /// The shortcut whose new keys the window waits for.
    pub(super) fn capturing_for(&self) -> Option<Role> {
        self.capture.as_ref().map(|(role, _)| *role)
    }

    /// Waits for the new keys of `role`'s shortcut, or gives up waiting for them. Every key press
    /// in this window is the answer until then: also those the app's menu or a text field would
    /// take.
    fn toggle_capture(&mut self, role: Role, window: &mut Window, cx: &mut Context<Self>) {
        let waited_for = self.capturing_for();
        self.stop_capture(cx);
        if waited_for == Some(role) {
            return;
        }
        let (this, here) = (cx.weak_entity(), window.window_handle());
        let keys = cx.intercept_keystrokes(move |ev, window, cx| {
            if window.window_handle() == here {
                cx.stop_propagation();
                let _ = this.update(cx, |v, cx| v.key_pressed(role, &ev.keystroke, cx));
            }
        });
        self.capture = Some((role, keys));
        cx.notify();
    }

    pub(super) fn stop_capture(&mut self, cx: &mut Context<Self>) {
        if self.capture.take().is_some() {
            self.shortcut_error = None;
            cx.notify();
        }
    }

    fn key_pressed(&mut self, role: Role, key: &Keystroke, cx: &mut Context<Self>) {
        if key.key == "escape" && !key.modifiers.modified() {
            return self.stop_capture(cx);
        }
        let other = role.other();
        // The keys of the other shortcut would leave one of the two without a press.
        let new = shortcut::from_keystroke(key).and_then(|spec| if shortcut::same(&spec, other.saved(self.state.read(cx).settings())) { Err(other.taken()) } else { Ok(spec) });
        match new {
            Ok(spec) => {
                self.stop_capture(cx);
                self.apply(|s| s.set_shortcut(role, spec), cx);
            }
            Err(why) => {
                self.shortcut_error = Some(why);
                cx.notify();
            }
        }
    }

    /// What is wrong with `role`'s shortcut, if anything, and whether it is a warning.
    pub(super) fn shortcut_note(&self, role: Role, cx: &App) -> Option<(String, bool)> {
        if self.capturing_for() == Some(role) {
            return Some(self.shortcut_error.map_or_else(|| (tr("Press the keys to use, or Esc to keep the old ones.").into(), false), |why| (tr(why).into(), true)));
        }
        let saved = shortcut::symbols(role.saved(self.state.read(cx).settings()));
        Now::get(cx).shortcuts_unavailable[role as usize].then(|| (trf!("macOS didn't let Tmee have {shortcut}. Another app may use it: try another one.", shortcut = saved), true))
    }

    /// What is said below the keys of `role`'s shortcut, and whether it is a warning: what is
    /// wrong with them, else what they are for.
    pub(super) fn shortcut_line(&self, role: Role, cx: &App) -> (String, bool) {
        self.shortcut_note(role, cx).unwrap_or_else(|| (shortcut_about(role, self.state.read(cx).settings()), false))
    }

    /// The keys of `role`'s shortcut as a button that takes new ones, a way back to the keys a
    /// new user has, and what the shortcut is for or what is wrong with it.
    fn shortcut_keys(&self, role: Role, s: &Settings, cx: &mut Context<Self>) -> Div {
        let (keys_id, reset_id, keys_at, reset_at) = match role {
            Role::StartStop => ("shortcut-keys", "shortcut-reset", "shortcut", "reset-shortcut"),
            Role::Pause => ("pause-shortcut-keys", "pause-shortcut-reset", "pause-shortcut", "reset-pause-shortcut"),
        };
        let capturing = self.capturing_for() == Some(role);
        let keys = Button::new(keys_id)
            .small()
            .map(|b| if capturing { b.primary().label(tr("Type the shortcut…")) } else { b.outline().label(shortcut::symbols(role.saved(s))) })
            .on_click(cx.listener(move |v, _, window, cx| v.toggle_capture(role, window, cx)));
        let default = role.default_keys();
        // No way back while the other shortcut has those keys.
        let reset = (!capturing && role.saved(s) != default && !shortcut::same(default, role.other().saved(s))).then(|| {
            let reset = Button::new(reset_id).ghost().small().label(tr("Reset")).on_click(cx.listener(move |v, _, _, cx| v.apply(|s| s.set_shortcut(role, default.into()), cx)));
            div().debug_selector(|| reset_at.into()).child(reset)
        });
        let (line, warn) = self.shortcut_line(role, cx);
        let note = div().text_xs().text_color(if warn { cx.theme().warning } else { cx.theme().muted_foreground }).child(line);
        column().child(div().flex().items_center().gap_2().child(div().debug_selector(|| keys_at.into()).child(keys)).children(reset)).child(note)
    }

    /// `None`: the language for the user's macOS. The words on screen stay as they are: Tmee
    /// speaks one language from its launch to its end.
    pub(super) fn set_app_language(&mut self, language: Option<Language>, cx: &mut Context<Self>) {
        self.apply(|s| s.set_app_language(language.map(|l| l.id().to_owned())), cx);
    }

    pub(super) fn set_refine_after_recording(&mut self, model: Option<Whisper>, cx: &mut Context<Self>) {
        self.apply(|s| s.set_refine_after_recording(model), cx);
    }

    // ---- what a recording starts with ----

    pub(super) fn set_start_view(&mut self, view: StartView, cx: &mut Context<Self>) {
        self.apply(|s| s.set_start_view(view), cx);
    }

    /// A running recording keeps what it started with, so these wait until it ended: a change
    /// that does nothing now would only confuse.
    fn locked(&self, cx: &App) -> bool {
        Now::get(cx).recording
    }

    fn set_live_transcript(&mut self, on: bool, cx: &mut Context<Self>) {
        if !self.locked(cx) {
            self.apply(|s| s.set_live_transcript(on), cx);
        }
    }

    /// Also when it is the language already: choosing it again tries a failed download again.
    pub(super) fn set_meeting_language(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.locked(cx) {
            // The app downloads its speech model if needed, and asks what it translates to.
            let _ = self.actions.send(MenuAction::SetMeetingLanguage(id.clone()));
            self.apply(|s| s.set_meeting_language(id), cx);
        }
    }

    /// `None` turns translation off and keeps its language for the next time.
    pub(super) fn set_translation(&mut self, to: Option<String>, cx: &mut Context<Self>) {
        if self.locked(cx) {
            return;
        }
        self.apply(
            |s| match to {
                Some(id) => {
                    s.set_user_language(Some(id))?;
                    s.set_translation_enabled(true)
                }
                None => s.set_translation_enabled(false),
            },
            cx,
        );
    }

    pub(super) fn meeting_languages(&self, cx: &App) -> Languages {
        let lists = self.lists.lock().unwrap_or_else(|p| p.into_inner());
        let speech = lists.speech.as_deref();
        languages(speech, language_items(speech.unwrap_or_default(), &self.state.read(cx).settings().meeting_language))
    }

    /// The languages the meeting language can be translated to; not loaded while the list is
    /// still the one of another meeting language.
    pub(super) fn translation_languages(&self, cx: &App) -> Languages {
        let state = self.state.read(cx);
        let s = state.settings();
        let lists = self.lists.lock().unwrap_or_else(|p| p.into_inner());
        // A folder with its own language decides what the next recording is translated from.
        let meeting_language = state.meeting_language();
        let options = lists.translation.as_ref().filter(|(from, _)| *from == meeting_language).map(|(_, l)| l.as_slice());
        let selected = if s.translation_enabled { state.user_language() } else { String::new() };
        languages(options, translation_items(options.unwrap_or_default(), &selected, s.ai.translation_provider().is_some()))
    }

    // ---- rendering ----

    pub(super) fn general_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let s = self.state.read(cx).settings().clone();
        let start_stop_keys = self.shortcut_keys(Role::StartStop, &s, cx);
        let pause_keys = self.shortcut_keys(Role::Pause, &s, cx);

        let state = self.state.read(cx);
        let user_language = state.user_language();
        let locked = self.locked(cx);
        let this = cx.weak_entity();

        let muted = cx.theme().muted_foreground;
        let warning = cx.theme().warning;

        let start_view = START_VIEWS.iter().find(|(v, _)| *v == s.start_view).map_or("", |(_, title)| tr(title));
        let start = Button::new("start-view").outline().small().label(start_view).dropdown_caret(true).dropdown_menu({
            let (this, current) = (this.clone(), s.start_view);
            move |mut menu, _, _| {
                for (view, title) in START_VIEWS {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(tr(title)).checked(view == current).on_click(move |_, _, cx| {
                        let _ = this.update(cx, |v, cx| v.set_start_view(view, cx));
                    }));
                }
                menu
            }
        });

        let refine = Button::new("refine-after-recording").outline().small().label(refiner_name(s.refine_after_recording)).dropdown_caret(true).dropdown_menu({
            let (this, current) = (this.clone(), s.refine_after_recording);
            move |mut menu, _, _| {
                for model in REFINERS {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(refiner_name(model)).checked(model == current).on_click(move |_, _, cx| {
                        let _ = this.update(cx, |v, cx| v.set_refine_after_recording(model, cx));
                    }));
                }
                menu
            }
        });
        // A model that is chosen and not here does nothing: that is worth more than grey.
        let refining = s.refine_after_recording.is_none_or(|model| crate::library_window::review_seems_installed(Some(model)));
        let refine_note = div()
            .text_xs()
            .text_color(if refining { muted } else { warning })
            .when(!refining, |d| d.debug_selector(|| "refine-model-missing".into()))
            .child(refine_hint(s.refine_after_recording, refining));

        let meeting = Button::new("meeting-language").outline().small().label(language_label(&s.meeting_language)).dropdown_caret(true).disabled(locked).dropdown_menu({
            let this = this.clone();
            move |menu, _, cx| {
                let Some(list) = this.upgrade().map(|v| v.read(cx).meeting_languages(cx)) else { return menu };
                language_menu(menu.scrollable(true).max_h(px(320.0)), list, &this, |v, id, cx| v.set_meeting_language(id, cx))
            }
        });
        let translate = Button::new("translate-to")
            .outline()
            .small()
            .label(if s.translation_enabled { language_label(&user_language) } else { tr("Off").into() })
            .dropdown_caret(true)
            .disabled(locked)
            .dropdown_menu({
                let (this, on) = (this.clone(), s.translation_enabled);
                move |menu, _, cx| {
                    let Some(list) = this.upgrade().map(|v| v.read(cx).translation_languages(cx)) else { return menu };
                    let off = this.clone();
                    let menu = menu.scrollable(true).max_h(px(320.0)).item(PopupMenuItem::new(tr("Off")).checked(!on).on_click(move |_, _, cx| {
                        let _ = off.update(cx, |v, cx| v.set_translation(None, cx));
                    }));
                    language_menu(menu.separator(), list, &this, |v, id, cx| v.set_translation(Some(id), cx))
                }
            });
        let of_folder = state.folder_language();
        let translation = if !s.translation_enabled {
            tr("Captions and transcripts stay in the meeting language.")
        } else if translation_target(&s, None, &*state.live_factory(), &state.meeting_language()).is_none() {
            tr("The same as the meeting language: nothing is translated.")
        } else {
            tr("Captions and transcripts show both languages.")
        };

        let updates = cx.try_global::<Updates>().cloned().unwrap_or_default();
        let check = Button::new("check-updates").outline().small().label(tr("Check Now")).disabled(updates.checking).on_click(cx.listener(|v, _, _, _| {
            let _ = v.actions.send(MenuAction::CheckForUpdates);
        }));
        // Tmee installs nothing itself: the page of the release has the download.
        let download = updates.available.map(|new| {
            let page = Button::new("download-update").primary().small().label(tr("Download…")).on_click(move |_, _, cx| cx.open_url(&new.page()));
            div().debug_selector(|| "download-update".into()).child(page)
        });
        let found = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().min_w_0().text_sm().child(updates.sentence(Version::current())))
            .child(div().flex_none().debug_selector(|| "check-updates".into()).child(check))
            .children(download);

        let chosen = s.app_language.as_deref().and_then(Language::from_id);
        let app_language = Button::new("app-language").outline().small().label(app_language_name(chosen)).dropdown_caret(true).dropdown_menu({
            let this = this.clone();
            move |mut menu, _, _| {
                for language in std::iter::once(None).chain(Language::ALL.map(Some)) {
                    let this = this.clone();
                    menu = menu.item(PopupMenuItem::new(app_language_name(language)).checked(language == chosen).on_click(move |_, _, cx| {
                        let _ = this.update(cx, |v, cx| v.set_app_language(language, cx));
                    }));
                }
                menu
            }
        });

        let folder = state.library().media_root().to_owned();
        let shown = home_relative(&folder);

        div()
            .flex()
            .flex_col()
            .gap_4()
            .when(locked, |d| d.child(div().text_sm().text_color(muted).child(tr("Recording now. What it started with can be changed when it has ended."))))
            .child(field(tr("Shortcut"), cx).child(start_stop_keys))
            .child(field(tr("Pause shortcut"), cx).child(pause_keys))
            .child(field(tr("When starting"), cx).child(div().flex().child(start)))
            .child(field(tr("Live transcript"), cx).child(toggle(
                "live-transcript",
                tr("Transcribe while recording"),
                tr("Captions need it. Without it, transcribe a meeting afterwards on its page."),
                s.live_transcript,
                locked,
                cx.listener(|v, on: &bool, _, cx| v.set_live_transcript(*on, cx)),
                cx,
            )))
            .child(field(tr("Language"), cx).child(
                column()
                    .child(div().flex().child(meeting))
                    .child(hint(tr("What is spoken in your meetings. A new language downloads its speech model first."), cx))
                    .when_some(of_folder, |d, (folder, language)| d.child(div().debug_selector(|| "folder-language-note".into()).child(hint(folder_language_hint(&folder, &language), cx)))),
            ))
            .child(field(tr("Translate to"), cx).child(column().child(div().flex().child(translate)).child(hint(translation, cx))))
            .child(field(tr("Reminder"), cx).child(toggle(
                "reminder",
                tr("Remind me to record"),
                tr("Asks when another app starts to use the microphone."),
                s.reminder_enabled,
                false,
                cx.listener(|v, on: &bool, _, cx| {
                    let on = *on;
                    v.apply(|s| s.set_reminder_enabled(on), cx);
                }),
                cx,
            )))
            .child(field(tr("Refinement"), cx).child(column().child(div().flex().child(div().debug_selector(|| "refine-after-recording".into()).child(refine))).child(refine_note)))
            .child(field(tr("Speakers"), cx).child(toggle(
                "identify-speakers",
                tr("Identify speakers after recording"),
                tr("Tells the voices apart on this Mac. Downloads 64 MB on first use."),
                s.identify_speakers,
                false,
                cx.listener(|v, on: &bool, _, cx| {
                    let on = *on;
                    v.apply(|s| s.set_identify_speakers(on), cx);
                }),
                cx,
            )))
            .child(field(tr("App language"), cx).child(
                column().child(div().flex().child(div().debug_selector(|| "app-language".into()).child(app_language))).child(hint(tr("The language of Tmee itself. A change applies when Tmee is opened again."), cx)),
            ))
            .child(
                field(tr("Updates"), cx).child(
                    toggle(
                        "check-for-updates",
                        tr("Check for updates automatically"),
                        tr("Asks GitHub once a day. Nothing about you or your meetings is sent."),
                        s.check_for_updates,
                        false,
                        cx.listener(|v, on: &bool, _, cx| {
                            let on = *on;
                            v.apply(|s| s.set_check_for_updates(on), cx);
                        }),
                        cx,
                    )
                    .child(found),
                ),
            )
            .child(
                field(tr("Recordings"), cx).child(
                    column()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().min_w_0().text_sm().truncate().child(shown))
                                .child(Button::new("show-recordings").outline().small().flex_none().label(tr("Show in Finder")).on_click(move |_, _, cx| cx.reveal_path(&folder))),
                        )
                        .child(hint(tr("Audio and video stay in this folder on your Mac."), cx)),
                ),
            )
            .into_any_element()
    }
}

/// A switch with what it does below; `selector` finds it in tests.
fn toggle(selector: &'static str, label: &'static str, about: &'static str, on: bool, disabled: bool, on_click: impl Fn(&bool, &mut Window, &mut App) + 'static, cx: &App) -> Div {
    let switch = Switch::new(selector).small().checked(on).label(label).disabled(disabled).on_click(on_click);
    column().child(div().h_6().flex().items_center().child(div().debug_selector(move || selector.into()).child(switch))).child(hint(about, cx))
}

/// `~/Library/…` for a path in the user's home folder.
fn home_relative(path: &std::path::Path) -> String {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}
