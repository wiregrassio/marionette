//! One MCP session over stdio: JSON-RPC 2.0, one message per line. A reader thread turns
//! stdin into messages; the executor (the calling thread) runs requests one at a time in
//! arrival order and writes every response. The reader stays free so it can cancel the call
//! in flight and notice the caller leaving.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::Instant;

use serde_json::{Value, json};

use crate::config::{RUN_DIR, Ready, VERSION};
use crate::log::{self, Level};
use crate::registry::{self, Ctx, Inflight, Tool};
use crate::target;

/// The longest request line accepted, in bytes.
pub const MAX_LINE_BYTES: usize = 8_388_608;
/// MCP protocol versions this server speaks, newest first.
pub const PROTOCOL_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// The orientation pushed to every client in the `initialize` result.
pub const INSTRUCTIONS: &str = "Marionette gives you tools on one target directory inside a \
container. Paths are relative to the target root; use \".\" for the root itself. Call `inspect` \
first: it reports the target, its git state, which programs exist, and the limits. `run` takes \
an argument vector and implies no shell; for a pipeline pass [\"sh\", \"-c\", \"...\"] when \
`inspect` lists `sh`. Git is a program: stage and commit with `run` and [\"git\", ...]. Every \
`run` needs `cwd` and `timeout_s`, and when the call ends its whole process group is killed, so \
nothing keeps running between calls. A result whose first block starts with `error:` failed; \
the word after it is a stable slug saying how.";

const EXIT_OK: i32 = 0;
const EXIT_PROTOCOL: i32 = 65;
const EXIT_UNAVAILABLE: i32 = 69;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// What the reader hands the executor.
enum Incoming {
    /// A parsed JSON value, not yet checked for shape.
    Message(Value),
    /// A line that cannot be a message; the session ends after answering it.
    Fault { code: i64, detail: String },
}

/// Which request is executing and which queued requests were cancelled before they started.
#[derive(Default)]
struct Pending {
    executing: Option<Value>,
    cancelled: Vec<Value>,
}

impl Pending {
    /// Whether `id` was cancelled while queued. Asking consumes the cancellation.
    fn take_cancelled(&mut self, id: &Value) -> bool {
        match self.cancelled.iter().position(|c| c == id) {
            Some(at) => {
                self.cancelled.swap_remove(at);
                true
            }
            None => false,
        }
    }
}

/// State the reader and executor share.
struct Shared {
    pending: Mutex<Pending>,
    inflight: Inflight,
    calls: AtomicU64,
    /// Set by the reader when stdin closes: the caller is gone.
    hung_up: AtomicBool,
}

