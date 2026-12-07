//! The container's init. It validates the configuration, acquires the target, starts Jitter,
//! publishes the ready file, and then loops: reap, sweep orphans, watch Jitter, watch for a
//! stop signal. It holds no state a restart would need.

use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::config::{self, Config, RUN_DIR, Ready, VERSION, start_ticks};
use crate::log::{self, Level};
use crate::sys;
use crate::target;
use crate::tools::vitals;

/// How often the init loop runs, in milliseconds.
pub const TICK_MS: u64 = 200;

const EXIT_OK: i32 = 0;
const EXIT_UNAVAILABLE: i32 = 69;
const EXIT_COMPONENT_DIED: i32 = 70;
const EXIT_CONFIG: i32 = 78;

/// A startup failure: the event to emit and the exit code to return.
struct Stop {
    event: &'static str,
    fields: Vec<(&'static str, String)>,
    code: i32,
}

impl Stop {
    fn detail(event: &'static str, code: i32, detail: impl Into<String>) -> Stop {
        Stop {
            event,
            fields: vec![("detail", detail.into())],
            code,
        }
    }
}

/// The `init` subcommand. Returns only to exit.
pub fn main() -> i32 {
    let run_dir = Path::new(RUN_DIR);
    let (ready, jitter_pid, relay_rx) = match start(run_dir, Path::new(target::ROOT)) {
        Ok(started) => started,
        Err(stop) => {
            let fields: Vec<(&str, &str)> =
                stop.fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
            log::event(Level::Error, stop.event, &fields);
            return stop.code;
        }
    };
    supervise(run_dir, &ready, jitter_pid, relay_rx)
}

type Started = (Ready, Option<i32>, Option<mpsc::Receiver<String>>);

/// The startup steps of INTERFACE.md, in order, stopping at the first failure.
fn start(run_dir: &Path, root: &Path) -> Result<Started, Stop> {
    let unwritable =
        |e: io::Error| Stop::detail("run_dir_unwritable", EXIT_UNAVAILABLE, e.to_string());
    fs::create_dir_all(run_dir).map_err(unwritable)?;
    Ready::clear(run_dir).map_err(unwritable)?;
    remove_if_present(&run_dir.join(vitals::VITALS_FILE)).map_err(unwritable)?;
    remove_if_present(&run_dir.join(format!("{}.tmp", vitals::VITALS_FILE))).map_err(unwritable)?;
    remove_dir_if_present(&config::home_dir(run_dir)).map_err(unwritable)?;

    let config = Config::from_lookup(&|key| std::env::var(key).ok()).map_err(config_stop)?;
    sys::install_stop_handlers()
        .map_err(|e| Stop::detail("signal_setup_failed", EXIT_COMPONENT_DIED, e.to_string()))?;

    target::acquire(&config, root).map_err(|e| Stop::detail(e.slug, EXIT_UNAVAILABLE, e.detail))?;

    let home = config::home_dir(run_dir);
    fs::create_dir_all(&home).map_err(unwritable)?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).map_err(unwritable)?;

    let (jitter_pid, relay_rx) = match &config.jitter {
        Some(path) => {
            let (pid, rx) = start_jitter(path, &config.path, run_dir)?;
            (Some(pid), Some(rx))
        }
        None => (None, None),
    };

    let init_pid = sys::pid();
    let ready = Ready {
        version: VERSION.to_string(),
        init_pid,
        init_start_ticks: start_ticks(init_pid).map_err(unwritable)?,
        config,
    };
    ready.publish(run_dir).map_err(unwritable)?;
    log::event(
        Level::Info,
        "ready",
        &[
            ("version", VERSION),
            ("target", &ready.config.target.to_string()),
            ("pid1", &(init_pid == 1).to_string()),
            ("jitter", if jitter_pid.is_some() { "on" } else { "off" }),
        ],
    );
    Ok((ready, jitter_pid, relay_rx))
}

