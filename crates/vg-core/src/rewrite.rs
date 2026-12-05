//! Text rewriting of transcription results: personal dictionary replacement, and turning spoken symbol names into symbols.
//!
//! - **Personal dictionary** (`voice-replace = misheard => wanted`): Whisper keeps mishearing project and tool names as
//!   homophones; a user-maintained table is the most direct fix. Longer patterns first, matched verbatim (no case folding, to avoid collateral hits).
//! - **Spoken symbols** (`voice-spoken-symbols`): when dictating shell commands, 「cargo 点 toml」 「横杠 v」
//!   「src 斜杠 main」 should become `cargo.toml` `-v` `src/main`. But words like 「点」 「杠」 are too common in Chinese sentences
//!   (「帮我点一下」), so a symbol word is converted only when it's **directly adjacent** (ignoring spaces) to an ASCII letter/digit, another symbol, or another symbol word;
//!   with Chinese characters on both sides it's left as is. Each symbol has its own joining rule: `.` `_` `/` keep no spaces on either side, `-` `~` only eat
//!   the following space (`ls -l`), `,` `;` only eat the preceding one, `|` `>` keep both.

/// How spaces around a symbol are handled
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Glue {
    /// Remove spaces on both sides: `.` `_` `/` `:` `=`
    Both,
    /// Remove only the following space: `-` `~` `$` `#` `*` `(`
    After,
    /// Remove only the preceding space: `,` `;` `?` `!` `)`
    Before,
    /// Keep both: `|` `>` `<` `&`
    Keep,
}

/// (spoken word, symbol, joining rule). Different phrasings of the same symbol are listed separately; longer words match first, so 「双横杠」 comes before 「横杠」
const SPOKEN_SYMBOLS: &[(&str, &str, Glue)] = &[
    // Chinese
    ("双横杠", "--", Glue::After),
    ("双横线", "--", Glue::After),
    ("双减号", "--", Glue::After),
    ("横杠", "-", Glue::After),
    ("横线", "-", Glue::After),
    ("减号", "-", Glue::After),
    ("中划线", "-", Glue::After),
    ("连字符", "-", Glue::After),
    ("下划线", "_", Glue::Both),
    ("下横线", "_", Glue::Both),
    ("反斜杠", "\\", Glue::Both),
    ("反斜线", "\\", Glue::Both),
    ("斜杠", "/", Glue::Both),
    ("斜线", "/", Glue::Both),
    ("点点", "..", Glue::After),
    ("点", ".", Glue::Both),
    ("句点", ".", Glue::Both),
    ("冒号", ":", Glue::Both),
    ("分号", ";", Glue::Before),
    ("逗号", ",", Glue::Before),
    ("问号", "?", Glue::Before),
    ("感叹号", "!", Glue::Before),
    ("叹号", "!", Glue::Before),
    ("双引号", "\"", Glue::Keep),
    ("单引号", "'", Glue::Keep),
    ("引号", "\"", Glue::Keep),
    ("反引号", "`", Glue::Keep),
    ("等号", "=", Glue::Both),
    ("等于号", "=", Glue::Both),
    ("加号", "+", Glue::Both),
    ("星号", "*", Glue::After),
    ("井号", "#", Glue::After),
    ("美元符号", "$", Glue::After),
    ("美元符", "$", Glue::After),
    ("波浪号", "~", Glue::After),
    ("波浪线", "~", Glue::After),
    ("竖线", "|", Glue::Keep),
    ("竖杠", "|", Glue::Keep),
    ("管道符", "|", Glue::Keep),
    ("大于号", ">", Glue::Keep),
    ("小于号", "<", Glue::Keep),
    ("和号", "&", Glue::Keep),
    ("与号", "&", Glue::Keep),
    ("百分号", "%", Glue::Both),
    ("脱字符", "^", Glue::Both),
    ("艾特", "@", Glue::Both),
    ("左圆括号", "(", Glue::After),
    ("右圆括号", ")", Glue::Before),
    ("左括号", "(", Glue::After),
    ("右括号", ")", Glue::Before),
    ("左方括号", "[", Glue::After),
    ("右方括号", "]", Glue::Before),
    ("左中括号", "[", Glue::After),
    ("右中括号", "]", Glue::Before),
    ("左花括号", "{", Glue::After),
    ("右花括号", "}", Glue::Before),
    ("左大括号", "{", Glue::After),
    ("右大括号", "}", Glue::Before),
    // English (matched by word: no letters/digits allowed before or after, so dotfiles isn't touched)
    ("double dash", "--", Glue::After),
    ("dash dash", "--", Glue::After),
    ("dash", "-", Glue::After),
    ("hyphen", "-", Glue::After),
    ("minus", "-", Glue::After),
    ("underscore", "_", Glue::Both),
    ("backslash", "\\", Glue::Both),
    ("slash", "/", Glue::Both),
    ("dot dot", "..", Glue::After),
    ("dot", ".", Glue::Both),
    ("period", ".", Glue::Both),
    ("colon", ":", Glue::Both),
    ("semicolon", ";", Glue::Before),
    ("comma", ",", Glue::Before),
    ("question mark", "?", Glue::Before),
    ("exclamation mark", "!", Glue::Before),
    ("double quote", "\"", Glue::Keep),
    ("single quote", "'", Glue::Keep),
    ("backtick", "`", Glue::Keep),
    ("equals", "=", Glue::Both),
    ("plus", "+", Glue::Both),
    ("asterisk", "*", Glue::After),
    ("star", "*", Glue::After),
    ("hash", "#", Glue::After),
    ("dollar", "$", Glue::After),
    ("tilde", "~", Glue::After),
    ("pipe", "|", Glue::Keep),
    ("greater than", ">", Glue::Keep),
    ("less than", "<", Glue::Keep),
    ("ampersand", "&", Glue::Keep),
    ("percent", "%", Glue::Both),
    ("caret", "^", Glue::Both),
    ("at sign", "@", Glue::Both),
    ("open paren", "(", Glue::After),
    ("close paren", ")", Glue::Before),
    ("open bracket", "[", Glue::After),
    ("close bracket", "]", Glue::Before),
    ("open brace", "{", Glue::After),
    ("close brace", "}", Glue::Before),
];

