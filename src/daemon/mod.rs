mod handler;
mod log_stream;

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, RwLock};

use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Mutex, watch};
use tokio::task::JoinSet;

use crate::db::RpmDb;
use crate::ipc::{LogRotateConfig, Request, Response, validate_app_name};
use crate::logs::AppLogger;
use crate::store::{self, RpmPaths, StateFile};
use crate::supervisor::{AppHandle, spawn_supervisor};

const FILE_MODE: u32 = 0o600;

pub(crate) struct DaemonInner {
    pub db: RpmDb,
    pub state: StateFile,
    pub apps: BTreeMap<u32, AppHandle>,
}

pub(crate) struct DaemonContext {
    pub paths: RpmPaths,
    pub inner: Mutex<DaemonInner>,
    pub logrotate_cfg: Arc<RwLock<LogRotateConfig>>,
    pub shutdown_tx: watch::Sender<bool>,
    pub shutdown_rx: watch::Receiver<bool>,
}

/// Runs the long-lived daemon until SIGINT, SIGTERM, or `KillDaemon` is received.
pub async fn run_daemon(paths: &RpmPaths) -> io::Result<()> {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    let signal_tx = shutdown_tx.clone();

    tokio::spawn(async move {
        tokio::select! {
            _ = sigint.recv() => {}
            _ = sigterm.recv() => {}
        }
        let _ = signal_tx.send(true);
    });

    run_daemon_with_channel(paths, shutdown_tx, shutdown_rx).await
}

#[cfg(test)]
pub async fn run_daemon_until(
    paths: &RpmPaths,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
) -> io::Result<()> {
    run_daemon_with_channel(paths, shutdown_tx, shutdown_rx).await
}

async fn run_daemon_with_channel(
    paths: &RpmPaths,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> io::Result<()> {
    paths.ensure_dirs()?;

    let _lock_guard = acquire_lock(&paths.lock_path())?;

    let sock_path = paths.socket_path();
    if sock_path.exists() {
        fs::remove_file(&sock_path)?;
    }

    let listener = UnixListener::bind(&sock_path)?;
    fs::set_permissions(&sock_path, fs::Permissions::from_mode(FILE_MODE))?;

    let logrotate_initial: LogRotateConfig = store::load_json_or_default(&paths.logrotate_path())?;
    let logrotate_cfg = Arc::new(RwLock::new(logrotate_initial));

    let mut db = RpmDb::open(&paths.db_path())?;
    db.migrate_from_state_file_if_empty(&paths.state_path())?;

    let mut state = db.load_state()?;
    let mut apps = BTreeMap::new();

    for (&id, spec) in &state.apps {
        if let Err(reason) = validate_app_name(&spec.name) {
            eprintln!(
                "[rpm] skipping invalid app '{}' in database: {}",
                spec.name, reason
            );
            continue;
        }
        let mut normalized = spec.clone();
        normalized.id = id;
        let logger = Arc::new(AppLogger::for_spec(
            &paths.logs_dir(),
            &normalized,
            Arc::clone(&logrotate_cfg),
        )?);
        let handle = spawn_supervisor(normalized.clone(), logger, normalized.enabled);
        apps.insert(id, handle);
    }

    if let Some(&max_id) = state.apps.keys().next_back()
        && state.next_id <= max_id
    {
        state.next_id = max_id + 1;
        db.set_next_id(state.next_id)?;
    }

    let ctx = Arc::new(DaemonContext {
        paths: paths.clone(),
        inner: Mutex::new(DaemonInner { db, state, apps }),
        logrotate_cfg,
        shutdown_tx,
        shutdown_rx: shutdown_rx.clone(),
    });

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        let client_ctx = Arc::clone(&ctx);
                        tokio::spawn(async move {
                            let _ = handle_client(stream, client_ctx).await;
                        });
                    }
                    Err(err) => {
                        eprintln!("[rpm] accept error: {}", err);
                    }
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
        }
    }

    let handles: Vec<AppHandle> = {
        let guard = ctx.inner.lock().await;
        guard.apps.values().cloned().collect()
    };

    let mut stop_set = JoinSet::new();
    for handle in handles {
        stop_set.spawn(async move {
            let _ = handle.stop().await;
        });
    }
    while stop_set.join_next().await.is_some() {}

    if sock_path.exists() {
        let _ = fs::remove_file(&sock_path);
    }

    Ok(())
}

fn acquire_lock(lock_path: &Path) -> io::Result<Flock<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(FILE_MODE)
        .open(lock_path)?;
    file.set_permissions(fs::Permissions::from_mode(FILE_MODE))?;

    Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_file, errno)| {
        if errno == Errno::EWOULDBLOCK || errno == Errno::EAGAIN {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "another rpm daemon instance already holds the lock",
            )
        } else {
            io::Error::from_raw_os_error(errno as i32)
        }
    })
}

async fn handle_client(stream: UnixStream, ctx: Arc<DaemonContext>) -> io::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    loop {
        line.clear();
        let bytes = reader.read_line(&mut line).await?;
        if bytes == 0 {
            break;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: Request = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                send_response(
                    &mut write_half,
                    &Response::Error {
                        message: format!("invalid request JSON: {}", err),
                    },
                )
                .await?;
                continue;
            }
        };

        match req {
            Request::Logs {
                target,
                lines,
                follow,
                stream_filter,
            } => {
                log_stream::stream_logs_to_client(
                    &mut write_half,
                    &ctx,
                    &target,
                    lines,
                    follow,
                    stream_filter,
                )
                .await?;
            }
            other => {
                let resp = handler::dispatch_request(&ctx, other).await;
                send_response(&mut write_half, &resp).await?;
            }
        }
    }

    Ok(())
}

