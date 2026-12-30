//! The window shown at launch when there is a settings file that cannot be read: it was damaged,
//! a newer Tmee wrote it, or reading it is not allowed.
//!
//! Going on with the settings of a new user, as if there were no file, would lose the choices in
//! it with the next change of a setting, and could look for the recordings in the wrong folder.
//! So the user is asked first, and the file is kept under another name in any case.

use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Sizable as _;
use gpui_kit::*;

use crate::l10n::tr;
use crate::launch_window;
use crate::library_location::home_relative;
use crate::library_window::sync_theme;
use crate::settings::{Settings, Unreadable, set_aside};

/// What the launch goes on with once the file can be read.
pub type Then = Box<dyn FnOnce(&mut App)>;

pub struct UnreadableView {
    settings_path: PathBuf,
    /// The folder a new user has for the recordings.
    default: PathBuf,
    why: Unreadable,
    /// Why what was asked for last did not work.
    note: Option<String>,
    /// Taken by the first answer that works.
    then: Option<Then>,
    _appearance: Subscription,
}

impl UnreadableView {
    pub fn new(settings_path: PathBuf, default: PathBuf, why: Unreadable, then: Then, window: &mut Window, cx: &mut Context<Self>) -> Self {
        sync_theme(window, cx);
        launch_window::quit_when_closed(window, cx);
        UnreadableView { settings_path, default, why, note: None, then: Some(then), _appearance: window.observe_window_appearance(sync_theme) }
    }

    /// Why what was asked for last did not work.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// Reads the file again: the user may have repaired it by now.
    pub fn try_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match Settings::read(&self.settings_path) {
            Ok(_) => self.go_on(window, cx),
            Err(why) => {
                self.why = why;
                self.note = Some(tr("It still can't be read.").into());
                cx.notify();
            }
        }
    }

    /// Keeps the file under another name and goes on with what could be read of it.
    pub fn start_anew(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // It may have been repaired since: then nothing is to be given up.
        if Settings::read(&self.settings_path).is_ok() {
            return self.go_on(window, cx);
        }
        match set_aside(&self.settings_path, &self.why) {
            Ok(_) => self.go_on(window, cx),
            Err(e) => {
                self.note = Some(trf!("Tmee couldn't save that, so nothing changed: {reason}", reason = e));
                cx.notify();
            }
        }
    }

    fn go_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(then) = self.then.take() else { return };
        window.remove_window();
        cx.defer(then);
    }
}

/// What the window says about the file at `path`; `default` is the folder a new user has.
pub fn explained(path: &Path, default: &Path, why: &Unreadable) -> [String; 2] {
    let what = trf!(
        "Tmee keeps your choices in {file}, and can't read that file: {reason}. If you can repair it, do that and choose Try Again.",
        file = home_relative(path),
        reason = why.reason
    );
    let otherwise = if why.folder_known {
        tr("You can also go on. Tmee keeps the file under another name beside it, keeps every choice it could still read, and starts the others anew. Your meetings stay as they are.").into()
    } else {
        trf!(
            "You can also go on with new settings. Tmee keeps the file under another name beside it, and your meetings stay. Recordings are then looked for in {folder}: if yours are in another folder, choose it in Settings → General → Recordings.",
            folder = home_relative(default)
        )
    };
    [what, otherwise]
}

impl Render for UnreadableView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let [what, otherwise] = explained(&self.settings_path, &self.default, &self.why);
        let file = self.settings_path.clone();
        let at = launch_window::button;
        let left = vec![
            at("unreadable-quit", Button::new("quit").outline().small().label(tr("Quit Tmee")).on_click(|_, _, cx| cx.quit())),
            at("unreadable-show", Button::new("show").outline().small().label(tr("Show in Finder")).on_click(move |_, _, cx| cx.reveal_path(&file))),
        ];
        let right = vec![
            at("unreadable-anew", Button::new("anew").outline().small().label(tr("Go On")).on_click(cx.listener(|v, _, window, cx| v.start_anew(window, cx)))),
            at("unreadable-again", Button::new("again").primary().small().label(tr("Try Again")).on_click(cx.listener(|v, _, window, cx| v.try_again(window, cx)))),
        ];
        let note = self.note.clone().map(|note| ("unreadable-note", note));
        launch_window::page(tr("Tmee can't read its settings"), what, otherwise, note, left, right, cx)
    }
}

