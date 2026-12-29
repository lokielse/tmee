//! One provider: what its row says, and its editor.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tmee_ai::cli::{AgentId, AgentModel, AgentStatus, CliConfig, SignIn, spec};
use tmee_ai::{ApiKey, Cancel, ProviderConfig, ProviderKind, default_base_url, normalize_base_url, sends_key_in_clear};

use super::{column, editor_page, field, hint};
use crate::ai::{Ai, host, try_out};
use crate::l10n::tr;

/// The small text under a provider's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Line {
    pub text: SharedString,
    pub warn: bool,
    /// The user has to do something outside Tmee: offer to look again.
    pub recheck: bool,
    /// Where to get the agent, when it is missing.
    pub install: Option<&'static str>,
}

fn capitalized(s: &str) -> String {
    let mut chars = s.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// "Pro plan", or whose plan it is when the agent does not say which.
fn plan_label(agent: AgentId, plan: Option<&str>) -> String {
    trf!("{name} plan", name = plan.map_or_else(|| spec(agent).account.into(), capitalized))
}

/// The model as people call it: "sonnet" is "Sonnet".
fn model_label(model: &str) -> String {
    if model.contains(['-', '.', '/', ':']) { model.into() } else { capitalized(model) }
}

/// `status`: `None` while the agent is asked.
pub(super) fn agent_line(c: &CliConfig, status: Option<&AgentStatus>) -> Line {
    let fine = |text: String| Line { text: text.into(), warn: false, recheck: false, install: None };
    let warn = |text: String| Line { text: text.into(), warn: true, recheck: true, install: None };
    if c.agent == AgentId::Custom {
        return fine(c.custom_command.clone().unwrap_or_default());
    }
    let s = spec(c.agent);
    let with_model = |text: String| if c.model.is_empty() { text } else { format!("{text} · {}", model_label(&c.model)) };
    match status {
        None => fine(tr("Checking…").into()),
        Some(AgentStatus { program: None, .. }) => Line { install: Some(s.install_url), ..warn(tr("Not installed").into()) },
        Some(AgentStatus { sign_in, .. }) => match sign_in {
            SignIn::Subscription { plan } => fine(with_model(plan_label(c.agent, plan.as_deref()))),
            SignIn::ApiBilling => warn(tr("Signed in with an API key. Usage is billed to that account, not to a plan.").into()),
            SignIn::SignedOut => warn(trf!("Not signed in. Run “{command}” in Terminal.", command = s.sign_in_command)),
            SignIn::Unknown => fine(with_model(tr("Installed").into())),
        },
    }
}

pub(super) fn api_line(p: &ProviderConfig, key_saved: bool) -> Line {
    let (host, is_local) = host(&p.base_url);
    let place = if key_saved { tr("Key saved in Keychain").into() } else if is_local { trf!("{host} · on this Mac", host = host) } else { trf!("{host} · no key", host = host) };
    Line { text: format!("{} · {place}", p.model).into(), warn: false, recheck: false, install: None }
}

/// "Claude Code · Sonnet"
pub(super) fn choice_label(p: &ProviderConfig) -> SharedString {
    let model = p.cli.as_ref().map_or_else(|| p.model.clone(), |c| model_label(&c.model));
    if model.is_empty() { p.name.clone().into() } else { format!("{} · {model}", p.name).into() }
}

#[allow(clippy::large_enum_variant)] // Emitted once per click.
pub(super) enum EditorEvent {
    /// With the key, if one was typed.
    Save(ProviderConfig, Option<ApiKey>),
    Cancel,
    Remove(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Trial {
    None,
    Running,
    Works,
    Failed(SharedString),
}

enum Models {
    Unknown,
    Loading,
    Listed(Vec<AgentModel>),
}

pub(super) struct ProviderEditor {
    /// The saved values, or the preset's; the fields hold what the user makes of them.
    config: ProviderConfig,
    is_new: bool,
    pub(super) key_saved: bool,
    status: Option<AgentStatus>,
    ai: Ai,
    pub(super) name: Entity<InputState>,
    pub(super) base_url: Entity<InputState>,
    pub(super) key: Entity<InputState>,
    pub(super) model: Entity<InputState>,
    program: Entity<InputState>,
    pub(super) command: Entity<InputState>,
    models: Models,
    advanced: bool,
    pub(super) trial: Trial,
    /// Counts the changes: an answer to older settings is not shown.
    generation: u64,
    cancel: Cancel,
    pub(super) error: Option<SharedString>,
    saving: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EditorEvent> for ProviderEditor {}

impl Drop for ProviderEditor {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl ProviderEditor {
    pub fn new(config: ProviderConfig, is_new: bool, key_saved: bool, status: Option<AgentStatus>, ai: Ai, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cli = config.cli.clone().unwrap_or_else(|| CliConfig::new(AgentId::Custom));
        let base_url = if config.cli.is_some() { cli.base_url.clone().unwrap_or_default() } else { config.base_url.clone() };
        let url_example = match config.kind {
            ProviderKind::AzureOpenAi => "https://<resource>.openai.azure.com/openai/v1",
            ProviderKind::Cli => tr("Default"),
            _ => default_base_url(&config).unwrap_or("https://example.com/v1"),
        };
        let mut input = |value: String, placeholder: &str| {
            let placeholder = placeholder.to_owned();
            cx.new(|cx| InputState::new(window, cx).default_value(value).placeholder(placeholder))
        };
        let name = input(config.name.clone(), "");
        let base_url = input(base_url, url_example);
        let model = input(config.model.clone(), if config.kind == ProviderKind::AzureOpenAi { tr("Deployment name") } else { tr("Model name") });
        let program = input(cli.program.clone().unwrap_or_default(), tr("Found automatically"));
        let command = input(cli.custom_command.clone().unwrap_or_default(), "my-agent --print");
        // Never filled in: the saved key is not read back.
        let key_hint = if key_saved { tr("Saved in Keychain") } else { tr("Paste your key") };
        let key = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(key_hint));
        let subscriptions = [&name, &base_url, &key, &model, &program, &command]
            .map(|i| {
                cx.subscribe(i, |v: &mut Self, _, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        v.changed(cx);
                    }
                })
            })
            .into();
        let mut v = ProviderEditor {
            config,
            is_new,
            key_saved,
            status,
            ai,
            name,
            base_url,
            key,
            model,
            program,
            command,
            models: Models::Unknown,
            advanced: false,
            trial: Trial::None,
            generation: 0,
            cancel: Cancel::default(),
            error: None,
            saving: false,
            _subscriptions: subscriptions,
        };
        if v.agent().is_some_and(|a| a != AgentId::Custom) {
            v.load_models(cx);
        }
        v
    }

    fn agent(&self) -> Option<AgentId> {
        self.config.cli.as_ref().map(|c| c.agent)
    }

    /// The fields that this provider has none of, e.g. a key for a subscription.
    #[cfg(test)]
    pub fn has_key_field(&self) -> bool {
        self.agent().is_none()
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.cancel.cancel();
        self.trial = Trial::None;
        self.error = None;
        cx.notify();
    }

    /// The provider as the fields describe it.
    pub fn draft(&self, cx: &App) -> ProviderConfig {
        let text = |i: &Entity<InputState>| i.read(cx).value().trim().to_owned();
        let optional = |i: &Entity<InputState>| Some(text(i)).filter(|t| !t.is_empty());
        let mut c = self.config.clone();
        c.name = optional(&self.name).unwrap_or_else(|| self.config.name.clone());
        match &mut c.cli {
            Some(cli) => {
                cli.program = optional(&self.program);
                cli.base_url = optional(&self.base_url);
                cli.custom_command = optional(&self.command);
            }
            None => {
                c.base_url = text(&self.base_url);
                c.model = text(&self.model);
            }
        }
        c
    }

    fn typed_key(&self, cx: &App) -> Option<ApiKey> {
        Some(ApiKey::new(self.key.read(cx).value())).filter(|k| !k.is_empty())
    }

    /// The draft with a clean base URL, or what is missing. Asks nobody.
    fn checked(&self, cx: &App) -> Result<ProviderConfig, SharedString> {
        let mut c = self.draft(cx);
        // The saved key is not read for this; that it exists is enough.
        let key = self.typed_key(cx).or_else(|| self.key_saved.then(|| ApiKey::new("saved")));
        let sentence = |e: tmee_ai::AiError| SharedString::from(e.to_string().replace(tr(" in Settings."), tr(".")));
        match &mut c.cli {
            Some(cli) => {
                if cli.agent == AgentId::Custom && cli.custom_command.is_none() {
                    return Err(tr("Enter the command to run.").into());
                }
                if let Some(url) = &mut cli.base_url {
                    let kind = if cli.agent == AgentId::Claude { ProviderKind::Anthropic } else { ProviderKind::OpenAi };
                    *url = normalize_base_url(kind, url).map_err(sentence)?;
                }
            }
            None => {
                if c.base_url.is_empty() {
                    c.base_url = default_base_url(&c).unwrap_or_default().into();
                } else {
                    c.base_url = normalize_base_url(c.kind, &c.base_url).map_err(sentence)?;
                }
                tmee_ai::build(&c, key).map_err(sentence)?;
            }
        }
        Ok(c)
    }

    pub fn save(&mut self, cx: &mut Context<Self>) {
        match self.checked(cx) {
            Ok(c) => {
                self.saving = true;
                let key = if c.cli.is_none() { self.typed_key(cx) } else { None };
                cx.emit(EditorEvent::Save(c, key));
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    pub fn failed(&mut self, e: String, cx: &mut Context<Self>) {
        self.saving = false;
        self.error = Some(e.into());
        cx.notify();
    }

    /// Asks the provider for one word with what is in the fields now.
    pub fn try_out(&mut self, cx: &mut Context<Self>) {
        let c = match self.checked(cx) {
            Ok(c) => c,
            Err(e) => {
                self.trial = Trial::Failed(e);
                return cx.notify();
            }
        };
        self.cancel.cancel();
        self.cancel = Cancel::default();
        self.trial = Trial::Running;
        cx.notify();
        let (ai, key, cancel, generation) = (self.ai.clone(), self.typed_key(cx), self.cancel.clone(), self.generation);
        let result = cx.background_spawn(async move {
            let model = match key.filter(|_| c.cli.is_none()) {
                Some(key) => ai.backend.build(&c, Some(key)),
                None => ai.model(&c),
            };
            try_out(&*model?, &cancel)
        });
        cx.spawn(async move |v, cx| {
            let result = result.await;
            let _ = v.update(cx, |v, cx| {
                if v.generation == generation && v.trial == Trial::Running {
                    v.trial = match result {
                        Ok(()) => Trial::Works,
                        Err(e) => Trial::Failed(e.to_string().into()),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn load_models(&mut self, cx: &mut Context<Self>) {
        let c = self.draft(cx);
        let (ai, key) = (self.ai.clone(), self.typed_key(cx));
        self.models = Models::Loading;
        self.error = None;
        cx.notify();
        let listed = cx.background_spawn(async move {
            if let Some(cli) = &c.cli {
                return Ok(ai.backend.agent_models(cli));
            }
            let key = match key {
                Some(k) => Some(k),
                None => ai.key(&c)?,
            };
            let ids = ai.backend.list_models(&c, key.as_ref())?;
            Ok(ids.into_iter().map(|id| AgentModel { label: id.clone(), id, is_default: false, efforts: Vec::new() }).collect())
        });
        cx.spawn(async move |v, cx| {
            let listed: Result<Vec<AgentModel>, tmee_ai::AiError> = listed.await;
            let _ = v.update(cx, |v, cx| {
                v.models = match listed {
                    Ok(m) => Models::Listed(m),
                    Err(e) => {
                        v.error = Some(e.to_string().into());
                        Models::Unknown
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub fn use_default_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = default_base_url(&self.config).unwrap_or_default();
        self.base_url.update(cx, |i, cx| i.set_value(url, window, cx));
        self.changed(cx);
    }

    fn set_cli(&mut self, f: impl FnOnce(&mut CliConfig), cx: &mut Context<Self>) {
        if let Some(cli) = &mut self.config.cli {
            f(cli);
        }
        self.changed(cx);
    }

    // ---- rendering ----

    fn url_field(&self, cx: &mut Context<Self>) -> Div {
        let url = self.base_url.read(cx).value();
        let default = default_base_url(&self.config);
        let is_changed = default.is_some_and(|d| !url.trim().is_empty() && url.trim().trim_end_matches('/') != d);
        let agent = self.agent();
        field(tr("Base URL"), cx).child(
            column()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.base_url).small()))
                        .when(is_changed, |d| {
                            d.child(Button::new("default-url").ghost().small().label(tr("Use default")).on_click(cx.listener(|v, _, window, cx| v.use_default_url(window, cx))))
                        }),
                )
                .when(sends_key_in_clear(&url), |d| {
                    d.child(div().text_xs().text_color(cx.theme().warning).child(tr("Not encrypted: others on the network could read your key and your transcripts. Use https if you can.")))
                })
                .when(agent.is_some(), |d| d.child(hint(tr("Your sign-in is sent to this address."), cx))),
        )
    }

    fn api_form(&self, cx: &mut Context<Self>) -> Div {
        let this = cx.entity().downgrade();
        let models = match &self.models {
            Models::Listed(m) if !m.is_empty() => {
                let ids: Vec<SharedString> = m.iter().map(|m| m.id.clone().into()).collect();
                let current = self.model.read(cx).value();
                Button::new("models").outline().small().label(tr("Choose")).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
                    let mut menu = menu.scrollable(true).max_h(px(320.0));
                    for id in &ids {
                        let (this, value) = (this.clone(), id.clone());
                        menu = menu.item(PopupMenuItem::new(id.clone()).checked(*id == current).on_click(move |_, window, cx| {
                            let _ = this.update(cx, |v, cx| {
                                v.model.update(cx, |i, cx| i.set_value(value.clone(), window, cx));
                                v.changed(cx);
                            });
                        }));
                    }
                    menu
                })
                .into_any_element()
            }
            models => {
                let label = match models {
                    Models::Listed(_) => tr("No models found"),
                    Models::Loading => tr("Loading…"),
                    Models::Unknown => tr("Load models"),
                };
                let button = Button::new("load-models").outline().small().label(label);
                button.loading(matches!(models, Models::Loading)).on_click(cx.listener(|v, _, _, cx| v.load_models(cx))).into_any_element()
            }
        };
        let is_local = matches!(self.config.id.as_str(), "ollama" | "lmstudio");
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(field(tr("Name"), cx).child(Input::new(&self.name).small()))
            .child(self.url_field(cx))
            .child(field(tr("API key"), cx).child(column().child(Input::new(&self.key).small().mask_toggle()).child(hint(
                if is_local { tr("Not needed for a server on this Mac. If you enter one, it is kept in the macOS Keychain.") } else { tr("Kept in the macOS Keychain, nowhere else.") },
                cx,
            ))))
            .child(field(tr("Model"), cx).child(div().flex().items_center().gap_2().child(div().flex_1().child(Input::new(&self.model).small())).child(models)))
    }

    fn account(&self, agent: AgentId, cx: &mut Context<Self>) -> Div {
        let s = spec(agent);
        let line = match &self.status {
            Some(st) => agent_line(&CliConfig { model: String::new(), ..CliConfig::new(agent) }, Some(st)),
            None => Line { text: trf!("Uses your {account} plan", account = s.account).into(), warn: false, recheck: false, install: None },
        };
        let signed_out = matches!(&self.status, Some(AgentStatus { sign_in: SignIn::SignedOut, .. }));
        let billed = matches!(&self.status, Some(AgentStatus { sign_in: SignIn::ApiBilling, .. }));
        field(tr("Account"), cx).child(
            column()
                .pt_0p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_sm()
                        .when(line.warn, |d| d.text_color(cx.theme().warning))
                        .child(line.text)
                        .when(signed_out, |d| d.child(Clipboard::new("copy-sign-in").value(s.sign_in_command))),
                )
                .when(!billed, |d| d.child(hint(tr("Uses your plan's limits, not API credits."), cx)))
                .when(agent == AgentId::Cursor, |d| d.child(hint(tr("Runs in its read-only mode, in which it can still read files on this Mac."), cx))),
        )
    }

    fn agent_form(&self, agent: AgentId, cx: &mut Context<Self>) -> Div {
        let form = div().flex().flex_col().gap_4();
        let Some(cli) = self.config.cli.clone() else { return form };
        if agent == AgentId::Custom {
            return form.child(field(tr("Name"), cx).child(Input::new(&self.name).small())).child(field(tr("Command"), cx).child(
                column()
                    .child(Input::new(&self.command).small())
                    .child(hint(tr("Gets the prompt on stdin and answers on stdout. It runs in an empty folder, not in a shell."), cx)),
            ));
        }
        let listed: Vec<AgentModel> = if let Models::Listed(m) = &self.models { m.clone() } else { Vec::new() };
        let loading = matches!(self.models, Models::Loading);
        let current = listed.iter().find(|m| m.id == cli.model).cloned();
        let label = match (&current, cli.model.as_str()) {
            (Some(m), _) => m.label.clone(),
            (None, "") => trf!("{agent}'s default", agent = spec(agent).label),
            (None, id) => model_label(id),
        };
        let this = cx.entity().downgrade();
        let (chosen, models) = (cli.model.clone(), listed);
        let default_label = trf!("{agent}'s default", agent = spec(agent).label);
        let model = Button::new("agent-model").outline().small().label(label).loading(loading).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            let mut menu = menu.scrollable(true).max_h(px(320.0));
            let ids = std::iter::once((String::new(), default_label.clone())).chain(models.iter().map(|m| (m.id.clone(), m.label.clone())));
            for (id, label) in ids {
                let this = this.clone();
                menu = menu.item(PopupMenuItem::new(label).checked(id == chosen).on_click(move |_, _, cx| {
                    let id = id.clone();
                    let _ = this.update(cx, |v, cx| {
                        v.set_cli(
                            |c| {
                                c.model = id;
                                // Not every model has the same levels.
                                c.effort = None;
                            },
                            cx,
                        )
                    });
                }));
            }
            menu
        });
        let efforts = current.map(|m| m.efforts).unwrap_or_default();
        let this = cx.entity().downgrade();
        let has_efforts = !efforts.is_empty();
        let chosen = cli.effort.clone();
        let effort = Button::new("agent-effort")
            .outline()
            .small()
            .label(chosen.as_deref().map_or_else(|| tr("Default").into(), capitalized))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for level in std::iter::once(None).chain(efforts.iter().cloned().map(Some)) {
                    let this = this.clone();
                    let label = level.as_deref().map_or_else(|| tr("Default").into(), capitalized);
                    menu = menu.item(PopupMenuItem::new(label).checked(level == chosen).on_click(move |_, _, cx| {
                        let level = level.clone();
                        let _ = this.update(cx, |v, cx| v.set_cli(|c| c.effort = level, cx));
                    }));
                }
                menu
            });
        form.child(self.account(agent, cx))
            .child(field(tr("Model"), cx).child(div().flex().child(model)))
            .when(has_efforts, |d| d.child(field(tr("Effort"), cx).child(div().flex().child(effort))))
            .child(
                field("", cx).child(
                    div().flex().child(
                        Button::new("advanced")
                            .ghost()
                            .small()
                            .icon(if self.advanced { IconName::ChevronDown } else { IconName::ChevronRight })
                            .label(tr("Advanced"))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.advanced = !v.advanced;
                                cx.notify();
                            })),
                    ),
                ),
            )
            .when(self.advanced, |d| {
                let d = d.child(field(tr("Program"), cx).child(
                    column().child(Input::new(&self.program).small()).child(hint(trf!("Only if Tmee doesn't find “{program}” by itself.", program = spec(agent).binary), cx)),
                ));
                if spec(agent).takes_base_url() { d.child(self.url_field(cx)) } else { d }
            })
    }

    fn buttons(&self, cx: &mut Context<Self>) -> Div {
        let id = self.config.id.clone();
        let t = cx.theme();
        let (trial, color) = match &self.trial {
            _ if self.error.is_some() => (self.error.clone(), t.danger),
            Trial::None => (None, t.muted_foreground),
            Trial::Running => (Some(tr("Asking for one word…").into()), t.muted_foreground),
            Trial::Works => (Some(tr("Works").into()), t.success),
            Trial::Failed(e) => (Some(e.clone()), t.danger),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(trial, |d, text| d.child(div().text_sm().text_color(color).child(text)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(!self.is_new, |d| {
                        d.child(Button::new("remove").outline().danger().small().label(tr("Remove")).on_click(cx.listener(move |_, _, _, cx| cx.emit(EditorEvent::Remove(id.clone())))))
                    })
                    .child(div().flex_1())
                    .child(
                        Button::new("test")
                            .outline()
                            .small()
                            .label(tr("Test"))
                            .loading(self.trial == Trial::Running)
                            .tooltip(tr("Asks for a one-word answer"))
                            .on_click(cx.listener(|v, _, _, cx| v.try_out(cx))),
                    )
                    .child(Button::new("cancel").outline().small().label(tr("Cancel")).on_click(cx.listener(|_, _, _, cx| cx.emit(EditorEvent::Cancel))))
                    .child(
                        Button::new("done")
                            .primary()
                            .small()
                            .label(if self.is_new { tr("Add") } else { tr("Done") })
                            .disabled(self.saving)
                            .on_click(cx.listener(|v, _, _, cx| v.save(cx))),
                    ),
            )
    }
}

impl Render for ProviderEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = match self.agent() {
            Some(agent) => self.agent_form(agent, cx),
            None => self.api_form(cx),
        };
        let buttons = self.buttons(cx);
        editor_page(self.config.name.clone(), form, buttons, cx)
    }
}
