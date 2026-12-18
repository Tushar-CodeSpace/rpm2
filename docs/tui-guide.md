# `rpm monit` TUI Guide

Launch the interactive terminal monitor with:

```bash
rpm monit
```

## Layout

- **Top Header Bar:** Live fleet summary (`online/total`, aggregate CPU %, aggregate RSS), host RAM % & 1m load average, active LogRotate policy (`LR:10.0mb/daily`), and color-coded status toasts.
- **Left Pane (`Processes`):** Selectable process list with status glyphs (`● online`, `■ stopped`, `✖ errored`, `↻ restarting`), CPU %, and RSS memory.
- **Right Pane (Tabbed):**
  1. **`[1] Live Logs`:** Real-time stdout/stderr stream for the selected process, paired with live **CPU %** and **Memory RSS** sparklines and a memory gauge.
  2. **`[2] Inspect & Env`:** Full process inspection plus interactive **SQLite environment variable** management.
  3. **`[3] LogRotate`:** Live editor for `~/.rpm/logrotate.json` and disk usage overview.

## Keyboard & Mouse Controls

### Global & Navigation

- **Mouse Click / Scroll Wheel:** Click process rows or `[1]`–`[3]` tabs; scroll wheel navigates lists, logs, and inspect output.
- `Tab` — Switch focus between Process List and Detail Pane
- `1` / `2` / `3` / `]` — Switch right-hand tab
- `↑` / `↓` or `j` / `k` — Move selection (or scroll focused detail pane)
- `n` — Open **Start New Process** modal
- `p` — Filter process list by name, ID, or status (`Esc` clears)
- `r` / `R` — Restart selected process / Rolling reload all instances of that app
- `s` — Start or Stop selected process
- `+` / `-` — Scale app instances up or down
- `d` — Delete selected process (`[y/N]` confirmation)
- `f` — Flush logs for selected process
- `?` — Toggle Help overlay
- `q` / `Ctrl-C` — Quit

### Tab 1: Live Logs

- `/` — Filter log lines live (`Enter` locks filter, `Esc` clears)
- `o` / `e` — Toggle stdout-only or stderr-only view
- `PgUp` / `PgDn` / `g` / `G` — Scroll history (`PAUSED +N`) or snap back to live tail (`G`)
- `w` — Toggle line wrapping

### Tab 2: Inspect & SQLite Environment

- `↑` / `↓` or `j` / `k` — Select environment variable row
- `a` — Add a new environment variable (`Key`, `Value`, `[x] Restart App`)
- `u` / `Enter` — Edit the highlighted environment variable
- `x` — Delete the highlighted environment variable from SQLite
- `C` — Clear all custom environment variables for this instance

### Tab 3: LogRotate

- `Space` — Enable / disable rotation
- `m` — Cycle max file size (`5M` / `10M` / `25M` / `50M` / `100M`)
- `b` — Cycle retained backups (`1` / `3` / `5` / `10` / `30`)
- `i` — Cycle interval (`daily` / `hourly` / `size-only`)
- `c` — Toggle `gzip` compression
- `x` — Rotate all non-empty logs immediately
