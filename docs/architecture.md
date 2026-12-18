# Architecture

## Split-Brain Single Binary

A single `rpm` binary operates in two modes:

1. **CLI Client (short-lived):** Parses arguments with `clap`, pings `~/.rpm/rpm.sock` (`$RPM_HOME` overrides `~/.rpm`), auto-spawns `rpm __daemon` detached (`setsid()`, stdio to `/dev/null`) when needed for mutating/streaming commands, sends a single-line NDJSON `Request`, renders the `Response`, and exits.
2. **Daemon (`rpm __daemon`, long-lived):**
   - Creates `~/.rpm` (`0700`) and `~/.rpm/logs` (`0700`).
   - Acquires a non-blocking exclusive `flock` on `~/.rpm/rpm.lock` (`0600`) to guarantee single-instance execution.
   - Removes any stale socket and binds `~/.rpm/rpm.sock` (`0600`).
   - Opens `~/.rpm/rpm.db` (SQLite, `0600`, WAL mode, `foreign_keys = ON`) and migrates legacy `state.json` if present.
   - Resurrects all `enabled = true` apps and listens for NDJSON IPC requests until `SIGINT`, `SIGTERM`, or `rpm kill`.

## Runtime Layout (`~/.rpm/`)

| Path | Mode | Purpose |
| :--- | :--- | :--- |
| `~/.rpm/` | `0700` | Root runtime directory (`$RPM_HOME` overrides) |
| `~/.rpm/rpm.sock` | `0600` | Unix Domain Socket (NDJSON IPC) |
| `~/.rpm/rpm.lock` | `0600` | `flock` single-instance daemon lock |
| `~/.rpm/rpm.db` | `0600` | SQLite database (`apps`, `app_envs`, `meta`) |
| `~/.rpm/dump.json` | `0600` | Explicit snapshot written by `rpm save` / restored by `rpm resurrect` |
| `~/.rpm/logrotate.json` | `0600` | Global log rotation settings |
| `~/.rpm/logs/` | `0700` | Rotating `<app>-out.log` / `<app>-err.log` and `.1`..`.N` backups (`0600`) |

## Per-App Actor Supervision (`src/supervisor.rs`)

Each supervised instance runs in its own Tokio actor task communicating over `mpsc` commands and publishing state to a lock-free-across-await `RwLock<AppSnapshot>`:

- **Process Group Isolation:** `pre_exec` calls `setpgid(0, 0)` between `fork` and `exec` so the child leads its own PGID.
- **Graceful Shutdown:** Stopping an app sends `SIGTERM` to the entire process group via `killpg`, waits up to `5s`, and escalates to `SIGKILL` if the process group has not exited.
- **Restart & Backoff:** Crashes before `min_uptime_ms` increment `consecutive_failures` and back off exponentially (`1s -> 2s -> 4s -> 8s -> 16s -> 30s`), transitioning to `Errored` if `max_restarts` is exceeded.
- **Metrics & Limits:** Samples `/proc/<pid>/stat` and `/proc/<pid>/statm` across the process group every `1.5s` and restarts if `max_memory_restart` is exceeded.
- **File Watching:** Optional `notify` inotify watcher with `350ms` debounce and automatic ignore rules (`.git`, `node_modules`, `target`, `.venv`, `__pycache__`, `.rpm`, `.log`).
