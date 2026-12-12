//! File preview: when the current tab has a single pane, a two-column "directory tree | file list" view can be opened left of the terminal, which moves to the far right.
//! The dividers between the three columns are draggable. A tab with it open cannot be split, nor can other panes be moved in; once closed, everything works as before.
//! The directory tree follows the terminal's working directory: wherever you cd, the tree expands to it (other folders collapse).
//! The middle column has three views: list, icons, and preview (large image + thumbnail strip, see files_gallery.rs).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{pos2, vec2, Align2, Color32, Rect, Sense, Ui, Vec2};

use vg_core::i18n::t;
use vg_core::tr;

use super::CompassOneApp;
use crate::icons::{self, Icon};
use crate::kit;
use crate::style::{self, alpha, palette, Palette};
use crate::workspace::PaneId;

#[path = "files_gallery.rs"]
mod gallery;

/// Gap between the three columns (shows the divider color underneath), and the drag hit area on each side of a divider
const GAP: f32 = 1.0;
const DIVIDER_HIT: f32 = 4.0;
const TREE_MIN: f32 = 120.0;
const LIST_MIN: f32 = 180.0;
/// Default middle-column width in preview view (must fit a decent-sized image)
const GALLERY_DEFAULT: f32 = 640.0;
/// Minimum width kept for the terminal; when the window is too narrow the two left columns shrink proportionally
const TERM_MIN: f32 = 240.0;
const ROW_H: f32 = 22.0;
const HEADER_H: f32 = 34.0;
const INDENT: f32 = 14.0;
/// List view: default and minimum widths of the non-name columns (modified, size, kind), and the minimum width kept for the name column
const COL_DEFAULT: [f32; 3] = [118.0, 70.0, 62.0];
const COL_MIN: f32 = 44.0;
const COL_MAX: f32 = 400.0;
const NAME_MIN: f32 = 120.0;
/// Size of one cell in icon view
const CELL: Vec2 = vec2(88.0, 80.0);
/// How often to check whether the selected folder changed (only stats the folder itself; relists only if it changed)
const RECHECK: Duration = Duration::from_millis(1000);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum ViewMode {
    #[default]
    List,
    Icons,
    /// Large preview of the selected item on top, a row of thumbnails below
    Gallery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum SortKey {
    #[default]
    Name,
    Modified,
    Size,
    Kind,
}

impl SortKey {
    const ALL: [SortKey; 4] = [SortKey::Name, SortKey::Modified, SortKey::Size, SortKey::Kind];

    fn label(self) -> &'static str {
        match self {
            SortKey::Name => t("名称", "Name"),
            SortKey::Modified => t("修改时间", "Modified"),
            SortKey::Size => t("大小", "Size"),
            SortKey::Kind => t("类型", "Kind"),
        }
    }

    /// Direction when first switching to this column: time and size default to newest / largest first
    fn default_ascending(self) -> bool {
        matches!(self, SortKey::Name | SortKey::Kind)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Lowercase extension, empty if none
    pub ext: String,
}

impl Entry {
    fn kind_label(&self) -> String {
        if self.is_dir {
            t("文件夹", "Folder").to_string()
        } else if self.ext.is_empty() {
            t("文件", "File").to_string()
        } else {
            self.ext.to_uppercase()
        }
    }
}

/// Lists a folder; when `hidden` is false, skips entries starting with `.`. Symlinks count as what they point to
pub(crate) fn list_dir(dir: &Path, hidden: bool) -> std::io::Result<Vec<Entry>> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !hidden && name.starts_with('.') {
            continue;
        }
        let path = e.path();
        let meta = std::fs::metadata(&path).or_else(|_| e.metadata()).ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let ext = if is_dir {
            String::new()
        } else {
            path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default()
        };
        out.push(Entry {
            size: if is_dir { 0 } else { meta.as_ref().map_or(0, |m| m.len()) },
            modified: meta.as_ref().and_then(|m| m.modified().ok()),
            name,
            path,
            is_dir,
            ext,
        });
    }
    Ok(out)
}

fn name_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b))
}

/// Folders always first; within each group sort by the chosen column, ties broken by name
pub(crate) fn sort_entries(entries: &mut [Entry], key: SortKey, ascending: bool) {
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            let ord = match key {
                SortKey::Name => name_cmp(&a.name, &b.name),
                SortKey::Modified => a.modified.cmp(&b.modified).then_with(|| name_cmp(&a.name, &b.name)),
                SortKey::Size => a.size.cmp(&b.size).then_with(|| name_cmp(&a.name, &b.name)),
                SortKey::Kind => a.ext.cmp(&b.ext).then_with(|| name_cmp(&a.name, &b.name)),
            };
            if ascending { ord } else { ord.reverse() }
        })
    });
}

/// Root of the directory tree: the home directory if inside it (short, familiar), otherwise the filesystem root
pub(crate) fn tree_root_for(dir: &Path) -> PathBuf {
    match std::env::var_os("HOME").map(PathBuf::from) {
        Some(home) if dir.starts_with(&home) => home,
        _ => dir.ancestors().last().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("/")),
    }
}

fn subdirs_of(dir: &Path, hidden: bool) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| hidden || !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort_by(|a, b| name_cmp(&file_name(a), &file_name(b)));
    dirs
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

