//! Who translates what is said: macOS on this Mac, or the provider chosen for it in Settings.

use std::sync::Arc;

use tmee_ai::{ModelTranslator, TranslateOptions};
use tmee_model::live::Translator;
use tmee_store::FolderContext;

use crate::ai::Ai;
use crate::app_state::LiveFactory;
use crate::settings::AiSettings;

/// The translator for a meeting whose folder says `context`. With a provider chosen for
/// translation it is that model, which is told the folder's brief and glossary; else it is the one
/// of macOS. An error is a sentence that says what to fix. Neither stands in for the other by
/// itself: that would send what is said somewhere the user did not choose, or hide a broken setup.
///
/// Blocks (the Keychain, the Translation framework): never on the main thread.
pub fn translator(live: &dyn LiveFactory, ai: &Ai, settings: &AiSettings, context: &FolderContext, from: &str, to: &str) -> Result<Arc<dyn Translator>, String> {
    let Some(provider) = settings.translation_provider() else { return live.translator(from, to) };
    let model = ai.model(provider).map_err(|e| e.to_string())?;
    Ok(Arc::new(ModelTranslator::new(model, &TranslateOptions { from: from.into(), to: to.into(), context: context.clone() })))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tmee_ai::fake::FakeModel;
    use tmee_ai::{AiError, ApiKey};
    use tmee_model::fake::{FakeStt, FakeTranslator};
    use tmee_model::live::SttEngine;

    use super::*;
    use crate::ai::test_support::{FakeAi, ai};

    /// macOS, as far as these tests go.
    #[derive(Default)]
    struct Mac(Mutex<Vec<(String, String)>>);

    impl LiveFactory for Mac {
        fn stt(&self) -> Arc<dyn SttEngine> {
            Arc::new(FakeStt::new())
        }
        fn translator(&self, from: &str, to: &str) -> Result<Arc<dyn Translator>, String> {
            self.0.lock().unwrap().push((from.into(), to.into()));
            Ok(Arc::new(FakeTranslator::new()))
        }
        fn preferred_language(&self) -> String {
            "zh-Hans".into()
        }
    }

    fn chosen() -> AiSettings {
        let provider = tmee_ai::presets().into_iter().find(|p| p.id == "openai").unwrap();
        AiSettings { translation_provider: Some(provider.id.clone()), providers: vec![provider], ..AiSettings::default() }
    }

    #[test]
    fn macos_translates_until_a_provider_is_chosen() {
        let (mac, backend) = (Mac::default(), Arc::new(FakeAi::default()));
        let t = translator(&mac, &ai(&backend), &AiSettings::default(), &FolderContext::default(), "en-US", "zh-Hans").unwrap();
        assert_eq!(t.translate("Hello.").as_deref(), Ok("[zh] Hello."));
        assert_eq!(*mac.0.lock().unwrap(), [("en-US".to_owned(), "zh-Hans".to_owned())]);
        assert!(backend.built.lock().unwrap().is_empty(), "nothing is sent anywhere");
    }

    #[test]
    fn the_chosen_provider_translates_with_its_key_and_the_folders_words() {
        let (mac, backend) = (Mac::default(), Arc::new(FakeAi::default()));
        let model = Arc::new(FakeModel::answering(&["你好。"]));
        backend.next.lock().unwrap().push(Ok(model.clone()));
        let ai = ai(&backend);
        ai.keys.set("openai", &ApiKey::new("sk-1")).unwrap();
        let context = FolderContext { brief: "About Atlas.".into(), glossary: "Priya".into(), template: None };
        let t = translator(&mac, &ai, &chosen(), &context, "en-US", "zh-Hans").unwrap();
        assert_eq!(t.translate("Hello.").as_deref(), Ok("你好。"));
        assert!(mac.0.lock().unwrap().is_empty(), "macOS is not asked as well");
        assert_eq!(backend.built.lock().unwrap()[0].1, Some(ApiKey::new("sk-1")));
        let sent = model.requests.lock().unwrap()[0].clone();
        assert!(sent.system.contains("from en-US to zh-Hans"));
        assert!(sent.user.contains("About Atlas.") && sent.user.contains("Priya"), "{}", sent.user);
    }

    #[test]
    fn a_provider_that_cannot_be_used_is_an_error_and_not_macos() {
        let (mac, backend) = (Mac::default(), Arc::new(FakeAi::default()));
        backend.next.lock().unwrap().push(Err(AiError::NotConfigured("Add an API key for OpenAI in Settings.".into())));
        let made = translator(&mac, &ai(&backend), &chosen(), &FolderContext::default(), "en-US", "zh-Hans");
        assert_eq!(made.err().as_deref(), Some("Add an API key for OpenAI in Settings."));
        assert!(mac.0.lock().unwrap().is_empty());
    }
}
