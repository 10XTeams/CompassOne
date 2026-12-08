//! JSON watch "Add" window. Two tabs:
//! - By agent / skill: pick one on the left, the JSON files its instructions mention in the middle (written ones first, with how
//!   many files match right now), and for a file the plugin's schema documents, its fields that name this agent on the right.
//! - Manual: a file pattern and a JSON path, with a live preview.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use egui::{vec2, Align2, RichText, Ui};
use serde_json::Value;

use vg_core::i18n::t;
use vg_core::json_watch::discover::{self, SchemaField, Source, SourceKind};
use vg_core::json_watch::jpath::{self, Seg};
use vg_core::json_watch::transcript::{self, Event};
use vg_core::json_watch::{self, WatchItem};
use vg_core::tr;

use super::super::CompassOneApp;
use super::Tone;
use crate::kit;
use crate::style::{self, alpha, palette, Palette};
use crate::workspace::PaneId;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum AddTab {
    #[default]
    Sources,
    Recent,
    Manual,
}

/// One candidate file pattern of the picked source, after checking where it actually is
struct Candidate {
    pattern: String,
    writes: bool,
    reads: bool,
    matches: usize,
    /// Found under a different folder than the instructions say
    relocated: bool,
}

#[derive(Default)]
pub(crate) struct AddForm {
    pub(crate) tab: AddTab,
    // Manual tab
    pub(crate) file: String,
    pub(crate) path: String,
    pub(crate) group: String,
    focus: bool,
    // Sources tab
    sources: Vec<Source>,
    search: String,
    picked: Option<usize>,
    candidates: Vec<Candidate>,
    /// The {dir} the candidates were counted against
    cand_dir: String,
    /// The candidate whose fields are shown on the right
    focused: Option<String>,
    show_all_fields: bool,
    /// Parsed schemas by .d.ts path: file pattern → fields
    schemas: BTreeMap<PathBuf, BTreeMap<String, Vec<SchemaField>>>,
    /// The basket: (file pattern, JSON path, group)
    basket: Vec<WatchItem>,
}

impl AddForm {
    /// For screenshots: pick a source by name as if clicked
    #[cfg(test)]
    pub(crate) fn pick(&mut self, name: &str, root: &Path, dir: &str) {
        if let Some(i) = self.sources.iter().position(|s| s.name == name) {
            self.picked = Some(i);
            self.candidates = candidates(&self.sources[i], root, dir);
            self.cand_dir = dir.to_string();
            let src = self.sources[i].clone();
            self.focused = self.candidates.iter().find(|c| has_schema(&mut self.schemas, &src, &c.pattern, root)).map(|c| c.pattern.clone());
            if let Some(f) = self.focused.clone() {
                self.basket.push(WatchItem { file: f, path: "grade_rec".into(), group: name.into() });
            }
        }
    }
}

impl CompassOneApp {
    pub(crate) fn open_watch_add(&mut self, pane: PaneId) {
        let Some(root) = self.jwatch.views.get(&pane).map(|v| v.root.clone()) else { return };
        let has_dir = self.jwatch.store.project(&root).is_some_and(|pw| !pw.dir.is_empty());
        let sources = discover::scan(&root);
        let tab = if sources.iter().any(|s| !s.refs.is_empty()) { AddTab::Sources } else { AddTab::Manual };
        let form = AddForm { tab, file: if has_dir { "{dir}/".into() } else { String::new() }, focus: true, sources, ..Default::default() };
        self.jwatch.adding = Some((pane, form));
    }

