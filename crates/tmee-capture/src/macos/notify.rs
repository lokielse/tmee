//! macOS notifications through TmeeKit (UNUserNotificationCenter). They only work when running
//! from the app bundle; otherwise every notification is written to stderr instead.

use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::OnceLock;

use super::ffi;

type ActionHandler = Box<dyn Fn(&str, &str) + Send + Sync>;

/// The action of a click on the notification itself.
pub const CLICK: &str = "click";

/// Leaked once: TmeeKit may call back at any time for the rest of the process.
static HANDLER: OnceLock<&'static ActionHandler> = OnceLock::new();
static AVAILABLE: OnceLock<bool> = OnceLock::new();

/// A button on a notification; choosing it calls the handler given to `init` with its `id`.
#[derive(Debug, Clone, Copy)]
pub struct NotifyAction<'a> {
    pub id: &'a str,
    pub title: &'a str,
}

unsafe extern "C" fn action_cb(ctx: *mut c_void, notification_id: *const c_char, action_id: *const c_char) {
    if ctx.is_null() || notification_id.is_null() || action_id.is_null() {
        return;
    }
    // SAFETY: `ctx` is the leaked `ActionHandler`; the strings are valid NUL-terminated C strings
    // for the duration of the call.
    let (handler, n, a) = unsafe { (&*(ctx as *const ActionHandler), CStr::from_ptr(notification_id), CStr::from_ptr(action_id)) };
    let _ = catch_unwind(AssertUnwindSafe(|| handler(&n.to_string_lossy(), &a.to_string_lossy())));
}

/// Sets up notifications once and registers the action handler (called on any thread with
/// `(notification_id, action_id)`); a click on a notification without a URL is the action `CLICK`. Returns whether notifications are available (bundled app).
/// Later calls return the first result and ignore their handler.
pub fn init(on_action: impl Fn(&str, &str) + Send + Sync + 'static) -> bool {
    *AVAILABLE.get_or_init(|| {
        let boxed: ActionHandler = Box::new(on_action);
        let handler: &'static ActionHandler = Box::leak(Box::new(boxed));
        let _ = HANDLER.set(handler);
        let ctx = handler as *const ActionHandler as *mut c_void;
        // SAFETY: `action_cb` matches the C callback type and `ctx` lives forever.
        unsafe { ffi::tmee_notify_init(Some(action_cb), ctx) == 1 }
    })
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// Posts (or replaces, same `id`) a notification. `open_url` is opened on click. Falls back to
/// stderr when notifications are unavailable. Returns whether a notification was posted.
pub fn notify(id: &str, title: &str, body: &str, open_url: Option<&str>, action: Option<NotifyAction<'_>>) -> bool {
    let posted = AVAILABLE.get().copied().unwrap_or(false) && {
        let (id_c, title_c, body_c) = (cstr(id), cstr(title), cstr(body));
        let url_c = open_url.map(cstr);
        let (aid_c, atitle_c) = (action.map(|a| cstr(a.id)), action.map(|a| cstr(a.title)));
        let ptr = |c: &Option<CString>| c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
        // SAFETY: every pointer is NULL or a NUL-terminated string alive for the call.
        unsafe { ffi::tmee_notify(id_c.as_ptr(), title_c.as_ptr(), body_c.as_ptr(), ptr(&url_c), ptr(&aid_c), ptr(&atitle_c)) == 1 }
    };
    if !posted {
        eprintln!("tmee: [notification] {title}: {body}");
    }
    posted
}