/// Personal dictionary: `(misheard, wanted)`. Longer ones match first, replaced verbatim; empty patterns are ignored
pub fn apply_dictionary(text: &str, rules: &[(String, String)]) -> String {
    let mut rules: Vec<&(String, String)> = rules.iter().filter(|(from, _)| !from.trim().is_empty()).collect();
    rules.sort_by_key(|(from, _)| std::cmp::Reverse(from.chars().count()));
    let mut out = text.to_string();
    for (from, to) in rules {
        out = out.replace(from.trim(), to.trim());
    }
    out
}

/// One config line `misheard => wanted` (also accepts `->`, `=`); returns None without a separator
pub fn parse_rule(line: &str) -> Option<(String, String)> {
    for sep in ["=>", "->", "="] {
        if let Some((from, to)) = line.split_once(sep) {
            let from = from.trim();
            if from.is_empty() {
                return None;
            }
            return Some((from.to_string(), to.trim().to_string()));
        }
    }
    None
}

/// Dictation mode: turn spoken symbol names into symbols (see the adjacency and joining rules in the module docs)
pub fn spoken_symbols(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        match match_symbol(&chars, i) {
            Some((len, symbol, glue)) if should_convert(&out, &chars, i, len) => {
                if matches!(glue, Glue::Both | Glue::Before) {
                    let trimmed = out.trim_end().len();
                    out.truncate(trimmed);
                }
                out.push_str(symbol);
                i += len;
                if matches!(glue, Glue::Both | Glue::After) {
                    while i < chars.len() && chars[i] == ' ' {
                        i += 1;
                    }
                }
            }
            _ => {
                out.push(chars[i]);
                i += 1;
            }
        }
    }
    out
}

