//! Marionette: an MCP server in a container for working on a target from inside it.
//!
//! One static binary, four subcommands. `init` is the container's PID 1: it validates the
//! configuration, acquires the target at `/target`, supervises Jitter, and publishes a ready
//! file. `mcp` serves one MCP session over stdio. `health` answers whether the container can
//! serve right now. The contract is `docs/INTERFACE.md`; the reasoning is `docs/DESIGN.md`.

// Product code never unwraps: an impossible state is a match that panics with a message.
// The lint lives here, not in Cargo.toml, so it covers this crate and not the tests.
#![deny(clippy::unwrap_used, clippy::expect_used)]

#[cfg(not(target_os = "linux"))]
compile_error!("marionette runs only on Linux: it depends on /proc, pidfd, and process groups");

pub mod config;
pub mod glob;
pub mod health;
pub mod init;
pub mod log;
pub mod proc;
pub mod registry;
pub mod session;
pub mod sys;
pub mod target;
pub mod tools;
