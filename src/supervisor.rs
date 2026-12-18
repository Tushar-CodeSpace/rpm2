use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nix::sys::signal::{Signal, killpg};
use nix::unistd::{Pid, setpgid};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{interval, sleep};

use crate::ipc::{AppInfo, AppSpec, AppStatus, LogStream};
use crate::logs::{AppLogger, LogEvent};
use crate::metrics::ProcSampler;

const STOP_GRACE_PERIOD: Duration = Duration::from_secs(5);
const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const METRICS_INTERVAL: Duration = Duration::from_millis(1500);
const WATCH_DEBOUNCE: Duration = Duration::from_millis(350);
const CMD_CHANNEL_CAPACITY: usize = 32;

enum AppCommand {
    Start {
        reply: oneshot::Sender<AppInfo>,
    },
    Stop {
        reply: oneshot::Sender<AppInfo>,
    },
    Restart {
        reply: oneshot::Sender<AppInfo>,
    },
    UpdateSpec {
        spec: AppSpec,
        reply: oneshot::Sender<AppInfo>,
    },
    PatchSpec {
        spec: AppSpec,
        reply: oneshot::Sender<AppInfo>,
    },
    Delete {
        reply: oneshot::Sender<()>,
    },
}

#[derive(Clone)]
struct AppSnapshot {
    spec: AppSpec,
    status: AppStatus,
    pid: Option<u32>,
    restarts: u32,
    started_at: Option<Instant>,
    cpu_percent: f32,
    memory_bytes: u64,
    user: String,
    exit_code: Option<i32>,
    created_at_ms: u64,
    out_log_path: PathBuf,
    err_log_path: PathBuf,
}

impl AppSnapshot {
    fn to_info(&self) -> AppInfo {
        let uptime_secs = match (self.status, self.started_at) {
            (AppStatus::Online, Some(started)) => Some(started.elapsed().as_secs()),
            _ => None,
        };
        let log_bytes = std::fs::metadata(&self.out_log_path)
            .map(|m| m.len())
            .unwrap_or(0)
            .saturating_add(
                std::fs::metadata(&self.err_log_path)
                    .map(|m| m.len())
                    .unwrap_or(0),
            );
        AppInfo {
            id: self.spec.id,
            name: self.spec.name.clone(),
            namespace: self.spec.namespace.clone(),
            mode: self.spec.exec_mode,
            status: self.status,
            pid: self.pid,
            restarts: self.restarts,
            uptime_secs,
            cpu_percent: self.cpu_percent,
            memory_bytes: self.memory_bytes,
            user: self.user.clone(),
            watching: self.spec.watch,
            exit_code: self.exit_code,
            created_at_ms: self.created_at_ms,
            out_log_path: self.out_log_path.clone(),
            err_log_path: self.err_log_path.clone(),
            log_bytes,
            spec: self.spec.clone(),
        }
    }
}

/// Cloneable handle used by the daemon to control and inspect one supervised app actor.
#[derive(Clone)]
pub struct AppHandle {
    tx: mpsc::Sender<AppCommand>,
    logger: Arc<AppLogger>,
    snapshot: Arc<RwLock<AppSnapshot>>,
}

impl AppHandle {
    pub fn info(&self) -> AppInfo {
        self.snapshot
            .read()
            .expect("snapshot lock poisoned")
            .to_info()
    }

    pub fn subscribe_logs(&self) -> broadcast::Receiver<LogEvent> {
        self.logger.subscribe()
    }

    pub fn tail_logs(
        &self,
        lines: usize,
        filter: Option<LogStream>,
    ) -> io::Result<Vec<(LogStream, String)>> {
        self.logger.tail(lines, filter)
    }

    pub fn flush_logs(&self) -> io::Result<()> {
        self.logger.flush()
    }

    pub fn rotate_logs(&self) -> io::Result<()> {
        self.logger.rotate_now()
    }

