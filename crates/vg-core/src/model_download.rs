//! One-click download of models for the built-in whisper (whisper.cpp's ggml format).
//!
//! - **Two download sources tried in order**: huggingface.co, then the China mirror hf-mirror.com if it can't connect (files are byte-identical on both).
//! - **Resumable**: writes `<file name>.part` first; after an interruption, resumes from the existing length (HTTP Range), even after switching sources.
//! - **Auto-reconnect**: if the transfer drops midway and this connection downloaded something, reconnect to the same source right away and continue (unlimited times);
//!   only switch to the next source after several attempts in a row with no progress at all. A file of hundreds of MB dropping a few times on a flaky network is normal; users shouldn't have to click retry each time.
//!   `.part` doesn't end in `.bin`, so a half-downloaded file is never loaded as a model.
//! - **Verification**: the length must match what the server reported, and the header must be the ggml magic `lmgg` (so an error page isn't saved as a model);
//!   only then is it renamed to the final file name.
//! - **Proxy**: environment variables (`HTTPS_PROXY` etc.) take precedence; otherwise on macOS the system proxy is read (`scutil --proxy`) --
//!   an App launched from Finder has no shell environment variables, and huggingface usually needs a proxy in China.
//!   Local addresses always connect directly.
//!
//! The download runs on a background thread; the UI reads [`Download::phase`] every frame to show progress.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::i18n::{t, Bilingual};

/// A downloadable model
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    /// File name, also the last segment of the download URL
    pub file: &'static str,
    pub title: Bilingual,
    /// Size in bytes (measured on both sources in 2026-11), shown before downloading; progress uses the length the server reports
    pub bytes: u64,
    pub note: Bilingual,
}

/// Available models; the first is the recommended one
pub const MODELS: &[ModelSpec] = &[
    ModelSpec {
        file: "ggml-large-v3-turbo-q5_0.bin",
        title: Bilingual::new("large-v3-turbo 量化版", "large-v3-turbo (quantized)"),
        bytes: 574_041_195,
        note: Bilingual::new("中英文都准,体积适中", "Accurate for Chinese and English, moderate size"),
    },
    ModelSpec {
        file: "ggml-large-v3-turbo.bin",
        title: Bilingual::new("large-v3-turbo", "large-v3-turbo"),
        bytes: 1_624_555_275,
        note: Bilingual::new(
            "和上面同一个模型的完整精度,略准,体积约三倍",
            "Full precision of the above: a bit more accurate, ~3× larger",
        ),
    },
    ModelSpec {
        file: "ggml-small.bin",
        title: Bilingual::new("small", "small"),
        bytes: 487_601_967,
        note: Bilingual::new("中文够用,识别更快", "Good enough for Chinese, faster"),
    },
    ModelSpec {
        file: "ggml-base.bin",
        title: Bilingual::new("base", "base"),
        bytes: 147_951_465,
        note: Bilingual::new("最小最快,适合只说英文", "Smallest and fastest, best for English only"),
    },
];

/// Download sources, tried in order
pub const SOURCES: &[&str] = &[
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/",
    "https://hf-mirror.com/ggerganov/whisper.cpp/resolve/main/",
];

/// After this many attempts in a row on one source without downloading anything, switch to the next source
const MAX_STALLED_ATTEMPTS: u32 = 3;
/// How long to wait between reconnects (only when there was no progress; reconnect immediately after progress)
const RETRY_DELAY: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(3) };

/// ggml model file header: uint32 0x67676d6c written little-endian
const GGML_MAGIC: &[u8; 4] = b"lmgg";

/// Which stage the download is at
#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// Connecting to a download source (host name)
    Connecting(String),
    /// Transfer interrupted; reconnecting to the same source right away to continue
    Retrying { host: String, reason: String },
    Downloading {
        host: String,
        done: u64,
        /// None when the server gave no length
        total: Option<u64>,
        /// Average speed since this connection started, bytes/second
        speed: f64,
    },
    Verifying,
    Done(PathBuf),
    Failed(String),
    Cancelled,
}

