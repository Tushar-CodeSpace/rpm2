use std::io;

use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

use crate::ipc::{LogStream, Response};
use crate::logs::LogEvent;
use crate::supervisor::AppHandle;

use super::{DaemonContext, resolve_target_ids, send_response};

pub(crate) async fn stream_logs_to_client<W>(
    writer: &mut W,
    ctx: &DaemonContext,
    target: &str,
    lines: usize,
    follow: bool,
    stream_filter: Option<LogStream>,
) -> io::Result<()>
where
    W: AsyncWriteExt + Unpin,
{
    let handles: Vec<AppHandle> = {
        let guard = ctx.inner.lock().await;
        resolve_target_ids(&guard, target)
            .into_iter()
            .filter_map(|id| guard.apps.get(&id).cloned())
            .collect()
    };

    if handles.is_empty() {
        return send_response(
            writer,
            &Response::Error {
                message: format!("process '{}' not found", target),
            },
        )
        .await;
    }

    let receivers: Vec<_> = handles.iter().map(|h| h.subscribe_logs()).collect();

    for handle in &handles {
        let info = handle.info();
        let tail = handle.tail_logs(lines, stream_filter)?;
        for (stream, line) in tail {
            send_response(
                writer,
                &Response::LogChunk {
                    app_id: info.id,
                    app_name: info.name.clone(),
                    stream,
                    line,
                },
            )
            .await?;
        }
    }

    if !follow {
        return send_response(writer, &Response::LogEnd).await;
    }

    let (merged_tx, mut merged_rx) = mpsc::channel::<LogEvent>(512);
    let mut forwarders = Vec::with_capacity(receivers.len());

    for mut rx in receivers {
        let tx = merged_tx.clone();
        forwarders.push(tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if stream_filter.is_some_and(|f| f != ev.stream) {
                            continue;
                        }
                        if tx.send(ev).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }));
    }
    drop(merged_tx);

    let mut shutdown_rx = ctx.shutdown_rx.clone();
    loop {
        tokio::select! {
            maybe_ev = merged_rx.recv() => {
                match maybe_ev {
                    Some(ev) => {
                        let res = send_response(
                            writer,
                            &Response::LogChunk {
                                app_id: ev.app_id,
                                app_name: ev.app_name,
                                stream: ev.stream,
                                line: ev.line,
                            },
                        ).await;
                        if res.is_err() {
                            break;
                        }
                    }
                    None => {
                        let _ = send_response(writer, &Response::LogEnd).await;
                        break;
                    }
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    let _ = send_response(writer, &Response::LogEnd).await;
                    break;
                }
            }
        }
    }

    for task in forwarders {
        task.abort();
    }

    Ok(())
}