    pub(crate) fn watch_add_window(&mut self, ctx: &egui::Context) {
        let Some((pane, _)) = &self.jwatch.adding else { return };
        let pane = *pane;
        let Some(root) = self.jwatch.views.get(&pane).map(|v| v.root.clone()) else {
            self.jwatch.adding = None;
            return;
        };
        let dir = self.jwatch.store.project(&root).map(|pw| pw.dir.clone()).unwrap_or_default();
        let events = self.jwatch.views.get(&pane).map(|v| v.events.clone()).unwrap_or_default();
        let p = palette(ctx);
        let mut close = false;
        let mut add: Vec<WatchItem> = Vec::new();
        let screen = ctx.content_rect();
        let width = 880.0_f32.min(screen.width() - 48.0).max(420.0);
        let height = 440.0_f32.min(screen.height() - 220.0).max(220.0);
        let mut dir_pick = None;
        kit::window("JSON 监视 · 添加").anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(width);
            let sub = tr!("项目根:{}", "Project root: {}", vg_core::loader::tilde(&root));
            if kit::window_header(ui, t("添加监视项", "Add a watch"), Some(&sub)) {
                close = true;
            }
            let form = &mut self.jwatch.adding.as_mut().unwrap().1;
            ui.horizontal(|ui| {
                let labels = [t("按 agent / skill", "By agent / skill"), t("最近读写", "Recent"), t("手动路径", "Manual path")];
                if let Some(i) = kit::segmented(ui, &labels, form.tab as usize) {
                    form.tab = [AddTab::Sources, AddTab::Recent, AddTab::Manual][i];
                    form.focus = form.tab == AddTab::Manual;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let shown = if dir.is_empty() { t("(项目根)", "(project root)").to_string() } else { dir.clone() };
                    egui::ComboBox::from_id_salt("watch-add-dir").selected_text(shown).width(160.0).height(360.0).show_ui(ui, |ui| {
                        for d in json_watch::dir_candidates(&root) {
                            let label = if d.is_empty() { t("(项目根)", "(project root)").to_string() } else { d.clone() };
                            if ui.selectable_label(d == dir, label).clicked() {
                                dir_pick = Some(d);
                            }
                        }
                    });
                    ui.label(RichText::new(t("{dir} =", "{dir} =")).font(style::small()).color(p.text3))
                        .on_hover_text(t("{dir} 代表的文件夹(例如 Penn 的拍摄目录);匹配个数按它算", "The folder {dir} stands for (e.g. a Penn shoot folder); match counts use it"));
                });
            });
            ui.add_space(8.0);
            match form.tab {
                AddTab::Sources => sources_tab(ui, form, &root, &dir, height, &p),
                AddTab::Recent => recent_tab(ui, form, &events, &root, &dir, height, &p),
                AddTab::Manual => manual_tab(ui, form, &root, &dir, &p, &mut add),
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if form.tab != AddTab::Manual {
                    basket(ui, form, &p);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if form.tab != AddTab::Manual {
                        let n = form.basket.len();
                        let label = if n == 0 { t("添加", "Add").to_string() } else { tr!("添加 {n} 项", "Add {n}") };
                        if kit::button(ui, &label, kit::Kind::Primary, n > 0).clicked() {
                            add = std::mem::take(&mut form.basket);
                        }
                    } else {
                        let ok = !form.file.trim().is_empty() && jpath::parse(&form.path).is_ok();
                        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if kit::button(ui, t("添加", "Add"), kit::Kind::Primary, ok).clicked() || (enter && ok) {
                            add.push(WatchItem { file: form.file.trim().to_string(), path: form.path.trim().to_string(), group: form.group.trim().to_string() });
                        }
                    }
                    if kit::button(ui, t("取消", "Cancel"), kit::Kind::Secondary, true).clicked() {
                        close = true;
                    }
                });
            });
        });
        if let Some(d) = dir_pick {
            self.jwatch.store.project_mut(&root).dir = d;
            self.jwatch.save();
        }
        if !add.is_empty() {
            let pw = self.jwatch.store.project_mut(&root);
            for it in add {
                pw.add(it);
            }
            self.jwatch.save();
            close = true;
        }
        if close {
            self.jwatch.adding = None;
        }
    }
}

fn kind_label(k: SourceKind) -> &'static str {
    match k {
        SourceKind::Agent => "AGENT",
        SourceKind::Skill => "SKILL",
    }
}

