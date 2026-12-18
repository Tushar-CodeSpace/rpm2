use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;

use crate::ipc::{AppSpec, LogRotateConfig, LogStream, RotateInterval};

const BROADCAST_CAPACITY: usize = 512;
const LOG_FILE_MODE: u32 = 0o600;
const TAIL_SCAN_WINDOW: u64 = 64 * 1024;

#[derive(Debug, Clone)]
pub struct LogEvent {
    pub app_id: u32,
    pub app_name: String,
    pub stream: LogStream,
    pub line: String,
}

struct RotatingFileWriter {
    path: PathBuf,
    file: File,
    current_size: u64,
    last_day_bucket: u64,
    last_hour_bucket: u64,
}

impl RotatingFileWriter {
    fn open(path: PathBuf) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = open_log_file(&path)?;
        let meta = file.metadata()?;
        let current_size = meta.len();
        let ref_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or_else(now_epoch_secs);

        Ok(Self {
            path,
            file,
            current_size,
            last_day_bucket: ref_secs / 86_400,
            last_hour_bucket: ref_secs / 3_600,
        })
    }

    fn write_line(&mut self, line: &str, cfg: &LogRotateConfig) -> io::Result<()> {
        let line_bytes = line.as_bytes();
        let incoming = (line_bytes.len() + 1) as u64;
        let now_secs = now_epoch_secs();
        let now_day = now_secs / 86_400;
        let now_hour = now_secs / 3_600;

        if cfg.enabled && self.current_size > 0 {
            let interval_due = match cfg.interval {
                RotateInterval::Daily => now_day != self.last_day_bucket,
                RotateInterval::Hourly => now_hour != self.last_hour_bucket,
                RotateInterval::SizeOnly => false,
            };
            let size_due = cfg.max_size_bytes > 0
                && self.current_size.saturating_add(incoming) > cfg.max_size_bytes;

            if interval_due || size_due {
                self.rotate(cfg)?;
            }
        }

        self.file.write_all(line_bytes)?;
        self.file.write_all(b"\n")?;
        self.file.flush()?;
        self.current_size = self.current_size.saturating_add(incoming);
        self.last_day_bucket = now_day;
        self.last_hour_bucket = now_hour;
        Ok(())
    }

    fn rotate(&mut self, cfg: &LogRotateConfig) -> io::Result<()> {
        self.file.flush()?;

        if cfg.retain > 0 {
            remove_backup_variants(&self.path, cfg.retain);

            for idx in (1..cfg.retain).rev() {
                shift_backup_variants(&self.path, idx, idx + 1);
            }

            if self.path.exists() {
                let first_backup = backup_path(&self.path, 1, false);
                fs::rename(&self.path, &first_backup)?;
                if cfg.compress {
                    let _ = compress_file_gzip(&first_backup);
                }
            }
        } else if self.path.exists() {
            fs::remove_file(&self.path)?;
        }

        self.file = open_log_file(&self.path)?;
        self.current_size = 0;
        let now_secs = now_epoch_secs();
        self.last_day_bucket = now_secs / 86_400;
        self.last_hour_bucket = now_secs / 3_600;
        Ok(())
    }

    fn flush_truncate(&mut self, retain: usize) -> io::Result<()> {
        self.file.flush()?;
        for idx in 1..=retain.max(16) {
            remove_backup_variants(&self.path, idx);
        }
        self.file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(LOG_FILE_MODE)
            .open(&self.path)?;
        self.file
            .set_permissions(fs::Permissions::from_mode(LOG_FILE_MODE))?;
        self.current_size = 0;
        let now_secs = now_epoch_secs();
        self.last_day_bucket = now_secs / 86_400;
        self.last_hour_bucket = now_secs / 3_600;
        Ok(())
    }
}

fn open_log_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(LOG_FILE_MODE)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(LOG_FILE_MODE))?;
    Ok(file)
}

fn backup_path(base: &Path, index: usize, gz: bool) -> PathBuf {
    if gz {
        PathBuf::from(format!("{}.{}.gz", base.display(), index))
    } else {
        PathBuf::from(format!("{}.{}", base.display(), index))
    }
}

fn remove_backup_variants(base: &Path, index: usize) {
    for gz in [false, true] {
        let p = backup_path(base, index, gz);
        if p.exists() {
            let _ = fs::remove_file(p);
        }
    }
}

