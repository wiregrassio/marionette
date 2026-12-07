//! Configuration: the six environment keys init validates, and the ready file that carries the
//! validated copy to every session. One serializer and one parser for the ready file live
//! here, so the two sides cannot disagree about its format.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The directory init owns: the ready file, the vitals file, and the children's HOME.
pub const RUN_DIR: &str = "/run/marionette";
/// This build's version, the value of the ready file's `version` key.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const READY_FILE: &str = "ready";
const READY_TMP: &str = "ready.tmp";
const MAX_SECONDS: u64 = 86_400;
const MIN_OUTPUT_BYTES: u64 = 1_024;
const MAX_OUTPUT_BYTES: u64 = 8_388_608;

/// The ordered keys of the ready file. `render` and `parse` both use this list.
const READY_KEYS: [&str; 10] = [
    "version",
    "init_pid",
    "init_start_ticks",
    "target",
    "git_identity",
    "run_timeout_max_s",
    "output_max_bytes",
    "clone_timeout_s",
    "jitter",
    "path",
];

/// The children's HOME directory inside the run directory.
pub fn home_dir(run_dir: &Path) -> PathBuf {
    run_dir.join("home")
}

/// How `/target` is acquired.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetMode {
    /// The operator mounted the target; use it as it is.
    Attach,
    /// Clone this source into an empty volume.
    Clone(String),
}

impl fmt::Display for TargetMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TargetMode::Attach => f.write_str("attach"),
            TargetMode::Clone(source) => write!(f, "clone:{source}"),
        }
    }
}

/// The git author and committer `run` children see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Identity {
    /// No identity is set; git will refuse to commit and say why.
    None,
    /// A name and an email.
    Person {
        /// The author and committer name.
        name: String,
        /// The author and committer email.
        email: String,
    },
}

impl fmt::Display for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Identity::None => f.write_str("none"),
            Identity::Person { name, email } => write!(f, "{name} <{email}>"),
        }
    }
}

/// The validated configuration. Every field came from a required key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// `MARIONETTE_TARGET`.
    pub target: TargetMode,
    /// `MARIONETTE_GIT_IDENTITY`.
    pub identity: Identity,
    /// `MARIONETTE_RUN_TIMEOUT_MAX_S`.
    pub run_timeout_max_s: u64,
    /// `MARIONETTE_OUTPUT_MAX_BYTES`.
    pub output_max_bytes: usize,
    /// `MARIONETTE_CLONE_TIMEOUT_S`.
    pub clone_timeout_s: u64,
    /// `MARIONETTE_JITTER`: None for `off`, else the Jitter config path.
    pub jitter: Option<PathBuf>,
    /// Init's `PATH`, handed to every `run` child.
    pub path: String,
}

/// A configuration key that failed validation, and why.
#[derive(Debug, PartialEq, Eq)]
pub struct ConfigError {
    /// The environment variable or ready-file key at fault.
    pub key: String,
    /// What was wrong with it.
    pub reason: String,
}

impl ConfigError {
    fn new(key: &str, reason: impl Into<String>) -> Self {
        ConfigError {
            key: key.to_string(),
            reason: reason.into(),
        }
    }
}

impl Config {
    /// Build a config from an environment lookup. The lookup is the only input, apart from
    /// one filesystem fact: a configured Jitter config file must exist.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Config, ConfigError> {
        let required = |key: &str| -> Result<String, ConfigError> {
            let value = get(key).ok_or_else(|| ConfigError::new(key, "not set"))?;
            check_value(key, &value)?;
            Ok(value)
        };
        Ok(Config {
            target: parse_target("MARIONETTE_TARGET", &required("MARIONETTE_TARGET")?)?,
            identity: parse_identity(
                "MARIONETTE_GIT_IDENTITY",
                &required("MARIONETTE_GIT_IDENTITY")?,
            )?,
            run_timeout_max_s: parse_int(
                "MARIONETTE_RUN_TIMEOUT_MAX_S",
                &required("MARIONETTE_RUN_TIMEOUT_MAX_S")?,
                1,
                MAX_SECONDS,
            )?,
            output_max_bytes: parse_int(
                "MARIONETTE_OUTPUT_MAX_BYTES",
                &required("MARIONETTE_OUTPUT_MAX_BYTES")?,
                MIN_OUTPUT_BYTES,
                MAX_OUTPUT_BYTES,
            )? as usize,
            clone_timeout_s: parse_int(
                "MARIONETTE_CLONE_TIMEOUT_S",
                &required("MARIONETTE_CLONE_TIMEOUT_S")?,
                1,
                MAX_SECONDS,
            )?,
            jitter: existing_file(
                "MARIONETTE_JITTER",
                parse_jitter("MARIONETTE_JITTER", &required("MARIONETTE_JITTER")?)?,
            )?,
            path: required("PATH")?,
        })
    }
}

