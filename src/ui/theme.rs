use crossterm::style::Stylize;
use ratatui::style::Color;

use crate::ipc::AppStatus;

// Tokyo-Night inspired palette for the ratatui dashboard.
pub(crate) const ACCENT: Color = Color::Rgb(122, 162, 247);
pub(crate) const ACCENT_ALT: Color = Color::Rgb(187, 154, 247);
pub(crate) const CYAN: Color = Color::Rgb(125, 207, 255);
pub(crate) const GREEN: Color = Color::Rgb(158, 206, 106);
pub(crate) const YELLOW: Color = Color::Rgb(224, 175, 104);
pub(crate) const RED: Color = Color::Rgb(247, 118, 142);
pub(crate) const MUTED: Color = Color::Rgb(115, 122, 162);
pub(crate) const SURFACE: Color = Color::Rgb(36, 40, 59);
pub(crate) const TEXT: Color = Color::Rgb(192, 202, 245);

pub fn format_uptime(secs: u64) -> String {
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes == 0 {
        "0b".to_string()
    } else if b < KB {
        format!("{}b", bytes)
    } else if b < MB {
        format!("{:.1}kb", b / KB)
    } else if b < GB {
        format!("{:.1}mb", b / MB)
    } else {
        format!("{:.2}gb", b / GB)
    }
}

pub(crate) fn status_glyph(status: AppStatus) -> &'static str {
    match status {
        AppStatus::Online => "●",
        AppStatus::Stopped => "■",
        AppStatus::Errored => "✖",
        AppStatus::WaitingRestart | AppStatus::Stopping => "↻",
    }
}

pub(crate) fn print_border(widths: &[usize], left: char, mid: char, right: char) {
    let mut line = String::new();
    line.push(left);
    for (i, &w) in widths.iter().enumerate() {
        line.push_str(&"─".repeat(w + 2));
        if i + 1 < widths.len() {
            line.push(mid);
        }
    }
    line.push(right);
    println!("{}", line);
}

pub(crate) fn pad_right(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len >= width {
        text.to_string()
    } else {
        format!("{}{}", text, " ".repeat(width - len))
    }
}

pub(crate) fn colorize_status(status: AppStatus, padded: &str) -> String {
    match status {
        AppStatus::Online => padded.green().bold().to_string(),
        AppStatus::Stopped => padded.red().to_string(),
        AppStatus::Errored => padded.red().bold().to_string(),
        AppStatus::WaitingRestart | AppStatus::Stopping => padded.yellow().bold().to_string(),
    }
}
