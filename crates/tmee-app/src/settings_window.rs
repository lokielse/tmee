//! The settings window: general choices, AI providers, and summary templates.
//!
//! The AI tab keeps the two modes apart: subscriptions (CLI agents signed in with a plan) and API
//! keys. What an agent reports, model lists and tests run in the background; keys go straight to
//! the Keychain and are never read back into a field.

mod general;
mod mcp;
mod providers;
mod recordings;
mod templates;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::{Discriminant, discriminant};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crossbeam_channel::Sender;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::TabBar;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_ai::cli::{AgentId, AgentStatus, CliConfig, spec, specs};
use tmee_ai::{ApiKey, ProviderConfig, ProviderKind, presets};
use tmee_capture::macos::translate::TRANSLATION_SETTINGS_URL;
use tmee_store::Library;

use self::providers::{EditorEvent, Line, ProviderEditor, agent_line, api_line, choice_label};
use self::templates::TemplateEditor;
use crate::ai::Ai;
use crate::app_state::AppState;
use crate::l10n::{tr, tr_text};
use crate::library_location::{Mover, Stage};
use crate::library_window::sync_theme;
use crate::mcp_setup::{self, Program};
use crate::menu_action::MenuAction;
use crate::menu_model::Lists;
use crate::settings::AiSettings;
use crate::shortcut::Role;
use crate::updates::Updates;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    General,
    Ai,
    Templates,
    /// How agents are told about Tmee's MCP server.
    Mcp,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::General, Tab::Ai, Tab::Templates, Tab::Mcp];

    fn title(self) -> &'static str {
        match self {
            Tab::General => tr("General"),
            Tab::Ai => tr("AI"),
            Tab::Templates => tr("Templates"),
            // The name of the protocol, in every language.
            Tab::Mcp => "MCP",
        }
    }
}

/// What the window works on; `install` sets it once at launch.
#[derive(Clone)]
pub struct Deps {
    pub state: Entity<AppState>,
    pub ai: Ai,
    /// The languages macOS offers, as the status item menu lists them.
    pub lists: Arc<Mutex<Lists>>,
    /// What the app does for the window: fresh `lists`, and a new language's speech model.
    pub actions: Sender<MenuAction>,
    /// What moves the recordings to another folder.
    pub mover: Entity<Mover>,
}

impl Global for Deps {}

/// The choice of the provider that answers questions while none is chosen for that.
const SAME_AS_SUMMARIES: &str = t!("Same as summaries");
/// The choice of the provider that helps during meetings while none is chosen for that.
const SAME_AS_QUESTIONS: &str = t!("Same as questions");
/// What translates until a provider is chosen for it.
const TRANSLATION_BY_MAC: &str = t!("macOS · on this Mac");

/// The providers that are quick enough to translate what is being said: an agent starts a
/// program for every answer.
fn translators(ai: &AiSettings) -> Vec<&ProviderConfig> {
    ai.providers.iter().filter(|p| p.cli.is_none()).collect()
}

/// Where the sentences of a meeting go to be translated.
fn translation_note(ai: &AiSettings) -> String {
    match ai.translation_provider() {
        Some(p) => trf!("Sends each sentence to {name} as it is said, with the folder's brief and glossary.", name = p.name),
        None => tr("Translates on this Mac, with the languages downloaded in System Settings.").into(),
    }
}

pub fn install(deps: Deps, cx: &mut App) {
    cx.set_global(deps);
}

/// What the app tells the settings about this moment.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Now {
    /// A recording runs: what it started with waits for its end.
    pub recording: bool,
    /// The saved shortcuts macOS did not let Tmee have, by role.
    pub shortcuts_unavailable: [bool; 2],
}

impl Global for Now {}

impl Now {
    fn get(cx: &App) -> Now {
        cx.try_global::<Now>().copied().unwrap_or_default()
    }
}

/// Cheap to call on every tick: the window redraws only when something changed.
pub fn set_now(now: Now, cx: &mut App) {
    if cx.try_global::<Now>() != Some(&now) {
        cx.set_global(now);
    }
}

impl Global for Updates {}

/// What the app knows about updates. Cheap to call on every tick, as `set_now`.
pub fn set_updates(updates: &Updates, cx: &mut App) {
    if cx.try_global::<Updates>() != Some(updates) {
        cx.set_global(updates.clone());
    }
}

