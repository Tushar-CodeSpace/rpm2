use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;

use crate::ipc::{
    AppInfo, AppSpec, ExecMode, LogRotateSummary, Request, Response, validate_app_name,
};
use crate::logs::{self, AppLogger};
use crate::store::{self, StateFile};
use crate::supervisor::{AppHandle, spawn_supervisor};

use super::{DaemonContext, DaemonInner, resolve_target_ids};

enum EnvOp {
    Set(BTreeMap<String, String>),
    Unset(Vec<String>),
    Clear,
}

pub(crate) async fn dispatch_request(ctx: &DaemonContext, req: Request) -> Response {
    match req {
        Request::Ping => Response::Pong,
        Request::Start { specs } => handle_upsert_specs(ctx, specs, false).await,
        Request::StartExisting { target } => handle_start_existing(ctx, &target).await,
        Request::Stop { target } => handle_stop(ctx, &target).await,
        Request::Restart { target } => handle_restart(ctx, &target).await,
        Request::Reload { target } => handle_reload(ctx, &target).await,
        Request::ReloadSpecs { specs } => handle_upsert_specs(ctx, specs, true).await,
        Request::Scale { name, instances } => handle_scale(ctx, &name, instances).await,
        Request::Delete { target } => handle_delete(ctx, &target).await,
        Request::List => {
            let handles: Vec<AppHandle> = {
                let guard = ctx.inner.lock().await;
                guard.apps.values().cloned().collect()
            };
            let apps: Vec<AppInfo> = handles.into_iter().map(|h| h.info()).collect();
            apps_response(ctx, apps)
        }
        Request::Describe { target } => {
            let handles: Vec<AppHandle> = {
                let guard = ctx.inner.lock().await;
                resolve_target_ids(&guard, &target)
                    .into_iter()
                    .filter_map(|id| guard.apps.get(&id).cloned())
                    .collect()
            };
            if handles.is_empty() {
                Response::Error {
                    message: format!("process '{}' not found", target),
                }
            } else {
                apps_response(ctx, handles.into_iter().map(|h| h.info()).collect())
            }
        }
        Request::Flush { target } => handle_flush(ctx, &target).await,
        Request::GetLogRotate => {
            let summary = current_logrotate_summary(ctx);
            Response::LogRotate {
                config: summary.config,
                total_bytes: summary.total_bytes,
                file_count: summary.file_count,
            }
        }
        Request::SetLogRotate { config } => {
            if let Err(err) = store::save_json_atomic(&ctx.paths.logrotate_path(), &config) {
                return Response::Error {
                    message: format!("failed to persist logrotate config: {}", err),
                };
            }
            {
                let mut guard = ctx.logrotate_cfg.write().expect("logrotate lock poisoned");
                *guard = config.clone();
            }
            let (total_bytes, file_count) =
                logs::logs_disk_usage(&ctx.paths.logs_dir()).unwrap_or((0, 0));
            Response::LogRotate {
                config,
                total_bytes,
                file_count,
            }
        }
        Request::RotateLogs { target } => handle_rotate_logs(ctx, &target).await,
        Request::SetEnv {
            target,
            vars,
            restart,
        } => handle_env_update(ctx, &target, restart, EnvOp::Set(vars)).await,
        Request::UnsetEnv {
            target,
            keys,
            restart,
        } => handle_env_update(ctx, &target, restart, EnvOp::Unset(keys)).await,
        Request::ClearEnv { target, restart } => {
            handle_env_update(ctx, &target, restart, EnvOp::Clear).await
        }
        Request::Save => handle_save(ctx).await,
        Request::Resurrect => handle_resurrect(ctx).await,
        Request::KillDaemon => handle_kill(ctx).await,
        Request::Logs { .. } => unreachable!("handled in handle_client"),
    }
}

fn current_logrotate_summary(ctx: &DaemonContext) -> LogRotateSummary {
    let config = ctx
        .logrotate_cfg
        .read()
        .expect("logrotate lock poisoned")
        .clone();
    let (total_bytes, file_count) = logs::logs_disk_usage(&ctx.paths.logs_dir()).unwrap_or((0, 0));
    LogRotateSummary {
        config,
        total_bytes,
        file_count,
    }
}

