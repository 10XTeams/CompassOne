//! Pluggable recognition engines. All engines are "whole recording → text" (push to talk, recognize on release).
//!
//! - [`HttpEngine`]: OpenAI-compatible `/v1/audio/transcriptions`. Cloud services like OpenAI, Groq, Azure,
//!   as well as local faster-whisper-server / whisper.cpp server / speaches all speak this protocol
//! - [`CommandEngine`]: any external command with `{wav}` `{lang}` placeholders, reading stdout. Most flexible, e.g. whisper.cpp's `whisper-cli`

use std::process::Command;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use serde::Deserialize;

use crate::clip::AudioClip;
use vg_core::i18n::t;
use vg_core::tr;

#[derive(Debug, Clone)]
pub struct TranscribeOptions {
    /// "zh" / "en" / "auto"
    pub language: String,
    pub punctuation: bool,
    /// Hot words (project names, file names, branch names...), appended to the prompt so the model knows these spellings
    pub hotwords: Vec<String>,
}

impl Default for TranscribeOptions {
    fn default() -> Self {
        TranscribeOptions { language: "auto".into(), punctuation: true, hotwords: Vec::new() }
    }
}

impl TranscribeOptions {
    /// Fixed part of the prompt: for Chinese, ask for Simplified (otherwise it often outputs Traditional); with punctuation off, give an unpunctuated example.
    /// Echo detection compares only against this part: hot words are words the user may actually say, so a result that happens to be a file name mustn't be taken as a hallucination
    pub fn base_prompt(&self) -> Option<String> {
        match (self.language.as_str(), self.punctuation) {
            ("zh", true) => Some("以下是普通话的句子，使用简体中文。".into()),
            ("zh", false) => Some("以下是普通话的句子 使用简体中文".into()),
            (_, false) => Some("lowercase no punctuation".into()),
            _ => None,
        }
    }

    /// Prompt actually sent to the engine: fixed part + hot word list
    pub fn prompt(&self) -> Option<String> {
        let base = self.base_prompt();
        if self.hotwords.is_empty() {
            return base;
        }
        let list = self.hotwords.join(", ");
        let words = if self.language == "zh" { format!("词汇:{list}") } else { format!("Vocabulary: {list}") };
        Some(match base {
            Some(b) => format!("{b} {words}"),
            None => words,
        })
    }
}

pub trait SpeechEngine: Send + Sync {
    /// Name shown in the status bar
    fn name(&self) -> String;
    /// `clip` is already 16 kHz mono with silence trimmed
    fn transcribe(&self, clip: &AudioClip, opts: &TranscribeOptions) -> anyhow::Result<String>;
    /// Whether recognition can run several times a second during recording for live captions. Only worth it for local engines (in-process whisper, local HTTP service):
    /// cloud bills per request, and external commands spawn a process each time
    fn supports_live(&self) -> bool {
        false
    }
}

// MARK: - HTTP (OpenAI-compatible)

pub struct HttpEngine {
    pub url: String,
    pub api_key: Option<String>,
    pub model: String,
}

impl HttpEngine {
    /// Points at a local service (no key needed, and must bypass the system proxy)
    pub fn is_local(&self) -> bool {
        ["://127.0.0.1", "://localhost", "://[::1]", "://0.0.0.0"]
            .iter()
            .any(|h| self.url.contains(h))
    }
}

impl SpeechEngine for HttpEngine {
    fn name(&self) -> String {
        format!("HTTP · {}", self.model)
    }

    fn supports_live(&self) -> bool {
        self.is_local()
    }

