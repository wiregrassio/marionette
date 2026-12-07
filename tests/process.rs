//! Process-level tests: the real `marionette` binary, started with a cleared environment,
//! driven over real pipes, against the real `/target` and `/run/marionette` mounts of the test
//! container. Expectations come from `docs/INTERFACE.md` and `docs/DESIGN.md`.
//!
//! Init is not PID 1 here, so the orphan sweep cannot be exercised by these tests.
#![allow(non_snake_case)]
// A test that cannot get what it needs panics; that is how a test fails.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_marionette");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const TARGET: &str = "/target";
const RUN_DIR: &str = "/run/marionette";
const FIELD_VAR: &str = "MARIONETTE_TEST_FIELD";
const READY: &str = "/run/marionette/ready";
const VITALS: &str = "/run/marionette/vitals";
const SIGKILL: i32 = 9;
const SIGTERM: i32 = 15;
const SIGINT: i32 = 2;
const RECV_WITHIN: Duration = Duration::from_secs(10);
const EXIT_WITHIN: Duration = Duration::from_secs(10);
const KEYS: [&str; 6] = [
    "MARIONETTE_TARGET",
    "MARIONETTE_GIT_IDENTITY",
    "MARIONETTE_RUN_TIMEOUT_MAX_S",
    "MARIONETTE_OUTPUT_MAX_BYTES",
    "MARIONETTE_CLONE_TIMEOUT_S",
    "MARIONETTE_JITTER",
];
const TOOL_NAMES: [&str; 9] = [
    "inspect", "list", "read", "find", "search", "write", "edit", "run", "vitals",
];

// ---------------------------------------------------------------------------------------------
// The field: both fixed directories empty before and after every test.

/// Empties `/target` and `/run/marionette` when created and when dropped, after
/// `assert_disposable`. Declare it first in a test so it drops last, after every process guard.
struct Field;

impl Field {
    fn new() -> Field {
        empty_dirs();
        Field
    }
}

impl Drop for Field {
    fn drop(&mut self) {
        empty_dirs();
    }
}

/// Panics unless `MARIONETTE_TEST_FIELD` is `disposable`, so a run outside the test container
/// fails loudly instead of emptying real data at `/target` and `/run/marionette`.
fn assert_disposable() {
    let value = std::env::var(FIELD_VAR).ok();
    if value.as_deref() != Some("disposable") {
        panic!(
            "refusing to run: {FIELD_VAR} is {value:?}, not \"disposable\". It declares that \
             {TARGET} and {RUN_DIR} are scratch mounts this test may empty, and this test would \
             have emptied both. Run the suite with scripts/test.sh or the Dockerfile test stage."
        );
    }
}

fn empty_dirs() {
    assert_disposable();
    for dir in [TARGET, RUN_DIR] {
        for entry in fs::read_dir(dir).expect("fixed directory is readable") {
            let path = entry.expect("directory entry").path();
            let meta = fs::symlink_metadata(&path).expect("entry metadata");
            if meta.is_dir() {
                fs::remove_dir_all(&path).expect("remove directory");
            } else {
                fs::remove_file(&path).expect("remove file");
            }
        }
    }
}

/// A git repository in a temporary directory, removed on drop.
struct Fixture {
    dir: PathBuf,
}

