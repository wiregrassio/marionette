//! The camera: `list`, `read`, `find`, `search`. Each returns a bounded view and states its
//! own truncation. Nothing here writes.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use regex_lite::Regex;

use crate::glob;
use crate::proc::prefix;
use crate::registry::{self, Args, Ctx, Fail, Kind, Outcome, Param, Reply, Slug, Tool};
use crate::target;

/// The largest file `read`, `search`, and `edit` will load.
pub const MAX_FILE_BYTES: u64 = 67_108_864;
/// The most of one matching line `search` shows.
pub const MAX_MATCH_BYTES: usize = 512;
/// The most directory entries one walk will visit.
pub const MAX_WALK_ENTRIES: usize = 1_000_000;

/// The `list` tool.
pub fn list_tool() -> Tool {
    Tool {
        name: "list",
        about: "List one directory of the target: kind, size, and name of each entry.",
        params: vec![registry::PATH_PARAM],
        read_only: true,
        cancellable: false,
        handler: list,
    }
}

/// The `read` tool.
pub fn read_tool() -> Tool {
    Tool {
        name: "read",
        about: "Read a UTF-8 text file from the target, whole or by line range.",
        params: vec![
            registry::PATH_PARAM,
            Param {
                name: "start_line",
                kind: Kind::Int {
                    min: 1,
                    max: i64::MAX,
                },
                required: false,
                about: "First line to return, counting from 1. Absent means 1.",
            },
            Param {
                name: "max_lines",
                kind: Kind::Int {
                    min: 1,
                    max: i64::MAX,
                },
                required: false,
                about: "Most lines to return. Absent means no line limit.",
            },
        ],
        read_only: true,
        cancellable: false,
        handler: read,
    }
}

/// The `find` tool.
pub fn find_tool() -> Tool {
    Tool {
        name: "find",
        about: "Find regular files under a directory whose relative path matches a glob.",
        params: vec![
            registry::PATH_PARAM,
            Param {
                name: "glob",
                kind: Kind::Str { non_empty: true },
                required: true,
                about: "Glob over the path relative to `path`: ? * ** and **/ are special.",
            },
        ],
        read_only: true,
        cancellable: false,
        handler: find,
    }
}

/// The `search` tool.
pub fn search_tool() -> Tool {
    Tool {
        name: "search",
        about: "Search file contents under a path for lines matching a regular expression.",
        params: vec![
            registry::PATH_PARAM,
            Param {
                name: "pattern",
                kind: Kind::Str { non_empty: true },
                required: true,
                about: "Regular expression, matched against each line.",
            },
            Param {
                name: "glob",
                kind: Kind::Str { non_empty: true },
                required: false,
                about: "Only search files whose path relative to `path` matches this glob.",
            },
        ],
        read_only: true,
        cancellable: false,
        handler: search,
    }
}

/// Turn an OS error on `path` into the matching slug.
pub fn io_fail(path: &Path, e: &io::Error) -> Fail {
    let slug = if e.kind() == io::ErrorKind::NotFound {
        Slug::NotFound
    } else {
        Slug::IoError
    };
    Fail::new(slug, format!("{}: {e}", path.display()))
}

/// Load a regular file as UTF-8 text, or say which contract it broke. Reads through a bound
/// of `MAX_FILE_BYTES + 1` so a file that grows between the stat and the read is caught.
pub fn load_text(path: &Path) -> Result<String, Fail> {
    let meta = fs::metadata(path).map_err(|e| io_fail(path, &e))?;
    if !meta.is_file() {
        return Err(Fail::new(
            Slug::NotAFile,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(Fail::new(
            Slug::TooLarge,
            format!(
                "{} is {} bytes; the limit is {MAX_FILE_BYTES}",
                path.display(),
                meta.len()
            ),
        ));
    }
    let limit = MAX_FILE_BYTES + 1;
    let mut file = fs::File::open(path).map_err(|e| io_fail(path, &e))?;
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_FILE_BYTES) as usize);
    match file.by_ref().take(limit).read_to_end(&mut bytes) {
        Ok(n) if n as u64 > MAX_FILE_BYTES => {
            return Err(Fail::new(
                Slug::TooLarge,
                format!(
                    "{} grew past {MAX_FILE_BYTES} bytes while being read",
                    path.display()
                ),
            ));
        }
        Ok(_) => {}
        Err(e) => return Err(io_fail(path, &e)),
    }
    String::from_utf8(bytes).map_err(|_| {
        Fail::new(
            Slug::NotUtf8,
            format!("{} is not valid UTF-8", path.display()),
        )
    })
}