fn shift_backup_variants(base: &Path, from: usize, to: usize) {
    for gz in [false, true] {
        let src = backup_path(base, from, gz);
        if src.exists() {
            let dst = backup_path(base, to, gz);
            let _ = fs::rename(src, dst);
        }
    }
}

fn compress_file_gzip(path: &Path) -> io::Result<()> {
    let status = Command::new("gzip").arg("-f").arg(path).status()?;
    if status.success() {
        let gz = PathBuf::from(format!("{}.gz", path.display()));
        if gz.exists() {
            let _ = fs::set_permissions(&gz, fs::Permissions::from_mode(LOG_FILE_MODE));
        }
    }
    Ok(())
}

/// Resolves stdout and stderr log paths for an `AppSpec`.
pub fn resolve_log_paths(logs_dir: &Path, spec: &AppSpec) -> (PathBuf, PathBuf) {
    let suffix = if spec.merge_logs || spec.instance_id == 0 {
        String::new()
    } else {
        format!("-{}", spec.instance_id)
    };

    let out = spec
        .out_file
        .clone()
        .unwrap_or_else(|| logs_dir.join(format!("{}{}-out.log", spec.name, suffix)));
    let err = spec
        .error_file
        .clone()
        .unwrap_or_else(|| logs_dir.join(format!("{}{}-err.log", spec.name, suffix)));
    (out, err)
}

/// Computes total bytes and file count inside the logs directory.
pub fn logs_disk_usage(logs_dir: &Path) -> io::Result<(u64, usize)> {
    let entries = match fs::read_dir(logs_dir) {
        Ok(e) => e,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(err) => return Err(err),
    };

    let mut total_bytes = 0u64;
    let mut file_count = 0usize;
    for entry in entries.flatten() {
        if let Ok(meta) = entry.metadata()
            && meta.is_file()
        {
            total_bytes = total_bytes.saturating_add(meta.len());
            file_count += 1;
        }
    }
    Ok((total_bytes, file_count))
}

