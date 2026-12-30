mod general;
mod mcp;
mod recordings;

use std::sync::{Arc, Mutex};

use crossbeam_channel::{Receiver, unbounded};
use gpui_kit::component::Root;
use gpui_kit::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use tmee_ai::cli::{AgentId, CliConfig, SignIn};
use tmee_ai::fake::FakeModel;
use tmee_ai::{AiError, ApiKey, ProviderConfig, default_base_url, presets};
use tmee_capture::source::{AudioSource, VideoSource};
use tmee_core::session::SessionDeps;
use tmee_store::Template;

use super::providers::{ProviderEditor, Trial};
use super::{Deps, Page, SettingsView, Tab, install, open};
use crate::ai::test_support::{FakeAi, ai, installed};
use crate::app_state::{AppDeps, AppState, MicDevice, SourceFactory};
use crate::library_window::test_support::Engines;
use crate::menu_action::MenuAction;
use crate::menu_model::Lists;
use crate::settings::{AiSettings, CaptureTargetRef, Settings};

struct NoSources;

impl SourceFactory for NoSources {
    fn system_audio(&self) -> Box<dyn AudioSource> {
        unreachable!()
    }
    fn mic(&self, _: Option<&str>, _: bool) -> Box<dyn AudioSource> {
        unreachable!()
    }
    fn video(&self, _: &CaptureTargetRef) -> Result<Box<dyn VideoSource>, String> {
        Err("none".into())
    }
    fn input_devices(&self) -> Vec<MicDevice> {
        Vec::new()
    }
    fn apps_using_mic(&self) -> Vec<String> {
        Vec::new()
    }
}

struct T {
    dir: tempfile::TempDir,
    backend: Arc<FakeAi>,
    deps: Deps,
    /// What the window asked the app to do.
    actions: Receiver<MenuAction>,
}

fn deps(cx: &mut TestAppContext, backend: FakeAi) -> T {
    deps_saved(cx, backend, None)
}

/// `saved`: the settings file the app finds.
fn deps_saved(cx: &mut TestAppContext, backend: FakeAi, saved: Option<&dyn Fn(&std::path::Path) -> Settings>) -> T {
    let (dir, library) = crate::library_window::test_support::library();
    let backend = Arc::new(backend);
    let settings_path = dir.path().join("settings.json");
    if let Some(saved) = saved {
        saved(dir.path()).save(&settings_path).unwrap();
    }
    let state = cx.new(|_| {
        AppState::new(AppDeps {
            library,
            settings_path,
            sources: Box::new(NoSources),
            session_deps: Box::new(SessionDeps::default),
            live: Arc::new(Engines::default()),
            ai: ai(&backend),
        })
    });
    let (tx, actions) = unbounded();
    let mover = cx.new(|_| crate::library_location::Mover::new(state.clone(), dir.path().join("Library")));
    let deps = Deps { state, ai: ai(&backend), lists: Arc::new(Mutex::new(Lists::default())), actions: tx, mover };
    T { dir, backend, deps, actions }
}

fn window(cx: &mut TestAppContext, backend: FakeAi) -> (T, Entity<SettingsView>, &mut VisualTestContext) {
    window_at(cx, backend, Tab::Ai)
}

fn window_at(cx: &mut TestAppContext, backend: FakeAi, tab: Tab) -> (T, Entity<SettingsView>, &mut VisualTestContext) {
    window_saved(cx, backend, tab, None)
}

fn window_saved<'a>(cx: &'a mut TestAppContext, backend: FakeAi, tab: Tab, saved: Option<&dyn Fn(&std::path::Path) -> Settings>) -> (T, Entity<SettingsView>, &'a mut VisualTestContext) {
    cx.update(gpui_kit::init);
    let t = deps_saved(cx, backend, saved);
    let d = t.deps.clone();
    let mut view = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let v = cx.new(|cx| SettingsView::new(d, tab, window, cx));
        view = Some(v.clone());
        Root::new(v, window, cx)
    });
    cx.run_until_parked();
    (t, view.unwrap(), cx)
}

fn preset(id: &str) -> ProviderConfig {
    presets().into_iter().find(|p| p.id == id).unwrap()
}

fn editor(view: &Entity<SettingsView>, cx: &mut VisualTestContext) -> Entity<ProviderEditor> {
    view.read_with(cx, |v, _| match &v.page {
        Page::Provider { editor: e, .. } => e.clone(),
        _ => panic!("no provider is being edited"),
    })
}

