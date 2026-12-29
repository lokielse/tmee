//! A scripted model for tests.

use std::sync::Mutex;

use crate::{AiError, Cancel, Completion, Request, TextModel};

pub struct FakeModel {
    pieces: Vec<String>,
    error: Option<AiError>,
    hang: bool,
    pace: std::time::Duration,
    /// Every request it got.
    pub requests: Mutex<Vec<Request>>,
}

impl FakeModel {
    /// Answers with these pieces.
    pub fn answering(pieces: &[&str]) -> Self {
        FakeModel { pieces: pieces.iter().map(|p| p.to_string()).collect(), error: None, hang: false, pace: Default::default(), requests: Mutex::default() }
    }

    /// Waits this long before each piece, like a model that writes as it thinks.
    pub fn paced(mut self, pace: std::time::Duration) -> Self {
        self.pace = pace;
        self
    }

    /// Sends its pieces, then fails.
    pub fn failing(mut self, e: AiError) -> Self {
        self.error = Some(e);
        self
    }

    /// Sends its pieces, then waits until it is cancelled.
    pub fn hanging(mut self) -> Self {
        self.hang = true;
        self
    }
}

impl TextModel for FakeModel {
    fn name(&self) -> String {
        "Fake".into()
    }

    fn generate(&self, req: &Request, cancel: &Cancel, on_text: &mut dyn FnMut(&str)) -> Result<Completion, AiError> {
        self.requests.lock().unwrap().push(req.clone());
        for p in &self.pieces {
            std::thread::sleep(self.pace);
            if cancel.is_cancelled() {
                return Err(AiError::Cancelled);
            }
            on_text(p);
        }
        while self.hang && !cancel.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if cancel.is_cancelled() {
            return Err(AiError::Cancelled);
        }
        match &self.error {
            Some(e) => Err(e.clone()),
            None => Ok(Completion { text: self.pieces.concat(), model: "fake-1".into() }),
        }
    }
}
