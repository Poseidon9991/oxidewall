use windows::Win32::Foundation::{BOOL, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, MONITORINFOF_PRIMARY, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl MonitorRect {
    pub fn from_rect(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }

    pub fn width(&self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(&self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn area(&self) -> i64 {
        (self.width() as i64) * (self.height() as i64)
    }

    pub fn intersection_area(&self, other: &MonitorRect) -> i64 {
        let left = self.left.max(other.left);
        let top = self.top.max(other.top);
        let right = self.right.min(other.right);
        let bottom = self.bottom.min(other.bottom);
        let w = (right - left).max(0) as i64;
        let h = (bottom - top).max(0) as i64;
        w * h
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    pub index: usize,
    pub hmonitor: isize,
    pub name: String,
    pub rect: MonitorRect,
    pub work_rect: MonitorRect,
    pub is_primary: bool,
}

pub fn get_virtual_screen_origin() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        )
    }
}

pub fn virtual_to_parent_rect(mon: &MonitorRect, virt_x: i32, virt_y: i32) -> (i32, i32, i32, i32) {
    (
        mon.left - virt_x,
        mon.top - virt_y,
        mon.width(),
        mon.height(),
    )
}

unsafe extern "system" fn enum_monitor_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _lprect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let monitors = &mut *(lparam.0 as *mut Vec<MonitorInfo>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;

    if GetMonitorInfoW(hmonitor, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        let name_end = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let name = String::from_utf16_lossy(&info.szDevice[..name_end]);
        let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;

        monitors.push(MonitorInfo {
            index: 0,
            hmonitor: hmonitor.0 as isize,
            name,
            rect: MonitorRect::from_rect(info.monitorInfo.rcMonitor),
            work_rect: MonitorRect::from_rect(info.monitorInfo.rcWork),
            is_primary,
        });
    }

    BOOL(1)
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut monitors: Vec<MonitorInfo> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_monitor_proc),
            LPARAM(&mut monitors as *mut Vec<MonitorInfo> as isize),
        );
    }

    // Deterministic order: primary first, then left-to-right, top-to-bottom.
    monitors.sort_by_key(|m| (!m.is_primary, m.rect.left, m.rect.top));
    for (idx, m) in monitors.iter_mut().enumerate() {
        m.index = idx;
    }

    monitors
}

pub fn spanning_monitor(monitors: &[MonitorInfo]) -> Option<MonitorInfo> {
    let first = monitors.first()?;
    let mut left = first.rect.left;
    let mut top = first.rect.top;
    let mut right = first.rect.right;
    let mut bottom = first.rect.bottom;
    for m in monitors.iter().skip(1) {
        left = left.min(m.rect.left);
        top = top.min(m.rect.top);
        right = right.max(m.rect.right);
        bottom = bottom.max(m.rect.bottom);
    }
    let rect = MonitorRect {
        left,
        top,
        right,
        bottom,
    };
    Some(MonitorInfo {
        index: 0,
        hmonitor: first.hmonitor,
        name: format!("Span ({} displays)", monitors.len()),
        rect,
        work_rect: rect,
        is_primary: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_to_parent_handles_negative_origins() {
        let left_mon = MonitorRect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let primary = MonitorRect {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };

        assert_eq!(
            virtual_to_parent_rect(&left_mon, -1920, 0),
            (0, 0, 1920, 1080)
        );
        assert_eq!(
            virtual_to_parent_rect(&primary, -1920, 0),
            (1920, 0, 2560, 1440)
        );
    }

    #[test]
    fn intersection_area_computes_overlap() {
        let mon = MonitorRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let win = MonitorRect {
            left: -10,
            top: -10,
            right: 1930,
            bottom: 1090,
        };
        assert_eq!(mon.intersection_area(&win), 1920 * 1080);

        let partial = MonitorRect {
            left: 960,
            top: 0,
            right: 2500,
            bottom: 540,
        };
        assert_eq!(mon.intersection_area(&partial), 960 * 540);
    }

    #[test]
    fn enumerate_monitors_smoke() {
        let mons = enumerate_monitors();
        assert!(!mons.is_empty(), "expected at least one display monitor");
        assert!(mons[0].rect.width() > 0 && mons[0].rect.height() > 0);
        let span = spanning_monitor(&mons).expect("span monitor");
        assert!(span.rect.width() >= mons[0].rect.width());
    }
}
