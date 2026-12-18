mod commands;
mod env;
mod logrotate;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::ipc::Response;
use crate::store::RpmPaths;
use crate::ui;

pub use env::EnvAction;
pub use logrotate::LogrotateAction;

#[derive(Parser)]
#[command(name = "rpm", version, about = "PM2-compatible Rust Process Manager")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum Commands {
    /// Start and supervise a process, ecosystem file, or existing stopped app
    Start {
        /// Executable, ecosystem.config.{json,js}, or existing app name/id
        target: String,

        /// Unique application name (defaults to command basename)
        #[arg(short, long)]
        name: Option<String>,

        /// Namespace label (default: "default")
        #[arg(long)]
        namespace: Option<String>,

        /// Working directory for the process
        #[arg(long)]
        cwd: Option<PathBuf>,

        /// Interpreter to execute script (e.g. node, python3, bash, or "none")
        #[arg(long)]
        interpreter: Option<String>,

        /// Environment variable in KEY=VALUE format (repeatable)
        #[arg(short = 'e', long = "env-var", value_name = "KEY=VALUE", value_parser = parse_env_var)]
        env_vars: Vec<(String, String)>,

        /// Ecosystem environment profile name (e.g., production)
        #[arg(long = "env")]
        env_profile: Option<String>,

        /// Only start this app from an ecosystem config
        #[arg(long)]
        only: Option<String>,

        /// Number of instances (number or "max")
        #[arg(short, long)]
        instances: Option<String>,

        /// Watch cwd (or --watch paths) for file changes and restart
        #[arg(short, long)]
        watch: bool,

        /// Restart automatically when RSS memory exceeds limit (e.g. 256M, 1G)
        #[arg(long)]
        max_memory_restart: Option<String>,

        /// Disable automatic restart on exit
        #[arg(long)]
        no_autorestart: bool,

        /// Maximum consecutive unstable crashes before marking errored
        #[arg(long)]
        max_restarts: Option<u32>,

        /// Minimum uptime (ms) to consider a start healthy
        #[arg(long)]
        min_uptime: Option<u64>,

        /// Fixed delay (ms) before restarting after crash
        #[arg(long)]
        restart_delay: Option<u64>,

        /// Prefix log lines with UTC timestamps
        #[arg(long)]
        time: bool,

        /// Arguments passed to the command
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Stop one or all managed processes (id, name, ecosystem file, or "all")
    Stop {
        target: String,
        #[arg(long = "env")]
        env_profile: Option<String>,
        #[arg(long)]
        only: Option<String>,
    },

    /// Restart one or all managed processes (id, name, ecosystem file, or "all")
    Restart {
        target: String,
        #[arg(long = "env")]
        env_profile: Option<String>,
        #[arg(long)]
        only: Option<String>,
    },

    /// Zero-downtime rolling restart across instances (id, name, ecosystem file, or "all")
    Reload {
        target: String,
        #[arg(long = "env")]
        env_profile: Option<String>,
        #[arg(long)]
        only: Option<String>,
    },

    /// Scale an application up or down to N instances
    Scale { name: String, instances: u32 },

    /// Stop and remove processes from state (id, name, ecosystem file, or "all")
    #[command(visible_aliases = ["del", "rm"])]
    Delete {
        target: String,
        #[arg(long = "env")]
        env_profile: Option<String>,
        #[arg(long)]
        only: Option<String>,
    },

    /// Display PM2-style process status table with LogRotate summary
    #[command(visible_aliases = ["ls", "ps", "status"])]
    List,

    /// Display detailed metadata for a process (id or name)
    #[command(visible_alias = "show")]
    Describe { target: String },

    /// Stream or print stdout/stderr logs
    Logs {
        /// Process id, name, or "all"
        #[arg(default_value = "all")]
        target: String,

        /// Number of trailing lines to show per stream
        #[arg(short = 'n', long, default_value_t = 15)]
        lines: usize,

        /// Print historical lines and exit without following live logs
        #[arg(long)]
        nostream: bool,

        /// Only show stdout
        #[arg(long)]
        out: bool,

        /// Only show stderr
        #[arg(long)]
        err: bool,

        /// Print raw log lines without id|name prefix
        #[arg(long)]
        raw: bool,
    },

    /// Truncate active logs and remove rotated backups
    Flush {
        #[arg(default_value = "all")]
        target: String,
    },

    /// Inspect, configure, or trigger automatic log rotation (enabled by default)
    #[command(visible_alias = "log-rotate")]
    Logrotate {
        #[command(subcommand)]
        action: Option<LogrotateAction>,
    },

    /// Manage per-instance environment variables in SQLite (~/.rpm/rpm.db)
    Env {
        #[command(subcommand)]
        action: EnvAction,
    },

    /// Launch interactive PM2-style terminal monitor TUI
    Monit,

    /// Save current process list to ~/.rpm/dump.json
    Save,

    /// Restore processes from ~/.rpm/dump.json
    Resurrect,

    /// Print systemd service setup for current user and binary
    Startup,

    /// Generate a starter ecosystem.config.json in the current directory
    Init,

    /// Gracefully stop all managed processes and terminate the daemon
    Kill,

    /// Internal background daemon entrypoint
    #[command(name = "__daemon", hide = true)]
    Daemon,
}

pub async fn run(command: Commands, paths: &RpmPaths) -> Result<(), String> {
    commands::dispatch(command, paths).await
}

pub(crate) fn render_response(resp: Response) -> Result<(), String> {
    match resp {
        Response::Pong => {
            println!("pong");
            Ok(())
        }
        Response::Ok { message } => {
            println!("{}", message);
            Ok(())
        }
        Response::Apps { apps, logrotate } => {
            ui::print_pm2_table(&apps, logrotate.as_ref());
            Ok(())
        }
        Response::LogRotate {
            config,
            total_bytes,
            file_count,
        } => {
            ui::print_logrotate_status(&config, total_bytes, file_count);
            Ok(())
        }
        Response::Error { message } => Err(message),
        Response::LogChunk { .. } | Response::LogEnd => Ok(()),
    }
}

pub(crate) fn parse_env_var(raw: &str) -> Result<(String, String), String> {
    let Some((key, val)) = raw.split_once('=') else {
        return Err("expected KEY=VALUE format".to_string());
    };
    if key.is_empty() {
        return Err("environment variable name cannot be empty".to_string());
    }
    Ok((key.to_string(), val.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_env_var_validates_format() {
        assert_eq!(
            parse_env_var("PORT=3000").expect("valid env"),
            ("PORT".to_string(), "3000".to_string())
        );
        assert_eq!(
            parse_env_var("TOKEN=a=b=c").expect("env with equals in value"),
            ("TOKEN".to_string(), "a=b=c".to_string())
        );
        assert!(parse_env_var("NO_EQUALS").is_err());
        assert!(parse_env_var("=value").is_err());
    }
}
