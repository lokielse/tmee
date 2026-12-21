//! What a folder's summaries should know: the project, its names and terms, and the template.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_ai::built_in_template;
use tmee_model::{FolderId, TemplateId};
use tmee_store::{FolderContext, Library, Template};

/// Characters per text. They go into every summary, where room is for the transcript.
const MAX_CHARS: usize = 4000;

struct FolderSettings {
    lib: Library,
    folder: FolderId,
    brief: Entity<TextareaState>,
    glossary: Entity<TextareaState>,
    /// `None`: the built-in one.
    template: Option<TemplateId>,
    templates: Vec<Template>,
    error: Option<SharedString>,
    _changes: [Subscription; 2],
}

/// Opens the settings of a folder as a dialog; an error is a sentence for the user.
pub(super) fn open(lib: &Library, folder: &FolderId, name: &str, window: &mut Window, cx: &mut App) -> Result<(), String> {
    let read = lib.folder_context(folder).and_then(|c| Ok((c, lib.templates()?)));
    let (context, templates) = read.map_err(|e| format!("Couldn't read the folder's settings: {e}"))?;
    let form = cx.new(|cx| FolderSettings::new(lib.clone(), folder.clone(), context, templates, window, cx));
    let title: SharedString = format!("{name} settings").into();
    let brief = form.read(cx).brief.clone();
    let focused = std::cell::Cell::new(false);
    window.open_dialog(cx, move |dialog, window, cx| {
        if !focused.replace(true) {
            brief.focus_handle(cx).focus(window, cx);
        }
        dialog.title(title.clone()).w(px(500.0)).child(form.clone())
    });
    Ok(())
}

impl FolderSettings {
    fn new(lib: Library, folder: FolderId, c: FolderContext, templates: Vec<Template>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let brief = cx.new(|cx| TextareaState::new(window, cx).default_value(c.brief).placeholder("What the project is about and who is in it"));
        let glossary = cx.new(|cx| TextareaState::new(window, cx).default_value(c.glossary).placeholder("Priya — data team lead"));
        // The counters follow the typing.
        let _changes = [&brief, &glossary].map(|t| cx.observe(t, |_, _, cx| cx.notify()));
        FolderSettings { lib, folder, brief, glossary, template: c.template, templates, error: None, _changes }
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
        match self.lib.set_folder_context(&self.folder, &context) {
            Ok(()) => window.close_dialog(cx),
            Err(e) => {
                self.error = Some(format!("Couldn't save the settings: {e}").into());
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

    fn template_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let default = built_in_template().name;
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
            .child(self.text_field("About this project", "A few sentences. Added to every summary in this folder.", &self.brief, px(104.0), cx))
            .child(self.text_field("Names and terms", "One per line. Helps with names the transcript got wrong.", &self.glossary, px(104.0), cx))
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("Summary template"))
                    .child(self.template_picker(cx)),
            )
            .child(div().text_xs().text_color(muted).child("Used from the next summary on."))
            .when_some(self.error.clone(), |d, e| d.child(div().text_sm().text_color(danger).child(e)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(button("cancel-folder", Button::new("cancel").outline().small().label("Cancel").on_click(|_, window, cx| window.close_dialog(cx))))
                    .child(button(
                        "save-folder",
                        Button::new("save").primary().small().label("Save").disabled(self.too_long(cx)).on_click(cx.listener(|v, _, window, cx| v.save(window, cx))),
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::{Root, WindowExt as _};
    use gpui_kit::{AppContext as _, Context, Empty, IntoElement, Modifiers, Render, TestAppContext, VisualTestContext, Window};
    use tmee_model::TemplateId;
    use tmee_store::{FolderContext, Library, Template};

    use super::super::meeting_view::test_support::library;
    use super::{MAX_CHARS, open};

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let _ = cx;
            Empty
        }
    }

    fn opened<'a>(cx: &'a mut TestAppContext, lib: &Library) -> &'a mut VisualTestContext {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(|window, cx| Root::new(cx.new(|_| Blank), window, cx));
        cx.update(|window, cx| {
            window.activate_window();
            open(lib, &lib.inbox(), "Inbox", window, cx).unwrap();
        });
        cx.run_until_parked();
        cx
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
}