pub(crate) fn fmt_size(n: u64) -> String {
    // Base-1000 units, like Finder
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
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

fn fmt_time(t: SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Local> = t.into();
    if dt.date_naive() == chrono::Local::now().date_naive() {
        format!("{} {}", vg_core::i18n::t("今天", "Today"), dt.format("%H:%M"))
    } else {
        dt.format("%Y-%m-%d %H:%M").to_string()
    }
}

/// Opens with the system default app; when `reveal` is true, selects it in the file manager instead
pub(super) fn open_path(path: &Path, reveal: bool) {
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

/// File preview state of one tab
pub(crate) struct FileBrowser {
    root: PathBuf,
    expanded: HashSet<PathBuf>,
    /// Folder shown in the middle column
    pub(crate) selected: PathBuf,
    /// Item clicked in the middle column
    picked: Option<PathBuf>,
    /// Directory tree: subfolders of each folder (read only when expanded)
    children: HashMap<PathBuf, Vec<PathBuf>>,
    entries: Vec<Entry>,
    /// Which folder was last listed, and its modification time at that point
    listed: Option<(PathBuf, Option<SystemTime>)>,
    checked: Option<Instant>,
    sorted_by: Option<(SortKey, bool)>,
    error: Option<String>,
    /// Terminal directory last followed; only follow again once the terminal cds elsewhere
    followed: Option<PathBuf>,
    scroll_tree: bool,
    /// Whether to list hidden files (follows the setting; reread when it changes)
    hidden: bool,
}

impl FileBrowser {
    pub(crate) fn new(dir: PathBuf) -> FileBrowser {
        let mut b = FileBrowser {
            root: tree_root_for(&dir),
            expanded: HashSet::new(),
            selected: dir.clone(),
            picked: None,
            children: HashMap::new(),
            entries: vec![],
            listed: None,
            checked: None,
            sorted_by: None,
            error: None,
            followed: Some(dir.clone()),
            scroll_tree: true,
            hidden: false,
        };
        b.reveal(&dir, true);
        b
    }

    /// Selects dir and expands it and all its ancestors. `collapse_others`: collapse every other folder
    pub(crate) fn reveal(&mut self, dir: &Path, collapse_others: bool) {
        if !dir.starts_with(&self.root) {
            self.root = tree_root_for(dir);
        }
        if collapse_others {
            self.expanded.clear();
        }
        for a in dir.ancestors() {
            if !a.starts_with(&self.root) {
                break;
            }
            self.expanded.insert(a.to_path_buf());
        }
        self.select(dir);
    }

    fn select(&mut self, dir: &Path) {
        if self.selected != dir {
            self.selected = dir.to_path_buf();
            self.picked = None;
            self.listed = None;
        }
        self.scroll_tree = true;
    }

    /// Follows the terminal when it changes directory
    fn follow(&mut self, cwd: Option<PathBuf>) {
        if cwd.is_some() && cwd != self.followed {
            if let Some(dir) = &cwd {
                self.reveal(dir, true);
            }
            self.followed = cwd;
        }
    }

    fn subdirs(&mut self, dir: &Path) -> &[PathBuf] {
        let hidden = self.hidden;
        self.children.entry(dir.to_path_buf()).or_insert_with(|| subdirs_of(dir, hidden))
    }

    /// "Show hidden files" changed: both the tree and the list must be reread
    pub(crate) fn set_hidden(&mut self, hidden: bool) {
        if self.hidden != hidden {
            self.hidden = hidden;
            self.children.clear();
            self.listed = None;
            self.scroll_tree = true;
        }
    }

    /// Currently visible rows of the directory tree: (path, depth)
    pub(crate) fn visible_rows(&mut self) -> Vec<(PathBuf, usize)> {
        let mut rows = vec![];
        let mut stack = vec![(self.root.clone(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if self.expanded.contains(&dir) {
                for child in self.subdirs(&dir).iter().rev() {
                    stack.push((child.clone(), depth + 1));
                }
            }
            rows.push((dir, depth));
        }
        rows
    }

    fn toggle_expanded(&mut self, dir: &Path) {
        if !self.expanded.remove(dir) {
            self.expanded.insert(dir.to_path_buf());
        }
    }

    /// Relists when the selected folder changed, was modified, or `force` is set
    pub(crate) fn refresh(&mut self, force: bool) {
        let same_dir = self.listed.as_ref().is_some_and(|(d, _)| *d == self.selected);
        if same_dir && !force && self.checked.is_some_and(|c| c.elapsed() < RECHECK) {
            return;
        }
        self.checked = Some(Instant::now());
        let mtime = std::fs::metadata(&self.selected).and_then(|m| m.modified()).ok();
        if same_dir && !force && self.listed.as_ref().is_some_and(|(_, m)| *m == mtime) {
            return;
        }
        if force {
            self.children.clear();
        }
        match list_dir(&self.selected, self.hidden) {
            Ok(entries) => {
                let mut dirs: Vec<PathBuf> = entries.iter().filter(|e| e.is_dir).map(|e| e.path.clone()).collect();
                dirs.sort_by(|a, b| name_cmp(&file_name(a), &file_name(b)));
                self.children.insert(self.selected.clone(), dirs);
                self.entries = entries;
                self.error = None;
            }
            Err(e) => {
                self.entries.clear();
                self.error = Some(e.to_string());
            }
        }
        self.listed = Some((self.selected.clone(), mtime));
        self.sorted_by = None;
    }

    fn sort(&mut self, key: SortKey, ascending: bool) {
        if self.sorted_by != Some((key, ascending)) {
            sort_entries(&mut self.entries, key, ascending);
            self.sorted_by = Some((key, ascending));
        }
    }

    #[cfg(test)]
    pub(crate) fn set_picked(&mut self, path: PathBuf) {
        self.picked = Some(path);
    }

    #[cfg(test)]
    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }
}

/// File previews of all tabs, plus the view options and column widths they share
/// The side panel a single-pane tab is showing. File preview and JSON watch share the slot: opening one tucks the other away
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Files,
    Watch,
}

pub(crate) struct Files {
    /// Keyed by pane: when a tab has only one pane, that pane stands for the tab. Kept while tucked away, so switching back restores it
    pub(crate) browsers: HashMap<PaneId, FileBrowser>,
    /// Which side panel each single-pane tab shows (absent = none)
    pub(crate) shown: HashMap<PaneId, Side>,
    pub(crate) view: ViewMode,
    pub(crate) sort: SortKey,
    pub(crate) ascending: bool,
    pub(crate) tree_w: f32,
    pub(crate) list_w: f32,
    /// Middle-column width in preview view (kept separately from list / icon view, so switching back keeps the width)
    pub(crate) gallery_w: f32,
    /// Widths of the modified, size, and kind columns in list view (the name column takes the rest)
    pub(crate) col_w: [f32; 3],
    icons: IconCache,
    previews: gallery::Previews,
}

impl Files {
    /// Middle-column width: preview view and the other views each keep their own
    fn mid_w_mut(&mut self, gallery: bool) -> &mut f32 {
        if gallery { &mut self.gallery_w } else { &mut self.list_w }
    }
}

impl Default for Files {
    fn default() -> Self {
        Files {
            browsers: HashMap::new(),
            shown: HashMap::new(),
            view: ViewMode::List,
            sort: SortKey::Name,
            ascending: true,
            tree_w: 220.0,
            list_w: 380.0,
            gallery_w: GALLERY_DEFAULT,
            col_w: COL_DEFAULT,
            icons: IconCache::default(),
            previews: gallery::Previews::default(),
        }
    }
}

// MARK: System icons

/// Icon category: folder, a given extension, or by path (bundles like .app each have their own icon)
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum IconKey {
    Folder,
    Ext(String),
    Path(PathBuf),
}

impl IconKey {
    fn of(e: &Entry) -> IconKey {
        if e.is_dir {
            let bundle = e.path.extension().is_some_and(|x| matches!(x.to_string_lossy().to_lowercase().as_str(), "app" | "bundle" | "framework" | "xcodeproj" | "xcworkspace" | "playground"));
            if bundle { IconKey::Path(e.path.clone()) } else { IconKey::Folder }
        } else {
            IconKey::Ext(e.ext.clone())
        }
    }
}

/// System file-type icons (the same as in Finder), cached as textures by kind and pixel size.
/// Returns None when unavailable (non-macOS); callers fall back to their own line-drawn icons
#[derive(Default)]
struct IconCache {
    map: HashMap<(IconKey, u32), Option<egui::TextureHandle>>,
}

impl IconCache {
    fn get(&mut self, ctx: &egui::Context, key: IconKey, px: u32) -> Option<egui::TextureId> {
        let entry = self.map.entry((key.clone(), px)).or_insert_with(|| {
            let image = system_icon::render(&key, px as usize)?;
            Some(ctx.load_texture(format!("file-icon-{key:?}-{px}"), image, egui::TextureOptions::LINEAR))
        });
        entry.as_ref().map(|t| t.id())
    }

    /// Draws the icon for key in rect with side length pt; draws a line icon if there is no system icon
    fn paint(&mut self, ui: &Ui, rect: Rect, pt: f32, key: IconKey, fallback: Color32) {
        let px = (pt * ui.ctx().pixels_per_point()).ceil() as u32;
        let is_folder = !matches!(key, IconKey::Ext(_));
        match self.get(ui.ctx(), key, px) {
            Some(tex) => {
                let r = Rect::from_center_size(rect.center(), vec2(pt, pt));
                ui.painter().image(tex, r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            None => icons::paint(ui.painter(), rect, pt * 0.9, if is_folder { Icon::Folder } else { Icon::File }, fallback),
        }
    }
}

#[cfg(target_os = "macos")]
mod system_icon {
    use objc2::AllocAnyThread;
    use std::path::Path;

    use objc2_app_kit::{NSBitmapImageRep, NSCompositingOperation, NSDeviceRGBColorSpace, NSGraphicsContext, NSImage, NSImageInterpolation, NSImageNameFolder, NSWorkspace};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

    use super::IconKey;

    /// Renders the icon from NSWorkspace into a px×px RGBA bitmap.
    /// iconForFileType (used to get icons by extension) is deprecated (iconForContentType + UTType is recommended) but still works;
    /// replacing it would pull in objc2-uniform-type-identifiers, not worth it for now
    #[allow(deprecated)]
    pub(super) fn render(key: &IconKey, px: usize) -> Option<egui::ColorImage> {
        let ws = NSWorkspace::sharedWorkspace();
        let image = match key {
            // SAFETY: constant string exported by AppKit
            IconKey::Folder => NSImage::imageNamed(unsafe { NSImageNameFolder })?,
            IconKey::Path(p) => ws.iconForFile(&NSString::from_str(&p.to_string_lossy())),
            // Files without an extension get the generic document icon as "plain data"
            IconKey::Ext(e) if e.is_empty() => ws.iconForFileType(&NSString::from_str("public.data")),
            IconKey::Ext(e) => ws.iconForFileType(&NSString::from_str(e)),
        };
        rasterize(&image, px, px)
    }

    /// Decodes an image (png / jpg / first frame of a gif ..., anything NSImage understands), scaling the longest side down to `max_px` (never up).
    /// Returns the bitmap and the image's original size (points). Called on a background thread; brings its own autorelease pool
    pub(crate) fn decode_image(path: &Path, max_px: u32) -> Option<(egui::ColorImage, egui::Vec2)> {
        objc2::rc::autoreleasepool(|_| {
            let image = NSImage::initWithContentsOfFile(NSImage::alloc(), &NSString::from_str(&path.to_string_lossy()))?;
            let size = image.size();
            if !(size.width >= 1.0 && size.height >= 1.0) {
                return None;
            }
            let k = (max_px as f64 / size.width.max(size.height)).min(1.0);
            let (w, h) = (((size.width * k).round() as usize).max(1), ((size.height * k).round() as usize).max(1));
            let bitmap = rasterize(&image, w, h)?;
            Some((bitmap, egui::vec2(size.width as f32, size.height as f32)))
        })
    }

    /// Renders an NSImage into a w×h RGBA bitmap
    fn rasterize(image: &NSImage, w: usize, h: usize) -> Option<egui::ColorImage> {
        let (px, n, nh) = (w, w as isize, h as isize);
        // SAFETY: planes is a null pointer, so AppKit allocates the bitmap memory itself; the parameters are standard 8-bit RGBA
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                std::ptr::null_mut(),
                n,
                nh,
                8,
                4,
                true,
                false,
                NSDeviceRGBColorSpace,
                0,
                32,
            )
        }?;
        let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
        NSGraphicsContext::saveGraphicsState_class();
        NSGraphicsContext::setCurrentContext(Some(&ctx));
        ctx.setImageInterpolation(NSImageInterpolation::High);
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w as f64, h as f64));
        image.drawInRect_fromRect_operation_fraction(rect, NSRect::ZERO, NSCompositingOperation::SourceOver, 1.0);
        ctx.flushGraphics();
        NSGraphicsContext::restoreGraphicsState_class();

        let data = rep.bitmapData();
        if data.is_null() {
            return None;
        }
        let stride = rep.bytesPerRow() as usize;
        let mut rgba = Vec::with_capacity(px * h * 4);
        for y in 0..h {
            // SAFETY: the bitmap has h rows of stride bytes each (>= px*4), owned by rep above and still valid at this point
            let row = unsafe { std::slice::from_raw_parts(data.add(y * stride), px * 4) };
            rgba.extend_from_slice(row);
        }
        // NSBitmapImageRep uses premultiplied alpha by default
        Some(egui::ColorImage::from_rgba_premultiplied([px, h], &rgba))
    }
}