fn is_list(view: &Entity<SettingsView>, cx: &mut VisualTestContext) -> bool {
    view.read_with(cx, |v, _| matches!(v.page, Page::List))
}

/// Opens the editor of a new provider.
fn add(view: &Entity<SettingsView>, id: &str, cx: &mut VisualTestContext) -> Entity<ProviderEditor> {
    cx.update(|window, cx| view.update(cx, |v, cx| v.add_preset(&preset(id), window, cx)));
    cx.run_until_parked();
    editor(view, cx)
}

fn add_agent(view: &Entity<SettingsView>, agent: AgentId, cx: &mut VisualTestContext) -> Entity<ProviderEditor> {
    cx.update(|window, cx| view.update(cx, |v, cx| v.add_agent(agent, window, cx)));
    cx.run_until_parked();
    editor(view, cx)
}

#[derive(Clone, Copy)]
enum In {
    Url,
    Key,
    Model,
}

fn fill(e: &Entity<ProviderEditor>, field: In, text: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let input = match field {
            In::Url => e.read(cx).base_url.clone(),
            In::Key => e.read(cx).key.clone(),
            In::Model => e.read(cx).model.clone(),
        };
        input.update(cx, |i, cx| i.set_value(text.to_owned(), window, cx));
    });
    cx.run_until_parked();
}

fn save(e: &Entity<ProviderEditor>, cx: &mut VisualTestContext) {
    e.update(cx, |e, cx| e.save(cx));
    cx.run_until_parked();
}

fn settings(t: &T, cx: &mut VisualTestContext) -> AiSettings {
    let now = t.deps.state.read_with(cx, |s, _| s.settings().ai.clone());
    assert_eq!(Settings::load(&t.dir.path().join("settings.json")).ai, now, "it is saved");
    now
}

fn line(view: &Entity<SettingsView>, id: &str, cx: &mut VisualTestContext) -> super::Line {
    view.read_with(cx, |v, cx| {
        let ai = v.settings(cx);
        v.line(ai.providers.iter().find(|p| p.id == id).unwrap(), ai)
    })
}

#[gpui_kit::test]
fn a_subscription_row_shows_plan_and_sign_in_help(cx: &mut TestAppContext) {
    let backend = FakeAi::default();
    backend.status.lock().unwrap().extend([
        (AgentId::Claude, installed(SignIn::Subscription { plan: Some("pro".into()) })),
        (AgentId::Codex, installed(SignIn::SignedOut)),
    ]);
    let (t, view, cx) = window(cx, backend);
    for agent in [AgentId::Claude, AgentId::Codex, AgentId::Cursor] {
        let e = add_agent(&view, agent, cx);
        save(&e, cx);
    }
    let claude = line(&view, "claude", cx);
    assert_eq!((claude.text.as_ref(), claude.warn, claude.recheck), ("Pro plan · Sonnet", false, false));
    let codex = line(&view, "codex", cx);
    assert_eq!((codex.text.as_ref(), codex.warn, codex.recheck), ("Not signed in. Run “codex login” in Terminal.", true, true));
    let cursor = line(&view, "cursor-agent", cx);
    assert_eq!((cursor.text.as_ref(), cursor.install), ("Not installed", Some("https://cursor.com/cli")));

    // Signed in meanwhile, but with a key.
    t.backend.status.lock().unwrap().insert(AgentId::Codex, installed(SignIn::ApiBilling));
    view.update(cx, |v, cx| v.check_agents(cx));
    cx.run_until_parked();
    let codex = line(&view, "codex", cx);
    assert!(codex.warn && codex.text.contains("billed to that account"));
}

#[gpui_kit::test]
fn a_subscription_editor_has_no_key_field(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    let e = add_agent(&view, AgentId::Claude, cx);
    assert!(!e.read_with(cx, |e, _| e.has_key_field()));
    save(&e, cx);
    let ai = settings(&t, cx);
    assert_eq!(ai.providers[0].cli, Some(CliConfig::new(AgentId::Claude)));
    assert!(ai.saved_keys.is_empty());
    let e = add(&view, "openai", cx);
    assert!(e.read_with(cx, |e, _| e.has_key_field()));
}

