use std::collections::VecDeque;
use std::time::Duration;

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Gauge, Paragraph, Row, Sparkline, Table, TableState,
    Tabs, Wrap,
};

use crate::ipc::{AppInfo, AppStatus, ExecMode, LogRotateConfig, LogStream};
use crate::metrics::HostStats;
use crate::ui::theme::{
    ACCENT, ACCENT_ALT, CYAN, GREEN, MUTED, RED, SURFACE, TEXT, YELLOW, format_bytes,
    format_uptime, status_glyph,
};

use super::state::{
    DetailTab, EnvEditModal, LogEntry, MonitUiState, NewAppModal, PaneFocus, Toast,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_monit_frame(
    frame: &mut ratatui::Frame<'_>,
    all_apps: &[AppInfo],
    visible_apps: &[&AppInfo],
    table_state: &mut TableState,
    selected_app: Option<&AppInfo>,
    logs: &VecDeque<LogEntry>,
    cpu_hist: &[u64],
    mem_hist: &[u64],
    host: HostStats,
    lr_cfg: &LogRotateConfig,
    lr_bytes: u64,
    lr_files: usize,
    toast: &Toast,
    ui_state: &mut MonitUiState,
) {
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(12),
            Constraint::Length(1),
        ])
        .split(frame.area());

    render_header(frame, root[0], all_apps, host, lr_cfg, toast);

    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
        .split(root[1]);

    ui_state.process_area = body[0];
    render_process_table(frame, body[0], visible_apps, table_state, ui_state);

    let right_outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(10)])
        .split(body[1]);

    ui_state.tabs_area = right_outer[0];
    ui_state.detail_area = right_outer[1];
    render_detail_tabs(frame, right_outer[0], ui_state.tab);

    match ui_state.tab {
        DetailTab::Logs => {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
                .split(right_outer[1]);

            render_logs_panel(frame, split[0], selected_app, logs, ui_state);
            render_telemetry_panel(frame, split[1], selected_app, cpu_hist, mem_hist, host);
        }
        DetailTab::Inspect => {
            render_inspect_tab(
                frame,
                right_outer[1],
                selected_app,
                ui_state.inspect_scroll,
                ui_state.selected_env_idx,
            );
        }
        DetailTab::LogRotate => {
            render_logrotate_tab(frame, right_outer[1], lr_cfg, lr_bytes, lr_files);
        }
    }

    render_footer(frame, root[2], ui_state);

    if let Some((del_id, ref del_name)) = ui_state.confirm_delete {
        render_confirm_delete_modal(frame, del_id, del_name);
    } else if let Some(ref modal) = ui_state.env_edit {
        render_env_edit_modal(frame, modal);
    } else if let Some(ref modal) = ui_state.new_app {
        render_new_app_modal(frame, modal);
    } else if ui_state.show_help {
        render_help_modal(frame);
    }
}

fn render_header(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    apps: &[AppInfo],
    host: HostStats,
    lr_cfg: &LogRotateConfig,
    toast: &Toast,
) {
    let total_cpu: f32 = apps.iter().map(|a| a.cpu_percent).sum();
    let total_mem: u64 = apps.iter().map(|a| a.memory_bytes).sum();
    let online_cnt = apps
        .iter()
        .filter(|a| a.status == AppStatus::Online)
        .count();
    let mem_pct = if host.total_mem_bytes > 0 {
        ((host.used_mem_bytes as f64 / host.total_mem_bytes as f64) * 100.0).round() as u64
    } else {
        0
    };

    let lr_badge = if lr_cfg.enabled {
        format!(
            "LR:{}/{}",
            format_bytes(lr_cfg.max_size_bytes),
            lr_cfg.interval
        )
    } else {
        "LR:off".to_string()
    };

    let toast_color = if toast.at.elapsed() > Duration::from_secs(6) {
        MUTED
    } else if toast.is_error {
        RED
    } else {
        GREEN
    };

    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            " ● RPM ",
            Style::default()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "  {}/{} online  CPU {:.1}%  RSS {}  |  RAM {}%  Load {:.2}  {}  |  ",
                online_cnt,
                apps.len(),
                total_cpu,
                format_bytes(total_mem),
                mem_pct,
                host.load_1m,
                lr_badge,
            ),
            Style::default().fg(TEXT),
        ),
        Span::styled(&toast.message, Style::default().fg(toast_color)),
    ]));
    frame.render_widget(header, area);
}