#[cfg(not(target_os = "macos"))]
mod system_icon {
    pub(super) fn render(_key: &super::IconKey, _px: usize) -> Option<egui::ColorImage> {
        None
    }

    /// Other platforms don't decode images yet; the preview shows the icon
    pub(crate) fn decode_image(_path: &std::path::Path, _max_px: u32) -> Option<(egui::ColorImage, egui::Vec2)> {
        None
    }
}

/// The row of toggles at the top of the middle column: view, sort, show hidden files, plus list column widths. Shared by all tabs
struct ListOptions {
    view: ViewMode,
    sort: (SortKey, bool),
    hidden: bool,
    col_w: [f32; 3],
}

/// Actions triggered in the panel that the App must carry out
enum FileAction {
    Open(PathBuf),
    Reveal(PathBuf),
    InsertPath(PathBuf),
    Cd(PathBuf),
    /// Add a .json file to the JSON watch
    Watch(PathBuf),
    Close,
}

/// Actual widths of the two left columns: shrink proportionally when the window is too small, leaving TERM_MIN for the terminal
pub(crate) fn column_widths(total: f32, tree_w: f32, list_w: f32) -> (f32, f32) {
    let avail = (total - TERM_MIN - 2.0 * GAP).max(0.0);
    let (t, l) = (tree_w.max(TREE_MIN), list_w.max(LIST_MIN));
    if t + l > avail {
        let k = avail / (t + l);
        (t * k, l * k)
    } else {
        (t, l)
    }
}

impl CompassOneApp {
    /// The current tab has a single pane (required to open the file preview or JSON watch)
    pub(crate) fn files_allowed(&self) -> bool {
        self.ws.active_tab().is_some_and(|t| !t.is_split())
    }

    /// When the current tab shows this side panel, returns its pane
    pub(crate) fn side_pane(&self, side: Side) -> Option<PaneId> {
        let tab = self.ws.active_tab()?;
        (!tab.is_split() && self.files.shown.get(&tab.active) == Some(&side)).then_some(tab.active)
    }

    /// When the current tab has the file preview open, returns its pane
    pub(crate) fn files_pane(&self) -> Option<PaneId> {
        self.side_pane(Side::Files).filter(|id| self.files.browsers.contains_key(id))
    }

