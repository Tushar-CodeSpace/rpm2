mod render;
mod state;

use std::collections::{HashMap, VecDeque};
use std::io::{self, stdout};
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::widgets::TableState;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::client;
use crate::ipc::{LogRotateConfig, Request, Response};
use crate::metrics::read_host_stats;
use crate::store::RpmPaths;

use render::draw_monit_frame;
use state::{
    LogEntry, MonitEvent, MonitUiState, Toast, filter_apps, handle_main_key, handle_modal_keys,
    handle_mouse_event, handle_search_input, selected_filtered_app, sync_table_selection,
};

const MAX_MONIT_LOG_LINES: usize = 500;
const MAX_SPARKLINE_POINTS: usize = 60;

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        execute!(stdout(), EnterAlternateScreen, EnableMouseCapture)?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(stdout(), DisableMouseCapture, LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}

/// Launches the modern interactive PM2-style `monit` terminal cockpit.
pub async fn run_monit(paths: &RpmPaths) -> io::Result<()> {
    client::ensure_daemon(paths).await?;

    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let (tx, mut rx) = mpsc::channel::<MonitEvent>(512);

    let poll_paths = paths.clone();
    let poll_tx = tx.clone();
    let poll_task = tokio::spawn(async move {
        loop {
            if let Ok(Response::Apps { apps, logrotate }) =
                client::send_request(&poll_paths, &Request::List).await
            {
                let host = read_host_stats();
                if poll_tx
                    .send(MonitEvent::AppsUpdated(apps, host))
                    .await
                    .is_err()
                {
                    break;
                }
                if let Some(lr) = logrotate {
                    let _ = poll_tx
                        .send(MonitEvent::LogRotateUpdated(
                            lr.config,
                            lr.total_bytes,
                            lr.file_count,
                        ))
                        .await;
                }
            }
            tokio::time::sleep(Duration::from_millis(750)).await;
        }
    });

    let (mut apps, lr_initial) = match client::send_request(paths, &Request::List).await {
        Ok(Response::Apps { apps, logrotate }) => (apps, logrotate),
        _ => (Vec::new(), None),
    };
    let mut host_stats = read_host_stats();
    let (mut lr_cfg, mut lr_bytes, mut lr_files) = match lr_initial {
        Some(lr) => (lr.config, lr.total_bytes, lr.file_count),
        None => (LogRotateConfig::default(), 0, 0),
    };

    let mut table_state = TableState::default();
    if !apps.is_empty() {
        table_state.select(Some(0));
    }

    let mut logs: VecDeque<LogEntry> = VecDeque::with_capacity(MAX_MONIT_LOG_LINES);
    let mut cpu_history: HashMap<u32, VecDeque<u64>> = HashMap::new();
    let mut mem_history: HashMap<u32, VecDeque<u64>> = HashMap::new();
    let mut active_log_app: Option<u32> = None;
    let mut log_stream_task: Option<JoinHandle<()>> = None;
    let mut toast = Toast {
        message: "Connected (press ? for help, n to start app)".to_string(),
        is_error: false,
        at: Instant::now(),
    };
    let mut ui_state = MonitUiState::default();

    if let Some(first) = apps.first() {
        active_log_app = Some(first.id);
        log_stream_task = Some(spawn_monit_log_stream(paths.clone(), first.id, tx.clone()));
    }

    loop {
        while let Ok(ev) = rx.try_recv() {
            match ev {
                MonitEvent::AppsUpdated(new_apps, host) => {
                    host_stats = host;
                    for a in &new_apps {
                        let cpu_hist = cpu_history.entry(a.id).or_default();
                        if cpu_hist.len() >= MAX_SPARKLINE_POINTS {
                            cpu_hist.pop_front();
                        }
                        cpu_hist.push_back(a.cpu_percent.round().max(0.0) as u64);

                        let mem_hist = mem_history.entry(a.id).or_default();
                        if mem_hist.len() >= MAX_SPARKLINE_POINTS {
                            mem_hist.pop_front();
                        }
                        mem_hist.push_back(a.memory_bytes / 1024);
                    }

                    let prev_id = selected_filtered_app(&apps, &table_state, &ui_state.proc_filter)
                        .map(|a| a.id);
                    apps = new_apps;
                    sync_table_selection(&apps, &mut table_state, &ui_state.proc_filter, prev_id);

                    let now_id = selected_filtered_app(&apps, &table_state, &ui_state.proc_filter)
                        .map(|a| a.id);
                    if now_id != active_log_app {
                        switch_log_stream(
                            paths,
                            now_id,
                            &mut active_log_app,
                            &mut log_stream_task,
                            &mut logs,
                            &mut ui_state.log_scroll_offset,
                            &tx,
                        );
                    }
                }
                MonitEvent::LogRotateUpdated(cfg, bytes, files) => {
                    lr_cfg = cfg;
                    lr_bytes = bytes;
                    lr_files = files;
                }
                MonitEvent::LogLine { app_id, entry } => {
                    if Some(app_id) == active_log_app {
                        if logs.len() >= MAX_MONIT_LOG_LINES {
                            logs.pop_front();
                        }
                        logs.push_back(entry);
                    }
                }
                MonitEvent::Toast(msg, is_error) => {
                    toast = Toast {
                        message: msg,
                        is_error,
                        at: Instant::now(),
                    };
                }
            }
        }

        let visible_apps = filter_apps(&apps, &ui_state.proc_filter);
        let selected_app = table_state
            .selected()
            .and_then(|i| visible_apps.get(i))
            .copied();
        let selected_cpu_hist: Vec<u64> = selected_app
            .and_then(|a| cpu_history.get(&a.id))
            .map(|d| d.iter().copied().collect())
            .unwrap_or_default();
        let selected_mem_hist: Vec<u64> = selected_app
            .and_then(|a| mem_history.get(&a.id))
            .map(|d| d.iter().copied().collect())
            .unwrap_or_default();

        terminal.draw(|frame| {
            draw_monit_frame(
                frame,
                &apps,
                &visible_apps,
                &mut table_state,
                selected_app,
                &logs,
                &selected_cpu_hist,
                &selected_mem_hist,
                host_stats,
                &lr_cfg,
                lr_bytes,
                lr_files,
                &toast,
                &mut ui_state,
            );
        })?;

        if event::poll(Duration::from_millis(55))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        break;
                    }

                    if handle_modal_keys(key.code, &mut ui_state, paths, &tx, &mut toast) {
                        continue;
                    }

                    if ui_state.searching_logs {
                        handle_search_input(
                            key.code,
                            &mut ui_state.log_query,
                            &mut ui_state.searching_logs,
                            &mut ui_state.log_scroll_offset,
                        );
                        continue;
                    }

                    if ui_state.searching_procs {
                        let prev_id = selected_app.map(|a| a.id);
                        handle_search_input(
                            key.code,
                            &mut ui_state.proc_filter,
                            &mut ui_state.searching_procs,
                            &mut ui_state.log_scroll_offset,
                        );
                        sync_table_selection(
                            &apps,
                            &mut table_state,
                            &ui_state.proc_filter,
                            prev_id,
                        );
                        let now_id =
                            selected_filtered_app(&apps, &table_state, &ui_state.proc_filter)
                                .map(|a| a.id);
                        if now_id != active_log_app {
                            switch_log_stream(
                                paths,
                                now_id,
                                &mut active_log_app,
                                &mut log_stream_task,
                                &mut logs,
                                &mut ui_state.log_scroll_offset,
                                &tx,
                            );
                        }
                        continue;
                    }

                    if key.code == KeyCode::Char('q') {
                        break;
                    }
                    if key.code == KeyCode::Esc {
                        if !ui_state.log_query.is_empty() {
                            ui_state.log_query.clear();
                            ui_state.log_scroll_offset = 0;
                            continue;
                        }
                        if !ui_state.proc_filter.is_empty() {
                            ui_state.proc_filter.clear();
                            sync_table_selection(
                                &apps,
                                &mut table_state,
                                &ui_state.proc_filter,
                                selected_app.map(|a| a.id),
                            );
                            continue;
                        }
                        break;
                    }

                    handle_main_key(
                        key.code,
                        &apps,
                        &visible_apps,
                        &mut table_state,
                        selected_app,
                        &logs,
                        &mut ui_state,
                        &mut lr_cfg,
                        paths,
                        &tx,
                        &mut toast,
                    );
                }
                Event::Mouse(mouse) => {
                    handle_mouse_event(
                        mouse.kind,
                        mouse.column,
                        mouse.row,
                        &visible_apps,
                        &mut table_state,
                        &logs,
                        &mut ui_state,
                    );
                }
                _ => {}
            }

            let now_id =
                selected_filtered_app(&apps, &table_state, &ui_state.proc_filter).map(|a| a.id);
            if now_id != active_log_app {
                switch_log_stream(
                    paths,
                    now_id,
                    &mut active_log_app,
                    &mut log_stream_task,
                    &mut logs,
                    &mut ui_state.log_scroll_offset,
                    &tx,
                );
                ui_state.inspect_scroll = 0;
                ui_state.selected_env_idx = 0;
            }
        }
    }

    poll_task.abort();
    if let Some(t) = log_stream_task {
        t.abort();
    }
    Ok(())
}

