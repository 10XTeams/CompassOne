//! 文件预览的「预览」视图:上面大图看选中的那一项,下面一排缩略图(像访达的画廊视图)。
//!
//! 能看内容的:图片 jpg / jpeg / png / gif(gif 取第一帧),文本 txt / md;其余文件和文件夹显示系统图标。
//! 解码图片、读文本都在后台线程做,界面先画占位,好了再重绘;滚出视野还没开始的活直接丢掉。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::SystemTime;

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{pos2, vec2, Align2, Color32, FontId, Rect, Sense, Ui, Vec2};

use vg_core::i18n::t;

use super::{entry_interactions, fmt_size, row_fill, FileAction, FileBrowser, IconCache, IconKey};
use crate::style::{self, alpha, Palette};
use crate::workspace::PaneId;

/// 底下缩略图条的高、每一格的宽,格里缩略图的框
const STRIP_H: f32 = 108.0;
const CELL_W: f32 = 92.0;
const THUMB: Vec2 = vec2(68.0, 80.0);
/// 缩略图解码成多大的位图(够 2 倍屏用)
const THUMB_PX: u32 = 168;
/// 大图最长边解码到多少像素
const FULL_PX: u32 = 2048;
/// 文本:缩略图读多少字节,大图读多少字节
const THUMB_TEXT: u64 = 2 * 1024;
const FULL_TEXT: u64 = 256 * 1024;
/// 缓存上限:缩略图、大图各留多少份(大图一份最多 16MB)
const MAX_THUMBS: usize = 400;
const MAX_FULL: usize = 4;
const WORKERS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Image,
    Text,
}

