//! Voice pipeline: record -> transcribe -> (natural-language mode: correct -> generate command) -> result back to the main thread for display.
//! Both modes share one pipeline and only diverge in the middle processing step. Transcription and LLM are blocking calls run on a background thread;
//! results come back to the UI thread over a channel, and the UI writes them into the current terminal (newlines stripped, no Enter; execution is always the user pressing Enter).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use vg_core::i18n::t;
use vg_core::nl2command::TerminalContext;
use vg_core::voice_commands::{self, VoiceCommand};
use vg_core::{nl2command, ollama, rewrite, Config};
use vg_voice::{LiveAudio, Recorder, TranscribeOptions};

/// Live captions: minimum interval between two transcriptions
const LIVE_INTERVAL: Duration = Duration::from_millis(700);
/// Only start captions after this many seconds of recording (too short and Whisper just hallucinates)
const LIVE_MIN_SECS: f32 = 1.0;
/// Captions only look at the most recent stretch of audio: any longer and the encoder is too slow to keep up with speech, and earlier content is already on screen
const LIVE_WINDOW_SECS: f32 = 20.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceMode {
    /// Transcription goes on screen verbatim
    Dictation,
    /// Speak plainly; the LLM generates a shell command
    NaturalLanguage,
}

impl VoiceMode {
    pub fn label(self) -> &'static str {
        match self {
            VoiceMode::Dictation => t("听写", "Dictation"),
            VoiceMode::NaturalLanguage => t("自然语言", "AI"),
        }
    }
}

#[derive(Debug)]
pub enum PipelineEvent {
    /// The pipeline entered a stage (shown in the status bar)
    Stage(&'static str),
    /// Recording hasn't ended; what has been recognized so far (live captions, preview only; Insert is final)
    Partial(String),
    /// Text to write at the terminal cursor + optional explanation
    Insert { text: String, explanation: Option<String> },
    /// The whole utterance is an action command ("清屏" (clear screen), "第二个标签" (second tab)), executed by the UI thread
    Action(VoiceCommand),
    /// No valid speech heard
    Nothing,
    Error(String),
}

pub struct Pipeline {
    recorder: Option<Recorder>,
    tx: Sender<PipelineEvent>,
    pub rx: Receiver<PipelineEvent>,
    busy: bool,
    /// Once set, the live caption thread exits after the current round of transcription
    live_stop: Option<Arc<AtomicBool>>,
    /// Hotwords collected when this recording started (live captions and final transcription share the same set)
    hotwords: Vec<String>,
}

impl Pipeline {
    pub fn new() -> Pipeline {
        let (tx, rx) = mpsc::channel();
        Pipeline { recorder: None, tx, rx, busy: false, live_stop: None, hotwords: Vec::new() }
    }

    pub fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn level(&self) -> f32 {
        self.recorder.as_ref().map(Recorder::level).unwrap_or(0.0)
    }

    /// Called by the UI after receiving a terminal event, to clear the busy state
    pub fn finished(&mut self) {
        self.busy = false;
    }

    /// `hotwords`: hotwords for this recording (file names in the current directory, branch name, manual list), fed into the Whisper prompt
    pub fn start(&mut self, config: &Config, hotwords: Vec<String>) -> Result<(), String> {
        if self.recorder.is_some() || self.busy {
            return Ok(());
        }
        // Check the engine is available first, so we don't find out it's unconfigured only after recording
        let engine = vg_voice::build_engine(&config.voice).map_err(|e| e.to_string())?;
        let recorder = Recorder::start(&config.voice.device).map_err(|e| format!("{e:#}"))?;
        self.hotwords = hotwords;
        if config.voice.live_caption && engine.supports_live() {
            let stop = Arc::new(AtomicBool::new(false));
            let live = recorder.live();
            let opts = transcribe_options(config, self.hotwords.clone());
            let tx = self.tx.clone();
            let flag = stop.clone();
            std::thread::Builder::new()
                .name("vg-live-caption".into())
                .spawn(move || live_captions(engine, live, opts, flag, tx))
                .map_err(|e| e.to_string())?;
            self.live_stop = Some(stop);
        }
        self.recorder = Some(recorder);
        Ok(())
    }