#[gpui_kit::test]
fn the_first_provider_becomes_the_summary_provider(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    let e = add_agent(&view, AgentId::Claude, cx);
    save(&e, cx);
    assert!(is_list(&view, cx));
    assert_eq!(settings(&t, cx).summary_provider.as_deref(), Some("claude"));
    let e = add(&view, "ollama", cx);
    fill(&e, In::Model, "llama", cx);
    save(&e, cx);
    let ai = settings(&t, cx);
    assert_eq!((ai.providers.len(), ai.summary_provider.as_deref()), (2, Some("claude")));
    assert!(!ai.auto_summarize);
    // A second one of a kind gets its own id, and still has its default address.
    let e = add(&view, "ollama", cx);
    let c = e.read_with(cx, |e, cx| e.draft(cx));
    assert_eq!((c.id.as_str(), default_base_url(&c)), ("ollama-2", Some("http://localhost:11434/v1")));
}

#[gpui_kit::test]
fn removing_a_provider_deletes_its_key_and_the_choice(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    let e = add(&view, "anthropic", cx);
    fill(&e, In::Key, "sk-secret", cx);
    save(&e, cx);
    assert_eq!(t.deps.ai.keys.get("anthropic").unwrap(), Some(ApiKey::new("sk-secret")));
    let ai = settings(&t, cx);
    assert!(ai.saved_keys.contains("anthropic") && ai.summary_provider.is_some());
    let c = ai.providers[0].clone();
    cx.update(|window, cx| view.update(cx, |v, cx| v.edit(c, false, window, cx)));
    view.update(cx, |v, cx| v.remove_provider("anthropic".into(), cx));
    cx.run_until_parked();
    assert_eq!(settings(&t, cx), AiSettings::default());
    assert_eq!(t.deps.ai.keys.get("anthropic"), Ok(None));
    assert!(is_list(&view, cx));
}

#[gpui_kit::test]
fn removing_the_provider_of_answers_leaves_them_to_the_one_of_summaries(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    save(&add_agent(&view, AgentId::Claude, cx), cx);
    let e = add(&view, "ollama", cx);
    fill(&e, In::Model, "llama", cx);
    save(&e, cx);
    view.update(cx, |v, cx| v.change(|ai| ai.ask_provider = Some("ollama".into()), cx));
    assert_eq!(settings(&t, cx).ask_provider().map(|p| p.id.clone()).as_deref(), Some("ollama"));
    view.update(cx, |v, cx| v.remove_provider("ollama".into(), cx));
    cx.run_until_parked();
    let ai = settings(&t, cx);
    assert_eq!((ai.ask_provider.as_deref(), ai.ask_provider().map(|p| p.id.as_str())), (None, Some("claude")));
}

#[gpui_kit::test]
fn removing_the_provider_of_the_assistant_leaves_it_to_the_one_of_questions(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    save(&add_agent(&view, AgentId::Claude, cx), cx);
    let e = add(&view, "ollama", cx);
    fill(&e, In::Model, "llama", cx);
    save(&e, cx);
    view.update(cx, |v, cx| v.change(|ai| ai.assist_provider = Some("ollama".into()), cx));
    let ai = settings(&t, cx);
    assert_eq!((ai.assist_provider().map(|p| p.id.as_str()), ai.ask_provider().map(|p| p.id.as_str())), (Some("ollama"), Some("claude")));
    view.update(cx, |v, cx| v.remove_provider("ollama".into(), cx));
    cx.run_until_parked();
    let ai = settings(&t, cx);
    assert_eq!((ai.assist_provider.as_deref(), ai.assist_provider().map(|p| p.id.as_str())), (None, Some("claude")));
}

