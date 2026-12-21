//! Replacing a running executable. Windows doesn't allow writing to it, but
//! does allow renaming it.

use crate::app_files::with_suffix;
use anyhow::{Context, Result};
use std::fs;
use std::path::Path;

/// Puts `program` in place of `exe`. If that fails, `exe` is left as it was.
pub fn replace(exe: &Path, program: &[u8]) -> Result<()> {
    let (new, old) = (with_suffix(exe, "new"), with_suffix(exe, "old"));
    fs::write(&new, program).context("não foi possível gravar a nova versão")?;
    let _ = fs::remove_file(&old);
    fs::rename(exe, &old)
        .inspect_err(|_| drop(fs::remove_file(&new)))
        .context("não foi possível substituir a versão atual")?;
    fs::rename(&new, exe)
        .inspect_err(|_| drop(fs::rename(&old, exe)))
        .context("não foi possível ativar a nova versão")
}

pub fn clean_up(exe: &Path) {
    for suffix in ["old", "new"] {
        let _ = fs::remove_file(with_suffix(exe, suffix));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_files::testing::TempDir;

    #[test]
    fn replaces_then_cleans_up() {
        let dir = TempDir::new();
        let exe = dir.path().join("app.exe");
        fs::write(&exe, "one").unwrap();
        replace(&exe, b"two").unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"two");
        assert_eq!(fs::read(with_suffix(&exe, "old")).unwrap(), b"one");

        clean_up(&exe);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failure_leaves_the_current_version() {
        let dir = TempDir::new();
        let exe = dir.path().join("app.exe");
        fs::write(&exe, "one").unwrap();
        // A directory with something in it can't be replaced by a rename
        fs::create_dir_all(with_suffix(&exe, "old").join("busy")).unwrap();
        assert!(replace(&exe, b"two").is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"one");
        assert!(!with_suffix(&exe, "new").exists());
    }
}
