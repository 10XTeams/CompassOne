//! Files of the server computer for both Remote front ends: list a folder, download a file, upload one into a folder.
//!
//! **Scope.** Everything is relative to a pane's *root*: its shell's working directory (the same one the App's Files
//! panel follows), canonicalized. Paths from a device are `/`-separated and relative; absolute paths, `..`, NUL, drive
//! prefixes and anything that resolves outside the root after canonicalization are refused.
//!
//! **Symlinks.** A symlink whose target (fully resolved) is inside the root behaves like its target. One that points
//! outside the root, or is broken, is listed with `blocked: true` and can't be entered, downloaded or written through.
//! Downloads open the canonical path with `O_NOFOLLOW` (the final component can't be swapped for a link), then check where
//! the opened descriptor really is (`F_GETPATH` on macOS, `/proc/self/fd` on Linux) before reading a byte. Uploads create
//! their temporary file with `O_CREAT|O_EXCL|O_NOFOLLOW` and check it the same way.
//!
//! **Uploads** never overwrite: the data goes to a hidden temporary file in the target folder, and only a complete upload
//! is linked in under its name, or `name (1).ext`, `name (2).ext`… when taken. The temporary file is removed on every
//! failure, cancel, revoke or dropped connection ([`Partial`]'s `Drop`).
//!
//! **Revocation.** Every step runs under [`Devices::guard`] after checking that the device still exists ([`Access::hold`]),
//! one chunk at a time: a long transfer doesn't hold the guard while it waits on the network, so revoking never hangs on
//! it, and the next chunk after a revoke fails.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLockReadGuard;

use serde::{Deserialize, Serialize};

use crate::devices::Devices;

/// Bytes per read / write step (one link frame, one guard check)
pub const CHUNK: usize = 128 * 1024;
/// Most entries returned for one folder (sorted first, so the folders and the first names are the ones kept)
pub const MAX_LIST: usize = 5000;

/// One entry of a folder listing (same JSON for the web page and the client)
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub dir: bool,
    /// Bytes (0 for folders)
    pub size: u64,
    /// Unix seconds
    #[serde(default)]
    pub modified: Option<u64>,
    /// Starts with `.`
    #[serde(default)]
    pub hidden: bool,
    /// A symbolic link (shown as what it points to when that is inside the root)
    #[serde(default)]
    pub link: bool,
    /// A link pointing outside the root, or a broken one: can't be opened
    #[serde(default)]
    pub blocked: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Listing {
    /// The root (the pane's working directory) for display, home shortened to `~`
    pub root: String,
    /// The folder listed, relative to the root (`""` = the root), normalized
    pub path: String,
    pub entries: Vec<FileEntry>,
    /// More than [`MAX_LIST`] entries; the rest were left out
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The pane has no known working directory (or it is gone)
    NoRoot,
    /// Absolute, `..`, NUL…
    BadPath,
    /// Not a usable file name for an upload
    BadName,
    /// Resolves outside the pane's folder (e.g. through a symlink)
    Outside,
    NotFound,
    NotDir,
    NotFile,
    /// The device was revoked / Remote turned off
    Revoked,
    Cancelled,
    /// Too many transfers at once
    Busy,
    /// Upload body shorter / longer than announced
    Size,
    Io,
}

/// What went wrong, with a code the front ends translate and a technical detail
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsError {
    pub code: ErrorCode,
    #[serde(default)]
    pub detail: String,
}

impl FsError {
    pub fn new(code: ErrorCode, detail: impl Into<String>) -> FsError {
        FsError { code, detail: detail.into() }
    }

    fn io(e: io::Error) -> FsError {
        match e.kind() {
            io::ErrorKind::NotFound => FsError::new(ErrorCode::NotFound, e.to_string()),
            _ => FsError::new(ErrorCode::Io, e.to_string()),
        }
    }