/// Opens the window. `then` is called once, when there are settings that can be read.
pub fn open(settings_path: PathBuf, default: PathBuf, why: Unreadable, then: Then, cx: &mut App) {
    launch_window::open(cx, move |window, cx| cx.new(|cx| UnreadableView::new(settings_path, default, why, then, window, cx)));
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::path::Path;
    use std::rc::Rc;

    use gpui_kit::component::Root;
    use gpui_kit::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};

    use super::{UnreadableView, explained};
    use crate::library_location::test_support::tree;
    use crate::settings::Settings;

    struct T {
        dir: tempfile::TempDir,
        view: Entity<UnreadableView>,
        went: Rc<Cell<usize>>,
    }

    impl T {
        fn settings(&self) -> std::path::PathBuf {
            self.dir.path().join("settings.json")
        }
        fn kept(&self) -> std::path::PathBuf {
            self.dir.path().join("settings-unreadable.json")
        }
    }

    fn window<'a>(file: &[u8], cx: &'a mut TestAppContext) -> (T, &'a mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, file).unwrap();
        let why = Settings::read(&settings).unwrap_err();
        let default = dir.path().join("Library");
        let went = Rc::new(Cell::new(0));
        let (told, mut view) = (went.clone(), None);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let v = cx.new(|cx| UnreadableView::new(settings, default, why, Box::new(move |_| told.set(told.get() + 1)), window, cx));
            view = Some(v.clone());
            Root::new(v, window, cx)
        });
        cx.run_until_parked();
        (T { dir, view: view.unwrap(), went }, cx)
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let b = cx.debug_bounds(selector).unwrap_or_else(|| panic!("no {selector}"));
        cx.simulate_click(b.center(), Modifiers::default());
        cx.run_until_parked();
    }

    /// Asked of the app: the window may be gone.
    fn windows(cx: &mut VisualTestContext) -> usize {
        std::ops::DerefMut::deref_mut(cx).update(|cx| cx.windows().len())
    }

    #[test]
    fn the_window_says_what_is_kept_and_when_the_folder_has_to_be_chosen_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, b"{not json").unwrap();
        let [what, otherwise] = explained(&path, Path::new("/x/Library"), &Settings::read(&path).unwrap_err());
        assert!(what.contains("settings.json") && what.contains("Try Again"), "{what}");
        assert!(otherwise.contains("/x/Library") && otherwise.contains("choose it in Settings"), "{otherwise}");
        fs::write(&path, br#"{"media_root":"/Volumes/Disk/Tmee","start_view":"hologram"}"#).unwrap();
        let [_, otherwise] = explained(&path, Path::new("/x/Library"), &Settings::read(&path).unwrap_err());
        assert!(otherwise.contains("every choice it could still read") && !otherwise.contains("/x/Library"), "{otherwise}");
    }

    #[gpui_kit::test]
    fn nothing_changes_until_the_file_is_repaired_or_the_user_goes_on(cx: &mut TestAppContext) {
        let (t, cx) = window(b"{not json", cx);
        let before = tree(t.dir.path());
        click("unreadable-again", cx);
        assert!(cx.debug_bounds("unreadable-note").is_some());
        assert_eq!((t.went.get(), windows(cx)), (0, 1));
        assert_eq!(tree(t.dir.path()), before);

        // Repaired: also by the time the user goes on, and then nothing is put aside.
        let repaired = Settings { reminder_enabled: false, ..Settings::default() };
        repaired.save(&t.settings()).unwrap();
        click("unreadable-anew", cx);
        assert_eq!((t.went.get(), windows(cx)), (1, 0));
        assert_eq!(Settings::read(&t.settings()).unwrap(), repaired);
        assert!(!t.kept().exists());
    }

    #[gpui_kit::test]
    fn going_on_keeps_the_file_and_what_could_be_read_of_it(cx: &mut TestAppContext) {
        let file = br#"{"media_root":"/Volumes/Disk/Tmee","start_view":"hologram"}"#;
        let (t, cx) = window(file, cx);
        click("unreadable-anew", cx);
        assert_eq!((t.went.get(), windows(cx)), (1, 0));
        assert_eq!(fs::read(t.kept()).unwrap(), file);
        assert_eq!(Settings::read(&t.settings()).unwrap(), Settings { media_root: Some("/Volumes/Disk/Tmee".into()), ..Settings::default() });
    }

    #[gpui_kit::test]
    fn an_answer_that_cannot_be_carried_out_changes_nothing(cx: &mut TestAppContext) {
        let (t, cx) = window(b"{not json", cx);
        // The new settings cannot be written: a folder is where their temporary file goes.
        fs::create_dir(t.settings().with_extension("json.tmp")).unwrap();
        click("unreadable-anew", cx);
        let note = t.view.read_with(cx, |v, _| v.note().map(str::to_owned)).expect("it says why");
        assert!(note.starts_with("Tmee couldn't save that, so nothing changed:"), "{note}");
        assert_eq!((t.went.get(), windows(cx)), (0, 1));
        assert_eq!(fs::read(t.settings()).unwrap(), b"{not json");
        assert!(!t.kept().exists());
    }
}
