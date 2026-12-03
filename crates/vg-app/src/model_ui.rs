//! "Download voice model" popup: pick a model, watch progress, cancel / send to background / retry. The download itself is in `vg_core::model_download`.
//!
//! Pops up automatically on first launch when whisper is compiled in but there's no model; afterwards opened from the status-bar voice capsule or the settings page.
//! When finished, writes the model into settings (`voice-model`) and loads it in the background right away, no restart needed.

use egui::{vec2, Color32, Key, RichText, Sense, Stroke};

use vg_core::config::models_dir;
use vg_core::i18n::t;
use vg_core::model_download::{human_bytes, Download, ModelSpec, Phase, MODELS};
use vg_core::VoiceEngineKind;

use crate::app::CompassOneApp;
use crate::kit;
use crate::style::{self, alpha, palette};

impl CompassOneApp {
    /// Starts downloading the selected model (resumes an existing .part of the same name)
    fn start_model_download(&mut self, ctx: &egui::Context) {
        let spec = MODELS[self.model_choice.min(MODELS.len() - 1)];
        let repaint = ctx.clone();
        self.model_download = Some(Download::start(spec, models_dir(), move || repaint.request_repaint()));
    }

    /// Called every frame: once the download finishes, enables the model, closes the popup, and reports in the status bar
    pub(crate) fn finish_model_download(&mut self, ctx: &egui::Context) {
        let Some(Phase::Done(path)) = self.model_download.as_ref().map(Download::phase) else { return };
        self.model_download = None;
        self.show_model_dialog = false;
        self.settings.voice_model = Some(path);
        self.reload_config(ctx); // Also saves settings
        vg_voice::preload(&self.config.voice);
        let msg = if matches!(self.config.voice.engine, VoiceEngineKind::Auto | VoiceEngineKind::Whisper) {
            vg_core::tr!("语音模型已就绪,按住 {} 说话", "Voice model ready. Hold {} to talk", self.ptt_key_label())
        } else {
            t(
                "语音模型已下载;把设置里的语音引擎改成「自动」或「内置 whisper」即可使用",
                "Voice model downloaded. Set the voice engine in Settings to Auto or Built-in Whisper to use it",
            )
            .to_string()
        };
        self.set_status(msg, false);
    }

    /// For the status-bar capsule: short progress while downloading, like "下载模型 37%" (Downloading model 37%)
    pub(crate) fn model_download_progress(&self) -> Option<String> {
        match self.model_download.as_ref()?.phase() {
            Phase::Connecting(_) => Some(t("下载模型 · 连接中", "Downloading model · connecting").into()),
            Phase::Retrying { .. } => Some(t("下载模型 · 重连中", "Downloading model · reconnecting").into()),
            Phase::Downloading { done, total: Some(total), .. } if total > 0 => {
                Some(vg_core::tr!("下载模型 {}%", "Downloading model {}%", done * 100 / total))
            }
            Phase::Downloading { done, .. } => Some(vg_core::tr!("下载模型 {}", "Downloading model {}", human_bytes(done))),
            Phase::Verifying => Some(t("下载模型 · 校验中", "Downloading model · verifying").into()),
            _ => None,
        }
    }

