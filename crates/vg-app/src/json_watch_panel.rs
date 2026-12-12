//! JSON watch panel: like a debugger's watch window, for the JSON files agents / skills read and write.
//! Shares the side slot with the file preview (one or the other, single-pane tabs only), on the left or right of the terminal.
//! Data and logic live in `vg_core::json_watch`; design in `backlog/json-watch.md`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egui::{pos2, vec2, Align2, Rect, Sense, Ui};
use serde_json::Value;

use vg_core::i18n::t;
use vg_core::json_watch::diff::{change_at, Change};
use vg_core::json_watch::jpath::{self, Seg};
use vg_core::json_watch::poll::{now_ms, FileState, Poller, Snapshot, Status};
use vg_core::json_watch::transcript::{self, Event};
use vg_core::json_watch::{self, ProjectWatch, WatchItem, WatchStore};
use vg_core::tr;

use super::files::Side;
use super::CompassOneApp;
use crate::icons::{self, Icon};
use crate::kit;
use crate::style::{self, alpha, palette, Palette};
use crate::workspace::PaneId;

const ROW_H: f32 = 22.0;
const HEADER_H: f32 = 34.0;
const INDENT: f32 = 14.0;
const WIDTH_DEFAULT: f32 = 340.0;
const WIDTH_MIN: f32 = 240.0;
/// Space always left for the terminal
const TERM_MIN: f32 = 240.0;
/// Background highlight of a changed node fades over this long
const FLASH: Duration = Duration::from_secs(3);
/// The change dot and the old value stay this long
const MARK: Duration = Duration::from_secs(30);
/// Children listed per container before "… N more"
const MAX_CHILDREN: usize = 200;

#[path = "json_watch_add.rs"]
mod add;
pub(crate) use add::AddForm;
#[cfg(test)]
pub(crate) use add::AddTab;

/// Per-pane view state (kept while the panel is tucked away behind the file preview)
#[derive(Default)]
pub(crate) struct WatchView {
    /// Project root the list belongs to; follows the pane's working directory
    pub(crate) root: PathBuf,
    cwd: Option<PathBuf>,
    /// Expand state that differs from the default, keyed by node
    expanded: HashMap<String, bool>,
    filter: String,
    /// Changes after this time count as unseen (the status bar badge)
    last_seen_ms: i64,
    /// JSON reads / writes in the pane's Claude session, newest first (for "Recent" and "who changed it")
    pub(crate) events: Vec<Event>,
    events_stamp: Option<(PathBuf, i64)>,
    events_checked: Option<std::time::Instant>,
    /// The detail view (version history of one value), when open
    detail: Option<Detail>,
}

/// History of one watched value: pick a version on the timeline, see it as a tree or as a diff against another
struct Detail {
    file: PathBuf,
    /// Concrete JSON path ("" = whole file)
    jpath: String,
    label: String,
    /// Selected snapshot (index into the file's history); None = latest
    sel: Option<usize>,
    /// Compare against this one; None = the one before `sel`
    base: Option<usize>,
    tree: bool,
}

pub(crate) struct JsonWatch {
    pub(crate) store: WatchStore,
    pub(crate) poller: Poller,
    pub(crate) views: HashMap<PaneId, WatchView>,
    width: [f32; 2],
    /// The add window, for this pane
    pub(crate) adding: Option<(PaneId, AddForm)>,
    /// One of the panel's text boxes has the keyboard: the terminal must not grab it back
    pub(crate) wants_keyboard: bool,
}

impl Default for JsonWatch {
    fn default() -> Self {
        JsonWatch {
            store: WatchStore::load(),
            poller: Poller::default(),
            views: HashMap::new(),
            width: [WIDTH_DEFAULT; 2],
            adding: None,
            wants_keyboard: false,
        }
    }
}

