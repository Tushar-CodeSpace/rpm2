use std::io::{self, IsTerminal, stdout};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command as StdCommand, Stdio};
use std::time::Duration;

use crossterm::style::Stylize;
use nix::unistd::setsid;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::{sleep, timeout};

use crate::ipc::{LogStream, Request, Response};
use crate::store::RpmPaths;

const PING_TIMEOUT: Duration = Duration::from_secs(1);
const DAEMON_START_POLLS: usize = 120;
const DAEMON_START_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Checks if the daemon is reachable via ping.
pub async fn is_daemon_running(paths: &RpmPaths) -> bool {
    ping_daemon(&paths.socket_path()).await.is_ok()
}

/// Checks if the daemon is reachable; if not, spawns `rpm __daemon` detached and waits for ping.
pub async fn ensure_daemon(paths: &RpmPaths) -> io::Result<()> {
    if ping_daemon(&paths.socket_path()).await.is_ok() {
        return Ok(());
    }

    paths.ensure_dirs()?;
    spawn_detached_daemon()?;

    for _ in 0..DAEMON_START_POLLS {
        if ping_daemon(&paths.socket_path()).await.is_ok() {
            return Ok(());
        }
        sleep(DAEMON_START_POLL_INTERVAL).await;
    }

    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "timed out waiting for rpm daemon to become ready",
    ))
}

fn spawn_detached_daemon() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = StdCommand::new(exe);
    cmd.arg("__daemon")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // SAFETY: `setsid()` is async-signal-safe and detaches the daemon into its
    // own session with no controlling terminal.
    unsafe {
        cmd.pre_exec(|| {
            setsid().map_err(io::Error::other)?;
            Ok(())
        });
    }

    let _child = cmd.spawn()?;
    Ok(())
}

async fn ping_daemon(sock_path: &Path) -> io::Result<()> {
    let fut = async {
        let stream = UnixStream::connect(sock_path).await?;
        let (read_half, mut write_half) = stream.into_split();
        write_request(&mut write_half, &Request::Ping).await?;
        let mut reader = BufReader::new(read_half);
        match read_response(&mut reader).await? {
            Some(Response::Pong) => Ok(()),
            Some(other) => Err(io::Error::other(format!(
                "unexpected ping response: {:?}",
                other
            ))),
            None => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "daemon closed connection on ping",
            )),
        }
    };

    timeout(PING_TIMEOUT, fut)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "daemon ping timed out"))?
}

/// Sends a single IPC request to the daemon (auto-spawning it if needed) and returns the response.
pub async fn send_request(paths: &RpmPaths, req: &Request) -> io::Result<Response> {
    ensure_daemon(paths).await?;
    send_request_no_spawn(paths, req).await
}

/// Sends an IPC request assuming the daemon is already running.
pub async fn send_request_no_spawn(paths: &RpmPaths, req: &Request) -> io::Result<Response> {
    let stream = UnixStream::connect(paths.socket_path()).await?;
    let (read_half, mut write_half) = stream.into_split();
    write_request(&mut write_half, req).await?;

    let mut reader = BufReader::new(read_half);
    read_response(&mut reader).await?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "daemon closed connection without responding",
        )
    })
}

/// Streams historical and optionally live logs from the daemon until LogEnd or Ctrl-C.
pub async fn stream_logs(
    paths: &RpmPaths,
    target: String,
    lines: usize,
    follow: bool,
    stream_filter: Option<LogStream>,
    raw: bool,
) -> io::Result<()> {
    ensure_daemon(paths).await?;

    let stream = UnixStream::connect(paths.socket_path()).await?;
    let (read_half, mut write_half) = stream.into_split();
    write_request(
        &mut write_half,
        &Request::Logs {
            target,
            lines,
            follow,
            stream_filter,
        },
    )
    .await?;

    let use_color = stdout().is_terminal();
    let mut reader = BufReader::new(read_half);
    loop {
        let next = if follow {
            tokio::select! {
                res = read_response(&mut reader) => res?,
                _ = tokio::signal::ctrl_c() => break,
            }
        } else {
            read_response(&mut reader).await?
        };

        match next {
            Some(Response::LogChunk {
                app_id,
                app_name,
                stream,
                line,
            }) => {
                if raw {
                    match stream {
                        LogStream::Stdout => println!("{}", line),
                        LogStream::Stderr => eprintln!("{}", line),
                    }
                } else {
                    let prefix = format!("{}|{} |", app_id, app_name);
                    let styled_prefix = if use_color {
                        match stream {
                            LogStream::Stdout => prefix.green().to_string(),
                            LogStream::Stderr => prefix.red().to_string(),
                        }
                    } else {
                        prefix
                    };
                    match stream {
                        LogStream::Stdout => println!("{} {}", styled_prefix, line),
                        LogStream::Stderr => eprintln!("{} {}", styled_prefix, line),
                    }
                }
            }
            Some(Response::LogEnd) | None => break,
            Some(Response::Error { message }) => {
                return Err(io::Error::other(message));
            }
            Some(other) => {
                return Err(io::Error::other(format!(
                    "unexpected log response: {:?}",
                    other
                )));
            }
        }
    }

    Ok(())
}

async fn write_request<W>(writer: &mut W, req: &Request) -> io::Result<()>
where
    W: AsyncWriteExt + Unpin,
{
    let mut encoded = serde_json::to_string(req)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    encoded.push('\n');
    writer.write_all(encoded.as_bytes()).await?;
    writer.flush().await
}

async fn read_response<R>(reader: &mut R) -> io::Result<Option<Response>>
where
    R: AsyncBufReadExt + Unpin,
{
    let mut line = String::new();
    let bytes = reader.read_line(&mut line).await?;
    if bytes == 0 {
        return Ok(None);
    }
    let resp = serde_json::from_str(line.trim())
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    Ok(Some(resp))
}
