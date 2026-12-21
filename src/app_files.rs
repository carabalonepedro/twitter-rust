//! Where the app keeps its files, and the one policy for reading and writing them.

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{de::DeserializeOwned, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use tracing::warn;

pub fn path_of(file_name: &str) -> PathBuf {
    // Lets a development build run next to the installed app
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("TWITTER_RUST_CONFIG_DIR") {
        return PathBuf::from(dir).join(file_name);
    }
    match ProjectDirs::from("dev", "pedro", "twitter-rust") {
        Some(dirs) => dirs.config_dir().join(file_name),
        None => PathBuf::from(file_name),
    }
}

/// Reads a JSON file. A missing file is `None`. An unreadable one is also
/// `None`, but it is kept next to the original as `<name>.invalid` first, so
/// the next write never destroys it.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            warn!("Could not read {}: {}", path.display(), e);
            return None;
        }
    };
    match serde_json::from_slice(&raw) {
        Ok(value) => Some(value),
        Err(e) => {
            warn!("{} is not valid: {}", path.display(), e);
            set_aside(path);
            None
        }
    }
}

/// Keeps a file that can't be used, out of the way of the next write.
pub fn set_aside(path: &Path) {
    if let Err(e) = fs::copy(path, with_suffix(path, "invalid")) {
        warn!("Could not keep a copy of {}: {}", path.display(), e);
    }
}

/// Writes through a temporary file, so a crash never leaves half a file.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let temporary = with_suffix(path, "tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(value)?)
        .with_context(|| format!("could not write {}", temporary.display()))?;
    fs::rename(&temporary, path).with_context(|| format!("could not replace {}", path.display()))
}

/// `app.exe` + `old` is `app.exe.old`.
pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".");
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
pub mod testing {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A directory of its own for one test, removed afterwards.
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "twitter-rust-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::TempDir;
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn writes_and_reads_back() {
        let dir = TempDir::new();
        let path = dir.path().join("nested").join("a.json");
        write_json(&path, &json!({"a": 1})).unwrap();
        write_json(&path, &json!({"a": 2})).unwrap();
        assert_eq!(read_json::<Value>(&path), Some(json!({"a": 2})));
        assert!(!with_suffix(&path, "tmp").exists());
    }

    #[test]
    fn a_missing_file_is_none() {
        let dir = TempDir::new();
        assert_eq!(read_json::<Value>(&dir.path().join("none.json")), None);
    }

    #[test]
    fn an_invalid_file_is_kept() {
        let dir = TempDir::new();
        let path = dir.path().join("a.json");
        fs::write(&path, "{broken").unwrap();
        assert_eq!(read_json::<Value>(&path), None);
        write_json(&path, &json!({})).unwrap();
        let kept = fs::read_to_string(with_suffix(&path, "invalid")).unwrap();
        assert_eq!(kept, "{broken");
    }
}