impl JsonWatch {
    /// Files currently watched by any pane (shown or tucked away)
    fn watched_files(&self) -> Vec<PathBuf> {
        let mut roots: Vec<&PathBuf> = self.views.values().map(|v| &v.root).collect();
        roots.sort();
        roots.dedup();
        let mut out = Vec::new();
        for root in roots {
            let Some(pw) = self.store.project(root) else { continue };
            for it in &pw.items {
                out.extend(json_watch::resolve(root, &pw.dir, &it.file));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Changed files since the view was last looked at
    pub(crate) fn unseen(&self, pane: PaneId) -> usize {
        let Some(v) = self.views.get(&pane) else { return 0 };
        let Some(pw) = self.store.project(&v.root) else { return 0 };
        let mut files: Vec<PathBuf> = pw.items.iter().flat_map(|it| json_watch::resolve(&v.root, &pw.dir, &it.file)).collect();
        files.sort();
        files.dedup();
        files.iter().filter(|f| self.poller.get(f).and_then(FileState::last_change_ms).is_some_and(|ms| ms > v.last_seen_ms)).count()
    }

    fn save(&self) {
        if let Err(e) = self.store.save() {
            log::warn!("json watch: save failed: {e}");
        }
    }
}

fn right_side(settings: &vg_core::Settings) -> bool {
    settings.json_watch_side != "left"
}

impl CompassOneApp {
    pub(crate) fn watch_pane(&self) -> Option<PaneId> {
        self.side_pane(Side::Watch)
    }

    fn pane_cwd(&self, pane: PaneId) -> Option<PathBuf> {
        self.ws.panes.get(&pane).and_then(|p| p.session.shared.cwd())
    }

    fn ensure_watch_view(&mut self, pane: PaneId) {
        let cwd = self.pane_cwd(pane);
        let v = self.jwatch.views.entry(pane).or_default();
        if v.cwd != cwd || v.root.as_os_str().is_empty() {
            v.root = cwd.as_deref().map(json_watch::project_root).unwrap_or_else(vg_core::paths::home_dir);
            v.cwd = cwd;
        }
    }

    pub(crate) fn toggle_watch(&mut self) {
        if let Some(id) = self.watch_pane() {
            self.files.shown.remove(&id);
            return;
        }
        if !self.files_allowed() {
            self.set_status(t("当前标签页有多个分屏,只有一个窗格时才能打开 JSON 监视", "This tab has several splits. JSON watch needs a tab with a single pane"), true);
            return;
        }
        let Some(id) = self.ws.active_pane_id() else { return };
        self.files.shown.insert(id, Side::Watch);
        self.ensure_watch_view(id);
    }

    /// File preview's "Add to JSON watch": watch the whole file in this pane's project
    pub(crate) fn watch_file(&mut self, pane: PaneId, path: &Path) {
        self.ensure_watch_view(pane);
        let root = self.jwatch.views[&pane].root.clone();
        let file = json_watch::rel_display(&root, path);
        let added = self.jwatch.store.project_mut(&root).add(WatchItem { file: file.clone(), path: String::new(), group: String::new() });
        self.jwatch.save();
        let key = crate::shortcuts::Action::ToggleWatch.label();
        if added {
            self.set_status(tr!("已加入 JSON 监视:{file}(按 {key} 查看)", "Added to JSON watch: {file} (press {key} to view)"), false);
        } else {
            self.set_status(tr!("已经在监视 {file}", "Already watching {file}"), false);
        }
    }

    /// Every frame: poll watched files (every 500 ms, even while the panel is tucked away, so history has no gaps)
    pub(crate) fn watch_tick(&mut self, ctx: &egui::Context) {
        if self.jwatch.views.is_empty() {
            return;
        }
        let panes: Vec<PaneId> = self.jwatch.views.keys().copied().collect();
        for pane in panes {
            self.ensure_watch_view(pane);
        }
        if self.jwatch.poller.due() {
            let files = self.jwatch.watched_files();
            self.jwatch.poller.poll(files.iter().map(PathBuf::as_path));
        }
        self.refresh_watch_events();
        ctx.request_repaint_after(vg_core::json_watch::poll::INTERVAL);
    }

    /// For screenshots: open the detail view as a double-click would
    #[cfg(test)]
    pub(crate) fn watch_open_detail(&mut self, pane: PaneId, file: PathBuf, jpath: &str) {
        if let Some(v) = self.jwatch.views.get_mut(&pane) {
            v.detail = Some(Detail { file, jpath: jpath.into(), label: jpath.into(), sel: None, base: None, tree: false });
        }
    }

    /// Re-read each watching pane's Claude transcript when it (or one of its subagents) changed; at most every 2 s
    fn refresh_watch_events(&mut self) {
        let panes: Vec<PaneId> = self.jwatch.views.keys().copied().collect();
        for pane in panes {
            let due = self.jwatch.views[&pane].events_checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
            if !due {
                continue;
            }
            let transcript = self.ws.panes.get(&pane).and_then(|p| p.session.shared.usage()).map(|u| u.transcript);
            let v = self.jwatch.views.get_mut(&pane).unwrap();
            v.events_checked = Some(std::time::Instant::now());
            // Claude has exited: keep what was read last
            let Some(tr) = transcript else { continue };
            let stamp = (tr.clone(), transcript_stamp(&tr));
            if v.events_stamp.as_ref() != Some(&stamp) {
                v.events = transcript::events(&tr);
                v.events_stamp = Some(stamp);
            }
        }
    }

    /// Draws the panel beside the terminal and returns the area left for the terminal
    pub(crate) fn watch_layout(&mut self, ui: &mut Ui, area: Rect, pane: PaneId) -> Rect {
        let p = palette(ui.ctx());
        let right = right_side(&self.settings);
        let wi = right as usize;
        let w = self.jwatch.width[wi].clamp(WIDTH_MIN, (area.width() - TERM_MIN - 1.0).max(WIDTH_MIN)).min(area.width());
        let (panel, div, term) = if right {
            let panel = Rect::from_min_max(pos2(area.max.x - w, area.min.y), area.max);
            let div = Rect::from_min_max(pos2(panel.min.x - 1.0, area.min.y), pos2(panel.min.x, area.max.y));
            (panel, div, Rect::from_min_max(area.min, pos2(div.min.x, area.max.y)))
        } else {
            let panel = Rect::from_min_size(area.min, vec2(w, area.height()));
            let div = Rect::from_min_max(pos2(panel.max.x, area.min.y), pos2(panel.max.x + 1.0, area.max.y));
            (panel, div, Rect::from_min_max(pos2(div.max.x, area.min.y), area.max))
        };

        let mut out = PanelOut::default();
        self.watch_panel(ui, panel, pane, &p, &mut out);

        if let Some(x) = super::files::divider(ui, div, ("watch-div", pane), &p) {
            let nw = if right { area.max.x - x } else { x - area.min.x };
            self.jwatch.width[wi] = nw.clamp(WIDTH_MIN, (area.width() - TERM_MIN).max(WIDTH_MIN));
        }

        if out.close {
            self.files.shown.remove(&pane);
            return area;
        }
        if let Some(side) = out.move_to {
            self.settings.json_watch_side = side.into();
            let _ = self.settings.save();
        }
        if let Some(path) = out.open {
            super::files::open_path(&path, false);
        }
        if out.add {
            self.open_watch_add(pane);
        }
        term
    }

    fn watch_panel(&mut self, ui: &mut Ui, rect: Rect, pane: PaneId, p: &Palette, out: &mut PanelOut) {
        ui.painter().rect_filled(rect, 0.0, p.chrome);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("watch", pane)));
        child.set_clip_rect(rect);
        let ui = &mut child;
        let Some(view) = self.jwatch.views.get_mut(&pane) else { return };
        view.last_seen_ms = now_ms();
        let root = view.root.clone();
        let jw = &mut self.jwatch;
        let pw_snapshot = jw.store.project(&root).cloned().unwrap_or_default();

        // Header: title, {dir} picker, add, more, close
        let header = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER_H));
        ui.painter().hline(header.x_range(), header.max.y - 0.5, egui::Stroke::new(1.0, p.border));
        let cy = header.center().y;
        let btn = |x: f32| Rect::from_center_size(pos2(x, cy), vec2(24.0, 24.0));
        let close_rect = btn(header.max.x - 16.0);
        if ui.put(close_rect, |ui: &mut Ui| kit::icon_button_sized(ui, Icon::Close, false, 24.0, 11.0)).on_hover_text(t("关闭 JSON 监视", "Close JSON watch")).clicked() {
            out.close = true;
        }
        let more_rect = btn(close_rect.min.x - 14.0);
        let more = ui.put(more_rect, |ui: &mut Ui| kit::icon_button_sized(ui, Icon::More, false, 24.0, 13.0)).on_hover_text(t("更多", "More"));
        let right = right_side(&self.settings);
        egui::Popup::menu(&more).align(egui::RectAlign::BOTTOM).width(170.0).gap(4.0).show(|ui| {
            let label = if right { t("移到左侧", "Move to the left") } else { t("移到右侧", "Move to the right") };
            if ui.button(label).clicked() {
                out.move_to = Some(if right { "left" } else { "right" });
                ui.close();
            }
            if ui.button(t("全部折叠", "Collapse all")).clicked() {
                if let Some(v) = jw.views.get_mut(&pane) {
                    v.expanded.retain(|_, open| !*open);
                    for (k, open) in v.expanded.iter_mut() {
                        *open = k.is_empty();
                    }
                }
                let pw = jw.store.project_mut(&root);
                pw.collapsed_groups = pw.groups().into_iter().collect();
                jw.save();
                ui.close();
            }
            if ui.button(t("全部展开分组", "Expand all groups")).clicked() {
                jw.store.project_mut(&root).collapsed_groups.clear();
                jw.save();
                ui.close();
            }
        });
        let add_rect = btn(more_rect.min.x - 14.0);
        if ui.put(add_rect, |ui: &mut Ui| kit::icon_button_sized(ui, Icon::Plus, false, 24.0, 13.0)).on_hover_text(t("添加监视项", "Add a watch")).clicked() {
            out.add = true;
        }
        let title_w = ui.painter().text(pos2(header.min.x + 12.0, cy), Align2::LEFT_CENTER, t("JSON 监视", "JSON watch"), crate::fonts::semibold(13.0), p.text).width();
        // {dir} picker: only when some item uses it
        let uses_dir = pw_snapshot.items.iter().any(|it| it.file.contains(json_watch::DIR_VAR));
        let combo_left = header.min.x + 12.0 + title_w + 10.0;
        let combo_w = add_rect.min.x - 6.0 - combo_left;
        if uses_dir && combo_w > 60.0 {
            let combo_rect = Rect::from_min_max(pos2(combo_left, cy - 11.0), pos2(add_rect.min.x - 6.0, cy + 11.0));
            let mut picked = None;
            ui.scope_builder(egui::UiBuilder::new().max_rect(combo_rect), |ui| {
                let shown = if pw_snapshot.dir.is_empty() { t("(项目根)", "(project root)").to_string() } else { pw_snapshot.dir.clone() };
                egui::ComboBox::from_id_salt(("watch-dir", pane))
                    .selected_text(crate::widgets::truncate(&shown, 24))
                    .width(combo_rect.width().min(180.0))
                    .height(360.0)
                    .show_ui(ui, |ui| {
                        for d in json_watch::dir_candidates(&root) {
                            let label = if d.is_empty() { t("(项目根)", "(project root)").to_string() } else { d.clone() };
                            if ui.selectable_label(d == pw_snapshot.dir, label).clicked() {
                                picked = Some(d);
                            }
                        }
                    })
                    .response
                    .on_hover_text(t("{dir} 代表的文件夹\n例如 Penn 的拍摄目录;切换后所有用 {dir} 的监视项一起换", "The folder {dir} stands for\ne.g. a Penn shoot folder; switching it re-points every item that uses {dir}"));
            });
            if let Some(d) = picked {
                jw.store.project_mut(&root).dir = d;
                jw.save();
            }
        }