fn render_detail_tabs(frame: &mut ratatui::Frame<'_>, area: Rect, active: DetailTab) {
    let titles = [
        Line::from(" [1] Live Logs "),
        Line::from(" [2] Inspect & Env "),
        Line::from(" [3] LogRotate "),
    ];
    let tabs = Tabs::new(titles)
        .select(active.index())
        .style(Style::default().fg(MUTED))
        .highlight_style(
            Style::default()
                .fg(Color::Black)
                .bg(ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        )
        .divider(" ");
    frame.render_widget(tabs, area);
}

fn render_process_table(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    visible_apps: &[&AppInfo],
    table_state: &mut TableState,
    ui_state: &MonitUiState,
) {
    let border_style = if ui_state.focus == PaneFocus::Processes {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(MUTED)
    };

    let title = if ui_state.searching_procs {
        format!(" Processes [filter: {}█] ", ui_state.proc_filter)
    } else if !ui_state.proc_filter.is_empty() {
        format!(" Processes [filter: '{}'] ", ui_state.proc_filter)
    } else {
        format!(" Processes ({}) ", visible_apps.len())
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .title(title);

    if visible_apps.is_empty() {
        let empty = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                "No processes to display",
                Style::default().fg(MUTED).add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "Press [n] to start a new app",
                Style::default().fg(CYAN),
            )),
        ])
        .alignment(Alignment::Center)
        .block(block);
        frame.render_widget(empty, area);
        return;
    }

    let rows: Vec<Row> = visible_apps
        .iter()
        .map(|app| {
            let status_color = match app.status {
                AppStatus::Online => GREEN,
                AppStatus::Stopped | AppStatus::Errored => RED,
                AppStatus::WaitingRestart | AppStatus::Stopping => YELLOW,
            };
            let mode_short = match app.mode {
                ExecMode::Fork => "fork",
                ExecMode::Cluster => "clst",
            };
            Row::new(vec![
                Cell::from(app.id.to_string()).style(Style::default().fg(MUTED)),
                Cell::from(app.name.clone()).style(Style::default().fg(TEXT)),
                Cell::from(mode_short).style(Style::default().fg(MUTED)),
                Cell::from(format!("{} {}", status_glyph(app.status), app.status))
                    .style(Style::default().fg(status_color)),
                Cell::from(format!("{:.1}%", app.cpu_percent)).style(Style::default().fg(CYAN)),
                Cell::from(format_bytes(app.memory_bytes)).style(Style::default().fg(ACCENT_ALT)),
            ])
        })
        .collect();

    let proc_table = Table::new(
        rows,
        [
            Constraint::Length(3),
            Constraint::Min(9),
            Constraint::Length(5),
            Constraint::Length(12),
            Constraint::Length(6),
            Constraint::Length(8),
        ],
    )
    .header(
        Row::new(["id", "name", "mode", "status", "cpu", "mem"])
            .style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
    )
    .block(block)
    .row_highlight_style(Style::default().bg(SURFACE).add_modifier(Modifier::BOLD))
    .highlight_symbol("▶ ");
    frame.render_stateful_widget(proc_table, area, table_state);
}

