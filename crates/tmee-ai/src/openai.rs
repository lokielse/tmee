//! OpenAI's chat completions, which Gemini, Azure, OpenRouter and local servers speak too.

use reqwest::redirect::Policy;
use reqwest::{Client, RequestBuilder, Response};
use serde::Deserialize;
use serde_json::json;

use crate::failure::{CONNECT_TIMEOUT, READ_TIMEOUT, Reported, run};
use crate::provider::{Endpoint, ProviderKind, is_loopback};
use crate::sse::Decoder;
use crate::{AiError, Cancel, Completion, Request, TextModel};

pub(crate) struct OpenAi(pub Endpoint);

impl TextModel for OpenAi {
    fn name(&self) -> String {
        self.0.name.clone()
    }

    fn generate(&self, req: &Request, cancel: &Cancel, on_text: &mut dyn FnMut(&str)) -> Result<Completion, AiError> {
        run(cancel, self.0.chat(req, on_text))
    }
}

pub(crate) fn models(e: &Endpoint) -> Result<Vec<String>, AiError> {
    #[derive(Deserialize)]
    struct List {
        data: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
    }
    run(&Cancel::default(), async {
        let r = e.send(e.client()?.get(format!("{}/models", e.base_url))).await?.map_err(|r| e.reported(&r))?;
        let body = tokio::time::timeout(READ_TIMEOUT, r.bytes()).await.map_err(|_| e.timed_out())?.map_err(|_| e.broken_off())?;
        let list: List = serde_json::from_slice(&body).map_err(|_| AiError::Failed(format!("{} did not send a list of models. Type the model's name.", e.name)))?;
        // Gemini lists "models/gemini-…" and accepts the short name.
        Ok(list.data.into_iter().map(|m| m.id.strip_prefix("models/").map(String::from).unwrap_or(m.id)).collect())
    })
}

#[derive(Deserialize)]
struct Chunk {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<Usage>,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Option<Delta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    refusal: Option<String>,
}

#[derive(Deserialize)]
struct Usage {
    #[serde(default)]
    prompt_tokens: Option<u64>,
}

impl Endpoint {
    fn client(&self) -> Result<Client, AiError> {
        let mut b = Client::builder().redirect(Policy::none()).connect_timeout(CONNECT_TIMEOUT);
        if is_loopback(&self.base_url) {
            b = b.no_proxy();
        }
        b.build().map_err(|e| AiError::Failed(format!("Could not start the request: {e}")))
    }

    /// Sends it. The inner error is what the server had to say against it.
    async fn send(&self, mut r: RequestBuilder) -> Result<Result<Response, Reported>, AiError> {
        if let Some(key) = &self.key {
            r = if self.kind == ProviderKind::AzureOpenAi { r.header("api-key", key.expose()) } else { r.bearer_auth(key.expose()) };
        }
        let r = tokio::time::timeout(self.first_byte_timeout(), r.send()).await.map_err(|_| self.timed_out())?;
        let r = r.map_err(|e| match e {
            e if e.is_builder() => AiError::Auth(format!("The API key of {} has characters that cannot be sent. Enter it again in Settings.", self.name)),
            e if e.is_connect() || e.is_timeout() => self.unreachable(),
            _ => self.broken_off(),
        })?;
        let status = r.status();
        if status.is_redirection() {
            return Err(self.redirected(r.headers().get("location").and_then(|l| l.to_str().ok())));
        }
        if status.is_success() {
            return Ok(Ok(r));
        }
        let body = tokio::time::timeout(CONNECT_TIMEOUT, r.text()).await.ok().and_then(Result::ok).unwrap_or_default();
        Ok(Err(Reported::from_body(status.as_u16(), &body)))
    }