impl Phase {
    pub fn is_running(&self) -> bool {
        matches!(self, Phase::Connecting(_) | Phase::Retrying { .. } | Phase::Downloading { .. } | Phase::Verifying)
    }
}

/// One background download. Dropping it doesn't stop it; use [`Download::cancel`] to stop
pub struct Download {
    pub spec: ModelSpec,
    phase: Arc<Mutex<Phase>>,
    cancel: Arc<AtomicBool>,
}

impl Download {
    /// Starts downloading `spec` into `dir`. `notify` is called when progress changes (the UI uses it to request a repaint), at most once per 100 ms
    pub fn start(spec: ModelSpec, dir: PathBuf, notify: impl Fn() + Send + 'static) -> Download {
        Download::start_from(spec, dir, SOURCES.iter().map(|s| s.to_string()).collect(), notify)
    }

    /// Same as [`Download::start`], but with explicit download sources (tests use a local server)
    pub fn start_from(spec: ModelSpec, dir: PathBuf, sources: Vec<String>, notify: impl Fn() + Send + 'static) -> Download {
        let phase = Arc::new(Mutex::new(Phase::Connecting(String::new())));
        let cancel = Arc::new(AtomicBool::new(false));
        let job = Job { file: spec.file, dir, sources, phase: phase.clone(), cancel: cancel.clone(), notify: Box::new(notify) };
        std::thread::Builder::new()
            .name("model-download".into())
            .spawn(move || job.run())
            .expect("spawn model download thread");
        Download { spec, phase, cancel }
    }

    pub fn phase(&self) -> Phase {
        self.phase.lock().unwrap().clone()
    }

    /// Stops the download. What's been downloaded stays in `.part` and resumes next time
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct Job {
    file: &'static str,
    dir: PathBuf,
    sources: Vec<String>,
    phase: Arc<Mutex<Phase>>,
    cancel: Arc<AtomicBool>,
    notify: Box<dyn Fn() + Send>,
}

/// Why a download source failed
enum Failure {
    Cancelled,
    /// This source doesn't work; try the next one
    Source(String),
    /// Local error (disk full, no permission); switching sources won't help
    Local(String),
}

impl Job {
    fn set(&self, phase: Phase) {
        *self.phase.lock().unwrap() = phase;
        (self.notify)();
    }

    fn run(self) {
        let result = self.download();
        let phase = match result {
            Ok(path) => Phase::Done(path),
            Err(Failure::Cancelled) => Phase::Cancelled,
            Err(Failure::Source(e) | Failure::Local(e)) => Phase::Failed(e),
        };
        self.set(phase);
    }

    fn download(&self) -> Result<PathBuf, Failure> {
        let target = self.dir.join(self.file);
        if is_ggml_model(&target) {
            return Ok(target); // Already downloaded
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| Failure::Local(crate::tr!("建不了模型目录 {}:{e}", "Couldn't create the model folder {}: {e}", self.dir.display())))?;
        let part = self.dir.join(format!("{}.part", self.file));
        let client = client().map_err(Failure::Local)?;

        let mut errors = vec![];
        let mut fetched = false;
        'sources: for base in &self.sources {
            let url = format!("{base}{}", self.file);
            let host = host_of(&url);
            let mut stalled = 0;
            loop {
                let before = part_len(&part);
                match self.fetch(&client, &url, &part) {
                    Ok(()) => {
                        fetched = true;
                        break 'sources;
                    }
                    Err(Failure::Source(e)) => {
                        log::warn!("model download: {url}: {e}");
                        if part_len(&part) > before {
                            stalled = 0; // Progress made: continue right away
                        } else {
                            stalled += 1;
                            if stalled >= MAX_STALLED_ATTEMPTS {
                                errors.push(format!("{host}:{e}"));
                                continue 'sources;
                            }
                            self.pause(RETRY_DELAY)?;
                        }
                        self.set(Phase::Retrying { host: host.clone(), reason: e });
                    }
                    Err(other) => return Err(other),
                }
            }
        }
        if !fetched {
            return Err(Failure::Source(crate::tr!(
                "下载失败({})。检查网络或代理后重试,已下载的部分会保留,重试时接着下",
                "Download failed ({}). Check your network or proxy and try again; \
                 the partial download is kept and will resume",
                errors.join(";")
            )));
        }