        // Filter box
        let filter_rect = Rect::from_min_size(pos2(rect.min.x + 8.0, header.max.y + 6.0), vec2(rect.width() - 16.0, 24.0));
        let view = jw.views.get_mut(&pane).unwrap();
        let edit = ui.put(filter_rect, egui::TextEdit::singleline(&mut view.filter).hint_text(t("过滤…", "Filter…")).margin(vec2(6.0, 3.0)));
        jw.wants_keyboard = edit.has_focus();

        let body = Rect::from_min_max(pos2(rect.min.x, filter_rect.max.y + 6.0), rect.max);
        if pw_snapshot.items.is_empty() {
            let c = body.center();
            ui.painter().text(c - vec2(0.0, 40.0), Align2::CENTER_CENTER, "{ }", crate::fonts::semibold(22.0), p.text3);
            ui.painter().text(c - vec2(0.0, 12.0), Align2::CENTER_CENTER, t("还没有监视项", "Nothing watched yet"), style::body(), p.text2);
            let b = Rect::from_center_size(c + vec2(0.0, 20.0), vec2(150.0, 28.0));
            if ui.put(b, |ui: &mut Ui| kit::button(ui, t("添加监视项", "Add a watch"), kit::Kind::Primary, true)).clicked() {
                out.add = true;
            }
            ui.painter().text(
                c + vec2(0.0, 52.0),
                Align2::CENTER_CENTER,
                t("或在文件预览里右键 .json →「加入 JSON 监视」", "or right-click a .json in file preview → Add to JSON watch"),
                style::small(),
                p.text3,
            );
            return;
        }

