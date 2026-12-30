//! The global shortcuts as text: how one is saved (`Ctrl+Alt+Cmd+R`, what `global-hotkey` reads),
//! how it is shown ("⌃⌥⌘R"), and how a key press becomes one. Also what each is for, and what a
//! press of it asks for.

use global_hotkey::hotkey::HotKey;
use gpui_kit::Keystroke;

use crate::app_state::RecorderStatus;
use crate::l10n::tr;
use crate::menu_action::MenuAction;
use crate::settings::{DEFAULT_HOTKEY, DEFAULT_PAUSE_HOTKEY, Settings};

/// What a global shortcut is for. As `usize`, its place in what is kept for each of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Starts a recording, and stops the one that runs: paused or not.
    StartStop,
    /// Pauses the recording that runs, and goes on with a paused one. Never ends one.
    Pause,
}

impl Role {
    pub const ALL: [Role; 2] = [Role::StartStop, Role::Pause];

    pub fn other(self) -> Role {
        match self {
            Role::StartStop => Role::Pause,
            Role::Pause => Role::StartStop,
        }
    }

    /// The keys for it, as they are saved.
    pub fn saved(self, s: &Settings) -> &str {
        match self {
            Role::StartStop => &s.hotkey,
            Role::Pause => &s.pause_hotkey,
        }
    }

    pub fn save(self, s: &mut Settings, spec: String) {
        match self {
            Role::StartStop => s.hotkey = spec,
            Role::Pause => s.pause_hotkey = spec,
        }
    }

    /// The keys a new user has for it.
    pub fn default_keys(self) -> &'static str {
        match self {
            Role::StartStop => DEFAULT_HOTKEY,
            Role::Pause => DEFAULT_PAUSE_HOTKEY,
        }
    }

    /// What is said to who wants its keys for the other one.
    pub fn taken(self) -> &'static str {
        match self {
            Role::StartStop => TAKEN_BY_START_STOP,
            Role::Pause => TAKEN_BY_PAUSE,
        }
    }
}

pub const TAKEN_BY_START_STOP: &str = t!("Those keys start and stop a recording. Choose others.");
pub const TAKEN_BY_PAUSE: &str = t!("Those keys pause a recording. Choose others.");

/// Both are the same keys, however they are written. Two shortcuts cannot share their keys:
/// macOS gives a press to one of them only.
pub fn same(a: &str, b: &str) -> bool {
    matches!((a.parse::<HotKey>(), b.parse::<HotKey>()), (Ok(a), Ok(b)) if a.id() == b.id())
}

/// What a press of the shortcut for `role` asks for. The keys that pause do nothing when no
/// recording runs, and the others end one in whatever state it is: there is always one press
/// that stops.
pub fn pressed(role: Role, status: RecorderStatus) -> Option<MenuAction> {
    match (role, status) {
        (Role::StartStop, RecorderStatus::Idle) => Some(MenuAction::Start),
        (Role::StartStop, _) => Some(MenuAction::Stop),
        (Role::Pause, RecorderStatus::Recording { .. }) => Some(MenuAction::Pause),
        (Role::Pause, RecorderStatus::Paused { .. }) => Some(MenuAction::Resume),
        (Role::Pause, RecorderStatus::Idle) => None,
    }
}

/// The keys Tmee should hold now, by role. None while the settings window waits for new ones:
/// a press of the saved ones must reach the window then.
pub fn wanted(s: &Settings, capturing: bool) -> [Option<String>; 2] {
    Role::ALL.map(|role| (!capturing).then(|| role.saved(s).to_owned()))
}

/// "⌃⌥⌘R" for `Ctrl+Alt+Cmd+R`.
pub fn symbols(spec: &str) -> String {
    spec.split('+')
        .map(|part| match part.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "⌃".to_owned(),
            "alt" | "option" => "⌥".to_owned(),
            "cmd" | "command" | "super" | "meta" => "⌘".to_owned(),
            "shift" => "⇧".to_owned(),
            "space" => tr("Space").to_owned(),
            "enter" => "↩".to_owned(),
            "tab" => "⇥".to_owned(),
            "backspace" => "⌫".to_owned(),
            "delete" => "⌦".to_owned(),
            "up" => "↑".to_owned(),
            "down" => "↓".to_owned(),
            "left" => "←".to_owned(),
            "right" => "→".to_owned(),
            "pageup" => "Page Up".to_owned(),
            "pagedown" => "Page Down".to_owned(),
            "home" => "Home".to_owned(),
            "end" => "End".to_owned(),
            _ => part.trim().to_uppercase(),
        })
        .collect()
}

pub const NEEDS_MODIFIER: &str = t!("Hold Control, Option or Command with it.");
pub const UNUSABLE_KEY: &str = t!("That key can't be part of a shortcut.");

