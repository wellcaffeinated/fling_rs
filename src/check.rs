//! `fling check`: test a config, or one invocation against it, without running
//! anything or touching a socket.

use std::path::Path;

use crate::config::{self, Config};

/// Exit code when the config itself fails to load (including strict mode).
const EXIT_CONFIG_ERROR: i32 = 2;
/// Exit code when the config loads but the invocation is not permitted.
const EXIT_DENIED: i32 = 1;
const EXIT_OK: i32 = 0;

/// Loads `config_path` exactly as the server does. With no `cmd`, reports
/// whether the config is valid; with one, whether `cmd args…` is permitted and
/// by which rule. Returns the process exit code.
pub fn run(config_path: &Path, cmd: Option<&str>, args: &[String]) -> i32 {
    let config = match config::load(config_path) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("fling: {e}");
            return EXIT_CONFIG_ERROR;
        }
    };

    match cmd {
        None => report_valid(&config, config_path),
        Some(cmd) => report_invocation(&config, cmd, args),
    }
}

fn report_valid(config: &Config, config_path: &Path) -> i32 {
    let strictness = if config.strict { "strict" } else { "not strict" };
    println!(
        "config OK: {} ({} command(s), {strictness})",
        config_path.display(),
        config.commands.len()
    );
    EXIT_OK
}

/// Unlike the server, this prints the detailed denial reason: whoever runs
/// `check` can read the config anyway.
fn report_invocation(config: &Config, cmd: &str, args: &[String]) -> i32 {
    match config.authorize(cmd, args) {
        Ok(authorization) => {
            println!("allowed: {cmd} {args:?} matched {}", authorization.rule);
            EXIT_OK
        }
        Err(reason) => {
            println!("denied: {reason}");
            EXIT_DENIED
        }
    }
}
