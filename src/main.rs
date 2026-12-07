//! The `marionette` binary: pick the subcommand, run it, exit with its code.

// Product code never unwraps: an impossible state is a match that panics with a message.
// The lint lives here, not in Cargo.toml, so it covers this crate and not the tests.
#![deny(clippy::unwrap_used, clippy::expect_used)]

use marionette::{config, health, init, session};

/// Exit code for a bad command line.
const EXIT_USAGE: i32 = 64;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.as_slice() {
        [one] => match one.as_str() {
            "init" => init::main(),
            "mcp" => session::main(),
            "health" => health::main(),
            "version" => {
                println!("marionette {}", config::VERSION);
                0
            }
            _ => usage(),
        },
        _ => usage(),
    };
    std::process::exit(code);
}

fn usage() -> i32 {
    eprintln!("usage: marionette <init|mcp|health|version>");
    EXIT_USAGE
}
