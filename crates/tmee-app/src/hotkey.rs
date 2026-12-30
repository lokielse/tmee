//! Global shortcuts (`global-hotkey`, Carbon hot keys: no Accessibility permission): one that
//! starts and stops a recording, one that pauses it.

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tmee_app::shortcut::Role;

pub struct Hotkey {
    /// `None`: macOS gave no way to register shortcuts at all.
    manager: Option<GlobalHotKeyManager>,
    /// By role.
    registered: [Option<HotKey>; 2],
}

impl Hotkey {
    /// Nothing is registered yet. Must be called on the main thread.
    pub fn new() -> Hotkey {
        let manager = GlobalHotKeyManager::new().map_err(|e| eprintln!("tmee: global shortcuts unavailable: {e}")).ok();
        Hotkey { manager, registered: [None; 2] }
    }

    /// Makes `specs` (each e.g. `Ctrl+Alt+Cmd+R`) the shortcuts, by role; `None`: there is none
    /// for that one for now. A role with an error has none either. All are released first, so
    /// the answer is the same whatever was held before; of two with the same keys, the first
    /// gets them.
    pub fn set(&mut self, specs: [Option<&str>; 2]) -> [Result<(), String>; 2] {
        let Some(manager) = &self.manager else { return Role::ALL.map(|_| Err("macOS did not let Tmee register shortcuts".into())) };
        for old in self.registered.iter_mut().filter_map(Option::take) {
            if let Err(e) = manager.unregister(old) {
                eprintln!("tmee: cannot release the old shortcut: {e}");
            }
        }
        Role::ALL.map(|role| {
            let Some(spec) = specs[role as usize] else { return Ok(()) };
            let hotkey: HotKey = spec.parse().map_err(|e| format!("invalid shortcut {spec:?}: {e}"))?;
            manager.register(hotkey).map_err(|e| format!("cannot register {spec}: {e}"))?;
            self.registered[role as usize] = Some(hotkey);
            Ok(())
        })
    }

    /// Drains pending events; the shortcuts that were pressed since the last call.
    pub fn take_pressed(&self) -> Vec<Role> {
        let mut pressed = [false; 2];
        while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
            for role in Role::ALL {
                pressed[role as usize] |= self.registered[role as usize].is_some_and(|h| h.id() == ev.id) && ev.state == HotKeyState::Pressed;
            }
        }
        Role::ALL.into_iter().filter(|role| pressed[*role as usize]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::Hotkey;

    #[test]
    #[ignore = "registers real global shortcuts with macOS"]
    fn the_shortcuts_are_replaced_and_released() {
        let (a, b, c) = ("Ctrl+Alt+Shift+Cmd+F17", "Ctrl+Alt+Shift+Cmd+F18", "Ctrl+Alt+Shift+Cmd+F19");
        let ok = [Ok(()), Ok(())];
        let mut hotkey = Hotkey::new();
        assert_eq!(hotkey.set([Some(a), Some(b)]), ok);
        // The same ones again are not a second registration, which macOS refuses.
        assert_eq!(hotkey.set([Some(a), Some(b)]), ok);
        // Also when they change places.
        assert_eq!(hotkey.set([Some(b), Some(a)]), ok);
        assert_eq!(hotkey.set([Some(c), Some(a)]), ok);
        // Released: another owner can have it now.
        let mut other = Hotkey::new();
        assert_eq!(other.set([Some(b), None]), ok);
        // What another owner holds is refused, and the other role keeps its own.
        let [start_stop, pause] = hotkey.set([Some(c), Some(b)]);
        assert_eq!((start_stop, pause.is_err()), (Ok(()), true));
        assert_eq!(hotkey.registered.map(|h| h.is_some()), [true, false], "after an error there is none");
        // Of two with the same keys, the first gets them.
        let [start_stop, pause] = hotkey.set([Some(a), Some(a)]);
        assert_eq!((start_stop, pause.is_err()), (Ok(()), true));
        let [start_stop, pause] = hotkey.set([Some("Ctrl+Nothing"), Some(a)]);
        assert_eq!((start_stop.is_err(), pause), (true, Ok(())));
        assert_eq!(hotkey.set([None, None]), ok);
        assert_eq!(hotkey.registered.map(|h| h.is_some()), [false, false]);
        assert_eq!(other.set([None, None]), ok);
    }
}