impl Shared {
    fn pending(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The `mcp` subcommand: gate on a live init, then serve stdin until it closes.
pub fn main() -> i32 {
    let run_dir = Path::new(RUN_DIR);
    let ready = match Ready::load_live(run_dir) {
        Ok(ready) => ready,
        Err(not_ready) => {
            log::event(Level::Error, "not_ready", &[("detail", &not_ready.0)]);
            return EXIT_UNAVAILABLE;
        }
    };
    let root = match fs::canonicalize(target::ROOT) {
        Ok(root) => root,
        Err(e) => {
            log::event(
                Level::Error,
                "not_ready",
                &[("detail", &format!("{}: {e}", target::ROOT))],
            );
            return EXIT_UNAVAILABLE;
        }
    };
    log::event(Level::Info, "session_start", &[("version", VERSION)]);
    serve(
        &ready,
        root,
        run_dir.to_path_buf(),
        io::stdin(),
        io::stdout(),
        true,
    )
}

/// Serve one session on the given streams and return the process exit code. At end of input
/// the call in flight is killed and queued requests are dropped; the executor finishes the
/// handler it is in (so a file replacement is never left half done) and returns without
/// writing a response.
///
/// `_exit_on_eof` is accepted for signature stability but unused: the reader always returns
/// to the executor instead of calling `process::exit`, so a file replacement in progress is
/// never abandoned.
pub fn serve<R, W>(
    ready: &Ready,
    root: PathBuf,
    run_dir: PathBuf,
    input: R,
    mut output: W,
    _exit_on_eof: bool,
) -> i32
where
    R: Read + Send + 'static,
    W: Write,
{
    let shared = Arc::new(Shared {
        pending: Mutex::new(Pending::default()),
        inflight: Inflight::default(),
        calls: AtomicU64::new(0),
        hung_up: AtomicBool::new(false),
    });
    let (tx, rx) = mpsc::channel();
    let reader_shared = Arc::clone(&shared);
    thread::spawn(move || read_loop(input, &tx, &reader_shared));

    let tools = registry::tools(ready);
    let ctx = Ctx {
        ready,
        root,
        run_dir,
        inflight: &shared.inflight,
    };
    let mut initialized = false;
    for incoming in rx {
        if shared.hung_up.load(Ordering::SeqCst) {
            break;
        }
        let step = match incoming {
            Incoming::Fault { code, detail } => Step::Fault {
                id: Value::Null,
                code,
                detail,
            },
            Incoming::Message(message) => handle(&message, &tools, &ctx, &shared, &mut initialized),
        };
        match step {
            Step::Silent => {}
            Step::Respond(_) if shared.hung_up.load(Ordering::SeqCst) => break,
            Step::Respond(response) => {
                if send(&mut output, &response).is_err() {
                    return end_session(&shared, "eof", EXIT_OK);
                }
            }
            Step::Fault { id, code, detail } => {
                let _ = send(&mut output, &error_response(&id, code, &detail));
                log::event(
                    Level::Error,
                    "protocol_fault",
                    &[("code", &code.to_string()), ("detail", &detail)],
                );
                return end_session(&shared, "fault", EXIT_PROTOCOL);
            }
        }
    }
    end_session(&shared, "eof", EXIT_OK)
}

fn end_session(shared: &Shared, reason: &str, code: i32) -> i32 {
    let calls = shared.calls.load(Ordering::SeqCst).to_string();
    log::event(
        Level::Info,
        "session_end",
        &[("reason", reason), ("calls", &calls)],
    );
    code
}

/// What the executor does with one message.
enum Step {
    /// Nothing is written (a notification, or a cancelled request).
    Silent,
    /// Write this response and continue.
    Respond(Value),
    /// Write this error, then end the session.
    Fault {
        id: Value,
        code: i64,
        detail: String,
    },
}

fn send<W: Write>(output: &mut W, message: &Value) -> io::Result<()> {
    let mut line = message.to_string();
    line.push('\n');
    output.write_all(line.as_bytes())?;
    output.flush()
}

fn error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn result_response(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// Read stdin to its end. Cancellations are acted on here, at once; everything else is
/// forwarded in order. At end of input the caller is gone: set hung_up, cancel any in-flight
/// call, and return. The executor finishes the handler it is in and returns.
fn read_loop<R: Read>(input: R, tx: &mpsc::Sender<Incoming>, shared: &Shared) {
    let mut reader = BufReader::new(input);
    loop {
        let mut line = Vec::new();
        let limit = MAX_LINE_BYTES as u64 + 1;
        match reader.by_ref().take(limit).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.len() > MAX_LINE_BYTES {
            let detail = format!("request line exceeds {MAX_LINE_BYTES} bytes");
            shared.inflight.kill();
            let _ = tx.send(Incoming::Fault {
                code: INVALID_REQUEST,
                detail,
            });
            return;
        }
        let message = match serde_json::from_slice::<Value>(&line) {
            Ok(message) => message,
            Err(e) => {
                shared.inflight.kill();
                let _ = tx.send(Incoming::Fault {
                    code: PARSE_ERROR,
                    detail: format!("not JSON: {e}"),
                });
                return;
            }
        };
        note_cancellation(&message, shared);
        if tx.send(Incoming::Message(message)).is_err() {
            return;
        }
    }
    shared.hung_up.store(true, Ordering::SeqCst);
    shared.inflight.cancel();
}

/// If `message` is `notifications/cancelled`, kill the named request if it is executing, or
/// mark it so the executor drops it when its turn comes.
fn note_cancellation(message: &Value, shared: &Shared) {
    if message["method"] != "notifications/cancelled" {
        return;
    }
    let id = &message["params"]["requestId"];
    if id.is_null() {
        return;
    }
    let mut pending = shared.pending();
    if pending.executing.as_ref() == Some(id) {
        shared.inflight.cancel();
    } else {
        pending.cancelled.push(id.clone());
    }
}

fn handle(
    message: &Value,
    tools: &[Tool],
    ctx: &Ctx,
    shared: &Shared,
    initialized: &mut bool,
) -> Step {
    let fault = |id: &Value, detail: &str| Step::Fault {
        id: id.clone(),
        code: INVALID_REQUEST,
        detail: detail.to_string(),
    };
    let Some(method) = message["method"].as_str() else {
        return fault(&Value::Null, "not a JSON-RPC request: no string `method`");
    };
    if !message.is_object() || message["jsonrpc"] != "2.0" {
        return fault(&Value::Null, "not a JSON-RPC 2.0 request object");
    }
    let Some(id) = message.get("id") else {
        return Step::Silent;
    };
    if !(id.is_string() || id.is_i64() || id.is_u64()) {
        return fault(&Value::Null, "request `id` must be a string or an integer");
    }
    // A request cancelled while it waited in the queue is dropped, whatever its method.
    if shared.pending().take_cancelled(id) {
        return Step::Silent;
    }
    match method {
        "ping" => Step::Respond(result_response(id, json!({}))),
        "initialize" if *initialized => fault(id, "`initialize` was already called"),
        "initialize" => {
            *initialized = true;
            Step::Respond(result_response(id, initialize_result(&message["params"])))
        }
        "tools/list" | "tools/call" if !*initialized => {
            fault(id, "`initialize` must come before any tool request")
        }
        "tools/list" => {
            let listed: Vec<Value> = tools.iter().map(Tool::describe).collect();
            Step::Respond(result_response(id, json!({"tools": listed})))
        }
        "tools/call" => call(id, &message["params"], tools, ctx, shared),
        other => Step::Respond(error_response(
            id,
            METHOD_NOT_FOUND,
            &format!("unknown method `{other}`"),
        )),
    }
}

fn initialize_result(params: &Value) -> Value {
    let asked = params["protocolVersion"].as_str().unwrap_or("");
    let version = PROTOCOL_VERSIONS
        .iter()
        .find(|v| **v == asked)
        .copied()
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "marionette", "version": VERSION},
        "instructions": INSTRUCTIONS,
    })
}

