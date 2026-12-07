//! Child processes. The only place a program is started: its own session and process group,
//! stdin from /dev/null, a closed environment, a deadline, bounded capture, and a group kill
//! when the call ends for any reason. A call leaves no process behind.

use std::collections::VecDeque;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::sys;

/// The line that stands where the middle of a long stream was dropped.
pub const CUT_MARKER: &str = "\n[... cut ...]\n";
/// How long to wait for the output pipes to close after the process group is killed. Only a
/// process that left the group can hold them open longer; it is init's sweep's to kill.
const DRAIN: Duration = Duration::from_millis(1_000);

/// What to run and under which bounds.
pub struct Spec<'a> {
    /// Program and arguments.
    pub argv: &'a [String],
    /// Working directory.
    pub cwd: &'a Path,
    /// The child's whole environment.
    pub env: &'a [(String, String)],
    /// The deadline.
    pub timeout: Duration,
    /// Most bytes of each stream to keep.
    pub keep_bytes: usize,
}

/// One captured stream.
#[derive(Debug)]
pub struct Stream {
    /// The kept text: everything, or head and tail around `CUT_MARKER`.
    pub text: String,
    /// The true number of bytes the child wrote.
    pub total: u64,
    /// Whether `text` is less than everything.
    pub truncated: bool,
}

/// How a started child ended.
#[derive(Debug)]
pub struct Done {
    /// The exit code, when the child exited on its own.
    pub exit_code: Option<i32>,
    /// The signal that killed it, when one did.
    pub signal: Option<i32>,
    /// Whether the deadline killed it.
    pub timed_out: bool,
    /// Wall time from spawn to reap.
    pub duration: Duration,
    /// Captured stdout.
    pub stdout: Stream,
    /// Captured stderr.
    pub stderr: Stream,
}

/// Why a child could not be started.
#[derive(Debug)]
pub enum SpawnError {
    /// The program does not exist.
    NotFound(String),
    /// The program is not executable by this user.
    Denied(String),
    /// Anything else the OS refused.
    Other(String),
}

/// Run one program to its end or its deadline. `on_group` receives `Some(pgid)` right after
/// spawn and `None` right after the leader is reaped.
pub fn run(spec: &Spec, on_group: &dyn Fn(Option<i32>)) -> Result<Done, SpawnError> {
    let Some(program) = spec.argv.first() else {
        return Err(SpawnError::Other("empty argv".to_string()));
    };
    let mut cmd = Command::new(program);
    cmd.args(&spec.argv[1..])
        .current_dir(spec.cwd)
        .env_clear()
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    sys::isolate(&mut cmd);

    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => SpawnError::NotFound(format!("`{program}`: {e}")),
        io::ErrorKind::PermissionDenied => SpawnError::Denied(format!("`{program}`: {e}")),
        _ => SpawnError::Other(format!("`{program}`: {e}")),
    })?;
    // The child called setsid, so its pid is its process group id.
    let pgid = child.id() as i32;
    on_group(Some(pgid));

    let stdout = capture(child.stdout.take(), spec.keep_bytes);
    let stderr = capture(child.stderr.take(), spec.keep_bytes);

    let timed_out = match wait_deadline(pgid, spec.timeout) {
        Ok(exited) => !exited,
        Err(e) => {
            sys::kill_group(pgid);
            let _ = child.wait();
            on_group(None);
            return Err(SpawnError::Other(format!("cannot watch `{program}`: {e}")));
        }
    };
    // Exit, deadline, or cancellation: the whole group goes, so nothing outlives the call and
    // nothing keeps the pipes open.
    sys::kill_group(pgid);
    let status = child.wait();
    on_group(None);
    let drain_deadline = Instant::now() + DRAIN;
    let status = status.map_err(|e| SpawnError::Other(format!("wait failed: {e}")))?;
    let duration = started.elapsed();

    use std::os::unix::process::ExitStatusExt;
    Ok(Done {
        exit_code: status.code(),
        signal: status.signal(),
        timed_out,
        duration,
        stdout: stdout.finish(drain_deadline),
        stderr: stderr.finish(drain_deadline),
    })
}

