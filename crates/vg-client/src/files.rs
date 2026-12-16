//! Files of the server computer, like the web page's Files view: the selected pane's working directory and the folders
//! below it. Click a folder to enter it, a file to download it into this computer's Downloads folder; upload with the
//! button (system file picker) or by dropping files on the window.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::{pos2, vec2, Color32, RichText, Sense, Stroke};
use vg_link::client::{Session, Transfer, TransferState};
use vg_link::files::{ErrorCode, FsError, Listing};
use vg_link::proto::FilesResult;

use crate::t;

/// Re-list the folder this often while it's shown (picks up changes made on the server and a `cd` in the pane)
const REFRESH: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct FilesView {
    pane: Option<u64>,
    /// Folder shown, relative to the pane's working directory
    path: String,
    hidden: bool,
    /// Listing request in flight: (id, path asked for)
    pending: Option<(u64, String)>,
    listing: Option<Listing>,
    error: Option<String>,
    asked_at: Option<Instant>,
    /// Uploads already seen finished (refresh the folder once when one finishes)
    seen_done: Vec<u64>,
}

fn fs_text(e: &FsError) -> String {
    let (zh, en) = e.text();
    if crate::EN.load(std::sync::atomic::Ordering::Relaxed) { en } else { zh }
}

/// Where downloads go: the system Downloads folder (home if there is none)
pub fn downloads_dir() -> PathBuf {
    dirs::download_dir().unwrap_or_else(vg_link::exec::home_dir)
}

/// Open with the default app, or show it in Finder / Explorer
fn open_path(path: &Path, reveal: bool) {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        if reveal {
            c.arg("-R");
        }
        c.arg(path);
        c
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("explorer");
        if reveal {
            c.arg(format!("/select,{}", path.display()));
        } else {
            c.arg(path);
        }
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(if reveal { path.parent().unwrap_or(path) } else { path });
        c
    };
    let _ = cmd.spawn();
}

/// Base-1000 units like Finder
pub fn fmt_size(n: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if n < 1000 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1000.0;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if v < 10.0 { format!("{v:.1} {}", UNITS[i]) } else { format!("{v:.0} {}", UNITS[i]) }
}

