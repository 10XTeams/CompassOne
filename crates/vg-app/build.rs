//! Injects the git commit into the binary (env `VG_GIT_COMMIT`); the bottom of the settings window shows `v1.0.0 (abc1234+)`.
//! The marketing version doesn't change between builds, so it alone can't tell old from new; only the commit shows whether the running .app has a given fix.
//! A trailing `+` means the build had uncommitted changes.
//!
//! Packaging scripts (make-app.sh / CI) set `VG_GIT_COMMIT` directly, which is used as-is; otherwise ask git.
//! During development `cargo run` only recomputes when HEAD or the index changes, so the `+` may lag -- trust the packaged build.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    println!("cargo:rerun-if-env-changed=VG_GIT_COMMIT");
    let commit = match std::env::var("VG_GIT_COMMIT") {
        Ok(c) if !c.is_empty() => c,
        _ => {
            if let Some(dir) = git(&["rev-parse", "--git-dir"]) {
                println!("cargo:rerun-if-changed={dir}/HEAD");
                println!("cargo:rerun-if-changed={dir}/index");
            }
            let short = git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".into());
            let dirty = git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
            format!("{short}{}", if dirty { "+" } else { "" })
        }
    };
    println!("cargo:rustc-env=VG_GIT_COMMIT={commit}");

    // Build time (Unix seconds), to tell apart two builds of the same commit; formatted with chrono for display
    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    println!("cargo:rustc-env=VG_BUILD_EPOCH={epoch}");
}
