//! Runs requests on the client.
//!
//! Shell commands get a fresh shell process each time (like Claude Code's own Bash tool): the working directory carries
//! over between commands, environment variables and shell functions don't. macOS / Linux use the user's zsh/bash as a login
//! shell (so PATH from `.zprofile` applies); Windows uses PowerShell (pwsh if installed).
//!
//! The command text travels in an environment variable and the shell `eval`s / `Invoke-Expression`s it, so no quoting
//! of user text into a script is needed. On timeout or cancel the whole process tree is killed (process group on Unix,
//! `taskkill /T` on Windows).

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use crate::proto::{ClientInfo, Output, Request};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
pub const MAX_TIMEOUT: Duration = Duration::from_secs(600);
/// What reaches the agent: longer output keeps the head and the tail
pub const MAX_OUTPUT_CHARS: usize = 30_000;
const READ_DEFAULT_LINES: usize = 2000;
const MAX_LINE_CHARS: usize = 2000;
const LIST_LIMIT: usize = 1000;

pub fn shell_timeout(ms: Option<u64>) -> Duration {
    ms.map(Duration::from_millis).unwrap_or(DEFAULT_TIMEOUT).clamp(Duration::from_secs(1), MAX_TIMEOUT)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shell {
    PowerShell(String),
    /// zsh or bash (path)
    Posix(String),
}

impl Shell {
    pub fn detect() -> Shell {
        if cfg!(windows) {
            return Shell::PowerShell(if on_path("pwsh.exe") { "pwsh.exe".into() } else { "powershell.exe".into() });
        }
        let user = std::env::var("SHELL").unwrap_or_default();
        let name = Path::new(&user).file_name().and_then(|s| s.to_str()).unwrap_or("");
        if matches!(name, "zsh" | "bash") {
            return Shell::Posix(user);
        }
        // fish / tcsh etc. don't speak POSIX syntax: fall back to a POSIX shell the agent can target
        for sh in ["/bin/zsh", "/bin/bash", "/usr/bin/bash"] {
            if Path::new(sh).exists() {
                return Shell::Posix(sh.into());
            }
        }
        Shell::Posix("/bin/sh".into())
    }

    pub fn name(&self) -> String {
        match self {
            Shell::PowerShell(exe) if exe.starts_with("pwsh") => "PowerShell 7".into(),
            Shell::PowerShell(_) => "Windows PowerShell 5.1".into(),
            Shell::Posix(p) => Path::new(p).file_name().and_then(|s| s.to_str()).unwrap_or("sh").to_string(),
        }
    }
}

pub(crate) fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|d| d.join(program).is_file()))
}

pub fn home_dir() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

pub fn os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

pub fn hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: buf is valid for buf.len() bytes; gethostname NUL-terminates on success
        if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            let name = String::from_utf8_lossy(&buf[..end]).trim_end_matches(".local").to_string();
            if !name.is_empty() {
                return name;
            }
        }
    }
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "client".into())
}

pub struct Executor {
    cwd: Mutex<PathBuf>,
    shell: Shell,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

impl Executor {
    pub fn new(shell: Shell, cwd: PathBuf) -> Executor {
        Executor { cwd: Mutex::new(cwd), shell }
    }

    pub fn cwd(&self) -> PathBuf {
        self.cwd.lock().unwrap().clone()
    }

    pub fn shell(&self) -> &Shell {
        &self.shell
    }

    pub fn info(&self, version: &str) -> ClientInfo {
        ClientInfo {
            hostname: hostname(),
            os: os_name().into(),
            shell: self.shell.name(),
            home: home_dir().to_string_lossy().into_owned(),
            cwd: self.cwd().to_string_lossy().into_owned(),
            version: version.into(),
        }
    }

    /// Blocking; `cancel` is checked while a shell command runs
    pub fn run(&self, req: &Request, cancel: &AtomicBool) -> Output {
        let result = match req {
            Request::Shell { command, timeout_ms } => return self.run_shell(command, shell_timeout(*timeout_ms), cancel),
            Request::ReadFile { path, offset, limit } => self.read_file(path, *offset, *limit),
            Request::WriteFile { path, content } => self.write_file(path, content),
            Request::EditFile { path, old_string, new_string, replace_all } => self.edit_file(path, old_string, new_string, *replace_all),
            Request::ListDir { path } => self.list_dir(path.as_deref()),
        };
        match result {
            Ok(text) => Output::ok(text),
            Err(e) => Output::err(e),
        }
    }

    /// `~` and relative paths resolve against home / the session's working directory
    pub fn resolve(&self, path: &str) -> PathBuf {
        let p = if path == "~" {
            home_dir()
        } else if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
            home_dir().join(rest)
        } else {
            PathBuf::from(path)
        };
        if p.is_absolute() { p } else { self.cwd().join(p) }
    }

