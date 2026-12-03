//! Small local offline model (Ollama, default http://127.0.0.1:11434). Two uses:
//! 1. **Transcription correction**: fix homophone typos and remove filler words. Only runs on the natural-language path; dictation mode goes on screen verbatim.
//! 2. **Local command generation**: cross-platform fallback when there's no Claude API key (replaces the Swift version's Apple on-device model).
//!
//! ★ Must bypass the system proxy and connect to localhost directly: system proxies (Clash/Surge, etc.) forward requests to 127.0.0.1 too,
//!   and in testing, going through the proxy made the model output abnormally long until it timed out. reqwest turns the proxy off with `.no_proxy()`.
//! qwen3's think switch is unreliable under Ollama's chatml template; what actually suppresses thinking output is the format (JSON Schema grammar) constraint, so format must stay.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::nl2command::{parse_loose, NlError, Translation};

pub const DEFAULT_MODEL: &str = "qwen3:1.7b";
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434";

/// The Ollama service isn't running / can't be reached / output can't be parsed. Callers fall back silently on this (if correction fails, use the original text)
#[derive(Debug, thiserror::Error)]
#[error("Ollama unavailable")]
pub struct Unavailable;

/// Few-shot is essential: small 1.7B-class models given only rules delete content words at random; with examples their behavior is stable.
const CORRECTION_INSTRUCTIONS: &str = "\
You are a text tidier for voice dictation, responsible for cleaning up speech-recognition output. Rules:
1. Fix obvious homophones/typos
2. Remove filler words (um, uh, ah, oh, like, you know, 嗯, 啊, 那个, 就是说, and similar verbal tics) and repeated stutters
3. Keep everything else exactly as is: don't rewrite the sentence structure, don't add or remove content words, don't translate, don't answer questions. Copy English, commands, paths, and numbers verbatim.

Examples:
Input: um so restart the service for me
Output: restart the service for me
Input: delete delete this this file
Output: delete this file
Input: 嗯那个帮我看看磁盘还剩多少
Output: 帮我看看磁盘还剩多少
Input: uh show the currant port usage
Output: show the current port usage";

fn client(timeout: Duration) -> Result<reqwest::blocking::Client, Unavailable> {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .map_err(|_| Unavailable)
}

/// Correct one dictated sentence. Returns the original text when the model output is abnormal: correction is only a nice-to-have and must never lose the user's words.
pub fn correct(text: &str, model: &str, base_url: &str) -> Result<String, Unavailable> {
    let schema = json!({
        "type": "object",
        "properties": {"text": {"type": "string"}},
        "required": ["text"],
    });
    // Correction must be unnoticeable: <1 second per sentence once the model is warm; past 15 seconds, the original text is better
    let raw = chat(CORRECTION_INSTRUCTIONS, text, model, base_url, schema, Duration::from_secs(15))?;
    let parsed: Value = serde_json::from_str(&raw).map_err(|_| Unavailable)?;
    let corrected = parsed.get("text").and_then(Value::as_str).ok_or(Unavailable)?;
    Ok(sanitize(corrected, text).unwrap_or_else(|| text.to_string()))
}

/// Generate a command with the local model (fallback when there's no Claude key)
pub fn translate(
    natural_language: &str,
    instructions: &str,
    model: &str,
    base_url: &str,
) -> Result<Translation, NlError> {
    let schema = json!({
        "type": "object",
        "properties": {
            "command": {"type": "string"},
            "explanation": {"type": "string"},
        },
        "required": ["command", "explanation"],
    });
    let raw = chat(instructions, natural_language, model, base_url, schema, Duration::from_secs(60))
        .map_err(|_| {
            NlError::Message(crate::tr!(
                "本地模型不可用:Ollama 在 {base_url} 运行了吗?`{model}` 拉取了吗(ollama pull {model})?",
                "Local model unavailable: is Ollama running at {base_url} with `{model}` pulled?"
            ))
        })?;
    let t = parse_loose(&raw);
    if t.command.is_empty() {
        return Err(if t.explanation.is_empty() { NlError::cannot_generate() } else { NlError::Message(t.explanation) });
    }
    Ok(t)
}

/// Output cleanup + safety valve.
/// - Strip /no_think and /think: the soft switches injected by Ollama's qwen3 chatml template get echoed back by the model
/// - A sudden length change (shrinking or growing too much relative to the original) means the model went off track; fall back to the original text
pub fn sanitize(raw: &str, original: &str) -> Option<String> {
    let cleaned = raw.replace("/no_think", "").replace("/think", "");
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return None;
    }
    let (new_len, old_len) = (cleaned.chars().count() as f64, original.chars().count() as f64);
    // Very short input (like "嗯 ls") naturally compresses a lot, so only guard against growth
    if old_len > 6.0 && new_len / old_len < 0.5 {
        return None;
    }
    if new_len > old_len * 1.5 {
        return None;
    }
    Some(cleaned.to_string())
}

fn chat(
    system: &str,
    user: &str,
    model: &str,
    base_url: &str,
    format: Value,
    timeout: Duration,
) -> Result<String, Unavailable> {
    let body = json!({
        "model": model,
        "stream": false,
        // Keep the model resident for 30 minutes: Ollama unloads after 5 minutes by default, and a cold load of over ten seconds would look like a hang
        "keep_alive": "30m",
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
        "format": format,
        "options": {"temperature": 0},
    });
    let response = client(timeout)?
        .post(format!("{}/api/chat", base_url.trim_end_matches('/')))
        .json(&body)
        .send()
        .map_err(|_| Unavailable)?;
    if !response.status().is_success() {
        return Err(Unavailable);
    }
    let reply: ChatResponse = response.json().map_err(|_| Unavailable)?;
    if reply.message.content.trim().is_empty() {
        return Err(Unavailable);
    }
    Ok(reply.message.content)
}

/// Warm-up: have Ollama load the model into memory (a /api/generate with an empty prompt only triggers loading).
/// Called in the background at startup to move the cold load before the user starts speaking; failures are silently ignored.
pub fn warm_up(model: &str, base_url: &str) {
    if let Ok(c) = client(Duration::from_secs(120)) {
        let _ = c
            .post(format!("{}/api/generate", base_url.trim_end_matches('/')))
            .json(&json!({"model": model, "keep_alive": "30m"}))
            .send();
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    message: ChatMessage,
}

#[derive(Deserialize)]
struct ChatMessage {
    content: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_think_tags() {
        assert_eq!(
            sanitize("/no_think restart the service", "um restart the service").as_deref(),
            Some("restart the service")
        );
    }

    #[test]
    fn sanitize_rejects_shrink_and_balloon() {
        assert_eq!(sanitize("hi", "please restart the web service now"), None);
        assert_eq!(sanitize("a very very long rambling answer", "ls -la"), None);
        // Short input may compress a lot
        assert_eq!(sanitize("ls", "嗯 ls").as_deref(), Some("ls"));
    }
}