    /// Whether tab number index has a side panel (file preview or JSON watch) open
    pub(crate) fn tab_has_files(&self, index: usize) -> bool {
        self.ws.tabs.get(index).is_some_and(|t| !t.is_split() && self.files.shown.contains_key(&t.active))
    }

    pub(crate) fn toggle_files(&mut self) {
        if let Some(id) = self.files_pane() {
            self.files.shown.remove(&id);
            return;
        }
        if !self.files_allowed() {
            self.set_status(t("当前标签页有多个分屏,只有一个窗格时才能打开文件预览", "This tab has several splits. File preview needs a tab with a single pane"), true);
            return;
        }
        let Some(id) = self.ws.active_pane_id() else { return };
        self.files.shown.insert(id, Side::Files);
        if self.files.browsers.contains_key(&id) {
            return;
        }
        let dir = self
            .active_session()
            .and_then(|s| s.current_directory())
            .or_else(|| self.active_cwd())
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));
        self.files.browsers.insert(id, FileBrowser::new(dir));
    }

    /// The pane was closed, or its tab no longer contains only it (it was moved to another tab): close the matching file preview
    pub(crate) fn prune_files(&mut self) {
        if self.files.browsers.is_empty() && self.files.shown.is_empty() && self.jwatch.views.is_empty() {
            return;
        }
        let alone: HashSet<PaneId> = self.ws.tabs.iter().filter(|t| !t.is_split()).map(|t| t.active).collect();
        self.files.browsers.retain(|id, _| alone.contains(id));
        self.files.shown.retain(|id, _| alone.contains(id));
        self.jwatch.views.retain(|id, _| alone.contains(id));
    }

    /// Panes can't be added to this tab while the file preview is open; say so when blocking it
    pub(crate) fn block_if_files(&mut self, tab_index: usize) -> bool {
        if self.tab_has_files(tab_index) {
            self.set_status(
                t("文件预览 / JSON 监视开着时不能再加窗格:先点状态栏的按钮把它关掉", "Can't add a pane while file preview or JSON watch is open. Close it with its button in the status bar first"),
                true,
            );
            true
        } else {
            false
        }
    }

    /// Draws the file preview's two columns and dividers in the terminal area, returning the area left for the terminal
    pub(crate) fn files_layout(&mut self, ui: &mut Ui, area: Rect, pane: PaneId) -> Rect {
        let p = palette(ui.ctx());
        let cwd = self.ws.panes.get(&pane).and_then(|s| s.session.shared.cwd());
        let gallery = self.files.view == ViewMode::Gallery;
        let mid_w = if gallery { self.files.gallery_w } else { self.files.list_w };
        let (tree_w, list_w) = column_widths(area.width(), self.files.tree_w, mid_w);
        let tree_rect = Rect::from_min_size(area.min, vec2(tree_w, area.height()));
        let list_rect = Rect::from_min_size(pos2(tree_rect.max.x + GAP, area.min.y), vec2(list_w, area.height()));
        let term_rect = Rect::from_min_max(pos2(list_rect.max.x + GAP, area.min.y), area.max);

        let mut actions = vec![];
        let (view, sort, ascending) = (self.files.view, self.files.sort, self.files.ascending);
        let mut opts = ListOptions { view, sort: (sort, ascending), hidden: self.settings.files_show_hidden, col_w: self.files.col_w };
        let files = &mut self.files;
        if let Some(b) = files.browsers.get_mut(&pane) {
            b.set_hidden(opts.hidden);
            b.follow(cwd);
            b.refresh(false);
            b.sort(sort, ascending);
            tree_panel(ui, tree_rect, b, &mut files.icons, &p, pane);
            list_panel(ui, list_rect, b, &mut files.icons, &mut files.previews, &p, pane, &mut opts, &mut actions);
        }
        self.files.view = opts.view;
        self.files.col_w = opts.col_w;
        (self.files.sort, self.files.ascending) = opts.sort;
        if opts.hidden != self.settings.files_show_hidden {
            self.settings.files_show_hidden = opts.hidden;
            let _ = self.settings.save();
        }

        // Dividers are registered after both columns, so they sit on top of the content
        let tree_div = Rect::from_min_max(pos2(tree_rect.max.x, area.min.y), pos2(list_rect.min.x, area.max.y));
        let list_div = Rect::from_min_max(pos2(list_rect.max.x, area.min.y), pos2(term_rect.min.x, area.max.y));
        let room = area.width() - TERM_MIN - 2.0 * GAP;
        if let Some(x) = divider(ui, tree_div, ("files-div-tree", pane), &p) {
            self.files.tree_w = (x - area.min.x).clamp(TREE_MIN, (room - list_w).max(TREE_MIN));
            *self.files.mid_w_mut(gallery) = list_w;
        }
        if let Some(x) = divider(ui, list_div, ("files-div-list", pane), &p) {
            *self.files.mid_w_mut(gallery) = (x - list_rect.min.x).clamp(LIST_MIN, (room - tree_w).max(LIST_MIN));
            self.files.tree_w = tree_w;
        }

        for action in actions {
            match action {
                FileAction::Open(path) => open_path(&path, false),
                FileAction::Reveal(path) => open_path(&path, true),
                FileAction::InsertPath(path) => {
                    if let Some(pane) = self.ws.panes.get(&pane) {
                        pane.session.type_text(&format!("{} ", vg_core::shell::quote(&path.to_string_lossy())));
                    }
                }
                FileAction::Cd(dir) => {
                    if let Some(pane) = self.ws.panes.get(&pane) {
                        pane.session.write(format!("cd {}\r", vg_core::shell::quote(&dir.to_string_lossy())).into_bytes());
                    }
                }
                FileAction::Close => {
                    self.files.shown.remove(&pane);
                    return area;
                }
                FileAction::Watch(path) => self.watch_file(pane, &path),
            }
        }
        term_rect
    }
}

/// A draggable vertical divider; returns the pointer's x while dragging
pub(super) fn divider(ui: &mut Ui, rect: Rect, salt: (&str, PaneId), p: &Palette) -> Option<f32> {
    let hit = rect.expand2(vec2(DIVIDER_HIT, 0.0));
    let resp = ui.interact(hit, ui.id().with(salt), Sense::drag());
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        ui.painter().rect_filled(rect.expand2(vec2(1.0, 0.0)), 0.0, alpha(p.accent, 0.7));
    }
    if resp.dragged() { resp.interact_pointer_pos().map(|pos| pos.x) } else { None }
}

fn row_fill(ui: &Ui, rect: Rect, selected: bool, hovered: bool, p: &Palette) {
    if selected {
        ui.painter().rect_filled(rect, 5.0, alpha(p.accent, 0.24));
    } else if hovered {
        ui.painter().rect_filled(rect, 5.0, p.hover);
    }
}

// MARK: Left column: directory tree

