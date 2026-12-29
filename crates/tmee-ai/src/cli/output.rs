//! Reads what an agent answers, and what it says when it does not.

use serde_json::Value;

use super::AgentId;
use super::runner::Output;
use crate::local_time::local_time;
use tmee_l10n::tr;

/// Why a run gave no answer.
#[derive(Debug, Default)]
pub(crate) struct Failure {
    /// What the agent said about it, else its last words.
    message: String,
    stderr: String,
    limit: bool,
    /// Unix time in seconds.
    pub resets_at: Option<i64>,
}

impl Failure {
    pub fn mentions(&self, what: &str) -> bool {
        self.message.contains(what) || self.stderr.contains(what)
    }

    fn has(&self, words: &[&str]) -> bool {
        let m = self.message.to_lowercase();
        words.iter().any(|w| m.contains(w))
    }

    pub fn is_limit(&self) -> bool {
        self.limit || self.has(&["hit your limit", "usage limit", "limit reached", "rate limit", "out of credits", "quota exceeded", "exceeded your"])
    }

    pub fn is_signed_out(&self) -> bool {
        self.has(&["not logged in", "not signed in", "/login", "authentication required", "authentication_error", "token has expired", "please log in", "codex login", "401 unauthorized"])
    }

    pub fn is_too_long(&self) -> bool {
        self.has(&["prompt is too long", "context window", "context length", "context_length_exceeded"])
    }

    pub fn is_unknown_model(&self, model: &str) -> bool {
        self.has(&["issue with the selected model", "model_not_found"])
            || !model.is_empty() && self.message.contains(model) && self.has(&["does not exist", "not found", "not supported", "unknown model", "invalid model", "not a valid model"])
    }

    /// One line for the user, without anything that looks like a key.
    pub fn said(&self) -> Option<String> {
        let line = redact(&self.message.split_whitespace().collect::<Vec<_>>().join(" "));
        if line.is_empty() {
            return None;
        }
        Some(if line.chars().count() > 300 { line.chars().take(300).chain(['…']).collect() } else { line })
    }
}

/// Follows an agent's stdout.
#[allow(clippy::large_enum_variant)] // One per run, never stored in bulk.
pub(crate) enum Reader {
    Claude { lines: Lines, text: String, model: Option<String>, result: Option<Value>, failure: Failure },
    Antigravity,
    Plain,
}

impl Reader {
    pub fn new(agent: AgentId) -> Self {
        match agent {
            AgentId::Claude => Reader::Claude { lines: Lines::default(), text: String::new(), model: None, result: None, failure: Failure::default() },
            AgentId::Antigravity => Reader::Antigravity,
            _ => Reader::Plain,
        }
    }

    /// Whether the answer comes as JSON events.
    pub fn is_events(&self) -> bool {
        !matches!(self, Reader::Plain)
    }

    pub fn push(&mut self, bytes: &[u8], on_text: &mut dyn FnMut(&str)) {
        let Reader::Claude { lines, text, model, result, failure } = self else { return };
        for v in lines.push(bytes) {
            match v["type"].as_str() {
                Some("system") if v["model"].is_string() => *model = v["model"].as_str().map(Into::into),
                Some("stream_event") => {
                    if let Some(t) = v["event"]["delta"]["text"].as_str().filter(|_| v["event"]["delta"]["type"] == "text_delta") {
                        *text += t;
                        on_text(t);
                    }
                }
                Some("rate_limit_event") => {
                    let info = &v["rate_limit_info"];
                    failure.limit = info["status"] == "rejected";
                    // Some versions count in milliseconds.
                    failure.resets_at = info["resetsAt"].as_i64().map(|t| if t > 100_000_000_000 { t / 1000 } else { t });
                }
                Some("result") => *result = Some(v),
                _ => {}
            }
        }
    }

