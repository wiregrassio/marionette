//! Contract tests for the nine tools, driven in process through the registry. Every
//! expectation comes from `docs/INTERFACE.md` (Tool results, Tools, Errors) and
//! `docs/DESIGN.md` (Changing files, Running programs).
#![allow(non_snake_case)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use marionette::config::{Config, Identity, Ready, TargetMode, VERSION};
use marionette::proc::CUT_MARKER;
use marionette::registry::{self, Args, Ctx, Fail, Inflight, Outcome, Reply, Slug};
use marionette::tools::inspect::PROBE_PROGRAMS;
use marionette::tools::view::{MAX_FILE_BYTES, MAX_MATCH_BYTES, MAX_WALK_ENTRIES};
use marionette::tools::vitals::{self, VITALS_FILE};
use serde_json::{Value, json};

/// The cap every fixture uses: small, so truncation is easy to force.
const CAP: usize = 1024;
/// The `run` ceiling every fixture uses.
const RUN_MAX_S: u64 = 60;

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A fresh target root and run directory, removed on drop.
struct Fx {
    base: PathBuf,
    root: PathBuf,
    run_dir: PathBuf,
    ready: Ready,
    inflight: Inflight,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn fx() -> Fx {
    fx_with(Identity::None, None)
}

fn fx_with(identity: Identity, jitter: Option<PathBuf>) -> Fx {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = std::env::temp_dir().join(format!(
        "marionette-tools-{}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst),
        nanos
    ));
    fs::create_dir_all(base.join("root")).unwrap();
    fs::create_dir_all(base.join("run")).unwrap();
    let base = base.canonicalize().unwrap();
    let root = base.join("root");
    let run_dir = base.join("run");
    fs::create_dir(run_dir.join("home")).unwrap();
    fs::set_permissions(run_dir.join("home"), fs::Permissions::from_mode(0o700)).unwrap();
    let ready = Ready {
        version: VERSION.to_string(),
        init_pid: std::process::id() as i32,
        init_start_ticks: 0,
        config: Config {
            target: TargetMode::Attach,
            identity,
            run_timeout_max_s: RUN_MAX_S,
            output_max_bytes: CAP,
            clone_timeout_s: 60,
            jitter,
            path: std::env::var("PATH").unwrap(),
        },
    };
    Fx {
        base,
        root,
        run_dir,
        ready,
        inflight: Inflight::default(),
    }
}

impl Fx {
    fn validate(&self, name: &str, arguments: &Value) -> Result<Args, String> {
        let tools = registry::tools(&self.ready);
        let tool = tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no tool named {name}"));
        tool.validate(arguments)
    }

    fn call(&self, name: &str, arguments: Value) -> Outcome {
        let tools = registry::tools(&self.ready);
        let tool = tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no tool named {name}"));
        let args = tool
            .validate(&arguments)
            .unwrap_or_else(|e| panic!("arguments {arguments} rejected: {e}"));
        let ctx = Ctx {
            ready: &self.ready,
            root: self.root.clone(),
            run_dir: self.run_dir.clone(),
            inflight: &self.inflight,
        };
        self.inflight.begin();
        (tool.handler)(&ctx, &args)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn put(&self, rel: &str, content: impl AsRef<[u8]>) {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn mkdir(&self, rel: &str) {
        fs::create_dir_all(self.path(rel)).unwrap();
    }

    fn sparse(&self, rel: &str, len: u64) {
        let file = fs::File::create(self.path(rel)).unwrap();
        file.set_len(len).unwrap();
    }

    fn run(&self, argv: &[&str], timeout_s: u64) -> Outcome {
        self.call(
            "run",
            json!({"argv": argv, "cwd": ".", "timeout_s": timeout_s}),
        )
    }
}

fn ok(outcome: Outcome) -> Reply {
    match outcome {
        Ok(reply) => reply,
        Err(f) => panic!("expected success, got {}: {}", f.slug, f.detail),
    }
}

fn fail(outcome: Outcome, slug: Slug) -> Fail {
    match outcome {
        Ok(reply) => panic!("expected {slug}, got success:\n{}", reply.header_text()),
        Err(f) => {
            assert_eq!(f.slug, slug, "detail: {}", f.detail);
            f
        }
    }
}

fn keys(reply: &Reply) -> Vec<&'static str> {
    reply.header.iter().map(|(k, _)| *k).collect()
}

fn h<'a>(reply: &'a Reply, key: &str) -> &'a str {
    reply
        .header
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.as_str())
        .unwrap_or_else(|| panic!("no header key {key} in\n{}", reply.header_text()))
}

fn num(reply: &Reply, key: &str) -> u64 {
    h(reply, key)
        .parse()
        .unwrap_or_else(|_| panic!("{key} is not an integer: {}", h(reply, key)))
}

fn lines(body: &str) -> Vec<&str> {
    body.lines().collect()
}

/// A path component no filesystem accepts: the OS refuses it with ENAMETOOLONG.
fn too_long_name() -> String {
    "n".repeat(300)
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {:?}", out);
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Whether the process is gone: no `/proc` entry, or a zombie no longer running.
fn is_dead(pid: &str) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => {
            let state = stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.trim_start().chars().next());
            matches!(state, Some('Z') | Some('X'))
        }
    }
}

