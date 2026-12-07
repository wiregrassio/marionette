//! Every `unsafe` block in the crate lives here: one libc call per block, each behind a safe
//! function. Nothing in this module decides policy.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};

/// The effective user id of this process.
pub fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// The effective group id of this process.
pub fn egid() -> u32 {
    // SAFETY: getegid has no preconditions and cannot fail.
    unsafe { libc::getegid() }
}

/// This process's pid.
pub fn pid() -> i32 {
    // SAFETY: getpid has no preconditions and cannot fail.
    unsafe { libc::getpid() }
}

/// Send SIGKILL to every process in the group `pgid`. A group that is already gone is not an
/// error: the goal state (no such processes) holds either way.
pub fn kill_group(pgid: i32) {
    if pgid > 1 {
        // SAFETY: kill with a negative pid signals a process group; no memory is involved.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
}

/// Send `signal` to one process. Returns false when the process does not exist.
pub fn kill_pid(pid: i32, signal: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    // SAFETY: kill on a single positive pid; no memory is involved.
    unsafe { libc::kill(pid, signal) == 0 }
}

/// Open a pidfd for `pid`, which becomes readable when the process exits.
pub fn pidfd_open(pid: i32) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel just returned this descriptor and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// Wait until `fd` is readable or `timeout_ms` passes. True means readable.
pub fn wait_readable(fd: &OwnedFd, timeout_ms: i32) -> io::Result<bool> {
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `pfd` is one valid pollfd that outlives the call.
        let n = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if n >= 0 {
            return Ok(n > 0);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Whether this process may execute the file at `path`, by the kernel's own access check.
pub fn executable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated string for the duration of the call.
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

/// Whether this process may write to `path`, by the kernel's own access check.
pub fn writable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated string for the duration of the call.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// Put the child `cmd` will start into its own session and process group, and have the kernel
/// kill it if this thread dies first.
pub fn isolate(cmd: &mut Command) {
    // SAFETY: pre_exec runs the closure between fork and exec; it calls only
    // async-signal-safe functions that touch no memory of the parent.
    unsafe {
        cmd.pre_exec(|| {
            create_session()?;
            parent_death_signal()?;
            Ok(())
        });
    }
}

fn create_session() -> io::Result<()> {
    // SAFETY: setsid creates a new session; no memory is involved.
    if unsafe { libc::setsid() } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn parent_death_signal() -> io::Result<()> {
    // SAFETY: prctl with PR_SET_PDEATHSIG sets the parent-death signal; no memory is involved.
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// One exited child: its pid and raw wait status.
pub struct Reaped {
    /// The pid that exited.
    pub pid: i32,
    /// The raw status from waitpid.
    pub status: i32,
}

impl Reaped {
    /// A short human description: `exit 3` or `signal 9`.
    pub fn describe(&self) -> String {
        if libc::WIFEXITED(self.status) {
            format!("exit {}", libc::WEXITSTATUS(self.status))
        } else if libc::WIFSIGNALED(self.status) {
            format!("signal {}", libc::WTERMSIG(self.status))
        } else {
            format!("status {}", self.status)
        }
    }
}

/// Reap one exited child of this process without blocking. None when there is nothing to reap.
pub fn reap_one() -> Option<Reaped> {
    let mut status: i32 = 0;
    // SAFETY: `status` is a valid out pointer; WNOHANG makes the call non-blocking.
    let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
    (pid > 0).then_some(Reaped { pid, status })
}

/// The signal number that asked init to stop, or 0. Written only by `on_stop_signal`.
static STOP_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_stop_signal(signal: libc::c_int) {
    STOP_SIGNAL.store(signal, Ordering::SeqCst);
}

/// Route SIGTERM and SIGINT to a flag that `stop_signal` reads. PID 1 gets no default signal
/// actions from the kernel, so without this a container stop would wait for the kill timeout.
pub fn install_stop_handlers() -> io::Result<()> {
    for signal in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: `on_stop_signal` is async-signal-safe (one atomic store) and has the
        // signature signal() expects.
        let previous =
            unsafe { libc::signal(signal, on_stop_signal as *const () as libc::sighandler_t) };
        if previous == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The stop signal received so far, if any.
pub fn stop_signal() -> Option<i32> {
    match STOP_SIGNAL.load(Ordering::SeqCst) {
        0 => None,
        n => Some(n),
    }
}