impl Fixture {
    fn repo() -> Fixture {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("marionette-fixture-{}-{n}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        git(&["init", "-q", dir.to_str().unwrap()]);
        fs::write(dir.join("README"), "fixture\n").unwrap();
        git(&["-C", dir.to_str().unwrap(), "add", "README"]);
        git(&[
            "-C",
            dir.to_str().unwrap(),
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "commit",
            "-q",
            "-m",
            "fixture",
        ]);
        Fixture { dir }
    }

    fn source(&self) -> String {
        self.dir.to_str().unwrap().to_string()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A temporary directory of executable scripts, put first on a `PATH`. Removed on drop.
struct FakeBin {
    dir: PathBuf,
}

impl FakeBin {
    fn new() -> FakeBin {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("marionette-fakebin-{}-{n}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        FakeBin { dir }
    }

    /// Install `name` as a shell script with this body.
    fn script(&self, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = self.dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// This directory alone, as a `PATH`.
    fn only(&self) -> String {
        self.dir.to_str().unwrap().to_string()
    }

    /// This directory, then the test process's `PATH`.
    fn first(&self) -> String {
        format!("{}:{}", self.only(), path_var())
    }
}

impl Drop for FakeBin {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn git(args: &[&str]) -> String {
    let out = Command::new("git").args(args).output().expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

// ---------------------------------------------------------------------------------------------
// Configuration.

type Env = Vec<(String, String)>;

fn path_var() -> String {
    std::env::var("PATH").expect("the test process has a PATH")
}

/// A complete, valid attach configuration.
fn valid_env() -> Env {
    vec![
        ("MARIONETTE_TARGET".into(), "attach".into()),
        ("MARIONETTE_GIT_IDENTITY".into(), "none".into()),
        ("MARIONETTE_RUN_TIMEOUT_MAX_S".into(), "60".into()),
        ("MARIONETTE_OUTPUT_MAX_BYTES".into(), "65536".into()),
        ("MARIONETTE_CLONE_TIMEOUT_S".into(), "60".into()),
        ("MARIONETTE_JITTER".into(), "off".into()),
        ("PATH".into(), path_var()),
    ]
}

fn with(mut env: Env, key: &str, value: &str) -> Env {
    env.retain(|(k, _)| k != key);
    env.push((key.into(), value.into()));
    env
}

fn without(mut env: Env, key: &str) -> Env {
    env.retain(|(k, _)| k != key);
    env
}

fn jitter_config() -> String {
    format!(
        "{}/tests/fixtures/jitter.minimal.toml",
        env!("CARGO_MANIFEST_DIR")
    )
}

// ---------------------------------------------------------------------------------------------
// Processes.

/// A pipe drained on its own thread so a child never blocks on it.
struct Captured {
    buf: Arc<Mutex<Vec<u8>>>,
    handle: Option<JoinHandle<()>>,
}

impl Captured {
    fn new<R: Read + Send + 'static>(mut r: R) -> Captured {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&buf);
        let handle = thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match r.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => sink.lock().unwrap().extend_from_slice(&chunk[..n]),
                }
            }
        });
        Captured {
            buf,
            handle: Some(handle),
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.buf.lock().unwrap()).into_owned()
    }

    /// The whole stream, once its writer has closed it.
    fn finish(&mut self) -> String {
        if let Some(handle) = self.handle.take() {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !handle.is_finished() {
                assert!(
                    Instant::now() < deadline,
                    "a captured pipe stayed open after exit"
                );
                thread::sleep(Duration::from_millis(5));
            }
            handle.join().unwrap();
        }
        self.text()
    }
}

fn wait_within(child: &mut Child, within: Duration) -> ExitStatus {
    let deadline = Instant::now() + within;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("process {} did not exit within {within:?}", child.id());
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn command(args: &[&str], env: &Env) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.args(args).env_clear();
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd
}

/// Run a short-lived subcommand to completion: status, stdout, stderr.
fn exec(args: &[&str], env: &Env) -> (ExitStatus, String, String) {
    let mut child = command(args, env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = Captured::new(child.stdout.take().unwrap());
    let mut err = Captured::new(child.stderr.take().unwrap());
    let status = wait_within(&mut child, EXIT_WITHIN);
    (status, out.finish(), err.finish())
}

/// A running `marionette init`. Dropping it stops init (SIGTERM, then SIGKILL) and waits.
struct Init {
    child: Child,
    err: Captured,
    exited: Option<ExitStatus>,
}

impl Init {
    fn spawn(env: &Env) -> Init {
        let mut child = command(&["init"], env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let err = Captured::new(child.stderr.take().unwrap());
        Init {
            child,
            err,
            exited: None,
        }
    }

    /// Spawn init and wait until it has published a ready file naming itself.
    fn start(env: &Env) -> Init {
        Init::start_within(env, Duration::from_secs(10))
    }

    fn start_within(env: &Env, within: Duration) -> Init {
        let mut init = Init::spawn(env);
        let own = format!("init_pid={}", init.pid());
        let deadline = Instant::now() + within;
        loop {
            if let Ok(text) = fs::read_to_string(READY)
                && text.lines().any(|l| l == own)
            {
                return init;
            }
            if let Some(status) = init.child.try_wait().unwrap() {
                init.exited = Some(status);
                panic!(
                    "init exited {status} before ready; stderr:\n{}",
                    init.stderr()
                );
            }
            assert!(
                Instant::now() < deadline,
                "init not ready; stderr:\n{}",
                init.err.text()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    fn signal(&self, signal: i32) {
        assert!(
            marionette::sys::kill_pid(self.pid(), signal),
            "init is not running"
        );
    }

    fn wait_exit(&mut self) -> ExitStatus {
        let status = wait_within(&mut self.child, EXIT_WITHIN);
        self.exited = Some(status);
        status
    }

    fn stderr(&mut self) -> String {
        if self.exited.is_some() {
            self.err.finish()
        } else {
            self.err.text()
        }
    }
}

impl Drop for Init {
    fn drop(&mut self) {
        if self.exited.is_some() || self.child.try_wait().ok().flatten().is_some() {
            return;
        }
        marionette::sys::kill_pid(self.pid(), SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One `marionette mcp` session over real pipes. Every stdout line must be a JSON-RPC message.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<String>,
    err: Captured,
}

impl Session {
    fn open() -> Session {
        let mut child = command(&["mcp"], &Vec::new())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let err = Captured::new(child.stderr.take().unwrap());
        let (tx, rx) = channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(line) => {
                        if tx.send(line).is_err() {
                            return;
                        }
                    }
                    Err(_) => return,
                }
            }
        });
        Session {
            child,
            stdin,
            rx,
            err,
        }
    }

    fn send(&mut self, message: &Value) {
        let mut line = serde_json::to_vec(message).unwrap();
        line.push(b'\n');
        self.send_raw(&line).expect("write to the session's stdin");
    }

    fn send_raw(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        stdin.write_all(bytes)?;
        stdin.flush()
    }

    fn recv(&self) -> Value {
        match self.rx.recv_timeout(RECV_WITHIN) {
            Ok(line) => {
                let v: Value = serde_json::from_str(&line)
                    .unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line:?}"));
                assert_eq!(v["jsonrpc"], "2.0", "stdout line is not JSON-RPC: {line}");
                v
            }
            Err(RecvTimeoutError::Timeout) => {
                panic!(
                    "no response within {RECV_WITHIN:?}; stderr:\n{}",
                    self.err.text()
                )
            }
            Err(RecvTimeoutError::Disconnected) => {
                panic!("stdout closed; stderr:\n{}", self.err.text())
            }
        }
    }

    /// Stdout closes with no further line.
    fn assert_closed(&self) {
        match self.rx.recv_timeout(RECV_WITHIN) {
            Err(RecvTimeoutError::Disconnected) => {}
            Ok(line) => panic!("unexpected stdout line: {line}"),
            Err(RecvTimeoutError::Timeout) => panic!("stdout still open"),
        }
    }

    fn request(&mut self, id: Value, method: &str, params: Value) -> Value {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let response = self.recv();
        assert_eq!(response["id"], id, "response out of order: {response}");
        response
    }

    fn initialize_with(&mut self, version: &str) -> Value {
        let params = json!({
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": {"name": "process-test", "version": "0"},
        });
        let response = self.request(json!(0), "initialize", params);
        assert!(
            response.get("error").is_none(),
            "initialize failed: {response}"
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        response["result"].clone()
    }

    fn initialize(&mut self) {
        self.initialize_with("2025-06-18");
    }

    fn call(&mut self, id: i64, tool: &str, arguments: Value) -> Value {
        let response = self.request(
            json!(id),
            "tools/call",
            json!({"name": tool, "arguments": arguments}),
        );
        assert!(
            response.get("error").is_none(),
            "tools/call {tool} failed: {response}"
        );
        response["result"].clone()
    }

    fn close_stdin(&mut self) {
        self.stdin = None;
    }

    fn wait_exit(&mut self) -> ExitStatus {
        wait_within(&mut self.child, EXIT_WITHIN)
    }

    fn stderr(&mut self) -> String {
        self.err.finish()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------------------------
// Reading results.

/// Event lines on `stderr` whose slug is `name`.
fn events<'a>(stderr: &'a str, name: &str) -> Vec<&'a str> {
    let slug = format!("event={name}");
    stderr
        .lines()
        .filter(|l| l.split_whitespace().any(|t| t == slug))
        .collect()
}

fn has_field(line: &str, field: &str) -> bool {
    line.split_whitespace().any(|t| t == field)
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key}=");
    line.split_whitespace()
        .find_map(|t| t.strip_prefix(prefix.as_str()))
}

fn text(result: &Value, block: usize) -> String {
    result["content"][block]["text"]
        .as_str()
        .expect("content block is text")
        .to_string()
}

/// The header block as ordered `(key, value)` pairs.
fn header(result: &Value) -> Vec<(String, String)> {
    text(result, 0)
        .lines()
        .map(|l| {
            let (k, v) = l
                .split_once(": ")
                .unwrap_or_else(|| panic!("bad header line {l:?}"));
            (k.to_string(), v.to_string())
        })
        .collect()
}

fn header_value(result: &Value, key: &str) -> String {
    header(result)
        .into_iter()
        .find(|(k, _)| k == key)
        .unwrap_or_else(|| panic!("header has no {key}: {result}"))
        .1
}

fn start_ticks(pid: i32) -> u64 {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let after = &stat[stat.rfind(')').unwrap() + 2..];
    after.split(' ').nth(19).unwrap().parse().unwrap()
}

/// The pid of a live (not zombie) process whose argv is exactly `argv`, waited for.
fn wait_for_process(argv: &[&str]) -> i32 {
    let want: Vec<u8> = argv.iter().flat_map(|a| a.bytes().chain([0])).collect();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for entry in fs::read_dir("/proc").unwrap() {
            let entry = entry.unwrap();
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
                continue;
            };
            if fs::read(entry.path().join("cmdline")).ok().as_deref() == Some(&want[..])
                && is_alive(pid)
            {
                return pid;
            }
        }
        assert!(Instant::now() < deadline, "no process {argv:?} appeared");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Running and not a zombie.
fn is_alive(pid: i32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => {
            let after = &stat[stat.rfind(')').unwrap() + 2..];
            !after.starts_with('Z') && !after.starts_with('X')
        }
        Err(_) => false,
    }
}

/// Wait until `pid` is a zombie: dead and not yet reaped by its parent (this test process).
fn wait_zombie(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let after = &stat[stat.rfind(')').unwrap() + 2..];
        if after.starts_with('Z') {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "process {pid} did not become a zombie"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn assert_dies(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while is_alive(pid) {
        assert!(Instant::now() < deadline, "process {pid} is still alive");
        thread::sleep(Duration::from_millis(10));
    }
}

fn assert_config_invalid(env: &Env, key: &str) {
    let mut init = Init::spawn(env);
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert_eq!(status.code(), Some(78), "{key}: stderr:\n{stderr}");
    let lines = events(&stderr, "config_invalid");
    assert_eq!(
        lines.len(),
        1,
        "{key}: want one config_invalid event:\n{stderr}"
    );
    assert!(has_field(lines[0], "level=error"), "{key}: {}", lines[0]);
    assert!(
        has_field(lines[0], &format!("key={key}")),
        "{key}: {}",
        lines[0]
    );
}

// ---------------------------------------------------------------------------------------------
// Subcommands.

#[test]
fn subcommand__no_argument_exits_64() {
    let _field = Field::new();
    assert_eq!(exec(&[], &valid_env()).0.code(), Some(64));
}

#[test]
fn subcommand__two_arguments_exit_64() {
    let _field = Field::new();
    assert_eq!(exec(&["version", "extra"], &valid_env()).0.code(), Some(64));
}

#[test]
fn subcommand__unknown_name_exits_64() {
    let _field = Field::new();
    assert_eq!(exec(&["serve"], &valid_env()).0.code(), Some(64));
}

#[test]
fn version__prints_name_and_version() {
    let _field = Field::new();
    let (status, stdout, _) = exec(&["version"], &Vec::new());
    assert_eq!(status.code(), Some(0));
    assert_eq!(
        stdout.trim_end_matches('\n'),
        format!("marionette {VERSION}")
    );
}

// ---------------------------------------------------------------------------------------------
// init configuration.

#[test]
fn init_config__each_key_unset_exits_78_naming_it() {
    let _field = Field::new();
    for key in KEYS {
        assert_config_invalid(&without(valid_env(), key), key);
    }
}

#[test]
fn init_config__each_key_empty_exits_78_naming_it() {
    let _field = Field::new();
    for key in KEYS {
        assert_config_invalid(&with(valid_env(), key, ""), key);
    }
}

#[test]
fn init_config__each_key_sentinel_exits_78_naming_it() {
    let _field = Field::new();
    for key in KEYS {
        assert_config_invalid(&with(valid_env(), key, "SENTINEL_CHANGE_ME"), key);
    }
}

#[test]
fn init_config__path_unset_exits_78() {
    let _field = Field::new();
    let mut init = Init::spawn(&without(valid_env(), "PATH"));
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert_eq!(status.code(), Some(78), "stderr:\n{stderr}");
    assert_eq!(
        events(&stderr, "config_invalid").len(),
        1,
        "stderr:\n{stderr}"
    );
}

#[test]
fn init_config__grammar_violations_exit_78_naming_the_key() {
    let _field = Field::new();
    let cases: [(&str, &str); 20] = [
        ("MARIONETTE_TARGET", "bogus"),
        ("MARIONETTE_TARGET", "clone:"),
        ("MARIONETTE_TARGET", "attach "),
        ("MARIONETTE_GIT_IDENTITY", "Alice"),
        ("MARIONETTE_GIT_IDENTITY", "Alice <alice@example.com"),
        ("MARIONETTE_RUN_TIMEOUT_MAX_S", "0"),
        ("MARIONETTE_RUN_TIMEOUT_MAX_S", "86401"),
        ("MARIONETTE_RUN_TIMEOUT_MAX_S", "ten"),
        ("MARIONETTE_RUN_TIMEOUT_MAX_S", "-1"),
        ("MARIONETTE_RUN_TIMEOUT_MAX_S", "1.5"),
        ("MARIONETTE_OUTPUT_MAX_BYTES", "1023"),
        ("MARIONETTE_OUTPUT_MAX_BYTES", "8388609"),
        ("MARIONETTE_OUTPUT_MAX_BYTES", "lots"),
        ("MARIONETTE_CLONE_TIMEOUT_S", "0"),
        ("MARIONETTE_CLONE_TIMEOUT_S", "86401"),
        ("MARIONETTE_CLONE_TIMEOUT_S", "ten"),
        ("MARIONETTE_JITTER", "on"),
        ("MARIONETTE_JITTER", "relative/jitter.toml"),
        ("MARIONETTE_JITTER", "/nonexistent/jitter.toml"),
        ("MARIONETTE_JITTER", "/nonexistent-dir/"),
    ];
    for (key, value) in cases {
        assert_config_invalid(&with(valid_env(), key, value), key);
    }
}

#[test]
fn init_config__jitter_naming_a_missing_file_exits_78() {
    let _field = Field::new();
    let env = with(
        valid_env(),
        "MARIONETTE_JITTER",
        "/run/marionette/no-such-jitter.toml",
    );
    assert_config_invalid(&env, "MARIONETTE_JITTER");
}

// ---------------------------------------------------------------------------------------------
// init startup.

#[test]
fn init_startup__ready_file_has_exactly_the_ten_keys_in_order() {
    let _field = Field::new();
    let mut init = Init::start(&valid_env());
    let ready = fs::read_to_string(READY).unwrap();
    let pairs: Vec<(&str, &str)> = ready
        .lines()
        .map(|l| l.split_once('=').expect("key=value line"))
        .collect();
    let pid = init.pid().to_string();
    let ticks = start_ticks(init.pid()).to_string();
    let path = path_var();
    let want: Vec<(&str, &str)> = vec![
        ("version", VERSION),
        ("init_pid", pid.as_str()),
        ("init_start_ticks", ticks.as_str()),
        ("target", "attach"),
        ("git_identity", "none"),
        ("run_timeout_max_s", "60"),
        ("output_max_bytes", "65536"),
        ("clone_timeout_s", "60"),
        ("jitter", "off"),
        ("path", path.as_str()),
    ];
    assert_eq!(pairs, want, "ready file:\n{ready}");
    let stderr = init.stderr();
    let ready_events = events(&stderr, "ready");
    assert_eq!(ready_events.len(), 1, "stderr:\n{stderr}");
    assert!(
        has_field(ready_events[0], "level=info"),
        "{}",
        ready_events[0]
    );
}

#[test]
fn init_startup__removes_a_stale_ready_file_before_validating_config() {
    let _field = Field::new();
    fs::write(READY, "stale\n").unwrap();
    let mut init = Init::spawn(&without(valid_env(), "MARIONETTE_TARGET"));
    assert_eq!(
        init.wait_exit().code(),
        Some(78),
        "stderr:\n{}",
        init.stderr()
    );
    assert!(
        !Path::new(READY).exists(),
        "stale ready file survived init's start"
    );
}

#[test]
fn init_startup__replaces_a_stale_ready_file_with_its_own() {
    let _field = Field::new();
    fs::write(READY, "stale\n").unwrap();
    let init = Init::start(&valid_env());
    let ready = fs::read_to_string(READY).unwrap();
    assert!(ready.starts_with(&format!("version={VERSION}\ninit_pid={}\n", init.pid())));
}

#[test]
fn init_startup__sigterm_exits_0_and_removes_the_ready_file() {
    let _field = Field::new();
    let mut init = Init::start(&valid_env());
    init.signal(SIGTERM);
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert_eq!(status.code(), Some(0), "stderr:\n{stderr}");
    assert!(!Path::new(READY).exists(), "ready file left after SIGTERM");
    assert_eq!(events(&stderr, "stopping").len(), 1, "stderr:\n{stderr}");
}

#[test]
fn init_startup__sigint_exits_0_and_removes_the_ready_file() {
    let _field = Field::new();
    let mut init = Init::start(&valid_env());
    init.signal(SIGINT);
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert_eq!(status.code(), Some(0), "stderr:\n{stderr}");
    assert!(!Path::new(READY).exists(), "ready file left after SIGINT");
    assert_eq!(events(&stderr, "stopping").len(), 1, "stderr:\n{stderr}");
}

#[test]
fn init_startup__rebuilds_the_run_directory() {
    let _field = Field::new();
    fs::create_dir_all(format!("{RUN_DIR}/home/.config")).unwrap();
    fs::write(format!("{RUN_DIR}/home/left-by-an-earlier-run"), "x").unwrap();
    fs::write(format!("{RUN_DIR}/home/.config/also-left"), "x").unwrap();
    fs::write(VITALS, "window_ns=1\ncpu usage=1\n").unwrap();
    let _init = Init::start(&valid_env());
    let home = Path::new(RUN_DIR).join("home");
    assert!(home.is_dir(), "home was not created");
    let left: Vec<String> = fs::read_dir(&home)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        left.is_empty(),
        "home kept an earlier run's files: {left:?}"
    );
    assert!(
        !Path::new(VITALS).exists(),
        "an earlier run's vitals file survived"
    );
}

// ---------------------------------------------------------------------------------------------
// clone mode.

fn clone_env(source: &str) -> Env {
    with(valid_env(), "MARIONETTE_TARGET", &format!("clone:{source}"))
}

#[test]
fn clone__empty_target_is_cloned_and_the_source_recorded() {
    let _field = Field::new();
    let fixture = Fixture::repo();
    let mut init = Init::start_within(&clone_env(&fixture.source()), Duration::from_secs(60));
    assert_eq!(fs::read_to_string("/target/README").unwrap(), "fixture\n");
    let recorded = git(&["-C", TARGET, "config", "--get", "marionette.cloneSource"]);
    assert_eq!(recorded.trim_end_matches('\n'), fixture.source());
    let stderr = init.stderr();
    assert_eq!(
        events(&stderr, "clone_started").len(),
        1,
        "stderr:\n{stderr}"
    );
    let done = events(&stderr, "clone_done");
    assert_eq!(done.len(), 1, "stderr:\n{stderr}");
    assert!(field(done[0], "duration_ms").is_some(), "{}", done[0]);
}

#[test]
fn clone__second_init_over_the_same_volume_reuses_the_clone() {
    let _field = Field::new();
    let fixture = Fixture::repo();
    let env = clone_env(&fixture.source());
    let mut first = Init::start_within(&env, Duration::from_secs(60));
    first.signal(SIGTERM);
    assert_eq!(
        first.wait_exit().code(),
        Some(0),
        "stderr:\n{}",
        first.stderr()
    );
    drop(first);
    fs::write("/target/work.txt", "uncommitted work\n").unwrap();

    let mut second = Init::start_within(&env, Duration::from_secs(60));
    let stderr = second.stderr();
    assert!(
        events(&stderr, "clone_started").is_empty(),
        "second init cloned again:\n{stderr}"
    );
    assert_eq!(
        fs::read_to_string("/target/work.txt").unwrap(),
        "uncommitted work\n"
    );
    assert_eq!(fs::read_to_string("/target/README").unwrap(), "fixture\n");
}

#[test]
fn clone__non_empty_target_that_is_not_the_clone_exits_69_untouched() {
    let _field = Field::new();
    let fixture = Fixture::repo();
    fs::write("/target/keep.txt", "operator data\n").unwrap();
    let mut init = Init::spawn(&clone_env(&fixture.source()));
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert_eq!(status.code(), Some(69), "stderr:\n{stderr}");
    let lines = events(&stderr, "target_not_empty");
    assert_eq!(lines.len(), 1, "stderr:\n{stderr}");
    assert!(has_field(lines[0], "level=error"), "{}", lines[0]);
    let names: Vec<String> = fs::read_dir(TARGET)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["keep.txt".to_string()]);
    assert_eq!(
        fs::read_to_string("/target/keep.txt").unwrap(),
        "operator data\n"
    );
    assert!(!Path::new(READY).exists());
}

#[test]
fn clone__missing_source_exits_69_with_clone_failed() {
    let _field = Field::new();
    let mut init = Init::spawn(&clone_env("/nonexistent/marionette-no-such-repo"));
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert_eq!(status.code(), Some(69), "stderr:\n{stderr}");
    assert_eq!(
        events(&stderr, "clone_failed").len(),
        1,
        "stderr:\n{stderr}"
    );
    assert!(!Path::new(READY).exists());
}

#[test]
fn clone__a_target_holding_only_lost_and_found_is_not_empty() {
    let _field = Field::new();
    let fixture = Fixture::repo();
    fs::create_dir("/target/lost+found").unwrap();
    let mut init = Init::spawn(&clone_env(&fixture.source()));
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert_eq!(status.code(), Some(69), "stderr:\n{stderr}");
    assert_eq!(
        events(&stderr, "target_not_empty").len(),
        1,
        "stderr:\n{stderr}"
    );
    let names: Vec<String> = fs::read_dir(TARGET)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["lost+found".to_string()]);
    assert!(fs::read_dir("/target/lost+found").unwrap().next().is_none());
    assert!(!Path::new(READY).exists());
}

#[test]
fn clone__a_clone_past_its_deadline_exits_69_with_clone_timeout() {
    let _field = Field::new();
    let fake = FakeBin::new();
    fake.script("git", "exec sleep 33");
    let env = with(
        with(clone_env("/nonexistent/hangs"), "PATH", &fake.first()),
        "MARIONETTE_CLONE_TIMEOUT_S",
        "1",
    );
    let started = Instant::now();
    let mut init = Init::spawn(&env);
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "init took {:?}",
        started.elapsed()
    );
    assert_eq!(status.code(), Some(69), "stderr:\n{stderr}");
    let lines = events(&stderr, "clone_timeout");
    assert_eq!(lines.len(), 1, "stderr:\n{stderr}");
    assert!(has_field(lines[0], "level=error"), "{}", lines[0]);
    assert!(!Path::new(READY).exists());
}

#[test]
fn clone__no_git_on_path_exits_69_with_program_not_found() {
    let _field = Field::new();
    let fixture = Fixture::repo();
    let empty = FakeBin::new();
    let env = with(clone_env(&fixture.source()), "PATH", &empty.only());
    let mut init = Init::spawn(&env);
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert_eq!(status.code(), Some(69), "stderr:\n{stderr}");
    let lines = events(&stderr, "program_not_found");
    assert_eq!(lines.len(), 1, "stderr:\n{stderr}");
    assert!(has_field(lines[0], "level=error"), "{}", lines[0]);
    assert!(!Path::new(READY).exists());
}

// ---------------------------------------------------------------------------------------------
// The session gate.

fn assert_gate_refuses() {
    let (status, stdout, stderr) = exec(&["mcp"], &Vec::new());
    assert_eq!(status.code(), Some(69), "stderr:\n{stderr}");
    assert!(stdout.is_empty(), "gate wrote to stdout: {stdout}");
    assert_eq!(events(&stderr, "not_ready").len(), 1, "stderr:\n{stderr}");
}

#[test]
fn session_gate__no_ready_file_exits_69_not_ready() {
    let _field = Field::new();
    assert_gate_refuses();
}

#[test]
fn session_gate__ready_file_naming_a_dead_init_exits_69() {
    let _field = Field::new();
    let mut init = Init::start(&valid_env());
    init.signal(SIGKILL);
    init.wait_exit();
    assert!(
        Path::new(READY).exists(),
        "a killed init cannot remove its ready file"
    );
    assert_gate_refuses();
}

#[test]
fn session_gate__ready_file_naming_a_zombie_init_exits_69_and_health_fails() {
    let _field = Field::new();
    let init = Init::start(&valid_env());
    // Killed and not reaped: the pid and its start time still match the ready file.
    init.signal(SIGKILL);
    wait_zombie(init.pid());
    let ready = fs::read_to_string(READY).unwrap();
    assert!(
        ready.contains(&format!("init_start_ticks={}", start_ticks(init.pid()))),
        "ready file:\n{ready}"
    );
    assert_gate_refuses();
    let (status, stdout, _) = exec(&["health"], &Vec::new());
    assert_eq!(status.code(), Some(1), "stdout: {stdout:?}");
    assert!(
        stdout.starts_with("unhealthy: not_ready"),
        "stdout: {stdout:?}"
    );
}

#[test]
fn session_gate__ready_file_with_wrong_start_ticks_exits_69() {
    let _field = Field::new();
    let init = Init::start(&valid_env());
    let ready = fs::read_to_string(READY).unwrap();
    let real = format!("init_start_ticks={}", start_ticks(init.pid()));
    let forged = format!("init_start_ticks={}", start_ticks(init.pid()) + 1);
    assert!(ready.contains(&real), "ready file:\n{ready}");
    fs::write(READY, ready.replace(&real, &forged)).unwrap();
    assert_gate_refuses();
}

// ---------------------------------------------------------------------------------------------
// The wire.

#[test]
fn wire__initialize_echoes_each_supported_version() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    for version in ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"] {
        let mut session = Session::open();
        let result = session.initialize_with(version);
        assert_eq!(result["protocolVersion"], version, "{result}");
    }
}