fn fmt_time(secs: Option<u64>) -> String {
    use chrono::TimeZone;
    let Some(dt) = secs.and_then(|s| chrono::Local.timestamp_opt(s as i64, 0).single()) else { return String::new() };
    if dt.date_naive() == chrono::Local::now().date_naive() {
        format!("{} {}", t("今天", "Today"), dt.format("%H:%M"))
    } else {
        dt.format("%Y-%m-%d %H:%M").to_string()
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

/// Small folder / file / link glyphs drawn with the painter (no emoji font needed)
fn paint_icon(ui: &egui::Ui, rect: egui::Rect, dir: bool, blocked: bool) {
    let p = ui.painter();
    let c = if blocked { ui.visuals().weak_text_color() } else if dir { Color32::from_rgb(0x5c, 0xa8, 0xff) } else { ui.visuals().text_color() };
    let r = egui::Rect::from_center_size(rect.center(), vec2(14.0, 12.0));
    if dir {
        p.rect_filled(egui::Rect::from_min_size(r.min, vec2(6.0, 3.0)), 1.0, c);
        p.rect_filled(egui::Rect::from_min_max(pos2(r.min.x, r.min.y + 2.0), r.max), 2.0, c);
    } else {
        let r = egui::Rect::from_center_size(rect.center(), vec2(10.0, 13.0));
        p.rect_stroke(r, 1.5, Stroke::new(1.2, c), egui::StrokeKind::Inside);
        for k in 0..3 {
            let y = r.min.y + 4.0 + k as f32 * 2.6;
            p.hline(r.min.x + 2.5..=r.max.x - 2.5, y, Stroke::new(1.0, c.gamma_multiply(0.7)));
        }
    }
    if blocked {
        p.line_segment([r.left_bottom(), r.right_top()], Stroke::new(1.4, Color32::from_rgb(0xe0, 0x5a, 0x4f)));
    }
}

impl FilesView {
    fn request(&mut self, session: &Session, pane: u64, path: String) {
        self.asked_at = Some(Instant::now());
        match session.list_files(pane, &path, self.hidden) {
            Some(id) => self.pending = Some((id, path)),
            None => self.error = Some(t("没有连接", "Not connected").into()),
        }
    }

    /// Pick up the answer to the listing request
    fn poll(&mut self, session: &Session, pane: u64) {
        let Some((id, asked)) = self.pending.clone() else { return };
        let Some((got, result)) = session.files() else { return };
        if got != id {
            return;
        }
        self.pending = None;
        match result {
            FilesResult::Ok(l) => {
                self.path = l.path.clone();
                self.listing = Some(l);
                self.error = None;
            }
            // The folder went away (or the pane changed directory): back to the pane's folder
            FilesResult::Err(e) if !asked.is_empty() && matches!(e.code, ErrorCode::NotFound | ErrorCode::NotDir | ErrorCode::Outside) => {
                self.request(session, pane, String::new());
            }
            FilesResult::Err(e) => {
                self.listing = None;
                self.error = Some(fs_text(&e));
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, session: &Session, pane: Option<u64>) {
        let Some(pane) = pane else {
            ui.label(RichText::new(t("先在左边选一个窗格", "Pick a pane on the left first")).weak());
            return;
        };
        if self.pane != Some(pane) {
            *self = FilesView { hidden: self.hidden, seen_done: std::mem::take(&mut self.seen_done), ..FilesView::default() };
            self.pane = Some(pane);
            self.request(session, pane, String::new());
        }
        self.poll(session, pane);
        let transfers = session.transfers();
        // An upload into this folder finished: show it
        for tr in transfers.iter().filter(|tr| tr.upload && tr.state == TransferState::Done) {
            if !self.seen_done.contains(&tr.id) {
                self.seen_done.push(tr.id);
                if self.pending.is_none() {
                    self.request(session, pane, self.path.clone());
                }
            }
        }
        if self.pending.is_none() && self.asked_at.is_none_or(|at| at.elapsed() > REFRESH) {
            self.request(session, pane, self.path.clone());
        }
        ui.ctx().request_repaint_after(REFRESH);

        self.toolbar(ui, session, pane);
        ui.separator();

        let dropping = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let dropped: Vec<PathBuf> = ui.ctx().input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| p.is_absolute()).collect());
        if !dropped.is_empty() && self.listing.is_some() {
            for path in dropped {
                session.upload(pane, &self.path, &path);
            }
        }

        let has_transfers = !transfers.is_empty();
        let list_h = if has_transfers { (ui.available_height() - 150.0).max(120.0) } else { ui.available_height() };
        let (list_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), list_h), Sense::hover());
        let mut list_ui = ui.new_child(egui::UiBuilder::new().max_rect(list_rect).layout(egui::Layout::top_down(egui::Align::Min)));
        self.list(&mut list_ui, session, pane);
        if dropping {
            ui.painter().rect_filled(list_rect, 6.0, Color32::from_rgba_unmultiplied(0x5c, 0xc8, 0xff, 30));
            ui.painter().rect_stroke(list_rect.shrink(2.0), 6.0, Stroke::new(2.0, Color32::from_rgb(0x5c, 0xc8, 0xff)), egui::StrokeKind::Inside);
            ui.painter().text(list_rect.center(), egui::Align2::CENTER_CENTER, t("松开即上传到这个文件夹", "Drop to upload into this folder"), egui::FontId::proportional(15.0), Color32::from_rgb(0x5c, 0xc8, 0xff));
        }
        if has_transfers {
            ui.separator();
            transfer_list(ui, session, &transfers);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, session: &Session, pane: u64) {
        ui.horizontal(|ui| {
            // The folder's own name; the whole path is in the tooltip (long paths would push the buttons off)
            let full = self.listing.as_ref().map(|l| l.root.clone()).unwrap_or_default();
            let root = match full.rsplit(['/', '\\']).find(|s| !s.is_empty()) {
                Some(name) => name.to_string(),
                None if !full.is_empty() => full.clone(),
                None => t("工作目录", "Working directory").to_string(),
            };
            let parts: Vec<String> = if self.path.is_empty() { Vec::new() } else { self.path.split('/').map(String::from).collect() };
            let mut go: Option<String> = None;
            if ui
                .add(egui::Button::new(RichText::new(&root).strong()).frame(false))
                .on_hover_text(format!("{full}\n{}", t("这个窗格的工作目录:只能访问它和它下面的文件", "This pane's working directory: only it and what's below it are reachable")))
                .clicked()
            {
                go = Some(String::new());
            }
            for (i, part) in parts.iter().enumerate() {
                ui.label(RichText::new("/").weak());
                if ui.add(egui::Button::new(part.as_str()).frame(false)).clicked() && i + 1 < parts.len() {
                    go = Some(parts[..=i].join("/"));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_upload = self.listing.is_some();
                if ui
                    .add_enabled(can_upload, egui::Button::new(t("上传…", "Upload…")))
                    .on_hover_text(t("把这台电脑上的文件上传到当前文件夹(也可以直接拖进窗口;同名不会覆盖)", "Upload files from this computer into this folder (or drop them on the window; never replaces a file)"))
                    .clicked()
                {
                    if let Some(picked) = rfd::FileDialog::new().set_title(t("选择要上传的文件", "Choose files to upload")).pick_files() {
                        for path in picked {
                            session.upload(pane, &self.path, &path);
                        }
                    }
                }
                if ui.button("⟳").on_hover_text(t("刷新", "Refresh")).clicked() {
                    go = Some(self.path.clone());
                }
                if ui.checkbox(&mut self.hidden, t("隐藏文件", "Hidden files")).changed() {
                    go = Some(self.path.clone());
                }
            });
            if let Some(path) = go {
                self.request(session, pane, path);
            }
        });
    }

    fn list(&mut self, ui: &mut egui::Ui, session: &Session, pane: u64) {
        if let Some(err) = &self.error {
            ui.add_space(12.0);
            ui.label(RichText::new(err).color(Color32::from_rgb(0xe0, 0x5a, 0x4f)));
            return;
        }
        let Some(listing) = self.listing.clone() else {
            ui.add_space(12.0);
            ui.label(RichText::new(t("正在读取…", "Loading…")).weak());
            return;
        };
        let mut go: Option<String> = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let row = |ui: &mut egui::Ui, enabled: bool| {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), if enabled { Sense::click() } else { Sense::hover() });
                if resp.hovered() && enabled {
                    ui.painter().rect_filled(rect, 4.0, ui.visuals().widgets.hovered.weak_bg_fill);
                }
                (rect, resp)
            };
            if !listing.path.is_empty() {
                let (rect, resp) = row(ui, true);
                ui.painter().text(pos2(rect.min.x + 32.0, rect.center().y), egui::Align2::LEFT_CENTER, format!("↩  {}", t("上一级", "Up one level")), egui::FontId::proportional(13.0), ui.visuals().weak_text_color());
                if resp.clicked() {
                    go = Some(listing.path.rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default());
                }
            }
            if listing.entries.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new(t("这个文件夹是空的", "This folder is empty")).weak());
            }
            for e in &listing.entries {
                let (rect, resp) = row(ui, !e.blocked);
                paint_icon(ui, egui::Rect::from_min_size(rect.min + vec2(6.0, 0.0), vec2(20.0, rect.height())), e.dir, e.blocked);
                let weak = ui.visuals().weak_text_color();
                let color = if e.hidden || e.blocked { weak } else { ui.visuals().text_color() };
                let meta = if e.blocked {
                    t("指向工作目录之外", "Points outside").to_string()
                } else if e.dir {
                    fmt_time(e.modified)
                } else {
                    format!("{}   {}", fmt_size(e.size), fmt_time(e.modified))
                };
                let meta_g = ui.painter().layout_no_wrap(meta, egui::FontId::proportional(11.5), weak);
                let meta_x = rect.max.x - 8.0 - meta_g.size().x;
                ui.painter().galley(pos2(meta_x, rect.center().y - meta_g.size().y / 2.0), meta_g, weak);
                let mut job = egui::text::LayoutJob::simple_singleline(
                    if e.link && !e.blocked { format!("{} ↗", e.name) } else { e.name.clone() },
                    egui::FontId::proportional(13.0),
                    color,
                );
                job.wrap = egui::text::TextWrapping::truncate_at_width((meta_x - rect.min.x - 44.0).max(20.0));
                let g = ui.painter().layout_job(job);
                ui.painter().galley(pos2(rect.min.x + 32.0, rect.center().y - g.size().y / 2.0), g, color);
                let tip = if e.blocked {
                    t("符号链接指向这个窗格工作目录之外,不能打开", "A link pointing outside this pane's working directory: can't be opened")
                } else if e.dir {
                    t("打开文件夹", "Open folder")
                } else {
                    t("下载到这台电脑的「下载」文件夹", "Download to this computer's Downloads folder")
                };
                if resp.on_hover_text(tip).clicked() {
                    let path = join(&listing.path, &e.name);
                    if e.dir {
                        go = Some(path);
                    } else {
                        let dir = downloads_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        session.download(pane, &path, &dir);
                    }
                }
            }
            if listing.truncated {
                ui.label(RichText::new(t("文件太多,只列出了一部分", "Too many files: only some are listed")).weak().small());
            }
        });
        if let Some(path) = go {
            self.request(session, pane, path);
        }
    }
}

