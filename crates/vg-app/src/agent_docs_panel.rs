//! Agent instructions panel: view and edit CLAUDE.md / AGENTS.md for the CLI running in the current pane,
//! save the text as a template or load one in. Unsaved drafts are kept per file while the app runs,
//! so closing the window or switching file never throws edits away. File logic lives in `vg_core::agent_docs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use egui::{vec2, RichText};

use vg_core::agent_docs::{self, Agent, Scope};
use vg_core::i18n::t;
use vg_core::loader::tilde;
use vg_core::tr;

use crate::icons::{self, Icon};
use crate::kit;
use crate::style::{self, palette};

struct Doc {
    text: String,
    /// What's on disk as of the last read / save
    disk: String,
    exists: bool,
}

impl Doc {
    fn dirty(&self) -> bool {
        self.text != self.disk
    }
}

pub struct AgentDocsPanel {
    agent: Agent,
    scope: Scope,
    /// The CLI's working directory (or the pane's)
    dir: Option<PathBuf>,
    /// The agent recognized in the pane when the panel opened
    detected: Option<Agent>,
    docs: HashMap<PathBuf, Doc>,
    current: Option<PathBuf>,
    templates: Vec<String>,
    template_name: String,
    naming_template: bool,
    /// The file changed on disk since it was read; the next save asks first
    conflict: bool,
    message: Option<(String, bool)>,
    tpl_dir: PathBuf,
}

impl Default for AgentDocsPanel {
    fn default() -> Self {
        AgentDocsPanel {
            agent: Agent::Claude,
            scope: Scope::Project,
            dir: None,
            detected: None,
            docs: HashMap::new(),
            current: None,
            templates: Vec::new(),
            template_name: String::new(),
            naming_template: false,
            conflict: false,
            message: None,
            tpl_dir: agent_docs::templates_dir(),
        }
    }
}

#[derive(Default)]
pub struct PanelOutput {
    pub close: bool,
}

impl AgentDocsPanel {
    /// Open for the current pane: `detected` = agent running in the foreground and its directory; `pane_cwd` = the shell's directory
    pub fn open(&mut self, detected: Option<(Agent, Option<PathBuf>)>, pane_cwd: Option<PathBuf>) {
        self.detected = detected.as_ref().map(|d| d.0);
        if let Some(agent) = self.detected {
            self.agent = agent;
        }
        self.dir = detected.and_then(|d| d.1).or(pane_cwd);
        self.scope = if self.dir.is_some() { Scope::Project } else { Scope::Global };
        self.message = None;
        self.naming_template = false;
        self.refresh_templates();
        self.select();
    }

    fn refresh_templates(&mut self) {
        self.templates = agent_docs::list_templates(&self.tpl_dir);
    }

    /// Point at the file for the current agent + scope. A draft with unsaved edits is kept; otherwise reread from disk
    fn select(&mut self) {
        self.conflict = false;
        self.current = agent_docs::target(self.agent, self.scope, self.dir.as_deref());
        let Some(path) = self.current.clone() else { return };
        if self.docs.get(&path).is_some_and(Doc::dirty) {
            return;
        }
        self.reload(&path);
    }

    fn reload(&mut self, path: &Path) {
        self.conflict = false;
        match agent_docs::read(path) {
            Ok(text) => {
                let exists = path.is_file();
                self.docs.insert(path.to_path_buf(), Doc { text: text.clone(), disk: text, exists });
            }
            Err(e) => {
                self.docs.remove(path);
                self.message = Some((tr!("读取失败:{e}", "Couldn't read it: {e}"), true));
            }
        }
    }