#[test]
fn wire__initialize_answers_2025_11_25_to_an_unknown_version() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    let result = session.initialize_with("1999-01-01");
    assert_eq!(result["protocolVersion"], "2025-11-25");
}

#[test]
fn wire__initialize_returns_capabilities_server_info_and_instructions() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    let result = session.initialize_with("2025-06-18");
    assert!(result["capabilities"]["tools"].is_object(), "{result}");
    assert_eq!(
        result["serverInfo"],
        json!({"name": "marionette", "version": VERSION})
    );
    let instructions = result["instructions"]
        .as_str()
        .expect("instructions is a string");
    assert!(!instructions.is_empty());
}

#[test]
fn wire__ping_works_before_initialize() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    let response = session.request(json!(1), "ping", json!({}));
    assert_eq!(response["result"], json!({}), "{response}");
    session.initialize();
    let response = session.request(json!(2), "ping", json!({}));
    assert_eq!(response["result"], json!({}), "{response}");
}

#[test]
fn wire__tools_list_returns_the_nine_names_in_order() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();
    let response = session.request(json!(1), "tools/list", json!({}));
    let names: Vec<&str> = response["result"]["tools"]
        .as_array()
        .expect("tools is an array")
        .iter()
        .map(|t| t["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(names, TOOL_NAMES);
}

#[test]
fn wire__write_then_read_round_trips_a_file_under_target() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();

    let written = session.call(
        1,
        "write",
        json!({"path": "dir/a.txt", "content": "hello\nworld\n"}),
    );
    assert_eq!(written["isError"], false, "{written}");
    let want: Vec<(String, String)> = [("path", "dir/a.txt"), ("bytes", "12"), ("created", "true")]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    assert_eq!(header(&written), want);
    assert_eq!(
        fs::read_to_string("/target/dir/a.txt").unwrap(),
        "hello\nworld\n"
    );

    let read = session.call(2, "read", json!({"path": "dir/a.txt"}));
    assert_eq!(read["isError"], false, "{read}");
    let want: Vec<(String, String)> = [
        ("path", "dir/a.txt"),
        ("bytes", "12"),
        ("lines", "1-2 of 2"),
        ("truncated", "false"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    assert_eq!(header(&read), want);
    assert_eq!(text(&read, 1), "hello\nworld\n");

    session.close_stdin();
    session.assert_closed();
    assert_eq!(session.wait_exit().code(), Some(0));
}

#[test]
fn wire__unknown_method_is_32601_and_the_session_continues() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();
    let response = session.request(json!(1), "resources/list", json!({}));
    assert_eq!(response["error"]["code"], -32601, "{response}");
    let response = session.request(json!(2), "ping", json!({}));
    assert_eq!(response["result"], json!({}), "{response}");
}

#[test]
fn wire__unknown_method_before_initialize_is_32601_and_initialize_still_succeeds() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    let response = session.request(json!(1), "server/discover", json!({}));
    assert_eq!(response["error"]["code"], -32601, "{response}");
    let result = session.initialize_with("2025-11-25");
    assert_eq!(result["protocolVersion"], "2025-11-25", "{result}");
    let response = session.request(json!(2), "tools/list", json!({}));
    assert!(response["result"]["tools"].is_array(), "{response}");
}

