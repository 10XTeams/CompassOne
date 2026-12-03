//! Natural language -> shell command. Two paths:
//!   - Claude API (cloud, claude.rs): preferred when an API key is configured; most capable
//!   - Local Ollama (ollama.rs): fallback without a key; cross-platform, offline
//!
//! The result only goes to the terminal cursor (newlines stripped) and is **never executed automatically** - the user still presses Return.
//!
//! Controlled by `llm-provider` in the config file: auto (default; Claude if there's a key, otherwise local) | claude | ollama

use serde::Deserialize;

use crate::config::{Config, LlmProvider};
use crate::status::LastCommand;
use crate::{claude, ollama};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Translation {
    /// The generated shell command
    pub command: String,
    /// A one-line explanation for the user, shown in the status bar, to reduce the risk of running something by mistake
    pub explanation: String,
}

#[derive(Debug, thiserror::Error)]
pub enum NlError {
    #[error("{0}")]
    Message(String),
}

impl NlError {
    /// The model replied but no command could be extracted
    pub fn cannot_generate() -> NlError {
        NlError::Message(crate::i18n::t("没能生成命令,换个说法试试", "Couldn't generate a command; try rephrasing it").into())
    }
}

/// Terminal context fed to the model: working directory, the last few dozen lines on screen, the previous command and its exit code.
/// All optional - if unavailable it's left out and the model still works, just without a referent for "that one above" or "the error just now".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalContext {
    pub current_directory: Option<String>,
    /// Last few lines of the visible screen area (trailing whitespace and trailing blank lines removed)
    pub screen_tail: Option<String>,
    pub last_command: Option<LastCommand>,
}

/// At most this many characters of screen content (counted from the end), so as not to overflow a small model's context
const SCREEN_TAIL_MAX_CHARS: usize = 3000;

impl TerminalContext {
    pub fn cwd(dir: Option<String>) -> TerminalContext {
        TerminalContext { current_directory: dir, ..TerminalContext::default() }
    }
}

/// `context`: terminal context, fed to the model to improve command accuracy
pub fn translate(
    natural_language: &str,
    context: &TerminalContext,
    config: &Config,
) -> Result<Translation, NlError> {
    let system = instructions(context, &shell_name());
    let api_key = resolve_api_key(config);

    match (config.llm_provider, api_key) {
        (LlmProvider::Claude, None) => Err(NlError::Message(
            crate::i18n::t(
                "llm-provider = claude,但没有 API Key:请在配置文件里填 llm-api-key,或设置环境变量 ANTHROPIC_API_KEY",
                "llm-provider = claude but there is no API Key; add llm-api-key to the config file or set the ANTHROPIC_API_KEY environment variable",
            )
            .into(),
        )),
        (LlmProvider::Claude | LlmProvider::Auto, Some(key)) => {
            claude::translate(natural_language, &system, &key, &config.llm_model)
        }
        (LlmProvider::Ollama | LlmProvider::Auto, _) => ollama::translate(
            natural_language,
            &system,
            &config.llm_local_model,
            &config.llm_local_url,
        ),
    }
}

/// API key source: config file llm-api-key first, then env var ANTHROPIC_API_KEY
/// (apps launched from Finder/the Start menu can't see shell env vars, so the config file is the main path)
pub fn resolve_api_key(config: &Config) -> Option<String> {
    if !config.llm_api_key.is_empty() {
        return Some(config.llm_api_key.clone());
    }
    std::env::var("ANTHROPIC_API_KEY").ok().filter(|k| !k.is_empty())
}

/// The user's shell name (zsh/bash/fish/pwsh...), written into the prompt so the model generates matching syntax
pub fn shell_name() -> String {
    if cfg!(windows) {
        return "PowerShell".into();
    }
    std::env::var("SHELL")
        .ok()
        .and_then(|s| s.rsplit('/').next().map(str::to_string))
        .unwrap_or_else(|| "sh".into())
}

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        other => other,
    }
}

