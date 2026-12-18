use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;
use serde_json::Value;

use crate::ipc::{AppSpec, ExecMode, validate_app_name};

#[derive(Debug, Deserialize)]
struct EcosystemFile {
    #[serde(default)]
    apps: Vec<EcosystemApp>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum StringOrVec {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum BoolOrPaths {
    Flag(bool),
    Paths(Vec<PathBuf>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum InstancesValue {
    Count(u32),
    Label(String),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum DurationValue {
    Ms(u64),
    Text(String),
}

#[derive(Debug, Deserialize)]
struct EcosystemApp {
    name: Option<String>,
    script: Option<String>,
    command: Option<String>,
    interpreter: Option<String>,
    args: Option<StringOrVec>,
    cwd: Option<PathBuf>,
    namespace: Option<String>,
    env: Option<BTreeMap<String, Value>>,
    exec_mode: Option<String>,
    instances: Option<InstancesValue>,
    watch: Option<BoolOrPaths>,
    ignore_watch: Option<Vec<String>>,
    max_memory_restart: Option<String>,
    autorestart: Option<bool>,
    max_restarts: Option<u32>,
    min_uptime: Option<DurationValue>,
    restart_delay: Option<u64>,
    out_file: Option<PathBuf>,
    error_file: Option<PathBuf>,
    merge_logs: Option<bool>,
    time: Option<bool>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

/// Parses a PM2-compatible `ecosystem.config.json` (or `.js`/`.cjs` via `node` if available).
pub fn load_ecosystem(
    path: &Path,
    env_profile: Option<&str>,
    only_app: Option<&str>,
) -> Result<Vec<AppSpec>, String> {
    let raw_json = read_ecosystem_json(path)?;
    let parsed: EcosystemFile =
        serde_json::from_str(&raw_json).map_err(|e| format!("invalid ecosystem config: {}", e))?;

    if parsed.apps.is_empty() {
        return Err("ecosystem config contains no apps".to_string());
    }

    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf);

    let mut result = Vec::new();
    for app in parsed.apps {
        let raw_command = app
            .script
            .or(app.command)
            .ok_or_else(|| "ecosystem app entry missing 'script' or 'command'".to_string())?;
        let name = app.name.unwrap_or_else(|| derive_name(&raw_command));

        if let Some(only) = only_app
            && name != only
        {
            continue;
        }
        validate_app_name(&name)?;

        let exec_mode = match app.exec_mode.as_deref() {
            Some("cluster") => ExecMode::Cluster,
            Some("fork") | None => ExecMode::Fork,
            Some(other) => {
                return Err(format!("unsupported exec_mode '{}' for '{}'", other, name));
            }
        };

        let instance_count = resolve_instances(app.instances)?;

        let mut env_map = BTreeMap::new();
        if let Some(base_env) = app.env {
            merge_json_env(&mut env_map, base_env);
        }
        if let Some(profile) = env_profile {
            let key = format!("env_{}", profile);
            if let Some(Value::Object(profile_obj)) = app.extra.get(&key) {
                let map: BTreeMap<String, Value> = profile_obj
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                merge_json_env(&mut env_map, map);
            }
        }

        let cwd = app.cwd.or_else(|| base_dir.clone());

        let raw_args = match app.args {
            Some(StringOrVec::One(s)) => split_shell_words(&s),
            Some(StringOrVec::Many(v)) => v,
            None => Vec::new(),
        };
        let (command, args) = resolve_script_interpreter(
            &raw_command,
            raw_args,
            app.interpreter.as_deref(),
            cwd.as_deref(),
        );
        apply_runtime_env_defaults(&command, &mut env_map);

        let (watch, watch_paths) = match app.watch {
            Some(BoolOrPaths::Flag(flag)) => (flag, Vec::new()),
            Some(BoolOrPaths::Paths(paths)) => (!paths.is_empty(), paths),
            None => (false, Vec::new()),
        };

        let max_memory_restart = match app.max_memory_restart {
            Some(ref s) => Some(parse_memory_limit(s)?),
            None => None,
        };

        let min_uptime_ms = match app.min_uptime {
            Some(DurationValue::Ms(ms)) => ms,
            Some(DurationValue::Text(ref s)) => parse_duration_ms(s)?,
            None => 1_000,
        };

        for idx in 0..instance_count {
            let mut spec = AppSpec::new(&name, &command);
            spec.namespace = app
                .namespace
                .clone()
                .unwrap_or_else(|| "default".to_string());
            spec.args = args.clone();
            spec.cwd = cwd.clone();
            spec.env = env_map.clone();
            if instance_count > 1 || exec_mode == ExecMode::Cluster {
                spec.env
                    .entry("NODE_APP_INSTANCE".to_string())
                    .or_insert_with(|| idx.to_string());
                spec.env
                    .entry("RPM_INSTANCE_ID".to_string())
                    .or_insert_with(|| idx.to_string());
            }
            spec.exec_mode = if instance_count > 1 {
                ExecMode::Cluster
            } else {
                exec_mode
            };
            spec.instance_id = idx;
            spec.watch = watch;
            spec.watch_paths = watch_paths.clone();
            spec.ignore_watch = app.ignore_watch.clone().unwrap_or_default();
            spec.max_memory_restart = max_memory_restart;
            spec.autorestart = app.autorestart.unwrap_or(true);
            spec.max_restarts = app.max_restarts;
            spec.min_uptime_ms = min_uptime_ms;
            spec.restart_delay_ms = app.restart_delay.unwrap_or(0);
            spec.out_file = app.out_file.clone();
            spec.error_file = app.error_file.clone();
            spec.merge_logs = app.merge_logs.unwrap_or(false);
            spec.log_timestamps = app.time.unwrap_or(false);
            result.push(spec);
        }
    }

    if result.is_empty() {
        return Err("no matching apps found in ecosystem config".to_string());
    }

    Ok(result)
}

/// Resolves an interpreter for script targets (e.g. `.js` -> `node`, `.py` -> venv/python3, `.sh` -> `bash`).
pub fn resolve_script_interpreter(
    target: &str,
    args: Vec<String>,
    interpreter: Option<&str>,
    cwd: Option<&Path>,
) -> (String, Vec<String>) {
    if let Some(interp) = interpreter {
        if interp.eq_ignore_ascii_case("none") {
            return (target.to_string(), args);
        }
        let mut full_args = Vec::with_capacity(args.len() + 1);
        full_args.push(target.to_string());
        full_args.extend(args);
        return (interp.to_string(), full_args);
    }

    let ext = Path::new(target)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    let inferred: Option<String> = match ext.as_deref() {
        Some("js" | "mjs" | "cjs") => Some("node".to_string()),
        Some("py") => Some(find_python_interpreter(cwd)),
        Some("sh") => Some("bash".to_string()),
        _ => None,
    };

    match inferred {
        Some(interp) => {
            let mut full_args = Vec::with_capacity(args.len() + 1);
            full_args.push(target.to_string());
            full_args.extend(args);
            (interp, full_args)
        }
        None => (target.to_string(), args),
    }
}

/// Injects runtime-specific env defaults (e.g. `PYTHONUNBUFFERED=1` so Python logs flush immediately).
pub fn apply_runtime_env_defaults(command: &str, env: &mut BTreeMap<String, String>) {
    let base = Path::new(command)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(command);
    if base.starts_with("python") {
        env.entry("PYTHONUNBUFFERED".to_string())
            .or_insert_with(|| "1".to_string());
    }
}

fn find_python_interpreter(cwd: Option<&Path>) -> String {
    if let Some(venv) = std::env::var_os("VIRTUAL_ENV")
        && !venv.is_empty()
    {
        let venv_path = PathBuf::from(venv);
        for bin in ["bin/python3", "bin/python"] {
            let candidate = venv_path.join(bin);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }

    if let Some(dir) = cwd {
        for rel in [
            ".venv/bin/python3",
            ".venv/bin/python",
            "venv/bin/python3",
            "venv/bin/python",
        ] {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }

    "python3".to_string()
}

/// Parses human-readable byte sizes such as `150M`, `1G`, `512K`, or raw bytes.
pub fn parse_memory_limit(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("memory limit cannot be empty".to_string());
    }

    let upper = trimmed.to_ascii_uppercase();
    let (num_str, mult) =
        if let Some(n) = upper.strip_suffix("GB").or_else(|| upper.strip_suffix('G')) {
            (n, 1024 * 1024 * 1024u64)
        } else if let Some(n) = upper.strip_suffix("MB").or_else(|| upper.strip_suffix('M')) {
            (n, 1024 * 1024u64)
        } else if let Some(n) = upper.strip_suffix("KB").or_else(|| upper.strip_suffix('K')) {
            (n, 1024u64)
        } else if let Some(n) = upper.strip_suffix('B') {
            (n, 1u64)
        } else {
            (upper.as_str(), 1u64)
        };

    let base: u64 = num_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid memory size '{}'", raw))?;
    base.checked_mul(mult)
        .ok_or_else(|| format!("memory size '{}' overflows u64", raw))
}

/// Resolves `--instances` values like `"max"`, `"0"`, or `"4"`.
pub fn parse_instances_arg(raw: &str) -> Result<u32, String> {
    if raw.eq_ignore_ascii_case("max") || raw == "0" {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1);
        return Ok(cores.max(1));
    }
    let count: u32 = raw
        .parse()
        .map_err(|_| format!("invalid instances value '{}'", raw))?;
    if count == 0 {
        return Ok(1);
    }
    Ok(count)
}

pub fn sample_ecosystem_json() -> &'static str {
    r#"{
  "apps": [
    {
      "name": "api",
      "script": "/usr/bin/python3",
      "args": ["-m", "http.server", "8080"],
      "instances": 1,
      "exec_mode": "fork",
      "watch": false,
      "max_memory_restart": "256M",
      "env": {
        "APP_ENV": "development"
      },
      "env_production": {
        "APP_ENV": "production"
      }
    }
  ]
}
"#
}

fn read_ecosystem_json(path: &Path) -> Result<String, String> {
    let is_js = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e, "js" | "cjs"));

    if !is_js {
        return fs::read_to_string(path)
            .map_err(|e| format!("failed to read '{}': {}", path.display(), e));
    }

    let abs = fs::canonicalize(path)
        .map_err(|e| format!("failed to resolve '{}': {}", path.display(), e))?;
    let output = Command::new("node")
        .arg("-e")
        .arg("const cfg = require(process.argv[1]); process.stdout.write(JSON.stringify(cfg));")
        .arg(&abs)
        .output()
        .map_err(|e| {
            format!(
                "failed to evaluate JS config '{}' (is node installed?): {}",
                path.display(),
                e
            )
        })?;

    if !output.status.success() {
        let err_text = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "node failed evaluating config: {}",
            err_text.trim()
        ));
    }

    String::from_utf8(output.stdout).map_err(|e| format!("node config output was not UTF-8: {}", e))
}