#[test]
fn wire__unknown_tool_is_32602_and_the_session_continues() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();
    let response = session.request(
        json!(1),
        "tools/call",
        json!({"name": "shell", "arguments": {}}),
    );
    assert_eq!(response["error"]["code"], -32602, "{response}");
    let response = session.request(json!(2), "ping", json!({}));
    assert_eq!(response["result"], json!({}), "{response}");
}

#[test]
fn wire__bad_arguments_are_32602_naming_the_parameter_and_the_session_continues() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();
    let cases = [
        ("read", json!({}), "path"),
        ("read", json!({"path": 5}), "path"),
        (
            "read",
            json!({"path": "a.txt", "start_line": 0}),
            "start_line",
        ),
        ("read", json!({"path": "a.txt", "bogus": 1}), "bogus"),
        (
            "run",
            json!({"argv": ["true"], "cwd": ".", "timeout_s": 0}),
            "timeout_s",
        ),
        (
            "run",
            json!({"argv": ["true"], "cwd": ".", "timeout_s": 61}),
            "timeout_s",
        ),
        (
            "run",
            json!({"argv": [], "cwd": ".", "timeout_s": 5}),
            "argv",
        ),
        (
            "run",
            json!({"argv": "true", "cwd": ".", "timeout_s": 5}),
            "argv",
        ),
        (
            "edit",
            json!({"path": "a", "old": "", "new": "x", "replace_all": false}),
            "old",
        ),
        (
            "edit",
            json!({"path": "a", "old": "o", "new": "x", "replace_all": "no"}),
            "replace_all",
        ),
    ];
    let mut id = 0;
    for (tool, arguments, param) in cases {
        id += 1;
        let response = session.request(
            json!(id),
            "tools/call",
            json!({"name": tool, "arguments": arguments}),
        );
        assert_eq!(
            response["error"]["code"], -32602,
            "{tool} {arguments}: {response}"
        );
        let message = response["error"]["message"]
            .as_str()
            .expect("error message");
        assert!(
            message.contains(param),
            "{tool} {arguments}: message {message:?} lacks {param}"
        );
    }
    let response = session.request(json!("after"), "ping", json!({}));
    assert_eq!(response["result"], json!({}), "{response}");
}