/// System prompt shared by both paths (for Claude the API guarantees the format via structured output; local models rely on the format constraint + parse_loose tolerance)
pub fn instructions(context: &TerminalContext, shell: &str) -> String {
    let mut s = format!(
        "You are a command assistant for the {os} terminal ({shell}). Turn the user's natural-language intent into [one] directly executable shell command.\n\
         Output only a single JSON object, no markdown, no code block, no extra text, in this format:\n\
         {{\"command\": \"<a single shell command, the command only>\", \"explanation\": \"<a one-sentence explanation in the user's language, flagging the risk for dangerous operations>\"}}\n\
         When it cannot be done safely, leave command as an empty string and explain why in explanation.",
        os = os_name(),
    );
    if let Some(cwd) = context.current_directory.as_deref().filter(|c| !c.is_empty()) {
        s.push_str("\nCurrent working directory: ");
        s.push_str(cwd);
    }
    if let Some(last) = &context.last_command {
        s.push_str("\nLast command run: ");
        s.push_str(&last.text);
        match last.exit_code {
            Some(0) => s.push_str(" (exit code 0, succeeded)"),
            Some(code) => s.push_str(&format!(" (exit code {code}, FAILED)")),
            None => s.push_str(" (still running or exit code unknown)"),
        }
    }
    if let Some(screen) = context.screen_tail.as_deref().filter(|t| !t.trim().is_empty()) {
        s.push_str(
            "\nThe last lines currently visible on the terminal screen are below (oldest first; may include prompts and the user's own typing). \
             Use them to resolve references like \"that file\", \"the error above\" or \"the previous command\":\n<screen>\n",
        );
        s.push_str(tail_chars(screen, SCREEN_TAIL_MAX_CHARS));
        s.push_str("\n</screen>");
    }
    s
}

/// At most the last `max` characters of a string (cut by chars, not bytes, so Chinese isn't broken)
fn tail_chars(s: &str, max: usize) -> &str {
    let count = s.chars().count();
    if count <= max {
        return s;
    }
    let skip = count - max;
    let (idx, _) = s.char_indices().nth(skip).unwrap_or((s.len(), ' '));
    &s[idx..]
}

/// Extract JSON from the model output and parse it; if none is found, treat the whole thing as the command (tolerant).
pub fn parse_loose(raw: &str) -> Translation {
    #[derive(Deserialize)]
    struct Raw {
        command: String,
        #[serde(default)]
        explanation: String,
    }
    if let (Some(start), Some(end)) = (raw.find('{'), raw.rfind('}')) {
        if start <= end {
            if let Ok(obj) = serde_json::from_str::<Raw>(&raw[start..=end]) {
                return Translation {
                    command: obj.command.trim().to_string(),
                    explanation: obj.explanation,
                };
            }
        }
    }
    Translation {
        command: raw.trim().to_string(),
        explanation: String::new(),
    }
}

/// Safety floor: strip CR/LF from recognition results / generated commands before they are typed, so a single newline can't trigger execution
pub fn strip_newlines(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_loose_extracts_json() {
        let t = parse_loose("sure! {\"command\": \" df -h \", \"explanation\": \"disk\"} done");
        assert_eq!(t.command, "df -h");
        assert_eq!(t.explanation, "disk");
    }

    #[test]
    fn parse_loose_falls_back_to_whole_text() {
        let t = parse_loose("  ls -la\n");
        assert_eq!(t.command, "ls -la");
        assert!(t.explanation.is_empty());
    }

    #[test]
    fn instructions_include_cwd() {
        let s = instructions(&TerminalContext::cwd(Some("/tmp".into())), "zsh");
        assert!(s.contains("(zsh)"));
        assert!(s.ends_with("Current working directory: /tmp"));
        assert!(!instructions(&TerminalContext::default(), "zsh").contains("Current working directory"));
    }

    #[test]
    fn instructions_include_screen_and_last_command() {
        let ctx = TerminalContext {
            current_directory: Some("/p".into()),
            screen_tail: Some("$ cargo build\nerror[E0425]: cannot find value `x`".into()),
            last_command: Some(LastCommand { seq: 7, text: "cargo build".into(), exit_code: Some(101) }),
        };
        let s = instructions(&ctx, "zsh");
        assert!(s.contains("Last command run: cargo build (exit code 101, FAILED)"));
        assert!(s.contains("<screen>\n$ cargo build\nerror[E0425]"));
        assert!(s.ends_with("</screen>"));
        // Empty screen is not written
        let empty = TerminalContext { screen_tail: Some("  \n".into()), ..TerminalContext::default() };
        assert!(!instructions(&empty, "zsh").contains("<screen>"));
    }

    #[test]
    fn tail_chars_keeps_the_end_and_char_boundaries() {
        assert_eq!(tail_chars("abcdef", 3), "def");
        assert_eq!(tail_chars("中文字符串", 2), "符串");
        assert_eq!(tail_chars("ab", 5), "ab");
    }

    #[test]
    fn strips_newlines() {
        assert_eq!(strip_newlines("rm -rf x\n"), "rm -rf x");
        assert_eq!(strip_newlines("a\r\nb"), "a  b");
    }

    #[test]
    fn claude_without_key_errors() {
        let config = Config {
            llm_provider: LlmProvider::Claude,
            ..Config::default()
        };
        // The test environment may set ANTHROPIC_API_KEY; only assert when it's unset
        if std::env::var("ANTHROPIC_API_KEY").map_or(true, |k| k.is_empty()) {
            assert!(translate("list files", &TerminalContext::default(), &config).is_err());
        }
    }
}
