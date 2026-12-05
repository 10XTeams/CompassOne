//! Terminal widget: draws alacritty's grid onto egui and turns keyboard / IME / scroll wheel / paste into PTY input.
//! Hold-space-to-talk is intercepted here too - space only has that meaning while the terminal has focus.
//! Cmd+hover underlines links, Cmd+click hands the address to the App to open (see links.rs).

use std::time::{Duration, Instant};

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::search::Match;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorShape};
use egui::{pos2, vec2, Color32, CursorIcon, Event, EventFilter, FontId, ImeEvent, Pos2, Rect, Sense, Stroke};

use vg_core::{Rgb, Theme};

use super::keys;
use super::links::LinkFinder;
use super::session::{GridSize, TerminalSession};
use crate::ptt::{PttAction, PushToTalk};

/// Per-terminal-pane input state kept across frames
#[derive(Default)]
pub struct InputState {
    pub ptt: PushToTalk,
    /// The IME is composing (pinyin not yet committed). During composition space belongs to the IME and must not be intercepted as push-to-talk
    pub preedit: String,
    /// How many keystrokes the user has sent to this pane (text, control keys, paste, IME commits). Voice undo uses it to tell
    /// "whether you typed anything after the commit": if you did, it can't blindly backspace
    pub typed_seq: u64,
    scroll_accum: f32,
    /// Mouse selection: currently drag-selecting / click count (1 single click, 2 double-click selects word, 3 triple-click selects line)
    selecting: bool,
    last_click: Option<(Instant, Pos2)>,
    click_count: u8,
    /// Auto-scroll when a drag selection goes past the top/bottom edge: accumulated fraction of a line
    drag_scroll: f32,
    /// Link detection (regex compiled once) and the link range under the pointer while Cmd+hovering (for the underline)
    links: LinkFinder,
    hovered_link: Option<Match>,
}

/// Multi-click detection: interval and distance
const MULTI_CLICK: Duration = Duration::from_millis(400);
const MULTI_CLICK_SLOP: f32 = 4.0;

pub struct ViewOptions<'a> {
    pub theme: &'a Theme,
    pub font_size: f32,
    pub hold: Duration,
    /// When false, the talk key is just an ordinary key (voice off / recognizing)
    pub ptt_enabled: bool,
    /// The talk key (space by default)
    pub ptt_key: egui::Key,
    /// This is the current pane, and keyboard focus should be on the terminal (no search box, rename box, etc. using the keyboard)
    pub grab_focus: bool,
}

pub struct ViewOutput {
    /// Push-to-talk action for the App to handle (start/stop recording)
    pub actions: Vec<PttAction>,
    /// The terminal widget holds keyboard focus this frame (otherwise focus is in a search box, rename box, a settings input, etc.)
    pub focused: bool,
    /// Clicked this frame: the App makes it the current pane
    pub clicked: bool,
    /// Cmd+clicked a link: the App opens it with the system default program
    pub open_url: Option<String>,
}