/// Opens the menu of a picker and takes the item that many steps down.
fn pick(picker: &'static str, steps: usize, cx: &mut VisualTestContext) {
    let at = cx.debug_bounds(picker).unwrap_or_else(|| panic!("{picker} is not shown")).center();
    cx.simulate_click(at, Default::default());
    cx.run_until_parked();
    for _ in 0..steps {
        cx.simulate_keystrokes("down");
    }
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_pickers_of_questions_and_of_the_assistant_each_choose_for_their_own_task(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    save(&add_agent(&view, AgentId::Claude, cx), cx);
    let e = add(&view, "ollama", cx);
    fill(&e, In::Model, "llama", cx);
    save(&e, cx);
    let chosen = |t: &T, cx: &mut VisualTestContext| {
        let ai = settings(t, cx);
        (ai.ask_provider, ai.assist_provider)
    };
    assert_eq!(chosen(&t, cx), (None, None));
    // Each menu: the task it follows, then the providers.
    pick("assist-provider", 3, cx);
    assert_eq!(chosen(&t, cx), (None, Some("ollama".into())));
    pick("ask-provider", 2, cx);
    assert_eq!(chosen(&t, cx), (Some("claude".into()), Some("ollama".into())));
    pick("assist-provider", 1, cx);
    assert_eq!(chosen(&t, cx), (Some("claude".into()), None));
    pick("ask-provider", 1, cx);
    assert_eq!(chosen(&t, cx), (None, None));
}

#[gpui_kit::test]
fn only_providers_with_an_api_are_offered_to_translate(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    assert_eq!(super::translation_note(&settings(&t, cx)), "Translates on this Mac, with the languages downloaded in System Settings.");
    save(&add_agent(&view, AgentId::Claude, cx), cx);
    let e = add(&view, "ollama", cx);
    fill(&e, In::Model, "llama", cx);
    save(&e, cx);
    let ai = settings(&t, cx);
    // An agent starts a program for every answer: far too slow for captions.
    assert_eq!(super::translators(&ai).iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["ollama"]);
    assert_eq!(ai.translation_provider, None, "adding a provider does not move translation to it");

    view.update(cx, |v, cx| v.change(|ai| ai.translation_provider = Some("ollama".into()), cx));
    assert_eq!(
        super::translation_note(&settings(&t, cx)),
        "Sends each sentence to Ollama as it is said, with the folder's brief and glossary."
    );
}

#[gpui_kit::test]
fn removing_the_provider_of_translations_leaves_them_to_this_mac(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    let e = add(&view, "ollama", cx);
    fill(&e, In::Model, "llama", cx);
    save(&e, cx);
    view.update(cx, |v, cx| v.change(|ai| ai.translation_provider = Some("ollama".into()), cx));
    assert_eq!(settings(&t, cx).translation_provider().map(|p| p.id.as_str()), Some("ollama"));
    view.update(cx, |v, cx| v.remove_provider("ollama".into(), cx));
    cx.run_until_parked();
    assert_eq!(settings(&t, cx).translation_provider, None);
}

#[gpui_kit::test]
fn a_saved_key_is_never_shown(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    let e = add(&view, "anthropic", cx);
    fill(&e, In::Key, "sk-secret", cx);
    save(&e, cx);
    let c = settings(&t, cx).providers[0].clone();
    cx.update(|window, cx| view.update(cx, |v, cx| v.edit(c, false, window, cx)));
    let e = editor(&view, cx);
    e.read_with(cx, |e, cx| {
        assert_eq!(e.key.read(cx).value(), "");
        assert!(e.key_saved);
    });
    // Saving without typing a key keeps the old one, and a test uses it.
    e.update(cx, |e, cx| e.try_out(cx));
    cx.run_until_parked();
    assert_eq!(t.backend.built.lock().unwrap().last().unwrap().1, Some(ApiKey::new("sk-secret")));
    assert_eq!(e.read_with(cx, |e, _| e.trial.clone()), Trial::Works);
    save(&e, cx);
    assert_eq!(t.deps.ai.keys.get("anthropic").unwrap(), Some(ApiKey::new("sk-secret")));
}

#[gpui_kit::test]
fn every_api_provider_has_an_editable_base_url(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    for p in presets() {
        let e = add(&view, &p.id, cx);
        assert_eq!(e.read_with(cx, |e, cx| e.base_url.read(cx).value()), p.base_url);
        fill(&e, In::Url, "https://gw.example.com/proxy/ ", cx);
        fill(&e, In::Key, "k", cx);
        fill(&e, In::Model, "m", cx);
        save(&e, cx);
        assert_eq!(settings(&t, cx).providers.last().unwrap().base_url, "https://gw.example.com/proxy", "{}", p.id);
    }
}

#[gpui_kit::test]
fn a_wrong_or_missing_entry_keeps_the_editor_open(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    let e = add(&view, "openai", cx);
    let error = |e: &Entity<ProviderEditor>, cx: &mut VisualTestContext| {
        save(e, cx);
        e.read_with(cx, |e, _| e.error.clone().unwrap_or_default())
    };
    assert_eq!(error(&e, cx), "Add an API key for OpenAI.");
    fill(&e, In::Key, "k", cx);
    assert_eq!(error(&e, cx), "Choose a model for OpenAI.");
    fill(&e, In::Model, "m", cx);
    fill(&e, In::Url, "gw.example.com", cx);
    assert!(error(&e, cx).contains("https://"));
    assert!(settings_untouched(&t, cx));
    assert!(!is_list(&view, cx));
}

fn settings_untouched(t: &T, cx: &mut VisualTestContext) -> bool {
    t.deps.state.read_with(cx, |s, _| s.settings().ai == AiSettings::default())
}

#[gpui_kit::test]
fn use_default_restores_the_preset_url(cx: &mut TestAppContext) {
    let (_t, view, cx) = window(cx, FakeAi::default());
    let e = add(&view, "openai", cx);
    fill(&e, In::Url, "https://gw.example.com/v1", cx);
    cx.update(|window, cx| e.update(cx, |e, cx| e.use_default_url(window, cx)));
    assert_eq!(e.read_with(cx, |e, cx| e.draft(cx).base_url), "https://api.openai.com/v1");
}

#[gpui_kit::test]
fn a_test_result_for_an_edited_provider_is_ignored(cx: &mut TestAppContext) {
    let backend = FakeAi::default();
    let failing = || Err(AiError::Auth("Wrong key.".into()));
    backend.next.lock().unwrap().extend([failing(), failing(), Ok(Arc::new(FakeModel::answering(&["OK"])))]);
    let (_t, view, cx) = window(cx, backend);
    let e = add(&view, "openai", cx);
    fill(&e, In::Key, "k", cx);
    fill(&e, In::Model, "m", cx);
    let trial = |cx: &mut VisualTestContext| e.read_with(cx, |e, _| e.trial.clone());
    e.update(cx, |e, cx| e.try_out(cx));
    cx.run_until_parked();
    assert_eq!(trial(cx), Trial::Failed("Wrong key.".into()));
    // Edited while the test runs.
    e.update(cx, |e, cx| e.try_out(cx));
    assert_eq!(trial(cx), Trial::Running);
    cx.update(|window, cx| e.read(cx).key.clone().update(cx, |i, cx| i.focus(window, cx)));
    cx.simulate_keystrokes("x");
    assert_eq!(trial(cx), Trial::None);
    e.update(cx, |e, cx| e.try_out(cx));
    cx.run_until_parked();
    assert_eq!(trial(cx), Trial::Works);
}

#[gpui_kit::test]
fn templates_are_copied_edited_and_deleted(cx: &mut TestAppContext) {
    let (t, view, cx) = window(cx, FakeAi::default());
    let lib = t.deps.state.read_with(cx, |s, _| s.library().clone());
    let copy = Template { id: tmee_model::TemplateId::new(), name: "Mine".into(), ..tmee_ai::built_in_template() };
    cx.update(|window, cx| view.update(cx, |v, cx| v.edit_template(copy.clone(), true, window, cx)));
    let e = view.read_with(cx, |v, _| if let Page::Template { editor: e, .. } = &v.page { e.clone() } else { panic!() });
    let name = e.read_with(cx, |e, _| e.name.clone());
    cx.update(|window, cx| name.update(cx, |i, cx| i.set_value("", window, cx)));
    e.update(cx, |e, cx| e.save(cx));
    assert!(e.read_with(cx, |e, _| e.error.is_some()));
    cx.update(|window, cx| name.update(cx, |i, cx| i.set_value("Mine", window, cx)));
    e.update(cx, |e, cx| e.save(cx));
    cx.run_until_parked();
    assert_eq!(lib.templates().unwrap(), std::slice::from_ref(&copy));
    assert!(is_list(&view, cx));
    view.update(cx, |v, cx| v.show(Tab::Templates, cx));
    cx.run_until_parked();
    cx.update(|window, cx| view.update(cx, |v, cx| v.edit_template(copy.clone(), false, window, cx)));
    let e = view.read_with(cx, |v, _| if let Page::Template { editor: e, .. } = &v.page { e.clone() } else { panic!() });
    e.update(cx, |_, cx| cx.emit(super::templates::TemplateEvent::Delete(copy.id.clone())));
    cx.run_until_parked();
    assert!(lib.templates().unwrap().is_empty());
}

#[gpui_kit::test]
fn opening_twice_keeps_one_window(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let t = deps(cx, FakeAi::default());
    cx.update(|cx| {
        install(t.deps.clone(), cx);
        open(Tab::Ai, cx);
        open(Tab::Templates, cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    cx.update(|cx| open(Tab::Ai, cx));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    // Closed by the user: it opens again.
    cx.update(|cx| cx.windows()[0].update(cx, |_, window, _| window.remove_window()).unwrap());
    cx.run_until_parked();
    cx.update(|cx| open(Tab::Ai, cx));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
}