fn switch_log_stream(
    paths: &RpmPaths,
    new_selected_id: Option<u32>,
    active_log_app: &mut Option<u32>,
    log_stream_task: &mut Option<JoinHandle<()>>,
    logs: &mut VecDeque<LogEntry>,
    log_scroll_offset: &mut usize,
    tx: &mpsc::Sender<MonitEvent>,
) {
    if let Some(t) = log_stream_task.take() {
        t.abort();
    }
    logs.clear();
    *log_scroll_offset = 0;
    *active_log_app = new_selected_id;
    if let Some(id) = *active_log_app {
        *log_stream_task = Some(spawn_monit_log_stream(paths.clone(), id, tx.clone()));
    }
}

fn trigger_logrotate_update(
    paths: &RpmPaths,
    config: LogRotateConfig,
    tx: &mpsc::Sender<MonitEvent>,
) {
    let paths = paths.clone();
    let tx = tx.clone();
    tokio::spawn(async move {
        match client::send_request(&paths, &Request::SetLogRotate { config }).await {
            Ok(Response::LogRotate {
                config,
                total_bytes,
                file_count,
            }) => {
                let _ = tx
                    .send(MonitEvent::LogRotateUpdated(
                        config,
                        total_bytes,
                        file_count,
                    ))
                    .await;
                let _ = tx
                    .send(MonitEvent::Toast(
                        "✓ Updated logrotate settings".to_string(),
                        false,
                    ))
                    .await;
            }
            Ok(Response::Error { message }) => {
                let _ = tx
                    .send(MonitEvent::Toast(format!("✖ {}", message), true))
                    .await;
            }
            Err(err) => {
                let _ = tx
                    .send(MonitEvent::Toast(format!("✖ IPC error: {}", err), true))
                    .await;
            }
            _ => {}
        }
    });
}

