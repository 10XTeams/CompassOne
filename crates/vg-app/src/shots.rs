//! UI screenshots: renders PNGs off-screen with the real App (real shell) + wgpu, for checking visuals one by one. Skipped by default; run manually:
//!   VG_SHOTS=/tmp/shots cargo test -p vg-app shots -- --ignored --nocapture
//! Starts a shell in your real environment (reads your zsh config), read-only: session recording off, settings not saved.

use std::path::{Path, PathBuf};
use std::time::Duration;

use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;

use super::{CompassOneApp, VoiceUi};

const SIZE: [f32; 2] = [1120.0, 700.0];

fn settle(h: &mut Harness<'_, CompassOneApp>, total: Duration) {
    let step = Duration::from_millis(50);
    let mut waited = Duration::ZERO;
    while waited < total {
        h.step();
        std::thread::sleep(step);
        waited += step;
    }
    h.step();
}

fn save(h: &mut Harness<'_, CompassOneApp>, dir: &Path, name: &str) {
    let img = h.render().expect("wgpu render");
    let path = dir.join(format!("{name}.png"));
    img.save(&path).unwrap();
    eprintln!("saved {}", path.display());
}

fn type_demo(app: &CompassOneApp, repo: &Path) {
    let s = app.active_session().unwrap();
    s.write(format!("cd '{}' && clear && ls -G && git log --oneline -5 --color=always\r", repo.display()).into_bytes());
}

#[test]
#[ignore]
fn shots() {
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");

    let mut h = Harness::builder()
        .with_size(SIZE)
        .with_pixels_per_point(2.0)
        .wgpu()
        .build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app
        });
    settle(&mut h, Duration::from_secs(2));
    type_demo(h.state(), &repo);
    settle(&mut h, Duration::from_secs(2));
    h.state().active_session().unwrap().type_text("可以讲话吗？Mixed 中英文 baseline 对齐 check");
    settle(&mut h, Duration::from_millis(800));
    save(&mut h, &dir, "01-main");

    h.state_mut().set_status("已上屏:可以讲话吗？Mixed 中英文 baseline 对齐 check", false);
    settle(&mut h, Duration::from_millis(200));
    save(&mut h, &dir, "02-status");

    // Recording: simulate the level of someone speaking
    let levels: Vec<f32> = (0..super::chrome::WAVE_BARS).map(|i| 0.02 + 0.10 * ((i as f32 * 0.9).sin().abs() * (i as f32 / 9.0).cos().abs())).collect();
    h.state_mut().preview_voice = Some(VoiceUi::Recording { secs: 3.4, levels });
    settle(&mut h, Duration::from_millis(200));
    save(&mut h, &dir, "02b-recording");
    h.state_mut().preview_voice = Some(VoiceUi::Working("识别中…".into()));
    settle(&mut h, Duration::from_millis(200));
    save(&mut h, &dir, "02c-working");
    h.state_mut().preview_voice = None;

    h.state_mut().show_settings = true;
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "03-settings");
    use crate::settings_ui::Tab;
    for (tab, name) in [
        (Tab::Terminal, "03a-settings-terminal"),
        (Tab::Appearance, "03b-settings-appearance"),
        (Tab::Voice, "03c-settings-voice"),
        (Tab::Loader, "03d2-settings-loader"),
        (Tab::Data, "03e-settings-data"),
    ] {
        crate::settings_ui::select_tab(&h.ctx, tab);
        settle(&mut h, Duration::from_millis(200));
        save(&mut h, &dir, name);
    }
    // Extra endpoint settings shown when the HTTP engine is selected
    crate::settings_ui::select_tab(&h.ctx, Tab::Voice);
    let ctx = h.ctx.clone();
    h.state_mut().settings.voice_engine = Some("http".into());
    h.state_mut().reload_config(&ctx);
    settle(&mut h, Duration::from_millis(200));
    save(&mut h, &dir, "03c2-settings-voice-http");
    h.state_mut().settings.voice_engine = None;
    h.state_mut().reload_config(&ctx);
    crate::settings_ui::select_tab(&h.ctx, Tab::Voice);
    h.state_mut().show_settings = false;

    h.state_mut().toggle_loader();
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "04-loader");
    h.state_mut().show_loader = false;

    h.state_mut().show_help = true;
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "05-help");
    h.state_mut().show_help = false;

    let ctx = h.ctx.clone();
    h.state_mut().split(&ctx, crate::split::Axis::Horizontal);
    h.state_mut().new_tab(&ctx);
    h.state_mut().ws.select_tab(0);
    h.state_mut().search_open = true;
    settle(&mut h, Duration::from_secs(2));
    save(&mut h, &dir, "06-split-tabs-search");
    h.state_mut().search_open = false;

    // Pane list: the top tab bar gives way to the list on the left
    h.state_mut().settings.show_sidebar = true;
    settle(&mut h, Duration::from_millis(300));
    save(&mut h, &dir, "06b-sidebar");
    h.state_mut().settings.show_sidebar = false;

    h.state_mut().set_status("识别失败:No whisper model found", true);
    h.state_mut().confirm_quit = true;
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "07-quit-error");

    h.state_mut().confirm_quit = false;

    h.state_mut().new_project = Some("my-new-app".into());
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "07b-new-project");
    h.state_mut().new_project = None;

    h.state_mut().add_project = Some(("/Users/me/code/website".into(), vg_core::settings::ProjectAgent::Antigravity));
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "07c-add-project");
    h.state_mut().add_project = None;

    for theme in ["light", "dracula"] {
        h.state_mut().config.theme_name = theme.into();
        let t = h.state().config.theme();
        crate::style::apply(&h.ctx, &t);
        h.state_mut().set_status("已上屏:git status", false);
        settle(&mut h, Duration::from_millis(400));
        save(&mut h, &dir, &format!("08-theme-{theme}"));
    }
    h.state_mut().show_settings = true;
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "09-settings-dracula");
    // kittest doesn't call on_exit: release the whisper model manually, otherwise the Metal backend aborts at process exit
    drop(h);
    vg_voice::shutdown();
}

fn quick_buttons() -> Vec<vg_core::settings::QuickButton> {
    use vg_core::settings::QuickButton;
    vec![
        QuickButton { label: "状态".into(), text: "git status".into(), run: false },
        QuickButton { label: "回显".into(), text: "echo vg-quick-$((40+2))".into(), run: true },
        QuickButton { label: String::new(), text: "cargo test --workspace".into(), run: true },
    ]
}

/// Clicking a status-bar quick button: content goes into the current pane; ones with "Return" checked execute, others only type without executing
#[test]
fn quick_button_types_into_active_pane() {
    let mut h = Harness::builder().with_size(SIZE).build_eframe(|cc| {
        let mut app = CompassOneApp::new(cc);
        app.settings.save_history = false;
        app.settings.quick_buttons = quick_buttons();
        app
    });
    let wait_for = |h: &mut Harness<'_, CompassOneApp>, want: &str| {
        for _ in 0..100 {
            h.step();
            if h.state().active_session().unwrap().screen_tail(40).contains(want) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    };
    settle(&mut h, Duration::from_secs(1));
    h.get_by_label("回显").click();
    // The computed 42 only appears if it actually executed
    assert!(wait_for(&mut h, "vg-quick-42"), "回车执行的按钮应当执行命令");
    h.get_by_label("状态").click();
    assert!(wait_for(&mut h, "git status"), "按钮内容应输入到窗格");
    settle(&mut h, Duration::from_millis(500));
    let tail = h.state().active_session().unwrap().screen_tail(40);
    assert!(!tail.contains("On branch") && !tail.contains("not a git repository"), "没勾回车的按钮不应执行:\n{tail}");
    drop(h);
    vg_voice::shutdown();
}

