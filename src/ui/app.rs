use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Margin, RichText, Rounding, Stroke, TextureHandle, Vec2};

use crate::config::{
    builtin_presets, dock_label_from_path, is_supported_wallpaper, is_web_wallpaper,
    validate_local_wallpaper_path, AppRule, AppRuleAction, Config, DockOrientation, DockShortcut,
    MonitorLayout, ScheduleMode, TaskbarAppearance, TaskbarConfig, TaskbarStyle, TimeSlot,
    TodoItem, VisualizerColors, VisualizerMode, WidgetFont, WidgetPlacement, WidgetPreset,
    WidgetStyle, MAX_DOCK_ITEMS, MAX_NOTE_CHARS, MAX_TODO_ITEMS, MAX_WIDGET_PRESETS,
    SUPPORTED_EXTENSIONS,
};
use crate::ipc::{self, IpcCommand, IpcResponse, MonitorStatus};
use crate::optimizer;
use crate::startup;
use crate::thumbs::ThumbManager;
use crate::ui::icons;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ICON_64_RGBA: &[u8] = include_bytes!("../../assets/icon_64.rgba");

// Design tokens: neutral carbon studio + disciplined oxide accent
const BG_CANVAS: Color32 = Color32::from_rgb(13, 14, 17);
const BG_HEADER: Color32 = Color32::from_rgb(17, 18, 22);
const BG_SURFACE: Color32 = Color32::from_rgb(22, 24, 29);
const BG_HOVER: Color32 = Color32::from_rgb(31, 34, 42);
const BG_ACTIVE: Color32 = Color32::from_rgb(34, 24, 19);
const BORDER_DEFAULT: Color32 = Color32::from_rgb(36, 39, 47);
const BORDER_STRONG: Color32 = Color32::from_rgb(56, 61, 73);
const ACCENT: Color32 = Color32::from_rgb(232, 106, 31);
const ACCENT_HOVER: Color32 = Color32::from_rgb(245, 126, 51);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(238, 240, 244);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(156, 162, 174);
const TEXT_MUTED: Color32 = Color32::from_rgb(106, 112, 124);
const STATUS_LIVE: Color32 = Color32::from_rgb(74, 222, 128);
const STATUS_AUTO_PAUSED: Color32 = Color32::from_rgb(234, 179, 8);
const STATUS_PAUSED: Color32 = Color32::from_rgb(148, 163, 184);
const DANGER_BG: Color32 = Color32::from_rgb(50, 22, 26);
const DANGER_BORDER: Color32 = Color32::from_rgb(112, 46, 54);
const DANGER_TEXT: Color32 = Color32::from_rgb(252, 178, 178);

// Strict 3-radius scale
const R_BADGE: f32 = 4.0;
const R_CONTROL: f32 = 6.0;
const R_CARD: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonitorSelection {
    Index(usize),
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Library,
    Widgets,
    Taskbar,
    History,
    Schedule,
    Settings,
}

enum ThumbState {
    Loading,
    Ready(TextureHandle),
    Missing,
}

struct OptimizeState {
    progress: Arc<Mutex<(f32, Option<Result<PathBuf, String>>)>>,
}

struct Notice {
    text: String,
    is_error: bool,
}

pub struct OxideWallApp {
    config: Config,
    wallpapers: Vec<PathBuf>,
    monitors: Vec<MonitorStatus>,
    selected: MonitorSelection,
    page: Page,
    manual_paused: bool,
    muted: bool,
    volume: u8,
    engine_ready: bool,
    service_down: bool,
    last_error: Option<String>,
    notice: Option<Notice>,
    search: String,
    todo_draft: String,
    preset_name_draft: String,
    dock_label_draft: String,
    dock_path_draft: String,
    preview_drag: Option<(usize, Vec2)>,
    taskbar_preview_max: bool,
    rule_exe_draft: String,
    rule_action_draft: AppRuleAction,
    focus_search_next: bool,
    brand_tex: TextureHandle,
    thumbs: ThumbManager,
    thumb_cache: HashMap<PathBuf, ThumbState>,
    res_cache: HashMap<PathBuf, Option<(u32, u32)>>,
    res_in_flight: Vec<PathBuf>,
    res_tx: mpsc::Sender<(PathBuf, Option<(u32, u32)>)>,
    res_rx: mpsc::Receiver<(PathBuf, Option<(u32, u32)>)>,
    optimizing: Option<OptimizeState>,
    last_poll: Instant,
    config_mtime: Option<std::time::SystemTime>,
}

