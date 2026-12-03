//! Background thread for usage insights: periodically scans Claude Code session records and maintains the ledger; the panel gets processed data from here.
//!
//! Three triggers: at startup, catch up if more than one period has passed since the last successful scan; once per period while running (judged by wall clock;
//! the thread doesn't run during sleep); and always once when the panel opens. Scanning happens on this thread, so it doesn't stall the UI or the monitor thread.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vg_core::insights::{claude, ledger, scan, TurnRecord};

/// Snapshot the panel reads
#[derive(Default, Clone)]
pub struct Snapshot {
    pub records: Arc<Vec<TurnRecord>>,
    /// Scanning in progress: (files processed, total)
    pub progress: Option<(usize, usize)>,
    pub last_scan_ms: Option<i64>,
    pub error: Option<String>,
    /// The Claude Code version seen in the records is newer than the verified one
    pub unverified_version: Option<String>,
    /// Incremented each time the data changes; the panel uses it to decide whether to recompute aggregates
    pub generation: u64,
}

enum Msg {
    ScanNow,
    Period(u32),
    Background(bool),
    Clear,
}

pub struct Insights {
    state: Arc<Mutex<Snapshot>>,
    tx: Sender<Msg>,
}

impl Insights {
    /// `background`: whether to scan periodically (when turned off in settings, scan only when the panel opens)
    pub fn start(ctx: egui::Context, period_minutes: u32, background: bool) -> Insights {
        Self::start_with(ctx, claude::projects_root(), ledger::usage_dir(), period_minutes, background)
    }

    pub fn start_with(ctx: egui::Context, source: PathBuf, dir: PathBuf, period_minutes: u32, background: bool) -> Insights {
        let state = Arc::new(Mutex::new(Snapshot::default()));
        let (tx, rx) = mpsc::channel();
        let shared = state.clone();
        std::thread::Builder::new()
            .name("insights".into())
            .spawn(move || {
                let mut background = background;
                let mut period = period_ms(period_minutes);
                reload(&shared, &dir, &ctx);
                let mut want = background && scan::due(&dir, period);
                loop {
                    if want {
                        run_scan(&shared, &source, &dir, &ctx);
                        want = false;
                    }
                    match rx.recv_timeout(Duration::from_secs(60)) {
                        Ok(Msg::ScanNow) => want = true,
                        Ok(Msg::Period(m)) => period = period_ms(m),
                        Ok(Msg::Background(on)) => {
                            background = on;
                            want = on && scan::due(&dir, period);
                        }
                        Ok(Msg::Clear) => {
                            if let Err(e) = ledger::clear(&dir) {
                                shared.lock().unwrap().error = Some(vg_core::tr!("清除失败:{e}", "Couldn't clear: {e}"));
                            }
                            reload(&shared, &dir, &ctx);
                        }
                        Err(RecvTimeoutError::Timeout) => want = background && scan::due(&dir, period),
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .expect("spawn insights thread");
        Insights { state, tx }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state.lock().unwrap().clone()
    }

    /// For screenshots / tests: replace with the given data directly
    #[cfg(test)]
    pub fn replace(&self, snap: Snapshot) {
        let mut s = self.state.lock().unwrap();
        let generation = s.generation + 1;
        *s = Snapshot { generation, ..snap };
    }

    pub fn scan_now(&self) {
        let _ = self.tx.send(Msg::ScanNow);
    }

    pub fn set_period(&self, minutes: u32) {
        let _ = self.tx.send(Msg::Period(minutes));
    }

    pub fn set_background(&self, on: bool) {
        let _ = self.tx.send(Msg::Background(on));
    }

    pub fn clear(&self) {
        let _ = self.tx.send(Msg::Clear);
    }
}

fn period_ms(minutes: u32) -> i64 {
    minutes.max(5) as i64 * 60_000
}

fn run_scan(shared: &Arc<Mutex<Snapshot>>, source: &std::path::Path, dir: &std::path::Path, ctx: &egui::Context) {
    shared.lock().unwrap().progress = Some((0, 0));
    ctx.request_repaint();
    let mut last_paint = std::time::Instant::now();
    let result = scan::scan(source, dir, |done, total| {
        shared.lock().unwrap().progress = Some((done, total));
        if last_paint.elapsed() > Duration::from_millis(200) {
            ctx.request_repaint();
            last_paint = std::time::Instant::now();
        }
    });
    {
        let mut s = shared.lock().unwrap();
        s.progress = None;
        match result {
            Ok(report) => {
                s.error = None;
                s.unverified_version = report
                    .newest_version
                    .filter(|v| scan::newer(v, claude::VERIFIED_VERSION));
            }
            Err(e) => s.error = Some(vg_core::tr!("整理失败:{e}", "Couldn't process usage data: {e}")),
        }
    }
    reload(shared, dir, ctx);
}

fn reload(shared: &Arc<Mutex<Snapshot>>, dir: &std::path::Path, ctx: &egui::Context) {
    let records = ledger::load(dir, 0);
    let last = ledger::Cursors::load(dir).last_scan_ms;
    let mut s = shared.lock().unwrap();
    s.records = Arc::new(records);
    s.last_scan_ms = last;
    s.generation += 1;
    ctx.request_repaint();
}
