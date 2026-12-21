use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, PostMessageW,
    EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, GWL_EXSTYLE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    WM_APP, WS_EX_TOOLWINDOW,
};

use super::monitor::{MonitorInfo, MonitorRect};

pub const WM_APP_EVAL_OCCLUSION: u32 = WM_APP + 3;

const SHELL_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Windows.UI.Core.CoreWindow",
];

static WATCHER_CONTROL_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn is_shell_class(class_name: &str) -> bool {
    SHELL_CLASSES.contains(&class_name)
}

pub fn is_rect_covering_monitor(win: &MonitorRect, mon: &MonitorRect) -> bool {
    let mon_area = mon.area();
    if mon_area <= 0 {
        return false;
    }
    let inter = mon.intersection_area(win);
    inter * 100 >= mon_area * 95
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    let is_location_change = event == EVENT_OBJECT_LOCATIONCHANGE;
    if is_location_change && (id_object != 0 || id_child != 0 || hwnd.is_invalid()) {
        return;
    }

    let raw = WATCHER_CONTROL_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        let target = HWND(raw as *mut _);
        let _ = PostMessageW(
            target,
            WM_APP_EVAL_OCCLUSION,
            WPARAM(if is_location_change { 1 } else { 0 }),
            LPARAM(0),
        );
    }
}

pub struct OcclusionWatcher {
    control_hwnd: HWND,
    hooks: Vec<HWINEVENTHOOK>,
    wts_registered: bool,
}

impl OcclusionWatcher {
    pub fn new(control_hwnd: HWND) -> Self {
        WATCHER_CONTROL_HWND.store(control_hwnd.0 as isize, Ordering::SeqCst);

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let events = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        ];

        let mut hooks = Vec::with_capacity(events.len());
        unsafe {
            for (min_ev, max_ev) in events {
                let hook = SetWinEventHook(min_ev, max_ev, None, Some(win_event_proc), 0, 0, flags);
                if !hook.is_invalid() {
                    hooks.push(hook);
                }
            }
        }

        let wts_registered = unsafe {
            WTSRegisterSessionNotification(control_hwnd, NOTIFY_FOR_THIS_SESSION).is_ok()
        };

        Self {
            control_hwnd,
            hooks,
            wts_registered,
        }
    }
}

impl Drop for OcclusionWatcher {
    fn drop(&mut self) {
        WATCHER_CONTROL_HWND.store(0, Ordering::SeqCst);
        unsafe {
            for hook in self.hooks.drain(..) {
                let _ = UnhookWinEvent(hook);
            }
            if self.wts_registered && !self.control_hwnd.is_invalid() {
                let _ = WTSUnRegisterSessionNotification(self.control_hwnd);
            }
        }
    }
}

struct EvalState<'a> {
    monitors: &'a [MonitorInfo],
    occluded: Vec<bool>,
    own_pid: u32,
    pause_on_fullscreen: bool,
    pause_on_maximized: bool,
}

unsafe fn get_window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = GetClassNameW(hwnd, &mut buf);
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

unsafe fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let res = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut _,
        std::mem::size_of::<u32>() as u32,
    );
    res.is_ok() && cloaked != 0
}

unsafe fn window_bounds(hwnd: HWND) -> Option<MonitorRect> {
    let mut rect = RECT::default();
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut rect as *mut RECT as *mut _,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok()
    {
        return Some(MonitorRect::from_rect(rect));
    }

    if GetWindowRect(hwnd, &mut rect).is_ok() {
        return Some(MonitorRect::from_rect(rect));
    }
    None
}

unsafe extern "system" fn eval_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut EvalState<'_>);

    if state.occluded.iter().all(|&o| o) {
        return BOOL(0);
    }

    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }

    let mut pid = 0u32;
    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == state.own_pid {
        return BOOL(1);
    }

    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }

    if is_cloaked(hwnd) {
        return BOOL(1);
    }

    let class_name = get_window_class(hwnd);
    if is_shell_class(&class_name) {
        return BOOL(1);
    }

    let Some(bounds) = window_bounds(hwnd) else {
        return BOOL(1);
    };
    if bounds.width() == 0 || bounds.height() == 0 {
        return BOOL(1);
    }

    if state.pause_on_maximized && IsZoomed(hwnd).as_bool() {
        let mut best: Option<(usize, i64)> = None;
        for (i, mon) in state.monitors.iter().enumerate() {
            let area = mon.rect.intersection_area(&bounds);
            if area > 0 && best.map_or(true, |(_, ba)| area > ba) {
                best = Some((i, area));
            }
        }
        if let Some((idx, _)) = best {
            state.occluded[idx] = true;
        }
    }

    if state.pause_on_fullscreen {
        for (i, mon) in state.monitors.iter().enumerate() {
            if !state.occluded[i] && is_rect_covering_monitor(&bounds, &mon.rect) {
                state.occluded[i] = true;
            }
        }
    }

    BOOL(1)
}

pub fn evaluate_occlusion(
    monitors: &[MonitorInfo],
    pause_on_fullscreen: bool,
    pause_on_maximized: bool,
) -> Vec<bool> {
    if monitors.is_empty() || (!pause_on_fullscreen && !pause_on_maximized) {
        return vec![false; monitors.len()];
    }

    let mut state = EvalState {
        monitors,
        occluded: vec![false; monitors.len()],
        own_pid: unsafe { GetCurrentProcessId() },
        pause_on_fullscreen,
        pause_on_maximized,
    };

    unsafe {
        let _ = EnumWindows(
            Some(eval_window_proc),
            LPARAM(&mut state as *mut EvalState<'_> as isize),
        );
    }

    state.occluded
}

pub fn foreground_exe_name() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let base = full.rsplit(['\\', '/']).next().unwrap_or(&full);
        Some(base.to_ascii_lowercase())
    }
}

pub fn is_on_battery() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe {
        if GetSystemPowerStatus(&mut status).is_ok() {
            return status.ACLineStatus == 0;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occlusion_threshold_95_percent() {
        let mon = MonitorRect {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 1000,
        };
        let exact = mon;
        let cover_95 = MonitorRect {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 950,
        };
        let cover_94 = MonitorRect {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 940,
        };
        assert!(is_rect_covering_monitor(&exact, &mon));
        assert!(is_rect_covering_monitor(&cover_95, &mon));
        assert!(!is_rect_covering_monitor(&cover_94, &mon));
    }

    #[test]
    fn shell_class_filtering() {
        assert!(is_shell_class("Progman"));
        assert!(is_shell_class("WorkerW"));
        assert!(is_shell_class("Shell_TrayWnd"));
        assert!(is_shell_class("Shell_SecondaryTrayWnd"));
        assert!(is_shell_class("Windows.UI.Core.CoreWindow"));
        assert!(!is_shell_class("Chrome_WidgetWin_1"));
    }
}