#[test]
fn wire__responses_come_back_in_request_order() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();
    let ids = [json!(1), json!(2), json!(3), json!("four"), json!(5)];
    session.send(&json!({"jsonrpc": "2.0", "id": ids[0], "method": "ping"}));
    session.send(&json!({"jsonrpc": "2.0", "id": ids[1], "method": "tools/list"}));
    session.send(&json!({"jsonrpc": "2.0", "id": ids[2], "method": "tools/call",
        "params": {"name": "run", "arguments": {"argv": ["sleep", "1"], "cwd": ".", "timeout_s": 10}}}));
    session.send(
        &json!({"jsonrpc": "2.0", "id": ids[3], "method": "tools/call",
        "params": {"name": "inspect", "arguments": {}}}),
    );
    session.send(&json!({"jsonrpc": "2.0", "id": ids[4], "method": "ping"}));
    for id in &ids {
        let response = session.recv();
        assert_eq!(&response["id"], id, "{response}");
    }
}

/// Send one fault on a fresh session (initialized first when `initialize`), then require one
/// error response with `code`, nothing else on stdout, exit 65, and one protocol_fault event.
fn assert_fault(initialize: bool, line: &[u8], code: i64) -> Value {
    let mut session = Session::open();
    if initialize {
        session.initialize();
    }
    let _ = session.send_raw(line);
    let response = session.recv();
    assert_eq!(
        response["error"]["code"],
        code,
        "{}: {response}",
        String::from_utf8_lossy(line)
    );
    session.assert_closed();
    let status = session.wait_exit();
    let stderr = session.stderr();
    assert_eq!(status.code(), Some(65), "stderr:\n{stderr}");
    let faults = events(&stderr, "protocol_fault");
    assert_eq!(faults.len(), 1, "stderr:\n{stderr}");
    assert_eq!(
        field(faults[0], "code"),
        Some(code.to_string().as_str()),
        "{}",
        faults[0]
    );
    response
}