fn render_logs_panel(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    selected_app: Option<&AppInfo>,
    logs: &VecDeque<LogEntry>,
    ui_state: &MonitUiState,
) {
    let query_lower = ui_state.log_query.to_ascii_lowercase();
    let filtered: Vec<&LogEntry> = logs
        .iter()
        .filter(|entry| {
            ui_state.stream_filter.is_none_or(|f| f == entry.stream)
                && (query_lower.is_empty()
                    || entry.line.to_ascii_lowercase().contains(&query_lower))
        })
        .collect();

    let stream_badge = match ui_state.stream_filter {
        None => "all",
        Some(LogStream::Stdout) => "out",
        Some(LogStream::Stderr) => "err",
    };
    let scroll_badge = if ui_state.log_scroll_offset > 0 {
        format!(" | PAUSED +{}", ui_state.log_scroll_offset)
    } else {
        String::new()
    };
    let search_badge = if ui_state.searching_logs {
        format!(" | /{}█", ui_state.log_query)
    } else if !ui_state.log_query.is_empty() {
        format!(" | filter:'{}' ({})", ui_state.log_query, filtered.len())
    } else {
        String::new()
    };

    let title = selected_app
        .map(|a| {
            format!(
                " Logs [{} | id {} | {}{}{}] ",
                a.name, a.id, stream_badge, scroll_badge, search_badge
            )
        })
        .unwrap_or_else(|| " Logs ".to_string());

    let border_style = if ui_state.focus == PaneFocus::Detail {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(MUTED)
    };

    let inner_height = area.height.saturating_sub(2) as usize;
    let total = filtered.len();
    let end = total.saturating_sub(ui_state.log_scroll_offset);
    let start = end.saturating_sub(inner_height);

    let log_lines: Vec<Line> = filtered[start..end]
        .iter()
        .map(|entry| {
            let prefix_style = match entry.stream {
                LogStream::Stdout => Style::default().fg(GREEN),
                LogStream::Stderr => Style::default().fg(RED),
            };
            Line::from(vec![
                Span::styled(format!("[{}] ", entry.stream), prefix_style),
                Span::styled(entry.line.clone(), Style::default().fg(TEXT)),
            ])
        })
        .collect();

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .title(title);

    let mut paragraph = Paragraph::new(log_lines).block(block);
    if ui_state.wrap_logs {
        paragraph = paragraph.wrap(Wrap { trim: false });
    }
    frame.render_widget(paragraph, area);
}

