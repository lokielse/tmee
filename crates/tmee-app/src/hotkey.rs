//! Global start/stop shortcut (`global-hotkey`, Carbon hot keys: no Accessibility permission).

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

pub struct Hotkey {
    _manager: GlobalHotKeyManager,
    id: u32,
}

impl Hotkey {
    /// Registers `spec` (e.g. `Ctrl+Alt+Cmd+R`). Must be called on the main thread.
    pub fn register(spec: &str) -> Result<Hotkey, String> {
        let hotkey: HotKey = spec.parse().map_err(|e| format!("invalid shortcut {spec:?}: {e}"))?;
        let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
        manager.register(hotkey).map_err(|e| format!("cannot register {spec}: {e}"))?;
        Ok(Hotkey { _manager: manager, id: hotkey.id() })
    }

    /// Drains pending events; true if the shortcut was pressed since the last call.
    pub fn take_pressed(&self) -> bool {
        let mut pressed = false;
        while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
            pressed |= ev.id == self.id && ev.state == HotKeyState::Pressed;
        }
        pressed
    }
}
