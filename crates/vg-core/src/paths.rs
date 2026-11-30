//! 配置目录 `~/.config/compassone/`;Windows 上没有 `~/.config` 的惯例,改用系统配置目录(`%APPDATA%\compassone`)。
//! 产品更名前(VoiceGhostty)用的是 `voiceghostty`,启动时由 [`migrate_legacy_dir`] 整体搬过来。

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

/// 更名前的配置目录
pub fn legacy_config_dir() -> PathBuf {
    base_dir().join("voiceghostty")
}

/// 新目录还不存在而旧目录在时,把旧目录整体改名过来(配置、设置、模型、历史、用量台账一起带走)。
/// 应在读任何配置之前调用一次;已迁移过或没有旧目录时什么都不做。
pub fn migrate_legacy_dir() {
    if let Err(e) = migrate(&legacy_config_dir(), &config_dir()) {
        log::warn!("迁移旧配置目录失败:{e}");
    }
}

fn migrate(old: &Path, new: &Path) -> std::io::Result<bool> {
    if new.exists() || !old.is_dir() {
        return Ok(false);
    }
    std::fs::rename(old, new)?;
    Ok(true)
}

/// 只读的 `key = value` 配置文件
pub fn config_file() -> PathBuf {
    config_dir().join("config")
}

/// GUI 设置(对应 Swift 版的 UserDefaults)
pub fn settings_file() -> PathBuf {
    config_dir().join("settings.json")
}

/// 展开开头的 `~`
pub fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return home_dir();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(path)
}

/// 会话记录(每个窗格一个 .log)
pub fn history_dir() -> PathBuf {
    config_dir().join("history")
}

/// 运行期文件(各窗格的命令边界状态文件)
pub fn run_dir() -> PathBuf {
    config_dir().join("run")
}

/// 用量洞察的台账(按月一个文件)与扫描游标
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
        // 再来一次:新目录已在,不动
        std::fs::create_dir_all(&old).unwrap();
        assert!(!migrate(&old, &new).unwrap());
        assert!(old.exists());
    }

    #[test]
    fn no_old_dir_is_noop() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!migrate(&tmp.path().join("a"), &tmp.path().join("b")).unwrap());
    }
}
