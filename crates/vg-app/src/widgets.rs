//! 小部件与辅助函数:状态灯圆点、claude 用量表、目录名、在文件管理器里打开……

use std::path::{Path, PathBuf};

use egui::{Color32, RichText};
use vg_core::i18n::t;
use vg_core::tr;

use vg_core::claude_usage::ContextUsage;
use vg_core::SessionStatus;

use crate::style::{self, Palette};

pub fn language_label(code: &str) -> &'static str {
    match code {
        "zh" => t("中文", "Chinese"),
        "en" => "English",
        _ => t("自动检测", "Auto-detect"),
    }
}

pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n - 1).chain(std::iter::once('…')).collect()
    }
}

pub fn status_color_of(p: &Palette, status: SessionStatus) -> Color32 {
    match status {
        SessionStatus::Normal => p.done,
        SessionStatus::Busy => p.busy,
        // 做完未看和等你输入都要你过去一趟:静态处(文字、汇总)都用黄;灯本身是双色交替,见 `status_light`
        SessionStatus::Done | SessionStatus::Waiting => p.waiting,
    }
}

/// 黄绿交替(做完了、你还没看)的频率
const DONE_BLINK_HZ: f64 = 0.8;
/// 黄红交替(等你输入)的频率
const WAITING_BLINK_HZ: f64 = 2.0;
/// 红风扇每秒转几圈
const FAN_RPS: f64 = 1.0;

/// 画一盏状态灯,`r` 是圆点半径。返回这盏灯是否在动(调用方据此请求重绘):
/// - 执行中:红色三叶小风扇在转 —— 形状和圆点不同,红绿色弱也分得出它和常亮的绿灯;
/// - 做完了、还没看:黄绿交替慢闪,带光晕;
/// - 看过了 / 空闲:绿灯常亮;
/// - 等你输入:黄红交替快闪,带光晕(圆点,和执行中的红风扇形状不同)。
pub fn status_light(ui: &egui::Ui, center: egui::Pos2, r: f32, p: &Palette, status: SessionStatus) -> bool {
    use std::f64::consts::TAU;
    let t = ui.input(|i| i.time);
    let color = status_color_of(p, status);
    // 两色交替:余弦相位压陡一点,大部分时间停在纯色上,切换处才过渡,读起来是「黄、绿、黄、绿」而不是一团中间色
    let alternate = |hz: f64, a: egui::Color32, b: egui::Color32| {
        let phase = (0.5 + 0.5 * (t * TAU * hz).cos()) as f32;
        style::mix(b, a, ((phase - 0.5) * 3.0 + 0.5).clamp(0.0, 1.0))
    };
    match status {
        SessionStatus::Busy => {
            let radius = r + 0.8;
            let spin = (t * TAU * FAN_RPS).rem_euclid(TAU) as f32;
            let painter = ui.painter();
            for k in 0..3 {
                // 每片扇叶是一个约 65° 的扇形
                let a0 = spin + k as f32 * std::f32::consts::TAU / 3.0;
                let mut pts = vec![center];
                pts.extend((0..=6).map(|j| {
                    let a = a0 + j as f32 / 6.0 * 1.13;
                    center + radius * egui::vec2(a.cos(), a.sin())
                }));
                painter.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
            }
            painter.circle_filled(center, radius * 0.28, color);
            true
        }
        SessionStatus::Done => {
            crate::kit::dot(ui, center, r, alternate(DONE_BLINK_HZ, p.waiting, p.done), true);
            true
        }
        SessionStatus::Waiting => {
            crate::kit::dot(ui, center, r, alternate(WAITING_BLINK_HZ, p.waiting, p.busy), true);
            true
        }
        SessionStatus::Normal => {
            crate::kit::dot(ui, center, r, color, false);
            false
        }
    }
}

/// 状态灯在动时多久重绘一次:窗口在前台约 30 帧,后台降到 5 帧省电
pub fn status_light_repaint(ui: &egui::Ui) -> std::time::Duration {
    let focused = ui.input(|i| i.focused);
    std::time::Duration::from_millis(if focused { 33 } else { 200 })
}