fn resolve_instances(val: Option<InstancesValue>) -> Result<u32, String> {
    match val {
        None => Ok(1),
        Some(InstancesValue::Count(0)) => parse_instances_arg("max"),
        Some(InstancesValue::Count(n)) => Ok(n),
        Some(InstancesValue::Label(s)) => parse_instances_arg(&s),
    }
}

fn merge_json_env(target: &mut BTreeMap<String, String>, src: BTreeMap<String, Value>) {
    for (k, v) in src {
        let s = match v {
            Value::String(text) => text,
            other => other.to_string(),
        };
        target.insert(k, s);
    }
}

fn split_shell_words(raw: &str) -> Vec<String> {
    raw.split_whitespace().map(|s| s.to_string()).collect()
}

fn parse_duration_ms(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if let Some(n) = trimmed.strip_suffix("ms") {
        n.trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid duration '{}'", raw))
    } else if let Some(n) = trimmed.strip_suffix('s') {
        n.trim()
            .parse::<u64>()
            .map(|s| s.saturating_mul(1_000))
            .map_err(|_| format!("invalid duration '{}'", raw))
    } else if let Some(n) = trimmed.strip_suffix('m') {
        n.trim()
            .parse::<u64>()
            .map(|m| m.saturating_mul(60_000))
            .map_err(|_| format!("invalid duration '{}'", raw))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|_| format!("invalid duration '{}'", raw))
    }
}