    fn run_shell(&self, command: &str, timeout: Duration, cancel: &AtomicBool) -> Output {
        let cwd = self.cwd();
        let cwd_file = std::env::temp_dir().join(format!(
            "vg-link-cwd-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let mut cmd = match &self.shell {
            Shell::Posix(sh) => {
                let mut c = Command::new(sh);
                c.args(["-l", "-c", POSIX_WRAPPER]);
                c
            }
            Shell::PowerShell(exe) => {
                let mut c = Command::new(exe);
                c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"]);
                c.arg(encode_powershell(PS_WRAPPER));
                c
            }
        };
        cmd.env("VG_CMD", command)
            .env("VG_CWD", &cwd)
            .env("VG_CWD_FILE", &cwd_file)
            .env("COMPASSONE_REMOTE", "1")
            .current_dir(if cwd.is_dir() { cwd.clone() } else { home_dir() })
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return Output::err(format!("failed to start {}: {e}", self.shell.name())),
        };

        let capture = Arc::new(Mutex::new(Capture::default()));
        let (done_tx, done_rx) = mpsc::channel();
        for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as _)]
            .into_iter()
            .flatten()
        {
            let (capture, done_tx) = (capture.clone(), done_tx.clone());
            std::thread::spawn(move || {
                let mut pipe = pipe;
                let mut buf = [0u8; 8192];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    capture.lock().unwrap().push(&buf[..n]);
                }
                let _ = done_tx.send(());
            });
        }
        drop(done_tx);

        let start = Instant::now();
        let mut ending = None;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {}
                Err(_) => break None,
            }
            if cancel.load(Ordering::SeqCst) {
                ending = Some("[cancelled; the command was killed]".to_string());
            } else if start.elapsed() > timeout {
                ending = Some(format!("[timed out after {}s; the command was killed]", timeout.as_secs()));
            }
            if ending.is_some() {
                kill_tree(&mut child);
                break child.wait().ok();
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // Background processes started by the command may keep the pipes open: don't wait for them forever
        let deadline = Instant::now() + Duration::from_millis(500);
        for _ in 0..2 {
            if done_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_err() {
                break;
            }
        }

        if let Ok(new_cwd) = std::fs::read_to_string(&cwd_file) {
            let new_cwd = PathBuf::from(new_cwd.trim_start_matches('\u{feff}').trim_end_matches(['\r', '\n']));
            if new_cwd.is_dir() {
                *self.cwd.lock().unwrap() = new_cwd;
            }
        }
        let _ = std::fs::remove_file(&cwd_file);

        let mut text = truncate(&capture.lock().unwrap().text());
        let code = status.and_then(|s| s.code());
        let failed = ending.is_some() || code != Some(0);
        if let Some(end) = ending {
            push_line(&mut text, &end);
        } else if let Some(c) = code.filter(|c| *c != 0) {
            push_line(&mut text, &format!("[exit code {c}]"));
        } else if code.is_none() {
            push_line(&mut text, "[terminated by a signal]");
        }
        if text.is_empty() {
            text = "(no output)".into();
        }
        Output { text, is_error: failed }
    }

    fn read_file(&self, path: &str, offset: Option<usize>, limit: Option<usize>) -> Result<String, String> {
        let p = self.resolve(path);
        let bytes = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        if bytes[..bytes.len().min(8192)].contains(&0) {
            return Ok(format!("{} is a binary file ({} bytes); not shown", p.display(), bytes.len()));
        }
        let text = String::from_utf8_lossy(&bytes);
        if text.is_empty() {
            return Ok(format!("{} is empty", p.display()));
        }
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let start = offset.unwrap_or(1).max(1);
        let limit = limit.unwrap_or(READ_DEFAULT_LINES).max(1);
        if start > lines.len() {
            return Err(format!("{} has only {} lines", p.display(), lines.len()));
        }
        let mut out = String::new();
        for (i, line) in lines.iter().enumerate().skip(start - 1).take(limit) {
            let line = line.trim_end_matches(['\n', '\r']);
            let shown: String = line.chars().take(MAX_LINE_CHARS).collect();
            out.push_str(&format!("{:>6}\t{shown}", i + 1));
            if shown.len() < line.len() {
                out.push_str(" …[line truncated]");
            }
            out.push('\n');
        }
        let end = (start - 1 + limit).min(lines.len());
        if end < lines.len() {
            out.push_str(&format!("[showing lines {start}-{end} of {}; pass offset/limit to read more]\n", lines.len()));
        }
        Ok(out)
    }

    fn write_file(&self, path: &str, content: &str) -> Result<String, String> {
        let p = self.resolve(path);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&p, content).map_err(|e| format!("{}: {e}", p.display()))?;
        Ok(format!("Wrote {} bytes to {}", content.len(), p.display()))
    }

    fn edit_file(&self, path: &str, old: &str, new: &str, replace_all: bool) -> Result<String, String> {
        if old.is_empty() {
            return Err("old_string must not be empty (use remote_write_file to create a file)".into());
        }
        if old == new {
            return Err("old_string and new_string are identical".into());
        }
        let p = self.resolve(path);
        let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        // Windows files often use CRLF while the agent writes LF: retry with CRLF line endings
        let (old, new) = if !text.contains(old) && text.contains("\r\n") && old.contains('\n') && !old.contains("\r\n") {
            (old.replace('\n', "\r\n"), new.replace('\n', "\r\n"))
        } else {
            (old.to_string(), new.to_string())
        };
        let count = text.matches(&old).count();
        if count == 0 {
            return Err(format!("old_string not found in {}", p.display()));
        }
        if count > 1 && !replace_all {
            return Err(format!(
                "old_string matches {count} places in {}; add surrounding context to make it unique, or set replace_all",
                p.display()
            ));
        }
        let updated = if replace_all { text.replace(&old, &new) } else { text.replacen(&old, &new, 1) };
        std::fs::write(&p, updated).map_err(|e| format!("{}: {e}", p.display()))?;
        Ok(format!("Edited {} ({} replacement{})", p.display(), count, if count == 1 { "" } else { "s" }))
    }

    fn list_dir(&self, path: Option<&str>) -> Result<String, String> {
        let p = path.map(|p| self.resolve(p)).unwrap_or_else(|| self.cwd());
        let mut entries: Vec<(bool, String, u64)> = std::fs::read_dir(&p)
            .map_err(|e| format!("{}: {e}", p.display()))?
            .flatten()
            .map(|e| {
                let meta = e.metadata().ok();
                let dir = meta.as_ref().is_some_and(|m| m.is_dir());
                (dir, e.file_name().to_string_lossy().into_owned(), meta.map(|m| m.len()).unwrap_or(0))
            })
            .collect();
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
        let mut out = format!("{}\n", p.display());
        for (dir, name, size) in entries.iter().take(LIST_LIMIT) {
            if *dir {
                out.push_str(&format!("  {name}/\n"));
            } else {
                out.push_str(&format!("  {name}  ({size} bytes)\n"));
            }
        }
        if entries.len() > LIST_LIMIT {
            out.push_str(&format!("[{} more entries not shown]\n", entries.len() - LIST_LIMIT));
        }
        if entries.is_empty() {
            out.push_str("  (empty)\n");
        }
        Ok(out)
    }
}

