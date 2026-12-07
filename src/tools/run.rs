//! `run`: execute one program in the target, bounded and counted. No shell is implied; the
//! caller passes an argument vector. A non-zero exit is a result; a program that could not
//! start, hit its deadline, or died from a signal is an error that still carries its output.

use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::config::{self, Config, Identity};
use crate::proc::{self, Done, Spec};
use crate::registry::{Args, Ctx, Fail, Kind, Outcome, Param, Reply, Slug, Tool};
use crate::target;
use crate::tools::view::io_fail;

/// The `run` tool. `timeout_max_s` is the validated ceiling, so the schema states it.
pub fn tool(timeout_max_s: u64) -> Tool {
    Tool {
        name: "run",
        about: "Run a program in the target by argument vector, with a deadline. No shell implied.",
        params: vec![
            Param {
                name: "argv",
                kind: Kind::StrList,
                required: true,
                about: "Program and arguments. For a shell pipeline use [\"sh\", \"-c\", \"...\"].",
            },
            Param {
                name: "cwd",
                kind: Kind::Str { non_empty: true },
                required: true,
                about: "Working directory, relative to the target root. Use \".\" for the root.",
            },
            Param {
                name: "timeout_s",
                kind: Kind::Int {
                    min: 1,
                    max: timeout_max_s as i64,
                },
                required: true,
                about: "Deadline in seconds. At the deadline the whole process group is killed.",
            },
        ],
        read_only: false,
        cancellable: true,
        handler: run,
    }
}

/// The exact environment a child gets. Nothing from the container's environment leaks in.
pub fn child_env(config: &Config, run_dir: &Path) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = [
        ("PATH", config.path.as_str()),
        ("LANG", "C.UTF-8"),
        ("TERM", "dumb"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_PAGER", "cat"),
        ("PAGER", "cat"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    env.push((
        "HOME".to_string(),
        config::home_dir(run_dir).to_string_lossy().into_owned(),
    ));
    if let Identity::Person { name, email } = &config.identity {
        for key in ["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME"] {
            env.push((key.to_string(), name.clone()));
        }
        for key in ["GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"] {
            env.push((key.to_string(), email.clone()));
        }
    }
    env
}

fn run(ctx: &Ctx, args: &Args) -> Outcome {
    let argv = args.list("argv");
    let raw_cwd = args.str("cwd");
    let cwd = target::resolve(&ctx.root, raw_cwd)?;
    let meta = fs::metadata(&cwd).map_err(|e| io_fail(&cwd, &e))?;
    if !meta.is_dir() {
        return Err(Fail::new(
            Slug::NotADirectory,
            format!("cwd `{raw_cwd}` is not a directory"),
        ));
    }
    let timeout_s = args.int("timeout_s") as u64;
    let config = &ctx.ready.config;
    let env = child_env(config, &ctx.run_dir);
    let spec = Spec {
        argv: &argv,
        cwd: &cwd,
        env: &env,
        timeout: Duration::from_secs(timeout_s),
        keep_bytes: config.output_max_bytes,
    };
    let result = proc::run(&spec, &|group| match group {
        Some(pgid) => ctx.inflight.set_group(pgid),
        None => ctx.inflight.clear_group(),
    });
    let done = result.map_err(|e| match e {
        proc::SpawnError::NotFound(d) => Fail::new(
            Slug::ProgramNotFound,
            format!("{d}; PATH is {}", config.path),
        ),
        proc::SpawnError::Denied(d) => Fail::new(Slug::PermissionDenied, d),
        proc::SpawnError::Other(d) => Fail::new(Slug::SpawnFailed, d),
    })?;
    let reply = reply(&done);
    if done.timed_out {
        let detail = format!("no exit within {timeout_s} s; the process group was killed");
        return Err(Fail {
            slug: Slug::TimedOut,
            detail,
            partial: Some(reply),
        });
    }
    if let Some(signal) = done.signal {
        let detail = format!("the program died from signal {signal}");
        return Err(Fail {
            slug: Slug::KilledBySignal,
            detail,
            partial: Some(reply),
        });
    }
    Ok(reply)
}

fn reply(done: &Done) -> Reply {
    let or_dash = |n: Option<i32>| n.map_or("-".to_string(), |n| n.to_string());
    Reply {
        header: vec![
            ("exit_code", or_dash(done.exit_code)),
            ("signal", or_dash(done.signal)),
            ("timed_out", done.timed_out.to_string()),
            ("duration_ms", done.duration.as_millis().to_string()),
            ("stdout_bytes", done.stdout.total.to_string()),
            ("stdout_truncated", done.stdout.truncated.to_string()),
            ("stderr_bytes", done.stderr.total.to_string()),
            ("stderr_truncated", done.stderr.truncated.to_string()),
        ],
        bodies: vec![done.stdout.text.clone(), done.stderr.text.clone()],
        structured: None,
    }
}