#[test]
fn wire_fault__invalid_json_is_32700_with_null_id_and_exit_65() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let response = assert_fault(true, b"{not json\n", -32700);
    assert_eq!(response["id"], Value::Null, "{response}");
}

#[test]
fn wire_fault__empty_or_whitespace_line_is_32700_and_exit_65() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    for line in [&b"\n"[..], b"   \n", b"\t \t\n"] {
        let response = assert_fault(true, line, -32700);
        assert_eq!(response["id"], Value::Null, "{response}");
    }
}

/// The fault is answered even when end of input follows it at once: EOF answers nothing, but
/// it comes after the faulty line, which already ended the session.
#[test]
fn wire_fault__invalid_json_then_immediate_eof_is_still_32700_and_exit_65() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();
    session
        .send_raw(b"{not json\n")
        .expect("write the garbage line");
    session.close_stdin();
    let response = session.recv();
    assert_eq!(response["error"]["code"], -32700, "{response}");
    assert_eq!(response["id"], Value::Null, "{response}");
    session.assert_closed();
    let status = session.wait_exit();
    let stderr = session.stderr();
    assert_eq!(status.code(), Some(65), "stderr:\n{stderr}");
    assert_eq!(
        events(&stderr, "protocol_fault").len(),
        1,
        "stderr:\n{stderr}"
    );
}

/// While `run` executes `sleep 30`, a ping is queued, then `fault` arrives. The run is
/// killed at once, the requests read before the fault are answered in order, then the fault's
/// error, then exit 65.
fn assert_fault_kills_the_executing_run(fault: &[u8], code: i64) {
    let mut session = Session::open();
    session.initialize();
    session.send(&run_request(json!(1), &["sleep", "30"]));
    let sleep = wait_for_process(&["sleep", "30"]);
    session.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}));
    let sent_at = Instant::now();
    let _ = session.send_raw(fault);
    let mut responses = Vec::new();
    loop {
        match session.rx.recv_timeout(RECV_WITHIN) {
            Ok(line) => responses.push(serde_json::from_str::<Value>(&line).unwrap()),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => panic!("stdout still open: {responses:?}"),
        }
    }
    assert!(
        sent_at.elapsed() < Duration::from_secs(5),
        "the run was not killed at once: {:?}",
        sent_at.elapsed()
    );
    assert_dies(sleep);
    let status = session.wait_exit();
    let stderr = session.stderr();
    assert_eq!(status.code(), Some(65), "stderr:\n{stderr}");
    let ids: Vec<Value> = responses.iter().map(|r| r["id"].clone()).collect();
    assert_eq!(ids, [json!(1), json!(2), Value::Null], "{responses:?}");
    assert!(responses[0].get("result").is_some(), "{}", responses[0]);
    assert_eq!(responses[1]["result"], json!({}), "{}", responses[1]);
    assert_eq!(responses[2]["error"]["code"], code, "{}", responses[2]);
    assert_eq!(
        events(&stderr, "protocol_fault").len(),
        1,
        "stderr:\n{stderr}"
    );
}

#[test]
fn wire_fault__a_line_that_is_not_json_kills_the_executing_run() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    assert_fault_kills_the_executing_run(b"{not json\n", -32700);
}

#[test]
fn wire_fault__a_line_over_the_cap_kills_the_executing_run() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut line = vec![b'a'; marionette::session::MAX_LINE_BYTES + 16];
    line.push(b'\n');
    assert_fault_kills_the_executing_run(&line, -32600);
}

#[test]
fn wire_fault__line_over_the_cap_is_32600_and_exit_65() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let cap = marionette::session::MAX_LINE_BYTES;
    let mut line = br#"{"jsonrpc":"2.0","id":9,"method":"ping","params":{"pad":""#.to_vec();
    line.resize(cap + 16, b'a');
    line.extend_from_slice(b"\"}}\n");
    assert_fault(true, &line, -32600);
}

#[test]
fn wire_fault__valid_json_that_is_not_a_request_object_is_32600_and_exit_65() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let lines: [&[u8]; 7] = [
        b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}]\n",
        b"42\n",
        b"{\"id\":1,\"method\":\"ping\"}\n",
        b"{\"jsonrpc\":\"1.0\",\"id\":1,\"method\":\"ping\"}\n",
        b"{\"jsonrpc\":\"2.0\",\"id\":1}\n",
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":7}\n",
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n",
    ];
    for line in lines {
        assert_fault(true, line, -32600);
    }
}

