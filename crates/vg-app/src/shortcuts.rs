//! Shortcut table: one definition per action, one set for macOS and one for Linux/Windows. Key handling and the help window both read this table, so they can't drift apart.
//! macOS follows the Swift version (Cmd-based); on other platforms single-Ctrl combos must be left to the terminal (Ctrl+T/W/D are all common in the shell),
//! so mostly Ctrl+Shift, adding Alt for things like moving splits.

use egui::{Key, KeyboardShortcut, Modifiers};
use vg_core::i18n::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    NewTab,
    Close,
    SplitRight,
    SplitDown,
    NextTab,
    PrevTab,
    Tab(u8), // 1…8
    LastTab,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    SwapLeft,
    SwapRight,
    SwapUp,
    SwapDown,
    MoveToTab(u8), // 1…8
    MoveToNewTab,
    MoveToPrevTab,
    MoveToNextTab,
    /// Zoom the current split to fill the tab / restore
    ToggleZoom,
    /// Restore equal sizes for the current tab's splits
    EqualizeSplits,
    FontBigger,
    FontSmaller,
    FontReset,
    ClearScreen,
    Find,
    SelectAll,
    ToggleRecording,
    /// Undo the text from the last voice input
    UndoVoice,
    Loader,
    /// Usage insights panel
    Insights,
    Settings,
    Help,
    /// Pane list sidebar
    Sidebar,
    /// File preview (side panel)
    ToggleFiles,
    /// JSON watch (side panel)
    ToggleWatch,
}

const MAC: bool = cfg!(target_os = "macos");

fn m(mods: Modifiers, key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(mods, key)
}

const CMD: Modifiers = Modifiers::MAC_CMD;
const CMD_SHIFT: Modifiers = Modifiers { shift: true, ..Modifiers::MAC_CMD };
const CMD_ALT: Modifiers = Modifiers { alt: true, ..Modifiers::MAC_CMD };
const CMD_CTRL: Modifiers = Modifiers { ctrl: true, ..Modifiers::MAC_CMD };
const CMD_ALT_SHIFT: Modifiers = Modifiers { alt: true, shift: true, ..Modifiers::MAC_CMD };
const CS: Modifiers = Modifiers { ctrl: true, shift: true, ..Modifiers::NONE };
const CA: Modifiers = Modifiers { ctrl: true, alt: true, ..Modifiers::NONE };
const CAS: Modifiers = Modifiers { ctrl: true, alt: true, shift: true, ..Modifiers::NONE };
const ALT: Modifiers = Modifiers::ALT;

const DIGITS: [Key; 9] = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];

