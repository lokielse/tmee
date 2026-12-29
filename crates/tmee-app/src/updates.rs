//! Whether there is a newer Tmee than this one.
//!
//! GitHub is asked for the newest release. The question says nothing about the user, this Mac or
//! its meetings. Tmee installs nothing by itself: the user downloads the new version from the
//! release's page.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crossbeam_channel::{Receiver, TryRecvError, bounded};
use reqwest::redirect::Policy;
use serde::Deserialize;

use crate::l10n::{tr, tr_text};

const LATEST: &str = "https://api.github.com/repos/lokielse/tmee/releases/latest";
const RELEASES: &str = "https://github.com/lokielse/tmee/releases";

/// After the launch, so that it does not get in the way of it.
pub const FIRST_CHECK: Duration = Duration::from_secs(10);
/// Between two checks that got an answer.
pub const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// After a check that got none: the Mac was offline, or GitHub was busy.
pub const RETRY: Duration = Duration::from_secs(60 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// For the whole answer.
const TIMEOUT: Duration = Duration::from_secs(20);
/// More than a release's description can be.
const MAX_ANSWER: usize = 1 << 20;

/// Short: the settings say them next to a button.
pub const UNREACHABLE: &str = t!("GitHub couldn't be reached. Are you online?");
pub const UNCLEAR: &str = t!("GitHub gave no clear answer. Try again later.");

/// A released version: `0.4.0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// Reads `0.4.0` and the tag `v0.4.0`. Nothing else: what is not a release is no update.
    pub fn parse(tag: &str) -> Option<Version> {
        let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.');
        let mut number = || {
            let part = parts.next()?;
            // `parse` alone would take "+1".
            (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse().ok())?
        };
        let version = Version { major: number()?, minor: number()?, patch: number()? };
        parts.next().is_none().then_some(version)
    }

    /// The version of this build.
    pub fn current() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).expect("the version of the workspace is major.minor.patch")
    }

    /// Where this version is described and downloaded. Made here, not taken from an answer: only
    /// this page is ever opened.
    pub fn page(self) -> String {
        format!("{RELEASES}/tag/v{self}")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Where the newest release is asked for.
pub struct Source {
    pub url: String,
    /// Off in tests only, which ask a server on this machine.
    pub https_only: bool,
}

impl Source {
    pub fn github() -> Self {
        Source { url: LATEST.into(), https_only: true }
    }
}

/// The newest released version. Blocks until the answer is there: for a background thread.
pub fn latest(source: &Source) -> Answer {
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
    }
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|_| UNREACHABLE.to_owned())?;
    let answer = runtime.block_on(async {
        let asked = async {
            // No redirects: the answer comes from where it was asked for, or not at all.
            let client = reqwest::Client::builder().https_only(source.https_only).redirect(Policy::none()).connect_timeout(CONNECT_TIMEOUT).user_agent("Tmee").build().map_err(|_| UNREACHABLE)?;
            let request = client.get(&source.url).header("accept", "application/vnd.github+json").header("x-github-api-version", "2022-11-28");
            let mut response = request.send().await.map_err(|_| UNREACHABLE)?;
            if !response.status().is_success() {
                return Err(UNCLEAR);
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| UNREACHABLE)? {
                body.extend_from_slice(&chunk);
                if body.len() > MAX_ANSWER {
                    return Err(UNCLEAR);
                }
            }
            let release: Release = serde_json::from_slice(&body).map_err(|_| UNCLEAR)?;
            Version::parse(&release.tag_name).ok_or(UNCLEAR)
        };
        tokio::time::timeout(TIMEOUT, asked).await.unwrap_or(Err(UNREACHABLE))
    });
    // Dropping it would wait for a DNS lookup that is still running.
    runtime.shutdown_background();
    answer.map_err(str::to_owned)
}