fn config_stop(e: crate::config::ConfigError) -> Stop {
    Stop {
        event: "config_invalid",
        fields: vec![("key", e.key), ("reason", e.reason)],
        code: EXIT_CONFIG,
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn remove_dir_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Start Jitter in its own process group and relay its windows on a thread. Returns its pid
/// and a receiver that fires if the relay thread fails.
fn start_jitter(
    config_path: &Path,
    path_env: &str,
    run_dir: &Path,
) -> Result<(i32, mpsc::Receiver<String>), Stop> {
    let mut cmd = Command::new("jitter");
    cmd.arg("run")
        .arg(config_path)
        .env_clear()
        .env("PATH", path_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    sys::isolate(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| Stop::detail("jitter_spawn_failed", EXIT_COMPONENT_DIED, e.to_string()))?;
    let pid = child.id() as i32;
    let (relay_tx, relay_rx) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        let run_dir = run_dir.to_path_buf();
        thread::spawn(move || {
            if let Err(reason) = relay_vitals(stdout, &run_dir) {
                let _ = relay_tx.send(reason);
            }
        });
    }
    log::event(Level::Info, "jitter_started", &[("pid", &pid.to_string())]);
    // The child is reaped by the init loop's waitpid, never through this handle.
    std::mem::forget(child);
    Ok((pid, relay_rx))
}

/// Read Jitter's line protocol and publish each completed window. Returns Ok(()) on clean
/// end of stream (Jitter exited), or Err with the reason if a read error or a malformed line
/// is encountered.
pub fn relay_vitals<R: Read>(stdout: R, run_dir: &Path) -> Result<(), String> {
    let mut window: Option<u64> = None;
    let mut records: Vec<String> = Vec::new();
    for line in BufReader::new(stdout).lines() {
        let line = line.map_err(|e| format!("read error: {e}"))?;
        let (record, stamp) = line
            .rsplit_once(' ')
            .ok_or_else(|| format!("not `<record> <timestamp>`: {line}"))?;
        let stamp: u64 = stamp
            .parse()
            .map_err(|_| format!("not `<record> <integer timestamp>`: {line}"))?;
        if window != Some(stamp) {
            if let Some(closed) = window {
                publish_vitals(run_dir, closed, &records)?;
            }
            records.clear();
            window = Some(stamp);
        }
        records.push(record.to_string());
    }
    Err("jitter closed its stdout".to_string())
}

fn publish_vitals(run_dir: &Path, window_ns: u64, records: &[String]) -> Result<(), String> {
    let tmp: PathBuf = run_dir.join(format!("{}.tmp", vitals::VITALS_FILE));
    fs::write(&tmp, vitals::render(window_ns, records))
        .and_then(|()| fs::rename(&tmp, run_dir.join(vitals::VITALS_FILE)))
        .map_err(|e| format!("window publish failed: {e}"))
}

/// The init loop. Returns the exit code when a stop signal arrives or a component dies.
fn supervise(
    run_dir: &Path,
    ready: &Ready,
    jitter_pid: Option<i32>,
    relay_rx: Option<mpsc::Receiver<String>>,
) -> i32 {
    let sweeping = ready.init_pid == 1;
    loop {
        if let Some(signal) = sys::stop_signal() {
            log::event(Level::Info, "stopping", &[("signal", &signal.to_string())]);
            if let Some(pid) = jitter_pid {
                sys::kill_group(pid);
            }
            let _ = Ready::retract(run_dir);
            return EXIT_OK;
        }
        while let Some(reaped) = sys::reap_one() {
            if Some(reaped.pid) == jitter_pid {
                log::event(
                    Level::Error,
                    "jitter_exited",
                    &[("detail", &reaped.describe())],
                );
                let _ = Ready::retract(run_dir);
                return EXIT_COMPONENT_DIED;
            }
        }
        if let Some(rx) = &relay_rx
            && let Ok(reason) = rx.try_recv()
        {
            log::event(Level::Error, "vitals_relay_failed", &[("detail", &reason)]);
            let _ = Ready::retract(run_dir);
            return EXIT_COMPONENT_DIED;
        }
        if sweeping && let Err(e) = sweep_orphans(jitter_pid) {
            log::event(
                Level::Error,
                "orphan_sweep_failed",
                &[("detail", &e.to_string())],
            );
            let _ = Ready::retract(run_dir);
            return EXIT_COMPONENT_DIED;
        }
        thread::sleep(Duration::from_millis(TICK_MS));
    }
}

/// Kill every process that reparented to PID 1 and that init did not start. Called only when
/// this process is PID 1: anywhere else, the children of PID 1 are someone else's. Returns
/// Err if /proc cannot be listed.
pub fn sweep_orphans(own_child: Option<i32>) -> Result<(), io::Error> {
    // The guard lives here, at the dangerous act, not only at the call site.
    if sys::pid() != 1 {
        return Ok(());
    }
    let entries = fs::read_dir("/proc")?;
    for entry in entries.filter_map(Result::ok) {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(process) = parse_stat(&stat) else {
            continue;
        };
        if is_orphan(pid, &process, own_child) && sys::kill_pid(pid, libc::SIGKILL) {
            log::event(
                Level::Info,
                "orphan_killed",
                &[("pid", &pid.to_string()), ("comm", &process.comm)],
            );
        }
    }
    Ok(())
}

/// The fields of a `/proc/<pid>/stat` line the sweep needs.
#[derive(Debug, PartialEq, Eq)]
pub struct StatLine {
    /// The command name, without its parentheses.
    pub comm: String,
    /// The one-letter process state; `Z` is a zombie.
    pub state: char,
    /// The parent pid.
    pub ppid: i32,
}

/// Parse a stat line. The command name may contain spaces and parentheses, so it is taken
/// between the first `(` and the last `)`.
pub fn parse_stat(stat: &str) -> Option<StatLine> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let mut rest = stat.get(close + 1..)?.split_ascii_whitespace();
    let state = rest.next()?.chars().next()?;
    let ppid = rest.next()?.parse().ok()?;
    Some(StatLine {
        comm: stat.get(open + 1..close)?.to_string(),
        state,
        ppid,
    })
}

/// Whether the sweep should kill this process: a live child of PID 1 that is neither init
/// itself nor the child init started.
pub fn is_orphan(pid: i32, process: &StatLine, own_child: Option<i32>) -> bool {
    process.ppid == 1 && pid != 1 && Some(pid) != own_child && process.state != 'Z'
}
