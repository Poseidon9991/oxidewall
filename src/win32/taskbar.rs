use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;

use windows::core::{s, w, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, DeleteObject, InvalidateRect, MonitorFromWindow, RedrawWindow,
    SetWindowRgn, HMONITOR, MONITOR_DEFAULTTONEAREST, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME,
    RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsWindow,
};

use crate::config::{TaskbarAppearance, TaskbarConfig, TaskbarStyle};
use super::monitor::{MonitorInfo, MonitorRect};

// Must match tap/src/lib.rs exactly.
const OXIDEWALL_TAP_CLSID: GUID = GUID::from_u128(0x6e4b_9d21_4c7a_4b8e_9f2a_3d1c_8e5b_7041);
const SHM_MAGIC: u32 = 0x4F58_5442;
const SHM_VERSION: u32 = 1;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct TaskbarShmState {
    magic: u32,
    version: u32,
    seq: u32,
    enabled: u32,
    shutdown: u32,
    dynamic_maximized: u32,
    desktop_style: u32, // 0=Default, 1=Clear, 2=Blur, 3=Acrylic, 4=Tinted
    desktop_abgr: u32,
    maximized_style: u32,
    maximized_abgr: u32,
    any_maximized: u32,
    monitor_count: u32,
    monitor_rects: [[i32; 4]; 8],
    monitor_max: [u32; 8],
}

type InitializeXamlDiagnosticsExFn = unsafe extern "system" fn(
    end_point_name: PCWSTR,
    pid: u32,
    wsz_dll_xaml_diagnostics: PCWSTR,
    wsz_tap_dll_name: PCWSTR,
    tap_clsid: GUID,
    wsz_initialization_data: PCWSTR,
) -> HRESULT;

fn style_code(style: TaskbarStyle) -> u32 {
    match style {
        TaskbarStyle::Default => 0,
        TaskbarStyle::Clear => 1,
        TaskbarStyle::Blur => 2,
        TaskbarStyle::Acrylic => 3,
        TaskbarStyle::Tinted => 4,
    }
}

fn find_tap_dll_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let direct = dir.join("oxidewall_tap.dll");
    if direct.is_file() {
        return Some(direct);
    }
    let dev = dir.join("..").join("..").join("tap").join("target").join("release").join("oxidewall_tap.dll");
    if dev.is_file() {
        return dev.canonicalize().ok().or(Some(dev));
    }
    None
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct TapHost {
    shm_handle: HANDLE,
    shm_view: MEMORY_MAPPED_VIEW_ADDRESS,
    event_handle: HANDLE,
    seq: u32,
    attached_pid: u32,
    attaching: Arc<AtomicBool>,
    ever_enabled: bool,
}

unsafe impl Send for TapHost {}