        if let Some(detail) = view.detail.as_mut() {
            let close = detail_view(ui, body, pane, detail, &jw.poller, &view.events, p);
            if close {
                jw.views.get_mut(&pane).unwrap().detail = None;
            }
            return;
        }
        let rows = build_rows(&pw_snapshot, &root, &jw.poller, view);
        let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt(("watch-body", pane)));
        body_ui.set_clip_rect(body);
        let mut acts = Vec::new();
        let mut animating = false;
        egui::ScrollArea::vertical().id_salt(("watch-scroll", pane)).auto_shrink([false, false]).show_rows(&mut body_ui, ROW_H, rows.len(), |ui, range| {
            for row in &rows[range] {
                animating |= draw_row(ui, row, p, &mut acts);
            }
        });
        if animating {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        for a in acts {
            match a {
                RowAction::Toggle(key, default) => {
                    let v = jw.views.get_mut(&pane).unwrap();
                    let now = !v.expanded.get(&key).copied().unwrap_or(default);
                    v.expanded.insert(key, now);
                }
                RowAction::ToggleGroup(g) => {
                    let pw = jw.store.project_mut(&root);
                    if !pw.collapsed_groups.remove(&g) {
                        pw.collapsed_groups.insert(g);
                    }
                    jw.save();
                }
                RowAction::Remove(i) => {
                    let pw = jw.store.project_mut(&root);
                    if i < pw.items.len() {
                        pw.items.remove(i);
                    }
                    jw.save();
                }
                RowAction::Watch(item) => {
                    jw.store.project_mut(&root).add(item);
                    jw.save();
                }
                RowAction::Open(path) => out.open = Some(path),
                RowAction::Copy(text) => ui.ctx().copy_text(text),
                RowAction::Detail(file, jpath, label) => {
                    jw.views.get_mut(&pane).unwrap().detail = Some(Detail { file, jpath, label, sel: None, base: None, tree: false });
                }
            }
        }
    }

}

pub(super) enum Tone {
    Ok,
    Warn,
    Err,
}

#[derive(Default)]
struct PanelOut {
    close: bool,
    add: bool,
    move_to: Option<&'static str>,
    open: Option<PathBuf>,
}