impl OxideWallApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_theme(&cc.egui_ctx);

        let brand_img = egui::ColorImage::from_rgba_unmultiplied([64, 64], ICON_64_RGBA);
        let brand_tex =
            cc.egui_ctx
                .load_texture("oxidewall_brand", brand_img, egui::TextureOptions::LINEAR);

        let (res_tx, res_rx) = mpsc::channel();
        let mut config = Config::load();
        config.start_on_boot = startup::is_start_on_boot_enabled();
        if config.history.is_empty() {
            let existing: Vec<PathBuf> = config
                .monitors
                .iter()
                .map(|m| m.video_path.clone())
                .filter(|p| !p.as_os_str().is_empty())
                .collect();
            for p in existing {
                config.push_history(p);
            }
        }
        let wallpapers = config.list_wallpapers();
        let mut app = Self {
            muted: config.muted,
            volume: config.volume,
            config,
            wallpapers,
            monitors: Vec::new(),
            selected: MonitorSelection::Index(0),
            page: Page::Library,
            manual_paused: false,
            engine_ready: false,
            service_down: false,
            last_error: None,
            notice: None,
            search: String::new(),
            todo_draft: String::new(),
            preset_name_draft: String::new(),
            dock_label_draft: String::new(),
            dock_path_draft: String::new(),
            preview_drag: None,
            taskbar_preview_max: false,
            rule_exe_draft: String::new(),
            rule_action_draft: AppRuleAction::Pause,
            focus_search_next: false,
            brand_tex,
            thumbs: ThumbManager::new(cc.egui_ctx.clone()),
            thumb_cache: HashMap::new(),
            res_cache: HashMap::new(),
            res_in_flight: Vec::new(),
            res_tx,
            res_rx,
            optimizing: None,
            last_poll: Instant::now(),
            config_mtime: std::fs::metadata(Config::config_path())
                .and_then(|m| m.modified())
                .ok(),
        };
        app.refresh_status();
        app.queue_thumbnails();
        app
    }

    fn queue_thumbnails(&mut self) {
        let mut paths = self.wallpapers.clone();
        paths.extend(self.config.history.iter().cloned());
        for mon in &self.monitors {
            if let Some(ref p) = mon.video_path {
                paths.push(PathBuf::from(p));
            }
        }
        for path in paths {
            if is_web_wallpaper(&path) {
                continue;
            }
            if !self.thumb_cache.contains_key(&path) {
                self.thumb_cache.insert(path.clone(), ThumbState::Loading);
                self.thumbs.request(path);
            }
        }
    }

    fn poll_thumbnails(&mut self, ctx: &egui::Context) {
        for (path, maybe_img) in self.thumbs.poll_results() {
            let state = match maybe_img {
                Some(img) => {
                    let key = format!("thumb:{}", path.display());
                    ThumbState::Ready(ctx.load_texture(key, img, egui::TextureOptions::LINEAR))
                }
                None => ThumbState::Missing,
            };
            self.thumb_cache.insert(path, state);
        }
    }

    fn request_resolution_probe(&mut self, path: &Path, ctx: &egui::Context) {
        if is_web_wallpaper(path)
            || self.res_cache.contains_key(path)
            || self.res_in_flight.iter().any(|p| p == path)
        {
            return;
        }
        let pb = path.to_path_buf();
        self.res_in_flight.push(pb.clone());
        let tx = self.res_tx.clone();
        let ctx_bg = ctx.clone();
        thread::spawn(move || {
            let res = optimizer::probe_video_resolution(&pb);
            let _ = tx.send((pb, res));
            ctx_bg.request_repaint();
        });
    }

    fn poll_resolution_probes(&mut self) {
        while let Ok((path, res)) = self.res_rx.try_recv() {
            self.res_in_flight.retain(|p| p != &path);
            self.res_cache.insert(path, res);
        }
    }

    fn refresh_status(&mut self) {
        match ipc::send_command(&IpcCommand::GetStatus) {
            Ok(IpcResponse::Status {
                monitors,
                manual_paused,
                muted,
                volume,
                engine_ready,
                last_error,
            }) => {
                self.monitors = monitors;
                self.manual_paused = manual_paused;
                self.muted = muted;
                self.volume = volume;
                self.engine_ready = engine_ready;
                self.service_down = false;
                self.last_error = last_error;
                if let MonitorSelection::Index(idx) = self.selected {
                    if !self.monitors.is_empty() && !self.monitors.iter().any(|m| m.index == idx) {
                        self.selected = MonitorSelection::Index(self.monitors[0].index);
                    }
                }
                self.queue_thumbnails();
            }
            Ok(IpcResponse::Error { message }) => {
                self.last_error = Some(message);
            }
            Ok(IpcResponse::Ok) => {}
            Err(e) => {
                self.service_down = true;
                self.last_error = Some(format!("Unable to reach wallpaper service: {e}"));
            }
        }
        self.last_poll = Instant::now();
        // Sync externally updated dock items / widget positions (e.g. desktop drag-and-drop)
        if self.page == Page::Widgets && self.preview_drag.is_none() {
            if let Ok(mtime) = std::fs::metadata(Config::config_path()).and_then(|m| m.modified()) {
                if self.config_mtime != Some(mtime) {
                    self.config_mtime = Some(mtime);
                    let disk = Config::load().widgets;
                    self.config.widgets.dock_items = disk.dock_items;
                    self.config.widgets.dock.x = disk.dock.x;
                    self.config.widgets.dock.y = disk.dock.y;
                }
            }
        }
    }

    fn restart_service(&mut self) {
        spawn_daemon();
        self.notice = Some(Notice {
            text: "Starting wallpaper service...".to_string(),
            is_error: false,
        });
        // Re-poll shortly instead of blocking the UI thread.
        self.last_poll = Instant::now() - Duration::from_millis(1500);
    }

    fn refresh_wallpapers(&mut self) {
        self.wallpapers = self.config.list_wallpapers();
        self.queue_thumbnails();
    }

    fn target_monitor_indices(&self) -> Vec<usize> {
        match self.selected {
            MonitorSelection::All => {
                if self.monitors.is_empty() {
                    vec![0]
                } else {
                    self.monitors.iter().map(|m| m.index).collect()
                }
            }
            MonitorSelection::Index(i) => vec![i],
        }
    }

    fn apply_wallpaper(&mut self, path: PathBuf) {
        let safe_path = match validate_local_wallpaper_path(&path) {
            Ok(p) => p,
            Err(e) => {
                self.notice = Some(Notice {
                    text: e,
                    is_error: true,
                });
                return;
            }
        };

        let path_str = safe_path.to_string_lossy().into_owned();
        let targets = self.target_monitor_indices();
        let mut had_error = None;

        for idx in targets {
            self.config.set_monitor_video(idx, safe_path.clone());
            match ipc::send_command(&IpcCommand::SetWallpaper {
                monitor_index: idx,
                path: path_str.clone(),
            }) {
                Ok(IpcResponse::Error { message }) => had_error = Some(message),
                Err(e) => had_error = Some(e),
                _ => {}
            }
        }

        self.config.push_history(safe_path.clone());
        let _ = self.config.save();
        if let Some(err) = had_error {
            self.notice = Some(Notice {
                text: err,
                is_error: true,
            });
        } else {
            self.notice = None;
        }
        self.refresh_status();
    }

    fn add_to_playlist(&mut self, path: &Path) {
        if let Ok(safe) = validate_local_wallpaper_path(path) {
            if !self.config.schedule.playlist.contains(&safe) {
                self.config.schedule.playlist.push(safe);
                self.save_and_reload();
                self.notice = Some(Notice {
                    text: format!("Added \"{}\" to playlist.", file_display_name(path)),
                    is_error: false,
                });
            } else {
                self.notice = Some(Notice {
                    text: "Already in playlist.".to_string(),
                    is_error: false,
                });
            }
        }
    }

    fn selected_monitor(&self) -> Option<&MonitorStatus> {
        match self.selected {
            MonitorSelection::Index(idx) => self.monitors.iter().find(|m| m.index == idx),
            MonitorSelection::All => self.monitors.first(),
        }
    }

    fn active_video_for_selection(&self) -> Option<&str> {
        match self.selected {
            MonitorSelection::Index(idx) => self
                .monitors
                .iter()
                .find(|m| m.index == idx)
                .and_then(|m| m.video_path.as_deref()),
            MonitorSelection::All => None,
        }
    }

    fn save_and_reload_widgets(&mut self, preserve_positions: bool) {
        if preserve_positions {
            let disk = Config::load().widgets;
            self.config.widgets.clock.x = disk.clock.x;
            self.config.widgets.clock.y = disk.clock.y;
            self.config.widgets.sysmon.x = disk.sysmon.x;
            self.config.widgets.sysmon.y = disk.sysmon.y;
            self.config.widgets.media.x = disk.media.x;
            self.config.widgets.media.y = disk.media.y;
            self.config.widgets.visualizer.x = disk.visualizer.x;
            self.config.widgets.visualizer.y = disk.visualizer.y;
            self.config.widgets.desk.x = disk.desk.x;
            self.config.widgets.desk.y = disk.desk.y;
            self.config.widgets.note.x = disk.note.x;
            self.config.widgets.note.y = disk.note.y;
            self.config.widgets.todo.x = disk.todo.x;
            self.config.widgets.todo.y = disk.todo.y;
            self.config.widgets.pomodoro.x = disk.pomodoro.x;
            self.config.widgets.pomodoro.y = disk.pomodoro.y;
            self.config.widgets.network.x = disk.network.x;
            self.config.widgets.network.y = disk.network.y;
            self.config.widgets.gpu.x = disk.gpu.x;
            self.config.widgets.gpu.y = disk.gpu.y;
            self.config.widgets.dock.x = disk.dock.x;
            self.config.widgets.dock.y = disk.dock.y;
            self.config.widgets.photo.x = disk.photo.x;
            self.config.widgets.photo.y = disk.photo.y;
        }
        if let Err(e) = self.config.save() {
            self.notice = Some(Notice {
                text: e,
                is_error: true,
            });
            return;
        }
        self.config_mtime = std::fs::metadata(Config::config_path())
            .and_then(|m| m.modified())
            .ok();
        if let Err(e) = ipc::send_command(&IpcCommand::ReloadWidgets) {
            self.notice = Some(Notice {
                text: e,
                is_error: true,
            });
        }
    }

    fn add_dock_paths(&mut self, paths: Vec<PathBuf>) {
        let mut added: Vec<String> = Vec::new();
        let mut hit_limit = false;
        for path in paths {
            if self.config.widgets.dock_items.len() >= MAX_DOCK_ITEMS {
                hit_limit = true;
                break;
            }
            let dup = self.config.widgets.dock_items.iter().any(|existing| {
                existing
                    .path
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&path.to_string_lossy())
            });
            if dup {
                continue;
            }
            let label = dock_label_from_path(&path);
            added.push(label.clone());
            self.config.widgets.dock_items.push(DockShortcut { label, path });
        }
        if !added.is_empty() {
            self.config.widgets.dock.enabled = true;
            self.save_and_reload_widgets(true);
            let msg = if added.len() == 1 {
                format!("Added \"{}\" to Shortcut Dock.", added[0])
            } else {
                format!("Added {} shortcuts to Shortcut Dock.", added.len())
            };
            self.notice = Some(Notice {
                text: msg,
                is_error: false,
            });
        } else if hit_limit {
            self.notice = Some(Notice {
                text: format!("Shortcut Dock is full (max {MAX_DOCK_ITEMS} items)."),
                is_error: true,
            });
        }
    }

    fn toggle_widget_edit_mode(&mut self) {
        let next = !self.config.widgets.edit_mode;
        match ipc::send_command(&IpcCommand::SetWidgetEditMode { enabled: next }) {
            Ok(_) => {
                // Reload latest coordinates saved by the daemon while dragging.
                self.config.widgets = Config::load().widgets;
            }
            Err(e) => {
                self.notice = Some(Notice {
                    text: e,
                    is_error: true,
                });
            }
        }
    }

    fn save_and_reload_taskbar(&mut self) {
        if let Err(e) = self.config.save() {
            self.notice = Some(Notice {
                text: e,
                is_error: true,
            });
            return;
        }
        if let Err(e) = ipc::send_command(&IpcCommand::ReloadTaskbar) {
            self.notice = Some(Notice {
                text: e,
                is_error: true,
            });
        }
    }

    fn save_and_reload(&mut self) {
        if let Err(e) = self.config.save() {
            self.notice = Some(Notice {
                text: e,
                is_error: true,
            });
            return;
        }
        if let Err(e) = ipc::send_command(&IpcCommand::ReloadConfig) {
            self.notice = Some(Notice {
                text: e,
                is_error: true,
            });
        }
        self.refresh_status();
    }

    fn start_optimize_1080p(&mut self, source: PathBuf, ctx: egui::Context) {
        if self.optimizing.is_some() {
            return;
        }
        let progress = Arc::new(Mutex::new((0.0_f32, None)));
        let prog_bg = Arc::clone(&progress);
        self.optimizing = Some(OptimizeState { progress });
        self.notice = None;

        thread::spawn(move || {
            let res = optimizer::transcode_to_1080p(&source, |frac| {
                if let Ok(mut s) = prog_bg.lock() {
                    s.0 = frac;
                }
                ctx.request_repaint();
            });
            if let Ok(mut s) = prog_bg.lock() {
                s.0 = 1.0;
                s.1 = Some(res);
            }
            ctx.request_repaint();
        });
    }

    fn poll_optimizer(&mut self) {
        let finished = if let Some(ref opt) = self.optimizing {
            opt.progress.lock().ok().and_then(|mut s| s.1.take())
        } else {
            return;
        };

        if let Some(result) = finished {
            self.optimizing = None;
            match result {
                Ok(opt_path) => {
                    self.apply_wallpaper(opt_path);
                    self.notice = Some(Notice {
                        text: "Converted to 1080p and applied to reduce memory usage.".to_string(),
                        is_error: false,
                    });
                }
                Err(e) => {
                    self.notice = Some(Notice {
                        text: format!("Optimization failed: {e}"),
                        is_error: true,
                    });
                }
            }
        }
    }

    fn toggle_pause(&mut self) {
        let next = !self.manual_paused;
        if ipc::send_command(&IpcCommand::SetPaused { paused: next }).is_ok() {
            self.manual_paused = next;
        }
    }

    fn toggle_mute(&mut self) {
        let next = !self.muted;
        if ipc::send_command(&IpcCommand::SetMute { muted: next }).is_ok() {
            self.muted = next;
            self.config.muted = next;
        }
    }

    fn render_thumbnail(&self, ui: &mut egui::Ui, path: &Path, rect: egui::Rect, dimmed: bool) {
        let painter = ui.painter();
        painter.rect_filled(rect, R_CONTROL, Color32::from_rgb(19, 22, 29));

        if is_web_wallpaper(path) {
            // Subtle architectural blueprint grid for local HTML/3D web scenes
            let grid = Color32::from_rgba_unmultiplied(255, 255, 255, 9);
            let step = 18.0_f32;
            let mut gx = rect.left() + step;
            while gx < rect.right() {
                painter.line_segment(
                    [egui::pos2(gx, rect.top() + 2.0), egui::pos2(gx, rect.bottom() - 2.0)],
                    Stroke::new(1.0_f32, grid),
                );
                gx += step;
            }
            let mut gy = rect.top() + step;
            while gy < rect.bottom() {
                painter.line_segment(
                    [egui::pos2(rect.left() + 2.0, gy), egui::pos2(rect.right() - 2.0, gy)],
                    Stroke::new(1.0_f32, grid),
                );
                gy += step;
            }
            let icon_rect = egui::Rect::from_center_size(rect.center() - Vec2::new(0.0, 6.0), Vec2::splat(24.0));
            icons::paint_web_globe(painter, icon_rect, Color32::from_rgb(132, 170, 214));
            painter.text(
                rect.center() + Vec2::new(0.0, 17.0),
                egui::Align2::CENTER_CENTER,
                "HTML · Interactive",
                egui::FontId::proportional(10.5_f32),
                TEXT_MUTED,
            );
            return;
        }

        if let Some(ThumbState::Ready(tex)) = self.thumb_cache.get(path) {
            let uv = cover_uv(tex.size_vec2(), rect.size());
            let tint = if dimmed {
                Color32::from_gray(215)
            } else {
                Color32::WHITE
            };
            painter.image(tex.id(), rect, uv, tint);
        } else {
            let label = match self.thumb_cache.get(path) {
                Some(ThumbState::Loading) => "Loading",
                _ => "No preview",
            };
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::proportional(11.5_f32),
                TEXT_MUTED,
            );
        }
    }

    fn enabled_widget_count(&self) -> usize {
        let w = &self.config.widgets;
        [
            w.clock.enabled,
            w.sysmon.enabled,
            w.media.enabled,
            w.visualizer.enabled,
            w.network.enabled,
            w.gpu.enabled,
            w.dock.enabled,
            w.photo.enabled,
            w.note.enabled,
            w.todo.enabled,
            w.pomodoro.enabled,
            w.desk.enabled,
        ]
        .into_iter()
        .filter(|&e| e)
        .count()
    }

    fn render_sidebar(&mut self, ctx: &egui::Context) {
        let active_path = self
            .selected_monitor()
            .and_then(|m| m.video_path.as_deref().map(PathBuf::from));
        if let Some(ref p) = active_path {
            self.request_resolution_probe(p, ctx);
        }

        let (status_text, dot_color) = if !self.engine_ready {
            ("Starting", STATUS_AUTO_PAUSED)
        } else if self.manual_paused {
            ("Paused", STATUS_PAUSED)
        } else if self.selected_monitor().map_or(false, |m| m.occluded) {
            ("Auto-paused", STATUS_AUTO_PAUSED)
        } else {
            ("Playing", STATUS_LIVE)
        };

        let lib_count = self.wallpapers.len();
        let wid_count = self.enabled_widget_count();
        let hist_count = self.config.history.len();
        let compact = ctx.screen_rect().width() < 720.0;

        let nav_items: [(Page, &str, Option<String>, fn(&egui::Painter, egui::Rect, Color32)); 6] = [
            (Page::Library, "Library", Some(format!("{lib_count}")), icons::paint_grid),
            (
                Page::Widgets,
                "Widgets",
                if wid_count > 0 { Some(format!("{wid_count}/12")) } else { None },
                icons::paint_widgets,
            ),
            (
                Page::Taskbar,
                "Taskbar",
                if self.config.taskbar.enabled { Some("ON".to_string()) } else { None },
                icons::paint_taskbar,
            ),
            (
                Page::History,
                "History",
                if hist_count > 0 { Some(format!("{hist_count}")) } else { None },
                icons::paint_history,
            ),
            (Page::Schedule, "Schedule", None, icons::paint_schedule),
            (Page::Settings, "Settings", None, icons::paint_settings),
        ];

        if compact {
            egui::SidePanel::left("sidebar_compact")
                .resizable(false)
                .exact_width(64.0)
                .frame(
                    egui::Frame::none()
                        .fill(BG_HEADER)
                        .inner_margin(Margin::symmetric(8.0, 12.0))
                        .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT)),
                )
                .show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add(
                            egui::Image::new(&self.brand_tex)
                                .fit_to_exact_size(Vec2::splat(28.0))
                                .rounding(Rounding::same(6.0)),
                        )
                        .on_hover_text(format!("OxideWall · {status_text}"));
                        ui.add_space(4.0);
                        let (dot_r, _) =
                            ui.allocate_exact_size(Vec2::splat(7.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot_r.center(), 3.0_f32, dot_color);

                        ui.add_space(12.0);

                        for (page, label, badge, icon_fn) in nav_items {
                            let active = self.page == page;
                            let tip = match badge {
                                Some(ref b) => format!("{label} ({b})"),
                                None => label.to_string(),
                            };
                            if sidebar_nav_icon(ui, active, icon_fn).on_hover_text(tip).clicked() {
                                if page == Page::Widgets && self.page != Page::Widgets {
                                    self.config.widgets = Config::load().widgets;
                                }
                                if page == Page::Taskbar && self.page != Page::Taskbar {
                                    self.config.taskbar = Config::load().taskbar;
                                }
                                self.page = page;
                            }
                            ui.add_space(4.0);
                        }
                    });

                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                        let mute_tip = if self.muted { "Unmute (M)" } else { "Mute (M)" };
                        if icon_only_button(ui, self.muted, |p, r, c| {
                            icons::paint_volume(p, r, self.muted, c);
                        })
                        .on_hover_text(mute_tip)
                        .clicked()
                        {
                            self.toggle_mute();
                        }
                        ui.add_space(6.0);
                        let pause_tip = if self.manual_paused { "Resume (Space)" } else { "Pause (Space)" };
                        if icon_only_button(ui, self.manual_paused, |p, r, c| {
                            if self.manual_paused {
                                icons::paint_play(p, r, c);
                            } else {
                                icons::paint_pause(p, r, c);
                            }
                        })
                        .on_hover_text(pause_tip)
                        .clicked()
                        {
                            self.toggle_pause();
                        }
                    });
                });
            return;
        }

        egui::SidePanel::left("sidebar")
            .resizable(true)
            .default_width(204.0)
            .width_range(178.0..=260.0)
            .frame(
                egui::Frame::none()
                    .fill(BG_HEADER)
                    .inner_margin(Margin::symmetric(12.0, 14.0))
                    .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT)),
            )
            .show(ctx, |ui| {
                // Brand header
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Image::new(&self.brand_tex)
                            .fit_to_exact_size(Vec2::splat(26.0))
                            .rounding(Rounding::same(6.0)),
                    );
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new("OxideWall")
                                .size(14.5_f32)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            let (dot_r, _) = ui.allocate_exact_size(Vec2::splat(7.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot_r.center(), 3.0_f32, dot_color);
                            ui.label(RichText::new(status_text).color(TEXT_MUTED).size(11.0_f32));
                        });
                    });
                });

                ui.add_space(16.0);

                // Primary navigation rail
                for (page, label, badge, icon_fn) in nav_items {
                    let active = self.page == page;
                    if sidebar_nav_item(ui, active, label, badge.as_deref(), icon_fn).clicked() {
                        if page == Page::Widgets && self.page != Page::Widgets {
                            self.config.widgets = Config::load().widgets;
                        }
                        if page == Page::Taskbar && self.page != Page::Taskbar {
                            self.config.taskbar = Config::load().taskbar;
                        }
                        self.page = page;
                    }
                    ui.add_space(2.0);
                }

                if self.monitors.len() > 1 {
                    ui.add_space(12.0);
                    ui.label(RichText::new("DISPLAY").color(TEXT_MUTED).size(10.0_f32));
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        let mons: Vec<_> = self.monitors.clone();
                        for mon in mons {
                            let lbl = format!("D{}", mon.index + 1);
                            if chip(ui, self.selected == MonitorSelection::Index(mon.index), &lbl).clicked() {
                                self.selected = MonitorSelection::Index(mon.index);
                            }
                        }
                        if chip(ui, self.selected == MonitorSelection::All, "All").clicked() {
                            self.selected = MonitorSelection::All;
                        }
                    });
                }

                // Persistent Now Playing mini-deck pinned to bottom of sidebar
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.label(
                        RichText::new("Space pause · M mute · Ctrl+F")
                            .color(TEXT_MUTED)
                            .size(10.0_f32),
                    );
                    ui.add_space(8.0);

                    egui::Frame::none()
                        .fill(BG_SURFACE)
                        .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                        .rounding(Rounding::same(R_CARD))
                        .inner_margin(Margin::same(10.0))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                            ui.set_width(ui.available_width());
                            let w = ui.available_width();
                            let thumb_h = (w * 9.0 / 16.0).round();
                            let (thumb_r, _) =
                                ui.allocate_exact_size(Vec2::new(w, thumb_h), egui::Sense::hover());
                            if let Some(ref p) = active_path {
                                self.render_thumbnail(ui, p, thumb_r, false);
                            } else {
                                ui.painter().rect_filled(thumb_r, R_CONTROL, BG_CANVAS);
                                ui.painter().text(
                                    thumb_r.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "No wallpaper",
                                    egui::FontId::proportional(11.0_f32),
                                    TEXT_MUTED,
                                );
                            }
                            ui.painter().rect_stroke(
                                thumb_r,
                                R_CONTROL,
                                Stroke::new(1.0_f32, BORDER_DEFAULT),
                            );

                            ui.add_space(6.0);
                            let title = active_path
                                .as_deref()
                                .map(file_display_name)
                                .unwrap_or_else(|| "Select a wallpaper".to_string());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(title)
                                        .size(12.0_f32)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                )
                                .truncate(),
                            );

                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let pause_tip = if self.manual_paused { "Resume (Space)" } else { "Pause (Space)" };
                                if icon_only_button(ui, self.manual_paused, |p, r, c| {
                                    if self.manual_paused {
                                        icons::paint_play(p, r, c);
                                    } else {
                                        icons::paint_pause(p, r, c);
                                    }
                                })
                                .on_hover_text(pause_tip)
                                .clicked()
                                {
                                    self.toggle_pause();
                                }

                                let mute_tip = if self.muted { "Unmute (M)" } else { "Mute (M)" };
                                if icon_only_button(ui, self.muted, |p, r, c| {
                                    icons::paint_volume(p, r, self.muted, c);
                                })
                                .on_hover_text(mute_tip)
                                .clicked()
                                {
                                    self.toggle_mute();
                                }

                                let mut vol = self.volume;
                                if compact_volume_slider(ui, &mut vol, self.muted).changed() {
                                    self.volume = vol;
                                    self.config.volume = vol;
                                    let _ = ipc::send_command(&IpcCommand::SetVolume { volume: vol });
                                }
                            });
                            });
                        });
                });
            });
    }

    fn render_library_page(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // Contextual 1080p optimizer bar (only shown when active video exceeds 1080p or optimizing)
        let active_path = self
            .selected_monitor()
            .and_then(|m| m.video_path.as_deref().map(PathBuf::from));
        let is_over_1080p = active_path.as_ref().map_or(false, |p| {
            !is_web_wallpaper(p)
                && self
                    .res_cache
                    .get(p)
                    .and_then(|r| *r)
                    .map_or(false, |(w, h)| w > 1920 || h > 1080)
        });
        if self.optimizing.is_some() || is_over_1080p {
            if let Some(ref p) = active_path {
                egui::Frame::none()
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                    .rounding(Rounding::same(R_CARD))
                    .inner_margin(Margin::symmetric(12.0, 8.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Active video is above 1080p — transcode to cut GPU/RAM usage.")
                                    .color(TEXT_SECONDARY)
                                    .small(),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if let Some(ref opt) = self.optimizing {
                                    let pct = opt
                                        .progress
                                        .lock()
                                        .map(|s| (s.0 * 100.0).round() as u32)
                                        .unwrap_or(0);
                                    ui.add(
                                        egui::ProgressBar::new(pct as f32 / 100.0)
                                            .desired_width(130.0)
                                            .text(format!("Optimizing {pct}%")),
                                    );
                                } else {
                                    let btn = egui::Button::new(
                                        RichText::new("Optimize to 1080p")
                                            .color(Color32::WHITE)
                                            .small(),
                                    )
                                    .fill(ACCENT)
                                    .stroke(Stroke::NONE)
                                    .rounding(Rounding::same(R_CONTROL));
                                    if ui.add(btn).clicked() {
                                        self.start_optimize_1080p(p.clone(), ctx.clone());
                                    }
                                }
                            });
                        });
                    });
                ui.add_space(12.0);
            }
        }

        let query = self.search.trim().to_ascii_lowercase();
        let filtered: Vec<PathBuf> = self
            .wallpapers
            .iter()
            .filter(|p| {
                query.is_empty()
                    || p.file_name()
                        .map(|n| n.to_string_lossy().to_ascii_lowercase().contains(&query))
                        .unwrap_or(false)
            })
            .cloned()
            .collect();

        // Library toolbar (responsive wrap)
        let toolbar_w = ui.available_width();
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Library")
                    .size(14.0_f32)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.label(
                RichText::new(format!("{}", filtered.len()))
                    .color(TEXT_MUTED)
                    .small(),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_only_button(ui, false, icons::paint_refresh)
                    .on_hover_text("Refresh library")
                    .clicked()
                {
                    self.thumb_cache.clear();
                    self.res_cache.clear();
                    self.refresh_wallpapers();
                    self.refresh_status();
                }

                if icon_only_button(ui, false, icons::paint_folder)
                    .on_hover_text("Change wallpaper folder")
                    .clicked()
                {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.config.wallpaper_dir = dir;
                        let _ = self.config.save();
                        self.refresh_wallpapers();
                    }
                }

                let add_btn = egui::Button::new(
                    RichText::new("Add wallpaper").color(Color32::WHITE).small(),
                )
                .fill(ACCENT)
                .stroke(Stroke::NONE)
                .rounding(Rounding::same(R_CONTROL));
                if ui.add(add_btn).clicked() {
                    if let Some(file) = rfd::FileDialog::new()
                        .add_filter("Wallpaper", SUPPORTED_EXTENSIONS)
                        .pick_file()
                    {
                        self.apply_wallpaper(file);
                    }
                }

                let search_w = (toolbar_w * 0.28).clamp(110.0, 220.0);
                let search_resp = ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .desired_width(search_w)
                        .hint_text("Search wallpapers..."),
                );
                if self.focus_search_next {
                    search_resp.request_focus();
                    self.focus_search_next = false;
                }
            });
        });

        ui.add_space(12.0);

        let active_str = self.active_video_for_selection().map(str::to_owned);
        let mut clicked_path: Option<PathBuf> = None;
        let mut playlist_add: Option<PathBuf> = None;
        let mut optimize_target: Option<PathBuf> = None;

        egui::ScrollArea::vertical().show(ui, |ui| {
            if filtered.is_empty() {
                egui::Frame::none()
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                    .rounding(Rounding::same(R_CARD))
                    .inner_margin(Margin::same(32.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            let heading = if self.wallpapers.is_empty() {
                                "Your library is empty"
                            } else {
                                "No matches found"
                            };
                            let sub = if self.wallpapers.is_empty() {
                                "Drop a video or .html wallpaper anywhere in this window, or click Add wallpaper."
                            } else {
                                "Try a different search term or press Escape to clear."
                            };
                            ui.label(
                                RichText::new(heading)
                                    .size(14.0_f32)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.add_space(4.0);
                            ui.label(RichText::new(sub).color(TEXT_SECONDARY).small());
                        });
                    });
                return;
            }

            let avail_w = ui.available_width();
            let gap = 12.0_f32;
            let cols = ((avail_w + gap) / 206.0).floor().clamp(1.0, 6.0) as usize;
            let card_w = (avail_w - gap * (cols as f32 - 1.0)) / cols as f32;
            let thumb_h = card_w * 9.0 / 16.0;

            for row in filtered.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for path in row {
                        let full = path.to_string_lossy().into_owned();
                        let is_active = active_str
                            .as_deref()
                            .map(|a| a.eq_ignore_ascii_case(&full))
                            .unwrap_or(false);

                        let card_h = thumb_h + 36.0;
                        let (card_rect, resp) =
                            ui.allocate_exact_size(Vec2::new(card_w, card_h), egui::Sense::click());
                        let hovered = resp.hovered();
                        if hovered {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }

                        let bg = if is_active {
                            BG_ACTIVE
                        } else if hovered {
                            BG_HOVER
                        } else {
                            BG_SURFACE
                        };
                        let border = if is_active {
                            ACCENT
                        } else if hovered {
                            BORDER_STRONG
                        } else {
                            BORDER_DEFAULT
                        };

                        let painter = ui.painter();
                        painter.rect_filled(card_rect, R_CARD, bg);
                        painter.rect_stroke(
                            card_rect,
                            R_CARD,
                            Stroke::new(if is_active { 1.5_f32 } else { 1.0_f32 }, border),
                        );

                        let thumb_rect = egui::Rect::from_min_size(
                            card_rect.min + Vec2::new(4.0, 4.0),
                            Vec2::new(card_w - 8.0, thumb_h - 4.0),
                        );
                        self.render_thumbnail(ui, path, thumb_rect, !hovered && !is_active);

                        if is_active {
                            let badge = egui::Rect::from_min_size(
                                thumb_rect.left_top() + Vec2::new(6.0, 6.0),
                                Vec2::new(46.0, 17.0),
                            );
                            ui.painter().rect_filled(badge, R_BADGE, ACCENT);
                            ui.painter().text(
                                badge.center(),
                                egui::Align2::CENTER_CENTER,
                                "Active",
                                egui::FontId::proportional(10.0_f32),
                                Color32::WHITE,
                            );
                        }

                        let title_rect = egui::Rect::from_min_max(
                            egui::pos2(card_rect.left() + 10.0, thumb_rect.bottom() + 2.0),
                            egui::pos2(card_rect.right() - 42.0, card_rect.bottom() - 4.0),
                        );
                        let name = file_display_name(path);
                        ui.painter().with_clip_rect(title_rect).text(
                            egui::pos2(title_rect.left(), title_rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            &name,
                            egui::FontId::proportional(12.0_f32),
                            if is_active {
                                Color32::WHITE
                            } else {
                                TEXT_PRIMARY
                            },
                        );

                        let ext_badge = if is_web_wallpaper(path) {
                            "WEB".to_string()
                        } else {
                            file_ext_badge(path)
                        };
                        ui.painter().text(
                            egui::pos2(card_rect.right() - 10.0, title_rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            ext_badge,
                            egui::FontId::proportional(10.0_f32),
                            TEXT_MUTED,
                        );

                        if resp.clicked() {
                            clicked_path = Some(path.clone());
                        }
                        resp.on_hover_text(path.to_string_lossy().into_owned())
                            .context_menu(|ui| {
                                if ui.button("Set as wallpaper").clicked() {
                                    clicked_path = Some(path.clone());
                                    ui.close_menu();
                                }
                                if ui.button("Add to playlist").clicked() {
                                    playlist_add = Some(path.clone());
                                    ui.close_menu();
                                }
                                if !is_web_wallpaper(path)
                                    && ui.button("Optimize to 1080p").clicked()
                                {
                                    optimize_target = Some(path.clone());
                                    ui.close_menu();
                                }
                                if ui.button("Show in Explorer").clicked() {
                                    reveal_in_explorer(path);
                                    ui.close_menu();
                                }
                            });
                    }
                });
                ui.add_space(gap);
            }
        });

        if let Some(p) = clicked_path {
            self.apply_wallpaper(p);
        }
        if let Some(p) = playlist_add {
            self.add_to_playlist(&p);
        }
        if let Some(p) = optimize_target {
            self.start_optimize_1080p(p, ctx.clone());
        }
    }

    fn render_widgets_page(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut reset_positions = false;
        let mut toggle_edit = false;

        ui.horizontal_wrapped(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Widgets")
                        .size(16.0_f32)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new("Styled desktop cards above your wallpaper and below app windows.")
                        .color(TEXT_SECONDARY)
                        .small(),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Reset layout").clicked() {
                    self.config.widgets.clock.x = 40;
                    self.config.widgets.clock.y = 40;
                    self.config.widgets.sysmon.x = 40;
                    self.config.widgets.sysmon.y = 162;
                    self.config.widgets.media.x = 320;
                    self.config.widgets.media.y = 40;
                    self.config.widgets.visualizer.x = 320;
                    self.config.widgets.visualizer.y = 170;
                    self.config.widgets.desk.x = 40;
                    self.config.widgets.desk.y = 284;
                    self.config.widgets.note.x = 688;
                    self.config.widgets.note.y = 40;
                    self.config.widgets.todo.x = 688;
                    self.config.widgets.todo.y = 256;
                    self.config.widgets.pomodoro.x = 688;
                    self.config.widgets.pomodoro.y = 512;
                    self.config.widgets.network.x = 352;
                    self.config.widgets.network.y = 304;
                    self.config.widgets.gpu.x = 352;
                    self.config.widgets.gpu.y = 448;
                    self.config.widgets.dock.x = 640;
                    self.config.widgets.dock.y = 896;
                    self.config.widgets.photo.x = 1024;
                    self.config.widgets.photo.y = 48;
                    reset_positions = true;
                    changed = true;
                }
                let edit_label = if self.config.widgets.edit_mode {
                    "Done dragging"
                } else {
                    "Edit layout"
                };
                if chip(ui, self.config.widgets.edit_mode, edit_label).clicked() {
                    toggle_edit = true;
                }
            });
        });

        ui.add_space(12.0);

        egui::ScrollArea::vertical()
            .id_salt("widgets_scroll")
            .show(ui, |ui| {
                let total_w = ui.available_width();
                let gap = 12.0_f32;
                let wide = total_w >= 880.0;
                if wide {
                    let col_w = ((total_w - gap) * 0.5).floor();
                    // Top row: Layout Preview | Presets + Global Skin
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        ui.allocate_ui_with_layout(
                            Vec2::new(col_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.set_min_width(col_w);
                                ui.set_max_width(col_w);
                                if self.render_widgets_preview(ui) {
                                    reset_positions = true;
                                    changed = true;
                                }
                            },
                        );
                        ui.allocate_ui_with_layout(
                            Vec2::new(col_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.set_min_width(col_w);
                                ui.set_max_width(col_w);
                                let (c, r) = self.render_widgets_presets_and_skin(ui);
                                changed |= c;
                                reset_positions |= r;
                            },
                        );
                    });
                    ui.add_space(12.0);
                    // Bottom row: Display widgets | Interactive & Dock widgets
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        ui.allocate_ui_with_layout(
                            Vec2::new(col_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.set_min_width(col_w);
                                ui.set_max_width(col_w);
                                changed |= self.render_widgets_display_cards(ui);
                            },
                        );
                        ui.allocate_ui_with_layout(
                            Vec2::new(col_w, 0.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.set_min_width(col_w);
                                ui.set_max_width(col_w);
                                changed |= self.render_widgets_interactive_cards(ui);
                            },
                        );
                    });
                } else {
                    if self.render_widgets_preview(ui) {
                        reset_positions = true;
                        changed = true;
                    }
                    ui.add_space(10.0);
                    let (c, r) = self.render_widgets_presets_and_skin(ui);
                    changed |= c;
                    reset_positions |= r;
                    ui.add_space(10.0);
                    changed |= self.render_widgets_display_cards(ui);
                    ui.add_space(10.0);
                    changed |= self.render_widgets_interactive_cards(ui);
                }
            });

        if toggle_edit {
            self.toggle_widget_edit_mode();
        } else if changed {
            self.save_and_reload_widgets(!reset_positions);
        }
    }

    fn render_widgets_presets_and_skin(&mut self, ui: &mut egui::Ui) -> (bool, bool) {
        let mut changed = false;
        let mut reset_positions = false;
            // Presets card (Built-in + Saved + Export/Import)
            let mut apply_preset: Option<crate::config::WidgetsConfig> = None;
            let mut delete_preset_idx: Option<usize> = None;
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Presets").color(TEXT_PRIMARY).strong());
                        ui.add_space(6.0);
                        for preset in builtin_presets() {
                            if ui
                                .button(RichText::new(&preset.name).small())
                                .on_hover_text("Apply layout preset (keeps your notes & to-dos)")
                                .clicked()
                            {
                                apply_preset = Some(preset.widgets);
                            }
                        }
                    });
                    if !self.config.widget_presets.is_empty() {
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Saved").color(TEXT_MUTED).small());
                            for (i, preset) in self.config.widget_presets.iter().enumerate() {
                                if ui.button(RichText::new(&preset.name).small()).clicked() {
                                    apply_preset = Some(preset.widgets.clone());
                                }
                                if ui
                                    .small_button("×")
                                    .on_hover_text("Delete preset")
                                    .clicked()
                                {
                                    delete_preset_idx = Some(i);
                                }
                            }
                        });
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.preset_name_draft)
                                .desired_width(148.0)
                                .hint_text("Preset name..."),
                        );
                        if ui.button("Save preset").clicked()
                            && self.config.widget_presets.len() < MAX_WIDGET_PRESETS
                        {
                            let name = self.preset_name_draft.trim().to_string();
                            if !name.is_empty() {
                                let mut snap = self.config.widgets.clone();
                                snap.edit_mode = false;
                                self.config
                                    .widget_presets
                                    .retain(|p| !p.name.eq_ignore_ascii_case(&name));
                                self.config
                                    .widget_presets
                                    .push(WidgetPreset { name: name.clone(), widgets: snap });
                                self.preset_name_draft.clear();
                                self.notice = Some(Notice {
                                    text: format!("Saved preset \"{name}\"."),
                                    is_error: false,
                                });
                                changed = true;
                            }
                        }
                        if ui.button("Export...").clicked() {
                            if let Some(path) = rfd::FileDialog::new()
                                .set_file_name("oxidewall-widgets.json")
                                .add_filter("Preset", &["json", "toml"])
                                .save_file()
                            {
                                let preset = WidgetPreset {
                                    name: path
                                        .file_stem()
                                        .map(|s| s.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| "Custom".to_string()),
                                    widgets: self.config.widgets.clone(),
                                };
                                let serialized = if path
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .map_or(false, |e| e.eq_ignore_ascii_case("toml"))
                                {
                                    toml::to_string_pretty(&preset).map_err(|e| e.to_string())
                                } else {
                                    serde_json::to_string_pretty(&preset).map_err(|e| e.to_string())
                                };
                                match serialized.and_then(|txt| {
                                    std::fs::write(&path, txt).map_err(|e| e.to_string())
                                }) {
                                    Ok(()) => {
                                        self.notice = Some(Notice {
                                            text: format!("Exported preset to {}", path.display()),
                                            is_error: false,
                                        });
                                    }
                                    Err(e) => {
                                        self.notice = Some(Notice {
                                            text: format!("Export failed: {e}"),
                                            is_error: true,
                                        });
                                    }
                                }
                            }
                        }
                        if ui.button("Import...").clicked() {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("Preset", &["json", "toml"])
                                .pick_file()
                            {
                                let parsed = std::fs::read_to_string(&path)
                                    .map_err(|e| e.to_string())
                                    .and_then(|txt| {
                                        if path
                                            .extension()
                                            .and_then(|e| e.to_str())
                                            .map_or(false, |e| e.eq_ignore_ascii_case("toml"))
                                        {
                                            toml::from_str::<WidgetPreset>(&txt)
                                                .map_err(|e| e.to_string())
                                        } else {
                                            serde_json::from_str::<WidgetPreset>(&txt)
                                                .map_err(|e| e.to_string())
                                        }
                                    });
                                match parsed {
                                    Ok(preset) => {
                                        apply_preset = Some(preset.widgets.clone());
                                        if self.config.widget_presets.len() < MAX_WIDGET_PRESETS
                                            && !preset.name.trim().is_empty()
                                        {
                                            self.config
                                                .widget_presets
                                                .retain(|p| !p.name.eq_ignore_ascii_case(&preset.name));
                                            self.config.widget_presets.push(preset);
                                        }
                                        self.notice = Some(Notice {
                                            text: "Imported widget preset.".to_string(),
                                            is_error: false,
                                        });
                                    }
                                    Err(e) => {
                                        self.notice = Some(Notice {
                                            text: format!("Import failed: {e}"),
                                            is_error: true,
                                        });
                                    }
                                }
                            }
                        }
                    });
                });

            if let Some(idx) = delete_preset_idx {
                self.config.widget_presets.remove(idx);
                changed = true;
            }
            if let Some(preset_w) = apply_preset {
                self.config.widgets.apply_preset_preserving_personal(&preset_w);
                reset_positions = true;
                changed = true;
            }

            ui.add_space(10.0);

            // Global appearance & Rainmeter-style skin selector
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                ui.label(RichText::new("Skin style").color(TEXT_PRIMARY).strong());
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    for &style in WidgetStyle::ALL {
                        if chip(ui, self.config.widgets.style == style, style.label()).clicked() {
                            self.config.widgets.style = style;
                            changed = true;
                        }
                    }
                });
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Accent").color(TEXT_SECONDARY).small());
                        if chip(ui, self.config.widgets.custom_accent.is_none(), "Skin default")
                            .clicked()
                        {
                            self.config.widgets.custom_accent = None;
                            changed = true;
                        }
                        for (rgb, tip) in [
                            ([232u8, 106, 31], "Oxide orange"),
                            ([0, 229, 255], "Cyan"),
                            ([168, 85, 247], "Violet"),
                            ([255, 107, 43], "Sunset"),
                            ([74, 222, 128], "Emerald"),
                            ([255, 42, 133], "Magenta"),
                        ] {
                            let selected = self.config.widgets.custom_accent == Some(rgb);
                            let (sr, sresp) =
                                ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::click());
                            ui.painter().circle_filled(
                                sr.center(),
                                if selected { 8.5 } else { 7.5 },
                                Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                            );
                            if selected {
                                ui.painter().circle_stroke(
                                    sr.center(),
                                    9.5,
                                    Stroke::new(1.5_f32, Color32::WHITE),
                                );
                            }
                            if sresp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if sresp.on_hover_text(tip).clicked() {
                                self.config.widgets.custom_accent = Some(rgb);
                                changed = true;
                            }
                        }
                        let mut custom = self
                            .config
                            .widgets
                            .custom_accent
                            .unwrap_or([232, 106, 31]);
                        if ui.color_edit_button_srgb(&mut custom).changed() {
                            self.config.widgets.custom_accent = Some(custom);
                            changed = true;
                        }
                    });
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Opacity").color(TEXT_SECONDARY).small());
                        let mut pct = ((self.config.widgets.opacity as f32 / 255.0) * 100.0)
                            .round()
                            .clamp(43.0, 100.0) as u8;
                        if percent_slider(ui, &mut pct, 43, 100, false).changed() {
                            self.config.widgets.opacity =
                                ((pct.clamp(43, 100) as f32 / 100.0) * 255.0).round() as u8;
                            changed = true;
                        }
                        ui.add_space(12.0);
                        ui.label(RichText::new("Scale").color(TEXT_SECONDARY).small());
                        let mut sc_pct = self.config.widgets.font_scale.clamp(60, 200);
                        if percent_slider(ui, &mut sc_pct, 60, 200, false).changed() {
                            self.config.widgets.font_scale = sc_pct;
                            changed = true;
                        }
                        ui.add_space(12.0);
                        if ui
                            .checkbox(&mut self.config.widgets.snap_to_grid, "Snap to grid (16px)")
                            .changed()
                        {
                            changed = true;
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Global font").color(TEXT_SECONDARY).small());
                        let gfont_lbl = self
                            .config
                            .widgets
                            .global_font
                            .map(WidgetFont::display_name)
                            .unwrap_or("Skin default");
                        egui::ComboBox::from_id_salt("widgets_global_font")
                            .width(184.0)
                            .selected_text(gfont_lbl)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_value(
                                        &mut self.config.widgets.global_font,
                                        None,
                                        "Skin default",
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                                for &wf in WidgetFont::ALL {
                                    if ui
                                        .selectable_value(
                                            &mut self.config.widgets.global_font,
                                            Some(wf),
                                            wf.display_name(),
                                        )
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                }
                            });
                        ui.add_space(12.0);
                        if ui
                            .checkbox(
                                &mut self.config.widgets.khmer_numerals,
                                "Khmer numerals & dates (០-៩)",
                            )
                            .changed()
                        {
                            changed = true;
                        }
                    });
                });
        (changed, reset_positions)
    }

    fn render_widgets_display_cards(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;

            // Clock widget card
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "Clock & Date",
                        "Clean floating time and date readout. Click-through when locked.",
                        &mut self.config.widgets.clock.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "clock_style",
                            &mut self.config.widgets.clock.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.clock.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                        if self.config.widgets.clock.enabled {
                            ui.add_space(8.0);
                            if ui
                                .checkbox(&mut self.config.widgets.clock_24h, "24-hour format")
                                .changed()
                            {
                                changed = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.config.widgets.clock_show_seconds,
                                    "Show seconds",
                                )
                                .changed()
                            {
                                changed = true;
                            }
                        }
                    });
                    if widget_deep_customize(
                        ui,
                        "clock",
                        &mut self.config.widgets.clock,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

            ui.add_space(10.0);

            // System Monitor widget card
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "System Monitor",
                        "Live CPU, RAM & drive storage (C:, D:, ...). Pauses automatically when hidden.",
                        &mut self.config.widgets.sysmon.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "sysmon_style",
                            &mut self.config.widgets.sysmon.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.sysmon.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                    });
                    if widget_deep_customize(
                        ui,
                        "sysmon",
                        &mut self.config.widgets.sysmon,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

            ui.add_space(10.0);

            // Media "Now Playing" widget card (Windows SMTC)
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "Media — Now Playing",
                        "Shows Spotify, Chrome, YouTube, Edge playback with prev/play/next controls.",
                        &mut self.config.widgets.media.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let thumb_on = self.config.widgets.media_show_thumbnail;
                        if toggle_switch(ui, &mut self.config.widgets.media_show_thumbnail)
                            .changed()
                        {
                            changed = true;
                        }
                        ui.label(
                            RichText::new(if thumb_on {
                                "Show cover art"
                            } else {
                                "Cover art hidden"
                            })
                            .color(TEXT_SECONDARY)
                            .small(),
                        );
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "media_style",
                            &mut self.config.widgets.media.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.media.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                    });
                    if widget_deep_customize(
                        ui,
                        "media",
                        &mut self.config.widgets.media,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

            ui.add_space(10.0);

            // Audio Visualizer widget card (WASAPI loopback FFT)
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "Audio Visualizer",
                        "Pulses live to system audio via WASAPI loopback (0% CPU when silent or hidden).",
                        &mut self.config.widgets.visualizer.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Mode").color(TEXT_MUTED).small());
                        for &mode in VisualizerMode::ALL {
                            if chip(ui, self.config.widgets.visualizer_mode == mode, mode.label())
                                .clicked()
                            {
                                self.config.widgets.visualizer_mode = mode;
                                changed = true;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Color").color(TEXT_MUTED).small());
                        for &colors in VisualizerColors::ALL {
                            if chip(
                                ui,
                                self.config.widgets.visualizer_colors == colors,
                                colors.label(),
                            )
                            .clicked()
                            {
                                self.config.widgets.visualizer_colors = colors;
                                changed = true;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "vis_style",
                            &mut self.config.widgets.visualizer.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.visualizer.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                    });
                    if widget_deep_customize(
                        ui,
                        "vis",
                        &mut self.config.widgets.visualizer,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

            ui.add_space(10.0);

            // Network Speed widget card
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "Network Speed",
                        "Live download / upload throughput with dual sparkline history.",
                        &mut self.config.widgets.network.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "net_style",
                            &mut self.config.widgets.network.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.network.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                    });
                    if widget_deep_customize(
                        ui,
                        "net",
                        &mut self.config.widgets.network,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

            ui.add_space(10.0);

            // GPU & VRAM widget card
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "GPU & VRAM",
                        "Live GPU load, VRAM used/total, and NVIDIA temp (NVML / DXGI + PDH fallback).",
                        &mut self.config.widgets.gpu.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "gpu_style",
                            &mut self.config.widgets.gpu.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.gpu.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                    });
                    if widget_deep_customize(
                        ui,
                        "gpu",
                        &mut self.config.widgets.gpu,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

        changed
    }

    fn render_widgets_interactive_cards(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;

            // Shortcut Dock / App Launcher widget card
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "Shortcut Dock / App Launcher",
                        "Clickable desktop bar to launch apps, tools, or folders.",
                        &mut self.config.widgets.dock.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Layout").color(TEXT_MUTED).small());
                        for orient in [DockOrientation::Horizontal, DockOrientation::Vertical] {
                            if chip(
                                ui,
                                self.config.widgets.dock_orientation == orient,
                                orient.label(),
                            )
                            .clicked()
                            {
                                self.config.widgets.dock_orientation = orient;
                                changed = true;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "dock_style",
                            &mut self.config.widgets.dock.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.dock.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                    });
                    ui.add_space(6.0);
                    egui::Frame::none()
                        .fill(BG_HEADER)
                        .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                        .rounding(Rounding::same(R_CONTROL))
                        .inner_margin(Margin::symmetric(10.0, 7.0))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new("Drag & drop apps (.exe, .lnk) or folders here — or directly onto the desktop Dock.")
                                        .color(TEXT_SECONDARY)
                                        .small(),
                                );
                            });
                        });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        let input_avail = ui.available_width();
                        let lbl_w = (input_avail * 0.24).clamp(76.0, 110.0);
                        let path_w = (input_avail * 0.42).clamp(110.0, 220.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.dock_label_draft)
                                .desired_width(lbl_w)
                                .hint_text("Label"),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.dock_path_draft)
                                .desired_width(path_w)
                                .hint_text("App or folder path"),
                        );
                        if ui.button("App...").clicked() {
                            if let Some(p) = rfd::FileDialog::new()
                                .add_filter("Apps", &["exe", "lnk", "bat", "cmd", "url"])
                                .pick_file()
                            {
                                if self.dock_label_draft.trim().is_empty() {
                                    self.dock_label_draft = dock_label_from_path(&p);
                                }
                                self.dock_path_draft = p.to_string_lossy().into_owned();
                            }
                        }
                        if ui.button("Folder...").clicked() {
                            if let Some(p) = rfd::FileDialog::new().pick_folder() {
                                if self.dock_label_draft.trim().is_empty() {
                                    self.dock_label_draft = dock_label_from_path(&p);
                                }
                                self.dock_path_draft = p.to_string_lossy().into_owned();
                            }
                        }
                        if ui.button("Add").clicked()
                            && self.config.widgets.dock_items.len() < MAX_DOCK_ITEMS
                        {
                            let lbl = self.dock_label_draft.trim().to_string();
                            let raw = self.dock_path_draft.trim().to_string();
                            if !raw.is_empty() {
                                let p = PathBuf::from(raw);
                                let final_lbl = if lbl.is_empty() {
                                    dock_label_from_path(&p)
                                } else {
                                    lbl.chars().take(14).collect()
                                };
                                self.config.widgets.dock_items.push(DockShortcut {
                                    label: final_lbl,
                                    path: p,
                                });
                                self.dock_label_draft.clear();
                                self.dock_path_draft.clear();
                                changed = true;
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Quick add").color(TEXT_MUTED).small());
                        for (lbl, cmd) in [
                            ("Files", "explorer.exe"),
                            ("Terminal", "wt.exe"),
                            ("TaskMgr", "taskmgr.exe"),
                            ("Calc", "calc.exe"),
                        ] {
                            if ui.small_button(lbl).clicked()
                                && self.config.widgets.dock_items.len() < MAX_DOCK_ITEMS
                            {
                                self.config.widgets.dock_items.push(DockShortcut {
                                    label: lbl.to_string(),
                                    path: PathBuf::from(cmd),
                                });
                                changed = true;
                            }
                        }
                    });
                    let dock_len = self.config.widgets.dock_items.len();
                    let mut remove_dock = None;
                    let mut move_dock: Option<(usize, usize)> = None;
                    for (i, item) in self.config.widgets.dock_items.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&item.label).color(TEXT_PRIMARY).small());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(item.path.to_string_lossy().as_ref())
                                        .color(TEXT_MUTED)
                                        .small(),
                                )
                                .truncate(),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("×").on_hover_text("Remove").clicked() {
                                    remove_dock = Some(i);
                                }
                                if i + 1 < dock_len
                                    && ui.small_button("▼").on_hover_text("Move down").clicked()
                                {
                                    move_dock = Some((i, i + 1));
                                }
                                if i > 0
                                    && ui.small_button("▲").on_hover_text("Move up").clicked()
                                {
                                    move_dock = Some((i, i - 1));
                                }
                            });
                        });
                    }
                    if let Some((a, b)) = move_dock {
                        self.config.widgets.dock_items.swap(a, b);
                        changed = true;
                    }
                    if let Some(i) = remove_dock {
                        self.config.widgets.dock_items.remove(i);
                        changed = true;
                    }
                    if widget_deep_customize(
                        ui,
                        "dock",
                        &mut self.config.widgets.dock,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

            ui.add_space(10.0);

            // Sticky Photo / Waifu Card widget
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "Sticky Photo / Waifu Card",
                        "Framed local PNG/JPG/WebP cutout matching all 12 skins (supports transparent PNGs).",
                        &mut self.config.widgets.photo.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "photo_style",
                            &mut self.config.widgets.photo.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.photo.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Choose image...").clicked() {
                            if let Some(p) = rfd::FileDialog::new()
                                .add_filter("Image", &["png", "jpg", "jpeg", "webp", "bmp", "gif"])
                                .pick_file()
                            {
                                self.config.widgets.photo_path = Some(p);
                                changed = true;
                            }
                        }
                        if self.config.widgets.photo_path.is_some() && ui.button("Clear").clicked() {
                            self.config.widgets.photo_path = None;
                            changed = true;
                        }
                        ui.add_space(6.0);
                        ui.label(RichText::new("Caption").color(TEXT_MUTED).small());
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut self.config.widgets.photo_caption)
                                    .desired_width(140.0)
                                    .hint_text("Optional caption..."),
                            )
                            .changed()
                        {
                            self.config.widgets.photo_caption = self
                                .config
                                .widgets
                                .photo_caption
                                .chars()
                                .take(48)
                                .collect();
                            changed = true;
                        }
                    });
                    if let Some(ref p) = self.config.widgets.photo_path {
                        ui.add(
                            egui::Label::new(
                                RichText::new(p.to_string_lossy().as_ref())
                                    .color(TEXT_MUTED)
                                    .small(),
                            )
                            .truncate(),
                        );
                    }
                    if widget_deep_customize(
                        ui,
                        "photo",
                        &mut self.config.widgets.photo,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

            ui.add_space(10.0);

            // Standalone Quick Note widget card
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "Quick Note (Standalone)",
                        "Dedicated desktop scratchpad synced with your Quick Note text below.",
                        &mut self.config.widgets.note.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "note_style",
                            &mut self.config.widgets.note.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.note.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                    });
                    if widget_deep_customize(
                        ui,
                        "note",
                        &mut self.config.widgets.note,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

            ui.add_space(10.0);

            // Standalone To-Do widget card
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "To-Do List (Standalone)",
                        "Interactive desktop checklist synced with your task list below.",
                        &mut self.config.widgets.todo.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "todo_style",
                            &mut self.config.widgets.todo.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.todo.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                    });
                    if widget_deep_customize(
                        ui,
                        "todo",
                        &mut self.config.widgets.todo,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

            ui.add_space(10.0);

            // Standalone Pomodoro widget card (true transparent layered DIB)
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "Pomodoro Timer (Standalone)",
                        "True per-pixel alpha focus/break timer across all 7 skins (no box on Mond/Minimal).",
                        &mut self.config.widgets.pomodoro.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "pomo_style",
                            &mut self.config.widgets.pomodoro.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.pomodoro.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                        ui.add_space(8.0);
                        if ui
                            .add(
                                egui::DragValue::new(&mut self.config.widgets.pomodoro_minutes)
                                    .range(1..=180)
                                    .suffix("m focus"),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        if ui
                            .add(
                                egui::DragValue::new(&mut self.config.widgets.break_minutes)
                                    .range(1..=60)
                                    .suffix("m break"),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                    });
                    if widget_deep_customize(
                        ui,
                        "pomo",
                        &mut self.config.widgets.pomodoro,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }
                });

            ui.add_space(10.0);

            // Desk card: Combined Quick Notes / To-Do / Pomodoro hub
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "Desk Hub (All-in-One)",
                        "Tabbed card combining Notes, To-Do, and Pomodoro. Data syncs with standalone widgets.",
                        &mut self.config.widgets.desk.enabled,
                    ) {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if widget_style_combo(
                            ui,
                            "desk_style",
                            &mut self.config.widgets.desk.style_override,
                        ) {
                            changed = true;
                        }
                        ui.add_space(6.0);
                        if widget_scale_control(
                            ui,
                            &mut self.config.widgets.desk.scale_override,
                            self.config.widgets.font_scale,
                        ) {
                            changed = true;
                        }
                    });
                    if widget_deep_customize(
                        ui,
                        "desk",
                        &mut self.config.widgets.desk,
                        self.config.widgets.opacity,
                        self.config.widgets.custom_accent,
                    ) {
                        changed = true;
                    }

                    ui.separator();

                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Active tab").color(TEXT_SECONDARY).small());
                        for (idx, lbl) in [(0u8, "Notes"), (1, "To-Do"), (2, "Focus")] {
                            if chip(ui, self.config.widgets.desk_tab == idx, lbl).clicked() {
                                self.config.widgets.desk_tab = idx;
                                changed = true;
                            }
                        }
                        ui.add_space(8.0);
                        if ui
                            .add(
                                egui::DragValue::new(&mut self.config.widgets.pomodoro_minutes)
                                    .range(1..=180)
                                    .suffix("m focus"),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        if ui
                            .add(
                                egui::DragValue::new(&mut self.config.widgets.break_minutes)
                                    .range(1..=60)
                                    .suffix("m break"),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                    });

                    ui.add_space(8.0);
                    ui.label(RichText::new("Quick Note").color(TEXT_SECONDARY).small());
                    if ui
                        .add(
                            egui::TextEdit::multiline(&mut self.config.widgets.note_text)
                                .desired_rows(3)
                                .desired_width(f32::INFINITY)
                                .hint_text("Type a quick note (synced with desktop card)..."),
                        )
                        .changed()
                    {
                        if self.config.widgets.note_text.chars().count() > MAX_NOTE_CHARS {
                            self.config.widgets.note_text = self
                                .config
                                .widgets
                                .note_text
                                .chars()
                                .take(MAX_NOTE_CHARS)
                                .collect();
                        }
                        changed = true;
                    }

                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!(
                            "To-Do ({}/{})",
                            self.config.widgets.todos.len(),
                            MAX_TODO_ITEMS
                        ))
                        .color(TEXT_SECONDARY)
                        .small(),
                    );
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.todo_draft)
                                .desired_width(ui.available_width() - 62.0)
                                .hint_text("Add a task..."),
                        );
                        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let clicked = ui.button("Add").clicked();
                        if (enter || clicked) && self.config.widgets.todos.len() < MAX_TODO_ITEMS {
                            let text = self.todo_draft.trim().to_string();
                            if !text.is_empty() {
                                self.config.widgets.todos.push(TodoItem {
                                    text: text.chars().take(120).collect(),
                                    done: false,
                                });
                                self.todo_draft.clear();
                                changed = true;
                            }
                        }
                    });

                    let mut remove_idx = None;
                    for (i, item) in self.config.widgets.todos.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.checkbox(&mut item.done, &item.text).changed() {
                                changed = true;
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_only_button(ui, false, icons::paint_close)
                                    .on_hover_text("Remove task")
                                    .clicked()
                                {
                                    remove_idx = Some(i);
                                }
                            });
                        });
                    }
                    if let Some(i) = remove_idx {
                        self.config.widgets.todos.remove(i);
                        changed = true;
                    }
                });
        changed
    }

    fn render_widgets_preview(&mut self, ui: &mut egui::Ui) -> bool {
        let mut moved = false;
        let (scr_w, scr_h, dpi_scale) = unsafe {
            let sw = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
            );
            let sh = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN,
            );
            let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem() as f32 / 96.0;
            (sw.max(640) as f32, sh.max(480) as f32, dpi.clamp(1.0, 2.5))
        };

        let names = [
            "Clock", "System", "Media", "Visualizer", "Desk", "Note", "To-Do", "Pomodoro",
            "Network", "GPU", "Dock", "Photo",
        ];

        let mut active_hint = format!("{scr_w:.0} × {scr_h:.0}  ·  Drag widgets to position");
        if let Some((idx, _)) = self.preview_drag {
            let p = match idx {
                0 => &self.config.widgets.clock,
                1 => &self.config.widgets.sysmon,
                2 => &self.config.widgets.media,
                3 => &self.config.widgets.visualizer,
                4 => &self.config.widgets.desk,
                5 => &self.config.widgets.note,
                6 => &self.config.widgets.todo,
                7 => &self.config.widgets.pomodoro,
                8 => &self.config.widgets.network,
                9 => &self.config.widgets.gpu,
                10 => &self.config.widgets.dock,
                _ => &self.config.widgets.photo,
            };
            active_hint = format!("{}  ·  {}, {}", names[idx.min(11)], p.x, p.y);
        }

        egui::Frame::none()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
            .rounding(Rounding::same(R_CARD))
            .inner_margin(Margin::same(14.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Layout Preview").color(TEXT_PRIMARY).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(&active_hint).color(TEXT_MUTED).small());
                    });
                });
                ui.add_space(8.0);

                let avail_w = ui.available_width().max(220.0);
                let canvas_w = avail_w.min(680.0);
                let canvas_h = canvas_w * (9.0 / 16.0);
                let (rect, resp) = ui.allocate_exact_size(
                    Vec2::new(canvas_w, canvas_h),
                    egui::Sense::click_and_drag(),
                );
                let painter = ui.painter_at(rect);

                // Desktop 16:9 canvas backdrop (live active wallpaper thumbnail if cached)
                painter.rect_filled(rect, Rounding::same(8.0), Color32::from_rgb(13, 17, 25));
                let active_thumb_id = self
                    .monitors
                    .first()
                    .and_then(|m| m.video_path.as_deref())
                    .map(PathBuf::from)
                    .or_else(|| self.config.monitors.first().map(|m| m.video_path.clone()))
                    .and_then(|p| match self.thumb_cache.get(&p) {
                        Some(ThumbState::Ready(tex)) => Some(tex.id()),
                        _ => None,
                    });
                if let Some(tex_id) = active_thumb_id {
                    painter.image(
                        tex_id,
                        rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::from_rgba_unmultiplied(255, 255, 255, 190),
                    );
                    painter.rect_filled(
                        rect,
                        Rounding::same(8.0),
                        Color32::from_rgba_unmultiplied(10, 14, 22, 95),
                    );
                }
                painter.rect_stroke(
                    rect,
                    Rounding::same(8.0),
                    Stroke::new(1.0_f32, BORDER_DEFAULT),
                );

                let sx = rect.width() / scr_w;
                let sy = rect.height() / scr_h;

                // Subtle grid when snap-to-grid is enabled
                if self.config.widgets.snap_to_grid {
                    let grid_col = Color32::from_rgba_unmultiplied(255, 255, 255, 10);
                    let step_x = 128.0 * sx;
                    let step_y = 128.0 * sy;
                    let mut gx = rect.left() + step_x;
                    while gx < rect.right() {
                        painter.line_segment(
                            [egui::pos2(gx, rect.top()), egui::pos2(gx, rect.bottom())],
                            Stroke::new(1.0_f32, grid_col),
                        );
                        gx += step_x;
                    }
                    let mut gy = rect.top() + step_y;
                    while gy < rect.bottom() {
                        painter.line_segment(
                            [egui::pos2(rect.left(), gy), egui::pos2(rect.right(), gy)],
                            Stroke::new(1.0_f32, grid_col),
                        );
                        gy += step_y;
                    }
                }

                // Taskbar indicator strip along bottom edge
                let tb_h = (48.0 * sy).max(5.0);
                painter.rect_filled(
                    egui::Rect::from_min_max(
                        egui::pos2(rect.left() + 1.0, rect.bottom() - tb_h),
                        egui::pos2(rect.right() - 1.0, rect.bottom() - 1.0),
                    ),
                    Rounding::same(0.0),
                    Color32::from_rgba_unmultiplied(28, 34, 48, 210),
                );

                let vis_mode = self.config.widgets.visualizer_mode;
                let mut boxes: Vec<(usize, egui::Rect, Color32, bool, bool)> = Vec::new();
                for slot in 0..12usize {
                    let p = match slot {
                        0 => &self.config.widgets.clock,
                        1 => &self.config.widgets.sysmon,
                        2 => &self.config.widgets.media,
                        3 => &self.config.widgets.visualizer,
                        4 => &self.config.widgets.desk,
                        5 => &self.config.widgets.note,
                        6 => &self.config.widgets.todo,
                        7 => &self.config.widgets.pomodoro,
                        8 => &self.config.widgets.network,
                        9 => &self.config.widgets.gpu,
                        10 => &self.config.widgets.dock,
                        _ => &self.config.widgets.photo,
                    };
                    if !p.enabled {
                        continue;
                    }
                    let st = self.config.widgets.effective_style(p);
                    let sc_pct = self.config.widgets.effective_scale(p) as f32 / 100.0;
                    let (bw, bh) = crate::widgets::preview_size_for_dock(
                        slot,
                        st,
                        vis_mode,
                        self.config.widgets.dock_items.len(),
                        self.config.widgets.dock_orientation,
                    );
                    let w_px = bw as f32 * dpi_scale * sc_pct;
                    let h_px = bh as f32 * dpi_scale * sc_pct;
                    let min_p = egui::pos2(rect.left() + p.x as f32 * sx, rect.top() + p.y as f32 * sy);
                    let max_p = egui::pos2(min_p.x + w_px * sx, min_p.y + h_px * sy);
                    let accent = if let Some([r, g, b]) = self.config.widgets.effective_accent(p) {
                        Color32::from_rgb(r, g, b)
                    } else {
                        match st {
                            WidgetStyle::Obsidian => Color32::from_rgb(232, 106, 31),
                            WidgetStyle::Mond => Color32::from_rgb(240, 245, 252),
                            WidgetStyle::Robik => Color32::from_rgb(255, 107, 43),
                            WidgetStyle::Minimal => Color32::from_rgb(196, 181, 253),
                            WidgetStyle::Cyber => Color32::from_rgb(0, 229, 255),
                            WidgetStyle::Retro => Color32::from_rgb(255, 176, 0),
                            WidgetStyle::Neon => Color32::from_rgb(168, 85, 247),
                            WidgetStyle::Sakura => Color32::from_rgb(255, 148, 180),
                            WidgetStyle::Manga => Color32::from_rgb(220, 38, 54),
                            WidgetStyle::Mecha => Color32::from_rgb(255, 118, 20),
                            WidgetStyle::Ghibli => Color32::from_rgb(238, 190, 96),
                            WidgetStyle::Vapor => Color32::from_rgb(255, 110, 199),
                            WidgetStyle::Summer => Color32::from_rgb(255, 114, 92),
                            WidgetStyle::Minecraft => Color32::from_rgb(128, 255, 32),
                            WidgetStyle::Y2K => Color32::from_rgb(56, 189, 248),
                            WidgetStyle::Pop => Color32::from_rgb(255, 46, 147),
                            WidgetStyle::LoFi => Color32::from_rgb(245, 185, 113),
                            WidgetStyle::Nordic => Color32::from_rgb(136, 192, 208),
                        }
                    };
                    let is_frameless = self.config.widgets.effective_frameless(
                        p,
                        matches!(st, WidgetStyle::Mond | WidgetStyle::Minimal),
                    );
                    let is_ring = slot == 3 && vis_mode.is_round();
                    boxes.push((slot, egui::Rect::from_min_max(min_p, max_p), accent, is_frameless, is_ring));
                }

                // Handle pointer drag inside the 16:9 canvas
                if resp.drag_started() {
                    if let Some(pos) = resp.interact_pointer_pos() {
                        if let Some(&(slot, br, _, _, _)) =
                            boxes.iter().rev().find(|(_, br, _, _, _)| br.contains(pos))
                        {
                            self.preview_drag = Some((slot, pos - br.min));
                        }
                    }
                }
                if resp.dragged() {
                    if let (Some((slot, grab)), Some(pos)) =
                        (self.preview_drag, resp.interact_pointer_pos())
                    {
                        let target_x = ((pos.x - grab.x - rect.left()) / sx).round() as i32;
                        let target_y = ((pos.y - grab.y - rect.top()) / sy).round() as i32;
                        let snapped_x = if self.config.widgets.snap_to_grid {
                            ((target_x as f32 / 16.0).round() as i32) * 16
                        } else {
                            target_x
                        };
                        let snapped_y = if self.config.widgets.snap_to_grid {
                            ((target_y as f32 / 16.0).round() as i32) * 16
                        } else {
                            target_y
                        };
                        let max_x = (scr_w as i32 - 64).max(0);
                        let max_y = (scr_h as i32 - 64).max(0);
                        let p = match slot {
                            0 => &mut self.config.widgets.clock,
                            1 => &mut self.config.widgets.sysmon,
                            2 => &mut self.config.widgets.media,
                            3 => &mut self.config.widgets.visualizer,
                            4 => &mut self.config.widgets.desk,
                            5 => &mut self.config.widgets.note,
                            6 => &mut self.config.widgets.todo,
                            7 => &mut self.config.widgets.pomodoro,
                            8 => &mut self.config.widgets.network,
                            9 => &mut self.config.widgets.gpu,
                            10 => &mut self.config.widgets.dock,
                            _ => &mut self.config.widgets.photo,
                        };
                        p.x = snapped_x.clamp(0, max_x);
                        p.y = snapped_y.clamp(0, max_y);
                    }
                }
                if resp.drag_stopped() && self.preview_drag.take().is_some() {
                    moved = true;
                }

                // Draw widgets
                if boxes.is_empty() {
                    painter.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Enable any widget below to preview & drag here",
                        egui::FontId::proportional(11.5),
                        TEXT_MUTED,
                    );
                } else {
                    for (slot, br, accent, is_frameless, is_ring) in boxes {
                        let is_dragging = self.preview_drag.map(|(s, _)| s) == Some(slot);
                        let fill = if is_frameless {
                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 28)
                        } else {
                            Color32::from_rgba_unmultiplied(24, 30, 42, 225)
                        };
                        let stroke = Stroke::new(if is_dragging { 2.0_f32 } else { 1.2_f32 }, accent);
                        if is_ring {
                            let r = (br.width().min(br.height()) * 0.5).max(8.0);
                            painter.circle_filled(br.center(), r, fill);
                            painter.circle_stroke(br.center(), r, stroke);
                        } else {
                            painter.rect_filled(br, Rounding::same(4.0), fill);
                            painter.rect_stroke(br, Rounding::same(4.0), stroke);
                        }
                        painter.text(
                            br.center(),
                            egui::Align2::CENTER_CENTER,
                            names[slot.min(11)],
                            egui::FontId::proportional(10.0),
                            Color32::from_rgb(240, 245, 252),
                        );
                    }
                }
            });

        moved
    }

    fn render_history_page(&mut self, ui: &mut egui::Ui) {
        let count = self.config.history.len();
        let mut clear_all = false;

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("History")
                            .size(16.0_f32)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.label(RichText::new(format!("{count}")).color(TEXT_MUTED).small());
                });
                ui.label(
                    RichText::new("Quickly switch back to recently used wallpapers.")
                        .color(TEXT_SECONDARY)
                        .small(),
                );
            });
            if count > 0 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let btn = egui::Button::new(
                        RichText::new("Clear history").color(TEXT_SECONDARY).small(),
                    )
                    .fill(BG_SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                    .rounding(Rounding::same(R_CONTROL));
                    if ui.add(btn).clicked() {
                        clear_all = true;
                    }
                });
            }
        });
        ui.add_space(12.0);

        if clear_all {
            self.config.history.clear();
            self.save_and_reload();
            return;
        }

        if self.config.history.is_empty() {
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(32.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(26.0), egui::Sense::hover());
                        icons::paint_history(ui.painter(), icon_rect, TEXT_MUTED);
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("No history yet")
                                .size(14.0_f32)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Wallpapers you apply will appear here so you can switch back without browsing.")
                                .color(TEXT_SECONDARY)
                                .small(),
                        );
                    });
                });
            return;
        }

        let active_str = self.active_video_for_selection().map(str::to_owned);
        let items = self.config.history.clone();
        let mut apply_target: Option<PathBuf> = None;
        let mut remove_target: Option<PathBuf> = None;

        egui::ScrollArea::vertical().show(ui, |ui| {
            for path in items {
                let full = path.to_string_lossy().into_owned();
                let exists = path.is_file();
                let is_active = active_str
                    .as_deref()
                    .map(|a| a.eq_ignore_ascii_case(&full))
                    .unwrap_or(false);
                let parent_label = path
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let ext_badge = if is_web_wallpaper(&path) {
                    "WEB".to_string()
                } else {
                    file_ext_badge(&path)
                };

                egui::Frame::none()
                    .fill(if is_active { BG_ACTIVE } else { BG_SURFACE })
                    .stroke(Stroke::new(
                        if is_active { 1.5_f32 } else { 1.0_f32 },
                        if is_active { ACCENT } else { BORDER_DEFAULT },
                    ))
                    .rounding(Rounding::same(R_CARD))
                    .inner_margin(Margin::same(8.0))
                    .show(ui, |ui| {
                        let row_w = ui.available_width();
                        ui.set_width(row_w);
                        let thumb_size = if row_w < 480.0 {
                            Vec2::new(68.0, 38.0)
                        } else {
                            Vec2::new(96.0, 54.0)
                        };
                        ui.horizontal(|ui| {
                            let (thumb_rect, thumb_resp) =
                                ui.allocate_exact_size(thumb_size, egui::Sense::click());
                            if exists {
                                self.render_thumbnail(ui, &path, thumb_rect, false);
                            } else {
                                ui.painter().rect_filled(
                                    thumb_rect,
                                    R_CONTROL,
                                    Color32::from_rgb(19, 22, 29),
                                );
                                ui.painter().text(
                                    thumb_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "Missing",
                                    egui::FontId::proportional(11.0_f32),
                                    TEXT_MUTED,
                                );
                            }
                            ui.painter().rect_stroke(
                                thumb_rect,
                                R_CONTROL,
                                Stroke::new(1.0_f32, BORDER_DEFAULT),
                            );
                            if thumb_resp.hovered() && exists {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if thumb_resp.clicked() && exists {
                                apply_target = Some(path.clone());
                            }

                            ui.add_space(10.0);

                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(file_display_name(&path))
                                            .strong()
                                            .color(if exists { TEXT_PRIMARY } else { TEXT_MUTED }),
                                    );
                                    if !ext_badge.is_empty() {
                                        ui.label(
                                            RichText::new(ext_badge).color(TEXT_MUTED).small(),
                                        );
                                    }
                                    if is_active {
                                        let (br, _) = ui.allocate_exact_size(
                                            Vec2::new(46.0, 17.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(br, R_BADGE, ACCENT);
                                        ui.painter().text(
                                            br.center(),
                                            egui::Align2::CENTER_CENTER,
                                            "Active",
                                            egui::FontId::proportional(10.0_f32),
                                            Color32::WHITE,
                                        );
                                    } else if !exists {
                                        ui.label(
                                            RichText::new("File moved or deleted")
                                                .color(DANGER_TEXT)
                                                .small(),
                                        );
                                    }
                                });
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(parent_label).color(TEXT_MUTED).small(),
                                    )
                                    .truncate(),
                                );
                            });

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if icon_only_button(ui, false, icons::paint_close)
                                        .on_hover_text("Remove from history")
                                        .clicked()
                                    {
                                        remove_target = Some(path.clone());
                                    }
                                    if exists && !is_active {
                                        let btn = egui::Button::new(
                                            RichText::new("Apply").color(Color32::WHITE).small(),
                                        )
                                        .fill(ACCENT)
                                        .stroke(Stroke::NONE)
                                        .rounding(Rounding::same(R_CONTROL));
                                        if ui.add(btn).clicked() {
                                            apply_target = Some(path.clone());
                                        }
                                    }
                                    if exists && ui.button("Show").on_hover_text("Show in Explorer").clicked() {
                                        reveal_in_explorer(&path);
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(6.0);
            }
        });

        if let Some(p) = remove_target {
            self.config.remove_history(&p);
            self.save_and_reload();
        }
        if let Some(p) = apply_target {
            self.apply_wallpaper(p);
        }
    }

    fn render_schedule_page(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;

        ui.label(
            RichText::new("Schedule")
                .size(16.0_f32)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.label(
            RichText::new("Automatically rotate wallpapers on a timer or by time of day.")
                .color(TEXT_SECONDARY)
                .small(),
        );
        ui.add_space(12.0);

        egui::ScrollArea::vertical().show(ui, |ui| {
        egui::Frame::none()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
            .rounding(Rounding::same(R_CARD))
            .inner_margin(Margin::same(16.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    for (mode, label) in [
                        (ScheduleMode::Off, "Off"),
                        (ScheduleMode::Playlist, "Playlist"),
                        (ScheduleMode::TimeOfDay, "Time of day"),
                    ] {
                        if chip(ui, self.config.schedule.mode == mode, label).clicked() {
                            self.config.schedule.mode = mode;
                            changed = true;
                        }
                    }
                });

                ui.add_space(16.0);

                match self.config.schedule.mode {
                    ScheduleMode::Off => {
                        ui.label(
                            RichText::new("Your current wallpaper stays active until you change it.")
                                .color(TEXT_SECONDARY)
                                .small(),
                        );
                    }
                    ScheduleMode::Playlist => {
                        ui.horizontal(|ui| {
                            ui.label("Switch every");
                            let mut mins = self.config.schedule.interval_minutes.max(1);
                            if ui
                                .add(
                                    egui::DragValue::new(&mut mins)
                                        .range(1..=1440)
                                        .suffix(" min"),
                                )
                                .changed()
                            {
                                self.config.schedule.interval_minutes = mins;
                                changed = true;
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("Add file").clicked() {
                                        if let Some(file) = rfd::FileDialog::new()
                                            .add_filter("Wallpaper", SUPPORTED_EXTENSIONS)
                                            .pick_file()
                                        {
                                            if let Ok(safe) = validate_local_wallpaper_path(&file) {
                                                self.config.schedule.playlist.push(safe);
                                                changed = true;
                                            }
                                        }
                                    }
                                    if ui.button("Add current").clicked() {
                                        if let Some(p) = self
                                            .selected_monitor()
                                            .and_then(|m| m.video_path.clone())
                                        {
                                            let pb = PathBuf::from(p);
                                            if !self.config.schedule.playlist.contains(&pb) {
                                                self.config.schedule.playlist.push(pb);
                                                changed = true;
                                            }
                                        }
                                    }
                                },
                            );
                        });

                        ui.add_space(12.0);
                        let mut remove_idx = None;
                        egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                            if self.config.schedule.playlist.is_empty() {
                                ui.label(
                                    RichText::new("No wallpapers in playlist yet. Right-click any card in Library to add it.")
                                        .color(TEXT_MUTED)
                                        .small(),
                                );
                            }
                            for (i, p) in self.config.schedule.playlist.iter().enumerate() {
                                egui::Frame::none()
                                    .fill(BG_HEADER)
                                    .rounding(Rounding::same(R_CONTROL))
                                    .inner_margin(Margin::symmetric(10.0, 6.0))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(format!("{}.", i + 1))
                                                    .color(TEXT_MUTED)
                                                    .small(),
                                            );
                                            ui.label(file_display_name(p));
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if icon_only_button(
                                                        ui,
                                                        false,
                                                        icons::paint_close,
                                                    )
                                                    .on_hover_text("Remove")
                                                    .clicked()
                                                    {
                                                        remove_idx = Some(i);
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        });
                        if let Some(i) = remove_idx {
                            self.config.schedule.playlist.remove(i);
                            changed = true;
                        }
                    }
                    ScheduleMode::TimeOfDay => {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Switches automatically at each local time below.")
                                    .color(TEXT_SECONDARY)
                                    .small(),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("Add time slot").clicked() {
                                        let default_path = self
                                            .selected_monitor()
                                            .and_then(|m| m.video_path.as_deref())
                                            .map(PathBuf::from)
                                            .unwrap_or_default();
                                        let default_hour = match self.config.schedule.time_slots.len()
                                        {
                                            0 => 7,
                                            1 => 18,
                                            _ => 21,
                                        };
                                        self.config.schedule.time_slots.push(TimeSlot {
                                            start_hour: default_hour,
                                            start_minute: 0,
                                            video_path: default_path,
                                        });
                                        changed = true;
                                    }
                                },
                            );
                        });

                        ui.add_space(12.0);
                        let mut remove_idx = None;
                        egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                            if self.config.schedule.time_slots.is_empty() {
                                ui.label(
                                    RichText::new("No time slots yet. Click Add time slot to start.")
                                        .color(TEXT_MUTED)
                                        .small(),
                                );
                            }
                            for (i, slot) in self.config.schedule.time_slots.iter_mut().enumerate() {
                                egui::Frame::none()
                                    .fill(BG_HEADER)
                                    .rounding(Rounding::same(R_CONTROL))
                                    .inner_margin(Margin::symmetric(10.0, 6.0))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            if ui
                                                .add(
                                                    egui::DragValue::new(&mut slot.start_hour)
                                                        .range(0..=23)
                                                        .custom_formatter(|n, _| {
                                                            format!("{:02}", n as u8)
                                                        }),
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                            ui.label(":");
                                            if ui
                                                .add(
                                                    egui::DragValue::new(&mut slot.start_minute)
                                                        .range(0..=59)
                                                        .custom_formatter(|n, _| {
                                                            format!("{:02}", n as u8)
                                                        }),
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                            ui.add_space(8.0);
                                            let name = if slot.video_path.as_os_str().is_empty() {
                                                "Choose wallpaper".to_string()
                                            } else {
                                                file_display_name(&slot.video_path)
                                            };
                                            ui.label(name);
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if icon_only_button(
                                                        ui,
                                                        false,
                                                        icons::paint_close,
                                                    )
                                                    .on_hover_text("Remove")
                                                    .clicked()
                                                    {
                                                        remove_idx = Some(i);
                                                    }
                                                    if ui.button("Choose...").clicked() {
                                                        if let Some(file) = rfd::FileDialog::new()
                                                            .add_filter(
                                                                "Wallpaper",
                                                                SUPPORTED_EXTENSIONS,
                                                            )
                                                            .pick_file()
                                                        {
                                                            if let Ok(safe) =
                                                                validate_local_wallpaper_path(&file)
                                                            {
                                                                slot.video_path = safe;
                                                                changed = true;
                                                            }
                                                        }
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        });
                        if let Some(i) = remove_idx {
                            self.config.schedule.time_slots.remove(i);
                            changed = true;
                        }
                    }
                }
            });
        });

        if changed {
            self.save_and_reload();
        }
    }

    fn render_taskbar_page(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;

        ui.horizontal_wrapped(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Taskbar")
                        .size(16.0_f32)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new("Native Win32 taskbar styling and floating rounded dock. No explorer injection.")
                        .color(TEXT_SECONDARY)
                        .small(),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Restore default")
                                .color(TEXT_SECONDARY)
                                .size(11.5_f32),
                        )
                        .fill(BG_SURFACE)
                        .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                        .rounding(Rounding::same(R_CONTROL)),
                    )
                    .clicked()
                {
                    self.config.taskbar = TaskbarConfig::default();
                    changed = true;
                }
                ui.add_space(8.0);
                if toggle_switch(ui, &mut self.config.taskbar.enabled).changed() {
                    changed = true;
                }
                ui.label(
                    RichText::new(if self.config.taskbar.enabled {
                        "Active"
                    } else {
                        "Off"
                    })
                    .color(if self.config.taskbar.enabled {
                        STATUS_LIVE
                    } else {
                        TEXT_MUTED
                    })
                    .small()
                    .strong(),
                );
            });
        });

        ui.add_space(12.0);

        egui::ScrollArea::vertical().show(ui, |ui| {
            // Live miniature preview strip
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("PREVIEW")
                                .color(TEXT_MUTED)
                                .size(10.5_f32)
                                .strong(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if chip(ui, self.taskbar_preview_max, "Maximized").clicked() {
                                self.taskbar_preview_max = true;
                            }
                            if chip(ui, !self.taskbar_preview_max, "Desktop").clicked() {
                                self.taskbar_preview_max = false;
                            }
                        });
                    });
                    ui.add_space(8.0);

                    let pw = ui.available_width().max(260.0);
                    let ph = 86.0_f32;
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(pw, ph), egui::Sense::hover());
                    let p = ui.painter_at(rect);

                    // Simulated desktop or maximized window backdrop
                    if self.taskbar_preview_max {
                        p.rect_filled(rect, Rounding::same(6.0), Color32::from_rgb(30, 34, 44));
                        let titlebar = egui::Rect::from_min_max(
                            rect.min,
                            egui::pos2(rect.right(), rect.top() + 18.0),
                        );
                        p.rect_filled(
                            titlebar,
                            Rounding {
                                nw: 6.0,
                                ne: 6.0,
                                sw: 0.0,
                                se: 0.0,
                            },
                            Color32::from_rgb(22, 25, 33),
                        );
                    } else {
                        p.rect_filled(rect, Rounding::same(6.0), Color32::from_rgb(16, 26, 40));
                        // Subtle wallpaper horizon accent glow
                        p.circle_filled(
                            egui::pos2(rect.left() + pw * 0.25, rect.top() + ph * 0.85),
                            62.0,
                            Color32::from_rgba_unmultiplied(232, 106, 31, 46),
                        );
                        p.circle_filled(
                            egui::pos2(rect.left() + pw * 0.72, rect.top() + ph * 0.55),
                            74.0,
                            Color32::from_rgba_unmultiplied(56, 152, 232, 42),
                        );
                    }
                    p.rect_stroke(
                        rect,
                        Rounding::same(6.0),
                        Stroke::new(1.0_f32, BORDER_STRONG),
                    );

                    let active_app = if self.taskbar_preview_max && self.config.taskbar.dynamic_maximized {
                        self.config.taskbar.maximized
                    } else {
                        self.config.taskbar.desktop
                    };

                    let bar_h = 30.0_f32;
                    let (mx, my, rad) = if self.config.taskbar.enabled && self.config.taskbar.floating {
                        let scale = 0.55_f32;
                        (
                            (self.config.taskbar.margin_x as f32 * scale).min(pw * 0.25),
                            (self.config.taskbar.margin_y as f32 * 0.8).min(8.0),
                            (self.config.taskbar.corner_radius as f32 * 0.75).min(bar_h * 0.5),
                        )
                    } else {
                        (0.0, 0.0, 0.0)
                    };

                    let bar_rect = egui::Rect::from_min_max(
                        egui::pos2(rect.left() + mx, rect.bottom() - bar_h - my),
                        egui::pos2(rect.right() - mx, rect.bottom() - my),
                    );

                    let (fill, border_col) = if !self.config.taskbar.enabled
                        || active_app.style == TaskbarStyle::Default
                    {
                        (
                            Color32::from_rgba_unmultiplied(26, 29, 36, 235),
                            Color32::from_rgba_unmultiplied(255, 255, 255, 28),
                        )
                    } else {
                        let [r, g, b] = active_app.color;
                        match active_app.style {
                            TaskbarStyle::Default => unreachable!(),
                            TaskbarStyle::Clear => (
                                Color32::TRANSPARENT,
                                Color32::from_rgba_unmultiplied(255, 255, 255, 24),
                            ),
                            TaskbarStyle::Blur => (
                                Color32::from_rgba_unmultiplied(r, g, b, (active_app.opacity as f32 * 0.72) as u8),
                                Color32::from_rgba_unmultiplied(255, 255, 255, 42),
                            ),
                            TaskbarStyle::Acrylic => (
                                Color32::from_rgba_unmultiplied(r, g, b, active_app.opacity.max(32)),
                                Color32::from_rgba_unmultiplied(255, 255, 255, 52),
                            ),
                            TaskbarStyle::Tinted => (
                                Color32::from_rgba_unmultiplied(r, g, b, active_app.opacity),
                                Color32::from_rgba_unmultiplied(255, 255, 255, 36),
                            ),
                        }
                    };

                    p.rect_filled(bar_rect, Rounding::same(rad), fill);
                    p.rect_stroke(
                        bar_rect,
                        Rounding::same(rad),
                        Stroke::new(1.0_f32, border_col),
                    );

                    // Mock centered app icons + right clock
                    let icon_colors = [
                        Color32::from_rgb(70, 160, 255),
                        ACCENT,
                        Color32::from_rgb(74, 222, 128),
                        Color32::from_rgb(186, 130, 255),
                        Color32::from_rgb(238, 240, 244),
                    ];
                    let total_w = icon_colors.len() as f32 * 18.0 - 6.0;
                    let start_x = bar_rect.center().x - total_w * 0.5;
                    for (i, c) in icon_colors.into_iter().enumerate() {
                        let ir = egui::Rect::from_center_size(
                            egui::pos2(start_x + i as f32 * 18.0 + 6.0, bar_rect.center().y),
                            Vec2::splat(11.0),
                        );
                        p.rect_filled(ir, Rounding::same(2.5), c);
                    }
                    p.text(
                        egui::pos2(bar_rect.right() - 12.0, bar_rect.center().y),
                        egui::Align2::RIGHT_CENTER,
                        "12:48",
                        egui::FontId::monospace(9.5),
                        TEXT_SECONDARY,
                    );
                });

            ui.add_space(10.0);

            let wide_tb = ui.available_width() >= 760.0;
            if wide_tb {
                ui.columns(2, |cols| {
                    if self.render_taskbar_desktop_card(&mut cols[0]) {
                        changed = true;
                    }
                    if self.render_taskbar_maximized_card(&mut cols[1]) {
                        changed = true;
                    }
                });
            } else {
                if self.render_taskbar_desktop_card(ui) {
                    changed = true;
                }
                ui.add_space(10.0);
                if self.render_taskbar_maximized_card(ui) {
                    changed = true;
                }
            }

            ui.add_space(10.0);

            // Floating / rounded dock card
            egui::Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
                .rounding(Rounding::same(R_CARD))
                .inner_margin(Margin::same(14.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if setting_row_toggle(
                        ui,
                        "Floating rounded dock",
                        "Clips primary and secondary taskbars into a rounded pill with outer margins.",
                        &mut self.config.taskbar.floating,
                    ) {
                        changed = true;
                    }
                    if self.config.taskbar.floating {
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Presets").color(TEXT_MUTED).small());
                            for (label, r, mx, my) in [
                                ("Flush", 0u16, 0u16, 0u16),
                                ("Soft pill", 12, 12, 4),
                                ("Floating dock", 18, 84, 5),
                                ("Compact", 20, 180, 6),
                            ] {
                                let selected = self.config.taskbar.corner_radius == r
                                    && self.config.taskbar.margin_x == mx
                                    && self.config.taskbar.margin_y == my;
                                if chip(ui, selected, label).clicked() {
                                    self.config.taskbar.corner_radius = r;
                                    self.config.taskbar.margin_x = mx;
                                    self.config.taskbar.margin_y = my;
                                    changed = true;
                                }
                            }
                        });
                        ui.add_space(8.0);
                        let mut cr = self.config.taskbar.corner_radius as i32;
                        if ui
                            .add(egui::Slider::new(&mut cr, 0..=32).text("Corner radius (px)"))
                            .changed()
                        {
                            self.config.taskbar.corner_radius = cr as u16;
                            changed = true;
                        }
                        let mut mx = self.config.taskbar.margin_x as i32;
                        if ui
                            .add(egui::Slider::new(&mut mx, 0..=240).text("Side margin (px)"))
                            .changed()
                        {
                            self.config.taskbar.margin_x = mx as u16;
                            changed = true;
                        }
                        let mut my = self.config.taskbar.margin_y as i32;
                        if ui
                            .add(egui::Slider::new(&mut my, 0..=16).text("Vertical margin (px)"))
                            .changed()
                        {
                            self.config.taskbar.margin_y = my as u16;
                            changed = true;
                        }
                    }
                });

            ui.add_space(8.0);
            ui.label(
                RichText::new("Uses OxideWall's native XAML TAP bridge (oxidewall_tap.dll) on Windows 11. Turning this off or exiting OxideWall restores the stock taskbar automatically.")
                    .color(TEXT_MUTED)
                    .size(11.0_f32),
            );
        });

        if changed {
            self.save_and_reload_taskbar();
        }
    }

    fn render_taskbar_desktop_card(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        egui::Frame::none()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
            .rounding(Rounding::same(R_CARD))
            .inner_margin(Margin::same(14.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Desktop appearance")
                        .color(TEXT_PRIMARY)
                        .strong(),
                );
                ui.label(
                    RichText::new("Style used when no window is maximized on that monitor.")
                        .color(TEXT_SECONDARY)
                        .small(),
                );
                ui.add_space(8.0);
                if taskbar_appearance_controls(ui, &mut self.config.taskbar.desktop) {
                    changed = true;
                }
            });
        changed
    }

    fn render_taskbar_maximized_card(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        egui::Frame::none()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
            .rounding(Rounding::same(R_CARD))
            .inner_margin(Margin::same(14.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if setting_row_toggle(
                    ui,
                    "Switch when a window is maximized",
                    "Evaluated per monitor so secondary displays on the desktop keep their own style.",
                    &mut self.config.taskbar.dynamic_maximized,
                ) {
                    changed = true;
                }
                if self.config.taskbar.dynamic_maximized {
                    ui.add_space(8.0);
                    if taskbar_appearance_controls(ui, &mut self.config.taskbar.maximized) {
                        changed = true;
                    }
                }
            });
        changed
    }

    fn render_settings_page(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.label(
            RichText::new("Settings")
                .size(16.0_f32)
                .strong()
                .color(TEXT_PRIMARY),
        );
        ui.label(
            RichText::new("Control startup, power saving, and wallpaper folder behavior.")
                .color(TEXT_SECONDARY)
                .small(),
        );
        ui.add_space(12.0);

        egui::ScrollArea::vertical().show(ui, |ui| {
        let wide_settings = ui.available_width() >= 820.0;
        let mut reload_perf = false;
        if wide_settings {
            ui.columns(2, |cols| {
                self.render_settings_general_card(&mut cols[0]);
                if self.render_settings_perf_and_rules(&mut cols[1]) {
                    reload_perf = true;
                }
            });
        } else {
            self.render_settings_general_card(ui);
            ui.add_space(12.0);
            if self.render_settings_perf_and_rules(ui) {
                reload_perf = true;
            }
        }

        if reload_perf {
            self.save_and_reload();
        }

        ui.add_space(12.0);

        // Exit card
        egui::Frame::none()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
            .rounding(Rounding::same(R_CARD))
            .inner_margin(Margin::same(16.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Quit OxideWall")
                                .color(TEXT_PRIMARY)
                                .strong(),
                        );
                        ui.label(
                            RichText::new(
                                "Stops your live wallpaper and exits completely. Closing this window with × keeps it running.",
                            )
                            .color(TEXT_SECONDARY)
                            .small(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            RichText::new("Quit OxideWall").color(DANGER_TEXT).small(),
                        )
                        .fill(DANGER_BG)
                        .stroke(Stroke::new(1.0_f32, DANGER_BORDER))
                        .rounding(Rounding::same(R_CONTROL));
                        if ui.add(btn).clicked() {
                            let _ = ipc::send_command(&IpcCommand::Shutdown);
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                });
            });
        });
    }

    fn render_settings_general_card(&mut self, ui: &mut egui::Ui) {
        // General settings card
        egui::Frame::none()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
            .rounding(Rounding::same(R_CARD))
            .inner_margin(Margin::same(16.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                if setting_row_toggle(
                    ui,
                    "Launch when Windows starts",
                    "Starts your wallpaper automatically when you sign in.",
                    &mut self.config.start_on_boot,
                ) {
                    if let Err(e) = startup::set_start_on_boot(self.config.start_on_boot) {
                        self.notice = Some(Notice {
                            text: e,
                            is_error: true,
                        });
                    }
                    let _ = self.config.save();
                }

                ui.separator();

                if setting_row_toggle(
                    ui,
                    "Match Lock Screen to wallpaper",
                    "Saves a frame from your wallpaper as the Windows Lock Screen image.",
                    &mut self.config.sync_lockscreen,
                ) {
                    self.save_and_reload();
                }

                ui.separator();

                if setting_row_toggle(
                    ui,
                    "Match desktop image for seamless boot",
                    "Sets the static Windows wallpaper to your video frame so there is no flash on restart.",
                    &mut self.config.sync_desktop_wallpaper,
                ) {
                    self.save_and_reload();
                }

                ui.separator();

                let mut pause_covered =
                    self.config.pause_on_maximized || self.config.pause_on_fullscreen;
                if setting_row_toggle(
                    ui,
                    "Pause when another app covers the screen",
                    "Drops CPU and GPU usage to 0% when a window is maximized or fullscreen.",
                    &mut pause_covered,
                ) {
                    self.config.pause_on_maximized = pause_covered;
                    self.config.pause_on_fullscreen = pause_covered;
                    self.save_and_reload();
                }

                ui.separator();

                if setting_row_toggle(
                    ui,
                    "Pause on battery",
                    "Freezes playback automatically when unplugged.",
                    &mut self.config.pause_on_battery,
                ) {
                    self.save_and_reload();
                }

                ui.separator();

                ui.horizontal_wrapped(|ui| {
                    let path_max = (ui.available_width() - 140.0).max(120.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(path_max, 0.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.label(
                                RichText::new("Wallpaper folder")
                                    .color(TEXT_PRIMARY)
                                    .strong(),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(
                                        self.config.wallpaper_dir.to_string_lossy().into_owned(),
                                    )
                                    .color(TEXT_MUTED)
                                    .small(),
                                )
                                .truncate(),
                            );
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Change...").clicked() {
                            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                self.config.wallpaper_dir = dir;
                                let _ = self.config.save();
                                self.refresh_wallpapers();
                            }
                        }
                        if ui.button("Open").clicked() {
                            let _ = Command::new("explorer.exe")
                                .arg(&self.config.wallpaper_dir)
                                .spawn();
                        }
                    });
                });
            });
    }

    fn render_settings_perf_and_rules(&mut self, ui: &mut egui::Ui) -> bool {
        // Performance & Multi-Monitor card
        let mut reload_perf = false;
        egui::Frame::none()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
            .rounding(Rounding::same(R_CARD))
            .inner_margin(Margin::same(16.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Performance & Displays")
                        .color(TEXT_PRIMARY)
                        .strong(),
                );
                ui.add_space(8.0);

                if setting_row_toggle(
                    ui,
                    "Prefer integrated GPU (iGPU)",
                    "Uses the lowest-VRAM hardware adapter so your gaming GPU stays free.",
                    &mut self.config.prefer_igpu,
                ) {
                    reload_perf = true;
                }

                ui.separator();

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Display layout").color(TEXT_PRIMARY).strong());
                    ui.add_space(8.0);
                    for (layout, label) in [
                        (MonitorLayout::PerMonitor, "Per monitor"),
                        (MonitorLayout::Clone, "Clone"),
                        (MonitorLayout::Span, "Span"),
                    ] {
                        if chip(ui, self.config.monitor_layout == layout, label).clicked() {
                            self.config.monitor_layout = layout;
                            reload_perf = true;
                        }
                    }
                });

                ui.separator();

                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Web wallpaper FPS cap").color(TEXT_PRIMARY).strong());
                    ui.add_space(8.0);
                    for (fps, label) in [(15u32, "15"), (30, "30"), (60, "60"), (0, "Unlimited")] {
                        if chip(ui, self.config.web_fps_cap == fps, label).clicked() {
                            self.config.web_fps_cap = fps;
                            reload_perf = true;
                        }
                    }
                });
            });

        ui.add_space(12.0);

        // Per-app rules card
        egui::Frame::none()
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_DEFAULT))
            .rounding(Rounding::same(R_CARD))
            .inner_margin(Margin::same(16.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Per-app rules")
                        .color(TEXT_PRIMARY)
                        .strong(),
                );
                ui.label(
                    RichText::new("Override pause or mute behavior when a specific .exe is focused (e.g. discord.exe, cs2.exe).")
                        .color(TEXT_MUTED)
                        .small(),
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    let rule_w = (ui.available_width() * 0.42).clamp(110.0, 200.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.rule_exe_draft)
                            .desired_width(rule_w)
                            .hint_text("app.exe"),
                    );
                    egui::ComboBox::from_id_salt("app_rule_action_draft")
                        .selected_text(app_rule_action_name(self.rule_action_draft))
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for act in [
                                AppRuleAction::Pause,
                                AppRuleAction::KeepRunning,
                                AppRuleAction::Mute,
                            ] {
                                ui.selectable_value(
                                    &mut self.rule_action_draft,
                                    act,
                                    app_rule_action_name(act),
                                );
                            }
                        });
                    if ui.button("Add rule").clicked() {
                        let exe = self.rule_exe_draft.trim().to_ascii_lowercase();
                        if !exe.is_empty() && self.config.app_rules.len() < 64 {
                            self.config
                                .app_rules
                                .retain(|r| !r.exe_name.eq_ignore_ascii_case(&exe));
                            self.config.app_rules.push(AppRule {
                                exe_name: exe,
                                action: self.rule_action_draft,
                            });
                            self.rule_exe_draft.clear();
                            reload_perf = true;
                        }
                    }
                });

                let mut remove_rule = None;
                for (i, rule) in self.config.app_rules.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&rule.exe_name).color(TEXT_PRIMARY).small());
                        ui.label(
                            RichText::new(app_rule_action_name(rule.action))
                                .color(ACCENT)
                                .small(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_only_button(ui, false, icons::paint_close)
                                .on_hover_text("Remove rule")
                                .clicked()
                            {
                                remove_rule = Some(i);
                            }
                        });
                    });
                }
                if let Some(i) = remove_rule {
                    self.config.app_rules.remove(i);
                    reload_perf = true;
                }
            });
        reload_perf
    }
}