    /// Release: stop recording and transcribe in the background. `context` is the active pane's terminal context, fed to command generation.
    pub fn stop(&mut self, config: &Config, mode: VoiceMode, context: TerminalContext) {
        let Some(recorder) = self.recorder.take() else { return };
        if let Some(stop) = self.live_stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.busy = true;
        let tx = self.tx.clone();
        let config = config.clone();
        let hotwords = std::mem::take(&mut self.hotwords);
        std::thread::spawn(move || {
            let event = run(recorder, &config, mode, &context, hotwords, &tx);
            let _ = tx.send(event);
        });
    }
}

fn run(
    recorder: Recorder,
    config: &Config,
    mode: VoiceMode,
    context: &TerminalContext,
    hotwords: Vec<String>,
    tx: &Sender<PipelineEvent>,
) -> PipelineEvent {
    let clip = match recorder.stop() {
        Ok(c) => c,
        Err(e) => return PipelineEvent::Error(format!("{e:#}")),
    };
    let engine = match vg_voice::build_engine(&config.voice) {
        Ok(e) => e,
        Err(e) => return PipelineEvent::Error(e.to_string()),
    };
    let _ = tx.send(PipelineEvent::Stage(t("识别中…", "Transcribing…")));
    let opts = transcribe_options(config, hotwords);
    let text = match vg_voice::transcribe(engine.as_ref(), &clip, &opts) {
        Ok(Some(t)) => t,
        Ok(None) => return PipelineEvent::Nothing,
        Err(e) => return PipelineEvent::Error(vg_core::tr!("{} 识别失败:{e:#}", "{} transcription failed: {e:#}", engine.name())),
    };
    // Personal dictionary comes before everything: fix homophone mistakes before going further
    let text = rewrite::apply_dictionary(&text, &config.voice.replacements);
    // The whole utterance is an action command: execute it directly in both modes, without typing or asking the LLM
    if config.voice.commands {
        if let Some(cmd) = voice_commands::parse(&text) {
            return PipelineEvent::Action(cmd);
        }
    }

    match mode {
        VoiceMode::Dictation => {
            let text = if config.voice.spoken_symbols { rewrite::spoken_symbols(&text) } else { text };
            PipelineEvent::Insert { text: nl2command::strip_newlines(&text), explanation: None }
        }
        VoiceMode::NaturalLanguage => {
            // Correction is only a nice-to-have: if the service is down or the output is odd, use the original text
            let intent = if config.correction_enabled {
                let _ = tx.send(PipelineEvent::Stage(t("整理语句…", "Tidying up…")));
                ollama::correct(&text, &config.llm_local_model, &config.llm_local_url)
                    .unwrap_or_else(|_| text.clone())
            } else {
                text.clone()
            };
            let _ = tx.send(PipelineEvent::Stage(t("生成命令…", "Generating command…")));
            match nl2command::translate(&intent, context, config) {
                Ok(t) => PipelineEvent::Insert {
                    text: nl2command::strip_newlines(&t.command),
                    explanation: Some(vg_core::tr!("「{intent}」→ {}", "\"{intent}\" → {}", t.explanation)),
                },
                Err(e) => PipelineEvent::Error(e.to_string()),
            }
        }
    }
}

fn transcribe_options(config: &Config, hotwords: Vec<String>) -> TranscribeOptions {
    TranscribeOptions { language: config.voice.language.clone(), punctuation: config.voice.punctuation, hotwords }
}

/// Live caption thread: during recording, periodically re-transcribe the recent stretch of audio as a whole and send the result to the UI as a preview.
/// Each round re-transcribes everything "so far" rather than appending increments, so words misheard earlier get corrected in later rounds.
/// Shares the same engine instance with the final transcription after release (whisper locks internally, so they run serially); the thread exits after
/// finishing the current round once `stop` is set.
fn live_captions(
    engine: Box<dyn vg_voice::SpeechEngine>,
    live: LiveAudio,
    opts: TranscribeOptions,
    stop: Arc<AtomicBool>,
    tx: Sender<PipelineEvent>,
) {
    let rate = live.sample_rate().max(1) as f32;
    let mut last_len = 0usize;
    let mut last_text = String::new();
    while !stop.load(Ordering::Relaxed) {
        let started = Instant::now();
        let len = live.len();
        let secs = len as f32 / rate;
        // Only worth another run if at least 1 s has been recorded and there's 0.5 s of new audio since last time
        if secs >= LIVE_MIN_SECS && (len - last_len) as f32 / rate >= 0.5 {
            last_len = len;
            let clip = live.tail(LIVE_WINDOW_SECS);
            match vg_voice::transcribe(engine.as_ref(), &clip, &opts) {
                Ok(Some(text)) if text != last_text => {
                    last_text = text.clone();
                    if tx.send(PipelineEvent::Partial(text)).is_err() {
                        return;
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    log::debug!("live caption: {e:#}");
                    return; // if the engine fails, don't keep retrying every second; the final transcription will report the error
                }
            }
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if let Some(rest) = LIVE_INTERVAL.checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
    }
}