fn apps_response(ctx: &DaemonContext, apps: Vec<AppInfo>) -> Response {
    Response::Apps {
        apps,
        logrotate: Some(current_logrotate_summary(ctx)),
    }
}

async fn handle_flush(ctx: &DaemonContext, target: &str) -> Response {
    let handles: Vec<AppHandle> = {
        let guard = ctx.inner.lock().await;
        resolve_target_ids(&guard, target)
            .into_iter()
            .filter_map(|id| guard.apps.get(&id).cloned())
            .collect()
    };

    if target.eq_ignore_ascii_case("all") {
        let mut active_paths = HashSet::<PathBuf>::new();
        for handle in handles {
            let info = handle.info();
            active_paths.insert(info.out_log_path);
            active_paths.insert(info.err_log_path);
            if let Err(err) = handle.flush_logs() {
                return Response::Error {
                    message: format!("failed to flush logs: {}", err),
                };
            }
        }
        return match logs::purge_orphan_logs(&ctx.paths.logs_dir(), &active_paths) {
            Ok(removed) => Response::Ok {
                message: format!("flushed logs for 'all' (removed {} stale file(s))", removed),
            },
            Err(err) => Response::Error {
                message: format!("failed to purge stale logs: {}", err),
            },
        };
    }

    if handles.is_empty() {
        return match logs::purge_named_logs(&ctx.paths.logs_dir(), target) {
            Ok(removed) if removed > 0 => Response::Ok {
                message: format!("flushed {} archived log file(s) for '{}'", removed, target),
            },
            Ok(_) => Response::Error {
                message: format!("process '{}' not found", target),
            },
            Err(err) => Response::Error {
                message: format!("failed to flush logs: {}", err),
            },
        };
    }

    for handle in handles {
        if let Err(err) = handle.flush_logs() {
            return Response::Error {
                message: format!("failed to flush logs: {}", err),
            };
        }
    }
    Response::Ok {
        message: format!("flushed logs for '{}'", target),
    }
}

async fn handle_rotate_logs(ctx: &DaemonContext, target: &str) -> Response {
    let handles: Vec<AppHandle> = {
        let guard = ctx.inner.lock().await;
        resolve_target_ids(&guard, target)
            .into_iter()
            .filter_map(|id| guard.apps.get(&id).cloned())
            .collect()
    };
    if handles.is_empty() {
        return Response::Error {
            message: format!("process '{}' not found", target),
        };
    }
    let count = handles.len();
    for handle in handles {
        if let Err(err) = handle.rotate_logs() {
            return Response::Error {
                message: format!("failed to rotate logs: {}", err),
            };
        }
    }
    Response::Ok {
        message: format!(
            "rotated logs for {} process(es) matching '{}'",
            count, target
        ),
    }
}

async fn handle_save(ctx: &DaemonContext) -> Response {
    let state_snapshot = {
        let guard = ctx.inner.lock().await;
        guard.state.clone()
    };
    match store::save_state(&ctx.paths.dump_path(), &state_snapshot) {
        Ok(()) => Response::Ok {
            message: format!(
                "saved {} process(es) to {}",
                state_snapshot.apps.len(),
                ctx.paths.dump_path().display()
            ),
        },
        Err(err) => Response::Error {
            message: format!("failed to save dump: {}", err),
        },
    }
}

async fn handle_kill(ctx: &DaemonContext) -> Response {
    {
        let mut guard = ctx.inner.lock().await;
        guard.state = StateFile::default();
        if let Err(err) = guard.db.clear_all() {
            return Response::Error {
                message: format!("failed to clear database state: {}", err),
            };
        }
        if ctx.paths.state_path().exists() {
            let _ = store::save_state(&ctx.paths.state_path(), &guard.state);
        }
    }
    let _ = ctx.shutdown_tx.send(true);
    Response::Ok {
        message: "rpm daemon stopped".to_string(),
    }
}