/// Join whole lines into a body until the next would pass `cap`. Returns the body, how many
/// lines it holds, and whether any were left out.
pub fn fill(lines: &[String], cap: usize) -> (String, usize, bool) {
    let mut body = String::new();
    let mut shown = 0;
    for line in lines {
        if body.len() + line.len() + 1 > cap {
            return (body, shown, true);
        }
        body.push_str(line);
        body.push('\n');
        shown += 1;
    }
    (body, shown, false)
}

fn directory(ctx: &Ctx, raw: &str) -> Result<PathBuf, Fail> {
    let dir = target::resolve(&ctx.root, raw)?;
    let meta = fs::metadata(&dir).map_err(|e| io_fail(&dir, &e))?;
    if !meta.is_dir() {
        return Err(Fail::new(
            Slug::NotADirectory,
            format!("`{raw}` is not a directory"),
        ));
    }
    Ok(dir)
}

fn list(ctx: &Ctx, args: &Args) -> Outcome {
    let dir = directory(ctx, args.str("path"))?;
    let mut lines = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|e| io_fail(&dir, &e))? {
        let entry =
            entry.map_err(|e| Fail::new(Slug::IoError, format!("{}: {e}", dir.display())))?;
        let meta = entry
            .metadata()
            .map_err(|e| Fail::new(Slug::IoError, format!("{}: {e}", entry.path().display())))?;
        let kind = meta.file_type();
        let (letter, size) = if kind.is_dir() {
            ('d', "-".to_string())
        } else if kind.is_file() {
            ('f', meta.len().to_string())
        } else if kind.is_symlink() {
            ('l', "-".to_string())
        } else {
            ('o', "-".to_string())
        };
        lines.push((entry.file_name(), format!("{letter} {size}")));
    }
    lines.sort_by(|a, b| a.0.as_encoded_bytes().cmp(b.0.as_encoded_bytes()));
    let lines: Vec<String> = lines
        .into_iter()
        .map(|(name, info)| format!("{info} {}", target::escape(&name)))
        .collect();
    let (body, shown, truncated) = fill(&lines, ctx.ready.config.output_max_bytes);
    Ok(Reply {
        header: vec![
            ("path", target::display(&ctx.root, &dir)),
            ("entries", lines.len().to_string()),
            ("shown", shown.to_string()),
            ("truncated", truncated.to_string()),
        ],
        bodies: vec![body],
        structured: None,
    })
}

fn read(ctx: &Ctx, args: &Args) -> Outcome {
    let path = target::resolve(&ctx.root, args.str("path"))?;
    let text = load_text(&path)?;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let total = lines.len();
    let start = args.opt_int("start_line").unwrap_or(1) as usize;
    let max_lines = args.opt_int("max_lines").map_or(usize::MAX, |n| n as usize);
    let mut header = vec![
        ("path", target::display(&ctx.root, &path)),
        ("bytes", text.len().to_string()),
    ];
    if total == 0 {
        header.push(("lines", "0-0 of 0".to_string()));
        header.push(("truncated", "false".to_string()));
        return Ok(Reply {
            header,
            bodies: vec![String::new()],
            structured: None,
        });
    }
    if start > total {
        return Err(Fail::new(
            Slug::OutOfRange,
            format!("start_line {start} is past the last line, {total}"),
        ));
    }
    let cap = ctx.ready.config.output_max_bytes;
    let mut body = String::new();
    let mut taken = 0;
    for line in lines.iter().skip(start - 1).take(max_lines) {
        if body.len() + line.len() > cap {
            break;
        }
        body.push_str(line);
        taken += 1;
    }
    if taken == 0 {
        return Err(Fail::new(
            Slug::LineTooLong,
            format!(
                "line {start} is {} bytes; the output cap is {cap}",
                lines[start - 1].len()
            ),
        ));
    }
    let last = start + taken - 1;
    header.push(("lines", format!("{start}-{last} of {total}")));
    header.push(("truncated", (last < total).to_string()));
    if last < total {
        header.push(("next_start_line", (last + 1).to_string()));
    }
    Ok(Reply {
        header,
        bodies: vec![body],
        structured: None,
    })
}

/// The regular files under a directory and how many symlinks were passed over.
struct Walk {
    /// Absolute paths, in bytewise order of their path relative to the walk's base.
    files: Vec<PathBuf>,
    skipped_symlinks: usize,
}

