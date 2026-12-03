//! Appends a pane's record to `~/.config/compassone/history/<dir>-<time>.log`.
//!
//! The source is the terminal grid, not the raw PTY stream: by the time a line enters the grid its escape sequences have taken effect, so a constantly redrawn TUI (claude's spinner,
//! re-rendered message blocks) lands as the line you last saw, not dozens of half-drawn versions. Only lines already scrolled off the top of the screen are written
//! (on-screen lines may still be redrawn); `finish()` writes the remaining on-screen lines at close.
//!
//! Writing incrementally (rather than dumping everything at the end) means the file still has the full session even after scrollback trims the oldest lines from memory.
//!
//! Positioning: alacritty doesn't report "how many lines have scrolled off in total". While history isn't full, the growth in history lines is the number of new lines (exact); once history is full and starts
//! rotating, or the line count shrinks (`clear`, reflow from a window width change), the last few lines written previously are searched for in history as an anchor.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermMode};

/// The anchor is the last few lines of history (longer is less likely to be mismatched by repeated lines)
const ANCHOR_LINES: usize = 8;

pub struct SessionLogger {
    dir: PathBuf,
    started_at: String,
    /// History line count at the end of the last write
    history_seen: usize,
    anchor: Vec<String>,
    file: Option<File>,
    open_failed: bool,
    /// Used to name the file when first created (panes all start in the home dir; by the time real output arrives they've usually cd'd into a project)
    pub current_directory: Option<PathBuf>,
    pub path: Option<PathBuf>,
}

impl SessionLogger {
    pub fn new(dir: PathBuf) -> SessionLogger {
        SessionLogger {
            dir,
            started_at: chrono::Local::now().format("%Y%m%d-%H%M%S").to_string(),
            history_seen: 0,
            anchor: Vec::new(),
            file: None,
            open_failed: false,
            current_directory: None,
            path: None,
        }
    }

    /// Write all lines that scrolled off the screen since last time
    pub fn flush<T>(&mut self, term: &Term<T>, scrollback_limit: usize) {
        self.append(term, scrollback_limit, false);
    }

    /// Final write: also write the on-screen lines, then close the file
    pub fn finish<T>(&mut self, term: &Term<T>, scrollback_limit: usize) {
        self.append(term, scrollback_limit, true);
        self.file = None;
    }

    fn append<T>(&mut self, term: &Term<T>, scrollback_limit: usize, including_screen: bool) {
        // The alternate screen (vim, less) has no history and its own numbering - recording it would only mix junk into the record
        if term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let grid = term.grid();
        let history = grid.history_size();
        let history_lines: Vec<String> =
            (0..history).map(|j| line_text(term, Line(j as i32 - history as i32))).collect();

        let mut text = String::new();
        let start = if history > self.history_seen && history < scrollback_limit {
            // Not full and growing: exact
            self.history_seen
        } else if history == self.history_seen && history < scrollback_limit {
            history
        } else {
            match find_anchor(&history_lines, &self.anchor) {
                Some(after) => after,
                None if history >= scrollback_limit && !self.anchor.is_empty() => {
                    text.push_str("\n[… lines dropped: scrollback limit reached …]\n");
                    0
                }
                // Anchor not found after clear/reflow: start from the top (with empty history, nothing is filled in)
                None => 0,
            }
        };

        let mut written: Vec<&String> = history_lines[start.min(history)..].iter().collect();
        let screen: Vec<String>;
        if including_screen {
            let mut rows: Vec<String> =
                (0..grid.screen_lines()).map(|i| line_text(term, Line(i as i32))).collect();
            while rows.last().is_some_and(|l| l.is_empty()) {
                rows.pop();
            }
            screen = rows;
            written.extend(screen.iter());
        }
        for line in &written {
            text.push_str(line);
            text.push('\n');
        }
        // Every line in history right now has been written, so the anchor is the end of history
        let tail = history_lines.len().saturating_sub(ANCHOR_LINES);
        self.anchor = history_lines[tail..].to_vec();
        self.history_seen = history;
        self.write(&text);
    }

    fn write(&mut self, text: &str) {
        if text.is_empty() || self.open_failed {
            return;
        }
        if self.file.is_none() {
            self.open();
        }
        if let Some(f) = &mut self.file {
            let _ = f.write_all(text.as_bytes());
        }
    }

    fn open(&mut self) {
        let path = self.dir.join(format!("{}-{}.log", folder_name(self.current_directory.as_deref()), self.started_at));
        let file = std::fs::create_dir_all(&self.dir)
            .and_then(|_| OpenOptions::new().create(true).append(true).open(&path));
        match file {
            Ok(f) => {
                self.file = Some(f);
                self.path = Some(path);
            }
            // Home dir read-only, no permission...: give up silently instead of reporting on every flush
            Err(_) => self.open_failed = true,
        }
    }
}

