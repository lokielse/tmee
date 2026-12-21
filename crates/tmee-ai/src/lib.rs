//! Text models (hosted APIs, local servers and CLI agents) and what Tmee asks of them.
//!
//! Everything here blocks: call it on background threads only. Only text leaves the machine, and
//! only to the provider passed in.

mod citations;
mod error;
#[cfg(any(test, feature = "test-util"))]
pub mod fake;
mod prompt;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Notify;

pub use citations::resolve;
pub use error::AiError;
pub use prompt::{PROMPT_VERSION, SummaryInput, summary_request, timestamp};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub system: String,
    pub user: String,
    pub max_output_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub text: String,
    /// The model that answered, as the provider names it.
    pub model: String,
}

pub trait TextModel: Send + Sync {
    /// What the user calls it: "OpenAI", "Claude Code".
    fn name(&self) -> String;

    /// Blocks until the whole answer is there; `on_text` gets each new piece of it.
    fn generate(&self, req: &Request, cancel: &Cancel, on_text: &mut dyn FnMut(&str)) -> Result<Completion, AiError>;
}

/// Stops a running `generate` from another thread. Clones share one state.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Inner>);

#[derive(Default)]
struct Inner {
    cancelled: AtomicBool,
    notify: Notify,
}

impl Cancel {
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    /// Resolves once `cancel` was called.
    pub async fn cancelled(&self) {
        let notified = self.0.notify.notified();
        tokio::pin!(notified);
        // Registered before the check, so a `cancel` in between is not missed.
        notified.as_mut().enable();
        if !self.is_cancelled() {
            notified.await;
        }
    }
}
