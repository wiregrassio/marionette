//! Contract tests for the pure functions of the marionette crate. Every expectation here comes
//! from `docs/INTERFACE.md` and `docs/DESIGN.md`, not from the implementation.
#![allow(non_snake_case)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use marionette::config::{self, Config, Identity, Ready, TargetMode};
use marionette::glob::matches;
use marionette::init;
use marionette::log::{self, Level};
use marionette::registry::{self, Fail, Kind, Reply, Slug};
use marionette::target;
use marionette::tools::vitals::{Number, Record};
use marionette::tools::{inspect, vitals};
use serde_json::{Value, json};

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

/// A fresh directory under the system temp dir, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("marionette-pure-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(fs::canonicalize(&dir).unwrap())
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const ALL_KEYS: [&str; 7] = [
    "MARIONETTE_TARGET",
    "MARIONETTE_GIT_IDENTITY",
    "MARIONETTE_RUN_TIMEOUT_MAX_S",
    "MARIONETTE_OUTPUT_MAX_BYTES",
    "MARIONETTE_CLONE_TIMEOUT_S",
    "MARIONETTE_JITTER",
    "PATH",
];

fn good_env() -> HashMap<String, String> {
    [
        ("MARIONETTE_TARGET", "attach"),
        ("MARIONETTE_GIT_IDENTITY", "none"),
        ("MARIONETTE_RUN_TIMEOUT_MAX_S", "600"),
        ("MARIONETTE_OUTPUT_MAX_BYTES", "65536"),
        ("MARIONETTE_CLONE_TIMEOUT_S", "300"),
        ("MARIONETTE_JITTER", "off"),
        ("PATH", "/usr/local/bin:/usr/bin:/bin"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

fn load(env: &HashMap<String, String>) -> Result<Config, config::ConfigError> {
    Config::from_lookup(&|key: &str| env.get(key).cloned())
}

fn with(key: &str, value: &str) -> Result<Config, config::ConfigError> {
    let mut env = good_env();
    env.insert(key.to_string(), value.to_string());
    load(&env)
}

fn refused(key: &str, value: &str) {
    match with(key, value) {
        Ok(cfg) => panic!("{key}={value:?} was accepted: {cfg:?}"),
        Err(err) => assert_eq!(err.key, key, "{key}={value:?} blamed the wrong key"),
    }
}

fn sample_config() -> Config {
    Config {
        target: TargetMode::Attach,
        identity: Identity::None,
        run_timeout_max_s: 120,
        output_max_bytes: 65_536,
        clone_timeout_s: 300,
        jitter: None,
        path: "/usr/bin:/bin".to_string(),
    }
}

fn sample_ready() -> Ready {
    Ready {
        version: config::VERSION.to_string(),
        init_pid: 1,
        init_start_ticks: 4242,
        config: sample_config(),
    }
}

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

// ---------------------------------------------------------------------------------------------
// config::Config::from_lookup
// ---------------------------------------------------------------------------------------------

#[test]
fn config__accepts_a_complete_valid_environment() {
    let cfg = load(&good_env()).unwrap();
    assert_eq!(cfg.target, TargetMode::Attach);
    assert_eq!(cfg.identity, Identity::None);
    assert_eq!(cfg.run_timeout_max_s, 600);
    assert_eq!(cfg.output_max_bytes, 65_536);
    assert_eq!(cfg.clone_timeout_s, 300);
    assert_eq!(cfg.jitter, None);
    assert_eq!(cfg.path, "/usr/local/bin:/usr/bin:/bin");
}

#[test]
fn config__every_key_is_required_when_unset() {
    for key in ALL_KEYS {
        let mut env = good_env();
        env.remove(key);
        match load(&env) {
            Ok(_) => panic!("{key} unset was accepted"),
            Err(err) => assert_eq!(err.key, key),
        }
    }
}

#[test]
fn config__every_key_is_refused_when_empty() {
    for key in ALL_KEYS {
        refused(key, "");
    }
}

#[test]
fn config__every_key_is_refused_with_a_sentinel_prefix() {
    for key in ALL_KEYS {
        refused(key, "SENTINEL_value");
    }
}

#[test]
fn config__control_characters_are_refused() {
    refused(
        "MARIONETTE_GIT_IDENTITY",
        "Ada Lovelace <ada@example.com>\n",
    );
    refused("MARIONETTE_TARGET", "clone:https://example.com/r\u{7}.git");
    refused("PATH", "/usr/bin\u{1}:/bin");
}

#[test]
fn config__target_attach_and_clone_parse() {
    assert_eq!(
        with("MARIONETTE_TARGET", "attach").unwrap().target,
        TargetMode::Attach
    );
    assert_eq!(
        with("MARIONETTE_TARGET", "clone:git@example.com:o/r.git")
            .unwrap()
            .target,
        TargetMode::Clone("git@example.com:o/r.git".to_string())
    );
}

#[test]
fn config__target_clone_with_empty_source_is_refused() {
    refused("MARIONETTE_TARGET", "clone:");
}

#[test]
fn config__target_outside_grammar_is_refused() {
    refused("MARIONETTE_TARGET", "mount");
    refused("MARIONETTE_TARGET", "Attach");
}

#[test]
fn config__identity_none_and_person_parse() {
    assert_eq!(
        with("MARIONETTE_GIT_IDENTITY", "none").unwrap().identity,
        Identity::None
    );
    assert_eq!(
        with("MARIONETTE_GIT_IDENTITY", "Ada Lovelace <ada@example.com>")
            .unwrap()
            .identity,
        Identity::Person {
            name: "Ada Lovelace".to_string(),
            email: "ada@example.com".to_string(),
        }
    );
}

#[test]
fn config__identity_outside_grammar_is_refused() {
    refused("MARIONETTE_GIT_IDENTITY", "Ada Lovelace");
    refused("MARIONETTE_GIT_IDENTITY", "ada@example.com");
}

#[test]
fn config__run_timeout_bounds_are_1_to_86400() {
    let key = "MARIONETTE_RUN_TIMEOUT_MAX_S";
    assert_eq!(with(key, "1").unwrap().run_timeout_max_s, 1);
    assert_eq!(with(key, "86400").unwrap().run_timeout_max_s, 86_400);
    refused(key, "0");
    refused(key, "86401");
    refused(key, "-1");
    refused(key, "ten");
}

#[test]
fn config__output_max_bounds_are_1024_to_8388608() {
    let key = "MARIONETTE_OUTPUT_MAX_BYTES";
    assert_eq!(with(key, "1024").unwrap().output_max_bytes, 1_024);
    assert_eq!(with(key, "8388608").unwrap().output_max_bytes, 8_388_608);
    refused(key, "1023");
    refused(key, "8388609");
    refused(key, "lots");
}

#[test]
fn config__clone_timeout_bounds_are_1_to_86400() {
    let key = "MARIONETTE_CLONE_TIMEOUT_S";
    assert_eq!(with(key, "1").unwrap().clone_timeout_s, 1);
    assert_eq!(with(key, "86400").unwrap().clone_timeout_s, 86_400);
    refused(key, "0");
    refused(key, "86401");
    refused(key, "1.5");
}

#[test]
fn config__jitter_off_is_none() {
    assert_eq!(with("MARIONETTE_JITTER", "off").unwrap().jitter, None);
}

#[test]
fn config__jitter_existing_absolute_path_is_accepted() {
    let dir = Scratch::new("jitter-ok");
    let file = dir.path().join("jitter.toml");
    fs::write(&file, "").unwrap();
    let cfg = with("MARIONETTE_JITTER", file.to_str().unwrap()).unwrap();
    assert_eq!(cfg.jitter, Some(file));
}

#[test]
fn config__jitter_missing_file_is_refused() {
    let dir = Scratch::new("jitter-missing");
    let file = dir.path().join("absent.toml");
    refused("MARIONETTE_JITTER", file.to_str().unwrap());
}

#[test]
fn config__jitter_relative_path_is_refused() {
    refused("MARIONETTE_JITTER", "deploy/jitter.toml");
}

// ---------------------------------------------------------------------------------------------
// config::Ready::render and Ready::parse
// ---------------------------------------------------------------------------------------------

#[test]
fn ready__render_has_exactly_the_contract_keys_in_order() {
    let text = sample_ready().render();
    let keys: Vec<&str> = text
        .lines()
        .map(|line| line.split_once('=').expect("key=value line").0)
        .collect();
    assert_eq!(keys, READY_KEYS);
}

#[test]
fn ready__render_values_follow_the_contract() {
    let text = sample_ready().render();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], format!("version={}", config::VERSION));
    assert_eq!(lines[1], "init_pid=1");
    assert_eq!(lines[2], "init_start_ticks=4242");
    assert_eq!(lines[3], "target=attach");
    assert_eq!(lines[4], "git_identity=none");
    assert_eq!(lines[5], "run_timeout_max_s=120");
    assert_eq!(lines[6], "output_max_bytes=65536");
    assert_eq!(lines[7], "clone_timeout_s=300");
    assert_eq!(lines[8], "jitter=off");
    assert_eq!(lines[9], "path=/usr/bin:/bin");
}

#[test]
fn ready__clear_removes_the_ready_file_and_its_temporary_file() {
    let dir = Scratch::new("ready-clear");
    fs::write(dir.path().join("ready"), sample_ready().render()).unwrap();
    fs::write(dir.path().join("ready.tmp"), "partial").unwrap();
    Ready::clear(dir.path()).unwrap();
    assert!(!dir.path().join("ready").exists());
    assert!(!dir.path().join("ready.tmp").exists());
}

#[test]
fn ready__clear_succeeds_when_neither_file_exists() {
    let dir = Scratch::new("ready-clear-empty");
    Ready::clear(dir.path()).unwrap();
    Ready::clear(dir.path()).unwrap();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn ready__parse_inverts_render() {
    let ready = sample_ready();
    assert_eq!(Ready::parse(&ready.render()).unwrap(), ready);
}

#[test]
fn ready__parse_inverts_render_for_clone_identity_and_jitter() {
    let dir = Scratch::new("ready-rt");
    let jitter = dir.path().join("j.toml");
    fs::write(&jitter, "").unwrap();
    let mut ready = sample_ready();
    ready.init_pid = 31337;
    ready.config.target = TargetMode::Clone("https://example.com/o/r.git".to_string());
    ready.config.identity = Identity::Person {
        name: "Ada Lovelace".to_string(),
        email: "ada@example.com".to_string(),
    };
    ready.config.jitter = Some(jitter);
    assert_eq!(Ready::parse(&ready.render()).unwrap(), ready);
}

#[test]
fn ready__parse_refuses_a_missing_key() {
    let text = sample_ready().render();
    for skip in READY_KEYS {
        let cut: String = text
            .lines()
            .filter(|line| !line.starts_with(&format!("{skip}=")))
            .map(|line| format!("{line}\n"))
            .collect();
        assert!(Ready::parse(&cut).is_err(), "missing {skip} was accepted");
    }
}

#[test]
fn ready__parse_refuses_an_unknown_key() {
    let text = format!("{}extra=1\n", sample_ready().render());
    assert!(Ready::parse(&text).is_err());
}

#[test]
fn ready__parse_refuses_a_repeated_key() {
    let text = sample_ready().render();
    let first = text.lines().next().unwrap();
    let doubled = format!("{first}\n{text}");
    assert!(Ready::parse(&doubled).is_err());
}

#[test]
fn ready__parse_refuses_reordered_keys() {
    let text = sample_ready().render();
    let mut lines: Vec<&str> = text.lines().collect();
    lines.swap(1, 2);
    let swapped: String = lines.iter().map(|l| format!("{l}\n")).collect();
    assert!(Ready::parse(&swapped).is_err());
}

#[test]
fn ready__parse_refuses_a_value_outside_its_grammar() {
    let text = sample_ready().render();
    let bad = text.replace("init_pid=1\n", "init_pid=one\n");
    assert_ne!(bad, text);
    assert!(Ready::parse(&bad).is_err());
    let bad = text.replace("run_timeout_max_s=120\n", "run_timeout_max_s=0\n");
    assert!(Ready::parse(&bad).is_err());
}

// ---------------------------------------------------------------------------------------------
// config::parse_start_ticks
// ---------------------------------------------------------------------------------------------

#[test]
fn parse_start_ticks__reads_field_22_past_a_comm_with_spaces_and_parens() {
    let stat = "42 (we ird) (x)) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 987654 20 21";
    assert_eq!(config::parse_start_ticks(stat), Some(987_654));
}

#[test]
fn parse_start_ticks__reads_field_22_of_a_plain_line() {
    let stat = "1 (marionette) S 0 1 1 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 555 1000 10";
    assert_eq!(config::parse_start_ticks(stat), Some(555));
}

#[test]
fn parse_start_ticks__a_truncated_line_is_none() {
    assert_eq!(config::parse_start_ticks("42 (x) S 1 2 3"), None);
}

// ---------------------------------------------------------------------------------------------
// glob::matches
// ---------------------------------------------------------------------------------------------

#[test]
fn glob__literal_matches_itself_only() {
    assert!(matches("a.rs", "a.rs"));
    assert!(!matches("a.rs", "b.rs"));
}

#[test]
fn glob__whole_path_must_match() {
    assert!(!matches("a", "ab"));
    assert!(!matches("b", "ab"));
    assert!(!matches("src", "src/a.rs"));
}

#[test]
fn glob__question_mark_matches_one_non_slash_character() {
    assert!(matches("a?c", "abc"));
    assert!(!matches("a?c", "ac"));
    assert!(!matches("a?c", "abbc"));
    assert!(!matches("a?c", "a/c"));
}

#[test]
fn glob__star_matches_any_run_without_slash() {
    assert!(matches("*.rs", "main.rs"));
    assert!(matches("*.rs", ".rs"));
    assert!(matches("src/*", "src/a.rs"));
}

#[test]
fn glob__star_does_not_cross_a_slash() {
    assert!(!matches("*.rs", "src/main.rs"));
    assert!(!matches("src/*", "src/a/b.rs"));
}

#[test]
fn glob__double_star_crosses_slashes() {
    assert!(matches("src/**", "src/a/b/c.rs"));
    assert!(matches("**.rs", "src/a/b.rs"));
    assert!(matches("a/**/z", "a/b/c/z"));
}

#[test]
fn glob__double_star_slash_matches_x_at_the_top_level() {
    assert!(matches("**/x", "x"));
    assert!(matches("**/x", "a/x"));
    assert!(matches("**/x", "a/b/x"));
    assert!(!matches("**/x", "ax"));
}

#[test]
fn glob__double_star_slash_matches_nothing_in_the_middle() {
    assert!(matches("a/**/z", "a/z"));
}

#[test]
fn glob__other_characters_match_themselves() {
    assert!(matches("[a].rs", "[a].rs"));
    assert!(!matches("[a].rs", "a.rs"));
    assert!(matches("a+b{c}", "a+b{c}"));
}

// ---------------------------------------------------------------------------------------------
// log::render, rfc3339_ms, rfc3339_s
// ---------------------------------------------------------------------------------------------

fn one_line(line: &str) -> &str {
    let body = line.strip_suffix('\n').unwrap_or(line);
    assert!(!body.contains('\n'), "event spans lines: {line:?}");
    body
}

#[test]
fn log__render_has_ts_level_event_then_fields() {
    let line = log::render(
        1_794_853_800_000,
        Level::Info,
        "ready",
        &[("version", "0.1.0"), ("jitter", "off")],
    );
    assert_eq!(
        one_line(&line),
        "ts=2026-11-16T18:30:00.000Z level=info event=ready version=0.1.0 jitter=off"
    );
}

#[test]
fn log__render_error_level() {
    let line = log::render(0, Level::Error, "config_invalid", &[("key", "PATH")]);
    assert_eq!(
        one_line(&line),
        "ts=1970-01-01T00:00:00.000Z level=error event=config_invalid key=PATH"
    );
}

#[test]
fn log__render_quotes_a_value_with_a_space() {
    let line = log::render(0, Level::Info, "x", &[("detail", "a b")]);
    assert!(one_line(&line).ends_with(" detail=\"a b\""), "{line}");
}

#[test]
fn log__render_quotes_a_value_with_an_equals_sign() {
    let line = log::render(0, Level::Info, "x", &[("detail", "a=b")]);
    assert!(one_line(&line).ends_with(" detail=\"a=b\""), "{line}");
}

#[test]
fn log__render_quotes_and_escapes_a_value_with_a_double_quote() {
    let line = log::render(0, Level::Info, "x", &[("detail", "say \"hi\"")]);
    assert!(
        one_line(&line).ends_with(" detail=\"say \\\"hi\\\"\""),
        "{line}"
    );
}

#[test]
fn log__render_escapes_backslash_inside_a_quoted_value() {
    let line = log::render(0, Level::Info, "x", &[("detail", "a \\ b")]);
    assert!(one_line(&line).ends_with(" detail=\"a \\\\ b\""), "{line}");
}

#[test]
fn log__render_leaves_a_plain_value_unquoted() {
    let line = log::render(0, Level::Info, "x", &[("pid", "42")]);
    assert!(one_line(&line).ends_with(" pid=42"), "{line}");
}

#[test]
fn log__rfc3339_ms_epoch() {
    assert_eq!(log::rfc3339_ms(0), "1970-01-01T00:00:00.000Z");
}

#[test]
fn log__rfc3339_ms_keeps_milliseconds() {
    assert_eq!(
        log::rfc3339_ms(1_794_853_800_123),
        "2026-11-16T18:30:00.123Z"
    );
}

#[test]
fn log__rfc3339_s_epoch() {
    assert_eq!(log::rfc3339_s(0), "1970-01-01T00:00:00Z");
}

#[test]
fn log__rfc3339_s_leap_day() {
    assert_eq!(log::rfc3339_s(1_709_164_800), "2024-02-29T00:00:00Z");
    assert_eq!(log::rfc3339_s(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(log::rfc3339_s(951_868_800), "2000-03-01T00:00:00Z");
}

#[test]
fn log__rfc3339_s_known_date() {
    assert_eq!(log::rfc3339_s(1_794_853_800), "2026-11-16T18:30:00Z");
}

#[test]
fn log__rfc3339_s_end_of_year() {
    assert_eq!(log::rfc3339_s(1_798_761_599), "2026-12-31T23:59:59Z");
}

// ---------------------------------------------------------------------------------------------
// target::is_mount_point, resolve, display
// ---------------------------------------------------------------------------------------------

const MOUNTINFO: &str = "\
22 1 0:21 / / rw,relatime - overlay overlay rw,lowerdir=/l
36 22 98:0 / /target rw,noatime master:1 - ext4 /dev/root rw
37 22 0:30 / /run/marionette rw,nosuid - tmpfs tmpfs rw
";

#[test]
fn target__is_mount_point_finds_a_listed_mount() {
    assert!(target::is_mount_point(MOUNTINFO, "/target"));
    assert!(target::is_mount_point(MOUNTINFO, "/run/marionette"));
}

#[test]
fn target__is_mount_point_refuses_a_prefix_of_a_mount_point() {
    assert!(!target::is_mount_point(MOUNTINFO, "/targ"));
    assert!(!target::is_mount_point(MOUNTINFO, "/run"));
}

#[test]
fn target__is_mount_point_refuses_a_path_under_a_mount_point() {
    assert!(!target::is_mount_point(MOUNTINFO, "/target/sub"));
}

#[test]
fn target__is_mount_point_reads_the_fifth_field_not_the_root_field() {
    let info = "40 22 98:0 /target /mnt rw - ext4 /dev/root rw\n";
    assert!(!target::is_mount_point(info, "/target"));
    assert!(target::is_mount_point(info, "/mnt"));
}

fn slug_of(result: Result<PathBuf, Fail>) -> Slug {
    match result {
        Ok(path) => panic!("expected a failure, resolved to {}", path.display()),
        Err(fail) => fail.slug,
    }
}

#[test]
fn target__resolve_joins_a_relative_path_onto_the_root() {
    let root = Scratch::new("res-rel");
    fs::create_dir_all(root.path().join("a")).unwrap();
    fs::write(root.path().join("a/b"), "").unwrap();
    assert_eq!(
        target::resolve(root.path(), "a/b").unwrap(),
        root.path().join("a/b")
    );
}

#[test]
fn target__resolve_dot_is_the_root() {
    let root = Scratch::new("res-dot");
    assert_eq!(target::resolve(root.path(), ".").unwrap(), root.path());
}

#[test]
fn target__resolve_takes_an_absolute_path_under_the_root() {
    let root = Scratch::new("res-abs");
    fs::write(root.path().join("f"), "").unwrap();
    let raw = root.path().join("f");
    assert_eq!(
        target::resolve(root.path(), raw.to_str().unwrap()).unwrap(),
        raw
    );
}

#[test]
fn target__resolve_refuses_an_absolute_path_outside_the_root() {
    let root = Scratch::new("res-abs-out");
    assert_eq!(
        slug_of(target::resolve(root.path(), "/etc/passwd")),
        Slug::OutsideTarget
    );
}

#[test]
fn target__resolve_collapses_dotdot_inside_the_root() {
    let root = Scratch::new("res-dotdot-in");
    fs::create_dir_all(root.path().join("a")).unwrap();
    fs::write(root.path().join("b"), "").unwrap();
    assert_eq!(
        target::resolve(root.path(), "a/../b").unwrap(),
        root.path().join("b")
    );
}

#[test]
fn target__resolve_refuses_dotdot_that_leaves_the_root() {
    let root = Scratch::new("res-dotdot-out");
    fs::create_dir_all(root.path().join("a")).unwrap();
    assert_eq!(
        slug_of(target::resolve(root.path(), "../outside")),
        Slug::OutsideTarget
    );
    assert_eq!(
        slug_of(target::resolve(root.path(), "a/../../outside")),
        Slug::OutsideTarget
    );
}

#[test]
fn target__resolve_dotdot_after_a_missing_component_is_not_found() {
    let root = Scratch::new("res-dotdot-missing");
    fs::write(root.path().join("b"), "").unwrap();
    assert_eq!(
        slug_of(target::resolve(root.path(), "missing/../b")),
        Slug::NotFound
    );
    assert_eq!(
        slug_of(target::resolve(root.path(), "missing/../../outside")),
        Slug::NotFound
    );
}

#[test]
fn target__resolve_dotdot_after_a_symlink_is_the_parent_of_its_target() {
    let root = Scratch::new("res-link-dotdot");
    fs::create_dir_all(root.path().join("real/sub")).unwrap();
    fs::write(root.path().join("real/x"), "").unwrap();
    std::os::unix::fs::symlink(root.path().join("real/sub"), root.path().join("alias")).unwrap();
    // Textually `alias/../x` is `x` at the root, which does not exist; through the link it is
    // `real/x`.
    assert_eq!(
        target::resolve(root.path(), "alias/../x").unwrap(),
        root.path().join("real/x")
    );
}

#[test]
fn target__resolve_through_a_dangling_symlink_is_io_error() {
    let root = Scratch::new("res-dangling");
    std::os::unix::fs::symlink(root.path().join("nowhere"), root.path().join("dangle")).unwrap();
    assert_eq!(
        slug_of(target::resolve(root.path(), "dangle")),
        Slug::IoError
    );
    assert_eq!(
        slug_of(target::resolve(root.path(), "dangle/x")),
        Slug::IoError
    );
}

#[test]
fn target__resolve_refuses_a_symlink_that_leaves_the_root() {
    let base = Scratch::new("res-link-out");
    let root = base.path().join("root");
    let outside = base.path().join("outside");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret"), "").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
    assert_eq!(
        slug_of(target::resolve(&root, "escape/secret")),
        Slug::OutsideTarget
    );
    assert_eq!(
        slug_of(target::resolve(&root, "escape/not-yet")),
        Slug::OutsideTarget
    );
}

#[test]
fn target__resolve_follows_a_symlink_inside_the_root() {
    let root = Scratch::new("res-link-in");
    fs::create_dir_all(root.path().join("real")).unwrap();
    fs::write(root.path().join("real/f"), "").unwrap();
    std::os::unix::fs::symlink(root.path().join("real"), root.path().join("alias")).unwrap();
    assert_eq!(
        target::resolve(root.path(), "alias/f").unwrap(),
        root.path().join("real/f")
    );
}

#[test]
fn target__resolve_accepts_a_path_that_does_not_exist_yet() {
    let root = Scratch::new("res-new");
    assert_eq!(
        target::resolve(root.path(), "new/dir/file.txt").unwrap(),
        root.path().join("new/dir/file.txt")
    );
}

#[test]
fn target__resolve_refuses_a_sibling_sharing_the_root_as_prefix() {
    let base = Scratch::new("res-sibling");
    let root = base.path().join("root");
    let sibling = base.path().join("rootABC");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    assert_eq!(
        slug_of(target::resolve(&root, sibling.to_str().unwrap())),
        Slug::OutsideTarget
    );
    assert_eq!(
        slug_of(target::resolve(&root, "../rootABC")),
        Slug::OutsideTarget
    );
}

#[test]
fn target__display_root_is_dot() {
    let root = Path::new("/target");
    assert_eq!(target::display(root, root), ".");
}

#[test]
fn target__display_is_relative_to_the_root() {
    let root = Path::new("/target");
    assert_eq!(target::display(root, Path::new("/target/a/b.rs")), "a/b.rs");
}

fn escaped(bytes: &[u8]) -> String {
    use std::os::unix::ffi::OsStrExt;
    target::escape(std::ffi::OsStr::from_bytes(bytes))
}

#[test]
fn target__escape_leaves_a_plain_name_alone() {
    assert_eq!(
        escaped("src/main.rs \u{e9}".as_bytes()),
        "src/main.rs \u{e9}"
    );
}

#[test]
fn target__escape_rewrites_backslash_and_control_characters() {
    assert_eq!(escaped(b"a\\b"), "a\\\\b");
    assert_eq!(escaped(b"a\nb"), "a\\nb");
    assert_eq!(escaped(b"a\rb"), "a\\rb");
    assert_eq!(escaped(b"a\tb"), "a\\tb");
    assert_eq!(escaped(b"a\x01b\x1fc\x7fd"), "a\\x01b\\x1fc\\x7fd");
}

#[test]
fn target__escape_rewrites_each_invalid_utf8_byte() {
    assert_eq!(escaped(b"a\xffb\xc3"), "a\\xffb\\xc3");
}

#[test]
fn target__escape_writes_a_c1_control_as_one_hex_escape_per_utf8_byte() {
    assert_eq!(escaped("a\u{85}b".as_bytes()), "a\\xc2\\x85b");
    assert_eq!(escaped("\u{80}\u{9f}".as_bytes()), "\\xc2\\x80\\xc2\\x9f");
    // U+00A0 is the first character past the C1 block and is kept.
    assert_eq!(escaped("\u{a0}".as_bytes()), "\u{a0}");
}

#[test]
fn target__escape_keeps_distinct_names_distinct_and_on_one_line() {
    let names: [&[u8]; 4] = [b"a\nb", b"a\\nb", b"a\\x0ab", b"a\x0ab\\"];
    let out: Vec<String> = names.iter().map(|n| escaped(n)).collect();
    for (i, a) in out.iter().enumerate() {
        assert!(!a.contains('\n'), "{a:?}");
        for b in &out[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// registry
// ---------------------------------------------------------------------------------------------

const TOOL_NAMES: [&str; 9] = [
    "inspect", "list", "read", "find", "search", "write", "edit", "run", "vitals",
];

fn input_schema(tool: &registry::Tool) -> Value {
    let described = tool.describe();
    assert_eq!(described["name"], tool.name);
    let schema = described["inputSchema"].clone();
    assert_eq!(schema["type"], "object", "{}: schema type", tool.name);
    schema
}

/// A value the schema for this property allows.
fn allowed_value(prop: &Value) -> Value {
    match prop["type"].as_str() {
        Some("string") => json!("x"),
        Some("integer") => prop["minimum"].clone(),
        Some("boolean") => json!(true),
        Some("array") => json!(["x"]),
        other => panic!("unexpected schema type {other:?} in {prop}"),
    }
}

/// A value of the wrong JSON type for this property.
fn wrong_type(prop: &Value) -> Value {
    match prop["type"].as_str() {
        Some("string") => json!(7),
        Some("integer") => json!("7"),
        Some("boolean") => json!("true"),
        Some("array") => json!("x"),
        other => panic!("unexpected schema type {other:?} in {prop}"),
    }
}

fn full_args(schema: &Value) -> serde_json::Map<String, Value> {
    let mut args = serde_json::Map::new();
    if let Some(props) = schema["properties"].as_object() {
        for (name, prop) in props {
            args.insert(name.clone(), allowed_value(prop));
        }
    }
    args
}

fn refuses_naming(tool: &registry::Tool, args: Value, name: &str) {
    match tool.validate(&args) {
        Ok(_) => panic!("{}: {args} was accepted", tool.name),
        Err(message) => assert!(
            message.contains(name),
            "{}: message {message:?} does not name {name}",
            tool.name
        ),
    }
}

#[test]
fn registry__tools_are_the_nine_names_in_frozen_order() {
    let names: Vec<&str> = registry::tools(&sample_ready())
        .iter()
        .map(|tool| tool.name)
        .collect();
    assert_eq!(names, TOOL_NAMES);
}

#[test]
fn registry__schema_forbids_additional_properties() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        assert_eq!(
            schema["additionalProperties"],
            json!(false),
            "{}",
            tool.name
        );
    }
}

#[test]
fn registry__schema_properties_are_the_declared_params() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        let mut props: Vec<String> = schema["properties"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        props.sort();
        let mut params: Vec<String> = tool.params.iter().map(|p| p.name.to_string()).collect();
        params.sort();
        assert_eq!(props, params, "{}", tool.name);
    }
}

#[test]
fn registry__schema_required_is_the_required_params() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        let mut required: Vec<String> = schema["required"]
            .as_array()
            .map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect())
            .unwrap_or_default();
        required.sort();
        let mut declared: Vec<String> = tool
            .params
            .iter()
            .filter(|p| p.required)
            .map(|p| p.name.to_string())
            .collect();
        declared.sort();
        assert_eq!(required, declared, "{}", tool.name);
    }
}

#[test]
fn registry__schema_kinds_and_bounds_agree_with_params() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        for param in &tool.params {
            let prop = &schema["properties"][param.name];
            let ctx = format!("{}.{}", tool.name, param.name);
            match param.kind {
                Kind::Str { non_empty } => {
                    assert_eq!(prop["type"], "string", "{ctx}");
                    if non_empty {
                        assert_eq!(prop["minLength"], json!(1), "{ctx}");
                    }
                }
                Kind::Int { min, max } => {
                    assert_eq!(prop["type"], "integer", "{ctx}");
                    assert_eq!(prop["minimum"], json!(min), "{ctx}");
                    assert_eq!(prop["maximum"], json!(max), "{ctx}");
                }
                Kind::Bool => assert_eq!(prop["type"], "boolean", "{ctx}"),
                Kind::StrList => {
                    assert_eq!(prop["type"], "array", "{ctx}");
                    assert_eq!(prop["items"]["type"], "string", "{ctx}");
                    assert_eq!(prop["minItems"], json!(1), "{ctx}");
                }
            }
        }
    }
}