/// Screenshots of the status-bar quick buttons and the settings page: VG_SHOTS=/tmp/shots cargo test -p vg-app quick_buttons_shots -- --ignored
#[test]
#[ignore]
fn quick_buttons_shots() {
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = Harness::builder()
        .with_size(SIZE)
        .with_pixels_per_point(2.0)
        .wgpu()
        .build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app.settings.quick_buttons = quick_buttons();
            app
        });
    settle(&mut h, Duration::from_secs(2));
    save(&mut h, &dir, "10-quick-buttons");
    h.state_mut().show_settings = true;
    crate::settings_ui::select_tab(&h.ctx, crate::settings_ui::Tab::Terminal);
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "10b-quick-buttons-settings");
    drop(h);
    vg_voice::shutdown();
}

/// Regression: once the "新建项目" (New project) popup is open, keyboard input must go into its input box, not be grabbed by the terminal pane
#[test]
fn new_project_dialog_takes_keyboard() {
    let mut h = Harness::builder().with_size(SIZE).build_eframe(|cc| {
        let mut app = CompassOneApp::new(cc);
        app.settings.save_history = false;
        app
    });
    for _ in 0..3 {
        h.step();
    }
    assert!(h.ctx.memory(|m| m.focused()).is_some(), "终端窗格起来后应持有焦点");
    h.state_mut().new_project = Some(String::new());
    h.state_mut().new_project_focus = true;
    h.step();
    h.input_mut().events.push(egui::Event::Text("demo".into()));
    h.step();
    h.step();
    assert_eq!(h.state().new_project.as_deref(), Some("demo"));
    drop(h);
    vg_voice::shutdown();
}

/// A folder already open in a tab is detected (skipping the active tab when asked), and the warning popup closes on Escape without opening anything
#[test]
fn open_dir_already_open_warns() {
    use crate::app::{OpenAction, PendingOpen};
    let mut h = Harness::builder().with_size(SIZE).build_eframe(|cc| {
        let mut app = CompassOneApp::new(cc);
        app.settings.save_history = false;
        app
    });
    for _ in 0..3 {
        h.step();
    }
    let dir = h.state().ws.active_pane().and_then(|p| p.session.current_directory()).expect("shell 应已启动");
    assert_eq!(h.state().tabs_in_dir(&dir, false), vec![0]);
    assert!(h.state().tabs_in_dir(&dir, true).is_empty(), "跳过当前标签页时不算");
    assert!(h.state().tabs_in_dir(std::path::Path::new("/nonexistent-compassone"), false).is_empty());
    h.state_mut().open_dir_confirm = Some(PendingOpen { dir, action: OpenAction::Favorite, tabs: vec![0] });
    h.step();
    h.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    assert!(h.state().open_dir_confirm.is_none());
    assert_eq!(h.state().ws.tabs.len(), 1);
    drop(h);
    vg_voice::shutdown();
}

/// Regression: dividers can be dragged with the mouse, double-click restores equal split; Cmd+Shift+Return zooms / restores; dragging a divider doesn't create a selection in the terminal
#[test]
fn drag_divider_resizes_and_zoom_toggles() {
    use crate::split::Axis;
    use egui::{Event, PointerButton, Pos2};

    // 1/60 s per step: the default 0.25 s per step makes two clicks exceed the 0.3 s double-click window
    let mut h = Harness::builder().with_size(SIZE).with_step_dt(1.0 / 60.0).build_eframe(|cc| {
        let mut app = CompassOneApp::new(cc);
        app.settings.save_history = false;
        app.settings.show_sidebar = false;
        app
    });
    h.step();
    let ctx = h.ctx.clone();
    h.state_mut().split(&ctx, Axis::Horizontal);
    h.step();
    h.step();
    let widths = |h: &Harness<'_, CompassOneApp>| -> Vec<f32> {
        let tab = h.state().ws.active_tab().unwrap();
        let area = egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 500.0));
        tab.root.frames(area, 1.0).iter().map(|(_, r)| r.width()).collect()
    };
    assert!((widths(&h)[0] - widths(&h)[1]).abs() < 0.01, "刚分出来是等分");

    // Sweep across the window's middle line; where the cursor becomes a left-right arrow is the divider
    let y = SIZE[1] / 2.0;
    let mut found = None;
    for x in (400..720).map(|x| x as f32) {
        h.input_mut().events.push(Event::PointerMoved(Pos2::new(x, y)));
        h.step();
        if h.output().platform_output.cursor_icon == egui::CursorIcon::ResizeHorizontal {
            found = Some(x);
            break;
        }
    }
    let x0 = found.expect("中线附近应有可拖动的分隔线");

    let at = |x: f32, pressed| Event::PointerButton {
        pos: Pos2::new(x, y),
        button: PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    h.input_mut().events.push(at(x0, true));
    h.step();
    for i in 1..=10 {
        h.input_mut().events.push(Event::PointerMoved(Pos2::new(x0 - 20.0 * i as f32, y)));
        h.step();
    }
    h.input_mut().events.push(at(x0 - 200.0, false));
    h.step();
    let w = widths(&h);
    assert!(w[0] < w[1] - 100.0, "向左拖 200 点后左格应明显变窄:{w:?}");
    for pane in h.state().ws.panes.values() {
        assert!(pane.session.term.lock().selection.is_none(), "拖分隔线不应在终端里拉出选区");
    }

    // Double-click the divider at its new position: restore equal split
    let x1 = x0 - 200.0;
    h.input_mut().events.push(Event::PointerMoved(Pos2::new(x1, y)));
    h.step();
    for _ in 0..2 {
        h.input_mut().events.push(at(x1, true));
        h.step();
        h.input_mut().events.push(at(x1, false));
        h.step();
    }
    let w = widths(&h);
    assert!((w[0] - w[1]).abs() < 0.01, "双击后应恢复等分:{w:?}");

    // Zoom / restore
    let zoom = crate::shortcuts::Action::ToggleZoom.shortcuts()[0];
    let press = |h: &mut Harness<'_, CompassOneApp>| {
        h.input_mut().events.push(Event::Key {
            key: zoom.logical_key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: zoom.modifiers,
        });
        h.step();
    };
    press(&mut h);
    assert!(h.state().ws.active_tab().unwrap().is_zoomed());
    press(&mut h);
    assert!(!h.state().ws.active_tab().unwrap().is_zoomed());
    drop(h);
    vg_voice::shutdown();
}