enum RowAction {
    Toggle(String, bool),
    /// Open the detail view: file, concrete JSON path, label
    Detail(PathBuf, String, String),
    ToggleGroup(String),
    Remove(usize),
    Watch(WatchItem),
    Open(PathBuf),
    Copy(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Group,
    /// A watch item's own row (or a file under a wildcard item)
    Head,
    Node,
    Note,
}

struct Row {
    kind: Kind,
    depth: usize,
    label: String,
    value: Option<(String, ValueTone)>,
    /// Badge on the right: time of the last change, or a status
    right: Option<(String, Tone)>,
    /// Expand key and its default; None = not expandable
    expand: Option<(String, bool, bool)>,
    change: Option<(Change, Duration)>,
    old: Option<String>,
    // Context menu data
    item: Option<usize>,
    file: Option<PathBuf>,
    jpath: Option<String>,
    copy: Option<String>,
    watch_as: Option<WatchItem>,
    group: Option<String>,
}

impl Row {
    fn new(kind: Kind, depth: usize, label: impl Into<String>) -> Row {
        Row { kind, depth, label: label.into(), value: None, right: None, expand: None, change: None, old: None, item: None, file: None, jpath: None, copy: None, watch_as: None, group: None }
    }
}

#[derive(Clone, Copy)]
enum ValueTone {
    Str,
    Num,
    Bool,
    Null,
    Container,
}

fn tone_of(v: &Value) -> ValueTone {
    match v {
        Value::String(_) => ValueTone::Str,
        Value::Number(_) => ValueTone::Num,
        Value::Bool(_) => ValueTone::Bool,
        Value::Null => ValueTone::Null,
        _ => ValueTone::Container,
    }
}

/// Sum of modification times (ms) of a transcript and its subagent files: changes whenever any of them is appended to
fn transcript_stamp(tr: &Path) -> i64 {
    let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
    let mut sum = mtime(tr);
    if let Ok(rd) = std::fs::read_dir(tr.with_extension("").join("subagents")) {
        for e in rd.flatten() {
            sum = sum.wrapping_add(mtime(&e.path()));
        }
    }
    sum
}

/// "21:03:12 · shoot-design-grade" when the change can be traced to the session
fn change_badge(events: &[Event], file: &Path, ms: i64) -> String {
    match transcript::attribute(events, file, ms) {
        Some(e) if !e.who.is_empty() => format!("{} · {}", fmt_clock(ms), transcript::short_who(&e.who)),
        Some(e) => format!("{} · {}", fmt_clock(ms), e.op.label()),
        None => fmt_clock(ms),
    }
}

pub(super) fn fmt_clock(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(ms).single().map(|d| d.format("%H:%M:%S").to_string()).unwrap_or_default()
}

fn group_label(g: &str) -> String {
    if g.is_empty() { t("手动", "Manual").to_string() } else { g.to_string() }
}

fn build_rows(pw: &ProjectWatch, root: &Path, poller: &Poller, view: &WatchView) -> Vec<Row> {
    let filter = view.filter.trim().to_lowercase();
    let is_open = |key: &str, default: bool| view.expanded.get(key).copied().unwrap_or(default);
    let mut rows = Vec::new();
    for g in pw.groups() {
        let items: Vec<(usize, &WatchItem)> = pw
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.group == g)
            .filter(|(_, it)| filter.is_empty() || it.file.to_lowercase().contains(&filter) || it.path.to_lowercase().contains(&filter) || g.to_lowercase().contains(&filter))
            .collect();
        if items.is_empty() {
            continue;
        }
        let collapsed = pw.collapsed_groups.contains(&g);
        let mut head = Row::new(Kind::Group, 0, group_label(&g));
        head.right = Some((items.len().to_string(), Tone::Ok));
        head.expand = Some((String::new(), !collapsed, false));
        head.group = Some(g.clone());
        rows.push(head);
        if collapsed {
            continue;
        }
        for (idx, it) in items {
            let segs = match jpath::parse(&it.path) {
                Ok(s) => s,
                Err(e) => {
                    let mut r = Row::new(Kind::Head, 1, it.label());
                    r.right = Some((tr!("路径有误:{e}", "Bad path: {e}"), Tone::Err));
                    r.item = Some(idx);
                    rows.push(r);
                    continue;
                }
            };
            let files = json_watch::resolve(root, &pw.dir, &it.file);
            if !it.file.contains(['*', '?']) && files.len() == 1 {
                file_rows(&mut rows, &is_open, poller, &view.events, it, idx, &files[0], &segs, it.label(), 1);
            } else {
                let key = format!("item#{idx}#{}", it.file);
                let open = is_open(&key, true);
                let mut r = Row::new(Kind::Head, 1, it.label());
                r.value = Some((tr!("{} 个文件", "{} files", files.len()), ValueTone::Container));
                r.expand = Some((key, open, true));
                r.item = Some(idx);
                let latest = files.iter().filter_map(|f| poller.get(f).and_then(FileState::last_change_ms).map(|ms| (ms, f))).max_by_key(|(ms, _)| *ms);
                r.right = latest.map(|(ms, f)| (change_badge(&view.events, f, ms), Tone::Ok));
                rows.push(r);
                if open {
                    let base = root.join(json_watch::substitute_dir("{dir}", &pw.dir));
                    for f in &files {
                        let label = json_watch::rel_display(&base, f);
                        file_rows(&mut rows, &is_open, poller, &view.events, it, idx, f, &segs, label, 2);
                    }
                }
            }
        }
    }

    rows
}

/// Rows for one watched file: its status, then the value(s) the item's path picks out
#[allow(clippy::too_many_arguments)]
fn file_rows(rows: &mut Vec<Row>, is_open: &dyn Fn(&str, bool) -> bool, poller: &Poller, events: &[Event], it: &WatchItem, idx: usize, file: &Path, segs: &[Seg], label: String, depth: usize) {
    let st = poller.get(file);
    let snap = st.and_then(FileState::latest);
    let status_badge = match st.map(|s| &s.status) {
        None => Some((t("读取中…", "Reading…").to_string(), Tone::Ok)),
        Some(Status::Missing) => Some((t("不存在", "Missing").to_string(), Tone::Err)),
        Some(Status::TooBig(n)) => Some((tr!("太大({} MB)", "Too big ({} MB)", n / 1_000_000), Tone::Warn)),
        Some(Status::Partial(_)) if snap.is_some() => Some((t("写入中 · 保留上次值", "Mid-write · last value kept").to_string(), Tone::Warn)),
        Some(Status::Partial(e)) => Some((tr!("不是有效 JSON:{}", "Not valid JSON: {}", crate::widgets::truncate(e, 40)), Tone::Err)),
        Some(Status::Ok) => None,
    };
    let last_change = st.and_then(FileState::last_change_ms).map(|ms| (change_badge(events, file, ms), Tone::Ok));
    let Some(snap) = snap else {
        let mut r = Row::new(Kind::Head, depth, label);
        r.right = status_badge;
        r.item = (depth == 1).then_some(idx);
        r.file = Some(file.to_path_buf());
        rows.push(r);
        return;
    };
    let prev = st.and_then(|s| s.history.len().checked_sub(2).and_then(|i| s.history.get(i)));
    let ctx = NodeCtx { snap, prev, file, it, is_open };
    let hits = jpath::eval(&snap.value, segs);
    let wildcard = segs.contains(&Seg::Any);
    let right = status_badge.or(last_change);
    if hits.is_empty() {
        let mut r = Row::new(Kind::Head, depth, label);
        r.value = Some(("∅ ".to_string() + t("未写", "not set"), ValueTone::Null));
        r.right = right;
        r.item = (depth == 1).then_some(idx);
        r.file = Some(file.to_path_buf());
        rows.push(r);
    } else if !wildcard {
        let (jp, v) = &hits[0];
        node_rows(rows, &ctx, label, jp, v, depth, right, (depth == 1).then_some(idx), true);
    } else {
        let key = format!("{}#{}*", file.display(), it.path);
        let open = is_open(&key, true);
        let mut r = Row::new(Kind::Head, depth, label);
        r.value = Some((tr!("{} 处", "{} matches", hits.len()), ValueTone::Container));
        r.expand = Some((key, open, true));
        r.right = right;
        r.item = (depth == 1).then_some(idx);
        r.file = Some(file.to_path_buf());
        r.change = fresh_change(snap, "");
        rows.push(r);
        if open {
            for (jp, v) in &hits {
                node_rows(rows, &ctx, jp.clone(), jp, v, depth + 1, None, None, false);
            }
        }
    }
}

