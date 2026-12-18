use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};

use crate::ipc::{AppSpec, ExecMode};
use crate::store::{self, StateFile};

const DB_FILE_MODE: u32 = 0o600;

/// SQLite-backed persistence for managed apps and per-instance environment variables.
pub struct RpmDb {
    conn: Connection,
}

impl RpmDb {
    /// Opens (or creates) `~/.rpm/rpm.db`, enforces `0600` permissions, and runs schema setup.
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let conn = Connection::open(path).map_err(db_err)?;
        if path.exists() {
            fs::set_permissions(path, fs::Permissions::from_mode(DB_FILE_MODE))?;
        }

        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            PRAGMA synchronous = NORMAL;

            CREATE TABLE IF NOT EXISTS meta (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS apps (
                id                 INTEGER PRIMARY KEY,
                name               TEXT NOT NULL,
                namespace          TEXT NOT NULL,
                command            TEXT NOT NULL,
                args_json          TEXT NOT NULL,
                cwd                TEXT,
                exec_mode          TEXT NOT NULL,
                instance_id        INTEGER NOT NULL,
                watch              INTEGER NOT NULL,
                watch_paths_json   TEXT NOT NULL,
                ignore_watch_json  TEXT NOT NULL,
                max_memory_restart INTEGER,
                autorestart        INTEGER NOT NULL,
                max_restarts       INTEGER,
                min_uptime_ms      INTEGER NOT NULL,
                restart_delay_ms   INTEGER NOT NULL,
                out_file           TEXT,
                error_file         TEXT,
                merge_logs         INTEGER NOT NULL,
                log_timestamps     INTEGER NOT NULL,
                enabled            INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS app_envs (
                app_id INTEGER NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
                key    TEXT NOT NULL,
                value  TEXT NOT NULL,
                PRIMARY KEY (app_id, key)
            );
            ",
        )
        .map_err(db_err)?;

        Ok(Self { conn })
    }

    /// One-time migration from legacy `state.json` if the SQLite database has no apps yet.
    pub fn migrate_from_state_file_if_empty(&mut self, state_path: &Path) -> io::Result<()> {
        if !state_path.exists() {
            return Ok(());
        }
        let existing_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM apps", [], |row| row.get(0))
            .map_err(db_err)?;
        if existing_count > 0 {
            return Ok(());
        }

        let legacy = store::load_state(state_path)?;
        if legacy.apps.is_empty() && legacy.next_id == 0 {
            return Ok(());
        }

        self.set_next_id(legacy.next_id)?;
        for spec in legacy.apps.values() {
            self.upsert_app(spec)?;
        }
        Ok(())
    }