impl eframe::App for OxideWallApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_thumbnails(ctx);
        self.poll_resolution_probes();
        self.poll_optimizer();

        if self.last_poll.elapsed() >= Duration::from_secs(2) {
            self.refresh_status();
        }
        ctx.request_repaint_after(Duration::from_secs(2));

        // Keyboard shortcuts (ignore Space/M when typing inside search input).
        let typing = ctx.wants_keyboard_input();
        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::F)) {
            self.page = Page::Library;
            self.focus_search_next = true;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !self.search.is_empty() {
            self.search.clear();
        }
        if !typing {
            if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
                self.toggle_pause();
            }
            if ctx.input(|i| i.key_pressed(egui::Key::M)) {
                self.toggle_mute();
            }
        }

        let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let dropped: Vec<PathBuf> = ctx
            .input(|i| i.raw.dropped_files.clone())
            .into_iter()
            .filter_map(|f| f.path)
            .collect();
        if !dropped.is_empty() {
            let mut dock_drops = Vec::new();
            let mut wallpaper_drop = None;
            for file in dropped {
                let is_dock_file = file.is_dir()
                    || file
                        .extension()
                        .and_then(|e| e.to_str())
                        .map_or(false, |e| {
                            matches!(
                                e.to_ascii_lowercase().as_str(),
                                "exe" | "lnk" | "bat" | "cmd" | "url" | "msi" | "ps1"
                            )
                        });
                if self.page == Page::Widgets {
                    if is_dock_file || !is_supported_wallpaper(&file) {
                        dock_drops.push(file);
                    } else if wallpaper_drop.is_none() {
                        wallpaper_drop = Some(file);
                    }
                } else if is_supported_wallpaper(&file) {
                    if wallpaper_drop.is_none() {
                        wallpaper_drop = Some(file);
                    }
                } else if is_dock_file {
                    dock_drops.push(file);
                }
            }
            if !dock_drops.is_empty() {
                self.add_dock_paths(dock_drops);
            } else if let Some(wp) = wallpaper_drop {
                self.apply_wallpaper(wp);
            } else {
                self.notice = Some(Notice {
                    text: format!(
                        "Unsupported file type. Wallpapers: {} — or drop apps/folders for Shortcut Dock.",
                        SUPPORTED_EXTENSIONS.join(", ")
                    ),
                    is_error: true,
                });
            }
        }

        self.render_sidebar(ctx);

        let compact_panel = ctx.screen_rect().width() < 720.0;
        let mut restart_service_requested = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG_CANVAS).inner_margin(Margin::same(
                if compact_panel { 12.0 } else { 20.0 },
            )))
            .show(ctx, |ui| {
                if let Some(ref err) = self.last_error {
                    banner(ui, err, true, false);
                    if self.service_down {
                        ui.add_space(6.0);
                        let btn = egui::Button::new(
                            RichText::new("Start wallpaper service")
                                .color(Color32::WHITE)
                                .small(),
                        )
                        .fill(ACCENT)
                        .stroke(Stroke::NONE)
                        .rounding(Rounding::same(R_CONTROL));
                        if ui.add(btn).clicked() {
                            restart_service_requested = true;
                        }
                    }
                    ui.add_space(10.0);
                }

                let mut dismiss_notice = false;
                if let Some(ref n) = self.notice {
                    if banner(ui, &n.text, n.is_error, true) {
                        dismiss_notice = true;
                    }
                    ui.add_space(10.0);
                }
                if dismiss_notice {
                    self.notice = None;
                }

                match self.page {
                    Page::Library => self.render_library_page(ui, ctx),
                    Page::Widgets => self.render_widgets_page(ui),
                    Page::Taskbar => self.render_taskbar_page(ui),
                    Page::History => self.render_history_page(ui),
                    Page::Schedule => self.render_schedule_page(ui),
                    Page::Settings => self.render_settings_page(ui, ctx),
                }
            });

        if restart_service_requested {
            self.restart_service();
        }

        // Clean drag-and-drop overlay
        if hovering_files {
            let screen = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("drop_overlay"),
            ));
            painter.rect_filled(
                screen,
                0.0,
                Color32::from_rgba_unmultiplied(17, 19, 24, 215),
            );
            painter.rect_stroke(
                screen.shrink(24.0),
                R_CARD,
                Stroke::new(2.0_f32, ACCENT),
            );
            let drop_msg = if self.page == Page::Widgets {
                "Drop apps (.exe, .lnk) or folders to add to Shortcut Dock"
            } else {
                "Drop video/.html wallpaper — or drop apps/folders to add to Shortcut Dock"
            };
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                drop_msg,
                egui::FontId::proportional(16.0_f32),
                TEXT_PRIMARY,
            );
        }
    }
}