const POSIX_WRAPPER: &str = r#"cd -- "$VG_CWD" 2>/dev/null || cd
eval "$VG_CMD"
__vg_ec=$?
pwd -P > "$VG_CWD_FILE" 2>/dev/null
exit $__vg_ec
"#;

const PS_WRAPPER: &str = r#"$ErrorActionPreference = 'Continue'
$ProgressPreference = 'SilentlyContinue'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch {}
$OutputEncoding = [System.Text.Encoding]::UTF8
try { Set-Location -LiteralPath $env:VG_CWD } catch {}
$global:LASTEXITCODE = 0
$__vg_errors = $Error.Count
$__vg_failed = $false
try {
  Invoke-Expression $env:VG_CMD | Out-String -Stream -Width 300
} catch {
  [Console]::Error.WriteLine(($_ | Out-String).TrimEnd())
  $__vg_failed = $true
}
$__vg_code = 0
if ($global:LASTEXITCODE) { $__vg_code = $global:LASTEXITCODE }
elseif ($__vg_failed -or $Error.Count -gt $__vg_errors) { $__vg_code = 1 }
try { [System.IO.File]::WriteAllText($env:VG_CWD_FILE, (Get-Location).ProviderPath) } catch {}
exit $__vg_code
"#;

/// `-EncodedCommand`: base64 of the UTF-16LE script
fn encode_powershell(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64(&bytes)
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub(crate) fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        // SAFETY: plain syscall; the child leads its own process group (process_group(0))
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .status();
    }
    let _ = child.kill();
}

/// Keeps the first and last bytes of a possibly huge output
#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
}

const HEAD_BYTES: usize = 48 * 1024;
const TAIL_BYTES: usize = 96 * 1024;

impl Capture {
    fn push(&mut self, mut data: &[u8]) {
        if self.head.len() < HEAD_BYTES {
            let n = (HEAD_BYTES - self.head.len()).min(data.len());
            self.head.extend_from_slice(&data[..n]);
            data = &data[n..];
        }
        self.tail.extend(data);
        while self.tail.len() > TAIL_BYTES {
            let over = self.tail.len() - TAIL_BYTES;
            self.tail.drain(..over);
            self.dropped += over;
        }
    }

