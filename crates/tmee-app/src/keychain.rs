//! Where API keys live: the login keychain, one item per provider. They are never written anywhere
//! else, and errors never contain them.
//!
//! Calls may block on a system prompt: use them on background threads only.

use std::collections::HashMap;
use std::sync::Mutex;

use tmee_ai::ApiKey;

pub trait KeyStore: Send + Sync {
    /// `Ok(None)`: there is none for this provider.
    fn get(&self, id: &str) -> Result<Option<ApiKey>, String>;
    fn set(&self, id: &str, key: &ApiKey) -> Result<(), String>;
    /// Fine when there is none.
    fn delete(&self, id: &str) -> Result<(), String>;
}

#[cfg(target_os = "macos")]
pub struct Keychain;

#[cfg(target_os = "macos")]
mod mac {
    use security_framework::base::Error;
    use security_framework::passwords::{delete_generic_password, get_generic_password, set_generic_password};

    use super::*;

    const SERVICE: &str = "io.github.lokielse.tmee.ai";
    /// errSecItemNotFound
    const NOT_FOUND: i32 = -25300;

    fn message(e: Error) -> String {
        trf!("The Keychain did not allow it: {reason}", reason = e.message().unwrap_or_else(|| trf!("error {code}", code = e.code())))
    }

    impl KeyStore for Keychain {
        fn get(&self, id: &str) -> Result<Option<ApiKey>, String> {
            match get_generic_password(SERVICE, id) {
                Ok(bytes) => Ok(Some(ApiKey::new(String::from_utf8_lossy(&bytes)))),
                Err(e) if e.code() == NOT_FOUND => Ok(None),
                Err(e) => Err(message(e)),
            }
        }

        fn set(&self, id: &str, key: &ApiKey) -> Result<(), String> {
            set_generic_password(SERVICE, id, key.expose().as_bytes()).map_err(message)
        }

        fn delete(&self, id: &str) -> Result<(), String> {
            match delete_generic_password(SERVICE, id) {
                Err(e) if e.code() != NOT_FOUND => Err(message(e)),
                _ => Ok(()),
            }
        }
    }
}

/// Keeps keys in memory, for tests.
#[derive(Default)]
pub struct MemoryKeys(Mutex<HashMap<String, ApiKey>>);

impl KeyStore for MemoryKeys {
    fn get(&self, id: &str) -> Result<Option<ApiKey>, String> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }

    fn set(&self, id: &str, key: &ApiKey) -> Result<(), String> {
        self.0.lock().unwrap().insert(id.into(), key.clone());
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(id);
        Ok(())
    }
}