        self.set(Phase::Verifying);
        if !is_ggml_model(&part) {
            let _ = std::fs::remove_file(&part);
            return Err(Failure::Source(
                t(
                    "下载到的不是 whisper 模型文件(可能是代理或下载源返回了错误页面),已删除,请重试",
                    "The downloaded file isn't a whisper model (the proxy or mirror may have returned an error page). \
                     It was deleted; please try again",
                )
                .into(),
            ));
        }
        std::fs::rename(&part, &target).map_err(|e| Failure::Local(crate::tr!("保存模型失败:{e}", "Couldn't save the model: {e}")))?;
        Ok(target)
    }

    /// Waits a while, responding to cancellation at any time
    fn pause(&self, d: Duration) -> Result<(), Failure> {
        let until = Instant::now() + d;
        while Instant::now() < until {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Failure::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    /// Continues downloading the file from one source into `part`
    fn fetch(&self, client: &reqwest::blocking::Client, url: &str, part: &Path) -> Result<(), Failure> {
        let host = host_of(url);
        if !matches!(*self.phase.lock().unwrap(), Phase::Retrying { .. }) {
            self.set(Phase::Connecting(host.clone()));
        }
        let have = part_len(part);
        let mut req = client.get(url);
        if have > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let mut resp = req.send().map_err(|e| Failure::Source(describe(&e)))?;
        let status = resp.status();
        let (mut file, start) = match status.as_u16() {
            // Resume
            206 => (OpenOptions::new().append(true).open(part).map_err(local)?, have),
            // The server doesn't support resuming, or we started from scratch anyway
            200 => (File::create(part).map_err(local)?, 0),
            // Requested start is already at end of file: the last run actually finished but didn't get to verify and rename
            416 if have > 0 => return Ok(()),
            _ => return Err(Failure::Source(format!("HTTP {status}"))),
        };
        let total = resp.content_length().map(|n| n + start);

        let began = Instant::now();
        let mut last_report = Instant::now() - Duration::from_secs(1);
        let mut done = start;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Failure::Cancelled);
            }
            let n = match resp.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) => return Err(Failure::Source(crate::tr!("传输中断({})", "Transfer interrupted ({})", innermost(&e)))),
            };
            file.write_all(&buf[..n]).map_err(local)?;
            done += n as u64;
            if last_report.elapsed() >= Duration::from_millis(100) {
                last_report = Instant::now();
                let speed = (done - start) as f64 / began.elapsed().as_secs_f64().max(0.001);
                self.set(Phase::Downloading { host: host.clone(), done, total, speed });
            }
        }
        file.flush().map_err(local)?;
        if let Some(total) = total {
            if done != total {
                return Err(Failure::Source(crate::tr!(
                    "连接提前断开({done} / {total} 字节)",
                    "Connection closed early ({done} / {total} bytes)"
                )));
            }
        }
        Ok(())
    }
}

fn part_len(part: &Path) -> u64 {
    part.metadata().map(|m| m.len()).unwrap_or(0)
}

fn local(e: std::io::Error) -> Failure {
    Failure::Local(crate::tr!("写入模型文件失败:{e}", "Couldn't write the model file: {e}"))
}

/// The file exists and starts with the ggml magic
pub fn is_ggml_model(path: &Path) -> bool {
    let mut head = [0u8; 4];
    File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head == GGML_MAGIC
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| url.to_string())
}

/// Turns a reqwest error into plain language
fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        t("超时", "timed out").into()
    } else if e.is_connect() {
        t("连不上", "couldn't connect").into()
    } else {
        innermost(e)
    }
}