    async fn chat(&self, req: &Request, on_text: &mut dyn FnMut(&str)) -> Result<Completion, AiError> {
        let client = self.client()?;
        let mut limit = match self.kind {
            ProviderKind::OpenAi | ProviderKind::AzureOpenAi => "max_completion_tokens",
            _ => "max_tokens",
        };
        let (mut swapped, mut usage) = (false, true);
        let mut response = loop {
            let mut body = json!({
                "model": self.model,
                "messages": [{"role": "system", "content": req.system}, {"role": "user", "content": req.user}],
                "stream": true,
            });
            body[limit] = req.max_output_tokens.into();
            if usage {
                body["stream_options"] = json!({"include_usage": true});
            }
            let r = client.post(format!("{}/chat/completions", self.base_url)).header("content-type", "application/json").body(body.to_string());
            match self.send(r).await? {
                Ok(r) => break r,
                // Older servers and gateways do not know all fields. Each is given up once.
                Err(e) if usage && e.names("stream_options") => usage = false,
                Err(e) if !swapped && (e.names("max_completion_tokens") || e.names("max_tokens")) => {
                    swapped = true;
                    limit = if limit == "max_tokens" { "max_completion_tokens" } else { "max_tokens" };
                }
                Err(e) => return Err(self.reported(&e)),
            }
        };

        let mut decoder = Decoder::default();
        let mut answer = Answer::default();
        let mut wait = self.first_byte_timeout();
        while !answer.done {
            let bytes = tokio::time::timeout(wait, response.chunk()).await.map_err(|_| self.timed_out())?.map_err(|_| self.broken_off())?;
            wait = READ_TIMEOUT;
            let Some(bytes) = bytes else {
                for data in decoder.finish() {
                    answer.read(self, &data, on_text)?;
                }
                break;
            };
            for data in decoder.push(&bytes) {
                answer.read(self, &data, on_text)?;
            }
        }
        answer.complete(self, req)
    }
}

#[derive(Default)]
struct Answer {
    text: String,
    model: String,
    finish: Option<String>,
    prompt_tokens: u64,
    refused: bool,
    /// The server sent `[DONE]`.
    done: bool,
}

impl Answer {
    fn read(&mut self, e: &Endpoint, data: &str, on_text: &mut dyn FnMut(&str)) -> Result<(), AiError> {
        if data.trim() == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let Ok(chunk) = serde_json::from_str::<Chunk>(data) else { return Ok(()) };
        if chunk.error.is_some_and(|e| !e.is_null()) {
            return Err(e.reported(&Reported::from_body(0, data)));
        }
        if let Some(m) = chunk.model.filter(|m| !m.is_empty()) {
            self.model = m;
        }
        if let Some(n) = chunk.usage.and_then(|u| u.prompt_tokens) {
            self.prompt_tokens = n;
        }
        let Some(choice) = chunk.choices.into_iter().next() else { return Ok(()) };
        if let Some(delta) = choice.delta {
            self.refused |= delta.refusal.is_some_and(|r| !r.is_empty());
            if let Some(t) = delta.content.filter(|t| !t.is_empty()) {
                on_text(&t);
                self.text += &t;
            }
        }
        self.finish = choice.finish_reason.or(self.finish.take());
        Ok(())
    }

    fn complete(self, e: &Endpoint, req: &Request) -> Result<Completion, AiError> {
        let prompt = (req.system.chars().count() + req.user.chars().count()) as u64;
        match self.finish.as_deref() {
            None if !self.done => return Err(e.broken_off()),
            Some("content_filter") => return Err(e.refused()),
            _ if self.refused => return Err(e.refused()),
            // Local servers drop the start of a prompt that does not fit, without an error.
            _ if self.prompt_tokens > 0 && self.prompt_tokens < prompt / 8 => {
                return Err(AiError::TooLong(
                    "The model read only part of this meeting. Choose a model with a larger context, or raise the context length in Ollama or LM Studio.".into(),
                ));
            }
            Some("length") => return Err(e.cut()),
            _ => {}
        }
        e.completed(self.text, self.model)
    }
}