    pub async fn start(&self) -> Result<AppInfo, String> {
        self.send_cmd(|reply| AppCommand::Start { reply }).await
    }

    pub async fn stop(&self) -> Result<AppInfo, String> {
        self.send_cmd(|reply| AppCommand::Stop { reply }).await
    }

    pub async fn restart(&self) -> Result<AppInfo, String> {
        self.send_cmd(|reply| AppCommand::Restart { reply }).await
    }

    pub async fn update_spec(&self, spec: AppSpec) -> Result<AppInfo, String> {
        self.send_cmd(|reply| AppCommand::UpdateSpec { spec, reply })
            .await
    }

    pub async fn patch_spec(&self, spec: AppSpec) -> Result<AppInfo, String> {
        self.send_cmd(|reply| AppCommand::PatchSpec { spec, reply })
            .await
    }

    pub async fn delete(&self) -> Result<(), String> {
        self.send_cmd(|reply| AppCommand::Delete { reply }).await
    }

    async fn send_cmd<T, F>(&self, build: F) -> Result<T, String>
    where
        F: FnOnce(oneshot::Sender<T>) -> AppCommand,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(build(reply_tx))
            .await
            .map_err(|_| "supervisor task has exited".to_string())?;
        reply_rx
            .await
            .map_err(|_| "supervisor task dropped reply".to_string())
    }
}

/// Spawns a supervisor actor task for the given `AppSpec`.
pub fn spawn_supervisor(spec: AppSpec, logger: Arc<AppLogger>, auto_start: bool) -> AppHandle {
    let (tx, rx) = mpsc::channel(CMD_CHANNEL_CAPACITY);
    let user = current_username();
    let created_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);

    let snapshot = Arc::new(RwLock::new(AppSnapshot {
        spec: spec.clone(),
        status: AppStatus::Stopped,
        pid: None,
        restarts: 0,
        started_at: None,
        cpu_percent: 0.0,
        memory_bytes: 0,
        user,
        exit_code: None,
        created_at_ms,
        out_log_path: logger.out_path().to_path_buf(),
        err_log_path: logger.err_path().to_path_buf(),
    }));

    let handle = AppHandle {
        tx,
        logger: Arc::clone(&logger),
        snapshot: Arc::clone(&snapshot),
    };

    let (watch_tx, watch_rx) = mpsc::unbounded_channel();
    let watcher = build_watcher(&spec, &watch_tx, &logger);

    let mut actor = ActorState {
        spec,
        logger,
        snapshot,
        rx,
        watch_tx,
        watch_rx,
        _watcher: watcher,
        running: None,
        backoff_until: None,
        sampler: ProcSampler::new(),
        restarts: 0,
        consecutive_failures: 0,
        last_exit_code: None,
    };

    if auto_start {
        actor.try_spawn();
    }

    tokio::spawn(run_actor(actor));
    handle
}

struct RunningChild {
    child: Child,
    pid: u32,
    started_at: Instant,
    log_tasks: Vec<JoinHandle<()>>,
}

struct ActorState {
    spec: AppSpec,
    logger: Arc<AppLogger>,
    snapshot: Arc<RwLock<AppSnapshot>>,
    rx: mpsc::Receiver<AppCommand>,
    watch_tx: mpsc::UnboundedSender<PathBuf>,
    watch_rx: mpsc::UnboundedReceiver<PathBuf>,
    _watcher: Option<RecommendedWatcher>,
    running: Option<RunningChild>,
    backoff_until: Option<tokio::time::Instant>,
    sampler: ProcSampler,
    restarts: u32,
    consecutive_failures: u32,
    last_exit_code: Option<i32>,
}

