//! Voice action commands: when the whole utterance is exactly something like 「清屏」 (clear screen), 「新标签」 (new tab), 「切到第二个标签」 (switch to tab 2), perform the action instead of typing the words into the terminal.
//!
//! Only **exact whole-utterance matches** (compared to the word list after removing punctuation, spaces and case), never keyword search within a sentence:
//! 「帮我清屏之前先保存」 ("save before clearing the screen for me") is a sentence to type, not a command. The word list is deliberately short, all terminal-level actions;
//! anything that needs the shell to do work goes through natural language mode. Both voice modes pass through this layer first (`voice-commands = off` disables it).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceCommand {
    ClearScreen,
    NewTab,
    /// Close the current split; with no splits, close the tab (same as ⌘W)
    CloseActive,
    NextTab,
    PrevTab,
    /// 1-based
    Tab(u8),
    LastTab,
    SplitRight,
    SplitDown,
    Find,
    Dictation,
    NaturalLanguage,
    /// Undo the text typed by the last voice input
    UndoVoice,
    /// Open usage insights
    Insights,
}

impl VoiceCommand {
    /// Action name shown in the status bar
    pub fn label(self) -> String {
        match self {
            VoiceCommand::ClearScreen => crate::i18n::t("清屏", "Clear screen").into(),
            VoiceCommand::NewTab => crate::i18n::t("新建标签页", "New tab").into(),
            VoiceCommand::CloseActive => crate::i18n::t("关闭分屏 / 标签页", "Close split / tab").into(),
            VoiceCommand::NextTab => crate::i18n::t("下一个标签页", "Next tab").into(),
            VoiceCommand::PrevTab => crate::i18n::t("上一个标签页", "Previous tab").into(),
            VoiceCommand::Tab(n) => crate::tr!("第 {n} 个标签页", "Tab {n}"),
            VoiceCommand::LastTab => crate::i18n::t("最后一个标签页", "Last tab").into(),
            VoiceCommand::SplitRight => crate::i18n::t("向右分屏", "Split right").into(),
            VoiceCommand::SplitDown => crate::i18n::t("向下分屏", "Split down").into(),
            VoiceCommand::Find => crate::i18n::t("搜索", "Search").into(),
            VoiceCommand::Dictation => crate::i18n::t("听写模式", "Dictation mode").into(),
            VoiceCommand::NaturalLanguage => crate::i18n::t("自然语言模式", "AI mode").into(),
            VoiceCommand::UndoVoice => crate::i18n::t("撤销上次语音输入", "Undo last voice input").into(),
            VoiceCommand::Insights => crate::i18n::t("用量洞察", "Usage insights").into(),
        }
    }

    /// Phrasings listed in the help window: (what to say, what it does). The English UI lists only English phrasings that FIXED / tab_number actually recognize
    pub fn help() -> Vec<(&'static str, &'static str)> {
        if crate::i18n::is_en() {
            return vec![
                ("clear screen", "Clear the screen"),
                ("new tab", "New tab"),
                ("close tab / close pane", "Close the current split or tab"),
                ("next tab / previous tab", "Switch tabs"),
                ("tab 2 / go to tab three", "Go to tab N"),
                ("last tab", "Last tab"),
                ("split right / split down", "Split"),
                ("search / find", "Open history search"),
                ("dictation mode", "Switch to Dictation"),
                ("natural language mode", "Switch to AI mode"),
                ("undo", "Undo the last voice input"),
                ("usage", "Open usage insights"),
            ];
        }
        vec![
            ("清屏", "清屏"),
            ("新标签 / 新建标签页", "新建标签页"),
            ("关闭标签 / 关闭分屏", "关闭当前分屏或标签页"),
            ("下一个标签 / 上一个标签", "切换标签页"),
            ("第二个标签 / 切到第三个标签", "跳到第 N 个标签页"),
            ("最后一个标签", "最后一个标签页"),
            ("向右分屏 / 向下分屏", "分屏"),
            ("搜索", "打开历史搜索"),
            ("听写模式 / 自然语言模式", "切换语音模式"),
            ("撤销", "撤销上一次语音上屏"),
            ("用量 / 省钱建议", "打开用量洞察"),
        ]
    }
}