impl TapHost {
    fn new() -> Option<Self> {
        unsafe {
            let size = std::mem::size_of::<TaskbarShmState>() as u32;
            let shm_handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                size,
                w!("Local\\OxideWallTaskbarState"),
            )
            .ok()?;
            let shm_view = MapViewOfFile(shm_handle, FILE_MAP_ALL_ACCESS, 0, 0, size as usize);
            if shm_view.Value.is_null() {
                let _ = CloseHandle(shm_handle);
                return None;
            }
            let event_handle =
                CreateEventW(None, false, false, w!("Local\\OxideWallTaskbarEvent")).ok()?;
            let init = TaskbarShmState {
                magic: SHM_MAGIC,
                version: SHM_VERSION,
                seq: 0,
                enabled: 0,
                shutdown: 0,
                dynamic_maximized: 0,
                desktop_style: 0,
                desktop_abgr: 0,
                maximized_style: 0,
                maximized_abgr: 0,
                any_maximized: 0,
                monitor_count: 0,
                monitor_rects: [[0; 4]; 8],
                monitor_max: [0; 8],
            };
            ptr::write_volatile(shm_view.Value as *mut TaskbarShmState, init);
            Some(Self {
                shm_handle,
                shm_view,
                event_handle,
                seq: 0,
                attached_pid: 0,
                attaching: Arc::new(AtomicBool::new(false)),
                ever_enabled: false,
            })
        }
    }

    fn publish(
        &mut self,
        cfg: &TaskbarConfig,
        monitors: &[(MonitorRect, bool)],
        any_max: bool,
        shutdown: bool,
    ) {
        self.seq = self.seq.wrapping_add(1);
        let mut monitor_rects = [[0i32; 4]; 8];
        let mut monitor_max = [0u32; 8];
        let count = monitors.len().min(8);
        for (i, (r, m)) in monitors.iter().take(count).enumerate() {
            monitor_rects[i] = [r.left, r.top, r.right, r.bottom];
            monitor_max[i] = if *m { 1 } else { 0 };
        }
        let d_abgr = pack_abgr(cfg.desktop.color, cfg.desktop.opacity);
        let m_abgr = pack_abgr(cfg.maximized.color, cfg.maximized.opacity);
        let state = TaskbarShmState {
            magic: SHM_MAGIC,
            version: SHM_VERSION,
            seq: self.seq,
            enabled: if cfg.enabled && !shutdown { 1 } else { 0 },
            shutdown: if shutdown { 1 } else { 0 },
            dynamic_maximized: if cfg.dynamic_maximized { 1 } else { 0 },
            desktop_style: style_code(cfg.desktop.style),
            desktop_abgr: d_abgr,
            maximized_style: style_code(cfg.maximized.style),
            maximized_abgr: m_abgr,
            any_maximized: if any_max { 1 } else { 0 },
            monitor_count: count as u32,
            monitor_rects,
            monitor_max,
        };
        unsafe {
            ptr::write_volatile(self.shm_view.Value as *mut TaskbarShmState, state);
            let _ = SetEvent(self.event_handle);
        }
        if cfg.enabled && !shutdown {
            self.ever_enabled = true;
        }
    }

    fn ensure_attached(&mut self) {
        let primary = unsafe { FindWindowW(w!("Shell_TrayWnd"), None).unwrap_or_default() };
        if primary.is_invalid() {
            return;
        }
        let mut pid = 0u32;
        unsafe {
            let _ = GetWindowThreadProcessId(primary, Some(&mut pid));
        }
        if pid == 0 || pid == self.attached_pid || self.attaching.load(Ordering::Relaxed) {
            return;
        }
        let Some(dll_path) = find_tap_dll_path() else {
            return;
        };
        let dll_str = dll_path.to_string_lossy().to_string();
        // Strip extended-length prefix if canonicalized.
        let clean = dll_str.strip_prefix(r"\\?\").unwrap_or(&dll_str).to_string();

        self.attached_pid = pid;
        self.attaching.store(true, Ordering::Relaxed);
        let attaching = Arc::clone(&self.attaching);
        thread::spawn(move || {
            let hr = unsafe { inject_xaml_tap(pid, &clean) };
            let _ = hr;
            attaching.store(false, Ordering::Relaxed);
        });
    }

    fn reset_attachment(&mut self) {
        self.attached_pid = 0;
    }

    fn shutdown_and_wait(&mut self, cfg: &TaskbarConfig) {
        if self.ever_enabled || self.attached_pid != 0 {
            self.publish(cfg, &[], false, true);
            thread::sleep(std::time::Duration::from_millis(120));
            self.attached_pid = 0;
        }
    }
}

impl Drop for TapHost {
    fn drop(&mut self) {
        unsafe {
            if !self.shm_view.Value.is_null() {
                let _ = UnmapViewOfFile(self.shm_view);
            }
            if !self.shm_handle.is_invalid() {
                let _ = CloseHandle(self.shm_handle);
            }
            if !self.event_handle.is_invalid() {
                let _ = CloseHandle(self.event_handle);
            }
        }
    }
}