/// The open window waits for a key press as the new shortcut. The saved one must be off until
/// then: pressing it again would start a recording instead of reaching the window.
pub fn capturing_shortcut(cx: &App) -> bool {
    WINDOW.with(|w| match &*w.borrow() {
        Slot::Open(_, view) => view.upgrade().is_some_and(|v| v.read(cx).capturing()),
        _ => false,
    })
}

enum Slot {
    Closed,
    /// The window is being opened; the tab to show once it is there.
    Opening(Tab),
    Open(AnyWindowHandle, WeakEntity<SettingsView>),
}

thread_local! {
    static WINDOW: RefCell<Slot> = const { RefCell::new(Slot::Closed) };
}

/// Opens the settings at `tab`, or brings the open window to the front.
pub fn open(tab: Tab, cx: &mut App) {
    let Some(deps) = cx.try_global::<Deps>().cloned() else { return };
    let _ = deps.actions.send(MenuAction::Opened);
    let current = WINDOW.with(|w| match &mut *w.borrow_mut() {
        Slot::Opening(t) => {
            *t = tab;
            Some(None)
        }
        Slot::Open(handle, view) => Some(Some((*handle, view.clone()))),
        Slot::Closed => None,
    });
    match current {
        Some(None) => return,
        Some(Some((handle, view))) => {
            let shown = handle.update(cx, |_, window, cx| {
                window.activate_window();
                view.update(cx, |v, cx| v.show(tab, cx)).is_ok()
            });
            if shown.unwrap_or(false) {
                cx.activate(true);
                return;
            }
        }
        None => {}
    }
    WINDOW.with(|w| *w.borrow_mut() = Slot::Opening(tab));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(640.0), px(720.0)), cx))),
        window_min_size: Some(size(px(560.0), px(420.0))),
        titlebar: Some(TitlebarOptions { title: Some(tr("Tmee Settings").into()), ..Default::default() }),
        focus: true,
        ..Default::default()
    };
    // Shows the app menu, for Cmd-W and Cmd-Q. The library window's rule takes it away again.
    cx.set_activation_policy(ActivationPolicy::Regular);
    cx.activate(true);
    let task = gpui_kit::open_window(options, cx, move |window, cx| {
        sync_theme(window, cx);
        cx.new(|cx| SettingsView::new(deps, tab, window, cx))
    });
    cx.spawn(async move |cx| {
        let opened = task.await;
        cx.update(|cx| {
            let slot = match opened {
                Ok((handle, view)) => {
                    let tab = WINDOW.with(|w| if let Slot::Opening(t) = &*w.borrow() { *t } else { tab });
                    view.update(cx, |v, cx| v.show(tab, cx));
                    Slot::Open(handle, view.downgrade())
                }
                Err(e) => {
                    eprintln!("tmee: cannot open the settings: {e}");
                    Slot::Closed
                }
            };
            WINDOW.with(|w| *w.borrow_mut() = slot);
        });
    })
    .detach();
}

/// Opens where a translation problem is fixed: the AI tab when a provider translates, else the
/// translation languages of macOS.
pub fn fix_translation(by_provider: bool, cx: &mut App) {
    if by_provider {
        // A click arrives inside its window's own update.
        cx.defer(|cx| open(Tab::Ai, cx));
    } else {
        cx.open_url(TRANSLATION_SETTINGS_URL);
    }
}

/// What the window shows below its tabs.
enum Page {
    List,
    Provider { editor: Entity<ProviderEditor>, _events: Subscription },
    Template { editor: Entity<TemplateEditor>, _events: Subscription },
}

