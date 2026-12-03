//! In-process whisper.cpp engine (`voice-engine = whisper`; requires the `whisper` feature at compile time).
//! Local and offline, no external programs. Models are in whisper.cpp's ggml format (`ggml-base.bin` etc.).
//!
//! Loading a model takes seconds and hundreds of MB, so it's loaded once per process: cached by model path, reloaded only when the path changes.
//! The inference `WhisperState` (~460 MB of KV cache and Metal compute buffers) is likewise built once and reused.
//!
//! Latency is almost all in the encoder: Whisper pads audio to 30 s and processes all of it no matter how short the speech. A push-to-talk utterance
//! is usually just a few seconds, so `audio_ctx` is shrunk to the recording length and the encoder only processes the voiced part (about 3x faster for 4 s of speech on M3).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use anyhow::{anyhow, Context};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState};

use crate::clip::AudioClip;
use crate::engine::{clean_transcript, SpeechEngine, TranscribeOptions};

pub struct WhisperEngine {
    pub model: PathBuf,
}

/// The loaded model (the inference state holds a reference to it) and its path
type LoadedModel = Mutex<Option<(PathBuf, WhisperState)>>;

/// Full context of the Whisper encoder: 30 s of audio is 1500 frames, i.e. 50 frames per second
const FULL_AUDIO_CTX: f32 = 1500.0;
const AUDIO_CTX_PER_SEC: f32 = FULL_AUDIO_CTX / 30.0;
/// Too small a context makes the decoder hallucinate and repeat; whisper.cpp's streaming example defaults to 768, the floor here is 512
const MIN_AUDIO_CTX: i32 = 512;
/// Extra frames beyond the actual duration (~5 s), giving the decoder some "sentence has ended" silence margin
const AUDIO_CTX_PAD: f32 = 256.0;
/// Segments whose decoder-reported "no speech" probability exceeds this are dropped (same default as whisper.cpp / OpenAI).
/// Only a safety net: in practice large-v3-turbo with a shrunk audio_ctx often reports 0 for pure noise and still emits
/// hallucinations like "谢谢观看" (thanks for watching) / parroting the prompt. What really stops noise is `AudioClip::trim_silence` on the recording side
/// and `engine::is_hallucination` / `engine::echoes_prompt`
const NO_SPEECH_THRESHOLD: f32 = 0.6;

/// Encoder context from the recording length: actual frames + margin, rounded up to a multiple of 64, clamped to [512, 1500]
pub fn audio_ctx_for(duration_secs: f32) -> i32 {
    let frames = duration_secs.max(0.0) * AUDIO_CTX_PER_SEC + AUDIO_CTX_PAD;
    let rounded = ((frames / 64.0).ceil() * 64.0) as i32;
    rounded.clamp(MIN_AUDIO_CTX, FULL_AUDIO_CTX as i32)
}

fn cache() -> &'static LoadedModel {
    static CACHE: OnceLock<LoadedModel> = OnceLock::new();
    CACHE.get_or_init(|| {
        // Route whisper.cpp / ggml logs into whisper-rs (discarded when no log backend is enabled) instead of flooding stderr
        whisper_rs::install_logging_hooks();
        Mutex::new(None)
    })
}

/// Gets the model's inference state (loading the model first if needed). The lock is held for the whole recognition: only one recognition at a time.
fn state(model: &Path) -> anyhow::Result<MutexGuard<'static, Option<(PathBuf, WhisperState)>>> {
    let mut slot = cache().lock().unwrap();
    if !matches!(slot.as_ref(), Some((path, _)) if path == model) {
        let started = Instant::now();
        let mut params = WhisperContextParameters::default();
        // About 15% faster on Metal with no accuracy cost (whisper-cli enables it by default)
        params.flash_attn(true);
        let ctx = WhisperContext::new_with_params(model, params)
            .map_err(|e| anyhow!("{e}"))
            .with_context(|| vg_core::tr!("载入 whisper 模型失败:{}", "Failed to load whisper model {}", model.display()))?;
        let st = ctx.create_state().map_err(|e| anyhow!("{e}"))?;
        log::info!("whisper: loaded {} in {:.2}s", model.display(), started.elapsed().as_secs_f32());
        *slot = Some((model.to_path_buf(), st));
    }
    Ok(slot)
}

/// Preloads the model, moving the seconds-long cold start to before the user speaks
pub fn preload(model: &Path) {
    let model = model.to_path_buf();
    std::thread::spawn(move || {
        if let Err(e) = state(&model) {
            log::warn!("{e:#}");
        }
    });
}

/// Releases the cached model. Must be called before process exit: otherwise ggml's Metal device is destroyed first at exit,
/// finds the model's GPU memory not yet freed, and aborts (`GGML_ASSERT([rsets->data count] == 0)`)
pub fn unload() {
    let loaded = cache().lock().unwrap().take();
    drop(loaded);
}

impl SpeechEngine for WhisperEngine {
    fn name(&self) -> String {
        let file = self.model.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        format!("whisper · {file}")
    }

    fn supports_live(&self) -> bool {
        true
    }

    fn transcribe(&self, clip: &AudioClip, opts: &TranscribeOptions) -> anyhow::Result<String> {
        let mut slot = state(&self.model)?;
        let (_, state) = slot.as_mut().expect("state() always fills the slot");
        let started = Instant::now();

        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        let language = (opts.language != "auto").then_some(opts.language.as_str());
        params.set_language(language.or(Some("auto")));
        if let Some(prompt) = opts.prompt() {
            params.set_initial_prompt(&prompt);
        }
        let threads = std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4);
        params.set_n_threads(threads as i32);
        // Single-utterance dictation: no cross-segment context needed, and don't print progress to stdout
        params.set_no_context(true);
        params.set_single_segment(true);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_special(false);
        params.set_print_timestamps(false);
        params.set_suppress_blank(true);
        // Have the encoder process only the actual recording, not padded to 30 s
        let audio_ctx = audio_ctx_for(clip.duration_secs());
        params.set_audio_ctx(audio_ctx);

        state.full(params, &clip.samples).map_err(|e| anyhow!(vg_core::tr!("whisper 识别失败:{e}", "Whisper failed: {e}")))?;
        let mut text = Vec::new();
        for seg in state.as_iter() {
            let Ok(s) = seg.to_str_lossy() else { continue };
            let no_speech = seg.no_speech_probability();
            if no_speech > NO_SPEECH_THRESHOLD {
                log::info!("whisper: dropped segment, no_speech_prob {no_speech:.2}: {:?}", s.trim());
                continue;
            }
            log::debug!("whisper: segment no_speech_prob {no_speech:.2}: {:?}", s.trim());
            text.push(s.into_owned());
        }
        log::info!(
            "whisper: {:.1}s audio, audio_ctx {audio_ctx}, transcribed in {:.0}ms",
            clip.duration_secs(),
            started.elapsed().as_millis()
        );
        Ok(clean_transcript(&text.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::audio_ctx_for;

    #[test]
    fn audio_ctx_scales_with_duration() {
        assert_eq!(audio_ctx_for(0.0), 512);
        assert_eq!(audio_ctx_for(4.0), 512); // 200 + 256 = 456 → 512
        assert_eq!(audio_ctx_for(10.0), 768); // 500 + 256 = 756 → 768
        assert_eq!(audio_ctx_for(20.0), 1280); // 1000 + 256 = 1256 → 1280
        assert_eq!(audio_ctx_for(30.0), 1500);
        assert_eq!(audio_ctx_for(90.0), 1500);
    }
}