/// Whether a symbol word starts at `at`; returns (word length, symbol, joining). English words must have no letter/digit before or after
fn match_symbol(chars: &[char], at: usize) -> Option<(usize, &'static str, Glue)> {
    let mut best: Option<(usize, &'static str, Glue)> = None;
    for (word, symbol, glue) in SPOKEN_SYMBOLS {
        let w: Vec<char> = word.chars().collect();
        if at + w.len() > chars.len() {
            continue;
        }
        let ascii = w[0].is_ascii_alphabetic();
        let matches = chars[at..at + w.len()]
            .iter()
            .zip(&w)
            .all(|(a, b)| if ascii { a.to_ascii_lowercase() == *b } else { a == b });
        if !matches {
            continue;
        }
        if ascii {
            let before_ok = at == 0 || !chars[at - 1].is_ascii_alphanumeric();
            let after_ok = at + w.len() == chars.len() || !chars[at + w.len()].is_ascii_alphanumeric();
            if !before_ok || !after_ok {
                continue;
            }
        }
        if best.is_none_or(|(len, _, _)| w.len() > len) {
            best = Some((w.len(), symbol, *glue));
        }
    }
    best
}

/// Adjacency rule: to the left of the symbol word (the last non-space char already output) or to the right (after skipping spaces) must be an ASCII letter/digit,
/// a symbol character, or another symbol word
fn should_convert(out: &str, chars: &[char], at: usize, len: usize) -> bool {
    let left = out.trim_end().chars().last();
    let left_ok = left.is_some_and(|c| c.is_ascii_alphanumeric() || is_symbol_char(c));
    let mut j = at + len;
    while j < chars.len() && chars[j] == ' ' {
        j += 1;
    }
    let right_ok = j < chars.len()
        && (chars[j].is_ascii_alphanumeric() || is_symbol_char(chars[j]) || match_symbol(chars, j).is_some());
    left_ok || right_ok
}

fn is_symbol_char(c: char) -> bool {
    c.is_ascii_punctuation()
}

/// Safety floor: strip CR/LF from recognition results before they are typed, so a single newline can't trigger execution
pub fn strip_newlines(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_newlines_blocks_execution() {
        assert_eq!(strip_newlines("rm -rf x\n"), "rm -rf x");
        assert_eq!(strip_newlines("a\r\nb"), "a  b");
    }

    #[test]
    fn joins_file_names_and_flags() {
        assert_eq!(spoken_symbols("cargo 点 toml"), "cargo.toml");
        assert_eq!(spoken_symbols("main点rs"), "main.rs");
        assert_eq!(spoken_symbols("ls 横杠 l"), "ls -l");
        assert_eq!(spoken_symbols("git push 双横杠 force"), "git push --force");
        assert_eq!(spoken_symbols("src 斜杠 main 点 rs"), "src/main.rs");
        assert_eq!(spoken_symbols("cd 点点 斜杠 docs"), "cd ../docs");
        assert_eq!(spoken_symbols("my 下划线 var 等号 1"), "my_var=1");
        assert_eq!(spoken_symbols("localhost 冒号 8080"), "localhost:8080");
        assert_eq!(spoken_symbols("ls 竖线 grep rs"), "ls | grep rs");
        assert_eq!(spoken_symbols("cd 波浪号 斜杠 code"), "cd ~/code");
        assert_eq!(spoken_symbols("rm 星号 点 log"), "rm *.log");
    }

    #[test]
    fn leaves_chinese_prose_alone() {
        assert_eq!(spoken_symbols("帮我点一下这个"), "帮我点一下这个");
        assert_eq!(spoken_symbols("今天有点冷"), "今天有点冷");
        assert_eq!(spoken_symbols("画一条横线"), "画一条横线");
        assert_eq!(spoken_symbols("列出当前目录"), "列出当前目录");
    }

    #[test]
    fn english_words_need_boundaries() {
        assert_eq!(spoken_symbols("ls dash la"), "ls -la");
        assert_eq!(spoken_symbols("main dot rs"), "main.rs");
        assert_eq!(spoken_symbols("show my dotfiles"), "show my dotfiles");
        assert_eq!(spoken_symbols("Dot Dot slash src"), "../src");
        assert_eq!(spoken_symbols("npm run double dash fix"), "npm run --fix");
    }

    #[test]
    fn dictionary_longest_first_and_trims() {
        let rules = vec![
            ("语音 ghostty".to_string(), "CompassOne".to_string()),
            ("ghostty".to_string(), "Ghostty".to_string()),
            ("  ".to_string(), "x".to_string()),
        ];
        assert_eq!(apply_dictionary("打开 语音 ghostty 的仓库", &rules), "打开 CompassOne 的仓库");
        assert_eq!(apply_dictionary("ghostty 1.3", &rules), "Ghostty 1.3");
    }

    #[test]
    fn parses_rules() {
        assert_eq!(parse_rule("卡狗 => cargo"), Some(("卡狗".into(), "cargo".into())));
        assert_eq!(parse_rule("foo -> bar"), Some(("foo".into(), "bar".into())));
        assert_eq!(parse_rule("a = "), Some(("a".into(), "".into())));
        assert_eq!(parse_rule("=> x"), None);
        assert_eq!(parse_rule("nothing"), None);
    }
}