pub fn show(
    ui: &mut egui::Ui,
    session: &mut TerminalSession,
    state: &mut InputState,
    opts: &ViewOptions,
) -> ViewOutput {
    let font = FontId::monospace(opts.font_size);
    let (cw, ch) = ui
        .ctx()
        .fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));

    let rect = ui.available_rect_before_wrap();
    let id = ui.id().with("terminal");
    let response = ui.interact(rect, id, Sense::click());
    ui.allocate_rect(rect, Sense::hover());

    // A click takes focus; the current pane holds focus automatically when no other input box is using the keyboard.
    // Press counts (no need to wait for release): focus should arrive as a drag selection begins; contains_pointer accounts for occlusion by overlays above
    let under_pointer = response.contains_pointer();
    let clicked = under_pointer && ui.input(|i| i.pointer.primary_pressed());
    if clicked || (opts.grab_focus && !response.has_focus()) {
        response.request_focus();
    }
    let focused = response.has_focus();
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            id,
            EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
        )
    });

    session.resize(GridSize {
        cols: ((rect.width() / cw).floor() as u16).max(2),
        rows: ((rect.height() / ch).floor() as u16).max(1),
        cell_w: cw.round() as u16,
        cell_h: ch.round() as u16,
    });

    let open_url = handle_mouse(ui, session, state, rect, cw, ch, under_pointer);

    let mut actions = Vec::new();
    if focused {
        handle_input(ui, session, state, opts, rect, cw, ch, response.hovered(), &mut actions);
        // The IME candidate window follows the cursor. egui-winit tells the system `rect` rather than `cursor_rect` (it's designed for single-line inputs,
        // where the two are about the same size), and the system places the candidates along this rect's bottom edge. The terminal fills the whole pane, so passing
        // the whole area would push the candidates to the pane's bottom; hence both fields get the cell the cursor is in.
        let cursor = session.term.lock().grid().cursor.point;
        let cursor_rect = Rect::from_min_size(
            pos2(rect.min.x + cursor.column.0 as f32 * cw, rect.min.y + cursor.line.0 as f32 * ch),
            vec2(cw, ch),
        );
        ui.ctx().output_mut(|o| {
            o.ime = Some(egui::output::IMEOutput {
                purpose: egui::IMEPurpose::Terminal,
                rect: cursor_rect,
                cursor_rect,
                should_interrupt_composition: false,
            })
        });
    } else {
        // After losing focus we no longer get IME events, so the composition-end notice (commit / cancel) would land on another pane.
        // Keeping it would leave that pinyin drawn after the cursor forever, impossible to delete
        state.preedit.clear();
        // On losing focus, drop held keys; stop recording if it's in progress
        if state.ptt.cancel() == PttAction::StopRecording {
            actions.push(PttAction::StopRecording);
        }
    }
    // Same when the whole window loses focus (switching to another app): the system may silently drop the composition. If still composing, the next keypress brings a full Preedit
    if !ui.input(|i| i.focused) {
        state.preedit.clear();
    }

    draw(ui, session, state, opts, rect, &font, cw, ch, focused);
    ViewOutput { actions, clicked, open_url, focused }
}

/// Cmd+A: select all history and screen
pub fn select_all(session: &TerminalSession) {
    let mut term = session.term.lock();
    let (top, bottom) = (term.grid().topmost_line(), term.grid().bottommost_line());
    let last = term.grid().last_column();
    let mut sel = Selection::new(SelectionType::Lines, Point::new(top, Column(0)), Side::Left);
    sel.update(Point::new(bottom, last), Side::Right);
    term.selection = Some(sel);
}