unsafe fn inject_xaml_tap(pid: u32, dll_path: &str) -> HRESULT {
    let Ok(xaml) = LoadLibraryW(w!("Windows.UI.Xaml.dll")) else {
        return HRESULT(-1);
    };
    let Some(proc) = GetProcAddress(xaml, s!("InitializeXamlDiagnosticsEx")) else {
        return HRESULT(-2);
    };
    let init_fn: InitializeXamlDiagnosticsExFn = std::mem::transmute(proc);
    let dll_w = to_wide_null(dll_path);
    let empty_w = to_wide_null("");

    let mut last_hr = HRESULT(-3);
    for idx in 1..=6 {
        let ep = to_wide_null(&format!("VisualDiagConnection{idx}"));
        let hr = init_fn(
            PCWSTR(ep.as_ptr()),
            pid,
            PCWSTR::null(),
            PCWSTR(dll_w.as_ptr()),
            OXIDEWALL_TAP_CLSID,
            PCWSTR(empty_w.as_ptr()),
        );
        last_hr = hr;
        if hr.is_ok() {
            return hr;
        }
        // Only retry on endpoint-already-in-use (ERROR_ALREADY_EXISTS / E_FAIL).
        if hr.0 as u32 != 0x8007_00B7 && hr.0 as u32 != 0x8000_4005 {
            break;
        }
    }
    last_hr
}

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_DISABLED: u32 = 0;
const ACCENT_ENABLE_TRANSPARENTGRADIENT: u32 = 2;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
const ACCENT_FLAG_DRAW_ALL_BORDERS: u32 = 2;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32, // 0xAABBGGRR
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;

fn set_composition_fn() -> Option<SetWindowCompositionAttributeFn> {
    static FN_PTR: OnceLock<Option<SetWindowCompositionAttributeFn>> = OnceLock::new();
    *FN_PTR.get_or_init(|| unsafe {
        let user32 = GetModuleHandleW(w!("user32.dll")).ok()?;
        let proc = GetProcAddress(user32, s!("SetWindowCompositionAttribute"))?;
        Some(std::mem::transmute::<_, SetWindowCompositionAttributeFn>(proc))
    })
}

pub fn pack_abgr(rgb: [u8; 3], alpha: u8) -> u32 {
    ((alpha as u32) << 24) | ((rgb[2] as u32) << 16) | ((rgb[1] as u32) << 8) | (rgb[0] as u32)
}