/// The shortcut this key press asks for, as it is saved; else what is wrong with it. A key alone
/// (or with Shift) would be taken from every app while typing, so only function keys may stand
/// alone.
pub fn from_keystroke(k: &Keystroke) -> Result<String, &'static str> {
    let key = k.key.to_ascii_lowercase();
    let function_key = key.strip_prefix('f').is_some_and(|n| n.parse::<u8>().is_ok_and(|n| (1..=20).contains(&n)));
    let name = match key.as_str() {
        "space" => "Space",
        "enter" => "Enter",
        "tab" => "Tab",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        _ if function_key => &key.to_ascii_uppercase(),
        _ if key.len() == 1 && key != "+" => &key.to_ascii_uppercase(),
        _ => return Err(UNUSABLE_KEY),
    };
    let m = k.modifiers;
    if !(m.control || m.alt || m.platform || function_key) {
        return Err(NEEDS_MODIFIER);
    }
    let held = [(m.control, "Ctrl"), (m.alt, "Alt"), (m.shift, "Shift"), (m.platform, "Cmd")];
    let spec: Vec<&str> = held.iter().filter(|(on, _)| *on).map(|(_, name)| *name).chain([name]).collect();
    let spec = spec.join("+");
    spec.parse::<HotKey>().map(|_| spec).map_err(|_| UNUSABLE_KEY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(keys: &'static str) -> Result<String, &'static str> {
        from_keystroke(&Keystroke::parse(keys).unwrap())
    }

    #[test]
    fn each_shortcut_has_its_own_keys_in_the_settings() {
        let mut s = Settings::default();
        assert_eq!(Role::ALL.map(|r| r.saved(&s)), [DEFAULT_HOTKEY, DEFAULT_PAUSE_HOTKEY]);
        assert_eq!(Role::ALL.map(Role::default_keys), [DEFAULT_HOTKEY, DEFAULT_PAUSE_HOTKEY]);
        assert!(!same(DEFAULT_HOTKEY, DEFAULT_PAUSE_HOTKEY), "a new user has two that work");
        Role::Pause.save(&mut s, "Alt+F6".into());
        assert_eq!((s.hotkey.as_str(), s.pause_hotkey.as_str()), (DEFAULT_HOTKEY, "Alt+F6"));
        Role::StartStop.save(&mut s, "Alt+F7".into());
        assert_eq!((s.hotkey.as_str(), s.pause_hotkey.as_str()), ("Alt+F7", "Alt+F6"));
        assert_eq!(Role::ALL.map(Role::other), [Role::Pause, Role::StartStop]);
        assert_eq!(Role::ALL.map(Role::taken), [TAKEN_BY_START_STOP, TAKEN_BY_PAUSE]);
        // Their place in what is kept for each.
        assert_eq!(Role::ALL.map(|r| r as usize), [0, 1]);
    }

    #[test]
    fn the_same_keys_are_known_however_they_are_written() {
        assert!(same("Ctrl+Alt+Cmd+R", "Ctrl+Alt+Cmd+R"));
        assert!(same("Ctrl+Alt+Cmd+R", "cmd+alt+control+r"));
        assert!(!same("Ctrl+Alt+Cmd+R", "Ctrl+Alt+Cmd+P"));
        assert!(!same("Ctrl+Alt+Cmd+R", "Ctrl+Alt+Shift+Cmd+R"));
        // What is no shortcut is not the same as anything: also not as itself.
        assert!(!same("Ctrl+Nothing", "Ctrl+Nothing"));
        assert!(!same("", ""));
    }

    #[test]
    fn a_press_starts_stops_pauses_or_goes_on() {
        let t = std::time::Duration::from_secs(3);
        let (idle, recording, paused) = (RecorderStatus::Idle, RecorderStatus::Recording { elapsed: t }, RecorderStatus::Paused { elapsed: t });
        assert_eq!(pressed(Role::StartStop, idle), Some(MenuAction::Start));
        assert_eq!(pressed(Role::StartStop, recording), Some(MenuAction::Stop));
        // There is one press that stops, also when the recording is paused.
        assert_eq!(pressed(Role::StartStop, paused), Some(MenuAction::Stop));
        assert_eq!(pressed(Role::Pause, recording), Some(MenuAction::Pause));
        assert_eq!(pressed(Role::Pause, paused), Some(MenuAction::Resume));
        // The keys that pause never start a recording.
        assert_eq!(pressed(Role::Pause, idle), None);
    }

    #[test]
    fn no_keys_are_held_while_the_settings_wait_for_new_ones() {
        let s = Settings { hotkey: "Alt+F6".into(), pause_hotkey: "Alt+F7".into(), ..Default::default() };
        assert_eq!(wanted(&s, false), [Some("Alt+F6".to_owned()), Some("Alt+F7".to_owned())]);
        assert_eq!(wanted(&s, true), [None, None]);
    }

    #[test]
    fn a_shortcut_is_shown_with_the_symbols_of_its_keys() {
        assert_eq!(symbols("Ctrl+Alt+Cmd+R"), "⌃⌥⌘R");
        assert_eq!(symbols("Ctrl+Shift+Space"), "⌃⇧Space");
        assert_eq!(symbols("Cmd+Up"), "⌘↑");
        assert_eq!(symbols("F5"), "F5");
    }

    #[test]
    fn a_key_press_with_modifiers_is_a_shortcut() {
        assert_eq!(press("ctrl-alt-cmd-r").as_deref(), Ok(crate::settings::DEFAULT_HOTKEY));
        assert_eq!(press("cmd-shift-9").as_deref(), Ok("Shift+Cmd+9"));
        assert_eq!(press("alt-space").as_deref(), Ok("Alt+Space"));
        assert_eq!(press("ctrl-.").as_deref(), Ok("Ctrl+."));
        assert_eq!(press("f6").as_deref(), Ok("F6"));
        assert_eq!(press("ctrl-pagedown").as_deref(), Ok("Ctrl+PageDown"));
    }

    #[test]
    fn a_key_that_typing_needs_is_not_a_shortcut() {
        assert_eq!(press("r"), Err(NEEDS_MODIFIER));
        assert_eq!(press("shift-r"), Err(NEEDS_MODIFIER));
        assert_eq!(press("space"), Err(NEEDS_MODIFIER));
        assert_eq!(press("cmd-+"), Err(UNUSABLE_KEY));
        assert_eq!(press("cmd-é"), Err(UNUSABLE_KEY));
        assert_eq!(press("ctrl-f35"), Err(UNUSABLE_KEY));
    }
}
