use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{KeyCode, MouseButton, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::widgets::TableState;
use tokio::sync::mpsc;

use crate::ecosystem::{apply_runtime_env_defaults, resolve_script_interpreter};
use crate::ipc::{
    AppInfo, AppSpec, AppStatus, ExecMode, LogRotateConfig, LogStream, Request, RotateInterval,
    validate_app_name,
};
use crate::metrics::HostStats;
use crate::store::RpmPaths;

use super::{trigger_logrotate_update, trigger_monit_action};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PaneFocus {
    Processes,
    Detail,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DetailTab {
    Logs = 0,
    Inspect = 1,
    LogRotate = 2,
}

impl DetailTab {
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn next(self) -> Self {
        match self {
            Self::Logs => Self::Inspect,
            Self::Inspect => Self::LogRotate,
            Self::LogRotate => Self::Logs,
        }
    }
}

#[derive(Clone)]
pub(super) struct NewAppModal {
    pub name: String,
    pub target: String,
    pub cwd: String,
    pub instances: String,
    pub watch: bool,
    pub field: usize,
    pub error: Option<String>,
}

impl NewAppModal {
    pub fn new_default() -> Self {
        let cwd = std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| ".".to_string());
        Self {
            name: String::new(),
            target: String::new(),
            cwd,
            instances: "1".to_string(),
            watch: false,
            field: 0,
            error: None,
        }
    }
}

#[derive(Clone)]
pub(super) struct EnvEditModal {
    pub app_id: u32,
    pub app_name: String,
    pub key: String,
    pub value: String,
    pub restart: bool,
    pub field: usize,
    pub error: Option<String>,
}

pub(super) struct LogEntry {
    pub stream: LogStream,
    pub line: String,
}

#[derive(Clone)]
pub(super) struct Toast {
    pub message: String,
    pub is_error: bool,
    pub at: Instant,
}

pub(super) enum MonitEvent {
    AppsUpdated(Vec<AppInfo>, HostStats),
    LogRotateUpdated(LogRotateConfig, u64, usize),
    LogLine { app_id: u32, entry: LogEntry },
    Toast(String, bool),
}

pub(super) struct MonitUiState {
    pub focus: PaneFocus,
    pub tab: DetailTab,
    pub stream_filter: Option<LogStream>,
    pub log_query: String,
    pub searching_logs: bool,
    pub proc_filter: String,
    pub searching_procs: bool,
    pub log_scroll_offset: usize,
    pub inspect_scroll: u16,
    pub selected_env_idx: usize,
    pub wrap_logs: bool,
    pub show_help: bool,
    pub confirm_delete: Option<(u32, String)>,
    pub new_app: Option<NewAppModal>,
    pub env_edit: Option<EnvEditModal>,
    pub process_area: Rect,
    pub detail_area: Rect,
    pub tabs_area: Rect,
}

impl Default for MonitUiState {
    fn default() -> Self {
        Self {
            focus: PaneFocus::Processes,
            tab: DetailTab::Logs,
            stream_filter: None,
            log_query: String::new(),
            searching_logs: false,
            proc_filter: String::new(),
            searching_procs: false,
            log_scroll_offset: 0,
            inspect_scroll: 0,
            selected_env_idx: 0,
            wrap_logs: true,
            show_help: false,
            confirm_delete: None,
            new_app: None,
            env_edit: None,
            process_area: Rect::default(),
            detail_area: Rect::default(),
            tabs_area: Rect::default(),
        }
    }
}

pub(super) fn handle_modal_keys(
    code: KeyCode,
    ui_state: &mut MonitUiState,
    paths: &RpmPaths,
    tx: &mpsc::Sender<MonitEvent>,
    toast: &mut Toast,
) -> bool {
    if let Some((del_id, del_name)) = ui_state.confirm_delete.take() {
        if matches!(code, KeyCode::Char('y') | KeyCode::Char('Y')) {
            trigger_monit_action(
                paths.clone(),
                Request::Delete {
                    target: del_id.to_string(),
                },
                format!("Deleted '{}' (id {})", del_name, del_id),
                tx.clone(),
            );
        } else {
            *toast = Toast {
                message: "Delete cancelled".to_string(),
                is_error: false,
                at: Instant::now(),
            };
        }
        return true;
    }

    if ui_state.show_help {
        if matches!(
            code,
            KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter
        ) {
            ui_state.show_help = false;
        }
        return true;
    }

    if let Some(ref mut modal) = ui_state.new_app {
        match code {
            KeyCode::Esc => ui_state.new_app = None,
            KeyCode::Tab | KeyCode::Down => modal.field = (modal.field + 1) % 5,
            KeyCode::BackTab | KeyCode::Up => modal.field = (modal.field + 4) % 5,
            KeyCode::Char(' ') if modal.field == 4 => modal.watch = !modal.watch,
            KeyCode::Backspace => match modal.field {
                0 => {
                    modal.target.pop();
                }
                1 => {
                    modal.name.pop();
                }
                2 => {
                    modal.cwd.pop();
                }
                3 => {
                    modal.instances.pop();
                }
                _ => {}
            },
            KeyCode::Char(c) => match modal.field {
                0 => modal.target.push(c),
                1 => modal.name.push(c),
                2 => modal.cwd.push(c),
                3 if c.is_ascii_digit() => modal.instances.push(c),
                _ => {}
            },
            KeyCode::Enter => {
                let target = modal.target.trim().to_string();
                if target.is_empty() {
                    modal.error = Some("Command / script cannot be empty".to_string());
                    return true;
                }
                let app_name = if modal.name.trim().is_empty() {
                    derive_default_name(&target)
                } else {
                    modal.name.trim().to_string()
                };
                if let Err(err) = validate_app_name(&app_name) {
                    modal.error = Some(err);
                    return true;
                }
                let instances: u32 = modal.instances.trim().parse().unwrap_or(1).max(1);
                let cwd = if modal.cwd.trim().is_empty() {
                    None
                } else {
                    Some(PathBuf::from(modal.cwd.trim()))
                };

                let (resolved_cmd, resolved_args) =
                    resolve_script_interpreter(&target, Vec::new(), None, cwd.as_deref());
                let mut env = std::collections::BTreeMap::new();
                apply_runtime_env_defaults(&resolved_cmd, &mut env);

                let mut specs = Vec::with_capacity(instances as usize);
                for idx in 0..instances {
                    let mut spec = AppSpec::new(&app_name, &resolved_cmd);
                    spec.args = resolved_args.clone();
                    spec.cwd = cwd.clone();
                    spec.env = env.clone();
                    if instances > 1 {
                        spec.exec_mode = ExecMode::Cluster;
                        spec.env
                            .insert("NODE_APP_INSTANCE".to_string(), idx.to_string());
                        spec.env
                            .insert("RPM_INSTANCE_ID".to_string(), idx.to_string());
                    }
                    spec.instance_id = idx;
                    spec.watch = modal.watch;
                    specs.push(spec);
                }

                trigger_monit_action(
                    paths.clone(),
                    Request::Start { specs },
                    format!("Started '{}' ({} instance(s))", app_name, instances),
                    tx.clone(),
                );
                ui_state.new_app = None;
            }
            _ => {}
        }
        return true;
    }

    if let Some(ref mut modal) = ui_state.env_edit {
        match code {
            KeyCode::Esc => ui_state.env_edit = None,
            KeyCode::Tab | KeyCode::Down => modal.field = (modal.field + 1) % 3,
            KeyCode::BackTab | KeyCode::Up => modal.field = (modal.field + 2) % 3,
            KeyCode::Char(' ') if modal.field == 2 => modal.restart = !modal.restart,
            KeyCode::Backspace => match modal.field {
                0 => {
                    modal.key.pop();
                }
                1 => {
                    modal.value.pop();
                }
                _ => {}
            },
            KeyCode::Char(c) => match modal.field {
                0 => modal.key.push(c),
                1 => modal.value.push(c),
                _ => {}
            },
            KeyCode::Enter => {
                let key = modal.key.trim().to_string();
                if key.is_empty() || key.contains('=') {
                    modal.error = Some("Key must be non-empty and cannot contain '='".to_string());
                    return true;
                }
                let mut vars = std::collections::BTreeMap::new();
                vars.insert(key.clone(), modal.value.clone());
                trigger_monit_action(
                    paths.clone(),
                    Request::SetEnv {
                        target: modal.app_id.to_string(),
                        vars,
                        restart: modal.restart,
                    },
                    format!(
                        "Saved env {} for '{}' (id {})",
                        key, modal.app_name, modal.app_id
                    ),
                    tx.clone(),
                );
                ui_state.env_edit = None;
            }
            _ => {}
        }
        return true;
    }

    false
}

pub(super) fn handle_search_input(
    code: KeyCode,
    query: &mut String,
    searching: &mut bool,
    scroll_offset: &mut usize,
) {
    match code {
        KeyCode::Esc => {
            query.clear();
            *searching = false;
            *scroll_offset = 0;
        }
        KeyCode::Enter => *searching = false,
        KeyCode::Backspace => {
            query.pop();
            *scroll_offset = 0;
        }
        KeyCode::Char(ch) => {
            query.push(ch);
            *scroll_offset = 0;
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_main_key(
    code: KeyCode,
    all_apps: &[AppInfo],
    visible_apps: &[&AppInfo],
    table_state: &mut TableState,
    selected_app: Option<&AppInfo>,
    logs: &VecDeque<LogEntry>,
    ui_state: &mut MonitUiState,
    lr_cfg: &mut LogRotateConfig,
    paths: &RpmPaths,
    tx: &mpsc::Sender<MonitEvent>,
    toast: &mut Toast,
) {
    match code {
        KeyCode::Tab => {
            ui_state.focus = match ui_state.focus {
                PaneFocus::Processes => PaneFocus::Detail,
                PaneFocus::Detail => PaneFocus::Processes,
            };
        }
        KeyCode::Char('1') => {
            ui_state.tab = DetailTab::Logs;
            ui_state.focus = PaneFocus::Detail;
        }
        KeyCode::Char('2') => {
            ui_state.tab = DetailTab::Inspect;
            ui_state.focus = PaneFocus::Detail;
        }
        KeyCode::Char('3') => {
            ui_state.tab = DetailTab::LogRotate;
            ui_state.focus = PaneFocus::Detail;
        }
        KeyCode::Char(']') => ui_state.tab = ui_state.tab.next(),
        KeyCode::Char('?') => ui_state.show_help = true,
        KeyCode::Char('n') => ui_state.new_app = Some(NewAppModal::new_default()),
        KeyCode::Char('/') => {
            ui_state.tab = DetailTab::Logs;
            ui_state.focus = PaneFocus::Detail;
            ui_state.searching_logs = true;
        }
        KeyCode::Char('p') => {
            ui_state.focus = PaneFocus::Processes;
            ui_state.searching_procs = true;
        }
        KeyCode::Char('w') => {
            ui_state.wrap_logs = !ui_state.wrap_logs;
            *toast = Toast {
                message: format!(
                    "Log wrap {}",
                    if ui_state.wrap_logs {
                        "enabled"
                    } else {
                        "disabled"
                    }
                ),
                is_error: false,
                at: Instant::now(),
            };
        }
        KeyCode::Char('o') if ui_state.tab == DetailTab::Logs => {
            ui_state.stream_filter = match ui_state.stream_filter {
                Some(LogStream::Stdout) => None,
                _ => Some(LogStream::Stdout),
            };
            ui_state.log_scroll_offset = 0;
        }
        KeyCode::Char('e') if ui_state.tab == DetailTab::Logs => {
            ui_state.stream_filter = match ui_state.stream_filter {
                Some(LogStream::Stderr) => None,
                _ => Some(LogStream::Stderr),
            };
            ui_state.log_scroll_offset = 0;
        }
        KeyCode::PageUp => match ui_state.tab {
            DetailTab::Logs => {
                ui_state.log_scroll_offset = ui_state
                    .log_scroll_offset
                    .saturating_add(10)
                    .min(logs.len());
            }
            DetailTab::Inspect => {
                ui_state.inspect_scroll = ui_state.inspect_scroll.saturating_sub(5);
            }
            DetailTab::LogRotate => {}
        },
        KeyCode::PageDown => match ui_state.tab {
            DetailTab::Logs => {
                ui_state.log_scroll_offset = ui_state.log_scroll_offset.saturating_sub(10);
            }
            DetailTab::Inspect => {
                ui_state.inspect_scroll = ui_state.inspect_scroll.saturating_add(5);
            }
            DetailTab::LogRotate => {}
        },
        KeyCode::Char('G') | KeyCode::End if ui_state.tab == DetailTab::Logs => {
            ui_state.log_scroll_offset = 0;
        }
        KeyCode::Char('g') | KeyCode::Home if ui_state.tab == DetailTab::Logs => {
            ui_state.log_scroll_offset = logs.len();
        }
        KeyCode::Down | KeyCode::Char('j') => match ui_state.focus {
            PaneFocus::Processes if !visible_apps.is_empty() => {
                let next = table_state
                    .selected()
                    .map(|i| (i + 1).min(visible_apps.len() - 1))
                    .unwrap_or(0);
                table_state.select(Some(next));
            }
            PaneFocus::Detail => match ui_state.tab {
                DetailTab::Logs => {
                    ui_state.log_scroll_offset = ui_state.log_scroll_offset.saturating_sub(1);
                }
                DetailTab::Inspect => {
                    if let Some(app) = selected_app
                        && !app.spec.env.is_empty()
                    {
                        ui_state.selected_env_idx =
                            (ui_state.selected_env_idx + 1).min(app.spec.env.len() - 1);
                    }
                }
                DetailTab::LogRotate => {}
            },
            _ => {}
        },
        KeyCode::Up | KeyCode::Char('k') => match ui_state.focus {
            PaneFocus::Processes if !visible_apps.is_empty() => {
                let prev = table_state
                    .selected()
                    .map(|i| i.saturating_sub(1))
                    .unwrap_or(0);
                table_state.select(Some(prev));
            }
            PaneFocus::Detail => match ui_state.tab {
                DetailTab::Logs => {
                    ui_state.log_scroll_offset =
                        ui_state.log_scroll_offset.saturating_add(1).min(logs.len());
                }
                DetailTab::Inspect => {
                    ui_state.selected_env_idx = ui_state.selected_env_idx.saturating_sub(1);
                }
                DetailTab::LogRotate => {}
            },
            _ => {}
        },
        KeyCode::Char('r') => {
            if let Some(app) = selected_app {
                trigger_monit_action(
                    paths.clone(),
                    Request::Restart {
                        target: app.id.to_string(),
                    },
                    format!("Restarted '{}' (id {})", app.name, app.id),
                    tx.clone(),
                );
            }
        }
        KeyCode::Char('R') => {
            if let Some(app) = selected_app {
                trigger_monit_action(
                    paths.clone(),
                    Request::Reload {
                        target: app.name.clone(),
                    },
                    format!("Rolling reload '{}'", app.name),
                    tx.clone(),
                );
            }
        }
        KeyCode::Char('s') => {
            if let Some(app) = selected_app {
                let (req, label) = if app.status == AppStatus::Online {
                    (
                        Request::Stop {
                            target: app.id.to_string(),
                        },
                        format!("Stopped '{}' (id {})", app.name, app.id),
                    )
                } else {
                    (
                        Request::StartExisting {
                            target: app.id.to_string(),
                        },
                        format!("Started '{}' (id {})", app.name, app.id),
                    )
                };
                trigger_monit_action(paths.clone(), req, label, tx.clone());
            }
        }
        KeyCode::Char('+') | KeyCode::Char('=') => {
            if let Some(app) = selected_app {
                let count = all_apps.iter().filter(|a| a.name == app.name).count() as u32;
                trigger_monit_action(
                    paths.clone(),
                    Request::Scale {
                        name: app.name.clone(),
                        instances: count.saturating_add(1),
                    },
                    format!("Scaled '{}' -> {} instances", app.name, count + 1),
                    tx.clone(),
                );
            }
        }
        KeyCode::Char('-') => {
            if let Some(app) = selected_app {
                let count = all_apps.iter().filter(|a| a.name == app.name).count() as u32;
                if count > 1 {
                    trigger_monit_action(
                        paths.clone(),
                        Request::Scale {
                            name: app.name.clone(),
                            instances: count - 1,
                        },
                        format!("Scaled '{}' -> {} instances", app.name, count - 1),
                        tx.clone(),
                    );
                } else {
                    *toast = Toast {
                        message: format!("'{}' is already at 1 instance", app.name),
                        is_error: false,
                        at: Instant::now(),
                    };
                }
            }
        }
        KeyCode::Char('d') => {
            if let Some(app) = selected_app {
                ui_state.confirm_delete = Some((app.id, app.name.clone()));
            }
        }
        KeyCode::Char('f') => {
            if let Some(app) = selected_app {
                trigger_monit_action(
                    paths.clone(),
                    Request::Flush {
                        target: app.id.to_string(),
                    },
                    format!("Flushed logs for '{}'", app.name),
                    tx.clone(),
                );
            }
        }
        KeyCode::Char('a') if ui_state.tab == DetailTab::Inspect => {
            if let Some(app) = selected_app {
                ui_state.env_edit = Some(EnvEditModal {
                    app_id: app.id,
                    app_name: app.name.clone(),
                    key: String::new(),
                    value: String::new(),
                    restart: true,
                    field: 0,
                    error: None,
                });
            }
        }
        KeyCode::Char('u') | KeyCode::Enter if ui_state.tab == DetailTab::Inspect => {
            if let Some(app) = selected_app
                && let Some((k, v)) = app.spec.env.iter().nth(ui_state.selected_env_idx)
            {
                ui_state.env_edit = Some(EnvEditModal {
                    app_id: app.id,
                    app_name: app.name.clone(),
                    key: k.clone(),
                    value: v.clone(),
                    restart: true,
                    field: 1,
                    error: None,
                });
            }
        }
        KeyCode::Char('x') if ui_state.tab == DetailTab::Inspect => {
            if let Some(app) = selected_app
                && let Some((k, _)) = app.spec.env.iter().nth(ui_state.selected_env_idx)
            {
                trigger_monit_action(
                    paths.clone(),
                    Request::UnsetEnv {
                        target: app.id.to_string(),
                        keys: vec![k.clone()],
                        restart: true,
                    },
                    format!("Removed env {} from '{}' (id {})", k, app.name, app.id),
                    tx.clone(),
                );
                ui_state.selected_env_idx = ui_state.selected_env_idx.saturating_sub(1);
            }
        }
        KeyCode::Char('C') if ui_state.tab == DetailTab::Inspect => {
            if let Some(app) = selected_app {
                trigger_monit_action(
                    paths.clone(),
                    Request::ClearEnv {
                        target: app.id.to_string(),
                        restart: true,
                    },
                    format!("Cleared all env vars for '{}' (id {})", app.name, app.id),
                    tx.clone(),
                );
                ui_state.selected_env_idx = 0;
            }
        }
        KeyCode::Char('x') if ui_state.tab == DetailTab::LogRotate => {
            trigger_monit_action(
                paths.clone(),
                Request::RotateLogs {
                    target: "all".to_string(),
                },
                "Rotated all non-empty logs".to_string(),
                tx.clone(),
            );
        }
        KeyCode::Char(' ') if ui_state.tab == DetailTab::LogRotate => {
            lr_cfg.enabled = !lr_cfg.enabled;
            trigger_logrotate_update(paths, lr_cfg.clone(), tx);
        }
        KeyCode::Char('c') if ui_state.tab == DetailTab::LogRotate => {
            lr_cfg.compress = !lr_cfg.compress;
            trigger_logrotate_update(paths, lr_cfg.clone(), tx);
        }
        KeyCode::Char('m') if ui_state.tab == DetailTab::LogRotate => {
            const MB: u64 = 1024 * 1024;
            lr_cfg.max_size_bytes = match lr_cfg.max_size_bytes / MB {
                0..=5 => 10 * MB,
                6..=10 => 25 * MB,
                11..=25 => 50 * MB,
                26..=50 => 100 * MB,
                _ => 5 * MB,
            };
            trigger_logrotate_update(paths, lr_cfg.clone(), tx);
        }
        KeyCode::Char('i') if ui_state.tab == DetailTab::LogRotate => {
            lr_cfg.interval = match lr_cfg.interval {
                RotateInterval::Daily => RotateInterval::Hourly,
                RotateInterval::Hourly => RotateInterval::SizeOnly,
                RotateInterval::SizeOnly => RotateInterval::Daily,
            };
            trigger_logrotate_update(paths, lr_cfg.clone(), tx);
        }
        KeyCode::Char('b') if ui_state.tab == DetailTab::LogRotate => {
            lr_cfg.retain = match lr_cfg.retain {
                0..=2 => 3,
                3..=4 => 5,
                5..=9 => 10,
                10..=29 => 30,
                _ => 1,
            };
            trigger_logrotate_update(paths, lr_cfg.clone(), tx);
        }
        _ => {}
    }
}

pub(super) fn handle_mouse_event(
    kind: MouseEventKind,
    col: u16,
    row: u16,
    visible_apps: &[&AppInfo],
    table_state: &mut TableState,
    logs: &VecDeque<LogEntry>,
    ui_state: &mut MonitUiState,
) {
    if ui_state.show_help
        || ui_state.confirm_delete.is_some()
        || ui_state.new_app.is_some()
        || ui_state.env_edit.is_some()
    {
        return;
    }

    match kind {
        MouseEventKind::Down(MouseButton::Left) => {
            if point_in_rect(col, row, ui_state.tabs_area) {
                ui_state.focus = PaneFocus::Detail;
                let rel_x = col.saturating_sub(ui_state.tabs_area.x);
                ui_state.tab = if rel_x < 16 {
                    DetailTab::Logs
                } else if rel_x < 35 {
                    DetailTab::Inspect
                } else {
                    DetailTab::LogRotate
                };
            } else if point_in_rect(col, row, ui_state.process_area) {
                ui_state.focus = PaneFocus::Processes;
                let header_end = ui_state.process_area.y + 2;
                if row >= header_end && !visible_apps.is_empty() {
                    let clicked_row = (row - header_end) as usize + table_state.offset();
                    if clicked_row < visible_apps.len() {
                        table_state.select(Some(clicked_row));
                    }
                }
            } else if point_in_rect(col, row, ui_state.detail_area) {
                ui_state.focus = PaneFocus::Detail;
            }
        }
        MouseEventKind::ScrollUp => {
            if point_in_rect(col, row, ui_state.process_area) && !visible_apps.is_empty() {
                let prev = table_state
                    .selected()
                    .map(|i| i.saturating_sub(1))
                    .unwrap_or(0);
                table_state.select(Some(prev));
            } else if point_in_rect(col, row, ui_state.detail_area) {
                match ui_state.tab {
                    DetailTab::Logs => {
                        ui_state.log_scroll_offset =
                            ui_state.log_scroll_offset.saturating_add(3).min(logs.len());
                    }
                    DetailTab::Inspect => {
                        ui_state.inspect_scroll = ui_state.inspect_scroll.saturating_sub(2);
                    }
                    DetailTab::LogRotate => {}
                }
            }
        }
        MouseEventKind::ScrollDown => {
            if point_in_rect(col, row, ui_state.process_area) && !visible_apps.is_empty() {
                let next = table_state
                    .selected()
                    .map(|i| (i + 1).min(visible_apps.len() - 1))
                    .unwrap_or(0);
                table_state.select(Some(next));
            } else if point_in_rect(col, row, ui_state.detail_area) {
                match ui_state.tab {
                    DetailTab::Logs => {
                        ui_state.log_scroll_offset = ui_state.log_scroll_offset.saturating_sub(3);
                    }
                    DetailTab::Inspect => {
                        ui_state.inspect_scroll = ui_state.inspect_scroll.saturating_add(2);
                    }
                    DetailTab::LogRotate => {}
                }
            }
        }
        _ => {}
    }
}

fn point_in_rect(x: u16, y: u16, r: Rect) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

pub(super) fn filter_apps<'a>(apps: &'a [AppInfo], filter: &str) -> Vec<&'a AppInfo> {
    if filter.is_empty() {
        return apps.iter().collect();
    }
    let needle = filter.to_ascii_lowercase();
    apps.iter()
        .filter(|a| {
            a.name.to_ascii_lowercase().contains(&needle)
                || a.status.to_string().contains(&needle)
                || a.id.to_string() == needle
        })
        .collect()
}

pub(super) fn selected_filtered_app<'a>(
    apps: &'a [AppInfo],
    table_state: &TableState,
    filter: &str,
) -> Option<&'a AppInfo> {
    let visible = filter_apps(apps, filter);
    table_state.selected().and_then(|i| visible.get(i)).copied()
}

pub(super) fn sync_table_selection(
    apps: &[AppInfo],
    table_state: &mut TableState,
    filter: &str,
    preferred_id: Option<u32>,
) {
    let visible = filter_apps(apps, filter);
    if visible.is_empty() {
        table_state.select(None);
    } else if let Some(pid) = preferred_id {
        let idx = visible.iter().position(|a| a.id == pid).unwrap_or(0);
        table_state.select(Some(idx));
    } else {
        table_state.select(Some(0));
    }
}

fn derive_default_name(command: &str) -> String {
    let path = std::path::Path::new(command);
    let stem = match path.extension().and_then(|e| e.to_str()) {
        Some("js" | "mjs" | "cjs" | "py" | "sh" | "ts") => path.file_stem(),
        _ => path.file_name(),
    };
    let raw = stem.and_then(|s| s.to_str()).unwrap_or("app");
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_start_matches('.');
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
        "app".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}