#[test]
fn registry__schema_allowed_arguments_validate() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        let args = Value::Object(full_args(&schema));
        if let Err(message) = tool.validate(&args) {
            panic!("{}: {args} refused: {message}", tool.name);
        }
    }
}

#[test]
fn registry__only_required_arguments_validate() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        let mut args = full_args(&schema);
        for param in tool.params.iter().filter(|p| !p.required) {
            args.remove(param.name);
        }
        let args = Value::Object(args);
        if let Err(message) = tool.validate(&args) {
            panic!("{}: {args} refused: {message}", tool.name);
        }
    }
}

#[test]
fn registry__integer_bounds_are_inclusive() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        for param in &tool.params {
            if let Kind::Int { max, .. } = param.kind {
                let mut args = full_args(&schema);
                args.insert(param.name.to_string(), json!(max));
                if let Err(message) = tool.validate(&Value::Object(args)) {
                    panic!("{}.{} = max refused: {message}", tool.name, param.name);
                }
            }
        }
    }
}

#[test]
fn registry__missing_required_is_refused_naming_it() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        for param in tool.params.iter().filter(|p| p.required) {
            let mut args = full_args(&schema);
            args.remove(param.name);
            refuses_naming(&tool, Value::Object(args), param.name);
        }
    }
}

#[test]
fn registry__wrong_type_is_refused_naming_it() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        for param in &tool.params {
            let mut args = full_args(&schema);
            args.insert(
                param.name.to_string(),
                wrong_type(&schema["properties"][param.name]),
            );
            refuses_naming(&tool, Value::Object(args), param.name);
        }
    }
}