/// Recompute where the picked source's files are, against the current {dir}
fn candidates(src: &Source, root: &Path, dir: &str) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    for r in &src.refs {
        let n = count(root, dir, &r.pattern);
        let located = if n == 0 { discover::locate(root, dir, &r.pattern) } else { vec![] };
        let list: Vec<(String, bool)> = if located.is_empty() { vec![(r.pattern.clone(), false)] } else { located.into_iter().map(|p| (p, true)).collect() };
        for (pattern, relocated) in list {
            if let Some(c) = out.iter_mut().find(|c| c.pattern == pattern) {
                c.writes |= r.writes;
                c.reads |= r.reads;
                continue;
            }
            let matches = count(root, dir, &pattern);
            out.push(Candidate { pattern, writes: r.writes, reads: r.reads, matches, relocated });
        }
    }
    // Written and existing first
    out.sort_by(|a, b| b.writes.cmp(&a.writes).then_with(|| (b.matches > 0).cmp(&(a.matches > 0))).then_with(|| a.pattern.cmp(&b.pattern)));
    out
}

fn count(root: &Path, dir: &str, pattern: &str) -> usize {
    json_watch::resolve(root, dir, pattern).iter().filter(|p| p.is_file()).count()
}

fn short(pattern: &str) -> &str {
    pattern.strip_prefix("{dir}/").unwrap_or(pattern)
}

