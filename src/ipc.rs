use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

fn default_namespace() -> String {
    "default".to_string()
}

fn default_min_uptime_ms() -> u64 {
    1_000
}

/// Validates that an application name is non-empty and safe for log filenames.
pub fn validate_app_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err("app name must be 1..=64 characters".to_string());
    }
    if name.starts_with('.') {
        return Err("app name cannot start with '.'".to_string());
    }
    if name.eq_ignore_ascii_case("all") {
        return Err("app name cannot be reserved word 'all'".to_string());
    }
    if name.chars().all(|c| c.is_ascii_digit()) {
        return Err("app name cannot be purely numeric (reserved for process IDs)".to_string());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(
            "app name may only contain ASCII letters, digits, '-', '_', and '.'".to_string(),
        );
    }
    Ok(())
}

/// Process execution mode displayed in PM2 tables and describe output.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecMode {
    #[default]
    Fork,
    Cluster,
}

impl fmt::Display for ExecMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Fork => "fork",
            Self::Cluster => "cluster",
        };
        f.pad(label)
    }
}

/// Lifecycle state of a supervised process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppStatus {
    Online,
    Stopping,
    Stopped,
    WaitingRestart,
    Errored,
}

impl fmt::Display for AppStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Online => "online",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::WaitingRestart => "restarting",
            Self::Errored => "errored",
        };
        f.pad(label)
    }
}

/// Desired configuration for a single supervised process instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSpec {
    #[serde(default)]
    pub id: u32,
    pub name: String,
    #[serde(default = "default_namespace")]
    pub namespace: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub exec_mode: ExecMode,
    #[serde(default)]
    pub instance_id: u32,
    #[serde(default)]
    pub watch: bool,
    #[serde(default)]
    pub watch_paths: Vec<PathBuf>,
    #[serde(default)]
    pub ignore_watch: Vec<String>,
    #[serde(default)]
    pub max_memory_restart: Option<u64>,
    #[serde(default = "default_true")]
    pub autorestart: bool,
    #[serde(default)]
    pub max_restarts: Option<u32>,
    #[serde(default = "default_min_uptime_ms")]
    pub min_uptime_ms: u64,
    #[serde(default)]
    pub restart_delay_ms: u64,
    #[serde(default)]
    pub out_file: Option<PathBuf>,
    #[serde(default)]
    pub error_file: Option<PathBuf>,
    #[serde(default)]
    pub merge_logs: bool,
    #[serde(default)]
    pub log_timestamps: bool,
    /// Whether the daemon should keep this process running across restarts/resurrection.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl AppSpec {
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Self {
        Self {
            id: 0,
            name: name.into(),
            namespace: default_namespace(),
            command: command.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            exec_mode: ExecMode::Fork,
            instance_id: 0,
            watch: false,
            watch_paths: Vec::new(),
            ignore_watch: Vec::new(),
            max_memory_restart: None,
            autorestart: true,
            max_restarts: None,
            min_uptime_ms: default_min_uptime_ms(),
            restart_delay_ms: 0,
            out_file: None,
            error_file: None,
            merge_logs: false,
            log_timestamps: false,
            enabled: true,
        }
    }
}

/// Live runtime snapshot of a managed process returned by the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppInfo {
    pub id: u32,
    pub name: String,
    pub namespace: String,
    pub mode: ExecMode,
    pub status: AppStatus,
    pub pid: Option<u32>,
    pub restarts: u32,
    pub uptime_secs: Option<u64>,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub user: String,
    pub watching: bool,
    pub exit_code: Option<i32>,
    pub created_at_ms: u64,
    pub out_log_path: PathBuf,
    pub err_log_path: PathBuf,
    #[serde(default)]
    pub log_bytes: u64,
    pub spec: AppSpec,
}

/// Summary of active logrotate policy and log disk usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRotateSummary {
    pub config: LogRotateConfig,
    pub total_bytes: u64,
    pub file_count: usize,
}

/// Identifies which output pipe produced a log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogStream {
    Stdout,
    Stderr,
}

impl fmt::Display for LogStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Stdout => "out",
            Self::Stderr => "err",
        };
        f.pad(label)
    }
}

