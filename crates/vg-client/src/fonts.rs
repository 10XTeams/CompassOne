//! egui's bundled fonts have no Chinese: add a system CJK font as a fallback for both families.

use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};

const CJK_CANDIDATES: &[&str] = &[
    "C:\\Windows\\Fonts\\msyh.ttc",
    "C:\\Windows\\Fonts\\msyh.ttf",
    "C:\\Windows\\Fonts\\simhei.ttf",
    "C:\\Windows\\Fonts\\simsun.ttc",
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/System/Library/Fonts/STHeiti Medium.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
];

/// Box drawing and symbols that agents' TUIs use (⎿ ⏺ ✻ …)
const SYMBOL_CANDIDATES: &[&str] = &["C:\\Windows\\Fonts\\seguisym.ttf", "/System/Library/Fonts/Apple Symbols.ttf", "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"];

const MONO_CANDIDATES: &[&str] = &["C:\\Windows\\Fonts\\consola.ttf", "/System/Library/Fonts/SFNSMono.ttf", "/System/Library/Fonts/Menlo.ttc"];

pub fn install(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    if let Some(bytes) = MONO_CANDIDATES.iter().find_map(|p| std::fs::read(p).ok()) {
        defs.font_data.insert("mono".into(), Arc::new(FontData::from_owned(bytes)));
        defs.families.entry(FontFamily::Monospace).or_default().insert(0, "mono".into());
    }
    if let Some(bytes) = CJK_CANDIDATES.iter().find_map(|p| std::fs::read(p).ok()) {
        defs.font_data.insert("cjk".into(), Arc::new(FontData::from_owned(bytes)));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let chain = defs.families.entry(family).or_default();
            // Before egui's emoji fonts, after the main font
            let at = chain.iter().position(|n| n.starts_with("NotoEmoji") || n.starts_with("emoji")).unwrap_or(chain.len());
            chain.insert(at, "cjk".into());
        }
    } else {
        log::warn!("no CJK font found; Chinese text will not render");
    }
    if let Some(bytes) = SYMBOL_CANDIDATES.iter().find_map(|p| std::fs::read(p).ok()) {
        defs.font_data.insert("symbols".into(), Arc::new(FontData::from_owned(bytes)));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let chain = defs.families.entry(family).or_default();
            let at = chain.iter().position(|n| n.starts_with("NotoEmoji") || n.starts_with("emoji")).unwrap_or(chain.len());
            chain.insert(at, "symbols".into());
        }
    }
    ctx.set_fonts(defs);
}
