use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ipc::AppSpec;

const DIR_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;

/// Resolves all runtime paths under the rpm state directory (default: `~/.rpm`).
#[derive(Debug, Clone)]
pub struct RpmPaths {
    root: PathBuf,
}

impl RpmPaths {
    /// Builds paths from `$RPM_HOME` if set, otherwise `$HOME/.rpm`.
    pub fn from_env() -> io::Result<Self> {
        if let Some(rpm_home) = std::env::var_os("RPM_HOME")
            && !rpm_home.is_empty()
        {
            return Ok(Self {
                root: PathBuf::from(rpm_home),
            });
        }
        let home = std::env::var_os("HOME").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "HOME environment variable is not set",
            )
        })?;
        Ok(Self {
            root: PathBuf::from(home).join(".rpm"),
        })
    }

    #[cfg(test)]
    pub fn from_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    #[cfg(test)]
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn socket_path(&self) -> PathBuf {
        self.root.join("rpm.sock")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.root.join("rpm.lock")
    }

    pub fn state_path(&self) -> PathBuf {
        self.root.join("state.json")
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join("rpm.db")
    }

    pub fn dump_path(&self) -> PathBuf {
        self.root.join("dump.json")
    }

    pub fn logrotate_path(&self) -> PathBuf {
        self.root.join("logrotate.json")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Creates `~/.rpm` and `~/.rpm/logs` with `0700` permissions if missing.
    pub fn ensure_dirs(&self) -> io::Result<()> {
        ensure_dir_0700(&self.root)?;
        ensure_dir_0700(&self.logs_dir())?;
        Ok(())
    }
}

fn ensure_dir_0700(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        DirBuilder::new()
            .recursive(true)
            .mode(DIR_MODE)
            .create(dir)?;
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE))
}

/// Persisted desired state stored in `state.json` and `dump.json`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateFile {
    #[serde(default)]
    pub next_id: u32,
    #[serde(default)]
    pub apps: BTreeMap<u32, AppSpec>,
}

/// Loads `state.json` or `dump.json`. Returns an empty `StateFile` if missing.
pub fn load_state(path: &Path) -> io::Result<StateFile> {
    load_json_or_default(path)
}

/// Atomically writes `StateFile` with `0600` permissions.
pub fn save_state(path: &Path, state: &StateFile) -> io::Result<()> {
    save_json_atomic(path, state)
}

/// Loads any JSON config/state file, returning `T::default()` when missing.
pub fn load_json_or_default<T>(path: &Path) -> io::Result<T>
where
    T: Default + serde::de::DeserializeOwned,
{
    match fs::read_to_string(path) {
        Ok(contents) => serde_json::from_str(&contents)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(err) => Err(err),
    }
}

/// Atomically writes any serializable JSON file with `0600` permissions:
/// write `.tmp` -> `sync_all()` -> `rename()` -> `sync_all()` parent directory.
pub fn save_json_atomic<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "file path must have a parent directory",
        )
    })?;
    ensure_dir_0700(parent)?;

    let mut json = serde_json::to_string_pretty(value)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    json.push('\n');

    let tmp_name = format!(
        "{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("state.json"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);

    let write_result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(FILE_MODE)
            .open(&tmp_path)?;

        file.set_permissions(fs::Permissions::from_mode(FILE_MODE))?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let dir_handle = File::open(parent)?;
    dir_handle.sync_all()?;

    Ok(())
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
            "rpm_test_{}_{}_{}",
            label,
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn load_missing_state_returns_empty() {
        let dir = unique_temp_dir("missing");
        let paths = RpmPaths::from_root(&dir);

        let state = load_state(&paths.state_path()).expect("load missing state");
        assert!(state.apps.is_empty());
    }

    #[test]
    fn save_and_load_roundtrip_with_strict_permissions() {
        let dir = unique_temp_dir("roundtrip");
        let paths = RpmPaths::from_root(&dir);
        paths.ensure_dirs().expect("create rpm dirs");

        let mut spec = AppSpec::new("api", "node");
        spec.id = 0;
        spec.args = vec!["server.js".to_string()];
        spec.cwd = Some(PathBuf::from("/srv/api"));

        let mut state = StateFile {
            next_id: 1,
            ..Default::default()
        };
        state.apps.insert(0, spec);

        save_state(&paths.state_path(), &state).expect("save state");
        let loaded = load_state(&paths.state_path()).expect("load state");
        assert_eq!(loaded, state);

        let root_mode = fs::metadata(paths.root())
            .expect("root metadata")
            .permissions()
            .mode()
            & 0o777;
        let state_mode = fs::metadata(paths.state_path())
            .expect("state metadata")
            .permissions()
            .mode()
            & 0o777;

        assert_eq!(root_mode, 0o700);
        assert_eq!(state_mode, 0o600);

        fs::remove_dir_all(&dir).expect("cleanup temp dir");
    }

    #[test]
    fn corrupted_json_returns_invalid_data_error() {
        let dir = unique_temp_dir("corrupt");
        let paths = RpmPaths::from_root(&dir);
        paths.ensure_dirs().expect("create rpm dirs");

        fs::write(paths.state_path(), "{not valid json").expect("write corrupt json");
        let err = load_state(&paths.state_path()).expect_err("expected parse error");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        fs::remove_dir_all(&dir).expect("cleanup temp dir");
    }
}