#[test]
fn wire_fault__id_neither_string_nor_integer_is_32600_and_exit_65() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let lines: [&[u8]; 5] = [
        b"{\"jsonrpc\":\"2.0\",\"id\":1.5,\"method\":\"ping\"}\n",
        b"{\"jsonrpc\":\"2.0\",\"id\":true,\"method\":\"ping\"}\n",
        b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"ping\"}\n",
        b"{\"jsonrpc\":\"2.0\",\"id\":[1],\"method\":\"ping\"}\n",
        b"{\"jsonrpc\":\"2.0\",\"id\":{\"n\":1},\"method\":\"ping\"}\n",
    ];
    for line in lines {
        assert_fault(true, line, -32600);
    }
}

#[test]
fn wire_fault__tools_list_before_initialize_is_32600_and_exit_65() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    assert_fault(
        false,
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
        -32600,
    );
}

#[test]
fn wire_fault__tools_call_before_initialize_is_32600_and_exit_65() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    assert_fault(
        false,
        br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"inspect","arguments":{}}}
"#,
        -32600,
    );
}

#[test]
fn wire_fault__second_initialize_is_32600_and_exit_65() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let line = br#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}
"#;
    assert_fault(true, line, -32600);
}

// ---------------------------------------------------------------------------------------------
// End of input and cancellation.

fn run_request(id: Value, argv: &[&str]) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": {"name": "run", "arguments": {"argv": argv, "cwd": ".", "timeout_s": 60}}})
}

fn cancel(id: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
        "params": {"requestId": id, "reason": "test"}})
}

#[test]
fn end_of_input__kills_the_executing_run_and_exits_0_without_answering_the_queue() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();
    session.send(&run_request(json!(1), &["sleep", "30"]));
    let sleep = wait_for_process(&["sleep", "30"]);
    session.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}));
    let closed_at = Instant::now();
    session.close_stdin();
    session.assert_closed();
    let status = session.wait_exit();
    assert!(
        closed_at.elapsed() < Duration::from_secs(3),
        "exit took {:?}",
        closed_at.elapsed()
    );
    assert_eq!(status.code(), Some(0));
    assert_dies(sleep);
    let stderr = session.stderr();
    let ends = events(&stderr, "session_end");
    assert_eq!(ends.len(), 1, "stderr:\n{stderr}");
    assert!(has_field(ends[0], "reason=eof"), "{}", ends[0]);
}

/// A write in flight at end of input is either finished or never started: the target holds the
/// whole new file or nothing, never a part and never a temporary file. No response is written.
#[test]
fn end_of_input__a_file_replacement_is_never_abandoned_halfway() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let content = "0123456789abcdef".repeat(256 * 1024);
    let mut session = Session::open();
    session.initialize();
    session.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "write", "arguments": {"path": "big.txt", "content": content}}}));
    session.close_stdin();
    session.assert_closed();
    assert_eq!(session.wait_exit().code(), Some(0));
    let names: Vec<String> = fs::read_dir(TARGET)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    match names.as_slice() {
        [] => {}
        [name] if name == "big.txt" => {
            assert!(
                fs::read_to_string("/target/big.txt").unwrap() == content,
                "big.txt is not the whole content"
            );
        }
        other => panic!("target holds {other:?}"),
    }
}

#[test]
fn parent_death__a_run_child_dies_when_its_session_is_killed() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();
    session.send(&run_request(json!(1), &["sleep", "30"]));
    let sleep = wait_for_process(&["sleep", "30"]);
    session.child.kill().unwrap();
    session.child.wait().unwrap();
    assert_dies(sleep);
}

#[test]
fn events__one_tool_call_line_per_call_and_no_arguments_or_contents() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let path = "zq-path-marker-7731.txt";
    let content = "zq-content-marker-9142\n";
    let missing = "zq-missing-marker-5520";
    let mut session = Session::open();
    session.initialize();
    let written = session.call(1, "write", json!({"path": path, "content": content}));
    assert_eq!(written["isError"], false, "{written}");
    let read = session.call(2, "read", json!({"path": path}));
    assert_eq!(text(&read, 1), content);
    let failed = session.call(3, "read", json!({"path": missing}));
    assert_eq!(failed["isError"], true, "{failed}");
    let listed = session.request(json!(4), "tools/list", json!({}));
    assert!(listed["result"]["tools"].is_array(), "{listed}");
    session.close_stdin();
    session.assert_closed();
    assert_eq!(session.wait_exit().code(), Some(0));
    let stderr = session.stderr();

    let calls = events(&stderr, "tool_call");
    assert_eq!(calls.len(), 3, "stderr:\n{stderr}");
    let want = [
        ("write", "1", "-"),
        ("read", "2", "-"),
        ("read", "3", "not_found"),
    ];
    for (line, (tool, id, slug)) in calls.iter().zip(want) {
        for key in ["tool", "id", "ok", "slug", "duration_ms", "bytes"] {
            assert!(field(line, key).is_some(), "{key} missing: {line}");
        }
        assert_eq!(field(line, "tool"), Some(tool), "{line}");
        assert_eq!(field(line, "id"), Some(id), "{line}");
        assert_eq!(field(line, "slug"), Some(slug), "{line}");
        field(line, "duration_ms")
            .unwrap()
            .parse::<u64>()
            .unwrap_or_else(|_| panic!("duration_ms: {line}"));
        field(line, "bytes")
            .unwrap()
            .parse::<u64>()
            .unwrap_or_else(|_| panic!("bytes: {line}"));
    }
    assert_eq!(field(calls[0], "ok"), field(calls[1], "ok"));
    assert_ne!(field(calls[0], "ok"), field(calls[2], "ok"));
    for marker in ["zq-path-marker", "zq-content-marker", "zq-missing-marker"] {
        assert!(!stderr.contains(marker), "{marker} on stderr:\n{stderr}");
    }
}

#[test]
fn cancellation__cancelled_run_is_killed_and_never_answered() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();
    session.send(&run_request(json!(1), &["sleep", "30"]));
    let sleep = wait_for_process(&["sleep", "30"]);
    session.send(&cancel(json!(1)));
    session.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}));
    let response = session.recv();
    assert_eq!(response["id"], 2, "{response}");
    assert_dies(sleep);
    session.close_stdin();
    session.assert_closed();
}

#[test]
fn cancellation__cancelled_queued_request_is_dropped() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let mut session = Session::open();
    session.initialize();
    session.send(&run_request(json!(1), &["sleep", "2"]));
    wait_for_process(&["sleep", "2"]);
    session.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}));
    session.send(&cancel(json!(2)));
    session.send(&json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}));
    let first = session.recv();
    assert_eq!(first["id"], 1, "{first}");
    assert_eq!(first["result"]["isError"], false, "{first}");
    let second = session.recv();
    assert_eq!(second["id"], 3, "{second}");
    session.close_stdin();
    session.assert_closed();
}

// ---------------------------------------------------------------------------------------------
// Health.

#[test]
fn health__live_init_prints_ok_and_exits_0() {
    let _field = Field::new();
    let _init = Init::start(&valid_env());
    let (status, stdout, stderr) = exec(&["health"], &Vec::new());
    assert_eq!(status.code(), Some(0), "stderr:\n{stderr}");
    assert_eq!(stdout, "ok\n");
}

