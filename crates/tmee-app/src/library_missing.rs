//! The window shown at launch when the folder that was chosen for the recordings is not there
//! (design §6.8): its disk is not connected, or the folder was moved or removed.
//!
//! Tmee does not make an empty folder in its place and go on as if nothing had been recorded: new
//! recordings would then go to another disk than the earlier ones without a word. The user looks
//! again once the disk is connected, goes on with the folder a new user has, or quits.

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::*;

use crate::l10n::tr;
use crate::library_location::{self, Located, home_relative};
use crate::library_window::sync_theme;

/// What the launch goes on with: the folder for the recordings.
pub type Then = Box<dyn FnOnce(PathBuf, &mut App)>;

pub struct MissingView {
    /// The folder the settings name.
    missing: PathBuf,
    /// The folder a new user has.
    default: PathBuf,
    settings_path: PathBuf,
    /// Why what was asked for last did not work.
    note: Option<String>,
    /// Taken by the first answer that works.
    then: Option<Then>,
    _appearance: Subscription,
}

impl MissingView {
    pub fn new(missing: PathBuf, default: PathBuf, settings_path: PathBuf, then: Then, window: &mut Window, cx: &mut Context<Self>) -> Self {
        sync_theme(window, cx);
        // Nothing else of Tmee shows yet: a window that is closed without an answer would leave
        // an app nobody can see.
        window.on_window_should_close(cx, |_, cx| {
            cx.quit();
            true
        });
        MissingView { missing, default, settings_path, note: None, then: Some(then), _appearance: window.observe_window_appearance(sync_theme) }
    }

    /// Why what was asked for last did not work.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// Looks again: the disk may be connected by now.
    pub fn try_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match library_location::locate(Some(&self.missing), &self.default) {
            Located::Here(root) => self.go_on(root, window, cx),
            Located::Missing(_) => {
                self.note = Some(tr("It is still not there.").into());
                cx.notify();
            }
        }
    }

    /// Goes on with the folder a new user has. The folder that is missing is remembered.
    pub fn use_default(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match library_location::go_on_without(&self.settings_path, &self.missing) {
            Ok(()) => self.go_on(self.default.clone(), window, cx),
            Err(e) => {
                self.note = Some(trf!("Tmee couldn't save that, so nothing changed: {reason}", reason = e));
                cx.notify();
            }
        }
    }

    fn go_on(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(then) = self.then.take() else { return };
        window.remove_window();
        cx.defer(move |cx| then(root, cx));
    }
}

/// What the window says, for a folder that is missing and the one a new user has.
pub fn explained(missing: &std::path::Path, default: &std::path::Path) -> [String; 2] {
    [
        trf!("Your recordings are in {folder}, and Tmee can't find that folder now. If it is on an external disk, connect the disk and choose Try Again.", folder = home_relative(missing)),
        trf!("You can also go on without them. New recordings then go to {folder}. The earlier meetings keep their transcripts and summaries, but can't be played until you choose their folder again in Settings. Nothing is removed.", folder = home_relative(default)),
    ]
}

impl Render for MissingView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let [what, otherwise] = explained(&self.missing, &self.default);
        let at = |id: &'static str, button: Button| div().flex_none().debug_selector(move || id.into()).child(button);
        let buttons = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .child(at("missing-quit", Button::new("quit").outline().small().label(tr("Quit Tmee")).on_click(|_, _, cx| cx.quit())))
            .child(div().flex_1())
            .child(at(
                "missing-default",
                Button::new("default").outline().small().label(tr("Use the Default Folder")).on_click(cx.listener(|v, _, window, cx| v.use_default(window, cx))),
            ))
            .child(at(
                "missing-again",
                Button::new("again").primary().small().label(tr("Try Again")).on_click(cx.listener(|v, _, window, cx| v.try_again(window, cx))),
            ));
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .bg(t.background)
            .text_color(t.foreground)
            .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(tr("Tmee can't find your recordings")))
            .child(div().text_sm().child(what))
            .child(div().text_sm().text_color(t.muted_foreground).child(otherwise))
            .child(div().flex_1().min_h_0().children(self.note.clone().map(|note| div().debug_selector(|| "missing-note".into()).text_sm().text_color(t.warning).child(note))))
            .child(buttons)
    }
}

