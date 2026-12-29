//! The global start/stop shortcut as text: how it is saved (`Ctrl+Alt+Cmd+R`, what `global-hotkey`
//! reads), how it is shown ("⌃⌥⌘R"), and how a key press becomes one.

use global_hotkey::hotkey::HotKey;
use gpui_kit::Keystroke;

use crate::l10n::tr;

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
