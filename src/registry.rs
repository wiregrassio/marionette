//! The tool table: the single definition of every tool. The `tools/list` schema and the
//! argument validator are both derived from each tool's parameter list, so a tool's name,
//! parameters, and bounds are written exactly once.

use std::fmt;
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{Map, Value, json};

use crate::config::Ready;
use crate::tools;

/// The `path` parameter shared by every file tool.
pub const PATH_PARAM: Param = Param {
    name: "path",
    kind: Kind::Str { non_empty: true },
    required: true,
    about: "Path relative to the target root, or absolute under it.",
};

/// The closed set of tool error slugs. A slug never changes meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Slug {
    OutsideTarget,
    NotFound,
    NotAFile,
    NotADirectory,
    IsADirectory,
    NotUtf8,
    TooLarge,
    LineTooLong,
    OutOfRange,
    InvalidPattern,
    NoMatch,
    AmbiguousMatch,
    NoChange,
    IoError,
    ProgramNotFound,
    PermissionDenied,
    SpawnFailed,
    TimedOut,
    KilledBySignal,
    JitterOff,
    VitalsUnavailable,
    VitalsStale,
}

impl Slug {
    /// The slug as it appears on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Slug::OutsideTarget => "outside_target",
            Slug::NotFound => "not_found",
            Slug::NotAFile => "not_a_file",
            Slug::NotADirectory => "not_a_directory",
            Slug::IsADirectory => "is_a_directory",
            Slug::NotUtf8 => "not_utf8",
            Slug::TooLarge => "too_large",
            Slug::LineTooLong => "line_too_long",
            Slug::OutOfRange => "out_of_range",
            Slug::InvalidPattern => "invalid_pattern",
            Slug::NoMatch => "no_match",
            Slug::AmbiguousMatch => "ambiguous_match",
            Slug::NoChange => "no_change",
            Slug::IoError => "io_error",
            Slug::ProgramNotFound => "program_not_found",
            Slug::PermissionDenied => "permission_denied",
            Slug::SpawnFailed => "spawn_failed",
            Slug::TimedOut => "timed_out",
            Slug::KilledBySignal => "killed_by_signal",
            Slug::JitterOff => "jitter_off",
            Slug::VitalsUnavailable => "vitals_unavailable",
            Slug::VitalsStale => "vitals_stale",
        }
    }
}

impl fmt::Display for Slug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A successful tool result: header pairs in contract order, then body blocks.
#[derive(Debug)]
pub struct Reply {
    /// The header's `key: value` lines, in order.
    pub header: Vec<(&'static str, String)>,
    /// The body blocks after the header.
    pub bodies: Vec<String>,
    /// The same result as a JSON document, for tools whose contract defines one.
    pub structured: Option<Value>,
}

impl Reply {
    /// The header as one text block.
    pub fn header_text(&self) -> String {
        self.header
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A failed tool result: a slug, a detail, and for `run` the output captured before failing.
#[derive(Debug)]
pub struct Fail {
    /// Which failure.
    pub slug: Slug,
    /// Human detail for the caller.
    pub detail: String,
    /// What was captured anyway (`run` only).
    pub partial: Option<Reply>,
}

impl Fail {
    /// A failure with no partial output.
    pub fn new(slug: Slug, detail: impl Into<String>) -> Fail {
        Fail {
            slug,
            detail: detail.into(),
            partial: None,
        }
    }
}

/// What a handler returns.
pub type Outcome = Result<Reply, Fail>;

/// The kind of one parameter, with the bounds the schema and the validator both use.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    /// A string; `non_empty` rejects `""`.
    Str {
        /// Whether the empty string is refused.
        non_empty: bool,
    },
    /// An integer within inclusive bounds.
    Int {
        /// Smallest accepted value.
        min: i64,
        /// Largest accepted value.
        max: i64,
    },
    /// A boolean.
    Bool,
    /// A list of strings with at least one item.
    StrList,
}

/// One declared parameter of a tool.
#[derive(Clone, Copy, Debug)]
pub struct Param {
    /// The argument key.
    pub name: &'static str,
    /// Its kind and bounds.
    pub kind: Kind,
    /// Whether a call must supply it.
    pub required: bool,
    /// The description shown to the caller.
    pub about: &'static str,
}

/// What a handler may touch: the validated config, the target root, the run directory, and
/// the session's in-flight record.
pub struct Ctx<'a> {
    /// The ready file this session loaded.
    pub ready: &'a Ready,
    /// The canonical target root.
    pub root: PathBuf,
    /// The run directory.
    pub run_dir: PathBuf,
    /// Where `run` registers its child's process group so the reader thread can kill it.
    pub inflight: &'a Inflight,
}

/// The process group of the `run` child executing right now, if any, and whether the call was
/// cancelled. Shared between a session's reader and executor threads.
#[derive(Default)]
pub struct Inflight {
    state: Mutex<InflightState>,
}

#[derive(Default)]
struct InflightState {
    pgid: Option<i32>,
    cancelled: bool,
}

impl Inflight {
    fn lock(&self) -> std::sync::MutexGuard<'_, InflightState> {
        // A poisoned lock means a thread panicked, and panic is abort: unreachable in release.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Start a new call: forget any earlier cancellation.
    pub fn begin(&self) {
        *self.lock() = InflightState::default();
    }