    /// The answer and the model, if the agent named it.
    pub fn finish(self, out: &Output, on_text: &mut dyn FnMut(&str)) -> Result<(String, Option<String>), Failure> {
        let stderr = strip_controls(&out.stderr);
        let last_words = |f: Failure| {
            let last = |s: &str| s.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_string();
            let mut message = f.message;
            if message.trim().is_empty() {
                message = last(&stderr);
            }
            if message.is_empty() && !matches!(out.code, Some(0)) {
                message = last(&strip_controls(&String::from_utf8_lossy(&out.stdout)));
            }
            Failure { message, stderr: stderr.clone(), ..f }
        };
        match self {
            Reader::Claude { mut text, model, result, mut failure, .. } => {
                let Some(r) = result else { return Err(last_words(failure)) };
                let said = r["result"].as_str().unwrap_or_default();
                if r["is_error"] == true || r["stop_reason"] == "refusal" {
                    failure.message = said.into();
                    return Err(last_words(failure));
                }
                if r["stop_reason"] == "max_tokens" {
                    failure.message = tr("The answer reached the length limit.").into();
                    return Err(failure);
                }
                if text.is_empty() {
                    on_text(said);
                }
                if !said.trim().is_empty() {
                    text = said.into();
                }
                if text.trim().is_empty() { Err(last_words(Failure::default())) } else { Ok((text, model)) }
            }
            Reader::Antigravity => {
                let mut lines = Lines::default();
                let mut events = lines.push(&out.stdout);
                events.extend(lines.push(b"\n"));
                let result = events.iter().rfind(|v| v["event"] == "result").map(|v| &v["result"]);
                match result {
                    Some(r) if r["status"] == "SUCCESS" && r["response"].as_str().is_some_and(|t| !t.trim().is_empty()) => {
                        let text = r["response"].as_str().unwrap_or_default();
                        on_text(text);
                        Ok((text.into(), None))
                    }
                    r => {
                        let words = |v: &Value| v.as_str().or(v["message"].as_str()).map(String::from);
                        let message = r.and_then(|r| words(&r["error"]).or_else(|| words(&r["message"]))).unwrap_or_default();
                        Err(last_words(Failure { message, ..Failure::default() }))
                    }
                }
            }
            Reader::Plain => {
                let text = strip_controls(&String::from_utf8_lossy(&out.stdout)).trim().to_string();
                if out.code != Some(0) || text.is_empty() {
                    return Err(last_words(Failure::default()));
                }
                on_text(&text);
                Ok((text, None))
            }
        }
    }
}

/// JSON values, one per line. Lines that are something else are skipped.
#[derive(Default)]
pub(crate) struct Lines(Vec<u8>);

impl Lines {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Value> {
        self.0.extend_from_slice(bytes);
        let Some(end) = self.0.iter().rposition(|b| *b == b'\n') else { return Vec::new() };
        let whole: Vec<u8> = self.0.drain(..=end).collect();
        whole.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect()
    }
}

/// Removes colours, cursor movements and other control characters.
pub(crate) fn strip_controls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if !c.is_control() || matches!(c, '\n' | '\t') {
                out.push(c);
            }
            continue;
        }
        match chars.next() {
            Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || c == '\u{1b}' && chars.next_if_eq(&'\\').is_some() {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Replaces words that look like keys or tokens.
fn redact(line: &str) -> String {
    let secret = |w: &str| {
        let w = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        let known = ["sk-", "sk_", "AIza", "ghp_", "gho_", "github_pat_", "xox", "eyJ", "key_"].iter().any(|p| w.starts_with(p)) && w.len() >= 12;
        let random = w.len() >= 32 && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) && w.bytes().any(|b| b.is_ascii_digit()) && w.bytes().any(|b| b.is_ascii_alphabetic());
        known || random
    };
    // Also inside `key=…`, `"…"` and URLs.
    line.split_inclusive([' ', '=', '"', '\'', ',', ':', '/', '(', ')'])
        .map(|part| {
            let word = part.trim_end_matches([' ', '=', '"', '\'', ',', ':', '/', '(', ')']);
            if secret(word) { format!("…{}", &part[word.len()..]) } else { part.into() }
        })
        .collect()
}

/// "at 22:50", or "on Dec 23 at 17:00" when that is not today.
pub(crate) fn reset_time(at: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (t, today) = (local_time(at), local_time(now));
    let time = trf!("at {time}", time = format!("{:02}:{:02}", t.tm_hour, t.tm_min));
    if (t.tm_year, t.tm_yday) == (today.tm_year, today.tm_yday) {
        return time;
    }
    const MONTHS: [&str; 12] = [t!("Jan"), t!("Feb"), t!("Mar"), t!("Apr"), t!("May"), t!("Jun"), t!("Jul"), t!("Aug"), t!("Sep"), t!("Oct"), t!("Nov"), t!("Dec")];
    trf!("on {month} {day} {time}", month = tr(MONTHS[t.tm_mon.clamp(0, 11) as usize]), day = t.tm_mday, time = time)
}