fn app_rule_action_name(action: AppRuleAction) -> &'static str {
    match action {
        AppRuleAction::Pause => "Pause",
        AppRuleAction::KeepRunning => "Keep running",
        AppRuleAction::Mute => "Mute",
    }
}

fn widget_style_name(style: WidgetStyle) -> &'static str {
    match style {
        WidgetStyle::Obsidian => "Obsidian",
        WidgetStyle::Mond => "Mond",
        WidgetStyle::Robik => "Robik",
        WidgetStyle::Minimal => "Minimal",
        WidgetStyle::Cyber => "Cyber HUD",
        WidgetStyle::Retro => "Retro CRT",
        WidgetStyle::Neon => "Neon",
        WidgetStyle::Sakura => "Sakura",
        WidgetStyle::Manga => "Manga",
        WidgetStyle::Mecha => "Mecha",
        WidgetStyle::Ghibli => "Ghibli",
        WidgetStyle::Vapor => "Vapor",
        WidgetStyle::Summer => "Summer",
        WidgetStyle::Minecraft => "Minecraft",
        WidgetStyle::Y2K => "Y2K",
        WidgetStyle::Pop => "Pop Art",
        WidgetStyle::LoFi => "Lo-Fi",
        WidgetStyle::Nordic => "Nordic",
    }
}