pub struct SettingsView {
    state: Entity<AppState>,
    ai: Ai,
    lib: Library,
    lists: Arc<Mutex<Lists>>,
    actions: Sender<MenuAction>,
    mover: Entity<Mover>,
    /// Where a move is, as the list last knew it, and whether that is still to be brought into
    /// view: it is asked and told below what is in sight.
    stage: Discriminant<Stage>,
    reveal: Rc<Cell<bool>>,
    scroll: ScrollHandle,
    tab: Tab,
    page: Page,
    /// Takes every key press of the window while it waits for the new keys of this shortcut.
    capture: Option<(Role, Subscription)>,
    /// Why the last key press could not be the shortcut.
    shortcut_error: Option<&'static str>,
    /// The Tmee agents are sent to.
    program: Program,
    /// The snippet that was just copied, and what makes its button itself again.
    copied: Option<(mcp::Snippet, Task<()>)>,
    user_name: Entity<InputState>,
    /// What each agent reported; `None` while it is asked.
    agents: HashMap<AgentId, Option<AgentStatus>>,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    fn new(deps: Deps, tab: Tab, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let Deps { state, ai, lists, actions, mover } = deps;
        let (lib, name) = {
            let s = state.read(cx);
            (s.library().clone(), s.settings().ai.user_name.clone().unwrap_or_default())
        };
        let user_name = cx.new(|cx| InputState::new(window, cx).default_value(name).placeholder(tr("As others call you in meetings")));
        let subscriptions = vec![
            cx.subscribe(&user_name, |v, input, ev: &InputEvent, cx| {
                if let InputEvent::Change = ev {
                    let name = input.read(cx).value().trim().to_owned();
                    v.change(|ai| ai.user_name = (!name.is_empty()).then_some(name), cx);
                }
            }),
            cx.observe(&state, |_, _, cx| cx.notify()),
            cx.observe(&mover, |v, mover, cx| {
                // Not for each step of the copy: the user may read something else meanwhile.
                let stage = discriminant(mover.read(cx).stage());
                if std::mem::replace(&mut v.stage, stage) != stage {
                    v.reveal.set(true);
                }
                cx.notify();
            }),
            cx.observe_global::<Now>(|_, cx| cx.notify()),
            cx.observe_global::<Updates>(|_, cx| cx.notify()),
            // In another app, the keys are not Tmee's to take.
            cx.observe_window_activation(window, |v, window, cx| {
                if !window.is_window_active() {
                    v.stop_capture(cx);
                }
            }),
            window.observe_window_appearance(sync_theme),
        ];
        let stage = discriminant(mover.read(cx).stage());
        let mut v = SettingsView {
            state,
            ai,
            lib,
            lists,
            actions,
            mover,
            stage,
            reveal: Rc::default(),
            scroll: ScrollHandle::new(),
            tab,
            page: Page::List,
            capture: None,
            shortcut_error: None,
            program: mcp_setup::program(std::env::current_exe().ok().as_deref()),
            copied: None,
            user_name,
            agents: HashMap::new(),
            error: None,
            _subscriptions: subscriptions,
        };
        v.check_agents(cx);
        v
    }

    /// Goes to a tab, unless something is being edited.
    fn show(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if matches!(self.page, Page::List) {
            self.stop_capture(cx);
            self.tab = tab;
            cx.notify();
        }
    }

    /// Changes the settings and saves them.
    fn apply(&mut self, f: impl FnOnce(&mut AppState) -> crate::app_state::Result<()>, cx: &mut Context<Self>) {
        let saved = self.state.update(cx, |s, cx| {
            cx.notify();
            f(s)
        });
        self.error = saved.err().map(|e| e.to_string().into());
        cx.notify();
    }

