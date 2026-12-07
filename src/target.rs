//! The target: the facts init requires before it serves (`/target` is a mount, an attached
//! target belongs to this user, a clone is complete or absent) and the one path resolver every
//! file tool goes through.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::config::{Config, TargetMode};
use crate::proc::{self, Spec};
use crate::registry::{Fail, Slug};
use crate::sys;

/// Where the target always is.
pub const ROOT: &str = "/target";
/// The git config key that marks a clone complete and records what it is a clone of.
const CLONE_KEY: &str = "marionette.cloneSource";
/// Output kept from git when acquisition fails, for the error event.
const GIT_KEEP_BYTES: usize = 4_096;

/// Why the target could not be acquired: the event slug and its detail.
#[derive(Debug)]
pub struct AcquireError {
    /// The event name, from the closed list in INTERFACE.md.
    pub slug: &'static str,
    /// What happened.
    pub detail: String,
}

impl AcquireError {
    fn new(slug: &'static str, detail: impl Into<String>) -> Self {
        AcquireError {
            slug,
            detail: detail.into(),
        }
    }
}

/// Whether `path` is a mount point according to the text of `/proc/self/mountinfo`. The
/// mount point is the fifth field of each line.
pub fn is_mount_point(mountinfo: &str, path: &str) -> bool {
    mountinfo
        .lines()
        .any(|line| line.split(' ').nth(4) == Some(path))
}

/// Whether the target root is a mount point right now.
pub fn mounted(root: &Path) -> io::Result<bool> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")?;
    Ok(is_mount_point(&mountinfo, &root.to_string_lossy()))
}

/// Establish the target per the config, or say why not. Never deletes anything.
pub fn acquire(config: &Config, root: &Path) -> Result<(), AcquireError> {
    match mounted(root) {
        Ok(true) => {}
        Ok(false) => {
            return Err(AcquireError::new(
                "target_not_mounted",
                format!(
                    "{} is not a mount point; mount a volume or directory there",
                    root.display()
                ),
            ));
        }
        Err(e) => {
            return Err(AcquireError::new(
                "target_not_mounted",
                format!("mountinfo: {e}"),
            ));
        }
    }
    match &config.target {
        TargetMode::Attach => check_owner(root),
        TargetMode::Clone(source) => clone(config, root, source),
    }
}

/// An attached target must belong to the user this container runs as: a mismatch is what makes
/// git refuse the repository and what leaves foreign-owned files in a host tree.
fn check_owner(root: &Path) -> Result<(), AcquireError> {
    let owner = fs::metadata(root)
        .map_err(|e| AcquireError::new("target_owner_mismatch", format!("stat: {e}")))?
        .uid();
    let me = sys::euid();
    if owner != me {
        return Err(AcquireError::new(
            "target_owner_mismatch",
            format!(
                "{} is owned by uid {owner} but this container runs as uid {me}; \
                 launch it with --user {owner}",
                root.display()
            ),
        ));
    }
    Ok(())
}

fn clone(config: &Config, root: &Path, source: &str) -> Result<(), AcquireError> {
    let empty = fs::read_dir(root)
        .map_err(|e| AcquireError::new("clone_failed", format!("read {}: {e}", root.display())))?
        .filter_map(Result::ok)
        .next()
        .is_none();
    let root_str = root.to_string_lossy().into_owned();
    if !empty {
        let recorded = git(config, &["-C", &root_str, "config", "--get", CLONE_KEY])?;
        if recorded.exit_code == Some(0) && recorded.stdout.text.trim_end_matches('\n') == source {
            return Ok(());
        }
        return Err(AcquireError::new(
            "target_not_empty",
            format!(
                "{root_str} is not empty and is not a completed clone of `{source}`; \
                 remove the volume or change MARIONETTE_TARGET"
            ),
        ));
    }
    crate::log::event(
        crate::log::Level::Info,
        "clone_started",
        &[("source", source)],
    );
    let done = git(config, &["clone", "--", source, &root_str])?;
    if done.timed_out {
        return Err(AcquireError::new(
            "clone_timeout",
            format!("git clone exceeded {} s", config.clone_timeout_s),
        ));
    }
    if done.exit_code != Some(0) {
        return Err(AcquireError::new(
            "clone_failed",
            done.stderr.text.trim().to_string(),
        ));
    }
    let marked = git(config, &["-C", &root_str, "config", CLONE_KEY, source])?;
    if marked.exit_code != Some(0) {
        return Err(AcquireError::new(
            "clone_failed",
            marked.stderr.text.trim().to_string(),
        ));
    }
    let ms = done.duration.as_millis().to_string();
    crate::log::event(
        crate::log::Level::Info,
        "clone_done",
        &[("source", source), ("duration_ms", &ms)],
    );
    Ok(())
}