struct NodeCtx<'a> {
    snap: &'a Snapshot,
    prev: Option<&'a Snapshot>,
    file: &'a Path,
    it: &'a WatchItem,
    is_open: &'a dyn Fn(&str, bool) -> bool,
}

/// The change at this node from the latest snapshot, while it's still recent
fn fresh_change(snap: &Snapshot, jp: &str) -> Option<(Change, Duration)> {
    let age = snap.seen.elapsed();
    if age > MARK {
        return None;
    }
    change_at(&snap.changes, jp).map(|c| (c, age))
}

#[allow(clippy::too_many_arguments)]
fn node_rows(rows: &mut Vec<Row>, c: &NodeCtx, label: String, jp: &str, v: &Value, depth: usize, right: Option<(String, Tone)>, item: Option<usize>, top: bool) {
    let mut r = Row::new(if top { Kind::Head } else { Kind::Node }, depth, label);
    r.value = Some((jpath::preview(v, 120), tone_of(v)));
    r.right = right;
    r.item = item;
    r.file = Some(c.file.to_path_buf());
    r.jpath = Some(jp.to_string());
    r.copy = Some(match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    });
    if !top {
        r.watch_as = Some(WatchItem { file: c.it.file.clone(), path: jp.to_string(), group: c.it.group.clone() });
    }
    r.change = fresh_change(c.snap, jp);
    if matches!(r.change, Some((Change::Modified, _))) && !matches!(v, Value::Object(_) | Value::Array(_)) {
        r.old = c.prev.and_then(|p| jpath::eval(&p.value, &jpath::parse(jp).unwrap_or_default()).first().map(|(_, o)| jpath::preview(o, 40)));
    }
    let n = match v {
        Value::Object(m) => m.len(),
        Value::Array(a) => a.len(),
        _ => 0,
    };
    let key = format!("{}#{}", c.file.display(), jp);
    // Expanded by default: the item's own value if it's small; deeper nodes start closed
    let default = top && n <= 40;
    let open = n > 0 && (c.is_open)(&key, default);
    if n > 0 {
        r.expand = Some((key, open, default));
    }
    rows.push(r);
    if !open {
        return;
    }
    match v {
        Value::Object(m) => {
            for (k, cv) in m.iter().take(MAX_CHILDREN) {
                node_rows(rows, c, k.clone(), &jpath::join_key(jp, k), cv, depth + 1, None, None, false);
            }
        }
        Value::Array(a) => {
            for (i, cv) in a.iter().enumerate().take(MAX_CHILDREN) {
                node_rows(rows, c, format!("[{i}]"), &jpath::join_index(jp, i), cv, depth + 1, None, None, false);
            }
        }
        _ => {}
    }
    if n > MAX_CHILDREN {
        rows.push(Row::new(Kind::Note, depth + 1, tr!("… 还有 {} 项", "… {} more", n - MAX_CHILDREN)));
    }
}

/// The value at a concrete path in a snapshot
fn value_at<'a>(snap: &'a Snapshot, jp: &str) -> Option<&'a Value> {
    jpath::parse(jp).ok().and_then(|segs| jpath::eval(&snap.value, &segs).into_iter().next().map(|(_, v)| v))
}

