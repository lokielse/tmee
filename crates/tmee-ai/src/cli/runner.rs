//! Runs one child process to its end, or to ours.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use super::env::Env;
use crate::Cancel;

pub(crate) const MAX_TEXT: usize = 4 << 20;
/// Every few words come wrapped in an event of several hundred bytes.
pub(crate) const MAX_EVENTS: usize = 64 << 20;
const MAX_STDERR: usize = 256 << 10;
/// For what a finished child's own children still have to say.
const DRAIN: Duration = Duration::from_secs(1);

pub(crate) struct Job<'a> {
    pub program: &'a Path,
    pub args: &'a [String],
    /// All of the child's environment.
    pub env: &'a Env,
    pub stdin: Vec<u8>,
    /// Keeps stdin open after writing, for a server that leaves when it closes.
    pub hold_stdin: bool,
    pub timeout: Duration,
    pub max_output: usize,
}

pub(crate) struct Output {
    /// -1: ended by a signal. `None`: ended by `on_stdout`.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

pub(crate) enum Stop {
    Cancelled,
    TimedOut,
    TooMuch,
    Io(String),
}

enum Event {
    Out(Vec<u8>),
    Err(Vec<u8>),
}

/// Runs the job in a new, empty directory and its own process group. `on_stdout` returns `true` when it
/// has seen enough. Whatever the end, nothing of the job is left running.
pub(crate) fn run(job: &Job, cancel: &Cancel, on_stdout: &mut dyn FnMut(&[u8]) -> bool) -> Result<Output, Stop> {
    if cancel.is_cancelled() {
        return Err(Stop::Cancelled);
    }
    let io = |e: std::io::Error| Stop::Io(e.to_string());
    let dir = tempfile::Builder::new().prefix("tmee-agent-").tempdir().map_err(io)?;
    let mut cmd = Command::new(job.program);
    cmd.args(job.args).current_dir(dir.path()).env_clear().envs(job.env.iter()).env("PWD", dir.path());
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // No `pre_exec` here: it would make std fork, and on macOS a fork of a program with threads can
    // crash before it runs the agent. Without it, std uses posix_spawn.
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(io)?;

    let (release, held) = channel::<()>();
    if let Some(mut stdin) = child.stdin.take() {
        let (data, hold) = (job.stdin.clone(), job.hold_stdin);
        // On its own thread: the child may write before it has read everything.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&data).and_then(|()| stdin.flush());
            if hold {
                let _ = held.recv();
            }
        });
    }
    let (tx, rx) = channel();
    if let Some(out) = child.stdout.take() {
        forward(out, tx.clone(), Event::Out);
    }
    if let Some(err) = child.stderr.take() {
        forward(err, tx, Event::Err);
    }
    let r = follow(&child, job, cancel, &rx, on_stdout);
    drop(release);
    if !matches!(&r, Ok(o) if o.code.is_some()) {
        signal(&child, libc::SIGTERM);
        std::thread::sleep(Duration::from_millis(200));
        signal(&child, libc::SIGKILL);
    }
    let _ = child.wait();
    r
}

/// The exit code once the child has ended; -1 for a signal. The child stays unreaped, so that its
/// id, which is also its group's, cannot become somebody else's before the group is ended.
fn ended(child: &Child) -> Option<i32> {
    // SAFETY: `info` is plain data that waitid fills in; the child is ours and not reaped yet.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let r = libc::waitid(libc::P_PID, child.id(), &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT);
        (r == 0 && info.si_pid != 0).then_some(if info.si_code == libc::CLD_EXITED { info.si_status } else { -1 })
    }
}

fn forward(mut from: impl Read + Send + 'static, to: Sender<Event>, event: fn(Vec<u8>) -> Event) {
    std::thread::spawn(move || {
        let mut buf = vec![0; 64 << 10];
        while let Ok(n) = from.read(&mut buf) {
            if n == 0 || to.send(event(buf[..n].to_vec())).is_err() {
                return;
            }
        }
    });
}

fn follow(child: &Child, job: &Job, cancel: &Cancel, rx: &Receiver<Event>, on_stdout: &mut dyn FnMut(&[u8]) -> bool) -> Result<Output, Stop> {
    let start = Instant::now();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut exited: Option<(Instant, i32)> = None;
    let mut open = true;
    loop {
        if cancel.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        if start.elapsed() > job.timeout {
            return Err(Stop::TimedOut);
        }
        if open {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Event::Out(b)) => {
                    if stdout.len() + b.len() > job.max_output {
                        return Err(Stop::TooMuch);
                    }
                    stdout.extend_from_slice(&b);
                    if on_stdout(&b) {
                        return Ok(Output { code: None, stdout, stderr: text(stderr) });
                    }
                }
                // The end of it says what went wrong.
                Ok(Event::Err(b)) => {
                    stderr.extend_from_slice(&b);
                    let extra = stderr.len().saturating_sub(MAX_STDERR);
                    stderr.drain(..extra);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => open = false,
            }
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
        if exited.is_none() {
            exited = ended(child).map(|code| (Instant::now(), code));
        }
        if let Some((at, code)) = exited
            && (!open || at.elapsed() > DRAIN)
        {
            if open {
                // Something it started still holds the output.
                signal(child, libc::SIGKILL);
            }
            return Ok(Output { code: Some(code), stdout, stderr: text(stderr) });
        }
    }
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

fn signal(child: &Child, signal: i32) {
    // SAFETY: the child leads its own process group; no memory is involved.
    unsafe {
        libc::killpg(child.id() as i32, signal);
    }
}