#[allow(clippy::too_many_arguments)]
fn handle_input(
    ui: &mut egui::Ui,
    session: &mut TerminalSession,
    state: &mut InputState,
    opts: &ViewOptions,
    rect: Rect,
    cw: f32,
    ch: f32,
    hovered: bool,
    actions: &mut Vec<PttAction>,
) {
    let now = Instant::now();
    let mode = *session.term.lock().mode();
    let events = ui.input(|i| i.events.clone());

    for event in events {
        match event {
            Event::Key { key, pressed, repeat, modifiers, .. }
                if key == opts.ptt_key
                    && opts.ptt_enabled
                    && state.preedit.is_empty()
                    && !modifiers.ctrl
                    && !modifiers.alt
                    && !modifiers.mac_cmd =>
            {
                if pressed && !repeat {
                    state.ptt.key_down(now);
                } else if !pressed {
                    match state.ptt.key_up(now, opts.hold) {
                        // Tap: re-send the key's original keypress
                        PttAction::TypeSpace => {
                            if key == egui::Key::Space {
                                session.write(&b" "[..]);
                            } else if let Some(bytes) = keys::encode(key, modifiers, mode.contains(TermMode::APP_CURSOR)) {
                                session.write(bytes);
                            }
                        }
                        PttAction::None => {}
                        other => actions.push(other),
                    }
                }
            }
            // Space is handled by the key events above (re-sent on tap); drop it here to avoid duplicates
            Event::Text(t) if opts.ptt_enabled && opts.ptt_key == egui::Key::Space && t == " " && state.preedit.is_empty() => {}
            Event::Text(t) => {
                // While composing, keys all go to the IME and no plain text arrives; if some does, composition ended long ago and we just weren't told
                state.preedit.clear();
                let mut term = session.term.lock();
                term.scroll_display(Scroll::Bottom);
                term.selection = None;
                drop(term);
                state.typed_seq += 1;
                session.write(t.into_bytes());
            }
            Event::Key { key, pressed: true, modifiers, .. } => {
                if let Some(bytes) = keys::encode(key, modifiers, mode.contains(TermMode::APP_CURSOR)) {
                    session.term.lock().scroll_display(Scroll::Bottom);
                    state.typed_seq += 1;
                    session.write(bytes);
                }
            }
            Event::Ime(ImeEvent::Preedit { text, .. }) => state.preedit = text,
            Event::Ime(ImeEvent::Commit(text)) => {
                state.preedit.clear();
                state.typed_seq += 1;
                session.write(text.into_bytes());
            }
            Event::Paste(text) => {
                state.typed_seq += 1;
                session.paste(&text);
            }
            // macOS: Cmd+C copies the selection. Linux/Windows: egui turns Ctrl+C into a copy event too -
            // only with Shift (Ctrl+Shift+C) is it copy; otherwise in a terminal it should be an interrupt (^C)
            Event::Copy => {
                let shift = ui.input(|i| i.modifiers.shift);
                if cfg!(target_os = "macos") || shift {
                    copy_selection(ui, session);
                } else {
                    session.write(&b"\x03"[..]);
                }
            }
            Event::Cut if !cfg!(target_os = "macos") => session.write(&b"\x18"[..]),
            Event::MouseWheel { delta, unit, .. } if hovered => {
                let lines = match unit {
                    egui::MouseWheelUnit::Point => delta.y / ch,
                    egui::MouseWheelUnit::Line => delta.y,
                    egui::MouseWheelUnit::Page => delta.y * 20.0,
                };
                state.scroll_accum += lines;
                let whole = state.scroll_accum.trunc() as i32;
                if whole != 0 {
                    state.scroll_accum -= whole as f32;
                    let pos = ui.input(|i| i.pointer.hover_pos()).unwrap_or(rect.min);
                    let cell = (
                        ((pos.x - rect.min.x) / cw).max(0.0) as usize + 1,
                        ((pos.y - rect.min.y) / ch).max(0.0) as usize + 1,
                    );
                    scroll(session, mode, whole, cell);
                }
            }
            _ => {}
        }
    }

    match state.ptt.tick(now, opts.hold) {
        PttAction::None => {}
        a => actions.push(a),
    }
    if state.ptt.is_pending() {
        ui.ctx().request_repaint_after(Duration::from_millis(30));
    }
}

/// Screen coordinates -> grid coordinates (including scroll offset) and which half of the cell it falls in
fn grid_point(session: &TerminalSession, rect: Rect, cw: f32, ch: f32, pos: Pos2) -> (Point, Side) {
    let term = session.term.lock();
    let grid = term.grid();
    let x = ((pos.x - rect.min.x) / cw).max(0.0);
    let y = ((pos.y - rect.min.y) / ch).max(0.0);
    let col = (x.floor() as usize).min(grid.columns() - 1);
    let row = (y.floor() as usize).min(grid.screen_lines() - 1);
    let side = if x.fract() < 0.5 { Side::Left } else { Side::Right };
    let line = Line(row as i32 - grid.display_offset() as i32);
    (Point::new(line, Column(col)), side)
}

fn handle_mouse(
    ui: &egui::Ui,
    session: &TerminalSession,
    state: &mut InputState,
    rect: Rect,
    cw: f32,
    ch: f32,
    under_pointer: bool,
) -> Option<String> {
    let (pressed, down, released, pos, command) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.primary_released(),
            i.pointer.interact_pos(),
            i.modifiers.command,
        )
    });
    state.hovered_link = None;
    let pos = pos?;

    // Hovering with Cmd held (Ctrl on Linux/Windows): if a link is under the pointer, underline it and show the hand cursor; another click opens it.
    // Clicking something that isn't a link is handled as a plain click (starts a selection)
    if command && under_pointer && !state.selecting {
        let (point, _) = grid_point(session, rect, cw, ch, pos);
        let link = state.links.at(&session.term.lock(), point);
        if let Some(link) = link {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            state.hovered_link = Some(link.range);
            if pressed {
                return Some(link.uri);
            }
        }
    }

    if pressed && under_pointer {
        let now = Instant::now();
        let repeat = state.last_click.is_some_and(|(t, p)| {
            now.duration_since(t) < MULTI_CLICK && p.distance(pos) < MULTI_CLICK_SLOP
        });
        state.click_count = if repeat { state.click_count % 3 + 1 } else { 1 };
        state.last_click = Some((now, pos));
        let ty = match state.click_count {
            2 => SelectionType::Semantic,
            3 => SelectionType::Lines,
            _ => SelectionType::Simple,
        };
        let (point, side) = grid_point(session, rect, cw, ch, pos);
        session.term.lock().selection = Some(Selection::new(ty, point, side));
        state.selecting = true;
    } else if down && state.selecting {
        drag_autoscroll(ui, session, state, rect, ch, pos);
        let (point, side) = grid_point(session, rect, cw, ch, pos);
        if let Some(sel) = session.term.lock().selection.as_mut() {
            sel.update(point, side);
        }
    }
    if released && state.selecting {
        state.selecting = false;
        state.drag_scroll = 0.0;
        // Single click without dragging: clear the empty selection
        let mut term = session.term.lock();
        let was_click = term.selection.as_ref().is_some_and(|s| s.is_empty());
        if was_click {
            term.selection = None;
        }
        drop(term);
        // Single click on the command line being edited: move the cursor there (send the equivalent number of Left / Right). Only when the shell is at its prompt,
        // not scrolled, not on the alternate screen, and the click is on the cursor's own line; elsewhere a single click still just clears the selection
        if was_click && state.click_count == 1 && !command {
            if let Some(bytes) = click_to_move_cursor(session, rect, cw, ch, pos) {
                session.write(bytes);
            }
        }
    }
    None
}