fn tree_panel(ui: &mut Ui, rect: Rect, b: &mut FileBrowser, icon_cache: &mut IconCache, p: &Palette, pane: PaneId) {
    ui.painter().rect_filled(rect, 0.0, p.chrome);
    let inner = rect.shrink2(vec2(6.0, 6.0));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).id_salt(("files-tree", pane)));
    child.set_clip_rect(inner);
    let rows = b.visible_rows();
    let mut select = None;
    let mut toggle = None;
    let scroll_to = std::mem::take(&mut b.scroll_tree);
    egui::ScrollArea::vertical().id_salt(("files-tree-scroll", pane)).auto_shrink([false, false]).show(&mut child, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let w = ui.available_width();
        for (dir, depth) in &rows {
            let (row, resp) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::click());
            let is_sel = *dir == b.selected;
            if is_sel && scroll_to {
                ui.scroll_to_rect(row, Some(egui::Align::Center));
            }
            if !ui.is_rect_visible(row) {
                continue;
            }
            let x0 = row.min.x + 2.0 + *depth as f32 * INDENT;
            let chev = Rect::from_center_size(pos2(x0 + 7.0, row.center().y), vec2(14.0, ROW_H));
            let chev_resp = ui.interact(chev, resp.id.with("chev"), Sense::click());
            row_fill(ui, row, is_sel, resp.hovered() || chev_resp.hovered(), p);
            let open = b.expanded.contains(dir);
            // Folders already expanded and found to have no subfolders get no arrow
            let leaf = b.children.get(dir).is_some_and(|c| c.is_empty());
            if !leaf {
                let icon = if open { Icon::ChevronDown } else { Icon::ChevronRight };
                icons::paint(ui.painter(), chev, 10.0, icon, if chev_resp.hovered() { p.text } else { p.text3 });
            }
            let ink = if is_sel { p.text } else { p.text2 };
            let folder = Rect::from_center_size(pos2(x0 + 23.0, row.center().y), vec2(16.0, 16.0));
            icon_cache.paint(ui, folder, 16.0, IconKey::Folder, if is_sel { p.accent } else { p.text3 });
            let name = if *depth == 0 { vg_core::loader::tilde(dir) } else { file_name(dir) };
            let text_clip = Rect::from_min_max(pos2(x0 + 33.0, row.min.y), row.max).intersect(ui.clip_rect());
            ui.painter().with_clip_rect(text_clip).text(pos2(x0 + 34.0, row.center().y), Align2::LEFT_CENTER, name, style::body(), ink);
            if (chev_resp.clicked() && !leaf) || resp.double_clicked() {
                toggle = Some(dir.clone());
            } else if resp.clicked() {
                select = Some(dir.clone());
            }
        }
    });
    if let Some(dir) = toggle {
        b.toggle_expanded(&dir);
    }
    if let Some(dir) = select {
        b.select(&dir);
        b.scroll_tree = false;
    }
}

// MARK: Middle column: file list

#[allow(clippy::too_many_arguments)]
fn list_panel(
    ui: &mut Ui,
    rect: Rect,
    b: &mut FileBrowser,
    icon_cache: &mut IconCache,
    previews: &mut gallery::Previews,
    p: &Palette,
    pane: PaneId,
    opts: &mut ListOptions,
    actions: &mut Vec<FileAction>,
) {
    let ListOptions { view, sort, hidden, col_w } = opts;
    ui.painter().rect_filled(rect, 0.0, p.term);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("files-list", pane)));
    child.set_clip_rect(rect);
    let ui = &mut child;

    // Top bar: up one level, folder name; on the right close, view switch, sort
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), HEADER_H));
    ui.painter().hline(header.x_range(), header.max.y - 0.5, egui::Stroke::new(1.0, p.border));
    let cy = header.center().y;
    let btn = |x: f32| Rect::from_center_size(pos2(x, cy), vec2(24.0, 24.0));
    let up_rect = btn(header.min.x + 18.0);
    let parent = b.selected.parent().map(Path::to_path_buf);
    let up = ui.put(up_rect, |ui: &mut Ui| {
        ui.add_enabled_ui(parent.is_some(), |ui| kit::icon_button_sized(ui, Icon::ArrowUp, false, 24.0, 13.0)).inner
    });
    if up.on_hover_text(t("上一级", "Enclosing folder")).clicked() {
        if let Some(dir) = parent {
            b.reveal(&dir, false);
        }
    }
    let close_rect = btn(header.max.x - 16.0);
    if ui.put(close_rect, |ui: &mut Ui| kit::icon_button_sized(ui, Icon::Close, false, 24.0, 11.0)).on_hover_text(t("关闭文件预览", "Close file preview")).clicked() {
        actions.push(FileAction::Close);
    }
    let gallery_rect = btn(close_rect.min.x - 18.0);
    let grid_rect = btn(gallery_rect.min.x - 13.0);
    let list_rect = btn(grid_rect.min.x - 13.0);
    if ui.put(list_rect, |ui: &mut Ui| kit::icon_button_sized(ui, Icon::List, *view == ViewMode::List, 24.0, 13.0)).on_hover_text(t("列表", "List")).clicked() {
        *view = ViewMode::List;
    }
    if ui.put(grid_rect, |ui: &mut Ui| kit::icon_button_sized(ui, Icon::Grid, *view == ViewMode::Icons, 24.0, 13.0)).on_hover_text(t("图标", "Icons")).clicked() {
        *view = ViewMode::Icons;
    }
    let gallery_tip = t("预览\n上面看大图,下面一排缩略图;可预览 jpg、png、gif、txt、md", "Preview\nLarge preview on top, thumbnails below. Previews jpg, png, gif, txt and md");
    if ui.put(gallery_rect, |ui: &mut Ui| kit::icon_button_sized(ui, Icon::Gallery, *view == ViewMode::Gallery, 24.0, 13.0)).on_hover_text(gallery_tip).clicked() {
        *view = ViewMode::Gallery;
    }
    let refresh_rect = btn(list_rect.min.x - 16.0);
    if ui.put(refresh_rect, |ui: &mut Ui| kit::icon_button_sized(ui, Icon::Refresh, false, 24.0, 12.0)).on_hover_text(t("刷新", "Refresh")).clicked() {
        b.refresh(true);
        b.sort(sort.0, sort.1);
    }
    let hidden_rect = btn(refresh_rect.min.x - 13.0);
    let (eye, tip) = if *hidden {
        (Icon::Eye, t("正在显示隐藏文件\n点一下不再显示", "Showing hidden files\nClick to hide them"))
    } else {
        (Icon::EyeOff, t("隐藏文件没有显示\n点一下显示以 . 开头的文件和文件夹", "Hidden files are hidden\nClick to show files and folders starting with ."))
    };
    if ui.put(hidden_rect, |ui: &mut Ui| kit::icon_button_sized(ui, eye, *hidden, 24.0, 13.0)).on_hover_text(tip).clicked() {
        *hidden = !*hidden;
    }
    let chip_right = hidden_rect.min.x - 4.0;
    let chip = sort_chip(ui, chip_right, cy, sort, p);
    let title_rect = Rect::from_min_max(pos2(up_rect.max.x + 6.0, header.min.y), pos2(chip.min.x - 6.0, header.max.y));
    if title_rect.width() > 10.0 {
        let title = file_name(&b.selected);
        ui.painter().with_clip_rect(title_rect).text(pos2(title_rect.min.x, cy), Align2::LEFT_CENTER, title, crate::fonts::semibold(13.0), p.text);
        ui.interact(title_rect, ui.id().with("files-title"), Sense::hover()).on_hover_text(b.selected.display().to_string());
    }

    let body = Rect::from_min_max(pos2(rect.min.x, header.max.y), rect.max);
    if let Some(err) = &b.error {
        ui.painter().text(body.center(), Align2::CENTER_CENTER, tr!("打不开这个文件夹:{err}", "Can't open this folder: {err}"), style::small(), p.warn);
        return;
    }
    if b.entries.is_empty() {
        ui.painter().text(body.center(), Align2::CENTER_CENTER, t("空文件夹", "Empty folder"), style::small(), p.text3);
        return;
    }
    let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt("files-body"));
    body_ui.set_clip_rect(body);
    match *view {
        ViewMode::List => list_view(&mut body_ui, b, icon_cache, p, pane, sort, col_w, actions),
        ViewMode::Icons => icon_view(&mut body_ui, b, icon_cache, p, pane, actions),
        ViewMode::Gallery => gallery::gallery_view(&mut body_ui, b, icon_cache, previews, p, pane, actions),
    }
}