#[test]
fn registry__integer_out_of_range_is_refused_naming_it() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        for param in &tool.params {
            if let Kind::Int { min, max } = param.kind {
                // A bound at the edge of i64 has no out-of-range integer on that side.
                for bad in [min.checked_sub(1), max.checked_add(1)]
                    .into_iter()
                    .flatten()
                {
                    let mut args = full_args(&schema);
                    args.insert(param.name.to_string(), json!(bad));
                    refuses_naming(&tool, Value::Object(args), param.name);
                }
            }
        }
    }
}

#[test]
fn registry__non_integer_number_is_refused_naming_it() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        for param in &tool.params {
            if let Kind::Int { min, .. } = param.kind {
                let mut args = full_args(&schema);
                args.insert(param.name.to_string(), json!(min as f64 + 0.5));
                refuses_naming(&tool, Value::Object(args), param.name);
            }
        }
    }
}

#[test]
fn registry__empty_string_where_non_empty_is_refused_naming_it() {
    let mut checked = 0;
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        for param in &tool.params {
            if let Kind::Str { non_empty: true } = param.kind {
                let mut args = full_args(&schema);
                args.insert(param.name.to_string(), json!(""));
                refuses_naming(&tool, Value::Object(args), param.name);
                checked += 1;
            }
        }
    }
    assert!(checked > 0, "no non-empty string parameter exists to check");
}