fn sources_tab(ui: &mut Ui, form: &mut AddForm, root: &Path, dir: &str, height: f32, p: &Palette) {
    if form.sources.is_empty() {
        ui.label(RichText::new(t(
            "没找到 agent / skill:会看项目的 .claude/agents、.claude/skills,项目里的插件(含 .claude-plugin/ 的文件夹),以及 ~/.claude 下的。可以改用「手动路径」。",
            "No agents or skills found: looked in the project's .claude/agents and .claude/skills, plugins inside the project (folders with .claude-plugin/), and ~/.claude. Use Manual path instead.",
        )).color(p.text2));
        return;
    }
    if let Some(i) = form.picked.filter(|_| form.cand_dir != dir) {
        form.candidates = candidates(&form.sources[i], root, dir);
        form.cand_dir = dir.to_string();
    }
    let total = ui.available_width();
    let col1 = 230.0_f32.min(total * 0.3);
    let col3 = 260.0_f32.min(total * 0.3);
    let col2 = total - col1 - col3 - 2.0 * ui.spacing().item_spacing.x;
    ui.horizontal_top(|ui| {
        // Left: agents and skills
        column(ui, col1, height, p, |ui| {
            ui.add(egui::TextEdit::singleline(&mut form.search).hint_text(t("搜索…", "Search…")).desired_width(f32::INFINITY).margin(vec2(6.0, 3.0)));
            ui.add_space(4.0);
            let q = form.search.trim().to_lowercase();
            egui::ScrollArea::vertical().id_salt("watch-add-src").auto_shrink([false, false]).show(ui, |ui| {
                let mut last_kind = None;
                for (i, s) in form.sources.iter().enumerate() {
                    if !q.is_empty() && !s.name.to_lowercase().contains(&q) && !s.origin.to_lowercase().contains(&q) {
                        continue;
                    }
                    if last_kind != Some(s.kind) {
                        last_kind = Some(s.kind);
                        ui.add_space(4.0);
                        ui.label(RichText::new(kind_label(s.kind)).font(crate::fonts::semibold(10.5)).color(p.text3));
                    }
                    let selected = form.picked == Some(i);
                    let resp = list_row(ui, selected, p, &s.name, &s.origin, s.refs.len());
                    let resp = resp.on_hover_text(vg_core::loader::tilde(&s.path));
                    if resp.clicked() && !selected {
                        form.picked = Some(i);
                        form.candidates = candidates(s, root, dir);
                        form.cand_dir = dir.to_string();
                        form.focused = form.candidates.iter().find(|c| has_schema(&mut form.schemas, s, &c.pattern, root)).map(|c| c.pattern.clone());
                    }
                }
            });
        });
        // Middle: its JSON files
        column(ui, col2, height, p, |ui| {
            let Some(si) = form.picked else {
                ui.label(RichText::new(t("← 先选一个 agent 或 skill", "← Pick an agent or skill")).color(p.text3));
                return;
            };
            let src = form.sources[si].clone();
            ui.label(RichText::new(tr!("{} 提到的 JSON", "JSON mentioned by {}", src.name)).font(crate::fonts::semibold(12.0)).color(p.text2));
            ui.add_space(4.0);
            if form.candidates.is_empty() {
                ui.label(RichText::new(t("它的说明里没有提到 .json 文件", "Its instructions don't mention any .json file")).color(p.text3));
                return;
            }
            egui::ScrollArea::vertical().id_salt("watch-add-files").auto_shrink([false, false]).show(ui, |ui| {
                for c in &form.candidates {
                    let item = WatchItem { file: c.pattern.clone(), path: String::new(), group: src.name.clone() };
                    let mut on = form.basket.contains(&item);
                    let schema = has_schema(&mut form.schemas, &src, &c.pattern, root);
                    let focused = form.focused.as_deref() == Some(c.pattern.as_str());
                    let resp = ui
                        .horizontal(|ui| {
                            if kit::checkbox(ui, &mut on, "").changed() {
                                toggle(&mut form.basket, item.clone(), on);
                            }
                            let text_color = if c.matches > 0 { p.text } else { p.text3 };
                            let mut job = RichText::new(short(&c.pattern)).font(egui::FontId::monospace(12.0)).color(text_color);
                            if focused {
                                job = job.strong();
                            }
                            let r = ui.add(egui::Label::new(job).sense(egui::Sense::click()).truncate());
                            tag(ui, c.writes, t("写", "W"), p.accent, p);
                            tag(ui, c.reads, t("读", "R"), p.text3, p);
                            let (count, color) = match c.matches {
                                0 => (t("暂无", "none yet").to_string(), p.text3),
                                1 => (String::new(), p.text3),
                                n => (tr!("{n} 个", "{n} files"), p.text2),
                            };
                            if !count.is_empty() {
                                ui.label(RichText::new(count).font(style::small()).color(color));
                            }
                            if c.relocated {
                                ui.label(RichText::new(t("按实际位置", "found here")).font(style::small()).color(p.warn))
                                    .on_hover_text(t("说明里写的位置下没有,这是在 {dir} 里找到的同名文件", "Not where the instructions say; this is where files of that name are under {dir}"));
                            }
                            if schema {
                                ui.label(RichText::new(t("字段 ›", "fields ›")).font(style::small()).color(if focused { p.accent } else { p.text3 }));
                            }
                            r
                        })
                        .inner;
                    if resp.clicked() {
                        if schema {
                            form.focused = Some(c.pattern.clone());
                        } else {
                            toggle(&mut form.basket, item, !on);
                        }
                    }
                }
            });
        });
        // Right: fields of the focused file
        column(ui, col3, height, p, |ui| {
            let (Some(si), Some(pattern)) = (form.picked, form.focused.clone()) else {
                ui.label(RichText::new(t("插件带 .d.ts 说明时,这里列出该文件里和它相关的字段", "When the plugin ships a .d.ts schema, the file's fields related to it show here")).color(p.text3));
                return;
            };
            let src = form.sources[si].clone();
            let fields = schema_for(&mut form.schemas, &src, &pattern, root);
            let mut related: Vec<(SchemaField, bool, bool)> = fields
                .iter()
                .map(|f| (f.clone(), discover::mentions(&f.writes, &src.name), discover::mentions(&f.reads, &src.name)))
                .filter(|(_, w, r)| form.show_all_fields || *w || *r)
                .collect();
            related.sort_by_key(|(_, w, r)| (!*w, !*r));
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr!("{} 的字段", "Fields of {}", short(&pattern))).font(crate::fonts::semibold(12.0)).color(p.text2));
            });
            kit::checkbox(ui, &mut form.show_all_fields, t("显示全部字段", "Show all fields"));
            ui.add_space(2.0);
            if related.is_empty() {
                ui.label(RichText::new(t("说明里没有字段写明和它有关", "No field notes mention it")).color(p.text3));
            }
            egui::ScrollArea::vertical().id_salt("watch-add-fields").auto_shrink([false, false]).show(ui, |ui| {
                for (f, w, r) in related {
                    let item = WatchItem { file: pattern.clone(), path: f.name.clone(), group: src.name.clone() };
                    let mut on = form.basket.contains(&item);
                    ui.horizontal(|ui| {
                        if kit::checkbox(ui, &mut on, "").changed() {
                            toggle(&mut form.basket, item.clone(), on);
                        }
                        let resp = ui.add(egui::Label::new(RichText::new(&f.name).font(egui::FontId::monospace(12.0)).color(p.text)).sense(egui::Sense::click()));
                        tag(ui, w, t("写", "W"), p.accent, p);
                        tag(ui, r, t("读", "R"), p.text3, p);
                        let tip = format!("@writes {}\n@reads  {}", if f.writes.is_empty() { "—" } else { &f.writes }, if f.reads.is_empty() { "—" } else { &f.reads });
                        if resp.on_hover_text(tip).clicked() {
                            toggle(&mut form.basket, item, !on);
                        }
                    });
                }
            });
        });
    });
}

