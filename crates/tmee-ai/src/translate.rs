//! A model as the translator of live captions: one sentence in, its translation out. The wording
//! of the prompt lives in `prompts/translate_v1.md`; raise `TRANSLATE_PROMPT_VERSION` with it.
//!
//! Each sentence is one short request, sent with the folder's brief and glossary and the last few
//! sentences, so that names and terms come out the same way every time. Captions cannot wait: a
//! request that takes too long is given up, and after failures in a row nothing more is asked, so
//! a provider that is down does not hold up the end of a recording.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use tmee_model::live::Translator;
use tmee_store::FolderContext;

use crate::prompt::inert;
use crate::{AiError, Cancel, Request, TextModel};

pub const TRANSLATE_PROMPT_VERSION: u32 = 1;
const SYSTEM: &str = include_str!("../prompts/translate_v1.md");
/// A sentence needs little, but a model that thinks first needs room for that.
const MAX_OUTPUT_TOKENS: u32 = 4_000;
/// How many sentences before it a sentence is sent with.
const EARLIER: usize = 4;
/// How long a sentence may take; after that, captions have moved on.
const PATIENCE: Duration = Duration::from_secs(20);
/// After this many failures in a row nothing more is asked.
const GIVE_UP_AFTER: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslateOptions {
    /// BCP 47 tag of the language spoken.
    pub from: String,
    /// BCP 47 tag of the language to translate to.
    pub to: String,
    /// What the meeting's folder says about the project.
    pub context: FolderContext,
}

pub struct ModelTranslator {
    model: Arc<dyn TextModel>,
    system: String,
    /// The folder's brief and glossary as the start of every request.
    project: String,
    /// The last sentences with their translations, oldest first.
    earlier: Mutex<VecDeque<(String, String)>>,
    patience: Duration,
    failures: AtomicU32,
    gone: AtomicBool,
    /// Why the last sentence was not translated.
    last_error: Mutex<String>,
}

impl ModelTranslator {
    pub fn new(model: Arc<dyn TextModel>, o: &TranslateOptions) -> Self {
        let mut project = String::new();
        for (tag, text) in [("project", &o.context.brief), ("glossary", &o.context.glossary)] {
            if !text.trim().is_empty() {
                let _ = write!(project, "<{tag}>\n{}\n</{tag}>\n\n", text.trim());
            }
        }
        ModelTranslator {
            model,
            system: SYSTEM.replace("{{from}}", &o.from).replace("{{to}}", &o.to),
            project,
            earlier: Mutex::default(),
            patience: PATIENCE,
            failures: AtomicU32::new(0),
            gone: AtomicBool::new(false),
            last_error: Mutex::default(),
        }
    }

    /// How long a sentence may take instead of the usual time.
    pub fn with_patience(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }

    fn request(&self, sentence: &str) -> Request {
        let mut user = self.project.clone();
        let earlier = self.earlier.lock().unwrap_or_else(|p| p.into_inner());
        if !earlier.is_empty() {
            user += "<earlier>\n";
            for (said, translated) in earlier.iter() {
                let _ = writeln!(user, "{said}\n=> {translated}");
            }
            user += "</earlier>\n\n";
        }
        let _ = writeln!(user, "<text>\n{sentence}\n</text>");
        Request { system: self.system.clone(), user, max_output_tokens: MAX_OUTPUT_TOKENS }
    }

    fn failed(&self, e: AiError) -> Result<String, String> {
        // Asking again cannot help with these.
        let for_good = matches!(e, AiError::Auth(_) | AiError::NotConfigured(_) | AiError::UnknownModel(_));
        if self.failures.fetch_add(1, Ordering::SeqCst) + 1 >= GIVE_UP_AFTER || for_good {
            self.gone.store(true, Ordering::SeqCst);
        }
        let message = e.to_string();
        self.last_error.lock().unwrap_or_else(|p| p.into_inner()).clone_from(&message);
        Err(message)
    }
}

/// One line, and nothing in it can end its part of a prompt.
fn one_line(text: &str) -> String {
    inert(&text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Runs `work` and cancels it when it takes longer than `limit`; `true` when it did.
fn within<T>(limit: Duration, work: impl FnOnce(&Cancel) -> T) -> (T, bool) {
    let cancel = Cancel::default();
    let done = (Mutex::new(false), Condvar::new());
    std::thread::scope(|s| {
        let watch = s.spawn(|| {
            let finished = done.0.lock().unwrap_or_else(|p| p.into_inner());
            let (_finished, wait) = done.1.wait_timeout_while(finished, limit, |finished| !*finished).unwrap_or_else(|p| p.into_inner());
            if wait.timed_out() {
                cancel.cancel();
            }
            wait.timed_out()
        });
        let out = work(&cancel);
        *done.0.lock().unwrap_or_else(|p| p.into_inner()) = true;
        done.1.notify_all();
        (out, watch.join().unwrap_or(false))
    })
}

impl Translator for ModelTranslator {
    fn translate(&self, text: &str) -> Result<String, String> {
        if self.is_unavailable() {
            return Err(self.last_error.lock().unwrap_or_else(|p| p.into_inner()).clone());
        }
        let name = self.model.name();
        let sentence = one_line(text);
        let request = self.request(&sentence);
        let (answer, late) = within(self.patience, |cancel| self.model.generate(&request, cancel, &mut |_| {}));
        let answer = match answer {
            Err(AiError::Cancelled) if late => Err(AiError::Network(trf!("{name} took too long to translate a sentence.", name = name))),
            Ok(c) if c.text.trim().is_empty() => Err(AiError::Failed(trf!("{name} returned no translation.", name = name))),
            other => other,
        };
        let translated = match answer {
            Ok(c) => c.text.trim().to_owned(),
            Err(e) => return self.failed(e),
        };
        self.failures.store(0, Ordering::SeqCst);
        let mut earlier = self.earlier.lock().unwrap_or_else(|p| p.into_inner());
        if earlier.len() == EARLIER {
            earlier.pop_front();
        }
        earlier.push_back((sentence, one_line(&translated)));
        Ok(translated)
    }

    fn is_unavailable(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }
}