fn widget_deep_customize(
    ui: &mut egui::Ui,
    id_prefix: &str,
    placement: &mut WidgetPlacement,
    global_opacity: u8,
    global_accent: Option<[u8; 3]>,
) -> bool {
    let mut changed = false;
    ui.add_space(4.0);
    egui::CollapsingHeader::new(RichText::new("Customize appearance").color(TEXT_SECONDARY).small())
        .id_salt(format!("{id_prefix}_deep_customize"))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Font").color(TEXT_MUTED).small());
                let font_label = placement
                    .font_override
                    .map(WidgetFont::display_name)
                    .unwrap_or("Skin default");
                egui::ComboBox::from_id_salt(format!("{id_prefix}_font"))
                    .selected_text(font_label)
                    .width(118.0)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_value(&mut placement.font_override, None, "Skin default")
                            .changed()
                        {
                            changed = true;
                        }
                        for wf in WidgetFont::ALL {
                            if ui
                                .selectable_value(
                                    &mut placement.font_override,
                                    Some(*wf),
                                    wf.display_name(),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                        }
                    });

                ui.add_space(10.0);
                ui.label(RichText::new("Frame").color(TEXT_MUTED).small());
                for (opt, label) in [
                    (None, "Default"),
                    (Some(false), "Card"),
                    (Some(true), "Frameless"),
                ] {
                    if chip(ui, placement.frameless_override == opt, label).clicked() {
                        placement.frameless_override = opt;
                        changed = true;
                    }
                }
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let is_op_custom = placement.opacity_override.is_some();
                let mut op_pct = ((placement.opacity_override.unwrap_or(global_opacity) as f32
                    / 255.0)
                    * 100.0)
                    .round()
                    .clamp(43.0, 100.0) as u8;
                ui.label(RichText::new("Opacity").color(TEXT_MUTED).small());
                if percent_slider(ui, &mut op_pct, 43, 100, !is_op_custom).changed() {
                    placement.opacity_override =
                        Some(((op_pct.clamp(43, 100) as f32 / 100.0) * 255.0).round() as u8);
                    changed = true;
                }
                if is_op_custom && ui.small_button("Reset").clicked() {
                    placement.opacity_override = None;
                    changed = true;
                }

                ui.add_space(10.0);
                ui.label(RichText::new("Accent").color(TEXT_MUTED).small());
                if chip(ui, placement.accent_override.is_none(), "Inherit").clicked() {
                    placement.accent_override = None;
                    changed = true;
                }
                for (rgb, tip) in [
                    ([232u8, 106, 31], "Oxide orange"),
                    ([0, 229, 255], "Cyan"),
                    ([168, 85, 247], "Violet"),
                    ([255, 107, 43], "Sunset"),
                    ([74, 222, 128], "Emerald"),
                    ([255, 42, 133], "Magenta"),
                ] {
                    let selected = placement.accent_override == Some(rgb);
                    let (sr, sresp) =
                        ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::click());
                    ui.painter().circle_filled(
                        sr.center(),
                        if selected { 7.5 } else { 6.5 },
                        Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                    );
                    if selected {
                        ui.painter().circle_stroke(
                            sr.center(),
                            8.5,
                            Stroke::new(1.5_f32, Color32::WHITE),
                        );
                    }
                    if sresp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if sresp.on_hover_text(tip).clicked() {
                        placement.accent_override = Some(rgb);
                        changed = true;
                    }
                }
                let mut custom = placement
                    .accent_override
                    .or(global_accent)
                    .unwrap_or([232, 106, 31]);
                if ui.color_edit_button_srgb(&mut custom).changed() {
                    placement.accent_override = Some(custom);
                    changed = true;
                }
            });
        });
    changed
}