fn accent_policy_for(appearance: TaskbarAppearance) -> AccentPolicy {
    match appearance.style {
        TaskbarStyle::Default => AccentPolicy {
            accent_state: ACCENT_DISABLED,
            accent_flags: 0,
            gradient_color: 0,
            animation_id: 0,
        },
        TaskbarStyle::Clear => AccentPolicy {
            accent_state: ACCENT_ENABLE_TRANSPARENTGRADIENT,
            accent_flags: ACCENT_FLAG_DRAW_ALL_BORDERS,
            gradient_color: 0x0000_0000,
            animation_id: 0,
        },
        TaskbarStyle::Blur => AccentPolicy {
            // Win11 26H2 renders legacy ACCENT_ENABLE_BLURBEHIND dark; soft acrylic gives real frosted blur.
            accent_state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
            accent_flags: ACCENT_FLAG_DRAW_ALL_BORDERS,
            gradient_color: pack_abgr(appearance.color, appearance.opacity.clamp(1, 140)),
            animation_id: 0,
        },
        TaskbarStyle::Acrylic => AccentPolicy {
            // Win11 quirk: acrylic with alpha == 0 can turn solid or fail; clamp to >= 1.
            accent_state: ACCENT_ENABLE_ACRYLICBLURBEHIND,
            accent_flags: ACCENT_FLAG_DRAW_ALL_BORDERS,
            gradient_color: pack_abgr(appearance.color, appearance.opacity.max(1)),
            animation_id: 0,
        },
        TaskbarStyle::Tinted => AccentPolicy {
            accent_state: ACCENT_ENABLE_TRANSPARENTGRADIENT,
            accent_flags: ACCENT_FLAG_DRAW_ALL_BORDERS,
            gradient_color: pack_abgr(appearance.color, appearance.opacity),
            animation_id: 0,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RegionKey {
    w: i32,
    h: i32,
    mx: i32,
    my: i32,
    r: i32,
}

fn compute_floating_region(
    w: i32,
    h: i32,
    corner_radius: u16,
    margin_x: u16,
    margin_y: u16,
) -> Option<RegionKey> {
    if w <= 16 || h <= 8 {
        return None;
    }
    let max_mx = (w / 3).max(0);
    let max_my = (h / 4).max(0);
    let mx = (margin_x as i32).clamp(0, max_mx);
    let my = (margin_y as i32).clamp(0, max_my);
    let inner_h = (h - 2 * my).max(1);
    let inner_w = (w - 2 * mx).max(1);
    let max_r = (inner_h / 2).min(inner_w / 2);
    let r = (corner_radius as i32).clamp(0, max_r);
    Some(RegionKey { w, h, mx, my, r })
}

struct TrayState {
    has_accent: bool,
    last_region: Option<RegionKey>,
}

pub struct TaskbarController {
    cfg: TaskbarConfig,
    /// Per-HWND state tracking so we only update regions when geometry changes and restore cleanly.
    trays: HashMap<isize, TrayState>,
    maximized_monitors: Vec<(MonitorRect, bool)>,
    any_maximized_fallback: bool,
    tap: Option<TapHost>,
}

impl Default for TaskbarController {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskbarController {
    pub fn new() -> Self {
        Self {
            cfg: TaskbarConfig::default(),
            trays: HashMap::new(),
            maximized_monitors: Vec::new(),
            any_maximized_fallback: false,
            tap: None,
        }
    }

    fn ensure_tap(&mut self) -> Option<&mut TapHost> {
        if self.tap.is_none() {
            self.tap = TapHost::new();
        }
        self.tap.as_mut()
    }

    fn wants_tap(&self) -> bool {
        self.cfg.enabled
            && (self.cfg.desktop.style != TaskbarStyle::Default
                || (self.cfg.dynamic_maximized
                    && self.cfg.maximized.style != TaskbarStyle::Default))
    }

    pub fn needs_guard_timer(&self) -> bool {
        self.cfg.enabled
            && (self.cfg.desktop.style != TaskbarStyle::Default
                || (self.cfg.dynamic_maximized
                    && self.cfg.maximized.style != TaskbarStyle::Default)
                || self.cfg.floating)
    }

    pub fn apply_config(&mut self, cfg: &TaskbarConfig) {
        let was_enabled = self.cfg.enabled;
        let was_floating = self.cfg.floating;
        self.cfg = cfg.clone();

        if !self.cfg.enabled {
            if let Some(ref mut tap) = self.tap {
                tap.publish(&self.cfg, &[], false, false);
            }
            if was_enabled || !self.trays.is_empty() {
                self.restore_all();
            }
            return;
        }

        if was_floating && !self.cfg.floating {
            self.clear_regions();
        }
        if self.wants_tap() {
            let cfg_clone = self.cfg.clone();
            let mons = self.maximized_monitors.clone();
            let any_max = self.any_maximized_fallback;
            if let Some(tap) = self.ensure_tap() {
                tap.publish(&cfg_clone, &mons, any_max, false);
                tap.ensure_attached();
            }
        } else if let Some(ref mut tap) = self.tap {
            tap.publish(&self.cfg, &self.maximized_monitors, self.any_maximized_fallback, false);
        }
        self.apply_all(false);
    }

    pub fn update_maximized(&mut self, monitors: &[MonitorInfo], maximized: &[bool]) {
        let changed = self.maximized_monitors.len() != monitors.len()
            || self
                .maximized_monitors
                .iter()
                .zip(monitors.iter().zip(maximized.iter()))
                .any(|((mr, prev_m), (mi, &cur_m))| *mr != mi.rect || *prev_m != cur_m);

        self.maximized_monitors = monitors
            .iter()
            .zip(maximized.iter())
            .map(|(m, &is_max)| (m.rect, is_max))
            .collect();
        self.any_maximized_fallback = maximized.iter().any(|&m| m);

        if self.cfg.enabled && (changed || self.cfg.dynamic_maximized) {
            if let Some(ref mut tap) = self.tap {
                tap.publish(&self.cfg, &self.maximized_monitors, self.any_maximized_fallback, false);
            }
            // Only force region check when dimensions change; always reapply composition on state change.
            self.apply_all(false);
        }
    }

    pub fn refresh_guard(&mut self) {
        if self.cfg.enabled {
            // Explorer on Win11 occasionally resets composition on focus/Start changes.
            self.apply_all(false);
        }
    }

    pub fn invalidate_and_reapply(&mut self) {
        self.trays.clear();
        if let Some(ref mut tap) = self.tap {
            tap.reset_attachment();
        }
        if self.cfg.enabled {
            if self.wants_tap() {
                let cfg_clone = self.cfg.clone();
                let mons = self.maximized_monitors.clone();
                let any_max = self.any_maximized_fallback;
                if let Some(tap) = self.ensure_tap() {
                    tap.publish(&cfg_clone, &mons, any_max, false);
                    tap.ensure_attached();
                }
            }
            self.apply_all(true);
        }
    }

    pub fn restore_all(&mut self) {
        if let Some(ref mut tap) = self.tap {
            let mut off = self.cfg.clone();
            off.enabled = false;
            tap.publish(&off, &[], false, false);
        }
        let hwnds = self.collect_target_hwnds();
        for hwnd in hwnds {
            let key = hwnd.0 as isize;
            let state = self.trays.get(&key);
            let clear_rgn = state.map_or(false, |s| s.last_region.is_some());
            let clear_acc = state.map_or(false, |s| s.has_accent);

            if clear_rgn {
                unsafe {
                    let _ = SetWindowRgn(hwnd, None, true);
                }
            }
            if clear_acc {
                let default_pol = accent_policy_for(TaskbarAppearance {
                    style: TaskbarStyle::Default,
                    color: [0, 0, 0],
                    opacity: 0,
                });
                apply_accent_policy(hwnd, default_pol);
                unsafe {
                    let _ = InvalidateRect(hwnd, None, true);
                    let _ = RedrawWindow(
                        hwnd,
                        None,
                        None,
                        RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW,
                    );
                }
            }
        }
        self.trays.clear();
    }

    fn clear_regions(&mut self) {
        for (&raw, state) in &mut self.trays {
            if state.last_region.take().is_some() {
                let hwnd = HWND(raw as *mut _);
                if unsafe { IsWindow(hwnd).as_bool() } {
                    unsafe {
                        let _ = SetWindowRgn(hwnd, None, true);
                    }
                }
            }
        }
    }

    fn is_monitor_maximized(&self, hwnd: HWND) -> bool {
        if !self.cfg.dynamic_maximized {
            return false;
        }
        let hmon: HMONITOR = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if hmon.is_invalid() {
            return self.any_maximized_fallback;
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect).is_ok() } {
            let tb = MonitorRect::from_rect(rect);
            let mut best: Option<(i64, bool)> = None;
            for (mr, is_max) in &self.maximized_monitors {
                let area = mr.intersection_area(&tb);
                if area > 0 && best.map_or(true, |(ba, _)| area > ba) {
                    best = Some((area, *is_max));
                }
            }
            if let Some((_, is_max)) = best {
                return is_max;
            }
        }
        self.any_maximized_fallback
    }

    fn collect_target_hwnds(&self) -> Vec<HWND> {
        let mut out = enumerate_taskbar_windows();
        for &raw in self.trays.keys() {
            let h = HWND(raw as *mut _);
            if unsafe { IsWindow(h).as_bool() } && !out.contains(&h) {
                out.push(h);
            }
        }
        out
    }

    fn apply_all(&mut self, force_region: bool) {
        let hwnds = enumerate_taskbar_windows();
        // Prune dead HWNDs (e.g. disconnected monitor or Explorer restart).
        self.trays
            .retain(|&raw, _| unsafe { IsWindow(HWND(raw as *mut _)).as_bool() });

        for hwnd in hwnds {
            let use_max = self.is_monitor_maximized(hwnd);
            let appearance = if use_max {
                self.cfg.maximized
            } else {
                self.cfg.desktop
            };
            let policy = accent_policy_for(appearance);
            let wants_accent = appearance.style != TaskbarStyle::Default;
            let raw = hwnd.0 as isize;
            let entry = self.trays.entry(raw).or_insert(TrayState {
                has_accent: false,
                last_region: None,
            });

            if wants_accent || entry.has_accent {
                apply_accent_policy(hwnd, policy);
                entry.has_accent = wants_accent;
            }

            if self.cfg.floating {
                let mut rect = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut rect).is_ok() } {
                    let w = rect.right - rect.left;
                    let h = rect.bottom - rect.top;
                    if let Some(rk) = compute_floating_region(
                        w,
                        h,
                        self.cfg.corner_radius,
                        self.cfg.margin_x,
                        self.cfg.margin_y,
                    ) {
                        if force_region || entry.last_region != Some(rk) {
                            unsafe {
                                let rgn = CreateRoundRectRgn(
                                    rk.mx,
                                    rk.my,
                                    rk.w - rk.mx + 1,
                                    rk.h - rk.my + 1,
                                    rk.r * 2,
                                    rk.r * 2,
                                );
                                if !rgn.is_invalid() {
                                    // On success Windows owns the HRGN; only delete on failure.
                                    if SetWindowRgn(hwnd, rgn, true) == 0 {
                                        let _ = DeleteObject(rgn);
                                    } else {
                                        entry.last_region = Some(rk);
                                    }
                                }
                            }
                        }
                    }
                }
            } else if entry.last_region.take().is_some() {
                unsafe {
                    let _ = SetWindowRgn(hwnd, None, true);
                }
            }
        }
    }
}

impl Drop for TaskbarController {
    fn drop(&mut self) {
        if let Some(ref mut tap) = self.tap {
            tap.shutdown_and_wait(&self.cfg);
        }
        if !self.trays.is_empty() {
            self.restore_all();
        }
    }
}

fn apply_accent_policy(hwnd: HWND, mut policy: AccentPolicy) {
    let Some(func) = set_composition_fn() else {
        return;
    };
    let mut data = WindowCompositionAttribData {
        attrib: WCA_ACCENT_POLICY,
        pv_data: &mut policy as *mut AccentPolicy as *mut c_void,
        cb_data: std::mem::size_of::<AccentPolicy>(),
    };
    unsafe {
        let _ = func(hwnd, &mut data);
    }
}

unsafe extern "system" fn enum_secondary_trays(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = &mut *(lparam.0 as *mut Vec<HWND>);
    let mut buf = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut buf);
    if len > 0 {
        let cls = String::from_utf16_lossy(&buf[..len as usize]);
        if cls == "Shell_SecondaryTrayWnd" && !out.contains(&hwnd) {
            out.push(hwnd);
        }
    }
    BOOL(1)
}

