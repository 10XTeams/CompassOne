//! Main window chrome: tab bar, floating search box, status bar (voice capsule), shortcuts and quit-confirmation popups.
//! Only draws and collects clicks; the actual actions are still done by methods in app.rs.

use std::time::Duration;

use egui::{pos2, vec2, Align2, Color32, CornerRadius, Key, Rect, RichText, Sense, Stroke, Ui};

use vg_core::i18n::t;
use vg_core::{tr, SessionStatus, VoiceEngineKind};

use super::{CompassOneApp, OpenAction, PendingOpen, VoiceUi};
use crate::icons::{self, Icon};
use crate::kit;
use crate::ptt::PttAction;
use crate::shortcuts::{self, Action, KeyToken};
use crate::style::{self, alpha, mix, palette, Palette};
use crate::terminal::search::SearchResult;
use crate::widgets;

/// How long status text stays; fades out over the last second. Errors stay until the next message
const STATUS_TTL: f32 = 15.0;
const STATUS_FADE: f32 = 1.2;
/// Number of bars in the recording waveform
pub(crate) const WAVE_BARS: usize = 28;

impl CompassOneApp {
    // MARK: Tab bar

    pub(crate) fn tab_bar(&mut self, ui: &mut Ui) {
        let p = palette(ui.ctx());
        let full = ui.max_rect();
        // The tab itself is 28 high (BAR_H 40 - top margin 6 - top padding 6), same height as the macOS title bar
        let tab_h = full.height() - 6.0;
        let mut active_span = None;
        let mut select = None;
        let mut close = None;
        let mut rename_start = None;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for i in 0..self.ws.tabs.len() {
                let active = i == self.ws.active_tab;
                let statuses: Vec<SessionStatus> = self.ws.tabs[i]
                    .panes()
                    .iter()
                    .filter_map(|id| self.ws.panes.get(id))
                    .map(|p| p.session.shared.status())
                    .collect();
                let background: Vec<usize> = self.ws.tabs[i]
                    .panes()
                    .iter()
                    .filter_map(|id| self.ws.panes.get(id))
                    .map(|p| p.session.shared.background().count())
                    .collect();
                // One light per pane, drawn even when idle (steady green)
                let lit = statuses;
                let title = widgets::truncate(&self.tab_title(i), 26);

                let title_font = crate::fonts::medium(style::TAB);
                let title_w = ui.fonts_mut(|f| f.layout_no_wrap(title.clone(), title_font.clone(), Color32::WHITE).size().x);
                let dots_w = if lit.is_empty() { 0.0 } else { lit.len().min(4) as f32 * 9.0 + 4.0 };
                let width = (14.0 + 16.0 + dots_w + title_w + 26.0).clamp(130.0, 260.0);
                let (rect, resp) = ui.allocate_exact_size(vec2(width, tab_h), Sense::click());
                let rect = rect.translate(vec2(0.0, full.bottom() - rect.bottom()));
                let hovered = resp.hovered();

                if active {
                    let r = CornerRadius { nw: 9, ne: 9, sw: 0, se: 0 };
                    ui.painter().rect_filled(rect, r, p.tab_active);
                    active_span = Some(rect.x_range());
                } else if hovered {
                    ui.painter().rect_filled(rect.shrink2(vec2(0.0, 4.0)).translate(vec2(0.0, -2.0)), 7.0, alpha(p.hover, 0.55));
                }

                // Index · status light · title · close
                let mut x = rect.min.x + 12.0;
                let cy = rect.center().y - 1.0;
                let num_color = if active { p.text3 } else { alpha(p.text3, 0.8) };
                ui.painter().text(pos2(x, cy), Align2::LEFT_CENTER, format!("{}", i + 1), crate::fonts::medium(12.0), num_color);
                x += 16.0;
                // With more than 4 panes, pick by priority: yellow/red blink > yellow/green blink > red fan > steady green; same priority keeps visual order
                let mut shown: Vec<(usize, SessionStatus)> = lit.iter().copied().enumerate().collect();
                if shown.len() > 4 {
                    shown.sort_by_key(|(i, s)| (std::cmp::Reverse(s.priority()), *i));
                    shown.truncate(4);
                    shown.sort_by_key(|(i, _)| *i);
                }
                let mut animating = false;
                for (k, s) in &shown {
                    animating |= widgets::status_light(ui, pos2(x + 3.5, cy), 3.5, &p, *s);
                    if background.get(*k).is_some_and(|n| *n > 0) {
                        widgets::background_ring(ui, pos2(x + 3.5, cy), 3.5, &p);
                    }
                    x += 9.0;
                }
                if !lit.is_empty() {
                    x += 4.0;
                    if animating {
                        ui.ctx().request_repaint_after(widgets::status_light_repaint(ui));
                    }
                }

                let renaming = self.renaming.as_ref().is_some_and(|(ri, _)| *ri == i);
                if renaming {
                    let (_, draft) = self.renaming.as_mut().unwrap();
                    let edit_rect = Rect::from_min_max(pos2(x - 2.0, cy - 12.0), pos2(rect.max.x - 8.0, cy + 12.0));
                    let edit = ui.put(
                        edit_rect,
                        egui::TextEdit::singleline(draft).font(title_font.clone()).margin(vec2(4.0, 2.0)),
                    );
                    edit.request_focus();
                    let (enter, esc) = ui.input(|inp| (inp.key_pressed(Key::Enter), inp.key_pressed(Key::Escape)));
                    if esc {
                        self.renaming = None;
                    } else if enter || edit.lost_focus() {
                        let title = draft.trim().to_string();
                        self.ws.tabs[i].custom_title = (!title.is_empty()).then_some(title);
                        self.renaming = None;
                    }
                } else {
                    let color = if active { p.text } else if hovered { p.text } else { p.text2 };
                    let clip = Rect::from_min_max(pos2(x, rect.min.y), pos2(rect.max.x - 26.0, rect.max.y));
                    ui.painter().with_clip_rect(clip).text(pos2(x, cy), Align2::LEFT_CENTER, &title, title_font, color);
                }

                // Close button: always shown on the current tab, on other tabs only on hover
                if (active || hovered) && !renaming {
                    let close_rect = Rect::from_center_size(pos2(rect.max.x - 15.0, cy), vec2(18.0, 18.0));
                    let c = ui.interact(close_rect, ui.id().with(("tab-close", i)), Sense::click());
                    if c.hovered() {
                        ui.painter().rect_filled(close_rect, 5.0, p.hover);
                    }
                    icons::paint(ui.painter(), close_rect, 11.0, Icon::Close, if c.hovered() { p.text } else { p.text3 });
                    if c.clicked() {
                        close = Some(i);
                    }
                }

                let hover_text: Vec<String> = self.ws.tabs[i]
                    .panes()
                    .iter()
                    .filter_map(|id| self.ws.panes.get(id))
                    .map(|p| match p.session.shared.background().count() {
                        0 => p.session.title.clone(),
                        n => tr!("{}  ⏳ 后台 {}", "{}  ⏳ {} in background", p.session.title, n),
                    })
                    .collect();
                let resp = resp.on_hover_text(tr!("{}\n\n双击改名 · 右键更多", "{}\n\nDouble-click to rename · right-click for more", hover_text.join("\n")));
                if resp.double_clicked() {
                    rename_start = Some(i);
                } else if resp.clicked() && close.is_none() {
                    select = Some(i);
                }
                if resp.middle_clicked() {
                    close = Some(i);
                }
                resp.context_menu(|ui| {
                    if ui.button(t("改名…", "Rename…")).clicked() {
                        rename_start = Some(i);
                        ui.close();
                    }
                    if ui.button(t("关闭标签页", "Close tab")).clicked() {
                        close = Some(i);
                        ui.close();
                    }
                });
            }
            ui.add_space(4.0);
            // Same center line as the tab text
            let (slot, _) = ui.allocate_exact_size(vec2(28.0, tab_h), Sense::hover());
            let at = Rect::from_center_size(pos2(slot.center().x, full.bottom() - tab_h / 2.0 - 1.0), vec2(28.0, 28.0));
            let tip = tr!("新标签页  {}", "New tab  {}", Action::NewTab.label());
            if ui.put(at, |ui: &mut Ui| kit::icon_button(ui, Icon::Plus, false, tip)).clicked() {
                self.new_tab(ui.ctx());
            }
        });

        // A thin line along the bottom, broken under the current tab: the tab and the terminal read as one piece
        let y = full.bottom() - 0.5;
        let line = Stroke::new(1.0, p.border);
        match active_span {
            Some(span) => {
                ui.painter().hline(full.min.x - 8.0..=span.min, y, line);
                ui.painter().hline(span.max..=full.max.x + 8.0, y, line);
            }
            None => {
                ui.painter().hline(full.x_range(), y, line);
            }
        }

        if let Some(i) = rename_start {
            self.renaming = Some((i, self.ws.tabs[i].custom_title.clone().unwrap_or_default()));
        }
        if let Some(i) = select {
            self.ws.select_tab(i);
        }
        if let Some(i) = close {
            self.close_tab_at(ui.ctx(), i);
        }
    }

    /// Close tab number `index`; if it's the last one, quit
    fn close_tab_at(&mut self, ctx: &egui::Context, index: usize) {
        drop(self.ws.close_tab(index));
        if self.ws.tabs.is_empty() {
            self.quit_confirmed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    // MARK: Search (floating at the terminal's top right)

    pub(crate) fn search_box(&mut self, ctx: &egui::Context, anchor: Rect) {
        let p = palette(ctx);
        let Some(pane) = self.ws.active_pane_mut() else { return };
        let mut close = false;
        egui::Area::new(egui::Id::new("search-box"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos2(anchor.max.x - 16.0 - 380.0, anchor.min.y + 10.0))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(10)
                    .shadow(ctx.global_style().visuals.popup_shadow)
                    .inner_margin(egui::Margin { left: 10, right: 4, top: 4, bottom: 4 })
                    .show(ui, |ui| {
                        ui.set_width(366.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            let (r, _) = ui.allocate_exact_size(vec2(18.0, 26.0), Sense::hover());
                            icons::paint(ui.painter(), r, 14.0, Icon::Search, p.text3);
                            let edit = ui.add(
                                egui::TextEdit::singleline(&mut pane.search.query)
                                    .hint_text(RichText::new(t("搜索历史", "Search history")).color(p.text3))
                                    .frame(egui::Frame::NONE)
                                    .background_color(Color32::TRANSPARENT)
                                    .margin(vec2(6.0, 4.0))
                                    .desired_width(190.0),
                            );
                            if self.search_focus {
                                edit.request_focus();
                                self.search_focus = false;
                            }
                            let (enter, shift, esc) =
                                ui.input(|i| (i.key_pressed(Key::Enter), i.modifiers.shift, i.key_pressed(Key::Escape)));
                            let mut step = None;
                            if edit.changed() {
                                pane.search.reset();
                                step = Some(false);
                            }
                            if enter && edit.lost_focus() {
                                // Enter makes a single-line text box lose focus: give focus back after searching so you can press it repeatedly
                                step = Some(shift);
                                edit.request_focus();
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                if kit::icon_button_sized(ui, Icon::Close, false, 26.0, 12.0).on_hover_text(t("关闭  Esc", "Close  Esc")).clicked() || esc {
                                    close = true;
                                }
                                let (sep, _) = ui.allocate_exact_size(vec2(9.0, 16.0), Sense::hover());
                                ui.painter().vline(sep.center().x, sep.y_range(), Stroke::new(1.0, p.border));
                                if kit::icon_button_sized(ui, Icon::ChevronDown, false, 26.0, 13.0).on_hover_text(t("更新的  ⇧⏎", "Newer  ⇧⏎")).clicked() {
                                    step = Some(true);
                                }
                                if kit::icon_button_sized(ui, Icon::ChevronUp, false, 26.0, 13.0).on_hover_text(t("更早的  ⏎", "Older  ⏎")).clicked() {
                                    step = Some(false);
                                }
                                if let Some(forward) = step {
                                    self.search_note = match pane.search.step(&pane.session, forward) {
                                        SearchResult::Found | SearchResult::Empty => None,
                                        SearchResult::NotFound => Some(t("没有结果", "No results").into()),
                                    };
                                }
                                if let Some(n) = &self.search_note {
                                    ui.add_space(4.0);
                                    ui.label(RichText::new(n).font(style::small()).color(p.error));
                                }
                            });
                        });
                    });
            });
        if close {
            self.search_open = false;
            self.search_note = None;
            pane.session.term.lock().selection = None;
        }
    }

    // MARK: Status bar

    pub(crate) fn status_bar(&mut self, ui: &mut Ui) {
        let p = palette(ui.ctx());
        let full = ui.max_rect();
        ui.painter().hline(full.min.x - 8.0..=full.max.x + 8.0, full.min.y - 0.5, Stroke::new(1.0, p.border));

        // Draw the right-hand group (icons, quick buttons, usage meter) first and measure its width; the left side (mode, voice capsule, caption, status text)
        // draws only in the remaining space and truncates if it doesn't fit -- previously each side drew independently and long errors overlapped the buttons
        let right = ui
            .scope_builder(egui::UiBuilder::new().max_rect(full).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
                self.status_right(ui, &p);
                ui.min_rect()
            })
            .inner;
        let left_max = (right.min.x - 12.0).max(full.min.x);
        let left = Rect::from_min_max(full.min, pos2(left_max, full.max.y));
        // When the left side is narrow, the voice capsule keeps only the essential words (hold Space to talk); the engine name etc. are hidden
        let compact = left.width() < 520.0;
        ui.scope_builder(egui::UiBuilder::new().max_rect(left).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
            ui.set_clip_rect(left.intersect(ui.clip_rect()));
            ui.spacing_mut().item_spacing.x = 10.0;
            self.voice_capsule(ui, &p, compact);
            self.live_caption(ui, &p);
            self.status_message(ui, &p);
        });
    }

    /// Right-hand group of the status bar, placed right to left in a right_to_left layout
    fn status_right(&mut self, ui: &mut Ui, p: &Palette) {
        let usage = self.active_session().and_then(|s| s.shared.usage());
        ui.spacing_mut().item_spacing.x = 2.0;
        if kit::icon_button(ui, Icon::Gear, self.show_settings, tr!("设置  {}", "Settings  {}", Action::Settings.label())).clicked() {
            self.show_settings = !self.show_settings;
        }
        if kit::icon_button(ui, Icon::Keyboard, self.show_help, tr!("快捷键与图标说明  {}", "Shortcuts sheet and icon guide  {}", Action::Help.label())).clicked() {
            self.show_help = !self.show_help;
        }
        if kit::icon_button(
            ui,
            Icon::Sidebar,
            self.settings.show_sidebar,
            tr!(
                "窗格列表  {}\n在顶部标签栏和左侧列表之间切换;列表里每个分屏一行,带状态灯:\n\
                 红色转动的小风扇 = 执行中\n黄绿交替闪 = 做完了还没看\n黄红交替闪 = 等你输入\n绿灯常亮 = 看过了 / 空闲",
                "Pane list  {}\nSwitch between the top tab bar and a list on the left; one row per split, with a status light:\n\
                 Spinning red fan = running\nYellow ↔ green blink = done, not yet viewed\nYellow ↔ red blink = waiting for you\nSteady green = viewed / idle",
                Action::Sidebar.label()
            ),
        )
        .clicked()
        {
            self.toggle_sidebar();
        }
        let files_open = self.files_pane().is_some();
        let files = ui
            .add_enabled_ui(files_open || self.files_allowed(), |ui| {
                kit::icon_button(
                    ui,
                    Icon::FolderTree,
                    files_open,
                    tr!(
                        "文件预览  {}\n左边目录树、中间文件列表,终端在最右;分隔线可拖\n开着时这个标签页不能再分屏;和 JSON 监视二选一",
                        "File preview  {}\nFolder tree on the left, files in the middle, terminal on the right; drag the dividers\nWhile it's open this tab can't be split; shares the slot with JSON watch",
                        Action::ToggleFiles.label()
                    ),
                )
            })
            .inner
            .on_disabled_hover_text(t(
                "文件预览\n当前标签页有多个分屏;只有一个窗格时才能打开",
                "File preview\nThis tab has several splits; it opens only on a tab with a single pane",
            ));
        if files.clicked() {
            self.toggle_files();
        }
        let watch_open = self.watch_pane().is_some();
        let unseen = self.ws.active_pane_id().map_or(0, |id| self.jwatch.unseen(id));
        let watch = ui
            .add_enabled_ui(watch_open || self.files_allowed(), |ui| {
                kit::icon_button(
                    ui,
                    Icon::Braces,
                    watch_open,
                    tr!(
                        "JSON 监视  {}\n盯住 agent / skill 读写的 JSON 或其中的字段,值一变就高亮\n位置可放左边或右边;和文件预览二选一",
                        "JSON watch  {}\nKeep an eye on the JSON files (or fields) agents and skills read and write; changes light up\nSits on the left or right; shares the slot with file preview",
                        Action::ToggleWatch.label()
                    ),
                )
            })
            .inner
            .on_disabled_hover_text(t(
                "JSON 监视\n当前标签页有多个分屏;只有一个窗格时才能打开",
                "JSON watch\nThis tab has several splits; it opens only on a tab with a single pane",
            ));
        if unseen > 0 && !watch_open {
            let c = watch.rect.right_top() + egui::vec2(-6.0, 7.0);
            let text = if unseen > 9 { "9+".to_string() } else { unseen.to_string() };
            ui.painter().circle_filled(c, 6.5, p.accent);
            ui.painter().text(c, egui::Align2::CENTER_CENTER, text, crate::fonts::semibold(9.0), p.chrome);
        }
        if watch.clicked() {
            self.toggle_watch();
        }
        if kit::icon_button(
            ui,
            Icon::Notes,
            self.show_agent_docs,
            t(
                "Agent 说明文件\n查看、修改当前 CLI 读的 CLAUDE.md / AGENTS.md;可存为模板、载入模板",
                "Agent instructions\nView and edit the CLAUDE.md / AGENTS.md the current CLI reads; save or load templates",
            ),
        )
        .clicked()
        {
            self.toggle_agent_docs();
        }
        if kit::icon_button(
            ui,
            Icon::Blocks,
            self.show_loader,
            tr!("加载器  {}\n把设置里添加的文件夹中的技能、Agent、插件、MCP 加载进当前目录", "Loader  {}\nLoad skills, agents, plugins and MCP servers from the folders added in Settings into the current directory", Action::Loader.label()),
        )
        .clicked()
        {
            self.toggle_loader();
        }
        if kit::icon_button(
            ui,
            Icon::Chart,
            self.show_insights,
            tr!("用量洞察  {}\n按模型、项目、会话看 Token 和折合费用,以及省 token 的建议", "Usage insights  {}\nTokens and estimated cost by model, project and session, plus tips to save tokens", Action::Insights.label()),
        )
        .clicked()
        {
            self.toggle_insights(crate::insights_panel::Tab::Advice, false);
        }
        let remote_on = self.settings.remote_enabled;
        let tip = if remote_on {
            t("远程(已开启)\n在手机浏览器或另一台电脑的 CompassOne Client 上看窗格、输入;可让另一台电脑执行窗格里 Claude Code / Codex / Copilot 的命令", "Remote (on)\nSee and type into panes from a phone browser or CompassOne Client on another computer; another computer can run a pane's Claude Code / Codex / Copilot commands")
        } else {
            t("远程\n在手机浏览器或另一台电脑的 CompassOne Client 上看窗格、输入(默认关闭)", "Remote\nSee and type into panes from a phone browser or CompassOne Client on another computer (off by default)")
        };
        let remote = kit::icon_button(ui, Icon::Phone, self.show_remote, tip);
        if remote_on {
            // When on, a small dot at the top right, a reminder that a door is open on the LAN: green while a device is connected
            let c = remote.rect.right_top() + egui::vec2(-7.0, 7.0);
            kit::dot(ui, c, 2.5, if self.remote.any_connected() { p.done } else { p.text3 }, false);
        }
        if remote.clicked() {
            self.show_remote = !self.show_remote;
        }
        self.projects_menu(ui);

        // If the quick buttons don't fit (leaving at least LEFT_MIN for the left side), fold them into a "⋯" menu. Uses the usage meter width measured last frame
        let meter_id = ui.id().with("claude-meter-w");
        let meter_w = if usage.is_some() { ui.data(|d| d.get_temp::<f32>(meter_id)).unwrap_or(170.0) + 8.0 } else { 0.0 };
        let quick_w = self.quick_buttons_width(ui);
        let room = ui.available_width() - meter_w;
        const LEFT_MIN: f32 = 340.0;
        if quick_w > 0.0 {
            if room - quick_w >= LEFT_MIN {
                self.quick_buttons_bar(ui, p);
            } else {
                self.quick_buttons_overflow(ui);
            }
        }
        if let Some(usage) = usage {
            ui.add_space(8.0);
            // Done-but-unseen (yellow/green blink) or steady green = claude has stopped and is waiting for your reply; show the cache countdown then
            let idle = self
                .active_session()
                .is_some_and(|s| matches!(s.shared.status(), vg_core::SessionStatus::Done | vg_core::SessionStatus::Normal));
            let now = vg_core::insights::time::now_ms();
            let meter = ui.scope(|ui| widgets::claude_meter(ui, &usage, idle, now));
            let w = meter.response.rect.width();
            if ui.data(|d| d.get_temp::<f32>(meter_id)).is_none_or(|old| (old - w).abs() > 0.5) {
                ui.data_mut(|d| d.insert_temp(meter_id, w));
            }
            if meter.inner.clicked() {
                self.toggle_insights(crate::insights_panel::Tab::Sessions, true);
            }
        }
    }

    // MARK: Pane list sidebar

    /// A column on the left: one group per tab, listing its splits below, each with a status light; click a row to jump there.
    /// With many tabs and splits this is faster than scanning the dots on the tab bar, especially for finding the orange "waiting for input" one.
    /// While it's open the top tab bar is hidden, so everything the tab bar does must be doable here: new, close, double-click to rename
    pub(crate) fn sidebar(&mut self, ui: &mut Ui) {
        let p = palette(ui.ctx());
        let full = ui.max_rect();
        ui.painter().vline(full.max.x + 6.0 - 0.5, full.y_range().expand(6.0), Stroke::new(1.0, p.border));
        let mut focus: Option<crate::workspace::PaneId> = None;
        let mut select_tab: Option<usize> = None;
        let mut close_tab: Option<usize> = None;
        let mut rename_done: Option<(usize, String)> = None;
        let mut new_tab = false;
        // Take it out and put it back afterwards: the closure calls &self methods, so this field can't be mutably borrowed at the same time
        let mut renaming = self.renaming.take();
        let active_pane = self.ws.active_pane_id();
        let mut any_busy = false;

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (i, tab) in self.ws.tabs.iter().enumerate() {
                let is_active_tab = i == self.ws.active_tab;
                let title = widgets::truncate(&self.tab_title(i), 22);
                let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
                let hovered = ui.rect_contains_pointer(row);
                if hovered {
                    ui.painter().rect_filled(row, 6.0, alpha(p.hover, 0.6));
                }
                let color = if is_active_tab { p.text } else { p.text2 };
                let font = crate::fonts::semibold(12.5);
                let editing = renaming.as_ref().is_some_and(|(ri, _)| *ri == i);
                if editing {
                    ui.painter().text(pos2(row.min.x + 6.0, row.center().y), Align2::LEFT_CENTER, format!("{}", i + 1), font.clone(), color);
                    let edit_rect = Rect::from_min_max(pos2(row.min.x + 20.0, row.min.y), pos2(row.max.x - 2.0, row.max.y));
                    let mut finished = None;
                    if let Some((_, draft)) = renaming.as_mut() {
                        let edit = ui.put(edit_rect, egui::TextEdit::singleline(draft).font(font).margin(vec2(4.0, 2.0)));
                        edit.request_focus();
                        let (enter, esc) = ui.input(|inp| (inp.key_pressed(Key::Enter), inp.key_pressed(Key::Escape)));
                        if esc {
                            finished = Some(None);
                        } else if enter || edit.lost_focus() {
                            finished = Some(Some(draft.trim().to_string()));
                        }
                    }
                    if let Some(result) = finished {
                        renaming = None;
                        if let Some(title) = result {
                            rename_done = Some((i, title));
                        }
                    }
                } else {
                    let clip = Rect::from_min_max(row.min, pos2(row.max.x - if hovered { 26.0 } else { 4.0 }, row.max.y));
                    ui.painter().with_clip_rect(clip).text(
                        pos2(row.min.x + 6.0, row.center().y),
                        Align2::LEFT_CENTER,
                        format!("{}  {title}", i + 1),
                        font,
                        color,
                    );
                    // Close button appears only on hover, like non-current tabs on the tab bar
                    if hovered {
                        let close_rect = Rect::from_center_size(pos2(row.max.x - 13.0, row.center().y), vec2(18.0, 18.0));
                        let c = ui.interact(close_rect, ui.id().with(("side-tab-close", i)), Sense::click());
                        if c.hovered() {
                            ui.painter().rect_filled(close_rect, 5.0, p.pressed);
                        }
                        icons::paint(ui.painter(), close_rect, 11.0, Icon::Close, if c.hovered() { p.text } else { p.text3 });
                        if c.on_hover_text(t("关闭标签页", "Close tab")).clicked() {
                            close_tab = Some(i);
                        }
                    }
                    if resp.double_clicked() {
                        renaming = Some((i, tab.custom_title.clone().unwrap_or_default()));
                    } else if resp.clicked() && close_tab.is_none() {
                        select_tab = Some(i);
                    }
                    if resp.middle_clicked() {
                        close_tab = Some(i);
                    }
                }
                for id in tab.panes() {
                    let Some(pane) = self.ws.panes.get(&id) else { continue };
                    let status = pane.session.shared.status();
                    let background = pane.session.shared.background();
                    let is_active = Some(id) == active_pane && is_active_tab;
                    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                    if is_active {
                        ui.painter().rect_filled(row, 6.0, p.hover);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(row, 6.0, alpha(p.hover, 0.6));
                    }
                    let cy = row.center().y;
                    let color = widgets::status_color_of(&p, status);
                    any_busy |= widgets::status_light(ui, pos2(row.min.x + 18.0, cy), 3.5, &p, status);
                    if !background.is_empty() {
                        widgets::background_ring(ui, pos2(row.min.x + 18.0, cy), 3.5, &p);
                    }
                    let name = pane.session.display_name();
                    let label = match (status, background.count()) {
                        (SessionStatus::Normal, 0) => String::new(),
                        (SessionStatus::Normal, n) => format!("⏳{n}"),
                        (s, 0) => s.label().to_string(),
                        (s, n) => format!("{} · ⏳{n}", s.label()),
                    };
                    let label_w = if label.is_empty() {
                        0.0
                    } else {
                        ui.fonts_mut(|f| f.layout_no_wrap(label.clone(), style::small(), Color32::WHITE).size().x) + 8.0
                    };
                    let clip = Rect::from_min_max(pos2(row.min.x + 30.0, row.min.y), pos2(row.max.x - 6.0 - label_w, row.max.y));
                    let name_color = if is_active { p.text } else { p.text2 };
                    ui.painter().with_clip_rect(clip).text(pos2(row.min.x + 30.0, cy), Align2::LEFT_CENTER, &name, style::body(), name_color);
                    if !label.is_empty() {
                        ui.painter().text(pos2(row.max.x - 6.0, cy), Align2::RIGHT_CENTER, &label, style::small(), color);
                    }
                    let mut tip = format!("{}\n{}", pane.session.title, status.label());
                    if !background.is_empty() {
                        tip.push_str(&widgets::background_tip(&background));
                    }
                    if resp.on_hover_text(tip).clicked() {
                        focus = Some(id);
                    }
                }
                ui.add_space(4.0);
            }

            // New tab: the tab bar is gone, so "+" moves to the end of the list
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(row, 6.0, alpha(p.hover, 0.6));
            }
            let ink = if resp.hovered() { p.text } else { p.text3 };
            let plus = Rect::from_center_size(pos2(row.min.x + 12.0, row.center().y), vec2(16.0, 16.0));
            icons::paint(ui.painter(), plus, 12.0, Icon::Plus, ink);
            ui.painter().text(pos2(row.min.x + 26.0, row.center().y), Align2::LEFT_CENTER, t("新标签页", "New tab"), style::body(), ink);
            ui.painter().text(pos2(row.max.x - 6.0, row.center().y), Align2::RIGHT_CENTER, Action::NewTab.label(), style::small(), p.text3);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                new_tab = true;
            }
        });
        if any_busy {
            ui.ctx().request_repaint_after(widgets::status_light_repaint(ui));
        }
        self.renaming = renaming;
        if let Some((i, title)) = rename_done {
            self.ws.tabs[i].custom_title = (!title.is_empty()).then_some(title);
        }
        if let Some(i) = close_tab {
            self.renaming = None; // indices are about to change
            self.close_tab_at(ui.ctx(), i);
            return;
        }
        if new_tab {
            self.new_tab(ui.ctx());
        }
        if let Some(i) = select_tab {
            self.ws.select_tab(i);
        }
        if let Some(id) = focus {
            self.ws.focus_pane(id);
        }
    }

    /// The voice state to show right now. Screenshot tests can force it
    pub(crate) fn voice_ui(&self) -> VoiceUi {
        #[cfg(test)]
        if let Some(v) = &self.preview_voice {
            return v.clone();
        }
        if self.pipeline.is_recording() {
            let secs = self.rec_started.map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0);
            VoiceUi::Recording { secs, levels: self.levels.iter().copied().collect() }
        } else if self.pipeline.is_busy() {
            VoiceUi::Working(self.status.text.clone())
        } else if self.config.voice.engine == VoiceEngineKind::Off {
            VoiceUi::Off
        } else {
            match vg_voice::build_engine(&self.config.voice) {
                Ok(e) => VoiceUi::Idle(pretty_engine(&e.name())),
                Err(e) => VoiceUi::Unconfigured(format!("{e:#}")),
            }
        }
    }

    /// `compact`: not enough room on the left, keep only the essential words
    fn voice_capsule(&mut self, ui: &mut Ui, p: &Palette, compact: bool) {
        let voice = self.voice_ui();
        let h = 24.0;
        let time = ui.input(|i| i.time) as f32;
        let font = style::body();
        let painter = ui.painter().clone();
        match voice {
            VoiceUi::Idle(engine) => {
                let key = self.ptt_key_label();
                let resp = capsule(ui, h, |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(14.0, h), Sense::hover());
                    icons::paint(ui.painter(), r, 14.0, Icon::Mic, p.text2);
                    ui.label(RichText::new(t("按住", "Hold")).color(p.text2));
                    kit::keycap(ui, &key);
                    ui.label(RichText::new(t("说话", "to talk")).color(p.text2));
                    if !compact {
                        ui.label(RichText::new(&engine).font(style::small()).color(p.text3));
                    }
                });
                if resp
                    .on_hover_text(tr!("{engine}\n或点这里开始录音  {}", "{engine}\nOr click here to start recording  {}", Action::ToggleRecording.label()))
                    .clicked()
                {
                    self.on_ptt(PttAction::StartRecording);
                }
            }
            VoiceUi::Unconfigured(why) => {
                // Fixable by downloading a model (whisper is compiled in, only the model is missing): offer the download directly, show progress while downloading
                let downloading = self.model_download_progress();
                let fixable = vg_voice::needs_model(&self.config.voice);
                let resp = capsule(ui, h, |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(14.0, h), Sense::hover());
                    match (&downloading, fixable) {
                        (Some(progress), _) => {
                            icons::paint(ui.painter(), r, 14.0, Icon::Mic, p.accent);
                            ui.label(RichText::new(progress).color(p.text2));
                        }
                        (None, true) => {
                            icons::paint(ui.painter(), r, 14.0, Icon::Mic, p.accent);
                            ui.label(RichText::new(t("下载语音模型", "Download voice model")).color(p.accent));
                            if !compact {
                                ui.label(RichText::new(t("一次即可,本机离线识别", "One-time, recognizes offline on this computer")).font(style::small()).color(p.text3));
                            }
                        }
                        (None, false) => {
                            icons::paint(ui.painter(), r, 14.0, Icon::Alert, p.warn);
                            ui.label(RichText::new(if compact { t("语音不可用", "Voice unavailable") } else { t("还没有可用的语音引擎", "No voice engine available yet") }).color(p.warn));
                            if !compact {
                                ui.label(RichText::new(t("去设置", "Open Settings")).font(style::small()).color(p.text3));
                            }
                        }
                    }
                });
                let tip = if downloading.is_some() || fixable { t("点开下载窗口", "Open the download window").to_string() } else { tr!("{why}\n点这里去设置 › 语音", "{why}\nClick to open Settings › Voice") };
                if resp.on_hover_text(tip).clicked() {
                    if downloading.is_some() || fixable {
                        self.show_model_dialog = true;
                    } else {
                        self.show_settings = true;
                        crate::settings_ui::select_tab(ui.ctx(), crate::settings_ui::Tab::Voice);
                    }
                }
            }
            VoiceUi::Off => {
                capsule(ui, h, |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(14.0, h), Sense::hover());
                    icons::paint(ui.painter(), r, 14.0, Icon::Mic, p.text3);
                    ui.label(RichText::new(t("语音已关闭", "Voice is off")).color(p.text3));
                });
            }
            VoiceUi::Recording { secs, levels } => {
                let width = 12.0 + 10.0 + 6.0 + 44.0 + 8.0 + WAVE_BARS as f32 * 4.0 + 10.0 + 34.0 + 12.0;
                let (rect, resp) = ui.allocate_exact_size(vec2(width, h), Sense::click());
                painter.rect_filled(rect, h / 2.0, alpha(p.rec, if p.dark { 0.16 } else { 0.10 }));
                painter.rect_stroke(rect, h / 2.0, Stroke::new(1.0, alpha(p.rec, 0.45)), egui::StrokeKind::Inside);
                let mut x = rect.min.x + 12.0;
                let cy = rect.center().y;
                let pulse = 0.55 + 0.45 * (time * 4.0).sin().abs();
                painter.circle_filled(pos2(x + 4.0, cy), 6.5, alpha(p.rec, 0.25 * pulse));
                painter.circle_filled(pos2(x + 4.0, cy), 4.0, p.rec);
                x += 16.0;
                let label = mix(p.rec, p.text, 0.35);
                painter.text(pos2(x, cy), Align2::LEFT_CENTER, t("正在听", "Listening"), crate::fonts::medium(12.5), label);
                x += 50.0;
                for (i, level) in levels.iter().enumerate().take(WAVE_BARS) {
                    // Levels are usually small (0.02~0.15 when speaking); take the square root to spread them out
                    let v = (level * 7.0).clamp(0.0, 1.0).sqrt();
                    let bh = 2.0 + v * (h - 10.0);
                    let bx = x + i as f32 * 4.0;
                    let age = i as f32 / WAVE_BARS as f32;
                    painter.rect_filled(
                        Rect::from_center_size(pos2(bx + 1.0, cy), vec2(2.0, bh)),
                        1.0,
                        alpha(p.rec, 0.35 + 0.65 * age),
                    );
                }
                x += WAVE_BARS as f32 * 4.0 + 10.0;
                let time = format!("{}:{:02}", secs as u32 / 60, secs as u32 % 60);
                painter.text(pos2(x, cy), Align2::LEFT_CENTER, time, egui::FontId::monospace(11.5), p.text2);
                ui.ctx().request_repaint_after(Duration::from_millis(33));
                if resp.on_hover_text(tr!("松开{}结束;或点这里停止", "Release {} to finish, or click here to stop", self.ptt_key_label())).clicked() {
                    self.on_ptt(PttAction::StopRecording);
                }
            }
            VoiceUi::Working(stage) => {
                capsule_filled(ui, h, alpha(p.accent, if p.dark { 0.14 } else { 0.10 }), |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(22.0, h), Sense::hover());
                    for k in 0..3 {
                        let phase = (time * 5.0 - k as f32 * 0.7).sin() * 0.5 + 0.5;
                        let c = pos2(r.min.x + 4.0 + k as f32 * 7.0, r.center().y - phase * 2.5);
                        ui.painter().circle_filled(c, 2.4, alpha(p.accent, 0.45 + 0.55 * phase));
                    }
                    let text = if stage.is_empty() { t("识别中", "Transcribing").to_string() } else { stage.trim_end_matches('…').to_string() };
                    ui.label(RichText::new(text).font(font.clone()).color(mix(p.accent, p.text, 0.4)));
                });
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
        }
    }

    /// Live caption: during recording / recognition, show what's been heard so far, right after the capsule
    fn live_caption(&mut self, ui: &mut Ui, p: &Palette) {
        // Screenshot tests preview a voice state without a real recording
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut recording = self.pipeline.is_recording();
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut busy = self.pipeline.is_busy();
        #[cfg(test)]
        match &self.preview_voice {
            Some(VoiceUi::Recording { .. }) => recording = true,
            Some(VoiceUi::Working(_)) => busy = true,
            _ => {}
        }
        if !(recording || busy) {
            return;
        }
        let Some(text) = self.caption.as_deref().filter(|t| !t.is_empty()) else { return };
        let color = if recording { p.text2 } else { p.text3 };
        let resp = ui.add(
            egui::Label::new(RichText::new(text).italics().color(color))
                .truncate()
                .wrap_mode(egui::TextWrapMode::Truncate),
        );
        resp.on_hover_text(tr!("实时字幕(预览,松开后以最终识别为准)\n{text}", "Live caption (preview; the final transcription after release wins)\n{text}"));
    }

    /// Result of the last operation (typed / error), fades out after 15 seconds
    fn status_message(&mut self, ui: &mut Ui, p: &Palette) {
        if self.pipeline.is_busy() && !self.status.is_error {
            return; // the stage text is already in the capsule
        }
        let Some(at) = self.status.at else { return };
        let age = at.elapsed().as_secs_f32();
        let a = if self.status.is_error { 1.0 } else { ((STATUS_TTL - age) / STATUS_FADE).clamp(0.0, 1.0) };
        if a <= 0.0 || self.status.text.is_empty() {
            return;
        }
        if a < 1.0 {
            ui.ctx().request_repaint();
        } else if !self.status.is_error {
            ui.ctx().request_repaint_after(Duration::from_secs_f32(STATUS_TTL - STATUS_FADE - age + 0.05));
        }
        let (icon, color) = if self.status.is_error { (Icon::Alert, p.error) } else { (Icon::Check, p.done) };
        let (r, _) = ui.allocate_exact_size(vec2(14.0, 24.0), Sense::hover());
        icons::paint(ui.painter(), r, 13.0, icon, alpha(color, a));
        // Truncate if too long; the full text is in the hover tooltip
        let text_color = if self.status.is_error { p.error } else { p.text2 };
        let resp = ui.add(
            egui::Label::new(RichText::new(&self.status.text).color(alpha(text_color, a)))
                .truncate()
                .wrap_mode(egui::TextWrapMode::Truncate)
                .sense(Sense::click()),
        );
        if self.status.is_error {
            // Errors don't go away on their own: click to dismiss
            let resp = resp.on_hover_text(tr!("{}\n\n点击收起", "{}\n\nClick to dismiss", self.status.text)).on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                self.status = Default::default();
            }
        } else {
            resp.on_hover_text(&self.status.text);
        }
    }

    // MARK: Quick buttons

    /// Total width of the quick button row (0 when there are no buttons to show)
    fn quick_buttons_width(&self, ui: &Ui) -> f32 {
        let chips: Vec<f32> = self
            .settings
            .quick_buttons
            .iter()
            .filter(|b| b.payload().is_some())
            .map(|b| quick_chip_width(ui, &b.title(), b.run) + 2.0 + ui.spacing().item_spacing.x * 2.0)
            .collect();
        if chips.is_empty() { 0.0 } else { chips.iter().sum::<f32>() + 6.0 }
    }

    /// When the window is narrow and the quick buttons don't fit: collapse into a "⋯" that opens the same list of buttons
    fn quick_buttons_overflow(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        let resp = kit::icon_button(ui, Icon::More, false, t("快捷按钮(窗口窄,收起来了)", "Quick buttons (collapsed: window is narrow)"));
        let mut fire = None;
        let mut edit = false;
        egui::Popup::menu(&resp).align(egui::RectAlign::BOTTOM).width(220.0).gap(6.0).show(|ui| {
            for (i, b) in self.settings.quick_buttons.iter().enumerate() {
                if b.payload().is_none() {
                    continue;
                }
                let label = if b.run { format!("▶ {}", b.title()) } else { b.title() };
                if ui.button(label).on_hover_text(b.text.trim()).clicked() {
                    fire = Some(i);
                    ui.close();
                }
            }
            ui.separator();
            if ui.button(t("编辑快捷按钮…", "Edit quick buttons…")).clicked() {
                edit = true;
                ui.close();
            }
        });
        self.fire_quick_button(fire);
        if edit {
            self.show_settings = true;
            crate::settings_ui::select_tab(ui.ctx(), crate::settings_ui::Tab::Terminal);
        }
    }

    fn fire_quick_button(&self, index: Option<usize>) {
        if let Some((text, run)) = index.and_then(|i| self.settings.quick_buttons[i].payload()) {
            if let Some(s) = self.active_session() {
                s.paste(&text);
                if run {
                    s.write(b"\r".to_vec());
                }
            }
        }
    }

    /// Quick buttons on the status bar (maintained in Settings → Terminal → Quick buttons, one set for the whole app).
    /// One click types the content into the current active pane; only those with "Press Enter" checked submit automatically
    fn quick_buttons_bar(&mut self, ui: &mut Ui, p: &Palette) {
        // Ones with no content yet (just added via "Add" in settings) aren't shown
        if self.settings.quick_buttons.iter().all(|b| b.payload().is_none()) {
            return;
        }
        ui.add_space(6.0);
        let mut fire = None;
        let mut edit = false;
        // Right-to-left: place them in reverse so the on-screen order matches settings
        for (i, b) in self.settings.quick_buttons.iter().enumerate().rev() {
            if b.payload().is_none() {
                continue;
            }
            let resp = quick_chip(ui, p, &b.title(), b.run);
            let how = if b.run { t("点击输入并回车执行", "Click to type and run") } else { t("点击输入到当前窗格(不回车)", "Click to type into the current pane (no Return)") };
            let resp = resp.on_hover_text(tr!("{}\n\n{how} · 右键编辑", "{}\n\n{how} · right-click to edit", b.text.trim()));
            if resp.clicked() {
                fire = Some(i);
            }
            resp.context_menu(|ui| {
                if ui.button(t("编辑快捷按钮…", "Edit quick buttons…")).clicked() {
                    edit = true;
                    ui.close();
                }
            });
            ui.add_space(2.0);
        }
        self.fire_quick_button(fire);
        if edit {
            self.show_settings = true;
            crate::settings_ui::select_tab(ui.ctx(), crate::settings_ui::Tab::Terminal);
        }
    }

    // MARK: Favorite projects

    pub(crate) fn projects_menu(&mut self, ui: &mut Ui) {
        let p = palette(ui.ctx());
        let mut launch = None;
        let mut remove = None;
        let mut add = false;
        let mut create = false;
        let mut retag = None;
        let resp = kit::icon_button(
            ui,
            Icon::FolderPlay,
            false,
            t(
                "常用项目\n点开选一个目录:进入它并启动它的 agent(Claude Code / Codex / Antigravity / Copilot);也能在这里新建项目",
                "Projects\nPick a folder to cd into it and start its agent (Claude Code / Codex / Antigravity / Copilot), or create a new project here",
            ),
        );
        // 10 folders per column; more than 10 → a second column (Projects holds at most MAX_PROJECTS = 20)
        const PER_COL: usize = 10;
        const COL_W: f32 = 260.0;
        let full = self.settings.projects_full();
        let cols = self.settings.claude_dirs.len().div_ceil(PER_COL).max(1);
        let menu_w = COL_W * cols as f32 + 8.0 * (cols - 1) as f32;
        egui::Popup::menu(&resp).align(egui::RectAlign::BOTTOM).width(menu_w).gap(6.0).show(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(t("常用项目", "Projects")).font(crate::fonts::semibold(11.5)).color(p.text3));
            ui.add_space(2.0);
            let mut dirs = self.settings.claude_dirs.clone();
            dirs.sort_by_key(|d| (widgets::dir_name(d).to_lowercase(), d.clone()));
            if dirs.is_empty() {
                ui.label(RichText::new(t("还没有保存的目录", "No saved folders yet")).font(style::small()).color(p.text3));
            }
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for chunk in dirs.chunks(PER_COL) {
                    ui.vertical(|ui| {
                        ui.set_width(COL_W);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for dir in chunk {
                            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
                            let hovered = resp.hovered();
                            if hovered {
                                ui.painter().rect_filled(row, 6.0, p.hover);
                            }
                            let icon_rect = Rect::from_center_size(pos2(row.min.x + 14.0, row.center().y), vec2(16.0, 16.0));
                            icons::paint(ui.painter(), icon_rect, 14.0, Icon::Folder, p.text2);
                            let agent = self.settings.project_agent(&dir);
                            // Agent tag left of the trash can; click it to change which agent the folder starts
                            let tag_galley = ui.painter().layout_no_wrap(agent.short().to_string(), crate::fonts::medium(10.5), p.text3);
                            let tag = Rect::from_min_max(pos2(row.max.x - 32.0 - tag_galley.size().x - 12.0, row.center().y - 9.0), pos2(row.max.x - 32.0, row.center().y + 9.0));
                            let tag_resp = ui.interact(tag, resp.id.with("agent"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                            ui.painter().rect_filled(tag, 5.0, if tag_resp.hovered() { p.pressed } else { p.control });
                            ui.painter().galley(tag.center() - tag_galley.size() / 2.0, tag_galley, p.text2);
                            let name_clip = Rect::from_min_max(row.min, pos2(tag.min.x - 4.0, row.max.y));
                            ui.painter().with_clip_rect(name_clip).text(pos2(row.min.x + 30.0, row.center().y), Align2::LEFT_CENTER, widgets::dir_name(&dir), style::body(), p.text);
                            let trash = Rect::from_center_size(pos2(row.max.x - 14.0, row.center().y), vec2(22.0, 22.0));
                            let trash_resp = ui.interact(trash, resp.id.with("trash"), Sense::click());
                            if hovered || trash_resp.hovered() {
                                if trash_resp.hovered() {
                                    ui.painter().rect_filled(trash, 5.0, p.pressed);
                                }
                                icons::paint(ui.painter(), trash, 13.0, Icon::Trash, if trash_resp.hovered() { p.error } else { p.text3 });
                            }
                            if trash_resp.on_hover_text(t("移除", "Remove")).clicked() {
                                remove = Some(dir.clone());
                            } else if tag_resp.on_hover_text(tr!("用 {} 启动,点击更改", "Starts {}; click to change", agent.label())).clicked() {
                                retag = Some((dir.clone(), agent));
                                ui.close();
                            } else if resp.on_hover_text(format!("cd {} && {}", dir.display(), agent.command())).clicked() {
                                launch = Some(dir.clone());
                                ui.close();
                            }
                        }
                    });
                }
            });
            ui.add_space(2.0);
            kit::hairline(ui);
            ui.add_space(2.0);
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(row, 6.0, p.hover);
            }
            let icon_rect = Rect::from_center_size(pos2(row.min.x + 14.0, row.center().y), vec2(16.0, 16.0));
            let add_color = if full { p.text3 } else { p.accent };
            icons::paint(ui.painter(), icon_rect, 13.0, Icon::Plus, add_color);
            ui.painter().text(pos2(row.min.x + 30.0, row.center().y), Align2::LEFT_CENTER, t("添加目录…", "Add folder…"), style::body(), add_color);
            let full_tip = tr!("常用项目最多 {} 个,先移除一些再添加", "Projects holds at most {} folders; remove some first", vg_core::settings::MAX_PROJECTS);
            let resp = if full { resp.on_hover_text(full_tip.clone()) } else { resp };
            if resp.clicked() && !full {
                add = true;
                ui.close();
            }
            let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(row, 6.0, p.hover);
            }
            let icon_rect = Rect::from_center_size(pos2(row.min.x + 14.0, row.center().y), vec2(16.0, 16.0));
            icons::paint(ui.painter(), icon_rect, 14.0, Icon::Folder, add_color);
            ui.painter().text(pos2(row.min.x + 30.0, row.center().y), Align2::LEFT_CENTER, t("新建项目…", "New project…"), style::body(), add_color);
            let root = self.settings.projects_root();
            if full {
                resp.on_hover_text(full_tip);
            } else if resp
                .on_hover_text(tr!(
                    "在 {} 下新建文件夹(已存在就直接用),加入常用项目,在新标签页进入它并启动选定的 agent",
                    "Create a folder in {} (or reuse it if it exists), add it to Projects, and open it in a new tab running the agent you pick",
                    vg_core::loader::tilde(&root)
                ))
                .clicked()
            {
                create = true;
                ui.close();
            }
        });

        if let Some(dir) = launch {
            let tabs = self.tabs_in_dir(&dir, true);
            if tabs.is_empty() {
                self.launch_agent_in(&dir);
            } else {
                self.open_dir_confirm = Some(PendingOpen { dir, action: OpenAction::Favorite, tabs });
            }
        }
        if create {
            self.new_project = Some(String::new());
            self.new_project_focus = true;
            self.new_project_agent = self.settings.last_project_agent;
        }
        if let Some(dir) = remove {
            self.settings.remove_project(&dir);
            let _ = self.settings.save();
        }
        if retag.is_some() {
            self.add_project = retag;
        }
        if add {
            if let Some(dir) = rfd::FileDialog::new()
                .set_title(t("选择一个项目目录(点击菜单项会 cd 进入并启动它的 agent)", "Choose a project folder (clicking it in the menu will cd into it and start its agent)"))
                .pick_folder()
            {
                // Next: pick which agent it starts (a folder already in the list keeps its current choice preselected)
                let agent = if self.settings.claude_dirs.contains(&dir) { self.settings.project_agent(&dir) } else { self.settings.last_project_agent };
                self.add_project = Some((dir, agent));
            }
        }
    }

    /// Run `cd <dir> && <its agent>` in the current active pane
    fn launch_agent_in(&self, dir: &std::path::Path) {
        if let Some(s) = self.active_session() {
            s.write(vg_core::shell::launch_agent_command(dir, self.settings.project_agent(dir)).into_bytes());
        }
    }

    /// "Add folder…" second step (also "change agent" from a row's tag): choose which agent the folder starts, then save it to Projects
    pub(crate) fn add_project_dialog(&mut self, ctx: &egui::Context) {
        let Some((dir, mut agent)) = self.add_project.clone() else { return };
        let p = palette(ctx);
        let existing = self.settings.claude_dirs.contains(&dir);
        let frame = egui::Frame::NONE
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(14)
            .shadow(ctx.global_style().visuals.window_shadow)
            .inner_margin(22);
        let (mut confirm, mut cancel) = (false, false);
        egui::Modal::new(egui::Id::new("add-project")).frame(frame).backdrop_color(Color32::from_black_alpha(110)).show(ctx, |ui| {
            ui.set_width(380.0);
            let title = if existing { t("更改启动的 agent", "Change the agent") } else { t("添加目录", "Add folder") };
            ui.label(RichText::new(title).font(crate::fonts::semibold(16.0)).color(p.text));
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(vg_core::loader::tilde(&dir)).font(style::small()).color(p.text3)).truncate());
            ui.add_space(14.0);
            agent_picker(ui, &mut agent);
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(tr!("点击菜单项时执行 cd … && {}", "Clicking it runs cd … && {}", agent.command())).font(style::small()).color(p.text3)).truncate());
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = if existing { t("保存", "Save") } else { t("添加", "Add") };
                if kit::button(ui, ok, kit::Kind::Primary, true).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                    confirm = true;
                }
                if kit::button(ui, t("取消", "Cancel"), kit::Kind::Secondary, true).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    cancel = true;
                }
            });
        });
        if cancel {
            self.add_project = None;
        } else if confirm {
            self.add_project = None;
            if !self.settings.add_project(dir.clone(), agent) {
                self.set_status(tr!("常用项目最多 {} 个,先移除一些再添加", "Projects holds at most {} folders; remove some first", vg_core::settings::MAX_PROJECTS), true);
                return;
            }
            match self.settings.save() {
                Ok(()) => self.set_status(tr!("{} 将用 {} 启动", "{} will start {}", vg_core::loader::tilde(&dir), agent.label()), false),
                Err(e) => self.set_status(tr!("设置保存失败:{e}", "Couldn't save settings: {e}"), true),
            }
        } else {
            self.add_project = Some((dir, agent));
        }
    }

    /// "New project" popup: create the folder under the project directory if missing → add it to favorite projects → open a new tab in it and start Claude
    pub(crate) fn new_project_dialog(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        let root = self.settings.projects_root();
        let frame = egui::Frame::NONE
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(14)
            .shadow(ctx.global_style().visuals.window_shadow)
            .inner_margin(22);
        let mut confirm = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::new("new-project")).frame(frame).backdrop_color(Color32::from_black_alpha(110)).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new(t("新建项目", "New project")).font(crate::fonts::semibold(16.0)).color(p.text));
            ui.add_space(4.0);
            ui.label(
                RichText::new(tr!(
                    "在 {} 下新建文件夹(已存在就直接用),加入常用项目,并在新标签页进入它启动选定的 agent。父目录可在设置里改。",
                    "Creates a folder in {} (or reuses it if it exists), adds it to Projects and opens it in a new tab running the agent you pick. You can change the parent folder in Settings.",
                    vg_core::loader::tilde(&root)
                ))
                    .font(style::small())
                    .color(p.text2),
            );
            ui.add_space(12.0);
            let draft = self.new_project.get_or_insert_with(String::new);
            let edit = ui.add_sized(
                vec2(ui.available_width(), 28.0),
                egui::TextEdit::singleline(draft).hint_text(t("项目名(文件夹名)", "Project name (folder name)")).margin(vec2(8.0, 4.0)),
            );
            // Take focus from the terminal when just opened; don't grab it after that, or clicking elsewhere would get pulled back
            if self.new_project_focus || ui.ctx().memory(|m| m.focused().is_none()) {
                edit.request_focus();
                self.new_project_focus = false;
            }
            let name = draft.trim().to_string();
            let valid = !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\']);
            let preview = if valid {
                let target = root.join(&name);
                let shown = vg_core::loader::tilde(&target);
                Some(if target.is_dir() { tr!("{shown}(已存在,将直接使用)", "{shown} (already exists; will be reused)") } else { shown })
            } else {
                None
            };
            ui.add_space(6.0);
            let note = match (&preview, name.is_empty()) {
                (Some(path), _) => RichText::new(path).font(style::small()).color(p.text3),
                (None, true) => RichText::new(" ").font(style::small()),
                (None, false) => RichText::new(t("名字不能含 / 或 \\,也不能是 . 或 ..", "The name can't contain / or \\, or be . or ..")).font(style::small()).color(p.error),
            };
            ui.add(egui::Label::new(note).truncate());
            ui.add_space(10.0);
            agent_picker(ui, &mut self.new_project_agent);
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if kit::button(ui, t("创建并启动", "Create and start"), kit::Kind::Primary, valid).clicked() || (valid && ui.input(|i| i.key_pressed(Key::Enter))) {
                    confirm = true;
                }
                if kit::button(ui, t("取消", "Cancel"), kit::Kind::Secondary, true).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    cancel = true;
                }
            });
        });
        if cancel {
            self.new_project = None;
        } else if confirm {
            let name = self.new_project.take().unwrap_or_default();
            let agent = self.new_project_agent;
            let dir = root.join(name.trim());
            let tabs = if dir.is_dir() { self.tabs_in_dir(&dir, false) } else { Vec::new() };
            if tabs.is_empty() {
                self.create_project(ctx, &root, &name, agent);
            } else {
                self.open_dir_confirm = Some(PendingOpen { dir, action: OpenAction::NewProject { root, name, agent }, tabs });
            }
        }
    }

    /// Warning: the folder about to be opened is already open in another tab. Open anyway / switch to that tab / cancel
    pub(crate) fn open_dir_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.open_dir_confirm.as_ref() else { return };
        let p = palette(ctx);
        let frame = egui::Frame::NONE
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(14)
            .shadow(ctx.global_style().visuals.window_shadow)
            .inner_margin(22);
        let shown = vg_core::loader::tilde(&pending.dir);
        let names = self.tab_titles(&pending.tabs).iter().map(|n| format!("{}{n}{}", t("「", "\u{201c}"), t("」", "\u{201d}"))).collect::<Vec<_>>().join(t(" ", ", "));
        let first = pending.tabs[0];
        let (mut open, mut switch, mut cancel) = (false, false, false);
        egui::Modal::new(egui::Id::new("confirm-open-dir")).frame(frame).backdrop_color(Color32::from_black_alpha(110)).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new(t("目录已在其他标签页打开", "Folder already open in another tab")).font(crate::fonts::semibold(16.0)).color(p.text));
            ui.add_space(4.0);
            ui.add(egui::Label::new(RichText::new(&shown).font(style::small()).color(p.text3)).truncate());
            ui.add_space(6.0);
            ui.label(
                RichText::new(tr!(
                    "标签页 {names} 已经在这个目录里。再打开一个会话,两边可能同时改同一份文件。仍要打开吗?",
                    "Tab {names} is already in this folder. Another session here may edit the same files at the same time. Open it anyway?"
                ))
                .color(p.text2),
            );
            ui.add_space(18.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if kit::button(ui, t("仍然打开", "Open anyway"), kit::Kind::Primary, true).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                    open = true;
                }
                if kit::button(ui, t("切换到该标签页", "Switch to that tab"), kit::Kind::Secondary, true).clicked() {
                    switch = true;
                }
                if kit::button(ui, t("取消", "Cancel"), kit::Kind::Secondary, true).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    cancel = true;
                }
            });
        });
        if !(open || switch || cancel) {
            return;
        }
        let pending = self.open_dir_confirm.take().expect("checked above");
        if switch {
            if first < self.ws.tabs.len() {
                self.ws.select_tab(first);
            }
        } else if open {
            match pending.action {
                OpenAction::NewProject { root, name, agent } => self.create_project(ctx, &root, &name, agent),
                OpenAction::Favorite => self.launch_agent_in(&pending.dir),
            }
        }
    }

    fn create_project(&mut self, ctx: &egui::Context, root: &std::path::Path, name: &str, agent: vg_core::settings::ProjectAgent) {
        match vg_core::settings::create_project_dir(root, name) {
            Ok((dir, created)) => {
                // The menu blocks New project when Projects is full, so this only fails in a race; the tab still opens
                let _ = self.settings.add_project(dir.clone(), agent);
                if let Err(e) = self.settings.save() {
                    self.set_status(tr!("设置保存失败:{e}", "Couldn't save settings: {e}"), true);
                }
                // New tab whose shell starts in the folder, then run the agent there (input is buffered until the shell is ready)
                if !self.open_tab_with_agent(ctx, &dir, agent) {
                    return;
                }
                let shown = vg_core::loader::tilde(&dir);
                let label = agent.label();
                let msg = if created {
                    tr!("已新建 {shown},加入常用项目并在新标签页启动 {label}", "Created {shown}, added to Projects and started {label} in a new tab")
                } else {
                    tr!("{shown} 已存在,加入常用项目并在新标签页启动 {label}", "{shown} already exists; added to Projects and started {label} in a new tab")
                };
                self.set_status(msg, false);
            }
            Err(e) => self.set_status(e, true),
        }
    }

    // MARK: Popups

    pub(crate) fn help_window(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        let mut close = false;
        let screen = ctx.content_rect();
        let max_h = screen.height() - 120.0;
        // Narrows with a narrow window; narrower still switches to a single column rather than clipping the sides
        let width = 680.0_f32.min(screen.width() - 40.0).max(260.0);
        let two_cols = width >= 560.0;
        kit::window("快捷键").anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            ui.set_width(width);
            close = kit::window_header(ui, t("快捷键", "Keyboard shortcuts"), Some(&tr!("随时按 {} 打开这张表", "Press {} anytime to open this shortcuts sheet", Action::Help.label())));
            let global = self.global_hotkey_label();
            let sections = shortcuts::help_sections(&self.ptt_key_label(), global.as_deref());
            let show_section = |col: &mut Ui, section: &shortcuts::HelpSection| {
                kit::section(col, section.title);
                kit::card(col, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for (keys, desc) in &section.rows {
                        // Place the key on the right first; the description uses only the remaining width and truncates if needed (full text on hover), no longer overlapping the key
                        ui.allocate_ui_with_layout(vec2(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            shortcut_keys(ui, &p, keys);
                            ui.add_space(8.0);
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(*desc).color(p.text)).truncate());
                            });
                        });
                    }
                });
                col.add_space(10.0);
            };
            egui::ScrollArea::vertical().max_height(max_h).min_scrolled_height(max_h).show(ui, |ui| {
                status_icons_legend(ui, &p, two_cols);
                ui.add_space(10.0);
                if two_cols {
                    // Split the two columns roughly in half by row count
                    let (left, right): (Vec<_>, Vec<_>) = sections.iter().partition(|s| s.group.left_column());
                    ui.columns(2, |cols| {
                        for (col, list) in cols.iter_mut().zip([left, right]) {
                            for section in list {
                                show_section(col, section);
                            }
                        }
                    });
                } else {
                    for section in &sections {
                        show_section(ui, section);
                    }
                }
            });
        });
        if close {
            self.show_help = false;
        }
    }

    pub(crate) fn quit_dialog(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        let frame = egui::Frame::NONE
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(14)
            .shadow(ctx.global_style().visuals.window_shadow)
            .inner_margin(22);
        egui::Modal::new(egui::Id::new("confirm-quit")).frame(frame).backdrop_color(Color32::from_black_alpha(110)).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.label(RichText::new(t("退出 CompassOne?", "Quit CompassOne?")).font(crate::fonts::semibold(16.0)).color(p.text));
            ui.add_space(4.0);
            let n = self.ws.panes.len();
            ui.label(RichText::new(tr!("{n} 个窗格里的 shell,以及其中正在运行的程序,都会被挂断。", "The shells in {n} panes, and any programs running in them, will be terminated.")).color(p.text2));
            ui.add_space(18.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if kit::button(ui, t("退出", "Quit"), kit::Kind::Danger, true).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                    self.quit_confirmed = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if kit::button(ui, t("取消", "Cancel"), kit::Kind::Secondary, true).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    self.confirm_quit = false;
                }
            });
        });
    }
}

