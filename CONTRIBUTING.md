# Contributing to rpm (`rpm-pm`)

Thank you for your interest in contributing to `rpm`!

## Development Setup

1. Install the Rust toolchain (`1.91+` / `1.100+` recommended) via [rustup](https://rustup.rs/).
2. Fork and clone the repository:
   ```bash
   git clone https://github.com/Tushar-CodeSpace/rpm-pm.git
   cd rpm-pm
   ```
3. Run tests and build:
   ```bash
   cargo test
   cargo build --release
   ```

## Project Layout

- `src/cli/` — `clap` CLI definition and subcommand handlers
- `src/daemon/` — `flock` lock, UDS listener, resurrection, and request dispatch
- `src/supervisor.rs` — Per-app async actor (`setpgid`, `SIGTERM -> 5s -> SIGKILL`, backoff, file watch)
- `src/logs.rs` — Rotating log writer (size + time interval + gzip) and pub/sub broadcaster
- `src/db.rs` — SQLite persistence (`~/.rpm/rpm.db`) for specs and per-instance env vars
- `src/metrics.rs` — Linux `/proc` CPU, RSS memory, and host telemetry
- `src/ui/` — CLI tables and `ratatui` `monit` TUI dashboard

## Pull Request Guidelines

- Branch from `main` using a descriptive name (e.g., `feat/watch-ignore-glob` or `fix/logrotate-perms`).
- Keep commits focused and write clear commit messages.
- Ensure `cargo fmt --check`, `cargo clippy --all-targets`, and `cargo test` pass before opening a PR.
- Add or update unit/integration tests for new behavior and update `docs/` when adding CLI flags or commands.
- Keep all code comments strictly in English with no emojis.