#[test]
fn registry__empty_string_where_allowed_validates() {
    let tools = registry::tools(&sample_ready());
    let write = tools.iter().find(|t| t.name == "write").unwrap();
    let args = json!({"path": "f", "content": ""});
    if let Err(message) = write.validate(&args) {
        panic!("write with empty content refused: {message}");
    }
}

#[test]
fn registry__empty_list_is_refused_naming_it() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        for param in &tool.params {
            if let Kind::StrList = param.kind {
                let mut args = full_args(&schema);
                args.insert(param.name.to_string(), json!([]));
                refuses_naming(&tool, Value::Object(args), param.name);
                let mut args = full_args(&schema);
                args.insert(param.name.to_string(), json!(["x", 1]));
                refuses_naming(&tool, Value::Object(args), param.name);
            }
        }
    }
}

#[test]
fn registry__unknown_key_is_refused_naming_it() {
    for tool in registry::tools(&sample_ready()) {
        let schema = input_schema(&tool);
        let mut args = full_args(&schema);
        args.insert("bogus_key".to_string(), json!("x"));
        refuses_naming(&tool, Value::Object(args), "bogus_key");
    }
}

#[test]
fn registry__run_timeout_maximum_is_the_configured_ceiling() {
    for ceiling in [1_u64, 120, 86_400] {
        let mut ready = sample_ready();
        ready.config.run_timeout_max_s = ceiling;
        let tools = registry::tools(&ready);
        let run = tools.iter().find(|t| t.name == "run").unwrap();
        let schema = input_schema(run);
        assert_eq!(schema["properties"]["timeout_s"]["minimum"], json!(1));
        assert_eq!(schema["properties"]["timeout_s"]["maximum"], json!(ceiling));
        let over = json!({"argv": ["true"], "cwd": ".", "timeout_s": ceiling + 1});
        refuses_naming(run, over, "timeout_s");
        let at = json!({"argv": ["true"], "cwd": ".", "timeout_s": ceiling});
        assert!(run.validate(&at).is_ok());
    }
}