/// Sort button: "名称 ↑" (Name ↑), click to pick column and direction. Right edge sits at right; returns the area it takes
fn sort_chip(ui: &mut Ui, right: f32, cy: f32, sort: &mut (SortKey, bool), p: &Palette) -> Rect {
    let label = sort.0.label();
    let w = ui.painter().layout_no_wrap(label.to_string(), style::small(), p.text2).size().x + 26.0;
    let rect = Rect::from_min_max(pos2(right - w, cy - 11.0), pos2(right, cy + 11.0));
    let resp = ui.interact(rect, ui.id().with("files-sort"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter().rect_filled(rect, 6.0, p.hover);
    }
    ui.painter().text(pos2(rect.min.x + 8.0, cy), Align2::LEFT_CENTER, label, style::small(), p.text2);
    let arrow = Rect::from_center_size(pos2(rect.max.x - 10.0, cy), vec2(12.0, 12.0));
    icons::paint(ui.painter(), arrow, 10.0, if sort.1 { Icon::ChevronUp } else { Icon::ChevronDown }, p.text2);
    let resp = resp.on_hover_text(t("排序", "Sort"));
    egui::Popup::menu(&resp).align(egui::RectAlign::BOTTOM).width(150.0).gap(4.0).show(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for key in SortKey::ALL {
            if menu_row(ui, key.label(), sort.0 == key, p).clicked() {
                *sort = (key, if sort.0 == key { sort.1 } else { key.default_ascending() });
                ui.close();
            }
        }
        kit::hairline(ui);
        for (asc, label) in [(true, t("升序", "Ascending")), (false, t("降序", "Descending"))] {
            if menu_row(ui, label, sort.1 == asc, p).clicked() {
                sort.1 = asc;
                ui.close();
            }
        }
    });
    rect
}

fn menu_row(ui: &mut Ui, label: &str, checked: bool, p: &Palette) -> egui::Response {
    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(row, 6.0, p.hover);
    }
    if checked {
        let r = Rect::from_center_size(pos2(row.min.x + 12.0, row.center().y), vec2(14.0, 14.0));
        icons::paint(ui.painter(), r, 12.0, Icon::Check, p.accent);
    }
    ui.painter().text(pos2(row.min.x + 26.0, row.center().y), Align2::LEFT_CENTER, label, style::body(), p.text);
    resp
}

/// Click, double-click, context menu: shared by all three views
fn entry_interactions(resp: &egui::Response, e: &Entry, b_picked: &mut Option<PathBuf>, navigate: &mut Option<PathBuf>, actions: &mut Vec<FileAction>) {
    if resp.double_clicked() {
        if e.is_dir {
            *navigate = Some(e.path.clone());
        } else {
            actions.push(FileAction::Open(e.path.clone()));
        }
    } else if resp.clicked() || resp.secondary_clicked() {
        *b_picked = Some(e.path.clone());
    }
    resp.context_menu(|ui| {
        if ui.button(if e.is_dir { t("打开", "Open") } else { t("用默认程序打开", "Open with default app") }).clicked() {
            if e.is_dir {
                *navigate = Some(e.path.clone());
            } else {
                actions.push(FileAction::Open(e.path.clone()));
            }
            ui.close();
        }
        let reveal = if cfg!(target_os = "macos") { t("在访达中显示", "Show in Finder") } else { t("在文件管理器中显示", "Show in file manager") };
        if ui.button(reveal).clicked() {
            actions.push(FileAction::Reveal(e.path.clone()));
            ui.close();
        }
        if ui.button(t("把路径敲进终端", "Type path into terminal")).clicked() {
            actions.push(FileAction::InsertPath(e.path.clone()));
            ui.close();
        }
        if e.is_dir && ui.button(t("终端 cd 到这里", "cd here in terminal")).clicked() {
            actions.push(FileAction::Cd(e.path.clone()));
            ui.close();
        }
        if ui.button(t("拷贝路径", "Copy path")).clicked() {
            ui.ctx().copy_text(e.path.display().to_string());
            ui.close();
        }
        if e.ext == "json" && ui.button(t("加入 JSON 监视", "Add to JSON watch")).clicked() {
            actions.push(FileAction::Watch(e.path.clone()));
            ui.close();
        }
    });
}

/// Which of the three non-name columns (modified, size, kind) fit: the name column must keep NAME_MIN;
/// when short of space, hide in order kind -> modified -> size. `avail` is the total width for the name column plus these three
pub(crate) fn visible_columns(avail: f32, col_w: [f32; 3]) -> [bool; 3] {
    let mut show = [true; 3];
    for drop in [2, 0, 1] {
        let used: f32 = (0..3).filter(|&i| show[i]).map(|i| col_w[i]).sum();
        if avail - used >= NAME_MIN {
            break;
        }
        show[drop] = false;
    }
    show
}

/// How wide a column must be to fit all of its content (and its header)
fn fit_width(ui: &Ui, col: usize, entries: &[Entry]) -> f32 {
    let key = [SortKey::Modified, SortKey::Size, SortKey::Kind][col];
    let measure = |s: String| ui.painter().layout_no_wrap(s, style::small(), Color32::WHITE).size().x;
    let head = measure(key.label().to_string()) + 20.0;
    let widest = entries
        .iter()
        .map(|e| match col {
            0 => e.modified.map(fmt_time).unwrap_or_default(),
            1 => if e.is_dir { "—".to_string() } else { fmt_size(e.size) },
            _ => e.kind_label(),
        })
        .collect::<HashSet<_>>()
        .into_iter()
        .map(measure)
        .fold(0.0, f32::max);
    // The size column is right-aligned with 10 of padding on the right
    (widest + if col == 1 { 16.0 } else { 10.0 }).max(head).clamp(COL_MIN, COL_MAX)
}

