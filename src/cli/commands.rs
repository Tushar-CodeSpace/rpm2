use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

use crate::client;
use crate::ecosystem::{
    apply_runtime_env_defaults, load_ecosystem, parse_instances_arg, parse_memory_limit,
    resolve_script_interpreter, sample_ecosystem_json,
};
use crate::ipc::{
    AppSpec, ExecMode, LogRotateConfig, LogRotateSummary, LogStream, Request, Response,
    validate_app_name,
};
use crate::logs;
use crate::store::{self, RpmPaths};
use crate::ui;

use super::{Commands, env, logrotate, render_response};

pub(super) async fn dispatch(command: Commands, paths: &RpmPaths) -> Result<(), String> {
    match command {
        Commands::Start {
            target,
            name,
            namespace,
            cwd,
            interpreter,
            env_vars,
            env_profile,
            only,
            instances,
            watch,
            max_memory_restart,
            no_autorestart,
            max_restarts,
            min_uptime,
            restart_delay,
            time,
            args,
        } => {
            let target_path = Path::new(&target);
            if is_ecosystem_file(target_path) {
                let specs = load_ecosystem(target_path, env_profile.as_deref(), only.as_deref())?;
                let resp = client::send_request(paths, &Request::Start { specs })
                    .await
                    .map_err(|e| e.to_string())?;
                return render_response(resp);
            }

            if args.is_empty()
                && name.is_none()
                && instances.is_none()
                && !watch
                && max_memory_restart.is_none()
                && (target.chars().all(|c| c.is_ascii_digit())
                    || target.eq_ignore_ascii_case("all")
                    || (!target_path.exists() && !command_exists_in_path(&target)))
            {
                let resp = client::send_request(paths, &Request::StartExisting { target })
                    .await
                    .map_err(|e| e.to_string())?;
                return render_response(resp);
            }

            let app_name = match name {
                Some(n) => n,
                None => derive_app_name(&target),
            };
            validate_app_name(&app_name)?;

            let instance_count = match instances {
                Some(ref raw) => parse_instances_arg(raw)?,
                None => 1,
            };
            let max_mem = match max_memory_restart {
                Some(ref raw) => Some(parse_memory_limit(raw)?),
                None => None,
            };

            let resolved_cwd = match cwd {
                Some(dir) => Some(
                    fs::canonicalize(&dir)
                        .map_err(|e| format!("invalid cwd '{}': {}", dir.display(), e))?,
                ),
                None => std::env::current_dir().ok(),
            };

            let (resolved_cmd, resolved_args) = resolve_script_interpreter(
                &target,
                args,
                interpreter.as_deref(),
                resolved_cwd.as_deref(),
            );

            let mut base_env: BTreeMap<String, String> = env_vars.into_iter().collect();
            apply_runtime_env_defaults(&resolved_cmd, &mut base_env);

            let mut specs = Vec::with_capacity(instance_count as usize);
            for idx in 0..instance_count {
                let mut spec = AppSpec::new(&app_name, &resolved_cmd);
                if let Some(ref ns) = namespace {
                    spec.namespace = ns.clone();
                }
                spec.args = resolved_args.clone();
                spec.cwd = resolved_cwd.clone();
                spec.env = base_env.clone();
                if instance_count > 1 {
                    spec.exec_mode = ExecMode::Cluster;
                    spec.env
                        .entry("NODE_APP_INSTANCE".to_string())
                        .or_insert_with(|| idx.to_string());
                    spec.env
                        .entry("RPM_INSTANCE_ID".to_string())
                        .or_insert_with(|| idx.to_string());
                }
                spec.instance_id = idx;
                spec.watch = watch;
                spec.max_memory_restart = max_mem;
                spec.autorestart = !no_autorestart;
                spec.max_restarts = max_restarts;
                if let Some(mu) = min_uptime {
                    spec.min_uptime_ms = mu;
                }
                if let Some(rd) = restart_delay {
                    spec.restart_delay_ms = rd;
                }
                spec.log_timestamps = time;
                specs.push(spec);
            }

            let resp = client::send_request(paths, &Request::Start { specs })
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::Stop {
            target,
            env_profile,
            only,
        } => {
            let path = Path::new(&target);
            if is_ecosystem_file(path) {
                let names = ecosystem_app_names(path, env_profile.as_deref(), only.as_deref())?;
                let mut all_apps = Vec::new();
                let mut last_lr = None;
                for name in names {
                    let resp = client::send_request(paths, &Request::Stop { target: name })
                        .await
                        .map_err(|e| e.to_string())?;
                    match resp {
                        Response::Apps {
                            mut apps,
                            logrotate,
                        } => {
                            all_apps.append(&mut apps);
                            last_lr = logrotate;
                        }
                        other => return render_response(other),
                    }
                }
                ui::print_pm2_table(&all_apps, last_lr.as_ref());
                return Ok(());
            }
            let resp = client::send_request(paths, &Request::Stop { target })
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::Restart {
            target,
            env_profile,
            only,
        } => {
            let path = Path::new(&target);
            if is_ecosystem_file(path) {
                let specs = load_ecosystem(path, env_profile.as_deref(), only.as_deref())?;
                let resp = client::send_request(paths, &Request::Start { specs })
                    .await
                    .map_err(|e| e.to_string())?;
                return render_response(resp);
            }
            let resp = client::send_request(paths, &Request::Restart { target })
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::Reload {
            target,
            env_profile,
            only,
        } => {
            let path = Path::new(&target);
            if is_ecosystem_file(path) {
                let specs = load_ecosystem(path, env_profile.as_deref(), only.as_deref())?;
                let resp = client::send_request(paths, &Request::ReloadSpecs { specs })
                    .await
                    .map_err(|e| e.to_string())?;
                return render_response(resp);
            }
            let resp = client::send_request(paths, &Request::Reload { target })
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::Scale { name, instances } => {
            let resp = client::send_request(paths, &Request::Scale { name, instances })
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::Delete {
            target,
            env_profile,
            only,
        } => {
            let path = Path::new(&target);
            if is_ecosystem_file(path) {
                let names = ecosystem_app_names(path, env_profile.as_deref(), only.as_deref())?;
                for name in names {
                    let resp = client::send_request(paths, &Request::Delete { target: name })
                        .await
                        .map_err(|e| e.to_string())?;
                    render_response(resp)?;
                }
                return Ok(());
            }
            let resp = client::send_request(paths, &Request::Delete { target })
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::List => {
            if !client::is_daemon_running(paths).await {
                let config: LogRotateConfig =
                    store::load_json_or_default(&paths.logrotate_path()).unwrap_or_default();
                let (total_bytes, file_count) =
                    logs::logs_disk_usage(&paths.logs_dir()).unwrap_or((0, 0));
                let summary = LogRotateSummary {
                    config,
                    total_bytes,
                    file_count,
                };
                ui::print_pm2_table(&[], Some(&summary));
                return Ok(());
            }
            let resp = client::send_request_no_spawn(paths, &Request::List)
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::Describe { target } => {
            let resp = client::send_request(paths, &Request::Describe { target })
                .await
                .map_err(|e| e.to_string())?;
            match resp {
                Response::Apps { apps, .. } => {
                    ui::print_describe(&apps);
                    Ok(())
                }
                other => render_response(other),
            }
        }
        Commands::Logs {
            target,
            lines,
            nostream,
            out,
            err,
            raw,
        } => {
            let filter = match (out, err) {
                (true, false) => Some(LogStream::Stdout),
                (false, true) => Some(LogStream::Stderr),
                _ => None,
            };
            client::stream_logs(paths, target, lines, !nostream, filter, raw)
                .await
                .map_err(|e| e.to_string())
        }
        Commands::Flush { target } => {
            if !client::is_daemon_running(paths).await {
                if target.eq_ignore_ascii_case("all") {
                    let removed = logs::purge_orphan_logs(&paths.logs_dir(), &HashSet::new())
                        .map_err(|e| e.to_string())?;
                    println!("flushed all logs ({} file(s) removed)", removed);
                    return Ok(());
                }
                let removed = logs::purge_named_logs(&paths.logs_dir(), &target)
                    .map_err(|e| e.to_string())?;
                if removed == 0 {
                    return Err(format!("process '{}' not found", target));
                }
                println!("flushed {} log file(s) for '{}'", removed, target);
                return Ok(());
            }
            let resp = client::send_request_no_spawn(paths, &Request::Flush { target })
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::Logrotate { action } => logrotate::handle(paths, action).await,
        Commands::Env { action } => env::handle(paths, action).await,
        Commands::Monit => ui::run_monit(paths).await.map_err(|e| e.to_string()),
        Commands::Save => {
            let resp = client::send_request(paths, &Request::Save)
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::Resurrect => {
            let resp = client::send_request(paths, &Request::Resurrect)
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::Startup => {
            print_startup_instructions();
            Ok(())
        }
        Commands::Init => {
            let target = Path::new("ecosystem.config.json");
            if target.exists() {
                return Err("ecosystem.config.json already exists".to_string());
            }
            fs::write(target, sample_ecosystem_json()).map_err(|e| e.to_string())?;
            println!("generated ecosystem.config.json");
            Ok(())
        }
        Commands::Kill => {
            if !client::is_daemon_running(paths).await {
                println!("no rpm daemon running");
                return Ok(());
            }
            let resp = client::send_request_no_spawn(paths, &Request::KillDaemon)
                .await
                .map_err(|e| e.to_string())?;
            render_response(resp)
        }
        Commands::Daemon => unreachable!("handled before cli::run"),
    }
}

fn is_ecosystem_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if file_name.ends_with(".config.json")
        || file_name.ends_with(".config.js")
        || file_name.ends_with(".config.cjs")
        || matches!(file_name, "ecosystem.json" | "pm2.json" | "apps.json")
    {
        return true;
    }
    if path.extension().and_then(|e| e.to_str()) == Some("json")
        && let Ok(text) = fs::read_to_string(path)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&text)
    {
        return val.get("apps").is_some_and(|v| v.is_array());
    }
    false
}

fn ecosystem_app_names(
    path: &Path,
    env_profile: Option<&str>,
    only: Option<&str>,
) -> Result<Vec<String>, String> {
    let specs = load_ecosystem(path, env_profile, only)?;
    let mut names = Vec::new();
    for spec in specs {
        if !names.contains(&spec.name) {
            names.push(spec.name);
        }
    }
    Ok(names)
}

fn command_exists_in_path(cmd: &str) -> bool {
    if cmd.contains('/') {
        return Path::new(cmd).is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(cmd).is_file())
}

fn print_startup_instructions() {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "/usr/local/bin/rpm".to_string());
    let user = std::env::var("USER").unwrap_or_else(|_| "root".to_string());
    let home = std::env::var("HOME").unwrap_or_else(|_| format!("/home/{}", user));

    println!(
        "[rpm] To run rpm automatically on boot via systemd, create /etc/systemd/system/rpm.service:\n"
    );
    println!(
        "[Unit]
Description=rpm Process Manager
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User={user}
Environment=HOME={home}
ExecStart={exe} __daemon
Restart=always
RestartSec=2
TimeoutStopSec=15s
KillMode=mixed

[Install]
WantedBy=multi-user.target

# Then enable and start:
# sudo systemctl daemon-reload && sudo systemctl enable --now rpm.service"
    );
}

fn derive_app_name(command: &str) -> String {
    let path = Path::new(command);
    let stem = match path.extension().and_then(|e| e.to_str()) {
        Some("js" | "mjs" | "cjs" | "py" | "sh" | "ts") => path.file_stem(),
        _ => path.file_name(),
    };
    let base = stem.and_then(|s| s.to_str()).unwrap_or("app");
    let sanitized: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_start_matches('.');
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("all")
        || trimmed.chars().all(|c| c.is_ascii_digit())
    {
        "app".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_app_name_sanitizes_path() {
        assert_eq!(derive_app_name("/usr/bin/python3"), "python3");
        assert_eq!(derive_app_name("dist/app.js"), "app");
        assert_eq!(derive_app_name("./my app!"), "my-app-");
        assert_eq!(derive_app_name("..."), "app");
        assert_eq!(derive_app_name("all"), "app");
    }
}