/// When a drag selection goes past the terminal's top / bottom edge: scroll into history / back down; the farther from the edge, the faster,
/// and it keeps scrolling while the pointer stays still (repaint every frame), so content longer than a screen can be selected in one go.
/// The selection is stored in grid coordinates, so scrolling doesn't lose what's selected; the alternate screen has no history and doesn't scroll
fn drag_autoscroll(ui: &egui::Ui, session: &TerminalSession, state: &mut InputState, rect: Rect, ch: f32, pos: Pos2) {
    let over = if pos.y < rect.min.y {
        rect.min.y - pos.y // positive: scroll up (history)
    } else if pos.y > rect.max.y {
        rect.max.y - pos.y // negative: scroll down
    } else {
        state.drag_scroll = 0.0;
        return;
    };
    let mut term = session.term.lock();
    if term.mode().contains(TermMode::ALT_SCREEN) {
        return;
    }
    // Lines scrolled per second: about 8 right at the edge, 12 more per extra line-height of distance, capped at 300
    let dt = ui.input(|i| i.stable_dt).min(0.1);
    let speed = (8.0 + over.abs() / ch * 12.0).min(300.0);
    state.drag_scroll += speed * dt * over.signum();
    let whole = state.drag_scroll.trunc() as i32;
    if whole != 0 {
        state.drag_scroll -= whole as f32;
        term.scroll_display(Scroll::Delta(whole));
    }
    drop(term);
    ui.ctx().request_repaint();
}

/// Key bytes needed to move the cursor to the click point on the command line; None if the conditions aren't met
fn click_to_move_cursor(session: &TerminalSession, rect: Rect, cw: f32, ch: f32, pos: Pos2) -> Option<Vec<u8>> {
    if !session.shared.at_prompt() {
        return None;
    }
    let term = session.term.lock();
    let mode = *term.mode();
    if mode.contains(TermMode::ALT_SCREEN) || term.grid().display_offset() != 0 {
        return None;
    }
    let cursor = term.grid().cursor.point;
    let col_count = term.grid().columns();
    let row = ((pos.y - rect.min.y) / ch).floor() as i32;
    if row != cursor.line.0 {
        return None;
    }
    let col = (((pos.x - rect.min.x) / cw).floor().max(0.0) as usize).min(col_count.saturating_sub(1));
    // Can only move to where there is content: blank space past (and including) the end of line doesn't count
    let line = &term.grid()[cursor.line];
    let mut last = cursor.column.0;
    for c in (0..col_count).rev() {
        if line[Column(c)].c != ' ' {
            last = last.max(c + 1);
            break;
        }
    }
    let target = col.min(last);
    let delta = target as i32 - cursor.column.0 as i32;
    if delta == 0 {
        return None;
    }
    let key = if delta > 0 { egui::Key::ArrowRight } else { egui::Key::ArrowLeft };
    let step = keys::encode(key, egui::Modifiers::NONE, mode.contains(TermMode::APP_CURSOR))?;
    Some(step.repeat(delta.unsigned_abs() as usize))
}

