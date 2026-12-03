//! Links: holding ⌘ while hovering detects the URL under the pointer; ⌘+click hands it to the system to open.
//! Two sources: hyperlinks marked by programs with OSC 8 (`ls --hyperlink`, gh, etc.), and `https://…` matched by regex in the screen text.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point};
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};
use alacritty_terminal::term::Term;

/// Schemes that may be opened as links. The regex only recognizes these; URIs from OSC 8 must also be one of these to be opened
const SCHEMES: &[&str] = &["https://", "http://", "file://", "ftp://", "git://", "ssh://", "mailto:"];

/// Scheme prefix, then consume until whitespace / control characters / quotes, brackets and other characters clearly not part of a URL
const URL_REGEX: &str =
    r#"(https?://|file://|ftp://|git://|ssh://|mailto:)[^\x00-\x1f\x7f-\x9f<>"\s{}|^⟨⟩`\\]+"#;

/// A detected link: the cell range it covers (for underlining) and the address to open
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub range: Match,
    pub uri: String,
}

pub struct LinkFinder {
    regex: RegexSearch,
}

impl Default for LinkFinder {
    fn default() -> Self {
        Self { regex: RegexSearch::new(URL_REGEX).expect("built-in url regex compiles") }
    }
}

impl LinkFinder {
    /// The link at the cell under the pointer (None if there isn't one)
    pub fn at<T>(&mut self, term: &Term<T>, point: Point) -> Option<Link> {
        osc8_at(term, point).or_else(|| self.regex_at(term, point))
    }

    /// Match only within the currently visible screen: good enough, and cheap enough to run every frame
    fn regex_at<T>(&mut self, term: &Term<T>, point: Point) -> Option<Link> {
        let start = Point::new(Line(-(term.grid().display_offset() as i32)), Column(0));
        let end = Point::new(Line(start.line.0 + term.bottommost_line().0), term.last_column());
        let m = RegexIter::new(start, end, Direction::Right, term, &mut self.regex)
            .take_while(|m| *m.start() <= point)
            .find(|m| m.contains(&point))?;
        let text = term.bounds_to_string(*m.start(), *m.end());
        let uri = trim_trailing(&text);
        let cut = text.chars().count() - uri.chars().count();
        let end = m.end().sub(term, Boundary::Grid, cut);
        Some(Link { range: *m.start()..=end, uri: uri.to_string() })
    }
}

/// OSC 8 hyperlink: expand from the cell under the pointer in both directions to the bounds of the same link
fn osc8_at<T>(term: &Term<T>, point: Point) -> Option<Link> {
    let grid = term.grid();
    let link = grid[point].hyperlink()?;
    let same = |p: Point| grid[p].hyperlink().as_ref() == Some(&link);
    let mut start = point;
    loop {
        let prev = start.sub(term, Boundary::Grid, 1);
        if prev == start || !same(prev) {
            break;
        }
        start = prev;
    }
    let mut end = point;
    loop {
        let next = end.add(term, Boundary::Grid, 1);
        if next == end || !same(next) {
            break;
        }
        end = next;
    }
    Some(Link { range: start..=end, uri: link.uri().to_string() })
}

/// Sentence-ending punctuation is usually not part of the link: `see https://a.b/c.` or `(https://a.b/c)`.
/// A closing paren is stripped only when there's no matching opening paren -- Wikipedia-style `…/Foo_(bar)` is a valid link
pub fn trim_trailing(text: &str) -> &str {
    let mut s = text;
    loop {
        let Some(last) = s.chars().last() else { return s };
        let drop = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' => true,
            ')' => s.matches('(').count() < s.matches(')').count(),
            ']' => s.matches('[').count() < s.matches(']').count(),
            _ => false,
        };
        if !drop {
            return s;
        }
        s = &s[..s.len() - last.len_utf8()];
    }
}

/// Open with the system default app. Schemes not on the allowlist (OSC 8 can carry anything) aren't opened
pub fn open(uri: &str) {
    if !SCHEMES.iter().any(|s| uri.starts_with(s)) {
        log::warn!("refusing to open link with unknown scheme: {uri}");
        return;
    }
    let result = if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(uri).spawn()
    } else if cfg!(windows) {
        std::process::Command::new("cmd").args(["/C", "start", "", uri]).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(uri).spawn()
    };
    match result {
        Ok(_) => log::info!("opened link {uri}"),
        Err(e) => log::warn!("failed to open link {uri}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_sentence_punctuation_but_keeps_balanced_brackets() {
        assert_eq!(trim_trailing("https://a.b/c."), "https://a.b/c");
        assert_eq!(trim_trailing("https://a.b/c),"), "https://a.b/c");
        assert_eq!(trim_trailing("https://a.b/Foo_(bar)"), "https://a.b/Foo_(bar)");
        assert_eq!(trim_trailing("https://a.b/c?x=1"), "https://a.b/c?x=1");
        assert_eq!(trim_trailing(""), "");
    }

    #[test]
    fn url_regex_compiles() {
        let _ = LinkFinder::default();
    }
}
