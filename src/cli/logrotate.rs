use clap::Subcommand;

use crate::client;
use crate::ecosystem::parse_memory_limit;
use crate::ipc::{LogRotateConfig, Request, RotateInterval};
use crate::logs;
use crate::store::{self, RpmPaths};
use crate::ui;

use super::render_response;

#[derive(Subcommand)]
pub enum LogrotateAction {
    /// Show current logrotate configuration and disk usage
    Status,

    /// Update logrotate settings (persisted in ~/.rpm/logrotate.json)
    Set {
        /// Enable or disable automatic log rotation
        #[arg(long)]
        enable: Option<bool>,

        /// Maximum log file size before rotation (e.g. 10M, 50M, 1G)
        #[arg(long)]
        max_size: Option<String>,

        /// Number of rotated backup files to keep per stream
        #[arg(long)]
        retain: Option<usize>,

        /// Time-based rotation schedule: daily, hourly, or size-only
        #[arg(long, value_parser = parse_rotate_interval)]
        interval: Option<RotateInterval>,

        /// Compress rotated backups with gzip
        #[arg(long)]
        compress: Option<bool>,
    },

    /// Immediately rotate non-empty logs for one or all processes
    Run {
        #[arg(default_value = "all")]
        target: String,
    },
}

pub(super) async fn handle(
    paths: &RpmPaths,
    action: Option<LogrotateAction>,
) -> Result<(), String> {
    match action.unwrap_or(LogrotateAction::Status) {
        LogrotateAction::Status => {
            if client::is_daemon_running(paths).await {
                let resp = client::send_request_no_spawn(paths, &Request::GetLogRotate)
                    .await
                    .map_err(|e| e.to_string())?;
                return render_response(resp);
            }
            let config: LogRotateConfig =
                store::load_json_or_default(&paths.logrotate_path()).map_err(|e| e.to_string())?;
            let (total_bytes, file_count) =
                logs::logs_disk_usage(&paths.logs_dir()).unwrap_or((0, 0));
            ui::print_logrotate_status(&config, total_bytes, file_count);
            Ok(())
        }
        LogrotateAction::Set {
            enable,
            max_size,
            retain,
            interval,
            compress,
        } => {
            let mut config: LogRotateConfig =
                store::load_json_or_default(&paths.logrotate_path()).map_err(|e| e.to_string())?;
            if let Some(v) = enable {
                config.enabled = v;
            }
            if let Some(ref size_str) = max_size {
                config.max_size_bytes = parse_memory_limit(size_str)?;
            }
            if let Some(r) = retain {
                config.retain = r;
            }
            if let Some(iv) = interval {
                config.interval = iv;
            }
            if let Some(c) = compress {
                config.compress = c;
            }

            if client::is_daemon_running(paths).await {
                let resp = client::send_request_no_spawn(paths, &Request::SetLogRotate { config })
                    .await
                    .map_err(|e| e.to_string())?;
                return render_response(resp);
            }

            store::save_json_atomic(&paths.logrotate_path(), &config).map_err(|e| e.to_string())?;
            let (total_bytes, file_count) =
                logs::logs_disk_usage(&paths.logs_dir()).unwrap_or((0, 0));
            ui::print_logrotate_status(&config, total_bytes, file_count);
            Ok(())
        }
        LogrotateAction::Run { target } => {
            let resp = client::send_request(paths, &Request::RotateLogs { target })
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
    }
}

fn parse_rotate_interval(raw: &str) -> Result<RotateInterval, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "daily" => Ok(RotateInterval::Daily),
        "hourly" => Ok(RotateInterval::Hourly),
        "size-only" | "size_only" | "size" => Ok(RotateInterval::SizeOnly),
        other => Err(format!(
            "invalid interval '{}' (expected daily, hourly, or size-only)",
            other
        )),
    }
}
