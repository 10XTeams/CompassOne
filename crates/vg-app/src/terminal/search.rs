//! ⌘F: search the scrollback (Enter for next, ⇧Enter for previous). Literal text search; case-insensitive when all lowercase.
//! The match is marked with the selection and scrolled into view, so ⌘C copies it directly.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Boundary, Direction, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::search::{Match, RegexSearch};

use super::session::TerminalSession;

#[derive(Default)]
pub struct SearchState {
    pub query: String,
    last: Option<Match>,
    compiled_for: String,
    regex: Option<RegexSearch>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SearchResult {
    Found,
    NotFound,
    Empty,
}

impl SearchState {
    /// When the query changes, start over from the top (bottom)
    pub fn reset(&mut self) {
        self.last = None;
    }

    /// `forward`: down (Enter) or up (⇧Enter). The first search goes upward from the newest output -- what you're after is most likely what you just saw
    pub fn step(&mut self, session: &TerminalSession, forward: bool) -> SearchResult {
        if self.query.is_empty() {
            return SearchResult::Empty;
        }
        if self.compiled_for != self.query || self.regex.is_none() {
            self.regex = RegexSearch::new(&escape(&self.query)).ok();
            self.compiled_for = self.query.clone();
            self.last = None;
        }
        let Some(regex) = self.regex.as_mut() else { return SearchResult::NotFound };

        let mut term = session.term.lock();
        let (direction, origin, side) = match (&self.last, forward) {
            (Some(m), true) => (Direction::Right, *m.end(), Side::Right),
            (Some(m), false) => (Direction::Left, *m.start(), Side::Left),
            // First time: upward from the very bottom of the screen
            (None, _) => (
                Direction::Left,
                Point::new(term.grid().bottommost_line(), term.grid().last_column()),
                Side::Right,
            ),
        };
        let found = term.search_next(regex, origin, direction, side, None);
        // Starting from the current match, search_next may return the same match again: step once more
        let found = match (found, &self.last) {
            (Some(m), Some(last)) if m == *last => {
                let next_origin = if forward { *m.end() } else { *m.start() };
                let next_origin = if forward {
                    next_origin.add(&*term, Boundary::Grid, 1)
                } else {
                    next_origin.sub(&*term, Boundary::Grid, 1)
                };
                term.search_next(regex, next_origin, direction, side, None)
            }
            (m, _) => m,
        };
        let Some(m) = found else {
            return SearchResult::NotFound;
        };
        let mut sel = Selection::new(SelectionType::Simple, *m.start(), Side::Left);
        sel.update(*m.end(), Side::Right);
        term.selection = Some(sel);
        term.scroll_to_point(*m.start());
        self.last = Some(m);
        SearchResult::Found
    }
}

/// Treats user input as literal text: escapes regex metacharacters
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_metacharacters() {
        assert_eq!(escape("a.b*(c)"), r"a\.b\*\(c\)");
        assert_eq!(escape("中文"), "中文");
    }
}
