//! Global start/stop shortcut (`global-hotkey`, Carbon hot keys: no Accessibility permission).

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

pub struct Hotkey {
    /// `None`: macOS gave no way to register shortcuts at all.
    manager: Option<GlobalHotKeyManager>,
    registered: Option<HotKey>,
}

impl Hotkey {
    /// Nothing is registered yet. Must be called on the main thread.
    pub fn new() -> Hotkey {
        let manager = GlobalHotKeyManager::new().map_err(|e| eprintln!("tmee: global shortcuts unavailable: {e}")).ok();
        Hotkey { manager, registered: None }
    }

    /// Makes `spec` (e.g. `Ctrl+Alt+Cmd+R`) the shortcut; `None`: there is none for now. After an
    /// error there is none either.
    pub fn set(&mut self, spec: Option<&str>) -> Result<(), String> {
        let Some(manager) = &self.manager else { return Err("macOS did not let Tmee register shortcuts".into()) };
        if let Some(old) = self.registered.take()
            && let Err(e) = manager.unregister(old)
        {
            eprintln!("tmee: cannot release the old shortcut: {e}");
        }
        let Some(spec) = spec else { return Ok(()) };
        let hotkey: HotKey = spec.parse().map_err(|e| format!("invalid shortcut {spec:?}: {e}"))?;
        manager.register(hotkey).map_err(|e| format!("cannot register {spec}: {e}"))?;
        self.registered = Some(hotkey);
        Ok(())
    }

    /// Drains pending events; true if the shortcut was pressed since the last call.
    pub fn take_pressed(&self) -> bool {
        let mut pressed = false;
        while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
            pressed |= self.registered.is_some_and(|h| h.id() == ev.id) && ev.state == HotKeyState::Pressed;
        }
        pressed
    }
}

#[cfg(test)]
mod tests {
    use super::Hotkey;

    #[test]
    #[ignore = "registers real global shortcuts with macOS"]
    fn the_shortcut_is_replaced_and_released() {
        let (a, b) = ("Ctrl+Alt+Shift+Cmd+F18", "Ctrl+Alt+Shift+Cmd+F19");
        let mut hotkey = Hotkey::new();
        assert_eq!(hotkey.set(Some(a)), Ok(()));
        // The same one again is not a second registration, which macOS refuses.
        assert_eq!(hotkey.set(Some(a)), Ok(()));
        assert_eq!(hotkey.set(Some(b)), Ok(()));
        // Released: another owner can have it now.
        let mut other = Hotkey::new();
        assert_eq!(other.set(Some(a)), Ok(()));
        assert!(hotkey.set(Some("Ctrl+Nothing")).is_err());
        assert!(hotkey.registered.is_none(), "after an error there is none");
        assert_eq!(hotkey.set(None), Ok(()));
        assert_eq!(other.set(None), Ok(()));
    }
}