    /// Message for people: (Chinese, English)
    pub fn text(&self) -> (String, String) {
        let (zh, en) = match self.code {
            ErrorCode::NoRoot => ("这个窗格的工作目录未知", "This pane's working directory is unknown"),
            ErrorCode::BadPath => ("路径不合法", "Invalid path"),
            ErrorCode::BadName => ("文件名不合法", "Invalid file name"),
            ErrorCode::Outside => ("超出了这个窗格的工作目录", "Outside this pane's working directory"),
            ErrorCode::NotFound => ("找不到这个文件或文件夹", "File or folder not found"),
            ErrorCode::NotDir => ("不是文件夹", "Not a folder"),
            ErrorCode::NotFile => ("不是普通文件", "Not a regular file"),
            ErrorCode::Revoked => ("这台设备已被撤销,或远程已关闭", "This device was revoked, or Remote was turned off"),
            ErrorCode::Cancelled => ("已取消", "Cancelled"),
            ErrorCode::Busy => ("同时传输的文件太多,请稍后再试", "Too many transfers at once; try again shortly"),
            ErrorCode::Size => ("传输不完整", "Transfer incomplete"),
            ErrorCode::Io => ("读写失败", "Read / write failed"),
        };
        let with = |s: &str| if self.detail.is_empty() || !matches!(self.code, ErrorCode::Io | ErrorCode::Size) { s.to_string() } else { format!("{s}: {}", self.detail) };
        (with(zh), with(en))
    }
}

impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.detail)
    }
}

/// Who is acting: every file operation checks, under the device guard, that this device still exists and Remote is
/// still on (and that the transfer wasn't cancelled)
pub struct Access<'a> {
    pub devices: &'a Devices,
    pub device: &'a str,
    /// The front end stopped (Remote turned off)
    pub closed: &'a AtomicBool,
    pub cancel: Option<&'a AtomicBool>,
}

impl<'a> Access<'a> {
    /// Take the guard and check: hold it only for one short step (never while waiting on the network)
    pub fn hold(&self) -> Result<RwLockReadGuard<'a, ()>, FsError> {
        let g = self.devices.guard();
        if self.closed.load(Ordering::SeqCst) || self.devices.get(self.device).is_none() {
            return Err(FsError::new(ErrorCode::Revoked, ""));
        }
        if self.cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err(FsError::new(ErrorCode::Cancelled, ""));
        }
        Ok(g)
    }
}

/// The pane's root: its working directory, canonicalized
pub fn root_of(cwd: Option<PathBuf>) -> Result<PathBuf, FsError> {
    let cwd = cwd.ok_or_else(|| FsError::new(ErrorCode::NoRoot, ""))?;
    let root = fs::canonicalize(&cwd).map_err(|e| FsError::new(ErrorCode::NoRoot, e.to_string()))?;
    if !root.is_dir() {
        return Err(FsError::new(ErrorCode::NoRoot, "not a folder"));
    }
    Ok(root)
}

/// The parts of a relative path. Empty parts and `.` are skipped; `..`, NUL, absolute paths and (Windows) drive /
/// stream syntax are refused
pub fn parts(rel: &str) -> Result<Vec<&str>, FsError> {
    let bad = || FsError::new(ErrorCode::BadPath, rel.to_string());
    if rel.contains('\0') || rel.starts_with('/') || rel.starts_with('\\') {
        return Err(bad());
    }
    let mut out = Vec::new();
    for part in rel.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || (cfg!(windows) && (part.contains('\\') || part.contains(':'))) {
            return Err(bad());
        }
        // Exactly one normal component (catches prefixes like `C:` and anything else the platform treats specially)
        let mut comps = Path::new(part).components();
        if !matches!((comps.next(), comps.next()), (Some(Component::Normal(_)), None)) {
            return Err(bad());
        }
        out.push(part);
    }
    Ok(out)
}

/// `rel` inside `root` (canonical): the real path, which must still be inside the root
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf, FsError> {
    let mut path = root.to_path_buf();
    for part in parts(rel)? {
        path.push(part);
    }
    let real = fs::canonicalize(&path).map_err(FsError::io)?;
    if !real.starts_with(root) {
        return Err(FsError::new(ErrorCode::Outside, rel.to_string()));
    }
    Ok(real)
}

/// Same order as the App's Files panel: case-insensitive, ties by exact name
pub fn name_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

/// Folders first, then by name
pub fn sort_entries(entries: &mut [FileEntry]) {
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| name_cmp(&a.name, &b.name)));
}

