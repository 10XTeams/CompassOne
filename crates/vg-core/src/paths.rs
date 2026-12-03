//! Config directory `~/.config/compassone/`; Windows has no `~/.config` convention, so it uses the system config directory (`%APPDATA%\compassone`).
//! Before the rename (VoiceGhostty) it was `voiceghostty`; [`migrate_legacy_dir`] moves it over wholesale at startup.

use std::path::{Path, PathBuf};

pub fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn base_dir() -> PathBuf {
    if cfg!(windows) {
        dirs::config_dir().unwrap_or_else(home_dir)
    } else {
        home_dir().join(".config")
    }
}

pub fn config_dir() -> PathBuf {
    base_dir().join("compassone")
}

/// Config directory from before the rename
pub fn legacy_config_dir() -> PathBuf {
    base_dir().join("voiceghostty")
}

/// Move the pre-rename directory to the new one (config, settings, models, history, usage ledger all go along). Call once before reading any config.
/// If the new directory doesn't exist yet, rename wholesale; if it already exists (e.g. created early), merge item by item, see [`merge_into`].
pub fn migrate_legacy_dir() {
    if let Err(e) = migrate(&legacy_config_dir(), &config_dir()) {
        log::warn!("迁移旧配置目录失败:{e}");
    }
}

fn migrate(old: &Path, new: &Path) -> std::io::Result<bool> {
    if !old.is_dir() {
        return Ok(false);
    }
    if !new.exists() {
        std::fs::rename(old, new)?;
        return Ok(true);
    }
    merge_into(old, new)?;
    Ok(true)
}

/// Items present in the old directory but not the new are renamed over; if both are directories, recurse; on a file name clash the new directory wins and the old file stays put.
/// Emptied old directories are removed along the way, so in the end the old directory holds only what wasn't moved due to clashes (or vanishes entirely if none).
fn merge_into(old: &Path, new: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(old)? {
        let entry = entry?;
        let (src, dst) = (entry.path(), new.join(entry.file_name()));
        if !dst.exists() && dst.symlink_metadata().is_err() {
            std::fs::rename(&src, &dst)?;
        } else if src.is_dir() && dst.is_dir() {
            merge_into(&src, &dst)?;
        }
    }
    let _ = std::fs::remove_dir(old); // only removes empty directories
    Ok(())
}

/// Read-only `key = value` config file
pub fn config_file() -> PathBuf {
    config_dir().join("config")
}

/// GUI settings (the Swift version's UserDefaults)
pub fn settings_file() -> PathBuf {
    config_dir().join("settings.json")
}

/// Expand a leading `~`
pub fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return home_dir();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(path)
}

/// Session logs (one .log per pane)
pub fn history_dir() -> PathBuf {
    config_dir().join("history")
}

/// Runtime files (each pane's command-boundary state file)
pub fn run_dir() -> PathBuf {
    config_dir().join("run")
}

/// Usage insights ledger (one file per month) and scan cursors
pub fn usage_dir() -> PathBuf {
    config_dir().join("usage")
}

#[cfg(test)]
mod migrate_tests {
    use super::migrate;

    #[test]
    fn moves_old_dir_once() {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = (tmp.path().join("voiceghostty"), tmp.path().join("compassone"));
        std::fs::create_dir_all(old.join("models")).unwrap();
        std::fs::write(old.join("config"), "theme = dark\n").unwrap();
        assert!(migrate(&old, &new).unwrap());
        assert!(!old.exists());
        assert_eq!(std::fs::read_to_string(new.join("config")).unwrap(), "theme = dark\n");
        assert!(new.join("models").is_dir());
    }

    #[test]
    fn merges_when_new_dir_already_exists() {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = (tmp.path().join("voiceghostty"), tmp.path().join("compassone"));
        std::fs::create_dir_all(old.join("models")).unwrap();
        std::fs::create_dir_all(old.join("history")).unwrap();
        std::fs::write(old.join("models/ggml-base.bin"), "m").unwrap();
        std::fs::write(old.join("settings.json"), "{}").unwrap();
        std::fs::write(old.join("history/a.log"), "old").unwrap();
        std::fs::write(old.join("input-color"), "#old").unwrap();
        // The new directory was created early (e.g. a test ran once)
        std::fs::create_dir_all(new.join("history")).unwrap();
        std::fs::write(new.join("history/b.log"), "new").unwrap();
        std::fs::write(new.join("input-color"), "#new").unwrap();

        assert!(migrate(&old, &new).unwrap());
        assert_eq!(std::fs::read_to_string(new.join("models/ggml-base.bin")).unwrap(), "m");
        assert!(new.join("settings.json").exists());
        assert!(new.join("history/a.log").exists() && new.join("history/b.log").exists());
        assert_eq!(std::fs::read_to_string(new.join("input-color")).unwrap(), "#new");
        // The conflicting file stays in the old directory; everything else was moved
        assert!(old.join("input-color").exists());
        assert!(!old.join("models").exists() && !old.join("history").exists());
        // Without conflicts the old directory disappears entirely
        std::fs::remove_file(old.join("input-color")).unwrap();
        assert!(migrate(&old, &new).unwrap());
        assert!(!old.exists());
    }

    #[test]
    fn no_old_dir_is_noop() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!migrate(&tmp.path().join("a"), &tmp.path().join("b")).unwrap());
    }
}
