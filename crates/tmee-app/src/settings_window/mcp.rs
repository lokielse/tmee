//! The MCP tab: how an agent is told about Tmee's read-only server (design §6.9). Each piece to
//! type or paste has a button that copies it, and names the Tmee that runs.

use std::time::Duration;

use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{SettingsView, column, hint};
use crate::l10n::tr;
use crate::mcp_setup;

/// How long a button says that it copied.
pub(super) const COPIED_FOR: Duration = Duration::from_secs(2);

/// A piece of text an agent is set up with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Snippet {
    /// The command for a terminal that adds the server to Claude Code.
    ClaudeCode,
    /// What goes into the JSON file other agents keep their servers in.
    Json,
}

impl Snippet {
    fn selector(self) -> &'static str {
        match self {
            Snippet::ClaudeCode => "copy-claude-code",
            Snippet::Json => "copy-mcp-json",
        }
    }
}

impl SettingsView {
    pub(super) fn snippet(&self, which: Snippet) -> String {
        match which {
            Snippet::ClaudeCode => mcp_setup::claude_code_command(&self.program.path),
            Snippet::Json => mcp_setup::json_config(&self.program.path),
        }
    }

    /// The snippet whose button says that it copied.
    pub(super) fn copied(&self) -> Option<Snippet> {
        self.copied.as_ref().map(|(which, _)| *which)
    }

    /// What the button of a snippet says.
    pub(super) fn copy_label(&self, which: Snippet) -> &'static str {
        if self.copied() == Some(which) { tr("Copied") } else { tr("Copy") }
    }

    fn copy_snippet(&mut self, which: Snippet, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.snippet(which)));
        // The button says so for a moment; a second click starts the moment again.
        let back = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = this.update(cx, |v, cx| {
                v.copied = None;
                cx.notify();
            });
        });
        self.copied = Some((which, back));
        cx.notify();
    }

    /// A snippet under the name of what it is for: the button that copies it, the text as it is
    /// typed, and what to do with it. As wide as the tab, so that a path fits a line.
    fn snippet_section(&self, which: Snippet, title: SharedString, about: &'static str, cx: &mut Context<Self>) -> Div {
        let t = cx.theme();
        let copy = Button::new(which.selector()).outline().small().label(self.copy_label(which)).on_click(cx.listener(move |v, _, _, cx| v.copy_snippet(which, cx)));
        let text = div()
            .px_2p5()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(t.border)
            .bg(t.muted)
            .font_family(t.mono_font_family.clone())
            .text_xs()
            .child(self.snippet(which));
        let head = div()
            .flex()
            .items_center()
            .justify_between()
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
            .child(div().flex_none().debug_selector(move || which.selector().into()).child(copy));
        div().flex().flex_col().gap_1p5().child(head).child(text).child(hint(about, cx))
    }

    pub(super) fn mcp_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let warning = cx.theme().warning;
        let claude_code = self.snippet_section(
            Snippet::ClaudeCode,
            "Claude Code".into(),
            tr("Run this once in Terminal. It adds Tmee for all your projects; without “--scope user”, for the folder you are in only."),
            cx,
        );
        let json = self.snippet_section(
            Snippet::Json,
            tr("Other agents").into(),
            tr("For agents that keep their MCP servers in a JSON file, such as Claude Desktop and Cursor: add this to that file."),
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                column()
                    .child(div().text_sm().child(tr("Agents such as Claude Code can read your meetings through Tmee's MCP server: folders, meetings, transcripts, summaries and search.")))
                    .child(hint(tr("The server only reads: an agent cannot change or delete anything. Tmee doesn't have to be open for it."), cx))
                    .when(!self.program.running, |d| {
                        d.child(
                            div()
                                .debug_selector(|| "mcp-not-installed".into())
                                .pt_1()
                                .text_xs()
                                .text_color(warning)
                                .child(tr("Tmee is running from a place that will be gone later. Move it to the Applications folder first: what is below is for the Tmee there.")),
                        )
                    }),
            )
            .child(claude_code)
            .child(json)
            .into_any_element()
    }
}