impl ActorState {
    fn publish(
        &self,
        status: AppStatus,
        pid: Option<u32>,
        started_at: Option<Instant>,
        cpu_percent: f32,
        memory_bytes: u64,
    ) {
        let mut guard = self.snapshot.write().expect("snapshot lock poisoned");
        guard.spec = self.spec.clone();
        guard.status = status;
        guard.pid = pid;
        guard.restarts = self.restarts;
        guard.started_at = started_at;
        guard.cpu_percent = cpu_percent;
        guard.memory_bytes = memory_bytes;
        guard.exit_code = self.last_exit_code;
    }

    fn update_metrics(&self, cpu_percent: f32, memory_bytes: u64) {
        let mut guard = self.snapshot.write().expect("snapshot lock poisoned");
        guard.cpu_percent = cpu_percent;
        guard.memory_bytes = memory_bytes;
    }

    fn current_info(&self) -> AppInfo {
        self.snapshot
            .read()
            .expect("snapshot lock poisoned")
            .to_info()
    }

    fn try_spawn(&mut self) {
        self.backoff_until = None;
        self.last_exit_code = None;
        self.sampler.reset();

        match spawn_child(&self.spec, &self.logger) {
            Ok(proc_handle) => {
                let pid = proc_handle.pid;
                let started_at = proc_handle.started_at;
                let initial = self.sampler.sample_group(pid);
                self.running = Some(proc_handle);
                self.publish(
                    AppStatus::Online,
                    Some(pid),
                    Some(started_at),
                    initial.cpu_percent,
                    initial.memory_bytes,
                );
            }
            Err(err) => {
                let _ = self.logger.write_line(
                    LogStream::Stderr,
                    &format!("[rpm] failed to start '{}': {}", self.spec.name, err),
                );
                self.handle_unexpected_exit(None, Duration::ZERO);
            }
        }
    }

    fn handle_unexpected_exit(&mut self, code: Option<i32>, uptime: Duration) {
        self.last_exit_code = code;
        self.sampler.reset();

        let min_uptime = Duration::from_millis(self.spec.min_uptime_ms);
        if uptime >= min_uptime {
            self.consecutive_failures = 0;
        } else {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        }

        if !self.spec.autorestart {
            let status = if code == Some(0) {
                AppStatus::Stopped
            } else {
                AppStatus::Errored
            };
            self.publish(status, None, None, 0.0, 0);
            return;
        }

        if let Some(max) = self.spec.max_restarts
            && self.consecutive_failures > max
        {
            let _ = self.logger.write_line(
                LogStream::Stderr,
                &format!(
                    "[rpm] '{}' exceeded max_restarts ({}); marking errored",
                    self.spec.name, max
                ),
            );
            self.publish(AppStatus::Errored, None, None, 0.0, 0);
            return;
        }

        let delay = if self.spec.restart_delay_ms > 0 {
            Duration::from_millis(self.spec.restart_delay_ms)
        } else if uptime >= min_uptime {
            Duration::from_millis(100)
        } else {
            let shift = self.consecutive_failures.saturating_sub(1).min(5);
            INITIAL_BACKOFF
                .saturating_mul(1u32 << shift)
                .min(MAX_BACKOFF)
        };

        let _ = self.logger.write_line(
            LogStream::Stderr,
            &format!(
                "[rpm] '{}' exited (code={:?}); restarting in {:.1}s",
                self.spec.name,
                code,
                delay.as_secs_f32()
            ),
        );

        self.backoff_until = Some(tokio::time::Instant::now() + delay);
        self.publish(AppStatus::WaitingRestart, None, None, 0.0, 0);
    }

    async fn stop_running(&mut self) {
        self.backoff_until = None;
        self.sampler.reset();
        if let Some(proc_handle) = self.running.take() {
            self.publish(
                AppStatus::Stopping,
                Some(proc_handle.pid),
                Some(proc_handle.started_at),
                0.0,
                0,
            );
            let code = terminate_process_group(proc_handle).await;
            self.last_exit_code = code;
        }
        self.publish(AppStatus::Stopped, None, None, 0.0, 0);
    }

