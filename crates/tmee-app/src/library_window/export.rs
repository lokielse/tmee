//! Saving a meeting as a file the user chooses.

use std::path::PathBuf;

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;
use tmee_core::export::{SrtText, file_name, markdown, srt};
use tmee_model::MeetingId;
use tmee_store::{Library, Result, Summary};

use super::meeting_view::{language_name, meta_line};

use crate::l10n::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Markdown,
    Subtitles(SrtText),
}

const FORMATS: [(&str, Format); 4] = [
    (t!("Markdown…"), Format::Markdown),
    (t!("Subtitles, original…"), Format::Subtitles(SrtText::Original)),
    (t!("Subtitles, translation…"), Format::Subtitles(SrtText::Translation)),
    (t!("Subtitles, both…"), Format::Subtitles(SrtText::Both)),
];

/// What there is to export.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Lines {
    pub any: bool,
    pub translated: bool,
}

/// Adds an entry per format; `on_pick` starts the export.
pub(super) fn menu(menu: PopupMenu, lines: Lines, on_pick: impl Fn(Format, &mut App) + Clone + 'static) -> PopupMenu {
    FORMATS.into_iter().fold(menu, |menu, (label, format)| {
        let on_pick = on_pick.clone();
        let menu = if format == Format::Subtitles(SrtText::Original) { menu.separator() } else { menu };
        let possible = match format {
            Format::Subtitles(SrtText::Translation | SrtText::Both) => lines.translated,
            _ => lines.any,
        };
        menu.item(PopupMenuItem::new(tr(label)).disabled(!possible).on_click(move |_, _, cx| on_pick(format, cx)))
    })
}

pub(super) fn lines(lib: &Library, id: &MeetingId) -> Lines {
    lib.segments(id).map_or(Lines::default(), |s| Lines { any: !s.is_empty(), translated: s.iter().any(|s| s.translation.is_some()) })
}

/// Asks where to save the meeting and writes it there. `summary`: the one that goes into Markdown.
/// `done` gets an error as a sentence for the user; it is not called when the user cancels.
pub(super) fn save(lib: &Library, id: &MeetingId, format: Format, summary: Option<Summary>, cx: &mut App, done: impl FnOnce(std::result::Result<(), String>, &mut App) + 'static) {
    let failed = |e: &dyn std::fmt::Display| trf!("Couldn't export this meeting: {e}", e = e);
    let (name, text) = match contents(lib, id, format, summary) {
        Ok(c) => c,
        Err(e) => return done(Err(failed(&e)), cx),
    };
    let dir = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Downloads");
    let answer = cx.prompt_for_new_path(&dir, Some(&name));
    cx.spawn(async move |cx| {
        let path = match answer.await {
            Ok(Ok(Some(path))) => path,
            Ok(Err(e)) => return cx.update(|cx| done(Err(failed(&e)), cx)),
            _ => return,
        };
        let written = cx.background_spawn(async move { std::fs::write(path, text) }).await;
        cx.update(|cx| done(written.map_err(|e| failed(&e)), cx));
    })
    .detach();
}

/// The suggested file name, and the text.
fn contents(lib: &Library, id: &MeetingId, format: Format, summary: Option<Summary>) -> Result<(String, String)> {
    let (m, segments) = (lib.meeting(id)?, lib.segments(id)?);
    Ok(match format {
        Format::Markdown => (file_name(&m.title, "md"), markdown(&m, &meta_line(&m, language_name), summary.as_ref(), &segments)),
        Format::Subtitles(text) => {
            // Players take the language from the name.
            let ext = match (text, &m.translate_to) {
                (SrtText::Translation, Some(to)) => format!("{to}.srt"),
                // Not the name of the original's, which it would replace.
                (SrtText::Both, _) => "bilingual.srt".into(),
                _ => "srt".into(),
            };
            (file_name(&m.title, &ext), srt(&segments, text))
        }
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui_kit::TestAppContext;
    use tmee_model::MeetingStatus;

    use super::super::meeting_view::test_support::{add_lines, library, meeting};
    use super::{Format, Library, MeetingId, SrtText, contents, save};

    type Outcome = Rc<RefCell<Option<std::result::Result<(), String>>>>;

    fn export(cx: &mut TestAppContext, lib: &Library, id: &MeetingId, format: Format) -> Outcome {
        let outcome = Outcome::default();
        let o = outcome.clone();
        cx.update(|cx| save(lib, id, format, None, cx, move |r, _| *o.borrow_mut() = Some(r)));
        cx.run_until_parked();
        outcome
    }

    #[gpui_kit::test]
    fn a_meeting_is_written_where_the_user_says(cx: &mut TestAppContext) {
        let (d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 2);
        let path = d.path().join("out.srt");
        let outcome = export(cx, &lib, &id, Format::Subtitles(SrtText::Translation));
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.run_until_parked();
        assert_eq!(*outcome.borrow(), Some(Ok(())));
        assert!(std::fs::read_to_string(&path).unwrap().contains("行 1"));

        let outcome = export(cx, &lib, &id, Format::Markdown);
        cx.simulate_new_path_selection(|_| Some(d.path().join("no such folder").join("x.md")));
        cx.run_until_parked();
        assert!(outcome.borrow().as_ref().unwrap().as_ref().unwrap_err().starts_with("Couldn't export this meeting: "));
    }

    #[gpui_kit::test]
    fn cancelling_the_save_panel_says_nothing(cx: &mut TestAppContext) {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        let outcome = export(cx, &lib, &id, Format::Markdown);
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        assert_eq!(*outcome.borrow(), None);
    }

    #[test]
    fn each_format_has_a_file_name_of_its_own() {
        let (_d, lib) = library();
        let id = meeting(&lib, MeetingStatus::Ready);
        add_lines(&lib, &id, 1);
        let name = |f| contents(&lib, &id, f, None).unwrap().0;
        assert_eq!(name(Format::Subtitles(SrtText::Translation)), "Sync.zh-Hans.srt");
        assert_eq!(name(Format::Subtitles(SrtText::Original)), "Sync.srt");
        assert_eq!(name(Format::Subtitles(SrtText::Both)), "Sync.bilingual.srt");
        assert_eq!(name(Format::Markdown), "Sync.md");
    }
}
