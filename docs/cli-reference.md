# CLI Reference

## Process Lifecycle

| Command | Aliases | Description |
| :--- | :--- | :--- |
| `rpm start <target> [options]` | — | Start a binary, `.js`/`.py`/`.sh` script, ecosystem file, or stopped process ID/name |
| `rpm stop <target>` | — | Gracefully stop matching process(es) (`id`, `name`, ecosystem file, or `all`) |
| `rpm restart <target>` | — | Restart matching process(es) concurrently |
| `rpm reload <target>` | — | Sequential rolling restart across matching instances (`--env`, `--only` supported for files) |
| `rpm scale <name> <N>` | — | Scale an app up or down to `N` instances (`RPM_INSTANCE_ID` / `NODE_APP_INSTANCE` injected) |
| `rpm delete <target>` | `del`, `rm` | Stop and remove matching process(es) from SQLite |

### `rpm start` Flags

- `-n, --name <NAME>` — Unique application name (defaults to script stem / command basename)
- `--namespace <NS>` — Namespace label (default `default`)
- `--cwd <DIR>` — Working directory (defaults to current directory)
- `--interpreter <BIN>` — Explicit interpreter (`node`, `python3`, `bash`, or `none`)
- `-e, --env-var KEY=VALUE` — Repeatable environment variables
- `--env <PROFILE>` — Select `env_<PROFILE>` block when starting an ecosystem file
- `--only <APP>` — Start only the named app from an ecosystem file
- `-i, --instances <N|max>` — Spawn `N` instances (`max` uses available CPU cores)
- `-w, --watch` — Watch working directory for file changes and restart
- `--max-memory-restart <SIZE>` — Auto-restart when RSS exceeds limit (`256M`, `1G`, etc.)
- `--no-autorestart` — Disable automatic restart on exit
- `--max-restarts <N>` — Mark `errored` after `N` consecutive unstable crashes
- `--min-uptime <MS>` — Minimum healthy uptime in milliseconds (default `1000`)
- `--restart-delay <MS>` — Fixed restart delay instead of exponential backoff
- `--time` — Prefix log lines with UTC timestamps

## Inspection, Logs & State

| Command | Aliases | Description |
| :--- | :--- | :--- |
| `rpm list` | `ls`, `ps`, `status` | Show process table, totals, and active LogRotate status |
| `rpm describe <target>` | `show` | Detailed metadata box for matching process(es) |
| `rpm logs [target]` | — | Stream logs (`all` by default); supports `-n <lines>`, `--nostream`, `--out`, `--err`, `--raw` |
| `rpm flush [target]` | — | Truncate active logs and remove backups (works even when daemon is stopped) |
| `rpm monit` | — | Launch interactive `ratatui` TUI cockpit |
| `rpm save` | — | Snapshot active apps to `~/.rpm/dump.json` |
| `rpm resurrect` | — | Restore apps from `~/.rpm/dump.json` |
| `rpm init` | — | Create a starter `ecosystem.config.json` |
| `rpm startup` | — | Print a `systemd` unit file for boot persistence |
| `rpm kill` | — | Stop all managed processes, clear active SQLite state, and stop the daemon |

## Environment Management (`rpm env`, SQLite)

```bash
rpm env list <target>
rpm env set <target> KEY=VALUE [KEY2=VALUE2 ...] [--no-restart]
rpm env unset <target> KEY [KEY2 ...] [--no-restart]
rpm env clear <target> [--no-restart]
```

## Built-in Log Rotation (`rpm logrotate`)

```bash
rpm logrotate status
rpm logrotate set --enable true --max-size 10M --retain 3 --interval daily --compress false
rpm logrotate run [target]
```

Intervals: `daily`, `hourly`, `size-only`.