    pub(crate) fn model_dialog(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        let phase = self.model_download.as_ref().map(Download::phase);
        let running = phase.as_ref().is_some_and(Phase::is_running);
        let frame = egui::Frame::NONE
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(14)
            .shadow(ctx.global_style().visuals.window_shadow)
            .inner_margin(22);
        let (mut start, mut later, mut background, mut cancel) = (false, false, false, false);

        egui::Modal::new(egui::Id::new("model-download")).frame(frame).backdrop_color(Color32::from_black_alpha(110)).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(RichText::new(t("下载语音识别模型", "Download a speech recognition model")).font(crate::fonts::semibold(16.0)).color(p.text));
            ui.add_space(4.0);
            ui.label(
                RichText::new(vg_core::tr!(
                    "CompassOne 用内置 whisper 在本机离线识别,音频不出这台电脑。先下载一个模型(只需一次),保存在 {}。",
                    "CompassOne recognizes speech offline with built-in Whisper; audio never leaves this computer. Download a model first (one time only). It's saved in {}.",
                    vg_core::loader::tilde(&models_dir())
                ))
                .font(style::small())
                .color(p.text2),
            );
            ui.add_space(12.0);

            // While downloading, still list everything (so the popup height doesn't jump), but selection can't change
            for (i, spec) in MODELS.iter().enumerate() {
                if model_row(ui, spec, i == 0, self.model_choice == i, !running).clicked() {
                    self.model_choice = i;
                }
            }

            let spec = MODELS[self.model_choice.min(MODELS.len() - 1)];
            let partial = partial_bytes(&spec);
            if let Some(phase) = &phase {
                ui.add_space(10.0);
                progress(ui, phase);
            } else if partial > 0 {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(vg_core::tr!("上次已下载 {},这次接着下", "{} already downloaded; will resume from there", human_bytes(partial))).font(style::small()).color(p.text3),
                );
            }

            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if running {
                    if kit::button(ui, t("后台下载", "Download in background"), kit::Kind::Primary, true).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        background = true;
                    }
                    if kit::button(ui, t("取消下载", "Cancel download"), kit::Kind::Secondary, true).clicked() {
                        cancel = true;
                    }
                } else {
                    let retry = matches!(phase, Some(Phase::Failed(_) | Phase::Cancelled)) || partial > 0;
                    let label = if retry {
                        vg_core::tr!("继续下载 · {}", "Resume download · {}", human_bytes(spec.bytes.saturating_sub(partial)))
                    } else {
                        vg_core::tr!("下载 · {}", "Download · {}", human_bytes(spec.bytes))
                    };
                    if kit::button(ui, &label, kit::Kind::Primary, true).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                        start = true;
                    }
                    if kit::button(ui, t("以后再说", "Not now"), kit::Kind::Secondary, true).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        later = true;
                    }
                }
            });
        });

        if start {
            self.start_model_download(ctx);
        }
        if cancel {
            if let Some(d) = &self.model_download {
                d.cancel();
            }
        }
        if background {
            self.show_model_dialog = false;
            self.set_status(t("模型在后台下载,进度见状态栏", "Downloading the model in the background. Progress is in the status bar"), false);
        }
        if later {
            self.show_model_dialog = false;
            self.model_download = None;
            if !self.settings.model_prompt_dismissed {
                self.settings.model_prompt_dismissed = true;
                let _ = self.settings.save();
            }
        }
    }
}

/// Bytes of this model partially downloaded in the model directory
fn partial_bytes(spec: &ModelSpec) -> u64 {
    std::fs::metadata(models_dir().join(format!("{}.part", spec.file))).map(|m| m.len()).unwrap_or(0)
}

