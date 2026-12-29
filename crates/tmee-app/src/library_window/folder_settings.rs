//! What a folder says about its meetings: the project, its names and terms, the language that is
//! spoken in them, and the template of their summaries.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use std::sync::{Arc, Mutex};

use crossbeam_channel::Sender;
use gpui_kit::*;
use tmee_model::{FolderId, TemplateId};
use tmee_store::{FolderContext, Library, Template};

use crate::l10n::tr;
use crate::menu_action::MenuAction;
use crate::menu_model::{LangItem, Lists, language_items, language_label};

/// Characters per text. They go into every summary, where room is for the transcript.
const MAX_CHARS: usize = 4000;
/// The choice of a folder without a language of its own.
const SAME_LANGUAGE: &str = t!("Same as other recordings");

/// What the folder settings take from the app: the speech languages as the menu lists them, and
/// where to say that a folder has another language (the app downloads its speech model).
/// `library_window::set_speech` sets it; without it only "no own language" can be chosen.
#[derive(Clone)]
pub struct Speech {
    pub lists: Arc<Mutex<Lists>>,
    pub actions: Sender<MenuAction>,
}

impl Global for Speech {}

struct FolderSettings {
    lib: Library,
    folder: FolderId,
    brief: Entity<TextareaState>,
    glossary: Entity<TextareaState>,
    /// `None`: the built-in one.
    template: Option<TemplateId>,
    templates: Vec<Template>,
    /// What is spoken in the folder's meetings (BCP 47); `None`: what is chosen for recordings.
    language: Option<String>,
    /// `language` as it is saved.
    saved_language: Option<String>,
    error: Option<SharedString>,
    _changes: [Subscription; 2],
}

/// Opens the settings of a folder as a dialog; an error is a sentence for the user.
pub(super) fn open(lib: &Library, folder: &FolderId, name: &str, window: &mut Window, cx: &mut App) -> Result<(), String> {
    open_form(lib, folder, name, window, cx).map(|_| ())
}

fn open_form(lib: &Library, folder: &FolderId, name: &str, window: &mut Window, cx: &mut App) -> Result<Entity<FolderSettings>, String> {
    let read = lib.folder_context(folder).and_then(|c| Ok((c, lib.folder_language(folder)?, lib.templates()?)));
    let (context, language, templates) = read.map_err(|e| trf!("Couldn't read the folder's settings: {error}", error = e))?;
    let form = cx.new(|cx| FolderSettings::new(lib.clone(), folder.clone(), context, language, templates, window, cx));
    let title: SharedString = trf!("{name} settings", name = name).into();
    let brief = form.read(cx).brief.clone();
    let focused = std::cell::Cell::new(false);
    let shown = form.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        if !focused.replace(true) {
            brief.focus_handle(cx).focus(window, cx);
        }
        dialog.title(title.clone()).w(px(500.0)).child(shown.clone())
    });
    Ok(form)
}

impl FolderSettings {
    fn new(lib: Library, folder: FolderId, c: FolderContext, language: Option<String>, templates: Vec<Template>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let brief = cx.new(|cx| TextareaState::new(window, cx).default_value(c.brief).placeholder(tr("What the project is about and who is in it")));
        let glossary = cx.new(|cx| TextareaState::new(window, cx).default_value(c.glossary).placeholder(tr("Priya — data team lead")));
        // The counters follow the typing.
        let _changes = [&brief, &glossary].map(|t| cx.observe(t, |_, _, cx| cx.notify()));
        FolderSettings { lib, folder, brief, glossary, template: c.template, templates, saved_language: language.clone(), language, error: None, _changes }
    }

    /// The speech languages to choose from, as the menu lists them, and what to say below them
    /// when there are none (yet).
    fn languages(&self, cx: &App) -> (Vec<LangItem>, Option<&'static str>) {
        let speech = cx.try_global::<Speech>().and_then(|s| s.lists.lock().unwrap_or_else(|p| p.into_inner()).speech.clone());
        let note = match speech.as_deref() {
            None => Some(tr("Loading…")),
            Some([]) => Some(tr("Languages couldn't be loaded")),
            Some(_) => None,
        };
        (language_items(speech.as_deref().unwrap_or_default(), self.language.as_deref().unwrap_or_default()), note)
    }

    fn pick_language(&mut self, language: Option<String>, cx: &mut Context<Self>) {
        self.language = language;
        cx.notify();
    }