/// What is known about updates, for the menu and the settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Updates {
    /// A check is running.
    pub checking: bool,
    /// A newer version than this one. A later check without an answer does not take it back.
    pub available: Option<Version>,
    /// How the last check ended: with an answer, or why without one. `None` before the first.
    pub last: Option<Result<(), String>>,
}

impl Updates {
    /// What the settings say about it, for a build of version `current`.
    pub fn sentence(&self, current: Version) -> String {
        match (self.checking, self.available, &self.last) {
            (true, ..) => tr("Checking…").into(),
            (_, Some(new), _) => trf!("Tmee {new} is available. You have {current}.", new = new, current = current),
            (_, _, Some(Ok(()))) => trf!("Tmee {current} is the newest version.", current = current),
            (_, _, Some(Err(why))) => tr_text(why),
            (_, _, None) => trf!("You have Tmee {current}.", current = current),
        }
    }
}

/// The version to tell the user about with a notification, if any: each one once (`told` is the
/// last one), and not into a meeting.
pub fn news(updates: &Updates, told: Option<&str>, recording: bool) -> Option<Version> {
    updates.available.filter(|new| !recording && told != Some(new.to_string().as_str()))
}

/// The newest version, or why it is not known.
type Answer = Result<Version, String>;

/// Asks for the newest version; a stand-in in tests.
pub type Ask = Arc<dyn Fn() -> Answer + Send + Sync>;

/// Checks once a day while the user lets it, and whenever they ask. Each check asks on its own
/// thread; `tick` takes its answer.
pub struct Checker {
    current: Version,
    ask: Ask,
    /// Where the answer of the running check arrives.
    pending: Option<Receiver<Answer>>,
    /// The next check that nobody asked for is due this long after this moment. By the clock on
    /// the wall: a Mac that sleeps most of the day still checks every day.
    since: SystemTime,
    wait: Duration,
    state: Updates,
}

impl Checker {
    pub fn new(current: Version, ask: Ask, now: SystemTime) -> Self {
        Checker { current, ask, pending: None, since: now, wait: FIRST_CHECK, state: Updates::default() }
    }

    /// Checks this build against the releases on GitHub.
    pub fn github(now: SystemTime) -> Self {
        Checker::new(Version::current(), Arc::new(|| latest(&Source::github())), now)
    }

    pub fn state(&self) -> &Updates {
        &self.state
    }

    /// Asks now, unless a check is running already.
    pub fn check(&mut self) {
        if self.pending.is_some() {
            return;
        }
        let (answer, pending) = bounded(1);
        let ask = self.ask.clone();
        // A thread that cannot start, or dies, leaves nobody to answer: `tick` sees that.
        let _ = std::thread::Builder::new().name("tmee-updates".into()).spawn(move || {
            let _ = answer.send(ask());
        });
        self.pending = Some(pending);
        self.state.checking = true;
    }