async fn handle_upsert_specs(ctx: &DaemonContext, specs: Vec<AppSpec>, rolling: bool) -> Response {
    for spec in &specs {
        if let Err(msg) = validate_app_name(&spec.name) {
            return Response::Error { message: msg };
        }
    }

    enum Action {
        Existing(AppHandle, Box<AppSpec>),
        Created(AppHandle),
    }

    let mut actions = Vec::with_capacity(specs.len());
    {
        let mut guard = ctx.inner.lock().await;
        for mut spec in specs {
            spec.enabled = true;
            let existing_id = guard
                .state
                .apps
                .iter()
                .find(|(_id, s)| s.name == spec.name && s.instance_id == spec.instance_id)
                .map(|(&id, _)| id);

            if let Some(id) = existing_id {
                spec.id = id;
                if let Err(err) = guard.db.upsert_app(&spec) {
                    return Response::Error {
                        message: format!("failed to persist app to sqlite: {}", err),
                    };
                }
                guard.state.apps.insert(id, spec.clone());
                if let Some(handle) = guard.apps.get(&id).cloned() {
                    actions.push(Action::Existing(handle, Box::new(spec)));
                }
            } else {
                let id = guard.state.next_id;
                guard.state.next_id = guard.state.next_id.saturating_add(1);
                spec.id = id;
                let logger = match AppLogger::for_spec(
                    &ctx.paths.logs_dir(),
                    &spec,
                    Arc::clone(&ctx.logrotate_cfg),
                ) {
                    Ok(l) => Arc::new(l),
                    Err(err) => {
                        return Response::Error {
                            message: format!("failed to open logs: {}", err),
                        };
                    }
                };
                if let Err(err) = guard.db.upsert_app(&spec) {
                    return Response::Error {
                        message: format!("failed to persist app to sqlite: {}", err),
                    };
                }
                if let Err(err) = guard.db.set_next_id(guard.state.next_id) {
                    return Response::Error {
                        message: format!("failed to persist next_id to sqlite: {}", err),
                    };
                }
                guard.state.apps.insert(id, spec.clone());
                let handle = spawn_supervisor(spec, logger, true);
                guard.apps.insert(id, handle.clone());
                actions.push(Action::Created(handle));
            }
        }
    }

    let total = actions.len();
    let mut infos = Vec::with_capacity(total);
    for (idx, action) in actions.into_iter().enumerate() {
        match action {
            Action::Existing(handle, spec) => match handle.update_spec(*spec).await {
                Ok(info) => {
                    if rolling && idx + 1 < total {
                        let delay_ms = info.spec.min_uptime_ms.min(500);
                        if delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        }
                    }
                    infos.push(info);
                }
                Err(message) => return Response::Error { message },
            },
            Action::Created(handle) => infos.push(handle.info()),
        }
    }

    apps_response(ctx, infos)
}

fn resolve_and_set_enabled(
    guard: &mut DaemonInner,
    target: &str,
    enabled: bool,
) -> Result<Vec<AppHandle>, Response> {
    let ids = resolve_target_ids(guard, target);
    if ids.is_empty() {
        return Err(Response::Error {
            message: format!("process '{}' not found", target),
        });
    }
    for &id in &ids {
        if let Some(spec) = guard.state.apps.get_mut(&id) {
            spec.enabled = enabled;
        }
        if let Err(err) = guard.db.set_enabled(id, enabled) {
            return Err(Response::Error {
                message: format!("failed to update database: {}", err),
            });
        }
    }
    Ok(ids
        .into_iter()
        .filter_map(|id| guard.apps.get(&id).cloned())
        .collect())
}

async fn handle_env_update(
    ctx: &DaemonContext,
    target: &str,
    restart: bool,
    op: EnvOp,
) -> Response {
    let updates: Vec<(AppHandle, AppSpec)> = {
        let mut guard = ctx.inner.lock().await;
        let ids = resolve_target_ids(&guard, target);
        if ids.is_empty() {
            return Response::Error {
                message: format!("process '{}' not found", target),
            };
        }

        let mut list = Vec::with_capacity(ids.len());
        for id in ids {
            let db_res = match &op {
                EnvOp::Set(vars) => guard.db.upsert_envs(id, vars),
                EnvOp::Unset(keys) => guard.db.delete_envs(id, keys).map(|_| ()),
                EnvOp::Clear => guard.db.clear_envs(id),
            };
            if let Err(err) = db_res {
                return Response::Error {
                    message: format!("failed to update sqlite envs: {}", err),
                };
            }

            let updated_spec = if let Some(spec) = guard.state.apps.get_mut(&id) {
                match &op {
                    EnvOp::Set(vars) => {
                        for (k, v) in vars {
                            spec.env.insert(k.clone(), v.clone());
                        }
                    }
                    EnvOp::Unset(keys) => {
                        for k in keys {
                            spec.env.remove(k);
                        }
                    }
                    EnvOp::Clear => spec.env.clear(),
                }
                Some(spec.clone())
            } else {
                None
            };
            if let (Some(spec), Some(handle)) = (updated_spec, guard.apps.get(&id).cloned()) {
                list.push((handle, spec));
            }
        }
        list
    };

    let mut apps = Vec::with_capacity(updates.len());
    for (handle, spec) in updates {
        let res = if restart {
            handle.update_spec(spec).await
        } else {
            handle.patch_spec(spec).await
        };
        match res {
            Ok(info) => apps.push(info),
            Err(message) => return Response::Error { message },
        }
    }
    apps_response(ctx, apps)
}

