//! Minimal Claude API client (Rust has no official SDK, so POST /v1/messages directly).
//! Does exactly one thing: natural language -> {command, explanation} JSON.
//! Structured output (output_config.format json_schema) guarantees the output shape at the API level, so the client needs no "dig out the JSON" fallback.

use std::time::Duration;

use serde::Deserialize;
use serde_json::json;

use crate::i18n::t;
use crate::nl2command::{NlError, Translation};
use crate::tr;

pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
const ENDPOINT: &str = "https://api.anthropic.com/v1/messages";
/// Server-side refusal fallback: when the safety classifier refuses, the API reruns with a different model per refusal category within the same call
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

pub fn translate(
    natural_language: &str,
    instructions: &str,
    api_key: &str,
    model: &str,
) -> Result<Translation, NlError> {
    let body = json!({
        "model": model,
        "max_tokens": 1024,
        "system": instructions,
        "fallbacks": "default",
        // Voice needs to be fast: effort=low reduces latency; json_schema guarantees the output is exactly the target JSON
        "output_config": {
            "effort": "low",
            "format": {
                "type": "json_schema",
                "schema": {
                    "type": "object",
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "A single directly executable shell command, the command only; an empty string when it cannot be done safely"
                        },
                        "explanation": {
                            "type": "string",
                            "description": "A one-sentence explanation, flagging the risk for dangerous operations"
                        }
                    },
                    "required": ["command", "explanation"],
                    "additionalProperties": false
                }
            }
        },
        "messages": [{"role": "user", "content": natural_language}],
    });

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| NlError::Message(tr!("网络客户端出错:{e}", "Network client error: {e}")))?;

    let response = client
        .post(ENDPOINT)
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", FALLBACK_BETA)
        .json(&body)
        .send()
        .map_err(|e| NlError::Message(tr!("网络请求失败:{e}", "Network request failed: {e}")))?;

    let status = response.status().as_u16();
    let bytes = response
        .bytes()
        .map_err(|e| NlError::Message(tr!("网络请求失败:{e}", "Network request failed: {e}")))?;
    if status != 200 {
        return Err(NlError::Message(error_text(status, &bytes)));
    }
    parse_response(&bytes)
}

fn parse_response(bytes: &[u8]) -> Result<Translation, NlError> {
    let message: MessageResponse = serde_json::from_slice(bytes)
        .map_err(|_| NlError::Message(t("Claude API 返回了看不懂的内容", "Unexpected Claude API response").into()))?;

    // Safety classifier refusal (the fallback couldn't rescue it either): HTTP 200 + stop_reason=refusal
    if message.stop_reason.as_deref() == Some("refusal") {
        return Err(NlError::Message(
            t(
                "这个请求被 Claude 的安全策略拒绝了,换个说法试试",
                "This request was refused by Claude's safety policy; try rephrasing it",
            )
            .into(),
        ));
    }
    // When the fallback reruns, content may start with an interrupted block; take the last text block
    let text = message
        .content
        .iter()
        .rev()
        .find(|b| b.kind == "text")
        .and_then(|b| b.text.as_deref())
        .ok_or_else(|| NlError::cannot_generate())?;
    let parsed: RawSuggestion = serde_json::from_str(text).map_err(|_| NlError::cannot_generate())?;
    Ok(Translation {
        command: parsed.command.trim().to_string(),
        explanation: parsed.explanation,
    })
}

/// Translate an HTTP error into a sentence the user can understand
fn error_text(status: u16, body: &[u8]) -> String {
    // Error body: {"type":"error","error":{"type":"...","message":"..."}}
    let api_message = serde_json::from_slice::<ErrorResponse>(body)
        .ok()
        .map(|e| e.error.message);
    match status {
        401 => t("API Key 无效,请检查配置里的 llm-api-key", "Invalid API Key; please check the llm-api-key config").into(),
        403 => tr!(
            "API Key 没有权限:{}",
            "API Key lacks permission: {}",
            api_message.unwrap_or_else(|| "permission_error".into())
        ),
        429 => t("请求太频繁(被限流了),请稍后再试", "Too many requests (rate limited); please try again later").into(),
        500.. => t("Claude 服务暂时不可用,请稍后再试", "Claude service is temporarily unavailable; please try again later").into(),
        _ => tr!(
            "Claude API 出错({status}):{}",
            "Claude API error ({status}): {}",
            api_message.unwrap_or_else(|| t("未知错误", "unknown error").into())
        ),
    }
}

#[derive(Deserialize)]
struct MessageResponse {
    content: Vec<ContentBlock>,
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
struct ContentBlock {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

#[derive(Deserialize)]
struct RawSuggestion {
    command: String,
    explanation: String,
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: ApiError,
}

#[derive(Deserialize)]
struct ApiError {
    message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_last_text_block() {
        let body = br#"{"content":[{"type":"thinking","thinking":""},{"type":"text","text":"{\"command\":\" ls -la \",\"explanation\":\"list\"}"}],"stop_reason":"end_turn"}"#;
        let t = parse_response(body).unwrap();
        assert_eq!(t.command, "ls -la");
        assert_eq!(t.explanation, "list");
    }

    #[test]
    fn refusal_is_an_error() {
        let body = br#"{"content":[],"stop_reason":"refusal"}"#;
        assert!(parse_response(body).is_err());
    }

    #[test]
    fn maps_status_codes() {
        crate::i18n::set_thread_lang(Some(crate::i18n::Lang::En));
        assert!(error_text(401, b"").contains("Invalid API Key"));
        assert!(error_text(503, b"").contains("temporarily unavailable"));
        let body = br#"{"type":"error","error":{"type":"x","message":"bad model"}}"#;
        assert!(error_text(400, body).contains("bad model"));
        crate::i18n::set_thread_lang(None);
    }
}