    fn settings<'a>(&self, cx: &'a App) -> &'a AiSettings {
        &self.state.read(cx).settings().ai
    }

    /// Changes the AI settings and saves them.
    fn change(&mut self, f: impl FnOnce(&mut AiSettings), cx: &mut Context<Self>) {
        let mut ai = self.settings(cx).clone();
        f(&mut ai);
        self.apply(|s| s.set_ai(ai), cx);
    }

    // ---- agents ----

    /// The user's settings for the agent, else the usual ones.
    fn agent_config(&self, agent: AgentId, cx: &App) -> CliConfig {
        let own = self.settings(cx).providers.iter().filter_map(|p| p.cli.as_ref()).find(|c| c.agent == agent);
        own.cloned().unwrap_or_else(|| CliConfig::new(agent))
    }

    /// Asks every agent again whether it is there and signed in.
    fn check_agents(&mut self, cx: &mut Context<Self>) {
        let configs: Vec<_> = specs().iter().filter(|s| s.id != AgentId::Custom).map(|s| self.agent_config(s.id, cx)).collect();
        self.agents = configs.iter().map(|c| (c.agent, None)).collect();
        let backend = self.ai.backend.clone();
        cx.spawn(async move |v, cx| {
            let refreshed = backend.clone();
            // Once, before any of them is asked.
            cx.background_spawn(async move { refreshed.forget_environment() }).await;
            let asked: Vec<_> = configs
                .into_iter()
                .map(|c| {
                    let backend = backend.clone();
                    (c.agent, cx.background_spawn(async move { backend.agent_status(&c) }))
                })
                .collect();
            for (agent, status) in asked {
                let status = status.await;
                let shown = v.update(cx, |v, cx| {
                    v.agents.insert(agent, Some(status));
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    // ---- providers ----

    /// A free id like `custom-2`: the Keychain account and the reference in the settings.
    fn free_id(&self, base: &str, cx: &App) -> String {
        let taken = |id: &str| self.settings(cx).providers.iter().any(|p| p.id == id);
        if !taken(base) {
            return base.into();
        }
        (2..).map(|n| format!("{base}-{n}")).find(|id| !taken(id)).unwrap_or_else(|| base.into())
    }

    fn add_agent(&mut self, agent: AgentId, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.free_id(if agent == AgentId::Custom { "command" } else { spec(agent).binary }, cx);
        let cli = Some(CliConfig::new(agent));
        let c = ProviderConfig { id, kind: ProviderKind::Cli, name: tr_text(spec(agent).label), base_url: String::new(), model: String::new(), cli };
        self.edit(c, true, window, cx);
    }

    fn add_preset(&mut self, preset: &ProviderConfig, window: &mut Window, cx: &mut Context<Self>) {
        let c = ProviderConfig { id: self.free_id(&preset.id, cx), ..preset.clone() };
        self.edit(c, true, window, cx);
    }

    fn edit(&mut self, c: ProviderConfig, is_new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let status = c.cli.as_ref().and_then(|cli| self.agents.get(&cli.agent).cloned().flatten());
        let key_saved = self.settings(cx).saved_keys.contains(&c.id);
        let editor = cx.new(|cx| ProviderEditor::new(c, is_new, key_saved, status, self.ai.clone(), window, cx));
        let events = cx.subscribe(&editor, |v, _, ev: &EditorEvent, cx| match ev {
            EditorEvent::Save(c, key) => v.save_provider(c.clone(), key.clone(), cx),
            EditorEvent::Cancel => v.back(cx),
            EditorEvent::Remove(id) => v.remove_provider(id.clone(), cx),
        });
        self.page = Page::Provider { editor, _events: events };
        self.error = None;
        cx.notify();
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        self.page = Page::List;
        cx.notify();
    }

    /// Saves the key first: a provider whose key was lost is worse than a dialog that stays open.
    fn save_provider(&mut self, c: ProviderConfig, key: Option<ApiKey>, cx: &mut Context<Self>) {
        let Some(key) = key else { return self.provider_saved(c, false, cx) };
        let (keys, id) = (self.ai.keys.clone(), c.id.clone());
        let saved = cx.background_spawn(async move { keys.set(&id, &key) });
        cx.spawn(async move |v, cx| {
            let saved = saved.await;
            let _ = v.update(cx, |v, cx| match (saved, &v.page) {
                (Ok(()), _) => v.provider_saved(c, true, cx),
                (Err(e), Page::Provider { editor, .. }) => editor.update(cx, |editor, cx| editor.failed(e, cx)),
                (Err(e), _) => {
                    v.error = Some(e.into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn provider_saved(&mut self, c: ProviderConfig, with_key: bool, cx: &mut Context<Self>) {
        let is_agent = c.cli.is_some();
        self.change(
            |ai| {
                if with_key {
                    ai.saved_keys.insert(c.id.clone());
                }
                if ai.providers.is_empty() {
                    ai.summary_provider = Some(c.id.clone());
                }
                match ai.providers.iter_mut().find(|p| p.id == c.id) {
                    Some(p) => *p = c,
                    None => ai.providers.push(c),
                }
            },
            cx,
        );
        self.back(cx);
        if is_agent {
            self.check_agents(cx);
        }
    }

    fn remove_provider(&mut self, id: String, cx: &mut Context<Self>) {
        self.change(
            |ai| {
                ai.providers.retain(|p| p.id != id);
                ai.saved_keys.remove(&id);
                // Nothing takes its place by itself: that would send transcripts somewhere else.
                ai.summary_provider.take_if(|p| *p == id);
                // Questions go where summaries go again, as their picker then says,
                ai.ask_provider.take_if(|p| *p == id);
                // and help during meetings where questions go.
                ai.assist_provider.take_if(|p| *p == id);
                // Kept, a provider added later with this name would get every sentence unasked.
                ai.translation_provider.take_if(|p| *p == id);
            },
            cx,
        );
        self.back(cx);
        let keys = self.ai.keys.clone();
        let deleted = cx.background_spawn(async move { keys.delete(&id) });
        cx.spawn(async move |v, cx| {
            if let Err(e) = deleted.await {
                let _ = v.update(cx, |v, cx| {
                    v.error = Some(e.into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // ---- rendering ----

    /// The picker of the provider for a task that goes where another task goes (`same` says
    /// which) until one is chosen for it. `slot`: where the settings keep the chosen id, to show
    /// it and to save another.
    fn delegating_picker(id: &'static str, same: &'static str, slot: fn(&mut AiSettings) -> &mut Option<String>, ai: &mut AiSettings, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (this, chosen, choices) = (cx.entity().downgrade(), slot(ai).clone(), ai.providers.clone());
        let label = chosen.as_ref().and_then(|id| choices.iter().find(|p| p.id == *id)).map_or_else(|| tr(same).into(), choice_label);
        let picker = Button::new(id).outline().small().label(label).dropdown_caret(true).disabled(choices.is_empty()).dropdown_menu(move |mut menu, _, _| {
            let choose = |id: Option<String>| {
                let this = this.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    let id = id.clone();
                    let _ = this.update(cx, |v, cx| v.change(|ai| *slot(ai) = id, cx));
                }
            };
            menu = menu.item(PopupMenuItem::new(tr(same)).checked(chosen.is_none()).on_click(choose(None))).separator();
            for p in &choices {
                menu = menu.item(PopupMenuItem::new(choice_label(p)).checked(chosen.as_ref() == Some(&p.id)).on_click(choose(Some(p.id.clone()))));
            }
            menu
        });
        div().debug_selector(move || id.into()).child(picker)
    }

    fn ai_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut ai = self.settings(cx).clone();
        let chosen = ai.summary_provider().cloned();
        let label = chosen.as_ref().map_or_else(|| if ai.providers.is_empty() { tr("Add a provider below").into() } else { tr("Choose a provider").into() }, choice_label);
        let this = cx.entity().downgrade();
        let choices = ai.providers.clone();
        let current = ai.summary_provider.clone();
        let picker = Button::new("summary-provider").outline().small().label(label).dropdown_caret(true).disabled(choices.is_empty()).dropdown_menu(move |mut menu, _, _| {
            for p in &choices {
                let (this, id) = (this.clone(), p.id.clone());
                menu = menu.item(PopupMenuItem::new(choice_label(p)).checked(current.as_ref() == Some(&p.id)).on_click(move |_, _, cx| {
                    let id = id.clone();
                    let _ = this.update(cx, |v, cx| v.change(|ai| ai.summary_provider = Some(id), cx));
                }));
            }
            menu
        });
        let ask_picker = Self::delegating_picker("ask-provider", SAME_AS_SUMMARIES, |ai| &mut ai.ask_provider, &mut ai, cx);
        let assist_picker = Self::delegating_picker("assist-provider", SAME_AS_QUESTIONS, |ai| &mut ai.assist_provider, &mut ai, cx);
        let this = cx.entity().downgrade();
        let choices: Vec<ProviderConfig> = translators(&ai).into_iter().cloned().collect();
        let translating = ai.translation_provider().map(|p| p.id.clone());
        let translating_label = ai.translation_provider().map_or_else(|| tr(TRANSLATION_BY_MAC).into(), choice_label);
        let translation_picker =
            Button::new("translation-provider").outline().small().label(translating_label).dropdown_caret(true).disabled(choices.is_empty()).dropdown_menu(move |mut menu, _, _| {
                let choose = |id: Option<String>| {
                    let this = this.clone();
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        let id = id.clone();
                        let _ = this.update(cx, |v, cx| v.change(|ai| ai.translation_provider = id, cx));
                    }
                };
                menu = menu.item(PopupMenuItem::new(tr(TRANSLATION_BY_MAC)).checked(translating.is_none()).on_click(choose(None))).separator();
                for p in &choices {
                    menu = menu.item(PopupMenuItem::new(choice_label(p)).checked(translating.as_ref() == Some(&p.id)).on_click(choose(Some(p.id.clone()))));
                }
                menu
            });
        let automatic = match &chosen {
            Some(p) => trf!("Sends each transcript to {name}.", name = p.name),
            None => tr("Choose a provider first.").into(),
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(field(tr("Your name"), cx).child(column().child(Input::new(&self.user_name).small()).child(hint(tr("Used to find your tasks."), cx))))
            .child(field(tr("Summaries use"), cx).child(div().flex().child(picker)))
            .child(field(tr("Questions use"), cx).child(div().flex().child(ask_picker)))
            .child(field(tr("Assistant uses"), cx).child(column().child(div().flex().child(assist_picker)).child(hint(tr("For help while a meeting is going on."), cx))))
            .child(field(tr("Translation uses"), cx).child(column().child(div().flex().child(translation_picker)).child(hint(translation_note(&ai), cx))))
            .child(
                field(tr("Automatic"), cx).child(
                    column()
                        .child(
                            div().h_6().flex().items_center().child(Switch::new("auto-summarize")
                                .small()
                                .checked(ai.auto_summarize)
                                .label(tr("Summarize after each meeting"))
                                .on_click(cx.listener(|v, on: &bool, _, cx| {
                                    let on = *on;
                                    v.change(|ai| ai.auto_summarize = on, cx);
                                }))),
                        )
                        .child(hint(automatic, cx)),
                ),
            )
            .child(field(tr("Providers"), cx).child(self.provider_list(&ai, cx)))
            .into_any_element()
    }

    fn provider_list(&self, ai: &AiSettings, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = cx.theme();
        let (border, bar) = (t.border, t.muted.opacity(0.5));
        let mut rows: Vec<AnyElement> = Vec::new();
        for (title, agents) in [(tr("Subscription"), true), (tr("API key"), false)] {
            let group: Vec<_> = ai.providers.iter().filter(|p| p.cli.is_some() == agents).collect();
            if group.is_empty() {
                continue;
            }
            let title = div().px_3().py_1p5().bg(bar).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(cx.theme().muted_foreground).child(title);
            rows.push(title.into_any_element());
            for p in group {
                rows.push(self.provider_row(p, ai, cx).into_any_element());
            }
        }
        rows.push(div().px_3().py_2().flex().child(self.add_button(ai, cx)).into_any_element());
        div().flex().flex_col().rounded_lg().border_1().border_color(border).overflow_hidden().children(rows.into_iter().enumerate().map(|(i, r)| {
            div().when(i > 0, |d| d.border_t_1().border_color(border)).child(r)
        }))
    }

    /// What the provider's row says under its name.
    fn line(&self, p: &ProviderConfig, ai: &AiSettings) -> Line {
        match &p.cli {
            Some(c) => agent_line(c, self.agents.get(&c.agent).and_then(Option::as_ref)),
            None => api_line(p, ai.saved_keys.contains(&p.id)),
        }
    }

    fn provider_row(&self, p: &ProviderConfig, ai: &AiSettings, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let line = self.line(p, ai);
        let config = p.clone();
        let t = cx.theme();
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().text_sm().truncate().child(p.name.clone()))
                    .child(div().text_xs().text_color(if line.warn { t.warning } else { t.muted_foreground }).child(line.text)),
            )
            .when_some(line.install, |d, url| {
                d.child(Button::new(SharedString::from(format!("install-{}", p.id))).outline().small().label(tr("Install…")).on_click(move |_, _, cx| cx.open_url(url)))
            })
            .when(line.recheck, |d| {
                d.child(Button::new(SharedString::from(format!("check-{}", p.id))).outline().small().label(tr("Check again")).on_click(cx.listener(|v, _, _, cx| v.check_agents(cx))))
            })
            .child(
                Button::new(SharedString::from(format!("edit-{}", p.id)))
                    .outline()
                    .small()
                    .label(tr("Edit"))
                    .on_click(cx.listener(move |v, _, window, cx| v.edit(config.clone(), false, window, cx))),
            )
    }

    fn add_button(&self, ai: &AiSettings, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity().downgrade();
        let agents: Vec<_> = specs()
            .iter()
            .map(|s| {
                let added = s.id != AgentId::Custom && ai.providers.iter().any(|p| p.cli.as_ref().is_some_and(|c| c.agent == s.id));
                // While it is still being asked, it counts as installed.
                let missing = matches!(self.agents.get(&s.id), Some(Some(AgentStatus { program: None, .. })));
                (s, added, missing)
            })
            .collect();
        Button::new("add-provider").outline().small().icon(IconName::Plus).label(tr("Add")).dropdown_caret(true).dropdown_menu(move |mut menu, _, _| {
            menu = menu.label(tr("Subscription"));
            for (s, added, missing) in &agents {
                let (this, id) = (this.clone(), s.id);
                menu = if *missing && !*added {
                    menu.item(PopupMenuItem::link(trf!("Install {name}…", name = s.label), s.install_url))
                } else {
                    let label = if s.id == AgentId::Custom { tr("Custom command…") } else { s.label };
                    menu.item(PopupMenuItem::new(label).disabled(*added).on_click(move |_, window, cx| {
                        let _ = this.update(cx, |v, cx| v.add_agent(id, window, cx));
                    }))
                };
            }
            let is_local = |p: &ProviderConfig| matches!(p.id.as_str(), "ollama" | "lmstudio");
            for (title, local) in [(tr("API key"), false), (tr("On this Mac"), true)] {
                menu = menu.separator().label(title);
                for p in presets().into_iter().filter(|p| is_local(p) == local) {
                    let this = this.clone();
                    let label = if p.id == "custom" { tr("OpenAI-compatible…").into() } else { p.name.clone() };
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ = this.update(cx, |v, cx| v.add_preset(&p, window, cx));
                    }));
                }
            }
            menu
        })
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.page {
            Page::Provider { editor, .. } => editor.clone().into_any_element(),
            Page::Template { editor, .. } => editor.clone().into_any_element(),
            Page::List => {
                let list = match self.tab {
                    Tab::General => self.general_tab(cx),
                    Tab::Ai => self.ai_tab(cx),
                    Tab::Templates => self.templates_tab(cx),
                    Tab::Mcp => self.mcp_tab(cx),
                };
                let tabs = TabBar::new("settings-tabs")
                    .segmented()
                    .small()
                    .selected_index(Tab::ALL.iter().position(|t| *t == self.tab).unwrap_or(0))
                    .children(Tab::ALL.map(Tab::title))
                    .on_click(cx.listener(|v, ix: &usize, _, cx| v.show(Tab::ALL[(*ix).min(Tab::ALL.len() - 1)], cx)));
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().flex().justify_center().py_2p5().border_b_1().border_color(cx.theme().border).child(tabs))
                    .child(
                        div().id("settings-list").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.scroll).px_5().py_4().child(list).when_some(self.error.clone(), |d, e| {
                            d.child(div().pt_3().text_sm().text_color(cx.theme().danger).child(e))
                        }),
                    )
                    .into_any_element()
            }
        };
        div().size_full().bg(cx.theme().background).text_color(cx.theme().foreground).child(content)
    }
}

// ---- shared pieces ----

/// A form row: the label on the left; the caller adds what is on the right.
fn field(label: impl Into<SharedString>, cx: &App) -> Field {
    Field { label: label.into(), color: cx.theme().muted_foreground }
}

struct Field {
    label: SharedString,
    color: Hsla,
}

impl Field {
    fn child(self, content: impl IntoElement) -> Div {
        div()
            .flex()
            .items_start()
            .gap_3()
            .child(div().w(px(110.0)).flex_none().pt_0p5().text_right().text_sm().text_color(self.color).child(self.label))
            .child(div().flex_1().min_w_0().child(content))
    }
}

fn column() -> Div {
    div().flex().flex_col().gap_1()
}

fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_xs().text_color(cx.theme().muted_foreground).child(text.into())
}

/// An editor page: a title, the form, and its buttons at the bottom.
fn editor_page(title: impl Into<SharedString>, form: impl IntoElement, buttons: impl IntoElement, cx: &App) -> Div {
    let t = cx.theme();
    div()
        .size_full()
        .flex()
        .flex_col()
        .child(div().px_5().py_3().border_b_1().border_color(t.border).font_weight(FontWeight::SEMIBOLD).child(title.into()))
        .child(div().id("settings-form").flex_1().min_h_0().overflow_y_scroll().px_5().py_4().child(form))
        .child(div().px_5().py_3().border_t_1().border_color(t.border).child(buttons))
}

#[cfg(test)]
mod tests;