/// Walk `base` without following symlinks or entering `.git`.
fn walk(base: &Path) -> Result<Walk, Fail> {
    let mut files = Vec::new();
    let mut skipped_symlinks = 0;
    let mut seen = 0usize;
    let mut pending = vec![base.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)
            .map_err(|e| Fail::new(Slug::IoError, format!("{}: {e}", dir.display())))?
        {
            let entry =
                entry.map_err(|e| Fail::new(Slug::IoError, format!("{}: {e}", dir.display())))?;
            seen += 1;
            if seen > MAX_WALK_ENTRIES {
                return Err(Fail::new(
                    Slug::TooLarge,
                    format!("more than {MAX_WALK_ENTRIES} entries under the path; narrow it"),
                ));
            }
            let kind = entry.file_type().map_err(|e| {
                Fail::new(Slug::IoError, format!("{}: {e}", entry.path().display()))
            })?;
            if kind.is_symlink() {
                skipped_symlinks += 1;
            } else if kind.is_dir() {
                if entry.file_name() != ".git" {
                    pending.push(entry.path());
                }
            } else if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files.sort_by(|a, b| {
        a.as_os_str()
            .as_encoded_bytes()
            .cmp(b.as_os_str().as_encoded_bytes())
    });
    Ok(Walk {
        files,
        skipped_symlinks,
    })
}

fn relative(base: &Path, file: &Path) -> String {
    file.strip_prefix(base)
        .unwrap_or(file)
        .to_string_lossy()
        .into_owned()
}

fn find(ctx: &Ctx, args: &Args) -> Outcome {
    let dir = directory(ctx, args.str("path"))?;
    let pattern = args.str("glob");
    let walk = walk(&dir)?;
    let hits: Vec<String> = walk
        .files
        .iter()
        .filter(|file| glob::matches(pattern, &relative(&dir, file)))
        .map(|file| target::display(&ctx.root, file))
        .collect();
    let (body, shown, truncated) = fill(&hits, ctx.ready.config.output_max_bytes);
    Ok(Reply {
        header: vec![
            ("matches", hits.len().to_string()),
            ("shown", shown.to_string()),
            ("truncated", truncated.to_string()),
            ("skipped_symlinks", walk.skipped_symlinks.to_string()),
        ],
        bodies: vec![body],
        structured: None,
    })
}

/// Running totals for one `search`.
#[derive(Default)]
struct Tally {
    body: String,
    matches: usize,
    shown: usize,
    truncated: bool,
    files_searched: usize,
    skipped_binary: usize,
    skipped_large: usize,
}

fn search(ctx: &Ctx, args: &Args) -> Outcome {
    let start = target::resolve(&ctx.root, args.str("path"))?;
    let regex = Regex::new(args.str("pattern"))
        .map_err(|e| Fail::new(Slug::InvalidPattern, e.to_string()))?;
    let meta = fs::metadata(&start).map_err(|e| io_fail(&start, &e))?;
    let (files, skipped_symlinks) = if meta.is_dir() {
        let walk = walk(&start)?;
        let filter = args.opt_str("glob");
        let files = walk
            .files
            .into_iter()
            .filter(|f| filter.is_none_or(|g| glob::matches(g, &relative(&start, f))))
            .collect();
        (files, walk.skipped_symlinks)
    } else {
        (vec![start], 0)
    };
    let mut tally = Tally::default();
    let cap = ctx.ready.config.output_max_bytes;
    for file in &files {
        search_file(ctx, file, &regex, cap, &mut tally)?;
    }
    Ok(Reply {
        header: vec![
            ("matches", tally.matches.to_string()),
            ("shown", tally.shown.to_string()),
            ("truncated", tally.truncated.to_string()),
            ("files_searched", tally.files_searched.to_string()),
            ("skipped_binary", tally.skipped_binary.to_string()),
            ("skipped_large", tally.skipped_large.to_string()),
            ("skipped_symlinks", skipped_symlinks.to_string()),
        ],
        bodies: vec![tally.body],
        structured: None,
    })
}

fn search_file(
    ctx: &Ctx,
    file: &Path,
    regex: &Regex,
    cap: usize,
    tally: &mut Tally,
) -> Result<(), Fail> {
    let text = match load_text(file) {
        Ok(text) => text,
        Err(fail) if fail.slug == Slug::NotUtf8 => {
            tally.skipped_binary += 1;
            return Ok(());
        }
        Err(fail) if fail.slug == Slug::TooLarge => {
            tally.skipped_large += 1;
            return Ok(());
        }
        Err(fail) => return Err(fail),
    };
    tally.files_searched += 1;
    let shown_path = target::display(&ctx.root, file);
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if !regex.is_match(line) {
            continue;
        }
        tally.matches += 1;
        if tally.truncated {
            continue;
        }
        let cut = prefix(line, MAX_MATCH_BYTES);
        let mark = if cut.len() < line.len() { " [cut]" } else { "" };
        let row = format!("{shown_path}:{}:{cut}{mark}\n", index + 1);
        if tally.body.len() + row.len() > cap {
            tally.truncated = true;
        } else {
            tally.body.push_str(&row);
            tally.shown += 1;
        }
    }
    Ok(())
}