/// Version history of one watched value. Returns true when "back" is pressed
fn detail_view(ui: &mut Ui, rect: Rect, pane: PaneId, d: &mut Detail, poller: &Poller, events: &[Event], p: &Palette) -> bool {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 4.0))).id_salt(("watch-detail", pane)).layout(egui::Layout::top_down(egui::Align::Min)));
    child.set_clip_rect(rect);
    let ui = &mut child;
    let mut back = false;
    ui.horizontal(|ui| {
        if ui.add(egui::Button::new(egui::RichText::new(t("‹ 返回", "‹ Back")).font(style::small())).small()).clicked() {
            back = true;
        }
        ui.label(egui::RichText::new(&d.label).font(crate::fonts::semibold(13.0)).color(p.text));
    });
    ui.label(egui::RichText::new(vg_core::loader::tilde(&d.file)).font(style::small()).color(p.text3));
    ui.add_space(6.0);
    let Some(st) = poller.get(&d.file).filter(|s| !s.history.is_empty()) else {
        ui.label(egui::RichText::new(t("还没有读到这个文件", "Haven't read this file yet")).color(p.text3));
        return back;
    };
    let hist = &st.history;
    let n = hist.len();
    let sel = d.sel.filter(|&i| i < n).unwrap_or(n - 1);
    let base = d.base.filter(|&i| i < n && i != sel).or(sel.checked_sub(1));

    // Timeline: one dot per version, oldest on the left
    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    let x0 = line.min.x + 8.0;
    let step = if n > 1 { ((line.width() - 16.0) / (n - 1) as f32).min(36.0) } else { 0.0 };
    let cy = line.min.y + 11.0;
    if n > 1 {
        ui.painter().line_segment([pos2(x0, cy), pos2(x0 + step * (n - 1) as f32, cy)], egui::Stroke::new(1.0, p.border));
    }
    for (i, snap) in hist.iter().enumerate() {
        let c = pos2(x0 + step * i as f32, cy);
        let hit = Rect::from_center_size(c, vec2(step.max(14.0), 20.0));
        let resp = ui.interact(hit, ui.id().with(("ver", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let resp = resp.on_hover_text(format!("{} {}\n{}", t("版本", "Version"), i + 1, change_badge(events, &d.file, snap.at_ms)));
        if resp.clicked() {
            if ui.input(|inp| inp.modifiers.shift) {
                d.base = Some(i);
            } else {
                d.sel = Some(i);
                d.base = None;
            }
        }
        let color = if i == sel { p.accent } else if Some(i) == base { p.waiting } else { p.text3 };
        ui.painter().circle_filled(c, if i == sel { 5.0 } else { 3.5 }, color);
        if Some(i) == base {
            ui.painter().circle_stroke(c, 6.5, egui::Stroke::new(1.2, p.waiting));
        }
    }
    let first = fmt_clock(hist[0].at_ms);
    let last = fmt_clock(hist[n - 1].at_ms);
    // Times under the ends only when they don't run into each other (the line below names the selected one anyway)
    let span = step * n.saturating_sub(1) as f32;
    if span > 130.0 {
        ui.painter().text(pos2(x0, line.max.y - 4.0), Align2::LEFT_BOTTOM, first, style::small(), p.text3);
    }
    if span > 130.0 {
        ui.painter().text(pos2(x0 + step * (n - 1) as f32, line.max.y - 4.0), Align2::RIGHT_BOTTOM, last, style::small(), p.text3);
    }
    // ← / → step through versions while the pointer is over the panel
    if ui.rect_contains_pointer(rect) {
        let (l, r) = ui.input(|i| (i.key_pressed(egui::Key::ArrowLeft), i.key_pressed(egui::Key::ArrowRight)));
        if l && sel > 0 {
            d.sel = Some(sel - 1);
            d.base = None;
        }
        if r && sel + 1 < n {
            d.sel = Some(sel + 1);
            d.base = None;
        }
    }

    let snap = &hist[sel];
    ui.label(egui::RichText::new(tr!("版本 {}/{n} · {}", "Version {}/{n} · {}", sel + 1, change_badge(events, &d.file, snap.at_ms))).font(style::small()).color(p.text));
    if let Some(b) = base {
        ui.label(egui::RichText::new(tr!("对比版本 {} · {}(按住 Shift 点圆点换一个)", "Compared with version {} · {} (Shift-click a dot to pick another)", b + 1, fmt_clock(hist[b].at_ms))).font(style::small()).color(p.text3));
    }
    ui.add_space(4.0);
    if let Some(i) = kit::segmented(ui, &[t("差异", "Diff"), t("当前值", "Value")], d.tree as usize) {
        d.tree = i == 1;
    }
    ui.add_space(6.0);

    egui::ScrollArea::vertical().id_salt(("watch-detail-scroll", pane)).auto_shrink([false, false]).show(ui, |ui| {
        if d.tree {
            let text = value_at(snap, &d.jpath).map(|v| serde_json::to_string_pretty(v).unwrap_or_default()).unwrap_or_else(|| "∅".into());
            ui.add(egui::Label::new(egui::RichText::new(text).font(egui::FontId::monospace(12.0)).color(p.text)).wrap());
            return;
        }
        let Some(b) = base else {
            ui.label(egui::RichText::new(t("这是第一次读到的值,没有可对比的版本", "This is the first version read; nothing to compare with")).color(p.text3));
            return;
        };
        let old = value_at(&hist[b], &d.jpath).cloned().unwrap_or(Value::Null);
        let new = value_at(snap, &d.jpath).cloned().unwrap_or(Value::Null);
        let changes = vg_core::json_watch::diff::diff(&old, &new);
        if changes.is_empty() {
            ui.label(egui::RichText::new(t("这两个版本里它没变", "It's the same in these two versions")).color(p.text3));
            return;
        }
        for (path, change) in &changes {
            let segs = jpath::parse(path).unwrap_or_default();
            let get = |v: &Value| jpath::eval(v, &segs).first().map(|(_, x)| jpath::preview(x, 80)).unwrap_or_default();
            let (sign, color, text) = match change {
                Change::Added => ("+", p.done, get(&new)),
                Change::Removed => ("−", p.error, get(&old)),
                Change::Modified => ("~", p.accent, format!("{}  →  {}", get(&old), get(&new))),
            };
            let shown = if path.is_empty() { t("(整个值)", "(whole value)").to_string() } else { path.clone() };
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(sign).font(egui::FontId::monospace(12.0)).color(color));
                ui.label(egui::RichText::new(shown).font(egui::FontId::monospace(12.0)).color(p.text2));
                ui.label(egui::RichText::new(text).font(egui::FontId::monospace(12.0)).color(color));
            });
        }
    });
    back || ui.input(|i| i.key_pressed(egui::Key::Escape)) && ui.rect_contains_pointer(rect)
}