fn dies_soon(pid: &str) -> bool {
    for _ in 0..100 {
        if is_dead(pid) {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

fn proc_status_field(field: &str) -> String {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status
        .lines()
        .find(|l| l.starts_with(field))
        .unwrap()
        .to_string();
    // Real, effective, saved, filesystem: the second value is the effective id.
    line.split_whitespace().nth(2).unwrap().to_string()
}

/// RFC 3339 UTC at second precision, from Unix seconds.
fn rfc3339(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

#[test]
fn helper__rfc3339_formats_known_instants() {
    assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
}

// ---------------------------------------------------------------------------------------
// inspect

const INSPECT_KEYS: [&str; 15] = [
    "marionette",
    "target",
    "target_mode",
    "target_writable",
    "git",
    "user",
    "init_pid1",
    "orphan_sweep",
    "capabilities",
    "network_interfaces",
    "programs",
    "programs_missing",
    "jitter",
    "run_timeout_max_s",
    "output_max_bytes",
];

#[test]
fn inspect__header_has_every_key_in_contract_order_and_no_body() {
    let fx = fx();
    let reply = ok(fx.call("inspect", json!({})));
    assert_eq!(keys(&reply), INSPECT_KEYS);
    assert!(reply.bodies.is_empty(), "inspect is header only");
    assert_eq!(h(&reply, "marionette"), VERSION);
    // The target key reports the target root; in this fixture the root is a temporary dir.
    assert_eq!(h(&reply, "target"), fx.root.display().to_string());
    assert_eq!(h(&reply, "target_mode"), "attach");
    assert_eq!(h(&reply, "target_writable"), "true");
    assert_eq!(h(&reply, "git"), "none");
    assert_eq!(
        h(&reply, "user"),
        format!(
            "uid={} gid={}",
            proc_status_field("Uid:"),
            proc_status_field("Gid:")
        )
    );
    assert_eq!(h(&reply, "init_pid1"), "false");
    assert_eq!(h(&reply, "orphan_sweep"), "off");
    let caps = h(&reply, "capabilities");
    assert!(
        !caps.is_empty() && !caps.contains(' '),
        "capabilities: {caps}"
    );
    assert!(
        caps == "none" || caps.split(',').all(|c| c.starts_with("cap_")),
        "capabilities: {caps}"
    );
    let ifaces: Vec<&str> = h(&reply, "network_interfaces").split(',').collect();
    assert!(ifaces.contains(&"lo"), "network_interfaces: {ifaces:?}");
    assert_eq!(h(&reply, "jitter"), "off");
    assert_eq!(h(&reply, "run_timeout_max_s"), RUN_MAX_S.to_string());
    assert_eq!(h(&reply, "output_max_bytes"), CAP.to_string());
}

#[test]
fn inspect__programs_and_programs_missing_partition_the_probe_list() {
    let fx = fx();
    let reply = ok(fx.call("inspect", json!({})));
    let split = |v: &str| -> Vec<String> {
        if v == "none" {
            Vec::new()
        } else {
            v.split(',').map(str::to_string).collect()
        }
    };
    let found = split(h(&reply, "programs"));
    let missing = split(h(&reply, "programs_missing"));
    assert!(found.contains(&"sh".to_string()), "programs: {found:?}");
    assert!(found.contains(&"git".to_string()), "programs: {found:?}");
    let mut all: Vec<String> = found.iter().chain(missing.iter()).cloned().collect();
    all.sort();
    let mut probe: Vec<String> = PROBE_PROGRAMS.iter().map(|p| p.to_string()).collect();
    probe.sort();
    assert_eq!(all, probe);
}

/// The probe is the kernel's access check, so a file named like a probe program that this user
/// cannot execute is missing, not present.
#[test]
fn inspect__a_probe_program_without_execute_permission_is_missing() {
    let mut fx = fx();
    let bin = fx.base.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::write(bin.join("jq"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(bin.join("jq"), fs::Permissions::from_mode(0o644)).unwrap();
    fx.ready.config.path = bin.display().to_string();
    let reply = ok(fx.call("inspect", json!({})));
    let missing: Vec<&str> = h(&reply, "programs_missing").split(',').collect();
    assert!(missing.contains(&"jq"), "programs_missing: {missing:?}");
    assert_eq!(h(&reply, "programs"), "none");
}

#[test]
fn inspect__git_reports_branch_head_and_cleanliness() {
    let fx = fx();
    git(&fx.root, &["init", "-q", "-b", "main"]);
    let reply = ok(fx.call("inspect", json!({})));
    assert_eq!(h(&reply, "git"), "main (none) clean");

    fx.put("a.txt", "a\n");
    git(&fx.root, &["add", "a.txt"]);
    git(&fx.root, &["commit", "-q", "-m", "one"]);
    let short = git(&fx.root, &["rev-parse", "--short", "HEAD"]);
    let reply = ok(fx.call("inspect", json!({})));
    assert_eq!(h(&reply, "git"), format!("main {short} clean"));

    fx.put("a.txt", "changed\n");
    fx.put("untracked.txt", "u\n");
    let reply = ok(fx.call("inspect", json!({})));
    assert_eq!(h(&reply, "git"), format!("main {short} dirty(2)"));

    fx.put("a.txt", "a\n");
    fs::remove_file(fx.path("untracked.txt")).unwrap();
    git(&fx.root, &["checkout", "-q", "--detach"]);
    let reply = ok(fx.call("inspect", json!({})));
    assert_eq!(h(&reply, "git"), format!("(detached) {short} clean"));
}

#[test]
fn inspect__jitter_on_when_configured() {
    let fx = fx_with(
        Identity::None,
        Some(PathBuf::from("/nonexistent/jitter.toml")),
    );
    let reply = ok(fx.call("inspect", json!({})));
    assert_eq!(h(&reply, "jitter"), "on");
}

// ---------------------------------------------------------------------------------------
// list

#[test]
fn list__reports_kinds_sizes_in_bytewise_order() {
    let fx = fx();
    fx.put("file", "abc");
    fx.mkdir("dir");
    symlink("file", fx.path("link")).unwrap();
    let st = Command::new("mkfifo")
        .arg(fx.path("fifo"))
        .status()
        .unwrap();
    assert!(st.success());
    fx.put("B", "");
    fx.put("_", "12345");
    fx.put("\u{e9}", "x");

    let reply = ok(fx.call("list", json!({"path": "."})));
    assert_eq!(keys(&reply), ["path", "entries", "shown", "truncated"]);
    assert_eq!(h(&reply, "path"), ".");
    assert_eq!(h(&reply, "entries"), "7");
    assert_eq!(h(&reply, "shown"), "7");
    assert_eq!(h(&reply, "truncated"), "false");
    assert_eq!(reply.bodies.len(), 1);
    assert_eq!(
        lines(&reply.bodies[0]),
        [
            "f 0 B",
            "f 5 _",
            "d - dir",
            "o - fifo",
            "f 3 file",
            "l - link",
            "f 1 \u{e9}",
        ]
    );
}

#[test]
fn list__subdirectory_path_is_relative_to_target_and_empty_dir_has_empty_body() {
    let fx = fx();
    fx.mkdir("sub/empty");
    fx.put("sub/x", "xx");
    let reply = ok(fx.call("list", json!({"path": "sub"})));
    assert_eq!(h(&reply, "path"), "sub");
    assert_eq!(lines(&reply.bodies[0]), ["d - empty", "f 2 x"]);

    let abs = fx.path("sub/empty").display().to_string();
    let reply = ok(fx.call("list", json!({"path": abs})));
    assert_eq!(h(&reply, "path"), "sub/empty");
    assert_eq!(h(&reply, "entries"), "0");
    assert_eq!(reply.bodies, [String::new()]);
}

#[test]
fn list__does_not_follow_a_symlink_entry() {
    let fx = fx();
    fx.mkdir("real");
    fx.put("real/inner", "1");
    symlink("real", fx.path("alias")).unwrap();
    let reply = ok(fx.call("list", json!({"path": "."})));
    assert_eq!(lines(&reply.bodies[0]), ["l - alias", "d - real"]);
}

#[test]
fn list__truncation_keeps_whole_lines_from_the_start() {
    let fx = fx();
    let mut expected = Vec::new();
    for i in 0..60 {
        let name = format!("entry_with_a_rather_long_name_number_{i:03}");
        fx.put(&name, "");
        expected.push(format!("f 0 {name}"));
    }
    let reply = ok(fx.call("list", json!({"path": "."})));
    assert_eq!(h(&reply, "entries"), "60");
    assert_eq!(h(&reply, "truncated"), "true");
    let shown = num(&reply, "shown") as usize;
    assert!(shown > 0 && shown < 60, "shown {shown}");
    let body = &reply.bodies[0];
    assert!(body.len() <= CAP, "body {} bytes", body.len());
    assert_eq!(lines(body), expected[..shown]);
}

#[test]
fn list__errors_use_their_slugs() {
    let fx = fx();
    fx.put("file", "x");
    fail(fx.call("list", json!({"path": "missing"})), Slug::NotFound);
    fail(
        fx.call("list", json!({"path": "file"})),
        Slug::NotADirectory,
    );
    fail(fx.call("list", json!({"path": ".."})), Slug::OutsideTarget);
    fail(fx.call("list", json!({"path": "/"})), Slug::OutsideTarget);
    fail(
        fx.call("list", json!({"path": too_long_name()})),
        Slug::IoError,
    );
}

/// Create a file whose name is the given raw bytes, directly under `dir`.
fn put_raw(dir: &Path, name: &[u8]) {
    use std::os::unix::ffi::OsStrExt;
    fs::write(dir.join(std::ffi::OsStr::from_bytes(name)), "").unwrap();
}

#[test]
fn list__names_are_escaped_one_entry_per_line() {
    let fx = fx();
    put_raw(&fx.root, b"a\nb");
    put_raw(&fx.root, b"c\td\\e");
    put_raw(&fx.root, b"f\xffg");
    let reply = ok(fx.call("list", json!({"path": "."})));
    assert_eq!(h(&reply, "entries"), "3");
    assert_eq!(
        lines(&reply.bodies[0]),
        ["f 0 a\\nb", "f 0 c\\td\\\\e", "f 0 f\\xffg"]
    );
}

#[test]
fn list__a_c1_control_in_a_name_is_escaped_per_utf8_byte() {
    let fx = fx();
    put_raw(&fx.root, "a\u{85}b".as_bytes());
    let reply = ok(fx.call("list", json!({"path": "."})));
    assert_eq!(lines(&reply.bodies[0]), ["f 0 a\\xc2\\x85b"]);
}

#[test]
fn list__an_escaping_symlink_is_outside_target() {
    let fx = fx();
    symlink(&fx.run_dir, fx.path("escape")).unwrap();
    fail(
        fx.call("list", json!({"path": "escape"})),
        Slug::OutsideTarget,
    );
}

// ---------------------------------------------------------------------------------------
// read

#[test]
fn read__whole_file_preserves_crlf_and_reports_every_key() {
    let fx = fx();
    let text = "one\ntwo\r\nthree\n";
    fx.put("f.txt", text);
    let reply = ok(fx.call("read", json!({"path": "f.txt"})));
    assert_eq!(keys(&reply), ["path", "bytes", "lines", "truncated"]);
    assert_eq!(h(&reply, "path"), "f.txt");
    assert_eq!(h(&reply, "bytes"), text.len().to_string());
    assert_eq!(h(&reply, "lines"), "1-3 of 3");
    assert_eq!(h(&reply, "truncated"), "false");
    assert_eq!(reply.bodies, [text.to_string()]);
}

#[test]
fn read__line_range_reports_next_start_line_when_truncated() {
    let fx = fx();
    fx.put("f.txt", "one\ntwo\r\nthree\n");
    let reply = ok(fx.call(
        "read",
        json!({"path": "f.txt", "start_line": 2, "max_lines": 1}),
    ));
    assert_eq!(
        keys(&reply),
        ["path", "bytes", "lines", "truncated", "next_start_line"]
    );
    assert_eq!(h(&reply, "lines"), "2-2 of 3");
    assert_eq!(h(&reply, "truncated"), "true");
    assert_eq!(h(&reply, "next_start_line"), "3");
    assert_eq!(reply.bodies, ["two\r\n".to_string()]);
}

#[test]
fn read__truncated_is_false_exactly_when_the_last_line_is_returned() {
    let fx = fx();
    fx.put("f.txt", "one\ntwo\nthree\n");
    let reply = ok(fx.call(
        "read",
        json!({"path": "f.txt", "start_line": 3, "max_lines": 1}),
    ));
    assert_eq!(h(&reply, "lines"), "3-3 of 3");
    assert_eq!(h(&reply, "truncated"), "false");
    assert_eq!(keys(&reply), ["path", "bytes", "lines", "truncated"]);
    assert_eq!(reply.bodies, ["three\n".to_string()]);

    let reply = ok(fx.call("read", json!({"path": "f.txt", "start_line": 2})));
    assert_eq!(h(&reply, "lines"), "2-3 of 3");
    assert_eq!(h(&reply, "truncated"), "false");
    assert_eq!(reply.bodies, ["two\nthree\n".to_string()]);

    let reply = ok(fx.call("read", json!({"path": "f.txt", "max_lines": 2})));
    assert_eq!(h(&reply, "lines"), "1-2 of 3");
    assert_eq!(h(&reply, "truncated"), "true");
    assert_eq!(h(&reply, "next_start_line"), "3");
}

#[test]
fn read__empty_file_is_zero_lines() {
    let fx = fx();
    fx.put("empty", "");
    let reply = ok(fx.call("read", json!({"path": "empty"})));
    assert_eq!(keys(&reply), ["path", "bytes", "lines", "truncated"]);
    assert_eq!(h(&reply, "bytes"), "0");
    assert_eq!(h(&reply, "lines"), "0-0 of 0");
    assert_eq!(h(&reply, "truncated"), "false");
    assert_eq!(reply.bodies, [String::new()]);
}

#[test]
fn read__output_cap_stops_before_the_line_that_would_pass_it() {
    let fx = fx();
    // Twenty lines of exactly 100 bytes each: ten fit in 1024 bytes, eleven do not.
    let text: String = (0..20).map(|i| format!("{i:099}\n")).collect();
    fx.put("f.txt", &text);
    let reply = ok(fx.call("read", json!({"path": "f.txt"})));
    assert_eq!(h(&reply, "lines"), "1-10 of 20");
    assert_eq!(h(&reply, "truncated"), "true");
    assert_eq!(h(&reply, "next_start_line"), "11");
    assert_eq!(reply.bodies, [text[..1000].to_string()]);
}

#[test]
fn read__a_long_line_after_the_first_ends_the_body_before_it() {
    let fx = fx();
    let long = "a".repeat(2000);
    fx.put("f.txt", format!("short\n{long}\nend\n"));
    let reply = ok(fx.call("read", json!({"path": "f.txt"})));
    assert_eq!(h(&reply, "lines"), "1-1 of 3");
    assert_eq!(h(&reply, "truncated"), "true");
    assert_eq!(h(&reply, "next_start_line"), "2");
    assert_eq!(reply.bodies, ["short\n".to_string()]);
}

#[test]
fn read__first_selected_line_over_the_cap_is_line_too_long() {
    let fx = fx();
    let long = "a".repeat(2000);
    fx.put("f.txt", format!("{long}\nshort\n"));
    fail(fx.call("read", json!({"path": "f.txt"})), Slug::LineTooLong);
    let reply = ok(fx.call("read", json!({"path": "f.txt", "start_line": 2})));
    assert_eq!(reply.bodies, ["short\n".to_string()]);
}

#[test]
fn read__start_line_past_the_end_is_out_of_range() {
    let fx = fx();
    fx.put("f.txt", "one\ntwo\nthree\n");
    fail(
        fx.call("read", json!({"path": "f.txt", "start_line": 4})),
        Slug::OutOfRange,
    );
}

#[test]
fn read__line_parameters_below_one_are_rejected_by_validation() {
    let fx = fx();
    assert!(
        fx.validate("read", &json!({"path": "f", "start_line": 0}))
            .is_err()
    );
    assert!(
        fx.validate("read", &json!({"path": "f", "max_lines": 0}))
            .is_err()
    );
}

#[test]
fn read__errors_use_their_slugs() {
    let fx = fx();
    fx.put("bin", [0xff_u8, 0xfe, 0x00, 0x41]);
    fx.mkdir("dir");
    fx.sparse("huge", MAX_FILE_BYTES + 1);
    fail(fx.call("read", json!({"path": "bin"})), Slug::NotUtf8);
    fail(fx.call("read", json!({"path": "dir"})), Slug::NotAFile);
    fail(fx.call("read", json!({"path": "."})), Slug::NotAFile);
    fail(fx.call("read", json!({"path": "missing"})), Slug::NotFound);
    fail(fx.call("read", json!({"path": "huge"})), Slug::TooLarge);
    fail(
        fx.call("read", json!({"path": "../outside"})),
        Slug::OutsideTarget,
    );
    fail(
        fx.call("read", json!({"path": too_long_name()})),
        Slug::IoError,
    );
}

// ---------------------------------------------------------------------------------------
// find

fn find_tree(fx: &Fx) {
    fx.put("a.rs", "");
    fx.put("B.rs", "");
    fx.put("src/b.rs", "");
    fx.put("src/deep/c.rs", "");
    fx.put("src/d.txt", "");
    fx.put(".git/x.rs", "");
    fx.put("sub/.git/y.rs", "");
    fx.mkdir("dirmatch.rs");
    symlink("a.rs", fx.path("link.rs")).unwrap();
    symlink("src", fx.path("linkdir")).unwrap();
}

#[test]
fn find__matches_regular_files_sorted_never_following_symlinks_or_entering_git() {
    let fx = fx();
    find_tree(&fx);
    let reply = ok(fx.call("find", json!({"path": ".", "glob": "**/*.rs"})));
    assert_eq!(
        keys(&reply),
        ["matches", "shown", "truncated", "skipped_symlinks"]
    );
    assert_eq!(h(&reply, "matches"), "4");
    assert_eq!(h(&reply, "shown"), "4");
    assert_eq!(h(&reply, "truncated"), "false");
    assert_eq!(h(&reply, "skipped_symlinks"), "2");
    assert_eq!(reply.bodies.len(), 1);
    assert_eq!(
        lines(&reply.bodies[0]),
        ["B.rs", "a.rs", "src/b.rs", "src/deep/c.rs"]
    );
}

#[test]
fn find__glob_is_relative_to_the_search_path_and_results_to_the_target() {
    let fx = fx();
    find_tree(&fx);
    let reply = ok(fx.call("find", json!({"path": "src", "glob": "*.rs"})));
    assert_eq!(lines(&reply.bodies[0]), ["src/b.rs"]);
    let reply = ok(fx.call("find", json!({"path": "src", "glob": "**/c.rs"})));
    assert_eq!(lines(&reply.bodies[0]), ["src/deep/c.rs"]);
    let reply = ok(fx.call("find", json!({"path": "src", "glob": "**/b.rs"})));
    assert_eq!(lines(&reply.bodies[0]), ["src/b.rs"]);
    let reply = ok(fx.call("find", json!({"path": ".", "glob": "?.rs"})));
    assert_eq!(lines(&reply.bodies[0]), ["B.rs", "a.rs"]);
    let reply = ok(fx.call("find", json!({"path": ".", "glob": "*.rs"})));
    assert_eq!(lines(&reply.bodies[0]), ["B.rs", "a.rs"]);
}

#[test]
fn find__no_match_is_an_empty_body() {
    let fx = fx();
    find_tree(&fx);
    let reply = ok(fx.call("find", json!({"path": ".", "glob": "**/*.none"})));
    assert_eq!(h(&reply, "matches"), "0");
    assert_eq!(h(&reply, "shown"), "0");
    assert_eq!(h(&reply, "truncated"), "false");
    assert_eq!(reply.bodies, [String::new()]);
}

#[test]
fn find__truncation_counts_every_match_and_keeps_whole_lines() {
    let fx = fx();
    let mut expected = Vec::new();
    for i in 0..60 {
        let name = format!("file_with_a_rather_long_name_number_{i:03}.rs");
        fx.put(&name, "");
        expected.push(name);
    }
    let reply = ok(fx.call("find", json!({"path": ".", "glob": "*.rs"})));
    assert_eq!(h(&reply, "matches"), "60");
    assert_eq!(h(&reply, "truncated"), "true");
    let shown = num(&reply, "shown") as usize;
    assert!(shown > 0 && shown < 60, "shown {shown}");
    let body = &reply.bodies[0];
    assert!(body.len() <= CAP, "body {} bytes", body.len());
    assert_eq!(lines(body), expected[..shown]);
}

#[test]
fn find__errors_use_their_slugs() {
    let fx = fx();
    fx.put("file", "");
    fail(
        fx.call("find", json!({"path": "missing", "glob": "*"})),
        Slug::NotFound,
    );
    fail(
        fx.call("find", json!({"path": "file", "glob": "*"})),
        Slug::NotADirectory,
    );
    fail(
        fx.call("find", json!({"path": "..", "glob": "*"})),
        Slug::OutsideTarget,
    );
    fail(
        fx.call("find", json!({"path": too_long_name(), "glob": "*"})),
        Slug::IoError,
    );
}

#[test]
fn find__names_are_escaped_one_match_per_line() {
    let fx = fx();
    fx.mkdir("sub");
    put_raw(&fx.path("sub"), b"a\nb.rs");
    put_raw(&fx.path("sub"), b"c\xff.rs");
    let reply = ok(fx.call("find", json!({"path": ".", "glob": "**/*.rs"})));
    assert_eq!(h(&reply, "matches"), "2");
    assert_eq!(lines(&reply.bodies[0]), ["sub/a\\nb.rs", "sub/c\\xff.rs"]);
}

#[test]
fn search__paths_are_escaped() {
    let fx = fx();
    fs::write(fx.root.join("a\nb.txt"), "hello\n").unwrap();
    let reply = ok(fx.call("search", json!({"path": ".", "pattern": "hello"})));
    assert_eq!(lines(&reply.bodies[0]), ["a\\nb.txt:1:hello"]);
}

/// A tree whose deepest directory has a path just under `PATH_MAX` (4096) and holds a
/// directory whose own path is over it, so the walk meets an entry the OS refuses to open
/// (ENAMETOOLONG) while every path the caller names is valid.
fn deep_tree(fx: &Fx) {
    let mut remaining = 3990 - fx.root.as_os_str().len();
    let mut script = String::new();
    while remaining > 1 {
        let len = (remaining - 1).min(200);
        let name = "d".repeat(len);
        script.push_str(&format!("mkdir {name} && cd {name} && "));
        remaining -= len + 1;
    }
    let leaf = "e".repeat(200);
    script.push_str(&format!("mkdir {leaf} && : > {leaf}/f"));
    let st = Command::new("sh")
        .args(["-c", &script])
        .current_dir(&fx.root)
        .status()
        .unwrap();
    assert!(st.success(), "building the deep tree failed");
}

#[test]
fn walk__an_entry_the_os_refuses_is_io_error_for_find_and_search() {
    let fx = fx();
    deep_tree(&fx);
    fail(
        fx.call("find", json!({"path": ".", "glob": "**"})),
        Slug::IoError,
    );
    fail(
        fx.call("search", json!({"path": ".", "pattern": "x"})),
        Slug::IoError,
    );
}

#[test]
fn walk__more_than_the_entry_limit_is_too_large_for_find_and_search() {
    let fx = fx();
    let per_dir = 1000;
    let dirs = MAX_WALK_ENTRIES / per_dir + 1;
    for d in 0..dirs {
        let dir = fx.path(&format!("many/{d}"));
        fs::create_dir_all(&dir).unwrap();
        for f in 0..per_dir {
            fs::File::create(dir.join(f.to_string())).unwrap();
        }
    }
    fail(
        fx.call("find", json!({"path": "many", "glob": "**"})),
        Slug::TooLarge,
    );
    fail(
        fx.call("search", json!({"path": "many", "pattern": "x"})),
        Slug::TooLarge,
    );
}

// ---------------------------------------------------------------------------------------
// search

const SEARCH_KEYS: [&str; 7] = [
    "matches",
    "shown",
    "truncated",
    "files_searched",
    "skipped_binary",
    "skipped_large",
    "skipped_symlinks",
];

#[test]
fn search__matches_lines_in_path_order_with_every_key() {
    let fx = fx();
    fx.put("a.txt", "hello\nworld\nhello again\n");
    fx.put("sub/b.txt", "say hello\r\nnothing\n");
    let reply = ok(fx.call("search", json!({"path": ".", "pattern": "hel+o"})));
    assert_eq!(keys(&reply), SEARCH_KEYS);
    assert_eq!(h(&reply, "matches"), "3");
    assert_eq!(h(&reply, "shown"), "3");
    assert_eq!(h(&reply, "truncated"), "false");
    assert_eq!(h(&reply, "files_searched"), "2");
    assert_eq!(h(&reply, "skipped_binary"), "0");
    assert_eq!(h(&reply, "skipped_large"), "0");
    assert_eq!(h(&reply, "skipped_symlinks"), "0");
    assert_eq!(reply.bodies.len(), 1);
    assert_eq!(
        lines(&reply.bodies[0]),
        [
            "a.txt:1:hello",
            "a.txt:3:hello again",
            "sub/b.txt:1:say hello"
        ]
    );
}

#[test]
fn search__skips_binary_large_symlinks_and_git_and_counts_them() {
    let fx = fx();
    fx.put("a.txt", "hello\n");
    fx.put(
        "bin.dat",
        [0xff_u8, 0xfe, b'h', b'e', b'l', b'l', b'o', b'\n'],
    );
    fx.sparse("huge.txt", MAX_FILE_BYTES + 1);
    symlink("a.txt", fx.path("link.txt")).unwrap();
    fx.put(".git/c.txt", "hello\n");
    let reply = ok(fx.call("search", json!({"path": ".", "pattern": "hello"})));
    assert_eq!(h(&reply, "matches"), "1");
    assert_eq!(h(&reply, "skipped_binary"), "1");
    assert_eq!(h(&reply, "skipped_large"), "1");
    assert_eq!(h(&reply, "skipped_symlinks"), "1");
    assert_eq!(lines(&reply.bodies[0]), ["a.txt:1:hello"]);
}

#[test]
fn search__glob_restricts_files_relative_to_the_search_path() {
    let fx = fx();
    fx.put("a.txt", "hello\n");
    fx.put("a.rs", "hello\n");
    fx.put("sub/b.txt", "hello\n");
    fx.put("sub/b.rs", "hello\n");
    let reply = ok(fx.call(
        "search",
        json!({"path": ".", "pattern": "hello", "glob": "**/*.txt"}),
    ));
    assert_eq!(
        lines(&reply.bodies[0]),
        ["a.txt:1:hello", "sub/b.txt:1:hello"]
    );
    let reply = ok(fx.call(
        "search",
        json!({"path": "sub", "pattern": "hello", "glob": "*.rs"}),
    ));
    assert_eq!(lines(&reply.bodies[0]), ["sub/b.rs:1:hello"]);
}

#[test]
fn search__a_file_path_ignores_the_glob() {
    let fx = fx();
    fx.put("a.txt", "hello\nworld\n");
    let reply = ok(fx.call(
        "search",
        json!({"path": "a.txt", "pattern": "world", "glob": "*.nomatch"}),
    ));
    assert_eq!(h(&reply, "matches"), "1");
    assert_eq!(lines(&reply.bodies[0]), ["a.txt:2:world"]);
}

#[test]
fn search__long_line_is_cut_on_a_character_boundary_with_marker() {
    let fx = fx();
    let line = format!("x{}", "\u{e9}".repeat(300));
    fx.put("long.txt", format!("{line}\n"));
    let reply = ok(fx.call("search", json!({"path": ".", "pattern": "^x"})));
    let body = &reply.bodies[0];
    let text = body
        .trim_end_matches('\n')
        .strip_prefix("long.txt:1:")
        .unwrap();
    let kept = text.strip_suffix(" [cut]").expect("cut marker");
    assert!(kept.len() <= MAX_MATCH_BYTES);
    // 512 bytes would split a two-byte character, so the longest whole prefix is 511 bytes.
    assert_eq!(kept, &line[..511]);
    assert_eq!(h(&reply, "matches"), "1");
}

#[test]
fn search__truncated_body_still_counts_every_match() {
    let fx = fx();
    let text: String = (0..100)
        .map(|i| format!("match on a line long enough to fill the cap {i:03}\n"))
        .collect();
    fx.put("m.txt", &text);
    let reply = ok(fx.call("search", json!({"path": ".", "pattern": "match"})));
    assert_eq!(h(&reply, "matches"), "100");
    assert_eq!(h(&reply, "truncated"), "true");
    let shown = num(&reply, "shown") as usize;
    assert!(shown > 0 && shown < 100, "shown {shown}");
    let body = &reply.bodies[0];
    assert!(body.len() <= CAP, "body {} bytes", body.len());
    let expected: Vec<String> = text
        .lines()
        .enumerate()
        .map(|(i, l)| format!("m.txt:{}:{l}", i + 1))
        .collect();
    assert_eq!(lines(body), expected[..shown]);
}

#[test]
fn search__errors_use_their_slugs() {
    let fx = fx();
    fx.put("a.txt", "x\n");
    fail(
        fx.call("search", json!({"path": ".", "pattern": "("})),
        Slug::InvalidPattern,
    );
    fail(
        fx.call("search", json!({"path": "missing", "pattern": "x"})),
        Slug::NotFound,
    );
    fail(
        fx.call("search", json!({"path": "..", "pattern": "x"})),
        Slug::OutsideTarget,
    );
    fail(
        fx.call("search", json!({"path": too_long_name(), "pattern": "x"})),
        Slug::IoError,
    );
}

// ---------------------------------------------------------------------------------------
// write

#[test]
fn write__creates_parents_and_counts_bytes_not_characters() {
    let fx = fx();
    let content = "h\u{e9}llo \u{1f600}";
    let reply = ok(fx.call("write", json!({"path": "a/b/c.txt", "content": content})));
    assert_eq!(keys(&reply), ["path", "bytes", "created"]);
    assert_eq!(h(&reply, "path"), "a/b/c.txt");
    assert_eq!(h(&reply, "bytes"), content.len().to_string());
    assert_eq!(content.len(), 11);
    assert_eq!(h(&reply, "created"), "true");
    assert!(reply.bodies.is_empty(), "write has no body");
    assert_eq!(fs::read_to_string(fx.path("a/b/c.txt")).unwrap(), content);
    assert_eq!(mode_of(&fx.path("a/b/c.txt")), 0o644);
}

#[test]
fn write__creates_only_the_missing_parents_under_an_existing_one() {
    let fx = fx();
    fx.put("a/keep", "k");
    let reply = ok(fx.call("write", json!({"path": "a/b/c/d.txt", "content": "d"})));
    assert_eq!(h(&reply, "created"), "true");
    assert_eq!(names_in(&fx.path("a")), ["b", "keep"]);
    assert_eq!(names_in(&fx.path("a/b")), ["c"]);
    assert_eq!(names_in(&fx.path("a/b/c")), ["d.txt"]);
    assert_eq!(fs::read_to_string(fx.path("a/b/c/d.txt")).unwrap(), "d");
    assert_eq!(fs::read_to_string(fx.path("a/keep")).unwrap(), "k");
}

#[test]
fn write__replacing_keeps_the_mode_and_reports_created_false() {
    let fx = fx();
    fx.put("f.sh", "old content that is longer\n");
    fs::set_permissions(fx.path("f.sh"), fs::Permissions::from_mode(0o751)).unwrap();
    let reply = ok(fx.call("write", json!({"path": "f.sh", "content": "new\n"})));
    assert_eq!(h(&reply, "created"), "false");
    assert_eq!(h(&reply, "bytes"), "4");
    assert_eq!(fs::read_to_string(fx.path("f.sh")).unwrap(), "new\n");
    assert_eq!(mode_of(&fx.path("f.sh")), 0o751);
}

#[test]
fn write__empty_content_is_allowed() {
    let fx = fx();
    let reply = ok(fx.call("write", json!({"path": "empty", "content": ""})));
    assert_eq!(h(&reply, "bytes"), "0");
    assert_eq!(fs::read(fx.path("empty")).unwrap(), b"");
}

#[test]
fn write__leaves_no_temporary_file_behind() {
    let fx = fx();
    fx.put("dir/existing", "x");
    ok(fx.call("write", json!({"path": "dir/existing", "content": "y"})));
    ok(fx.call("write", json!({"path": "dir/new", "content": "z"})));
    assert_eq!(names_in(&fx.path("dir")), ["existing", "new"]);
    assert_eq!(names_in(&fx.root), ["dir"]);
}

/// The temporary name a replacement of `rel` stages through, in the same directory.
fn temporary_name(fx: &Fx, rel: &str) -> PathBuf {
    let path = fx.path(rel);
    let name = path.file_name().unwrap().to_str().unwrap().to_string();
    path.with_file_name(format!(".{name}.marionette-{}.tmp", std::process::id()))
}

#[test]
fn write__an_existing_file_at_the_temporary_name_is_io_error_and_both_are_untouched() {
    let fx = fx();
    fx.put("f.txt", "original\n");
    let squatter = temporary_name(&fx, "f.txt");
    fs::write(&squatter, "someone else's\n").unwrap();
    fail(
        fx.call("write", json!({"path": "f.txt", "content": "new\n"})),
        Slug::IoError,
    );
    assert_eq!(fs::read_to_string(fx.path("f.txt")).unwrap(), "original\n");
    assert_eq!(fs::read_to_string(&squatter).unwrap(), "someone else's\n");
}

#[test]
fn write__a_directory_is_is_a_directory() {
    let fx = fx();
    fx.mkdir("dir");
    fail(
        fx.call("write", json!({"path": "dir", "content": "x"})),
        Slug::IsADirectory,
    );
    fail(
        fx.call("write", json!({"path": ".", "content": "x"})),
        Slug::IsADirectory,
    );
    assert!(fx.path("dir").is_dir());
    assert_eq!(names_in(&fx.path("dir")), Vec::<String>::new());
}

#[test]
fn write__outside_the_root_is_outside_target_and_writes_nothing() {
    let fx = fx();
    fail(
        fx.call("write", json!({"path": "../escaped.txt", "content": "x"})),
        Slug::OutsideTarget,
    );
    assert!(!fx.base.join("escaped.txt").exists());
    let abs = fx.base.join("abs.txt").display().to_string();
    fail(
        fx.call("write", json!({"path": abs, "content": "x"})),
        Slug::OutsideTarget,
    );
    assert!(!fx.base.join("abs.txt").exists());
    symlink(&fx.run_dir, fx.path("escape")).unwrap();
    fail(
        fx.call("write", json!({"path": "escape/x", "content": "x"})),
        Slug::OutsideTarget,
    );
    assert!(!fx.run_dir.join("x").exists());
}

#[test]
fn write__an_os_refusal_is_io_error() {
    let fx = fx();
    fail(
        fx.call("write", json!({"path": too_long_name(), "content": "x"})),
        Slug::IoError,
    );
    assert_eq!(names_in(&fx.root), Vec::<String>::new());
}

// ---------------------------------------------------------------------------------------
// edit

fn edit(fx: &Fx, path: &str, old: &str, new: &str, replace_all: bool) -> Outcome {
    fx.call(
        "edit",
        json!({"path": path, "old": old, "new": new, "replace_all": replace_all}),
    )
}

#[test]
fn edit__an_existing_file_at_the_temporary_name_is_io_error_and_both_are_untouched() {
    let fx = fx();
    fx.put("f.txt", "one two\n");
    let squatter = temporary_name(&fx, "f.txt");
    fs::write(&squatter, "someone else's\n").unwrap();
    fail(edit(&fx, "f.txt", "one", "three", false), Slug::IoError);
    assert_eq!(fs::read_to_string(fx.path("f.txt")).unwrap(), "one two\n");
    assert_eq!(fs::read_to_string(&squatter).unwrap(), "someone else's\n");
}

#[test]
fn edit__replaces_exactly_one_occurrence() {
    let fx = fx();
    fx.put("f.txt", "alpha beta gamma\n");
    fs::set_permissions(fx.path("f.txt"), fs::Permissions::from_mode(0o600)).unwrap();
    let reply = ok(edit(&fx, "f.txt", "beta", "\u{3b2}\u{3b2}", false));
    assert_eq!(keys(&reply), ["path", "replacements", "bytes"]);
    assert_eq!(h(&reply, "path"), "f.txt");
    assert_eq!(h(&reply, "replacements"), "1");
    let expected = "alpha \u{3b2}\u{3b2} gamma\n";
    assert_eq!(h(&reply, "bytes"), expected.len().to_string());
    assert!(reply.bodies.is_empty(), "edit has no body");
    assert_eq!(fs::read_to_string(fx.path("f.txt")).unwrap(), expected);
    assert_eq!(mode_of(&fx.path("f.txt")), 0o600);
    assert_eq!(names_in(&fx.root), ["f.txt"]);
}

#[test]
fn edit__several_occurrences_without_replace_all_is_ambiguous_with_count() {
    let fx = fx();
    fx.put("f.txt", "x x x\n");
    let f = fail(edit(&fx, "f.txt", "x", "y", false), Slug::AmbiguousMatch);
    assert!(f.detail.contains('3'), "detail: {}", f.detail);
    assert_eq!(fs::read_to_string(fx.path("f.txt")).unwrap(), "x x x\n");
}

#[test]
fn edit__overlapping_occurrences_count_and_are_ambiguous() {
    let fx = fx();
    fx.put("f.txt", "aaa");
    let f = fail(edit(&fx, "f.txt", "aa", "b", false), Slug::AmbiguousMatch);
    assert!(f.detail.contains('2'), "detail: {}", f.detail);
    assert_eq!(fs::read_to_string(fx.path("f.txt")).unwrap(), "aaa");
}

#[test]
fn edit__replace_all_with_overlaps_replaces_left_to_right_without_overlap() {
    let fx = fx();
    fx.put("f.txt", "aaa");
    let reply = ok(edit(&fx, "f.txt", "aa", "b", true));
    assert_eq!(h(&reply, "replacements"), "1");
    assert_eq!(h(&reply, "bytes"), "2");
    assert_eq!(fs::read_to_string(fx.path("f.txt")).unwrap(), "ba");

    fx.put("g.txt", "aaaa");
    let reply = ok(edit(&fx, "g.txt", "aa", "b", true));
    assert_eq!(h(&reply, "replacements"), "2");
    assert_eq!(fs::read_to_string(fx.path("g.txt")).unwrap(), "bb");
}

#[test]
fn edit__replace_all_replaces_every_occurrence() {
    let fx = fx();
    fx.put("f.txt", "x x x\n");
    let reply = ok(edit(&fx, "f.txt", "x", "yy", true));
    assert_eq!(h(&reply, "replacements"), "3");
    assert_eq!(h(&reply, "bytes"), "9");
    assert_eq!(fs::read_to_string(fx.path("f.txt")).unwrap(), "yy yy yy\n");
}

#[test]
fn edit__replace_all_with_one_occurrence_replaces_it() {
    let fx = fx();
    fx.put("f.txt", "one x\n");
    let reply = ok(edit(&fx, "f.txt", "x", "", true));
    assert_eq!(h(&reply, "replacements"), "1");
    assert_eq!(fs::read_to_string(fx.path("f.txt")).unwrap(), "one \n");
}

#[test]
fn edit__no_occurrence_is_no_match_and_leaves_the_file() {
    let fx = fx();
    fx.put("f.txt", "abc\n");
    fail(edit(&fx, "f.txt", "zzz", "y", false), Slug::NoMatch);
    fail(edit(&fx, "f.txt", "zzz", "y", true), Slug::NoMatch);
    assert_eq!(fs::read_to_string(fx.path("f.txt")).unwrap(), "abc\n");
    assert_eq!(names_in(&fx.root), ["f.txt"]);
}

#[test]
fn edit__old_equal_to_new_is_no_change_and_leaves_the_file() {
    let fx = fx();
    fx.put("f.txt", "abc\n");
    fail(edit(&fx, "f.txt", "b", "b", false), Slug::NoChange);
    assert_eq!(fs::read_to_string(fx.path("f.txt")).unwrap(), "abc\n");
}

#[test]
fn edit__empty_old_is_rejected_by_validation() {
    let fx = fx();
    assert!(
        fx.validate(
            "edit",
            &json!({"path": "f", "old": "", "new": "x", "replace_all": false})
        )
        .is_err()
    );
    assert!(
        fx.validate("edit", &json!({"path": "f", "old": "a", "new": "x"}))
            .is_err(),
        "replace_all is required"
    );
}

#[test]
fn edit__errors_use_their_slugs_and_touch_nothing() {
    let fx = fx();
    fx.put("bin", [0xff_u8, 0xfe, b'a']);
    fx.mkdir("dir");
    fx.sparse("huge", MAX_FILE_BYTES + 1);
    fail(edit(&fx, "missing", "a", "b", false), Slug::NotFound);
    fail(edit(&fx, "dir", "a", "b", false), Slug::NotAFile);
    fail(edit(&fx, "bin", "a", "b", false), Slug::NotUtf8);
    fail(edit(&fx, "huge", "a", "b", false), Slug::TooLarge);
    fail(edit(&fx, "../x", "a", "b", false), Slug::OutsideTarget);
    fail(edit(&fx, &too_long_name(), "a", "b", false), Slug::IoError);
    assert_eq!(fs::read(fx.path("bin")).unwrap(), [0xff_u8, 0xfe, b'a']);
    assert_eq!(
        fs::metadata(fx.path("huge")).unwrap().len(),
        MAX_FILE_BYTES + 1
    );
    assert_eq!(names_in(&fx.root), ["bin", "dir", "huge"]);
    assert!(!fx.path("missing").exists());
}

// ---------------------------------------------------------------------------------------
// run

const RUN_KEYS: [&str; 8] = [
    "exit_code",
    "signal",
    "timed_out",
    "duration_ms",
    "stdout_bytes",
    "stdout_truncated",
    "stderr_bytes",
    "stderr_truncated",
];

#[test]
fn run__exit_zero_is_a_result_with_separate_stdout_and_stderr() {
    let fx = fx();
    let reply = ok(fx.run(&["sh", "-c", "echo out; echo err >&2"], 10));
    assert_eq!(keys(&reply), RUN_KEYS);
    assert_eq!(h(&reply, "exit_code"), "0");
    assert_eq!(h(&reply, "signal"), "-");
    assert_eq!(h(&reply, "timed_out"), "false");
    num(&reply, "duration_ms");
    assert_eq!(h(&reply, "stdout_bytes"), "4");
    assert_eq!(h(&reply, "stdout_truncated"), "false");
    assert_eq!(h(&reply, "stderr_bytes"), "4");
    assert_eq!(h(&reply, "stderr_truncated"), "false");
    assert_eq!(reply.bodies, ["out\n".to_string(), "err\n".to_string()]);
}

#[test]
fn run__non_zero_exit_is_a_result_not_an_error() {
    let fx = fx();
    let reply = ok(fx.run(&["sh", "-c", "echo partial; exit 3"], 10));
    assert_eq!(h(&reply, "exit_code"), "3");
    assert_eq!(h(&reply, "signal"), "-");
    assert_eq!(reply.bodies, ["partial\n".to_string(), String::new()]);
}

#[test]
fn run__stdin_is_dev_null() {
    let fx = fx();
    let start = Instant::now();
    let reply = ok(fx.run(&["cat"], 10));
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(h(&reply, "exit_code"), "0");
    assert_eq!(reply.bodies[0], "");
}

fn child_env(fx: &Fx) -> BTreeMap<String, String> {
    let reply = ok(fx.run(&["env"], 10));
    assert_eq!(h(&reply, "exit_code"), "0");
    reply.bodies[0]
        .lines()
        .map(|l| {
            let (k, v) = l.split_once('=').unwrap();
            (k.to_string(), v.to_string())
        })
        .collect()
}

#[test]
fn run__environment_is_exactly_the_contract_table_without_identity() {
    let fx = fx();
    let env = child_env(&fx);
    let names: Vec<&str> = env.keys().map(String::as_str).collect();
    let mut expected = vec![
        "GIT_PAGER",
        "GIT_TERMINAL_PROMPT",
        "HOME",
        "LANG",
        "PAGER",
        "PATH",
        "TERM",
    ];
    expected.sort();
    assert_eq!(names, expected);
    assert_eq!(env["PATH"], fx.ready.config.path);
    // HOME is the run directory's `home`; in production the run directory is /run/marionette.
    assert_eq!(env["HOME"], fx.run_dir.join("home").display().to_string());
    assert_eq!(env["LANG"], "C.UTF-8");
    assert_eq!(env["TERM"], "dumb");
    assert_eq!(env["GIT_TERMINAL_PROMPT"], "0");
    assert_eq!(env["GIT_PAGER"], "cat");
    assert_eq!(env["PAGER"], "cat");
}

#[test]
fn run__git_identity_variables_appear_only_with_an_identity() {
    let fx = fx_with(
        Identity::Person {
            name: "Ada Lovelace".to_string(),
            email: "ada@example.com".to_string(),
        },
        None,
    );
    let env = child_env(&fx);
    let names: Vec<&str> = env.keys().map(String::as_str).collect();
    let mut expected = vec![
        "GIT_AUTHOR_EMAIL",
        "GIT_AUTHOR_NAME",
        "GIT_COMMITTER_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_PAGER",
        "GIT_TERMINAL_PROMPT",
        "HOME",
        "LANG",
        "PAGER",
        "PATH",
        "TERM",
    ];
    expected.sort();
    assert_eq!(names, expected);
    assert_eq!(env["GIT_AUTHOR_NAME"], "Ada Lovelace");
    assert_eq!(env["GIT_COMMITTER_NAME"], "Ada Lovelace");
    assert_eq!(env["GIT_AUTHOR_EMAIL"], "ada@example.com");
    assert_eq!(env["GIT_COMMITTER_EMAIL"], "ada@example.com");
}

#[test]
fn run__cwd_is_a_directory_under_the_target() {
    let fx = fx();
    fx.mkdir("sub/deeper");
    fx.put("file", "");
    let reply = ok(fx.call(
        "run",
        json!({"argv": ["pwd"], "cwd": "sub/deeper", "timeout_s": 10}),
    ));
    assert_eq!(
        reply.bodies[0],
        format!("{}\n", fx.path("sub/deeper").display())
    );
    let call = |cwd: &str| fx.call("run", json!({"argv": ["pwd"], "cwd": cwd, "timeout_s": 10}));
    fail(call("missing"), Slug::NotFound);
    fail(call("file"), Slug::NotADirectory);
    fail(call(".."), Slug::OutsideTarget);
}

#[test]
fn run__timeout_bounds_and_argv_shape_are_validated() {
    let fx = fx();
    let v = |args: Value| fx.validate("run", &args);
    assert!(v(json!({"argv": ["true"], "cwd": ".", "timeout_s": 0})).is_err());
    assert!(v(json!({"argv": ["true"], "cwd": ".", "timeout_s": RUN_MAX_S + 1})).is_err());
    assert!(v(json!({"argv": [], "cwd": ".", "timeout_s": 1})).is_err());
    assert!(v(json!({"argv": ["true"], "cwd": "."})).is_err());
    assert!(v(json!({"argv": ["true"], "cwd": ".", "timeout_s": RUN_MAX_S})).is_ok());
}

#[test]
fn run__missing_program_is_program_not_found() {
    let fx = fx();
    fail(
        fx.run(&["marionette-no-such-program"], 10),
        Slug::ProgramNotFound,
    );
    let abs = fx.path("nope").display().to_string();
    fail(fx.run(&[&abs], 10), Slug::ProgramNotFound);
}

#[test]
fn run__script_without_execute_bit_is_permission_denied() {
    let fx = fx();
    fx.put("script.sh", "#!/bin/sh\necho hi\n");
    fs::set_permissions(fx.path("script.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    let abs = fx.path("script.sh").display().to_string();
    fail(fx.run(&[&abs], 10), Slug::PermissionDenied);
}

#[test]
fn run__an_argument_that_cannot_be_passed_is_spawn_failed() {
    let fx = fx();
    fail(fx.run(&["sh", "-c", "echo a\u{0}b"], 10), Slug::SpawnFailed);
}

#[test]
fn run__deadline_is_timed_out_with_header_and_captured_output() {
    let fx = fx();
    let start = Instant::now();
    let f = fail(
        fx.run(&["sh", "-c", "echo before; echo e >&2; sleep 30"], 1),
        Slug::TimedOut,
    );
    assert!(start.elapsed() < Duration::from_secs(5));
    let partial = f.partial.expect("timed_out carries the header");
    assert_eq!(keys(&partial), RUN_KEYS);
    assert_eq!(h(&partial, "exit_code"), "-");
    assert_eq!(h(&partial, "timed_out"), "true");
    assert!(num(&partial, "duration_ms") >= 1000);
    assert_eq!(h(&partial, "stdout_bytes"), "7");
    assert_eq!(partial.bodies, ["before\n".to_string(), "e\n".to_string()]);
}

#[test]
fn run__a_self_sent_signal_is_killed_by_signal() {
    let fx = fx();
    let f = fail(
        fx.run(&["sh", "-c", "echo pre; kill -TERM $$"], 10),
        Slug::KilledBySignal,
    );
    let partial = f.partial.expect("killed_by_signal carries the header");
    assert_eq!(keys(&partial), RUN_KEYS);
    assert_eq!(h(&partial, "exit_code"), "-");
    assert_eq!(h(&partial, "signal"), "15");
    assert_eq!(h(&partial, "timed_out"), "false");
    assert_eq!(partial.bodies[0], "pre\n");
}

#[test]
fn run__long_output_keeps_head_and_tail_around_the_marker() {
    let fx = fx();
    let full: String = (0..300).map(|i| format!("line{i}\n")).collect();
    let reply = ok(fx.run(
        &[
            "sh",
            "-c",
            "i=0; while [ $i -lt 300 ]; do echo line$i; i=$((i+1)); done",
        ],
        10,
    ));
    assert_eq!(h(&reply, "stdout_bytes"), full.len().to_string());
    assert_eq!(h(&reply, "stdout_truncated"), "true");
    assert_eq!(h(&reply, "stderr_truncated"), "false");
    let body = &reply.bodies[0];
    assert!(body.len() <= CAP, "body {} bytes", body.len());
    let (head, tail) = body.split_once(CUT_MARKER).expect("cut marker");
    assert!(!head.is_empty() && !tail.is_empty());
    assert!(full.starts_with(head), "head is not the stream's head");
    assert!(full.ends_with(tail), "tail is not the stream's tail");
    assert!(tail.ends_with("line299\n"));
}

#[test]
fn run__invalid_utf8_is_replaced_and_counted_as_bytes() {
    let fx = fx();
    let reply = ok(fx.run(&["printf", "a\\377b"], 10));
    assert_eq!(h(&reply, "stdout_bytes"), "3");
    assert_eq!(reply.bodies[0], "a\u{fffd}b");
}

#[test]
fn run__background_grandchild_does_not_delay_the_call_and_dies_with_it() {
    let fx = fx();
    let start = Instant::now();
    let reply = ok(fx.run(&["sh", "-c", "sleep 30 & echo $!"], 20));
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "call waited {:?}",
        start.elapsed()
    );
    assert_eq!(h(&reply, "exit_code"), "0");
    let pid = reply.bodies[0].trim().to_string();
    assert!(pid.parse::<u32>().is_ok(), "pid: {pid}");
    assert!(dies_soon(&pid), "grandchild {pid} outlived the call");
}

#[test]
fn run__background_grandchild_dies_after_a_timeout() {
    let fx = fx();
    let start = Instant::now();
    let f = fail(
        fx.run(&["sh", "-c", "sleep 30 & echo $!; sleep 30"], 1),
        Slug::TimedOut,
    );
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "call waited {:?}",
        start.elapsed()
    );
    let partial = f.partial.expect("timed_out carries the header");
    let pid = partial.bodies[0].trim().to_string();
    assert!(pid.parse::<u32>().is_ok(), "pid: {pid}");
    assert!(dies_soon(&pid), "grandchild {pid} outlived the call");
}

#[test]
fn run__streams_held_open_by_a_process_that_left_the_group_return_in_about_one_second() {
    let fx = fx();
    let start = Instant::now();
    // `setsid` puts the sleeper in a session of its own, outside the call's group, holding
    // both stdout and stderr open. It records its pid only after it has left the group, and
    // the direct child waits for that record before exiting, so the group kill cannot catch it
    // first.
    let script = "setsid sh -c 'echo $$ > left.tmp && mv left.tmp left && exec sleep 31' & \
                  while [ ! -s left ]; do :; done; cat left; echo held >&2";
    let outcome = fx.run(&["sh", "-c", script], 20);
    let elapsed = start.elapsed();
    let reply = ok(outcome);
    let seen = format!("{}{:?}", reply.header_text(), reply.bodies);
    assert!(
        !reply.bodies[1].contains("setsid"),
        "setsid did not run: {seen}"
    );
    let pid = lines(&reply.bodies[0])
        .first()
        .copied()
        .unwrap_or_default()
        .to_string();
    let escaped = pid.parse::<i32>();
    if let Ok(pid) = escaped {
        marionette::sys::kill_pid(pid, 9);
    }
    assert!(escaped.is_ok(), "stdout: {:?}", reply.bodies[0]);
    assert!(dies_soon(&pid), "escaped sleeper {pid} survived SIGKILL");
    assert!(
        elapsed >= Duration::from_millis(900),
        "returned before the one second grace: {elapsed:?}\n{seen}"
    );
    // One second shared by both streams, not one second each.
    assert!(
        elapsed < Duration::from_millis(1900),
        "the streams did not share one second: {elapsed:?}\n{seen}"
    );
    assert_eq!(h(&reply, "exit_code"), "0");
    assert_eq!(h(&reply, "stdout_truncated"), "true");
    assert_eq!(h(&reply, "stderr_truncated"), "true");
    assert_eq!(reply.bodies[0], format!("{pid}\n"));
    assert_eq!(reply.bodies[1], "held\n");
}

// ---------------------------------------------------------------------------------------
// vitals

fn jitter_fx() -> Fx {
    fx_with(
        Identity::None,
        Some(PathBuf::from("/nonexistent/jitter.toml")),
    )
}

fn publish(fx: &Fx, window_ns: u64, records: &[String]) {
    fs::write(
        fx.run_dir.join(VITALS_FILE),
        vitals::render(window_ns, records),
    )
    .unwrap();
}

#[test]
fn vitals__without_jitter_is_jitter_off() {
    let fx = fx();
    fail(fx.call("vitals", json!({})), Slug::JitterOff);
}

#[test]
fn vitals__no_published_window_is_vitals_unavailable() {
    let fx = jitter_fx();
    fail(fx.call("vitals", json!({})), Slug::VitalsUnavailable);
}

#[test]
fn vitals__an_old_window_is_vitals_stale() {
    let fx = jitter_fx();
    publish(
        &fx,
        now_ns() - 60_000_000_000,
        &["system.cpu usage=1i".to_string()],
    );
    fail(fx.call("vitals", json!({})), Slug::VitalsStale);
}

#[test]
fn vitals__a_window_from_the_future_is_vitals_stale() {
    let fx = jitter_fx();
    publish(
        &fx,
        now_ns() + 60_000_000_000,
        &["system.cpu usage=1i".to_string()],
    );
    fail(fx.call("vitals", json!({})), Slug::VitalsStale);
}

/// The first line of every vitals body: the column names, tab-separated.
const VITALS_COLUMN_LINE: &str = "measurement\ttags\tcount\tmin\tp5\tp50\tp95\tmax\tmean\tvalue";

#[test]
fn vitals__column_constant_is_the_contract_column_list() {
    assert_eq!(
        vitals::COLUMNS,
        ["count", "min", "p5", "p50", "p95", "max", "mean", "value"]
    );
}

#[test]
fn vitals__fresh_window_reports_every_key_and_a_table_in_record_order() {
    let fx = jitter_fx();
    let window_ns = now_ns();
    let records = vec![
        "system.cpu.utilization_percent,host=h,cpu=all \
         count=10i,min=3.142,p5=3.142,p50=4.625,p95=9.125,max=9.125,mean=5.125"
            .to_string(),
        "system.memory.used_bytes,host=h value=123456789i".to_string(),
        "system.load value=0.1875".to_string(),
    ];
    publish(&fx, window_ns, &records);
    let reply = ok(fx.call("vitals", json!({})));
    assert_eq!(
        keys(&reply),
        ["window", "age_s", "records", "shown", "truncated"]
    );
    assert_eq!(h(&reply, "window"), rfc3339(window_ns / 1_000_000_000));
    assert!(num(&reply, "age_s") <= 1);
    assert_eq!(h(&reply, "records"), "3");
    assert_eq!(h(&reply, "shown"), "3");
    assert_eq!(h(&reply, "truncated"), "false");
    assert_eq!(reply.bodies.len(), 1);
    assert_eq!(
        lines(&reply.bodies[0]),
        [
            VITALS_COLUMN_LINE,
            "system.cpu.utilization_percent\thost=h,cpu=all\t10\t3.142\t3.142\t4.625\t9.125\t9.125\t5.125\t-",
            "system.memory.used_bytes\thost=h\t-\t-\t-\t-\t-\t-\t-\t123456789",
            "system.load\t-\t-\t-\t-\t-\t-\t-\t-\t0.1875",
        ]
    );
}

#[test]
fn vitals__floats_round_to_four_significant_digits_and_integers_stay_exact() {
    let fx = jitter_fx();
    let records = vec![
        "a min=3.14159,p5=0.000123456,p50=-2.71828,max=1234.56,count=123456789i,value=-42i"
            .to_string(),
    ];
    publish(&fx, now_ns(), &records);
    let reply = ok(fx.call("vitals", json!({})));
    assert_eq!(
        lines(&reply.bodies[0]),
        [
            VITALS_COLUMN_LINE,
            "a\t-\t123456789\t3.142\t0.0001235\t-2.718\t-\t1235\t-\t-42",
        ]
    );
}

#[test]
fn vitals__a_field_outside_the_columns_is_appended_as_name_value() {
    let fx = jitter_fx();
    let records = vec!["net,if=lo value=1i,errors=7i".to_string()];
    publish(&fx, now_ns(), &records);
    let reply = ok(fx.call("vitals", json!({})));
    assert_eq!(
        lines(&reply.bodies[0]),
        [
            VITALS_COLUMN_LINE,
            "net\tif=lo\t-\t-\t-\t-\t-\t-\t-\t1\terrors=7",
        ]
    );
}

#[test]
fn vitals__structured_content_has_the_shown_records_with_exact_values() {
    let fx = jitter_fx();
    let window_ns = now_ns();
    let records = vec![
        "system.cpu.utilization_percent,service=jitter,host=h,cpu=all \
         count=10i,min=3.17159,p50=4.6,mean=5.0"
            .to_string(),
        "system.memory.used_bytes value=123456789i".to_string(),
    ];
    publish(&fx, window_ns, &records);
    let reply = ok(fx.call("vitals", json!({})));
    let document = reply
        .structured
        .clone()
        .expect("vitals carries structured content");
    assert_eq!(document["window"], rfc3339(window_ns / 1_000_000_000));
    assert_eq!(document["age_s"], json!(num(&reply, "age_s")));
    assert_eq!(document["truncated"], json!(false));
    assert_eq!(
        document["records"],
        json!([
            {"measurement": "system.cpu.utilization_percent",
             "tags": {"service": "jitter", "host": "h", "cpu": "all"},
             "fields": {"count": 10, "min": 3.17159, "p50": 4.6, "mean": 5.0}},
            {"measurement": "system.memory.used_bytes",
             "tags": {},
             "fields": {"value": 123456789}},
        ])
    );
    let rendered = registry::render(&Ok(reply));
    assert_eq!(rendered["isError"], json!(false));
    assert_eq!(rendered["structuredContent"], document);
}

#[test]
fn vitals__a_record_that_is_not_line_protocol_is_vitals_unavailable() {
    let fx = jitter_fx();
    publish(
        &fx,
        now_ns(),
        &[
            "system.cpu value=1i".to_string(),
            "this is not line protocol".to_string(),
        ],
    );
    fail(fx.call("vitals", json!({})), Slug::VitalsUnavailable);
}

#[test]
fn vitals__a_malformed_record_the_prefix_does_not_select_is_still_vitals_unavailable() {
    let fx = jitter_fx();
    publish(
        &fx,
        now_ns(),
        &[
            "system.cpu value=1i".to_string(),
            "this is not line protocol".to_string(),
        ],
    );
    fail(
        fx.call("vitals", json!({"prefix": "system.cpu"})),
        Slug::VitalsUnavailable,
    );
}

#[test]
fn render__no_tool_but_vitals_carries_structured_content() {
    let fx = fx();
    fx.put("a.txt", "hello\nworld\n");
    let outcomes = [
        ("inspect", fx.call("inspect", json!({}))),
        ("list", fx.call("list", json!({"path": "."}))),
        ("read", fx.call("read", json!({"path": "a.txt"}))),
        ("find", fx.call("find", json!({"path": ".", "glob": "**"}))),
        (
            "search",
            fx.call("search", json!({"path": ".", "pattern": "hello"})),
        ),
        (
            "write",
            fx.call("write", json!({"path": "b.txt", "content": "x"})),
        ),
        (
            "edit",
            fx.call(
                "edit",
                json!({"path": "a.txt", "old": "world", "new": "there", "replace_all": false}),
            ),
        ),
        ("run", fx.run(&["true"], 10)),
    ];
    for (name, outcome) in outcomes {
        let reply = ok(outcome);
        assert!(reply.structured.is_none(), "{name} has structured content");
        let rendered = registry::render(&Ok(reply));
        assert!(
            rendered.get("structuredContent").is_none(),
            "{name}: {rendered}"
        );
    }
}

#[test]
fn vitals__prefix_filters_by_measurement_name() {
    let fx = jitter_fx();
    let records = vec![
        "system.cpu,host=a value=1i".to_string(),
        "system.network,if=lo value=2i".to_string(),
        "system.network,if=eth0 value=4i".to_string(),
        "system.memory value=3i".to_string(),
    ];
    publish(&fx, now_ns(), &records);
    let reply = ok(fx.call("vitals", json!({"prefix": "system.net"})));
    assert_eq!(h(&reply, "records"), "2");
    assert_eq!(h(&reply, "shown"), "2");
    assert_eq!(
        lines(&reply.bodies[0]),
        [
            VITALS_COLUMN_LINE,
            "system.network\tif=lo\t-\t-\t-\t-\t-\t-\t-\t2",
            "system.network\tif=eth0\t-\t-\t-\t-\t-\t-\t-\t4",
        ]
    );
    let listed = &reply.structured.as_ref().expect("structured")["records"];
    assert_eq!(listed.as_array().map(Vec::len), Some(2), "{listed}");
    let reply = ok(fx.call("vitals", json!({"prefix": "disk"})));
    assert_eq!(h(&reply, "records"), "0");
    assert_eq!(h(&reply, "shown"), "0");
    assert_eq!(reply.bodies.len(), 1);
    assert_eq!(lines(&reply.bodies[0]), [VITALS_COLUMN_LINE]);
    let listed = &reply.structured.as_ref().expect("structured")["records"];
    assert_eq!(listed, &json!([]));
}

#[test]
fn vitals__truncation_is_stated_and_keeps_whole_records() {
    let fx = jitter_fx();
    let records: Vec<String> = (0..100)
        .map(|i| format!("system.cpu,core={i:03} value=12345i"))
        .collect();
    let rows: Vec<String> = (0..100)
        .map(|i| format!("system.cpu\tcore={i:03}\t-\t-\t-\t-\t-\t-\t-\t12345"))
        .collect();
    publish(&fx, now_ns(), &records);
    let reply = ok(fx.call("vitals", json!({})));
    assert_eq!(h(&reply, "records"), "100");
    assert_eq!(h(&reply, "truncated"), "true");
    let shown = num(&reply, "shown") as usize;
    assert!(shown > 0 && shown < 100, "shown {shown}");
    let body = &reply.bodies[0];
    assert!(body.len() <= CAP, "body {} bytes", body.len());
    let body_lines = lines(body);
    assert_eq!(body_lines[0], VITALS_COLUMN_LINE);
    assert_eq!(body_lines[1..], rows[..shown]);
    let document = reply.structured.as_ref().expect("structured");
    assert_eq!(document["truncated"], json!(true));
    let listed = document["records"].as_array().expect("records array");
    assert_eq!(listed.len(), shown);
    for (i, record) in listed.iter().enumerate() {
        assert_eq!(record["tags"], json!({"core": format!("{i:03}")}));
        assert_eq!(record["fields"], json!({"value": 12345}));
    }
}