/// Time-based rotation schedule combined with size-based log rotation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RotateInterval {
    SizeOnly,
    Hourly,
    #[default]
    Daily,
}

impl fmt::Display for RotateInterval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::SizeOnly => "size-only",
            Self::Hourly => "hourly",
            Self::Daily => "daily",
        };
        f.pad(label)
    }
}

/// Global log rotation settings persisted to `~/.rpm/logrotate.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRotateConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_log_bytes")]
    pub max_size_bytes: u64,
    #[serde(default = "default_retain")]
    pub retain: usize,
    #[serde(default)]
    pub interval: RotateInterval,
    #[serde(default)]
    pub compress: bool,
}

fn default_max_log_bytes() -> u64 {
    10 * 1024 * 1024
}

fn default_retain() -> usize {
    3
}

impl Default for LogRotateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_size_bytes: default_max_log_bytes(),
            retain: default_retain(),
            interval: RotateInterval::Daily,
            compress: false,
        }
    }
}

/// Client-to-daemon IPC requests encoded as single-line JSON (NDJSON).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Start {
        specs: Vec<AppSpec>,
    },
    StartExisting {
        target: String,
    },
    Stop {
        target: String,
    },
    Restart {
        target: String,
    },
    Reload {
        target: String,
    },
    ReloadSpecs {
        specs: Vec<AppSpec>,
    },
    Scale {
        name: String,
        instances: u32,
    },
    Delete {
        target: String,
    },
    List,
    Describe {
        target: String,
    },
    Logs {
        target: String,
        lines: usize,
        follow: bool,
        stream_filter: Option<LogStream>,
    },
    Flush {
        target: String,
    },
    SetEnv {
        target: String,
        vars: BTreeMap<String, String>,
        restart: bool,
    },
    UnsetEnv {
        target: String,
        keys: Vec<String>,
        restart: bool,
    },
    ClearEnv {
        target: String,
        restart: bool,
    },
    GetLogRotate,
    SetLogRotate {
        config: LogRotateConfig,
    },
    RotateLogs {
        target: String,
    },
    Save,
    Resurrect,
    KillDaemon,
}

/// Daemon-to-client IPC responses encoded as single-line JSON (NDJSON).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Pong,
    Ok {
        message: String,
    },
    Apps {
        apps: Vec<AppInfo>,
        #[serde(default)]
        logrotate: Option<LogRotateSummary>,
    },
    LogRotate {
        config: LogRotateConfig,
        total_bytes: u64,
        file_count: usize,
    },
    LogChunk {
        app_id: u32,
        app_name: String,
        stream: LogStream,
        line: String,
    },
    LogEnd,
    Error {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip_ndjson() {
        let mut spec = AppSpec::new("api", "node");
        spec.args = vec!["server.js".to_string()];
        spec.cwd = Some(PathBuf::from("/srv/api"));
        spec.env = BTreeMap::from([("PORT".to_string(), "3000".to_string())]);
        spec.max_restarts = Some(5);

        let req = Request::Start { specs: vec![spec] };

        let json = serde_json::to_string(&req).expect("serialize request");
        assert!(!json.contains('\n'), "NDJSON frame must be single-line");

        let decoded: Request = serde_json::from_str(&json).expect("deserialize request");
        assert_eq!(decoded, req);
    }

    #[test]
    fn app_spec_defaults_from_minimal_json() {
        let raw = r#"{"name":"worker","command":"/usr/bin/python3"}"#;
        let spec: AppSpec = serde_json::from_str(raw).expect("deserialize minimal AppSpec");

        assert_eq!(spec.name, "worker");
        assert_eq!(spec.namespace, "default");
        assert_eq!(spec.command, "/usr/bin/python3");
        assert_eq!(spec.exec_mode, ExecMode::Fork);
        assert!(spec.args.is_empty());
        assert!(spec.autorestart);
        assert!(spec.enabled);
    }

    #[test]
    fn validate_app_name_rejects_reserved_and_unsafe() {
        assert!(validate_app_name("api-1").is_ok());
        assert!(validate_app_name("all").is_err());
        assert!(validate_app_name("ALL").is_err());
        assert!(validate_app_name("0").is_err());
        assert!(validate_app_name("../etc").is_err());
        assert!(validate_app_name(".hidden").is_err());
    }
}
