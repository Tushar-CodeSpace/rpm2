use std::io::{IsTerminal, stdout};

use crossterm::style::Stylize;

use crate::ipc::{AppInfo, AppStatus, ExecMode, LogRotateConfig, LogRotateSummary};

use super::theme::{
    colorize_status, format_bytes, format_uptime, pad_right, print_border, status_glyph,
};

/// Prints the PM2-style rounded Unicode box-drawing process table with LogRotate summary.
pub fn print_pm2_table(apps: &[AppInfo], logrotate: Option<&LogRotateSummary>) {
    let use_color = stdout().is_terminal();

    if apps.is_empty() {
        println!("no managed processes");
        if let Some(lr) = logrotate {
            print_logrotate_summary_line(lr, use_color);
        }
        return;
    }

    let headers = [
        "id",
        "name",
        "namespace",
        "mode",
        "pid",
        "uptime",
        "↺",
        "status",
        "cpu",
        "mem",
        "logs",
        "user",
        "watching",
    ];

    let rows: Vec<[String; 13]> = apps
        .iter()
        .map(|app| {
            let status_text = format!("{} {}", status_glyph(app.status), app.status);
            let watch_text = if app.watching { "● on" } else { "○ off" };
            [
                app.id.to_string(),
                app.name.clone(),
                app.namespace.clone(),
                app.mode.to_string(),
                app.pid
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "-".to_string()),
                app.uptime_secs
                    .map(format_uptime)
                    .unwrap_or_else(|| "0s".to_string()),
                app.restarts.to_string(),
                status_text,
                format!("{:.1}%", app.cpu_percent),
                format_bytes(app.memory_bytes),
                format_bytes(app.log_bytes),
                app.user.clone(),
                watch_text.to_string(),
            ]
        })
        .collect();

    let mut widths = [0usize; 13];
    for (i, h) in headers.iter().enumerate() {
        widths[i] = h.chars().count();
    }
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }

    print_border(&widths, '╭', '┬', '╮');
    print_row_cells(&headers.map(str::to_string), &widths, None, use_color, true);
    print_border(&widths, '├', '┼', '┤');
    for (idx, row) in rows.iter().enumerate() {
        print_row_cells(row, &widths, Some(&apps[idx]), use_color, false);
    }
    print_border(&widths, '╰', '┴', '╯');

    let online = apps
        .iter()
        .filter(|a| a.status == AppStatus::Online)
        .count();
    let total_cpu: f32 = apps.iter().map(|a| a.cpu_percent).sum();
    let total_mem: u64 = apps.iter().map(|a| a.memory_bytes).sum();
    let summary = format!(
        " total: {}  |  online: {}  |  cpu: {:.1}%  |  mem: {}",
        apps.len(),
        online,
        total_cpu,
        format_bytes(total_mem)
    );
    if use_color {
        println!("{}", summary.cyan());
    } else {
        println!("{}", summary);
    }

    if let Some(lr) = logrotate {
        print_logrotate_summary_line(lr, use_color);
    }
}

fn print_logrotate_summary_line(lr: &LogRotateSummary, use_color: bool) {
    let state_label = if lr.config.enabled {
        "● on"
    } else {
        "○ off"
    };
    let gz = if lr.config.compress { " | gzip" } else { "" };
    let line = format!(
        " logrotate: {}  |  max {}  |  {}  |  retain {}{}  |  logs disk: {} ({} file(s))",
        state_label,
        format_bytes(lr.config.max_size_bytes),
        lr.config.interval,
        lr.config.retain,
        gz,
        format_bytes(lr.total_bytes),
        lr.file_count
    );
    if use_color {
        if lr.config.enabled {
            println!("{}", line.dark_grey());
        } else {
            println!("{}", line.yellow());
        }
    } else {
        println!("{}", line);
    }
}

fn print_row_cells(
    cells: &[String],
    widths: &[usize],
    app: Option<&AppInfo>,
    use_color: bool,
    is_header: bool,
) {
    let mut line = String::from("│");
    for (i, cell) in cells.iter().enumerate() {
        let padded = pad_right(cell, widths[i]);
        let styled = if !use_color {
            padded
        } else if is_header {
            padded.cyan().bold().to_string()
        } else {
            match (i, app) {
                (0, _) | (11, _) => padded.dark_grey().to_string(),
                (1, _) => padded.bold().to_string(),
                (3, Some(a)) => match a.mode {
                    ExecMode::Fork => padded.blue().to_string(),
                    ExecMode::Cluster => padded.magenta().to_string(),
                },
                (7, Some(a)) => colorize_status(a.status, &padded),
                (8, _) => padded.cyan().to_string(),
                (9, _) => padded.magenta().to_string(),
                (10, _) => padded.yellow().to_string(),
                (12, Some(a)) => {
                    if a.watching {
                        padded.green().to_string()
                    } else {
                        padded.dark_grey().to_string()
                    }
                }
                _ => padded,
            }
        };
        line.push(' ');
        line.push_str(&styled);
        line.push_str(" │");
    }
    println!("{}", line);
}