    /// Takes the answer of a check that ended, and starts the daily check when it is due and
    /// `automatic`. Cheap: for every tick of the app.
    pub fn tick(&mut self, automatic: bool, now: SystemTime) {
        let answer = match self.pending.as_ref().map(Receiver::try_recv) {
            Some(Ok(answer)) => Some(answer),
            Some(Err(TryRecvError::Disconnected)) => Some(Err(UNREACHABLE.to_owned())),
            Some(Err(TryRecvError::Empty)) | None => None,
        };
        if let Some(answer) = answer {
            self.pending = None;
            self.state.checking = false;
            // Also a check the user asked for is the one of that day.
            self.since = now;
            match answer {
                Ok(newest) => {
                    self.state.available = (newest > self.current).then_some(newest);
                    self.state.last = Some(Ok(()));
                    self.wait = EVERY;
                }
                Err(why) => {
                    self.state.last = Some(Err(why));
                    self.wait = RETRY;
                }
            }
        }
        // A clock that was set back does not put the check off.
        let due = now.duration_since(self.since).map_or(true, |passed| passed >= self.wait);
        if automatic && due {
            // Nothing happens while a check is running.
            self.check();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn v(major: u64, minor: u64, patch: u64) -> Version {
        Version { major, minor, patch }
    }

    #[test]
    fn a_version_is_three_numbers_and_nothing_else() {
        assert_eq!(Version::parse("v0.4.0"), Some(v(0, 4, 0)));
        assert_eq!(Version::parse("12.0.103"), Some(v(12, 0, 103)));
        for not_a_release in ["", "v", "0.4", "0.4.0.1", "0.4.0-rc.1", "v0.4.x", "0..1", "+1.2.3", "1.-2.3", " 1.2.3", "tmee-v1.2.3"] {
            assert_eq!(Version::parse(not_a_release), None, "{not_a_release:?}");
        }
        assert_eq!(v(0, 4, 0).to_string(), "0.4.0");
        assert_eq!(Version::parse(&Version::current().to_string()), Some(Version::current()), "this build has one");
    }

    #[test]
    fn versions_are_compared_by_their_numbers() {
        assert!(v(0, 10, 0) > v(0, 9, 9), "not as text");
        assert!(v(1, 0, 0) > v(0, 99, 99));
        assert!(v(0, 4, 1) > v(0, 4, 0));
        assert!(v(0, 4, 0) <= v(0, 4, 0));
    }

    #[test]
    fn a_version_is_downloaded_from_its_release_on_github() {
        assert_eq!(v(0, 5, 0).page(), "https://github.com/lokielse/tmee/releases/tag/v0.5.0");
    }

    /// Answers one request with `response` and returns what was asked.
    fn serve(response: impl Into<String>) -> (Source, std::thread::JoinHandle<String>) {
        let response = response.into();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/repos/lokielse/tmee/releases/latest", listener.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
            }
            stream.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&request).to_lowercase()
        });
        (Source { url, https_only: false }, asked)
    }

    fn answered(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
    }

    #[test]
    fn the_newest_release_is_asked_for_without_saying_who_asks() {
        let (source, asked) = serve(answered(r#"{"tag_name":"v0.5.0","html_url":"https://example.com/elsewhere","draft":false}"#));
        assert_eq!(latest(&source), Ok(v(0, 5, 0)));
        let request = asked.join().unwrap();
        let mut lines: Vec<&str> = request.trim_end().split("\r\n").collect();
        assert_eq!(lines.remove(0), "get /repos/lokielse/tmee/releases/latest http/1.1");
        // All of it: nothing tells users apart, and nothing is said about this Mac or this build.
        lines.retain(|line| !line.starts_with("host: 127.0.0.1:"));
        lines.sort_unstable();
        assert_eq!(lines, ["accept-encoding: gzip", "accept: application/vnd.github+json", "user-agent: tmee", "x-github-api-version: 2022-11-28"]);
    }

    #[test]
    fn an_answer_that_names_no_release_is_unclear() {
        // Followed nowhere: the answer comes from where it was asked for, or not at all.
        let (elsewhere, _never_asked) = serve(answered(r#"{"tag_name":"v9.0.0"}"#));
        let moved = format!("HTTP/1.1 302 Found\r\nlocation: {}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n", elsewhere.url);
        // A release has no megabytes to say.
        let endless = answered(&format!(r#"{{"tag_name":"v9.0.0","body":"{}"}}"#, "a".repeat(MAX_ANSWER)));
        for response in [
            answered(r#"{"tag_name":"nightly"}"#),
            answered(r#"{"message":"Not Found"}"#),
            answered("<html>"),
            // Only a success is an answer, whatever comes with it.
            answered(r#"{"tag_name":"v9.0.0"}"#).replace("200 OK", "403 Forbidden"),
            moved,
            endless,
        ] {
            let said: String = response.chars().take(120).collect();
            let (source, asked) = serve(response);
            assert_eq!(latest(&source), Err(UNCLEAR.to_owned()), "{said}");
            asked.join().unwrap();
        }
    }

    #[test]
    fn a_server_that_is_not_there_is_unreachable() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let nobody = Source { url: format!("http://127.0.0.1:{port}/"), https_only: false };
        assert_eq!(latest(&nobody), Err(UNREACHABLE.to_owned()));
        // What is not HTTPS is not asked at all, where it matters.
        let (source, _asked) = serve(answered(r#"{"tag_name":"v9.0.0"}"#));
        assert_eq!(latest(&Source { https_only: true, ..source }), Err(UNREACHABLE.to_owned()));
        assert!(Source::github().https_only && Source::github().url.starts_with("https://api.github.com/"));
    }

    #[test]
    #[ignore = "asks api.github.com"]
    fn github_names_a_release_that_is_not_older_than_the_first_with_this_check() {
        let newest = latest(&Source::github()).unwrap();
        assert!(newest >= v(0, 4, 0), "{newest}");
    }

    /// A checker of version 0.4.0 that gets `answers` in turn, and how often it asked.
    fn checker(answers: Vec<Answer>, now: SystemTime) -> (Checker, Arc<AtomicUsize>) {
        let asked = Arc::new(AtomicUsize::new(0));
        let (count, answers) = (asked.clone(), Mutex::new(answers.into_iter()));
        let ask: Ask = Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            answers.lock().unwrap().next().expect("asked more often than expected")
        });
        (Checker::new(v(0, 4, 0), ask, now), asked)
    }

    /// Ticks at `now` until the running check has ended.
    fn settle(c: &mut Checker, automatic: bool, now: SystemTime) {
        let started = std::time::Instant::now();
        while c.state().checking {
            assert!(started.elapsed() < Duration::from_secs(10), "the check did not end");
            std::thread::sleep(Duration::from_millis(1));
            c.tick(automatic, now);
        }
    }

    #[test]
    fn the_first_check_waits_for_the_launch_and_the_next_for_a_day() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let (mut c, asked) = checker(vec![Ok(v(0, 4, 0)), Ok(v(0, 5, 0))], start);
        c.tick(true, start + FIRST_CHECK - Duration::from_millis(1));
        assert_eq!((c.state(), asked.load(Ordering::SeqCst)), (&Updates::default(), 0));

        let first = start + FIRST_CHECK;
        c.tick(true, first);
        assert!(c.state().checking);
        settle(&mut c, true, first);
        assert_eq!(c.state(), &Updates { checking: false, available: None, last: Some(Ok(())) });
        assert_eq!(c.state().sentence(v(0, 4, 0)), "Tmee 0.4.0 is the newest version.");

        c.tick(true, first + EVERY - Duration::from_millis(1));
        assert_eq!((c.state().checking, asked.load(Ordering::SeqCst)), (false, 1), "once a day");
        c.tick(true, first + EVERY);
        settle(&mut c, true, first + EVERY);
        assert_eq!(c.state(), &Updates { checking: false, available: Some(v(0, 5, 0)), last: Some(Ok(())) });
        assert_eq!(c.state().sentence(v(0, 4, 0)), "Tmee 0.5.0 is available. You have 0.4.0.");
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn nothing_is_asked_while_the_user_does_not_want_it() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let (mut c, asked) = checker(vec![Ok(v(0, 5, 0))], start);
        c.tick(false, start + EVERY * 30);
        assert_eq!((c.state(), asked.load(Ordering::SeqCst)), (&Updates::default(), 0));
        assert_eq!(c.state().sentence(v(0, 4, 0)), "You have Tmee 0.4.0.");

        // Unless they ask themselves.
        c.check();
        assert_eq!(c.state().sentence(v(0, 4, 0)), "Checking…");
        c.check();
        settle(&mut c, false, start + EVERY * 30);
        assert_eq!((c.state().available, asked.load(Ordering::SeqCst)), (Some(v(0, 5, 0)), 1), "one check at a time");
    }

    #[test]
    fn a_check_without_an_answer_is_tried_again_sooner_and_takes_nothing_back() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let (mut c, asked) = checker(vec![Ok(v(0, 5, 0)), Err(UNREACHABLE.into()), Ok(v(0, 3, 0))], start);
        let first = start + FIRST_CHECK;
        c.tick(true, first);
        settle(&mut c, true, first);
        let second = first + EVERY;
        c.tick(true, second);
        settle(&mut c, true, second);
        assert_eq!(c.state(), &Updates { checking: false, available: Some(v(0, 5, 0)), last: Some(Err(UNREACHABLE.into())) });
        assert_eq!(c.state().sentence(v(0, 4, 0)), "Tmee 0.5.0 is available. You have 0.4.0.", "it is still there");

        c.tick(true, second + RETRY - Duration::from_millis(1));
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        c.tick(true, second + RETRY);
        settle(&mut c, true, second + RETRY);
        // An older release than this build is no update.
        assert_eq!(c.state(), &Updates { checking: false, available: None, last: Some(Ok(())) });
        assert_eq!(asked.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_check_the_user_asked_for_is_the_one_of_that_day() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let (mut c, asked) = checker(vec![Ok(v(0, 4, 0)), Ok(v(0, 5, 0))], start);
        let theirs = start + Duration::from_secs(5);
        c.check();
        settle(&mut c, true, theirs);
        c.tick(true, start + FIRST_CHECK);
        c.tick(true, start + EVERY);
        assert_eq!((c.state().checking, asked.load(Ordering::SeqCst)), (false, 1));
        c.tick(true, theirs + EVERY);
        settle(&mut c, true, theirs + EVERY);
        assert_eq!((c.state().available, asked.load(Ordering::SeqCst)), (Some(v(0, 5, 0)), 2));
    }

    #[test]
    fn a_check_that_dies_is_one_without_an_answer() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let ask: Ask = Arc::new(move || {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                // Without the message and the trace of a failed test.
                std::panic::resume_unwind(Box::new("the first check dies"));
            }
            Ok(v(0, 5, 0))
        });
        let mut c = Checker::new(v(0, 4, 0), ask, start);
        let first = start + FIRST_CHECK;
        c.tick(true, first);
        settle(&mut c, true, first);
        assert_eq!(c.state(), &Updates { checking: false, available: None, last: Some(Err(UNREACHABLE.into())) });
        // Not at once again, and then as after any other check without an answer.
        c.tick(true, first + RETRY - Duration::from_millis(1));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        c.tick(true, first + RETRY);
        settle(&mut c, true, first + RETRY);
        assert_eq!(c.state().available, Some(v(0, 5, 0)));
    }

    #[test]
    fn a_newer_version_is_told_once_and_not_into_a_meeting() {
        let found = Updates { available: Some(v(0, 5, 0)), ..Updates::default() };
        assert_eq!(news(&found, None, false), Some(v(0, 5, 0)));
        assert_eq!(news(&found, Some("0.4.1"), false), Some(v(0, 5, 0)), "the one before was told");
        assert_eq!(news(&found, Some("0.5.0"), false), None, "once");
        assert_eq!(news(&found, None, true), None, "after the meeting");
        assert_eq!(news(&Updates::default(), None, false), None);
    }

    #[test]
    fn what_went_wrong_is_said_when_nothing_else_is_known() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let (mut c, _) = checker(vec![Err(UNCLEAR.into())], start);
        c.check();
        settle(&mut c, false, start);
        assert_eq!(c.state().sentence(v(0, 4, 0)), UNCLEAR);
    }

    #[test]
    fn a_clock_that_was_set_back_does_not_put_the_check_off() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let (mut c, asked) = checker(vec![Ok(v(0, 4, 0)), Ok(v(0, 4, 0))], start);
        let earlier = start - EVERY * 400;
        c.tick(true, earlier);
        settle(&mut c, true, earlier);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        // From then on by the new clock.
        c.tick(true, earlier + EVERY - Duration::from_millis(1));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        c.tick(true, earlier + EVERY);
        settle(&mut c, true, earlier + EVERY);
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }
}