/// A configured Jitter config must exist when init validates it. Only `from_lookup` asks:
/// the ready file's parser does not, so a session never depends on the file still being there.
fn existing_file(key: &str, path: Option<PathBuf>) -> Result<Option<PathBuf>, ConfigError> {
    match path {
        Some(path) if !path.is_file() => Err(ConfigError::new(
            key,
            format!("{} is not a file", path.display()),
        )),
        other => Ok(other),
    }
}

/// The checks every value passes: present, not a placeholder, one line.
fn check_value(key: &str, value: &str) -> Result<(), ConfigError> {
    if value.is_empty() {
        return Err(ConfigError::new(key, "empty"));
    }
    if value.starts_with("SENTINEL_") {
        return Err(ConfigError::new(key, "still a SENTINEL placeholder"));
    }
    if value.chars().any(char::is_control) {
        return Err(ConfigError::new(key, "contains a control character"));
    }
    Ok(())
}

fn parse_target(key: &str, value: &str) -> Result<TargetMode, ConfigError> {
    if value == "attach" {
        return Ok(TargetMode::Attach);
    }
    match value.strip_prefix("clone:") {
        Some(source) if !source.is_empty() => Ok(TargetMode::Clone(source.to_string())),
        _ => Err(ConfigError::new(
            key,
            "must be `attach` or `clone:<source>`",
        )),
    }
}

fn parse_identity(key: &str, value: &str) -> Result<Identity, ConfigError> {
    if value == "none" {
        return Ok(Identity::None);
    }
    let bad = || ConfigError::new(key, "must be `none` or `Name <email>`");
    let body = value.strip_suffix('>').ok_or_else(bad)?;
    let (name, email) = body.split_once(" <").ok_or_else(bad)?;
    let (name, email) = (name.trim(), email.trim());
    if name.is_empty() || email.is_empty() || email.contains(['<', '>', ' ']) {
        return Err(bad());
    }
    Ok(Identity::Person {
        name: name.to_string(),
        email: email.to_string(),
    })
}

fn parse_int(key: &str, value: &str, min: u64, max: u64) -> Result<u64, ConfigError> {
    let range = || ConfigError::new(key, format!("must be an integer from {min} to {max}"));
    let n: u64 = value.parse().map_err(|_| range())?;
    if n < min || n > max {
        return Err(range());
    }
    Ok(n)
}

fn parse_jitter(key: &str, value: &str) -> Result<Option<PathBuf>, ConfigError> {
    if value == "off" {
        return Ok(None);
    }
    if !value.starts_with('/') {
        return Err(ConfigError::new(key, "must be `off` or an absolute path"));
    }
    Ok(Some(PathBuf::from(value)))
}

/// The ready file: who published it, and the config they validated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ready {
    /// The version of the init that wrote the file.
    pub version: String,
    /// Init's pid.
    pub init_pid: i32,
    /// Init's start time in clock ticks, from `/proc/<pid>/stat`.
    pub init_start_ticks: u64,
    /// The validated configuration.
    pub config: Config,
}

/// Why a ready file could not be used.
#[derive(Debug)]
pub struct NotReady(pub String);

impl Ready {
    /// Serialize. The key order is `READY_KEYS`.
    pub fn render(&self) -> String {
        let c = &self.config;
        let jitter = c
            .jitter
            .as_ref()
            .map_or("off".to_string(), |p| p.display().to_string());
        let values: [&dyn fmt::Display; 10] = [
            &self.version,
            &self.init_pid,
            &self.init_start_ticks,
            &c.target,
            &c.identity,
            &c.run_timeout_max_s,
            &c.output_max_bytes,
            &c.clone_timeout_s,
            &jitter,
            &c.path,
        ];
        let mut text = String::new();
        for (key, value) in READY_KEYS.iter().zip(values) {
            use fmt::Write;
            let _ = writeln!(text, "{key}={value}");
        }
        text
    }