fn unix_secs(t: io::Result<std::time::SystemTime>) -> Option<u64> {
    t.ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// `/Users/me/proj` → `~/proj`
pub fn display_root(root: &Path) -> String {
    let home = crate::exec::home_dir();
    let home = fs::canonicalize(&home).unwrap_or(home);
    match root.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.to_string_lossy().replace('\\', "/")),
        Err(_) => root.to_string_lossy().into_owned(),
    }
}

/// List `rel` under the pane's root. `cwd` is read under the guard. Hidden entries only when `hidden`
pub fn list(access: &Access, cwd: impl FnOnce() -> Option<PathBuf>, rel: &str, hidden: bool) -> Result<Listing, FsError> {
    let _g = access.hold()?;
    let root = root_of(cwd())?;
    let dir = resolve(&root, rel)?;
    if !dir.is_dir() {
        return Err(FsError::new(ErrorCode::NotDir, rel.to_string()));
    }
    let mut entries = Vec::new();
    for e in fs::read_dir(&dir).map_err(FsError::io)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let is_hidden = name.starts_with('.');
        if is_hidden && !hidden {
            continue;
        }
        let Ok(lmeta) = fs::symlink_metadata(e.path()) else { continue };
        let mut entry = FileEntry { name, hidden: is_hidden, ..FileEntry::default() };
        let meta = if lmeta.file_type().is_symlink() {
            entry.link = true;
            match fs::canonicalize(e.path()) {
                Ok(target) if target.starts_with(&root) => fs::metadata(&target).ok(),
                _ => None,
            }
        } else {
            Some(lmeta)
        };
        match meta {
            Some(m) => {
                entry.dir = m.is_dir();
                entry.size = if entry.dir { 0 } else { m.len() };
                entry.modified = unix_secs(m.modified());
            }
            None => entry.blocked = true,
        }
        entries.push(entry);
    }
    sort_entries(&mut entries);
    let truncated = entries.len() > MAX_LIST;
    entries.truncate(MAX_LIST);
    Ok(Listing { root: display_root(&root), path: parts(rel)?.join("/"), entries, truncated })
}

/// A file being read for a download (a byte range of it)
pub struct Download {
    file: File,
    /// File name (last part of the path)
    pub name: String,
    /// Whole file size
    pub size: u64,
    /// Bytes still to send of the requested range
    left: u64,
}

/// Open `rel` for download: must be a regular file inside the root
pub fn open_download(access: &Access, cwd: impl FnOnce() -> Option<PathBuf>, rel: &str) -> Result<Download, FsError> {
    let _g = access.hold()?;
    let root = root_of(cwd())?;
    let name = parts(rel)?.last().map(|s| s.to_string()).ok_or_else(|| FsError::new(ErrorCode::NotFile, ""))?;
    let path = resolve(&root, rel)?;
    if !fs::metadata(&path).map_err(FsError::io)?.is_file() {
        return Err(FsError::new(ErrorCode::NotFile, rel.to_string()));
    }
    let file = open_read_nofollow(&path).map_err(FsError::io)?;
    check_opened(&file, &root)?;
    let size = file.metadata().map_err(FsError::io)?.len();
    Ok(Download { file, name, size, left: size })
}

impl Download {
    /// Send only `start..start+len` (HTTP Range); `start` must be < size
    pub fn range(&mut self, start: u64, len: u64) -> Result<(), FsError> {
        self.file.seek(SeekFrom::Start(start)).map_err(FsError::io)?;
        self.left = len.min(self.size.saturating_sub(start));
        Ok(())
    }

    /// Bytes of the range not read yet
    pub fn left(&self) -> u64 {
        self.left
    }

