//! Fonts: egui's bundled fonts have no CJK glyphs, and no symbols like ⌘⇧. At startup, assemble a set from system fonts:
//! - Terminal (Monospace): user-configured font-family -> SF Mono on macOS -> egui's bundled Hack
//! - UI (Proportional): SF Pro on macOS -> egui's bundled Ubuntu; plus Medium / Semibold weights
//! - Then, as fallbacks in order: CJK fonts, symbol fonts, egui's bundled emoji fonts
//!
//! Font files are tens of MB; after loading they are leaked as 'static, and multiple weights/families from the same file share the same bytes.
//! Only called once at startup, so the leak is bounded.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::epaint::text::{Fonts, TextOptions, VariationCoords};
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, FontTweak};

/// The two bold weights used by the UI (FontFamily::Name)
pub const MEDIUM: &str = "ui-medium";
pub const SEMIBOLD: &str = "ui-semibold";

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MEDIUM.into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// Common CJK font locations per platform (by priority). `.1` is the index of the bold weight inside the ttc (None if there isn't one)
const CJK_CANDIDATES: &[(&str, Option<u32>)] = &[
    // macOS
    ("/System/Library/Fonts/PingFang.ttc", None),
    ("/System/Library/Fonts/Hiragino Sans GB.ttc", Some(2)), // 0 = W3, 2 = W6 (1 and 3 are UI-only variants)
    ("/System/Library/Fonts/STHeiti Medium.ttc", None),
    ("/Library/Fonts/Arial Unicode.ttf", None),
    // Windows
    ("C:\\Windows\\Fonts\\msyh.ttc", None), // bold lives in a separate msyhbd.ttc
    ("C:\\Windows\\Fonts\\simhei.ttf", None),
    // Linux
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", None),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", None),
    ("/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc", None),
    ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", None),
    ("/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc", None),
];

/// Main UI font (variable font; weights come from the wght axis)
const UI_CANDIDATES: &[&str] = &["/System/Library/Fonts/SFNS.ttf"];
/// Main terminal font (when font-family isn't configured)
const MONO_CANDIDATES: &[&str] = &["/System/Library/Fonts/SFNSMono.ttf"];
/// Symbols like ⌘⇧⌥⏎✕
const SYMBOL_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/Apple Symbols.ttf",
    "C:\\Windows\\Fonts\\seguisym.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

/// Directories searched for the main monospace font
fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![];
    if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/System/Library/Fonts"));
        dirs.push(PathBuf::from("/Library/Fonts"));
        dirs.push(vg_core::paths::home_dir().join("Library/Fonts"));
    } else if cfg!(windows) {
        dirs.push(PathBuf::from("C:\\Windows\\Fonts"));
    } else {
        dirs.push(PathBuf::from("/usr/share/fonts"));
        dirs.push(vg_core::paths::home_dir().join(".local/share/fonts"));
    }
    dirs
}

fn read_static(path: &Path) -> Option<&'static [u8]> {
    std::fs::read(path).ok().map(|b| &*Box::leak(b.into_boxed_slice()))
}

fn first_static(paths: &[&str]) -> Option<&'static [u8]> {
    paths.iter().find_map(|p| read_static(Path::new(p)))
}

fn weight(data: &FontData, wght: f32) -> FontData {
    let tweak = FontTweak { coords: VariationCoords::new([(b"wght", wght)]), ..data.tweak.clone() };
    data.clone().tweak(tweak)
}

pub fn install(ctx: &egui::Context, font_family: &str) {
    ctx.set_fonts(definitions(font_family));
}

fn definitions(font_family: &str) -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let add = |defs: &mut FontDefinitions, name: &str, data: FontData| {
        defs.font_data.insert(name.into(), Arc::new(data));
    };

    // Main terminal font
    let user_mono = (!font_family.is_empty())
        .then(|| {
            let found = find_font_file(font_family).and_then(|p| read_static(&p));
            if found.is_none() {
                log::warn!("font-family `{font_family}` not found; using the default monospace font");
            }
            found
        })
        .flatten();
    if let Some(bytes) = user_mono.or_else(|| first_static(MONO_CANDIDATES)) {
        add(&mut defs, "mono", FontData::from_static(bytes));
        defs.families.entry(FontFamily::Monospace).or_default().insert(0, "mono".into());
    }

    // Main UI font + two weights. Without system fonts, both weights fall back to egui's bundled proportional font
    let base_proportional = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let ui = first_static(UI_CANDIDATES).map(FontData::from_static);
    for (family, wght) in [
        (FontFamily::Proportional, None),
        (FontFamily::Name(MEDIUM.into()), Some(510.0)),
        (FontFamily::Name(SEMIBOLD.into()), Some(590.0)),
    ] {
        let mut chain = base_proportional.clone();
        if let Some(ui) = &ui {
            let name = format!("ui-{}", wght.unwrap_or(400.0) as u32);
            add(&mut defs, &name, wght.map_or_else(|| ui.clone(), |w| weight(ui, w)));
            chain.insert(0, name);
        }
        defs.families.insert(family, chain);
    }

    // Fallbacks: CJK (bold weight used for Semibold) -> symbols. Inserted before egui's bundled emoji fonts,
    // otherwise ⌘, ✕ and the like would be grabbed first by mismatched same-codepoint glyphs in emoji-icon-font
    let families: Vec<FontFamily> = defs.families.keys().cloned().collect();
    let cjk = CJK_CANDIDATES.iter().find_map(|(p, bold)| read_static(Path::new(p)).map(|b| (b, *bold)));
    let symbols = first_static(SYMBOL_CANDIDATES);
    let mut cjk_names = vec![];
    for family in &families {
        let mut fallbacks = vec![];
        if let Some((bytes, bold)) = cjk {
            let mut data = FontData::from_static(bytes);
            if *family == FontFamily::Name(SEMIBOLD.into()) {
                if let Some(index) = bold {
                    data.index = index;
                }
            }
            // One per font family, because the baseline offset has to be measured against each family's main font (see cjk_baseline_shift)
            let name = format!("cjk-{}", family_key(family));
            add(&mut defs, &name, data);
            cjk_names.push((family.clone(), name.clone()));
            fallbacks.push(name);
        }
        if let Some(bytes) = symbols {
            add(&mut defs, "symbols", FontData::from_static(bytes));
            fallbacks.push("symbols".into());
        }
        let chain = defs.families.get_mut(family).unwrap();
        let at = chain.iter().position(|n| n.starts_with("NotoEmoji") || n.starts_with("emoji")).unwrap_or(chain.len());
        chain.splice(at..at, fallbacks);
    }
    if cjk.is_none() {
        log::warn!("no CJK font found; Chinese text will not render");
    }

    for (family, name) in cjk_names {
        let shift = cjk_baseline_shift(&defs, family);
        let data = defs.font_data[&name].as_ref().clone();
        let tweak = FontTweak { y_offset_factor: shift, ..data.tweak.clone() };
        add(&mut defs, &name, data.tweak(tweak));
    }
    defs
}