/// The item for a file seen in the transcript: under `{dir}` when it's there, else relative to the project root, else absolute
fn item_for(path: &Path, root: &Path, dir: &str, who: &str) -> WatchItem {
    let under_dir = if dir.is_empty() { None } else { path.strip_prefix(root.join(dir)).ok() };
    let file = match (under_dir, path.strip_prefix(root)) {
        (Some(rel), _) => format!("{{dir}}/{}", rel.to_string_lossy()),
        (None, Ok(rel)) => rel.to_string_lossy().into_owned(),
        _ => path.to_string_lossy().into_owned(),
    };
    WatchItem { file, path: String::new(), group: transcript::short_who(who).to_string() }
}

fn recent_tab(ui: &mut Ui, form: &mut AddForm, events: &[Event], root: &Path, dir: &str, height: f32, p: &Palette) {
    if events.is_empty() {
        ui.label(RichText::new(t(
            "这个窗格里还没看到 Claude 读写 .json:这里列出当前 Claude 会话(含子代理)用 Read / Write / Edit 或在 Bash 命令里碰过的 JSON。",
            "No .json reads or writes seen in this pane yet: this lists the JSON the pane's Claude session (and its subagents) touched with Read / Write / Edit or named in a Bash command.",
        )).color(p.text2));
        return;
    }
    // One row per file, newest first, with what was done to it and by whom
    let mut rows: Vec<(&Event, Vec<transcript::Op>, usize)> = Vec::new();
    for e in events {
        if let Some(r) = rows.iter_mut().find(|r| r.0.path == e.path) {
            if !r.1.contains(&e.op) {
                r.1.push(e.op);
            }
            r.2 += 1;
        } else {
            rows.push((e, vec![e.op], 1));
        }
    }
    egui::Frame::NONE.fill(alpha(p.field, 0.6)).corner_radius(8.0).inner_margin(8.0).show(ui, |ui| {
        ui.set_height(height);
        egui::ScrollArea::vertical().id_salt("watch-add-recent").auto_shrink([false, false]).show(ui, |ui| {
            for (e, ops, n) in rows.iter().take(300) {
                let item = item_for(&e.path, root, dir, &e.who);
                let mut on = form.basket.iter().any(|b| b.file == item.file && b.path.is_empty());
                ui.horizontal(|ui| {
                    if kit::checkbox(ui, &mut on, "").changed() {
                        toggle(&mut form.basket, item.clone(), on);
                    }
                    ui.label(RichText::new(super::fmt_clock(e.at_ms)).font(style::small()).color(p.text3));
                    for op in ops {
                        tag(ui, true, op.label(), if op.writes() { p.accent } else { p.text3 }, p);
                    }
                    let shown = item.file.clone();
                    let exists = e.path.is_file();
                    let resp = ui.add(egui::Label::new(RichText::new(shown).font(egui::FontId::monospace(12.0)).color(if exists { p.text } else { p.text3 })).sense(egui::Sense::click()).truncate());
                    let mut tip = vg_core::loader::tilde(&e.path);
                    if !e.detail.is_empty() {
                        tip = format!("{tip}\n$ {}", e.detail);
                    }
                    if *n > 1 {
                        tip = format!("{tip}\n{}", tr!("共 {n} 次", "{n} times in all"));
                    }
                    if resp.on_hover_text(tip).clicked() {
                        toggle(&mut form.basket, item.clone(), !on);
                    }
                    if !e.who.is_empty() {
                        ui.label(RichText::new(transcript::short_who(&e.who)).font(style::small()).color(p.text2));
                    }
                });
            }
        });
    });
}

