//! Background monitor thread: every 0.5 s steps all panes' status lights, writes session records, reads claude usage, and plays the chime when due;
//! with the window in the background it also posts a system notification (macOS via `osascript display notification`, no extra dependency or permission prompt).
//! It lives outside the UI thread because the chime matters most exactly when the window is in the background and egui isn't repainting.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::terminal::session::PaneShared;

/// A long task may flicker done->busy->done (pauses between bursts of output), and several panes may finish in the same tick.
/// Limited to at most one chime every 5 seconds, so it sounds like one notification rather than a clatter
const CHIME_MIN_INTERVAL: Duration = Duration::from_secs(5);

pub struct Monitor {
    panes: Arc<Mutex<Vec<Weak<PaneShared>>>>,
    pub chime_enabled: Arc<AtomicBool>,
    /// Whether to post system notifications when the window is in the background (the "后台通知" / Background notifications setting)
    pub notify_enabled: Arc<AtomicBool>,
    /// Written by the UI thread every frame: whether the window is currently in front. A focus-loss event triggers a repaint, so the value is correct once the window goes to the background
    pub window_focused: Arc<AtomicBool>,
}

impl Monitor {
    pub fn start(ctx: egui::Context, chime_enabled: bool, notify_enabled: bool) -> Monitor {
        let panes: Arc<Mutex<Vec<Weak<PaneShared>>>> = Arc::default();
        let chime_flag = Arc::new(AtomicBool::new(chime_enabled));
        let notify_flag = Arc::new(AtomicBool::new(notify_enabled));
        let focused_flag = Arc::new(AtomicBool::new(true));
        let (list, flag) = (panes.clone(), chime_flag.clone());
        let (notify, focused) = (notify_flag.clone(), focused_flag.clone());
        std::thread::Builder::new()
            .name("vg-monitor".into())
            .spawn(move || {
                let mut n: u64 = 0;
                let mut last_chime: Option<Instant> = None;
                loop {
                    std::thread::sleep(Duration::from_millis(500));
                    n += 1;
                    let alive: Vec<Arc<PaneShared>> = {
                        let mut list = list.lock().unwrap();
                        list.retain(|w| w.strong_count() > 0);
                        list.iter().filter_map(Weak::upgrade).collect()
                    };
                    let mut changed = false;
                    let mut chime = false;
                    let mut attention = Vec::new();
                    for pane in alive {
                        let r = pane.tick(n);
                        changed |= r.changed;
                        chime |= r.chime;
                        attention.extend(r.attention);
                    }
                    if chime
                        && flag.load(Ordering::Relaxed)
                        && last_chime.is_none_or(|t| t.elapsed() >= CHIME_MIN_INTERVAL)
                    {
                        last_chime = Some(Instant::now());
                        vg_voice::chime::play();
                    }
                    // You're in another window: the system notification says which pane and what state. Several changing at once are merged into one
                    if !attention.is_empty() && notify.load(Ordering::Relaxed) && !focused.load(Ordering::Relaxed) {
                        notify_attention(&attention);
                    }
                    if changed {
                        ctx.request_repaint();
                    }
                }
            })
            .expect("spawn monitor thread");
        Monitor { panes, chime_enabled: chime_flag, notify_enabled: notify_flag, window_focused: focused_flag }
    }

    pub fn watch(&self, pane: &Arc<PaneShared>) {
        self.panes.lock().unwrap().push(Arc::downgrade(pane));
    }
}

/// Post a system notification: "<dir>: done / waiting for input". Several panes changing in the same tick are merged into one
fn notify_attention(items: &[(vg_core::SessionStatus, String)]) {
    let body = items.iter().map(|(s, name)| vg_core::tr!("{name}:{}", "{name}: {}", s.label())).collect::<Vec<_>>().join("\n");
    let waiting = items.iter().any(|(s, _)| *s == vg_core::SessionStatus::Waiting);
    let title = if waiting {
        vg_core::i18n::t("CompassOne · 等你输入", "CompassOne · Waiting for you")
    } else {
        vg_core::i18n::t("CompassOne · 已完成", "CompassOne · Done")
    };
    crate::notify::send(title, &body);
}

/// Clean up status files left by App instances that have exited (no chance to delete when force-killed). File names start with the creating process's pid
pub fn clean_stale_state_files() {
    let Ok(entries) = std::fs::read_dir(vg_core::paths::run_dir()) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.split('-').next().and_then(|p| p.parse::<u32>().ok()) else { continue };
        if pid != std::process::id() && !process_alive(pid) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    // Signal 0 only checks whether the process exists; EPERM means it exists but belongs to someone else
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    alive || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn process_alive(_pid: u32) -> bool {
    true // conservative: don't delete when unsure
}