/// Opens the window. `then` is called once, with the folder for the recordings, when the user
/// found the folder again or went on without it.
pub fn open(missing: PathBuf, default: PathBuf, settings_path: PathBuf, then: Then, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(520.0), px(300.0)), cx))),
        titlebar: Some(TitlebarOptions { title: Some("Tmee".into()), ..Default::default() }),
        is_resizable: false,
        is_minimizable: false,
        focus: true,
        ..Default::default()
    };
    cx.activate(true);
    let task = gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| MissingView::new(missing, default, settings_path, then, window, cx)));
    cx.spawn(async move |cx| {
        if let Err(e) = task.await {
            // Nothing can be asked: better no Tmee than one that guesses where the recordings go.
            eprintln!("tmee: cannot open the window about the missing recordings: {e}");
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use gpui_kit::component::Root;
    use gpui_kit::{AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext};

    use super::{MissingView, explained};
    use crate::library_location::test_support::tree;
    use crate::settings::Settings;

    struct T {
        dir: tempfile::TempDir,
        view: Entity<MissingView>,
        /// The folders the launch went on with.
        went: Rc<RefCell<Vec<PathBuf>>>,
    }

    impl T {
        fn missing(&self) -> PathBuf {
            self.dir.path().join("disk/Tmee")
        }
        fn default(&self) -> PathBuf {
            self.dir.path().join("Library")
        }
        fn settings(&self) -> PathBuf {
            self.dir.path().join("settings.json")
        }
        fn note(&self, cx: &mut VisualTestContext) -> Option<String> {
            self.view.read_with(cx, |v, _| v.note().map(str::to_owned))
        }
        fn went(&self) -> Vec<PathBuf> {
            self.went.borrow().clone()
        }
    }

    /// The window at a launch whose settings name a folder on a disk that is not connected.
    fn window(cx: &mut TestAppContext) -> (T, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let dir = tempfile::tempdir().unwrap();
        let (missing, default, settings) = (dir.path().join("disk/Tmee"), dir.path().join("Library"), dir.path().join("settings.json"));
        Settings { media_root: Some(missing.clone()), reminder_enabled: false, ..Settings::default() }.save(&settings).unwrap();
        let went = Rc::new(RefCell::new(Vec::new()));
        let (told, mut view) = (went.clone(), None);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let v = cx.new(|cx| MissingView::new(missing, default, settings, Box::new(move |root, _| told.borrow_mut().push(root)), window, cx));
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
    fn the_window_says_where_the_recordings_are_and_what_going_on_without_them_means() {
        let [what, otherwise] = explained(Path::new("/Volumes/Disk/Tmee"), Path::new("/Users/x/Library/Application Support/Tmee/Library"));
        assert!(what.contains("/Volumes/Disk/Tmee") && what.contains("connect the disk") && what.contains("Try Again"), "{what}");
        assert!(otherwise.contains("/Users/x/Library/Application Support/Tmee/Library") && otherwise.contains("Nothing is removed"), "{otherwise}");
        assert!(otherwise.contains("can't be played until you choose their folder again"), "{otherwise}");
    }

    #[gpui_kit::test]
    fn looking_again_goes_on_only_when_the_folder_is_back(cx: &mut TestAppContext) {
        let (t, cx) = window(cx);
        let before = tree(t.dir.path());
        assert!(cx.debug_bounds("missing-note").is_none());
        click("missing-again", cx);
        assert_eq!(t.note(cx).as_deref(), Some("It is still not there."));
        assert!(cx.debug_bounds("missing-note").is_some());
        // The disk is connected, with another folder of that name on it.
        fs::create_dir_all(t.missing()).unwrap();
        click("missing-again", cx);
        assert!(t.went().is_empty() && windows(cx) == 1, "nothing of Tmee starts");
        fs::remove_dir_all(t.dir.path().join("disk")).unwrap();
        assert_eq!(tree(t.dir.path()), before, "and looking made nothing");

        fs::create_dir_all(t.missing().join("meetings")).unwrap();
        click("missing-again", cx);
        assert_eq!(t.went(), [t.missing()]);
        assert_eq!(windows(cx), 0, "the window is done with");
        assert_eq!(Settings::load(&t.settings()).media_root, Some(t.missing()), "the settings are as they were");
        assert!(!t.default().exists());
    }

    #[gpui_kit::test]
    fn going_on_without_the_folder_remembers_it_and_uses_the_one_a_new_user_has(cx: &mut TestAppContext) {
        let (t, cx) = window(cx);
        click("missing-default", cx);
        assert_eq!(t.went(), [t.default()]);
        assert_eq!(windows(cx), 0);
        let saved = Settings::load(&t.settings());
        assert_eq!((saved.media_root, saved.media_away_at, saved.media_left_at), (None, Some(t.missing()), None));
        assert!(!saved.reminder_enabled, "the other choices stay");
        assert!(!t.missing().exists() && !t.default().exists(), "who opens the library makes its folder");
    }

    #[gpui_kit::test]
    fn an_answer_that_cannot_be_written_down_changes_nothing(cx: &mut TestAppContext) {
        let (t, cx) = window(cx);
        // The settings cannot be written: a folder is where their temporary file goes.
        fs::create_dir(t.settings().with_extension("json.tmp")).unwrap();
        click("missing-default", cx);
        let note = t.note(cx).expect("it says why");
        assert!(note.starts_with("Tmee couldn't save that, so nothing changed:"), "{note}");
        assert!(t.went().is_empty() && windows(cx) == 1);
        assert_eq!(Settings::load(&t.settings()).media_root, Some(t.missing()));

        // Once it can be written, the same button goes on, and once only.
        fs::remove_dir(t.settings().with_extension("json.tmp")).unwrap();
        let view = t.view.clone();
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.use_default(window, cx);
                v.use_default(window, cx);
                v.try_again(window, cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(t.went(), [t.default()]);
    }
}