    /// Next piece (0 = done). Checks the device first: nothing is read after a revoke
    pub fn read_chunk(&mut self, access: &Access, buf: &mut [u8]) -> Result<usize, FsError> {
        if self.left == 0 {
            return Ok(0);
        }
        let _g = access.hold()?;
        let want = buf.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.file.read(&mut buf[..want]).map_err(FsError::io)?;
        if n == 0 {
            return Err(FsError::new(ErrorCode::Size, "the file got shorter while it was being sent"));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// A file being written: a hidden temporary file in the target folder until [`Partial::commit`] links it in under a free
/// name. Dropping it before that removes the temporary file
pub struct Partial {
    dir: PathBuf,
    name: String,
    tmp: Option<PathBuf>,
    file: Option<File>,
    pub written: u64,
}

impl Partial {
    /// Start writing `name` into `dir` (no checks of `dir` here: callers resolve it first)
    pub fn create(dir: &Path, name: &str) -> io::Result<Partial> {
        for _ in 0..8 {
            let tmp = dir.join(format!(".compassone-{}.part", &crate::pair::new_nonce()[..16]));
            match create_new_nofollow(&tmp) {
                Ok(file) => return Ok(Partial { dir: dir.to_path_buf(), name: name.to_string(), tmp: Some(tmp), file: Some(file), written: 0 }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("no free temporary name"))
    }

    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let f = self.file.as_mut().ok_or_else(|| io::Error::other("closed"))?;
        f.write_all(data)?;
        self.written += data.len() as u64;
        Ok(())
    }

    /// Flush, then put it in place under its name or the first free `name (n).ext`; returns the final path
    pub fn commit(mut self) -> io::Result<PathBuf> {
        if let Some(f) = self.file.take() {
            f.sync_all()?;
        }
        let tmp = self.tmp.clone().ok_or_else(|| io::Error::other("closed"))?;
        let path = place_unique(&tmp, &self.dir, &self.name)?;
        self.tmp = None;
        Ok(path)
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        self.file = None;
        if let Some(tmp) = self.tmp.take() {
            let _ = fs::remove_file(tmp);
        }
    }
}

/// `report.pdf` → `report (2).pdf`; `.bashrc` → `.bashrc (2)`; `a.tar.gz` → `a.tar (2).gz`
pub fn numbered(name: &str, n: u32) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => format!("{} ({n}){}", &name[..i], &name[i..]),
        _ => format!("{name} ({n})"),
    }
}

/// Move `tmp` to `dir/name`, or `name (1)…` when taken; never replaces an existing file. A hard link is the atomic
/// "create only if absent"; file systems without hard links fall back to check-then-rename
fn place_unique(tmp: &Path, dir: &Path, name: &str) -> io::Result<PathBuf> {
    for n in 0..10_000 {
        let candidate = if n == 0 { name.to_string() } else { numbered(name, n) };
        let dest = dir.join(&candidate);
        match fs::hard_link(tmp, &dest) {
            Ok(()) => {
                let _ = fs::remove_file(tmp);
                return Ok(dest);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                if fs::symlink_metadata(&dest).is_ok() {
                    continue;
                }
                fs::rename(tmp, &dest)?;
                return Ok(dest);
            }
        }
    }
    Err(io::Error::other("no free name"))
}

/// A name a device may give an uploaded file: one plain path component
pub fn check_name(name: &str) -> Result<(), FsError> {
    let bad = || FsError::new(ErrorCode::BadName, name.to_string());
    if name.is_empty() || name.len() > 255 || name == "." || name == ".." || name.chars().any(|c| c.is_control() || c == '/' || c == '\\') {
        return Err(bad());
    }
    if cfg!(windows) && (name.chars().any(|c| "<>:\"|?*".contains(c)) || name.ends_with('.') || name.ends_with(' ')) {
        return Err(bad());
    }
    let mut comps = Path::new(name).components();
    if !matches!((comps.next(), comps.next()), (Some(Component::Normal(_)), None)) {
        return Err(bad());
    }
    Ok(())
}

/// A file arriving from a device into a folder inside a pane's root
pub struct Upload {
    partial: Partial,
    /// Announced size
    pub size: u64,
}

/// Start an upload of `name` (`size` bytes) into the folder `rel_dir`
pub fn begin_upload(access: &Access, cwd: impl FnOnce() -> Option<PathBuf>, rel_dir: &str, name: &str, size: u64) -> Result<Upload, FsError> {
    let _g = access.hold()?;
    check_name(name)?;
    let root = root_of(cwd())?;
    let dir = resolve(&root, rel_dir)?;
    if !dir.is_dir() {
        return Err(FsError::new(ErrorCode::NotDir, rel_dir.to_string()));
    }
    let partial = Partial::create(&dir, name).map_err(FsError::io)?;
    if let Some(f) = &partial.file {
        check_opened(f, &root)?;
    }
    Ok(Upload { partial, size })
}

impl Upload {
    pub fn written(&self) -> u64 {
        self.partial.written
    }

    /// Write the next piece (checks the device first; more than announced is an error)
    pub fn write_chunk(&mut self, access: &Access, data: &[u8]) -> Result<(), FsError> {
        let _g = access.hold()?;
        if self.partial.written + data.len() as u64 > self.size {
            return Err(FsError::new(ErrorCode::Size, "more data than announced"));
        }
        self.partial.write(data).map_err(FsError::io)
    }

    /// All bytes arrived: put the file in place. Returns the name it got
    pub fn finish(self, access: &Access) -> Result<String, FsError> {
        let _g = access.hold()?;
        if self.partial.written != self.size {
            return Err(FsError::new(ErrorCode::Size, format!("{} of {} bytes", self.partial.written, self.size)));
        }
        let path = self.partial.commit().map_err(FsError::io)?;
        Ok(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
    }
}

#[cfg(unix)]
fn open_read_nofollow(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // O_NONBLOCK: a FIFO swapped in after the check can't hang the open (no effect on regular files)
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(file)
}

#[cfg(windows)]
fn open_read_nofollow(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_OPEN_REPARSE_POINT: open a link itself instead of its target, then refuse it
    let file = fs::OpenOptions::new().read(true).custom_flags(0x0020_0000).open(path)?;
    let meta = file.metadata()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn open_read_nofollow(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(unix)]
fn create_new_nofollow(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new().write(true).create_new(true).custom_flags(libc::O_NOFOLLOW).mode(0o644).open(path)
}

#[cfg(not(unix))]
fn create_new_nofollow(path: &Path) -> io::Result<File> {
    // create_new fails on an existing name, links included
    fs::OpenOptions::new().write(true).create_new(true).open(path)
}

/// Where an open file really is (None where the platform can't tell)
#[cfg(target_os = "macos")]
fn opened_path(file: &File) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::io::AsRawFd;
    let mut buf = vec![0u8; libc::PATH_MAX as usize + 1];
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
        return None;
    }
    let len = buf.iter().position(|&b| b == 0)?;
    buf.truncate(len);
    Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

#[cfg(target_os = "linux")]
fn opened_path(file: &File) -> Option<PathBuf> {
    use std::os::unix::io::AsRawFd;
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn opened_path(_file: &File) -> Option<PathBuf> {
    None
}

/// After opening: the descriptor must really be inside the root (closes the race between canonicalize and open)
fn check_opened(file: &File, root: &Path) -> Result<(), FsError> {
    match opened_path(file) {
        Some(p) if !p.starts_with(root) => Err(FsError::new(ErrorCode::Outside, p.to_string_lossy().into_owned())),
        _ => Ok(()),
    }
}

/// Content-Type for a download (enough for browsers to pick the right app; everything else is octet-stream)
pub fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "txt" | "log" | "md" | "csv" | "rs" | "py" | "js" | "ts" | "sh" | "toml" | "yaml" | "yml" | "ini" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "html" | "htm" => "text/html; charset=utf-8",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "heic" => "image/heic",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        _ => "application/octet-stream",
    }
}

/// Standard base64 with padding (file chunks inside JSON link frames)
pub mod b64 {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode(data: &[u8]) -> String {
        let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
        for chunk in data.chunks(3) {
            let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
                if i <= chunk.len() {
                    out.push(ALPHABET[(n >> shift) as usize & 63] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    pub fn decode(s: &str) -> Option<Vec<u8>> {
        fn val(c: u8) -> Option<u32> {
            Some(match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            } as u32)
        }
        let s = s.as_bytes();
        if !s.len().is_multiple_of(4) {
            return None;
        }
        let mut out = Vec::with_capacity(s.len() / 4 * 3);
        for (i, q) in s.chunks(4).enumerate() {
            let last = i == s.len() / 4 - 1;
            let pad = q.iter().rev().take_while(|&&c| c == b'=').count();
            if pad > 2 || (pad > 0 && !last) {
                return None;
            }
            let mut n = 0u32;
            for &c in &q[..4 - pad] {
                n = (n << 6) | val(c)?;
            }
            n <<= 6 * pad as u32;
            let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
            out.extend_from_slice(&bytes[..3 - pad]);
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::Kind;

    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        outside: PathBuf,
        devices: Devices,
        device: String,
        closed: AtomicBool,
    }

    impl Fixture {
        fn new() -> Fixture {
            let tmp = tempfile::tempdir().unwrap();
            let base = tmp.path().canonicalize().unwrap();
            let root = base.join("root");
            let outside = base.join("outside");
            fs::create_dir_all(root.join("sub/deeper")).unwrap();
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("secret.txt"), "secret").unwrap();
            fs::write(root.join("b.txt"), "bee").unwrap();
            fs::write(root.join("A.md"), "a").unwrap();
            fs::write(root.join("file10"), "").unwrap();
            fs::write(root.join(".hidden"), "h").unwrap();
            fs::write(root.join("sub/inner.txt"), "inner").unwrap();
            let devices = Devices::in_memory();
            let (d, _) = devices.add(Kind::Web, "t", None);
            Fixture { _tmp: tmp, root, outside, devices, device: d.id, closed: AtomicBool::new(false) }
        }

        fn access(&self) -> Access<'_> {
            Access { devices: &self.devices, device: &self.device, closed: &self.closed, cancel: None }
        }

        fn cwd(&self) -> impl FnOnce() -> Option<PathBuf> {
            let r = self.root.clone();
            move || Some(r)
        }

        fn names(&self, rel: &str, hidden: bool) -> Vec<String> {
            list(&self.access(), self.cwd(), rel, hidden).unwrap().entries.into_iter().map(|e| e.name).collect()
        }

        /// Files in `dir` (temporary upload files included)
        fn dir_names(dir: &Path) -> Vec<String> {
            let mut v: Vec<String> = fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            v.sort();
            v
        }
    }

    fn code<T>(r: Result<T, FsError>) -> ErrorCode {
        match r {
            Ok(_) => panic!("should fail"),
            Err(e) => e.code,
        }
    }

    #[test]
    fn lists_folders_first_by_name_and_hides_dotfiles() {
        let f = Fixture::new();
        fs::create_dir(f.root.join("Zeta")).unwrap();
        fs::create_dir(f.root.join("alpha")).unwrap();
        assert_eq!(f.names("", false), ["alpha", "sub", "Zeta", "A.md", "b.txt", "file10"]);
        assert_eq!(f.names("", true), ["alpha", "sub", "Zeta", ".hidden", "A.md", "b.txt", "file10"]);
        let l = list(&f.access(), f.cwd(), "./sub//", true).unwrap();
        assert_eq!(l.path, "sub");
        assert_eq!(l.entries.iter().map(|e| (e.name.as_str(), e.dir, e.size)).collect::<Vec<_>>(), [("deeper", true, 0), ("inner.txt", false, 5)]);
        assert!(l.entries[1].modified.is_some());
        let hidden = list(&f.access(), f.cwd(), "", true).unwrap().entries.into_iter().find(|e| e.name == ".hidden").unwrap();
        assert!(hidden.hidden);
    }

    #[test]
    fn refuses_paths_outside_the_root() {
        let f = Fixture::new();
        let a = f.access();
        for bad in ["..", "sub/../..", "../outside", "/etc", "\\x", "sub/\0x", "a\0"] {
            assert_eq!(code(list(&a, f.cwd(), bad, false)), ErrorCode::BadPath, "{bad:?}");
            assert_eq!(code(open_download(&a, f.cwd(), bad)), ErrorCode::BadPath, "{bad:?}");
            assert_eq!(code(begin_upload(&a, f.cwd(), bad, "x", 1)), ErrorCode::BadPath, "{bad:?}");
        }
        // ".." inside a name is just a name
        fs::write(f.root.join("a..b"), "ok").unwrap();
        assert_eq!(open_download(&a, f.cwd(), "a..b").unwrap().size, 2);
        assert_eq!(code(list(&a, f.cwd(), "missing", false)), ErrorCode::NotFound);
        assert_eq!(code(list(&a, f.cwd(), "b.txt", false)), ErrorCode::NotDir);
        assert_eq!(code(open_download(&a, f.cwd(), "sub")), ErrorCode::NotFile);
        assert_eq!(code(open_download(&a, f.cwd(), "")), ErrorCode::NotFile);
        assert_eq!(code(list(&a, || None, "", false)), ErrorCode::NoRoot);
        assert_eq!(code(list(&a, || Some(f.root.join("gone")), "", false)), ErrorCode::NoRoot);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_of_the_root_are_shown_but_never_followed() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let a = f.access();
        symlink(&f.outside, f.root.join("out-dir")).unwrap();
        symlink(f.outside.join("secret.txt"), f.root.join("out-file")).unwrap();
        symlink("/nonexistent/x", f.root.join("broken")).unwrap();
        symlink(f.root.join("sub"), f.root.join("in-dir")).unwrap();
        symlink("b.txt", f.root.join("in-file")).unwrap();
        let l = list(&a, f.cwd(), "", false).unwrap();
        let get = |n: &str| l.entries.iter().find(|e| e.name == n).unwrap().clone();
        for n in ["out-dir", "out-file", "broken"] {
            let e = get(n);
            assert!(e.link && e.blocked && !e.dir && e.size == 0, "{e:?}");
        }
        assert!(get("in-dir").dir && !get("in-dir").blocked);
        assert_eq!(get("in-file").size, 3);

        assert_eq!(code(list(&a, f.cwd(), "out-dir", false)), ErrorCode::Outside);
        assert_eq!(code(open_download(&a, f.cwd(), "out-file")), ErrorCode::Outside);
        assert_eq!(code(open_download(&a, f.cwd(), "out-dir/secret.txt")), ErrorCode::Outside);
        assert_eq!(code(begin_upload(&a, f.cwd(), "out-dir", "x.txt", 1)), ErrorCode::Outside);
        assert!(!f.outside.join("x.txt").exists());
        // Links that stay inside work
        assert_eq!(f.names("in-dir", false), ["deeper", "inner.txt"]);
        assert_eq!(open_download(&a, f.cwd(), "in-file").unwrap().size, 3);

        // The after-open check catches a descriptor that ended up outside (what a swapped path component would give)
        let stray = File::open(f.outside.join("secret.txt")).unwrap();
        assert_eq!(code(check_opened(&stray, &f.root)), ErrorCode::Outside);
        assert!(check_opened(&File::open(f.root.join("b.txt")).unwrap(), &f.root).is_ok());

        // The root itself reached through a link is fine (pane cwd under a symlinked folder)
        let alias = f.outside.parent().unwrap().join("alias");
        symlink(&f.root, &alias).unwrap();
        assert!(list(&a, || Some(alias.clone()), "sub", false).is_ok());
    }

    #[test]
    fn downloads_read_in_chunks_and_ranges() {
        let f = Fixture::new();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(f.root.join("sub/big.bin"), &data).unwrap();
        let a = f.access();
        let mut d = open_download(&a, f.cwd(), "sub/big.bin").unwrap();
        assert_eq!((d.name.as_str(), d.size), ("big.bin", 300_000));
        let mut got = Vec::new();
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = d.read_chunk(&a, &mut buf).unwrap();
            if n == 0 {
                break;
            }
            assert!(n <= CHUNK);
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, data);
        let mut d = open_download(&a, f.cwd(), "sub/big.bin").unwrap();
        d.range(299_990, 100).unwrap();
        let n = d.read_chunk(&a, &mut buf).unwrap();
        assert_eq!(&buf[..n], &data[299_990..]);
        assert_eq!(d.read_chunk(&a, &mut buf).unwrap(), 0);
    }

    #[test]
    fn uploads_never_overwrite_and_leave_nothing_behind_on_failure() {
        let f = Fixture::new();
        let a = f.access();
        let put = |name: &str, body: &[u8]| {
            let mut u = begin_upload(&a, f.cwd(), "sub", name, body.len() as u64).unwrap();
            for c in body.chunks(3) {
                u.write_chunk(&a, c).unwrap();
            }
            u.finish(&a).unwrap()
        };
        assert_eq!(put("inner.txt", b"new"), "inner (1).txt");
        assert_eq!(put("inner.txt", b"newer"), "inner (2).txt");
        assert_eq!(put("报告.pdf", b"pdf"), "报告.pdf");
        assert_eq!(put(".env", b"x"), ".env");
        assert_eq!(put(".env", b"y"), ".env (1)");
        assert_eq!(fs::read(f.root.join("sub/inner.txt")).unwrap(), b"inner", "original untouched");
        assert_eq!(fs::read(f.root.join("sub/inner (2).txt")).unwrap(), b"newer");

        // Bad names
        for bad in ["", ".", "..", "a/b", "a\\b", "x\0", "line\nbreak", &"n".repeat(256)] {
            assert_eq!(code(begin_upload(&a, f.cwd(), "", bad, 1)), ErrorCode::BadName, "{bad:?}");
        }
        // Aborted (dropped), too long, too short: no file, no temporary file
        let before = Fixture::dir_names(&f.root.join("sub"));
        let mut u = begin_upload(&a, f.cwd(), "sub", "half.bin", 10).unwrap();
        u.write_chunk(&a, b"12345").unwrap();
        assert!(Fixture::dir_names(&f.root.join("sub")).iter().any(|n| n.ends_with(".part")), "temporary file while writing");
        drop(u);
        let mut u = begin_upload(&a, f.cwd(), "sub", "long.bin", 2).unwrap();
        assert_eq!(code(u.write_chunk(&a, b"123")), ErrorCode::Size);
        drop(u);
        let mut u = begin_upload(&a, f.cwd(), "sub", "short.bin", 4).unwrap();
        u.write_chunk(&a, b"12").unwrap();
        assert_eq!(code(u.finish(&a)), ErrorCode::Size);
        assert_eq!(Fixture::dir_names(&f.root.join("sub")), before);
    }

    #[test]
    fn revoking_stops_transfers_between_chunks() {
        let f = Fixture::new();
        fs::write(f.root.join("big"), vec![7u8; 3 * CHUNK]).unwrap();
        let a = f.access();
        let mut d = open_download(&a, f.cwd(), "big").unwrap();
        let mut up = begin_upload(&a, f.cwd(), "", "up.bin", 10).unwrap();
        let mut buf = vec![0u8; CHUNK];
        assert_eq!(d.read_chunk(&a, &mut buf).unwrap(), CHUNK);
        up.write_chunk(&a, b"12345").unwrap();
        assert!(f.devices.revoke(&f.device));
        assert_eq!(code(d.read_chunk(&a, &mut buf)), ErrorCode::Revoked);
        assert_eq!(code(up.write_chunk(&a, b"67890")), ErrorCode::Revoked);
        drop(up);
        assert!(!Fixture::dir_names(&f.root).iter().any(|n| n.ends_with(".part") || n == "up.bin"));
        assert_eq!(code(list(&a, f.cwd(), "", false)), ErrorCode::Revoked);

        // Remote turned off, or the transfer cancelled
        let f = Fixture::new();
        let cancel = AtomicBool::new(false);
        let a = Access { cancel: Some(&cancel), ..f.access() };
        let mut d = open_download(&a, f.cwd(), "b.txt").unwrap();
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(code(d.read_chunk(&a, &mut buf)), ErrorCode::Cancelled);
        f.closed.store(true, Ordering::SeqCst);
        assert_eq!(code(list(&f.access(), f.cwd(), "", false)), ErrorCode::Revoked);
    }

    #[test]
    fn numbered_names_and_listing_cap() {
        assert_eq!(numbered("report.pdf", 2), "report (2).pdf");
        assert_eq!(numbered("a.tar.gz", 1), "a.tar (1).gz");
        assert_eq!(numbered(".bashrc", 1), ".bashrc (1)");
        assert_eq!(numbered("Makefile", 3), "Makefile (3)");
        let f = Fixture::new();
        for i in 0..MAX_LIST + 3 {
            fs::write(f.root.join(format!("f{i}")), "").unwrap();
        }
        let l = list(&f.access(), f.cwd(), "", false).unwrap();
        assert!(l.truncated && l.entries.len() == MAX_LIST && l.entries[0].dir);
    }

    #[test]
    fn base64_round_trips() {
        for len in 0..40 {
            let data: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(b64::decode(&b64::encode(&data)).unwrap(), data);
        }
        assert_eq!(b64::encode(b"hello"), "aGVsbG8=");
        assert_eq!(b64::decode("aGVsbG8=").unwrap(), b"hello");
        assert!(b64::decode("aGVsbG8").is_none() && b64::decode("a=GV").is_none() && b64::decode("aG!s").is_none());
    }
}