impl Action {
    /// Shortcuts for this action (there may be alternatives, e.g. Cmd+ and Cmd=)
    pub fn shortcuts(self) -> Vec<KeyboardShortcut> {
        use Action::*;
        let pick = |mac: KeyboardShortcut, other: KeyboardShortcut| vec![if MAC { mac } else { other }];
        match self {
            NewTab => pick(m(CMD, Key::T), m(CS, Key::T)),
            Close => pick(m(CMD, Key::W), m(CS, Key::W)),
            SplitRight => pick(m(CMD, Key::D), m(CS, Key::D)),
            SplitDown => pick(m(CMD_SHIFT, Key::D), m(CS, Key::E)),
            // Shift+] is } on a US keyboard; accept both spellings
            NextTab => {
                if MAC {
                    vec![m(CMD_SHIFT, Key::CloseBracket), m(CMD_SHIFT, Key::CloseCurlyBracket)]
                } else {
                    vec![m(Modifiers::CTRL, Key::PageDown)]
                }
            }
            PrevTab => {
                if MAC {
                    vec![m(CMD_SHIFT, Key::OpenBracket), m(CMD_SHIFT, Key::OpenCurlyBracket)]
                } else {
                    vec![m(Modifiers::CTRL, Key::PageUp)]
                }
            }
            Tab(n) => pick(m(CMD, DIGITS[n as usize - 1]), m(ALT, DIGITS[n as usize - 1])),
            LastTab => pick(m(CMD, Key::Num9), m(ALT, Key::Num9)),
            FocusLeft => pick(m(CMD_ALT, Key::ArrowLeft), m(CA, Key::ArrowLeft)),
            FocusRight => pick(m(CMD_ALT, Key::ArrowRight), m(CA, Key::ArrowRight)),
            FocusUp => pick(m(CMD_ALT, Key::ArrowUp), m(CA, Key::ArrowUp)),
            FocusDown => pick(m(CMD_ALT, Key::ArrowDown), m(CA, Key::ArrowDown)),
            // On non-macOS, Ctrl+Alt+Shift+Left/Right is taken by "移到相邻标签页" (move to adjacent tab), so swapping uses Ctrl+Shift+arrows
            SwapLeft => pick(m(CMD_ALT_SHIFT, Key::ArrowLeft), m(CS, Key::ArrowLeft)),
            SwapRight => pick(m(CMD_ALT_SHIFT, Key::ArrowRight), m(CS, Key::ArrowRight)),
            SwapUp => pick(m(CMD_ALT_SHIFT, Key::ArrowUp), m(CS, Key::ArrowUp)),
            SwapDown => pick(m(CMD_ALT_SHIFT, Key::ArrowDown), m(CS, Key::ArrowDown)),
            MoveToTab(n) => pick(m(CMD_CTRL, DIGITS[n as usize - 1]), m(CA, DIGITS[n as usize - 1])),
            MoveToNewTab => pick(m(CMD_CTRL, Key::T), m(CAS, Key::T)),
            MoveToPrevTab => pick(m(CMD_CTRL, Key::ArrowLeft), m(CAS, Key::ArrowLeft)),
            MoveToNextTab => pick(m(CMD_CTRL, Key::ArrowRight), m(CAS, Key::ArrowRight)),
            // Matches Ghostty's toggle_split_zoom / equalize_splits
            ToggleZoom => pick(m(CMD_SHIFT, Key::Enter), m(CS, Key::Enter)),
            EqualizeSplits => pick(m(CMD_CTRL, Key::Equals), m(CA, Key::Equals)),
            FontBigger => {
                if MAC {
                    vec![m(CMD, Key::Plus), m(CMD, Key::Equals)]
                } else {
                    vec![m(CS, Key::Plus), m(CS, Key::Equals)]
                }
            }
            FontSmaller => pick(m(CMD, Key::Minus), m(CS, Key::Minus)),
            FontReset => pick(m(CMD, Key::Num0), m(CS, Key::Num0)),
            ClearScreen => pick(m(CMD, Key::K), m(CS, Key::K)),
            Find => pick(m(CMD, Key::F), m(CS, Key::F)),
            SelectAll => pick(m(CMD, Key::A), m(CS, Key::A)),
            ToggleRecording => pick(m(CMD_SHIFT, Key::M), m(CS, Key::M)),
            UndoVoice => pick(m(CMD, Key::Z), m(CS, Key::Z)),
            Loader => pick(m(CMD, Key::L), m(CS, Key::L)),
            Insights => pick(m(CMD, Key::I), m(CS, Key::I)),
            Settings => pick(m(CMD, Key::Comma), m(CS, Key::Comma)),
            Help => pick(m(CMD, Key::Slash), m(CS, Key::Slash)),
            Sidebar => pick(m(CMD, Key::B), m(CS, Key::B)),
            // Ctrl+Shift+F is Find and Ctrl+Shift+E split down off macOS, so Ctrl+Alt there
            ToggleFiles => pick(m(CMD_SHIFT, Key::F), m(CA, Key::F)),
            ToggleWatch => pick(m(CMD_SHIFT, Key::J), m(CA, Key::J)),
        }
    }

    /// Consume it if pressed this frame (not passed on to the terminal)
    pub fn consume(self, ctx: &egui::Context) -> bool {
        self.shortcuts().iter().any(|s| ctx.input_mut(|i| i.consume_shortcut(s)))
    }

    pub fn label(self) -> String {
        let s = self.shortcuts()[0];
        if MAC {
            // egui's Ctrl symbol is ^ and arrows are ⏴⏵⏶⏷; macOS menus write ⌃ and ←→↑↓
            s.format(&egui::ModifierNames::SYMBOLS, true)
                .replace('^', "⌃")
                .replace('⏴', "←")
                .replace('⏵', "→")
                .replace('⏶', "↑")
                .replace('⏷', "↓")
        } else {
            s.format(&egui::ModifierNames::NAMES, false)
        }
    }
}

/// One fragment on the right of the help table: a keycap, or small text between keycaps ("按住", "/", "等方向键", or a pure description like "双击标签")
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyToken {
    Cap(String),
    Text(String),
}

/// Help-window group identifier: independent of UI language; the two-column split relies on it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpGroup {
    Voice,
    VoiceCommands,
    Tabs,
    Splits,
    View,
    Edit,
    Other,
}

impl HelpGroup {
    /// Goes in the left column in the two-column layout (split roughly in half by row count)
    pub fn left_column(self) -> bool {
        matches!(self, HelpGroup::Voice | HelpGroup::Tabs | HelpGroup::Other)
    }
}