fn render_telemetry_panel(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    selected_app: Option<&AppInfo>,
    cpu_hist: &[u64],
    mem_hist: &[u64],
    host: HostStats,
) {
    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4),
            Constraint::Min(4),
            Constraint::Length(3),
        ])
        .split(area);

    let charts = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(split[0]);

    let cpu_peak = cpu_hist.iter().copied().max().unwrap_or(0);
    let cpu_title = selected_app
        .map(|a| format!(" CPU [{:.1}% | peak {}%] ", a.cpu_percent, cpu_peak))
        .unwrap_or_else(|| " CPU ".to_string());
    let cpu_spark = Sparkline::default()
        .bar_set(symbols::bar::NINE_LEVELS)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(MUTED))
                .title(cpu_title),
        )
        .data(cpu_hist)
        .style(Style::default().fg(CYAN));
    frame.render_widget(cpu_spark, charts[0]);

    let mem_peak_kb = mem_hist.iter().copied().max().unwrap_or(0);
    let mem_title = selected_app
        .map(|a| {
            format!(
                " Memory [{} | peak {}] ",
                format_bytes(a.memory_bytes),
                format_bytes(mem_peak_kb * 1024)
            )
        })
        .unwrap_or_else(|| " Memory ".to_string());
    let mem_spark = Sparkline::default()
        .bar_set(symbols::bar::NINE_LEVELS)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(MUTED))
                .title(mem_title),
        )
        .data(mem_hist)
        .style(Style::default().fg(ACCENT_ALT));
    frame.render_widget(mem_spark, charts[1]);

    let meta_lines = if let Some(app) = selected_app {
        let cmd_line = if app.spec.args.is_empty() {
            app.spec.command.clone()
        } else {
            format!("{} {}", app.spec.command, app.spec.args.join(" "))
        };
        let cwd = app
            .spec
            .cwd
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "-".to_string());
        vec![
            Line::from(format!(
                "PID: {}   Mode: {}   Restarts: {}   Uptime: {}   Logs: {}   Watch: {}",
                app.pid
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                app.mode,
                app.restarts,
                app.uptime_secs
                    .map(format_uptime)
                    .unwrap_or_else(|| "-".to_string()),
                format_bytes(app.log_bytes),
                if app.watching { "on" } else { "off" }
            )),
            Line::from(format!("CWD: {}", cwd)),
            Line::from(format!("Cmd: {}", cmd_line)),
        ]
    } else {
        vec![Line::from("No process selected")]
    };

    let meta_widget = Paragraph::new(meta_lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(MUTED))
                .title(" Quick Summary "),
        )
        .style(Style::default().fg(TEXT))
        .wrap(Wrap { trim: true });
    frame.render_widget(meta_widget, split[1]);

    let (gauge_label, ratio, gauge_color) = match selected_app.and_then(|a| {
        a.spec
            .max_memory_restart
            .map(|limit| (a.memory_bytes, limit))
    }) {
        Some((used, limit)) if limit > 0 => {
            let r = (used as f64 / limit as f64).clamp(0.0, 1.0);
            let color = if r > 0.85 { RED } else { GREEN };
            (
                format!(
                    "App Mem Limit: {} / {} ({:.0}%)",
                    format_bytes(used),
                    format_bytes(limit),
                    r * 100.0
                ),
                r,
                color,
            )
        }
        _ => {
            let r = if host.total_mem_bytes > 0 {
                (host.used_mem_bytes as f64 / host.total_mem_bytes as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (
                format!(
                    "Host Memory: {} / {} ({:.0}%)",
                    format_bytes(host.used_mem_bytes),
                    format_bytes(host.total_mem_bytes),
                    r * 100.0
                ),
                r,
                ACCENT,
            )
        }
    };

    let gauge = Gauge::default()
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(MUTED)),
        )
        .gauge_style(Style::default().fg(gauge_color))
        .ratio(ratio)
        .label(gauge_label);
    frame.render_widget(gauge, split[2]);
}