/// Draws one row; returns whether it's still animating (a highlight fading)
fn draw_row(ui: &mut Ui, row: &Row, p: &Palette, acts: &mut Vec<RowAction>) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
    let painter = ui.painter_at(rect);
    let cy = rect.center().y;
    let mut animating = false;

    if let Some((change, age)) = row.change {
        let color = match change {
            Change::Added => p.done,
            Change::Removed => p.error,
            Change::Modified => p.accent,
        };
        if age < FLASH {
            let k = 1.0 - age.as_secs_f32() / FLASH.as_secs_f32();
            painter.rect_filled(rect.shrink2(vec2(2.0, 1.0)), 4.0, alpha(color, 0.28 * k));
            animating = true;
        }
        painter.circle_filled(pos2(rect.min.x + 5.0, cy), 2.6, color);
    }
    if resp.hovered() {
        painter.rect_filled(rect.shrink2(vec2(2.0, 1.0)), 4.0, p.hover);
    }

    let mut x = rect.min.x + 10.0 + row.depth as f32 * INDENT;
    if let Some((_, open, _)) = &row.expand {
        let r = Rect::from_center_size(pos2(x + 5.0, cy), vec2(10.0, 10.0));
        icons::paint(&painter, r, 9.0, if *open { Icon::ChevronDown } else { Icon::ChevronRight }, p.text3);
    }
    x += 14.0;

    // Right badge first, so the label and value can be clipped before it
    let mut right_edge = rect.max.x - 8.0;
    if let Some((text, tone)) = &row.right {
        let color = match tone {
            Tone::Ok => p.text3,
            Tone::Warn => p.warn,
            Tone::Err => p.error,
        };
        let r = painter.text(pos2(right_edge, cy), Align2::RIGHT_CENTER, text, style::small(), color);
        right_edge = r.min.x - 8.0;
    }
    let clip = Rect::from_min_max(pos2(x, rect.min.y), pos2(right_edge.max(x), rect.max.y));
    let painter = painter.with_clip_rect(clip);
    let (font, color) = match row.kind {
        Kind::Group => (crate::fonts::semibold(12.0), p.text2),
        Kind::Head => (crate::fonts::medium(12.5), p.text),
        Kind::Node => (style::small(), p.text2),
        Kind::Note => (style::small(), p.text3),
    };
    let lr = painter.text(pos2(x, cy), Align2::LEFT_CENTER, &row.label, font, color);
    x = lr.max.x + 10.0;
    if let Some((text, tone)) = &row.value {
        let vc = match tone {
            ValueTone::Str => p.done,
            ValueTone::Num => p.accent,
            ValueTone::Bool => p.waiting,
            ValueTone::Null | ValueTone::Container => p.text3,
        };
        let vr = painter.text(pos2(x, cy), Align2::LEFT_CENTER, text, egui::FontId::monospace(12.0), vc);
        x = vr.max.x + 8.0;
    }
    if let Some(old) = &row.old {
        painter.text(pos2(x, cy), Align2::LEFT_CENTER, format!("← {old}"), egui::FontId::monospace(11.5), alpha(p.text3, 0.8));
    }

    let resp = if row.kind == Kind::Node || row.kind == Kind::Head {
        let mut tip = String::new();
        if let Some(jp) = &row.jpath {
            tip = if jp.is_empty() { t("整个文件", "Whole file").to_string() } else { jp.clone() };
        }
        if let Some(f) = &row.file {
            tip = format!("{tip}\n{}\n{}", vg_core::loader::tilde(f), t("双击查看历史版本", "Double-click for version history"));
        }
        if tip.is_empty() { resp } else { resp.on_hover_text(tip.trim().to_string()) }
    } else {
        resp
    };
    if resp.double_clicked() {
        if let (Some(f), true) = (&row.file, matches!(row.kind, Kind::Head | Kind::Node)) {
            acts.push(RowAction::Detail(f.clone(), row.jpath.clone().unwrap_or_default(), row.label.clone()));
        }
    } else if resp.clicked() {
        match (&row.kind, &row.expand) {
            (Kind::Group, _) => acts.push(RowAction::ToggleGroup(row.group.clone().unwrap_or_default())),
            (_, Some((key, _, default))) => acts.push(RowAction::Toggle(key.clone(), *default)),
            _ => {}
        }
    }
    if matches!(row.kind, Kind::Head | Kind::Node) {
        resp.context_menu(|ui| {
            if let Some(v) = &row.copy {
                if ui.button(t("复制值", "Copy value")).clicked() {
                    acts.push(RowAction::Copy(v.clone()));
                    ui.close();
                }
            }
            if let Some(jp) = row.jpath.as_ref().filter(|j| !j.is_empty()) {
                if ui.button(t("复制 JSON 路径", "Copy JSON path")).clicked() {
                    acts.push(RowAction::Copy(jp.clone()));
                    ui.close();
                }
            }
            if let Some(w) = &row.watch_as {
                if ui.button(t("单独监视这一项", "Watch this on its own")).clicked() {
                    acts.push(RowAction::Watch(w.clone()));
                    ui.close();
                }
            }
            if let Some(f) = &row.file {
                if ui.button(t("用默认程序打开文件", "Open file with default app")).clicked() {
                    acts.push(RowAction::Open(f.clone()));
                    ui.close();
                }
                if ui.button(t("复制文件路径", "Copy file path")).clicked() {
                    acts.push(RowAction::Copy(f.display().to_string()));
                    ui.close();
                }
            }
            if let Some(i) = row.item {
                kit::hairline(ui);
                if ui.button(t("移除监视项", "Remove watch")).clicked() {
                    acts.push(RowAction::Remove(i));
                    ui.close();
                }
            }
        });
    }
    animating
}
