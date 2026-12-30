//! The folder the recordings are in, on the General tab: where it is, and moving the recordings
//! to another one (`library_location`). What is asked and told here is all a user sees of a
//! move, so each state says what happens to the recordings.

use std::path::Path;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::*;
use tmee_store::relocate::Plan;

use super::{SettingsView, column, hint};
use crate::l10n::tr;
use crate::library_location::{self, Left, Stage, home_relative, size};

/// What a move would do, as the user is asked for the word. `true`: there is something to copy.
pub(super) fn question(plan: &Plan) -> (String, bool) {
    let to = home_relative(&plan.to);
    if plan.copy.is_empty() && plan.there.is_empty() {
        return (trf!("There are no recordings to copy. New ones go to {folder}.", folder = to), false);
    }
    if plan.copy.is_empty() {
        let asked = trf!("{folder} has these recordings already. Tmee compares them with the ones here, and only then uses that folder. The ones here stay where they are until you remove them.", folder = to);
        return (asked, false);
    }
    let mut asked = if plan.meetings == 1 {
        trf!("Copy 1 recording ({size}) to {folder}?", size = size(plan.bytes()), folder = to)
    } else {
        trf!("Copy {n} recordings ({size}) to {folder}?", n = plan.meetings, size = size(plan.bytes()), folder = to)
    };
    for more in [
        Some(tr("Tmee copies them, compares each copy with its original, and only then uses the new folder. The originals stay where they are until you remove them.").to_owned()),
        Some(tr("The main window closes and no recording starts while that runs.").to_owned()),
        (!plan.there.is_empty()).then(|| trf!("{n} files are there already; they are compared and not copied again.", n = plan.there.len())),
        (plan.left_out > 0).then(|| trf!("{n} items that are neither files nor folders are not copied.", n = plan.left_out)),
    ]
    .into_iter()
    .flatten()
    {
        asked.push(' ');
        asked.push_str(&more);
    }
    (asked, true)
}

/// How far a move is.
pub(super) fn progress_line(comparing: bool, done: u64, total: u64) -> String {
    let (done, total) = (size(done.min(total)), size(total));
    if comparing {
        trf!("Comparing the copies with the originals: {done} of {total}", done = done, total = total)
    } else {
        trf!("Copying: {done} of {total}", done = done, total = total)
    }
}

/// What to tell about the folder the recordings were moved from: a second copy is in it.
pub(super) fn left_line(folder: &Path, what: Left) -> Option<String> {
    let folder = home_relative(folder);
    match what {
        Left::There => Some(trf!("The recordings are also still in {folder}: Tmee copied them and removes nothing. Remove that folder yourself when you no longer need it.", folder = folder)),
        // Nothing to remove, or nothing in reach to remove.
        Left::Away | Left::Nothing => None,
    }
}

/// What to tell about the folder Tmee went on without: the earlier recordings are in it and
/// nowhere else, so nothing here says to remove it.
pub(super) fn away_line(folder: &Path, what: Left) -> Option<String> {
    let folder = home_relative(folder);
    match what {
        Left::Away => Some(trf!("Earlier recordings are in {folder}, which Tmee can't find now. Connect its disk and choose that folder again to have them back.", folder = folder)),
        Left::There => Some(trf!("Earlier recordings are in {folder}. Choose that folder again to have them back: Tmee copies the newer recordings to it and removes nothing.", folder = folder)),
        Left::Nothing => None,
    }
}