    async fn restart_now(&mut self, reason: Option<&str>) {
        if let Some(msg) = reason {
            let _ = self.logger.write_line(LogStream::Stdout, msg);
        }
        self.spec.enabled = true;
        let was_active = self.running.is_some() || self.backoff_until.is_some();
        self.stop_running().await;
        self.consecutive_failures = 0;
        if was_active {
            self.restarts = self.restarts.saturating_add(1);
        }
        self.try_spawn();
    }

    async fn handle_command(&mut self, cmd: AppCommand) -> bool {
        match cmd {
            AppCommand::Start { reply } => {
                self.spec.enabled = true;
                if self.running.is_none() {
                    self.consecutive_failures = 0;
                    self.try_spawn();
                }
                let _ = reply.send(self.current_info());
                true
            }
            AppCommand::Stop { reply } => {
                self.spec.enabled = false;
                self.stop_running().await;
                let _ = reply.send(self.current_info());
                true
            }
            AppCommand::Restart { reply } => {
                self.restart_now(None).await;
                let _ = reply.send(self.current_info());
                true
            }
            AppCommand::UpdateSpec { spec, reply } => {
                let was_active = self.running.is_some() || self.backoff_until.is_some();
                self.stop_running().await;
                self.spec = spec;
                self._watcher = build_watcher(&self.spec, &self.watch_tx, &self.logger);
                self.consecutive_failures = 0;
                if self.spec.enabled {
                    if was_active {
                        self.restarts = self.restarts.saturating_add(1);
                    }
                    self.try_spawn();
                } else {
                    self.publish(AppStatus::Stopped, None, None, 0.0, 0);
                }
                let _ = reply.send(self.current_info());
                true
            }
            AppCommand::PatchSpec { spec, reply } => {
                self.spec = spec;
                {
                    let mut guard = self.snapshot.write().expect("snapshot lock poisoned");
                    guard.spec = self.spec.clone();
                }
                let _ = reply.send(self.current_info());
                true
            }
            AppCommand::Delete { reply } => {
                self.stop_running().await;
                self._watcher = None;
                let _ = reply.send(());
                false
            }
        }
    }
}