/// Block until the process exits (true) or the timeout passes (false).
fn wait_deadline(pid: i32, timeout: Duration) -> io::Result<bool> {
    let pidfd = sys::pidfd_open(pid)?;
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        // poll takes whole milliseconds; round up so a 0.4 ms remainder does not spin.
        let ms = left.as_millis().min(i32::MAX as u128) as i32 + i32::from(left.subsec_nanos() > 0);
        if sys::wait_readable(&pidfd, ms)? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
    }
}

/// A stream being drained on its own thread.
struct Capture {
    kept: Arc<Mutex<Kept>>,
    done: mpsc::Receiver<bool>,
}

/// Start draining `pipe`. The whole stream is read so the child never blocks on a full pipe;
/// only the head and tail are kept.
fn capture<R: Read + Send + 'static>(pipe: Option<R>, keep: usize) -> Capture {
    let kept = Arc::new(Mutex::new(Kept::new(keep)));
    let (tx, done) = mpsc::channel();
    if let Some(mut pipe) = pipe {
        let sink = Arc::clone(&kept);
        thread::spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            let clean = loop {
                match pipe.read(&mut buf) {
                    Ok(0) => break true,
                    Ok(n) => sink
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(&buf[..n]),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break false,
                }
            };
            let _ = tx.send(clean);
        });
    }
    Capture { kept, done }
}

impl Capture {
    /// Wait for the stream to close by `deadline`, and return what was kept. A stream still
    /// open after the deadline, or one that ended on a read error, is reported as truncated.
    fn finish(self, deadline: Instant) -> Stream {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let clean = self.done.recv_timeout(remaining).unwrap_or(false);
        let kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let mut stream = kept.render();
        stream.truncated |= !clean;
        stream
    }
}

/// The first `keep` bytes of a stream and a ring of its last `keep` bytes.
struct Kept {
    keep: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: u64,
}

impl Kept {
    fn new(keep: usize) -> Kept {
        Kept {
            keep,
            head: Vec::new(),
            tail: VecDeque::new(),
            total: 0,
        }
    }

    fn push(&mut self, mut bytes: &[u8]) {
        self.total += bytes.len() as u64;
        let room = self.keep - self.head.len();
        let take = room.min(bytes.len());
        self.head.extend_from_slice(&bytes[..take]);
        bytes = &bytes[take..];
        if !bytes.is_empty() {
            self.tail.extend(bytes);
            let excess = self.tail.len().saturating_sub(self.keep);
            if excess > 0 {
                self.tail.drain(..excess);
            }
        }
    }

    fn render(&self) -> Stream {
        let whole = String::from_utf8_lossy(&self.head);
        if self.tail.is_empty() && whole.len() <= self.keep {
            return Stream {
                text: whole.into_owned(),
                total: self.total,
                truncated: false,
            };
        }
        // Too long, either in raw bytes or after invalid bytes became U+FFFD. Keep the first
        // and last halves of the text, each cut on a character boundary.
        let half = self.keep.saturating_sub(CUT_MARKER.len()) / 2;
        let mut end: Vec<u8> = self.head.clone();
        end.extend(self.tail.iter());
        let end = String::from_utf8_lossy(&end);
        let text = format!("{}{CUT_MARKER}{}", prefix(&whole, half), suffix(&end, half));
        Stream {
            text,
            total: self.total,
            truncated: true,
        }
    }
}

/// The longest prefix of `s` of at most `max` bytes that ends on a character boundary.
pub fn prefix(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// The longest suffix of `s` of at most `max` bytes that starts on a character boundary.
pub fn suffix(s: &str, max: usize) -> &str {
    let mut start = s.len().saturating_sub(max);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}