#[test]
fn registry__frozen_parameter_tables() {
    let tools = registry::tools(&sample_ready());
    let table: Vec<(&str, Vec<(&str, bool)>)> = tools
        .iter()
        .map(|t| {
            (
                t.name,
                t.params.iter().map(|p| (p.name, p.required)).collect(),
            )
        })
        .collect();
    let mut by_name: HashMap<&str, Vec<(&str, bool)>> = table.into_iter().collect();
    for list in by_name.values_mut() {
        list.sort();
    }
    let mut expect = |name: &str, mut params: Vec<(&str, bool)>| {
        params.sort();
        assert_eq!(by_name.remove(name).unwrap(), params, "{name}");
    };
    expect("inspect", vec![]);
    expect("list", vec![("path", true)]);
    expect(
        "read",
        vec![("path", true), ("start_line", false), ("max_lines", false)],
    );
    expect("find", vec![("path", true), ("glob", true)]);
    expect(
        "search",
        vec![("path", true), ("pattern", true), ("glob", false)],
    );
    expect("write", vec![("path", true), ("content", true)]);
    expect(
        "edit",
        vec![
            ("path", true),
            ("old", true),
            ("new", true),
            ("replace_all", true),
        ],
    );
    expect(
        "run",
        vec![("argv", true), ("cwd", true), ("timeout_s", true)],
    );
    expect("vitals", vec![("prefix", false)]);
}

