use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::OnceLock;

use windows::core::{w, s};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateRoundRectRgn, DeleteObject, InvalidateRect, MonitorFromWindow, RedrawWindow,
    SetWindowRgn, HMONITOR, MONITOR_DEFAULTTONEAREST, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME,
    RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetClassNameW, GetWindowRect, IsWindow,
};

use crate::config::{TaskbarAppearance, TaskbarConfig, TaskbarStyle};
use super::monitor::{MonitorInfo, MonitorRect};

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_DISABLED: u32 = 0;
const ACCENT_ENABLE_TRANSPARENTGRADIENT: u32 = 2;
const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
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
            accent_state: ACCENT_ENABLE_BLURBEHIND,
            accent_flags: ACCENT_FLAG_DRAW_ALL_BORDERS,
            gradient_color: pack_abgr(appearance.color, appearance.opacity),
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
        }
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
            if was_enabled || !self.trays.is_empty() {
                self.restore_all();
            }
            return;
        }

        if was_floating && !self.cfg.floating {
            self.clear_regions();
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
        if self.cfg.enabled {
            self.apply_all(true);
        }
    }

    pub fn restore_all(&mut self) {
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
        assert_eq!(blur.accent_state, ACCENT_ENABLE_BLURBEHIND);
        assert_eq!((blur.gradient_color >> 24) & 0xFF, 160);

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