async fn run_actor(mut actor: ActorState) {
    let mut metrics_tick = interval(METRICS_INTERVAL);
    metrics_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        if let Some(mut proc_handle) = actor.running.take() {
            tokio::select! {
                wait_res = proc_handle.child.wait() => {
                    for task in proc_handle.log_tasks {
                        let _ = task.await;
                    }
                    let code = wait_res.ok().and_then(|status| status.code());
                    let uptime = proc_handle.started_at.elapsed();
                    actor.handle_unexpected_exit(code, uptime);
                }
                _ = metrics_tick.tick() => {
                    let m = actor.sampler.sample_group(proc_handle.pid);
                    actor.update_metrics(m.cpu_percent, m.memory_bytes);
                    actor.running = Some(proc_handle);

                    if let Some(limit) = actor.spec.max_memory_restart
                        && m.memory_bytes > limit
                    {
                        let msg = format!(
                            "[rpm] '{}' memory ({} MiB) exceeded limit ({} MiB); restarting",
                            actor.spec.name,
                            m.memory_bytes / (1024 * 1024),
                            limit / (1024 * 1024)
                        );
                        actor.restart_now(Some(&msg)).await;
                    }
                }
                Some(changed_path) = actor.watch_rx.recv() => {
                    actor.running = Some(proc_handle);
                    if actor.spec.watch {
                        sleep(WATCH_DEBOUNCE).await;
                        while actor.watch_rx.try_recv().is_ok() {}
                        let msg = format!(
                            "[rpm] '{}' file changed ({}); restarting",
                            actor.spec.name,
                            changed_path.display()
                        );
                        actor.restart_now(Some(&msg)).await;
                    }
                }
                maybe_cmd = actor.rx.recv() => {
                    actor.running = Some(proc_handle);
                    match maybe_cmd {
                        Some(cmd) => {
                            if !actor.handle_command(cmd).await {
                                break;
                            }
                        }
                        None => {
                            actor.stop_running().await;
                            break;
                        }
                    }
                }
            }
        } else if let Some(deadline) = actor.backoff_until {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {
                    actor.backoff_until = None;
                    actor.restarts = actor.restarts.saturating_add(1);
                    actor.try_spawn();
                }
                maybe_cmd = actor.rx.recv() => {
                    match maybe_cmd {
                        Some(cmd) => {
                            if !actor.handle_command(cmd).await {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            }
        } else {
            // Drain stale watch events while stopped so starting later does not immediately bounce.
            while actor.watch_rx.try_recv().is_ok() {}
            match actor.rx.recv().await {
                Some(cmd) => {
                    if !actor.handle_command(cmd).await {
                        break;
                    }
                }
                None => break,
            }
        }
    }
}

fn build_watcher(
    spec: &AppSpec,
    watch_tx: &mpsc::UnboundedSender<PathBuf>,
    logger: &Arc<AppLogger>,
) -> Option<RecommendedWatcher> {
    if !spec.watch {
        return None;
    }

    let tx = watch_tx.clone();
    let ignores = spec.ignore_watch.clone();
    let out_log = logger.out_path().to_path_buf();
    let err_log = logger.err_path().to_path_buf();

    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(event) = res else {
            return;
        };
        if !matches!(
            event.kind,
            EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
        ) {
            return;
        }
        for path in event.paths {
            if path == out_log || path == err_log {
                continue;
            }
            if should_ignore_path(&path, &ignores) {
                continue;
            }
            let _ = tx.send(path);
            break;
        }
    })
    .ok()?;

    let roots: Vec<PathBuf> = if !spec.watch_paths.is_empty() {
        spec.watch_paths.clone()
    } else if let Some(cwd) = &spec.cwd {
        vec![cwd.clone()]
    } else {
        vec![PathBuf::from(".")]
    };

    for root in roots {
        if let Err(err) = watcher.watch(&root, RecursiveMode::Recursive) {
            let _ = logger.write_line(
                LogStream::Stderr,
                &format!("[rpm] watch error on '{}': {}", root.display(), err),
            );
        }
    }

    Some(watcher)
}

fn should_ignore_path(path: &std::path::Path, custom_ignores: &[String]) -> bool {
    let text = path.to_string_lossy();
    let defaults = [
        ".git",
        "node_modules",
        "target",
        ".venv",
        "__pycache__",
        ".rpm",
        ".log",
    ];
    if defaults.iter().any(|pat| text.contains(pat)) {
        return true;
    }
    custom_ignores
        .iter()
        .any(|pat| !pat.is_empty() && text.contains(pat.as_str()))
}

fn spawn_child(spec: &AppSpec, logger: &Arc<AppLogger>) -> io::Result<RunningChild> {
    let mut cmd = Command::new(&spec.command);
    cmd.args(&spec.args)
        .envs(&spec.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Some(cwd) = &spec.cwd {
        cmd.current_dir(cwd);
    }

    // SAFETY: `setpgid(0, 0)` is async-signal-safe per POSIX.1-2008 and runs
    // between `fork` and `exec` so the child leads its own process group.
    unsafe {
        cmd.pre_exec(|| {
            setpgid(Pid::from_raw(0), Pid::from_raw(0)).map_err(io::Error::other)?;
            Ok(())
        });
    }

    let mut child = cmd.spawn()?;
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("spawned child has no PID"))?;

    let mut log_tasks = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        log_tasks.push(spawn_pipe_reader(
            stdout,
            LogStream::Stdout,
            Arc::clone(logger),
        ));
    }
    if let Some(stderr) = child.stderr.take() {
        log_tasks.push(spawn_pipe_reader(
            stderr,
            LogStream::Stderr,
            Arc::clone(logger),
        ));
    }

    Ok(RunningChild {
        child,
        pid,
        started_at: Instant::now(),
        log_tasks,
    })
}

