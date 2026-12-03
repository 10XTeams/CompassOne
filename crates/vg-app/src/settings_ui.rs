//! Settings window. GUI settings are stored in settings.json, overriding same-named entries in the config file; other options are still written in the config file.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use egui::{pos2, vec2, Align2, Color32, Rect, RichText, Sense};

use vg_core::settings::{clamp_scrollback, FONT_SIZE_RANGE, HISTORY_SAVE_RANGE, SCROLLBACK_RANGE};
use vg_core::{LlmProvider, Theme, VoiceEngineKind};

use crate::app::CompassOneApp;
use crate::icons::{self, Icon};
use crate::kit;
use crate::style::{self, palette};
use crate::widgets;
use vg_core::i18n::t;
use vg_core::tr;

/// Maximum width of the settings window; it narrows with a narrow window instead of being clipped
const WIDTH: f32 = 470.0;

/// Settings window tabs. Voice is what new users tune first, so it comes first and is the default tab
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) enum Tab {
    #[default]
    Voice,
    Llm,
    Terminal,
    Appearance,
    Loader,
    Data,
}

impl Tab {
    pub(crate) const ALL: [Tab; 6] = [Tab::Voice, Tab::Llm, Tab::Terminal, Tab::Appearance, Tab::Loader, Tab::Data];

    fn label(self) -> &'static str {
        match self {
            Tab::Voice => t("语音", "Voice"),
            Tab::Llm => t("自然语言", "AI"),
            Tab::Terminal => t("终端", "Terminal"),
            Tab::Appearance => t("外观", "Appearance"),
            Tab::Loader => t("加载器", "Loader"),
            Tab::Data => t("数据", "Data"),
        }
    }
}

const TAB_ID: &str = "settings-tab";

/// Switches directly to a tab (status-bar quick button "编辑" (Edit), voice capsule "去设置" (Go to settings), loader empty state, screenshot tests)
pub(crate) fn select_tab(ctx: &egui::Context, tab: Tab) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(TAB_ID), tab));
}