fn widget_scale_control(
    ui: &mut egui::Ui,
    value: &mut Option<u8>,
    global_scale: u8,
) -> bool {
    let mut changed = false;
    let is_custom = value.is_some();
    let mut cur = value.unwrap_or(global_scale).clamp(60, 200);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Size").color(TEXT_MUTED).small());
        if percent_slider(ui, &mut cur, 60, 200, !is_custom).changed() {
            *value = Some(cur);
            changed = true;
        }
        if is_custom && ui.small_button("Reset").on_hover_text("Use global scale").clicked() {
            *value = None;
            changed = true;
        }
    });
    changed
}

fn widget_style_combo(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut Option<WidgetStyle>,
) -> bool {
    let mut changed = false;
    let selected_text = value
        .map(widget_style_name)
        .unwrap_or("Use global skin");
    ui.horizontal(|ui| {
        ui.label(RichText::new("Skin").color(TEXT_MUTED).small());
        egui::ComboBox::from_id_salt(id)
            .selected_text(selected_text)
            .width(120.0)
            .show_ui(ui, |ui| {
                if ui.selectable_value(value, None, "Use global skin").changed() {
                    changed = true;
                }
                for &st in WidgetStyle::ALL {
                    if ui
                        .selectable_value(value, Some(st), st.label())
                        .changed()
                    {
                        changed = true;
                    }
                }
            });
    });
    changed
}

