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

/// 把更名前的旧目录搬到新目录(配置、设置、模型、历史、用量台账一起带走)。应在读任何配置之前调用一次。
/// 新目录还不存在时整体改名;已存在(比如被提前建出来)时逐项合并,见 [`merge_into`]。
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

/// 旧目录里有、新目录没有的项直接改名过去;两边都是目录就往里递归;同名文件以新目录为准、旧的留在原处。
/// 搬空的旧目录随手删掉,所以旧目录最后只剩冲突时没搬的东西(没有就整个消失)。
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
    let _ = std::fs::remove_dir(old); // 只删空目录
    Ok(())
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
        // 新目录被提前建出来了(比如跑过一次测试)
        std::fs::create_dir_all(new.join("history")).unwrap();
        std::fs::write(new.join("history/b.log"), "new").unwrap();
        std::fs::write(new.join("input-color"), "#new").unwrap();

        assert!(migrate(&old, &new).unwrap());
        assert_eq!(std::fs::read_to_string(new.join("models/ggml-base.bin")).unwrap(), "m");
        assert!(new.join("settings.json").exists());
        assert!(new.join("history/a.log").exists() && new.join("history/b.log").exists());
        assert_eq!(std::fs::read_to_string(new.join("input-color")).unwrap(), "#new");
        // 冲突的那个文件留在旧目录,其余都搬走了
        assert!(old.join("input-color").exists());
        assert!(!old.join("models").exists() && !old.join("history").exists());
        // 没冲突时旧目录整个消失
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