impl CompassOneApp {
    pub(crate) fn settings_window(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        let mut changed = false;
        let mut close = false;
        let screen = ctx.content_rect();
        let width = WIDTH.min(screen.width() - 48.0).max(280.0);
        // In a short window the footer (config file note, version) moves into the scroll area instead of always taking space
        let roomy = screen.height() >= 560.0;
        kit::window("设置").anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(width);
            close = kit::window_header(ui, t("设置", "Settings"), Some(t("改动立即生效", "Changes apply immediately")));

            // The current tab is kept in egui's temp storage: closing and reopening stays on the same tab, restarting goes back to the first
            let tab_id = egui::Id::new(TAB_ID);
            let mut tab = ui.data(|d| d.get_temp::<Tab>(tab_id)).unwrap_or_default();
            let labels = Tab::ALL.map(Tab::label);
            let selected = Tab::ALL.iter().position(|t| *t == tab).unwrap_or(0);
            ui.vertical_centered(|ui| {
                if let Some(i) = kit::segmented(ui, &labels, selected) {
                    tab = Tab::ALL[i];
                    ui.data_mut(|d| d.insert_temp(tab_id, tab));
                }
            });
            ui.add_space(8.0);

            // All tabs share one height so the window doesn't jump on switching; each tab keeps its own scroll position
            let reserve = if roomy { 230.0 } else { 150.0 };
            let height = (screen.height() - reserve).clamp(120.0, 520.0);
            egui::ScrollArea::vertical().id_salt(format!("{tab:?}")).max_height(height).auto_shrink([false, false]).show(ui, |ui| {
                ui.set_width(width);
                changed |= match tab {
                    Tab::Terminal => self.terminal_tab(ui),
                    Tab::Appearance => self.appearance_tab(ui),
                    Tab::Voice => self.voice_tab(ui),
                    Tab::Llm => self.llm_tab(ui),
                    Tab::Loader => self.loader_tab(ui),
                    Tab::Data => self.data_tab(ui),
                };
                if !roomy {
                    settings_footer(ui, &p);
                }
            });
            if roomy {
                settings_footer(ui, &p);
            }
        });
        if close {
            self.show_settings = false;
        }
        if changed {
            let font_family = self.config.font_family.clone();
            self.reload_config(ctx);
            if self.config.font_family != font_family {
                crate::fonts::install(ctx, &self.config.font_family);
            }
        }
    }

    /// "Terminal" tab: alert sound, notifications, session logs, directory, scrollback lines, and quick buttons
    fn terminal_tab(&mut self, ui: &mut egui::Ui) -> bool {
        let p = palette(ui.ctx());
        let mut changed = false;
        kit::card(ui, |ui| {
            kit::setting_row(ui, t("完成提示音", "Completion sound"), Some(t("命令跑完时响一声;等你输入时不响,只闪黄红灯", "Plays when a command finishes; when it's waiting for input, only the light blinks yellow-red")), |ui| {
                if toggle(ui, &mut self.settings.done_sound).changed() {
                    self.monitor.chime_enabled.store(self.settings.done_sound, Ordering::Relaxed);
                    changed = true;
                }
                if kit::icon_button_sized(ui, Icon::Play, false, 26.0, 13.0).on_hover_text(t("试听", "Preview")).clicked() {
                    vg_voice::chime::play();
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("后台通知", "Background notifications"), Some(t("窗口在后台时,窗格做完或等你输入就发一条系统通知", "While the window is in the background, send a system notification when a pane finishes or needs input")), |ui| {
                if toggle(ui, &mut self.settings.notify_in_background).changed() {
                    self.monitor.notify_enabled.store(self.settings.notify_in_background, Ordering::Relaxed);
                    changed = true;
                }
                if kit::icon_button_sized(ui, Icon::Play, false, 26.0, 13.0).on_hover_text(t("试一条", "Send a test")).clicked() {
                    crate::notify::send("CompassOne", t("通知就长这样", "This is what notifications look like"));
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("保存会话记录", "Save session logs"), Some(t("对之后新开的窗格生效", "Applies to panes opened from now on")), |ui| {
                if toggle(ui, &mut self.settings.save_history).changed() {
                    changed = true;
                }
                if kit::icon_button_sized(ui, Icon::Folder, false, 26.0, 13.0).on_hover_text(t("打开记录文件夹", "Open logs folder")).clicked() {
                    widgets::open_in_file_manager(&vg_core::paths::history_dir());
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("默认文件夹", "Default folder"), Some(t("新标签页和启动时从这里开始;分屏跟随原窗格", "New tabs and launch start here; splits follow the original pane")), |ui| {
                let current = self.settings.default_dir.clone();
                let shown = current.as_deref().map(vg_core::loader::tilde).unwrap_or_else(|| t("家目录", "Home folder").into());
                let full = current.as_deref().map(|d| d.display().to_string()).unwrap_or_default();
                if current.is_some() {
                    if kit::icon_button_sized(ui, Icon::Close, false, 26.0, 13.0).on_hover_text(t("恢复为家目录", "Reset to home folder")).clicked() {
                        self.settings.default_dir = None;
                        changed = true;
                    }
                }
                if kit::icon_button_sized(ui, Icon::Folder, false, 26.0, 13.0).on_hover_text(t("选择文件夹", "Choose folder…")).clicked() {
                    let start = current.clone().unwrap_or_else(vg_core::paths::home_dir);
                    if let Some(picked) = rfd::FileDialog::new().set_title(t("选择新标签页的默认文件夹", "Choose the default folder for new tabs")).set_directory(start).pick_folder() {
                        self.settings.default_dir = Some(picked);
                        changed = true;
                    }
                }
                let label = ui.add(egui::Label::new(RichText::new(shown).font(style::small()).color(p.text2)).truncate());
                if !full.is_empty() {
                    label.on_hover_text(full);
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("项目目录", "Projects folder"), Some(t("状态栏「常用项目」里的「新建项目」在这里建文件夹;没设就用默认文件夹", "\"New project\" under Projects in the status bar creates folders here; uses the default folder if not set")), |ui| {
                let current = self.settings.projects_dir.clone();
                let shown = current
                    .as_deref()
                    .map(vg_core::loader::tilde)
                    .unwrap_or_else(|| tr!("同默认文件夹({})", "Same as default ({})", vg_core::loader::tilde(&self.settings.projects_root())));
                let full = current.as_deref().map(|d| d.display().to_string()).unwrap_or_default();
                if current.is_some()
                    && kit::icon_button_sized(ui, Icon::Close, false, 26.0, 13.0).on_hover_text(t("恢复为跟随默认文件夹", "Reset to follow the default folder")).clicked()
                {
                    self.settings.projects_dir = None;
                    changed = true;
                }
                if kit::icon_button_sized(ui, Icon::Folder, false, 26.0, 13.0).on_hover_text(t("选择文件夹", "Choose folder…")).clicked() {
                    let start = self.settings.projects_root();
                    if let Some(picked) = rfd::FileDialog::new().set_title(t("选择新建项目的父目录", "Choose the parent folder for new projects")).set_directory(start).pick_folder() {
                        self.settings.projects_dir = Some(picked);
                        changed = true;
                    }
                }
                let label = ui.add(egui::Label::new(RichText::new(shown).font(style::small()).color(p.text2)).truncate());
                if !full.is_empty() {
                    label.on_hover_text(full);
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("历史行数", "Scrollback"), Some(t("每个窗格保留多少行滚出屏幕的输出", "How many lines of off-screen output each pane keeps")), |ui| {
                let mut lines = self.config.scrollback;
                let drag = egui::DragValue::new(&mut lines).range(SCROLLBACK_RANGE).speed(100.0).suffix(t(" 行", " lines"));
                if ui.add_sized(vec2(96.0, 24.0), drag).changed() {
                    let lines = clamp_scrollback(lines);
                    self.settings.scrollback = Some(lines);
                    for pane in self.ws.panes.values() {
                        pane.session.set_scrollback(lines);
                    }
                    changed = true;
                }
            });
        });

        ui.add_space(10.0);
        kit::section(ui, t("快捷按钮", "Quick buttons"));
        if self.quick_buttons_section(ui) {
            changed = true;
        }

        changed
    }

    /// "Loader" tab: which folders the loader detects skills, Agents, plugins, and MCP from
    fn loader_tab(&mut self, ui: &mut egui::Ui) -> bool {
        kit::section(ui, t("加载文件夹", "Load folders"));
        self.library_section(ui)
    }

    /// "Data" tab: where runtime data is stored, how often it's written, and usage insights
    fn data_tab(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        kit::section(ui, t("定时保存", "Auto-save"));
        kit::card(ui, |ui| {
            kit::setting_row(ui, t("会话记录写盘间隔", "Log save interval"), Some(t("每个窗格多久写一次记录文件,关窗格时会补写", "How often each pane writes its log file; it's also written when the pane closes")), |ui| {
                let mut secs = self.settings.history_save_seconds;
                let drag = egui::DragValue::new(&mut secs).range(HISTORY_SAVE_RANGE).speed(1.0).suffix(t(" 秒", " s"));
                if ui.add_sized(vec2(96.0, 24.0), drag).changed() {
                    self.settings.history_save_seconds = secs;
                    for pane in self.ws.panes.values() {
                        pane.session.set_history_interval(secs);
                    }
                    changed = true;
                }
            });
        });

        ui.add_space(10.0);
        kit::section(ui, t("运行数据", "App data"));
        kit::card(ui, |ui| {
            let rows = [
                (t("配置与设置", "Config & settings"), t("settings.json 和配置文件", "settings.json and the config file"), vg_core::paths::config_dir()),
                (t("会话记录", "Session logs"), t("每个窗格一个 .log", "One .log per pane"), vg_core::paths::history_dir()),
                (t("窗格状态", "Pane status"), t("shell 钩子写入、每 0.5 秒读一次,决定状态灯颜色", "Written by shell hooks, read every 0.5 s to set the status light"), vg_core::paths::run_dir()),
                (t("用量台账", "Usage ledger"), t("用量洞察整理出的按月台账与扫描进度", "Monthly ledgers and scan progress from Usage insights"), vg_core::paths::usage_dir()),
                (t("Claude 会话记录", "Claude session logs"), t("Claude Code 自己的文件,只读:状态栏用量条和用量洞察的数据源", "Claude Code's own files, read-only: the source for the status bar meter and Usage insights"), vg_core::insights::claude::projects_root()),
            ];
            for (i, (title, hint, dir)) in rows.into_iter().enumerate() {
                if i > 0 {
                    kit::hairline(ui);
                }
                path_row(ui, title, hint, &dir);
            }
        });

        ui.add_space(10.0);
        kit::section(ui, t("用量洞察", "Usage insights"));
        if self.insights_section(ui) {
            changed = true;
        }
        changed
    }

    /// Background processing of Claude Code usage records: toggle, interval, reset "don't show again", clear the ledger
    fn insights_section(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        kit::card(ui, |ui| {
            kit::setting_row(ui, t("后台整理", "Background indexing"), Some(t("定时读 ~/.claude/projects 下的会话记录,整理成只有数字的台账;关掉后只在打开面板时整理", "Periodically reads session logs in ~/.claude/projects into a numbers-only ledger; when off, it only runs while the panel is open")), |ui| {
                if toggle(ui, &mut self.settings.insights_enabled).changed() {
                    self.insights.set_background(self.settings.insights_enabled);
                    changed = true;
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("整理周期", "Indexing interval"), Some(t("Claude Code 约 30 天后清理会话记录,台账替你留着更久的历史", "Claude Code deletes session logs after about 30 days; the ledger keeps a longer history for you")), |ui| {
                let mut m = self.settings.insights_scan_minutes;
                let drag = egui::DragValue::new(&mut m).range(5..=1440).speed(5.0).suffix(t(" 分钟", " min"));
                if ui.add_sized(vec2(96.0, 24.0), drag).changed() {
                    self.settings.insights_scan_minutes = m;
                    self.insights.set_period(m);
                    changed = true;
                }
            });
            if !self.settings.insights_muted_rules.is_empty() {
                kit::hairline(ui);
                let n = self.settings.insights_muted_rules.len();
                kit::setting_row(ui, t("已隐藏的建议", "Hidden suggestions"), Some(&tr!("{n} 类建议点过「不再提示」", "{n} suggestion type(s) set to \"Don't show again\"")), |ui| {
                    if kit::button(ui, t("恢复", "Restore"), kit::Kind::Secondary, true).clicked() {
                        self.settings.insights_muted_rules.clear();
                        changed = true;
                    }
                });
            }
            kit::hairline(ui);
            kit::setting_row(ui, t("清除用量数据", "Clear usage data"), Some(t("删除台账,下次整理时从现存的会话记录重建(已被 Claude Code 清理的部分补不回来)", "Deletes the ledger and rebuilds it from existing session logs next time (anything Claude Code already deleted can't be recovered)")), |ui| {
                if kit::button(ui, t("清除", "Clear"), kit::Kind::Danger, true).clicked() {
                    self.insights.clear();
                }
                if kit::icon_button_sized(ui, Icon::Folder, false, 26.0, 13.0).on_hover_text(t("打开台账文件夹", "Open ledger folder")).clicked() {
                    widgets::open_in_file_manager(&vg_core::paths::usage_dir());
                }
            });
        });
        changed
    }

    /// "Appearance" tab: UI language, theme, font, font size, and command input color
    fn appearance_tab(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        kit::card(ui, |ui| {
            // Title in both Chinese and English: someone who can't read the current language still recognizes this row
            kit::setting_row(ui, "界面语言 · Language", Some(t("只影响界面文字;识别语言在「语音」页", "Interface text only; speech recognition language is on the Voice tab")), |ui| {
                let current = match self.settings.ui_language.as_deref() {
                    Some("zh") => "zh",
                    Some("en") => "en",
                    _ => "system",
                };
                let label = |code: &str| match code {
                    "zh" => "中文",
                    "en" => "English",
                    _ => t("跟随系统", "System"),
                };
                egui::ComboBox::from_id_salt("ui-language").width(150.0).selected_text(label(current)).show_ui(ui, |ui| {
                    for code in ["system", "zh", "en"] {
                        if ui.selectable_label(current == code, label(code)).clicked() && current != code {
                            self.settings.ui_language = (code != "system").then(|| code.to_string());
                            vg_core::i18n::apply(self.settings.ui_language.as_deref());
                            self.relocalize();
                            changed = true;
                        }
                    }
                });
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("主题", "Theme"), None, |ui| {
                let theme_id = self.config.theme_name.clone();
                ui.spacing_mut().item_spacing.x = 6.0;
                // right_to_left: placed in reverse, so left to right on screen matches the order of ALL
                for t in Theme::ALL.iter().rev() {
                    if theme_swatch(ui, t, t.id == theme_id).clicked() {
                        self.settings.theme = Some(t.id.into());
                        changed = true;
                    }
                }
            });
            kit::hairline(ui);
            // Font names are looked up on the filesystem, which isn't cheap: only look up when the name changes, and keep the result in temp storage
            let family = self.config.font_family.clone();
            let found_id = egui::Id::new(("font-found", family.clone()));
            let found = ui.data(|d| d.get_temp::<bool>(found_id)).unwrap_or_else(|| {
                let ok = crate::fonts::font_available(&family);
                ui.data_mut(|d| d.insert_temp(found_id, ok));
                ok
            });
            let font_hint = if found { t("如 JetBrains Mono,留空用默认", "e.g. JetBrains Mono; leave empty for the default") } else { t("找不到这个字体,用的是默认", "Font not found; using the default") };
            kit::setting_row(ui, t("终端字体", "Terminal font"), Some(font_hint), |ui| {
                if let Some(v) = text_field(ui, "font-family", &family, t("默认等宽字体", "Default monospace"), false, 150.0) {
                    self.settings.font_family = Some(v);
                    changed = true;
                }
            });
            kit::hairline(ui);
            let font_hint = tr!(
                "{} / {} 临时缩放,{} 回到这里的字号",
                "{} / {} zoom temporarily; {} returns to this size",
                crate::shortcuts::Action::FontBigger.label(),
                crate::shortcuts::Action::FontSmaller.label(),
                crate::shortcuts::Action::FontReset.label()
            );
            kit::setting_row(ui, t("字号", "Font size"), Some(&font_hint), |ui| {
                let mut size = self.config.font_size;
                let drag = egui::DragValue::new(&mut size).range(FONT_SIZE_RANGE).speed(0.2).fixed_decimals(0).suffix(" pt");
                if ui.add_sized(vec2(96.0, 24.0), drag).changed() {
                    let size = size.round();
                    self.settings.font_size = Some(size);
                    self.font_size = size;
                    changed = true;
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("命令输入颜色", "Command input color"), Some(t("正在输入的命令行用这个颜色", "Color for the command line you're typing")), |ui| {
                let mut color = vg_core::Rgb::parse(&self.settings.input_color)
                    .map(|c| Color32::from_rgb(c.0, c.1, c.2))
                    .unwrap_or(Color32::LIGHT_BLUE);
                if ui.color_edit_button_srgba(&mut color).changed() {
                    self.settings.input_color = vg_core::Rgb(color.r(), color.g(), color.b()).to_hex();
                    changed = true;
                }
            });
        });
        changed
    }

    /// "Voice" tab: engine, model, talk key, etc., plus the voice dictionary
    fn voice_tab(&mut self, ui: &mut egui::Ui) -> bool {
        let p = palette(ui.ctx());
        let mut changed = false;
        kit::card(ui, |ui| {
            kit::setting_row(ui, t("语音引擎", "Voice engine"), Some(engine_hint(self.config.voice.engine)), |ui| {
                let current = self.config.voice.engine;
                egui::ComboBox::from_id_salt("engine").width(150.0).selected_text(engine_label(current)).show_ui(ui, |ui| {
                    for kind in [VoiceEngineKind::Auto, VoiceEngineKind::Whisper, VoiceEngineKind::Http, VoiceEngineKind::Command, VoiceEngineKind::Off] {
                        if ui.selectable_label(current == kind, engine_label(kind)).clicked() {
                            self.settings.voice_engine = Some(kind.as_str().into());
                            changed = true;
                        }
                    }
                });
            });
            match self.config.voice.engine {
                VoiceEngineKind::Http => {
                    let v = self.config.voice.clone();
                    let defaults = vg_core::VoiceConfig::default();
                    kit::hairline(ui);
                    kit::setting_row(ui, t("接口地址", "Endpoint URL"), Some(t("文本框清空就回到配置文件 / 默认值", "Clear the field to fall back to the config file / default")), |ui| {
                        if let Some(x) = text_field(ui, "voice-api-url", &v.api_url, &defaults.api_url, false, 200.0) {
                            self.settings.voice_api_url = non_empty(x);
                            changed = true;
                        }
                    });
                    kit::hairline(ui);
                    kit::setting_row(ui, "API Key", Some(t("留空读环境变量;本机服务不用", "Leave empty to read from the environment; not needed for local services")), |ui| {
                        if let Some(x) = text_field(ui, "voice-api-key", &v.api_key, "sk-…", true, 200.0) {
                            self.settings.voice_api_key = non_empty(x);
                            changed = true;
                        }
                    });
                    kit::hairline(ui);
                    kit::setting_row(ui, t("模型", "Model"), None, |ui| {
                        if let Some(x) = text_field(ui, "voice-api-model", &v.api_model, &defaults.api_model, false, 200.0) {
                            self.settings.voice_api_model = non_empty(x);
                            changed = true;
                        }
                    });
                }
                VoiceEngineKind::Command => {
                    let command = self.config.voice.command.clone();
                    kit::hairline(ui);
                    kit::setting_row(ui, t("识别命令", "Recognition command"), Some(t("{wav} 换成录音文件、{lang} 换成语言,读标准输出", "{wav} becomes the recording, {lang} the language; output is read from stdout")), |ui| {
                        if let Some(x) = text_field(ui, "voice-command", &command, "whisper-cli -nt -f {wav}", false, 200.0) {
                            self.settings.voice_command = non_empty(x);
                            changed = true;
                        }
                    });
                }
                _ => {}
            }
            if vg_voice::HAS_WHISPER {
                kit::hairline(ui);
                let model = match (self.model_download_progress(), self.config.voice.resolved_model()) {
                    (Some(progress), _) => progress,
                    (None, Some(path)) => {
                        let size = std::fs::metadata(&path).map(|m| vg_core::model_download::human_bytes(m.len())).unwrap_or_default();
                        format!("{} · {size}", path.file_name().unwrap_or_default().to_string_lossy())
                    }
                    (None, None) => t("还没有模型,内置 whisper 用不了", "No model yet; built-in whisper can't run").to_string(),
                };
                kit::setting_row(ui, t("whisper 模型", "Whisper model"), Some(&model), |ui| {
                    if kit::button(ui, t("下载模型…", "Download model…"), kit::Kind::Secondary, true).clicked() {
                        self.show_model_dialog = true;
                    }
                });
            }
            kit::hairline(ui);
            kit::setting_row(ui, t("识别语言", "Recognition language"), None, |ui| {
                let lang = self.config.voice.language.clone();
                egui::ComboBox::from_id_salt("lang").width(150.0).selected_text(widgets::language_label(&lang)).show_ui(ui, |ui| {
                    for code in ["zh", "en", "auto"] {
                        if ui.selectable_label(lang == code, widgets::language_label(code)).clicked() {
                            self.settings.default_language = Some(code.into());
                            changed = true;
                        }
                    }
                });
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("自动标点", "Auto punctuation"), Some(t("主要口述 shell 命令时建议关掉", "Best turned off if you mostly dictate shell commands")), |ui| {
                let mut punct = self.config.voice.punctuation;
                if toggle(ui, &mut punct).changed() {
                    self.settings.adds_punctuation = Some(punct);
                    changed = true;
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("说话键", "Push-to-talk key"), Some(t("按住它说话,点一下仍是这个键本来的功能;F13–F19 适合把 CapsLock 映射过去的人", "Hold to talk; a tap still does what the key normally does. F13–F19 suit people who remap Caps Lock")), |ui| {
                let current = self.config.voice.ptt_key.clone();
                egui::ComboBox::from_id_salt("ptt-key").width(150.0).selected_text(crate::app::ptt_key_display(&current)).show_ui(ui, |ui| {
                    for name in PTT_KEYS {
                        if ui.selectable_label(current == *name, crate::app::ptt_key_display(name)).clicked() {
                            self.settings.ptt_key = Some((*name).into());
                            changed = true;
                        }
                    }
                });
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("麦克风", "Microphone"), Some(t("接了外置声卡、耳机时在这里选;列表每次打开时重新读取", "Pick an external audio interface or headset here; the list refreshes each time it opens")), |ui| {
                let current = self.config.voice.device.clone();
                let shown = if current.is_empty() { t("系统默认", "System default").to_string() } else { current.clone() };
                let devices_id = egui::Id::new("settings-input-devices");
                let combo = egui::ComboBox::from_id_salt("voice-device").width(150.0).truncate().selected_text(shown).show_ui(ui, |ui| {
                    // Reading the device list takes tens of ms: only read it while the dropdown is open, and keep it in temp storage
                    let devices = ui.data_mut(|d| d.get_temp::<Vec<String>>(devices_id)).unwrap_or_else(|| {
                        let list = vg_voice::input_devices();
                        ui.data_mut(|d| d.insert_temp(devices_id, list.clone()));
                        list
                    });
                    if ui.selectable_label(current.is_empty(), t("系统默认", "System default")).clicked() {
                        self.settings.voice_device = Some(String::new());
                        changed = true;
                    }
                    if devices.is_empty() {
                        ui.label(RichText::new(t("没找到输入设备:检查麦克风权限", "No input devices found: check microphone permission")).font(style::small()).color(p.warn));
                    }
                    for name in devices {
                        if ui.selectable_label(current == name, &name).clicked() {
                            self.settings.voice_device = Some(name.clone());
                            changed = true;
                        }
                    }
                });
                if combo.inner.is_none() {
                    // Dropdown closed: reread on next open so plugged-in devices show up
                    ui.data_mut(|d| d.remove::<Vec<String>>(devices_id));
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("全局热键", "Global hotkey"), Some(t("窗口在后台也能按住说话;在配置文件里写 voice-global-hotkey,如 ctrl+alt+space", "Hold to talk even when the window is in the background; set voice-global-hotkey in the config file, e.g. ctrl+alt+space")), |ui| {
                let text = match (&self.global_hotkey_error, self.global_hotkey_label()) {
                    (Some(err), _) => RichText::new(err.as_str()).font(style::small()).color(p.error),
                    (None, Some(label)) => RichText::new(label).font(style::small()).color(p.text),
                    (None, None) => RichText::new(t("未设置", "Not set")).font(style::small()).color(p.text3),
                };
                ui.label(text);
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("实时字幕", "Live captions"), Some(t("边说边在状态栏显示识别到的内容;只对本机引擎生效", "Shows what's recognized in the status bar as you speak; local engines only")), |ui| {
                let mut live = self.config.voice.live_caption;
                if toggle(ui, &mut live).changed() {
                    self.settings.live_caption = Some(live);
                    changed = true;
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("语音命令", "Voice commands"), Some(t("整句说「清屏」「新标签」「第二个标签」时直接执行;完整列表见快捷键表", "Saying a whole phrase like \"clear screen\", \"new tab\" or \"go to tab two\" runs it directly; see the shortcuts sheet for the full list")), |ui| {
                let mut on = self.config.voice.commands;
                if toggle(ui, &mut on).changed() {
                    self.settings.voice_commands = Some(on);
                    changed = true;
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("口述符号", "Spoken symbols"), Some(t("听写时「点」「横杠」「斜杠」等换成 . - /;只在挨着英文数字时转换", "In dictation, words like \"dot\", \"dash\" and \"slash\" become . - /, only next to letters or digits")), |ui| {
                let mut sym = self.config.voice.spoken_symbols;
                if toggle(ui, &mut sym).changed() {
                    self.settings.spoken_symbols = Some(sym);
                    changed = true;
                }
            });
        });

        ui.add_space(10.0);
        kit::section(ui, t("语音词典", "Voice dictionary"));
        if self.replacements_section(ui) {
            changed = true;
        }
        changed
    }

    /// "Natural language" tab: which model turns plain speech into commands
    fn llm_tab(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        let c = self.config.clone();
        let defaults = vg_core::Config::default();
        kit::card(ui, |ui| {
            kit::setting_row(ui, t("模型提供方", "Model provider"), Some(provider_hint(c.llm_provider)), |ui| {
                egui::ComboBox::from_id_salt("llm-provider").width(150.0).selected_text(provider_label(c.llm_provider)).show_ui(ui, |ui| {
                    for p in [LlmProvider::Auto, LlmProvider::Claude, LlmProvider::Ollama] {
                        if ui.selectable_label(c.llm_provider == p, provider_label(p)).clicked() {
                            self.settings.llm_provider = Some(p.as_str().into());
                            changed = true;
                        }
                    }
                });
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("带上屏幕内容", "Include screen content"), Some(t("把屏幕最后几十行和上一条命令一起发给模型,「刚才为什么报错」才有所指", "Sends the last few dozen screen lines and the previous command to the model, so \"why did that fail\" has context")), |ui| {
                let mut on = c.llm_screen_context;
                if toggle(ui, &mut on).changed() {
                    self.settings.llm_screen_context = Some(on);
                    changed = true;
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("转写纠错", "Transcript correction"), Some(t("先用本地 Ollama 修正识别错字再转命令;听写模式不受影响", "Fixes recognition typos with local Ollama before converting to a command; dictation isn't affected")), |ui| {
                let mut on = c.correction_enabled;
                if toggle(ui, &mut on).changed() {
                    self.settings.llm_correction = Some(on);
                    changed = true;
                }
            });
        });

        ui.add_space(10.0);
        kit::section(ui, "Claude");
        kit::card(ui, |ui| {
            kit::setting_row(ui, "API Key", Some(t("留空则用环境变量 ANTHROPIC_API_KEY", "Leave empty to use the ANTHROPIC_API_KEY environment variable")), |ui| {
                if let Some(x) = text_field(ui, "llm-api-key", &c.llm_api_key, "sk-ant-…", true, 230.0) {
                    self.settings.llm_api_key = non_empty(x);
                    changed = true;
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("模型", "Model"), None, |ui| {
                if let Some(x) = text_field(ui, "llm-model", &c.llm_model, &defaults.llm_model, false, 230.0) {
                    self.settings.llm_model = non_empty(x);
                    changed = true;
                }
            });
        });

        ui.add_space(10.0);
        kit::section(ui, t("Ollama(本地)", "Ollama (local)"));
        kit::card(ui, |ui| {
            kit::setting_row(ui, t("地址", "Address"), None, |ui| {
                if let Some(x) = text_field(ui, "llm-local-url", &c.llm_local_url, &defaults.llm_local_url, false, 230.0) {
                    self.settings.llm_local_url = non_empty(x);
                    changed = true;
                }
            });
            kit::hairline(ui);
            kit::setting_row(ui, t("模型", "Model"), Some(t("转命令和纠错都用它", "Used for both commands and correction")), |ui| {
                if let Some(x) = text_field(ui, "llm-local-model", &c.llm_local_model, &defaults.llm_local_model, false, 230.0) {
                    self.settings.llm_local_model = non_empty(x);
                    changed = true;
                }
            });
        });
        changed
    }

    /// Status-bar quick buttons: name + text to input + whether to press Enter. One set for the whole app
    fn quick_buttons_section(&mut self, ui: &mut egui::Ui) -> bool {
        let p = palette(ui.ctx());
        let mut changed = false;
        let mut action: Option<(usize, bool)> = None; // (index, true = delete / false = move up)
        kit::card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(
                RichText::new(t("显示在底部状态栏,所有窗口共用一套。点一下把内容输入到当前窗格;勾了「回车」的会直接执行,右键按钮可回到这里编辑", "Shown in the bottom status bar and shared by all windows. Click to type the text into the current pane; ones with \"Enter\" checked run right away. Right-click a button to edit it here"))
                    .font(style::small())
                    .color(p.text3),
            );
            ui.add_space(2.0);
            for (i, b) in self.settings.quick_buttons.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let content_w = (ui.available_width() - 84.0 - 60.0 - 24.0 * 2.0 - 6.0 * 4.0).max(80.0);
                    if ui.add_sized(vec2(84.0, 24.0), egui::TextEdit::singleline(&mut b.label).hint_text(t("名称", "Name"))).changed() {
                        changed = true;
                    }
                    let edit = egui::TextEdit::singleline(&mut b.text).hint_text(t("输入的内容,如 git status", "Text to type, e.g. git status"));
                    if ui.add_sized(vec2(content_w, 24.0), edit).changed() {
                        changed = true;
                    }
                    if kit::checkbox(ui, &mut b.run, t("回车", "Return")).on_hover_text(t("输入后直接回车执行", "Press Return after typing to run it")).changed() {
                        changed = true;
                    }
                    if i > 0 {
                        if kit::icon_button_sized(ui, Icon::ArrowUp, false, 24.0, 13.0).on_hover_text(t("上移", "Move up")).clicked() {
                            action = Some((i, false));
                        }
                    } else {
                        // Reserve the "move up" slot (including spacing) so the delete button lines up with the rows below
                        ui.add_space(24.0 + ui.spacing().item_spacing.x);
                    }
                    if kit::icon_button_sized(ui, Icon::Trash, false, 24.0, 13.0).on_hover_text(t("移除", "Remove")).clicked() {
                        action = Some((i, true));
                    }
                });
            }
            if kit::button(ui, t("添加按钮…", "Add button…"), kit::Kind::Secondary, true).clicked() {
                self.settings.quick_buttons.push(vg_core::settings::QuickButton::default());
                changed = true;
            }
        });
        match action {
            Some((i, true)) => {
                self.settings.quick_buttons.remove(i);
                changed = true;
            }
            Some((i, false)) => {
                self.settings.quick_buttons.swap(i - 1, i);
                changed = true;
            }
            None => {}
        }
        changed
    }

    /// Personal dictionary in settings: one "heard as -> wanted" per line; both voice modes apply it first
    fn replacements_section(&mut self, ui: &mut egui::Ui) -> bool {
        let p = palette(ui.ctx());
        let mut rules = self.config.voice.replacements.clone();
        let mut changed = false;
        let mut remove: Option<usize> = None;
        kit::card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(
                RichText::new(t("老被听错的词写在左边,想要的写在右边;长的先匹配,听写和自然语言都生效", "Put the misheard word on the left and what you want on the right; longer entries match first. Applies to dictation and AI commands"))
                    .font(style::small())
                    .color(p.text3),
            );
            ui.add_space(2.0);
            for (i, (from, to)) in rules.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let w = (ui.available_width() - 26.0 - 18.0 - 12.0) / 2.0;
                    if ui.add_sized(vec2(w, 24.0), egui::TextEdit::singleline(from).hint_text(t("听成的", "Heard as"))).changed() {
                        changed = true;
                    }
                    ui.label(RichText::new("→").color(p.text3));
                    if ui.add_sized(vec2(w, 24.0), egui::TextEdit::singleline(to).hint_text(t("想要的", "Replace with"))).changed() {
                        changed = true;
                    }
                    if kit::icon_button_sized(ui, Icon::Trash, false, 24.0, 13.0).on_hover_text(t("移除", "Remove")).clicked() {
                        remove = Some(i);
                    }
                });
            }
            if kit::button(ui, t("添加一条…", "Add entry…"), kit::Kind::Secondary, true).clicked() {
                rules.push((String::new(), String::new()));
                changed = true;
            }
        });
        if let Some(i) = remove {
            rules.remove(i);
            changed = true;
        }
        if changed {
            self.settings.voice_replacements = Some(rules);
        }
        changed
    }

    /// The "load folders" list in settings: order decides precedence on name clashes
    fn library_section(&mut self, ui: &mut egui::Ui) -> bool {
        let p = palette(ui.ctx());
        let mut dirs = self.config.skill_library_dirs.clone();
        let mut changed = false;
        let mut action: Option<(usize, bool)> = None; // (index, true = delete / false = move up)
        kit::card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(
                RichText::new(t("加载器从这些文件夹识别技能、Agent、插件、MCP;同名时靠上的优先", "The loader finds skills, agents, plugins and MCP servers in these folders; higher folders win on name clashes"))
                    .font(style::small())
                    .color(p.text3),
            );
            ui.add_space(2.0);
            for (i, dir) in dirs.iter().enumerate() {
                let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
                let hovered = resp.hovered();
                if hovered {
                    ui.painter().rect_filled(row.expand2(vec2(6.0, 0.0)), 6.0, p.hover);
                }
                let icon = Rect::from_center_size(pos2(row.min.x + 9.0, row.center().y), vec2(16.0, 16.0));
                icons::paint(ui.painter(), icon, 14.0, Icon::Folder, p.text2);
                ui.painter().text(
                    pos2(row.min.x + 26.0, row.center().y),
                    Align2::LEFT_CENTER,
                    vg_core::loader::tilde(dir),
                    style::body(),
                    p.text,
                );
                let order = format!("{}", i + 1);
                let mut x = row.max.x;
                let mut btn = |icon: Icon, tip: &str, danger: bool, ui: &mut egui::Ui| -> bool {
                    let r = Rect::from_center_size(pos2(x - 12.0, row.center().y), vec2(24.0, 24.0));
                    x -= 26.0;
                    let b = ui.interact(r, resp.id.with(tip), Sense::click());
                    if b.hovered() {
                        ui.painter().rect_filled(r, 5.0, p.pressed);
                    }
                    let color = if b.hovered() && danger { p.error } else if b.hovered() { p.text } else { p.text3 };
                    icons::paint(ui.painter(), r, 13.0, icon, color);
                    b.on_hover_text(tip).clicked()
                };
                if hovered || ui.rect_contains_pointer(row) {
                    if btn(Icon::Trash, t("移除", "Remove"), true, ui) {
                        action = Some((i, true));
                    }
                    if i > 0 && btn(Icon::ArrowUp, t("上移(优先级更高)", "Move up (higher priority)"), false, ui) {
                        action = Some((i, false));
                    }
                } else {
                    ui.painter().text(pos2(row.max.x - 4.0, row.center().y), Align2::RIGHT_CENTER, order, crate::fonts::medium(11.0), p.text3);
                }
                resp.on_hover_text(dir.display().to_string());
            }
            if !dirs.is_empty() {
                ui.add_space(2.0);
            }
            if kit::button(ui, t("添加文件夹…", "Add folder…"), kit::Kind::Secondary, true).clicked() {
                let start = dirs.last().cloned().unwrap_or_else(vg_core::paths::home_dir);
                if let Some(picked) = rfd::FileDialog::new()
                    .set_title(t("选择要加载的文件夹 —— 其中的插件、技能、Agent、MCP 会自动识别(可多选)", "Choose folders to load: plugins, skills, agents and MCP servers in them are detected automatically (multiple selection allowed)"))
                    .set_directory(start)
                    .pick_folders()
                {
                    let added: Vec<PathBuf> = picked.into_iter().filter(|p| !dirs.contains(p)).collect();
                    if !added.is_empty() {
                        dirs.extend(added.iter().cloned());
                        self.library_notice = widgets::duplicate_notice(&added, &dirs);
                        changed = true;
                    }
                }
            }
            if let Some(n) = &self.library_notice {
                ui.label(RichText::new(n).font(style::small()).color(p.warn));
            }
        });
        match action {
            Some((i, true)) => {
                dirs.remove(i);
                self.library_notice = None; // The list changed; the earlier hint may no longer hold
                changed = true;
            }
            Some((i, false)) => {
                dirs.swap(i - 1, i);
                changed = true;
            }
            None => {}
        }
        if changed {
            self.settings.skill_library_dirs = Some(dirs);
        }
        changed
    }
}

fn engine_label(kind: VoiceEngineKind) -> &'static str {
    match kind {
        VoiceEngineKind::Auto => t("自动", "Auto"),
        VoiceEngineKind::Whisper => t("内置 whisper", "Built-in whisper"),
        VoiceEngineKind::Http => t("HTTP 接口", "HTTP API"),
        VoiceEngineKind::Command => t("外部命令", "External command"),
        VoiceEngineKind::Off => t("关闭", "Off"),
    }
}

fn engine_hint(kind: VoiceEngineKind) -> &'static str {
    match kind {
        VoiceEngineKind::Auto => t("按可用性挑:内置 whisper → 外部命令 → HTTP", "Picks what's available: built-in whisper → external command → HTTP"),
        VoiceEngineKind::Whisper => t("本地离线,模型放在 models/ 目录", "Local and offline; models live in the models/ folder"),
        VoiceEngineKind::Http => t("OpenAI 兼容的转写接口", "OpenAI-compatible transcription API"),
        VoiceEngineKind::Command => t("调用 voice-command 配置的程序", "Runs the program set in voice-command"),
        VoiceEngineKind::Off => t("说话键恢复成普通按键", "The push-to-talk key works as a normal key"),
    }
}

/// Talk keys selectable in settings (egui key names). All keys that don't produce characters, so re-sending a tap won't clash with text input
const PTT_KEYS: &[&str] = &["Space", "Insert", "F13", "F14", "F15", "F16", "F17", "F18", "F19"];

/// iOS-style toggle switch
fn provider_label(p: LlmProvider) -> &'static str {
    match p {
        LlmProvider::Auto => t("自动", "Auto"),
        LlmProvider::Claude => "Claude",
        LlmProvider::Ollama => t("Ollama(本地)", "Ollama (local)"),
    }
}

fn provider_hint(p: LlmProvider) -> &'static str {
    match p {
        LlmProvider::Auto => t("有 Claude API Key 用 Claude,否则用本地 Ollama", "Uses Claude if there's a Claude API key, otherwise local Ollama"),
        LlmProvider::Claude => t("需要 API Key", "Requires an API key"),
        LlmProvider::Ollama => t("不联网,需要本机开着 Ollama", "Offline; needs Ollama running on this computer"),
    }
}

/// Single-line text setting: the text being edited lives in temp storage and is only committed on blur (or Enter),
/// so the config isn't reloaded and the file saved on every keystroke. Returns Some(new value) to commit; an empty string means "back to config file / default"
fn text_field(ui: &mut egui::Ui, key: &str, value: &str, placeholder: &str, password: bool, width: f32) -> Option<String> {
    let id = egui::Id::new(("settings-text", key));
    let mut buf = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| value.to_string());
    let edit = egui::TextEdit::singleline(&mut buf).id(id.with("edit")).hint_text(placeholder).password(password);
    let resp = ui.add_sized(vec2(width, 24.0), edit);
    if resp.lost_focus() {
        ui.data_mut(|d| d.remove::<String>(id));
        let v = buf.trim().to_string();
        return (v != value).then_some(v);
    }
    if resp.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, buf));
    }
    None
}

/// Cleared text field = not set in the UI, back to config file / default
fn non_empty(v: String) -> Option<String> {
    (!v.is_empty()).then_some(v)
}

/// Settings window footer: which config file holds the other options, and the version
fn settings_footer(ui: &mut egui::Ui, p: &style::Palette) {
    ui.add_space(8.0);
    let path = vg_core::paths::config_file();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(RichText::new(t("热词、按住时长、配色覆盖等其余选项写在", "Hot words, hold duration, color overrides and other options are in")).font(style::small()).color(p.text3));
        let link = ui.add(
            egui::Label::new(RichText::new(vg_core::loader::tilde(&path)).font(style::small()).color(p.accent)).sense(Sense::click()),
        );
        if link.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t("在文件管理器里显示", "Show in file manager")).clicked() {
            if let Some(dir) = path.parent() {
                widgets::open_in_file_manager(dir);
            }
        }
    });
    // Version + commit: confirm at a glance which build is running (the marketing version doesn't change between builds, so it alone can't tell old from new)
    ui.add_space(6.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.label(RichText::new(format!("CompassOne {}", crate::version::label())).font(style::small()).color(p.text3))
            .on_hover_text(crate::version::detail());
    });
}

/// One row of "name + path + open folder"
fn path_row(ui: &mut egui::Ui, title: &str, hint: &str, dir: &std::path::Path) {
    let p = palette(ui.ctx());
    kit::setting_row(ui, title, Some(hint), |ui| {
        if kit::icon_button_sized(ui, Icon::Folder, false, 26.0, 13.0).on_hover_text(t("在文件管理器里打开", "Open in file manager")).clicked() {
            let _ = std::fs::create_dir_all(dir);
            widgets::open_in_file_manager(dir);
        }
        ui.add(egui::Label::new(RichText::new(vg_core::loader::tilde(dir)).font(style::small()).color(p.text2)).truncate())
            .on_hover_text(dir.display().to_string());
    });
}

pub(crate) fn toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let p = palette(ui.ctx());
    let size = vec2(34.0, 20.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_with_time(resp.id, *on, 0.14);
    let track = style::mix(p.pressed, p.accent, t);
    ui.painter().rect_filled(rect, 10.0, track);
    let x = egui::lerp(rect.min.x + 10.0..=rect.max.x - 10.0, t);
    let knob = pos2(x, rect.center().y);
    ui.painter().circle_filled(knob + vec2(0.0, 0.6), 8.0, Color32::from_black_alpha(50));
    ui.painter().circle_filled(knob, 8.0, Color32::WHITE);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Theme swatch: terminal background + a stripe of the foreground color, outlined with the accent when selected
fn theme_swatch(ui: &mut egui::Ui, theme: &Theme, selected: bool) -> egui::Response {
    let p = palette(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 22.0), Sense::click());
    let c = |rgb: vg_core::Rgb| Color32::from_rgb(rgb.0, rgb.1, rgb.2);
    let inner = rect.shrink(if selected { 2.5 } else { 1.0 });
    ui.painter().rect_filled(inner, 5.0, c(theme.background));
    for (i, k) in [1usize, 2, 4].iter().enumerate() {
        let r = Rect::from_min_size(pos2(inner.min.x + 5.0 + i as f32 * 6.0, inner.center().y - 2.0), vec2(4.0, 4.0));
        ui.painter().rect_filled(r, 1.0, c(theme.ansi[*k]));
    }
    ui.painter().hline(inner.min.x + 5.0..=inner.max.x - 5.0, inner.center().y + 5.0, egui::Stroke::new(1.5, c(theme.foreground)));
    let stroke = if selected {
        egui::Stroke::new(1.5, p.accent)
    } else {
        egui::Stroke::new(1.0, if resp.hovered() { p.text3 } else { p.border })
    };
    ui.painter().rect_stroke(rect.shrink(if selected { 0.75 } else { 0.5 }), 6.5, stroke, egui::StrokeKind::Middle);
    resp.on_hover_text(theme.display_name).on_hover_cursor(egui::CursorIcon::PointingHand)
}