pub(crate) fn resolve_target_ids(inner: &DaemonInner, target: &str) -> Vec<u32> {
    if target.eq_ignore_ascii_case("all") {
        return inner.apps.keys().copied().collect();
    }
    if let Ok(id) = target.parse::<u32>()
        && inner.apps.contains_key(&id)
    {
        return vec![id];
    }
    inner
        .apps
        .iter()
        .filter(|(_id, handle)| handle.info().name == target)
        .map(|(&id, _)| id)
        .collect()
}

pub(crate) async fn send_response<W>(writer: &mut W, resp: &Response) -> io::Result<()>
where
    W: AsyncWriteExt + Unpin,
{
    let mut encoded = serde_json::to_string(resp)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    encoded.push('\n');
    writer.write_all(encoded.as_bytes()).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use crate::ipc::{AppSpec, AppStatus};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rpm_daemon_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ))
    }

    async fn roundtrip(sock_path: &Path, req: &Request) -> Response {
        let stream = UnixStream::connect(sock_path).await.expect("connect uds");
        let (read_half, mut write_half) = stream.into_split();

        let mut payload = serde_json::to_string(req).expect("serialize req");
        payload.push('\n');
        write_half
            .write_all(payload.as_bytes())
            .await
            .expect("write req");
        write_half.flush().await.expect("flush req");

        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read resp");
        serde_json::from_str(line.trim()).expect("parse resp")
    }

    #[tokio::test]
    async fn daemon_lifecycle_scale_and_resurrection() {
        let dir = unique_temp_dir("lifecycle");
        let paths = RpmPaths::from_root(&dir);

        let (tx1, rx1) = watch::channel(false);
        let tx1_task = tx1.clone();
        let daemon_paths = paths.clone();
        let daemon_task =
            tokio::spawn(async move { run_daemon_until(&daemon_paths, tx1_task, rx1).await });

        for _ in 0..40 {
            if paths.socket_path().exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let (tx_dup, rx_dup) = watch::channel(false);
        let dup_err = run_daemon_until(&paths, tx_dup, rx_dup)
            .await
            .expect_err("duplicate daemon must fail");
        assert_eq!(dup_err.kind(), io::ErrorKind::AlreadyExists);

        assert_eq!(
            roundtrip(&paths.socket_path(), &Request::Ping).await,
            Response::Pong
        );

        let mut spec = AppSpec::new("echo-svc", "/bin/sh");
        spec.args = vec!["-c".to_string(), "echo daemon-ok; sleep 30".to_string()];

        let start_resp =
            roundtrip(&paths.socket_path(), &Request::Start { specs: vec![spec] }).await;

        match start_resp {
            Response::Apps { apps, logrotate } => {
                assert_eq!(apps.len(), 1);
                assert_eq!(apps[0].id, 0);
                assert_eq!(apps[0].status, AppStatus::Online);
                assert!(logrotate.is_some());
            }
            other => panic!("unexpected start response: {:?}", other),
        }

        let scale_resp = roundtrip(
            &paths.socket_path(),
            &Request::Scale {
                name: "echo-svc".to_string(),
                instances: 2,
            },
        )
        .await;
        match scale_resp {
            Response::Apps { apps, .. } => assert_eq!(apps.len(), 2),
            other => panic!("unexpected scale response: {:?}", other),
        }

        assert!(matches!(
            roundtrip(&paths.socket_path(), &Request::Save).await,
            Response::Ok { .. }
        ));
        tx1.send(true).expect("signal graceful shutdown");

        daemon_task
            .await
            .expect("join daemon")
            .expect("clean daemon exit");
        assert!(!paths.socket_path().exists());

        let (tx2, rx2) = watch::channel(false);
        let daemon_paths2 = paths.clone();
        let daemon_task2 =
            tokio::spawn(async move { run_daemon_until(&daemon_paths2, tx2.clone(), rx2).await });

        for _ in 0..40 {
            if paths.socket_path().exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let list_resp = roundtrip(&paths.socket_path(), &Request::List).await;
        match list_resp {
            Response::Apps { apps, .. } => {
                assert_eq!(apps.len(), 2);
                assert_eq!(apps[0].status, AppStatus::Online);
                assert_eq!(apps[1].status, AppStatus::Online);
            }
            other => panic!("unexpected list response: {:?}", other),
        }

        assert!(matches!(
            roundtrip(&paths.socket_path(), &Request::KillDaemon).await,
            Response::Ok { .. }
        ));
        daemon_task2
            .await
            .expect("join daemon 2")
            .expect("clean daemon 2 exit");

        let (tx3, rx3) = watch::channel(false);
        let daemon_paths3 = paths.clone();
        let daemon_task3 =
            tokio::spawn(async move { run_daemon_until(&daemon_paths3, tx3.clone(), rx3).await });

        for _ in 0..40 {
            if paths.socket_path().exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        match roundtrip(&paths.socket_path(), &Request::List).await {
            Response::Apps { apps, .. } => assert!(apps.is_empty()),
            other => panic!("expected empty list after KillDaemon, got {:?}", other),
        }

        match roundtrip(&paths.socket_path(), &Request::Resurrect).await {
            Response::Apps { apps, .. } => assert_eq!(apps.len(), 2),
            other => panic!("unexpected resurrect response: {:?}", other),
        }

        let del_resp = roundtrip(
            &paths.socket_path(),
            &Request::Delete {
                target: "all".to_string(),
            },
        )
        .await;
        assert!(matches!(del_resp, Response::Ok { .. }));

        let _ = roundtrip(&paths.socket_path(), &Request::KillDaemon).await;
        daemon_task3
            .await
            .expect("join daemon 3")
            .expect("clean daemon 3 exit");

        fs::remove_dir_all(&dir).expect("cleanup temp dir");
    }
}