/// Removes log files in `logs_dir` not present in `keep_paths`.
pub fn purge_orphan_logs(logs_dir: &Path, keep_paths: &HashSet<PathBuf>) -> io::Result<usize> {
    let entries = match fs::read_dir(logs_dir) {
        Ok(e) => e,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };

    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && !keep_paths.contains(&path) {
            fs::remove_file(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Removes log files and rotated backups matching `<app_name>-out.log*` or `<app_name>-err.log*`.
pub fn purge_named_logs(logs_dir: &Path, app_name: &str) -> io::Result<usize> {
    let entries = match fs::read_dir(logs_dir) {
        Ok(e) => e,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };

    let out_prefix = format!("{}-out.log", app_name);
    let err_prefix = format!("{}-err.log", app_name);
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if path.is_file() && (name.starts_with(&out_prefix) || name.starts_with(&err_prefix)) {
            fs::remove_file(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Manages rotating stdout/stderr log files and non-blocking live log pub/sub for one app.
pub struct AppLogger {
    app_id: u32,
    app_name: String,
    out_path: PathBuf,
    err_path: PathBuf,
    log_timestamps: bool,
    rotate_cfg: Arc<RwLock<LogRotateConfig>>,
    out: Mutex<RotatingFileWriter>,
    err: Mutex<RotatingFileWriter>,
    tx: broadcast::Sender<LogEvent>,
}

impl AppLogger {
    pub fn for_spec(
        logs_dir: &Path,
        spec: &AppSpec,
        rotate_cfg: Arc<RwLock<LogRotateConfig>>,
    ) -> io::Result<Self> {
        let (out_path, err_path) = resolve_log_paths(logs_dir, spec);
        Self::with_paths(
            spec.id,
            &spec.name,
            out_path,
            err_path,
            spec.log_timestamps,
            rotate_cfg,
        )
    }

    pub fn with_paths(
        app_id: u32,
        app_name: &str,
        out_path: PathBuf,
        err_path: PathBuf,
        log_timestamps: bool,
        rotate_cfg: Arc<RwLock<LogRotateConfig>>,
    ) -> io::Result<Self> {
        let out = RotatingFileWriter::open(out_path.clone())?;
        let err = RotatingFileWriter::open(err_path.clone())?;
        let (tx, _rx) = broadcast::channel(BROADCAST_CAPACITY);

        Ok(Self {
            app_id,
            app_name: app_name.to_string(),
            out_path,
            err_path,
            log_timestamps,
            rotate_cfg,
            out: Mutex::new(out),
            err: Mutex::new(err),
            tx,
        })
    }

    pub fn out_path(&self) -> &Path {
        &self.out_path
    }

    pub fn err_path(&self) -> &Path {
        &self.err_path
    }

    /// Writes a single log line to the rotated file and broadcasts it to live subscribers.
    pub fn write_line(&self, stream: LogStream, line: &str) -> io::Result<()> {
        let formatted = if self.log_timestamps {
            format!("{}: {}", format_utc_timestamp(), line)
        } else {
            line.to_string()
        };

        let cfg = self
            .rotate_cfg
            .read()
            .map_err(|_| io::Error::other("logrotate config lock poisoned"))?
            .clone();

        let writer = match stream {
            LogStream::Stdout => &self.out,
            LogStream::Stderr => &self.err,
        };

        {
            let mut guard = writer
                .lock()
                .map_err(|_| io::Error::other("log writer mutex poisoned"))?;
            guard.write_line(&formatted, &cfg)?;
        }

        let _ = self.tx.send(LogEvent {
            app_id: self.app_id,
            app_name: self.app_name.clone(),
            stream,
            line: formatted,
        });
        Ok(())
    }

    /// Immediately rotates non-empty stdout and stderr logs for this app.
    pub fn rotate_now(&self) -> io::Result<()> {
        let cfg = self
            .rotate_cfg
            .read()
            .map_err(|_| io::Error::other("logrotate config lock poisoned"))?
            .clone();

        {
            let mut out_guard = self
                .out
                .lock()
                .map_err(|_| io::Error::other("log writer mutex poisoned"))?;
            if out_guard.current_size > 0 {
                out_guard.rotate(&cfg)?;
            }
        }
        {
            let mut err_guard = self
                .err
                .lock()
                .map_err(|_| io::Error::other("log writer mutex poisoned"))?;
            if err_guard.current_size > 0 {
                err_guard.rotate(&cfg)?;
            }
        }
        Ok(())
    }

    pub fn flush(&self) -> io::Result<()> {
        let retain = self
            .rotate_cfg
            .read()
            .map_err(|_| io::Error::other("logrotate config lock poisoned"))?
            .retain;

        {
            let mut out_guard = self
                .out
                .lock()
                .map_err(|_| io::Error::other("log writer mutex poisoned"))?;
            out_guard.flush_truncate(retain)?;
        }

        {
            let mut err_guard = self
                .err
                .lock()
                .map_err(|_| io::Error::other("log writer mutex poisoned"))?;
            err_guard.flush_truncate(retain)?;
        }
        Ok(())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LogEvent> {
        self.tx.subscribe()
    }

    /// Reads up to the last `lines` lines from this logger's out and err files.
    pub fn tail(
        &self,
        lines: usize,
        filter: Option<LogStream>,
    ) -> io::Result<Vec<(LogStream, String)>> {
        if lines == 0 {
            return Ok(Vec::new());
        }
        let mut result = Vec::new();
        for (stream, path) in [
            (LogStream::Stdout, &self.out_path),
            (LogStream::Stderr, &self.err_path),
        ] {
            if filter.is_some_and(|f| f != stream) {
                continue;
            }
            for line in read_last_lines(path, lines)? {
                result.push((stream, line));
            }
        }
        Ok(result)
    }
}

fn read_last_lines(path: &Path, count: usize) -> io::Result<Vec<String>> {
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };

    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(Vec::new());
    }

    let mut window = TAIL_SCAN_WINDOW.min(len);
    let mut buf = Vec::new();

    loop {
        let start = len.saturating_sub(window);
        file.seek(SeekFrom::Start(start))?;
        buf.clear();
        file.read_to_end(&mut buf)?;

        let newline_count = buf.iter().filter(|&&b| b == b'\n').count();
        if start == 0 || newline_count > count {
            break;
        }
        window = window.saturating_mul(2).min(len);
    }

    let text = String::from_utf8_lossy(&buf);
    let mut collected: Vec<String> = text.lines().map(|s| s.to_string()).collect();
    if collected.len() > count {
        let drain_end = collected.len() - count;
        collected.drain(0..drain_end);
    }
    Ok(collected)
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Formats current UTC time as `YYYY-MM-DD HH:MM:SSZ` without external time crates.
fn format_utc_timestamp() -> String {
    let secs = now_epoch_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}Z",
        year, month, day, hour, min, sec
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rpm_logs_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn rotation_caps_backups_and_flush_truncates() {
        let dir = unique_temp_dir("rotate");
        let out_path = dir.join("api-out.log");
        let err_path = dir.join("api-err.log");
        let cfg = Arc::new(RwLock::new(LogRotateConfig {
            enabled: true,
            max_size_bytes: 25,
            retain: 3,
            interval: RotateInterval::SizeOnly,
            compress: false,
        }));

        let logger = AppLogger::with_paths(0, "api", out_path.clone(), err_path, false, cfg)
            .expect("create logger");

        for i in 0..12 {
            logger
                .write_line(LogStream::Stdout, &format!("line-number-{i:02}"))
                .expect("write log line");
        }

        assert!(out_path.exists());
        assert!(backup_path(&out_path, 1, false).exists());
        assert!(backup_path(&out_path, 2, false).exists());
        assert!(backup_path(&out_path, 3, false).exists());
        assert!(!backup_path(&out_path, 4, false).exists());

        let mode = fs::metadata(&out_path)
            .expect("log metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        logger.flush().expect("flush logs");
        assert_eq!(fs::metadata(&out_path).expect("meta").len(), 0);
        assert!(!backup_path(&out_path, 1, false).exists());

        fs::remove_dir_all(&dir).expect("cleanup temp dir");
    }

    #[test]
    fn broadcast_delivers_live_lines_and_tail_filters_stream() {
        let dir = unique_temp_dir("pubsub");
        let spec = AppSpec::new("worker", "node");
        let cfg = Arc::new(RwLock::new(LogRotateConfig::default()));
        let logger = AppLogger::for_spec(&dir, &spec, cfg).expect("create logger");
        let mut rx = logger.subscribe();

        logger
            .write_line(LogStream::Stdout, "booting")
            .expect("write out 1");
        logger
            .write_line(LogStream::Stdout, "ready")
            .expect("write out 2");
        logger
            .write_line(LogStream::Stderr, "warn: cache miss")
            .expect("write err 1");

        let ev1 = rx.try_recv().expect("recv 1");
        let ev2 = rx.try_recv().expect("recv 2");
        let ev3 = rx.try_recv().expect("recv 3");

        assert_eq!(ev1.line, "booting");
        assert_eq!(ev2.line, "ready");
        assert_eq!(ev3.stream, LogStream::Stderr);

        let tail = logger.tail(1, Some(LogStream::Stderr)).expect("tail err");
        assert_eq!(
            tail,
            vec![(LogStream::Stderr, "warn: cache miss".to_string())]
        );

        fs::remove_dir_all(&dir).expect("cleanup temp dir");
    }

    #[test]
    fn manual_rotate_now_creates_backup_and_reopens_empty_active() {
        let dir = unique_temp_dir("manual");
        let spec = AppSpec::new("svc", "node");
        let cfg = Arc::new(RwLock::new(LogRotateConfig::default()));
        let logger = AppLogger::for_spec(&dir, &spec, cfg).expect("create logger");

        logger
            .write_line(LogStream::Stdout, "before-rotate")
            .expect("write line");
        logger.rotate_now().expect("manual rotate");

        assert_eq!(fs::metadata(logger.out_path()).expect("meta").len(), 0);
        assert!(backup_path(logger.out_path(), 1, false).exists());

        let (total_bytes, file_count) = logs_disk_usage(&dir).expect("disk usage");
        assert!(total_bytes > 0);
        assert!(file_count >= 2);

        let removed_named = purge_named_logs(&dir, "svc").expect("purge named");
        assert!(removed_named >= 2);
        assert_eq!(logs_disk_usage(&dir).expect("empty").1, 0);

        fs::remove_dir_all(&dir).expect("cleanup temp dir");
    }
}