async fn handle_start_existing(ctx: &DaemonContext, target: &str) -> Response {
    let handles = {
        let mut guard = ctx.inner.lock().await;
        match resolve_and_set_enabled(&mut guard, target, true) {
            Ok(h) => h,
            Err(resp) => return resp,
        }
    };

    let mut apps = Vec::with_capacity(handles.len());
    for handle in handles {
        match handle.start().await {
            Ok(info) => apps.push(info),
            Err(message) => return Response::Error { message },
        }
    }
    apps_response(ctx, apps)
}

async fn handle_stop(ctx: &DaemonContext, target: &str) -> Response {
    let handles = {
        let mut guard = ctx.inner.lock().await;
        match resolve_and_set_enabled(&mut guard, target, false) {
            Ok(h) => h,
            Err(resp) => return resp,
        }
    };

    let mut set = JoinSet::new();
    for handle in handles {
        set.spawn(async move { handle.stop().await });
    }
    let mut apps = Vec::new();
    while let Some(res) = set.join_next().await {
        match res {
            Ok(Ok(info)) => apps.push(info),
            Ok(Err(message)) => return Response::Error { message },
            Err(err) => {
                return Response::Error {
                    message: err.to_string(),
                };
            }
        }
    }
    apps.sort_by_key(|a| a.id);
    apps_response(ctx, apps)
}

async fn handle_restart(ctx: &DaemonContext, target: &str) -> Response {
    let handles = {
        let mut guard = ctx.inner.lock().await;
        match resolve_and_set_enabled(&mut guard, target, true) {
            Ok(h) => h,
            Err(resp) => return resp,
        }
    };

    let mut set = JoinSet::new();
    for handle in handles {
        set.spawn(async move { handle.restart().await });
    }
    let mut apps = Vec::new();
    while let Some(res) = set.join_next().await {
        match res {
            Ok(Ok(info)) => apps.push(info),
            Ok(Err(message)) => return Response::Error { message },
            Err(err) => {
                return Response::Error {
                    message: err.to_string(),
                };
            }
        }
    }
    apps.sort_by_key(|a| a.id);
    apps_response(ctx, apps)
}

async fn handle_reload(ctx: &DaemonContext, target: &str) -> Response {
    let handles = {
        let mut guard = ctx.inner.lock().await;
        match resolve_and_set_enabled(&mut guard, target, true) {
            Ok(h) => h,
            Err(resp) => return resp,
        }
    };

    let mut apps = Vec::with_capacity(handles.len());
    for (idx, handle) in handles.iter().enumerate() {
        match handle.restart().await {
            Ok(info) => {
                if idx + 1 < handles.len() {
                    let delay_ms = info.spec.min_uptime_ms.min(500);
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                }
                apps.push(info);
            }
            Err(message) => return Response::Error { message },
        }
    }
    apps_response(ctx, apps)
}