fn family_key(family: &FontFamily) -> String {
    match family {
        FontFamily::Monospace => "mono".into(),
        FontFamily::Proportional => "ui".into(),
        FontFamily::Name(n) => n.to_string(),
    }
}

/// egui positions glyphs using the fallback font's own metrics. CJK fonts have much larger line heights than Latin fonts, so the Chinese baseline
/// ends up noticeably higher than the English on the same line (Hiragino Sans GB with Hack is about 0.21em, which looks like half a line off).
/// Measure the baseline difference at a large size (as a fraction of the font size) and hand it to `FontTweak::y_offset_factor` to pull it back
fn cjk_baseline_shift(defs: &FontDefinitions, family: FontFamily) -> f32 {
    const SIZE: f32 = 100.0;
    let mut fonts = Fonts::new(TextOptions::default(), defs.clone());
    let mut view = fonts.with_pixels_per_point(1.0);
    let font = FontId::new(SIZE, family);
    let mut baseline = |c: char| {
        let galley = view.layout_no_wrap(c.to_string(), font.clone(), Color32::WHITE);
        galley.rows.first().and_then(|r| r.glyphs.first()).map(|g| g.pos.y)
    };
    match (baseline('M'), baseline('中')) {
        (Some(latin), Some(cjk)) => (latin - cjk) / SIZE,
        _ => 0.0,
    }
}

/// For the settings UI: whether this font name can be found (empty = default monospace font, always found)
pub fn font_available(family: &str) -> bool {
    family.trim().is_empty() || find_font_file(family.trim()).is_some()
}

/// Find a ttf/otf in the font directories whose file name contains family (ignoring case and spaces)
fn find_font_file(family: &str) -> Option<PathBuf> {
    let needle = family.to_lowercase().replace(' ', "");
    font_dirs().iter().find_map(|dir| search(dir, &needle, 3))
}

fn search(dir: &Path, needle: &str, depth: u8) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut subdirs = vec![];
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            subdirs.push(path);
            continue;
        }
        let name = path.file_name()?.to_string_lossy().to_lowercase().replace([' ', '-', '_'], "");
        let ext_ok = matches!(path.extension().and_then(|e| e.to_str()), Some("ttf" | "otf" | "TTF" | "OTF"));
        // Prefer Regular: skip names containing bold/italic
        if ext_ok && name.contains(needle) && !name.contains("bold") && !name.contains("italic") {
            return Some(path);
        }
    }
    if depth == 0 {
        return None;
    }
    subdirs.iter().find_map(|d| search(d, needle, depth - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chinese and English on the same line must sit on the same baseline (previously Chinese sat about 0.2em higher)
    #[test]
    fn cjk_sits_on_the_latin_baseline() {
        let ctx = egui::Context::default();
        install(&ctx, "");
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let families = [FontFamily::Monospace, FontFamily::Proportional, FontFamily::Name(SEMIBOLD.into())];
            for family in families {
                for size in [11.0, 14.0, 20.0, 32.0] {
                    let galley = ui.fonts_mut(|f| {
                        f.layout_no_wrap("中M".into(), FontId::new(size, family.clone()), Color32::WHITE)
                    });
                    let g = &galley.rows[0].glyphs;
                    if g[0].chr != '中' || g[1].chr != 'M' {
                        return; // not applicable on machines without a CJK font
                    }
                    // FontTweak only moves the drawn glyph (uv_rect), not pos, so compare the ink: centers aligned, nothing outside the line
                    let ink = |g: &egui::epaint::text::Glyph| {
                        let top = g.pos.y + g.uv_rect.offset.y;
                        (top, top + g.uv_rect.size.y)
                    };
                    let ((ct, cb), (lt, lb)) = (ink(&g[0]), ink(&g[1]));
                    let off = ((ct + cb) - (lt + lb)).abs() / 2.0;
                    // About 0.21em before the fix
                    assert!(off <= 0.1 * size, "{family:?} {size}pt: CJK ink center off by {off}px");
                    assert!(ct >= -1.0 && cb <= galley.rows[0].height() + 1.0, "{family:?} {size}pt: CJK ink outside the row");
                }
            }
        });
        out.textures_delta.clear(); // headless: no renderer consumes texture updates
    }
}