#[test]
fn health__after_init_stopped_prints_not_ready_and_exits_1() {
    let _field = Field::new();
    let mut init = Init::start(&valid_env());
    init.signal(SIGTERM);
    assert_eq!(init.wait_exit().code(), Some(0));
    let (status, stdout, _) = exec(&["health"], &Vec::new());
    assert_eq!(status.code(), Some(1));
    assert!(
        stdout.starts_with("unhealthy: not_ready"),
        "stdout: {stdout:?}"
    );
}

#[test]
fn health__after_init_killed_prints_not_ready_and_exits_1() {
    let _field = Field::new();
    let mut init = Init::start(&valid_env());
    init.signal(SIGKILL);
    init.wait_exit();
    let (status, stdout, _) = exec(&["health"], &Vec::new());
    assert_eq!(status.code(), Some(1));
    assert!(
        stdout.starts_with("unhealthy: not_ready"),
        "stdout: {stdout:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Jitter.

fn jitter_env() -> Env {
    with(valid_env(), "MARIONETTE_JITTER", &jitter_config())
}

fn jitter_pid(init: &mut Init) -> i32 {
    let stderr = init.stderr();
    let started = events(&stderr, "jitter_started");
    assert_eq!(started.len(), 1, "stderr:\n{stderr}");
    field(started[0], "pid")
        .expect("jitter_started has a pid")
        .parse()
        .unwrap()
}

fn wait_for_vitals() -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(text) = fs::read_to_string(VITALS) {
            return text;
        }
        assert!(Instant::now() < deadline, "no vitals file appeared");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn jitter__started_and_publishes_a_vitals_window() {
    let _field = Field::new();
    let mut init = Init::start(&jitter_env());
    let pid = jitter_pid(&mut init);
    assert!(is_alive(pid));
    let vitals = wait_for_vitals();
    let first = vitals.lines().next().expect("vitals file has a first line");
    let ns = first
        .strip_prefix("window_ns=")
        .unwrap_or_else(|| panic!("first line {first:?}"));
    ns.parse::<u64>().expect("window_ns is an integer");
}

#[test]
fn jitter__vitals_tool_returns_records() {
    let _field = Field::new();
    let _init = Init::start(&jitter_env());
    wait_for_vitals();
    let mut session = Session::open();
    session.initialize();
    let result = session.call(1, "vitals", json!({}));
    assert_eq!(result["isError"], false, "{result}");
    let keys: Vec<String> = header(&result).into_iter().map(|(k, _)| k).collect();
    assert_eq!(keys, ["window", "age_s", "records", "shown", "truncated"]);
    let records: usize = header_value(&result, "records").parse().unwrap();
    let shown: usize = header_value(&result, "shown").parse().unwrap();
    assert!(records > 0, "{result}");
    let body = text(&result, 1);
    let mut rows = body.lines();
    assert_eq!(
        rows.next(),
        Some("measurement\ttags\tcount\tmin\tp5\tp50\tp95\tmax\tmean\tvalue"),
        "{result}"
    );
    assert_eq!(rows.count(), shown, "{result}");
    let listed = result["structuredContent"]["records"]
        .as_array()
        .unwrap_or_else(|| panic!("structuredContent.records is an array: {result}"));
    assert_eq!(listed.len(), shown, "{result}");
    for record in listed {
        assert!(record["measurement"].is_string(), "{record}");
        assert!(record["tags"].is_object(), "{record}");
        assert!(record["fields"].is_object(), "{record}");
    }
}

#[test]
fn jitter__killing_jitter_makes_init_exit_70() {
    let _field = Field::new();
    let mut init = Init::start(&jitter_env());
    let pid = jitter_pid(&mut init);
    assert!(marionette::sys::kill_pid(pid, SIGKILL));
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert_eq!(status.code(), Some(70), "stderr:\n{stderr}");
    let exited = events(&stderr, "jitter_exited");
    assert_eq!(exited.len(), 1, "stderr:\n{stderr}");
    assert!(has_field(exited[0], "level=error"), "{}", exited[0]);
}

#[test]
fn jitter__a_line_that_is_not_a_timestamped_record_makes_init_exit_70() {
    let _field = Field::new();
    let fake = FakeBin::new();
    // Jitter that writes one malformed line, then stays alive so only the relay can fail.
    fake.script("jitter", "echo 'not line protocol'\nexec sleep 34");
    let env = with(jitter_env(), "PATH", &fake.first());
    let mut init = Init::spawn(&env);
    let status = init.wait_exit();
    let stderr = init.stderr();
    if let Some(pid) = events(&stderr, "jitter_started")
        .first()
        .and_then(|l| field(l, "pid"))
        .and_then(|p| p.parse::<i32>().ok())
    {
        marionette::sys::kill_pid(pid, SIGKILL);
    }
    assert_eq!(status.code(), Some(70), "stderr:\n{stderr}");
    let failed = events(&stderr, "vitals_relay_failed");
    assert_eq!(failed.len(), 1, "stderr:\n{stderr}");
    assert!(has_field(failed[0], "level=error"), "{}", failed[0]);
}

/// Kill the fake Jitter named in init's `jitter_started` event, if any.
fn kill_started_jitter(stderr: &str) {
    if let Some(pid) = events(stderr, "jitter_started")
        .first()
        .and_then(|l| field(l, "pid"))
        .and_then(|p| p.parse::<i32>().ok())
    {
        marionette::sys::kill_pid(pid, SIGKILL);
    }
}

#[test]
fn jitter__closing_its_stdout_while_alive_makes_init_exit_70_with_vitals_relay_failed() {
    let _field = Field::new();
    let fake = FakeBin::new();
    // One valid record, then stdout closed while the process stays alive.
    fake.script(
        "jitter",
        "echo 'cpu usage=1 1000000000'\nexec 1>&-\nexec sleep 34",
    );
    let env = with(jitter_env(), "PATH", &fake.first());
    let mut init = Init::spawn(&env);
    let status = init.wait_exit();
    let stderr = init.stderr();
    kill_started_jitter(&stderr);
    assert_eq!(status.code(), Some(70), "stderr:\n{stderr}");
    let failed = events(&stderr, "vitals_relay_failed");
    assert_eq!(failed.len(), 1, "stderr:\n{stderr}");
    assert!(has_field(failed[0], "level=error"), "{}", failed[0]);
    assert!(
        events(&stderr, "jitter_exited").is_empty(),
        "stderr:\n{stderr}"
    );
}

#[test]
fn jitter__jitter_exiting_is_jitter_exited_not_vitals_relay_failed() {
    let _field = Field::new();
    let fake = FakeBin::new();
    // One valid record, then the process exits, which also closes its stdout.
    fake.script("jitter", "echo 'cpu usage=1 1000000000'\nexit 0");
    let env = with(jitter_env(), "PATH", &fake.first());
    let mut init = Init::spawn(&env);
    let status = init.wait_exit();
    let stderr = init.stderr();
    assert_eq!(status.code(), Some(70), "stderr:\n{stderr}");
    let exited = events(&stderr, "jitter_exited");
    assert_eq!(exited.len(), 1, "stderr:\n{stderr}");
    assert!(has_field(exited[0], "level=error"), "{}", exited[0]);
    assert!(
        events(&stderr, "vitals_relay_failed").is_empty(),
        "stderr:\n{stderr}"
    );
}