/// Prints detailed PM2-style process metadata for `rpm describe`.
pub fn print_describe(apps: &[AppInfo]) {
    let use_color = stdout().is_terminal();

    for app in apps {
        println!(" Describing process with id {} - name {}", app.id, app.name);

        let args_str = if app.spec.args.is_empty() {
            "N/A".to_string()
        } else {
            app.spec.args.join(" ")
        };
        let cwd_str = app
            .spec
            .cwd
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "N/A".to_string());
        let max_mem = app
            .spec
            .max_memory_restart
            .map(format_bytes)
            .unwrap_or_else(|| "N/A".to_string());
        let env_str = if app.spec.env.is_empty() {
            "N/A".to_string()
        } else {
            app.spec
                .env
                .iter()
                .map(|(k, v)| format!("{}={}", k, v))
                .collect::<Vec<_>>()
                .join(", ")
        };

        let pairs = [
            (
                "status",
                format!("{} {}", status_glyph(app.status), app.status),
            ),
            ("name", app.name.clone()),
            ("namespace", app.namespace.clone()),
            ("restarts", app.restarts.to_string()),
            (
                "uptime",
                app.uptime_secs
                    .map(format_uptime)
                    .unwrap_or_else(|| "0s".to_string()),
            ),
            ("script path", app.spec.command.clone()),
            ("script args", args_str),
            ("exec cwd", cwd_str),
            ("exec mode", app.mode.to_string()),
            (
                "pid",
                app.pid
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| "N/A".to_string()),
            ),
            ("cpu", format!("{:.1}%", app.cpu_percent)),
            ("memory", format_bytes(app.memory_bytes)),
            ("active log size", format_bytes(app.log_bytes)),
            (
                "watching",
                if app.watching { "enabled" } else { "disabled" }.to_string(),
            ),
            ("max memory restart", max_mem),
            ("autorestart", app.spec.autorestart.to_string()),
            ("out log path", app.out_log_path.display().to_string()),
            ("error log path", app.err_log_path.display().to_string()),
            ("env (sqlite)", env_str),
        ];

        print_kv_box(&pairs, use_color, Some(("status", app.status)));
    }
}

/// Prints per-instance environment variables in a rounded table for `rpm env`.
pub fn print_envs(apps: &[AppInfo]) {
    let use_color = stdout().is_terminal();

    for app in apps {
        println!(
            " Environment for id {} - name {} (SQLite):",
            app.id, app.name
        );
        if app.spec.env.is_empty() {
            println!("  (no custom environment variables)");
            continue;
        }

        let key_w = app
            .spec
            .env
            .keys()
            .map(|k| k.chars().count())
            .max()
            .unwrap_or(3)
            .max(3);
        let val_w = app
            .spec
            .env
            .values()
            .map(|v| v.chars().count())
            .max()
            .unwrap_or(5)
            .clamp(5, 80);

        let widths = [key_w, val_w];
        print_border(&widths, '╭', '┬', '╮');
        let hdr_k = pad_right("key", key_w);
        let hdr_v = pad_right("value", val_w);
        if use_color {
            println!("│ {} │ {} │", hdr_k.cyan().bold(), hdr_v.cyan().bold());
        } else {
            println!("│ {} │ {} │", hdr_k, hdr_v);
        }
        print_border(&widths, '├', '┼', '┤');
        for (k, v) in &app.spec.env {
            let truncated = truncate_cell(v, val_w);
            let k_cell = if use_color {
                pad_right(k, key_w).green().to_string()
            } else {
                pad_right(k, key_w)
            };
            println!("│ {} │ {} │", k_cell, pad_right(&truncated, val_w));
        }
        print_border(&widths, '╰', '┴', '╯');
    }
}

/// Prints a rounded box showing built-in LogRotate configuration and disk usage.
pub fn print_logrotate_status(config: &LogRotateConfig, total_bytes: u64, file_count: usize) {
    let use_color = stdout().is_terminal();
    println!(" rpm logrotate (built-in, active by default):");

    let pairs = [
        (
            "enabled",
            if config.enabled {
                "● true".to_string()
            } else {
                "○ false".to_string()
            },
        ),
        ("max_size", format_bytes(config.max_size_bytes)),
        ("retain", format!("{} backups per stream", config.retain)),
        ("interval", config.interval.to_string()),
        (
            "compress",
            if config.compress {
                "true (gzip)".to_string()
            } else {
                "false".to_string()
            },
        ),
        (
            "disk_usage",
            format!(
                "{} across {} file(s)",
                format_bytes(total_bytes),
                file_count
            ),
        ),
    ];

    print_kv_box(&pairs, use_color, None);
}

fn print_kv_box(pairs: &[(&str, String)], use_color: bool, status_row: Option<(&str, AppStatus)>) {
    let key_w = pairs
        .iter()
        .map(|(k, _)| k.chars().count())
        .max()
        .unwrap_or(10);
    let val_w = pairs
        .iter()
        .map(|(_, v)| v.chars().count())
        .max()
        .unwrap_or(10)
        .min(90);

    let widths = [key_w, val_w];
    print_border(&widths, '╭', '┬', '╮');
    for (k, v) in pairs {
        let truncated = truncate_cell(v, val_w);
        let display_val = match (use_color, status_row) {
            (true, Some((sk, st))) if *k == sk => {
                colorize_status(st, &pad_right(&truncated, val_w))
            }
            _ => pad_right(&truncated, val_w),
        };
        let key_cell = if use_color {
            pad_right(k, key_w).cyan().to_string()
        } else {
            pad_right(k, key_w)
        };
        println!("│ {} │ {} │", key_cell, display_val);
    }
    print_border(&widths, '╰', '┴', '╯');
}

fn truncate_cell(text: &str, max_w: usize) -> String {
    if text.chars().count() > max_w {
        let mut s: String = text.chars().take(max_w.saturating_sub(3)).collect();
        s.push_str("...");
        s
    } else {
        text.to_string()
    }
}