#[test]
fn registry__only_run_is_cancellable() {
    for tool in registry::tools(&sample_ready()) {
        assert_eq!(tool.cancellable, tool.name == "run", "{}", tool.name);
    }
}

fn list_args() -> registry::Args {
    let tools = registry::tools(&sample_ready());
    let list = tools.iter().find(|t| t.name == "list").unwrap();
    list.validate(&json!({"path": "."})).unwrap()
}

/// Whether `get` panics. The arguments are built before, so only the getter can panic.
fn getter_panics(get: impl FnOnce(&registry::Args)) -> bool {
    let args = list_args();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| get(&args))).is_err()
}

#[test]
fn registry__args_getter_for_a_declared_name_does_not_panic() {
    assert!(!getter_panics(|args| assert_eq!(args.str("path"), ".")));
}

#[test]
fn registry__args_getter_for_an_undeclared_name_panics() {
    assert!(getter_panics(|args| {
        let _ = args.opt_str("content");
    }));
    assert!(getter_panics(|args| {
        let _ = args.bool("replace_all");
    }));
}

#[test]
fn registry__args_getter_with_the_wrong_kind_panics() {
    assert!(getter_panics(|args| {
        let _ = args.opt_int("path");
    }));
}

fn texts(result: &Value) -> Vec<String> {
    result["content"]
        .as_array()
        .expect("content array")
        .iter()
        .map(|item| {
            assert_eq!(item["type"], "text");
            item["text"].as_str().expect("text").to_string()
        })
        .collect()
}

fn sample_reply() -> Reply {
    Reply {
        header: vec![("path", "a.txt".to_string()), ("bytes", "3".to_string())],
        bodies: vec!["abc".to_string(), String::new()],
        structured: None,
    }
}

#[test]
fn registry__render_ok_without_structured_has_no_structured_content() {
    let result = registry::render(&Ok(sample_reply()));
    assert!(result.get("structuredContent").is_none(), "{result}");
}

#[test]
fn registry__render_ok_with_structured_carries_it_as_structured_content() {
    let document = json!({"window": "w", "age_s": 1, "truncated": false, "records": []});
    let mut reply = sample_reply();
    reply.structured = Some(document.clone());
    let result = registry::render(&Ok(reply));
    assert_eq!(result["isError"], json!(false));
    assert_eq!(result["structuredContent"], document);
    assert_eq!(texts(&result).len(), 3);
}

#[test]
fn registry__render_err_never_carries_structured_content() {
    let mut partial = sample_reply();
    partial.structured = Some(json!({"records": []}));
    let mut fail = Fail::new(Slug::TimedOut, "deadline of 5 s passed");
    fail.partial = Some(partial);
    let result = registry::render(&Err(fail));
    assert_eq!(result["isError"], json!(true));
    assert!(result.get("structuredContent").is_none(), "{result}");
}

#[test]
fn registry__render_ok_is_header_then_bodies() {
    let result = registry::render(&Ok(sample_reply()));
    assert_eq!(result["isError"], json!(false));
    let blocks = texts(&result);
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0].trim_end_matches('\n'), "path: a.txt\nbytes: 3");
    assert_eq!(blocks[1], "abc");
    assert_eq!(blocks[2], "", "an empty body block is still present");
}

#[test]
fn registry__render_err_first_block_is_exactly_the_error_line() {
    let fail = Fail::new(Slug::NotFound, "/target/a.txt does not exist");
    let result = registry::render(&Err(fail));
    assert_eq!(result["isError"], json!(true));
    let blocks = texts(&result);
    assert_eq!(
        blocks,
        vec!["error: not_found: /target/a.txt does not exist"]
    );
}

#[test]
fn registry__render_err_carries_partial_blocks_after_the_error() {
    let mut fail = Fail::new(Slug::TimedOut, "deadline of 5 s passed");
    fail.partial = Some(sample_reply());
    let result = registry::render(&Err(fail));
    assert_eq!(result["isError"], json!(true));
    let blocks = texts(&result);
    assert_eq!(blocks.len(), 4);
    assert_eq!(blocks[0], "error: timed_out: deadline of 5 s passed");
    assert_eq!(blocks[1].trim_end_matches('\n'), "path: a.txt\nbytes: 3");
    assert_eq!(blocks[2], "abc");
    assert_eq!(blocks[3], "");
}

#[test]
fn registry__slug_as_str_matches_the_errors_table() {
    let table = [
        (Slug::OutsideTarget, "outside_target"),
        (Slug::NotFound, "not_found"),
        (Slug::NotAFile, "not_a_file"),
        (Slug::NotADirectory, "not_a_directory"),
        (Slug::IsADirectory, "is_a_directory"),
        (Slug::NotUtf8, "not_utf8"),
        (Slug::TooLarge, "too_large"),
        (Slug::LineTooLong, "line_too_long"),
        (Slug::OutOfRange, "out_of_range"),
        (Slug::InvalidPattern, "invalid_pattern"),
        (Slug::NoMatch, "no_match"),
        (Slug::AmbiguousMatch, "ambiguous_match"),
        (Slug::NoChange, "no_change"),
        (Slug::IoError, "io_error"),
        (Slug::ProgramNotFound, "program_not_found"),
        (Slug::PermissionDenied, "permission_denied"),
        (Slug::SpawnFailed, "spawn_failed"),
        (Slug::TimedOut, "timed_out"),
        (Slug::KilledBySignal, "killed_by_signal"),
        (Slug::JitterOff, "jitter_off"),
        (Slug::VitalsUnavailable, "vitals_unavailable"),
        (Slug::VitalsStale, "vitals_stale"),
    ];
    for (slug, text) in table {
        assert_eq!(slug.as_str(), text);
    }
}

// ---------------------------------------------------------------------------------------------
// tools::inspect
// ---------------------------------------------------------------------------------------------

const STATUS_HEAD: &str = "Name:\tmarionette\nState:\tS (sleeping)\nCapInh:\t0000000000000000\n\
CapPrm:\t00000000a80425fb\n";

