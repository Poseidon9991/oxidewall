#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod config;
mod ipc;
mod lockscreen;
mod media;
mod optimizer;
mod player;
mod scheduler;
mod startup;
mod telemetry;
mod thumbs;
mod tray;
mod ui;
mod widgets;
mod win32;

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, KillTimer, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SetTimer, SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA,
    MSG, PBT_APMPOWERSTATUSCHANGE, WINDOW_EX_STYLE, WM_APP, WM_DISPLAYCHANGE, WM_POWERBROADCAST,
    WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_OVERLAPPED, WTS_SESSION_LOCK,
    WTS_SESSION_UNLOCK,
};

use audio::{AudioController, WM_APP_AUDIO_FRAME};
use config::{AppRuleAction, Config, MonitorLayout, ScheduleMode};
use ipc::{IpcCommand, IpcRequest, IpcResponse, MonitorStatus, PipeServerHandle};
use lockscreen::extract_frame_and_apply_async;
use media::{MediaController, WM_APP_MEDIA_UPDATE};
use player::WallpaperPlayer;
use scheduler::{current_local_hm, next_playlist_video, pick_time_of_day_video};
use tray::{TrayAction, TrayController, WM_APP_TRAY};
use widgets::{WidgetManager, WM_APP_WIDGET_SAVE};
use win32::desktop::{refresh_desktop, resolve_desktop_attachment, DesktopAttachment, HostWindow};
use win32::monitor::{enumerate_monitors, spanning_monitor, MonitorInfo};
use win32::taskbar::TaskbarController;
use win32::watcher::{
    evaluate_occlusion, foreground_exe_name, is_on_battery, OcclusionWatcher, WM_APP_EVAL_OCCLUSION,
};

const CONTROL_CLASS_NAME: PCWSTR = w!("OxideWallControlWindow");
const MUTEX_NAME: PCWSTR = w!(r"Local\OxideWallDaemonMutex");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const WM_APP_IPC: u32 = WM_APP + 1;
const WM_APP_MF_EVENT: u32 = WM_APP + 4;
const TIMER_OCCLUSION: usize = 1;
const TIMER_LOCKSCREEN: usize = 2;
const TIMER_SCHEDULE: usize = 3;
const TIMER_RETRY_ATTACH: usize = 4;
const TIMER_WIDGETS: usize = 5;
const TIMER_TASKBAR: usize = 6;

struct MonitorSlot {
    info: MonitorInfo,
    host: HostWindow,
    player: Option<WallpaperPlayer>,
    video_path: Option<PathBuf>,
    occluded: bool,
    effective_paused: bool,
}

struct DaemonState {
    control_hwnd: HWND,
    taskbar_created_msg: u32,
    config: Config,
    attachment: Option<DesktopAttachment>,
    slots: Vec<MonitorSlot>,
    manual_paused: bool,
    app_rule_pause: bool,
    app_rule_mute: bool,
    session_locked: bool,
    on_battery: bool,
    engine_ready: bool,
    last_error: Option<String>,
    ipc_queue: Arc<Mutex<Vec<IpcRequest>>>,
    tray: Option<TrayController>,
    media: Option<Arc<MediaController>>,
    audio: Option<AudioController>,
    widgets: Option<WidgetManager>,
    taskbar: TaskbarController,
    quitting: bool,
}

impl DaemonState {
    fn teardown_monitors(&mut self) {
        for slot in self.slots.drain(..) {
            drop(slot.player);
            slot.host.destroy();
        }
    }