fn toggle(basket: &mut Vec<WatchItem>, item: WatchItem, on: bool) {
    basket.retain(|i| *i != item);
    if on {
        basket.push(item);
    }
}

fn schema_for(cache: &mut BTreeMap<PathBuf, BTreeMap<String, Vec<SchemaField>>>, src: &Source, pattern: &str, root: &Path) -> Vec<SchemaField> {
    for s in &src.schemas {
        let parsed = cache.entry(s.clone()).or_insert_with(|| {
            let text = std::fs::read_to_string(s).unwrap_or_default();
            let plugin = src.path.ancestors().find(|a| a.join(".claude-plugin").is_dir()).unwrap_or(root);
            discover::schema_fields(&text, plugin, root)
        });
        if let Some(f) = parsed.get(pattern) {
            return f.clone();
        }
    }
    Vec::new()
}

fn has_schema(cache: &mut BTreeMap<PathBuf, BTreeMap<String, Vec<SchemaField>>>, src: &Source, pattern: &str, root: &Path) -> bool {
    !schema_for(cache, src, pattern, root).is_empty()
}

/// A bordered column of fixed size
fn column(ui: &mut Ui, w: f32, h: f32, p: &Palette, add: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE.fill(alpha(p.field, 0.6)).corner_radius(8.0).inner_margin(8.0).show(ui, |ui| {
        ui.set_width(w - 16.0);
        ui.set_height(h);
        ui.vertical(|ui| add(ui));
    });
}