    fn text(&self) -> String {
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        let mut s = String::from_utf8_lossy(&self.head).into_owned();
        if self.dropped > 0 {
            s.push_str(&format!("\n…[{} bytes omitted]…\n", self.dropped));
        }
        s.push_str(&String::from_utf8_lossy(&tail));
        // Normalize CRLF and strip trailing blank lines
        s.replace("\r\n", "\n").trim_end().to_string()
    }
}

/// At most [`MAX_OUTPUT_CHARS`]: one third from the start, the rest from the end (errors are usually at the end)
fn truncate(s: &str) -> String {
    let total = s.chars().count();
    if total <= MAX_OUTPUT_CHARS {
        return s.to_string();
    }
    let head_n = MAX_OUTPUT_CHARS / 3;
    let tail_n = MAX_OUTPUT_CHARS - head_n;
    let head: String = s.chars().take(head_n).collect();
    let tail: String = s.chars().skip(total - tail_n).collect();
    format!("{head}\n…[{} characters omitted]…\n{tail}", total - head_n - tail_n)
}

fn push_line(text: &mut String, line: &str) {
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(line);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn exec(dir: &Path) -> Executor {
        Executor::new(Shell::Posix("/bin/zsh".into()), dir.to_path_buf())
    }

    fn sh(e: &Executor, cmd: &str) -> Output {
        e.run(&Request::Shell { command: cmd.into(), timeout_ms: Some(10_000) }, &AtomicBool::new(false))
    }

    #[test]
    fn shell_keeps_cwd_and_reports_exit_codes() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        std::fs::create_dir(dir.join("sub dir")).unwrap();
        let e = exec(&dir);
        let out = sh(&e, "echo hi; echo err >&2");
        assert!(!out.is_error, "{out:?}");
        assert!(out.text.contains("hi") && out.text.contains("err"));
        assert!(!sh(&e, "cd 'sub dir'").is_error);
        assert_eq!(e.cwd(), dir.join("sub dir"));
        assert_eq!(sh(&e, "pwd").text, dir.join("sub dir").to_string_lossy());
        let out = sh(&e, "exit 3");
        assert!(out.is_error && out.text.contains("[exit code 3]"), "{out:?}");
        assert_eq!(sh(&e, "true").text, "(no output)");
        // quotes and dollars pass through untouched
        assert_eq!(sh(&e, r#"printf '%s' "a'b \$HOME""#).text, "a'b $HOME");
    }

    #[test]
    fn shell_timeout_kills_the_process_tree() {
        let dir = tempfile::tempdir().unwrap();
        let e = exec(dir.path());
        let started = Instant::now();
        let out = e.run(&Request::Shell { command: "sleep 30 & sleep 30".into(), timeout_ms: Some(1000) }, &AtomicBool::new(false));
        assert!(out.is_error && out.text.contains("timed out"), "{out:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn file_tools() {
        let dir = tempfile::tempdir().unwrap();
        let e = exec(dir.path());
        let run = |r: Request| e.run(&r, &AtomicBool::new(false));
        assert!(!run(Request::WriteFile { path: "a/b.txt".into(), content: "one\ntwo\ntwo\n".into() }).is_error);
        let read = run(Request::ReadFile { path: "a/b.txt".into(), offset: Some(2), limit: Some(1) });
        assert_eq!(read.text, "     2\ttwo\n[showing lines 2-2 of 3; pass offset/limit to read more]\n");
        let dup = run(Request::EditFile { path: "a/b.txt".into(), old_string: "two".into(), new_string: "2".into(), replace_all: false });
        assert!(dup.is_error && dup.text.contains("matches 2 places"));
        assert!(!run(Request::EditFile { path: "a/b.txt".into(), old_string: "one\ntwo".into(), new_string: "1".into(), replace_all: false }).is_error);
        assert_eq!(std::fs::read_to_string(dir.path().join("a/b.txt")).unwrap(), "1\ntwo\n");
        // CRLF file, LF old_string
        std::fs::write(dir.path().join("w.txt"), "x\r\ny\r\n").unwrap();
        assert!(!run(Request::EditFile { path: "w.txt".into(), old_string: "x\ny".into(), new_string: "z\nw".into(), replace_all: false }).is_error);
        assert_eq!(std::fs::read_to_string(dir.path().join("w.txt")).unwrap(), "z\r\nw\r\n");
        let ls = run(Request::ListDir { path: None });
        assert!(ls.text.contains("  a/\n") && ls.text.contains("w.txt"), "{ls:?}");
    }

    #[test]
    fn helpers() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
        let long = "x".repeat(MAX_OUTPUT_CHARS + 10);
        let t = truncate(&long);
        assert!(t.contains("[10 characters omitted]"));
        let mut c = Capture::default();
        c.push(&vec![b'a'; HEAD_BYTES + TAIL_BYTES + 5]);
        assert!(c.text().contains("[5 bytes omitted]"));
    }
}