fn copy_selection(ui: &egui::Ui, session: &TerminalSession) {
    if let Some(text) = session.term.lock().selection_to_string().filter(|t| !t.is_empty()) {
        ui.ctx().copy_text(text);
    }
}

/// `cell`: the cell under the pointer (1-based column, row), reported to programs that requested the mouse
fn scroll(session: &TerminalSession, mode: TermMode, lines: i32, cell: (usize, usize)) {
    if mode.intersects(TermMode::MOUSE_MODE) {
        // The program requested the mouse itself (codex, vim `mouse=a`, htop...): report the wheel as mouse events and let it scroll.
        // Otherwise the wheel would do nothing, since the alternate screen has no scrollback
        session.write(wheel_report(mode, lines > 0, cell).repeat(lines.unsigned_abs() as usize));
    } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
        // In full-screen programs (less/vim) the wheel becomes arrow keys
        let seq: &[u8] = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
            (true, true) => b"\x1bOA",
            (true, false) => b"\x1b[A",
            (false, true) => b"\x1bOB",
            (false, false) => b"\x1b[B",
        };
        session.write(seq.repeat(lines.unsigned_abs() as usize));
    } else {
        session.term.lock().scroll_display(Scroll::Delta(lines));
    }
}

/// Mouse report for one wheel notch: up = button 64, down = 65. SGR (1006) is `ESC [ < b ; x ; y M`,
/// otherwise the old X10 encoding (each value plus 32 as one byte, coordinates up to 223)
fn wheel_report(mode: TermMode, up: bool, (col, row): (usize, usize)) -> Vec<u8> {
    let button = if up { 64 } else { 65 };
    if mode.contains(TermMode::SGR_MOUSE) {
        format!("\x1b[<{button};{col};{row}M").into_bytes()
    } else {
        let byte = |v: usize| (32 + v).min(255) as u8;
        vec![0x1b, b'[', b'M', byte(button), byte(col), byte(row)]
    }
}

