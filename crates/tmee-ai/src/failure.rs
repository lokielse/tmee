//! Running a request, and turning what went wrong into a sentence for the user.

use std::future::Future;
use std::time::Duration;

use reqwest::Url;

use crate::provider::{Endpoint, ProviderKind, is_loopback};
use crate::{AiError, Cancel};
use tmee_l10n::tr;

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The longest silence of a server that is answering.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(120);
/// A model on this Mac may first have to be loaded and read a long transcript, all in silence.
const LOCAL_FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(600);

/// Runs a request to its end on this thread, or until it is cancelled.
pub(crate) fn run<T>(cancel: &Cancel, work: impl Future<Output = Result<T, AiError>>) -> Result<T, AiError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| AiError::Failed(trf!("Could not start the request: {error}", error = e)))?;
    let r = rt.block_on(async {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(AiError::Cancelled),
            r = work => r,
        }
    });
    // Dropping it would wait for a DNS lookup that is still running.
    rt.shutdown_background();
    r
}

/// An error a server reported.
#[derive(Debug, Default)]
pub(crate) struct Reported {
    /// 0 inside a stream that started well.
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl Reported {
    /// Reads `{"error": {"message", "code" | "type"}}`, also in a list, and `{"error": "…"}`.
    pub fn from_body(status: u16, body: &str) -> Self {
        let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        let v = v.get(0).unwrap_or(&v);
        let e = v.get("error").unwrap_or(v);
        let text = |v: Option<&serde_json::Value>| match v {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            _ => String::new(),
        };
        let code = Some(text(e.get("code"))).filter(|c| !c.is_empty()).unwrap_or_else(|| text(e.get("type")));
        Reported { status, code, message: if e.is_string() { text(Some(e)) } else { text(e.get("message")) } }
    }

    pub fn names(&self, what: &str) -> bool {
        matches!(self.status, 400 | 422) && self.message.contains(what)
    }
}

impl Endpoint {
    pub fn first_byte_timeout(&self) -> Duration {
        if is_loopback(&self.base_url) { LOCAL_FIRST_BYTE_TIMEOUT } else { READ_TIMEOUT }
    }

    pub fn reported(&self, r: &Reported) -> AiError {
        let name = &self.name;
        let status = if r.status == 0 { r.code.parse().unwrap_or(0) } else { r.status };
        let lower = r.message.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| lower.contains(w) || r.code.eq_ignore_ascii_case(w));
        // What the server said, without the key and not longer than a sentence or two.
        let mut said = r.message.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(key) = &self.key {
            said = said.replace(key.expose(), "…");
        }
        if said.chars().count() > 300 {
            said = said.chars().take(300).chain(['…']).collect();
        }
        let said = if said.is_empty() { String::new() } else { trf!(" It said: {said}", said = said) };

        if status == 401 || has(&["api key not valid", "invalid_api_key"]) {
            AiError::Auth(trf!("{name} did not accept the API key. Check it in Settings.", name = name))
        } else if status == 402 || has(&["insufficient_quota", "credit balance is too low"]) {
            AiError::Quota(trf!("Your {name} account has no credit left.", name = name))
        } else if has(&["context_length_exceeded", "context length", "context window", "maximum context", "prompt is too long", "request_too_large"]) || status == 413 {
            AiError::TooLong(trf!("This meeting is too long for {name}. Choose a model with a larger context.", name = self.model))
        } else if status == 429 {
            AiError::Quota(trf!("{name} is limiting your requests. Wait a minute, then try again.{said}", name = name, said = said))
        } else if has(&["model_not_found", "deploymentnotfound", "not a valid model"])
            || status == 404 && !self.model.is_empty() && (r.message.contains(&self.model) || lower.starts_with("model"))
        {
            AiError::UnknownModel(trf!("{name} has no model called “{model}”. Choose another one in Settings.", name = name, model = self.model))
        } else if status == 403 {
            AiError::Auth(trf!("{name} refused this API key.{said}", name = name, said = said))
        } else if status == 404 {
            AiError::Failed(trf!("Nothing answers at {url}. Check the base URL.", url = self.base_url))
        } else if status >= 500 {
            AiError::Failed(trf!("{name} has a problem ({status}). Try again later.{said}", name = name, status = status, said = said))
        } else if status >= 400 {
            AiError::Failed(trf!("{name} did not accept the request ({status}).{said}", name = name, status = status, said = said))
        } else {
            AiError::Failed(trf!("{name} stopped with an error.{said}", name = name, said = said))
        }
    }

    /// Redirects are not followed: they would carry the key along.
    pub fn redirected(&self, location: Option<&str>) -> AiError {
        let to = location.and_then(|l| Url::parse(&self.base_url).ok()?.join(l).ok()).and_then(|u| u.host_str().map(String::from));
        AiError::Failed(match to {
            Some(host) => trf!("{url} redirects to {host}. If that is right, use its address as the base URL.", url = self.base_url, host = host),
            None => trf!("{url} redirects somewhere else. Check the base URL.", url = self.base_url),
        })
    }

    pub fn unreachable(&self) -> AiError {
        let start = if is_loopback(&self.base_url) { tr("Is it running?") } else { tr("Check your connection and the base URL.") };
        AiError::Network(trf!("Could not reach {name} at {url}. {advice}", name = self.name, url = self.base_url, advice = start))
    }

    pub fn timed_out(&self) -> AiError {
        AiError::Network(trf!("{name} took too long to answer. Try again.", name = self.name))
    }

    pub fn broken_off(&self) -> AiError {
        AiError::Network(trf!("The connection to {name} ended before the answer was complete. Try again.", name = self.name))
    }

    pub fn cut(&self) -> AiError {
        AiError::Cut(trf!("{name} reached the length limit before the summary was complete.", name = self.model))
    }

    pub fn refused(&self) -> AiError {
        AiError::Refused(trf!("{name} declined to summarize this meeting. Try another model.", name = self.model))
    }

    /// The answer, unless there is nothing in it.
    pub fn completed(&self, text: String, model: String) -> Result<crate::Completion, AiError> {
        if text.trim().is_empty() {
            return Err(AiError::Failed(trf!("{name} sent an empty answer. Try again or choose another model.", name = self.model)));
        }
        Ok(crate::Completion { text, model: if model.is_empty() { self.model.clone() } else { model } })
    }

    pub fn is_official_anthropic(&self) -> bool {
        self.kind == ProviderKind::Anthropic && Url::parse(&self.base_url).is_ok_and(|u| u.host_str() == Some("api.anthropic.com"))
    }
}