/// Find the anchor (the last few lines of the previous history end) in the history lines; returns the index of the first line after it.
/// Tries the full anchor first (taking the lowest match); if not found, the anchor's first part may have been rotated out,
/// so the remaining tail must be exactly at the very top of history.
fn find_anchor(lines: &[String], anchor: &[String]) -> Option<usize> {
    if anchor.is_empty() {
        return None;
    }
    if anchor.len() <= lines.len() {
        if let Some(i) = (0..=lines.len() - anchor.len()).rev().find(|&i| lines[i..i + anchor.len()] == *anchor) {
            return Some(i + anchor.len());
        }
    }
    (1..anchor.len())
        .rev()
        .filter(|&k| k <= lines.len())
        .find(|&k| lines[..k] == anchor[anchor.len() - k..])
}

/// Text of one grid line: wide-char spacer cells dropped, trailing whitespace trimmed
pub fn line_text<T>(term: &Term<T>, line: Line) -> String {
    let grid = term.grid();
    let row = &grid[line];
    let mut s = String::new();
    for col in 0..grid.columns() {
        let cell = &row[Column(col)];
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        s.push(cell.c);
        if let Some(extra) = cell.zerowidth() {
            s.extend(extra);
        }
    }
    s.truncate(s.trim_end().len());
    s
}

fn folder_name(dir: Option<&Path>) -> String {
    let name = dir
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "home".into());
    let name: String = name.chars().map(|c| if matches!(c, '/' | '\\' | ':') { '-' } else { c }).collect();
    if name.is_empty() { "root".into() } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::Processor;

    fn term(rows: usize, scrollback: usize) -> Term<VoidListener> {
        let config = Config { scrolling_history: scrollback, ..Config::default() };
        Term::new(config, &TermSize::new(20, rows), VoidListener)
    }

    fn feed(term: &mut Term<VoidListener>, p: &mut Processor, s: &str) {
        p.advance(term, s.replace('\n', "\r\n").as_bytes());
    }

    fn read(logger: &SessionLogger) -> String {
        std::fs::read_to_string(logger.path.as_ref().unwrap()).unwrap()
    }

    #[test]
    fn writes_scrolled_lines_once_then_screen_on_finish() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = term(3, 100);
        let mut p = Processor::new();
        let mut log = SessionLogger::new(dir.path().to_path_buf());
        log.current_directory = Some("/work/proj".into());

        feed(&mut t, &mut p, "a\nb\nc\nd\ne");
        log.flush(&t, 100);
        assert_eq!(read(&log), "a\nb\n");
        assert!(log.path.as_ref().unwrap().file_name().unwrap().to_string_lossy().starts_with("proj-"));

        log.flush(&t, 100); // no new lines
        feed(&mut t, &mut p, "\nf");
        log.flush(&t, 100);
        assert_eq!(read(&log), "a\nb\nc\n");

        log.finish(&t, 100);
        assert_eq!(read(&log), "a\nb\nc\nd\ne\nf\n");
    }

    #[test]
    fn follows_rotation_with_anchor_and_marks_drops() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = term(2, 3);
        let mut p = Processor::new();
        let mut log = SessionLogger::new(dir.path().to_path_buf());

        feed(&mut t, &mut p, "l1\nl2\nl3\nl4\nl5"); // history = l1 l2 l3 (full)
        log.flush(&t, 3);
        assert_eq!(read(&log), "l1\nl2\nl3\n");
        feed(&mut t, &mut p, "\nl6"); // history rotates to l2 l3 l4
        log.flush(&t, 3);
        assert_eq!(read(&log), "l1\nl2\nl3\nl4\n");
        feed(&mut t, &mut p, "\nx1\nx2\nx3\nx4\nx5"); // anchor pushed out of history
        log.flush(&t, 3);
        assert!(read(&log).contains("lines dropped"), "{}", read(&log));
    }

    #[test]
    fn wide_chars_have_no_placeholder_spaces() {
        let mut t = term(3, 10);
        let mut p = Processor::new();
        feed(&mut t, &mut p, "中文ok");
        assert_eq!(line_text(&t, Line(0)), "中文ok");
    }

    #[test]
    fn alt_screen_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let mut t = term(2, 10);
        let mut p = Processor::new();
        let mut log = SessionLogger::new(dir.path().to_path_buf());
        feed(&mut t, &mut p, "\x1b[?1049hvim\nstuff\nmore");
        log.finish(&t, 10);
        assert!(log.path.is_none());
    }
}