    fn rebuild_monitors(&mut self) {
        self.teardown_monitors();
        self.last_error = None;
        self.engine_ready = false;

        let attachment = match resolve_desktop_attachment() {
            Ok(att) => {
                unsafe {
                    let _ = KillTimer(self.control_hwnd, TIMER_RETRY_ATTACH);
                }
                att
            }
            Err(e) => {
                self.last_error = Some(e);
                self.attachment = None;
                // Retry once Explorer finishes restarting / rebuilding Progman.
                unsafe {
                    let _ = SetTimer(self.control_hwnd, TIMER_RETRY_ATTACH, 1500, None);
                }
                return;
            }
        };
        self.attachment = Some(attachment);

        let raw_monitors = enumerate_monitors();
        let monitors = match self.config.monitor_layout {
            MonitorLayout::Span => spanning_monitor(&raw_monitors).into_iter().collect(),
            MonitorLayout::PerMonitor | MonitorLayout::Clone => raw_monitors,
        };
        for info in monitors {
            let mut host = match HostWindow::create_and_attach(&info, &attachment) {
                Ok(h) => h,
                Err(e) => {
                    self.last_error = Some(e);
                    continue;
                }
            };

            let lookup_idx = match self.config.monitor_layout {
                MonitorLayout::PerMonitor => info.index,
                MonitorLayout::Clone | MonitorLayout::Span => 0,
            };
            let configured_video = self.config.video_for_monitor(lookup_idx).map(PathBuf::from);
            let mut player: Option<WallpaperPlayer> = None;
            let mut loaded_video: Option<PathBuf> = None;

            let ctrl_raw = self.control_hwnd.0 as isize;
            let is_web = configured_video
                .as_deref()
                .map_or(false, config::is_web_wallpaper);

            let created = if is_web {
                WallpaperPlayer::new_web(
                    host.hwnd.0 as isize,
                    self.config.muted,
                    self.config.volume,
                    self.config.web_fps_cap,
                )
            } else {
                let wake = move || unsafe {
                    let _ = PostMessageW(
                        HWND(ctrl_raw as *mut _),
                        WM_APP_MF_EVENT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                };
                WallpaperPlayer::new_video(
                    host.hwnd.0 as isize,
                    self.config.muted,
                    self.config.volume,
                    self.config.prefer_igpu,
                    wake,
                )
            };

            match created {
                Ok(mut p) => {
                    self.engine_ready = true;
                    if let Some(ref path) = configured_video {
                        if path.exists() {
                            match p.load_file(path) {
                                Ok(()) => {
                                    host.set_has_video(true);
                                    loaded_video = Some(path.clone());
                                }
                                Err(e) => {
                                    self.last_error = Some(e);
                                }
                            }
                        }
                    }
                    player = Some(p);
                }
                Err(e) => {
                    self.last_error = Some(e);
                }
            }

            self.slots.push(MonitorSlot {
                info,
                host,
                player,
                video_path: loaded_video.or(configured_video),
                occluded: false,
                effective_paused: false,
            });
        }

        self.run_occlusion_eval();
        if (self.config.sync_lockscreen || self.config.sync_desktop_wallpaper) && self.engine_ready
        {
            self.schedule_lockscreen_sync();
        }
        self.arm_schedule_timer();
    }

    fn arm_schedule_timer(&self) {
        unsafe {
            let _ = KillTimer(self.control_hwnd, TIMER_SCHEDULE);
            match self.config.schedule.mode {
                ScheduleMode::Off => {}
                ScheduleMode::Playlist => {
                    let ms = self.config.schedule.interval_minutes.max(1).saturating_mul(60_000);
                    let _ = SetTimer(self.control_hwnd, TIMER_SCHEDULE, ms, None);
                }
                ScheduleMode::TimeOfDay => {
                    let _ = SetTimer(self.control_hwnd, TIMER_SCHEDULE, 60_000, None);
                }
            }
        }
    }

    fn run_schedule_tick(&mut self) {
        if self.session_locked {
            return;
        }
        let target: Option<PathBuf> = match self.config.schedule.mode {
            ScheduleMode::Off => None,
            ScheduleMode::Playlist => {
                let current = self.slots.first().and_then(|s| s.video_path.as_deref());
                next_playlist_video(&self.config.schedule.playlist, current).map(PathBuf::from)
            }
            ScheduleMode::TimeOfDay => {
                let (h, m) = current_local_hm();
                pick_time_of_day_video(&self.config.schedule.time_slots, h, m).map(PathBuf::from)
            }
        };

        let Some(next_path) = target else {
            return;
        };
        if !next_path.is_file() {
            return;
        }

        let indices: Vec<usize> = self.slots.iter().map(|s| s.info.index).collect();
        for idx in indices {
            let already_active = self
                .slots
                .iter()
                .find(|s| s.info.index == idx)
                .and_then(|s| s.video_path.as_deref())
                .map_or(false, |cur| {
                    cur.to_string_lossy()
                        .eq_ignore_ascii_case(&next_path.to_string_lossy())
                });
            if !already_active {
                let _ = self.apply_wallpaper(idx, next_path.to_string_lossy().into_owned());
            }
        }
    }

    fn sync_pause_states(&mut self) {
        let manual = self.manual_paused;
        let locked = self.session_locked;
        let battery_pause = self.config.pause_on_battery && self.on_battery;
        let rule_pause = self.app_rule_pause;
        let prev_all_paused =
            !self.slots.is_empty() && self.slots.iter().all(|s| s.effective_paused);

        for slot in &mut self.slots {
            let desired = manual || locked || battery_pause || rule_pause || slot.occluded;
            if desired != slot.effective_paused {
                slot.effective_paused = desired;
                if let Some(ref mut player) = slot.player {
                    player.set_paused(desired);
                }
            }
        }

        let now_all_paused =
            !self.slots.is_empty() && self.slots.iter().all(|s| s.effective_paused);
        self.sync_media_active();
        self.sync_audio_active();
        // Trim inactive working set pages once when entering full pause/occlusion.
        if now_all_paused && !prev_all_paused {
            unsafe {
                let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
        }
    }

    fn run_occlusion_eval(&mut self) {
        let monitors: Vec<MonitorInfo> = self.slots.iter().map(|s| s.info.clone()).collect();
        let mut occluded = evaluate_occlusion(
            &monitors,
            self.config.pause_on_fullscreen,
            self.config.pause_on_maximized,
        );

        let mut rule_pause = false;
        let mut rule_mute = false;
        let mut keep_running = false;
        if !self.config.app_rules.is_empty() {
            if let Some(fg_exe) = foreground_exe_name() {
                if let Some(rule) = self
                    .config
                    .app_rules
                    .iter()
                    .find(|r| r.exe_name.trim().eq_ignore_ascii_case(&fg_exe))
                {
                    match rule.action {
                        AppRuleAction::Pause => rule_pause = true,
                        AppRuleAction::KeepRunning => keep_running = true,
                        AppRuleAction::Mute => rule_mute = true,
                    }
                }
            }
        }

        if keep_running {
            for o in &mut occluded {
                *o = false;
            }
        }
        for (slot, occ) in self.slots.iter_mut().zip(occluded.into_iter()) {
            slot.occluded = occ;
        }
        self.app_rule_pause = rule_pause;
        let prev_rule_mute = self.app_rule_mute;
        self.app_rule_mute = rule_mute;
        if prev_rule_mute != rule_mute {
            let eff_mute = self.config.muted || rule_mute;
            for slot in &self.slots {
                if let Some(ref p) = slot.player {
                    p.set_mute(eff_mute);
                }
            }
        }
        if self.config.taskbar.enabled && self.config.taskbar.dynamic_maximized {
            let maximized_flags = if !self.config.pause_on_fullscreen && self.config.pause_on_maximized
            {
                self.slots.iter().map(|s| s.occluded).collect::<Vec<_>>()
            } else {
                evaluate_occlusion(&monitors, false, true)
            };
            self.taskbar.update_maximized(&monitors, &maximized_flags);
        }
        self.sync_pause_states();
    }

    fn schedule_lockscreen_sync(&self) {
        unsafe {
            let _ = SetTimer(self.control_hwnd, TIMER_LOCKSCREEN, 600, None);
        }
    }

    fn handle_mf_events(&mut self) {
        let mut newly_bound_while_paused = false;
        for slot in &mut self.slots {
            if let Some(ref mut p) = slot.player {
                let was_bound = p.is_video_bound();
                if let Err(code) = p.pump_events() {
                    self.last_error = Some(format!(
                        "Windows Media Foundation failed to decode video (error 0x{code:X})"
                    ));
                } else if !was_bound && p.is_video_bound() && slot.effective_paused {
                    newly_bound_while_paused = true;
                }
            }
        }
        if newly_bound_while_paused
            && !self.slots.is_empty()
            && self.slots.iter().all(|s| s.effective_paused)
        {
            unsafe {
                let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
            }
        }
    }

    fn apply_lockscreen_capture(&self) {
        let sync_lock = self.config.sync_lockscreen;
        let sync_desk = self.config.sync_desktop_wallpaper;
        if !sync_lock && !sync_desk {
            return;
        }
        let primary = self
            .slots
            .iter()
            .find(|s| s.info.is_primary)
            .or_else(|| self.slots.first());
        if let Some(slot) = primary {
            if let Some(ref path) = slot.video_path {
                if !config::is_web_wallpaper(path) {
                    extract_frame_and_apply_async(path.clone(), sync_lock, sync_desk);
                }
            }
        }
    }

    fn apply_wallpaper(&mut self, monitor_index: usize, path_str: String) -> IpcResponse {
        let raw_path = PathBuf::from(&path_str);
        let path = match config::validate_local_wallpaper_path(&raw_path) {
            Ok(p) => p,
            Err(e) => {
                return IpcResponse::Error { message: e };
            }
        };

        let save_idx = match self.config.monitor_layout {
            MonitorLayout::PerMonitor => monitor_index,
            MonitorLayout::Clone | MonitorLayout::Span => 0,
        };
        self.config.set_monitor_video(save_idx, path.clone());
        self.config.push_history(path.clone());
        if let Err(e) = self.config.save() {
            return IpcResponse::Error { message: e };
        }

        let base_pause = self.manual_paused
            || self.app_rule_pause
            || self.session_locked
            || (self.config.pause_on_battery && self.on_battery);
        let sync_lockscreen = self.config.sync_lockscreen;
        let sync_desktop = self.config.sync_desktop_wallpaper;
        let muted = self.config.muted || self.app_rule_mute;
        let volume = self.config.volume;
        let prefer_igpu = self.config.prefer_igpu;
        let web_fps_cap = self.config.web_fps_cap;
        let ctrl_raw = self.control_hwnd.0 as isize;
        let fallback_err = self
            .last_error
            .clone()
            .unwrap_or_else(|| "wallpaper player not initialized".to_string());

        let target_positions: Vec<usize> = match self.config.monitor_layout {
            MonitorLayout::Clone => (0..self.slots.len()).collect(),
            MonitorLayout::Span => {
                if self.slots.is_empty() {
                    Vec::new()
                } else {
                    vec![0]
                }
            }
            MonitorLayout::PerMonitor => self
                .slots
                .iter()
                .position(|s| s.info.index == monitor_index)
                .into_iter()
                .collect(),
        };
        if target_positions.is_empty() {
            return IpcResponse::Error {
                message: format!("monitor {monitor_index} not found"),
            };
        }

        let wants_web = config::is_web_wallpaper(&path);
        let mut last_err: Option<String> = None;
        let mut any_ok = false;

        for pos in target_positions {
            let slot = &mut self.slots[pos];
            let need_recreate = match slot.player {
                None => true,
                Some(ref p) => p.is_web() != wants_web,
            };
            if need_recreate {
                // Dropping the old player destroys WebView2 completely when switching back to video.
                slot.player = None;
                let created = if wants_web {
                    WallpaperPlayer::new_web(slot.host.hwnd.0 as isize, muted, volume, web_fps_cap)
                } else {
                    let wake = move || unsafe {
                        let _ = PostMessageW(
                            HWND(ctrl_raw as *mut _),
                            WM_APP_MF_EVENT,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    };
                    WallpaperPlayer::new_video(
                        slot.host.hwnd.0 as isize,
                        muted,
                        volume,
                        prefer_igpu,
                        wake,
                    )
                };
                match created {
                    Ok(p) => {
                        slot.player = Some(p);
                    }
                    Err(e) => {
                        last_err = Some(e);
                        continue;
                    }
                }
            }

            slot.video_path = Some(path.clone());
            if let Some(ref mut player) = slot.player {
                match player.load_file(&path) {
                    Ok(()) => {
                        slot.host.set_has_video(true);
                        let paused = base_pause || slot.occluded;
                        slot.effective_paused = paused;
                        player.set_paused(paused);
                        if (sync_lockscreen || sync_desktop) && slot.info.is_primary && !wants_web {
                            self.schedule_lockscreen_sync();
                        }
                        any_ok = true;
                    }
                    Err(e) => {
                        last_err = Some(e);
                    }
                }
            }
        }

        if any_ok {
            self.engine_ready = true;
            self.last_error = None;
            IpcResponse::Ok
        } else {
            let err = last_err.unwrap_or(fallback_err);
            self.last_error = Some(err.clone());
            IpcResponse::Error { message: err }
        }
    }

    fn set_paused(&mut self, paused: bool) {
        self.manual_paused = paused;
        if let Some(ref tray) = self.tray {
            tray.set_paused_checked(paused);
        }
        self.sync_pause_states();
    }

    fn set_mute(&mut self, muted: bool) {
        self.config.muted = muted;
        let _ = self.config.save();
        let volume = self.config.volume;
        let ctrl_raw = self.control_hwnd.0 as isize;
        for slot in &mut self.slots {
            // If unmuting a force-muted engine, recreate it with audio enabled.
            let need_recreate = slot
                .player
                .as_ref()
                .map_or(false, |p| p.needs_recreate_for_mute(muted));
            if need_recreate {
                slot.player = None;
                let wake = move || unsafe {
                    let _ = PostMessageW(
                        HWND(ctrl_raw as *mut _),
                        WM_APP_MF_EVENT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                };
                if let Ok(mut p) = WallpaperPlayer::new_video(
                    slot.host.hwnd.0 as isize,
                    false,
                    volume,
                    self.config.prefer_igpu,
                    wake,
                )
                {
                    if let Some(ref path) = slot.video_path {
                        if let Err(e) = p.load_file(path) {
                            self.last_error = Some(e);
                        }
                        p.set_paused(slot.effective_paused);
                    }
                    slot.player = Some(p);
                }
            } else if let Some(ref player) = slot.player {
                player.set_mute(muted);
            }
        }
        if let Some(ref tray) = self.tray {
            tray.set_muted_checked(muted);
        }
    }

    fn set_volume(&mut self, volume: u8) {
        let clamped = volume.min(100);
        if clamped == self.config.volume {
            return;
        }
        self.config.volume = clamped;
        let _ = self.config.save();
        for slot in &self.slots {
            if let Some(ref player) = slot.player {
                player.set_volume(clamped);
            }
        }
    }

    fn reload_config(&mut self) {
        self.config = Config::load();
        self.on_battery = is_on_battery();
        if let Some(ref tray) = self.tray {
            tray.set_muted_checked(self.config.muted);
            tray.set_edit_widgets_checked(self.config.widgets.edit_mode);
        }
        self.reload_widgets_only();
        self.reload_taskbar_only();
        self.rebuild_monitors();
        if self.config.schedule.mode == ScheduleMode::TimeOfDay {
            self.run_schedule_tick();
        }
    }

    fn reload_taskbar_only(&mut self) {
        let fresh = Config::load();
        self.config.taskbar = fresh.taskbar;
        self.taskbar.apply_config(&self.config.taskbar);
        self.arm_taskbar_timer();
        if self.config.taskbar.enabled && self.config.taskbar.dynamic_maximized {
            let monitors: Vec<MonitorInfo> = self.slots.iter().map(|s| s.info.clone()).collect();
            let maximized_flags = evaluate_occlusion(&monitors, false, true);
            self.taskbar.update_maximized(&monitors, &maximized_flags);
        }
    }

    fn arm_taskbar_timer(&self) {
        unsafe {
            let _ = KillTimer(self.control_hwnd, TIMER_TASKBAR);
            if self.taskbar.needs_guard_timer() {
                let _ = SetTimer(self.control_hwnd, TIMER_TASKBAR, 500, None);
            }
        }
    }

    fn reload_widgets_only(&mut self) {
        let fresh = Config::load();
        self.config.widgets = fresh.widgets;
        if let Some(ref tray) = self.tray {
            tray.set_edit_widgets_checked(self.config.widgets.edit_mode);
        }
        if let Some(ref mut w) = self.widgets {
            w.apply_config(&self.config.widgets);
        } else {
            let media_opt = self.media.clone();
            self.widgets = WidgetManager::new(
                self.control_hwnd,
                &self.config.widgets,
                move |cmd| {
                    if let Some(ref m) = media_opt {
                        m.send_command(cmd);
                    }
                },
            )
            .ok();
            if let (Some(ref m), Some(ref mut w)) = (&self.media, &mut self.widgets) {
                w.update_media(m.snapshot());
            }
        }
        self.arm_widget_timer();
    }

    fn sync_media_active(&self) {
        let all_paused = self.session_locked
            || (self.config.pause_on_battery && self.on_battery)
            || (!self.slots.is_empty() && self.slots.iter().all(|s| s.occluded));
        let want_active = self
            .widgets
            .as_ref()
            .map_or(false, |w| w.media_enabled())
            && !all_paused;
        let want_thumb = want_active
            && self
                .widgets
                .as_ref()
                .map_or(false, |w| w.media_wants_thumbnail());
        if let Some(ref m) = self.media {
            m.set_want_thumbnail(want_thumb);
            m.set_active(want_active);
        }
    }

    fn sync_audio_active(&self) {
        let all_paused = self.session_locked
            || (self.config.pause_on_battery && self.on_battery)
            || (!self.slots.is_empty() && self.slots.iter().all(|s| s.occluded));
        let want_active = self
            .widgets
            .as_ref()
            .map_or(false, |w| w.visualizer_enabled())
            && !all_paused;
        if let Some(ref a) = self.audio {
            a.set_active(want_active);
        }
    }

    fn set_widget_edit_mode(&mut self, enabled: bool) {
        self.save_widget_changes();
        self.config.widgets.edit_mode = enabled;
        let _ = self.config.save();
        if let Some(ref tray) = self.tray {
            tray.set_edit_widgets_checked(enabled);
        }
        if let Some(ref mut w) = self.widgets {
            w.apply_config(&self.config.widgets);
        }
        self.arm_widget_timer();
    }

    fn arm_widget_timer(&self) {
        unsafe {
            let _ = KillTimer(self.control_hwnd, TIMER_WIDGETS);
            if self.widgets.as_ref().map_or(false, |w| w.any_enabled()) {
                let _ = SetTimer(self.control_hwnd, TIMER_WIDGETS, 1000, None);
            }
        }
        self.sync_media_active();
        self.sync_audio_active();
    }

    fn save_widget_changes(&mut self) {
        if let Some(ref mut w) = self.widgets {
            if w.save_into(&mut self.config) {
                let _ = self.config.save();
            }
        }
    }

    fn status_response(&self) -> IpcResponse {
        let monitors = self
            .slots
            .iter()
            .map(|s| MonitorStatus {
                index: s.info.index,
                name: s.info.name.clone(),
                width: s.info.rect.width(),
                height: s.info.rect.height(),
                is_primary: s.info.is_primary,
                video_path: s.video_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                paused: s.effective_paused,
                occluded: s.occluded,
                engine: s.player.as_ref().map(|p| p.engine_name().to_string()),
            })
            .collect();

        IpcResponse::Status {
            monitors,
            manual_paused: self.manual_paused,
            muted: self.config.muted,
            volume: self.config.volume,
            engine_ready: self.engine_ready,
            last_error: self.last_error.clone(),
        }
    }

    fn request_quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        unsafe {
            PostQuitMessage(0);
        }
    }

    fn handle_ipc(&mut self) {
        let pending = {
            let Ok(mut q) = self.ipc_queue.lock() else {
                return;
            };
            std::mem::take(&mut *q)
        };

        for req in pending {
            let response = match req.command {
                IpcCommand::SetWallpaper {
                    monitor_index,
                    path,
                } => self.apply_wallpaper(monitor_index, path),
                IpcCommand::SetPaused { paused } => {
                    self.set_paused(paused);
                    IpcResponse::Ok
                }
                IpcCommand::SetMute { muted } => {
                    self.set_mute(muted);
                    IpcResponse::Ok
                }
                IpcCommand::SetVolume { volume } => {
                    self.set_volume(volume);
                    IpcResponse::Ok
                }
                IpcCommand::ReloadConfig => {
                    self.reload_config();
                    IpcResponse::Ok
                }
                IpcCommand::ReloadWidgets => {
                    self.reload_widgets_only();
                    IpcResponse::Ok
                }
                IpcCommand::ReloadTaskbar => {
                    self.reload_taskbar_only();
                    IpcResponse::Ok
                }
                IpcCommand::SetWidgetEditMode { enabled } => {
                    self.set_widget_edit_mode(enabled);
                    IpcResponse::Ok
                }
                IpcCommand::GetStatus => self.status_response(),
                IpcCommand::Shutdown => {
                    let _ = req.reply.send(IpcResponse::Ok);
                    self.request_quit();
                    continue;
                }
            };
            let _ = req.reply.send(response);
        }
    }

    fn handle_tray(&mut self) {
        let actions = match self.tray {
            Some(ref tray) => tray.drain_actions(),
            None => return,
        };
        for action in actions {
            match action {
                TrayAction::Open => {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = Command::new(exe).creation_flags(CREATE_NO_WINDOW).spawn();
                    }
                }
                TrayAction::TogglePause => {
                    let next = !self.manual_paused;
                    self.set_paused(next);
                }
                TrayAction::ToggleMute => {
                    let next = !self.config.muted;
                    self.set_mute(next);
                }
                TrayAction::ToggleWidgetEdit => {
                    let next = !self.config.widgets.edit_mode;
                    self.set_widget_edit_mode(next);
                }
                TrayAction::Reload => {
                    self.reload_config();
                }
                TrayAction::Quit => {
                    self.request_quit();
                }
            }
        }
    }
}

unsafe extern "system" fn control_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DaemonState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let state = &mut *ptr;
    if msg == state.taskbar_created_msg && state.taskbar_created_msg != 0 {
        state.rebuild_monitors();
        state.taskbar.invalidate_and_reapply();
        state.arm_taskbar_timer();
        if state.config.schedule.mode == ScheduleMode::TimeOfDay {
            state.run_schedule_tick();
        }
        return LRESULT(0);
    }

    match msg {
        WM_APP_IPC => {
            state.handle_ipc();
            LRESULT(0)
        }
        WM_APP_TRAY => {
            state.handle_tray();
            LRESULT(0)
        }
        WM_APP_MF_EVENT => {
            state.handle_mf_events();
            LRESULT(0)
        }
        WM_APP_WIDGET_SAVE => {
            state.save_widget_changes();
            LRESULT(0)
        }
        WM_APP_MEDIA_UPDATE => {
            if let (Some(ref m), Some(ref mut w)) = (&state.media, &mut state.widgets) {
                w.update_media(m.snapshot());
            }
            LRESULT(0)
        }
        WM_APP_AUDIO_FRAME => {
            if let (Some(ref a), Some(ref mut w)) = (&state.audio, &mut state.widgets) {
                w.update_spectrum(a.snapshot());
            }
            LRESULT(0)
        }
        WM_APP_EVAL_OCCLUSION => {
            if wparam.0 == 1 {
                let _ = SetTimer(hwnd, TIMER_OCCLUSION, 50, None);
            } else {
                let _ = KillTimer(hwnd, TIMER_OCCLUSION);
                state.run_occlusion_eval();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_OCCLUSION => {
                    let _ = KillTimer(hwnd, TIMER_OCCLUSION);
                    state.run_occlusion_eval();
                }
                TIMER_LOCKSCREEN => {
                    let _ = KillTimer(hwnd, TIMER_LOCKSCREEN);
                    state.apply_lockscreen_capture();
                }
                TIMER_SCHEDULE => {
                    state.run_schedule_tick();
                }
                TIMER_WIDGETS => {
                    let all_paused = state.session_locked
                        || (state.config.pause_on_battery && state.on_battery)
                        || (!state.slots.is_empty() && state.slots.iter().all(|s| s.occluded));
                    if let Some(ref mut w) = state.widgets {
                        w.tick(!all_paused);
                    }
                }
                TIMER_TASKBAR => {
                    state.taskbar.refresh_guard();
                }
                TIMER_RETRY_ATTACH => {
                    let _ = KillTimer(hwnd, TIMER_RETRY_ATTACH);
                    if state.attachment.is_none() {
                        state.rebuild_monitors();
                        if state.config.schedule.mode == ScheduleMode::TimeOfDay {
                            state.run_schedule_tick();
                        }
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE => {
            match wparam.0 as u32 {
                WTS_SESSION_LOCK => {
                    state.session_locked = true;
                    state.sync_pause_states();
                }
                WTS_SESSION_UNLOCK => {
                    state.session_locked = false;
                    state.sync_pause_states();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if wparam.0 as u32 == PBT_APMPOWERSTATUSCHANGE {
                state.on_battery = is_on_battery();
                state.sync_pause_states();
            }
            LRESULT(1)
        }
        WM_DISPLAYCHANGE => {
            state.rebuild_monitors();
            state.taskbar.invalidate_and_reapply();
            if state.config.schedule.mode == ScheduleMode::TimeOfDay {
                state.run_schedule_tick();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn create_control_window() -> Result<HWND, String> {
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(control_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: CONTROL_CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        // Hidden top-level WS_OVERLAPPED window (NOT HWND_MESSAGE) so broadcast
        // messages (WM_DISPLAYCHANGE, WM_POWERBROADCAST, TaskbarCreated) arrive.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CONTROL_CLASS_NAME,
            w!("OxideWallControl"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            HWND::default(),
            None,
            hinstance,
            None,
        )
        .map_err(|e| format!("failed to create control window: {e}"))?;
        Ok(hwnd)
    }
}

fn run_daemon() -> Result<(), String> {
    let mutex = unsafe { CreateMutexW(None, false, MUTEX_NAME) }
        .map_err(|e| format!("CreateMutexW failed: {e}"))?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(mutex);
        }
        return Ok(());
    }

    let control_hwnd = create_control_window()?;
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let config = Config::load();
    let ipc_queue: Arc<Mutex<Vec<IpcRequest>>> = Arc::new(Mutex::new(Vec::new()));

    let tray = TrayController::new(
        control_hwnd,
        false,
        config.muted,
        config.widgets.edit_mode,
    )
    .ok();

    let mut state = Box::new(DaemonState {
        control_hwnd,
        taskbar_created_msg,
        config,
        attachment: None,
        slots: Vec::new(),
        manual_paused: false,
        app_rule_pause: false,
        app_rule_mute: false,
        session_locked: false,
        on_battery: is_on_battery(),
        engine_ready: false,
        last_error: None,
        ipc_queue: Arc::clone(&ipc_queue),
        tray,
        media: None,
        audio: None,
        widgets: None,
        taskbar: TaskbarController::new(),
        quitting: false,
    });

    // Register GWLP_USERDATA BEFORE rebuild_monitors so early MF events are never dropped.
    let state_ptr: *mut DaemonState = &mut *state;
    unsafe {
        let _ = SetWindowLongPtrW(control_hwnd, GWLP_USERDATA, state_ptr as isize);
    }

    state.rebuild_monitors();
    let media_ctrl = Arc::new(MediaController::new(control_hwnd));
    let media_cb = Arc::clone(&media_ctrl);
    state.media = Some(media_ctrl);
    state.audio = Some(AudioController::new(control_hwnd));
    state.widgets = WidgetManager::new(control_hwnd, &state.config.widgets, move |cmd| {
        media_cb.send_command(cmd);
    })
    .ok();
    state.arm_widget_timer();
    state.taskbar.apply_config(&state.config.taskbar);
    state.arm_taskbar_timer();
    if state.config.taskbar.enabled && state.config.taskbar.dynamic_maximized {
        let monitors: Vec<MonitorInfo> = state.slots.iter().map(|s| s.info.clone()).collect();
        let maximized_flags = evaluate_occlusion(&monitors, false, true);
        state.taskbar.update_maximized(&monitors, &maximized_flags);
    }
    if state.config.schedule.mode == ScheduleMode::TimeOfDay {
        state.run_schedule_tick();
    }

    let watcher = OcclusionWatcher::new(control_hwnd);

    let hwnd_raw = control_hwnd.0 as isize;
    let mut pipe_server: PipeServerHandle = ipc::start_pipe_server(ipc_queue, move || unsafe {
        let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_APP_IPC, WPARAM(0), LPARAM(0));
    });

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Clean teardown in reverse dependency order.
    pipe_server.stop();
    drop(watcher);
    unsafe {
        let _ = SetWindowLongPtrW(control_hwnd, GWLP_USERDATA, 0);
    }
    state.tray.take();
    state.taskbar.restore_all();
    state.widgets.take();
    state.audio.take();
    state.media.take();
    let attachment = state.attachment.take();
    state.teardown_monitors();
    refresh_desktop(attachment.as_ref());

    unsafe {
        let _ = DestroyWindow(control_hwnd);
        let _ = CloseHandle(mutex);
    }

    Ok(())
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let arg = std::env::args().nth(1);
    match arg.as_deref() {
        Some("--daemon") => {
            if let Err(e) = run_daemon() {
                eprintln!("oxidewall daemon error: {e}");
                std::process::exit(1);
            }
        }
        Some("--status") => match ipc::send_command(&IpcCommand::GetStatus) {
            Ok(resp) => {
                if let Ok(json) = serde_json::to_string_pretty(&resp) {
                    println!("{json}");
                }
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        },
        Some("--quit") => match ipc::send_command(&IpcCommand::Shutdown) {
            Ok(resp) => {
                if let Ok(json) = serde_json::to_string(&resp) {
                    println!("{json}");
                }
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        },
        _ => {
            if let Err(e) = ui::run_ui() {
                eprintln!("oxidewall ui error: {e}");
                std::process::exit(1);
            }
        }
    }
}
