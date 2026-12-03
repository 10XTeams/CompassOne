//! System notifications. macOS uses `osascript -e 'display notification'`: zero dependencies, no permission prompt (notifications belong to Script Editor,
//! shown in System Settings as "Script Editor"). Linux uses `notify-send` (silent if missing). Windows not yet supported.
//! All spawn a child process on a background thread, so the watcher thread isn't blocked.

/// Send a notification. Quotes in the title / body are escaped so they can't break the script
pub fn send(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.to_string());
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let script = format!(
                "display notification \"{}\" with title \"{}\"",
                escape_applescript(&body),
                escape_applescript(&title)
            );
            let _ = std::process::Command::new("osascript").arg("-e").arg(script).output();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("notify-send").arg("--app-name=CompassOne").arg(&title).arg(&body).output();
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = (title, body);
        }
    });
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn escape_applescript(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    #[test]
    fn escapes_quotes_and_backslashes() {
        assert_eq!(super::escape_applescript(r#"a "b" \c"#), r#"a \"b\" \\c"#);
    }
}