fn trigger_monit_action(
    paths: RpmPaths,
    req: Request,
    success_msg: String,
    tx: mpsc::Sender<MonitEvent>,
) {
    tokio::spawn(async move {
        let (msg, is_err) = match client::send_request(&paths, &req).await {
            Ok(Response::Error { message }) => (format!("✖ {}", message), true),
            Ok(_) => (format!("✓ {}", success_msg), false),
            Err(err) => (format!("✖ IPC error: {}", err), true),
        };
        let _ = tx.send(MonitEvent::Toast(msg, is_err)).await;
        if let Ok(Response::Apps { apps, logrotate }) =
            client::send_request(&paths, &Request::List).await
        {
            let host = read_host_stats();
            let _ = tx.send(MonitEvent::AppsUpdated(apps, host)).await;
            if let Some(lr) = logrotate {
                let _ = tx
                    .send(MonitEvent::LogRotateUpdated(
                        lr.config,
                        lr.total_bytes,
                        lr.file_count,
                    ))
                    .await;
            }
        }
    });
}

fn spawn_monit_log_stream(
    paths: RpmPaths,
    app_id: u32,
    tx: mpsc::Sender<MonitEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(stream) = UnixStream::connect(paths.socket_path()).await else {
            return;
        };
        let (read_half, mut write_half) = stream.into_split();
        let req = Request::Logs {
            target: app_id.to_string(),
            lines: 120,
            follow: true,
            stream_filter: None,
        };
        let Ok(mut payload) = serde_json::to_string(&req) else {
            return;
        };
        payload.push('\n');
        if write_half.write_all(payload.as_bytes()).await.is_err() {
            return;
        }
        if write_half.flush().await.is_err() {
            return;
        }

        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        loop {
            line.clear();
            let Ok(bytes) = reader.read_line(&mut line).await else {
                break;
            };
            if bytes == 0 {
                break;
            }
            let Ok(resp) = serde_json::from_str::<Response>(line.trim()) else {
                continue;
            };
            match resp {
                Response::LogChunk { stream, line, .. } => {
                    if tx
                        .send(MonitEvent::LogLine {
                            app_id,
                            entry: LogEntry { stream, line },
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Response::LogEnd | Response::Error { .. } => break,
                _ => {}
            }
        }
    })
}