    fn too_long(&self, cx: &App) -> bool {
        [&self.brief, &self.glossary].into_iter().any(|t| count(t, cx) > MAX_CHARS)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.too_long(cx) {
            return;
        }
        let text = |t: &Entity<TextareaState>| t.read(cx).value().trim().to_owned();
        let context = FolderContext { brief: text(&self.brief), glossary: text(&self.glossary), template: self.template.clone() };
        let saved = self.lib.set_folder_context(&self.folder, &context).and_then(|()| self.lib.set_folder_language(&self.folder, self.language.as_deref()));
        match saved {
            Ok(()) => {
                // The app downloads the speech model of a language that is new to it.
                if self.language != self.saved_language
                    && let Some(speech) = cx.try_global::<Speech>()
                {
                    let _ = speech.actions.send(MenuAction::FolderLanguageSet(self.language.clone()));
                }
                window.close_dialog(cx)
            }
            Err(e) => {
                self.error = Some(trf!("Couldn't save the settings: {error}", error = e).into());
                cx.notify();
            }
        }
    }

    fn text_field(&self, label: &'static str, hint: &'static str, text: &Entity<TextareaState>, height: Pixels, cx: &App) -> Div {
        let t = cx.theme();
        let n = count(text, cx);
        v_flex()
            .gap_1()
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(label))
            .child(Textarea::new(text).h(height))
            .child(
                h_flex()
                    .justify_between()
                    .gap_3()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child(hint)
                    .child(div().flex_none().when(n > MAX_CHARS, |d| d.text_color(t.danger)).child(format!("{n} / {MAX_CHARS}"))),
            )
    }

    fn language_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let label = self.language.as_deref().map_or_else(|| tr(SAME_LANGUAGE).to_owned(), language_label);
        let this = cx.weak_entity();
        Button::new("folder-language").outline().small().label(label).dropdown_caret(true).dropdown_menu(move |menu, _, cx| {
            let Some((own, (items, note))) = this.upgrade().map(|v| (v.read(cx).language.is_some(), v.read(cx).languages(cx))) else { return menu };
            let none = this.clone();
            let mut menu = menu.scrollable(true).max_h(px(320.0)).item(PopupMenuItem::new(tr(SAME_LANGUAGE)).checked(!own).on_click(move |_, _, cx| {
                let _ = none.update(cx, |v, cx| v.pick_language(None, cx));
            }));
            menu = menu.separator();
            for i in items {
                let (this, id) = (this.clone(), i.id);
                menu = menu.item(PopupMenuItem::new(i.title).checked(i.checked).disabled(!i.enabled).on_click(move |_, _, cx| {
                    let _ = this.update(cx, |v, cx| v.pick_language(Some(id.clone()), cx));
                }));
            }
            match note {
                Some(note) => menu.item(PopupMenuItem::new(note).disabled(true)),
                None => menu,
            }
        })
    }

    fn template_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let default = tr("Default").to_owned();
        let current = self.templates.iter().find(|t| Some(&t.id) == self.template.as_ref());
        let label = current.map_or(default.clone(), |t| t.name.clone());
        let choices: Vec<(Option<TemplateId>, String)> =
            std::iter::once((None, default)).chain(self.templates.iter().map(|t| (Some(t.id.clone()), t.name.clone()))).collect();
        let (chosen, this) = (current.map(|t| t.id.clone()), cx.weak_entity());
        Button::new("folder-template").outline().small().label(label).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
            for (id, name) in &choices {
                let (this, pick) = (this.clone(), id.clone());
                menu = menu.item(PopupMenuItem::new(name.clone()).checked(*id == chosen).on_click(move |_, _, cx| {
                    let _ = this.update(cx, |v, cx| {
                        v.template = pick.clone();
                        cx.notify();
                    });
                }));
            }
            menu
        })
    }
}

fn count(t: &Entity<TextareaState>, cx: &App) -> usize {
    t.read(cx).value().trim().chars().count()
}