/// The innermost message of the error chain (outer layers are mostly uninformative wrappers like "request or response body error")
fn innermost(e: &(dyn std::error::Error + 'static)) -> String {
    let mut msg = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        msg = s.to_string();
        source = s.source();
    }
    msg
}

fn client() -> Result<reqwest::blocking::Client, String> {
    let mut builder = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // Blocking reqwest's timeout applies to each read, not the whole download: it only counts as stuck after 30 seconds without a single byte
        .timeout(Duration::from_secs(30))
        .no_proxy();
    if let Some(proxy) = proxy_url() {
        log::info!("model download: using proxy {proxy}");
        let p = reqwest::Proxy::custom(move |url| {
            let local = url.host_str().is_some_and(|h| h == "localhost" || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()));
            (!local).then(|| proxy.clone())
        });
        builder = builder.proxy(p);
    }
    builder.build().map_err(|e| crate::tr!("初始化网络失败:{e}", "Couldn't initialize networking: {e}"))
}

/// Proxy to use: environment variables first, then the macOS system proxy
fn proxy_url() -> Option<String> {
    for key in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"] {
        if let Ok(v) = std::env::var(key) {
            if !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("scutil").arg("--proxy").output().ok()?;
        return parse_scutil_proxy(&String::from_utf8_lossy(&out.stdout));
    }
    None
}

/// Gets the HTTPS proxy from `scutil --proxy` output (the HTTP proxy if HTTPS isn't on)
fn parse_scutil_proxy(text: &str) -> Option<String> {
    let field = |key: &str| {
        text.lines().find_map(|l| {
            let (k, v) = l.split_once(" : ")?;
            (k.trim() == key).then(|| v.trim().to_string())
        })
    };
    for scheme in ["HTTPS", "HTTP"] {
        if field(&format!("{scheme}Enable")).as_deref() == Some("1") {
            let host = field(&format!("{scheme}Proxy"))?;
            let port = field(&format!("{scheme}Port")).unwrap_or_else(|| "80".into());
            return Some(format!("http://{host}:{port}"));
        }
    }
    None
}