    /// Loads `next_id`, all `AppSpec` records, and their per-instance `app_envs` rows.
    pub fn load_state(&self) -> io::Result<StateFile> {
        let next_id: u32 = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'next_id'", [], |row| {
                row.get::<_, String>(0)
            })
            .optional()
            .map_err(db_err)?
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);

        let mut env_by_app: BTreeMap<u32, BTreeMap<String, String>> = BTreeMap::new();
        {
            let mut env_stmt = self
                .conn
                .prepare("SELECT app_id, key, value FROM app_envs ORDER BY key ASC")
                .map_err(db_err)?;
            let rows = env_stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, u32>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(db_err)?;

            for item in rows {
                let (app_id, key, val) = item.map_err(db_err)?;
                env_by_app.entry(app_id).or_default().insert(key, val);
            }
        }

        let mut apps = BTreeMap::new();
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, name, namespace, command, args_json, cwd, exec_mode, instance_id,
                        watch, watch_paths_json, ignore_watch_json, max_memory_restart,
                        autorestart, max_restarts, min_uptime_ms, restart_delay_ms,
                        out_file, error_file, merge_logs, log_timestamps, enabled
                 FROM apps ORDER BY id ASC",
            )
            .map_err(db_err)?;

        let rows = stmt
            .query_map([], |row| {
                let id: u32 = row.get(0)?;
                let args_json: String = row.get(4)?;
                let cwd_str: Option<String> = row.get(5)?;
                let mode_str: String = row.get(6)?;
                let watch_paths_json: String = row.get(9)?;
                let ignore_watch_json: String = row.get(10)?;
                let max_mem: Option<i64> = row.get(11)?;
                let max_restarts: Option<u32> = row.get(13)?;
                let out_file: Option<String> = row.get(16)?;
                let error_file: Option<String> = row.get(17)?;

                let args: Vec<String> = serde_json::from_str(&args_json).unwrap_or_default();
                let watch_paths: Vec<PathBuf> =
                    serde_json::from_str(&watch_paths_json).unwrap_or_default();
                let ignore_watch: Vec<String> =
                    serde_json::from_str(&ignore_watch_json).unwrap_or_default();

                Ok(AppSpec {
                    id,
                    name: row.get(1)?,
                    namespace: row.get(2)?,
                    command: row.get(3)?,
                    args,
                    cwd: cwd_str.map(PathBuf::from),
                    env: BTreeMap::new(),
                    exec_mode: if mode_str == "cluster" {
                        ExecMode::Cluster
                    } else {
                        ExecMode::Fork
                    },
                    instance_id: row.get(7)?,
                    watch: row.get::<_, i64>(8)? != 0,
                    watch_paths,
                    ignore_watch,
                    max_memory_restart: max_mem.and_then(|v| u64::try_from(v).ok()),
                    autorestart: row.get::<_, i64>(12)? != 0,
                    max_restarts,
                    min_uptime_ms: row.get::<_, i64>(14)? as u64,
                    restart_delay_ms: row.get::<_, i64>(15)? as u64,
                    out_file: out_file.map(PathBuf::from),
                    error_file: error_file.map(PathBuf::from),
                    merge_logs: row.get::<_, i64>(18)? != 0,
                    log_timestamps: row.get::<_, i64>(19)? != 0,
                    enabled: row.get::<_, i64>(20)? != 0,
                })
            })
            .map_err(db_err)?;

        for item in rows {
            let mut spec = item.map_err(db_err)?;
            if let Some(envs) = env_by_app.remove(&spec.id) {
                spec.env = envs;
            }
            apps.insert(spec.id, spec);
        }

        Ok(StateFile { next_id, apps })
    }

    pub fn set_next_id(&self, next_id: u32) -> io::Result<()> {
        self.conn
            .execute(
                "INSERT INTO meta (key, value) VALUES ('next_id', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![next_id.to_string()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Atomically inserts or updates an `AppSpec` and replaces its `app_envs` rows.
    pub fn upsert_app(&mut self, spec: &AppSpec) -> io::Result<()> {
        let tx = self.conn.transaction().map_err(db_err)?;
        let args_json = serde_json::to_string(&spec.args).map_err(io::Error::other)?;
        let watch_paths_json =
            serde_json::to_string(&spec.watch_paths).map_err(io::Error::other)?;
        let ignore_watch_json =
            serde_json::to_string(&spec.ignore_watch).map_err(io::Error::other)?;
        let mode_str = match spec.exec_mode {
            ExecMode::Fork => "fork",
            ExecMode::Cluster => "cluster",
        };
        let cwd_str = spec.cwd.as_ref().map(|p| p.to_string_lossy().into_owned());
        let out_str = spec
            .out_file
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let err_str = spec
            .error_file
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());

        tx.execute(
            "INSERT INTO apps (
                id, name, namespace, command, args_json, cwd, exec_mode, instance_id,
                watch, watch_paths_json, ignore_watch_json, max_memory_restart,
                autorestart, max_restarts, min_uptime_ms, restart_delay_ms,
                out_file, error_file, merge_logs, log_timestamps, enabled
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16,
                ?17, ?18, ?19, ?20, ?21
            )
            ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                namespace = excluded.namespace,
                command = excluded.command,
                args_json = excluded.args_json,
                cwd = excluded.cwd,
                exec_mode = excluded.exec_mode,
                instance_id = excluded.instance_id,
                watch = excluded.watch,
                watch_paths_json = excluded.watch_paths_json,
                ignore_watch_json = excluded.ignore_watch_json,
                max_memory_restart = excluded.max_memory_restart,
                autorestart = excluded.autorestart,
                max_restarts = excluded.max_restarts,
                min_uptime_ms = excluded.min_uptime_ms,
                restart_delay_ms = excluded.restart_delay_ms,
                out_file = excluded.out_file,
                error_file = excluded.error_file,
                merge_logs = excluded.merge_logs,
                log_timestamps = excluded.log_timestamps,
                enabled = excluded.enabled",
            params![
                spec.id,
                spec.name,
                spec.namespace,
                spec.command,
                args_json,
                cwd_str,
                mode_str,
                spec.instance_id,
                spec.watch as i64,
                watch_paths_json,
                ignore_watch_json,
                spec.max_memory_restart.map(|v| v as i64),
                spec.autorestart as i64,
                spec.max_restarts,
                spec.min_uptime_ms as i64,
                spec.restart_delay_ms as i64,
                out_str,
                err_str,
                spec.merge_logs as i64,
                spec.log_timestamps as i64,
                spec.enabled as i64,
            ],
        )
        .map_err(db_err)?;

        tx.execute("DELETE FROM app_envs WHERE app_id = ?1", params![spec.id])
            .map_err(db_err)?;
        {
            let mut env_stmt = tx
                .prepare("INSERT INTO app_envs (app_id, key, value) VALUES (?1, ?2, ?3)")
                .map_err(db_err)?;
            for (k, v) in &spec.env {
                env_stmt.execute(params![spec.id, k, v]).map_err(db_err)?;
            }
        }

        tx.commit().map_err(db_err)?;
        Ok(())
    }

    pub fn set_enabled(&self, id: u32, enabled: bool) -> io::Result<()> {
        self.conn
            .execute(
                "UPDATE apps SET enabled = ?2 WHERE id = ?1",
                params![id, enabled as i64],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn delete_app(&self, id: u32) -> io::Result<()> {
        self.conn
            .execute("DELETE FROM apps WHERE id = ?1", params![id])
            .map_err(db_err)?;
        Ok(())
    }

    pub fn clear_all(&mut self) -> io::Result<()> {
        let tx = self.conn.transaction().map_err(db_err)?;
        tx.execute("DELETE FROM apps", []).map_err(db_err)?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('next_id', '0')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    /// Inserts or updates specific environment variables for one instance.
    pub fn upsert_envs(&mut self, app_id: u32, vars: &BTreeMap<String, String>) -> io::Result<()> {
        let tx = self.conn.transaction().map_err(db_err)?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO app_envs (app_id, key, value) VALUES (?1, ?2, ?3)
                     ON CONFLICT(app_id, key) DO UPDATE SET value = excluded.value",
                )
                .map_err(db_err)?;
            for (k, v) in vars {
                stmt.execute(params![app_id, k, v]).map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    /// Deletes specific environment variable keys for one instance.
    pub fn delete_envs(&mut self, app_id: u32, keys: &[String]) -> io::Result<usize> {
        let tx = self.conn.transaction().map_err(db_err)?;
        let mut deleted = 0usize;
        {
            let mut stmt = tx
                .prepare("DELETE FROM app_envs WHERE app_id = ?1 AND key = ?2")
                .map_err(db_err)?;
            for k in keys {
                deleted += stmt.execute(params![app_id, k]).map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(deleted)
    }

    /// Removes all environment variables for one instance.
    pub fn clear_envs(&self, app_id: u32) -> io::Result<()> {
        self.conn
            .execute("DELETE FROM app_envs WHERE app_id = ?1", params![app_id])
            .map_err(db_err)?;
        Ok(())
    }

    #[cfg(test)]
    pub fn get_envs(&self, app_id: u32) -> io::Result<BTreeMap<String, String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT key, value FROM app_envs WHERE app_id = ?1 ORDER BY key ASC")
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![app_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(db_err)?;

        let mut map = BTreeMap::new();
        for item in rows {
            let (k, v) = item.map_err(db_err)?;
            map.insert(k, v);
        }
        Ok(map)
    }
}

fn db_err(err: rusqlite::Error) -> io::Error {
    io::Error::other(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rpm_db_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn sqlite_crud_env_updates_and_cascade_delete() {
        let dir = unique_temp_dir("crud");
        let db_path = dir.join("rpm.db");
        let mut db = RpmDb::open(&db_path).expect("open db");

        let mut spec = AppSpec::new("api", "node");
        spec.id = 0;
        spec.args = vec!["dist/app.js".to_string()];
        spec.env.insert("PORT".to_string(), "5000".to_string());
        spec.env.insert("NODE_ENV".to_string(), "dev".to_string());

        db.set_next_id(1).expect("set next_id");
        db.upsert_app(&spec).expect("upsert app");

        // Update existing env and insert a new env key.
        let updates = BTreeMap::from([
            ("NODE_ENV".to_string(), "production".to_string()),
            ("LOG_LEVEL".to_string(), "info".to_string()),
        ]);
        db.upsert_envs(0, &updates).expect("upsert envs");

        let envs = db.get_envs(0).expect("get envs");
        assert_eq!(envs.get("PORT").map(String::as_str), Some("5000"));
        assert_eq!(envs.get("NODE_ENV").map(String::as_str), Some("production"));
        assert_eq!(envs.get("LOG_LEVEL").map(String::as_str), Some("info"));

        // Delete one env key.
        let removed = db
            .delete_envs(0, &["LOG_LEVEL".to_string()])
            .expect("delete env");
        assert_eq!(removed, 1);
        assert!(!db.get_envs(0).expect("get envs").contains_key("LOG_LEVEL"));

        // Load state reflects updated envs.
        let loaded = db.load_state().expect("load state");
        assert_eq!(loaded.next_id, 1);
        assert_eq!(
            loaded.apps[&0].env.get("NODE_ENV").map(String::as_str),
            Some("production")
        );

        // Deleting app cascades to app_envs.
        db.delete_app(0).expect("delete app");
        assert!(db.get_envs(0).expect("get envs after cascade").is_empty());

        let mode = fs::metadata(&db_path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn migrates_legacy_state_json_on_first_open() {
        let dir = unique_temp_dir("migrate");
        fs::create_dir_all(&dir).expect("mkdir");
        let state_path = dir.join("state.json");
        let db_path = dir.join("rpm.db");

        let mut legacy = StateFile {
            next_id: 1,
            ..Default::default()
        };
        let mut spec = AppSpec::new("worker", "python3");
        spec.id = 0;
        spec.env.insert("QUEUE".to_string(), "emails".to_string());
        legacy.apps.insert(0, spec);
        store::save_state(&state_path, &legacy).expect("save legacy");

        let mut db = RpmDb::open(&db_path).expect("open db");
        db.migrate_from_state_file_if_empty(&state_path)
            .expect("migrate");

        let loaded = db.load_state().expect("load migrated");
        assert_eq!(loaded, legacy);

        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