/// Run git for acquisition, under the clone deadline, never prompting.
fn git(config: &Config, args: &[&str]) -> Result<proc::Done, AcquireError> {
    let mut argv = vec!["git".to_string()];
    argv.extend(args.iter().map(|a| a.to_string()));
    let env = vec![
        ("PATH".to_string(), config.path.clone()),
        ("HOME".to_string(), "/".to_string()),
        ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
    ];
    let spec = Spec {
        argv: &argv,
        cwd: Path::new("/"),
        env: &env,
        timeout: Duration::from_secs(config.clone_timeout_s),
        keep_bytes: GIT_KEEP_BYTES,
    };
    proc::run(&spec, &|_| {}).map_err(|e| match e {
        proc::SpawnError::NotFound(d) => AcquireError::new(
            "program_not_found",
            format!("{d}; clone mode needs git, which the core image does not ship"),
        ),
        proc::SpawnError::Denied(d) | proc::SpawnError::Other(d) => {
            AcquireError::new("clone_failed", d)
        }
    })
}

/// Resolve a tool's `path` argument to an absolute path that is the root or under it.
/// `root` must already be canonical. Symlinks are resolved through the longest existing
/// prefix, so a link that leaves the target is caught. This guards against mistakes; it is not
/// a security boundary, because `run` is unrestricted.
pub fn resolve(root: &Path, raw: &str) -> Result<PathBuf, Fail> {
    let joined = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        root.join(raw)
    };
    let resolved = canonical_prefix(&joined)?;
    if resolved == root || resolved.starts_with(root) {
        Ok(resolved)
    } else {
        Err(Fail::new(
            Slug::OutsideTarget,
            format!(
                "`{raw}` resolves to {}, outside {}",
                resolved.display(),
                root.display()
            ),
        ))
    }
}

/// Canonicalize the longest prefix of `path` that exists and append the rest unchanged.
/// A `..` in the non-existing remainder is `Slug::NotFound`. A prefix that ends at a
/// dangling symbolic link is `Slug::IoError`.
fn canonical_prefix(path: &Path) -> Result<PathBuf, Fail> {
    let parts: Vec<_> = path.components().collect();
    for n in (1..=parts.len()).rev() {
        let prefix: PathBuf = parts[..n].iter().collect();
        match fs::canonicalize(&prefix) {
            Ok(real) => {
                let remainder = &parts[n..];
                if let Some(Component::Normal(name)) = remainder.first() {
                    let check = real.join(name);
                    if let Ok(meta) = fs::symlink_metadata(&check)
                        && meta.is_symlink()
                    {
                        return Err(Fail::new(
                            Slug::IoError,
                            format!("{}: dangling symbolic link", path.display()),
                        ));
                    }
                }
                let mut result = real;
                for c in remainder {
                    match c {
                        Component::ParentDir => {
                            return Err(Fail::new(
                                Slug::NotFound,
                                format!(
                                    "{}: `..` beyond a name that does not exist",
                                    path.display()
                                ),
                            ));
                        }
                        Component::CurDir => {}
                        _ => result.push(c),
                    }
                }
                return Ok(result);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(Fail::new(
                    Slug::IoError,
                    format!("{}: {e}", prefix.display()),
                ));
            }
        }
    }
    Ok(path.to_path_buf())
}

/// A path as results show it: relative to the root, `.` for the root itself. Each component
/// is escaped so one entry is always one line and distinct names stay distinct.
pub fn display(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_string(),
        Ok(rel) => escape(rel.as_os_str()),
        Err(_) => escape(path.as_os_str()),
    }
}

/// Escape a name or path per the INTERFACE.md "Names are escaped" rule: `\` becomes `\\`,
/// newline `\n`, carriage return `\r`, tab `\t`, any other control character `\xNN`, and
/// each byte that is not valid UTF-8 `\xNN`.
pub fn escape(name: &OsStr) -> String {
    use std::fmt::Write;
    let bytes = name.as_bytes();
    let mut out = String::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let b = bytes[pos];
        match b {
            b'\\' => {
                out.push_str("\\\\");
                pos += 1;
            }
            b'\n' => {
                out.push_str("\\n");
                pos += 1;
            }
            b'\r' => {
                out.push_str("\\r");
                pos += 1;
            }
            b'\t' => {
                out.push_str("\\t");
                pos += 1;
            }
            0x00..=0x1f | 0x7f => {
                let _ = write!(out, "\\x{b:02x}");
                pos += 1;
            }
            0x20..=0x7e => {
                out.push(b as char);
                pos += 1;
            }
            _ => {
                let len = utf8_char_width(b);
                if len > 1
                    && pos + len <= bytes.len()
                    && let Ok(s) = std::str::from_utf8(&bytes[pos..pos + len])
                {
                    let control = b == 0xC2 && bytes.get(pos + 1).is_some_and(|&b2| b2 <= 0x9F);
                    if !control {
                        out.push_str(s);
                        pos += len;
                        continue;
                    }
                }
                let _ = write!(out, "\\x{b:02x}");
                pos += 1;
            }
        }
    }
    out
}

fn utf8_char_width(leading: u8) -> usize {
    if leading < 0x80 {
        1
    } else if leading < 0xc0 {
        0
    } else if leading < 0xe0 {
        2
    } else if leading < 0xf0 {
        3
    } else {
        4
    }
}
