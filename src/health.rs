//! The health check. Healthy means "can serve a session right now", computed from facts: a
//! live init, a mounted target, and fresh vitals when Jitter is on.

use std::path::Path;

use crate::config::{RUN_DIR, Ready};
use crate::target;
use crate::tools::vitals;

/// The `health` subcommand: print `ok` and return 0, or print the reason and return 1.
pub fn main() -> i32 {
    match check(Path::new(RUN_DIR), Path::new(target::ROOT)) {
        Ok(()) => {
            println!("ok");
            0
        }
        Err(reason) => {
            println!("unhealthy: {reason}");
            1
        }
    }
}

/// Run every check in contract order. The error is `<slug>: <detail>`.
pub fn check(run_dir: &Path, root: &Path) -> Result<(), String> {
    let ready = Ready::load_live(run_dir).map_err(|e| format!("not_ready: {}", e.0))?;
    match target::mounted(root) {
        Ok(true) => {}
        Ok(false) => {
            return Err(format!(
                "target_not_mounted: {} is not a mount point",
                root.display()
            ));
        }
        Err(e) => return Err(format!("target_not_mounted: mountinfo: {e}")),
    }
    if ready.config.jitter.is_some() {
        vitals::load_fresh(run_dir).map_err(|fail| format!("{}: {}", fail.slug, fail.detail))?;
    }
    Ok(())
}