    fn transcribe(&self, clip: &AudioClip, opts: &TranscribeOptions) -> anyhow::Result<String> {
        use reqwest::blocking::multipart::{Form, Part};

        let wav = clip.to_wav_bytes()?;
        let mut form = Form::new()
            .text("model", self.model.clone())
            .text("response_format", "json")
            .part("file", Part::bytes(wav).file_name("audio.wav").mime_str("audio/wav")?);
        if opts.language != "auto" {
            form = form.text("language", opts.language.clone());
        }
        if let Some(prompt) = opts.prompt() {
            form = form.text("prompt", prompt);
        }

        let mut builder = reqwest::blocking::Client::builder().timeout(Duration::from_secs(60));
        // Local services must bypass the system proxy: Clash/Surge-style system proxies forward requests to 127.0.0.1 too
        if self.is_local() {
            builder = builder.no_proxy();
        }
        let mut request = builder.build()?.post(&self.url).multipart(form);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().context(t("语音识别接口请求失败", "Speech API request failed"))?;
        let status = response.status();
        let body = response.text().unwrap_or_default();
        if !status.is_success() {
            bail!(tr!("语音识别接口出错({}):{}", "Speech API error ({}): {}", status.as_u16(), api_error_message(&body)));
        }
        #[derive(Deserialize)]
        struct Reply {
            text: String,
        }
        let reply: Reply = serde_json::from_str(&body)
            .map_err(|_| anyhow!(tr!("语音识别接口返回了看不懂的内容:{}", "Unexpected speech API response: {}", truncate(&body, 200))))?;
        Ok(clean_transcript(&reply.text))
    }
}

fn api_error_message(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("error"))
                .or_else(|| v.get("detail"))
                .map(|m| m.as_str().map(str::to_string).unwrap_or_else(|| m.to_string()))
        })
        .unwrap_or_else(|| truncate(body, 200))
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// MARK: - External command

pub struct CommandEngine {
    /// Example: `whisper-cli -m ~/models/ggml-base.bin -l {lang} -nt -f {wav}`
    pub template: String,
}

impl CommandEngine {
    /// Substitute placeholders. Paths are quoted per the platform shell's rules so spaces / special characters don't break the command.
    fn render(&self, wav_path: &str, lang: &str) -> String {
        self.template
            .replace("{wav}", &shell_quote(wav_path))
            .replace("{lang}", &shell_quote(lang))
    }
}

impl SpeechEngine for CommandEngine {
    fn name(&self) -> String {
        let program = self.template.split_whitespace().next().unwrap_or("command");
        format!("Command · {program}")
    }

