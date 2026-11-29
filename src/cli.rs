use std::path::PathBuf;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "fling", version, about = "Unix socket command relay")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Run in server mode, listening on a Unix socket
    Server {
        /// Socket path: unix:/run/fling/fling.sock or /run/fling/fling.sock
        #[arg(long, short, default_value = "unix:/run/fling/fling.sock")]
        socket: String,
        /// Config file listing allowed commands
        #[arg(long, short, default_value = "/etc/fling/config.toml")]
        config: PathBuf,
    },
    /// Check a config, or whether one invocation is allowed, without running anything
    Check {
        /// Config file to check, loaded exactly as the server loads it
        #[arg(long, short, default_value = "/etc/fling/config.toml")]
        config: PathBuf,
        /// Command name and arguments to check, exactly as a client would send
        /// them; omit to only validate the config. Everything after the command
        /// name is an argument, even if it looks like a flag of `check`.
        #[arg(value_name = "CMD [ARGS]", trailing_var_arg = true, allow_hyphen_values = true)]
        invocation: Vec<String>,
    },
    /// Relay a command through a Unix socket (default mode)
    Client {
        /// Socket path: unix:/run/fling/fling.sock or /run/fling/fling.sock
        #[arg(long, short, env = "FLING_SOCKET", default_value = "unix:/run/fling/fling.sock")]
        socket: String,
        /// Command name (must be permitted by the server's access rules)
        cmd: String,
        /// Arguments forwarded verbatim to the command
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}
