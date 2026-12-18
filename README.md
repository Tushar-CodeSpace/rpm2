<p align="center">
  <img src="docs/images/hero-banner.png" alt="rpm (rpm2) — Native Rust Linux Process Manager" width="100%">
</p>

<h1 align="center">rpm (<code>rpm2</code>) — Rust Process Manager</h1>

<p align="center">
  A lightweight, PM2-compatible Linux process manager written in <strong>Rust</strong> for production servers, edge IPCs, and developer machines.<br>
  Zero runtime dependencies · Interactive <code>ratatui</code> TUI · Built-in LogRotate · SQLite Env Store · Signed APT Repo
</p>

`rpm` ships as a **single native binary** with zero runtime dependencies (no Node.js or Python required to run the supervisor), an interactive **`ratatui` `monit` TUI**, built-in **log rotation by default**, **SQLite-backed per-instance environment management**, and native **Debian/Ubuntu APT packaging**.

> **Package Naming Note:** On Debian and Ubuntu, the package name `rpm` is reserved by the Red Hat Package Manager. This project is packaged as **`rpm2`**, installs `/usr/bin/rpm2`, and automatically links `/usr/local/bin/rpm` when no conflicting `rpm` binary exists.

---

## Highlights

- **Single Split-Brain Binary:** Short-lived CLI auto-spawns and talks to the background `rpm __daemon` over a `0600` Unix Domain Socket (`~/.rpm/rpm.sock`), guarded by an exclusive `flock` (`~/.rpm/rpm.lock`).
- **PM2-Compatible CLI & Ecosystem Files:** Familiar `start`, `stop`, `restart`, `reload`, `scale`, `delete`, `list`/`ls`, `describe`, `logs`, `flush`, `save`, `resurrect`, `startup`, and `ecosystem.config.{json,js}`.
- **Auto-Interpreter & Python Virtualenvs:** `rpm start dist/app.js` runs `node`, and `rpm start main.py` automatically detects `$VIRTUAL_ENV`, `.venv/`, or `venv/` and enables `PYTHONUNBUFFERED=1` for instant log streaming.
- **Built-in Log Rotation (On by Default):** Rotates stdout/stderr logs at `10 MB` and daily UTC rollover (`3` backups retained by default), with live `rpm logrotate` tuning and optional `gzip` compression.
- **Embedded SQLite Environment Store:** Stores process specs and per-instance environment variables in `~/.rpm/rpm.db` (`0600`, WAL mode, cascade delete) with `rpm env list|set|unset|clear` and in-TUI editing.
- **Modern `monit` Terminal Cockpit:** Mouse-and-keyboard `ratatui` dashboard with live CPU/memory sparklines, host RAM/load telemetry, streaming searchable logs, SQLite env editor, and LogRotate controls.
- **Clean Linux Process Supervision:** `setpgid(0, 0)` per child so `SIGTERM -> 5s -> SIGKILL` cleans entire process trees without leaking orphan workers, plus exponential backoff, `--watch`, and `--max-memory-restart`.

---

## Architecture

<p align="center">
  <img src="docs/images/architecture-overview.png" alt="rpm Split-Brain Architecture: CLI client over ~/.rpm/rpm.sock to rpm __daemon supervising process trees, logs, and SQLite state" width="100%">
</p>

See [Architecture & Process Supervision](docs/architecture.md) for details on Unix socket security, `setpgid` process groups, and graceful shutdown.

---

## Installation

### 1. Debian / Ubuntu (`apt install` & `apt update`)

Quick setup (one line):

```bash
curl -fsSL https://tushar-codespace.github.io/rpm2/install-apt.sh | sudo bash
```

Or add the signed APT repository manually:

```bash
sudo mkdir -p /etc/apt/keyrings
curl -fsSL https://tushar-codespace.github.io/rpm2/KEY.gpg | sudo gpg --dearmor -o /etc/apt/keyrings/rpm2.gpg
echo "deb [signed-by=/etc/apt/keyrings/rpm2.gpg] https://tushar-codespace.github.io/rpm2 stable main" | sudo tee /etc/apt/sources.list.d/rpm2.list
sudo apt update
sudo apt install rpm2
```

Future releases update seamlessly with standard `apt`:

```bash
sudo apt update && sudo apt upgrade
```

### 2. Cargo (Any Linux with Rust 1.91+)

```bash
cargo install --git https://github.com/Tushar-CodeSpace/rpm2.git
```

### 3. Build from Source

```bash
git clone https://github.com/Tushar-CodeSpace/rpm2.git
cd rpm2
cargo test
cargo install --path .
```

---

## Quick Start

```bash
# Start Node.js, Python, or arbitrary Linux binaries
rpm start dist/app.js --name api
rpm start main.py --name worker --watch --max-memory-restart 256M

# Or start from an ecosystem config
rpm init
rpm start ecosystem.config.json --env production

# Inspect process table & built-in logrotate status
rpm ls

# Launch the interactive terminal dashboard
rpm monit

# Manage per-instance environment variables in SQLite
rpm env set api PORT=8080 LOG_LEVEL=info
rpm env list api
rpm env unset api LOG_LEVEL

# Configure or trigger log rotation
rpm logrotate
rpm logrotate set --max-size 25M --retain 7 --compress true
rpm logrotate run

# Persist dump and configure systemd boot resurrection
rpm save
rpm startup
```

Example `rpm ls` output:

```text
╭────┬───────────────────┬───────────┬──────┬───────┬────────┬───┬──────────┬──────┬─────────┬───────┬──────┬──────────╮
│ id │ name              │ namespace │ mode │ pid   │ uptime │ ↺ │ status   │ cpu  │ mem     │ logs  │ user │ watching │
├────┼───────────────────┼───────────┼──────┼───────┼────────┼───┼──────────┼──────┼─────────┼───────┼──────┼──────────┤
│ 0  │ validation_engine │ default   │ fork │ 67169 │ 58s    │ 1 │ ● online │ 0.0% │ 129.7mb │ 4.2kb │ nido │ ○ off    │
│ 1  │ Deneb-data-bridge │ default   │ fork │ 67570 │ 8s     │ 0 │ ● online │ 0.0% │ 16.4mb  │ 1.1kb │ nido │ ○ off    │
╰────┴───────────────────┴───────────┴──────┴───────┴────────┴───┴──────────┴──────┴─────────┴───────┴──────┴──────────╯
 total: 2  |  online: 2  |  cpu: 0.0%  |  mem: 146.0mb
 logrotate: ● on  |  max 10.0mb  |  daily  |  retain 3  |  logs disk: 5.3kb (4 file(s))
```

---

## Comparison with Other Process Managers

<p align="center">
  <img src="docs/images/comparison-infographic.png" alt="Process Manager Comparison: Daemon Memory RSS, Cold Startup Latency, and Built-in Stack" width="100%">
</p>

| Feature | **rpm (`rpm2`)** | **PM2** | **systemd** | **supervisord** | **Forever** | **Overmind / Foreman** |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Implementation / Runtime** | Native Rust binary (zero runtime deps) | Node.js (requires Node + npm) | C (OS init system, root/user unit) | Python (requires Python runtime) | Node.js | Go / Ruby (dev Procfile runner) |
| **Daemon Memory Footprint** | ~3–8 MB RSS | ~60–120 MB RSS | Part of OS init | ~25–45 MB RSS | ~50+ MB RSS | ~10–25 MB RSS |
| **Startup Latency** | Sub-10 ms | ~300–800 ms (V8 boot) | Instant (OS boot) | ~150–400 ms | ~300+ ms | Fast |
| **Interactive TUI (`monit`)** | Built-in `ratatui` TUI (mouse, tabs, sparklines, env editor, log search) | Built-in `pm2 monit` (basic blessed TUI) | No (external tools / `journalctl`) | Web UI / basic `supervisorctl` | No | tmux attach only |
| **Log Rotation** | **Built-in & on by default** (size + daily/hourly + gzip) | Requires `pm2-logrotate` module install | Uses `journald` / external `logrotate` | Built-in size rotation | Manual / external | None |
| **Per-Instance Env Management** | **Built-in SQLite (`rpm env`)** + TUI editor | Ecosystem reload / restart | `systemctl edit` drop-ins | `supervisord.conf` edits | CLI flags only | `.env` file only |
| **Process Group Cleanup** | `setpgid(0,0)` + `SIGTERM -> 5s -> SIGKILL` | PID tree kill | cgroups v2 (strongest isolation) | Process group option | Basic child kill | Process group |
| **Polyglot Support** | Any binary + `.js` (`node`), `.py` (auto-venv + unbuffered), `.sh` | Best for Node.js, supports others | Any binary/script | Any binary/script | Node.js primary | Any Procfile command |
| **Multi-Instance / Scaling** | `instances`, `scale`, rolling `reload` (independent OS processes) | Native V8 `cluster` shared TCP socket | Template units (`app@.service`) | `numprocs` | Single process | `formation` flags |
| **Memory Limit Auto-Restart** | Built-in (`--max-memory-restart`) | Built-in | `MemoryMax=` (OOM kill + `Restart=`) | Requires `superlance` plugin | No | No |
| **File Watch Hot-Reload** | Built-in (`--watch`, debounced inotify) | Built-in (`--watch`) | `systemd.path` unit | No | `--watch` | No |
| **APT Repository Install** | Yes (`apt install rpm2`) | Needs Node.js + `npm i -g pm2` | Built into Linux distros | `apt install supervisor` | `npm i -g forever` | Manual / Homebrew |

### Honest Trade-offs — When to Choose What

<p align="center">
  <img src="docs/images/comparison-decision-guide.png" alt="When to Choose Each Process Manager: rpm (rpm2), PM2, systemd, and Overmind / Foreman" width="100%">
</p>

- **Choose `rpm` (`rpm2`)** when you want PM2's developer ergonomics (`rpm start`, `rpm ls`, `rpm logs`, `rpm monit`, `ecosystem.config.json`) in a **tiny native Rust binary** without installing Node.js on edge IPCs/servers, with **built-in logrotate** and **SQLite env management** out of the box.
- **Choose `PM2`** if you specifically rely on Node.js's built-in V8 `cluster` module sharing a single TCP port across workers without `SO_REUSEPORT`.
- **Choose `systemd`** for core OS infrastructure requiring cgroup v2 resource quotas, socket activation, or security sandboxing (`ProtectSystem=`, namespaces)—or run `rpm __daemon` *inside* a single `systemd` service (`rpm startup`) to combine OS-level boot reliability with fast app-level deployments.
- **Choose `Overmind` / `Foreman`** strictly for local `Procfile` development sessions rather than long-running background server supervision.

---

## Documentation

- [Architecture & Process Supervision](docs/architecture.md)
- [CLI Reference](docs/cli-reference.md)
- [`rpm monit` TUI Guide](docs/tui-guide.md)
- [APT Repository & Packaging Guide](docs/apt-repository.md)
- [Contributing](CONTRIBUTING.md) | [Security Policy](SECURITY.md)

---

## License

[MIT](LICENSE)
