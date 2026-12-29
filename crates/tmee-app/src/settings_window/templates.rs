//! Summary templates: what sections a summary has. The rules about sources and language stay.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_ai::built_in_template;
use tmee_model::TemplateId;
use tmee_store::Template;

use super::{Page, SettingsView, column, editor_page, field, hint};

use crate::l10n::tr;

pub(super) enum TemplateEvent {
    Save(Template),
    Cancel,
    Delete(TemplateId),
}

pub(super) struct TemplateEditor {
    id: TemplateId,
    is_new: bool,
    pub(super) name: Entity<InputState>,
    pub(super) instructions: Entity<TextareaState>,
    pub(super) error: Option<SharedString>,
}

impl EventEmitter<TemplateEvent> for TemplateEditor {}

impl TemplateEditor {
    fn new(t: Template, is_new: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(t.name).placeholder(tr("Short name")));
        let instructions = cx.new(|cx| TextareaState::new(window, cx).default_value(t.instructions).placeholder(tr("Which sections to write, in which order")));
        TemplateEditor { id: t.id, is_new, name, instructions, error: None }
    }

    pub fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        let instructions = self.instructions.read(cx).value().trim().to_owned();
        if name.is_empty() || instructions.is_empty() {
            self.error = Some(if name.is_empty() { tr("Give the template a name.") } else { tr("Say what the summary should contain.") }.into());
            return cx.notify();
        }
        cx.emit(TemplateEvent::Save(Template { id: self.id.clone(), name, instructions }));
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let title: SharedString = trf!("Delete “{name}”?", name = self.name.read(cx).value().trim()).into();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .confirm()
                .title(title.clone())
                .description(tr("Folders that use it go back to the default template. Summaries made with it stay."))
                .ok_text(tr("Delete"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, cx| {
                    let _ = this.update(cx, |v, cx| cx.emit(TemplateEvent::Delete(v.id.clone())));
                    true
                })
        });
    }
}

impl Render for TemplateEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = div().flex().flex_col().gap_4().child(field(tr("Name"), cx).child(Input::new(&self.name).small())).child(
            field(tr("Instructions"), cx).child(
                column()
                    .child(Textarea::new(&self.instructions).h(px(260.0)))
                    .child(hint(tr("Tmee adds the language, the links to the transcript and the rules against guessing by itself."), cx)),
            ),
        );
        let buttons = div()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(self.error.clone(), |d, e| d.child(div().text_sm().text_color(cx.theme().danger).child(e)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(!self.is_new, |d| {
                        d.child(Button::new("delete-template").outline().danger().small().label(tr("Delete…")).on_click(cx.listener(|v, _, window, cx| v.confirm_delete(window, cx))))
                    })
                    .child(div().flex_1())
                    .child(Button::new("cancel").outline().small().label(tr("Cancel")).on_click(cx.listener(|_, _, _, cx| cx.emit(TemplateEvent::Cancel))))
                    .child(Button::new("done").primary().small().label(if self.is_new { tr("Add") } else { tr("Done") }).on_click(cx.listener(|v, _, _, cx| v.save(cx)))),
            );
        editor_page(if self.is_new { tr("New template") } else { tr("Template") }, form, buttons, cx)
    }
}

impl SettingsView {
    pub(super) fn edit_template(&mut self, t: Template, is_new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let editor = cx.new(|cx| TemplateEditor::new(t, is_new, window, cx));
        let events = cx.subscribe(&editor, |v, editor, ev: &TemplateEvent, cx| {
            let done = match ev {
                TemplateEvent::Save(t) => v.lib.save_template(t),
                TemplateEvent::Delete(id) => v.lib.delete_template(id),
                TemplateEvent::Cancel => Ok(()),
            };
            match done {
                Ok(()) => v.back(cx),
                Err(e) => editor.update(cx, |editor, cx| {
                    editor.error = Some(e.to_string().into());
                    cx.notify();
                }),
            }
        });
        self.page = Page::Template { editor, _events: events };
        self.error = None;
        cx.notify();
    }

    pub(super) fn templates_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let (templates, error) = match self.lib.templates() {
            Ok(t) => (t, None),
            Err(e) => (Vec::new(), Some(trf!("Couldn't read the templates: {e}", e = e))),
        };
        let t = cx.theme();
        let (border, muted, danger) = (t.border, t.muted_foreground, t.danger);
        let row = |title: SharedString, text: SharedString, button: Button| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_2()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(div().text_sm().truncate().child(title))
                        .child(div().text_xs().text_color(muted).truncate().child(text)),
                )
                .child(button)
        };
        let copy = Button::new("duplicate").outline().small().label(tr("Duplicate")).on_click(cx.listener(|v, _, window, cx| {
            let t = Template { id: TemplateId::new(), name: tr("Default copy").into(), ..built_in_template() };
            v.edit_template(t, true, window, cx);
        }));
        let mut rows = vec![row(tr("Default").into(), tr("Decisions, my tasks, others' tasks, open questions").into(), copy)];
        for t in templates {
            let first_line: SharedString = t.instructions.lines().next().unwrap_or_default().to_owned().into();
            let name: SharedString = t.name.clone().into();
            let edit = Button::new(SharedString::from(format!("edit-{}", t.id.0))).outline().small().label(tr("Edit"));
            rows.push(row(name, first_line, edit.on_click(cx.listener(move |v, _, window, cx| v.edit_template(t.clone(), false, window, cx)))));
        }
        let new = Button::new("new-template").outline().small().label(tr("New template")).on_click(cx.listener(|v, _, window, cx| {
            v.edit_template(Template { id: TemplateId::new(), name: String::new(), instructions: String::new() }, true, window, cx);
        }));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(hint(tr("A template says which sections a summary has. Choose one per folder, or on a meeting's page."), cx))
            .child(
                div().flex().flex_col().rounded_lg().border_1().border_color(border).overflow_hidden().children(rows.into_iter().enumerate().map(|(i, r)| {
                    div().when(i > 0, |d| d.border_t_1().border_color(border)).child(r)
                })),
            )
            .child(div().flex().child(new))
            .when_some(error, |d, e| d.child(div().text_sm().text_color(danger).child(e)))
            .into_any_element()
    }
}
