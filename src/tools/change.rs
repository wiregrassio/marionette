//! The instruments that cut: `write` replaces a file, `edit` replaces a string. Both commit
//! through `replace_file`, so a kill or a full disk leaves the old file or the new one, never
//! a partial.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::registry::{self, Args, Ctx, Fail, Kind, Outcome, Param, Reply, Slug, Tool};
use crate::sys;
use crate::target;
use crate::tools::view::{io_fail, load_text};

/// Permission bits for a file `write` creates.
const NEW_FILE_MODE: u32 = 0o644;

/// The `write` tool.
pub fn write_tool() -> Tool {
    Tool {
        name: "write",
        about: "Create or atomically replace a whole file in the target with the given content.",
        params: vec![
            registry::PATH_PARAM,
            Param {
                name: "content",
                kind: Kind::Str { non_empty: false },
                required: true,
                about: "The complete new content of the file, UTF-8.",
            },
        ],
        read_only: false,
        cancellable: false,
        handler: write,
    }
}

/// The `edit` tool.
pub fn edit_tool() -> Tool {
    Tool {
        name: "edit",
        about: "Replace an exact string in a target file; it must occur once unless replace_all.",
        params: vec![
            registry::PATH_PARAM,
            Param {
                name: "old",
                kind: Kind::Str { non_empty: true },
                required: true,
                about: "The exact text to find, whitespace included.",
            },
            Param {
                name: "new",
                kind: Kind::Str { non_empty: false },
                required: true,
                about: "The text to put in its place.",
            },
            Param {
                name: "replace_all",
                kind: Kind::Bool,
                required: true,
                about: "false: `old` must occur exactly once. true: replace every occurrence.",
            },
        ],
        read_only: false,
        cancellable: false,
        handler: edit,
    }
}

/// Replace `path` with `content` atomically: temporary file in the same directory, fsync,
/// rename, fsync of the directory. Returns whether the file is new. An existing file keeps its
/// permission bits.
pub fn replace_file(path: &Path, content: &[u8]) -> io::Result<bool> {
    let (mode, created) = match fs::metadata(path) {
        Ok(meta) => (meta.permissions().mode() & 0o7777, false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (NEW_FILE_MODE, true),
        Err(e) => return Err(e),
    };
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path has no file name",
        ));
    };
    create_parents_durable(parent)?;
    let tmp = parent.join(format!(
        ".{}.marionette-{}.tmp",
        name.to_string_lossy(),
        sys::pid()
    ));
    // Exclusive creation: if a file of this name already exists it is someone else's, and the
    // error returns before anything of theirs is touched. Only a file this call created is
    // ever removed.
    let file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let staged = stage(file, content, mode).and_then(|()| fs::rename(&tmp, path));
    if let Err(e) = staged {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = File::open(parent).and_then(|f| f.sync_all()) {
        return Err(io::Error::new(
            e.kind(),
            format!(
                "{}: new content is in place but its durability is unknown: {e}",
                parent.display()
            ),
        ));
    }
    Ok(created)
}

/// Create missing parent directories and fsync each new one into its parent, outermost first.
fn create_parents_durable(parent: &Path) -> io::Result<()> {
    let mut to_sync = Vec::new();
    let mut check = parent;
    while !check.is_dir() {
        to_sync.push(check.to_path_buf());
        match check.parent() {
            Some(p) => check = p,
            None => break,
        }
    }
    if to_sync.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(parent)?;
    to_sync.reverse();
    for dir in &to_sync {
        if let Some(p) = dir.parent() {
            File::open(p)?.sync_all()?;
        }
    }
    Ok(())
}

/// Fill the temporary file, give it its final permission bits, and flush it to disk.
fn stage(mut file: File, content: &[u8], mode: u32) -> io::Result<()> {
    file.write_all(content)?;
    file.set_permissions(Permissions::from_mode(mode))?;
    file.sync_all()
}

fn write(ctx: &Ctx, args: &Args) -> Outcome {
    let path = target::resolve(&ctx.root, args.str("path"))?;
    if path == ctx.root || path.is_dir() {
        return Err(Fail::new(
            Slug::IsADirectory,
            format!("`{}` is a directory", target::display(&ctx.root, &path)),
        ));
    }
    let content = args.str("content");
    let created = replace_file(&path, content.as_bytes())
        .map_err(|e| Fail::new(Slug::IoError, format!("{}: {e}", path.display())))?;
    Ok(Reply {
        header: vec![
            ("path", target::display(&ctx.root, &path)),
            ("bytes", content.len().to_string()),
            ("created", created.to_string()),
        ],
        bodies: vec![],
        structured: None,
    })
}

/// Count overlapping occurrences: advance by one character after each match.
fn count_overlapping(text: &str, needle: &str) -> usize {
    let mut count = 0;
    let mut start = 0;
    while let Some(pos) = text[start..].find(needle) {
        count += 1;
        let abs = start + pos;
        start = abs + text[abs..].chars().next().map_or(1, char::len_utf8);
    }
    count
}

/// Replace left-to-right without overlap and return (new text, count).
fn replace_nonoverlap(text: &str, old: &str, new: &str) -> (String, usize) {
    let mut result = String::with_capacity(text.len());
    let mut count = 0;
    let mut start = 0;
    while let Some(pos) = text[start..].find(old) {
        result.push_str(&text[start..start + pos]);
        result.push_str(new);
        count += 1;
        start += pos + old.len();
    }
    result.push_str(&text[start..]);
    (result, count)
}

fn edit(ctx: &Ctx, args: &Args) -> Outcome {
    let path = target::resolve(&ctx.root, args.str("path"))?;
    let (old, new) = (args.str("old"), args.str("new"));
    if old == new {
        return Err(Fail::new(Slug::NoChange, "`old` and `new` are identical"));
    }
    let text = load_text(&path)?;
    let count = count_overlapping(&text, old);
    let replace_all = args.bool("replace_all");
    if count == 0 {
        return Err(Fail::new(Slug::NoMatch, "`old` does not occur in the file"));
    }
    if count > 1 && !replace_all {
        return Err(Fail::new(
            Slug::AmbiguousMatch,
            format!("`old` occurs {count} times; add context or set replace_all"),
        ));
    }
    let (updated, replacements) = replace_nonoverlap(&text, old, new);
    replace_file(&path, updated.as_bytes()).map_err(|e| io_fail(&path, &e))?;
    Ok(Reply {
        header: vec![
            ("path", target::display(&ctx.root, &path)),
            ("replacements", replacements.to_string()),
            ("bytes", updated.len().to_string()),
        ],
        bodies: vec![],
        structured: None,
    })
}
