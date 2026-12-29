//! What a model writes, on its way to the window.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::*;
use tmee_ai::AiError;

/// How often written text reaches the page.
const POLL: Duration = Duration::from_millis(100);

/// Runs `work` on a thread of its own, because a model may take minutes. `on_text` gets all that
/// was written so far whenever there is more of it, then `done` gets the result; both on the main
/// thread. `broke`: what to tell the user when `work` panicked.
pub(super) fn stream<T: Send + 'static>(
    work: impl FnOnce(&mut dyn FnMut(&str)) -> Result<T, AiError> + Send + 'static,
    broke: &'static str,
    on_text: impl Fn(String, &mut App) + 'static,
    done: impl FnOnce(Result<T, AiError>, &mut App) + 'static,
    cx: &mut App,
) {
    let text = Arc::new(Mutex::new(String::new()));
    let worker = std::thread::spawn({
        let text = text.clone();
        move || work(&mut |t| text.lock().unwrap().push_str(t))
    });
    cx.spawn(async move |cx| {
        let mut shown = 0;
        while !worker.is_finished() {
            cx.background_executor().timer(POLL).await;
            let now = {
                let text = text.lock().unwrap();
                (text.len() > shown).then(|| text.clone())
            };
            if let Some(now) = now {
                shown = now.len();
                cx.update(|cx| on_text(now, cx));
            }
        }
        let result = worker.join().unwrap_or_else(|_| Err(AiError::Failed(broke.into())));
        cx.update(|cx| done(result, cx));
    })
    .detach();
}