/// The "下载语音模型" (Download voice model) popup: screenshots of the choose / progress / cancel states, downloading part of the base model over the real network (including system proxy).
/// Full download, resume and mirror switching are covered by vg-core's local-server tests; this verifies the real download source and the UI.
/// Points HOME at a temp directory under VG_SHOTS, leaving your real model directory and settings alone. Repeated runs resume the previous .part.
///   VG_SHOTS=/tmp/shots cargo test -p vg-app model_download_shots -- --ignored --nocapture
#[test]
#[ignore]
fn model_download_shots() {
    use vg_core::model_download::Phase;
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    // This test only runs on its own (#[ignore] + name filter); no other thread is reading env vars
    std::env::set_var("HOME", &home);
    let part = home.join(".config/compassone/models/ggml-base.bin.part");
    let had = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);

    let mut h = Harness::builder()
        .with_size(SIZE)
        .with_pixels_per_point(2.0)
        .wgpu()
        .build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app
        });
    // With whisper compiled in, an empty HOME (no model) should pop the dialog automatically at startup; otherwise open it manually to see the UI
    if vg_voice::HAS_WHISPER {
        assert!(h.state().show_model_dialog, "首次启动没有模型,应自动弹出下载窗口");
    }
    h.state_mut().show_model_dialog = true;
    h.state_mut().model_choice = 3; // base,148 MB
    settle(&mut h, Duration::from_millis(500));
    save(&mut h, &dir, "model-1-choose");

    h.input_mut().events.push(egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    let started = std::time::Instant::now();
    let mut first_seen = None;
    loop {
        settle(&mut h, Duration::from_millis(250));
        let phase = h.state().model_download.as_ref().map(|d| d.phase());
        if let Some(Phase::Downloading { done, .. }) = phase {
            let first = *first_seen.get_or_insert(done);
            if done >= first + 1_000_000 {
                break;
            }
        }
        if let Some(Phase::Failed(e)) = &phase {
            panic!("download failed: {e}");
        }
        assert!(started.elapsed() < Duration::from_secs(180), "no progress: {phase:?}");
    }
    let first = first_seen.unwrap();
    eprintln!("had {had} bytes on disk; first progress report at {first}");
    assert!(first >= had, "应接着已有的 {had} 字节下,而不是从头开始(首次报告 {first})");
    save(&mut h, &dir, "model-2-progress");

    h.state().model_download.as_ref().unwrap().cancel();
    settle(&mut h, Duration::from_secs(1));
    assert_eq!(h.state().model_download.as_ref().map(|d| d.phase()), Some(Phase::Cancelled));
    assert!(std::fs::metadata(&part).unwrap().len() > had, "取消后已下载的部分保留");
    save(&mut h, &dir, "model-3-cancelled");
    drop(h);
    vg_voice::shutdown();
}

/// The three tabs of the usage insights panel. Sample data is injected by default; set VG_INSIGHTS_LEDGER=<ledger dir> to read that real ledger.
///   VG_SHOTS=/tmp/shots cargo test -p vg-app insights_shots -- --ignored --nocapture
#[test]
#[ignore]
fn insights_shots() {
    use crate::insights_panel::Tab;
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = Harness::builder()
        .with_size([1120.0, 900.0])
        .with_pixels_per_point(2.0)
        .wgpu()
        .build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app
        });
    settle(&mut h, Duration::from_millis(800));
    let now = vg_core::insights::time::now_ms();
    let snap = match std::env::var_os("VG_INSIGHTS_LEDGER") {
        Some(ledger) => crate::insights::Snapshot {
            records: std::sync::Arc::new(vg_core::insights::ledger::load(std::path::Path::new(&ledger), 0)),
            last_scan_ms: Some(now),
            ..Default::default()
        },
        None => crate::insights_panel::sample_snapshot(now),
    };
    h.state().insights.replace(snap);
    for (tab, name) in [(Tab::Advice, "insights-1-advice"), (Tab::Usage, "insights-2-usage"), (Tab::Sessions, "insights-3-sessions")] {
        h.state_mut().insights_panel.open(tab, None);
        h.state_mut().show_insights = true;
        settle(&mut h, Duration::from_millis(300));
        save(&mut h, &dir, name);
    }
    // Expand a session and scroll down: headers should stick to the top (outer sessions header + inner turns header stacked)
    h.state_mut().insights_panel.expand_first_session();
    settle(&mut h, Duration::from_millis(300));
    h.input_mut().events.push(egui::Event::PointerMoved(egui::pos2(560.0, 450.0)));
    h.run_steps(2);
    for _ in 0..6 {
        h.input_mut().events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -30.0), modifiers: egui::Modifiers::NONE, phase: egui::TouchPhase::Move });
        h.run_steps(1);
    }
    settle(&mut h, Duration::from_millis(600));
    save(&mut h, &dir, "insights-4-sessions-scrolled");
}


fn remote_app(h_size: [f32; 2]) -> Harness<'static, CompassOneApp> {
    let mut h = Harness::builder()
        .with_size(h_size)
        .with_pixels_per_point(2.0)
        .wgpu()
        .build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app.settings.remote_enabled = true;
            // A free port, not competing for 8787 with a CompassOne that's really running (not 0: the popup's port field
            // would clamp it to its minimum and restart the listener there)
            app.settings.remote_port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            // Listen only on 127.0.0.1, keep the certificate in memory only, don't touch the real config directory
            app.remote.loopback_only = true;
            app.sync_remote();
            app
        });
    settle(&mut h, Duration::from_secs(2));
    h
}