/// Fixed phrasings (already normalized: no punctuation, no spaces, lowercase)
const FIXED: &[(&str, VoiceCommand)] = &[
    ("清屏", VoiceCommand::ClearScreen),
    ("清除屏幕", VoiceCommand::ClearScreen),
    ("清空屏幕", VoiceCommand::ClearScreen),
    ("clearscreen", VoiceCommand::ClearScreen),
    ("clearthescreen", VoiceCommand::ClearScreen),
    ("新标签", VoiceCommand::NewTab),
    ("新标签页", VoiceCommand::NewTab),
    ("新建标签", VoiceCommand::NewTab),
    ("新建标签页", VoiceCommand::NewTab),
    ("打开新标签", VoiceCommand::NewTab),
    ("打开新标签页", VoiceCommand::NewTab),
    ("新开一个标签", VoiceCommand::NewTab),
    ("新开一个标签页", VoiceCommand::NewTab),
    ("newtab", VoiceCommand::NewTab),
    ("opennewtab", VoiceCommand::NewTab),
    ("关闭标签", VoiceCommand::CloseActive),
    ("关闭标签页", VoiceCommand::CloseActive),
    ("关闭当前标签", VoiceCommand::CloseActive),
    ("关闭当前标签页", VoiceCommand::CloseActive),
    ("关闭分屏", VoiceCommand::CloseActive),
    ("关闭当前分屏", VoiceCommand::CloseActive),
    ("关掉这个分屏", VoiceCommand::CloseActive),
    ("closetab", VoiceCommand::CloseActive),
    ("closepane", VoiceCommand::CloseActive),
    ("closesplit", VoiceCommand::CloseActive),
    ("下一个标签", VoiceCommand::NextTab),
    ("下一个标签页", VoiceCommand::NextTab),
    ("下个标签", VoiceCommand::NextTab),
    ("下个标签页", VoiceCommand::NextTab),
    ("nexttab", VoiceCommand::NextTab),
    ("上一个标签", VoiceCommand::PrevTab),
    ("上一个标签页", VoiceCommand::PrevTab),
    ("上个标签", VoiceCommand::PrevTab),
    ("上个标签页", VoiceCommand::PrevTab),
    ("previoustab", VoiceCommand::PrevTab),
    ("prevtab", VoiceCommand::PrevTab),
    ("最后一个标签", VoiceCommand::LastTab),
    ("最后一个标签页", VoiceCommand::LastTab),
    ("最后的标签", VoiceCommand::LastTab),
    ("lasttab", VoiceCommand::LastTab),
    ("向右分屏", VoiceCommand::SplitRight),
    ("左右分屏", VoiceCommand::SplitRight),
    ("右边分屏", VoiceCommand::SplitRight),
    ("分屏", VoiceCommand::SplitRight),
    ("splitright", VoiceCommand::SplitRight),
    ("split", VoiceCommand::SplitRight),
    ("向下分屏", VoiceCommand::SplitDown),
    ("上下分屏", VoiceCommand::SplitDown),
    ("下面分屏", VoiceCommand::SplitDown),
    ("splitdown", VoiceCommand::SplitDown),
    ("用量", VoiceCommand::Insights),
    ("用量洞察", VoiceCommand::Insights),
    ("看看用量", VoiceCommand::Insights),
    ("省钱建议", VoiceCommand::Insights),
    ("usage", VoiceCommand::Insights),
    ("搜索", VoiceCommand::Find),
    ("查找", VoiceCommand::Find),
    ("搜索历史", VoiceCommand::Find),
    ("打开搜索", VoiceCommand::Find),
    ("find", VoiceCommand::Find),
    ("search", VoiceCommand::Find),
    ("听写模式", VoiceCommand::Dictation),
    ("切换到听写模式", VoiceCommand::Dictation),
    ("切到听写模式", VoiceCommand::Dictation),
    ("听写", VoiceCommand::Dictation),
    ("dictationmode", VoiceCommand::Dictation),
    ("自然语言模式", VoiceCommand::NaturalLanguage),
    ("切换到自然语言模式", VoiceCommand::NaturalLanguage),
    ("切到自然语言模式", VoiceCommand::NaturalLanguage),
    ("自然语言", VoiceCommand::NaturalLanguage),
    ("naturallanguagemode", VoiceCommand::NaturalLanguage),
    ("撤销", VoiceCommand::UndoVoice),
    ("撤回", VoiceCommand::UndoVoice),
    ("撤销刚才的", VoiceCommand::UndoVoice),
    ("撤销上一次", VoiceCommand::UndoVoice),
    ("undo", VoiceCommand::UndoVoice),
    ("undothat", VoiceCommand::UndoVoice),
];