    fn transcribe(&self, clip: &AudioClip, opts: &TranscribeOptions) -> anyhow::Result<String> {
        let mut file = tempfile::Builder::new().prefix("vg-voice-").suffix(".wav").tempfile()?;
        std::io::Write::write_all(&mut file, &clip.to_wav_bytes()?)?;
        let path = file.path().to_string_lossy().into_owned();
        let command_line = self.render(&path, &opts.language);

        let output = if cfg!(windows) {
            Command::new("cmd").args(["/C", &command_line]).output()
        } else {
            Command::new("sh").args(["-c", &command_line]).output()
        }
        .with_context(|| tr!("运行 voice-command 失败:{command_line}", "Failed to run voice-command: {command_line}"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(tr!(
                "voice-command 异常退出({}):{}",
                "voice-command exited with {}: {}",
                output.status,
                truncate(stderr.trim(), 300)
            ));
        }
        Ok(clean_transcript(&String::from_utf8_lossy(&output.stdout)))
    }
}

fn shell_quote(s: &str) -> String {
    if cfg!(windows) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Common cleanup: join multiple lines into one, strip Whisper annotations like [BLANK_AUDIO] / [Music] / (音乐)
pub fn clean_transcript(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let line = strip_annotations(line.trim());
        if line.is_empty() {
            continue;
        }
        if !out.is_empty() && needs_space(&out, &line) {
            out.push(' ');
        }
        out.push_str(&line);
    }
    out
}

fn strip_annotations(line: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in line.chars() {
        match c {
            '[' => depth += 1,
            ']' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Sentences Whisper most often "hallucinates" on silence / pure noise: stock subtitle sign-offs from its training data.
/// Normalized before comparing (punctuation and whitespace removed, lowercased); a whole-sentence match counts as no speech heard
const HALLUCINATED_SENTENCES: &[&str] = &[
    "谢谢观看",
    "謝謝觀看",
    "感谢观看",
    "感謝觀看",
    "谢谢收看",
    "謝謝收看",
    "谢谢大家",
    "謝謝大家",
    "谢谢",
    "謝謝",
    "再见",
    "再見",
    "thankyou",
    "thankyouverymuch",
    "thanksforwatching",
    "thankyouforwatching",
    "thankyousomuchforwatching",
    "seeyounexttime",
    "bye",
    "you",
    "ご視聴ありがとうございました",
    "시청해주셔서감사합니다",
];
/// Any result containing these fragments is a hallucination regardless of the rest (subtitle group credits)
const HALLUCINATION_MARKERS: &[&str] = &[
    "amaraorg",
    "明镜与点点",
    "明鏡與點點",
    "点赞订阅转发打赏",
    "點贊訂閱轉發打賞",
    "优优独播剧场",
    "優優獨播劇場",
    "字幕志愿者",
    "字幕志願者",
    "字幕由",
    "字幕提供",
    "subtitlesby",
    "字幕製作",
    "字幕制作",
];

/// Keep only letters and digits (including CJK characters) and lowercase, so comparisons ignore punctuation, whitespace and case
fn normalize(text: &str) -> Vec<char> {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Whether the result is a Whisper hallucination on silence / noise (see [`HALLUCINATED_SENTENCES`])
pub fn is_hallucination(text: &str) -> bool {
    let norm: String = normalize(text).into_iter().collect();
    if norm.is_empty() {
        return true;
    }
    HALLUCINATED_SENTENCES.contains(&norm.as_str())
        || HALLUCINATION_MARKERS.iter().any(|m| norm.contains(m))
}

/// Whether the result is echoing the prompt. With no speech, Whisper often spits the initial prompt back (noise → "再用简体中文").
/// Rule: the longest common substring with the prompt is at least 4 characters and covers over 70% of the result.
pub fn echoes_prompt(text: &str, prompt: &str) -> bool {
    let t = normalize(text);
    let p = normalize(prompt);
    if t.is_empty() || p.is_empty() {
        return false;
    }
    let mut best = 0;
    let mut prev = vec![0usize; p.len() + 1];
    for &a in &t {
        let mut cur = vec![0usize; p.len() + 1];
        for (j, &b) in p.iter().enumerate() {
            if a == b {
                cur[j + 1] = prev[j] + 1;
                best = best.max(cur[j + 1]);
            }
        }
        prev = cur;
    }
    best >= 4 && best * 10 >= t.len() * 7
}

/// No space between two Chinese segments, a space otherwise
fn needs_space(prev: &str, next: &str) -> bool {
    let is_cjk = |c: char| ('\u{2E80}'..='\u{9FFF}').contains(&c) || ('\u{FF00}'..='\u{FFEF}').contains(&c);
    let a = prev.chars().last().map(is_cjk).unwrap_or(false);
    let b = next.chars().next().map(is_cjk).unwrap_or(false);
    !(a && b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_whisper_output() {
        assert_eq!(clean_transcript(" [BLANK_AUDIO]\n"), "");
        assert_eq!(clean_transcript(" hello world\n how are you\n"), "hello world how are you");
        assert_eq!(clean_transcript("帮我看看\n磁盘空间\n"), "帮我看看磁盘空间");
        assert_eq!(clean_transcript("[Music] list files"), "list files");
    }

    #[test]
    fn detects_whisper_hallucinations() {
        assert!(is_hallucination("谢谢观看。"));
        assert!(is_hallucination(" Thank you. "));
        assert!(is_hallucination("Thanks for watching!"));
        assert!(is_hallucination("字幕由Amara.org社区提供"));
        assert!(is_hallucination("请不吝点赞 订阅 转发 打赏支持明镜与点点栏目"));
        assert!(is_hallucination("优优独播剧场——YoYo Television Series Exclusive"));
        assert!(is_hallucination("..."));
        assert!(!is_hallucination("列出当前目录"));
        assert!(!is_hallucination("git status"));
        assert!(!is_hallucination("thank you for the review, merge it"));
    }

    #[test]
    fn detects_prompt_echo() {
        let zh = TranscribeOptions { language: "zh".into(), punctuation: true, ..Default::default() }.prompt().unwrap();
        assert!(echoes_prompt("再用简体中文。", &zh));
        assert!(echoes_prompt("以下是普通话的句子", &zh));
        assert!(echoes_prompt("使用简体中文", &zh));
        assert!(!echoes_prompt("使用简体中文写一个 README 放到仓库根目录", &zh));
        assert!(!echoes_prompt("帮我看看磁盘空间还剩多少", &zh));
        assert!(!echoes_prompt("是", &zh));
        let en = TranscribeOptions { language: "en".into(), punctuation: false, ..Default::default() }.prompt().unwrap();
        assert!(echoes_prompt("Lowercase, no punctuation.", &en));
        assert!(!echoes_prompt("list files", &en));
    }

    #[test]
    fn hotwords_append_to_prompt_but_not_to_echo_check() {
        let opts = TranscribeOptions {
            language: "zh".into(),
            punctuation: true,
            hotwords: vec!["CompassOne".into(), "Cargo.toml".into()],
        };
        assert_eq!(opts.prompt().unwrap(), "以下是普通话的句子，使用简体中文。 词汇:CompassOne, Cargo.toml");
        assert_eq!(opts.base_prompt().unwrap(), "以下是普通话的句子，使用简体中文。");
        // Result happens to be a hot word: not similar to the fixed prompt, so it mustn't be treated as an echo
        assert!(!echoes_prompt("CompassOne", &opts.base_prompt().unwrap()));
        let en = TranscribeOptions { language: "en".into(), hotwords: vec!["egui".into()], ..Default::default() };
        assert_eq!(en.prompt().unwrap(), "Vocabulary: egui");
    }

    #[cfg(unix)]
    #[test]
    fn renders_template_with_quoting() {
        let e = CommandEngine { template: "whisper-cli -l {lang} -f {wav}".into() };
        assert_eq!(
            e.render("/tmp/a b's.wav", "zh"),
            r"whisper-cli -l 'zh' -f '/tmp/a b'\''s.wav'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn command_engine_reads_stdout() {
        // Use wc -c as the "recognizer": it prints the WAV byte count, verifying the temp file was written and passed to the command
        let e = CommandEngine { template: "wc -c < {wav} | tr -d ' '".into() };
        let clip = AudioClip { samples: vec![0.1; 100], sample_rate: 16_000 };
        let opts = TranscribeOptions { language: "en".into(), punctuation: true, ..Default::default() };
        assert_eq!(e.transcribe(&clip, &opts).unwrap(), "244");
    }

    #[cfg(unix)]
    #[test]
    fn command_engine_reports_failure() {
        let e = CommandEngine { template: "echo boom >&2; exit 3".into() };
        let clip = AudioClip { samples: vec![0.1; 10], sample_rate: 16_000 };
        let opts = TranscribeOptions { language: "en".into(), punctuation: true, ..Default::default() };
        let err = e.transcribe(&clip, &opts).unwrap_err().to_string();
        assert!(err.contains("boom"), "{err}");
    }

    #[test]
    fn extracts_api_error_messages() {
        assert_eq!(api_error_message(r#"{"error":{"message":"bad key"}}"#), "bad key");
        assert_eq!(api_error_message(r#"{"detail":"nope"}"#), "nope");
        assert_eq!(api_error_message("plain"), "plain");
    }
}