fn call(id: &Value, params: &Value, tools: &[Tool], ctx: &Ctx, shared: &Shared) -> Step {
    let invalid = |detail: String| Step::Respond(error_response(id, INVALID_PARAMS, &detail));
    let Some(name) = params["name"].as_str() else {
        return invalid("`params.name` must be a string".to_string());
    };
    let Some(tool) = tools.iter().find(|t| t.name == name) else {
        return invalid(format!("unknown tool `{name}`"));
    };
    let args = match tool.validate(&params["arguments"]) {
        Ok(args) => args,
        Err(detail) => return invalid(detail),
    };
    {
        // Checked again under the same lock that marks the request executing, so a
        // cancellation can never fall between the two.
        let mut pending = shared.pending();
        if pending.take_cancelled(id) {
            return Step::Silent;
        }
        pending.executing = Some(id.clone());
        ctx.inflight.begin();
    }
    // The reader sets `hung_up` before it cancels, so a call that begins after the caller
    // left stops here, and one that began just before is killed through `inflight`.
    if shared.hung_up.load(Ordering::SeqCst) {
        return Step::Silent;
    }
    let started = Instant::now();
    let outcome = (tool.handler)(ctx, &args);
    shared.pending().executing = None;
    shared.calls.fetch_add(1, Ordering::SeqCst);

    let result = registry::render(&outcome);
    let slug = outcome
        .as_ref()
        .err()
        .map_or("-", |fail| fail.slug.as_str());
    log::event(
        Level::Info,
        "tool_call",
        &[
            ("tool", tool.name),
            ("id", &id.to_string()),
            ("ok", &outcome.is_ok().to_string()),
            ("slug", slug),
            ("duration_ms", &started.elapsed().as_millis().to_string()),
            ("bytes", &registry::rendered_bytes(&result).to_string()),
        ],
    );
    // A cancelled `run` was killed on request; MCP says a cancelled request gets no response.
    if tool.cancellable && ctx.inflight.was_cancelled() {
        return Step::Silent;
    }
    Step::Respond(result_response(id, result))
}