fn render_inspect_tab(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    selected_app: Option<&AppInfo>,
    scroll: u16,
    selected_env_idx: usize,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(" Inspect & SQLite Environment ([a] Add  [u] Update  [x] Del  [C] Clear) ");

    let Some(app) = selected_app else {
        frame.render_widget(
            Paragraph::new("Select a process to inspect").block(block),
            area,
        );
        return;
    };

    let mut lines = vec![
        Line::from(vec![
            Span::styled("Process      : ", Style::default().fg(CYAN)),
            Span::styled(
                format!("{} (id {}, namespace {})", app.name, app.id, app.namespace),
                Style::default().fg(TEXT).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled("Status / PID : ", Style::default().fg(CYAN)),
            Span::raw(format!(
                "{} | PID {} | Restarts {} | Exit {:?}",
                app.status,
                app.pid
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                app.restarts,
                app.exit_code
            )),
        ]),
        Line::from(vec![
            Span::styled("Command      : ", Style::default().fg(CYAN)),
            Span::raw(format!("{} {}", app.spec.command, app.spec.args.join(" "))),
        ]),
        Line::from(vec![
            Span::styled("Working Dir  : ", Style::default().fg(CYAN)),
            Span::raw(
                app.spec
                    .cwd
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "-".to_string()),
            ),
        ]),
        Line::from(vec![
            Span::styled("Supervision  : ", Style::default().fg(CYAN)),
            Span::raw(format!(
                "autorestart={} | min_uptime={}ms | delay={}ms | watch={} | max_mem={}",
                app.spec.autorestart,
                app.spec.min_uptime_ms,
                app.spec.restart_delay_ms,
                app.watching,
                app.spec
                    .max_memory_restart
                    .map(format_bytes)
                    .unwrap_or_else(|| "none".to_string()),
            )),
        ]),
        Line::from(vec![
            Span::styled("Stdout Log   : ", Style::default().fg(CYAN)),
            Span::raw(app.out_log_path.display().to_string()),
        ]),
        Line::from(vec![
            Span::styled("Stderr Log   : ", Style::default().fg(CYAN)),
            Span::raw(app.err_log_path.display().to_string()),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Environment Variables:",
            Style::default().fg(ACCENT_ALT).add_modifier(Modifier::BOLD),
        )),
    ];

    if app.spec.env.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (none configured — press [a] to add an env var)",
            Style::default().fg(MUTED),
        )));
    } else {
        let clamped = selected_env_idx.min(app.spec.env.len() - 1);
        for (idx, (k, v)) in app.spec.env.iter().enumerate() {
            let is_sel = idx == clamped;
            let marker = if is_sel { "▶ " } else { "  " };
            let line_style = if is_sel {
                Style::default().bg(SURFACE).add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            lines.push(
                Line::from(vec![
                    Span::styled(marker, Style::default().fg(CYAN)),
                    Span::styled(format!("{} = ", k), Style::default().fg(GREEN)),
                    Span::styled(v.clone(), Style::default().fg(TEXT)),
                ])
                .style(line_style),
            );
        }
    }

    let paragraph = Paragraph::new(lines)
        .block(block)
        .scroll((scroll, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, area);
}

fn render_logrotate_tab(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    cfg: &LogRotateConfig,
    total_bytes: u64,
    file_count: usize,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(" Built-in LogRotate Settings ");

    let enabled_badge = if cfg.enabled {
        Span::styled(
            "ENABLED",
            Style::default().fg(GREEN).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            "DISABLED",
            Style::default().fg(RED).add_modifier(Modifier::BOLD),
        )
    };
    let compress_badge = if cfg.compress {
        Span::styled("ON (gzip)", Style::default().fg(GREEN))
    } else {
        Span::styled("OFF", Style::default().fg(MUTED))
    };

    let lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled("  Status          : ", Style::default().fg(CYAN)),
            enabled_badge,
            Span::styled("   [Space] toggle", Style::default().fg(MUTED)),
        ]),
        Line::from(vec![
            Span::styled("  Max File Size   : ", Style::default().fg(CYAN)),
            Span::styled(
                format!("{:<10}", format_bytes(cfg.max_size_bytes)),
                Style::default().fg(TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "   [m] cycle (5M/10M/25M/50M/100M)",
                Style::default().fg(MUTED),
            ),
        ]),
        Line::from(vec![
            Span::styled("  Retain Backups  : ", Style::default().fg(CYAN)),
            Span::styled(
                format!("{:<10}", cfg.retain),
                Style::default().fg(TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::styled("   [b] cycle (1/3/5/10/30)", Style::default().fg(MUTED)),
        ]),
        Line::from(vec![
            Span::styled("  Interval        : ", Style::default().fg(CYAN)),
            Span::styled(
                format!("{:<10}", cfg.interval),
                Style::default().fg(TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "   [i] cycle (daily/hourly/size-only)",
                Style::default().fg(MUTED),
            ),
        ]),
        Line::from(vec![
            Span::styled("  Compression     : ", Style::default().fg(CYAN)),
            compress_badge,
            Span::styled("   [c] toggle gzip", Style::default().fg(MUTED)),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("  Logs Disk Usage : ", Style::default().fg(CYAN)),
            Span::styled(
                format!(
                    "{} across {} file(s)",
                    format_bytes(total_bytes),
                    file_count
                ),
                Style::default().fg(ACCENT_ALT).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "  Press [x] to rotate all non-empty logs immediately",
            Style::default().fg(YELLOW),
        )),
    ];

    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn render_footer(frame: &mut ratatui::Frame<'_>, area: Rect, ui_state: &MonitUiState) {
    let text = if ui_state.searching_logs || ui_state.searching_procs {
        " [Enter] Lock Filter   [Backspace] Erase   [Esc] Clear & Cancel "
    } else if ui_state.tab == DetailTab::Inspect {
        " [1-3] Tabs   [Tab] Focus   [↑/↓] Select Env   [a] Add Env   [u/Enter] Update Env   [x] Delete Env   [C] Clear Envs   [?] Help   [q] Quit "
    } else if ui_state.tab == DetailTab::LogRotate {
        " [1-3] Tabs   [Space] Enable   [m] MaxSize   [b] Retain   [i] Interval   [c] Gzip   [x] Rotate Now   [?] Help   [q] Quit "
    } else {
        " [n] New App   [p] Filter Apps   [/] Filter Logs   [r/R] Restart/Reload   [s] Stop/Start   [+/-] Scale   [d] Del   [1-3] Tabs   [?] Help   [q] Quit "
    };

    let footer = Paragraph::new(Line::from(Span::styled(
        text,
        Style::default().fg(TEXT).bg(SURFACE),
    )));
    frame.render_widget(footer, area);
}

fn render_new_app_modal(frame: &mut ratatui::Frame<'_>, modal: &NewAppModal) {
    let popup = centered_rect(68, 52, frame.area());
    frame.render_widget(Clear, popup);

    let field_style = |idx: usize| {
        if modal.field == idx {
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(TEXT)
        }
    };
    let cursor = |idx: usize| if modal.field == idx { "█" } else { "" };

    let mut lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled("  Command / Script : ", Style::default().fg(MUTED)),
            Span::styled(format!("{}{}", modal.target, cursor(0)), field_style(0)),
        ]),
        Line::from(vec![
            Span::styled("  App Name (opt)   : ", Style::default().fg(MUTED)),
            Span::styled(format!("{}{}", modal.name, cursor(1)), field_style(1)),
        ]),
        Line::from(vec![
            Span::styled("  Working Dir      : ", Style::default().fg(MUTED)),
            Span::styled(format!("{}{}", modal.cwd, cursor(2)), field_style(2)),
        ]),
        Line::from(vec![
            Span::styled("  Instances        : ", Style::default().fg(MUTED)),
            Span::styled(format!("{}{}", modal.instances, cursor(3)), field_style(3)),
        ]),
        Line::from(vec![
            Span::styled("  File Watch       : ", Style::default().fg(MUTED)),
            Span::styled(
                format!(
                    "[{}] (Space to toggle)",
                    if modal.watch { "x" } else { " " }
                ),
                field_style(4),
            ),
        ]),
        Line::from(""),
    ];

    if let Some(ref err) = modal.error {
        lines.push(Line::from(Span::styled(
            format!("  Error: {}", err),
            Style::default().fg(RED),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "  [Tab/↑/↓] Switch Field   [Enter] Start Process   [Esc] Cancel",
            Style::default().fg(YELLOW),
        )));
    }

    let modal_widget = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ACCENT))
            .title(" Start New Process "),
    );
    frame.render_widget(modal_widget, popup);
}