#[allow(clippy::too_many_arguments)]
fn draw(
    ui: &egui::Ui,
    session: &TerminalSession,
    state: &InputState,
    opts: &ViewOptions,
    rect: Rect,
    font: &FontId,
    cw: f32,
    ch: f32,
    focused: bool,
) {
    let theme = opts.theme;
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, c32(theme.background));

    let term = session.term.lock();
    let content = term.renderable_content();
    let offset = content.display_offset as i32;
    let colors = content.colors;
    let selection = content.selection;
    let hovered_link = state.hovered_link.as_ref();
    let cursor = content.cursor;
    let block_cursor = focused && !matches!(cursor.shape, CursorShape::Beam | CursorShape::Underline | CursorShape::Hidden);
    let mut cursor_glyph = None;
    let mut cursor_wide = false;

    for indexed in content.display_iter {
        let cell = &indexed.cell;
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        let line = indexed.point.line.0 + offset;
        let x = rect.min.x + indexed.point.column.0 as f32 * cw;
        let y = rect.min.y + line as f32 * ch;

        let mut fg = resolve(&cell.fg, colors, theme);
        let mut bg = resolve(&cell.bg, colors, theme);
        let selected = selection.is_some_and(|s| s.contains(indexed.point));
        if cell.flags.contains(Flags::INVERSE) != selected {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.flags.contains(Flags::DIM) {
            fg = dim(fg);
        }
        let width = if cell.flags.contains(Flags::WIDE_CHAR) { 2.0 * cw } else { cw };
        let cell_rect = Rect::from_min_size(pos2(x, y), vec2(width, ch));

        if bg != theme.background {
            painter.rect_filled(cell_rect, 0.0, c32(bg));
        }
        let at_cursor = block_cursor && indexed.point == cursor.point;
        if at_cursor {
            cursor_wide = cell.flags.contains(Flags::WIDE_CHAR);
        }
        if cell.c != ' ' && cell.c != '\t' && !cell.flags.contains(Flags::HIDDEN) {
            // The glyph under the cursor is drawn after the cursor (inverted), otherwise the cursor would cover it
            let color = if at_cursor { c32(theme.background) } else { c32(fg) };
            let galley = painter.layout_no_wrap(cell.c.to_string(), font.clone(), color);
            // CJK glyphs are narrower than two cells: center them in the two cells so spacing is even (left-aligned leaves a gap after each character)
            let dx = if cell.flags.contains(Flags::WIDE_CHAR) { ((width - galley.size().x) / 2.0).max(0.0) } else { 0.0 };
            if at_cursor {
                cursor_glyph = Some((pos2(x + dx, y), galley));
            } else {
                painter.galley(pos2(x + dx, y), galley, color);
            }
        }
        let in_link = hovered_link.is_some_and(|r| r.contains(&indexed.point));
        if cell.flags.intersects(Flags::ALL_UNDERLINES) || in_link {
            let uy = y + ch - 1.0;
            painter.line_segment([pos2(x, uy), pos2(x + width, uy)], Stroke::new(1.0, c32(fg)));
        }
        if cell.flags.contains(Flags::STRIKEOUT) {
            let sy = y + ch / 2.0;
            painter.line_segment([pos2(x, sy), pos2(x + width, sy)], Stroke::new(1.0, c32(fg)));
        }
    }

    // Cursor
    let cy = cursor.point.line.0 + offset;
    if cursor.shape != CursorShape::Hidden && cy >= 0 {
        let pos = pos2(rect.min.x + cursor.point.column.0 as f32 * cw, rect.min.y + cy as f32 * ch);
        let color = c32(theme.cursor);
        let block = Rect::from_min_size(pos, vec2(if cursor_wide { 2.0 * cw } else { cw }, ch));
        let _ = match (focused, cursor.shape) {
            (true, CursorShape::Beam) => {
                painter.rect_filled(Rect::from_min_size(pos, vec2(2.0, ch)), 0.0, color)
            }
            (true, CursorShape::Underline) => painter.rect_filled(
                Rect::from_min_size(pos2(pos.x, pos.y + ch - 2.0), vec2(cw, 2.0)),
                0.0,
                color,
            ),
            (true, _) => {
                let idx = painter.rect_filled(block, 1.5, color);
                if let Some((at, galley)) = cursor_glyph {
                    painter.galley(at, galley, c32(theme.background));
                }
                idx
            }
            (false, _) => {
                painter.rect_stroke(block, 1.5, Stroke::new(1.0, color.gamma_multiply(0.7)), egui::StrokeKind::Inside)
            }
        };

        // Pinyin being composed by the IME, drawn at the cursor with an underline
        if !state.preedit.is_empty() {
            let galley = painter.layout_no_wrap(state.preedit.clone(), font.clone(), c32(theme.foreground));
            let r = Rect::from_min_size(pos, galley.size());
            painter.rect_filled(r, 0.0, c32(theme.background));
            painter.galley(pos, galley, c32(theme.foreground));
            painter.line_segment(
                [pos2(r.min.x, r.max.y - 1.0), pos2(r.max.x, r.max.y - 1.0)],
                Stroke::new(1.0, c32(theme.foreground)),
            );
        }
    }
}

fn c32(c: Rgb) -> Color32 {
    Color32::from_rgb(c.0, c.1, c.2)
}

fn dim(c: Rgb) -> Rgb {
    Rgb((c.0 as f32 * 0.66) as u8, (c.1 as f32 * 0.66) as u8, (c.2 as f32 * 0.66) as u8)
}

fn resolve(color: &AnsiColor, colors: &Colors, theme: &Theme) -> Rgb {
    let index = match color {
        AnsiColor::Spec(rgb) => return Rgb(rgb.r, rgb.g, rgb.b),
        AnsiColor::Named(n) => *n as usize,
        AnsiColor::Indexed(i) => *i as usize,
    };
    match colors[index] {
        Some(rgb) => Rgb(rgb.r, rgb.g, rgb.b),
        None => resolve_index(theme, index),
    }
}