    /// Record the child's process group. If the call was cancelled before the child existed,
    /// kill it now.
    pub fn set_group(&self, pgid: i32) {
        let mut state = self.lock();
        state.pgid = Some(pgid);
        if state.cancelled {
            crate::sys::kill_group(pgid);
        }
    }

    /// The child is gone; nothing is left to kill.
    pub fn clear_group(&self) {
        self.lock().pgid = None;
    }

    /// Cancel the call in flight: kill its group if it has one.
    pub fn cancel(&self) {
        let mut state = self.lock();
        state.cancelled = true;
        if let Some(pgid) = state.pgid {
            crate::sys::kill_group(pgid);
        }
    }

    /// Kill the group of the call in flight without marking it cancelled. For a protocol
    /// fault: the call was not cancelled by its caller, so it is still answered, as killed.
    pub fn kill(&self) {
        if let Some(pgid) = self.lock().pgid {
            crate::sys::kill_group(pgid);
        }
    }

    /// Whether the call in flight was cancelled.
    pub fn was_cancelled(&self) -> bool {
        self.lock().cancelled
    }
}

/// One tool: its name, description, parameters, and handler.
pub struct Tool {
    /// The frozen tool name.
    pub name: &'static str,
    /// The description shown to the caller.
    pub about: &'static str,
    /// Declared parameters, in schema order.
    pub params: Vec<Param>,
    /// Whether the tool only reads.
    pub read_only: bool,
    /// Whether a cancelled call kills the child and suppresses the response.
    pub cancellable: bool,
    /// The implementation.
    pub handler: fn(&Ctx, &Args) -> Outcome,
}

/// The whole vocabulary, in `tools/list` order. Built per session because one bound
/// (`timeout_s`) comes from the validated config.
pub fn tools(ready: &Ready) -> Vec<Tool> {
    vec![
        tools::inspect::tool(),
        tools::view::list_tool(),
        tools::view::read_tool(),
        tools::view::find_tool(),
        tools::view::search_tool(),
        tools::change::write_tool(),
        tools::change::edit_tool(),
        tools::run::tool(ready.config.run_timeout_max_s),
        tools::vitals::tool(),
    ]
}

impl Tool {
    /// This tool's entry in `tools/list`, derived from its parameter table.
    pub fn describe(&self) -> Value {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for p in &self.params {
            properties.insert(p.name.to_string(), schema_for(p));
            if p.required {
                required.push(Value::from(p.name));
            }
        }
        json!({
            "name": self.name,
            "description": self.about,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": self.read_only },
        })
    }