fn derive_name(command: &str) -> String {
    Path::new(command)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("app")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parse_memory_units() {
        assert_eq!(parse_memory_limit("512K").expect("512K"), 512 * 1024);
        assert_eq!(parse_memory_limit("256M").expect("256M"), 256 * 1024 * 1024);
        assert_eq!(
            parse_memory_limit("2G").expect("2G"),
            2 * 1024 * 1024 * 1024
        );
        assert!(parse_memory_limit("bad").is_err());
    }

    #[test]
    fn load_ecosystem_json_expands_instances_and_env_profile() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("rpm_eco_{}_{}.json", std::process::id(), nanos));
        fs::write(
            &path,
            sample_ecosystem_json().replace("\"instances\": 1", "\"instances\": 2"),
        )
        .expect("write eco");

        let specs = load_ecosystem(&path, Some("production"), None).expect("load eco");
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].name, "api");
        assert_eq!(specs[0].instance_id, 0);
        assert_eq!(specs[1].instance_id, 1);
        assert_eq!(specs[0].exec_mode, ExecMode::Cluster);
        assert_eq!(
            specs[0].env.get("APP_ENV").map(String::as_str),
            Some("production")
        );
        assert_eq!(
            specs[1].env.get("RPM_INSTANCE_ID").map(String::as_str),
            Some("1")
        );

        fs::remove_file(&path).expect("cleanup eco");
    }

    #[test]
    fn script_interpreter_infers_node_python_and_respects_none() {
        let (cmd, args) =
            resolve_script_interpreter("dist/app.js", vec!["--port".into()], None, None);
        assert_eq!(cmd, "node");
        assert_eq!(args, vec!["dist/app.js", "--port"]);

        let (cmd_py, args_py) = resolve_script_interpreter("worker.py", vec![], None, None);
        assert!(cmd_py.ends_with("python3") || cmd_py.ends_with("python"));
        assert_eq!(args_py, vec!["worker.py"]);

        let (cmd_none, args_none) =
            resolve_script_interpreter("dist/app.js", vec![], Some("none"), None);
        assert_eq!(cmd_none, "dist/app.js");
        assert!(args_none.is_empty());

        let mut env = BTreeMap::new();
        apply_runtime_env_defaults("python3", &mut env);
        assert_eq!(env.get("PYTHONUNBUFFERED").map(String::as_str), Some("1"));
    }
}