impl Render for FolderSettings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let (muted, danger) = (t.muted_foreground, t.danger);
        let button = |id: &'static str, b: Button| div().debug_selector(move || id.into()).child(b);
        v_flex()
            .gap_4()
            .child(self.text_field(tr("About this project"), tr("A few sentences. Added to every summary in this folder."), &self.brief, px(104.0), cx))
            .child(self.text_field(tr("Names and terms"), tr("One per line. Helps with names the transcript got wrong."), &self.glossary, px(104.0), cx))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(tr("Meeting language")))
                            .child(div().debug_selector(|| "folder-language".into()).child(self.language_picker(cx))),
                    )
                    .child(div().text_xs().text_color(muted).child(tr("What is spoken in this folder's meetings. Recordings saved here are transcribed in it."))),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .justify_between()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(tr("Summary template")))
                            .child(self.template_picker(cx)),
                    )
                    .child(div().text_xs().text_color(muted).child(tr("Used from the next summary on."))),
            )
            .when_some(self.error.clone(), |d, e| d.child(div().text_sm().text_color(danger).child(e)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(button("cancel-folder", Button::new("cancel").outline().small().label(tr("Cancel")).on_click(|_, window, cx| window.close_dialog(cx))))
                    .child(button(
                        "save-folder",
                        Button::new("save").primary().small().label(tr("Save")).disabled(self.too_long(cx)).on_click(cx.listener(|v, _, window, cx| v.save(window, cx))),
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use crossbeam_channel::{Receiver, unbounded};
    use gpui_kit::component::{Root, WindowExt as _};
    use gpui_kit::{AppContext as _, Context, Empty, Entity, IntoElement, Modifiers, Render, TestAppContext, VisualTestContext, Window};
    use tmee_capture::macos::speech::{LangStatus, LanguageOption};
    use tmee_model::TemplateId;
    use tmee_store::{FolderContext, Library, Template};

    use super::super::meeting_view::test_support::library;
    use super::{FolderSettings, MAX_CHARS, Speech, open_form};
    use crate::menu_action::MenuAction;
    use crate::menu_model::Lists;

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let _ = cx;
            Empty
        }
    }

    fn opened<'a>(cx: &'a mut TestAppContext, lib: &Library) -> &'a mut VisualTestContext {
        opened_form(cx, lib).1
    }

    fn opened_form<'a>(cx: &'a mut TestAppContext, lib: &Library) -> (Entity<FolderSettings>, &'a mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Blank), window, cx));
        cx.update(|window, _| window.activate_window());
        (reopened(cx, lib), cx)
    }

    /// The Inbox's settings, opened in the window that is there.
    fn reopened(cx: &mut VisualTestContext, lib: &Library) -> Entity<FolderSettings> {
        let form = cx.update(|window, cx| open_form(lib, &lib.inbox(), "Inbox", window, cx).unwrap());
        cx.run_until_parked();
        form
    }

    /// The app as the folder settings know it: English is installed, German can be downloaded.
    /// What they tell the app comes out of the receiver.
    fn speech(cx: &mut TestAppContext) -> Receiver<MenuAction> {
        let language = |id: &str, name: &str, status| LanguageOption { id: id.into(), name: name.into(), status };
        let speech = vec![language("de-DE", "German (Germany)", LangStatus::Downloadable), language("en-US", "English (United States)", LangStatus::Installed)];
        let (actions, told) = unbounded();
        cx.update(|cx| cx.set_global(Speech { lists: Arc::new(Mutex::new(Lists { speech: Some(speech), ..Lists::default() })), actions }));
        told
    }

    /// The languages to choose from: each title, and whether it is the chosen one.
    fn choices(form: &Entity<FolderSettings>, cx: &mut VisualTestContext) -> (Vec<(String, bool)>, Option<&'static str>) {
        let (items, note) = form.read_with(cx, |v, cx| v.languages(cx));
        (items.into_iter().map(|i| (i.title, i.checked)).collect(), note)
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let b = cx.debug_bounds(selector).unwrap();
        cx.simulate_click(b.center(), Modifiers::default());
        cx.run_until_parked();
    }

    fn is_open(cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| window.has_active_dialog(cx))
    }

    fn a_context(lib: &Library, brief: String) -> FolderContext {
        lib.save_template(&Template { id: TemplateId("t".into()), name: "1:1".into(), instructions: "Mood".into() }).unwrap();
        let c = FolderContext { brief, glossary: "Priya".into(), template: Some(TemplateId("t".into())) };
        lib.set_folder_context(&lib.inbox(), &c).unwrap();
        c
    }

    #[gpui_kit::test]
    fn saving_updates_the_folder_context(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let before = a_context(&lib, String::new());
        let cx = opened(cx, &lib);
        cx.simulate_input("Atlas is our billing platform.");
        click("save-folder", cx);
        assert!(!is_open(cx));
        assert_eq!(lib.folder_context(&lib.inbox()).unwrap(), FolderContext { brief: "Atlas is our billing platform.".into(), ..before });
    }

    #[gpui_kit::test]
    fn cancel_changes_nothing(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let before = a_context(&lib, "old".into());
        let cx = opened(cx, &lib);
        cx.simulate_input("new");
        click("cancel-folder", cx);
        assert!(!is_open(cx));
        assert_eq!(lib.folder_context(&lib.inbox()).unwrap(), before);
    }

    #[gpui_kit::test]
    fn too_long_text_cannot_be_saved(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let before = a_context(&lib, "字".repeat(MAX_CHARS));
        let cx = opened(cx, &lib);
        cx.simulate_input("x");
        click("save-folder", cx);
        assert!(is_open(cx));
        assert_eq!(lib.folder_context(&lib.inbox()).unwrap(), before);
        cx.simulate_keystrokes("backspace");
        click("save-folder", cx);
        assert!(!is_open(cx));
    }

    #[gpui_kit::test]
    fn a_folder_gets_its_own_language_and_the_app_hears_of_it(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let before = a_context(&lib, "old".into());
        let told = speech(cx);
        let (form, cx) = opened_form(cx, &lib);
        assert!(cx.debug_bounds("folder-language").is_some());
        let offered = [("English (United States)".to_owned(), false), ("German (Germany) — download".to_owned(), false)];
        assert_eq!(choices(&form, cx), (offered.to_vec(), None));

        form.update(cx, |v, cx| v.pick_language(Some("de-DE".into()), cx));
        cx.run_until_parked();
        assert_eq!(lib.folder_language(&lib.inbox()).unwrap(), None, "not before it is saved");
        click("save-folder", cx);
        assert!(!is_open(cx));
        assert_eq!(lib.folder_language(&lib.inbox()).unwrap().as_deref(), Some("de-DE"));
        assert_eq!(lib.folder_context(&lib.inbox()).unwrap(), before);
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [MenuAction::FolderLanguageSet(Some("de-DE".into()))]);
    }

    #[gpui_kit::test]
    fn a_language_that_stays_is_no_news_and_one_that_goes_is(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        lib.set_folder_language(&lib.inbox(), Some("de-DE")).unwrap();
        let told = speech(cx);
        let (form, cx) = opened_form(cx, &lib);
        assert_eq!(choices(&form, cx).0, [("English (United States)".to_owned(), false), ("German (Germany) — download".to_owned(), true)]);
        cx.simulate_input("Atlas is our billing platform.");
        click("save-folder", cx);
        assert_eq!(lib.folder_language(&lib.inbox()).unwrap().as_deref(), Some("de-DE"));
        assert_eq!(lib.folder_context(&lib.inbox()).unwrap().brief, "Atlas is our billing platform.");
        assert_eq!(told.try_iter().count(), 0);

        // Cancelled: the language stays.
        let form = reopened(cx, &lib);
        form.update(cx, |v, cx| v.pick_language(None, cx));
        click("cancel-folder", cx);
        assert_eq!(lib.folder_language(&lib.inbox()).unwrap().as_deref(), Some("de-DE"));
        assert_eq!(told.try_iter().count(), 0);

        let form = reopened(cx, &lib);
        form.update(cx, |v, cx| v.pick_language(None, cx));
        cx.run_until_parked();
        assert_eq!(choices(&form, cx).0.iter().filter(|(_, checked)| *checked).count(), 0);
        click("save-folder", cx);
        assert!(!is_open(cx));
        assert_eq!(lib.folder_language(&lib.inbox()).unwrap(), None);
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [MenuAction::FolderLanguageSet(None)]);
    }

    #[gpui_kit::test]
    fn a_language_that_is_not_offered_stays_the_folders(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        lib.set_folder_language(&lib.inbox(), Some("fr-FR")).unwrap();
        // The app's languages are not known (yet).
        let (form, cx) = opened_form(cx, &lib);
        assert_eq!(choices(&form, cx), (vec![("French (France)".to_owned(), true)], Some("Loading…")));
        click("save-folder", cx);
        assert_eq!(lib.folder_language(&lib.inbox()).unwrap().as_deref(), Some("fr-FR"));
    }
}