/// 当前窗格里 Claude Code 的上下文占用:进度条 + 数字。70% 起橙、90% 起红(压缩大约在 90% 发生)。
/// `idle`:窗格已转绿、claude 在等你回复,这时右侧显示缓存倒计时(剩 1 分钟内变橙,过期后显示"已过期")。
/// 整块可点,点了打开用量洞察的会话页
pub fn claude_meter(ui: &mut egui::Ui, usage: &ContextUsage, idle: bool, now_ms: i64) -> egui::Response {
    let p = style::palette(ui.ctx());
    let fraction = usage.fraction() as f32;
    let color = if fraction >= 0.9 {
        p.error
    } else if fraction >= 0.7 {
        p.warn
    } else {
        p.accent
    };
    let mut tip = tr!(
        "上下文:{} / {} tokens({}%)\n统计到 claude 上一次请求 —— 正在进行的那次还没计入。",
        "Context: {} / {} tokens ({}%)\nAs of claude's last request; the one in progress isn't counted yet.",
        usage.tokens,
        usage.limit,
        usage.percent()
    );
    if let Some(m) = &usage.model {
        tip.push_str(&tr!("\n模型:{m}", "\nModel: {m}"));
    }
    if let Some(s) = &usage.session_id {
        tip.push_str(&tr!("\n会话:{s}", "\nSession: {s}"));
    }
    tip.push_str(&format!("\n{}", usage.transcript.display()));
    let left = usage.cache_left_ms(now_ms).filter(|_| idle);
    if let Some(left) = left {
        let ttl = if usage.cache_ttl_ms >= 3_600_000 { t("1 小时", "1 hour") } else { t("5 分钟", "5 min") };
        tip.push_str(&tr!(
            "\n\n⏱ 提示缓存({ttl})剩余时间。过期后下一句要按缓存写重付整段上下文,离开久了回来先 /compact 或 /clear 更省。",
            "\n\n⏱ Time left on the prompt cache ({ttl}). Once it expires, your next message pays the cache-write price for the whole context again; after a long break, /compact or /clear first is cheaper."
        ));
        if left <= 0 {
            tip.push_str(t("\n已过期。", "\nExpired."));
        }
    }
    tip.push_str(t("\n\n点击查看这个项目的用量", "\n\nClick to see this project's usage"));

    // 外层状态栏按钮之间只留 2px,这里的标签、进度条、数字要拉开,不然挤成一团
    ui.spacing_mut().item_spacing.x = 6.0;

    // right_to_left 布局:先加的在右边。最右一个小箭头:暗示这里点得开
    let (chev, _) = ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
    crate::icons::paint(ui.painter(), chev, 10.0, crate::icons::Icon::ChevronRight, style::alpha(p.text3, 0.8));
    let chev = ui.interact(chev, ui.id().with("claude-meter-chev"), egui::Sense::hover());
    let mut r: Option<egui::Response> = Some(chev);
    r = match left {
        Some(left) => {
            let (text, c) = if left <= 0 {
                (t("已过期", "Expired").to_string(), p.warn)
            } else {
                let s = (left / 1000) as u64;
                let text = if s >= 3600 { format!("⏱ {}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60) } else { format!("⏱ {}:{:02}", s / 60, s % 60) };
                (text, if left <= 60_000 { p.warn } else { p.text3 })
            };
            // 倒计时每秒走一次
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(1000 - (now_ms.rem_euclid(1000)) as u64));
            let t = ui.label(RichText::new(text).font(egui::FontId::monospace(11.0)).color(c));
            ui.add_space(6.0);
            r.map(|r| r.union(t))
        }
        None => r,
    };
    let text_color = if fraction >= 0.7 { color } else { p.text2 };
    let pct = ui.label(RichText::new(format!("{}%", usage.percent())).font(crate::fonts::medium(11.5)).color(text_color));
    r = Some(r.map_or(pct.clone(), |r| r.union(pct)));
    let r = r.unwrap().union(ui.label(RichText::new(usage.short()).font(egui::FontId::monospace(11.0)).color(p.text3)));
    let (rect, bar) = ui.allocate_exact_size(egui::vec2(48.0, 4.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 2.0, p.control);
    let mut fill = rect;
    fill.set_width((48.0 * fraction).max(3.0));
    ui.painter().rect_filled(fill, 2.0, color);
    let label = ui.label(RichText::new("claude").font(crate::fonts::medium(11.5)).color(p.text3));
    let whole = r.union(bar).union(label);
    let resp = ui.interact(whole.rect, ui.id().with("claude-meter"), egui::Sense::click());
    if resp.hovered() {
        // 画在文字上面会盖住字,只描个底线提示可点
        let y = whole.rect.max.y + 2.0;
        ui.painter().hline(whole.rect.x_range(), y, egui::Stroke::new(1.0, style::alpha(p.text3, 0.6)));
    }
    resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn dir_name(dir: &Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string())
}

/// 新加的文件夹里有多少项与上面的文件夹重名、无法从这里加载——添加的当下就说,别等用户去面板里发现
pub fn duplicate_notice(added: &[PathBuf], dirs: &[PathBuf]) -> Option<String> {
    let counts = vg_core::loader::duplicate_counts(dirs);
    let offenders: Vec<&PathBuf> = added.iter().filter(|d| counts.get(*d).copied().unwrap_or(0) > 0).collect();
    if offenders.is_empty() {
        return None;
    }
    let total: usize = offenders.iter().map(|d| counts[*d]).sum();
    let names: Vec<String> = offenders.iter().map(|d| dir_name(d)).collect();
    let names = names.join(", ");
    Some(tr!(
        "{names}:有 {total} 项与上面的文件夹重名,无法从这里加载。",
        "{names}: {total} item(s) share a name with a folder above and can't be loaded from here."
    ))
}

pub fn open_in_file_manager(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program).arg(dir).spawn();
}
