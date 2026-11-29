//! 界面语言(中文 / English)。和「识别语言」无关:那个只影响语音识别。
//!
//! 文案直接写在调用处,中英成对:`t("设置", "Settings")` 返回 `&'static str`,
//! 带参数的用 `tr!("已上屏:{text}", "Inserted: {text}")`(和 `format!` 一样,支持内联变量和位置参数)。
//! 不用字符串表:两种语言挨在一起,改一边时另一边就在眼前,不会漂移。
//!
//! 当前语言是进程级全局量:界面每帧重画,改了立刻生效;后台线程(下载、监视、手机输入服务)也能直接读。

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

/// 进程级:界面和所有后台线程都跟着变
pub fn set_lang(lang: Lang) {
    EN.store(lang == Lang::En, Ordering::Relaxed);
}

/// 只改当前线程(`None` 取消)。给测试用:测试并行跑,改全局会和断言中文文案的测试互相干扰
pub fn set_thread_lang(lang: Option<Lang>) {
    THREAD_LANG.with(|c| c.set(lang));
}

pub fn is_en() -> bool {
    lang() == Lang::En
}

/// 按当前界面语言二选一
pub fn t(zh: &'static str, en: &'static str) -> &'static str {
    if is_en() { en } else { zh }
}

/// 常量里的中英成对文案(`const` 里调不了 `t()`)。按当前界面语言显示:`Display` / `as_str()` / `String::from`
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

/// 按设置里的「界面语言」切换:启动和设置页改动都走这里
pub fn apply(setting: Option<&str>) {
    set_lang(resolve(setting));
}

/// 设置里的「界面语言」:`system`(默认,跟随系统)/ `zh` / `en`。认不出的值当作跟随系统
pub fn resolve(setting: Option<&str>) -> Lang {
    match setting.map(str::trim) {
        Some("zh") => Lang::Zh,
        Some("en") => Lang::En,
        _ => system_lang(),
    }
}

/// 系统首选语言是中文(任何 zh 变体)就用中文,其他语言用英文;探测不到时用中文(升级前只有中文界面,老用户不会被突然换成英文)。
/// macOS 从 Finder 启动的 app 没有 LANG,所以先问系统偏好;其他平台看 LC_ALL / LC_MESSAGES / LANG。
/// 结果缓存:系统语言运行中几乎不变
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

/// 用 CoreFoundation 读首选语言列表的第一项(形如 "zh-Hans-CN" / "en-US"),进程内调用,不起 `defaults` 子进程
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
        // SAFETY:Copy 来的数组由我们 CFRelease;取出的元素归数组所有,只在释放前读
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

/// `tr!("中文 {x}", "English {x}", ...)`:按当前界面语言 `format!` 其中一个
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