fn render_env_edit_modal(frame: &mut ratatui::Frame<'_>, modal: &EnvEditModal) {
    let popup = centered_rect(64, 42, frame.area());
    frame.render_widget(Clear, popup);

    let field_style = |idx: usize| {
        if modal.field == idx {
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(TEXT)
        }
    };
    let cursor = |idx: usize| if modal.field == idx { "█" } else { "" };

    let mut lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled("  Target Instance : ", Style::default().fg(MUTED)),
            Span::styled(
                format!("{} (id {})", modal.app_name, modal.app_id),
                Style::default().fg(ACCENT_ALT).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("  Key             : ", Style::default().fg(MUTED)),
            Span::styled(format!("{}{}", modal.key, cursor(0)), field_style(0)),
        ]),
        Line::from(vec![
            Span::styled("  Value           : ", Style::default().fg(MUTED)),
            Span::styled(format!("{}{}", modal.value, cursor(1)), field_style(1)),
        ]),
        Line::from(vec![
            Span::styled("  Restart App     : ", Style::default().fg(MUTED)),
            Span::styled(
                format!(
                    "[{}] (Space to toggle)",
                    if modal.restart { "x" } else { " " }
                ),
                field_style(2),
            ),
        ]),
        Line::from(""),
    ];

    if let Some(ref err) = modal.error {
        lines.push(Line::from(Span::styled(
            format!("  Error: {}", err),
            Style::default().fg(RED),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            "  [Tab/↑/↓] Switch Field   [Enter] Save to SQLite   [Esc] Cancel",
            Style::default().fg(YELLOW),
        )));
    }

    let widget = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ACCENT))
            .title(" Edit Instance Environment (SQLite) "),
    );
    frame.render_widget(widget, popup);
}