/// Whether the whole utterance is an action command
pub fn parse(text: &str) -> Option<VoiceCommand> {
    let norm = normalize(text);
    if norm.is_empty() {
        return None;
    }
    if let Some((_, cmd)) = FIXED.iter().find(|(k, _)| *k == norm) {
        return Some(*cmd);
    }
    tab_number(&norm).map(VoiceCommand::Tab)
}

/// 「第N个标签(页)」「切(换)到第N个标签(页)」「跳到第N个标签」「标签N」「tabN」「gototabN」
fn tab_number(norm: &str) -> Option<u8> {
    for prefix in ["切换到第", "切到第", "跳到第", "跳转到第", "去第", "第", "切换到标签", "切到标签", "标签", "gototab", "switchtotab", "tab"] {
        let Some(rest) = norm.strip_prefix(prefix) else { continue };
        let rest = rest.trim_end_matches("标签页").trim_end_matches("标签").trim_end_matches("个");
        // 「第二个标签页」 leaves 「二」 after stripping the affixes; 「tab2」 leaves 「2」
        let rest = rest.strip_suffix("个").unwrap_or(rest);
        if let Some(n) = number(rest) {
            if (1..=9).contains(&n) {
                return Some(n);
            }
        }
    }
    None
}

fn number(s: &str) -> Option<u8> {
    if let Ok(n) = s.parse::<u8>() {
        return Some(n);
    }
    Some(match s {
        "一" | "壹" | "one" | "first" => 1,
        "二" | "两" | "贰" | "two" | "second" => 2,
        "三" | "叁" | "three" | "third" => 3,
        "四" | "肆" | "four" | "fourth" => 4,
        "五" | "伍" | "five" | "fifth" => 5,
        "六" | "陆" | "six" | "sixth" => 6,
        "七" | "柒" | "seven" | "seventh" => 7,
        "八" | "捌" | "eight" | "eighth" => 8,
        "九" | "玖" | "nine" | "ninth" => 9,
        _ => return None,
    })
}

/// Remove punctuation and whitespace, lowercase; spoken symbols (「点」) aren't handled here
fn normalize(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_whole_utterances_only() {
        assert_eq!(parse("清屏。"), Some(VoiceCommand::ClearScreen));
        assert_eq!(parse(" Clear screen "), Some(VoiceCommand::ClearScreen));
        assert_eq!(parse("新建标签页"), Some(VoiceCommand::NewTab));
        assert_eq!(parse("向下分屏"), Some(VoiceCommand::SplitDown));
        assert_eq!(parse("撤销"), Some(VoiceCommand::UndoVoice));
        // A sentence that merely contains a keyword doesn't count
        assert_eq!(parse("帮我清屏之前先保存"), None);
        assert_eq!(parse("echo 新标签"), None);
        assert_eq!(parse(""), None);
        assert_eq!(parse("列出文件"), None);
    }

    #[test]
    fn tab_numbers() {
        assert_eq!(parse("第二个标签页"), Some(VoiceCommand::Tab(2)));
        assert_eq!(parse("切到第三个标签"), Some(VoiceCommand::Tab(3)));
        assert_eq!(parse("切换到第 1 个标签页"), Some(VoiceCommand::Tab(1)));
        assert_eq!(parse("跳到第两个标签"), Some(VoiceCommand::Tab(2)));
        assert_eq!(parse("标签 4"), Some(VoiceCommand::Tab(4)));
        assert_eq!(parse("tab 5"), Some(VoiceCommand::Tab(5)));
        assert_eq!(parse("go to tab three"), Some(VoiceCommand::Tab(3)));
        assert_eq!(parse("第十个标签"), None);
        assert_eq!(parse("第二个文件"), None);
    }

    #[test]
    fn help_sayings_are_recognized() {
        for lang in [crate::i18n::Lang::Zh, crate::i18n::Lang::En] {
            crate::i18n::set_thread_lang(Some(lang));
            for (say, _) in VoiceCommand::help() {
                for one in say.split(" / ") {
                    assert!(parse(one).is_some(), "{lang:?}: {one}");
                }
            }
        }
        crate::i18n::set_thread_lang(None);
    }
}
