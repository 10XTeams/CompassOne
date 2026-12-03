//! Version info. The single source of the version number is the workspace version in Cargo.toml; the commit hash and build time are injected by build.rs.

/// Marketing version, e.g. `1.0.0`
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The commit it was built from, e.g. `abc1234` or `abc1234+` (with uncommitted changes)
pub const GIT_COMMIT: &str = env!("VG_GIT_COMMIT");

/// The line at the bottom of the settings window: `v1.0.0 (abc1234+)`. Only the version when the commit is unknown
pub fn label() -> String {
    match GIT_COMMIT {
        "" | "unknown" => format!("v{VERSION}"),
        commit => format!("v{VERSION} ({commit})"),
    }
}

/// Hover tooltip: adds the build time, to tell apart two builds of the same commit
pub fn detail() -> String {
    let built = env!("VG_BUILD_EPOCH")
        .parse::<i64>()
        .ok()
        .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "-".into());
    vg_core::tr!("版本 {VERSION}\n提交 {GIT_COMMIT}\n构建于 {built}", "Version {VERSION}\nCommit {GIT_COMMIT}\nBuilt {built}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_contains_version() {
        assert!(label().starts_with(&format!("v{VERSION}")));
        assert!(detail().contains(VERSION));
    }
}