fn render_confirm_delete_modal(frame: &mut ratatui::Frame<'_>, id: u32, name: &str) {
    let popup = centered_rect(50, 22, frame.area());
    frame.render_widget(Clear, popup);
    let modal = Paragraph::new(vec![
        Line::from(""),
        Line::from(format!("Delete process '{}' (id {})?", name, id)),
        Line::from(""),
        Line::from(Span::styled(
            "Press [y] to confirm, any other key to cancel",
            Style::default().fg(YELLOW),
        )),
    ])
    .alignment(Alignment::Center)
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(RED))
            .title(" Confirm Delete "),
    );
    frame.render_widget(modal, popup);
}

fn render_help_modal(frame: &mut ratatui::Frame<'_>) {
    let popup = centered_rect(68, 70, frame.area());
    frame.render_widget(Clear, popup);
    let lines = vec![
        Line::from(Span::styled(
            "Navigation & Mouse:",
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Click / Wheel   Click rows, tabs, or scroll panels directly"),
        Line::from("  Tab / 1-3       Switch focus or jump to Logs / Inspect / LogRotate"),
        Line::from("  ↑/↓ or j/k      Select process (or scroll focused detail pane)"),
        Line::from("  PgUp / PgDn     Scroll logs or inspect output"),
        Line::from("  g / G           Jump to top / snap back to live tail"),
        Line::from(""),
        Line::from(Span::styled(
            "Process Management:",
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        )),
        Line::from("  n               Open Start New Process modal"),
        Line::from("  p               Filter process list by name/status"),
        Line::from("  r / R           Restart selected / Rolling reload app group"),
        Line::from("  s               Stop or Start selected process"),
        Line::from("  + / -           Scale app instances up or down"),
        Line::from("  d               Delete selected process (with confirmation)"),
        Line::from(""),
        Line::from(Span::styled(
            "Logs, SQLite Envs & LogRotate:",
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        )),
        Line::from("  /               Live-filter log lines (Esc clears)"),
        Line::from("  o / e / w / f   Stdout only / Stderr only / Wrap / Flush logs"),
        Line::from("  a / u / x / C   Add / Update / Delete / Clear SQLite env vars (Tab 2)"),
        Line::from("  Space/m/b/i/c/x Edit LogRotate settings or rotate now (Tab 3)"),
    ];
    let help = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(ACCENT))
            .title(" RPM Monit Help (press ? or Esc to close) "),
    );
    frame.render_widget(help, popup);
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::AppSpec;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;
    use std::time::Instant;

    #[test]
    fn monit_all_tabs_and_modals_render_cleanly() {
        let mut spec = AppSpec::new("api", "/usr/bin/python3");
        spec.args = vec![
            "-m".to_string(),
            "http.server".to_string(),
            "8002".to_string(),
        ];
        spec.max_memory_restart = Some(128 * 1024 * 1024);
        spec.env.insert("PORT".to_string(), "8002".to_string());

        let app = AppInfo {
            id: 0,
            name: "api".to_string(),
            namespace: "default".to_string(),
            mode: ExecMode::Fork,
            status: AppStatus::Online,
            pid: Some(12345),
            restarts: 1,
            uptime_secs: Some(42),
            cpu_percent: 2.5,
            memory_bytes: 12 * 1024 * 1024,
            user: "nido".to_string(),
            watching: true,
            exit_code: None,
            created_at_ms: 0,
            out_log_path: PathBuf::from("/tmp/api-out.log"),
            err_log_path: PathBuf::from("/tmp/api-err.log"),
            log_bytes: 2048,
            spec,
        };

        let apps = vec![app];
        let visible: Vec<&AppInfo> = apps.iter().collect();
        let mut table_state = TableState::default();
        table_state.select(Some(0));

        let mut logs = VecDeque::new();
        logs.push_back(LogEntry {
            stream: LogStream::Stdout,
            line: "Serving HTTP on 0.0.0.0 port 8002".to_string(),
        });

        let cpu_hist = vec![1, 2, 3, 2];
        let mem_hist = vec![10_000, 12_000, 12_288];
        let host = HostStats {
            total_mem_bytes: 8 * 1024 * 1024 * 1024,
            used_mem_bytes: 2 * 1024 * 1024 * 1024,
            load_1m: 0.42,
            load_5m: 0.35,
            load_15m: 0.28,
        };
        let lr_cfg = LogRotateConfig::default();
        let toast = Toast {
            message: "Ready".to_string(),
            is_error: false,
            at: Instant::now(),
        };

        let backend = TestBackend::new(130, 38);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        let mut ui_state = MonitUiState::default();

        for tab in [DetailTab::Logs, DetailTab::Inspect, DetailTab::LogRotate] {
            ui_state.tab = tab;
            terminal
                .draw(|f| {
                    draw_monit_frame(
                        f,
                        &apps,
                        &visible,
                        &mut table_state,
                        visible.first().copied(),
                        &logs,
                        &cpu_hist,
                        &mem_hist,
                        host,
                        &lr_cfg,
                        4096,
                        2,
                        &toast,
                        &mut ui_state,
                    );
                })
                .expect("draw tab");
        }

        ui_state.new_app = Some(NewAppModal::new_default());
        terminal
            .draw(|f| {
                draw_monit_frame(
                    f,
                    &apps,
                    &visible,
                    &mut table_state,
                    visible.first().copied(),
                    &logs,
                    &cpu_hist,
                    &mem_hist,
                    host,
                    &lr_cfg,
                    4096,
                    2,
                    &toast,
                    &mut ui_state,
                );
            })
            .expect("draw new app modal");

        ui_state.new_app = None;
        ui_state.env_edit = Some(EnvEditModal {
            app_id: 0,
            app_name: "api".to_string(),
            key: "PORT".to_string(),
            value: "8002".to_string(),
            restart: true,
            field: 1,
            error: None,
        });
        terminal
            .draw(|f| {
                draw_monit_frame(
                    f,
                    &apps,
                    &visible,
                    &mut table_state,
                    visible.first().copied(),
                    &logs,
                    &cpu_hist,
                    &mem_hist,
                    host,
                    &lr_cfg,
                    4096,
                    2,
                    &toast,
                    &mut ui_state,
                );
            })
            .expect("draw env edit modal");

        ui_state.env_edit = None;
        ui_state.show_help = true;
        terminal
            .draw(|f| {
                draw_monit_frame(
                    f,
                    &apps,
                    &visible,
                    &mut table_state,
                    visible.first().copied(),
                    &logs,
                    &cpu_hist,
                    &mem_hist,
                    host,
                    &lr_cfg,
                    4096,
                    2,
                    &toast,
                    &mut ui_state,
                );
            })
            .expect("draw help modal");

        ui_state.show_help = false;
        ui_state.confirm_delete = Some((0, "api".to_string()));
        terminal
            .draw(|f| {
                draw_monit_frame(
                    f,
                    &apps,
                    &visible,
                    &mut table_state,
                    visible.first().copied(),
                    &logs,
                    &cpu_hist,
                    &mem_hist,
                    host,
                    &lr_cfg,
                    4096,
                    2,
                    &toast,
                    &mut ui_state,
                );
            })
            .expect("draw delete modal");
    }
}
