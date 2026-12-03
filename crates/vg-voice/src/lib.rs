//! CompassOne voice layer: recording + configurable recognition engines.
//!
//! The engine is chosen by the `voice-engine` config (see vg-core::config::VoiceEngineKind); with `auto`, the first available one is picked in the order
//! external command (voice-command configured) -> HTTP (has an API key or points at a local service).

pub mod chime;
pub mod clip;
pub mod engine;
pub mod recorder;
#[cfg(feature = "whisper")]
pub mod whisper;

use anyhow::bail;
use vg_core::{tr, VoiceConfig, VoiceEngineKind};

pub use clip::AudioClip;
pub use engine::{echoes_prompt, is_hallucination, CommandEngine, HttpEngine, SpeechEngine, TranscribeOptions};
pub use recorder::{input_devices, LiveAudio, Recorder};

/// This build has built-in whisper compiled in (`--features whisper`). Without it, downloading a model is pointless
pub const HAS_WHISPER: bool = cfg!(feature = "whisper");

/// The case the user can fix by "downloading a model": whisper is compiled in and the engine is auto or whisper, but no usable model exists,
/// and in auto mode no other engine is available either
pub fn needs_model(cfg: &VoiceConfig) -> bool {
    HAS_WHISPER
        && matches!(cfg.engine, VoiceEngineKind::Auto | VoiceEngineKind::Whisper)
        && cfg.resolved_model().is_none()
        && build_engine(cfg).is_err()
}

/// Recordings shorter than this are discarded (accidental space press)
pub const MIN_SPEECH_SECS: f32 = 0.3;

/// Build the recognition engine from config. Returned errors are configuration hints meant for the user.
pub fn build_engine(cfg: &VoiceConfig) -> anyhow::Result<Box<dyn SpeechEngine>> {
    match cfg.engine {
        VoiceEngineKind::Off => bail!(tr!("语音已关闭(voice-engine = off)", "Voice is off (voice-engine = off)")),
        VoiceEngineKind::Command => command_engine(cfg),
        VoiceEngineKind::Http => Ok(Box::new(http_engine(cfg))),
        VoiceEngineKind::Whisper => whisper_engine(cfg),
        VoiceEngineKind::Auto => {
            // Compiled in and has a model: local, offline, zero config, so it takes priority
            if cfg!(feature = "whisper") && cfg.resolved_model().is_some() {
                return whisper_engine(cfg);
            }
            if !cfg.command.is_empty() {
                return command_engine(cfg);
            }
            let http = http_engine(cfg);
            if cfg.resolved_api_key().is_some() || http.is_local() {
                return Ok(Box::new(http));
            }
            bail!(tr!(
                "还没有配置识别引擎:请设置 voice-command(例如 whisper.cpp)、\
                 voice-api-key / OPENAI_API_KEY,或把 voice-api-url 指向本机服务",
                "No speech engine configured. Set voice-command (e.g. whisper.cpp), \
                 or voice-api-key / OPENAI_API_KEY, or point voice-api-url at a local server"
            ))
        }
    }
}

#[cfg(feature = "whisper")]
fn whisper_engine(cfg: &VoiceConfig) -> anyhow::Result<Box<dyn SpeechEngine>> {
    let model = cfg.resolved_model().ok_or_else(|| {
        let dir = vg_core::config::models_dir();
        anyhow::anyhow!(tr!(
            "找不到 whisper 模型:请设置 voice-model,或把 ggml-*.bin 放进 {}",
            "No whisper model found: set voice-model, or put a ggml-*.bin into {}",
            dir.display()
        ))
    })?;
    Ok(Box::new(whisper::WhisperEngine { model }))
}

#[cfg(not(feature = "whisper"))]
fn whisper_engine(_cfg: &VoiceConfig) -> anyhow::Result<Box<dyn SpeechEngine>> {
    bail!(tr!(
        "这个版本没有编进内置 whisper 引擎(用 --features whisper 构建),\
         或改用 voice-engine = command 配合 whisper.cpp 的 whisper-cli",
        "This build does not include the built-in whisper engine (build with --features whisper), \
         or use voice-engine = command with whisper.cpp's whisper-cli"
    ))
}

/// When built-in whisper is selected, load the model in the background at startup
pub fn preload(cfg: &VoiceConfig) {
    #[cfg(feature = "whisper")]
    if matches!(cfg.engine, VoiceEngineKind::Whisper | VoiceEngineKind::Auto) {
        if let Some(model) = cfg.resolved_model() {
            whisper::preload(&model);
        }
    }
    #[cfg(not(feature = "whisper"))]
    let _ = cfg;
}

/// Release the built-in whisper model before exit (does nothing when not compiled in)
pub fn shutdown() {
    #[cfg(feature = "whisper")]
    whisper::unload();
}

fn command_engine(cfg: &VoiceConfig) -> anyhow::Result<Box<dyn SpeechEngine>> {
    if cfg.command.is_empty() {
        bail!(tr!(
            "voice-engine = command,但 voice-command 是空的",
            "voice-engine = command but voice-command is empty"
        ));
    }
    Ok(Box::new(CommandEngine { template: cfg.command.clone() }))
}

fn http_engine(cfg: &VoiceConfig) -> HttpEngine {
    HttpEngine {
        url: cfg.api_url.clone(),
        api_key: cfg.resolved_api_key(),
        model: cfg.api_model.clone(),
    }
}

/// One full recognition pass: convert to 16 kHz -> trim silence -> hand to the engine. Silence / noise only / too short / a hallucinated stock phrase
/// all return Ok(None).
pub fn transcribe(
    engine: &dyn SpeechEngine,
    clip: &AudioClip,
    opts: &TranscribeOptions,
) -> anyhow::Result<Option<String>> {
    let Some(speech) = clip.to_16k().trim_silence() else {
        return Ok(None);
    };
    if speech.duration_secs() < MIN_SPEECH_SECS {
        return Ok(None);
    }
    let text = engine.transcribe(&speech, opts)?;
    if is_hallucination(&text) || opts.base_prompt().is_some_and(|p| echoes_prompt(&text, &p)) {
        log::info!("voice: discarded hallucinated transcript {text:?}");
        return Ok(None);
    }
    Ok(Some(text))
}
