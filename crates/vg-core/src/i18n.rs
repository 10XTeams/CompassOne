//! UI language (中文 / English). Unrelated to "识别语言" (recognition language), which only affects speech recognition.
//!
//! Text is written at the call site as Chinese/English pairs: `t("设置", "Settings")` returns `&'static str`,
//! and parameterized ones use `tr!("已上屏:{text}", "Inserted: {text}")` (like `format!`, supports inline variables and positional arguments).
//! No string table: with both languages side by side, editing one puts the other right in view, so they don't drift.
//!
//! The current language is a process-wide global: the UI redraws every frame so changes apply immediately; background threads (downloads, watchers, phone input server) can read it directly too.

use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Zh,
    En,
}

static EN: AtomicBool = AtomicBool::new(false);

thread_local! {
    static THREAD_LANG: std::cell::Cell<Option<Lang>> = const { std::cell::Cell::new(None) };
}

pub fn lang() -> Lang {
    if let Some(l) = THREAD_LANG.with(|c| c.get()) {
        return l;
    }
    if EN.load(Ordering::Relaxed) { Lang::En } else { Lang::Zh }
}

/// Process-wide: the UI and all background threads follow it
pub fn set_lang(lang: Lang) {
    EN.store(lang == Lang::En, Ordering::Relaxed);
}

/// Changes only the current thread (`None` clears). For tests: they run in parallel, and changing the global would interfere with tests asserting Chinese text
pub fn set_thread_lang(lang: Option<Lang>) {
    THREAD_LANG.with(|c| c.set(lang));
}

pub fn is_en() -> bool {
    lang() == Lang::En
}

/// Picks one according to the current UI language
pub fn t(zh: &'static str, en: &'static str) -> &'static str {
    if is_en() { en } else { zh }
}

/// Chinese/English text pairs in constants (`t()` can't be called in a `const`). Displayed in the current UI language: `Display` / `as_str()` / `String::from`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bilingual {
    pub zh: &'static str,
    pub en: &'static str,
}

impl Bilingual {
    pub const fn new(zh: &'static str, en: &'static str) -> Bilingual {
        Bilingual { zh, en }
    }

    pub fn as_str(self) -> &'static str {
        t(self.zh, self.en)
    }
}

impl std::fmt::Display for Bilingual {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<Bilingual> for String {
    fn from(b: Bilingual) -> String {
        b.as_str().to_string()
    }
}

/// Switches per the "界面语言" (UI language) setting: both startup and settings changes go through here
pub fn apply(setting: Option<&str>) {
    set_lang(resolve(setting));
}

/// The "界面语言" (UI language) setting: `system` (default, follow the system) / `zh` / `en`. Unrecognized values are treated as follow-the-system
pub fn resolve(setting: Option<&str>) -> Lang {
    match setting.map(str::trim) {
        Some("zh") => Lang::Zh,
        Some("en") => Lang::En,
        _ => system_lang(),
    }
}

/// Chinese if the system's preferred language is Chinese (any zh variant), English for other languages; Chinese if detection fails (before this change the UI was Chinese-only, so existing users aren't suddenly switched to English).
/// On macOS an app launched from Finder has no LANG, so ask system preferences first; other platforms check LC_ALL / LC_MESSAGES / LANG.
/// The result is cached: the system language almost never changes at runtime
pub fn system_lang() -> Lang {
    static CACHED: std::sync::OnceLock<Lang> = std::sync::OnceLock::new();
    *CACHED.get_or_init(|| system_locale().map_or(Lang::Zh, |l| from_locale(&l)))
}

fn system_locale() -> Option<String> {
    #[cfg(target_os = "macos")]
    if let Some(first) = mac::preferred_language() {
        return Some(first);
    }
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
}

fn from_locale(locale: &str) -> Lang {
    if locale.to_ascii_lowercase().starts_with("zh") { Lang::Zh } else { Lang::En }
}

/// Reads the first entry of the preferred language list via CoreFoundation (like "zh-Hans-CN" / "en-US"), in-process, without spawning a `defaults` subprocess
#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void, CStr};

    type CFIndex = isize;
    const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> *const c_void;
        fn CFArrayGetCount(array: *const c_void) -> CFIndex;
        fn CFArrayGetValueAtIndex(array: *const c_void, idx: CFIndex) -> *const c_void;
        fn CFStringGetCString(s: *const c_void, buf: *mut c_char, size: CFIndex, encoding: u32) -> u8;
        fn CFRelease(cf: *const c_void);
    }

    pub fn preferred_language() -> Option<String> {
        // SAFETY: we CFRelease the copied array; the extracted element is owned by the array and only read before it's released
        unsafe {
            let langs = CFLocaleCopyPreferredLanguages();
            if langs.is_null() {
                return None;
            }
            let mut out = None;
            if CFArrayGetCount(langs) > 0 {
                let first = CFArrayGetValueAtIndex(langs, 0);
                let mut buf = [0 as c_char; 64];
                if !first.is_null() && CFStringGetCString(first, buf.as_mut_ptr(), buf.len() as CFIndex, UTF8) != 0 {
                    out = CStr::from_ptr(buf.as_ptr()).to_str().ok().filter(|s| !s.is_empty()).map(str::to_string);
                }
            }
            CFRelease(langs);
            out
        }
    }
}

/// `tr!("中文 {x}", "English {x}", ...)`: `format!`s one of them according to the current UI language
#[macro_export]
macro_rules! tr {
    ($zh:tt, $en:tt $(,)?) => {
        if $crate::i18n::is_en() { format!($en) } else { format!($zh) }
    };
    ($zh:tt, $en:tt, $($args:tt)+) => {
        if $crate::i18n::is_en() { format!($en, $($args)+) } else { format!($zh, $($args)+) }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_maps_to_lang() {
        assert_eq!(from_locale("zh-Hans-CN"), Lang::Zh);
        assert_eq!(from_locale("zh_TW.UTF-8"), Lang::Zh);
        assert_eq!(from_locale("en-US"), Lang::En);
        assert_eq!(from_locale("ja-JP"), Lang::En);
        assert_eq!(resolve(Some("zh")), Lang::Zh);
        assert_eq!(resolve(Some("en")), Lang::En);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reads_mac_preferred_language() {
        let first = mac::preferred_language().expect("系统偏好里总有首选语言");
        assert!(first.len() >= 2 && first.is_ascii(), "{first}");
    }

    #[test]
    fn tr_formats_in_current_language() {
        let n = 3;
        let name = "x";
        set_thread_lang(Some(Lang::En));
        assert_eq!(tr!("{n} 个", "{n} items"), "3 items");
        assert_eq!(tr!("{} 和 {name}", "{} and {name}", n), "3 and x");
        assert_eq!(t("设置", "Settings"), "Settings");
        set_thread_lang(Some(Lang::Zh));
        assert_eq!(tr!("{n} 个", "{n} items"), "3 个");
        assert_eq!(tr!("纯文字", "plain"), "纯文字");
    }
}