impl SettingsView {
    /// Asks for a folder and finds out what a move there would do.
    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Choose").into()) });
        let mover = self.mover.clone();
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Some(folders))) = picked.await
                && let Some(folder) = folders.first()
            {
                mover.update(cx, |m, cx| m.choose(folder, cx));
            }
        })
        .detach();
    }

    /// Scrolls the list so far that what this is laid over is in sight, once for each stage of a
    /// move. Its end has the buttons, so of what is higher than the window that is shown.
    fn revealed(&self) -> impl IntoElement + use<> {
        let (reveal, scroll) = (self.reveal.clone(), self.scroll.clone());
        canvas(
            move |stage, window, cx| {
                if !reveal.take() {
                    return;
                }
                let list = scroll.bounds();
                let margin = px(12.0);
                let down = (stage.bottom() + margin - list.bottom()).max(px(0.0));
                let up = (list.top() + margin - stage.top()).max(px(0.0));
                let by = if down > px(0.0) { -down } else { up };
                if by != px(0.0) {
                    let at = scroll.offset();
                    scroll.set_offset(point(at.x, at.y + by));
                    window.defer(cx, |window, _| window.refresh());
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }

    /// Where a move is, with the buttons that take it on.
    fn move_stage(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (plain, muted, warning) = (cx.theme().foreground, cx.theme().muted_foreground, cx.theme().warning);
        let mover = self.mover.clone();
        type Act = fn(&mut library_location::Mover, &mut Context<library_location::Mover>);
        let button = |id: &'static str, label: &'static str, primary: bool, act: Act| {
            let mover = mover.clone();
            let button = Button::new(id).small().label(tr(label)).on_click(move |_, _, cx| mover.update(cx, act));
            let button = if primary { button.primary() } else { button.outline() };
            div().flex_none().debug_selector(move || id.into()).child(button)
        };
        // What waits for the user is as plain as the settings; what only goes on is as quiet as
        // the hints.
        let mut note = None;
        let (text, color, buttons) = match self.mover.read(cx).stage() {
            Stage::Idle => return None,
            Stage::Looking(to) => (trf!("Looking at {folder}…", folder = home_relative(to)), muted, vec![button("move-cancel", t!("Cancel"), false, |m, cx| m.stop(cx))]),
            Stage::Ready(plan) => {
                let (asked, copies) = question(plan);
                let go = button("move-confirm", if copies { t!("Copy") } else { t!("Use This Folder") }, true, |m, cx| m.confirm(cx));
                (asked, plain, vec![go, button("move-cancel", t!("Cancel"), false, |m, cx| m.stop(cx))])
            }
            Stage::Moving { progress, .. } => {
                let (comparing, done, total) = progress.now();
                note = Some(tr("The main window stays closed and no recording starts until this is done."));
                (progress_line(comparing, done, total), plain, vec![button("move-cancel", t!("Stop"), false, |m, cx| m.stop(cx))])
            }
            Stage::Moved { to, .. } => {
                let told = trf!("The recordings are in {folder} now. Each copy was compared with its original.", folder = home_relative(to));
                (told, plain, vec![button("move-ok", t!("OK"), false, |m, cx| m.dismiss(cx))])
            }
            Stage::Stopped(why) => (why.clone(), warning, vec![button("move-ok", t!("OK"), false, |m, cx| m.dismiss(cx))]),
        };
        let said = div().text_xs().text_color(color).child(text);
        let note = note.map(|note| div().text_xs().text_color(muted).child(note));
        Some(column().relative().debug_selector(|| "move-stage".into()).child(self.revealed()).pt_1().child(said).children(note).child(div().flex().gap_2().pt_1().children(buttons)))
    }

    /// The folder the recordings are in, what changes it, and what is left where they were.
    pub(super) fn recordings(&self, cx: &mut Context<Self>) -> Div {
        let state = self.state.read(cx);
        let folder = state.library().media_root();
        let settings = state.settings();
        let chosen = settings.media_root.is_some();
        // Never about the folder that is in use: what is said of a second copy is to remove it.
        let elsewhere = |at: &Option<std::path::PathBuf>| at.clone().filter(|at| tmee_store::relocate::real(at) != tmee_store::relocate::real(&folder));
        let (left_at, away_at) = (elsewhere(&settings.media_left_at), elsewhere(&settings.media_away_at));
        let idle = matches!(self.mover.read(cx).stage(), Stage::Idle);
        let shown = home_relative(&folder);

        let show = Button::new("show-recordings").outline().small().label(tr("Show in Finder")).on_click(move |_, _, cx| cx.reveal_path(&folder));
        let change = Button::new("change-recordings").outline().small().label(tr("Change…")).on_click(cx.listener(|v, _, _, cx| v.pick_folder(cx)));
        let mover = self.mover.clone();
        let default = Button::new("default-recordings").outline().small().label(tr("Use the Default Folder")).on_click(move |_, _, cx| mover.update(cx, |m, cx| m.choose_default(cx)));
        // One move at a time, and none is asked for while one is told about.
        let buttons = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(div().flex_none().child(show))
            .children(idle.then(|| div().flex_none().debug_selector(|| "change-recordings".into()).child(change)))
            .children((idle && chosen).then(|| div().flex_none().debug_selector(|| "default-recordings".into()).child(default)));

        let muted = cx.theme().muted_foreground;
        let note = |selector: &'static str, button: &'static str, folder: std::path::PathBuf, line: Option<String>| {
            let line = line?;
            let there = folder.is_dir();
            let show = Button::new(button).outline().small().label(tr("Show in Finder")).on_click(move |_, _, cx| cx.reveal_path(&folder));
            let said = div().text_xs().text_color(muted).child(line);
            Some(column().debug_selector(move || selector.into()).pt_1().child(said).children(there.then(|| div().flex().child(show))))
        };
        let away = away_at.and_then(|folder| {
            let line = away_line(&folder, library_location::left(&folder));
            note("recordings-away", "show-away", folder, line)
        });
        let left = left_at.and_then(|folder| {
            let line = left_line(&folder, library_location::left(&folder));
            note("recordings-left", "show-left", folder, line)
        });

        let unknown = settings.media_unknown.then(|| {
            let line = tr("Tmee lost its earlier settings, and some meetings have no recording in this folder. If the recordings are in another folder, choose that one: Tmee copies the newer recordings to it and removes nothing.");
            div().debug_selector(|| "recordings-unknown".into()).pt_1().text_xs().text_color(cx.theme().warning).child(line)
        });

        column()
            .child(div().min_w_0().text_sm().child(shown))
            .child(buttons)
            .child(hint(tr("The audio and video of your meetings are in this folder. Transcripts and summaries are kept on this Mac in any case."), cx))
            .children(self.move_stage(cx))
            .children(unknown)
            .children(away)
            .children(left)
    }
}
