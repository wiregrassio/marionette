//! `inspect`: one call that tells a caller where it is and what this container was granted.
//! Everything reported is read at call time; nothing is remembered.

use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::config::VERSION;
use crate::proc::{self, Spec};
use crate::registry::{Args, Ctx, Fail, Outcome, Reply, Slug, Tool};
use crate::sys;
use crate::tools::run::child_env;

/// The programs `inspect` looks for on `PATH`.
pub const PROBE_PROGRAMS: [&str; 10] = [
    "sh",
    "git",
    "jq",
    "iperf3",
    "ip",
    "ss",
    "ping",
    "curl",
    "tcpdump",
    "journalctl",
];
/// The deadline for the one `git status` call `inspect` makes.
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Output kept from that call; a status longer than this reports `dirty(many)`.
const GIT_KEEP_BYTES: usize = 1_048_576;

/// Linux capability names by bit number.
const CAPABILITIES: [&str; 41] = [
    "cap_chown",
    "cap_dac_override",
    "cap_dac_read_search",
    "cap_fowner",
    "cap_fsetid",
    "cap_kill",
    "cap_setgid",
    "cap_setuid",
    "cap_setpcap",
    "cap_linux_immutable",
    "cap_net_bind_service",
    "cap_net_broadcast",
    "cap_net_admin",
    "cap_net_raw",
    "cap_ipc_lock",
    "cap_ipc_owner",
    "cap_sys_module",
    "cap_sys_rawio",
    "cap_sys_chroot",
    "cap_sys_ptrace",
    "cap_sys_pacct",
    "cap_sys_admin",
    "cap_sys_boot",
    "cap_sys_nice",
    "cap_sys_resource",
    "cap_sys_time",
    "cap_sys_tty_config",
    "cap_mknod",
    "cap_lease",
    "cap_audit_write",
    "cap_audit_control",
    "cap_setfcap",
    "cap_mac_override",
    "cap_mac_admin",
    "cap_syslog",
    "cap_wake_alarm",
    "cap_block_suspend",
    "cap_audit_read",
    "cap_perfmon",
    "cap_bpf",
    "cap_checkpoint_restore",
];

/// The `inspect` tool.
pub fn tool() -> Tool {
    Tool {
        name: "inspect",
        about: "Report the target, its git state, this container's user, privileges, and limits.",
        params: vec![],
        read_only: true,
        cancellable: false,
        handler: inspect,
    }
}

fn inspect(ctx: &Ctx, _args: &Args) -> Outcome {
    let config = &ctx.ready.config;
    let pid1 = ctx.ready.init_pid == 1;
    let (present, missing) = probe_programs(&config.path);
    let status = fs::read_to_string("/proc/self/status")
        .map_err(|e| Fail::new(Slug::IoError, format!("/proc/self/status: {e}")))?;
    let net = fs::read_to_string("/proc/net/dev")
        .map_err(|e| Fail::new(Slug::IoError, format!("/proc/net/dev: {e}")))?;
    Ok(Reply {
        header: vec![
            ("marionette", VERSION.to_string()),
            ("target", ctx.root.display().to_string()),
            ("target_mode", config.target.to_string()),
            ("target_writable", sys::writable(&ctx.root).to_string()),
            ("git", git_line(ctx)),
            ("user", format!("uid={} gid={}", sys::euid(), sys::egid())),
            ("init_pid1", pid1.to_string()),
            ("orphan_sweep", if pid1 { "on" } else { "off" }.to_string()),
            ("capabilities", or_none(capability_names(&status))),
            ("network_interfaces", or_none(interface_names(&net))),
            ("programs", or_none(present)),
            ("programs_missing", or_none(missing)),
            (
                "jitter",
                if config.jitter.is_some() { "on" } else { "off" }.to_string(),
            ),
            ("run_timeout_max_s", config.run_timeout_max_s.to_string()),
            ("output_max_bytes", config.output_max_bytes.to_string()),
        ],
        bodies: vec![],
        structured: None,
    })
}

fn or_none(items: Vec<String>) -> String {
    if items.is_empty() {
        "none".to_string()
    } else {
        items.join(",")
    }
}

/// Names of the effective capabilities in a `/proc/<pid>/status` text, in bit order.
pub fn capability_names(status: &str) -> Vec<String> {
    let bits = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
        .unwrap_or(0);
    (0..64u32)
        .filter(|bit| bits & (1u64 << bit) != 0)
        .map(|bit| match CAPABILITIES.get(bit as usize) {
            Some(name) => (*name).to_string(),
            None => format!("cap_{bit}"),
        })
        .collect()
}

/// Interface names in a `/proc/net/dev` text: the token before `:` on each line after the two
/// header lines.
pub fn interface_names(net_dev: &str) -> Vec<String> {
    net_dev
        .lines()
        .skip(2)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, _)| name.trim().to_string())
        .collect()
}

/// Split the probe list into programs found on `path` and programs not found.
fn probe_programs(path: &str) -> (Vec<String>, Vec<String>) {
    let on_path = |program: &str| {
        path.split(':').filter(|dir| !dir.is_empty()).any(|dir| {
            let p = Path::new(dir).join(program);
            fs::metadata(&p).is_ok_and(|meta| meta.is_file()) && sys::executable(&p)
        })
    };
    let (present, missing): (Vec<&str>, Vec<&str>) =
        PROBE_PROGRAMS.iter().partition(|program| on_path(program));
    let owned = |items: Vec<&str>| items.into_iter().map(str::to_string).collect();
    (owned(present), owned(missing))
}

/// The `git` header value: branch, short head, and clean or dirty; or why there is none.
fn git_line(ctx: &Ctx) -> String {
    let argv: Vec<String> = ["git", "status", "--porcelain=v2", "--branch"]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let env = child_env(&ctx.ready.config, &ctx.run_dir);
    let spec = Spec {
        argv: &argv,
        cwd: &ctx.root,
        env: &env,
        timeout: GIT_TIMEOUT,
        keep_bytes: GIT_KEEP_BYTES,
    };
    match proc::run(&spec, &|_| {}) {
        Err(proc::SpawnError::NotFound(_)) => "unavailable".to_string(),
        Err(proc::SpawnError::Denied(d) | proc::SpawnError::Other(d)) => format!("error({d})"),
        Ok(done) if done.exit_code == Some(0) => {
            summarize_status(&done.stdout.text, done.stdout.truncated)
        }
        Ok(done) if done.stderr.text.contains("not a git repository") => "none".to_string(),
        Ok(done) if done.timed_out => "error(git status timed out)".to_string(),
        Ok(done) => format!(
            "error({})",
            done.stderr.text.lines().next().unwrap_or("git failed")
        ),
    }
}

/// Reduce `git status --porcelain=v2 --branch` output to `<branch> <head> clean|dirty(n)`.
pub fn summarize_status(porcelain: &str, truncated: bool) -> String {
    let mut branch = "(detached)";
    let mut head = "(none)".to_string();
    let mut changed = 0usize;
    for line in porcelain.lines() {
        if let Some(oid) = line.strip_prefix("# branch.oid ") {
            if oid != "(initial)" {
                head = oid.chars().take(7).collect();
            }
        } else if let Some(name) = line.strip_prefix("# branch.head ") {
            branch = name;
        } else if !line.starts_with('#') && !line.is_empty() {
            changed += 1;
        }
    }
    let state = match (changed, truncated) {
        (0, false) => "clean".to_string(),
        (_, true) => "dirty(many)".to_string(),
        (n, false) => format!("dirty({n})"),
    };
    format!("{branch} {head} {state}")
}