#[test]
fn inspect__capability_names_in_bit_order() {
    let status = format!("{STATUS_HEAD}CapEff:\t0000000000000023\nCapBnd:\t00000000a80425fb\n");
    assert_eq!(
        inspect::capability_names(&status),
        vec!["cap_chown", "cap_dac_override", "cap_kill"]
    );
}

#[test]
fn inspect__capability_names_reads_cap_eff_not_cap_prm() {
    let status = format!("{STATUS_HEAD}CapEff:\t0000000000000000\n");
    assert!(inspect::capability_names(&status).is_empty());
}

#[test]
fn inspect__capability_names_docker_default_set() {
    let status = format!("{STATUS_HEAD}CapEff:\t00000000a80425fb\n");
    assert_eq!(
        inspect::capability_names(&status),
        vec![
            "cap_chown",
            "cap_dac_override",
            "cap_fowner",
            "cap_fsetid",
            "cap_kill",
            "cap_setgid",
            "cap_setuid",
            "cap_setpcap",
            "cap_net_bind_service",
            "cap_net_raw",
            "cap_sys_chroot",
            "cap_mknod",
            "cap_audit_write",
            "cap_setfcap",
        ]
    );
}

#[test]
fn inspect__interface_names_skip_the_two_header_lines() {
    let net_dev = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets
    lo:  123 4 0 0 0 0 0 0  123 4 0 0 0 0 0 0
  eth0: 9876 54 0 0 0 0 0 0 4321 12 0 0 0 0 0 0
wlan0:1 2 0 0 0 0 0 0 3 4 0 0 0 0 0 0
";
    assert_eq!(
        inspect::interface_names(net_dev),
        vec!["lo", "eth0", "wlan0"]
    );
}

const OID: &str = "0123456789abcdef0123456789abcdef01234567";

fn parts(summary: &str) -> (String, String, String) {
    let mut it = summary.splitn(3, ' ');
    let branch = it.next().unwrap_or_default().to_string();
    let head = it.next().unwrap_or_default().to_string();
    let state = it.next().unwrap_or_default().to_string();
    (branch, head, state)
}

fn assert_short_head(head: &str) {
    assert!(
        head.len() >= 7 && head.len() < OID.len() && OID.starts_with(head),
        "head {head:?} is not a short form of {OID}"
    );
}

#[test]
fn inspect__summarize_status_clean() {
    let porcelain = format!("# branch.oid {OID}\n# branch.head main\n");
    let (branch, head, state) = parts(&inspect::summarize_status(&porcelain, false));
    assert_eq!(branch, "main");
    assert_short_head(&head);
    assert_eq!(state, "clean");
}

#[test]
fn inspect__summarize_status_counts_changed_and_untracked_paths() {
    let porcelain = format!(
        "# branch.oid {OID}\n# branch.head main\n# branch.upstream origin/main\n\
# branch.ab +1 -0\n\
1 .M N... 100644 100644 100644 {OID} {OID} src/a.rs\n\
2 R. N... 100644 100644 100644 {OID} {OID} R100 src/new.rs\tsrc/old.rs\n\
? notes.txt\n"
    );
    let (branch, head, state) = parts(&inspect::summarize_status(&porcelain, false));
    assert_eq!(branch, "main");
    assert_short_head(&head);
    assert_eq!(state, "dirty(3)");
}

#[test]
fn inspect__summarize_status_truncated_is_dirty_many() {
    let porcelain = format!("# branch.oid {OID}\n# branch.head main\n? a\n? b\n");
    let (_, _, state) = parts(&inspect::summarize_status(&porcelain, true));
    assert_eq!(state, "dirty(many)");
}

#[test]
fn inspect__summarize_status_detached_head() {
    let porcelain = format!("# branch.oid {OID}\n# branch.head (detached)\n");
    let (branch, head, state) = parts(&inspect::summarize_status(&porcelain, false));
    assert_eq!(branch, "(detached)");
    assert_short_head(&head);
    assert_eq!(state, "clean");
}

#[test]
fn inspect__summarize_status_no_commits() {
    let porcelain = "# branch.oid (initial)\n# branch.head main\n? README.md\n";
    assert_eq!(
        inspect::summarize_status(porcelain, false),
        "main (none) dirty(1)"
    );
}

// ---------------------------------------------------------------------------------------------
// init::parse_stat, is_orphan, relay_vitals
// ---------------------------------------------------------------------------------------------

const STAT_TAIL: &str = "0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0";

#[test]
fn init__parse_stat_reads_comm_state_and_ppid() {
    let stat = format!("77 (sleep) S 1 77 77 {STAT_TAIL}");
    assert_eq!(
        init::parse_stat(&stat),
        Some(init::StatLine {
            comm: "sleep".to_string(),
            state: 'S',
            ppid: 1,
        })
    );
}

#[test]
fn init__parse_stat_comm_with_spaces_and_parens() {
    let stat = format!("78 (a) b (c)) Z 1 78 78 {STAT_TAIL}");
    assert_eq!(
        init::parse_stat(&stat),
        Some(init::StatLine {
            comm: "a) b (c)".to_string(),
            state: 'Z',
            ppid: 1,
        })
    );
}

#[test]
fn init__parse_stat_malformed_is_none() {
    assert_eq!(init::parse_stat("garbage"), None);
    assert_eq!(init::parse_stat("79 (x)"), None);
    assert_eq!(init::parse_stat("79 (x) S notapid"), None);
}

fn stat(state: char, ppid: i32) -> init::StatLine {
    init::StatLine {
        comm: "x".to_string(),
        state,
        ppid,
    }
}

#[test]
fn init__is_orphan_a_live_child_of_pid1_not_started_by_init() {
    assert!(init::is_orphan(500, &stat('S', 1), Some(42)));
    assert!(init::is_orphan(500, &stat('R', 1), None));
}

#[test]
fn init__is_orphan_not_when_parent_is_not_pid1() {
    assert!(!init::is_orphan(500, &stat('S', 2), None));
    assert!(!init::is_orphan(500, &stat('S', 0), None));
}

#[test]
fn init__is_orphan_not_inits_own_child() {
    assert!(!init::is_orphan(42, &stat('S', 1), Some(42)));
}

#[test]
fn init__is_orphan_not_a_zombie() {
    assert!(!init::is_orphan(500, &stat('Z', 1), None));
}

#[test]
fn init__is_orphan_never_pid1() {
    assert!(!init::is_orphan(1, &stat('S', 1), None));
    assert!(!init::is_orphan(1, &stat('S', 0), None));
}

fn vitals_file(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join(vitals::VITALS_FILE)).ok()
}

#[test]
fn init__relay_vitals_publishes_a_window_when_a_later_timestamp_arrives() {
    let dir = Scratch::new("relay-two");
    let input = "\
cpu,host=a usage=1.5 1000000000
mem,host=a used=2i 1000000000
cpu,host=a usage=3.5 2000000000
";
    assert!(init::relay_vitals(input.as_bytes(), dir.path()).is_err());
    assert_eq!(
        vitals_file(dir.path()).as_deref(),
        Some("window_ns=1000000000\ncpu,host=a usage=1.5\nmem,host=a used=2i\n")
    );
}

#[test]
fn init__relay_vitals_does_not_publish_an_incomplete_window() {
    let dir = Scratch::new("relay-one");
    let input = "cpu,host=a usage=1.5 1000000000\nmem,host=a used=2i 1000000000\n";
    assert!(init::relay_vitals(input.as_bytes(), dir.path()).is_err());
    assert_eq!(vitals_file(dir.path()), None);
}