fn quick_chip_width(ui: &Ui, title: &str, run: bool) -> f32 {
    let w = ui.painter().layout_no_wrap(title.to_string(), style::small(), Color32::WHITE).size().x;
    w + 16.0 + if run { 14.0 } else { 0.0 }
}

/// Top of the shortcuts table: what each icon in the status bar's bottom-right row is (they have no labels; new users could only hover over each to guess)
fn status_icons_legend(ui: &mut Ui, p: &Palette, two_cols: bool) {
    let items: [(Icon, &str, &str); 10] = [
        (Icon::FolderPlay, t("常用项目", "Projects"), t("进入保存的目录并启动 Claude,也能新建项目", "Open a saved folder and start Claude, or create a project")),
        (Icon::Phone, t("远程", "Remote"), t("手机浏览器或另一台电脑看窗格、输入,还能替窗格执行命令", "Phone browser or another computer sees and types into panes, and can run a pane's commands")),
        (Icon::Chart, t("用量洞察", "Usage insights"), t("Token 用量、折合费用和省钱建议", "Token usage, estimated cost and savings tips")),
        (Icon::Notes, t("Agent 说明", "Agent instructions"), t("编辑 CLAUDE.md / AGENTS.md,存取模板", "Edit CLAUDE.md / AGENTS.md, save and load templates")),
        (Icon::Blocks, t("加载器", "Loader"), t("把技能、Agent、插件、MCP 加载进当前项目", "Load skills, agents, plugins and MCP into the current project")),
        (Icon::FolderTree, t("文件预览", "File preview"), t("只有一个窗格时,左边展开目录树和文件列表", "On a single-pane tab, show a folder tree and file list on the left")),
        (Icon::Sidebar, t("窗格列表", "Pane list"), t("左侧列出所有分屏和状态灯", "Lists every split and its status light on the left")),
        (Icon::Keyboard, t("快捷键", "Shortcuts"), t("就是这张表", "This shortcuts sheet")),
        (Icon::Gear, t("设置", "Settings"), t("语音引擎、麦克风、主题、快捷按钮等", "Voice engine, microphone, theme, quick buttons and more")),
        (Icon::More, t("快捷按钮", "Quick buttons"), t("窗口窄时收起来的快捷按钮;右键按钮可编辑", "Quick buttons collapsed when the window is narrow; right-click a button to edit")),
    ];
    kit::section(ui, t("状态栏图标", "Status bar icons"));
    kit::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        let cols = if two_cols { 2 } else { 1 };
        let row = |ui: &mut Ui, (icon, name, desc): (Icon, &str, &str)| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                ui.painter().rect_filled(r, 5.0, p.control);
                icons::paint(ui.painter(), r, 14.0, icon, p.text2);
                ui.label(RichText::new(name).color(p.text));
                ui.add(egui::Label::new(RichText::new(desc).font(style::small()).color(p.text3)).truncate());
            });
        };
        if cols == 2 {
            ui.columns(2, |c| {
                for (i, item) in items.into_iter().enumerate() {
                    row(&mut c[i % 2], item);
                }
            });
        } else {
            for item in items {
                row(ui, item);
            }
        }
        ui.label(
            RichText::new(t("左边是语音:点麦克风胶囊开始录音;底部的 claude 用量条可以点开看这个项目的用量", "On the left is voice: click the mic capsule to record; click the claude usage bar to see this project's usage"))
                .font(style::small())
                .color(p.text3),
        );
    });
}