pub struct HelpSection {
    pub group: HelpGroup,
    pub title: &'static str,
    /// (keys on the right, description)
    pub rows: Vec<(Vec<KeyToken>, &'static str)>,
}

/// Split a shortcut label into keycaps: "⌘⇧]" -> ⌘ ⇧ ]; "Ctrl+Shift+D" -> Ctrl Shift D; a range ("⌘1…⌘8") stays as one
fn caps(label: &str) -> Vec<KeyToken> {
    crate::kit::split_keys(&label.replace('^', "⌃")).into_iter().map(KeyToken::Cap).collect()
}

fn text(s: impl Into<String>) -> KeyToken {
    KeyToken::Text(s.into())
}

/// "A / B": A's keycaps, the text /, B's keycaps
fn either(a: &str, b: &str) -> Vec<KeyToken> {
    let mut v = caps(a);
    v.push(text("/"));
    v.extend(caps(b));
    v
}

/// Help-window groups, following the Swift version's structure. `ptt_key`: name of the talk key (default "空格" (Space));
/// `global_hotkey`: label of the registered global hotkey; omitted if none
pub fn help_sections(ptt_key: &str, global_hotkey: Option<&str>) -> Vec<HelpSection> {
    use Action::*;
    let row = |a: Action, desc: &'static str| (caps(&a.label()), desc);
    let pair = |a: Action, b: Action, desc: &'static str| (either(&a.label(), &b.label()), desc);
    // Keycaps followed by small text ("⌘⌥← 等方向键")
    let arrows = |a: Action, desc: &'static str| {
        let mut keys = caps(&a.label());
        keys.push(text(t("等方向键", "+ arrows")));
        (keys, desc)
    };
    // No keys, just a description of an action ("双击标签")
    let gesture = |how: &'static str, desc: &'static str| (vec![text(how)], desc);
    let tab_n = if MAC { "⌘1…⌘8" } else { "Alt+1…8" };
    let move_n = if MAC { "⌘⌃1…⌘⌃8" } else { "Ctrl+Alt+1…8" };
    let mut voice = vec![
        (vec![text(t("按住", "Hold")), KeyToken::Cap(ptt_key.to_string())], t("说话,松开结束", "Talk; release to finish")),
        row(ToggleRecording, t("开始 / 停止录音", "Start / stop recording")),
        row(UndoVoice, t("撤销上一次语音上屏(之后没再敲过键才行)", "Undo the last voice input (if nothing was typed since)")),
    ];
    if let Some(g) = global_hotkey {
        voice.push((caps(g), t("全局热键:窗口在后台也能按住说话", "Global hotkey: hold to talk even in the background")));
    }
    let spoken = vg_core::voice_commands::VoiceCommand::help()
        .into_iter()
        .map(|(say, does)| (vec![text(vg_core::tr!("说「{say}」", "\"{say}\""))], does))
        .collect();
    let section = |group: HelpGroup, title: &'static str, rows| HelpSection { group, title, rows };
    vec![
        section(HelpGroup::Voice, t("语音", "Voice"), voice),
        section(HelpGroup::VoiceCommands, t("语音命令", "Voice commands"), spoken),
        section(
            HelpGroup::Tabs,
            t("标签页", "Tabs"),
            vec![
                row(NewTab, t("新建标签页", "New tab")),
                row(Close, t("关闭分屏 / 标签页", "Close split / tab")),
                pair(NextTab, PrevTab, t("下一个 / 上一个标签页", "Next / previous tab")),
                (caps(tab_n), t("跳到第 N 个标签页", "Go to tab N")),
                row(LastTab, t("最后一个标签页", "Last tab")),
                gesture(t("双击标签", "Double-click tab"), t("改名", "Rename")),
                gesture(t("右键标签", "Right-click tab"), t("改名 / 关闭", "Rename / close")),
            ],
        ),
        section(
            HelpGroup::Splits,
            t("分屏", "Splits"),
            vec![
                row(SplitRight, t("向右分屏", "Split right")),
                row(SplitDown, t("向下分屏", "Split down")),
                arrows(FocusLeft, t("按方向切换分屏焦点", "Move focus between splits")),
                arrows(SwapLeft, t("与那个方向的分屏交换位置", "Swap with the split in that direction")),
                (caps(move_n), t("移到第 N 个标签页", "Move to tab N")),
                pair(MoveToPrevTab, MoveToNextTab, t("移到上一个 / 下一个标签页", "Move to previous / next tab")),
                row(MoveToNewTab, t("移出成新标签页", "Move to a new tab")),
                row(ToggleZoom, t("放大当前分屏 / 还原", "Zoom split / restore")),
                gesture(t("拖动分隔线", "Drag divider"), t("调整分屏大小(双击恢复等分)", "Resize splits (double-click to equalize)")),
                row(EqualizeSplits, t("所有分屏恢复等分", "Equalize all splits")),
                gesture(t("点击某个分屏", "Click a split"), t("语音与输入发往该分屏", "Voice and typing go to that split")),
            ],
        ),
        section(
            HelpGroup::View,
            t("视图", "View"),
            vec![
                pair(FontBigger, FontSmaller, t("增大 / 减小字号", "Bigger / smaller font")),
                row(FontReset, t("重置字号", "Reset font size")),
                row(ClearScreen, t("清屏", "Clear screen")),
                row(Find, t("搜索历史", "Search history")),
                row(ToggleFiles, t("文件预览(只有一个窗格时)", "File preview (single-pane tab)")),
                row(ToggleWatch, t("JSON 监视(只有一个窗格时;和文件预览二选一)", "JSON watch (single-pane tab; shares the slot with file preview)")),
            ],
        ),
        section(
            HelpGroup::Edit,
            t("编辑", "Editing"),
            vec![(
                if MAC { either("⌘←", "⌘→") } else { either("Home", "End") },
                t("光标跳到行首 / 行尾", "Jump to line start / end"),
            )],
        ),
        section(
            HelpGroup::Other,
            t("其他", "Other"),
            vec![
                row(SelectAll, t("全选", "Select all")),
                row(Sidebar, t("窗格列表侧边栏(所有标签页 / 分屏的状态)", "Pane list sidebar (status of every tab and split)")),
                row(Loader, t("加载器(技能 / Agent / 插件 / MCP)", "Loader (skills / agents / plugins / MCP)")),
                gesture(t("右键快捷按钮", "Right-click quick button"), t("编辑快捷按钮", "Edit quick buttons")),
                row(Insights, t("用量洞察(Token、折合费用、省钱建议)", "Usage insights (tokens, cost, savings tips)")),
                row(Settings, t("设置", "Settings")),
                row(Help, t("快捷键帮助", "Shortcuts sheet")),
            ],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_two_actions_share_a_shortcut() {
        use Action::*;
        let mut all: Vec<Action> = vec![
            NewTab, Close, SplitRight, SplitDown, NextTab, PrevTab, LastTab, FocusLeft, FocusRight, FocusUp,
            FocusDown, SwapLeft, SwapRight, SwapUp, SwapDown, MoveToNewTab, MoveToPrevTab, MoveToNextTab, ToggleZoom, EqualizeSplits, FontBigger, FontSmaller, FontReset,
            ClearScreen, Find, SelectAll, ToggleRecording, UndoVoice, Loader, Insights, Settings, Help, Sidebar, ToggleFiles, ToggleWatch,
        ];
        all.extend((1..=8).map(Tab));
        all.extend((1..=8).map(MoveToTab));
        let mut seen = std::collections::HashMap::new();
        for a in all {
            for s in a.shortcuts() {
                let key = (s.logical_key, s.modifiers.alt, s.modifiers.ctrl, s.modifiers.shift, s.modifiers.mac_cmd);
                if let Some(prev) = seen.insert(key, a) {
                    panic!("{a:?} and {prev:?} share {:?}", s);
                }
            }
        }
    }

    #[test]
    fn labels_render() {
        assert!(!Action::SplitDown.label().is_empty());
        if MAC {
            assert_eq!(Action::FocusLeft.label(), "⌥⌘←");
            assert!(!Action::MoveToNewTab.label().contains('^'));
        }
        assert!(!help_sections("空格", Some("⌃⌥Space")).is_empty());
    }

    fn show(keys: &[KeyToken]) -> String {
        keys.iter()
            .map(|t| match t {
                KeyToken::Cap(k) => format!("[{k}]"),
                KeyToken::Text(t) => t.clone(),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn help_keys_become_caps_and_words() {
        assert_eq!(show(&either("⌘⇧]", "⌘⇧[")), "[⌘] [⇧] []] / [⌘] [⇧] [[]");
        assert_eq!(show(&caps("⌘^1…⌘^8")), "[⌘⌃1…⌘⌃8]");
        assert_eq!(show(&caps("Ctrl+Shift+D")), "[Ctrl] [Shift] [D]");
        let sections = help_sections("空格", None);
        let rows: Vec<String> = sections.iter().flat_map(|s| s.rows.iter().map(|(k, _)| show(k))).collect();
        assert_eq!(rows[0], "按住 [空格]");
        assert!(rows.contains(&"双击标签".to_string()));
        assert!(rows.iter().any(|r| r.ends_with(" 等方向键") && r.starts_with('[')));
        if MAC {
            assert!(rows.contains(&"[⌥] [⌘] [←] 等方向键".to_string()));
        }
    }
}