pub fn enumerate_taskbar_windows() -> Vec<HWND> {
    let mut out = Vec::new();
    unsafe {
        if let Ok(primary) = FindWindowW(w!("Shell_TrayWnd"), None) {
            if !primary.is_invalid() {
                out.push(primary);
            }
        }
        let _ = EnumWindows(
            Some(enum_secondary_trays),
            LPARAM(&mut out as *mut Vec<HWND> as isize),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_abgr_orders_channels_correctly() {
        assert_eq!(pack_abgr([0x11, 0x22, 0x33], 0xAA), 0xAA33_2211);
        assert_eq!(pack_abgr([0, 0, 0], 0), 0);
        assert_eq!(pack_abgr([255, 128, 64], 255), 0xFF40_80FF);
    }

    #[test]
    fn accent_policy_maps_all_styles_safely() {
        let def = accent_policy_for(TaskbarAppearance {
            style: TaskbarStyle::Default,
            color: [10, 20, 30],
            opacity: 200,
        });
        assert_eq!(def.accent_state, ACCENT_DISABLED);
        assert_eq!(def.gradient_color, 0);

        let clr = accent_policy_for(TaskbarAppearance {
            style: TaskbarStyle::Clear,
            color: [255, 255, 255],
            opacity: 255,
        });
        assert_eq!(clr.accent_state, ACCENT_ENABLE_TRANSPARENTGRADIENT);
        assert_eq!(clr.gradient_color, 0);

        let acr_zero = accent_policy_for(TaskbarAppearance {
            style: TaskbarStyle::Acrylic,
            color: [10, 20, 30],
            opacity: 0,
        });
        assert_eq!(acr_zero.accent_state, ACCENT_ENABLE_ACRYLICBLURBEHIND);
        assert_eq!((acr_zero.gradient_color >> 24) & 0xFF, 1);

        let blur = accent_policy_for(TaskbarAppearance {
            style: TaskbarStyle::Blur,
            color: [10, 20, 30],
            opacity: 160,
        });
        assert_eq!(blur.accent_state, ACCENT_ENABLE_ACRYLICBLURBEHIND);
        assert_eq!((blur.gradient_color >> 24) & 0xFF, 140);

        let tinted = accent_policy_for(TaskbarAppearance {
            style: TaskbarStyle::Tinted,
            color: [12, 34, 56],
            opacity: 180,
        });
        assert_eq!(tinted.accent_state, ACCENT_ENABLE_TRANSPARENTGRADIENT);
        assert_eq!(tinted.gradient_color, pack_abgr([12, 34, 56], 180));
    }

    #[test]
    fn floating_region_clamps_margins_and_radius() {
        let rk = compute_floating_region(1920, 48, 32, 100, 12).expect("valid region");
        assert_eq!(rk.mx, 100);
        assert_eq!(rk.my, 12);
        // inner_h = 24 -> max_r = 12
        assert_eq!(rk.r, 12);

        let huge = compute_floating_region(300, 40, 99, 999, 99).expect("valid clamped");
        assert_eq!(huge.mx, 100);
        assert_eq!(huge.my, 10);
        assert_eq!(huge.r, 10);

        assert!(compute_floating_region(0, 48, 12, 4, 2).is_none());
    }

    #[test]
    fn taskbar_config_roundtrip_and_clamp() {
        let mut cfg = TaskbarConfig::default();
        assert!(!cfg.enabled);
        cfg.enabled = true;
        cfg.floating = true;
        cfg.corner_radius = 18;
        cfg.margin_x = 24;
        cfg.margin_y = 6;
        cfg.desktop = TaskbarAppearance {
            style: TaskbarStyle::Clear,
            color: [10, 20, 30],
            opacity: 90,
        };
        cfg.maximized = TaskbarAppearance {
            style: TaskbarStyle::Tinted,
            color: [22, 24, 30],
            opacity: 230,
        };
        let toml_str = toml::to_string(&cfg).expect("serialize taskbar cfg");
        let parsed: TaskbarConfig = toml::from_str(&toml_str).expect("deserialize taskbar cfg");
        assert_eq!(parsed, cfg);
    }
}