/// Status bar quick button: small rounded block with a thin border; ones that press Enter carry a ▶
fn quick_chip(ui: &mut Ui, p: &Palette, title: &str, run: bool) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(title.to_string(), style::small(), p.text2);
    let icon_w = if run { 14.0 } else { 0.0 };
    let size = vec2(quick_chip_width(ui, title, run), 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
    let fill = if resp.is_pointer_button_down_on() {
        p.pressed
    } else if resp.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect(rect, 6.0, fill, Stroke::new(1.0, p.border), egui::StrokeKind::Inside);
    let color = if resp.hovered() { p.text } else { p.text2 };
    if run {
        let r = Rect::from_center_size(pos2(rect.min.x + 13.0, rect.center().y), vec2(12.0, 12.0));
        icons::paint(ui.painter(), r, 9.0, Icon::Play, p.accent);
    }
    let text_pos = pos2(rect.min.x + 8.0 + icon_w, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, color);
    resp
}

/// Capsule background (filled on hover), content laid out horizontally
fn capsule(ui: &mut Ui, h: f32, content: impl FnOnce(&mut Ui)) -> egui::Response {
    let p = palette(ui.ctx());
    let id = ui.id().with("capsule");
    let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());
    let fill = if hovered { p.hover } else { Color32::TRANSPARENT };
    let inner = capsule_filled(ui, h, fill, content);
    ui.interact(inner.rect, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn capsule_filled(ui: &mut Ui, h: f32, fill: Color32, content: impl FnOnce(&mut Ui)) -> egui::Response {
    egui::Frame::NONE
        .fill(fill)
        .corner_radius(CornerRadius::same((h / 2.0) as u8))
        .inner_margin(egui::Margin::symmetric(10, 0))
        .show(ui, |ui| {
            ui.set_height(h);
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.horizontal_centered(content);
        })
        .response
}

/// Placed in reverse in a right_to_left layout, so it reads in order on screen
fn shortcut_keys(ui: &mut Ui, p: &Palette, keys: &[KeyToken]) {
    ui.spacing_mut().item_spacing.x = 3.0;
    for token in keys.iter().rev() {
        match token {
            KeyToken::Cap(k) => {
                kit::keycap(ui, k);
            }
            KeyToken::Text(t) => {
                ui.add(egui::Label::new(RichText::new(t).font(style::small()).color(p.text3)).extend());
            }
        }
    }
}

/// "whisper · ggml-large-v3-turbo.bin" → "whisper · large-v3-turbo"
fn pretty_engine(name: &str) -> String {
    name.replace("ggml-", "").replace(".bin", "")
}

/// "Start with" row: which coding agent a favorite project runs
fn agent_picker(ui: &mut Ui, agent: &mut vg_core::settings::ProjectAgent) {
    use vg_core::settings::ProjectAgent;
    let p = palette(ui.ctx());
    ui.label(RichText::new(t("启动", "Start with")).font(style::small()).color(p.text2));
    ui.add_space(4.0);
    let labels = ProjectAgent::ALL.map(|a| match a {
        ProjectAgent::Claude => "Claude Code",
        ProjectAgent::Codex => "Codex",
        ProjectAgent::Antigravity => "Antigravity",
        ProjectAgent::Copilot => "Copilot",
    });
    let selected = ProjectAgent::ALL.iter().position(|a| a == agent).unwrap_or(0);
    if let Some(i) = kit::segmented(ui, &labels, selected) {
        *agent = ProjectAgent::ALL[i];
    }
}