#[test]
fn init__relay_vitals_keeps_the_latest_complete_window() {
    let dir = Scratch::new("relay-three");
    let input = "\
cpu usage=1 1000
cpu usage=2 2000
net rx=5i 2000
cpu usage=3 3000
";
    assert!(init::relay_vitals(input.as_bytes(), dir.path()).is_err());
    assert_eq!(
        vitals_file(dir.path()).as_deref(),
        Some("window_ns=2000\ncpu usage=2\nnet rx=5i\n")
    );
}

#[test]
fn init__relay_vitals_file_parses_as_a_window() {
    let dir = Scratch::new("relay-parse");
    assert!(init::relay_vitals("a v=1 10\nb v=2 10\na v=3 20\n".as_bytes(), dir.path()).is_err());
    let text = vitals_file(dir.path()).unwrap();
    let window = vitals::parse(&text).unwrap();
    assert_eq!(window.window_ns, 10);
    assert_eq!(window.records, vec!["a v=1", "b v=2"]);
}

#[test]
/// Jitter closing its stdout is a failure of the relay, whatever was read before it.
fn init__relay_vitals_returns_err_at_end_of_stream() {
    let dir = Scratch::new("relay-eof");
    assert!(init::relay_vitals("a v=1 10\na v=2 20\n".as_bytes(), dir.path()).is_err());
    assert!(init::relay_vitals("".as_bytes(), dir.path()).is_err());
}

/// A line that is not `<record> <integer timestamp>` stops the relay with an error, and
/// nothing at or after it is published.
#[test]
fn init__relay_vitals_stops_at_a_malformed_line() {
    for bad in ["no-timestamp-here", "cpu usage=2 notanumber", ""] {
        let dir = Scratch::new("relay-bad");
        let input = format!("cpu usage=1 1000\n{bad}\ncpu usage=3 2000\ncpu usage=4 3000\n");
        let result = init::relay_vitals(input.as_bytes(), dir.path());
        assert!(result.is_err(), "{bad:?} was relayed");
        // The window at 1000 never saw a record with a later timestamp, so it never completed.
        assert_eq!(vitals_file(dir.path()), None, "{bad:?}");
    }
}

#[test]
fn init__relay_vitals_keeps_the_window_completed_before_a_malformed_line() {
    let dir = Scratch::new("relay-bad-after");
    let input = "a v=1 10\na v=2 20\ngarbage\na v=3 30\na v=4 40\n";
    assert!(init::relay_vitals(input.as_bytes(), dir.path()).is_err());
    assert_eq!(
        vitals_file(dir.path()).as_deref(),
        Some("window_ns=10\na v=1\n")
    );
}

// ---------------------------------------------------------------------------------------------
// tools::vitals::render, parse
// ---------------------------------------------------------------------------------------------

#[test]
fn vitals__render_is_window_line_then_one_record_per_line() {
    let records = vec![
        "cpu,host=a usage=1.5".to_string(),
        "mem used=2i".to_string(),
    ];
    assert_eq!(
        vitals::render(1_794_853_800_000_000_000, &records),
        "window_ns=1794853800000000000\ncpu,host=a usage=1.5\nmem used=2i\n"
    );
}

#[test]
fn vitals__parse_inverts_render() {
    let records = vec!["cpu usage=1".to_string(), "net rx=5i,tx=6i".to_string()];
    let window = vitals::parse(&vitals::render(42, &records)).unwrap();
    assert_eq!(window.window_ns, 42);
    assert_eq!(window.records, records);
}

#[test]
fn vitals__parse_inverts_render_with_no_records() {
    let window = vitals::parse(&vitals::render(7, &[])).unwrap();
    assert_eq!(window.window_ns, 7);
    assert!(window.records.is_empty());
}

#[test]
fn vitals__parse_refuses_text_without_a_window_line() {
    assert!(vitals::parse("").is_none());
    assert!(vitals::parse("cpu usage=1\n").is_none());
    assert!(vitals::parse("window_ns=soon\ncpu usage=1\n").is_none());
}

// ---------------------------------------------------------------------------------------------
// tools::vitals::parse_record, Record::row, Record::json, Number::short
// ---------------------------------------------------------------------------------------------

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn vitals__parse_record_takes_tags_in_order_and_types_fields() {
    let record = vitals::parse_record("cpu,host=a,core=1 usage=1.5,n=3i").unwrap();
    assert_eq!(
        record,
        Record {
            measurement: "cpu".to_string(),
            tags: pairs(&[("host", "a"), ("core", "1")]),
            fields: vec![
                ("usage".to_string(), Number::Float(1.5)),
                ("n".to_string(), Number::Int(3)),
            ],
        }
    );
}

#[test]
fn vitals__parse_record_without_tags() {
    let record = vitals::parse_record("mem used=2i").unwrap();
    assert_eq!(record.measurement, "mem");
    assert!(record.tags.is_empty());
    assert_eq!(record.fields, vec![("used".to_string(), Number::Int(2))]);
}

#[test]
fn vitals__parse_record_integer_and_float_fields() {
    let record = vitals::parse_record("m a=-7i,b=-0.25,c=10").unwrap();
    assert_eq!(
        record.fields,
        vec![
            ("a".to_string(), Number::Int(-7)),
            ("b".to_string(), Number::Float(-0.25)),
            ("c".to_string(), Number::Float(10.0)),
        ]
    );
}

#[test]
fn vitals__parse_record_refuses_malformed_input() {
    for line in [
        "",
        "cpu",
        "cpu usage",
        "cpu usage=",
        "cpu usage=abc",
        "cpu usage=1.5i",
        ",host=a usage=1",
        "cpu,host usage=1",
        "this is not line protocol",
    ] {
        assert!(vitals::parse_record(line).is_none(), "accepted {line:?}");
    }
}

#[test]
fn vitals__number_short_keeps_integers_exact() {
    assert_eq!(Number::Int(0).short(), "0");
    assert_eq!(Number::Int(-42).short(), "-42");
    assert_eq!(Number::Int(123_456_789_012).short(), "123456789012");
}

#[test]
fn vitals__number_short_rounds_floats_to_four_significant_digits() {
    let cases = [
        (3.17159, "3.172"),
        (-2.61828, "-2.618"),
        (0.0123456, "0.01235"),
        (0.000123456, "0.0001235"),
        (1234.56, "1235"),
        (98.7654, "98.77"),
        (12345.6, "12350"),
    ];
    for (x, want) in cases {
        assert_eq!(Number::Float(x).short(), want, "{x}");
    }
}

#[test]
fn vitals__record_row_fills_columns_dashes_absent_and_appends_extras() {
    let record = vitals::parse_record("m,k=v count=3i,p50=2.125,extra=7i").unwrap();
    assert_eq!(record.row(), "m\tk=v\t3\t-\t-\t2.125\t-\t-\t-\t-\textra=7");
    let record = vitals::parse_record("m value=1i").unwrap();
    assert_eq!(record.row(), "m\t-\t-\t-\t-\t-\t-\t-\t-\t1");
}

#[test]
fn vitals__record_json_has_exact_values() {
    let record = vitals::parse_record("m,k=v count=3i,mean=3.17159").unwrap();
    assert_eq!(
        record.json(),
        json!({"measurement": "m", "tags": {"k": "v"},
               "fields": {"count": 3, "mean": 3.17159}})
    );
}