/// "35 KB", "123 MB", "1.6 GB" (also used for download speed, which mustn't show as 0 MB on slow networks)
pub fn human_bytes(n: u64) -> String {
    let mb = n as f64 / 1_000_000.0;
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else if mb >= 1.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{:.0} KB", n as f64 / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::net::TcpListener;

    #[test]
    fn parses_system_proxy() {
        let out = "<dictionary> {\n  HTTPEnable : 1\n  HTTPPort : 7897\n  HTTPProxy : 127.0.0.1\n  HTTPSEnable : 1\n  HTTPSPort : 7898\n  HTTPSProxy : 10.0.0.2\n}";
        assert_eq!(parse_scutil_proxy(out).as_deref(), Some("http://10.0.0.2:7898"));
        let http_only = "  HTTPEnable : 1\n  HTTPPort : 8080\n  HTTPProxy : proxy.lan\n  HTTPSEnable : 0\n";
        assert_eq!(parse_scutil_proxy(http_only).as_deref(), Some("http://proxy.lan:8080"));
        assert_eq!(parse_scutil_proxy("  HTTPEnable : 0\n  HTTPSEnable : 0\n"), None);
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_bytes(574_041_195), "574 MB");
        assert_eq!(human_bytes(1_624_555_275), "1.6 GB");
        assert_eq!(human_bytes(31_258), "31 KB");
    }

    /// Local HTTP server: serves `body`, supports Range; when `cut` is Some(n), the first request sends only n bytes then disconnects.
    /// Returns the address and a record of "the start byte of each request"
    fn serve(body: Vec<u8>, cut: Option<usize>) -> (String, Arc<Mutex<Vec<usize>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let starts = Arc::new(Mutex::new(vec![]));
        let log = starts.clone();
        std::thread::spawn(move || {
            let mut first = true;
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut from = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        from = v.trim().trim_end_matches('-').parse().unwrap();
                    }
                }
                log.lock().unwrap().push(from);
                let slice = &body[from.min(body.len())..];
                let head = if from > 0 {
                    format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", slice.len())
                } else {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", slice.len())
                };
                let _ = stream.write_all(head.as_bytes());
                let send = match (first, cut) {
                    (true, Some(n)) => &slice[..n],
                    _ => slice,
                };
                first = false;
                let _ = stream.write_all(send);
            }
        });
        (format!("http://{addr}/"), starts)
    }

    fn fake_model(len: usize) -> Vec<u8> {
        let mut v = GGML_MAGIC.to_vec();
        v.extend((0..len - 4).map(|i| (i % 251) as u8));
        v
    }

    fn wait(d: &Download) -> Phase {
        let deadline = Instant::now() + Duration::from_secs(20);
        while d.phase().is_running() || d.phase() == Phase::Connecting(String::new()) {
            assert!(Instant::now() < deadline, "download did not finish: {:?}", d.phase());
            std::thread::sleep(Duration::from_millis(20));
        }
        d.phase()
    }

    const SPEC: ModelSpec =
        ModelSpec { file: "ggml-test.bin", title: Bilingual::new("test", "test"), bytes: 0, note: Bilingual::new("", "") };

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vg-model-dl-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn falls_back_to_second_source_and_resumes_after_a_drop() {
        let body = fake_model(300_000);
        // First source: nothing listening on the port, so every attempt immediately "can't connect" -> switch sources after a few retries;
        // the second source sends only 100 KB the first time then disconnects -> progress made, so resume from the break point on the same source right away
        let dead = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let a = l.local_addr().unwrap();
            drop(l);
            format!("http://{a}/")
        };
        let (good, starts) = serve(body.clone(), Some(100_000));
        let dir = temp_dir("resume");

        let d = Download::start_from(SPEC, dir.clone(), vec![dead, good], || {});
        let path = dir.join("ggml-test.bin");
        assert_eq!(wait(&d), Phase::Done(path.clone()));
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert!(!dir.join("ggml-test.bin.part").exists());
        assert_eq!(*starts.lock().unwrap(), vec![0, 100_000], "断开后应从断点续传,而不是从头下");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resumes_a_part_left_by_an_earlier_run() {
        let body = fake_model(50_000);
        let (src, starts) = serve(body.clone(), None);
        let dir = temp_dir("leftover");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ggml-test.bin.part"), &body[..20_000]).unwrap();
        let d = Download::start_from(SPEC, dir.clone(), vec![src], || {});
        assert_eq!(wait(&d), Phase::Done(dir.join("ggml-test.bin")));
        assert_eq!(std::fs::read(dir.join("ggml-test.bin")).unwrap(), body);
        assert_eq!(*starts.lock().unwrap(), vec![20_000]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gives_up_after_every_source_stalls() {
        let dead = |_| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let a = l.local_addr().unwrap();
            drop(l);
            format!("http://{a}/")
        };
        let dir = temp_dir("dead");
        let d = Download::start_from(SPEC, dir.clone(), (0..2).map(dead).collect(), || {});
        match wait(&d) {
            Phase::Failed(msg) => assert!(msg.contains("连不上") && msg.contains("下载失败"), "{msg}"),
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_a_file_that_is_not_a_model() {
        let (src, _) = serve(b"<html>rate limited</html>".to_vec(), None);
        let dir = temp_dir("reject");
        let d = Download::start_from(SPEC, dir.clone(), vec![src], || {});
        match wait(&d) {
            Phase::Failed(msg) => assert!(msg.contains("不是 whisper 模型"), "{msg}"),
            other => panic!("{other:?}"),
        }
        assert!(!dir.join("ggml-test.bin").exists() && !dir.join("ggml-test.bin.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn already_downloaded_is_done_immediately() {
        let dir = temp_dir("existing");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ggml-test.bin"), fake_model(100)).unwrap();
        let d = Download::start_from(SPEC, dir.clone(), vec!["http://127.0.0.1:9/".into()], || {});
        assert_eq!(wait(&d), Phase::Done(dir.join("ggml-test.bin")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