fn transfer_list(ui: &mut egui::Ui, session: &Session, transfers: &[Transfer]) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(t("传输", "Transfers")).strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if transfers.iter().any(|tr| !matches!(tr.state, TransferState::Starting | TransferState::Running)) && ui.small_button(t("清除已完成", "Clear finished")).clicked() {
                session.clear_transfers();
            }
        });
    });
    egui::ScrollArea::vertical().id_salt("transfers").auto_shrink(false).show(ui, |ui| {
        for tr in transfers.iter().rev() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(if tr.upload { "↑" } else { "↓" }).monospace());
                ui.add(egui::Label::new(RichText::new(&tr.name)).truncate()).on_hover_text(tr.local.display().to_string());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match &tr.state {
                    TransferState::Starting | TransferState::Running => {
                        if ui.small_button("×").on_hover_text(t("取消", "Cancel")).clicked() {
                            session.cancel_transfer(tr.id);
                        }
                        let f = if tr.size > 0 { tr.done as f32 / tr.size as f32 } else { 0.0 };
                        ui.add(egui::ProgressBar::new(f).desired_width(160.0).text(format!("{} / {}", fmt_size(tr.done), fmt_size(tr.size))));
                    }
                    TransferState::Done if !tr.upload => {
                        if ui.small_button(t("在文件夹中显示", "Show in folder")).clicked() {
                            open_path(&tr.local, true);
                        }
                        if ui.small_button(t("打开", "Open")).clicked() {
                            open_path(&tr.local, false);
                        }
                        ui.label(RichText::new(t("已下载", "Downloaded")).small().color(Color32::from_rgb(0x3f, 0xb9, 0x50)));
                    }
                    TransferState::Done => {
                        ui.label(RichText::new(t("已上传", "Uploaded")).small().color(Color32::from_rgb(0x3f, 0xb9, 0x50)));
                    }
                    TransferState::Failed(why) => {
                        ui.add(egui::Label::new(RichText::new(why).small().color(Color32::from_rgb(0xe0, 0x5a, 0x4f))).truncate());
                    }
                    TransferState::Cancelled => {
                        ui.label(RichText::new(t("已取消", "Cancelled")).small().weak());
                    }
                });
            });
        }
    });
}