async fn handle_scale(ctx: &DaemonContext, name: &str, instances: u32) -> Response {
    if instances == 0 {
        return Response::Error {
            message: "instances must be >= 1 (use `rpm stop` to stop all)".to_string(),
        };
    }

    let (to_delete, updated_handles) = {
        let mut guard = ctx.inner.lock().await;
        let mut existing: Vec<(u32, AppSpec)> = guard
            .state
            .apps
            .iter()
            .filter(|(_id, s)| s.name == name)
            .map(|(&id, s)| (id, s.clone()))
            .collect();

        if existing.is_empty() {
            return Response::Error {
                message: format!("app '{}' not found", name),
            };
        }
        existing.sort_by_key(|(id, spec)| (spec.instance_id, *id));

        let current_len = existing.len() as u32;
        let mut removed = Vec::new();

        if instances > current_len {
            let template = existing[0].1.clone();
            for idx in current_len..instances {
                let id = guard.state.next_id;
                guard.state.next_id = guard.state.next_id.saturating_add(1);
                let mut spec = template.clone();
                spec.id = id;
                spec.instance_id = idx;
                spec.exec_mode = if instances > 1 {
                    ExecMode::Cluster
                } else {
                    ExecMode::Fork
                };
                spec.enabled = true;
                spec.env
                    .insert("NODE_APP_INSTANCE".to_string(), idx.to_string());
                spec.env
                    .insert("RPM_INSTANCE_ID".to_string(), idx.to_string());

                let logger = match AppLogger::for_spec(
                    &ctx.paths.logs_dir(),
                    &spec,
                    Arc::clone(&ctx.logrotate_cfg),
                ) {
                    Ok(l) => Arc::new(l),
                    Err(err) => {
                        return Response::Error {
                            message: format!("failed to open logs: {}", err),
                        };
                    }
                };
                if let Err(err) = guard.db.upsert_app(&spec) {
                    return Response::Error {
                        message: format!("failed to persist scaled app to sqlite: {}", err),
                    };
                }
                guard.state.apps.insert(id, spec.clone());
                let handle = spawn_supervisor(spec, logger, true);
                guard.apps.insert(id, handle);
            }
            if let Err(err) = guard.db.set_next_id(guard.state.next_id) {
                return Response::Error {
                    message: format!("failed to persist next_id to sqlite: {}", err),
                };
            }
        } else if instances < current_len {
            for (id, _) in existing.iter().skip(instances as usize) {
                if let Err(err) = guard.db.delete_app(*id) {
                    return Response::Error {
                        message: format!("failed to delete scaled app from sqlite: {}", err),
                    };
                }
                guard.state.apps.remove(id);
                if let Some(handle) = guard.apps.remove(id) {
                    removed.push(handle);
                }
            }
        }

        let current_handles: Vec<AppHandle> = guard
            .apps
            .values()
            .filter(|h| h.info().name == name)
            .cloned()
            .collect();
        (removed, current_handles)
    };

    for handle in to_delete {
        let _ = handle.delete().await;
    }

    apps_response(ctx, updated_handles.into_iter().map(|h| h.info()).collect())
}

async fn handle_delete(ctx: &DaemonContext, target: &str) -> Response {
    let handles: Vec<AppHandle> = {
        let mut guard = ctx.inner.lock().await;
        let ids = resolve_target_ids(&guard, target);
        if ids.is_empty() {
            return Response::Error {
                message: format!("process '{}' not found", target),
            };
        }
        let mut removed = Vec::with_capacity(ids.len());
        for id in ids {
            if let Err(err) = guard.db.delete_app(id) {
                return Response::Error {
                    message: format!("failed to delete app from sqlite: {}", err),
                };
            }
            guard.state.apps.remove(&id);
            if let Some(handle) = guard.apps.remove(&id) {
                removed.push(handle);
            }
        }
        if guard.state.apps.is_empty() {
            guard.state.next_id = 0;
            if let Err(err) = guard.db.set_next_id(0) {
                return Response::Error {
                    message: format!("failed to reset next_id in sqlite: {}", err),
                };
            }
        }
        removed
    };

    let count = handles.len();
    let mut set = JoinSet::new();
    for handle in handles {
        set.spawn(async move { handle.delete().await });
    }
    while let Some(res) = set.join_next().await {
        if let Ok(Err(message)) = res {
            return Response::Error { message };
        }
    }

    Response::Ok {
        message: format!("deleted {} process(es) matching '{}'", count, target),
    }
}

async fn handle_resurrect(ctx: &DaemonContext) -> Response {
    let dump = match store::load_state(&ctx.paths.dump_path()) {
        Ok(d) => d,
        Err(err) => {
            return Response::Error {
                message: format!("failed to read dump file: {}", err),
            };
        }
    };
    if dump.apps.is_empty() {
        return Response::Error {
            message: format!("no saved processes in {}", ctx.paths.dump_path().display()),
        };
    }

    let specs: Vec<AppSpec> = dump.apps.into_values().collect();
    handle_upsert_specs(ctx, specs, false).await
}