fn percent_slider(
    ui: &mut egui::Ui,
    value: &mut u8,
    min: u8,
    max: u8,
    muted: bool,
) -> egui::Response {
    let track_w = 104.0_f32;
    let total_h = 26.0_f32;
    let (rect, mut resp) =
        ui.allocate_exact_size(Vec2::new(track_w, total_h), egui::Sense::click_and_drag());
    let pad_x = 7.0_f32;
    let left = rect.left() + pad_x;
    let right = rect.right() - pad_x;
    let span = (right - left).max(1.0);
    let cy = rect.center().y;
    let range = (max.saturating_sub(min)).max(1) as f32;

    let mut changed = false;
    if (resp.clicked() || resp.dragged()) && !ui.input(|i| i.pointer.secondary_down()) {
        if let Some(pos) = resp.interact_pointer_pos() {
            let frac = ((pos.x - left) / span).clamp(0.0, 1.0);
            let next = (min as f32 + frac * range).round().clamp(min as f32, max as f32) as u8;
            if next != *value {
                *value = next;
                changed = true;
            }
        }
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll_y.abs() > 0.5 {
            let step = if scroll_y > 0.0 { 2_i32 } else { -2_i32 };
            let next = (*value as i32 + step).clamp(min as i32, max as i32) as u8;
            if next != *value {
                *value = next;
                changed = true;
            }
        }
    }
    if changed {
        resp.mark_changed();
    }

    let frac = ((*value as f32 - min as f32) / range).clamp(0.0, 1.0);
    let thumb_x = left + span * frac;
    let track_h = 4.0_f32;
    let track_rect = egui::Rect::from_min_max(
        egui::pos2(left, cy - track_h * 0.5),
        egui::pos2(right, cy + track_h * 0.5),
    );
    let fill_rect = egui::Rect::from_min_max(
        egui::pos2(left, cy - track_h * 0.5),
        egui::pos2(thumb_x, cy + track_h * 0.5),
    );

    let painter = ui.painter();
    painter.rect_filled(track_rect, 2.0, Color32::from_rgb(56, 65, 81));
    let fill_color = if muted {
        Color32::from_rgb(108, 118, 134)
    } else if resp.hovered() || resp.dragged() {
        ACCENT_HOVER
    } else {
        ACCENT
    };
    if thumb_x > left {
        painter.rect_filled(fill_rect, 2.0, fill_color);
    }

    let active = resp.hovered() || resp.dragged();
    let thumb_r = if active { 6.5_f32 } else { 5.5_f32 };
    let thumb_pos = egui::pos2(thumb_x, cy);
    painter.circle_filled(
        thumb_pos,
        thumb_r,
        if muted {
            Color32::from_rgb(180, 188, 200)
        } else {
            Color32::from_rgb(244, 246, 249)
        },
    );
    painter.circle_stroke(thumb_pos, thumb_r, Stroke::new(1.5_f32, fill_color));

    let pct_color = if muted { TEXT_MUTED } else { TEXT_SECONDARY };
    let (label_rect, _) = ui.allocate_exact_size(Vec2::new(38.0, total_h), egui::Sense::hover());
    ui.painter().text(
        egui::pos2(label_rect.left(), label_rect.center().y),
        egui::Align2::LEFT_CENTER,
        format!("{}%", *value),
        egui::FontId::monospace(11.5_f32),
        pct_color,
    );

    resp
}