/// 按扩展名(小写)看能不能预览内容
pub(crate) fn kind_of(ext: &str) -> Option<Kind> {
    match ext {
        "jpg" | "jpeg" | "png" | "gif" => Some(Kind::Image),
        "txt" | "md" | "markdown" => Some(Kind::Text),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Size {
    Thumb,
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    path: PathBuf,
    /// 文件改过就当成另一份
    modified: Option<SystemTime>,
    kind: Kind,
    size: Size,
}

enum Loaded {
    /// 位图,以及图片本来的尺寸(点)
    Image(egui::ColorImage, Vec2),
    Text(String),
    Failed,
}

enum Slot {
    Pending,
    Image(egui::TextureHandle, Vec2),
    Text(String),
    Failed,
}

struct Queue {
    jobs: Mutex<VecDeque<Key>>,
    ready: Condvar,
}

/// 预览内容的缓存与后台加载
pub(crate) struct Previews {
    slots: HashMap<Key, (Slot, u64)>,
    queue: Arc<Queue>,
    tx: Sender<(Key, Loaded)>,
    rx: Receiver<(Key, Loaded)>,
    started: bool,
    /// 帧号:缓存满了先丢最久没用的
    frame: u64,
    /// 这一帧要过的
    wanted: HashSet<Key>,
}

impl Default for Previews {
    fn default() -> Self {
        let (tx, rx) = channel();
        Previews {
            slots: HashMap::new(),
            queue: Arc::new(Queue { jobs: Mutex::new(VecDeque::new()), ready: Condvar::new() }),
            tx,
            rx,
            started: false,
            frame: 0,
            wanted: HashSet::new(),
        }
    }
}

impl Previews {
    fn begin(&mut self, ctx: &egui::Context) {
        self.frame += 1;
        self.wanted.clear();
        if !self.started {
            self.started = true;
            for i in 0..WORKERS {
                let (queue, tx, ctx) = (self.queue.clone(), self.tx.clone(), ctx.clone());
                let _ = std::thread::Builder::new().name(format!("file-preview-{i}")).spawn(move || worker(queue, tx, ctx));
            }
        }
        while let Ok((key, loaded)) = self.rx.try_recv() {
            let Some((slot, _)) = self.slots.get_mut(&key) else { continue };
            *slot = match loaded {
                Loaded::Image(image, native) => {
                    let name = format!("file-preview-{}-{:?}", key.path.display(), key.size);
                    Slot::Image(ctx.load_texture(name, image, egui::TextureOptions::LINEAR), native)
                }
                Loaded::Text(s) => Slot::Text(s),
                Loaded::Failed => Slot::Failed,
            };
        }
    }

    /// 取一份预览;还没有就排进队列(`urgent` 插到最前)
    fn get(&mut self, path: &Path, modified: Option<SystemTime>, kind: Kind, size: Size, urgent: bool) -> &Slot {
        let key = Key { path: path.to_path_buf(), modified, kind, size };
        self.wanted.insert(key.clone());
        let frame = self.frame;
        let queue = &self.queue;
        let entry = self.slots.entry(key.clone()).or_insert_with(|| {
            let mut jobs = queue.jobs.lock().unwrap();
            if urgent { jobs.push_front(key) } else { jobs.push_back(key) }
            queue.ready.notify_one();
            (Slot::Pending, frame)
        });
        entry.1 = frame;
        &entry.0
    }

    /// 帧末:丢掉这一帧没人要、还没开始的活;缓存超了丢最久没用的
    fn end(&mut self) {
        let dropped: Vec<Key> = {
            let mut jobs = self.queue.jobs.lock().unwrap();
            let (keep, drop): (VecDeque<Key>, VecDeque<Key>) = jobs.drain(..).partition(|k| self.wanted.contains(k));
            *jobs = keep;
            drop.into_iter().collect()
        };
        for k in dropped {
            self.slots.remove(&k);
        }
        for (size, max) in [(Size::Thumb, MAX_THUMBS), (Size::Full, MAX_FULL)] {
            let mut done: Vec<(u64, Key)> = self
                .slots
                .iter()
                .filter(|(k, (s, _))| k.size == size && !matches!(s, Slot::Pending))
                .map(|(k, (_, used))| (*used, k.clone()))
                .collect();
            if done.len() > max {
                done.sort_by_key(|(used, _)| *used);
                let extra = done.len() - max;
                for (_, k) in done.into_iter().take(extra) {
                    self.slots.remove(&k);
                }
            }
        }
    }
}

fn worker(queue: Arc<Queue>, tx: Sender<(Key, Loaded)>, ctx: egui::Context) {
    loop {
        let key = {
            let mut jobs = queue.jobs.lock().unwrap();
            loop {
                if let Some(k) = jobs.pop_front() {
                    break k;
                }
                jobs = queue.ready.wait(jobs).unwrap();
            }
        };
        let loaded = load(&key);
        if tx.send((key, loaded)).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

fn load(key: &Key) -> Loaded {
    match key.kind {
        Kind::Image => {
            let px = if key.size == Size::Thumb { THUMB_PX } else { FULL_PX };
            match super::system_icon::decode_image(&key.path, px) {
                Some((image, native)) => Loaded::Image(image, native),
                None => Loaded::Failed,
            }
        }
        Kind::Text => match read_text(&key.path, if key.size == Size::Thumb { THUMB_TEXT } else { FULL_TEXT }) {
            Some(s) => Loaded::Text(s),
            None => Loaded::Failed,
        },
    }
}

/// 读文件开头最多 `limit` 字节当文本;截断处的半个字符丢掉。看着像二进制(有 NUL)就不当文本
pub(crate) fn read_text(path: &Path, limit: u64) -> Option<String> {
    use std::io::Read;
    let mut buf = vec![];
    std::fs::File::open(path).ok()?.take(limit).read_to_end(&mut buf).ok()?;
    if buf.contains(&0) {
        return None;
    }
    let mut s = String::from_utf8_lossy(&buf).into_owned();
    if buf.len() as u64 == limit {
        while s.ends_with('\u{FFFD}') {
            s.pop();
        }
        s.push('…');
    }
    Some(s.replace("\r\n", "\n").replace('\t', "    "))
}

/// 把 `native` 等比缩进 `bounds`;`upscale` 为 false 时不放大
pub(crate) fn fit(native: Vec2, bounds: Rect, upscale: bool) -> Rect {
    if native.x <= 0.0 || native.y <= 0.0 {
        return Rect::from_center_size(bounds.center(), Vec2::ZERO);
    }
    let mut k = (bounds.width() / native.x).min(bounds.height() / native.y);
    if !upscale {
        k = k.min(1.0);
    }
    Rect::from_center_size(bounds.center(), native * k)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn gallery_view(
    ui: &mut Ui,
    b: &mut FileBrowser,
    icon_cache: &mut IconCache,
    previews: &mut Previews,
    p: &Palette,
    pane: PaneId,
    actions: &mut Vec<FileAction>,
) {
    previews.begin(ui.ctx());
    let full = ui.max_rect();
    // 没选中(或选中的不在这个文件夹里)就选第一个能看内容的文件,没有就选第一项
    if !b.picked.as_ref().is_some_and(|picked| b.entries.iter().any(|e| &e.path == picked)) {
        let first = b.entries.iter().find(|e| !e.is_dir && kind_of(&e.ext).is_some()).or(b.entries.first());
        b.picked = first.map(|e| e.path.clone());
    }
    let strip = Rect::from_min_max(pos2(full.min.x, full.max.y - STRIP_H), full.max);
    let stage = Rect::from_min_max(full.min, pos2(full.max.x, strip.min.y)).shrink(16.0);
    ui.painter().hline(strip.x_range(), strip.min.y + 0.5, egui::Stroke::new(1.0, alpha(p.border, 0.6)));

    if let Some(e) = b.entries.iter().find(|e| Some(&e.path) == b.picked.as_ref()) {
        stage_view(ui, stage, e, icon_cache, previews, p, pane);
    }

    let mut picked = b.picked.clone();
    let mut navigate = None;
    let entries = &b.entries;
    let scroll_to = picked.clone();
    let inner = Rect::from_min_max(pos2(strip.min.x + 6.0, strip.min.y + 6.0), pos2(strip.max.x - 6.0, strip.max.y - 2.0));
    let mut strip_ui = ui.new_child(egui::UiBuilder::new().max_rect(inner).id_salt(("files-gallery-strip", pane)));
    strip_ui.set_clip_rect(inner);
    egui::ScrollArea::horizontal().id_salt(("files-gallery-scroll", pane, b.selected.clone())).auto_shrink([false, false]).show(&mut strip_ui, |ui| {
        // 底下留出横向滚动条的位置
        let h = inner.height() - 8.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            for e in entries {
                let (cell, resp) = ui.allocate_exact_size(vec2(CELL_W, h), Sense::click());
                let is_sel = picked.as_ref() == Some(&e.path);
                if is_sel && scroll_to.as_ref() != last_scrolled(ui, pane).as_ref() {
                    ui.scroll_to_rect(cell, None);
                    set_last_scrolled(ui, pane, scroll_to.clone());
                }
                if !ui.is_rect_visible(cell) {
                    continue;
                }
                row_fill(ui, cell.shrink(3.0), is_sel, resp.hovered(), p);
                let bounds = Rect::from_center_size(cell.center(), THUMB);
                thumb(ui, bounds, e, icon_cache, previews, p);
                let resp = resp.on_hover_text(&e.name);
                entry_interactions(&resp, e, &mut picked, &mut navigate, actions);
            }
        });
    });
    b.picked = picked;
    if let Some(dir) = navigate {
        b.reveal(&dir, false);
    }
    previews.end();
}

/// 记住上次把哪一项滚进了视野:只在选中项变了时滚一次,不跟用户的滚动较劲
fn last_scrolled(ui: &Ui, pane: PaneId) -> Option<PathBuf> {
    ui.data(|d| d.get_temp::<Option<PathBuf>>(egui::Id::new(("files-gallery-scrolled", pane)))).flatten()
}

fn set_last_scrolled(ui: &Ui, pane: PaneId, path: Option<PathBuf>) {
    ui.data_mut(|d| d.insert_temp(egui::Id::new(("files-gallery-scrolled", pane)), path));
}

/// 一格缩略图:图片缩进框里,文本画成一页小纸,其余画系统图标
fn thumb(ui: &Ui, bounds: Rect, e: &super::Entry, icon_cache: &mut IconCache, previews: &mut Previews, p: &Palette) {
    let kind = if e.is_dir { None } else { kind_of(&e.ext) };
    match kind.map(|k| (k, previews.get(&e.path, e.modified, k, Size::Thumb, false))) {
        Some((_, Slot::Image(tex, native))) => {
            let r = fit(*native, bounds, true);
            egui::Image::new(egui::load::SizedTexture::new(tex.id(), r.size())).corner_radius(3).paint_at(ui, r);
        }
        Some((_, Slot::Text(s))) => {
            let page = fit(vec2(8.5, 11.0), bounds, true);
            paint_page(ui, page, s, 3.6, 3.0);
        }
        Some((_, Slot::Pending)) => {
            ui.painter().rect_filled(fit(vec2(3.0, 4.0), bounds, true), 3.0, alpha(p.text3, 0.12));
        }
        _ => icon_cache.paint(ui, bounds, 48.0, IconKey::of(e), if e.is_dir { p.accent } else { p.text3 }),
    }
}

/// 一页白纸上的小字(缩略图用)
fn paint_page(ui: &Ui, page: Rect, text: &str, font: f32, pad: f32) {
    ui.painter().rect_filled(page, 2.0, Color32::from_gray(250));
    let mut job = LayoutJob::single_section(text.to_string(), TextFormat { font_id: FontId::monospace(font), color: Color32::from_gray(60), ..Default::default() });
    job.wrap = TextWrapping { max_width: page.width() - 2.0 * pad, ..Default::default() };
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter().with_clip_rect(page.shrink(pad).intersect(ui.clip_rect())).galley(page.min + vec2(pad, pad), galley, Color32::from_gray(60));
}

/// 上面的大图:图片等比缩放(不放大)、文本可滚动阅读、其余显示大图标和类型 / 大小
fn stage_view(ui: &mut Ui, stage: Rect, e: &super::Entry, icon_cache: &mut IconCache, previews: &mut Previews, p: &Palette, pane: PaneId) {
    const CAPTION_H: f32 = 22.0;
    let content = Rect::from_min_max(stage.min, pos2(stage.max.x, stage.max.y - CAPTION_H));
    let caption_y = stage.max.y - CAPTION_H / 2.0 + 4.0;
    let detail = if e.is_dir { e.kind_label() } else { format!("{} · {}", e.kind_label(), fmt_size(e.size)) };
    let caption = format!("{}  —  {detail}", e.name);
    ui.painter().with_clip_rect(stage.intersect(ui.clip_rect())).text(pos2(stage.center().x, caption_y), Align2::CENTER_CENTER, caption, style::small(), p.text2);

    let kind = if e.is_dir { None } else { kind_of(&e.ext) };
    let big_icon = |ui: &Ui, icon_cache: &mut IconCache| {
        let r = Rect::from_center_size(content.center(), vec2(128.0, 128.0));
        icon_cache.paint(ui, r, 128.0, IconKey::of(e), if e.is_dir { p.accent } else { p.text3 });
    };
    match kind.map(|k| previews.get(&e.path, e.modified, k, Size::Full, true)) {
        Some(Slot::Image(tex, native)) => {
            let r = fit(*native, content, false);
            egui::Image::new(egui::load::SizedTexture::new(tex.id(), r.size())).corner_radius(6).paint_at(ui, r);
        }
        Some(Slot::Text(s)) => {
            let page = Rect::from_center_size(content.center(), vec2(content.width().min(760.0), content.height()));
            ui.painter().rect_filled(page, 6.0, p.chrome);
            let inner = page.shrink2(vec2(14.0, 10.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).id_salt(("files-gallery-text", pane)));
            child.set_clip_rect(inner.intersect(ui.clip_rect()));
            egui::ScrollArea::vertical().id_salt(("files-gallery-text-scroll", pane, e.path.clone())).auto_shrink([false, false]).show(&mut child, |ui| {
                ui.add(egui::Label::new(egui::RichText::new(s.as_str()).font(FontId::monospace(12.5)).color(p.text)).wrap().selectable(true));
            });
        }
        Some(Slot::Pending) => {
            ui.painter().text(content.center(), Align2::CENTER_CENTER, t("正在载入…", "Loading…"), style::small(), p.text3);
        }
        _ => big_icon(ui, icon_cache),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previewable_kinds() {
        for ext in ["jpg", "jpeg", "png", "gif"] {
            assert_eq!(kind_of(ext), Some(Kind::Image));
        }
        assert_eq!(kind_of("txt"), Some(Kind::Text));
        assert_eq!(kind_of("md"), Some(Kind::Text));
        assert_eq!(kind_of("pdf"), None);
        assert_eq!(kind_of(""), None);
    }

    #[test]
    fn fit_keeps_aspect_and_never_upscales_the_stage() {
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0));
        let r = fit(vec2(400.0, 400.0), bounds, false);
        assert_eq!(r.size(), vec2(100.0, 100.0));
        assert_eq!(r.center(), bounds.center());
        assert_eq!(fit(vec2(20.0, 10.0), bounds, false).size(), vec2(20.0, 10.0));
        assert_eq!(fit(vec2(20.0, 10.0), bounds, true).size(), vec2(200.0, 100.0));
    }

    #[test]
    fn text_is_cut_at_limit_without_half_characters() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("a.md");
        std::fs::write(&f, "中文内容\r\n第二行").unwrap();
        assert_eq!(read_text(&f, 1024).as_deref(), Some("中文内容\n第二行"));
        // 7 字节切在「内」的中间
        assert_eq!(read_text(&f, 7).as_deref(), Some("中文…"));
        std::fs::write(&f, b"\x89PNG\0\0").unwrap();
        assert_eq!(read_text(&f, 1024), None);
    }
}