    fn save(&mut self, force: bool) {
        let Some(path) = self.current.clone() else { return };
        let Some(doc) = self.docs.get_mut(&path) else { return };
        // Someone (claude itself, an editor, git) changed the file after we read it: ask before overwriting
        let on_disk = agent_docs::read(&path).unwrap_or_default();
        if !force && on_disk != doc.disk && on_disk != doc.text {
            self.conflict = true;
            return;
        }
        match agent_docs::write(&path, &doc.text) {
            Ok(()) => {
                doc.disk = doc.text.clone();
                doc.exists = true;
                self.conflict = false;
                self.message = Some((tr!("已保存 {}", "Saved {}", tilde(&path)), false));
            }
            Err(e) => self.message = Some((tr!("保存失败:{e}", "Couldn't save: {e}"), true)),
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> PanelOutput {
        let p = palette(ui.ctx());
        let mut out = PanelOutput::default();

        // Agent + scope
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let labels: Vec<String> = Agent::ALL
                .iter()
                .map(|a| if Some(*a) == self.detected { format!("{} ●", a.file_name()) } else { a.file_name().to_string() })
                .collect();
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let current = Agent::ALL.iter().position(|a| *a == self.agent).unwrap_or(0);
            if let Some(i) = kit::segmented(ui, &refs, current) {
                self.agent = Agent::ALL[i];
                self.select();
            }
            let scopes = [Scope::Project, Scope::Global];
            let current = scopes.iter().position(|s| *s == self.scope).unwrap_or(0);
            let seg = ui.add_enabled_ui(self.dir.is_some(), |ui| kit::segmented(ui, &[t("项目", "Project"), t("全局", "Global")], current));
            if let Some(i) = seg.inner {
                self.scope = scopes[i];
                self.select();
            }
            seg.response.on_hover_text(t(
                "项目:当前目录往上到仓库根,最近的那份;没有就在仓库根新建\n全局:主目录下的那份,对所有项目生效",
                "Project: the nearest one from the current folder up to the repository root; if none, a new one at the root\nGlobal: the one in your home folder, applied to every project",
            ));
        });
        let hint = match self.detected {
            Some(a) => tr!("当前窗格在跑 {},已选它读的文件(● 标记)", "The current pane is running {}; picked the file it reads (marked ●)", match a {
                Agent::Claude => "Claude Code",
                Agent::Codex => "Codex",
            }),
            None => t("当前窗格没在跑 claude / codex,可手动切换", "No claude / codex running in the current pane; switch by hand").to_string(),
        };
        ui.label(RichText::new(hint).font(style::small()).color(p.text3));
        ui.add_space(4.0);

        let Some(path) = self.current.clone() else {
            ui.label(RichText::new(t("无法确定当前终端的工作目录", "Can't determine the current terminal's working directory")).color(p.text2));
            return out;
        };

        // Path row: file, state, template actions
        let dirty = self.docs.get(&path).is_some_and(Doc::dirty);
        let exists = self.docs.get(&path).is_some_and(|d| d.exists);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let (r, _) = ui.allocate_exact_size(vec2(16.0, 24.0), egui::Sense::hover());
            icons::paint(ui.painter(), r, 13.0, Icon::File, p.text3);
            ui.label(RichText::new(tilde(&path)).font(style::small()).color(p.text2)).on_hover_text(path.display().to_string());
            if !exists {
                ui.label(RichText::new(t("(新文件,保存时创建)", "(new file, created on save)")).font(style::small()).color(p.text3));
            } else if dirty {
                ui.label(RichText::new(t("· 未保存", "· unsaved")).font(style::small()).color(p.warn));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if kit::icon_button_sized(ui, Icon::Refresh, false, 24.0, 13.0)
                    .on_hover_text(t("从磁盘重新读取(丢弃未保存的修改)", "Reread from disk (discards unsaved edits)"))
                    .clicked()
                {
                    self.reload(&path);
                    self.message = None;
                }
                self.template_menu(ui, &path);
            });
        });

        if self.naming_template {
            self.template_name_row(ui, &path);
        }

        // Editor
        let mono = egui::FontId::monospace(12.5);
        let height = (ui.ctx().content_rect().height() - 300.0).clamp(220.0, 520.0);
        if let Some(doc) = self.docs.get_mut(&path) {
            egui::ScrollArea::vertical().max_height(height).min_scrolled_height(height).auto_shrink([false, false]).show(ui, |ui| {
                let hint = tr!(
                    "{} 还是空的。写下给 agent 的项目约定,或从「模板」载入一份",
                    "{} is empty. Write the project rules for the agent, or load one from Templates",
                    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                );
                ui.add(
                    egui::TextEdit::multiline(&mut doc.text)
                        .font(mono)
                        .code_editor()
                        .hint_text(hint)
                        .desired_width(f32::INFINITY)
                        .desired_rows(((height / 17.0) as usize).max(8))
                        .lock_focus(true),
                );
            });
        }
        ui.add_space(8.0);

        // Footer: message + Save
        let dirty = self.docs.get(&path).is_some_and(Doc::dirty);
        let save_key = ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S));
        ui.horizontal(|ui| {
            if self.conflict {
                ui.label(RichText::new(t("文件在外部被改过了", "The file was changed outside")).font(style::small()).color(p.warn));
            } else if let Some((msg, err)) = &self.message {
                ui.label(RichText::new(msg).font(style::small()).color(if *err { p.error } else { p.text3 }));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.conflict {
                    if kit::button(ui, t("覆盖保存", "Overwrite"), kit::Kind::Danger, true).clicked() {
                        self.save(true);
                    }
                    if kit::button(ui, t("读取外部版本", "Load theirs"), kit::Kind::Secondary, true).clicked() {
                        self.reload(&path);
                        self.message = Some((t("已读取外部版本,你的修改已丢弃", "Loaded the outside version; your edits were discarded").into(), false));
                    }
                } else {
                    let tip = tr!("保存  {}", "Save  {}", if cfg!(target_os = "macos") { "⌘S" } else { "Ctrl+S" });
                    if kit::button(ui, t("保存", "Save"), kit::Kind::Primary, dirty).on_hover_text(tip).clicked() || (save_key && dirty) {
                        self.save(false);
                    }
                    if kit::button(ui, t("关闭", "Close"), kit::Kind::Secondary, true).clicked() {
                        out.close = true;
                    }
                }
            });
        });
        out
    }

    /// "模板 ▾" menu: save the editor text as a template, load one (replaces the editor text, not saved until you click Save), delete one
    fn template_menu(&mut self, ui: &mut egui::Ui, path: &Path) {
        let resp = ui.add(egui::Button::new(RichText::new(t("模板 ▾", "Templates ▾")).font(style::small())).frame(false));
        let mut load = None;
        let mut delete = None;
        egui::Popup::menu(&resp).align(egui::RectAlign::BOTTOM).width(240.0).gap(4.0).show(|ui| {
            if ui.button(t("把当前内容存为模板…", "Save current text as template…")).clicked() {
                self.naming_template = true;
                if self.template_name.is_empty() {
                    self.template_name = self.dir.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                }
                ui.close();
            }
            ui.separator();
            if self.templates.is_empty() {
                ui.label(RichText::new(t("还没有模板", "No templates yet")).font(style::small()));
            }
            for name in &self.templates {
                ui.horizontal(|ui| {
                    if ui.button(tr!("载入「{name}」", "Load \"{name}\"")).on_hover_text(t("替换编辑器里的内容,点保存才写入文件", "Replaces the editor text; written to the file only when you Save")).clicked() {
                        load = Some(name.clone());
                        ui.close();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if kit::icon_button_sized(ui, Icon::Trash, false, 22.0, 12.0).on_hover_text(t("删除这个模板", "Delete this template")).clicked() {
                            delete = Some(name.clone());
                        }
                    });
                });
            }
        });
        if let Some(name) = load {
            match agent_docs::load_template(&self.tpl_dir, &name) {
                Ok(text) => {
                    if let Some(doc) = self.docs.get_mut(path) {
                        doc.text = text;
                    }
                    self.message = Some((tr!("已载入模板「{name}」,点保存写入文件", "Loaded template \"{name}\"; click Save to write the file"), false));
                }
                Err(e) => self.message = Some((tr!("载入失败:{e}", "Couldn't load it: {e}"), true)),
            }
        }
        if let Some(name) = delete {
            match agent_docs::delete_template(&self.tpl_dir, &name) {
                Ok(()) => self.message = Some((tr!("已删除模板「{name}」", "Deleted template \"{name}\""), false)),
                Err(e) => self.message = Some((tr!("删除失败:{e}", "Couldn't delete it: {e}"), true)),
            }
            self.refresh_templates();
        }
    }

    fn template_name_row(&mut self, ui: &mut egui::Ui, path: &Path) {
        let p = palette(ui.ctx());
        let exists = agent_docs::sanitize_name(&self.template_name).is_some_and(|n| self.templates.contains(&n));
        let mut done = false;
        kit::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(t("模板名", "Template name")).color(p.text2));
                let edit = ui.add(egui::TextEdit::singleline(&mut self.template_name).desired_width(200.0));
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let valid = agent_docs::sanitize_name(&self.template_name).is_some();
                    let label = if exists { t("覆盖", "Overwrite") } else { t("存为模板", "Save template") };
                    let kind = if exists { kit::Kind::Danger } else { kit::Kind::Primary };
                    if kit::button(ui, label, kind, valid).clicked() || (enter && valid) {
                        let text = self.docs.get(path).map(|d| d.text.clone()).unwrap_or_default();
                        match agent_docs::save_template(&self.tpl_dir, &self.template_name, &text) {
                            Ok(_) => {
                                let name = agent_docs::sanitize_name(&self.template_name).unwrap_or_default();
                                self.message = Some((tr!("已存为模板「{name}」", "Saved as template \"{name}\""), false));
                                done = true;
                            }
                            Err(e) => self.message = Some((tr!("存模板失败:{e}", "Couldn't save the template: {e}"), true)),
                        }
                    }
                    if kit::button(ui, t("取消", "Cancel"), kit::Kind::Secondary, true).clicked() {
                        done = true;
                    }
                });
            });
            if exists {
                ui.label(RichText::new(t("同名模板已存在,会被覆盖", "A template with this name exists and will be overwritten")).font(style::small()).color(p.warn));
            }
        });
        ui.add_space(4.0);
        if done {
            self.naming_template = false;
            self.template_name.clear();
            self.refresh_templates();
        }
    }
}