fn chip(ui: &mut egui::Ui, active: bool, label: &str) -> egui::Response {
    let (bg, border, fg) = if active {
        (ACCENT, ACCENT_HOVER, Color32::WHITE)
    } else {
        (BG_HEADER, BORDER_DEFAULT, TEXT_SECONDARY)
    };
    let font = egui::FontId::proportional(11.5_f32);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font, fg);
    let pad = Vec2::new(10.0, 4.5);
    let size = Vec2::new(galley.size().x + pad.x * 2.0, galley.size().y + pad.y * 2.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let hovered = resp.hovered();
    let p = ui.painter();
    let fill = if active {
        if hovered { ACCENT_HOVER } else { bg }
    } else if hovered {
        BG_HOVER
    } else {
        bg
    };
    let stroke_col = if active {
        border
    } else if hovered {
        BORDER_STRONG
    } else {
        border
    };
    p.rect_filled(rect, Rounding::same(R_CONTROL), fill);
    p.rect_stroke(rect, Rounding::same(R_CONTROL), Stroke::new(1.0_f32, stroke_col));
    let text_pos = egui::pos2(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    p.galley(text_pos, galley, fg);
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn icon_only_button(
    ui: &mut egui::Ui,
    active: bool,
    draw_icon: impl FnOnce(&egui::Painter, egui::Rect, Color32),
) -> egui::Response {
    let size = Vec2::splat(26.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let bg = if active {
        BG_ACTIVE
    } else if resp.hovered() {
        BG_HOVER
    } else {
        BG_SURFACE
    };
    let border = if active {
        ACCENT
    } else if resp.hovered() {
        BORDER_STRONG
    } else {
        BORDER_DEFAULT
    };
    let fg = if active { ACCENT } else { TEXT_PRIMARY };
    ui.painter().rect_filled(rect, R_CONTROL, bg);
    ui.painter()
        .rect_stroke(rect, R_CONTROL, Stroke::new(1.0_f32, border));
    let icon_rect = egui::Rect::from_center_size(rect.center(), icons::icon_size());
    draw_icon(ui.painter(), icon_rect, fg);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn compact_volume_slider(ui: &mut egui::Ui, value: &mut u8, muted: bool) -> egui::Response {
    let track_w = ui.available_width().max(64.0);
    let total_h = 26.0_f32;
    let (rect, mut resp) =
        ui.allocate_exact_size(Vec2::new(track_w, total_h), egui::Sense::click_and_drag());
    let pad_x = 6.0_f32;
    let left = rect.left() + pad_x;
    let right = rect.right() - pad_x;
    let span = (right - left).max(1.0);

    if (resp.clicked() || resp.dragged()) && resp.interact_pointer_pos().is_some() {
        let px = resp.interact_pointer_pos().unwrap().x;
        let frac = ((px - left) / span).clamp(0.0, 1.0);
        let new_val = (frac * 100.0).round() as u8;
        if new_val != *value {
            *value = new_val;
            resp.mark_changed();
        }
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let frac = (*value as f32 / 100.0).clamp(0.0, 1.0);
    let cy = rect.center().y;
    let track_h = 4.0_f32;
    let thumb_x = left + span * frac;
    let fill_col = if muted { TEXT_MUTED } else { ACCENT };
    let p = ui.painter();
    p.rect_filled(
        egui::Rect::from_min_max(egui::pos2(left, cy - track_h * 0.5), egui::pos2(right, cy + track_h * 0.5)),
        Rounding::same(2.0),
        BORDER_STRONG,
    );
    if thumb_x > left + 1.0 {
        p.rect_filled(
            egui::Rect::from_min_max(egui::pos2(left, cy - track_h * 0.5), egui::pos2(thumb_x, cy + track_h * 0.5)),
            Rounding::same(2.0),
            fill_col,
        );
    }
    p.circle_filled(egui::pos2(thumb_x, cy), 5.5_f32, if muted { TEXT_SECONDARY } else { Color32::WHITE });
    resp
}

fn sidebar_nav_item(
    ui: &mut egui::Ui,
    active: bool,
    label: &str,
    badge: Option<&str>,
    draw_icon: fn(&egui::Painter, egui::Rect, Color32),
) -> egui::Response {
    let w = ui.available_width();
    let h = 32.0_f32;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), egui::Sense::click());
    let bg = if active {
        BG_SURFACE
    } else if resp.hovered() {
        BG_HOVER
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active { TEXT_PRIMARY } else { TEXT_SECONDARY };
    let p = ui.painter();
    if bg != Color32::TRANSPARENT {
        p.rect_filled(rect, R_CONTROL, bg);
    }
    if active {
        p.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(rect.left() + 1.0, rect.top() + 7.0),
                egui::pos2(rect.left() + 3.5, rect.bottom() - 7.0),
            ),
            Rounding::same(1.5),
            ACCENT,
        );
    }
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 18.0, rect.center().y),
        Vec2::splat(14.0),
    );
    draw_icon(p, icon_rect, if active { ACCENT } else { TEXT_MUTED });
    p.text(
        egui::pos2(rect.left() + 34.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.0_f32),
        fg,
    );
    if let Some(b) = badge {
        p.text(
            egui::pos2(rect.right() - 10.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            b,
            egui::FontId::proportional(11.0_f32),
            TEXT_MUTED,
        );
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn taskbar_appearance_controls(ui: &mut egui::Ui, app: &mut TaskbarAppearance) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Style").color(TEXT_MUTED).small());
        for &style in TaskbarStyle::ALL {
            if chip(ui, app.style == style, style.label()).clicked() {
                app.style = style;
                changed = true;
            }
        }
    });
    if app.style.uses_color() {
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Tint").color(TEXT_MUTED).small());
            if ui.color_edit_button_srgb(&mut app.color).changed() {
                changed = true;
            }
            for swatch in [
                [14u8, 17, 24],
                [24, 24, 28],
                [16, 32, 48],
                [42, 22, 34],
                [232, 106, 31],
                [0, 200, 255],
            ] {
                let c = Color32::from_rgb(swatch[0], swatch[1], swatch[2]);
                let active = app.color == swatch;
                let (sr, resp) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::click());
                ui.painter().rect_filled(sr, Rounding::same(4.0), c);
                ui.painter().rect_stroke(
                    sr,
                    Rounding::same(4.0),
                    Stroke::new(
                        if active { 2.0_f32 } else { 1.0_f32 },
                        if active { TEXT_PRIMARY } else { BORDER_STRONG },
                    ),
                );
                if resp.clicked() {
                    app.color = swatch;
                    changed = true;
                }
            }
        });
        ui.add_space(6.0);
        let mut op_pct = ((app.opacity as f32 / 255.0) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Opacity").color(TEXT_MUTED).small());
            if percent_slider(ui, &mut op_pct, 0, 100, false).changed() {
                app.opacity = ((op_pct.clamp(0, 100) as f32 / 100.0) * 255.0).round() as u8;
                changed = true;
            }
        });
    }
    changed
}

fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired = Vec2::new(34.0, 18.0);
    let (rect, mut resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let p = ui.painter();
    let track_bg = if *on {
        ACCENT
    } else if resp.hovered() {
        BORDER_STRONG
    } else {
        Color32::from_rgb(44, 48, 58)
    };
    p.rect_filled(rect, Rounding::same(9.0), track_bg);
    let thumb_x = if *on { rect.right() - 9.0 } else { rect.left() + 9.0 };
    p.circle_filled(egui::pos2(thumb_x, rect.center().y), 6.5_f32, Color32::WHITE);
    resp
}

fn sidebar_nav_icon(
    ui: &mut egui::Ui,
    active: bool,
    draw_icon: impl FnOnce(&egui::Painter, egui::Rect, Color32),
) -> egui::Response {
    let size = Vec2::new(42.0, 36.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let bg = if active {
        BG_ACTIVE
    } else if resp.hovered() {
        BG_HOVER
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active {
        ACCENT
    } else if resp.hovered() {
        TEXT_PRIMARY
    } else {
        TEXT_SECONDARY
    };
    if bg != Color32::TRANSPARENT {
        ui.painter().rect_filled(rect, R_CONTROL, bg);
    }
    if active {
        let bar = egui::Rect::from_min_max(
            egui::pos2(rect.left(), rect.top() + 8.0),
            egui::pos2(rect.left() + 3.0, rect.bottom() - 8.0),
        );
        ui.painter().rect_filled(bar, 1.5, ACCENT);
    }
    let icon_rect = egui::Rect::from_center_size(rect.center(), icons::icon_size());
    draw_icon(ui.painter(), icon_rect, fg);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn setting_row_toggle(
    ui: &mut egui::Ui,
    title: &str,
    description: &str,
    value: &mut bool,
) -> bool {
    let mut changed = false;
    let total_w = ui.available_width();
    let toggle_reserve = 46.0_f32;
    let text_w = (total_w - toggle_reserve).max(90.0);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(text_w, 0.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.set_max_width(text_w);
                ui.add(egui::Label::new(RichText::new(title).color(TEXT_PRIMARY).strong()).wrap());
                ui.add(egui::Label::new(RichText::new(description).color(TEXT_MUTED).small()).wrap());
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            ui.add_space(2.0);
            if toggle_switch(ui, value).changed() {
                changed = true;
            }
        });
    });
    changed
}

fn banner(ui: &mut egui::Ui, text: &str, is_error: bool, dismissible: bool) -> bool {
    let mut dismissed = false;
    let (bg, border, fg) = if is_error {
        (DANGER_BG, DANGER_BORDER, DANGER_TEXT)
    } else {
        (BG_SURFACE, BORDER_STRONG, TEXT_PRIMARY)
    };
    egui::Frame::none()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .rounding(Rounding::same(R_CONTROL))
        .inner_margin(Margin::symmetric(12.0, 8.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(text).color(fg).small());
                if dismissible {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_only_button(ui, false, icons::paint_close)
                            .on_hover_text("Dismiss")
                            .clicked()
                        {
                            dismissed = true;
                        }
                    });
                }
            });
        });
    dismissed
}

fn reveal_in_explorer(path: &Path) {
    let arg = format!("/select,{}", path.display());
    let _ = Command::new("explorer.exe").arg(arg).spawn();
}

fn cover_uv(tex: Vec2, dst: Vec2) -> egui::Rect {
    if tex.x <= 0.0 || tex.y <= 0.0 || dst.x <= 0.0 || dst.y <= 0.0 {
        return egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    }
    let tex_aspect = tex.x / tex.y;
    let dst_aspect = dst.x / dst.y;
    if tex_aspect > dst_aspect {
        let w = dst_aspect / tex_aspect;
        let pad = (1.0 - w) * 0.5;
        egui::Rect::from_min_max(egui::pos2(pad, 0.0), egui::pos2(1.0 - pad, 1.0))
    } else {
        let h = tex_aspect / dst_aspect;
        let pad = (1.0 - h) * 0.5;
        egui::Rect::from_min_max(egui::pos2(0.0, pad), egui::pos2(1.0, 1.0 - pad))
    }
}

fn file_display_name(path: &Path) -> String {
    path.file_stem()
        .or_else(|| path.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn file_ext_badge(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_default()
}

fn apply_theme(ctx: &egui::Context) {
    // Load native Windows Segoe UI + Consolas so the app looks native instead of default egui.
    let mut fonts = egui::FontDefinitions::default();
    if let Ok(segoe) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts
            .font_data
            .insert("segoe_ui".to_owned(), egui::FontData::from_owned(segoe));
        if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            fam.insert(0, "segoe_ui".to_owned());
        }
    }
    // Load Windows Khmer fallback font so Khmer numerals and labels render cleanly in egui.
    if let Ok(khmer) = std::fs::read(r"C:\Windows\Fonts\LeelawUI.ttf")
        .or_else(|_| std::fs::read(r"C:\Windows\Fonts\khmerui.ttf"))
    {
        fonts
            .font_data
            .insert("khmer_ui".to_owned(), egui::FontData::from_owned(khmer));
        if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            fam.push("khmer_ui".to_owned());
        }
    }
    if let Ok(consola) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") {
        fonts
            .font_data
            .insert("consolas".to_owned(), egui::FontData::from_owned(consola));
        if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
            fam.insert(0, "consolas".to_owned());
        }
    }
    ctx.set_fonts(fonts);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_CANVAS;
    visuals.window_fill = BG_SURFACE;
    visuals.extreme_bg_color = BG_CANVAS;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.selection.bg_fill = ACCENT;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_HOVER);
    visuals.widgets.inactive.bg_fill = BG_SURFACE;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_DEFAULT);
    visuals.widgets.inactive.rounding = Rounding::same(R_CONTROL);
    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    visuals.widgets.hovered.rounding = Rounding::same(R_CONTROL);
    visuals.widgets.active.bg_fill = ACCENT;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT_HOVER);
    visuals.widgets.active.rounding = Rounding::same(R_CONTROL);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    ctx.set_style(style);
}

fn spawn_daemon() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe)
            .arg("--daemon")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

fn ensure_daemon_running() {
    if ipc::send_command(&IpcCommand::GetStatus).is_ok() {
        return;
    }

    spawn_daemon();

    // Cold start (D3D11 + Media Foundation init) can take a few seconds on slower machines.
    for _ in 0..60 {
        thread::sleep(Duration::from_millis(100));
        if ipc::send_command(&IpcCommand::GetStatus).is_ok() {
            return;
        }
    }
}

pub fn run_ui() -> Result<(), String> {
    ensure_daemon_running();

    let icon_data = egui::IconData {
        rgba: ICON_64_RGBA.to_vec(),
        width: 64,
        height: 64,
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("OxideWall")
            .with_icon(icon_data)
            .with_inner_size([1020.0, 680.0])
            .with_min_inner_size([520.0, 420.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "OxideWall",
        options,
        Box::new(|cc| Ok(Box::new(OxideWallApp::new(cc)))),
    )
    .map_err(|e| format!("eframe failed: {e}"))
}