/// Color index (matching alacritty's NamedColor numbering) -> theme color
pub fn resolve_index(theme: &Theme, index: usize) -> Rgb {
    match index {
        0..=15 => theme.ansi[index],
        // 6x6x6 color cube
        16..=231 => {
            let i = index - 16;
            let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
            Rgb(level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        // 24-step grayscale
        232..=255 => {
            let v = (8 + (index - 232) * 10) as u8;
            Rgb(v, v, v)
        }
        256 | 267 => theme.foreground,
        257 => theme.background,
        258 => theme.cursor,
        259..=266 => dim(theme.ansi[index - 259]),
        268 => dim(theme.foreground),
        _ => theme.foreground,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// When a program requested the mouse (codex on the alternate screen + 1000/1002/1003/1006), the wheel must be encoded as mouse reports
    #[test]
    fn wheel_reports_to_mouse_apps() {
        let sgr = TermMode::ALT_SCREEN | TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE;
        assert_eq!(wheel_report(sgr, true, (5, 3)), b"\x1b[<64;5;3M");
        assert_eq!(wheel_report(sgr, false, (1, 1)), b"\x1b[<65;1;1M");
        let x10 = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(wheel_report(x10, true, (1, 2)), vec![0x1b, b'[', b'M', 96, 33, 34]);
        assert_eq!(wheel_report(x10, false, (500, 2))[4], 255);
    }

    #[test]
    fn resolves_palette() {
        let t = Theme::DARK;
        assert_eq!(resolve_index(&t, 1), t.ansi[1]);
        assert_eq!(resolve_index(&t, 16), Rgb(0, 0, 0));
        assert_eq!(resolve_index(&t, 231), Rgb(255, 255, 255));
        assert_eq!(resolve_index(&t, 232), Rgb(8, 8, 8));
        assert_eq!(resolve_index(&t, 257), t.background);
    }
}

/// The visible screen of a pane for the client-mode mirror: colors resolved with the server's theme, runs of equal style.
/// Always the live bottom of the terminal (the client doesn't follow the server's scrollback position)
pub fn link_screen(term: &alacritty_terminal::Term<super::session::EventProxy>, theme: &Theme, title: &str) -> vg_link::proto::Screen {
    use vg_link::proto::{Run, Screen};
    let content = term.renderable_content();
    let colors = content.colors;
    let rows = term.screen_lines();
    let cols = term.columns();
    let rgb = |c: Rgb| [c.0, c.1, c.2];
    let mut lines: Vec<Vec<Run>> = vec![Vec::new(); rows];
    let grid = term.grid();
    for row in 0..rows {
        let line = &grid[Line(row as i32)];
        let out = &mut lines[row];
        for col in 0..cols {
            let cell = &line[Column(col)];
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let mut fg = resolve(&cell.fg, colors, theme);
            let mut bg = resolve(&cell.bg, colors, theme);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = dim(fg);
            }
            let mut flags = 0;
            if cell.flags.contains(Flags::WIDE_CHAR) {
                flags |= Run::WIDE;
            }
            if cell.flags.intersects(Flags::ALL_UNDERLINES) {
                flags |= Run::UNDERLINE;
            }
            if cell.flags.contains(Flags::STRIKEOUT) {
                flags |= Run::STRIKE;
            }
            if cell.flags.contains(Flags::BOLD) {
                flags |= Run::BOLD;
            }
            let c = if cell.flags.contains(Flags::HIDDEN) || cell.c == '\t' { ' ' } else { cell.c };
            let (fg, bg) = (rgb(fg), rgb(bg));
            match out.last_mut() {
                // Continue the run when the style matches and the cells are contiguous
                Some(r) if r.fg == fg && r.bg == bg && r.flags == flags && {
                    let width = if flags & Run::WIDE != 0 { 2 } else { 1 };
                    r.col as usize + r.text.chars().count() * width == col
                } => r.text.push(c),
                _ => out.push(Run { col: col as u16, text: c.to_string(), fg, bg, flags }),
            }
        }
        // Trailing blanks on the default background carry nothing
        let theme_bg = rgb(theme.background);
        while let Some(r) = out.last_mut() {
            if r.bg != theme_bg || r.flags & (Run::UNDERLINE | Run::STRIKE) != 0 {
                break;
            }
            let trimmed = r.text.trim_end_matches(' ').len();
            if trimmed == 0 {
                out.pop();
            } else {
                r.text.truncate(trimmed);
                break;
            }
        }
    }
    let cursor = content.cursor;
    let cursor = (cursor.shape != CursorShape::Hidden && cursor.point.line.0 >= 0)
        .then_some((cursor.point.column.0 as u16, cursor.point.line.0 as u16));
    Screen {
        cols: cols as u16,
        rows: rows as u16,
        fg: rgb(theme.foreground),
        bg: rgb(theme.background),
        cursor_color: rgb(theme.cursor),
        cursor,
        lines,
        title: title.to_string(),
        app_cursor: term.mode().contains(TermMode::APP_CURSOR),
    }
}