#[allow(clippy::too_many_arguments)]
fn list_view(
    ui: &mut Ui,
    b: &mut FileBrowser,
    icon_cache: &mut IconCache,
    p: &Palette,
    pane: PaneId,
    sort: &mut (SortKey, bool),
    col_w: &mut [f32; 3],
    actions: &mut Vec<FileAction>,
) {
    let full = ui.max_rect();
    let w = full.width();
    let name_x = full.min.x + 8.0;
    let cols_right = full.max.x - 8.0;
    // Hide columns when narrow; columns are laid out right to left, the name column takes the rest
    let show = visible_columns(cols_right - name_x - 6.0, *col_w);
    let mut right = cols_right;
    let mut col_x: [Option<f32>; 3] = [None; 3];
    for i in [2, 1, 0] {
        if show[i] {
            right -= col_w[i];
            col_x[i] = Some(right);
        }
    }
    let [time_x, size_x, kind_x] = col_x;
    let [time_w, size_w, kind_w] = *col_w;
    let name_end = right - 6.0;

    // Column headers: click to sort by this column, click again to flip direction
    let head = Rect::from_min_size(full.min, vec2(w, ROW_H));
    let cols: Vec<(SortKey, f32, f32)> = [
        Some((SortKey::Name, name_x, name_end)),
        time_x.map(|x| (SortKey::Modified, x, x + time_w)),
        size_x.map(|x| (SortKey::Size, x, x + size_w)),
        kind_x.map(|x| (SortKey::Kind, x, x + kind_w)),
    ]
    .into_iter()
    .flatten()
    .collect();
    for &(key, x0, x1) in &cols {
        let r = Rect::from_min_max(pos2(x0 - 4.0, head.min.y), pos2(x1 - 4.0, head.max.y));
        let resp = ui.interact(r, ui.id().with(("files-col", key as u8)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.hovered() {
            ui.painter().rect_filled(r, 4.0, p.hover);
        }
        let on = sort.0 == key;
        let color = if on { p.text } else { p.text3 };
        let galley = ui.painter().layout_no_wrap(key.label().to_string(), style::small(), color);
        let tw = galley.size().x;
        ui.painter().with_clip_rect(r).galley(pos2(x0, head.center().y - galley.size().y / 2.0), galley, color);
        if on {
            let a = Rect::from_center_size(pos2(x0 + tw + 8.0, head.center().y), vec2(10.0, 10.0));
            icons::paint(&ui.painter().with_clip_rect(r), a, 9.0, if sort.1 { Icon::ChevronUp } else { Icon::ChevronDown }, p.text2);
        }
        if resp.clicked() {
            *sort = if on { (key, !sort.1) } else { (key, key.default_ascending()) };
        }
    }

    // Dividers between columns: drag to resize the column to the right (the name column gives way), double-click to auto-fit to content.
    // Registered after the headers, so they sit on top of the headers' click areas
    let mut drag_line = None;
    for (i, x) in col_x.iter().enumerate() {
        let Some(x) = *x else { continue };
        let line_x = x - 4.0;
        let hit = Rect::from_min_max(pos2(line_x - DIVIDER_HIT, head.min.y), pos2(line_x + DIVIDER_HIT, head.max.y));
        let resp = ui.interact(hit, ui.id().with(("files-col-div", i)), Sense::click_and_drag());
        let active = resp.hovered() || resp.dragged();
        if active {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
        }
        let color = if active { alpha(p.accent, 0.8) } else { alpha(p.border, 0.9) };
        let (y0, y1) = if active { (head.min.y + 2.0, head.max.y - 2.0) } else { (head.min.y + 5.0, head.max.y - 5.0) };
        ui.painter().vline(line_x, y0..=y1, egui::Stroke::new(if active { 2.0 } else { 1.0 }, color));
        let col_right = x + col_w[i];
        if resp.double_clicked() {
            col_w[i] = fit_width(ui, i, &b.entries);
        } else if resp.dragged() {
            if let Some(px) = resp.interact_pointer_pos().map(|pos| pos.x) {
                // However much this column widens, the leftmost column shifts left by that much; the name column must keep NAME_MIN
                let slack = right - (name_x + 6.0 + NAME_MIN);
                let max_w = (col_w[i] + slack).clamp(COL_MIN, COL_MAX);
                col_w[i] = (col_right - (px + 4.0)).clamp(COL_MIN, max_w);
            }
            drag_line = Some(line_x);
        }
        resp.on_hover_text(t("拖动调整列宽,双击按内容自动调宽", "Drag to resize the column. Double-click to fit its contents"));
    }
    if let Some(x) = drag_line {
        ui.painter().vline(x, head.max.y..=full.max.y, egui::Stroke::new(1.0, alpha(p.accent, 0.5)));
    }
    ui.painter().hline(head.x_range(), head.max.y - 0.5, egui::Stroke::new(1.0, alpha(p.border, 0.6)));

    let rows_rect = Rect::from_min_max(pos2(full.min.x, head.max.y), full.max);
    let mut rows_ui = ui.new_child(egui::UiBuilder::new().max_rect(rows_rect).id_salt("files-rows"));
    rows_ui.set_clip_rect(rows_rect);
    let mut picked = b.picked.clone();
    let mut navigate = None;
    let entries = &b.entries;
    egui::ScrollArea::vertical().id_salt(("files-list-scroll", pane, b.selected.clone())).auto_shrink([false, false]).show_rows(
        &mut rows_ui,
        ROW_H,
        entries.len(),
        |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let w = ui.available_width();
            for e in &entries[range] {
                let (row, resp) = ui.allocate_exact_size(vec2(w, ROW_H), Sense::click());
                let row_inner = row.shrink2(vec2(4.0, 0.0));
                row_fill(ui, row_inner, picked.as_ref() == Some(&e.path), resp.hovered(), p);
                let cy = row.center().y;
                let icon = Rect::from_center_size(pos2(name_x + 7.0, cy), vec2(16.0, 16.0));
                icon_cache.paint(ui, icon, 16.0, IconKey::of(e), if e.is_dir { p.accent } else { p.text3 });
                let name_clip = Rect::from_min_max(pos2(name_x + 18.0, row.min.y), pos2(name_end, row.max.y)).intersect(ui.clip_rect());
                ui.painter().with_clip_rect(name_clip).text(pos2(name_x + 20.0, cy), Align2::LEFT_CENTER, &e.name, style::body(), p.text);
                // Columns can be dragged narrower than their content: each column is clipped to its own cell, leaving 6 on the right to separate it from the next
                let cell = |x: f32, w: f32| Rect::from_min_max(pos2(x, row.min.y), pos2(x + w - 6.0, row.max.y)).intersect(ui.clip_rect());
                if let Some(x) = time_x {
                    let s = e.modified.map(fmt_time).unwrap_or_default();
                    ui.painter().with_clip_rect(cell(x, time_w)).text(pos2(x, cy), Align2::LEFT_CENTER, s, style::small(), p.text3);
                }
                if let Some(x) = size_x {
                    let s = if e.is_dir { "—".to_string() } else { fmt_size(e.size) };
                    ui.painter().with_clip_rect(cell(x - 4.0, size_w)).text(pos2(x + size_w - 10.0, cy), Align2::RIGHT_CENTER, s, style::small(), p.text3);
                }
                if let Some(x) = kind_x {
                    let clip = Rect::from_min_max(pos2(x, row.min.y), pos2(x + kind_w, row.max.y)).intersect(ui.clip_rect());
                    ui.painter().with_clip_rect(clip).text(pos2(x, cy), Align2::LEFT_CENTER, e.kind_label(), style::small(), p.text3);
                }
                entry_interactions(&resp, e, &mut picked, &mut navigate, actions);
            }
        },
    );
    b.picked = picked;
    if let Some(dir) = navigate {
        b.reveal(&dir, false);
    }
}

fn icon_view(ui: &mut Ui, b: &mut FileBrowser, icon_cache: &mut IconCache, p: &Palette, pane: PaneId, actions: &mut Vec<FileAction>) {
    let full = ui.max_rect().shrink2(vec2(6.0, 4.0));
    let cols = ((full.width() / CELL.x).floor() as usize).max(1);
    let cell_w = full.width() / cols as f32;
    let rows = b.entries.len().div_ceil(cols);
    let mut picked = b.picked.clone();
    let mut navigate = None;
    let entries = &b.entries;
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(full).id_salt("files-icons"));
    egui::ScrollArea::vertical().id_salt(("files-icon-scroll", pane, b.selected.clone())).auto_shrink([false, false]).show_rows(
        &mut inner,
        CELL.y,
        rows,
        |ui, range| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            for r in range {
                ui.horizontal(|ui| {
                    for e in entries.iter().skip(r * cols).take(cols) {
                        let (cell, resp) = ui.allocate_exact_size(vec2(cell_w, CELL.y), Sense::click());
                        let card = cell.shrink(3.0);
                        row_fill(ui, card, picked.as_ref() == Some(&e.path), resp.hovered(), p);
                        let icon = Rect::from_center_size(pos2(cell.center().x, cell.min.y + 24.0), vec2(40.0, 40.0));
                        icon_cache.paint(ui, icon, 40.0, IconKey::of(e), if e.is_dir { p.accent } else { p.text3 });
                        let mut job = LayoutJob::single_section(e.name.clone(), TextFormat { font_id: style::small(), color: p.text, ..Default::default() });
                        job.wrap = TextWrapping { max_width: cell_w - 10.0, max_rows: 2, break_anywhere: true, overflow_character: Some('…') };
                        job.halign = egui::Align::Center;
                        let galley = ui.fonts_mut(|f| f.layout_job(job));
                        ui.painter().galley(pos2(cell.center().x, cell.min.y + 47.0), galley, p.text);
                        let resp = resp.on_hover_text(&e.name);
                        entry_interactions(&resp, e, &mut picked, &mut navigate, actions);
                    }
                });
            }
        },
    );
    b.picked = picked;
    if let Some(dir) = navigate {
        b.reveal(&dir, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool, size: u64, secs: u64) -> Entry {
        let path = PathBuf::from("/x").join(name);
        let ext = if is_dir { String::new() } else { path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default() };
        Entry { name: name.into(), path, is_dir, size, modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)), ext }
    }

    fn names(v: &[Entry]) -> Vec<&str> {
        v.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn folders_first_then_by_key() {
        let mut v = vec![
            entry("b.txt", false, 30, 3),
            entry("Zed", true, 0, 1),
            entry("a.rs", false, 10, 5),
            entry("apps", true, 0, 9),
            entry("C.md", false, 20, 1),
        ];
        sort_entries(&mut v, SortKey::Name, true);
        assert_eq!(names(&v), ["apps", "Zed", "a.rs", "b.txt", "C.md"]);
        sort_entries(&mut v, SortKey::Name, false);
        assert_eq!(names(&v), ["Zed", "apps", "C.md", "b.txt", "a.rs"]);
        sort_entries(&mut v, SortKey::Size, false);
        assert_eq!(names(&v)[2..], ["b.txt", "C.md", "a.rs"]);
        sort_entries(&mut v, SortKey::Modified, true);
        assert_eq!(names(&v), ["Zed", "apps", "C.md", "b.txt", "a.rs"]);
        sort_entries(&mut v, SortKey::Kind, true);
        assert_eq!(names(&v)[2..], ["C.md", "a.rs", "b.txt"]);
    }

    #[test]
    fn sizes_read_like_finder() {
        assert_eq!(fmt_size(999), "999 B");
        assert_eq!(fmt_size(1500), "1.5 KB");
        assert_eq!(fmt_size(25_000_000), "25 MB");
    }

    #[test]
    fn widths_leave_room_for_terminal() {
        assert_eq!(column_widths(2000.0, 220.0, 380.0), (220.0, 380.0));
        let (t, l) = column_widths(700.0, 220.0, 380.0);
        assert!((t + l + 2.0 * GAP + TERM_MIN - 700.0).abs() < 0.01);
        assert!(t < 220.0 && l < 380.0);
    }

    #[test]
    fn narrow_list_drops_kind_then_time_then_size() {
        let w = COL_DEFAULT;
        let all: f32 = w.iter().sum();
        assert_eq!(visible_columns(all + NAME_MIN, w), [true, true, true]);
        assert_eq!(visible_columns(all + NAME_MIN - 1.0, w), [true, true, false]);
        assert_eq!(visible_columns(w[1] + NAME_MIN + 1.0, w), [false, true, false]);
        assert_eq!(visible_columns(NAME_MIN - 1.0, w), [false, false, false]);
        // With the time column dragged wider, the kind column to its right is the first to give way in a narrow pane
        assert_eq!(visible_columns(300.0 + w[1] + w[2] + NAME_MIN, [300.0, w[1], w[2]]), [true, true, true]);
    }

    #[test]
    fn reveal_expands_only_the_path_and_lists_hidden_free() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for d in ["a/deep", "b", ".hidden"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("a/file.txt"), "hi").unwrap();
        std::fs::write(root.join(".dot"), "").unwrap();

        let mut b = FileBrowser::new(root.join("a"));
        b.root = root.clone(); // The temp dir isn't under home; root the tree at it to make assertions easy
        b.reveal(&root.join("a"), true);
        let rows: Vec<(String, usize)> = b.visible_rows().into_iter().map(|(p, d)| (file_name(&p), d)).collect();
        let root_name = file_name(&root);
        assert_eq!(rows, [(root_name, 0), ("a".into(), 1), ("deep".into(), 2), ("b".into(), 1)]);

        b.refresh(false);
        b.sort(SortKey::Name, true);
        assert_eq!(names(b.entries()), ["deep", "file.txt"]);

        b.select(&root);
        b.refresh(false);
        b.sort(SortKey::Name, true);
        assert_eq!(names(b.entries()), ["a", "b"], "隐藏文件不列");

        b.set_hidden(true);
        b.refresh(false);
        b.sort(SortKey::Name, true);
        assert_eq!(names(b.entries()), [".hidden", "a", "b", ".dot"], "打开开关后列出隐藏文件,文件夹仍在前");
    }
}