fn phone_post(port: u16, token: &str, body: &str) -> String {
    let req = format!("POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    vg_remote::test_client::request(std::net::SocketAddr::from(([127, 0, 0, 1], port)), &req).unwrap()
}

/// Pair a browser with the App's current code; returns its token
fn phone_pair(h: &Harness<'_, CompassOneApp>, port: u16) -> String {
    let vg_link::devices::Code::Active { code, .. } = h.state().remote.devices.code() else { panic!("locked") };
    let body = serde_json::json!({ "code": code, "name": "iPhone · Safari" }).to_string();
    let req = format!("POST /api/pair HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    let reply = vg_remote::test_client::request(std::net::SocketAddr::from(([127, 0, 0, 1], port)), &req).unwrap();
    let json: serde_json::Value = serde_json::from_str(&reply[reply.find("\r\n\r\n").unwrap() + 4..]).unwrap();
    json["token"].as_str().expect("token").to_string()
}

/// Text sent from the phone must land in the specified pane; with a wrong token nothing gets written
#[test]
fn phone_input_reaches_pane() {
    let mut h = remote_app(SIZE);
    let port = h.state().remote.server.as_ref().expect("server running").port();
    let pane = h.state().ws.active_pane_id().unwrap();
    let token = phone_pair(&h, port);

    let bad = phone_post(port, "ffffffffffffffffffffffffffffffff", &format!(r#"{{"type":"text","pane":{pane},"text":"echo NOPE","enter":true}}"#));
    assert!(bad.starts_with("HTTP/1.1 403"), "{bad}");

    let ok = phone_post(port, &token, &format!(r#"{{"type":"text","pane":{pane},"text":"echo from-phone-$((40+2))","enter":true}}"#));
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    settle(&mut h, Duration::from_secs(2));
    let screen = h.state().active_session().unwrap().screen_tail(40);
    assert!(screen.contains("from-phone-42"), "{screen}");
    assert!(!screen.contains("NOPE"), "{screen}");
    drop(h);
    vg_voice::shutdown();
}

/// Keys typed on the page go through the shared key table; `/api/state` carries the colored screen and the pane list
#[test]
fn phone_keys_and_colored_state() {
    let mut h = remote_app(SIZE);
    let port = h.state().remote.server.as_ref().expect("server running").port();
    let pane = h.state().ws.active_pane_id().unwrap();
    let token = phone_pair(&h, port);
    let body = format!(r#"{{"type":"input","pane":{pane},"events":[{{"text":"echo keys-$((20+1))x"}},{{"key":"Backspace"}},{{"key":"Enter"}}]}}"#);
    let ok = phone_post(port, &token, &body);
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    settle(&mut h, Duration::from_secs(2));
    let screen = h.state().active_session().unwrap().screen_tail(40);
    assert!(screen.lines().any(|l| l.trim() == "keys-21"), "{screen}");

    let req = format!("GET /api/state HTTP/1.1\r\nX-VG-Token: {token}\r\n\r\n");
    let reply = vg_remote::test_client::request(std::net::SocketAddr::from(([127, 0, 0, 1], port)), &req).unwrap();
    let json: serde_json::Value = serde_json::from_str(&reply[reply.find("\r\n\r\n").unwrap() + 4..]).unwrap();
    assert_eq!(json["pane"], pane);
    assert!(json["version"].is_string());
    assert!(json["panes"].as_array().unwrap().iter().any(|p| p["id"] == pane && p["active"] == true));
    let theme = h.state().config.theme();
    let bg = theme.background;
    assert_eq!(json["screen"]["bg"], serde_json::json!([bg.0, bg.1, bg.2]));
    assert!(json["screen"]["lines"].to_string().contains("keys-21"));

    // "Show on computer" from the page switches the active pane
    let ctx = h.ctx.clone();
    h.state_mut().split(&ctx, crate::split::Axis::Horizontal);
    settle(&mut h, Duration::from_millis(500));
    assert_ne!(h.state().ws.active_pane_id(), Some(pane));
    let ok = phone_post(port, &token, &format!(r#"{{"type":"focus","pane":{pane}}}"#));
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    settle(&mut h, Duration::from_millis(500));
    assert_eq!(h.state().ws.active_pane_id(), Some(pane));
    drop(h);
    vg_voice::shutdown();
}

#[test]
#[ignore]
fn remote_shots() {
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = remote_app(SIZE);
    h.state_mut().show_remote = true;
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "11-remote");
    let port = h.state().remote.server.as_ref().unwrap().port();
    let token = phone_pair(&h, port);
    let pane = h.state().ws.active_pane_id().unwrap();
    phone_post(port, &token, &format!(r#"{{"type":"input","pane":{pane},"events":[{{"key":"Enter"}}]}}"#));
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "12-remote-web-device");
    drop(h);
    vg_voice::shutdown();
}

/// UI audit (backlog/ui-audit.md): whether the main UI and popups overlap or get clipped with a small window + long error
#[test]
#[ignore]
fn small_window_shots() {
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    for size in [[640.0, 420.0], [820.0, 520.0]] {
        let tag = format!("{}x{}", size[0], size[1]);
        let mut h = Harness::builder()
            .with_size(size)
            .with_pixels_per_point(2.0)
            .wgpu()
            .build_eframe(|cc| {
                let mut app = CompassOneApp::new(cc);
                app.settings.save_history = false;
                app.settings.quick_buttons = quick_buttons();
                app
            });
        settle(&mut h, Duration::from_secs(2));
        h.state_mut().set_status(
            "识别失败:no microphone found (check the input device and microphone permission) —— 这是一条很长很长的报错,用来看会不会盖住按钮",
            true,
        );
        settle(&mut h, Duration::from_millis(300));
        save(&mut h, &dir, &format!("20-{tag}-status"));
        h.state_mut().preview_voice = Some(VoiceUi::Unconfigured("no engine".into()));
        settle(&mut h, Duration::from_millis(200));
        save(&mut h, &dir, &format!("20b-{tag}-unconfigured"));
        h.state_mut().preview_voice = None;

        use crate::settings_ui::Tab;
        h.state_mut().show_settings = true;
        for tab in Tab::ALL {
            crate::settings_ui::select_tab(&h.ctx, tab);
            settle(&mut h, Duration::from_millis(250));
            save(&mut h, &dir, &format!("21-{tag}-settings-{tab:?}"));
        }
        h.state_mut().show_settings = false;
        h.state_mut().show_help = true;
        settle(&mut h, Duration::from_millis(300));
        save(&mut h, &dir, &format!("22-{tag}-help"));
        h.state_mut().show_help = false;
        h.state_mut().toggle_loader();
        settle(&mut h, Duration::from_millis(300));
        save(&mut h, &dir, &format!("23-{tag}-loader"));
        h.state_mut().show_loader = false;
        drop(h);
    }
}

/// English UI: main UI, settings pages, shortcut table, loader, model download, phone input - check the English fits and no Chinese was left untranslated
#[test]
#[ignore]
fn english_shots() {
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    for size in [SIZE, [820.0, 520.0]] {
        let tag = format!("{}x{}", size[0], size[1]);
        let mut h = Harness::builder()
            .with_size(size)
            .with_pixels_per_point(2.0)
            .wgpu()
            .build_eframe(|cc| {
                let mut app = CompassOneApp::new(cc);
                app.settings.save_history = false;
                app.settings.quick_buttons = quick_buttons();
                app
            });
        // Switch only this thread, not affecting tests running in parallel that assert Chinese text
        vg_core::i18n::set_thread_lang(Some(vg_core::i18n::Lang::En));
        settle(&mut h, Duration::from_secs(2));
        h.state_mut().set_status("This is a long status message to check truncation next to the status bar buttons", true);
        settle(&mut h, Duration::from_millis(300));
        save(&mut h, &dir, &format!("en-{tag}-01-main"));
        h.state_mut().preview_voice = Some(VoiceUi::Unconfigured("no engine".into()));
        settle(&mut h, Duration::from_millis(200));
        save(&mut h, &dir, &format!("en-{tag}-02-unconfigured"));
        h.state_mut().preview_voice = None;

        use crate::settings_ui::Tab;
        h.state_mut().show_settings = true;
        for tab in Tab::ALL {
            crate::settings_ui::select_tab(&h.ctx, tab);
            settle(&mut h, Duration::from_millis(250));
            save(&mut h, &dir, &format!("en-{tag}-03-settings-{tab:?}"));
        }
        h.state_mut().show_settings = false;
        h.state_mut().show_help = true;
        settle(&mut h, Duration::from_millis(300));
        save(&mut h, &dir, &format!("en-{tag}-04-help"));
        h.state_mut().show_help = false;
        h.state_mut().toggle_loader();
        settle(&mut h, Duration::from_millis(300));
        save(&mut h, &dir, &format!("en-{tag}-05-loader"));
        h.state_mut().show_loader = false;
        h.state_mut().show_model_dialog = true;
        settle(&mut h, Duration::from_millis(300));
        save(&mut h, &dir, &format!("en-{tag}-06-model"));
        h.state_mut().show_model_dialog = false;
        h.state_mut().show_remote = true;
        settle(&mut h, Duration::from_millis(300));
        save(&mut h, &dir, &format!("en-{tag}-07-remote"));
        h.state_mut().show_remote = false;
        drop(h);
    }
    vg_core::i18n::set_thread_lang(None);
}

#[test]
fn files_preview_only_on_single_pane_and_blocks_split() {
    use crate::split::Axis;
    let mut h = Harness::builder().with_size(SIZE).build_eframe(|cc| {
        let mut app = CompassOneApp::new(cc);
        app.settings.save_history = false;
        app
    });
    h.step();
    let ctx = h.ctx.clone();
    h.state_mut().toggle_files();
    h.step();
    assert!(h.state().files_pane().is_some(), "单窗格的标签页能打开");
    h.state_mut().split(&ctx, Axis::Horizontal);
    h.step();
    assert!(!h.state().ws.active_tab().unwrap().is_split(), "开着文件预览不能分屏");

    h.state_mut().toggle_files();
    h.state_mut().split(&ctx, Axis::Horizontal);
    h.step();
    assert!(h.state().ws.active_tab().unwrap().is_split());
    h.state_mut().toggle_files();
    h.step();
    assert!(h.state().files_pane().is_none(), "有分屏时打不开");
}

#[test]
fn json_watch_and_files_share_the_side_slot() {
    use super::files::Side;
    use crate::split::Axis;
    vg_core::settings::disable_saving();
    let mut h = Harness::builder().with_size(SIZE).build_eframe(|cc| {
        let mut app = CompassOneApp::new(cc);
        app.settings.save_history = false;
        app
    });
    h.step();
    let ctx = h.ctx.clone();
    let pane = h.state().ws.active_pane_id().unwrap();
    h.state_mut().toggle_watch();
    h.step();
    assert_eq!(h.state().watch_pane(), Some(pane), "单窗格能打开 JSON 监视");
    h.state_mut().split(&ctx, Axis::Horizontal);
    h.step();
    assert!(!h.state().ws.active_tab().unwrap().is_split(), "开着 JSON 监视不能分屏");

    h.state_mut().toggle_files();
    h.step();
    assert!(h.state().files_pane().is_some() && h.state().watch_pane().is_none(), "开文件预览会收起 JSON 监视");
    assert!(h.state().jwatch.views.contains_key(&pane), "收起的 JSON 监视保留状态");
    h.state_mut().toggle_watch();
    h.step();
    assert!(h.state().watch_pane().is_some() && h.state().files_pane().is_none(), "开 JSON 监视会收起文件预览");
    assert!(h.state().files.browsers.contains_key(&pane), "收起的文件预览保留状态");
    assert_eq!(h.state().files.shown.get(&pane), Some(&Side::Watch));

    h.state_mut().toggle_watch();
    h.step();
    assert!(h.state().watch_pane().is_none() && h.state().files_pane().is_none(), "再按一次就关掉");
    h.state_mut().split(&ctx, Axis::Horizontal);
    h.step();
    h.state_mut().toggle_watch();
    h.step();
    assert!(h.state().watch_pane().is_none(), "有分屏时打不开");
    assert!(!h.state().jwatch.views.contains_key(&pane), "窗格不再独占标签页时清掉状态");
}

/// JSON watch screenshots: a temp project with a shot.json that changes while watched
#[test]
#[ignore]
fn json_watch_shots() {
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    vg_core::settings::disable_saving();
    let proj = tempfile::tempdir().unwrap();
    let root = proj.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".claude")).unwrap();
    for s in ["T1_plain", "T2_blend"] {
        std::fs::create_dir_all(root.join(s).join("source/P01")).unwrap();
        std::fs::create_dir_all(root.join(s).join("source/P02")).unwrap();
        std::fs::write(root.join(s).join("source/P01/cast.json"), r#"{"portrait": "f0ed328cb48", "outfit": ["AUT-0036"]}"#).unwrap();
        std::fs::write(root.join(s).join("source/P02/cast.json"), r#"{"portrait": "a11", "outfit": []}"#).unwrap();
    }
    let shot = root.join("T2_blend/shot.json");
    std::fs::write(&shot, r#"{"title": "同一拍摄点 · 10 组镜头", "mode": "blend", "grade_rec": {"preset": "kodak_portra", "sat": -0.1, "contrast": 0.2}, "cameras": [{"id": "C01", "lens": 24}, {"id": "C02", "lens": 35}], "people": [{"tag": "A", "name": "长发女生"}]}"#).unwrap();

    let mut h = Harness::builder().with_size(SIZE).with_pixels_per_point(2.0).wgpu().build_eframe(|cc| {
        let mut app = CompassOneApp::new(cc);
        app.settings.save_history = false;
        app.settings.show_sidebar = false;
        app.jwatch.store = Default::default();
        app
    });
    settle(&mut h, Duration::from_secs(2));
    h.state().active_session().unwrap().write(format!("cd '{}' && clear && echo 'penn:shoot-design-grade recommend'\r", root.display()).into_bytes());
    settle(&mut h, Duration::from_secs(2));
    h.state_mut().toggle_watch();
    settle(&mut h, Duration::from_millis(300));
    save(&mut h, &dir, "watch-empty");

    {
        let app = h.state_mut();
        let pw = app.jwatch.store.project_mut(&root);
        pw.dir = "T2_blend".into();
        use vg_core::json_watch::WatchItem;
        pw.add(WatchItem { file: "{dir}/shot.json".into(), path: "grade_rec".into(), group: "shoot-design-grade".into() });
        pw.add(WatchItem { file: "{dir}/shot.json".into(), path: "cameras[*].lens".into(), group: "shoot-design-grade".into() });
        pw.add(WatchItem { file: "{dir}/source/P*/cast.json".into(), path: String::new(), group: "shoot-compose-prompt".into() });
        pw.add(WatchItem { file: "{dir}/stage/G3-grade.json".into(), path: String::new(), group: String::new() });
    }
    settle(&mut h, Duration::from_millis(1200));
    std::fs::write(&shot, r#"{"title": "同一拍摄点 · 10 组镜头", "mode": "blend", "grade_rec": {"preset": "kodak_portra", "sat": -0.15, "contrast": 0.2, "grain": 0.1}, "cameras": [{"id": "C01", "lens": 24}, {"id": "C02", "lens": 50}], "people": [{"tag": "A", "name": "长发女生"}]}"#).unwrap();
    settle(&mut h, Duration::from_millis(900));
    save(&mut h, &dir, "watch-right");

    h.state_mut().settings.json_watch_side = "left".into();
    settle(&mut h, Duration::from_millis(300));
    save(&mut h, &dir, "watch-left");

    h.state_mut().toggle_files();
    settle(&mut h, Duration::from_millis(300));
    std::fs::write(&shot, r#"{"title": "x", "grade_rec": {"preset": "fuji", "sat": 0}}"#).unwrap();
    settle(&mut h, Duration::from_millis(900));
    save(&mut h, &dir, "watch-badge");

    h.state_mut().toggle_watch();
    let pane = h.state().ws.active_pane_id().unwrap();
    h.state_mut().jwatch.adding = Some((pane, Default::default()));
    if let Some((_, f)) = h.state_mut().jwatch.adding.as_mut() {
        f.file = "{dir}/shot.json".into();
        f.path = "cameras[0]".into();
    }
    settle(&mut h, Duration::from_millis(500));
    save(&mut h, &dir, "watch-add");

    // Recent tab, fed with transcript events as if Claude had touched these files
    {
        use vg_core::json_watch::transcript::{Event, Op};
        let now = vg_core::json_watch::poll::now_ms();
        let ev = |s: i64, op, p: &str, who: &str| Event { at_ms: now - s * 1000, op, path: root.join(p), who: who.into(), detail: String::new() };
        let v = h.state_mut().jwatch.views.get_mut(&pane).unwrap();
        v.events = vec![
            ev(5, Op::Edit, "T2_blend/shot.json", "penn:shoot-design-grade"),
            ev(9, Op::Read, "T2_blend/source/P01/cast.json", "penn:shoot-compose-prompt"),
            ev(30, Op::Bash, "T2_blend/stage/G3-grade.json", "penn:blender-shoot"),
            ev(40, Op::Read, "T2_blend/shot.json", "penn:blender-shoot"),
        ];
    }
    if let Some((_, f)) = h.state_mut().jwatch.adding.as_mut() {
        f.tab = super::json_watch_panel::AddTab::Recent;
    }
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "watch-add-recent");
    h.state_mut().jwatch.adding = None;
    h.state_mut().watch_open_detail(pane, shot.clone(), "grade_rec");
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "watch-detail");

    // The by-agent tab against a real project: VG_WATCH_PROJECT=<path> (and VG_WATCH_DIR, VG_WATCH_AGENT)
    if let Some(real) = std::env::var_os("VG_WATCH_PROJECT").map(PathBuf::from) {
        let sub = std::env::var("VG_WATCH_DIR").unwrap_or_default();
        let agent = std::env::var("VG_WATCH_AGENT").unwrap_or_else(|_| "shoot-design-grade".into());
        h.state_mut().jwatch.adding = None;
        h.state().active_session().unwrap().write(format!("cd '{}' && clear\r", real.display()).into_bytes());
        settle(&mut h, Duration::from_secs(1));
        h.state_mut().jwatch.store.project_mut(&real).dir = sub.clone();
        h.state_mut().open_watch_add(pane);
        if let Some((_, f)) = h.state_mut().jwatch.adding.as_mut() {
            f.pick(&agent, &real, &sub);
        }
        settle(&mut h, Duration::from_millis(600));
        save(&mut h, &dir, "watch-add-agent");
    }
}

#[test]
#[ignore]
fn files_shots() {
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let mut h = Harness::builder().with_size(SIZE).with_pixels_per_point(2.0).wgpu().build_eframe(|cc| {
        let mut app = CompassOneApp::new(cc);
        app.settings.save_history = false;
        app.settings.show_sidebar = false;
        app
    });
    settle(&mut h, Duration::from_secs(2));
    type_demo(h.state(), &repo);
    settle(&mut h, Duration::from_secs(2));
    h.state_mut().toggle_files();
    settle(&mut h, Duration::from_secs(1));
    save(&mut h, &dir, "files-list");
    h.state_mut().files.view = super::files::ViewMode::Icons;
    h.state_mut().files.sort = super::files::SortKey::Size;
    h.state_mut().files.ascending = false;
    settle(&mut h, Duration::from_millis(500));
    save(&mut h, &dir, "files-icons");
    h.state_mut().settings.files_show_hidden = true;
    h.state_mut().files.view = super::files::ViewMode::List;
    settle(&mut h, Duration::from_millis(500));
    save(&mut h, &dir, "files-hidden");
    h.state_mut().files.list_w = 560.0;
    h.state_mut().files.col_w = [70.0, 110.0, 90.0];
    settle(&mut h, Duration::from_millis(500));
    save(&mut h, &dir, "files-columns");
}

/// CLAUDE.md / AGENTS.md editor, opened in this repository
#[test]
#[ignore]
fn agent_docs_shots() {
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let mut h = Harness::builder().with_size(SIZE).with_pixels_per_point(2.0).wgpu().build_eframe(|cc| {
        let mut app = CompassOneApp::new(cc);
        app.settings.save_history = false;
        app
    });
    settle(&mut h, Duration::from_secs(2));
    type_demo(h.state(), &repo);
    settle(&mut h, Duration::from_secs(2));
    h.state_mut().toggle_agent_docs();
    settle(&mut h, Duration::from_millis(500));
    save(&mut h, &dir, "agent-docs");
}

/// Preview view: images, text and other files mixed in one folder. Images are converted from the App icon with sips (macOS only)
#[test]
#[ignore]
fn files_gallery_shots() {
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let demo = tmp.path().canonicalize().unwrap();
    let icon = repo.join("packaging/macos/AppIcon.png");
    std::fs::copy(&icon, demo.join("a-icon.png")).unwrap();
    for (name, fmt, args) in [("b-wide.jpg", "jpeg", vec!["-z", "300", "900"]), ("c-small.gif", "gif", vec!["-Z", "64"]), ("d-tall.png", "png", vec!["-z", "900", "300"])] {
        let ok = std::process::Command::new("sips")
            .args(["-s", "format", fmt])
            .args(&args)
            .arg(&icon)
            .arg("--out")
            .arg(demo.join(name))
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(ok, "sips {name}");
    }
    std::fs::copy(repo.join("README.zh-CN.md"), demo.join("e-readme.md")).unwrap();
    std::fs::write(demo.join("f-notes.txt"), "购物清单\n- 牛奶\n- 面包\n\nTODO: 给预览视图截图\n".repeat(6)).unwrap();
    std::fs::write(demo.join("g-data.bin"), [0u8, 1, 2, 3]).unwrap();
    std::fs::create_dir(demo.join("h-folder")).unwrap();

    let mut h = Harness::builder().with_size(SIZE).with_pixels_per_point(2.0).wgpu().build_eframe(|cc| {
        let mut app = CompassOneApp::new(cc);
        app.settings.save_history = false;
        app.settings.show_sidebar = false;
        app
    });
    settle(&mut h, Duration::from_secs(2));
    h.state().active_session().unwrap().write(format!("cd '{}' && clear && ls\r", demo.display()).into_bytes());
    settle(&mut h, Duration::from_secs(1));
    h.state_mut().toggle_files();
    h.state_mut().files.view = super::files::ViewMode::Gallery;
    settle(&mut h, Duration::from_secs(2));
    save(&mut h, &dir, "files-gallery-image");
    let pane = h.state().files_pane().unwrap();
    for (name, shot) in [("e-readme.md", "files-gallery-text"), ("b-wide.jpg", "files-gallery-wide"), ("c-small.gif", "files-gallery-small"), ("g-data.bin", "files-gallery-other")] {
        h.state_mut().files.browsers.get_mut(&pane).unwrap().set_picked(demo.join(name));
        settle(&mut h, Duration::from_secs(1));
        save(&mut h, &dir, shot);
    }
}

// ---------------------------------------------------------------------------------------------
// README demo GIF: renders frames of a scripted walkthrough (English UI) at a fixed frame rate.
//   VG_SHOTS=/tmp/demo cargo test -p vg-app --features whisper demo_frames -- --ignored --nocapture
//   then scripts/make-demo-gif.sh /tmp/demo
// Everything runs in a throwaway HOME: a clean prompt, demo repos and fake agent screens, no real paths or settings.
// The storyboard lives in docs/demo-script.md.

/// Seconds of UI time per output frame (12.5 fps)
const DEMO_DT: f32 = 0.08;

struct Reel {
    dir: PathBuf,
    frame: usize,
    captions: Vec<(f32, f32, String)>,
    open: Option<(f32, String)>,
    levels: std::collections::VecDeque<f32>,
}

impl Reel {
    fn t(&self) -> f32 {
        self.frame as f32 * DEMO_DT
    }

    /// One output frame: give the shells a moment, advance UI time by exactly DEMO_DT, save
    fn shot(&mut self, h: &mut Harness<'_, CompassOneApp>) {
        std::thread::sleep(Duration::from_millis(30));
        h.step();
        h.step();
        let img = h.render().expect("wgpu render");
        img.save(self.dir.join(format!("f{:04}.png", self.frame))).unwrap();
        self.frame += 1;
    }

    fn hold(&mut self, h: &mut Harness<'_, CompassOneApp>, secs: f32) {
        for _ in 0..(secs / DEMO_DT).round() as usize {
            self.shot(h);
        }
    }

    /// Start a caption card (ends the previous one)
    fn caption(&mut self, text: &str) {
        self.end_caption();
        self.open = Some((self.t(), text.into()));
    }

    fn end_caption(&mut self) {
        if let Some((start, text)) = self.open.take() {
            self.captions.push((start, self.t(), text));
        }
    }

    /// Hold the talk key: animated level meter + a live caption that grows word by word
    fn speak(&mut self, h: &mut Harness<'_, CompassOneApp>, words: &[&str], secs: f32) {
        let frames = (secs / DEMO_DT).round() as usize;
        let lead = 6; // a beat before the first word is heard
        for i in 0..frames {
            let k = self.frame as f32;
            let loud = 0.03 + 0.09 * ((k * 0.7).sin() * (k * 0.23).cos()).abs() + 0.02 * (k * 1.9).sin().abs();
            self.levels.push_back(if i < 2 { 0.01 } else { loud });
            while self.levels.len() > super::chrome::WAVE_BARS {
                self.levels.pop_front();
            }
            let mut levels: Vec<f32> = self.levels.iter().copied().collect();
            while levels.len() < super::chrome::WAVE_BARS {
                levels.insert(0, 0.01);
            }
            let heard = if i < lead { 0 } else { 1 + (i - lead) * words.len() / (frames - lead).max(1) };
            let app = h.state_mut();
            app.preview_voice = Some(VoiceUi::Recording { secs: i as f32 * DEMO_DT, levels });
            app.caption = (heard > 0).then(|| words[..heard.min(words.len())].join(" "));
            self.shot(h);
        }
        self.levels.clear();
    }

    fn write_captions(&mut self) {
        self.end_caption();
        let mut out = format!("total {:.2}\n", self.t());
        for (a, b, text) in &self.captions {
            out += &format!("{a:.2}\t{b:.2}\t{text}\n");
        }
        std::fs::write(self.dir.join("captions.tsv"), out).unwrap();
    }
}

fn idle_voice() -> VoiceUi {
    VoiceUi::Idle("large-v3-turbo".into())
}

/// Fake agent screens shown in the four status-light panes
const DEMO_SCREENS: [(&str, &str); 4] = [
    (
        "api-server",
        "\x1b[38;5;245m>\x1b[0m add rate limiting to the /login route\n\n\
         \x1b[38;5;114m●\x1b[0m Read(src/routes/auth.rs)\n\
         \x1b[38;5;114m●\x1b[0m Update(src/middleware/rate_limit.rs)\n\
         \x1b[38;5;245m  └ Added 42 lines\x1b[0m\n\
         \x1b[38;5;114m●\x1b[0m Bash(cargo test)\n\
         \x1b[38;5;245m  └ Running 128 tests...\x1b[0m\n\n\
         \x1b[38;5;209m* Testing... (38s · esc to interrupt)\x1b[0m\n",
    ),
    (
        "web-app",
        "\x1b[38;5;245m>\x1b[0m upgrade react to 19 and fix the build\n\n\
         \x1b[38;5;114m●\x1b[0m Bash(npm install react@19 react-dom@19)\n\n\
         \x1b[38;5;215m┌──────────────────────────────────┐\x1b[0m\n\
         \x1b[38;5;215m│\x1b[0m \x1b[1mDo you want to proceed?\x1b[0m          \x1b[38;5;215m│\x1b[0m\n\
         \x1b[38;5;215m│\x1b[0m \x1b[38;5;75m> 1. Yes\x1b[0m                         \x1b[38;5;215m│\x1b[0m\n\
         \x1b[38;5;215m│\x1b[0m   2. No, tell it what to change  \x1b[38;5;215m│\x1b[0m\n\
         \x1b[38;5;215m└──────────────────────────────────┘\x1b[0m\n",
    ),
    (
        "docs",
        "\x1b[38;5;245m>\x1b[0m rewrite the quickstart for v2\n\n\
         \x1b[38;5;114m●\x1b[0m Update(docs/quickstart.md)\n\
         \x1b[38;5;245m  └ +86 -41\x1b[0m\n\
         \x1b[38;5;114m●\x1b[0m Done. The quickstart now covers brew\n  install, first launch and the model download.\n",
    ),
    (
        "infra",
        "\x1b[38;5;245m>\x1b[0m has staging drifted from main?\n\n\
         \x1b[38;5;114m●\x1b[0m Bash(terraform plan -no-color)\n\
         \x1b[38;5;245m  └ No changes. Infrastructure matches.\x1b[0m\n\
         \x1b[38;5;114m●\x1b[0m Staging matches main, nothing to apply.\n",
    ),
];

fn sh(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new(args[0])
        .args(&args[1..])
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Demo")
        .env("GIT_AUTHOR_EMAIL", "demo@example.com")
        .env("GIT_COMMITTER_NAME", "Demo")
        .env("GIT_COMMITTER_EMAIL", "demo@example.com")
        .output()
        .is_ok_and(|o| o.status.success());
    assert!(ok, "{args:?}");
}

/// A throwaway HOME: clean zsh prompt with the git branch, a small demo repo, project folders and a fake `agent` command
fn demo_home(root: &Path, icon: &Path) -> PathBuf {
    let home = root.join("home");
    let _ = std::fs::remove_dir_all(&home);
    let code = home.join("code");
    std::fs::create_dir_all(home.join(".demo/bin")).unwrap();
    std::fs::create_dir_all(home.join(".demo/screens")).unwrap();
    std::fs::write(
        home.join(".zshrc"),
        "export PATH=\"$HOME/.demo/bin:$PATH\" CLICOLOR=1\nsetopt prompt_subst\n\
         PROMPT='%F{75}%1~%f%F{242}$(b=$(git branch --show-current 2>/dev/null); [ -n \"$b\" ] && echo \" ($b)\")%f %F{114}❯%f '\n",
    )
    .unwrap();
    let agent = home.join(".demo/bin/agent");
    std::fs::write(&agent, "#!/bin/sh\nclear\ncat \"$HOME/.demo/screens/$1.txt\"\nexec sleep 100000\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
    for (name, screen) in DEMO_SCREENS {
        std::fs::create_dir_all(code.join(name)).unwrap();
        std::fs::write(home.join(".demo/screens").join(format!("{name}.txt")), screen).unwrap();
    }

    let repo = code.join("compassone");
    for d in ["src", "docs", "assets"] {
        std::fs::create_dir_all(repo.join(d)).unwrap();
    }
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"compassone-demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
    std::fs::write(repo.join("README.md"), "# Demo\n\nA small project for the CompassOne demo.\n").unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
    std::fs::write(repo.join("src/voice.rs"), "pub fn caption() {}\n").unwrap();
    std::fs::write(repo.join("docs/quickstart.md"), "# Quickstart\n").unwrap();
    std::fs::copy(icon, repo.join("logo.png")).unwrap();
    std::fs::write(repo.join("assets/.keep"), "").unwrap();
    sh(&repo, &["git", "init", "-q", "-b", "main"]);
    sh(&repo, &["git", "add", "."]);
    sh(&repo, &["git", "commit", "-q", "-m", "Initial commit"]);
    std::fs::write(repo.join("src/voice.rs"), "pub fn caption() {}\npub fn live_caption() {}\n").unwrap();
    sh(&repo, &["git", "commit", "-qam", "Add live captions"]);
    std::fs::write(repo.join("src/voice.rs"), "pub fn caption() {}\npub fn live_caption() { /* wip */ }\n").unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {\n    println!(\"hello, voice\");\n}\n").unwrap();
    home
}

fn run_in(h: &Harness<'_, CompassOneApp>, pane: crate::workspace::PaneId, cmd: &str) {
    h.state().ws.panes[&pane].session.write(format!("{cmd}\r").into_bytes());
}

#[test]
#[ignore]
fn demo_frames() {
    use crate::split::Axis;
    use vg_core::SessionStatus;
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    let frames = dir.join("frames");
    let _ = std::fs::remove_dir_all(&frames);
    std::fs::create_dir_all(&frames).unwrap();
    let icon = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/macos/AppIcon.png");
    let home = demo_home(&dir, &icon);
    std::env::set_var("HOME", &home);
    std::env::set_var("SHELL", "/bin/zsh");
    vg_core::i18n::set_thread_lang(Some(vg_core::i18n::Lang::En));

    let mut h = Harness::builder()
        .with_size(SIZE)
        .with_pixels_per_point(2.0)
        .with_step_dt(DEMO_DT / 2.0)
        .wgpu()
        .build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app.settings.done_sound = false;
            app.settings.notify_in_background = false;
            app.settings.show_sidebar = false;
            app.show_model_dialog = false;
            app.preview_voice = Some(idle_voice());
            app.font_size = 15.0;
            app
        });
    let repo = home.join("code/compassone");
    let first = h.state().ws.active_pane_id().unwrap();
    settle(&mut h, Duration::from_secs(2));
    run_in(&h, first, &format!("cd {} && clear && git status -sb", repo.display()));
    settle(&mut h, Duration::from_secs(2));

    let mut reel = Reel { dir: frames.clone(), frame: 0, captions: vec![], open: None, levels: Default::default() };

    // 1. Dictation: hold Space, talk, text lands at the cursor and is not run
    reel.caption("Hold Space and talk · offline Whisper with live captions");
    reel.hold(&mut h, 0.8);
    reel.speak(&mut h, &["git", "checkout", "-b", "voice-captions"], 2.6);
    h.state_mut().preview_voice = Some(VoiceUi::Working("Transcribing…".into()));
    reel.hold(&mut h, 0.5);
    {
        let app = h.state_mut();
        app.preview_voice = Some(idle_voice());
        app.caption = None;
        app.active_session().unwrap().type_text("git checkout -b voice-captions");
        app.set_status("Inserted: git checkout -b voice-captions", false);
    }
    reel.caption("It lands at your cursor. You press Enter, never the app.");
    reel.hold(&mut h, 2.2);
    run_in(&h, first, "");
    reel.hold(&mut h, 1.0);

    // 2. Status lights: four agents in a 2x2 split; who is working, who is waiting for you, who is done
    {
        let ctx = h.ctx.clone();
        let app = h.state_mut();
        app.set_status("", false);
        app.new_tab(&ctx);
        app.settings.show_sidebar = true;
    }
    let a = h.state().ws.active_pane_id().unwrap();
    let ctx = h.ctx.clone();
    h.state_mut().split(&ctx, Axis::Horizontal);
    let b = h.state().ws.active_pane_id().unwrap();
    h.state_mut().split(&ctx, Axis::Vertical);
    let d = h.state().ws.active_pane_id().unwrap();
    h.state_mut().ws.focus_pane(a);
    h.state_mut().split(&ctx, Axis::Vertical);
    let c = h.state().ws.active_pane_id().unwrap();
    let panes = [(a, 0, SessionStatus::Busy), (b, 1, SessionStatus::Waiting), (c, 2, SessionStatus::Done), (d, 3, SessionStatus::Normal)];
    settle(&mut h, Duration::from_millis(800));
    for (id, k, status) in panes {
        let name = DEMO_SCREENS[k].0;
        run_in(&h, id, &format!("cd {} && agent {name}", home.join("code").join(name).display()));
        *h.state().ws.panes[&id].session.shared.forced_status.lock().unwrap() = Some(status);
    }
    h.state_mut().ws.focus_pane(d);
    settle(&mut h, Duration::from_secs(2));
    reel.caption("One light per pane: working · waiting for you · done");
    reel.hold(&mut h, 3.2);
    *h.state().ws.panes[&a].session.shared.forced_status.lock().unwrap() = Some(SessionStatus::Done);
    reel.caption("Blinking yellow means it's your turn");
    reel.hold(&mut h, 2.6);

    // 3. Usage insights (⌘I)
    let now = vg_core::insights::time::now_ms();
    h.state().insights.replace(crate::insights_panel::sample_snapshot(now));
    {
        let app = h.state_mut();
        app.insights_panel.open(crate::insights_panel::Tab::Usage, None);
        app.show_insights = true;
    }
    reel.caption("⌘I  See where your Claude Code tokens and dollars go");
    reel.hold(&mut h, 2.4);
    h.state_mut().insights_panel.open(crate::insights_panel::Tab::Advice, None);
    reel.hold(&mut h, 2.0);

    // 4. Folder beside the terminal, following cd, with a preview view
    {
        let app = h.state_mut();
        app.show_insights = false;
        app.settings.show_sidebar = false;
        app.ws.select_tab(0);
    }
    run_in(&h, first, "\x15clear");
    settle(&mut h, Duration::from_millis(600));
    h.state_mut().toggle_files();
    h.state_mut().files.view = super::files::ViewMode::Gallery;
    settle(&mut h, Duration::from_millis(1500));
    let pane = h.state().files_pane().unwrap();
    h.state_mut().files.browsers.get_mut(&pane).unwrap().set_picked(repo.join("logo.png"));
    settle(&mut h, Duration::from_millis(1500));
    reel.caption("Your project folder, right beside the terminal");
    reel.hold(&mut h, 3.0);
    reel.end_caption();
    reel.hold(&mut h, 0.4);

    reel.write_captions();
    eprintln!("{} frames in {}", reel.frame, frames.display());
    drop(h);
    vg_core::i18n::set_thread_lang(None);
    vg_voice::shutdown();
}

/// Remote popup with a CompassOne Client paired and picked as the current pane's executor, after it ran a request
#[test]
#[ignore]
fn link_shots() {
    let Some(dir) = std::env::var_os("VG_SHOTS").map(PathBuf::from) else {
        eprintln!("skipped: set VG_SHOTS=<dir>");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = remote_app(SIZE);
    let port = h.state().remote.server.as_ref().unwrap().port();
    let vg_link::devices::Code::Active { code, .. } = h.state().remote.devices.code() else { panic!("locked") };
    let exec = std::sync::Arc::new(vg_link::exec::Executor::new(vg_link::exec::Shell::detect(), vg_link::exec::home_dir()));
    let client = vg_link::client::Session::start(
        vg_link::client::Target::Pair { addr: std::net::SocketAddr::from(([127, 0, 0, 1], port)), code },
        exec,
        "test",
        false,
        || {},
    );
    for _ in 0..100 {
        if matches!(client.conn(), vg_link::client::Conn::Connected { .. }) {
            break;
        }
        settle(&mut h, Duration::from_millis(50));
    }
    let pane = h.state().ws.active_pane_id().unwrap();
    let device = h.state().remote.devices.list().pop().unwrap().id;
    h.state().remote.hub.as_ref().unwrap().set_executor(pane, Some(&device));
    let sock = h.state().remote.sock.clone();
    let req = vg_link::proto::Request::Shell { command: "git --version".into(), timeout_ms: None };
    vg_link::ipc::call(&sock, pane, Some(req), &std::sync::atomic::AtomicBool::new(false));
    h.state_mut().show_remote = true;
    settle(&mut h, Duration::from_millis(400));
    save(&mut h, &dir, "33-remote-executor");
    drop(client);
    drop(h);
    vg_voice::shutdown();
}