fn list_row(ui: &mut Ui, selected: bool, p: &Palette, name: &str, origin: &str, n: usize) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), egui::Sense::click());
    if selected {
        ui.painter().rect_filled(rect, 5.0, alpha(p.accent, 0.24));
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, 5.0, p.hover);
    }
    let painter = ui.painter_at(rect.shrink2(vec2(6.0, 0.0)));
    let right = painter.text(rect.right_center() - vec2(8.0, 0.0), Align2::RIGHT_CENTER, if n == 0 { "–".to_string() } else { n.to_string() }, style::small(), p.text3);
    let painter = painter.with_clip_rect(egui::Rect::from_min_max(rect.min, egui::pos2(right.min.x - 6.0, rect.max.y)));
    let nr = painter.text(rect.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, name, style::body(), if n == 0 { p.text3 } else { p.text });
    if !origin.is_empty() {
        painter.text(egui::pos2(nr.max.x + 6.0, rect.center().y), Align2::LEFT_CENTER, origin, style::small(), p.text3);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn tag(ui: &mut Ui, on: bool, text: &str, color: egui::Color32, p: &Palette) {
    if !on {
        return;
    }
    let _ = p;
    egui::Frame::NONE.fill(alpha(color, 0.16)).corner_radius(4.0).inner_margin(vec2(4.0, 0.0)).show(ui, |ui| {
        ui.label(RichText::new(text).font(style::small()).color(color));
    });
}

fn basket(ui: &mut Ui, form: &mut AddForm, p: &Palette) {
    if form.basket.is_empty() {
        ui.label(RichText::new(t("勾选要监视的文件或字段", "Tick the files or fields to watch")).font(style::small()).color(p.text3));
        return;
    }
    let mut remove = None;
    ui.label(RichText::new(t("已选:", "Picked:")).font(style::small()).color(p.text2));
    for (i, it) in form.basket.iter().enumerate().take(6) {
        let text = if it.path.is_empty() { short(&it.file).to_string() } else { format!("{} › {}", short(&it.file), it.path) };
        if ui.add(egui::Button::new(RichText::new(format!("{text}  ×")).font(style::small())).small()).clicked() {
            remove = Some(i);
        }
    }
    if form.basket.len() > 6 {
        ui.label(RichText::new(tr!("等 {} 项", "+{} more", form.basket.len() - 6)).font(style::small()).color(p.text3));
    }
    if let Some(i) = remove {
        form.basket.remove(i);
    }
}

fn manual_tab(ui: &mut Ui, form: &mut AddForm, root: &Path, dir: &str, p: &Palette, _add: &mut Vec<WatchItem>) {
    let field = |ui: &mut Ui, label: &str, text: &mut String, hint: &str, focus: bool| {
        ui.label(RichText::new(label).font(style::small()).color(p.text2));
        let r = ui.add(egui::TextEdit::singleline(text).hint_text(hint).desired_width(f32::INFINITY).margin(vec2(8.0, 4.0)));
        if focus {
            r.request_focus();
        }
        ui.add_space(6.0);
    };
    field(ui, t("文件(相对项目根,可用 {dir} 和 *)", "File (relative to the project root; {dir} and * allowed)"), &mut form.file, "{dir}/shot.json", form.focus);
    form.focus = false;
    field(ui, t("JSON 路径(空 = 整个文件)", "JSON path (empty = whole file)"), &mut form.path, "grade_rec · cameras[*].lens", false);
    field(ui, t("分组(可空)", "Group (optional)"), &mut form.group, t("手动", "Manual"), false);
    let files = json_watch::resolve(root, dir, form.file.trim());
    let (msg, tone) = preview_line(root, &files, &jpath::parse(&form.path), form.file.trim());
    ui.label(RichText::new(msg).font(style::small()).color(match tone {
        Tone::Ok => p.text2,
        Tone::Warn => p.warn,
        Tone::Err => p.error,
    }));
}

/// What the manual form's inputs currently point at
fn preview_line(root: &Path, files: &[PathBuf], segs: &Result<Vec<Seg>, String>, file: &str) -> (String, Tone) {
    if file.is_empty() {
        return (t("填一个文件", "Enter a file").into(), Tone::Warn);
    }
    let segs = match segs {
        Ok(s) => s,
        Err(e) => return (tr!("JSON 路径有误:{e}", "Bad JSON path: {e}"), Tone::Err),
    };
    let globbed = file.contains(['*', '?']);
    if files.is_empty() || (!globbed && !files[0].is_file()) {
        return (t("现在还没有这个文件;加进去后等它出现", "No such file yet; it will show once it appears").into(), Tone::Warn);
    }
    let first = &files[0];
    let parsed = std::fs::read(first).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let Some(v) = parsed else {
        return (tr!("{} 不是有效的 JSON(可能正在写)", "{} isn't valid JSON (maybe mid-write)", json_watch::rel_display(root, first)), Tone::Warn);
    };
    let hits = jpath::eval(&v, segs);
    let head = if globbed { tr!("匹配 {} 个文件;", "{} files match; ", files.len()) } else { String::new() };
    match hits.as_slice() {
        [] => (tr!("{head}路径在文件里还不存在", "{head}the path isn't in the file yet"), Tone::Warn),
        [(_, one)] => (tr!("{head}当前值:{}", "{head}current value: {}", jpath::preview(one, 60)), Tone::Ok),
        many => (tr!("{head}匹配 {} 处", "{head}{} matches", many.len()), Tone::Ok),
    }
}