fn spawn_pipe_reader<R>(reader: R, stream: LogStream, logger: Arc<AppLogger>) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut buf_reader = BufReader::new(reader);
        let mut raw = Vec::new();

        loop {
            raw.clear();
            match buf_reader.read_until(b'\n', &mut raw).await {
                Ok(0) => break,
                Ok(_) => {
                    while raw.last().is_some_and(|&b| b == b'\n' || b == b'\r') {
                        raw.pop();
                    }
                    let line = String::from_utf8_lossy(&raw);
                    let _ = logger.write_line(stream, &line);
                }
                Err(_) => break,
            }
        }
    })
}

async fn terminate_process_group(mut proc_handle: RunningChild) -> Option<i32> {
    let pgid = Pid::from_raw(proc_handle.pid as i32);
    let _ = killpg(pgid, Signal::SIGTERM);

    let exit_code = tokio::select! {
        wait_res = proc_handle.child.wait() => {
            wait_res.ok().and_then(|s| s.code())
        }
        _ = sleep(STOP_GRACE_PERIOD) => {
            let _ = killpg(pgid, Signal::SIGKILL);
            proc_handle.child.wait().await.ok().and_then(|s| s.code())
        }
    };

    for task in proc_handle.log_tasks {
        let _ = task.await;
    }

    exit_code
}

fn current_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "user".to_string())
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
            "rpm_sup_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ))
    }

    #[tokio::test]
    async fn start_captures_logs_and_gracefully_stops() {
        let dir = unique_temp_dir("stop");
        let mut spec = AppSpec::new("sleeper", "/bin/sh");
        spec.args = vec!["-c".to_string(), "echo hello-rpm; sleep 30".to_string()];

        let cfg = Arc::new(RwLock::new(crate::ipc::LogRotateConfig::default()));
        let logger = Arc::new(AppLogger::for_spec(&dir, &spec, cfg).expect("create logger"));
        let mut rx = logger.subscribe();
        let handle = spawn_supervisor(spec, Arc::clone(&logger), true);

        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("log timeout")
            .expect("broadcast recv");
        assert_eq!(ev.stream, LogStream::Stdout);
        assert_eq!(ev.line, "hello-rpm");

        let info = handle.info();
        assert_eq!(info.status, AppStatus::Online);
        assert!(info.pid.is_some());

        let stopped = handle.stop().await.expect("stop app");
        assert_eq!(stopped.status, AppStatus::Stopped);
        assert_eq!(stopped.pid, None);

        handle.delete().await.expect("delete app");
        std::fs::remove_dir_all(&dir).expect("cleanup temp dir");
    }

    #[tokio::test]
    async fn max_restarts_zero_marks_errored_on_crash() {
        let dir = unique_temp_dir("errored");
        let mut spec = AppSpec::new("crasher", "/bin/sh");
        spec.args = vec!["-c".to_string(), "exit 7".to_string()];
        spec.max_restarts = Some(0);

        let cfg = Arc::new(RwLock::new(crate::ipc::LogRotateConfig::default()));
        let logger = Arc::new(AppLogger::for_spec(&dir, &spec, cfg).expect("create logger"));
        let handle = spawn_supervisor(spec, Arc::clone(&logger), true);

        let mut final_info = handle.info();
        for _ in 0..40 {
            if final_info.status == AppStatus::Errored {
                break;
            }
            sleep(Duration::from_millis(25)).await;
            final_info = handle.info();
        }

        assert_eq!(final_info.status, AppStatus::Errored);
        assert_eq!(final_info.exit_code, Some(7));

        handle.delete().await.expect("delete app");
        std::fs::remove_dir_all(&dir).expect("cleanup temp dir");
    }
}