    /// Check `arguments` against the parameter table. The error names the parameter.
    pub fn validate(&self, arguments: &Value) -> Result<Args, String> {
        let empty = Map::new();
        let given = match arguments {
            Value::Null => &empty,
            Value::Object(map) => map,
            _ => return Err("`arguments` must be an object".to_string()),
        };
        if let Some(key) = given
            .keys()
            .find(|k| !self.params.iter().any(|p| p.name == *k))
        {
            return Err(format!(
                "unknown parameter `{key}` for tool `{}`",
                self.name
            ));
        }
        for p in &self.params {
            match given.get(p.name) {
                Some(value) => check_kind(p, value)?,
                None if p.required => {
                    return Err(format!("missing required parameter `{}`", p.name));
                }
                None => {}
            }
        }
        Ok(Args {
            declared: self.params.clone(),
            given: given.clone(),
        })
    }
}

fn schema_for(p: &Param) -> Value {
    match p.kind {
        Kind::Str { non_empty: true } => {
            json!({"type": "string", "minLength": 1, "description": p.about})
        }
        Kind::Str { non_empty: false } => json!({"type": "string", "description": p.about}),
        Kind::Int { min, max } => {
            json!({"type": "integer", "minimum": min, "maximum": max, "description": p.about})
        }
        Kind::Bool => json!({"type": "boolean", "description": p.about}),
        Kind::StrList => json!({
            "type": "array",
            "items": {"type": "string"},
            "minItems": 1,
            "description": p.about,
        }),
    }
}

fn check_kind(p: &Param, value: &Value) -> Result<(), String> {
    let name = p.name;
    match p.kind {
        Kind::Str { non_empty } => match value.as_str() {
            Some("") if non_empty => Err(format!("parameter `{name}` must not be empty")),
            Some(_) => Ok(()),
            None => Err(format!("parameter `{name}` must be a string")),
        },
        Kind::Int { min, max } => match value.as_i64() {
            Some(n) if n >= min && n <= max => Ok(()),
            _ => Err(format!(
                "parameter `{name}` must be an integer from {min} to {max}"
            )),
        },
        Kind::Bool => match value {
            Value::Bool(_) => Ok(()),
            _ => Err(format!("parameter `{name}` must be a boolean")),
        },
        Kind::StrList => match value.as_array() {
            Some(items) if !items.is_empty() && items.iter().all(Value::is_string) => Ok(()),
            _ => Err(format!(
                "parameter `{name}` must be a non-empty list of strings"
            )),
        },
    }
}

/// Validated arguments. The getters panic when asked for a parameter the tool did not
/// declare with that kind: that is a programming error, and panic is abort.
pub struct Args {
    declared: Vec<Param>,
    given: Map<String, Value>,
}

impl Args {
    fn value(&self, name: &str, want: &str) -> Option<&Value> {
        let declared = self.declared.iter().any(|p| {
            p.name == name
                && matches!(
                    (p.kind, want),
                    (Kind::Str { .. }, "str")
                        | (Kind::Int { .. }, "int")
                        | (Kind::Bool, "bool")
                        | (Kind::StrList, "list")
                )
        });
        if !declared {
            panic!("handler asked for undeclared parameter `{name}` as {want}");
        }
        self.given.get(name)
    }

    fn required<T>(&self, name: &str, found: Option<T>) -> T {
        match found {
            Some(v) => v,
            None => panic!("handler asked for optional parameter `{name}` as required"),
        }
    }

    /// An optional string.
    pub fn opt_str(&self, name: &str) -> Option<&str> {
        self.value(name, "str").and_then(Value::as_str)
    }

    /// A required string.
    pub fn str(&self, name: &str) -> &str {
        self.required(name, self.opt_str(name))
    }

    /// An optional integer.
    pub fn opt_int(&self, name: &str) -> Option<i64> {
        self.value(name, "int").and_then(Value::as_i64)
    }

    /// A required integer.
    pub fn int(&self, name: &str) -> i64 {
        self.required(name, self.opt_int(name))
    }

    /// A required boolean.
    pub fn bool(&self, name: &str) -> bool {
        self.required(name, self.value(name, "bool").and_then(Value::as_bool))
    }

    /// A required list of strings.
    pub fn list(&self, name: &str) -> Vec<String> {
        let items = self.required(name, self.value(name, "list").and_then(Value::as_array));
        items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    }
}

/// Render an outcome as an MCP `tools/call` result.
pub fn render(outcome: &Outcome) -> Value {
    let (is_error, blocks) = match outcome {
        Ok(reply) => (false, reply_blocks(reply)),
        Err(fail) => {
            let mut blocks = vec![format!("error: {}: {}", fail.slug, fail.detail)];
            if let Some(partial) = &fail.partial {
                blocks.extend(reply_blocks(partial));
            }
            (true, blocks)
        }
    };
    let content: Vec<Value> = blocks
        .into_iter()
        .map(|text| json!({"type": "text", "text": text}))
        .collect();
    let mut result = json!({"content": content, "isError": is_error});
    if let Ok(Reply {
        structured: Some(document),
        ..
    }) = outcome
    {
        result["structuredContent"] = document.clone();
    }
    result
}

fn reply_blocks(reply: &Reply) -> Vec<String> {
    let mut blocks = vec![reply.header_text()];
    blocks.extend(reply.bodies.iter().cloned());
    blocks
}

/// The total bytes of text in a rendered result, for the `tool_call` event.
pub fn rendered_bytes(result: &Value) -> usize {
    result["content"].as_array().map_or(0, |blocks| {
        blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .map(str::len)
            .sum()
    })
}