/// One selectable model row: radio circle, name, size, description
fn model_row(ui: &mut egui::Ui, spec: &ModelSpec, recommended: bool, selected: bool, enabled: bool) -> egui::Response {
    let p = palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), if enabled { Sense::click() } else { Sense::hover() });
    let painter = ui.painter();
    let fill = if selected {
        alpha(p.accent, 0.12)
    } else if enabled && resp.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    painter.rect_filled(rect, 8.0, fill);
    if selected {
        painter.rect_stroke(rect, 8.0, Stroke::new(1.0, alpha(p.accent, 0.6)), egui::StrokeKind::Inside);
    }
    let c = egui::pos2(rect.min.x + 16.0, rect.center().y);
    // While downloading, dim the unselected rows: shows what can be picked, and that it can't be picked right now
    let dim = |c: Color32| if enabled || selected { c } else { alpha(c, 0.4) };
    painter.circle_stroke(c, 6.0, Stroke::new(1.5, if selected { p.accent } else { dim(p.text3) }));
    if selected {
        painter.circle_filled(c, 3.0, p.accent);
    }
    let x = rect.min.x + 32.0;
    let title = if recommended { vg_core::tr!("{}  · 推荐", "{}  · Recommended", spec.title) } else { spec.title.to_string() };
    painter.text(egui::pos2(x, rect.min.y + 13.0), egui::Align2::LEFT_CENTER, title, crate::fonts::medium(13.0), dim(p.text));
    // English descriptions are much longer than Chinese: clip them left of the size figure instead of overlapping it
    let note_clip = egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x - 72.0, rect.max.y));
    painter.with_clip_rect(note_clip.intersect(painter.clip_rect())).text(
        egui::pos2(x, rect.max.y - 12.0),
        egui::Align2::LEFT_CENTER,
        spec.note,
        style::small(),
        dim(p.text3),
    );
    painter.text(
        egui::pos2(rect.max.x - 12.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        human_bytes(spec.bytes),
        style::small(),
        dim(p.text2),
    );
    ui.add_space(2.0);
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Progress bar + one line of description
fn progress(ui: &mut egui::Ui, phase: &Phase) {
    let p = palette(ui.ctx());
    let small = |text: String, color| RichText::new(text).font(style::small()).color(color);
    match phase {
        Phase::Connecting(host) => {
            ui.add(egui::ProgressBar::new(0.0).desired_height(6.0).animate(true));
            let text = if host.is_empty() { t("正在连接…", "Connecting…").into() } else { vg_core::tr!("正在连接 {host}…", "Connecting to {host}…") };
            ui.label(small(text, p.text2));
        }
        Phase::Retrying { host, reason } => {
            ui.add(egui::ProgressBar::new(0.0).desired_height(6.0).animate(true));
            ui.label(small(
                vg_core::tr!(
                    "网络中断({reason}),正在重连 {host},已下载的部分不会丢…",
                    "Connection lost ({reason}). Reconnecting to {host}; downloaded data is kept…"
                ),
                p.warn,
            ));
        }
        Phase::Downloading { host, done, total, speed } => {
            let frac = total.map(|t| *done as f32 / t.max(1) as f32).unwrap_or(0.0);
            ui.add(egui::ProgressBar::new(frac).desired_height(6.0).fill(p.accent));
            let size = match total {
                Some(t) => format!("{} / {}", human_bytes(*done), human_bytes(*t)),
                None => human_bytes(*done),
            };
            let eta = match total {
                Some(t) if *speed > 1.0 => vg_core::tr!(" · 还要 {}", " · {} left", duration(((t - done) as f64 / speed) as u64)),
                _ => String::new(),
            };
            ui.label(small(vg_core::tr!("{size} · {}/s{eta} · 来自 {host}", "{size} · {}/s{eta} · from {host}", human_bytes(*speed as u64)), p.text2));
        }
        Phase::Verifying => {
            ui.add(egui::ProgressBar::new(1.0).desired_height(6.0).fill(p.accent));
            ui.label(small(t("正在校验…", "Verifying…").into(), p.text2));
        }
        Phase::Failed(msg) => {
            ui.label(small(msg.clone(), p.error));
        }
        Phase::Cancelled => {
            ui.label(small(t("已取消。已下载的部分会保留,下次接着下", "Cancelled. Downloaded data is kept; next time it resumes").into(), p.text3));
        }
        Phase::Done(_) => {}
    }
}

/// "45 秒" "3 分钟" "1 小时 5 分" (45 s, 3 min, 1 h 5 min)
fn duration(secs: u64) -> String {
    match secs {
        0..=59 => vg_core::tr!("{secs} 秒", "{secs} s"),
        60..=3599 => vg_core::tr!("{} 分钟", "{} min", secs.div_ceil(60)),
        _ => vg_core::tr!("{} 小时 {} 分", "{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn durations_read_naturally() {
        assert_eq!(super::duration(45), "45 秒");
        assert_eq!(super::duration(61), "2 分钟");
        assert_eq!(super::duration(3900), "1 小时 5 分");
    }
}