    /// Parse what `render` wrote. Exactly the ten keys of `READY_KEYS`, in order, each valid.
    pub fn parse(text: &str) -> Result<Ready, ConfigError> {
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() != READY_KEYS.len() {
            return Err(ConfigError::new(
                "ready",
                format!("expected {} lines", READY_KEYS.len()),
            ));
        }
        let mut values = Vec::with_capacity(READY_KEYS.len());
        for (line, key) in lines.iter().zip(READY_KEYS) {
            let value = line
                .strip_prefix(key)
                .and_then(|rest| rest.strip_prefix('='))
                .ok_or_else(|| ConfigError::new(key, "missing or out of order"))?;
            check_value(key, value)?;
            values.push(value);
        }
        Ok(Ready {
            version: values[0].to_string(),
            init_pid: parse_int(READY_KEYS[1], values[1], 1, i32::MAX as u64)? as i32,
            init_start_ticks: parse_int(READY_KEYS[2], values[2], 0, u64::MAX)?,
            config: Config {
                target: parse_target(READY_KEYS[3], values[3])?,
                identity: parse_identity(READY_KEYS[4], values[4])?,
                run_timeout_max_s: parse_int(READY_KEYS[5], values[5], 1, MAX_SECONDS)?,
                output_max_bytes: parse_int(
                    READY_KEYS[6],
                    values[6],
                    MIN_OUTPUT_BYTES,
                    MAX_OUTPUT_BYTES,
                )? as usize,
                clone_timeout_s: parse_int(READY_KEYS[7], values[7], 1, MAX_SECONDS)?,
                jitter: parse_jitter(READY_KEYS[8], values[8])?,
                path: values[9].to_string(),
            },
        })
    }

    /// Write the file atomically into `run_dir`.
    pub fn publish(&self, run_dir: &Path) -> io::Result<()> {
        let tmp = run_dir.join(READY_TMP);
        fs::write(&tmp, self.render())?;
        fs::rename(&tmp, run_dir.join(READY_FILE))
    }

    /// Remove the ready file and its temporary file. A file already absent is the goal state.
    pub fn clear(run_dir: &Path) -> io::Result<()> {
        Self::retract(run_dir)?;
        match fs::remove_file(run_dir.join(READY_TMP)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Remove the file. A file that is already absent is the goal state.
    pub fn retract(run_dir: &Path) -> io::Result<()> {
        match fs::remove_file(run_dir.join(READY_FILE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Load the file and require that the init it names is this version, still alive (not a
    /// zombie), and has the recorded start time.
    pub fn load_live(run_dir: &Path) -> Result<Ready, NotReady> {
        let path = run_dir.join(READY_FILE);
        let text = fs::read_to_string(&path)
            .map_err(|e| NotReady(format!("no ready file at {}: {e}", path.display())))?;
        let ready = Ready::parse(&text)
            .map_err(|e| NotReady(format!("ready file key `{}`: {}", e.key, e.reason)))?;
        if ready.version != VERSION {
            return Err(NotReady(format!(
                "ready file is from version {}, this binary is {VERSION}",
                ready.version
            )));
        }
        let (ticks, state) = start_ticks_and_state(ready.init_pid)
            .map_err(|e| NotReady(format!("init pid {} is not running: {e}", ready.init_pid)))?;
        if ticks != ready.init_start_ticks {
            return Err(NotReady(format!(
                "pid {} is not the init that wrote the ready file",
                ready.init_pid
            )));
        }
        if state == 'Z' {
            return Err(NotReady(format!("init pid {} is a zombie", ready.init_pid)));
        }
        Ok(ready)
    }
}

/// The start time of `pid` in clock ticks since boot.
pub fn start_ticks(pid: i32) -> io::Result<u64> {
    start_ticks_and_state(pid).map(|(ticks, _)| ticks)
}

/// The start time and process state of `pid`.
fn start_ticks_and_state(pid: i32) -> io::Result<(u64, char)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    parse_start_ticks_and_state(&stat)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unreadable /proc stat line"))
}

/// Field 22 (start time) and field 3 (state) of a `/proc/<pid>/stat` line. The command name
/// (field 2) may contain spaces and parentheses, so fields are counted from the last `)`.
pub fn parse_start_ticks(stat: &str) -> Option<u64> {
    parse_start_ticks_and_state(stat).map(|(ticks, _)| ticks)
}

fn parse_start_ticks_and_state(stat: &str) -> Option<(u64, char)> {
    let after_comm = &stat[stat.rfind(')')? + 1..];
    let mut fields = after_comm.split_ascii_whitespace();
    let state = fields.next()?.chars().next()?;
    let ticks = fields.nth(18)?.parse().ok()?;
    Some((ticks, state))
}
