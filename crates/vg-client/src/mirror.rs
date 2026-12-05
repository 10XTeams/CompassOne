//! Draws the server pane's screen and turns keys typed here into terminal input for it.

use egui::{pos2, vec2, Color32, Event, EventFilter, FontId, Rect, Sense, Stroke};
use vg_link::client::Session;
use vg_link::proto::{Run, Screen};

/// Largest font size; the mirror shrinks to fit the window (the grid size is the server pane's)
const MAX_FONT: f32 = 15.0;
const MIN_FONT: f32 = 7.0;

fn c32(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Returns true while it holds keyboard focus. `input`: false while a dialog owns the keyboard (an approval's Enter must not reach the pane)
pub fn show(ui: &mut egui::Ui, screen: &Screen, session: &Session, input: bool) -> bool {
    let avail = ui.available_size();
    let cols = screen.cols.max(1) as f32;
    let rows = screen.rows.max(1) as f32;
    // Monospace advance and line height scale linearly with the font size: measure once at MAX_FONT
    let probe = FontId::monospace(MAX_FONT);
    let (cw0, ch0) = ui.fonts_mut(|f| (f.glyph_width(&probe, 'M'), f.row_height(&probe)));
    let scale = (avail.x / (cols * cw0)).min(avail.y / (rows * ch0)).min(1.0);
    let size = (MAX_FONT * scale).max(MIN_FONT);
    let font = FontId::monospace(size);
    let (cw, ch) = ui.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));

    let (rect, resp) = ui.allocate_exact_size(vec2(cols * cw, rows * ch), Sense::click());
    let id = resp.id;
    if resp.clicked() {
        resp.request_focus();
    }
    let focused = resp.has_focus();
    if focused {
        // Tab, arrows and Esc belong to the terminal, not to egui's focus navigation
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true })
        });
        if input {
            handle_input(ui, screen, session);
        }
    }

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, c32(screen.bg));
    for (row, runs) in screen.lines.iter().enumerate() {
        let y = rect.min.y + row as f32 * ch;
        for run in runs {
            let wide = run.flags & Run::WIDE != 0;
            let step = if wide { 2.0 * cw } else { cw };
            let x0 = rect.min.x + run.col as f32 * cw;
            let n = run.text.chars().count() as f32;
            let run_rect = Rect::from_min_size(pos2(x0, y), vec2(n * step, ch));
            if run.bg != screen.bg {
                painter.rect_filled(run_rect, 0.0, c32(run.bg));
            }
            let fg = c32(run.fg);
            // ASCII runs lay out as one galley (monospace keeps the grid); anything else per character so CJK / symbols stay on their cells
            if !wide && run.text.is_ascii() {
                painter.text(pos2(x0, y), egui::Align2::LEFT_TOP, &run.text, font.clone(), fg);
            } else {
                for (i, c) in run.text.chars().enumerate() {
                    if c == ' ' {
                        continue;
                    }
                    let x = x0 + i as f32 * step;
                    let galley = painter.layout_no_wrap(c.to_string(), font.clone(), fg);
                    let dx = ((step - galley.size().x) / 2.0).max(0.0);
                    painter.galley(pos2(x + if wide { dx } else { 0.0 }, y), galley, fg);
                }
            }
            if run.flags & Run::UNDERLINE != 0 {
                painter.hline(run_rect.x_range(), y + ch - 1.0, Stroke::new(1.0, fg));
            }
            if run.flags & Run::STRIKE != 0 {
                painter.hline(run_rect.x_range(), y + ch / 2.0, Stroke::new(1.0, fg));
            }
        }
    }
    if let Some((col, row)) = screen.cursor {
        let r = Rect::from_min_size(pos2(rect.min.x + col as f32 * cw, rect.min.y + row as f32 * ch), vec2(cw, ch));
        let color = c32(screen.cursor_color);
        if focused {
            painter.rect_filled(r, 1.5, color.gamma_multiply(0.6));
        } else {
            painter.rect_stroke(r, 1.5, Stroke::new(1.0, color.gamma_multiply(0.7)), egui::StrokeKind::Inside);
        }
    }
    focused
}

fn handle_input(ui: &egui::Ui, screen: &Screen, session: &Session) {
    let events = ui.input(|i| i.events.clone());
    for event in events {
        match event {
            Event::Text(t) => {
                session.send_input(&t);
            }
            Event::Key { key, pressed: true, modifiers, .. } => {
                if let Some(bytes) = vg_link::keys::encode(key, modifiers, screen.app_cursor) {
                    session.send_input(&String::from_utf8_lossy(&bytes));
                }
            }
            Event::Ime(egui::ImeEvent::Commit(text)) => {
                session.send_input(&text);
            }
            Event::Paste(text) => {
                session.send_paste(&text);
            }
            // Windows / Linux: egui turns Ctrl+C into Copy; in a terminal that's an interrupt (Ctrl+Shift+C would copy, but there's no selection here)
            Event::Copy if !cfg!(target_os = "macos") => {
                session.send_input("\x03");
            }
            Event::Cut if !cfg!(target_os = "macos") => {
                session.send_input("\x18");
            }
            _ => {}
        }
    }
}
