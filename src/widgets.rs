use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Instant;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, FILETIME, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
    CreateFontIndirectW, CreateFontW, CreatePen, CreatePolygonRgn, CreateRoundRectRgn,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GdiFlush,
    GetObjectW, GetTextFaceW, InvalidateRect, LineTo, MoveToEx, Polygon, RoundRect, SelectObject,
    SetBkColor, SetBkMode, SetDIBitsToDevice, SetTextCharacterExtra, SetTextColor, SetWindowRgn,
    ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
    FF_SWISS, FW_BOLD, FW_LIGHT, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ, LOGFONTW,
    OPAQUE, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT, WINDING,
};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GetClientRect, GetParent, GetWindowLongPtrW, GetWindowLongW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, MoveWindow, PostMessageW, RegisterClassExW,
    SendMessageW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
    SetWindowTextW, ShowWindow, UpdateLayeredWindow, GWLP_USERDATA, GWLP_WNDPROC, GWL_EXSTYLE,
    HMENU, HTCAPTION, HTCLIENT, HWND_BOTTOM, LWA_ALPHA, MA_ACTIVATE, MA_NOACTIVATE, MSGFLT_ALLOW,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE,
    SW_SHOWNOACTIVATE, ULW_ALPHA, WINDOWPOS, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CHAR, WM_COMMAND,
    WM_CTLCOLOREDIT, WM_DROPFILES, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MOUSEACTIVATE, WM_MOVING, WM_NCHITTEST, WM_PAINT, WM_SETFONT, WM_WINDOWPOSCHANGING,
    WNDCLASSEXW, WNDPROC, WS_BORDER, WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::audio::{AudioSpectrum, NUM_SPECTRUM_BARS};
use crate::config::{
    dock_label_from_path, Config, DockOrientation, DockShortcut, TodoItem, VisualizerColors,
    VisualizerMode, WidgetFont, WidgetStyle, WidgetsConfig, MAX_DOCK_ITEMS, MAX_NOTE_CHARS,
    MAX_TODO_ITEMS,
};
use crate::media::{progress_fraction, MediaCommand, MediaSnapshot};
use crate::telemetry::{
    decode_photo_wic, extract_shell_icon_pbgra, format_rate_compact, launch_shortcut, DecodedPhoto,
    GpuSampler, NetworkSampler,
};

pub const WM_APP_WIDGET_SAVE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 5;
const WM_APP_TODO_ENTER: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 8;
const VK_RETURN: usize = 0x0D;
const MB_ICONINFORMATION: u32 = 0x0000_0040;

static ORIG_TODO_EDIT_PROC: AtomicIsize = AtomicIsize::new(0);

#[link(name = "user32")]
extern "system" {
    fn MessageBeep(u_type: u32) -> i32;
}

unsafe extern "system" fn todo_edit_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_KEYDOWN && wparam.0 == VK_RETURN {
        if let Ok(parent) = GetParent(hwnd) {
            if !parent.is_invalid() {
                let _ = PostMessageW(parent, WM_APP_TODO_ENTER, WPARAM(0), LPARAM(0));
            }
        }
        return LRESULT(0);
    }
    if msg == WM_CHAR && wparam.0 == VK_RETURN {
        return LRESULT(0);
    }
    let orig = ORIG_TODO_EDIT_PROC.load(Ordering::Relaxed);
    if orig != 0 {
        let f: WNDPROC = Some(std::mem::transmute(orig));
        CallWindowProcW(f, hwnd, msg, wparam, lparam)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

unsafe fn subclass_todo_edit(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    let prev = SetWindowLongPtrW(
        hwnd,
        GWLP_WNDPROC,
        todo_edit_wnd_proc as *const () as usize as isize,
    );
    if prev != 0 {
        let _ = ORIG_TODO_EDIT_PROC.compare_exchange(
            0,
            prev,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }
}

const WIDGET_CLASS_NAME: PCWSTR = w!("OxideWallWidgetWindow");
const EDIT_NOTE_ID: usize = 1001;
const EDIT_TODO_ID: usize = 1002;
const EDIT_STANDALONE_NOTE_ID: usize = 1003;
const EDIT_STANDALONE_TODO_ID: usize = 1004;
const EN_CHANGE: u32 = 0x0300;
const EN_KILLFOCUS: u32 = 0x0200;
const ES_AUTOHSCROLL: u32 = 0x0080;
const ES_AUTOVSCROLL: u32 = 0x0040;
const ES_MULTILINE: u32 = 0x0004;
const ES_WANTRETURN: u32 = 0x1000;
const GRID_SIZE: i32 = 16;

const MAX_VISIBLE_TODOS: usize = 5;
const DRIVE_FIXED: u32 = 3;
const MAX_DISPLAY_DRIVES: usize = 4;

#[derive(Clone, Debug, PartialEq)]
struct DriveStat {
    letter: char,
    used_gb: f32,
    total_gb: f32,
    free_gb: f32,
    pct: u32,
}

fn sample_fixed_drives() -> Vec<DriveStat> {
    let mut out = Vec::new();
    unsafe {
        let mask = GetLogicalDrives();
        for i in 0..26u32 {
            if (mask & (1 << i)) == 0 {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            let root = format!("{letter}:\\");
            let root_w = to_wide(&root);
            if GetDriveTypeW(PCWSTR(root_w.as_ptr())) != DRIVE_FIXED {
                continue;
            }
            let mut free_avail = 0u64;
            let mut total_bytes = 0u64;
            let mut total_free = 0u64;
            if GetDiskFreeSpaceExW(
                PCWSTR(root_w.as_ptr()),
                Some(&mut free_avail),
                Some(&mut total_bytes),
                Some(&mut total_free),
            )
            .is_ok()
                && total_bytes > 0
            {
                let used = total_bytes.saturating_sub(total_free);
                let total_gb = total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                let free_gb = total_free as f64 / (1024.0 * 1024.0 * 1024.0);
                let used_gb = used as f64 / (1024.0 * 1024.0 * 1024.0);
                let pct = ((used as f64 * 100.0) / total_bytes as f64)
                    .round()
                    .clamp(0.0, 100.0) as u32;
                out.push(DriveStat {
                    letter,
                    used_gb: used_gb as f32,
                    total_gb: total_gb as f32,
                    free_gb: free_gb as f32,
                    pct,
                });
                if out.len() >= MAX_DISPLAY_DRIVES {
                    break;
                }
            }
        }
    }
    out
}

fn format_drive_size(used_gb: f32, total_gb: f32) -> String {
    if total_gb >= 1000.0 {
        format!("{:.1}/{:.1}T", used_gb / 1024.0, total_gb / 1024.0)
    } else {
        format!("{used_gb:.0}/{total_gb:.0}G")
    }
}

fn format_gb_short(gb: f32) -> String {
    if gb >= 1000.0 {
        format!("{:.1}T", gb / 1024.0)
    } else {
        format!("{gb:.0}G")
    }
}

fn format_ascii_bar(pct: u32, width: usize) -> String {
    let filled = ((pct.min(100) as f32 / 100.0) * width as f32).round() as usize;
    let mut s = String::with_capacity(width * 3 + 2);
    s.push('[');
    for i in 0..width {
        if i < filled {
            s.push('#');
        } else {
            s.push('.');
        }
    }
    s.push(']');
    s
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

impl Rgb {
    const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
    const fn to_colorref(self) -> COLORREF {
        COLORREF((self.r as u32) | ((self.g as u32) << 8) | ((self.b as u32) << 16))
    }
    fn mix(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        Rgb {
            r: (self.r as f32 + (other.r as f32 - self.r as f32) * t).round() as u8,
            g: (self.g as f32 + (other.g as f32 - self.g as f32) * t).round() as u8,
            b: (self.b as f32 + (other.b as f32 - self.b as f32) * t).round() as u8,
        }
    }
    fn shift_hue_cool(self) -> Rgb {
        Rgb {
            r: (self.r as f32 * 0.65) as u8,
            g: self.g.saturating_add(((255 - self.g) as f32 * 0.30) as u8),
            b: self.b.saturating_add(((255 - self.b) as f32 * 0.45) as u8),
        }
    }
    fn luminance(self) -> f32 {
        0.299 * self.r as f32 + 0.587 * self.g as f32 + 0.114 * self.b as f32
    }
}

#[derive(Clone, Copy)]
struct Palette {
    bg: Rgb,
    bg2: Rgb,
    surface: Rgb,
    input: Rgb,
    border: Rgb,
    accent: Rgb,
    accent2: Rgb,
    accent3: Rgb,
    done: Rgb,
    track: Rgb,
    text: Rgb,
    text_sec: Rgb,
    text_muted: Rgb,
    frameless: bool,
    scanlines: bool,
    chamfer: bool,
    brackets: bool,
    segmented: bool,
    gradient_bg: bool,
    robik: bool,
    neon: bool,
    mond: bool,
    retro: bool,
    minimal: bool,
    sakura: bool,
    manga: bool,
    mecha: bool,
    ghibli: bool,
    vapor: bool,
    summer: bool,
    minecraft: bool,
    y2k: bool,
    pop: bool,
    lofi: bool,
    nordic: bool,
}

fn pal_base() -> Palette {
    Palette {
        bg: Rgb::new(17, 19, 24),
        bg2: Rgb::new(17, 19, 24),
        surface: Rgb::new(27, 31, 39),
        input: Rgb::new(22, 25, 32),
        border: Rgb::new(48, 56, 70),
        accent: Rgb::new(232, 106, 31),
        accent2: Rgb::new(56, 189, 248),
        accent3: Rgb::new(245, 158, 11),
        done: Rgb::new(74, 222, 128),
        track: Rgb::new(52, 60, 76),
        text: Rgb::new(236, 239, 244),
        text_sec: Rgb::new(154, 164, 178),
        text_muted: Rgb::new(108, 118, 134),
        frameless: false,
        scanlines: false,
        chamfer: false,
        brackets: false,
        segmented: false,
        gradient_bg: false,
        robik: false,
        neon: false,
        mond: false,
        retro: false,
        minimal: false,
        sakura: false,
        manga: false,
        mecha: false,
        ghibli: false,
        vapor: false,
        summer: false,
        minecraft: false,
        y2k: false,
        pop: false,
        lofi: false,
        nordic: false,
    }
}

fn palette_for(style: WidgetStyle, custom_accent: Option<[u8; 3]>) -> Palette {
    let mut pal = match style {
        WidgetStyle::Obsidian => pal_base(),
        WidgetStyle::Mond => Palette {
            bg: Rgb::new(14, 16, 22),
            bg2: Rgb::new(14, 16, 22),
            surface: Rgb::new(28, 32, 42),
            input: Rgb::new(20, 23, 30),
            border: Rgb::new(210, 218, 230),
            accent: Rgb::new(248, 250, 252),
            accent2: Rgb::new(203, 213, 225),
            accent3: Rgb::new(148, 163, 184),
            done: Rgb::new(134, 239, 172),
            track: Rgb::new(255, 255, 255),
            text: Rgb::new(250, 252, 255),
            text_sec: Rgb::new(220, 226, 236),
            text_muted: Rgb::new(168, 178, 194),
            frameless: true,
            mond: true,
            ..pal_base()
        },
        WidgetStyle::Robik => Palette {
            bg: Rgb::new(22, 17, 26),
            bg2: Rgb::new(16, 13, 20),
            surface: Rgb::new(36, 26, 38),
            input: Rgb::new(28, 20, 30),
            border: Rgb::new(92, 56, 52),
            accent: Rgb::new(255, 107, 43),
            accent2: Rgb::new(255, 168, 52),
            accent3: Rgb::new(255, 62, 108),
            done: Rgb::new(110, 231, 183),
            track: Rgb::new(64, 46, 54),
            text: Rgb::new(255, 246, 238),
            text_sec: Rgb::new(226, 196, 180),
            text_muted: Rgb::new(158, 126, 118),
            gradient_bg: true,
            robik: true,
            ..pal_base()
        },
        WidgetStyle::Minimal => Palette {
            bg: Rgb::new(14, 16, 22),
            bg2: Rgb::new(14, 16, 22),
            surface: Rgb::new(26, 30, 40),
            input: Rgb::new(20, 23, 30),
            border: Rgb::new(200, 208, 220),
            accent: Rgb::new(196, 181, 253),
            accent2: Rgb::new(147, 197, 253),
            accent3: Rgb::new(248, 250, 252),
            done: Rgb::new(134, 239, 172),
            track: Rgb::new(220, 228, 240),
            text: Rgb::new(250, 251, 254),
            text_sec: Rgb::new(212, 220, 234),
            text_muted: Rgb::new(156, 166, 182),
            frameless: true,
            minimal: true,
            ..pal_base()
        },
        WidgetStyle::Cyber => Palette {
            bg: Rgb::new(7, 12, 20),
            bg2: Rgb::new(7, 12, 20),
            surface: Rgb::new(15, 24, 38),
            input: Rgb::new(11, 17, 28),
            border: Rgb::new(0, 178, 210),
            accent: Rgb::new(0, 229, 255),
            accent2: Rgb::new(255, 42, 133),
            accent3: Rgb::new(124, 58, 237),
            done: Rgb::new(0, 245, 160),
            track: Rgb::new(22, 40, 58),
            text: Rgb::new(228, 248, 255),
            text_sec: Rgb::new(122, 208, 232),
            text_muted: Rgb::new(72, 124, 150),
            scanlines: true,
            chamfer: true,
            brackets: true,
            segmented: true,
            ..pal_base()
        },
        WidgetStyle::Retro => Palette {
            bg: Rgb::new(18, 13, 9),
            bg2: Rgb::new(18, 13, 9),
            surface: Rgb::new(32, 22, 14),
            input: Rgb::new(24, 17, 11),
            border: Rgb::new(166, 98, 22),
            accent: Rgb::new(255, 176, 0),
            accent2: Rgb::new(255, 112, 42),
            accent3: Rgb::new(255, 214, 122),
            done: Rgb::new(152, 235, 92),
            track: Rgb::new(62, 40, 20),
            text: Rgb::new(255, 216, 128),
            text_sec: Rgb::new(224, 152, 56),
            text_muted: Rgb::new(148, 100, 44),
            scanlines: true,
            segmented: true,
            retro: true,
            ..pal_base()
        },
        WidgetStyle::Neon => Palette {
            bg: Rgb::new(19, 11, 38),
            bg2: Rgb::new(10, 22, 42),
            surface: Rgb::new(28, 20, 56),
            input: Rgb::new(16, 14, 34),
            border: Rgb::new(139, 92, 246),
            accent: Rgb::new(168, 85, 247),
            accent2: Rgb::new(34, 211, 238),
            accent3: Rgb::new(244, 114, 182),
            done: Rgb::new(52, 211, 153),
            track: Rgb::new(42, 34, 72),
            text: Rgb::new(244, 240, 255),
            text_sec: Rgb::new(188, 178, 226),
            text_muted: Rgb::new(124, 114, 168),
            gradient_bg: true,
            neon: true,
            ..pal_base()
        },
        WidgetStyle::Sakura => Palette {
            bg: Rgb::new(44, 24, 38),
            bg2: Rgb::new(26, 15, 26),
            surface: Rgb::new(62, 34, 52),
            input: Rgb::new(38, 20, 33),
            border: Rgb::new(244, 162, 184),
            accent: Rgb::new(255, 148, 180),
            accent2: Rgb::new(255, 210, 222),
            accent3: Rgb::new(225, 76, 118),
            done: Rgb::new(134, 239, 172),
            track: Rgb::new(82, 46, 68),
            text: Rgb::new(255, 245, 248),
            text_sec: Rgb::new(240, 198, 212),
            text_muted: Rgb::new(186, 134, 154),
            gradient_bg: true,
            sakura: true,
            ..pal_base()
        },
        WidgetStyle::Manga => Palette {
            bg: Rgb::new(250, 246, 238),
            bg2: Rgb::new(242, 236, 224),
            surface: Rgb::new(236, 230, 216),
            input: Rgb::new(255, 253, 248),
            border: Rgb::new(18, 18, 22),
            accent: Rgb::new(220, 38, 54),
            accent2: Rgb::new(24, 24, 30),
            accent3: Rgb::new(245, 158, 11),
            done: Rgb::new(22, 163, 74),
            track: Rgb::new(208, 200, 186),
            text: Rgb::new(16, 16, 20),
            text_sec: Rgb::new(62, 60, 68),
            text_muted: Rgb::new(112, 108, 116),
            manga: true,
            ..pal_base()
        },
        WidgetStyle::Mecha => Palette {
            bg: Rgb::new(16, 18, 22),
            bg2: Rgb::new(11, 13, 16),
            surface: Rgb::new(28, 32, 38),
            input: Rgb::new(20, 23, 28),
            border: Rgb::new(255, 118, 20),
            accent: Rgb::new(255, 118, 20),
            accent2: Rgb::new(163, 230, 53),
            accent3: Rgb::new(250, 204, 21),
            done: Rgb::new(163, 230, 53),
            track: Rgb::new(42, 46, 54),
            text: Rgb::new(244, 246, 240),
            text_sec: Rgb::new(194, 202, 188),
            text_muted: Rgb::new(124, 132, 120),
            chamfer: true,
            segmented: true,
            mecha: true,
            ..pal_base()
        },
        WidgetStyle::Ghibli => Palette {
            bg: Rgb::new(24, 42, 36),
            bg2: Rgb::new(16, 30, 27),
            surface: Rgb::new(36, 58, 49),
            input: Rgb::new(22, 38, 32),
            border: Rgb::new(212, 178, 108),
            accent: Rgb::new(238, 190, 96),
            accent2: Rgb::new(134, 199, 156),
            accent3: Rgb::new(244, 162, 130),
            done: Rgb::new(134, 218, 156),
            track: Rgb::new(50, 74, 62),
            text: Rgb::new(251, 242, 223),
            text_sec: Rgb::new(214, 212, 186),
            text_muted: Rgb::new(152, 162, 140),
            gradient_bg: true,
            ghibli: true,
            ..pal_base()
        },
        WidgetStyle::Vapor => Palette {
            bg: Rgb::new(30, 14, 58),
            bg2: Rgb::new(72, 18, 78),
            surface: Rgb::new(48, 22, 76),
            input: Rgb::new(26, 12, 48),
            border: Rgb::new(255, 110, 199),
            accent: Rgb::new(255, 110, 199),
            accent2: Rgb::new(1, 205, 254),
            accent3: Rgb::new(255, 214, 102),
            done: Rgb::new(5, 255, 161),
            track: Rgb::new(68, 34, 96),
            text: Rgb::new(255, 248, 255),
            text_sec: Rgb::new(220, 204, 248),
            text_muted: Rgb::new(160, 134, 204),
            gradient_bg: true,
            vapor: true,
            ..pal_base()
        },
        WidgetStyle::Summer => Palette {
            bg: Rgb::new(16, 56, 70),
            bg2: Rgb::new(44, 34, 52),
            surface: Rgb::new(24, 72, 86),
            input: Rgb::new(14, 42, 54),
            border: Rgb::new(255, 196, 86),
            accent: Rgb::new(255, 114, 92),
            accent2: Rgb::new(45, 212, 191),
            accent3: Rgb::new(255, 209, 102),
            done: Rgb::new(74, 222, 160),
            track: Rgb::new(34, 82, 96),
            text: Rgb::new(255, 250, 240),
            text_sec: Rgb::new(212, 236, 232),
            text_muted: Rgb::new(138, 184, 188),
            gradient_bg: true,
            summer: true,
            ..pal_base()
        },
        WidgetStyle::Minecraft => Palette {
            bg: Rgb::new(38, 36, 34),
            bg2: Rgb::new(26, 23, 21),
            surface: Rgb::new(58, 54, 50),
            input: Rgb::new(24, 22, 20),
            border: Rgb::new(92, 178, 56),
            accent: Rgb::new(128, 255, 32),
            accent2: Rgb::new(74, 237, 217),
            accent3: Rgb::new(252, 219, 5),
            done: Rgb::new(128, 255, 32),
            track: Rgb::new(24, 28, 22),
            text: Rgb::new(244, 246, 242),
            text_sec: Rgb::new(196, 204, 192),
            text_muted: Rgb::new(132, 140, 128),
            segmented: true,
            minecraft: true,
            ..pal_base()
        },
        WidgetStyle::Y2K => Palette {
            bg: Rgb::new(24, 34, 52),
            bg2: Rgb::new(13, 20, 34),
            surface: Rgb::new(36, 50, 76),
            input: Rgb::new(16, 24, 40),
            border: Rgb::new(184, 206, 238),
            accent: Rgb::new(56, 189, 248),
            accent2: Rgb::new(163, 255, 18),
            accent3: Rgb::new(226, 236, 255),
            done: Rgb::new(163, 255, 18),
            track: Rgb::new(40, 56, 84),
            text: Rgb::new(244, 249, 255),
            text_sec: Rgb::new(192, 214, 240),
            text_muted: Rgb::new(128, 152, 184),
            gradient_bg: true,
            y2k: true,
            ..pal_base()
        },
        WidgetStyle::Pop => Palette {
            bg: Rgb::new(255, 249, 214),
            bg2: Rgb::new(255, 244, 194),
            surface: Rgb::new(255, 255, 255),
            input: Rgb::new(255, 253, 242),
            border: Rgb::new(14, 14, 18),
            accent: Rgb::new(255, 46, 147),
            accent2: Rgb::new(37, 99, 235),
            accent3: Rgb::new(0, 194, 255),
            done: Rgb::new(16, 185, 129),
            track: Rgb::new(236, 224, 168),
            text: Rgb::new(14, 14, 18),
            text_sec: Rgb::new(48, 46, 58),
            text_muted: Rgb::new(102, 96, 112),
            pop: true,
            ..pal_base()
        },
        WidgetStyle::LoFi => Palette {
            bg: Rgb::new(27, 24, 48),
            bg2: Rgb::new(18, 16, 34),
            surface: Rgb::new(40, 35, 68),
            input: Rgb::new(22, 20, 40),
            border: Rgb::new(245, 185, 113),
            accent: Rgb::new(245, 185, 113),
            accent2: Rgb::new(184, 156, 255),
            accent3: Rgb::new(232, 140, 165),
            done: Rgb::new(134, 224, 178),
            track: Rgb::new(54, 48, 86),
            text: Rgb::new(248, 242, 232),
            text_sec: Rgb::new(206, 196, 224),
            text_muted: Rgb::new(144, 134, 172),
            gradient_bg: true,
            lofi: true,
            ..pal_base()
        },
        WidgetStyle::Nordic => Palette {
            bg: Rgb::new(46, 52, 64),
            bg2: Rgb::new(36, 41, 51),
            surface: Rgb::new(59, 66, 82),
            input: Rgb::new(38, 43, 54),
            border: Rgb::new(136, 192, 208),
            accent: Rgb::new(136, 192, 208),
            accent2: Rgb::new(163, 190, 140),
            accent3: Rgb::new(129, 161, 193),
            done: Rgb::new(163, 190, 140),
            track: Rgb::new(67, 76, 94),
            text: Rgb::new(236, 239, 244),
            text_sec: Rgb::new(216, 222, 233),
            text_muted: Rgb::new(148, 160, 180),
            gradient_bg: true,
            nordic: true,
            ..pal_base()
        },
    };

    if let Some([r, g, b]) = custom_accent {
        let a = Rgb::new(r, g, b);
        pal.accent = a;
        if pal.robik {
            // Keep Robik background neutral obsidian so any custom accent looks crisp.
            pal.bg = Rgb::new(19, 19, 24);
            pal.bg2 = Rgb::new(13, 14, 18);
            pal.surface = Rgb::new(28, 30, 38);
            pal.input = Rgb::new(22, 24, 30);
            pal.track = Rgb::new(46, 50, 62);
            pal.text = Rgb::new(244, 246, 250);
            pal.text_sec = Rgb::new(180, 188, 202);
            pal.text_muted = Rgb::new(118, 126, 142);
            pal.border = a.mix(Rgb::new(58, 62, 76), 0.55);
            pal.accent2 = a.shift_hue_cool();
            pal.accent3 = a.mix(Rgb::new(255, 255, 255), 0.18);
        } else if pal.neon || pal.y2k || pal.summer || pal.lofi || pal.nordic {
            pal.accent2 = a.shift_hue_cool();
            pal.border = a;
        } else if pal.sakura || pal.ghibli {
            pal.border = a.mix(pal.text, 0.25);
        } else if pal.cyber_like() {
            pal.border = a;
        }
    }
    pal
}

impl Palette {
    fn cyber_like(self) -> bool {
        self.chamfer || self.retro
    }
    fn is_light(self) -> bool {
        self.manga || self.pop
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WidgetKind {
    Clock,
    SysMon,
    Media,
    Desk,
    Visualizer,
    Note,
    Todo,
    Pomodoro,
    Network,
    Gpu,
    Dock,
    Photo,
}

impl WidgetKind {
    fn idx(self) -> usize {
        match self {
            WidgetKind::Clock => 0,
            WidgetKind::SysMon => 1,
            WidgetKind::Media => 2,
            WidgetKind::Desk => 3,
            WidgetKind::Visualizer => 4,
            WidgetKind::Note => 5,
            WidgetKind::Todo => 6,
            WidgetKind::Pomodoro => 7,
            WidgetKind::Network => 8,
            WidgetKind::Gpu => 9,
            WidgetKind::Dock => 10,
            WidgetKind::Photo => 11,
        }
    }
    fn is_layered_dib(self) -> bool {
        matches!(
            self,
            WidgetKind::Clock
                | WidgetKind::SysMon
                | WidgetKind::Media
                | WidgetKind::Visualizer
                | WidgetKind::Pomodoro
                | WidgetKind::Network
                | WidgetKind::Gpu
                | WidgetKind::Dock
                | WidgetKind::Photo
        )
    }
}

pub fn preview_size_for_dock(
    slot: usize,
    style: WidgetStyle,
    vis_mode: VisualizerMode,
    dock_count: usize,
    dock_orientation: DockOrientation,
) -> (i32, i32) {
    let kind = match slot {
        0 => WidgetKind::Clock,
        1 => WidgetKind::SysMon,
        2 => WidgetKind::Media,
        3 => WidgetKind::Visualizer,
        4 => WidgetKind::Desk,
        5 => WidgetKind::Note,
        6 => WidgetKind::Todo,
        7 => WidgetKind::Pomodoro,
        8 => WidgetKind::Network,
        9 => WidgetKind::Gpu,
        10 => WidgetKind::Dock,
        _ => WidgetKind::Photo,
    };
    base_size_for_state(kind, style, vis_mode, 2, dock_count, dock_orientation)
}

fn base_size_for_drives(
    kind: WidgetKind,
    style: WidgetStyle,
    vis_mode: VisualizerMode,
    drive_count: usize,
) -> (i32, i32) {
    match kind {
        WidgetKind::Visualizer => {
            if vis_mode.is_round() {
                (196, 196)
            } else {
                (336, 112)
            }
        }
        WidgetKind::SysMon => {
            let n = drive_count.min(MAX_DISPLAY_DRIVES) as i32;
            match style {
                WidgetStyle::Obsidian => (276, 128 + if n > 0 { 16 + n * 27 } else { 0 }),
                WidgetStyle::Mond => {
                    let rows = if n > 0 { (n + 1) / 2 } else { 0 };
                    (288, 102 + if rows > 0 { 18 + rows * 24 } else { 0 })
                }
                WidgetStyle::Robik => (if n >= 3 { 320 } else { 296 }, 152),
                WidgetStyle::Minimal => (284, 42 + (2 + n) * 26),
                WidgetStyle::Cyber => (288, 42 + (2 + n) * 28),
                WidgetStyle::Retro => (292, 54 + (2 + n) * 22),
                WidgetStyle::Neon => (304, 150),
                WidgetStyle::Sakura => (296, 176),
                WidgetStyle::Manga => (302, 102 + n * 28),
                WidgetStyle::Mecha => (306, 182),
                WidgetStyle::Ghibli => (298, 168),
                WidgetStyle::Vapor => (306, 182),
                WidgetStyle::Summer => (304, 178),
                WidgetStyle::Minecraft => (308, 178),
                WidgetStyle::Y2K => (312, 168),
                WidgetStyle::Pop => (308, 186),
                WidgetStyle::LoFi => (302, 54 + (2 + n) * 28),
                WidgetStyle::Nordic => (296, 160),
            }
        }
        _ => base_size(kind, style),
    }
}

fn base_size_for_state(
    kind: WidgetKind,
    style: WidgetStyle,
    vis_mode: VisualizerMode,
    drive_count: usize,
    dock_count: usize,
    dock_orientation: DockOrientation,
) -> (i32, i32) {
    if kind == WidgetKind::Dock {
        let n = dock_count.max(1) as i32;
        return match dock_orientation {
            DockOrientation::Horizontal => {
                if dock_count == 0 {
                    (296, 68)
                } else {
                    (28 + n * 68 + (n - 1) * 6, 72)
                }
            }
            DockOrientation::Vertical => {
                if dock_count == 0 {
                    (92, 168)
                } else {
                    (82, 24 + n * 62 + (n - 1) * 6)
                }
            }
        };
    }
    base_size_for_drives(kind, style, vis_mode, drive_count)
}

fn base_size_for(kind: WidgetKind, style: WidgetStyle, vis_mode: VisualizerMode) -> (i32, i32) {
    base_size_for_drives(kind, style, vis_mode, 2)
}

fn base_size(kind: WidgetKind, style: WidgetStyle) -> (i32, i32) {
    match kind {
        WidgetKind::Clock => match style {
            WidgetStyle::Mond => (320, 128),
            WidgetStyle::Robik => (296, 122),
            WidgetStyle::Minimal => (296, 96),
            WidgetStyle::Cyber => (280, 114),
            WidgetStyle::Retro => (282, 116),
            WidgetStyle::Neon => (286, 126),
            WidgetStyle::Obsidian => (256, 104),
            WidgetStyle::Sakura => (292, 120),
            WidgetStyle::Manga => (304, 126),
            WidgetStyle::Mecha => (296, 118),
            WidgetStyle::Ghibli => (290, 122),
            WidgetStyle::Vapor => (298, 124),
            WidgetStyle::Summer => (310, 124),
            WidgetStyle::Minecraft => (308, 120),
            WidgetStyle::Y2K => (314, 122),
            WidgetStyle::Pop => (312, 128),
            WidgetStyle::LoFi => (300, 118),
            WidgetStyle::Nordic => (294, 116),
        },
        WidgetKind::SysMon => base_size_for_drives(kind, style, VisualizerMode::Bars, 2),
        WidgetKind::Media => match style {
            WidgetStyle::Mond => (368, 116),
            WidgetStyle::Robik => (348, 120),
            WidgetStyle::Minimal => (356, 98),
            WidgetStyle::Cyber => (382, 118),
            WidgetStyle::Retro => (352, 122),
            WidgetStyle::Neon => (372, 118),
            WidgetStyle::Obsidian => (348, 108),
            WidgetStyle::Sakura => (378, 120),
            WidgetStyle::Manga => (380, 124),
            WidgetStyle::Mecha => (380, 120),
            WidgetStyle::Ghibli => (374, 120),
            WidgetStyle::Vapor => (380, 122),
            WidgetStyle::Summer => (384, 122),
            WidgetStyle::Minecraft => (382, 122),
            WidgetStyle::Y2K => (386, 120),
            WidgetStyle::Pop => (386, 124),
            WidgetStyle::LoFi => (376, 120),
            WidgetStyle::Nordic => (368, 116),
        },
        WidgetKind::Visualizer => (336, 112),
        WidgetKind::Desk => (300, 264),
        WidgetKind::Note => (276, 196),
        WidgetKind::Todo => (284, 240),
        WidgetKind::Pomodoro => match style {
            WidgetStyle::Mond => (268, 178),
            WidgetStyle::Minimal => (264, 158),
            WidgetStyle::Robik => (280, 172),
            WidgetStyle::Cyber => (280, 182),
            WidgetStyle::Retro => (276, 182),
            WidgetStyle::Neon => (280, 184),
            WidgetStyle::Obsidian => (264, 192),
            WidgetStyle::Sakura => (284, 184),
            WidgetStyle::Manga => (288, 188),
            WidgetStyle::Mecha => (292, 186),
            WidgetStyle::Ghibli => (282, 186),
            WidgetStyle::Vapor => (288, 188),
            WidgetStyle::Summer => (288, 186),
            WidgetStyle::Minecraft => (290, 188),
            WidgetStyle::Y2K => (286, 184),
            WidgetStyle::Pop => (292, 190),
            WidgetStyle::LoFi => (282, 186),
            WidgetStyle::Nordic => (276, 184),
        },
        WidgetKind::Network => (284, 118),
        WidgetKind::Gpu => (292, 128),
        WidgetKind::Dock => (316, 72),
        WidgetKind::Photo => (228, 286),
    }
}

#[derive(Clone, Copy)]
struct RectHit {
    rect: RECT,
    action: DeskAction,
}

#[derive(Clone, Copy)]
enum DeskAction {
    SwitchTab(u8),
    ToggleTodo(usize),
    DeleteTodo(usize),
    AddTodo,
    PomodoroStartPause,
    PomodoroReset,
    PomodoroMode(bool),
}

#[derive(Clone, Copy)]
struct MediaHit {
    rect: RECT,
    cmd: MediaCommand,
}

struct PomodoroState {
    running: bool,
    is_break: bool,
    remaining_secs: u32,
    last_tick: Option<Instant>,
    done_banner: Option<&'static str>,
}

struct CpuPrev {
    idle: u64,
    total: u64,
}

struct Fonts {
    hero: HFONT,
    num_xl: HFONT,
    time_lg: HFONT,
    time_lg_light: HFONT,
    time_md: HFONT,
    num_sm: HFONT,
    title: HFONT,
    body: HFONT,
    small: HFONT,
    badge: HFONT,
}

struct FontSlot {
    key: (WidgetStyle, Option<WidgetFont>, u32), // (style, font_override, rounded_eff_scale_pct)
    fonts: Fonts,
}

#[derive(Clone)]
struct DockHit {
    rect: RECT,
    path: std::path::PathBuf,
}

struct PhotoCache {
    path: std::path::PathBuf,
    max_w: u32,
    max_h: u32,
    photo: Option<DecodedPhoto>,
}

struct WidgetShared {
    control_hwnd: HWND,
    dpi_scale: f32,
    cfg: WidgetsConfig,
    dirty_config: bool,
    desk_brush: HBRUSH,
    applied_desk_style: WidgetStyle,
    applied_desk_font: Option<WidgetFont>,
    applied_note_style: WidgetStyle,
    applied_note_font: Option<WidgetFont>,
    applied_todo_style: WidgetStyle,
    applied_todo_font: Option<WidgetFont>,
    font_slots: [Option<FontSlot>; 12],
    cpu_prev: Option<CpuPrev>,
    cpu_pct: u32,
    ram_pct: u32,
    ram_used_gb: f32,
    ram_total_gb: f32,
    drives: Vec<DriveStat>,
    drive_tick_counter: u32,
    net: NetworkSampler,
    gpu: GpuSampler,
    photo_cache: Option<PhotoCache>,
    dock_icon_cache: HashMap<(std::path::PathBuf, i32), Option<DecodedPhoto>>,
    media: MediaSnapshot,
    media_hits: Vec<MediaHit>,
    on_media_cmd: Box<dyn Fn(MediaCommand)>,
    spectrum: AudioSpectrum,
    pomo: PomodoroState,
    clock_hwnd: HWND,
    sysmon_hwnd: HWND,
    media_hwnd: HWND,
    visualizer_hwnd: HWND,
    desk_hwnd: HWND,
    note_hwnd: HWND,
    todo_hwnd: HWND,
    pomo_hwnd: HWND,
    network_hwnd: HWND,
    gpu_hwnd: HWND,
    dock_hwnd: HWND,
    photo_hwnd: HWND,
    note_edit: HWND,
    todo_edit: HWND,
    standalone_note_edit: HWND,
    standalone_todo_edit: HWND,
    note_brush: HBRUSH,
    todo_brush: HBRUSH,
    desk_hits: Vec<RectHit>,
    todo_hits: Vec<RectHit>,
    pomo_hits: Vec<RectHit>,
    dock_hits: Vec<DockHit>,
    syncing_note_text: bool,
    scratch_dc: HDC,
}

struct WindowCtx {
    kind: WidgetKind,
    shared: *mut WidgetShared,
}

pub struct WidgetManager {
    shared: Box<WidgetShared>,
    ctxs: Vec<Box<WindowCtx>>,
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn filetime_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn sc(px: i32, scale: f32) -> i32 {
    ((px as f32) * scale).round() as i32
}

fn pt_in_rect(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn mk_rect(l: i32, t: i32, r: i32, b: i32) -> RECT {
    RECT {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

fn font_face_for(style: WidgetStyle) -> &'static str {
    match style {
        WidgetStyle::Obsidian => "Segoe UI",
        WidgetStyle::Mond => "Bahnschrift",
        WidgetStyle::Robik => "Trebuchet MS",
        WidgetStyle::Minimal => "Segoe UI Light",
        WidgetStyle::Cyber => "Impact",
        WidgetStyle::Retro => "Consolas",
        WidgetStyle::Neon => "Candara",
        WidgetStyle::Sakura => "Georgia",
        WidgetStyle::Manga => "Segoe Print",
        WidgetStyle::Mecha => "OCR A Extended",
        WidgetStyle::Ghibli => "Palatino Linotype",
        WidgetStyle::Vapor => "Century Gothic",
        WidgetStyle::Summer => "Arial Rounded MT Bold",
        WidgetStyle::Minecraft => "Lucida Console",
        WidgetStyle::Y2K => "Verdana",
        WidgetStyle::Pop => "Arial Black",
        WidgetStyle::LoFi => "Cambria",
        WidgetStyle::Nordic => "Franklin Gothic Book",
    }
}

fn to_khmer_digits(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '0'..='9' => char::from_u32(0x17E0 + (c as u32 - '0' as u32)).unwrap_or(c),
            other => other,
        })
        .collect()
}

fn fmt_num(s: String, khmer: bool) -> String {
    if khmer {
        to_khmer_digits(&s)
    } else {
        s
    }
}

fn contains_khmer(s: &str) -> bool {
    s.chars()
        .any(|c| ('\u{1780}'..='\u{17FF}').contains(&c) || ('\u{19E0}'..='\u{19FF}').contains(&c))
}

fn is_khmer_face(face: &str) -> bool {
    let f = face.to_ascii_lowercase();
    f.contains("leelawadee") || f.contains("khmer") || f.contains("daunpenh") || f.contains("moolboran")
}

fn weekday_kh(dow: u16) -> &'static str {
    match dow {
        0 => "ថ្ងៃអាទិត្យ",
        1 => "ថ្ងៃចន្ទ",
        2 => "ថ្ងៃអង្គារ",
        3 => "ថ្ងៃពុធ",
        4 => "ថ្ងៃព្រហស្បតិ៍",
        5 => "ថ្ងៃសុក្រ",
        _ => "ថ្ងៃសៅរ៍",
    }
}

fn month_kh(m: u16) -> &'static str {
    match m {
        1 => "មករា",
        2 => "កុម្ភៈ",
        3 => "មីនា",
        4 => "មេសា",
        5 => "ឧសភា",
        6 => "មិថុនា",
        7 => "កក្កដា",
        8 => "សីហា",
        9 => "កញ្ញា",
        10 => "តុលា",
        11 => "វិច្ឆិកា",
        _ => "ធ្នូ",
    }
}

fn short_day(day_name: &str, khmer: bool) -> &str {
    if khmer {
        day_name
    } else {
        &day_name[..day_name.len().min(3)]
    }
}

fn weekday_jp(day_name: &str) -> &'static str {
    match day_name {
        "SUNDAY" => "日",
        "MONDAY" => "月",
        "TUESDAY" => "火",
        "WEDNESDAY" => "水",
        "THURSDAY" => "木",
        "FRIDAY" => "金",
        _ => "土",
    }
}

unsafe fn create_ui_font(face: &str, height_px: i32, weight: i32, aa_only: bool) -> HFONT {
    let wide = to_wide(face);
    let qual = if aa_only {
        ANTIALIASED_QUALITY.0
    } else {
        CLEARTYPE_QUALITY.0
    };
    CreateFontW(
        -height_px.max(8),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        qual as u32,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        PCWSTR(wide.as_ptr()),
    )
}

unsafe fn build_fonts(
    style: WidgetStyle,
    font_override: Option<WidgetFont>,
    scale: f32,
    aa_only: bool,
) -> Fonts {
    let ov_face = font_override.map(WidgetFont::face_name);
    let face = ov_face.unwrap_or_else(|| font_face_for(style));
    let body_face = ov_face.unwrap_or(match style {
        WidgetStyle::Retro | WidgetStyle::Cyber | WidgetStyle::Mecha | WidgetStyle::Minecraft => "Consolas",
        WidgetStyle::Minimal => "Corbel",
        WidgetStyle::Robik => "Trebuchet MS",
        WidgetStyle::Neon => "Candara",
        WidgetStyle::Mond => "Bahnschrift",
        WidgetStyle::Sakura | WidgetStyle::Manga => "Yu Gothic UI",
        WidgetStyle::Ghibli => "Palatino Linotype",
        WidgetStyle::Vapor => "Century Gothic",
        WidgetStyle::Summer | WidgetStyle::LoFi => "Calibri",
        WidgetStyle::Y2K => "Tahoma",
        WidgetStyle::Pop => "Franklin Gothic Medium",
        WidgetStyle::Obsidian | WidgetStyle::Nordic => "Segoe UI",
    });
    let time_face = ov_face.unwrap_or(face);
    let badge_face = ov_face.unwrap_or(match style {
        WidgetStyle::Cyber | WidgetStyle::Retro | WidgetStyle::Mecha | WidgetStyle::Minecraft => "Consolas",
        WidgetStyle::Minimal => "Corbel",
        WidgetStyle::Robik => "Trebuchet MS",
        WidgetStyle::Neon => "Candara",
        WidgetStyle::Mond => "Bahnschrift",
        WidgetStyle::Sakura | WidgetStyle::Manga => "Yu Gothic UI",
        WidgetStyle::Ghibli => "Palatino Linotype",
        WidgetStyle::Vapor => "Century Gothic",
        WidgetStyle::Summer | WidgetStyle::LoFi => "Calibri",
        WidgetStyle::Y2K => "Tahoma",
        WidgetStyle::Pop => "Franklin Gothic Medium",
        WidgetStyle::Obsidian | WidgetStyle::Nordic => "Segoe UI",
    });
    let display_weight = match (style, font_override) {
        (WidgetStyle::Cyber | WidgetStyle::Mecha, None) => FW_NORMAL.0 as i32,
        (WidgetStyle::Minimal, None) => FW_LIGHT.0 as i32,
        (WidgetStyle::Mond, None) => FW_SEMIBOLD.0 as i32,
        _ => FW_BOLD.0 as i32,
    };
    let time_weight = match (style, font_override) {
        (WidgetStyle::Cyber | WidgetStyle::Mecha, None) => FW_NORMAL.0 as i32,
        (WidgetStyle::Minimal, None) => FW_LIGHT.0 as i32,
        (WidgetStyle::Mond, None) => FW_SEMIBOLD.0 as i32,
        _ => FW_BOLD.0 as i32,
    };
    let xl_px = if style == WidgetStyle::Cyber && font_override.is_none() {
        48
    } else if style == WidgetStyle::Minimal && font_override.is_none() {
        50
    } else {
        44
    };
    let is_tall_khmer = matches!(font_override, Some(WidgetFont::MoolBoran | WidgetFont::DaunPenh));
    let is_mool = matches!(font_override, Some(WidgetFont::MoolBoran));
    let kh_disp_boost = if is_tall_khmer { 1.24_f32 } else { 1.0_f32 };
    let kh_ui_boost = if is_tall_khmer { 1.42_f32 } else { 1.0_f32 };
    let hd = |px: i32| sc(px, scale * kh_disp_boost);
    let hs = |px: i32| sc(px, scale * kh_ui_boost);
    let sm_weight = if is_mool { FW_NORMAL.0 as i32 } else { FW_BOLD.0 as i32 };
    let semi_weight = if is_mool { FW_NORMAL.0 as i32 } else { FW_SEMIBOLD.0 as i32 };
    let badge_px = if is_mool { 11 } else { 10 };
    Fonts {
        hero: create_ui_font(face, hd(32), display_weight, aa_only),
        num_xl: create_ui_font(time_face, hd(xl_px), time_weight, aa_only),
        time_lg: create_ui_font(time_face, hd(38), time_weight, aa_only),
        time_lg_light: create_ui_font(time_face, hd(38), FW_LIGHT.0 as i32, aa_only),
        time_md: create_ui_font(time_face, hd(26), display_weight, aa_only),
        num_sm: create_ui_font(body_face, hs(19), sm_weight, aa_only),
        title: create_ui_font(body_face, hs(15), semi_weight, aa_only),
        body: create_ui_font(body_face, hs(13), FW_NORMAL.0 as i32, aa_only),
        small: create_ui_font(body_face, hs(12), FW_NORMAL.0 as i32, aa_only),
        badge: create_ui_font(badge_face, hs(badge_px), semi_weight, aa_only),
    }
}

unsafe fn delete_fonts(f: &Fonts) {
    let _ = DeleteObject(HGDIOBJ(f.hero.0));
    let _ = DeleteObject(HGDIOBJ(f.num_xl.0));
    let _ = DeleteObject(HGDIOBJ(f.time_lg.0));
    let _ = DeleteObject(HGDIOBJ(f.time_lg_light.0));
    let _ = DeleteObject(HGDIOBJ(f.time_md.0));
    let _ = DeleteObject(HGDIOBJ(f.num_sm.0));
    let _ = DeleteObject(HGDIOBJ(f.title.0));
    let _ = DeleteObject(HGDIOBJ(f.body.0));
    let _ = DeleteObject(HGDIOBJ(f.small.0));
    let _ = DeleteObject(HGDIOBJ(f.badge.0));
}

// ============================================================================
// Pure-Rust premultiplied BGRA canvas for true per-pixel alpha layered widgets
// ============================================================================

struct RgbaCanvas {
    w: i32,
    h: i32,
    // Straight premultiplied BGRA (4 bytes/pixel)
    data: Vec<u8>,
}

fn sd_rounded_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r).max(0.0);
    let qy = (py - cy).abs() - (hy - r).max(0.0);
    let out = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

fn sd_triangle(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, cx: f32, cy: f32) -> f32 {
    let e0x = bx - ax;
    let e0y = by - ay;
    let e1x = cx - bx;
    let e1y = cy - by;
    let e2x = ax - cx;
    let e2y = ay - cy;
    let v0x = px - ax;
    let v0y = py - ay;
    let v1x = px - bx;
    let v1y = py - by;
    let v2x = px - cx;
    let v2y = py - cy;

    let d0 = ((v0x * e0x + v0y * e0y) / (e0x * e0x + e0y * e0y)).clamp(0.0, 1.0);
    let d1 = ((v1x * e1x + v1y * e1y) / (e1x * e1x + e1y * e1y)).clamp(0.0, 1.0);
    let d2 = ((v2x * e2x + v2y * e2y) / (e2x * e2x + e2y * e2y)).clamp(0.0, 1.0);

    let pq0x = v0x - e0x * d0;
    let pq0y = v0y - e0y * d0;
    let pq1x = v1x - e1x * d1;
    let pq1y = v1y - e1y * d1;
    let pq2x = v2x - e2x * d2;
    let pq2y = v2y - e2y * d2;

    let s = (e0x * e2y - e0y * e2x).signum();
    let d_sq = (pq0x * pq0x + pq0y * pq0y)
        .min(pq1x * pq1x + pq1y * pq1y)
        .min(pq2x * pq2x + pq2y * pq2y);
    let c0 = s * (v0x * e0y - v0y * e0x);
    let c1 = s * (v1x * e1y - v1y * e1x);
    let c2 = s * (v2x * e2y - v2y * e2x);
    let sign = c0.min(c1).min(c2);
    if sign >= 0.0 {
        -d_sq.sqrt()
    } else {
        d_sq.sqrt()
    }
}

impl RgbaCanvas {
    fn new(w: i32, h: i32) -> Self {
        Self {
            w: w.max(1),
            h: h.max(1),
            data: vec![0u8; (w.max(1) * h.max(1) * 4) as usize],
        }
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, c: Rgb, alpha: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let sa = alpha.clamp(0.0, 1.0);
        if sa <= 0.001 {
            return;
        }
        let idx = ((y * self.w + x) * 4) as usize;
        let inv = 1.0 - sa;
        // Premultiplied Porter-Duff SRC_OVER
        let sr = c.r as f32 * sa;
        let sg = c.g as f32 * sa;
        let sb = c.b as f32 * sa;
        let db = self.data[idx] as f32;
        let dg = self.data[idx + 1] as f32;
        let dr = self.data[idx + 2] as f32;
        let da = self.data[idx + 3] as f32 / 255.0;
        let oa = (sa + da * inv).clamp(0.0, 1.0);
        self.data[idx] = (sb + db * inv).clamp(0.0, 255.0) as u8;
        self.data[idx + 1] = (sg + dg * inv).clamp(0.0, 255.0) as u8;
        self.data[idx + 2] = (sr + dr * inv).clamp(0.0, 255.0) as u8;
        self.data[idx + 3] = (oa * 255.0).round() as u8;
    }

    fn fill_rect(&mut self, l: i32, t: i32, r: i32, b: i32, c: Rgb, alpha: u8) {
        let a = alpha as f32 / 255.0;
        let x0 = l.max(0);
        let y0 = t.max(0);
        let x1 = r.min(self.w);
        let y1 = b.min(self.h);
        for y in y0..y1 {
            for x in x0..x1 {
                self.blend_px(x, y, c, a);
            }
        }
    }

    fn fill_rounded_rect(&mut self, l: i32, t: i32, r: i32, b: i32, radius: f32, c: Rgb, alpha: u8) {
        let a_max = alpha as f32 / 255.0;
        if a_max <= 0.001 {
            return;
        }
        let cx = (l + r) as f32 * 0.5;
        let cy = (t + b) as f32 * 0.5;
        let hx = (r - l) as f32 * 0.5;
        let hy = (b - t) as f32 * 0.5;
        let rad = radius.min(hx).min(hy).max(0.0);
        for y in t.max(0)..b.min(self.h) {
            let py = y as f32 + 0.5;
            for x in l.max(0)..r.min(self.w) {
                let px = x as f32 + 0.5;
                let sd = sd_rounded_box(px, py, cx, cy, hx, hy, rad);
                let cov = (0.7 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, c, cov * a_max);
                }
            }
        }
    }

    fn fill_rounded_rect_grad(
        &mut self,
        l: i32,
        t: i32,
        r: i32,
        b: i32,
        radius: f32,
        c1: Rgb,
        c2: Rgb,
        alpha: u8,
        diagonal: bool,
    ) {
        let a_max = alpha as f32 / 255.0;
        let cx = (l + r) as f32 * 0.5;
        let cy = (t + b) as f32 * 0.5;
        let hx = (r - l) as f32 * 0.5;
        let hy = (b - t) as f32 * 0.5;
        let rad = radius.min(hx).min(hy).max(0.0);
        let span_x = (r - l).max(1) as f32;
        let span_y = (b - t).max(1) as f32;
        for y in t.max(0)..b.min(self.h) {
            let py = y as f32 + 0.5;
            let ty = (y - t) as f32 / span_y;
            for x in l.max(0)..r.min(self.w) {
                let px = x as f32 + 0.5;
                let sd = sd_rounded_box(px, py, cx, cy, hx, hy, rad);
                let cov = (0.7 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let grad_t = if diagonal {
                        ((x - l) as f32 / span_x * 0.65 + ty * 0.35).clamp(0.0, 1.0)
                    } else {
                        ty
                    };
                    self.blend_px(x, y, c1.mix(c2, grad_t), cov * a_max);
                }
            }
        }
    }

    fn stroke_rounded_rect(
        &mut self,
        l: i32,
        t: i32,
        r: i32,
        b: i32,
        radius: f32,
        thick: f32,
        c1: Rgb,
        c2: Rgb,
        alpha: u8,
    ) {
        let a_max = alpha as f32 / 255.0;
        let cx = (l + r) as f32 * 0.5;
        let cy = (t + b) as f32 * 0.5;
        let hx = (r - l) as f32 * 0.5 - thick * 0.5;
        let hy = (b - t) as f32 * 0.5 - thick * 0.5;
        let rad = radius.min(hx).min(hy).max(0.0);
        let span_x = (r - l).max(1) as f32;
        for y in t.max(0)..b.min(self.h) {
            let py = y as f32 + 0.5;
            for x in l.max(0)..r.min(self.w) {
                let px = x as f32 + 0.5;
                let sd = sd_rounded_box(px, py, cx, cy, hx, hy, rad).abs() - thick * 0.5;
                let cov = (0.7 - sd).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let tx = ((x - l) as f32 / span_x).clamp(0.0, 1.0);
                    self.blend_px(x, y, c1.mix(c2, tx), cov * a_max);
                }
            }
        }
    }

    fn fill_chamfer(&mut self, cut: f32, fill: Rgb, alpha: u8, border: Rgb, border_w: f32) {
        let a_max = alpha as f32 / 255.0;
        let w = self.w as f32;
        let h = self.h as f32;
        for y in 0..self.h {
            let py = y as f32 + 0.5;
            for x in 0..self.w {
                let px = x as f32 + 0.5;
                // Signed distance inside chamfered rect (cut top-right & bottom-left)
                let d_l = px;
                let d_r = w - px;
                let d_t = py;
                let d_b = h - py;
                let d_tr = ((w - px) + py - cut) * std::f32::consts::FRAC_1_SQRT_2;
                let d_bl = (px + (h - py) - cut) * std::f32::consts::FRAC_1_SQRT_2;
                let d_in = d_l.min(d_r).min(d_t).min(d_b).min(d_tr).min(d_bl);
                let fill_cov = (d_in + 0.3).clamp(0.0, 1.0);
                if fill_cov > 0.0 {
                    self.blend_px(x, y, fill, fill_cov * a_max);
                }
                let border_cov = ((d_in + 0.3).min(border_w + 0.5 - d_in)).clamp(0.0, 1.0);
                if border_cov > 0.0 && d_in >= -0.3 {
                    self.blend_px(x, y, border, border_cov * 0.92);
                }
            }
        }
    }

    fn draw_scanlines(&mut self, step: i32, c: Rgb, alpha: u8) {
        let step = step.max(2);
        let a = alpha as f32 / 255.0;
        let mut y = step;
        while y < self.h - 2 {
            for x in 2..(self.w - 2) {
                let idx = ((y * self.w + x) * 4) as usize;
                if self.data[idx + 3] > 20 {
                    self.blend_px(x, y, c, a);
                }
            }
            y += step;
        }
    }

    fn draw_aa_ring(
        &mut self,
        cx: i32,
        cy: i32,
        diameter: i32,
        thickness: f32,
        frac: f32,
        track: Rgb,
        track_alpha: u8,
        accent: Rgb,
        segmented: bool,
    ) {
        let r_mid = diameter as f32 * 0.5 - thickness * 0.5 - 1.5;
        let r_half = thickness * 0.5;
        let clamped = frac.clamp(0.0, 1.0);
        let target_angle = clamped * std::f32::consts::TAU;
        let pad = diameter / 2 + 2;
        let tr_a = track_alpha as f32 / 255.0;

        for y in (cy - pad).max(0)..(cy + pad).min(self.h) {
            let dy = (y as f32 + 0.5) - cy as f32;
            for x in (cx - pad).max(0)..(cx + pad).min(self.w) {
                let dx = (x as f32 + 0.5) - cx as f32;
                let dist = (dx * dx + dy * dy).sqrt();
                let cov = (r_half + 0.7 - (dist - r_mid).abs()).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let mut angle = dy.atan2(dx) + std::f32::consts::FRAC_PI_2;
                if angle < 0.0 {
                    angle += std::f32::consts::TAU;
                }
                if segmented {
                    let s_phase = (angle / (std::f32::consts::TAU / 24.0)).fract();
                    if s_phase > 0.76 {
                        continue;
                    }
                }
                if clamped > 0.0 && angle <= target_angle {
                    self.blend_px(x, y, accent, cov);
                } else {
                    self.blend_px(x, y, track, cov * tr_a);
                }
            }
        }
    }

    fn draw_segmented_bar(
        &mut self,
        l: i32,
        t: i32,
        r: i32,
        b: i32,
        frac: f32,
        fill: Rgb,
        track: Rgb,
        segments: i32,
    ) {
        let segs = segments.max(4);
        let total_w = (r - l).max(1);
        let gap = 2;
        let seg_w = ((total_w - gap * (segs - 1)) / segs).max(2);
        let lit = (frac.clamp(0.0, 1.0) * segs as f32).round() as i32;
        for i in 0..segs {
            let sl = l + i * (seg_w + gap);
            let sr = (sl + seg_w).min(r);
            if i < lit {
                self.fill_rect(sl, t, sr, b, fill, 245);
            } else {
                self.fill_rect(sl, t, sr, b, track, 180);
            }
        }
    }

    fn draw_aa_capsule(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        color: Rgb,
        alpha: u8,
    ) {
        let pad = (radius.ceil() as i32) + 2;
        let min_x = (x0.min(x1).floor() as i32 - pad).max(0);
        let max_x = (x0.max(x1).ceil() as i32 + pad).min(self.w);
        let min_y = (y0.min(y1).floor() as i32 - pad).max(0);
        let max_y = (y0.max(y1).ceil() as i32 + pad).min(self.h);
        let vx = x1 - x0;
        let vy = y1 - y0;
        let vv = (vx * vx + vy * vy).max(0.0001);
        let a_max = alpha as f32 / 255.0;

        for py in min_y..max_y {
            let fy = py as f32 + 0.5;
            for px in min_x..max_x {
                let fx = px as f32 + 0.5;
                let t = (((fx - x0) * vx + (fy - y0) * vy) / vv).clamp(0.0, 1.0);
                let dx = fx - (x0 + vx * t);
                let dy = fy - (y0 + vy * t);
                let d = (dx * dx + dy * dy).sqrt() - radius;
                let cov = (0.7 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, color, cov * a_max);
                }
            }
        }
    }

    fn draw_aa_circle_fill(&mut self, cx: f32, cy: f32, radius: f32, color: Rgb, alpha: u8) {
        self.draw_aa_capsule(cx, cy, cx, cy, radius, color, alpha);
    }

    fn draw_sakura_flower(&mut self, cx: f32, cy: f32, r: f32, rot: f32, color: Rgb, alpha: u8) {
        for i in 0..5 {
            let ang = rot + (i as f32) * (std::f32::consts::TAU / 5.0);
            let px = cx + ang.cos() * r * 0.56;
            let py = cy + ang.sin() * r * 0.56;
            self.draw_aa_circle_fill(px, py, r * 0.42, color, alpha);
        }
        self.draw_aa_circle_fill(cx, cy, r * 0.22, Rgb::new(255, 224, 150), alpha);
    }

    fn draw_manga_halftone(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, step: i32, color: Rgb, max_r: f32) {
        let step = step.max(4);
        let span_x = (x1 - x0).max(1) as f32;
        let span_y = (y1 - y0).max(1) as f32;
        let mut y = y0;
        let mut row = 0;
        while y < y1 {
            let off = if (row % 2) == 1 { step / 2 } else { 0 };
            let mut x = x0 + off;
            let ty = ((y - y0) as f32 / span_y).clamp(0.0, 1.0);
            while x < x1 {
                let tx = ((x - x0) as f32 / span_x).clamp(0.0, 1.0);
                let strength = (tx * 0.72 + (1.0 - ty) * 0.55 - 0.35).clamp(0.0, 1.0);
                if strength > 0.08 {
                    self.draw_aa_circle_fill(x as f32, y as f32, max_r * strength, color, (strength * 120.0) as u8);
                }
                x += step;
            }
            y += step;
            row += 1;
        }
    }

    fn draw_hazard_stripes(&mut self, l: i32, t: i32, r: i32, b: i32, stripe_w: i32, color: Rgb, alpha: u8) {
        let sw = stripe_w.max(4);
        let period = sw * 2;
        for y in t.max(0)..b.min(self.h) {
            for x in l.max(0)..r.min(self.w) {
                if ((x + y) % period) < sw {
                    self.blend_px(x, y, color, alpha as f32 / 255.0);
                }
            }
        }
    }

    fn draw_diamond(&mut self, cx: f32, cy: f32, r: f32, color: Rgb, alpha: u8) {
        self.draw_triangle(cx, cy - r, cx + r * 0.75, cy, cx, cy + r, color, alpha);
        self.draw_triangle(cx, cy - r, cx - r * 0.75, cy, cx, cy + r, color, alpha);
    }

    fn draw_vapor_sun(&mut self, cx: f32, cy: f32, radius: f32) {
        let x0 = (cx - radius).floor() as i32 - 2;
        let x1 = (cx + radius).ceil() as i32 + 2;
        let y0 = (cy - radius).floor() as i32 - 2;
        let y1 = (cy + radius).ceil() as i32 + 2;
        for y in y0.max(0)..y1.min(self.h) {
            let py = y as f32 + 0.5;
            let ty = ((py - (cy - radius)) / (radius * 2.0)).clamp(0.0, 1.0);
            if ty > 0.48 {
                let slice_pos = ((ty - 0.48) * 14.0).fract();
                if slice_pos < (0.16 + (ty - 0.48) * 0.55).min(0.68) {
                    continue;
                }
            }
            let col = if ty < 0.5 {
                Rgb::new(255, 224, 102).mix(Rgb::new(255, 118, 96), ty * 2.0)
            } else {
                Rgb::new(255, 118, 96).mix(Rgb::new(255, 62, 165), (ty - 0.5) * 2.0)
            };
            for x in x0.max(0)..x1.min(self.w) {
                let dx = (x as f32 + 0.5) - cx;
                let dy = py - cy;
                let cov = (radius + 0.6 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, col, cov * 0.85);
                }
            }
        }
    }

    fn draw_vapor_grid(&mut self, top_y: i32, bot_y: i32, color: Rgb, alpha: u8) {
        let gh = (bot_y - top_y).max(1) as f32;
        let cx = self.w as f32 * 0.5;
        for i in 0..4 {
            let frac = (i as f32 / 3.0).powf(1.5);
            let y = top_y + (gh * frac).round() as i32;
            self.fill_rect(6, y, self.w - 6, y + 1, color, (alpha as f32 * (0.35 + frac * 0.65)) as u8);
        }
        for k in -4..=4 {
            let x0 = cx + k as f32 * (self.w as f32 * 0.06);
            let x1 = cx + k as f32 * (self.w as f32 * 0.16);
            self.draw_aa_capsule(x0, top_y as f32, x1, bot_y as f32, 0.55, color, (alpha as f32 * 0.6) as u8);
        }
    }

    fn draw_summer_waves(&mut self, top_y: i32, c1: Rgb, c2: Rgb, rad: f32) {
        let cx = self.w as f32 * 0.5;
        let cy = self.h as f32 * 0.5;
        let span = (self.h - top_y).max(1) as f32;
        for y in top_y.max(0)..self.h {
            let py = y as f32 + 0.5;
            for x in 0..self.w {
                let px = x as f32 + 0.5;
                if sd_rounded_box(px, py, cx, cy, cx, cy, rad) > 0.0 {
                    continue;
                }
                let w1 = top_y as f32 + span * 0.35 + ((px * 0.045).sin() * span * 0.22);
                let w2 = top_y as f32 + span * 0.62 + ((px * 0.055 + 1.8).cos() * span * 0.18);
                if py >= w1 {
                    self.blend_px(x, y, c1, 0.26);
                }
                if py >= w2 {
                    self.blend_px(x, y, c2, 0.30);
                }
            }
        }
    }

    fn draw_minecraft_grass_rim(&mut self, grass: Rgb, grass_hi: Rgb, dirt: Rgb) {
        let px_sz = 4i32;
        let cols = (self.w + px_sz - 1) / px_sz;
        for c in 0..cols {
            let x0 = c * px_sz;
            let x1 = (x0 + px_sz).min(self.w);
            let tooth = match c % 5 {
                0 => 2,
                1 => 3,
                2 => 2,
                3 => 4,
                _ => 2,
            };
            let grass_bot = tooth * px_sz / 2;
            self.fill_rect(x0, 2, x1, grass_bot.min(self.h), if c % 2 == 0 { grass } else { grass_hi }, 235);
            self.fill_rect(x0, grass_bot.min(self.h), x1, (grass_bot + 3).min(self.h), dirt, 220);
        }
    }

    fn draw_starburst(&mut self, cx: f32, cy: f32, r: f32, color: Rgb, alpha: u8) {
        let x0 = (cx - r).floor() as i32 - 2;
        let x1 = (cx + r).ceil() as i32 + 2;
        let y0 = (cy - r).floor() as i32 - 2;
        let y1 = (cy + r).ceil() as i32 + 2;
        let a_max = alpha as f32 / 255.0;
        for y in y0.max(0)..y1.min(self.h) {
            let dy = (y as f32 + 0.5 - cy).abs();
            for x in x0.max(0)..x1.min(self.w) {
                let dx = (x as f32 + 0.5 - cx).abs();
                let u = (dx / r).max(0.0);
                let v = (dy / r).max(0.0);
                let d = (u.powf(0.45) + v.powf(0.45)) - 1.0;
                if d <= 0.15 {
                    let cov = ((0.15 - d) / 0.25).clamp(0.0, 1.0);
                    self.blend_px(x, y, color, cov * a_max);
                }
            }
        }
    }

    fn draw_lofi_rain(&mut self, color: Rgb) {
        for i in 0..7 {
            let rx = (self.w as f32 * (0.58 + i as f32 * 0.065)).round();
            let ry = (10 + (i * 19) % 34) as f32;
            let len = 14.0 + (i % 3) as f32 * 7.0;
            self.draw_aa_capsule(rx, ry, rx - len * 0.35, ry + len, 0.75, color, 48 + (i % 3) as u8 * 14);
        }
    }

    /// Anti-aliased partial arc (e.g., 180° semicircular tide/sun/fan gauge).
    /// `start_deg`: 180.0 = 9-o'clock left, sweeping clockwise by `sweep_deg` (e.g. 180.0 = top half).
    fn draw_aa_arc(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        thickness: f32,
        start_deg: f32,
        sweep_deg: f32,
        frac: f32,
        track: Rgb,
        track_alpha: u8,
        fill_a: Rgb,
        fill_b: Rgb,
    ) {
        let r_half = thickness * 0.5;
        let pad = (radius + r_half + 3.0).ceil() as i32;
        let x0 = (cx as i32 - pad).max(0);
        let x1 = (cx as i32 + pad).min(self.w);
        let y0 = (cy as i32 - pad).max(0);
        let y1 = (cy as i32 + pad).min(self.h);
        let tr_a = track_alpha as f32 / 255.0;
        let clamped = frac.clamp(0.0, 1.0);
        let sweep = sweep_deg.max(1.0);

        for y in y0..y1 {
            let dy = (y as f32 + 0.5) - cy;
            for x in x0..x1 {
                let dx = (x as f32 + 0.5) - cx;
                let dist = (dx * dx + dy * dy).sqrt();
                let cov = (r_half + 0.7 - (dist - radius).abs()).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                // Screen angle: 0° = right (+x), 90° = down (+y), 180° = left (-x), 270° = up (-y)
                let mut deg = dy.atan2(dx).to_degrees();
                if deg < 0.0 {
                    deg += 360.0;
                }
                let mut rel = deg - start_deg;
                while rel < 0.0 {
                    rel += 360.0;
                }
                while rel >= 360.0 {
                    rel -= 360.0;
                }
                if rel > sweep {
                    continue;
                }
                let t = rel / sweep;
                if clamped > 0.0 && t <= clamped {
                    let c = fill_a.mix(fill_b, (t / clamped.max(0.001)).clamp(0.0, 1.0));
                    self.blend_px(x, y, c, cov);
                } else {
                    self.blend_px(x, y, track, cov * tr_a);
                }
            }
        }
    }

    /// Carves a smooth anti-aliased transparent circular notch out of premultiplied BGRA pixels.
    fn punch_circle_notch(&mut self, cx: f32, cy: f32, r: f32) {
        let x0 = (cx - r - 2.0).floor() as i32;
        let x1 = (cx + r + 2.0).ceil() as i32;
        let y0 = (cy - r - 2.0).floor() as i32;
        let y1 = (cy + r + 2.0).ceil() as i32;
        for y in y0.max(0)..y1.min(self.h) {
            let dy = (y as f32 + 0.5) - cy;
            for x in x0.max(0)..x1.min(self.w) {
                let dx = (x as f32 + 0.5) - cx;
                let dist = (dx * dx + dy * dy).sqrt();
                let keep = (dist - r + 0.5).clamp(0.0, 1.0);
                if keep < 1.0 {
                    let idx = ((y * self.w + x) * 4) as usize;
                    for ch in 0..4 {
                        self.data[idx + ch] = (self.data[idx + ch] as f32 * keep).round() as u8;
                    }
                }
            }
        }
    }

    /// Crisp Ben-Day polka dot field for Pop Art panels.
    fn draw_polka_dots(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, step: i32, radius: f32, color: Rgb, alpha: u8) {
        let step = step.max(6);
        let mut row = 0;
        let mut y = y0;
        while y < y1 {
            let ox = if row % 2 == 1 { step / 2 } else { 0 };
            let mut x = x0 + ox;
            while x < x1 {
                self.draw_aa_circle_fill(x as f32, y as f32, radius, color, alpha);
                x += step;
            }
            y += step;
            row += 1;
        }
    }

    /// Minecraft-style chunky beveled pixel cell bar (1px dark frame + inner top-left highlight).
    fn draw_pixel_cell_bar(&mut self, l: i32, t: i32, r: i32, b: i32, frac: f32, fill: Rgb, hi: Rgb, track: Rgb, cells: i32) {
        let n = cells.max(5);
        let gap = 2;
        let cell_w = (((r - l) - gap * (n - 1)) / n).max(5);
        let lit = (frac.clamp(0.0, 1.0) * n as f32).round() as i32;
        for i in 0..n {
            let cl = l + i * (cell_w + gap);
            let cr = (cl + cell_w).min(r);
            self.fill_rect(cl, t, cr, b, Rgb::new(14, 14, 14), 245);
            if cr - cl > 2 && b - t > 2 {
                if i < lit {
                    self.fill_rect(cl + 1, t + 1, cr - 1, b - 1, fill, 250);
                    self.fill_rect(cl + 1, t + 1, (cl + 3).min(cr - 1), (t + 3).min(b - 1), hi, 240);
                } else {
                    self.fill_rect(cl + 1, t + 1, cr - 1, b - 1, track, 210);
                }
            }
        }
    }

    /// Lo-Fi analog mixer horizontal fader track + warm glowing circular knob.
    fn draw_fader_bar(&mut self, l: i32, t: i32, r: i32, b: i32, frac: f32, fill: Rgb, track: Rgb, knob: Rgb, scale: f32) {
        let cy = (t + b) / 2;
        let th = sc(2, scale).max(2);
        self.fill_rounded_rect(l, cy - th / 2, r, cy - th / 2 + th, 1.5, track, 200);
        let f = frac.clamp(0.0, 1.0);
        let kx = l as f32 + ((r - l) as f32 * f);
        let fw = (kx - l as f32).round() as i32;
        if fw > 2 {
            self.fill_rounded_rect(l, cy - th / 2, l + fw, cy - th / 2 + th, 1.5, fill, 245);
        }
        let kr = (4.5 * scale).max(4.0);
        self.draw_aa_circle_fill(kx, cy as f32, kr + 2.5, fill, 55);
        self.draw_aa_circle_fill(kx, cy as f32, kr, knob, 255);
        self.draw_aa_circle_stroke(kx, cy as f32, kr, 1.1, Rgb::new(255, 246, 224), 190);
    }

    /// Retro 80s/90s synthwave window titlebar strip with 3 tiny window buttons.
    fn draw_win95_titlebar(&mut self, l: i32, t: i32, r: i32, b: i32, c1: Rgb, c2: Rgb, scale: f32) {
        let w = (r - l).max(1);
        for x in l..r {
            let t_x = (x - l) as f32 / w as f32;
            self.fill_rect(x, t, x + 1, b, c1.mix(c2, t_x), 242);
        }
        self.fill_rect(l, b - 1, r, b, Rgb::new(14, 10, 26), 210);
        // 3 miniature retro window buttons on the right
        let btn_sz = (b - t - sc(6, scale)).max(7);
        let by = t + ((b - t) - btn_sz) / 2;
        let gap = sc(3, scale).max(2);
        for i in 0..3 {
            let bx = r - sc(8, scale) - (3 - i) * btn_sz - (2 - i) * gap;
            self.fill_rect(bx, by, bx + btn_sz, by + btn_sz, Rgb::new(220, 214, 232), 235);
            self.fill_rect(bx, by, bx + btn_sz, by + 1, Rgb::new(255, 255, 255), 240);
            self.fill_rect(bx, by + btn_sz - 1, bx + btn_sz, by + btn_sz, Rgb::new(56, 36, 78), 230);
        }
    }

    /// Y2K vertical liquid-chrome glass capsule meter with vertical specular reflection.
    fn draw_glossy_vbar(&mut self, l: i32, t: i32, r: i32, b: i32, frac: f32, c1: Rgb, c2: Rgb, track: Rgb) {
        let rad = ((r - l) as f32 * 0.48).min(10.0);
        self.fill_rounded_rect(l, t, r, b, rad, track, 200);
        let h = (b - t).max(1);
        let fill_h = ((h as f32) * frac.clamp(0.0, 1.0)).round() as i32;
        if fill_h > 3 {
            self.fill_rounded_rect_grad(l + 1, b - fill_h, r - 1, b - 1, (rad - 1.0).max(2.0), c1, c2, 248, false);
        }
        // Vertical glass specular streak
        let sx = l + ((r - l) / 4).max(2);
        self.fill_rounded_rect(sx, t + 3, (sx + 2).min(r - 2), b - 3, 1.0, Rgb::new(255, 255, 255), 85);
        self.stroke_rounded_rect(l, t, r, b, rad, 1.1, Rgb::new(210, 234, 255), c1, 185);
    }

    fn blit_pbgra_centered(&mut self, photo: &DecodedPhoto, dst_l: i32, dst_t: i32, dst_r: i32, dst_b: i32, round_r: f32) {
        let dw = (dst_r - dst_l).max(1);
        let dh = (dst_b - dst_t).max(1);
        let ox = dst_l + (dw - photo.w) / 2;
        let oy = dst_t + (dh - photo.h) / 2;
        let cx = (dst_l + dst_r) as f32 * 0.5;
        let cy = (dst_t + dst_b) as f32 * 0.5;
        let hx = dw as f32 * 0.5;
        let hy = dh as f32 * 0.5;

        for sy in 0..photo.h {
            let dy = oy + sy;
            if dy < dst_t || dy >= dst_b || dy < 0 || dy >= self.h {
                continue;
            }
            for sx in 0..photo.w {
                let dx = ox + sx;
                if dx < dst_l || dx >= dst_r || dx < 0 || dx >= self.w {
                    continue;
                }
                let mask = if round_r > 0.5 {
                    let sd = sd_rounded_box(dx as f32 + 0.5, dy as f32 + 0.5, cx, cy, hx, hy, round_r);
                    (0.7 - sd).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if mask <= 0.004 {
                    continue;
                }
                let si = ((sy * photo.w + sx) * 4) as usize;
                let sa = (photo.data[si + 3] as f32 / 255.0) * mask;
                if sa <= 0.004 {
                    continue;
                }
                let sb = photo.data[si] as f32 * mask;
                let sg = photo.data[si + 1] as f32 * mask;
                let sr = photo.data[si + 2] as f32 * mask;
                let di = ((dy * self.w + dx) * 4) as usize;
                let inv = 1.0 - sa;
                let da = self.data[di + 3] as f32 / 255.0;
                self.data[di] = (sb + self.data[di] as f32 * inv).clamp(0.0, 255.0) as u8;
                self.data[di + 1] = (sg + self.data[di + 1] as f32 * inv).clamp(0.0, 255.0) as u8;
                self.data[di + 2] = (sr + self.data[di + 2] as f32 * inv).clamp(0.0, 255.0) as u8;
                self.data[di + 3] = ((sa + da * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
    }

    /// Center-crops and bilinearly resizes a premultiplied-BGRA image to cover the target rect.
    fn blit_pbgra_cover(
        &mut self,
        photo: &DecodedPhoto,
        dst_l: i32,
        dst_t: i32,
        dst_r: i32,
        dst_b: i32,
        round_r: f32,
    ) {
        if photo.w <= 0 || photo.h <= 0 || photo.data.len() < (photo.w * photo.h * 4) as usize {
            return;
        }
        let dw = (dst_r - dst_l).max(1);
        let dh = (dst_b - dst_t).max(1);
        let src_aspect = photo.w as f32 / photo.h as f32;
        let dst_aspect = dw as f32 / dh as f32;
        let (crop_w, crop_h) = if src_aspect > dst_aspect {
            (photo.h as f32 * dst_aspect, photo.h as f32)
        } else {
            (photo.w as f32, photo.w as f32 / dst_aspect)
        };
        let crop_x0 = (photo.w as f32 - crop_w) * 0.5;
        let crop_y0 = (photo.h as f32 - crop_h) * 0.5;

        let cx = (dst_l + dst_r) as f32 * 0.5;
        let cy = (dst_t + dst_b) as f32 * 0.5;
        let hx = dw as f32 * 0.5;
        let hy = dh as f32 * 0.5;
        let max_sx = (photo.w - 1) as f32;
        let max_sy = (photo.h - 1) as f32;

        let y0 = dst_t.max(0);
        let y1 = dst_b.min(self.h);
        let x0 = dst_l.max(0);
        let x1 = dst_r.min(self.w);

        for dy in y0..y1 {
            let v = (dy - dst_t) as f32 + 0.5;
            let sy_f = (crop_y0 + (v / dh as f32) * crop_h - 0.5).clamp(0.0, max_sy);
            let sy0 = sy_f.floor() as i32;
            let sy1 = (sy0 + 1).min(photo.h - 1);
            let fy = sy_f - sy0 as f32;

            for dx in x0..x1 {
                let mask = if round_r > 0.5 {
                    let sd = sd_rounded_box(
                        dx as f32 + 0.5,
                        dy as f32 + 0.5,
                        cx,
                        cy,
                        hx,
                        hy,
                        round_r,
                    );
                    (0.7 - sd).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                if mask <= 0.004 {
                    continue;
                }
                let u = (dx - dst_l) as f32 + 0.5;
                let sx_f = (crop_x0 + (u / dw as f32) * crop_w - 0.5).clamp(0.0, max_sx);
                let sx0 = sx_f.floor() as i32;
                let sx1 = (sx0 + 1).min(photo.w - 1);
                let fx = sx_f - sx0 as f32;

                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;

                let i00 = ((sy0 * photo.w + sx0) * 4) as usize;
                let i10 = ((sy0 * photo.w + sx1) * 4) as usize;
                let i01 = ((sy1 * photo.w + sx0) * 4) as usize;
                let i11 = ((sy1 * photo.w + sx1) * 4) as usize;

                let sb = photo.data[i00] as f32 * w00
                    + photo.data[i10] as f32 * w10
                    + photo.data[i01] as f32 * w01
                    + photo.data[i11] as f32 * w11;
                let sg = photo.data[i00 + 1] as f32 * w00
                    + photo.data[i10 + 1] as f32 * w10
                    + photo.data[i01 + 1] as f32 * w01
                    + photo.data[i11 + 1] as f32 * w11;
                let sr = photo.data[i00 + 2] as f32 * w00
                    + photo.data[i10 + 2] as f32 * w10
                    + photo.data[i01 + 2] as f32 * w01
                    + photo.data[i11 + 2] as f32 * w11;
                let sa_raw = photo.data[i00 + 3] as f32 * w00
                    + photo.data[i10 + 3] as f32 * w10
                    + photo.data[i01 + 3] as f32 * w01
                    + photo.data[i11 + 3] as f32 * w11;

                let sa = (sa_raw / 255.0) * mask;
                if sa <= 0.004 {
                    continue;
                }
                let di = ((dy * self.w + dx) * 4) as usize;
                let inv = 1.0 - sa;
                let da = self.data[di + 3] as f32 / 255.0;
                self.data[di] = (sb * mask + self.data[di] as f32 * inv).clamp(0.0, 255.0) as u8;
                self.data[di + 1] =
                    (sg * mask + self.data[di + 1] as f32 * inv).clamp(0.0, 255.0) as u8;
                self.data[di + 2] =
                    (sr * mask + self.data[di + 2] as f32 * inv).clamp(0.0, 255.0) as u8;
                self.data[di + 3] = ((sa + da * inv).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
    }

    fn draw_aa_circle_stroke(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        thick: f32,
        color: Rgb,
        alpha: u8,
    ) {
        let pad = (radius + thick).ceil() as i32 + 2;
        let x0 = (cx.floor() as i32 - pad).max(0);
        let x1 = (cx.ceil() as i32 + pad).min(self.w);
        let y0 = (cy.floor() as i32 - pad).max(0);
        let y1 = (cy.ceil() as i32 + pad).min(self.h);
        let a_max = alpha as f32 / 255.0;
        let half = thick * 0.5;
        for py in y0..y1 {
            let dy = (py as f32 + 0.5) - cy;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5) - cx;
                let dist = (dx * dx + dy * dy).sqrt();
                let cov = (half + 0.7 - (dist - radius).abs()).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(px, py, color, cov * a_max);
                }
            }
        }
    }

    fn draw_triangle(&mut self, ax: f32, ay: f32, bx: f32, by: f32, cx: f32, cy: f32, color: Rgb, alpha: u8) {
        let x0 = (ax.min(bx).min(cx).floor() as i32 - 2).max(0);
        let x1 = (ax.max(bx).max(cx).ceil() as i32 + 2).min(self.w);
        let y0 = (ay.min(by).min(cy).floor() as i32 - 2).max(0);
        let y1 = (ay.max(by).max(cy).ceil() as i32 + 2).min(self.h);
        let a_max = alpha as f32 / 255.0;
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let d = sd_triangle(px, py, ax, ay, bx, by, cx, cy);
                let cov = (0.7 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, color, cov * a_max);
                }
            }
        }
    }

    fn draw_media_glyph(&mut self, r: RECT, glyph: MediaCommand, is_playing: bool, color: Rgb) {
        let cx = (r.left + r.right) as f32 * 0.5;
        let cy = (r.top + r.bottom) as f32 * 0.5;
        let s = ((r.right - r.left).min(r.bottom - r.top) as f32) * 0.25;
        match glyph {
            MediaCommand::TogglePlayPause if is_playing => {
                let bw = (s * 0.52).max(2.0);
                let gap = (s * 0.34).max(2.0);
                self.fill_rounded_rect(
                    (cx - gap - bw).round() as i32,
                    (cy - s * 1.15).round() as i32,
                    (cx - gap).round() as i32,
                    (cy + s * 1.15).round() as i32,
                    1.0,
                    color,
                    255,
                );
                self.fill_rounded_rect(
                    (cx + gap).round() as i32,
                    (cy - s * 1.15).round() as i32,
                    (cx + gap + bw).round() as i32,
                    (cy + s * 1.15).round() as i32,
                    1.0,
                    color,
                    255,
                );
            }
            MediaCommand::TogglePlayPause => {
                self.draw_triangle(
                    cx - s * 0.72,
                    cy - s * 1.15,
                    cx - s * 0.72,
                    cy + s * 1.15,
                    cx + s * 1.1,
                    cy,
                    color,
                    255,
                );
            }
            MediaCommand::Next => {
                self.draw_triangle(
                    cx - s * 0.95,
                    cy - s * 0.9,
                    cx - s * 0.95,
                    cy + s * 0.9,
                    cx + s * 0.48,
                    cy,
                    color,
                    255,
                );
                self.fill_rect(
                    (cx + s * 0.58).round() as i32,
                    (cy - s * 0.9).round() as i32,
                    (cx + s * 0.92).round() as i32,
                    (cy + s * 0.9).round() as i32,
                    color,
                    255,
                );
            }
            MediaCommand::Previous => {
                self.draw_triangle(
                    cx + s * 0.95,
                    cy - s * 0.9,
                    cx + s * 0.95,
                    cy + s * 0.9,
                    cx - s * 0.48,
                    cy,
                    color,
                    255,
                );
                self.fill_rect(
                    (cx - s * 0.92).round() as i32,
                    (cy - s * 0.9).round() as i32,
                    (cx - s * 0.58).round() as i32,
                    (cy + s * 0.9).round() as i32,
                    color,
                    255,
                );
            }
        }
    }

    unsafe fn draw_alpha_text(
        &mut self,
        scratch_dc: HDC,
        font: HFONT,
        text: &str,
        rect: RECT,
        color: Rgb,
        alpha: u8,
        flags: u32,
        letter_spacing: i32,
        shadow: bool,
    ) {
        let rw = (rect.right - rect.left).max(1);
        let rh = (rect.bottom - rect.top).max(1);

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: rw,
                biHeight: -rh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(scratch_dc, &info, DIB_RGB_COLORS, &mut bits, None, 0);
        let Ok(dib) = dib else {
            return;
        };
        if dib.is_invalid() || bits.is_null() {
            return;
        }
        let has_khmer = contains_khmer(text);
        let has_cjk = text.chars().any(|c| ('\u{3040}'..='\u{9FFF}').contains(&c));
        let old_bmp = SelectObject(scratch_dc, HGDIOBJ(dib.0));
        let old_f = SelectObject(scratch_dc, HGDIOBJ(font.0));
        // Auto-fallback to Leelawadee UI when drawing Khmer on non-Khmer skin fonts
        // (and Yu Gothic UI for CJK kanji/kana on Khmer fonts), keeping coeng/vowels intact.
        let mut temp_kh_font: Option<HFONT> = None;
        if has_khmer || has_cjk {
            let mut face_buf = [0u16; 64];
            let face_len = GetTextFaceW(scratch_dc, Some(&mut face_buf));
            let cur_face = if face_len > 0 {
                String::from_utf16_lossy(&face_buf[..face_len as usize])
                    .trim_end_matches('\0')
                    .to_string()
            } else {
                String::new()
            };
            let swap_to = if has_khmer && !is_khmer_face(&cur_face) {
                Some("Leelawadee UI")
            } else if !has_khmer && has_cjk && is_khmer_face(&cur_face) {
                Some("Yu Gothic UI")
            } else {
                None
            };
            if let Some(target_face) = swap_to {
                let mut lf = LOGFONTW::default();
                if GetObjectW(
                    HGDIOBJ(font.0),
                    std::mem::size_of::<LOGFONTW>() as i32,
                    Some(&mut lf as *mut LOGFONTW as *mut _),
                ) > 0
                {
                    let wide_face = to_wide(target_face);
                    let n = wide_face.len().min(lf.lfFaceName.len());
                    lf.lfFaceName = [0u16; 32];
                    lf.lfFaceName[..n].copy_from_slice(&wide_face[..n]);
                    let kh_h = CreateFontIndirectW(&lf);
                    if !kh_h.is_invalid() {
                        SelectObject(scratch_dc, HGDIOBJ(kh_h.0));
                        temp_kh_font = Some(kh_h);
                    }
                }
            }
        }
        let _ = SetBkMode(scratch_dc, OPAQUE);
        SetBkColor(scratch_dc, COLORREF(0));
        SetTextColor(scratch_dc, COLORREF(0x00FF_FFFF));
        let old_extra = SetTextCharacterExtra(scratch_dc, if has_khmer { 0 } else { letter_spacing });

        let mut local = mk_rect(0, 0, rw, rh);
        let mut wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
        let _ = DrawTextW(
            scratch_dc,
            &mut wide,
            &mut local,
            windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(flags | DT_NOPREFIX.0),
        );
        let _ = GdiFlush();

        let src = std::slice::from_raw_parts(bits as *const u8, (rw * rh * 4) as usize);
        let fg_a = alpha as f32 / 255.0;

        // Pixel-exact optical horizontal centering when DT_CENTER is used
        // (fixes SetTextCharacterExtra trailing advance shifting Mond day/date right).
        let x_shift = if (flags & DT_CENTER.0) != 0 {
            let mut min_x = rw;
            let mut max_x = -1i32;
            for py in 0..rh {
                for px in 0..rw {
                    let si = ((py * rw + px) * 4) as usize;
                    let lum = src[si].max(src[si + 1]).max(src[si + 2]);
                    if lum > 10 {
                        if px < min_x {
                            min_x = px;
                        }
                        if px > max_x {
                            max_x = px;
                        }
                    }
                }
            }
            if max_x >= min_x {
                let ink_center = (min_x + max_x) / 2;
                (rw / 2) - ink_center
            } else {
                0
            }
        } else {
            0
        };

        if shadow {
            let sh_col = Rgb::new(0, 0, 0);
            for py in 0..rh {
                for px in 0..rw {
                    let si = ((py * rw + px) * 4) as usize;
                    let lum = (src[si].max(src[si + 1]).max(src[si + 2])) as f32 / 255.0;
                    if lum > 0.04 {
                        self.blend_px(
                            rect.left + px + x_shift + 1,
                            rect.top + py + 2,
                            sh_col,
                            lum * 0.52,
                        );
                    }
                }
            }
        }
        for py in 0..rh {
            for px in 0..rw {
                let si = ((py * rw + px) * 4) as usize;
                let lum = (src[si].max(src[si + 1]).max(src[si + 2])) as f32 / 255.0;
                if lum > 0.01 {
                    self.blend_px(rect.left + px + x_shift, rect.top + py, color, lum * fg_a);
                }
            }
        }

        let _ = SetTextCharacterExtra(scratch_dc, old_extra);
        let _ = SelectObject(scratch_dc, old_f);
        if let Some(kh_h) = temp_kh_font {
            let _ = DeleteObject(HGDIOBJ(kh_h.0));
        }
        let _ = SelectObject(scratch_dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(dib.0));
    }

    unsafe fn flush_to_layered_window(
        &self,
        hwnd: HWND,
        scratch_dc: HDC,
        const_alpha: u8,
        move_pos: Option<POINT>,
    ) {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.w,
                biHeight: -self.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(scratch_dc, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return;
        };
        if dib.is_invalid() || bits.is_null() {
            return;
        }
        std::ptr::copy_nonoverlapping(self.data.as_ptr(), bits as *mut u8, self.data.len());
        let old_bmp = SelectObject(scratch_dc, HGDIOBJ(dib.0));
        let pt_src = POINT { x: 0, y: 0 };
        let sz = SIZE {
            cx: self.w,
            cy: self.h,
        };
        let blend = BLENDFUNCTION {
            BlendOp: windows::Win32::Graphics::Gdi::AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: const_alpha,
            AlphaFormat: windows::Win32::Graphics::Gdi::AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            HDC::default(),
            move_pos.as_ref().map(|p| p as *const POINT),
            Some(&sz),
            scratch_dc,
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        let _ = SelectObject(scratch_dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(dib.0));
    }
}

// ============================================================================
// GDI helpers (used by Desk widget hosting native EDIT controls)
// ============================================================================

unsafe fn draw_line(hdc: HDC, x1: i32, y1: i32, x2: i32, y2: i32, color: COLORREF, width: i32) {
    let pen = CreatePen(PS_SOLID, width, color);
    let old = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = MoveToEx(hdc, x1, y1, None);
    let _ = LineTo(hdc, x2, y2);
    let _ = SelectObject(hdc, old);
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn draw_rounded_box(
    hdc: HDC,
    r: RECT,
    radius: i32,
    fill: COLORREF,
    border: COLORREF,
    border_w: i32,
) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, border_w, border);
    let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn draw_chamfer_frame(
    hdc: HDC,
    w: i32,
    h: i32,
    cut: i32,
    fill: COLORREF,
    border: COLORREF,
    border_w: i32,
) {
    let pts = [
        POINT { x: 0, y: 0 },
        POINT { x: w - cut, y: 0 },
        POINT { x: w - 1, y: cut },
        POINT { x: w - 1, y: h - 1 },
        POINT { x: cut, y: h - 1 },
        POINT { x: 0, y: h - cut },
    ];
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, border_w, border);
    let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = Polygon(hdc, &pts);
    let _ = SelectObject(hdc, old_b);
    let _ = SelectObject(hdc, old_p);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(pen.0));
}

unsafe fn draw_desk_aa_ring(
    hdc: HDC,
    cx: i32,
    cy: i32,
    diameter: i32,
    thickness: f32,
    frac: f32,
    bg: Rgb,
    bg2: Rgb,
    win_h: i32,
    gradient: bool,
    track: Rgb,
    accent: Rgb,
    segmented: bool,
    scanline: Option<(Rgb, i32)>,
) {
    let d = diameter.max(16);
    let top_y = cy - d / 2;
    let sc_step = scanline.map(|(_, st)| st.max(2)).unwrap_or(0);
    let sc_col = scanline.map(|(c, _)| c).unwrap_or(bg);

    let half = d as f32 * 0.5;
    let r_mid = half - thickness * 0.5 - 1.5;
    let r_half = thickness * 0.5;
    let clamped = frac.clamp(0.0, 1.0);
    let target_angle = clamped * std::f32::consts::TAU;

    let mut pixels = vec![0u8; (d * d * 4) as usize];
    for py in 0..d {
        let dy = (py as f32 + 0.5) - half;
        let wy = top_y + py;
        let base_c = if gradient && win_h > 1 {
            bg.mix(bg2, wy as f32 / win_h as f32)
        } else {
            bg
        };
        let p_base = if sc_step > 0 && wy % sc_step == 0 {
            sc_col
        } else {
            base_c
        };
        for px in 0..d {
            let dx = (px as f32 + 0.5) - half;
            let dist = (dx * dx + dy * dy).sqrt();
            let ring_cov = (r_half + 0.7 - (dist - r_mid).abs()).clamp(0.0, 1.0);

            let mut out = p_base;
            if ring_cov > 0.0 {
                let mut angle = dy.atan2(dx) + std::f32::consts::FRAC_PI_2;
                if angle < 0.0 {
                    angle += std::f32::consts::TAU;
                }
                let seg_gap = segmented && (angle / (std::f32::consts::TAU / 24.0)).fract() > 0.76;
                if !seg_gap {
                    let fg = if clamped > 0.0 && angle <= target_angle {
                        accent
                    } else {
                        track
                    };
                    out = p_base.mix(fg, ring_cov);
                }
            }
            let idx = ((py * d + px) * 4) as usize;
            pixels[idx] = out.b;
            pixels[idx + 1] = out.g;
            pixels[idx + 2] = out.r;
            pixels[idx + 3] = 255;
        }
    }

    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: d,
            biHeight: -d,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let _ = SetDIBitsToDevice(
        hdc,
        cx - d / 2,
        top_y,
        d as u32,
        d as u32,
        0,
        0,
        0,
        d as u32,
        pixels.as_ptr() as *const _,
        &info,
        DIB_RGB_COLORS,
    );
}

unsafe fn draw_label(
    hdc: HDC,
    font: HFONT,
    text: &str,
    mut rect: RECT,
    color: COLORREF,
    flags: u32,
) {
    let old_f = SelectObject(hdc, HGDIOBJ(font.0));
    SetTextColor(hdc, color);
    let _ = SetBkMode(hdc, TRANSPARENT);
    let mut wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
    let _ = DrawTextW(
        hdc,
        &mut wide,
        &mut rect,
        windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(flags | DT_NOPREFIX.0),
    );
    let _ = SelectObject(hdc, old_f);
}

unsafe fn read_edit_text(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let got = GetWindowTextW(hwnd, &mut buf);
    String::from_utf16_lossy(&buf[..got.max(0) as usize])
}

fn format_clock_full(
    clock_24h: bool,
    show_seconds: bool,
    khmer: bool,
) -> (String, String, String, String, &'static str, u16) {
    let st = unsafe { GetLocalTime() };
    let hh = if clock_24h {
        fmt_num(format!("{:02}", st.wHour), khmer)
    } else {
        let h12 = match st.wHour % 12 {
            0 => 12,
            v => v,
        };
        fmt_num(format!("{:02}", h12), khmer)
    };
    let mm = fmt_num(format!("{:02}", st.wMinute), khmer);
    let ss = fmt_num(format!("{:02}", st.wSecond), khmer);
    let time = if clock_24h {
        if show_seconds {
            format!("{hh}:{mm}:{ss}")
        } else {
            format!("{hh}:{mm}")
        }
    } else {
        let suffix = if khmer {
            if st.wHour < 12 { "ព្រឹក" } else { "ល្ងាច" }
        } else if st.wHour < 12 {
            "AM"
        } else {
            "PM"
        };
        if show_seconds {
            format!("{hh}:{mm}:{ss} {suffix}")
        } else {
            format!("{hh}:{mm} {suffix}")
        }
    };
    let day_name = if khmer {
        weekday_kh(st.wDayOfWeek)
    } else {
        match st.wDayOfWeek {
            0 => "SUNDAY",
            1 => "MONDAY",
            2 => "TUESDAY",
            3 => "WEDNESDAY",
            4 => "THURSDAY",
            5 => "FRIDAY",
            _ => "SATURDAY",
        }
    };
    let date = if khmer {
        format!(
            "{} {} {}",
            fmt_num(st.wDay.to_string(), true),
            month_kh(st.wMonth),
            fmt_num(st.wYear.to_string(), true)
        )
    } else {
        let month_full = match st.wMonth {
            1 => "JANUARY",
            2 => "FEBRUARY",
            3 => "MARCH",
            4 => "APRIL",
            5 => "MAY",
            6 => "JUNE",
            7 => "JULY",
            8 => "AUGUST",
            9 => "SEPTEMBER",
            10 => "OCTOBER",
            11 => "NOVEMBER",
            _ => "DECEMBER",
        };
        format!("{} {month_full}, {}", st.wDay, st.wYear)
    };
    (time, hh, mm, date, day_name, st.wSecond)
}

fn format_mm_ss(secs: u32) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

unsafe fn apply_desk_region(hwnd: HWND, w: i32, h: i32, style: WidgetStyle, scale: f32) {
    let rgn = if matches!(style, WidgetStyle::Cyber | WidgetStyle::Mecha) {
        let cut = sc(14, scale);
        let pts = [
            POINT { x: 0, y: 0 },
            POINT { x: w - cut, y: 0 },
            POINT { x: w + 1, y: cut },
            POINT { x: w + 1, y: h + 1 },
            POINT { x: cut, y: h + 1 },
            POINT { x: 0, y: h - cut },
        ];
        CreatePolygonRgn(&pts, WINDING)
    } else if matches!(style, WidgetStyle::Manga | WidgetStyle::Minecraft | WidgetStyle::Pop) {
        CreateRoundRectRgn(0, 0, w + 1, h + 1, 0, 0)
    } else if style == WidgetStyle::Retro {
        CreateRoundRectRgn(0, 0, w + 1, h + 1, sc(6, scale), sc(6, scale))
    } else {
        CreateRoundRectRgn(0, 0, w + 1, h + 1, sc(16, scale), sc(16, scale))
    };
    if !rgn.is_invalid() {
        let _ = SetWindowRgn(hwnd, rgn, true);
    }
}

impl WidgetShared {
    fn eff_scale_for(&self, kind: WidgetKind) -> f32 {
        let pct = self.cfg.effective_scale(self.placement_for(kind));
        self.dpi_scale * (pct as f32 / 100.0)
    }

    fn style_for(&self, kind: WidgetKind) -> WidgetStyle {
        self.cfg.effective_style(self.placement_for(kind))
    }

    fn palette_for_kind(&self, kind: WidgetKind) -> Palette {
        let place = self.placement_for(kind);
        let mut pal = palette_for(
            self.cfg.effective_style(place),
            self.cfg.effective_accent(place),
        );
        pal.frameless = self.cfg.effective_frameless(place, pal.frameless);
        pal
    }

    fn ensure_fonts(&mut self, kind: WidgetKind) -> &Fonts {
        let place = self.placement_for(kind);
        let style = self.cfg.effective_style(place);
        let font_ov = self.cfg.effective_font(place);
        let scale = self.eff_scale_for(kind);
        let key = (style, font_ov, (scale * 100.0).round() as u32);
        let slot_i = kind.idx();
        let needs_rebuild = match self.font_slots[slot_i] {
            Some(ref slot) => slot.key != key,
            None => true,
        };
        if needs_rebuild {
            unsafe {
                if let Some(old) = self.font_slots[slot_i].take() {
                    delete_fonts(&old.fonts);
                }
                let fonts = build_fonts(style, font_ov, scale, kind.is_layered_dib());
                self.font_slots[slot_i] = Some(FontSlot { key, fonts });
            }
        }
        &self.font_slots[slot_i].as_ref().unwrap().fonts
    }

    fn refresh_desk_resources(&mut self) {
        let style = self.style_for(WidgetKind::Desk);
        let font_ov = self.cfg.effective_font(&self.cfg.desk);
        let pal = self.palette_for_kind(WidgetKind::Desk);
        let _ = self.ensure_fonts(WidgetKind::Desk);
        if self.applied_desk_style != style
            || self.applied_desk_font != font_ov
            || self.cfg.effective_accent(&self.cfg.desk).is_some()
        {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.desk_brush.0));
                self.desk_brush = CreateSolidBrush(pal.input.to_colorref());
                if let Some(ref slot) = self.font_slots[WidgetKind::Desk.idx()] {
                    if !self.note_edit.is_invalid() {
                        let _ = SendMessageW(
                            self.note_edit,
                            WM_SETFONT,
                            WPARAM(slot.fonts.small.0 as usize),
                            LPARAM(1),
                        );
                    }
                    if !self.todo_edit.is_invalid() {
                        let _ = SendMessageW(
                            self.todo_edit,
                            WM_SETFONT,
                            WPARAM(slot.fonts.small.0 as usize),
                            LPARAM(1),
                        );
                    }
                }
            }
            self.applied_desk_style = style;
            self.applied_desk_font = font_ov;
        }

        let n_style = self.style_for(WidgetKind::Note);
        let n_font = self.cfg.effective_font(&self.cfg.note);
        let n_pal = self.palette_for_kind(WidgetKind::Note);
        let _ = self.ensure_fonts(WidgetKind::Note);
        if self.applied_note_style != n_style
            || self.applied_note_font != n_font
            || self.cfg.effective_accent(&self.cfg.note).is_some()
        {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.note_brush.0));
                self.note_brush = CreateSolidBrush(n_pal.input.to_colorref());
                if let Some(ref slot) = self.font_slots[WidgetKind::Note.idx()] {
                    if !self.standalone_note_edit.is_invalid() {
                        let _ = SendMessageW(
                            self.standalone_note_edit,
                            WM_SETFONT,
                            WPARAM(slot.fonts.small.0 as usize),
                            LPARAM(1),
                        );
                    }
                }
            }
            self.applied_note_style = n_style;
            self.applied_note_font = n_font;
        }

        let t_style = self.style_for(WidgetKind::Todo);
        let t_font = self.cfg.effective_font(&self.cfg.todo);
        let t_pal = self.palette_for_kind(WidgetKind::Todo);
        let _ = self.ensure_fonts(WidgetKind::Todo);
        if self.applied_todo_style != t_style
            || self.applied_todo_font != t_font
            || self.cfg.effective_accent(&self.cfg.todo).is_some()
        {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.todo_brush.0));
                self.todo_brush = CreateSolidBrush(t_pal.input.to_colorref());
                if let Some(ref slot) = self.font_slots[WidgetKind::Todo.idx()] {
                    if !self.standalone_todo_edit.is_invalid() {
                        let _ = SendMessageW(
                            self.standalone_todo_edit,
                            WM_SETFONT,
                            WPARAM(slot.fonts.small.0 as usize),
                            LPARAM(1),
                        );
                    }
                }
            }
            self.applied_todo_style = t_style;
            self.applied_todo_font = t_font;
        }
    }

    fn hwnd_for(&self, kind: WidgetKind) -> HWND {
        match kind {
            WidgetKind::Clock => self.clock_hwnd,
            WidgetKind::SysMon => self.sysmon_hwnd,
            WidgetKind::Media => self.media_hwnd,
            WidgetKind::Visualizer => self.visualizer_hwnd,
            WidgetKind::Desk => self.desk_hwnd,
            WidgetKind::Note => self.note_hwnd,
            WidgetKind::Todo => self.todo_hwnd,
            WidgetKind::Pomodoro => self.pomo_hwnd,
            WidgetKind::Network => self.network_hwnd,
            WidgetKind::Gpu => self.gpu_hwnd,
            WidgetKind::Dock => self.dock_hwnd,
            WidgetKind::Photo => self.photo_hwnd,
        }
    }

    fn placement_for(&self, kind: WidgetKind) -> &crate::config::WidgetPlacement {
        match kind {
            WidgetKind::Clock => &self.cfg.clock,
            WidgetKind::SysMon => &self.cfg.sysmon,
            WidgetKind::Media => &self.cfg.media,
            WidgetKind::Visualizer => &self.cfg.visualizer,
            WidgetKind::Desk => &self.cfg.desk,
            WidgetKind::Note => &self.cfg.note,
            WidgetKind::Todo => &self.cfg.todo,
            WidgetKind::Pomodoro => &self.cfg.pomodoro,
            WidgetKind::Network => &self.cfg.network,
            WidgetKind::Gpu => &self.cfg.gpu,
            WidgetKind::Dock => &self.cfg.dock,
            WidgetKind::Photo => &self.cfg.photo,
        }
    }

    fn sample_system_stats(&mut self) {
        unsafe {
            let mut idle = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() {
                let i = filetime_u64(idle);
                let t = filetime_u64(kernel).saturating_add(filetime_u64(user));
                if let Some(prev) = self.cpu_prev.replace(CpuPrev { idle: i, total: t }) {
                    let dt = t.saturating_sub(prev.total);
                    let di = i.saturating_sub(prev.idle);
                    if dt > 0 {
                        let busy = dt.saturating_sub(di);
                        self.cpu_pct = ((busy * 100) / dt).min(100) as u32;
                    }
                }
            }

            let mut mem = MEMORYSTATUSEX {
                dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            if GlobalMemoryStatusEx(&mut mem).is_ok() && mem.ullTotalPhys > 0 {
                let total_gb = mem.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0);
                let used_gb = mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys) as f64
                    / (1024.0 * 1024.0 * 1024.0);
                self.ram_total_gb = total_gb as f32;
                self.ram_used_gb = used_gb as f32;
                self.ram_pct = mem.dwMemoryLoad.min(100);
            }
        }
        // Sample fixed drives on first run and every 10 ticks (~10s) to avoid disk churn.
        if self.drive_tick_counter == 0 || self.drives.is_empty() {
            self.drives = sample_fixed_drives();
            self.drive_tick_counter = 10;
        } else {
            self.drive_tick_counter = self.drive_tick_counter.saturating_sub(1);
        }
    }

    fn tick_pomodoro(&mut self) -> bool {
        if !self.pomo.running {
            self.pomo.last_tick = None;
            return false;
        }
        let now = Instant::now();
        let elapsed = match self.pomo.last_tick {
            Some(prev) => {
                let secs = now.saturating_duration_since(prev).as_secs();
                if secs == 0 {
                    return false;
                }
                self.pomo.last_tick = Some(prev + std::time::Duration::from_secs(secs));
                secs.min(3600) as u32
            }
            None => {
                self.pomo.last_tick = Some(now);
                return false;
            }
        };

        if elapsed >= self.pomo.remaining_secs {
            self.pomo.running = false;
            self.pomo.last_tick = None;
            unsafe {
                let _ = MessageBeep(MB_ICONINFORMATION);
            }
            if self.pomo.is_break {
                self.pomo.is_break = false;
                self.pomo.remaining_secs = self.cfg.pomodoro_minutes.max(1) * 60;
                self.pomo.done_banner = Some("Break done");
            } else {
                self.pomo.is_break = true;
                self.pomo.remaining_secs = self.cfg.break_minutes.max(1) * 60;
                self.pomo.done_banner = Some("Focus complete");
            }
        } else {
            self.pomo.remaining_secs -= elapsed;
        }
        true
    }

    fn notify_save(&mut self) {
        self.dirty_config = true;
        unsafe {
            let _ = PostMessageW(self.control_hwnd, WM_APP_WIDGET_SAVE, WPARAM(0), LPARAM(0));
        }
    }

    fn sync_desk_controls(&mut self) {
        if self.desk_hwnd.is_invalid() {
            return;
        }
        let scale = self.eff_scale_for(WidgetKind::Desk);
        let (bw, bh) = base_size(WidgetKind::Desk, self.style_for(WidgetKind::Desk));
        let dw = sc(bw, scale);
        let dh = sc(bh, scale);
        let pad = sc(12, scale);
        let show_note = self.cfg.desk.enabled && !self.cfg.edit_mode && self.cfg.desk_tab == 0;
        let show_todo = self.cfg.desk.enabled && !self.cfg.edit_mode && self.cfg.desk_tab == 1;
        unsafe {
            if !self.note_edit.is_invalid() {
                let _ = MoveWindow(
                    self.note_edit,
                    pad,
                    sc(52, scale),
                    dw - pad * 2,
                    dh - sc(80, scale),
                    false,
                );
                if show_note {
                    self.syncing_note_text = true;
                    let win_text = self.cfg.note_text.replace('\n', "\r\n");
                    let current = read_edit_text(self.note_edit);
                    if current != win_text {
                        let wide = to_wide(&win_text);
                        let _ = SetWindowTextW(self.note_edit, PCWSTR(wide.as_ptr()));
                    }
                    self.syncing_note_text = false;
                    let _ = ShowWindow(self.note_edit, SW_SHOWNOACTIVATE);
                } else {
                    let _ = ShowWindow(self.note_edit, SW_HIDE);
                }
            }
            if !self.todo_edit.is_invalid() {
                let _ = MoveWindow(
                    self.todo_edit,
                    pad,
                    dh - sc(38, scale),
                    dw - pad * 2 - sc(36, scale),
                    sc(26, scale),
                    false,
                );
                let _ = ShowWindow(
                    self.todo_edit,
                    if show_todo {
                        SW_SHOWNOACTIVATE
                    } else {
                        SW_HIDE
                    },
                );
            }
        }
    }

    // ------------------------------------------------------------------------
    // Layered RGBA Canvas rendering (Clock, SysMon, Media)
    // ------------------------------------------------------------------------

    fn paint_layered_backdrop(&self, cv: &mut RgbaCanvas, pal: &Palette, scale: f32) {
        let w = cv.w;
        let h = cv.h;
        let edit_border = Rgb::new(232, 106, 31);

        if pal.frameless {
            if self.cfg.edit_mode {
                cv.fill_rounded_rect(0, 0, w, h, sc(14, scale) as f32, pal.bg, 110);
                cv.stroke_rounded_rect(
                    0,
                    0,
                    w,
                    h,
                    sc(14, scale) as f32,
                    2.0,
                    edit_border,
                    edit_border,
                    235,
                );
            }
            return;
        }

        let border = if self.cfg.edit_mode {
            edit_border
        } else {
            pal.border
        };
        let bw = if self.cfg.edit_mode {
            (2.0 * scale).max(2.0)
        } else {
            1.2
        };

        if pal.chamfer && !pal.mecha {
            cv.fill_chamfer(sc(14, scale) as f32, pal.bg, 245, border, bw);
            cv.draw_scanlines(sc(4, scale).max(3), Rgb::new(14, 28, 44), 120);
            let bl = sc(14, scale);
            cv.fill_rect(2, 2, bl, 4, pal.accent, 255);
            cv.fill_rect(2, 2, 4, bl, pal.accent, 255);
            cv.fill_rect(w - bl, h - 4, w - 2, h - 2, pal.accent2, 255);
            cv.fill_rect(w - 4, h - bl, w - 2, h - 2, pal.accent2, 255);
        } else if pal.robik {
            let rad = sc(14, scale) as f32;
            cv.fill_rounded_rect_grad(0, 0, w, h, rad, pal.bg, pal.bg2, 245, false);
            // Signature Robik top ribbon clipped strictly inside the rounded card SDF.
            let ribbon_h = sc(5, scale).max(4);
            let cx = w as f32 * 0.5;
            let cy = h as f32 * 0.5;
            for ry in 0..ribbon_h {
                let py = ry as f32 + 0.5;
                for rx in 0..w {
                    let px = rx as f32 + 0.5;
                    let sd = sd_rounded_box(px, py, cx, cy, cx, cy, rad);
                    let cov = (0.7 - sd).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let t = rx as f32 / w.max(1) as f32;
                        cv.blend_px(rx, ry, pal.accent3.mix(pal.accent2, t), cov);
                    }
                }
            }
            // Soft right-edge warm glow wash (smooth horizontal fade, no sharp seam)
            let glow_w = sc(120, scale).min(w);
            let glow_h = sc(56, scale).min(h);
            for gy in 0..glow_h {
                let fy = 1.0 - (gy as f32 / glow_h as f32);
                for gx in 0..glow_w {
                    let fx = gx as f32 / glow_w as f32;
                    let a = (fx * fx * fy * fy * 0.14).clamp(0.0, 1.0);
                    if a > 0.004 {
                        let px = w - glow_w + gx;
                        let sd = sd_rounded_box(px as f32 + 0.5, gy as f32 + 0.5, cx, cy, cx, cy, rad);
                        if sd <= 0.0 {
                            cv.blend_px(px, gy, pal.accent.mix(pal.accent3, fx), a);
                        }
                    }
                }
            }
            // Subtle gloss hairline immediately beneath the top gradient ribbon
            cv.fill_rect(sc(14, scale), ribbon_h + 1, w - sc(14, scale), ribbon_h + 2, Rgb::new(255, 255, 255), 28);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw, border, pal.accent.mix(border, 0.5), 220);
        } else if pal.neon {
            let rad = sc(16, scale) as f32;
            cv.fill_rounded_rect_grad(0, 0, w, h, rad, pal.bg, pal.bg2, 245, false);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw.max(1.6), pal.accent, pal.accent2, 240);
            // Subtle top inner sheen
            cv.fill_rect(sc(18, scale), 2, w - sc(18, scale), 3, Rgb::new(255, 255, 255), 35);
        } else if pal.sakura {
            let rad = sc(16, scale) as f32;
            cv.fill_rounded_rect_grad(0, 0, w, h, rad, pal.bg, pal.bg2, 244, true);
            cv.draw_sakura_flower(w as f32 - sc(24, scale) as f32, sc(22, scale) as f32, sc(13, scale) as f32, 0.25, pal.accent, 115);
            cv.draw_sakura_flower(w as f32 - sc(48, scale) as f32, sc(42, scale) as f32, sc(7, scale) as f32, 0.9, pal.accent2, 95);
            cv.draw_sakura_flower(sc(22, scale) as f32, h as f32 - sc(20, scale) as f32, sc(9, scale) as f32, 0.6, pal.accent, 85);
            cv.draw_aa_capsule(w as f32 - sc(86, scale) as f32, sc(18, scale) as f32, w as f32 - sc(80, scale) as f32, sc(21, scale) as f32, 2.2, pal.accent2, 120);
            cv.draw_aa_capsule(sc(52, scale) as f32, h as f32 - sc(16, scale) as f32, sc(58, scale) as f32, h as f32 - sc(19, scale) as f32, 1.8, pal.accent, 110);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw.max(1.2), pal.border, pal.accent3, 215);
            cv.stroke_rounded_rect(sc(4, scale), sc(4, scale), w - sc(4, scale), h - sc(4, scale), (rad - 3.0).max(4.0), 0.9, pal.accent2, pal.accent, 90);
        } else if pal.manga {
            let off = sc(5, scale).max(4);
            let pw = w - off;
            let ph = h - off;
            cv.fill_rect(off, off, w, h, Rgb::new(14, 14, 18), 245);
            cv.fill_rect(0, 0, pw, ph, pal.bg, 252);
            cv.draw_manga_halftone(pw / 2, 2, pw - 2, ph / 2 + sc(16, scale), sc(6, scale).max(5), Rgb::new(28, 26, 32), 2.1 * scale);
            cv.fill_rect(0, 0, sc(8, scale).max(6), ph, pal.accent, 255);
            cv.stroke_rounded_rect(0, 0, pw, ph, 0.0, bw.max(2.6), Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
        } else if pal.mecha {
            cv.fill_chamfer(sc(12, scale) as f32, pal.bg, 248, border, bw.max(1.5));
            let hz_h = sc(6, scale).max(5);
            cv.draw_hazard_stripes(sc(8, scale), h - hz_h - 3, w - sc(40, scale), h - 3, sc(6, scale), pal.accent, 220);
            cv.fill_rect(w - sc(38, scale), h - hz_h - 3, w - 4, h - 3, pal.accent2, 235);
            cv.fill_rect(w - sc(32, scale), 2, w - 2, 4, pal.accent2, 255);
        } else if pal.ghibli {
            let rad = sc(14, scale) as f32;
            cv.fill_rounded_rect_grad(0, 0, w, h, rad, pal.bg, pal.bg2, 246, false);
            cv.draw_aa_circle_fill(w as f32 - sc(30, scale) as f32, sc(26, scale) as f32, sc(16, scale) as f32, pal.accent, 22);
            cv.draw_aa_circle_fill(w as f32 - sc(30, scale) as f32, sc(26, scale) as f32, 2.6 * scale, pal.accent, 190);
            cv.draw_aa_circle_fill(sc(34, scale) as f32, h as f32 - sc(26, scale) as f32, sc(12, scale) as f32, pal.accent2, 22);
            cv.draw_aa_circle_fill(sc(34, scale) as f32, h as f32 - sc(26, scale) as f32, 2.0 * scale, pal.accent2, 175);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw.max(1.4), pal.border, pal.accent2, 225);
            cv.stroke_rounded_rect(sc(5, scale), sc(5, scale), w - sc(5, scale), h - sc(5, scale), (rad - 4.0).max(4.0), 0.9, pal.accent, pal.border, 120);
            let dc = sc(10, scale) as f32;
            cv.draw_diamond(dc, dc, sc(3, scale) as f32, pal.accent, 220);
            cv.draw_diamond(w as f32 - dc, dc, sc(3, scale) as f32, pal.accent, 220);
            cv.draw_diamond(dc, h as f32 - dc, sc(3, scale) as f32, pal.accent2, 200);
            cv.draw_diamond(w as f32 - dc, h as f32 - dc, sc(3, scale) as f32, pal.accent2, 200);
        } else if pal.vapor {
            // Retro 80s synthwave window: sharp outer frame + gradient Win95 titlebar + sunset horizon & cyan grid
            let rad = sc(4, scale) as f32;
            cv.fill_rounded_rect_grad(0, 0, w, h, rad, pal.bg, pal.bg2, 248, false);
            let tb_h = sc(21, scale);
            cv.draw_win95_titlebar(2, 2, w - 2, tb_h, pal.accent, pal.accent2, scale);
            let sun_r = (h as f32 * 0.24).min(sc(28, scale) as f32);
            cv.draw_vapor_sun(w as f32 * 0.5, tb_h as f32 + sun_r * 1.15, sun_r);
            // Soft twilight scrim below titlebar so foreground digits stay crisp over the orb
            cv.fill_rect(2, tb_h, w - 2, h - 2, Rgb::new(22, 10, 46), 118);
            cv.draw_vapor_grid(h - sc(26, scale), h - 3, pal.accent2, 138);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw.max(1.8), pal.accent, pal.accent2, 245);
        } else if pal.summer {
            // Tropical Beach Postcard / Boarding Pass with true transparent side ticket notches + ocean waves
            let rad = sc(18, scale) as f32;
            cv.fill_rounded_rect_grad(0, 0, w, h, rad, pal.bg, pal.bg2, 248, false);
            // Warm upper sunlit wash
            cv.fill_rounded_rect_grad(
                sc(6, scale),
                sc(3, scale),
                w - sc(6, scale),
                sc(28, scale),
                (rad - 4.0).max(6.0),
                pal.accent3,
                pal.bg,
                34,
                false,
            );
            cv.draw_summer_waves(h - sc(30, scale), pal.accent2, pal.accent3, rad);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw.max(1.4), pal.accent3, pal.accent2, 225);
            // Carve true per-pixel alpha boarding-pass notches on left and right edges
            let notch_r = sc(7, scale) as f32;
            let notch_y = h as f32 * 0.52;
            cv.punch_circle_notch(0.0, notch_y, notch_r);
            cv.punch_circle_notch(w as f32, notch_y, notch_r);
            cv.draw_aa_arc(0.0, notch_y, notch_r, 1.3, 270.0, 180.0, 1.0, pal.border, 220, pal.accent3, pal.accent2);
            cv.draw_aa_arc(w as f32, notch_y, notch_r, 1.3, 90.0, 180.0, 1.0, pal.border, 220, pal.accent2, pal.accent3);
        } else if pal.minecraft {
            // Classic chunky Minecraft 3D stone-beveled inventory panel + pixel grass rim
            cv.fill_rect(0, 0, w, h, pal.bg, 252);
            cv.draw_minecraft_grass_rim(Rgb::new(92, 178, 56), Rgb::new(118, 210, 74), Rgb::new(112, 76, 46));
            // 3px outer stone bevel (light top/left, dark bottom/right)
            cv.fill_rect(0, 0, w, 3, Rgb::new(186, 192, 180), 240);
            cv.fill_rect(0, 0, 3, h, Rgb::new(172, 178, 168), 230);
            cv.fill_rect(0, h - 3, w, h, Rgb::new(14, 14, 14), 250);
            cv.fill_rect(w - 3, 0, w, h, Rgb::new(14, 14, 14), 250);
            cv.stroke_rounded_rect(3, 3, w - 3, h - 3, 0.0, 1.2, Rgb::new(66, 62, 58), Rgb::new(26, 24, 22), 235);
        } else if pal.y2k {
            // 2000s Liquid Chrome MP3 Capsule: super-rounded pill shell + smooth fading glass dome + starbursts
            let rad = sc(24, scale).min(h / 2 - 2) as f32;
            cv.fill_rounded_rect_grad(0, 0, w, h, rad, pal.bg, pal.bg2, 248, false);
            // Smooth top glass dome sheen fading to 0 so no hard edge cuts across digits or bubbles
            let dome_h = (h as f32 * 0.44).round() as i32;
            let cx = w as f32 * 0.5;
            let cy = h as f32 * 0.5;
            for gy in 2..dome_h.min(h) {
                let fy = 1.0 - (gy - 2) as f32 / (dome_h - 2).max(1) as f32;
                let a = fy * fy * 0.22;
                if a <= 0.004 {
                    continue;
                }
                let py = gy as f32 + 0.5;
                let col = Rgb::new(150, 198, 245).mix(Rgb::new(240, 248, 255), fy);
                for gx in 2..(w - 2) {
                    let sd = sd_rounded_box(gx as f32 + 0.5, py, cx, cy, cx - 2.0, cy - 2.0, (rad - 2.0).max(4.0));
                    let cov = (0.7 - sd).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        cv.blend_px(gx, gy, col, cov * a);
                    }
                }
            }
            cv.draw_starburst(w as f32 - sc(24, scale) as f32, sc(22, scale) as f32, sc(11, scale) as f32, pal.accent3, 235);
            cv.draw_starburst(w as f32 - sc(42, scale) as f32, sc(32, scale) as f32, sc(5, scale) as f32, pal.accent2, 215);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw.max(2.0), Rgb::new(226, 240, 255), pal.accent, 245);
            cv.stroke_rounded_rect(sc(3, scale), sc(3, scale), w - sc(3, scale), h - sc(3, scale), (rad - 2.5).max(6.0), 1.0, pal.accent2, pal.accent3, 120);
        } else if pal.pop {
            // Warhol / Lichtenstein Pop Art: bold dual color-block + Ben-Day polka dots + hot-pink drop shadow
            let off = sc(6, scale).max(5);
            let pw = w - off;
            let ph = h - off;
            cv.fill_rect(off, off, w, h, pal.accent, 252);
            cv.fill_rect(0, 0, pw, ph, pal.bg, 254);
            // Ben-Day cyan polka dot field across right half
            cv.draw_polka_dots(pw / 2, sc(8, scale), pw - sc(6, scale), ph - sc(8, scale), sc(9, scale), 1.7 * scale, pal.accent2, 95);
            cv.stroke_rounded_rect(0, 0, pw, ph, 0.0, bw.max(2.8), Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
        } else if pal.lofi {
            // Cozy Rainy Windowpane: deep indigo dusk + faint glass mullions + warm amber bottom-left lamp glow
            let rad = sc(12, scale) as f32;
            cv.fill_rounded_rect_grad(0, 0, w, h, rad, pal.bg, pal.bg2, 248, false);
            // Subtle windowpane crossbars
            let mx = (w as f32 * 0.66) as i32;
            let my = sc(34, scale);
            cv.fill_rect(mx, 3, mx + 2, h - 3, Rgb::new(72, 64, 108), 55);
            cv.fill_rect(3, my, w - 3, my + 2, Rgb::new(72, 64, 108), 55);
            // Warm cozy desk-lamp glow in bottom-left
            cv.draw_aa_circle_fill(sc(34, scale) as f32, h as f32 - sc(18, scale) as f32, sc(42, scale) as f32, pal.accent, 22);
            cv.draw_aa_circle_fill(sc(34, scale) as f32, h as f32 - sc(18, scale) as f32, sc(18, scale) as f32, pal.accent3, 24);
            cv.draw_lofi_rain(pal.accent2);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw.max(1.3), pal.border, pal.accent, 210);
        } else if pal.nordic {
            // Scandinavian Architectural Grid Card: crisp matte Polar Night slate (r=6), razor-thin border + left frost stitch
            let rad = sc(6, scale) as f32;
            cv.fill_rounded_rect(0, 0, w, h, rad, pal.bg, 246);
            // Minimalist left ice-blue vertical stitch
            cv.fill_rect(0, sc(14, scale), sc(3, scale).max(3), h - sc(14, scale), pal.accent, 240);
            // Subtle architectural corner tick top-right
            let tx = w - sc(14, scale);
            let ty = sc(14, scale);
            cv.fill_rect(tx - sc(5, scale), ty, tx + sc(5, scale), ty + 1, pal.border, 180);
            cv.fill_rect(tx, ty - sc(5, scale), tx + 1, ty + sc(5, scale), pal.border, 180);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw.max(1.0), pal.border, pal.border, 210);
        } else if pal.retro {
            let rad = sc(6, scale) as f32;
            cv.fill_rounded_rect(0, 0, w, h, rad, pal.bg, 246);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw, border, border, 235);
            cv.stroke_rounded_rect(
                sc(4, scale),
                sc(4, scale),
                w - sc(4, scale),
                h - sc(4, scale),
                sc(4, scale) as f32,
                1.0,
                Rgb::new(82, 52, 24),
                Rgb::new(82, 52, 24),
                200,
            );
            cv.draw_scanlines(sc(4, scale).max(3), Rgb::new(34, 24, 14), 95);
        } else {
            // Obsidian
            let rad = sc(16, scale) as f32;
            cv.fill_rounded_rect(0, 0, w, h, rad, pal.bg, 242);
            cv.fill_rect(sc(18, scale), 2, w - sc(18, scale), 3, Rgb::new(255, 255, 255), 22);
            cv.stroke_rounded_rect(0, 0, w, h, rad, bw, border, border, 220);
        }
    }

    fn render_clock_canvas(&mut self, cv: &mut RgbaCanvas) {
        let pal = self.palette_for_kind(WidgetKind::Clock);
        let scale = self.eff_scale_for(WidgetKind::Clock);
        let w = cv.w;
        let h = cv.h;
        let pad = sc(18, scale);
        self.paint_layered_backdrop(cv, &pal, scale);

        let khmer = self.cfg.khmer_numerals;
        let (time_s, hh, mm, date_s, day_name, sec) =
            format_clock_full(self.cfg.clock_24h, self.cfg.clock_show_seconds, khmer);
        let _ = self.ensure_fonts(WidgetKind::Clock);
        let fonts = self.font_slots[WidgetKind::Clock.idx()].as_ref().unwrap();
        let f = &fonts.fonts;
        let sdc = self.scratch_dc;

        unsafe {
            if pal.mond {
                // Authentic Rainmeter Mond editorial floating typography (no card box!)
                let top_tag = if self.cfg.edit_mode {
                    "DRAG CLOCK"
                } else {
                    day_name
                };
                cv.draw_alpha_text(
                    sdc,
                    f.hero,
                    top_tag,
                    mk_rect(sc(8, scale), sc(10, scale), w - sc(8, scale), sc(58, scale)),
                    pal.text,
                    255,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(7, scale),
                    true,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &date_s,
                    mk_rect(sc(8, scale), sc(58, scale), w - sc(8, scale), sc(78, scale)),
                    pal.text_sec,
                    235,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    true,
                );
                let line_y = sc(96, scale);
                cv.fill_rect(sc(42, scale), line_y, sc(84, scale), line_y + 1, pal.accent, 140);
                cv.fill_rect(w - sc(84, scale), line_y, w - sc(42, scale), line_y + 1, pal.accent, 140);
                cv.draw_alpha_text(
                    sdc,
                    f.title,
                    &time_s,
                    mk_rect(sc(86, scale), sc(82, scale), w - sc(86, scale), sc(110, scale)),
                    pal.text,
                    250,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    true,
                );
            } else if pal.minimal {
                // Frameless Swiss typographic clock: giant hairline time + vertical stem + stacked date
                let stem_x = w - sc(102, scale);
                cv.draw_alpha_text(
                    sdc,
                    f.num_xl,
                    &time_s,
                    mk_rect(sc(10, scale), sc(8, scale), stem_x - sc(14, scale), h - sc(10, scale)),
                    pal.text,
                    255,
                    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    true,
                );
                cv.fill_rounded_rect(
                    stem_x,
                    sc(20, scale),
                    stem_x + sc(2, scale).max(2),
                    h - sc(20, scale),
                    1.0,
                    pal.accent,
                    235,
                );
                let right_l = stem_x + sc(12, scale);
                let sday = short_day(day_name, khmer);
                let parts: Vec<&str> = date_s.split(' ').collect();
                let dm = if parts.len() >= 2 {
                    let m3: String = if khmer {
                        parts[1].to_string()
                    } else {
                        parts[1].chars().take(3).collect()
                    };
                    format!("{} {m3}", parts[0])
                } else {
                    date_s.clone()
                };
                let yr = parts.last().copied().unwrap_or("");
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    sday,
                    mk_rect(right_l, sc(20, scale), w - sc(8, scale), sc(38, scale)),
                    pal.accent,
                    245,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    true,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.title,
                    &dm,
                    mk_rect(right_l, sc(38, scale), w - sc(8, scale), sc(58, scale)),
                    pal.text,
                    245,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    true,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    yr,
                    mk_rect(right_l, sc(58, scale), w - sc(8, scale), sc(76, scale)),
                    pal.text_sec,
                    215,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(1, scale),
                    true,
                );
            } else if pal.robik {
                // Robik split-poster layout: oversized HH / :MM stack left, vertical hairline, info + sunset pill right
                let split_x = sc(142, scale);
                cv.draw_alpha_text(
                    sdc,
                    f.num_xl,
                    &hh,
                    mk_rect(pad, sc(12, scale), split_x - sc(6, scale), sc(60, scale)),
                    pal.text,
                    255,
                    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.num_xl,
                    &format!(":{mm}"),
                    mk_rect(pad, sc(60, scale), split_x - sc(6, scale), h - sc(12, scale)),
                    pal.accent,
                    255,
                    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                // Vertical gradient hairline divider
                let dy0 = sc(24, scale);
                let dy1 = h - sc(20, scale);
                for yy in dy0..dy1 {
                    let t = (yy - dy0) as f32 / (dy1 - dy0).max(1) as f32;
                    cv.fill_rect(split_x + sc(6, scale), yy, split_x + sc(8, scale), yy + 1, pal.accent3.mix(pal.accent2, t), 190);
                }
                let rx = split_x + sc(20, scale);
                cv.draw_alpha_text(
                    sdc,
                    f.title,
                    if self.cfg.edit_mode { "DRAG" } else { day_name },
                    mk_rect(rx, sc(24, scale), w - pad, sc(46, scale)),
                    pal.text,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(1, scale),
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    &date_s,
                    mk_rect(rx, sc(46, scale), w - pad, sc(68, scale)),
                    pal.text_sec,
                    235,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    false,
                );
                let pill_w = sc(96, scale);
                let pill_t = sc(76, scale);
                let pill_b = sc(98, scale);
                cv.fill_rounded_rect_grad(
                    rx,
                    pill_t,
                    rx + pill_w,
                    pill_b,
                    sc(11, scale) as f32,
                    pal.accent,
                    pal.accent3,
                    235,
                    true,
                );
                let pill_txt = format!("{:02} SEC  ·  {}", sec, if self.cfg.clock_24h { "24H" } else { "12H" });
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &pill_txt,
                    mk_rect(rx, pill_t, rx + pill_w, pill_b),
                    Rgb::new(18, 12, 16),
                    255,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
            } else if pal.neon {
                // Neon split deck: glowing circular AA seconds ring left, stacked HH / MM + date right
                let ring_cx = sc(66, scale);
                let ring_cy = h / 2;
                let ring_d = sc(84, scale);
                let sec_frac = sec as f32 / 59.0;
                cv.draw_aa_ring(
                    ring_cx,
                    ring_cy,
                    ring_d,
                    (5.0 * scale).max(3.5),
                    sec_frac,
                    pal.track,
                    190,
                    pal.accent2,
                    false,
                );
                cv.draw_aa_circle_stroke(
                    ring_cx as f32,
                    ring_cy as f32,
                    ring_d as f32 * 0.5 - sc(10, scale) as f32,
                    1.0,
                    pal.accent,
                    90,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.num_sm,
                    &format!(":{sec:02}"),
                    mk_rect(ring_cx - sc(32, scale), ring_cy - sc(16, scale), ring_cx + sc(32, scale), ring_cy + sc(6, scale)),
                    pal.accent2,
                    255,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    short_day(day_name, khmer),
                    mk_rect(ring_cx - sc(30, scale), ring_cy + sc(6, scale), ring_cx + sc(30, scale), ring_cy + sc(22, scale)),
                    pal.text_sec,
                    220,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    false,
                );

                let rx = sc(126, scale);
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "DRAG WIDGET" } else { "LOCAL TIME" },
                    mk_rect(rx, sc(16, scale), w - pad, sc(32, scale)),
                    pal.accent3,
                    240,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.num_xl,
                    &format!("{hh}:{mm}"),
                    mk_rect(rx, sc(28, scale), w - pad, sc(82, scale)),
                    pal.text,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    &date_s,
                    mk_rect(rx, sc(84, scale), w - pad, h - sc(16, scale)),
                    pal.text_sec,
                    235,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    false,
                );
            } else if pal.chamfer && !pal.mecha {
                // Cyber tactical HUD: top status strip + recessed display well + vertical 12-tick seconds tower
                let bar_y = sc(28, scale);
                cv.draw_aa_circle_fill(pad as f32 + 3.0, sc(16, scale) as f32, (2.8 * scale).max(2.0), pal.done, 255);
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "HUD // DRAG" } else { "CLK // LOCAL" },
                    mk_rect(pad + sc(10, scale), sc(8, scale), w - sc(80, scale), sc(24, scale)),
                    pal.accent,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &format!("{:02}s", sec),
                    mk_rect(w - sc(68, scale), sc(8, scale), w - pad, sc(24, scale)),
                    pal.accent2,
                    255,
                    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.fill_rect(pad, bar_y, w - pad, bar_y + 1, pal.border, 150);

                // Recessed readout box
                let well_r = w - sc(38, scale);
                cv.fill_rounded_rect(pad, sc(36, scale), well_r, sc(88, scale), 2.0, Rgb::new(4, 9, 16), 210);
                cv.stroke_rounded_rect(pad, sc(36, scale), well_r, sc(88, scale), 2.0, 1.0, pal.border, pal.accent, 110);
                cv.draw_alpha_text(
                    sdc,
                    f.num_xl,
                    &format!("{hh}:{mm}"),
                    mk_rect(pad + sc(8, scale), sc(36, scale), well_r - sc(8, scale), sc(88, scale)),
                    pal.text,
                    255,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    false,
                );

                // Vertical 12-segment seconds tower on right edge
                let tw_l = w - sc(28, scale);
                let tw_r = w - pad;
                let segs = 12i32;
                let lit = ((sec as f32 / 59.0) * segs as f32).round() as i32;
                let seg_h = sc(3, scale).max(2);
                let seg_gap = sc(2, scale).max(1);
                let tower_bot = sc(88, scale);
                for sg in 0..segs {
                    let sy1 = tower_bot - sg * (seg_h + seg_gap);
                    let sy0 = sy1 - seg_h;
                    if sy0 < sc(35, scale) {
                        break;
                    }
                    let c = if sg < lit {
                        pal.accent.mix(pal.accent2, sg as f32 / segs as f32)
                    } else {
                        pal.track
                    };
                    cv.fill_rect(tw_l, sy0, tw_r, sy1, c, if sg < lit { 255 } else { 140 });
                }

                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &format!("// {}  {}", short_day(day_name, khmer), date_s),
                    mk_rect(pad, sc(92, scale), w - pad, h - sc(6, scale)),
                    pal.text_sec,
                    230,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
            } else if pal.sakura {
                // Japanese Ema / Hanko Calendar: crimson right seal + slender vertical seconds pillar + serif time
                let seal_r = w - pad;
                let seal_l = seal_r - sc(38, scale);
                let seal_t = sc(18, scale);
                let seal_b = h - sc(18, scale);
                cv.fill_rounded_rect(seal_l, seal_t, seal_r, seal_b, sc(8, scale) as f32, pal.accent3, 240);
                cv.stroke_rounded_rect(seal_l + 2, seal_t + 2, seal_r - 2, seal_b - 2, sc(6, scale) as f32, 1.0, pal.accent2, pal.accent2, 190);
                cv.draw_alpha_text(sdc, f.time_md, weekday_jp(day_name), mk_rect(seal_l, seal_t + sc(6, scale), seal_r, seal_t + sc(48, scale)), Rgb::new(255, 248, 250), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, "曜", mk_rect(seal_l, seal_t + sc(46, scale), seal_r, seal_b - sc(6, scale)), pal.accent2, 240, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                // Vertical blossom seconds pillar immediately left of seal
                let pil_x = seal_l - sc(10, scale);
                let pil_h = (seal_b - seal_t).max(12);
                cv.fill_rounded_rect(pil_x, seal_t, pil_x + sc(4, scale).max(3), seal_b, 2.0, pal.track, 200);
                let pf = (pil_h as f32 * (sec as f32 / 59.0)).round() as i32;
                if pf > 2 {
                    cv.fill_rounded_rect_grad(pil_x, seal_b - pf, pil_x + sc(4, scale).max(3), seal_b, 2.0, pal.accent2, pal.accent3, 255, false);
                }

                let left_r = pil_x - sc(10, scale);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG" } else { "時刻 · SAKURA" }, mk_rect(pad, sc(14, scale), left_r, sc(30, scale)), pal.accent, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                cv.draw_alpha_text(sdc, f.num_xl, &time_s, mk_rect(pad, sc(28, scale), left_r, sc(80, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.fill_rect(pad, sc(84, scale), left_r, sc(85, scale), pal.border, 130);
                cv.draw_alpha_text(sdc, f.small, &format!("{day_name}  ·  {date_s}"), mk_rect(pad, sc(88, scale), left_r, h - sc(14, scale)), pal.text_sec, 238, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
            } else if pal.manga {
                // Comic Strip Clock: jagged action badge + oversized ink time + right speech-bubble seconds callout
                let pw = w - sc(5, scale).max(4);
                let ph = h - sc(5, scale).max(4);
                let badge_r = sc(94, scale);
                cv.fill_rect(sc(14, scale), sc(11, scale), badge_r, sc(28, scale), pal.accent, 255);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG!" } else { "NOW!!" }, mk_rect(sc(14, scale), sc(11, scale), badge_r, sc(28, scale)), Rgb::new(255, 252, 246), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                // Speech-bubble seconds callout on upper right
                let sb_l = pw - sc(64, scale);
                let sb_t = sc(12, scale);
                let sb_r = pw - sc(12, scale);
                let sb_b = sc(40, scale);
                cv.fill_rounded_rect(sb_l, sb_t, sb_r, sb_b, sc(10, scale) as f32, Rgb::new(255, 253, 248), 255);
                cv.stroke_rounded_rect(sb_l, sb_t, sb_r, sb_b, sc(10, scale) as f32, 1.8, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                cv.draw_triangle((sb_l + sc(8, scale)) as f32, sb_b as f32 - 1.0, (sb_l + sc(18, scale)) as f32, sb_b as f32 - 1.0, (sb_l + sc(4, scale)) as f32, (sb_b + sc(7, scale)) as f32, Rgb::new(14, 14, 18), 255);
                cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{:02}s", sec), khmer), mk_rect(sb_l, sb_t, sb_r, sb_b), pal.accent, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                cv.draw_alpha_text(sdc, f.num_xl, &format!("{hh}:{mm}"), mk_rect(sc(18, scale), sc(32, scale), sb_l - sc(4, scale), sc(84, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                // Bold black footer strip with cream uppercase date
                let ft = ph - sc(26, scale);
                cv.fill_rect(sc(10, scale), ft, pw - sc(4, scale), ph - sc(4, scale), Rgb::new(16, 16, 20), 252);
                cv.draw_alpha_text(sdc, f.badge, &format!("{day_name}  /  {date_s}"), mk_rect(sc(16, scale), ft, pw - sc(10, scale), ph - sc(4, scale)), Rgb::new(250, 246, 236), 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, sc(1, scale), false);
            } else if pal.mecha {
                let right_w = sc(78, scale);
                let div_x = w - pad - right_w;
                cv.fill_rect(pad, sc(11, scale), pad + sc(62, scale), sc(25, scale), pal.accent, 255);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG" } else { "UNIT-01" }, mk_rect(pad, sc(11, scale), pad + sc(62, scale), sc(25, scale)), Rgb::new(12, 12, 14), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, "ACTIVE // SYNC", mk_rect(pad + sc(70, scale), sc(11, scale), div_x - sc(4, scale), sc(25, scale)), pal.accent2, 240, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.time_lg, &format!("{hh}:{mm}"), mk_rect(pad, sc(29, scale), div_x - sc(6, scale), sc(78, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, &format!("{}  ·  {date_s}", short_day(day_name, khmer)), mk_rect(pad, sc(78, scale), div_x - sc(6, scale), h - sc(16, scale)), pal.text_sec, 235, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);

                cv.fill_rect(div_x, sc(14, scale), div_x + 1, h - sc(18, scale), pal.border, 150);
                let rx = div_x + sc(8, scale);
                cv.draw_alpha_text(sdc, f.badge, "SEC", mk_rect(rx, sc(18, scale), w - pad, sc(32, scale)), pal.text_muted, 230, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.time_md, &fmt_num(format!("{:02}", sec), khmer), mk_rect(rx, sc(30, scale), w - pad, sc(62, scale)), pal.accent2, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_segmented_bar(rx, sc(68, scale), w - pad, sc(76, scale), sec as f32 / 59.0, pal.accent, pal.track, 8);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.clock_24h { "24H" } else { "12H" }, mk_rect(rx, sc(80, scale), w - pad, sc(96, scale)), pal.accent3, 240, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
            } else if pal.ghibli {
                // Storybook Sun-Arch Pocket Watch: delicate golden 180° sky-arc over centered serif time + glowing sun bead
                let arc_cx = w as f32 * 0.5;
                let arc_cy = sc(86, scale) as f32;
                let arc_r = sc(84, scale) as f32;
                let sec_frac = sec as f32 / 59.0;
                cv.draw_aa_arc(arc_cx, arc_cy, arc_r, 2.2 * scale, 180.0, 180.0, sec_frac, pal.border, 115, pal.accent2, pal.accent);
                let theta = std::f32::consts::PI * (1.0 - sec_frac);
                let bx = arc_cx - arc_r * theta.cos();
                let by = arc_cy - arc_r * theta.sin();
                cv.draw_aa_circle_fill(bx, by, 5.5 * scale, pal.accent, 65);
                cv.draw_aa_circle_fill(bx, by, 2.8 * scale, Rgb::new(255, 246, 200), 255);

                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "— DRAG —" } else { day_name }, mk_rect(pad, sc(18, scale), w - pad, sc(36, scale)), pal.accent, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                cv.draw_alpha_text(sdc, f.time_lg, &time_s, mk_rect(pad, sc(36, scale), w - pad, sc(82, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                let ly = sc(84, scale);
                cv.fill_rect(sc(34, scale), ly, w / 2 - sc(10, scale), ly + 1, pal.border, 175);
                cv.draw_diamond(w as f32 * 0.5, ly as f32 + 0.5, 3.0, pal.accent, 255);
                cv.fill_rect(w / 2 + sc(10, scale), ly, w - sc(34, scale), ly + 1, pal.border, 175);
                cv.draw_alpha_text(sdc, f.small, &date_s, mk_rect(pad, sc(88, scale), w - pad, h - sc(14, scale)), pal.text_sec, 242, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
            } else if pal.vapor {
                // Retro 80s Outrun Window: title inside Win95 bar + CENTERED horizon time + cruising date over cyan grid
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG.EXE" } else { "CITY_POP.EXE" }, mk_rect(sc(10, scale), sc(3, scale), w - sc(68, scale), sc(20, scale)), Rgb::new(255, 252, 255), 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                cv.draw_alpha_text(sdc, f.num_xl, &time_s, mk_rect(pad, sc(26, scale), w - pad, sc(82, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(3, scale), true);
                let hy = sc(84, scale);
                cv.fill_rect(sc(22, scale), hy, w - sc(22, scale), hy + 1, pal.accent2, 180);
                cv.draw_alpha_text(sdc, f.badge, &format!("{day_name} · {date_s}"), mk_rect(sc(10, scale), sc(88, scale), w - sc(10, scale), h - sc(10, scale)), pal.accent3, 250, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, true);
            } else if pal.summer {
                // Tropical Beach Boarding Pass: left glowing sun dial + dashed tear line + right postcard date & time
                let dial_cx = sc(54, scale) as f32;
                let dial_cy = sc(56, scale) as f32;
                let dial_r = sc(24, scale) as f32;
                cv.draw_aa_circle_fill(dial_cx, dial_cy, dial_r * 0.72, pal.accent3, 185);
                cv.draw_aa_circle_fill(dial_cx, dial_cy, dial_r * 0.45, Rgb::new(255, 246, 200), 220);
                cv.draw_aa_ring(dial_cx as i32, dial_cy as i32, (dial_r * 2.25) as i32, 3.2 * scale, sec as f32 / 59.0, pal.track, 150, pal.accent, false);
                cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{:02}s", sec), khmer), mk_rect(sc(18, scale), sc(84, scale), sc(90, scale), sc(100, scale)), pal.accent3, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);

                // Vertical dashed postcard tear perforation
                let dash_x = sc(100, scale);
                let mut dy = sc(14, scale);
                while dy < h - sc(26, scale) {
                    cv.fill_rect(dash_x, dy, dash_x + 1, (dy + sc(5, scale)).min(h - sc(26, scale)), pal.accent3, 120);
                    dy += sc(9, scale);
                }

                let rx = sc(114, scale);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG PASS" } else { "COASTAL PASS" }, mk_rect(rx, sc(12, scale), w - pad, sc(26, scale)), pal.accent3, 250, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                cv.draw_alpha_text(sdc, f.num_xl, &time_s, mk_rect(rx, sc(26, scale), w - pad, sc(76, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);
                cv.draw_alpha_text(sdc, f.small, &format!("{day_name} · {date_s}"), mk_rect(rx, sc(74, scale), w - pad, sc(94, scale)), pal.text_sec, 248, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, true);
            } else if pal.minecraft {
                // Overworld HUD: pixel sky-clock header + recessed 3D dark inventory time slot + green XP level bar
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "[DRAG]" } else { "OVERWORLD" }, mk_rect(pad, sc(16, scale), w / 2, sc(30, scale)), pal.accent, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                // Pixel sun square icon + day label top-right
                let sun_sz = sc(10, scale);
                let sx = w - pad - sun_sz;
                let sy = sc(18, scale);
                cv.fill_rect(sx, sy, sx + sun_sz, sy + sun_sz, pal.accent3, 255);
                cv.fill_rect(sx + 2, sy + 2, sx + sun_sz - 2, sy + sun_sz - 2, Rgb::new(255, 250, 196), 255);
                cv.draw_alpha_text(sdc, f.badge, short_day(day_name, khmer), mk_rect(w / 2, sc(16, scale), sx - sc(6, scale), sc(30, scale)), pal.accent3, 245, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                // Recessed 3D inventory slot holding centered time
                let sl_t = sc(33, scale);
                let sl_b = sc(80, scale);
                cv.fill_rect(pad, sl_t, w - pad, sl_b, Rgb::new(20, 19, 18), 245);
                cv.fill_rect(pad, sl_t, w - pad, sl_t + 2, Rgb::new(10, 10, 10), 250);
                cv.fill_rect(pad, sl_t, pad + 2, sl_b, Rgb::new(10, 10, 10), 250);
                cv.fill_rect(pad, sl_b - 2, w - pad, sl_b, Rgb::new(112, 110, 104), 220);
                cv.fill_rect(w - pad - 2, sl_t, w - pad, sl_b, Rgb::new(112, 110, 104), 220);
                cv.draw_alpha_text(sdc, f.time_lg, &time_s, mk_rect(pad + sc(6, scale), sl_t, w - pad - sc(6, scale), sl_b), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);

                // Date + XP Level number + pixel XP bar at bottom
                cv.draw_alpha_text(sdc, f.badge, &date_s, mk_rect(pad, sc(83, scale), w - sc(68, scale), sc(98, scale)), pal.text_sec, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("XP {:02}", sec), khmer), mk_rect(w - sc(74, scale), sc(83, scale), w - pad, sc(98, scale)), pal.accent, 255, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_pixel_cell_bar(pad, h - sc(17, scale), w - pad, h - sc(9, scale), sec as f32 / 59.0, pal.accent, Rgb::new(188, 255, 136), pal.track, 16);
            } else if pal.y2k {
                // 2000s MP3 Player Capsule: recessed glowing icy-blue pill LCD left + metallic chrome bubble seconds right
                let lcd_l = sc(14, scale);
                let lcd_t = sc(12, scale);
                let lcd_r = w - sc(84, scale);
                let lcd_b = h - sc(12, scale);
                let lcd_rad = sc(16, scale) as f32;
                cv.fill_rounded_rect_grad(lcd_l, lcd_t, lcd_r, lcd_b, lcd_rad, Rgb::new(10, 26, 46), Rgb::new(18, 46, 74), 235, false);
                cv.stroke_rounded_rect(lcd_l, lcd_t, lcd_r, lcd_b, lcd_rad, 1.3, pal.accent, pal.accent3, 210);
                cv.draw_alpha_text(sdc, f.num_xl, &time_s, mk_rect(lcd_l + sc(8, scale), lcd_t + sc(6, scale), lcd_r - sc(8, scale), lcd_t + sc(62, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), true);
                cv.draw_alpha_text(sdc, f.small, &format!("{} · {date_s}", short_day(day_name, khmer)), mk_rect(lcd_l + sc(8, scale), lcd_b - sc(32, scale), lcd_r - sc(8, scale), lcd_b - sc(6, scale)), pal.accent2, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);

                // Glossy chrome circular bubble badge on right
                let bx = w - sc(45, scale);
                let by = h / 2 + sc(2, scale);
                let br = sc(29, scale) as f32;
                cv.draw_aa_circle_fill(bx as f32, by as f32, br, Rgb::new(22, 42, 68), 238);
                cv.draw_aa_circle_fill(bx as f32, by as f32 - br * 0.38, br * 0.44, Rgb::new(220, 242, 255), 30);
                cv.draw_aa_ring(bx, by, (br * 2.0) as i32, 3.0 * scale, sec as f32 / 59.0, pal.track, 160, pal.accent2, false);
                let sec_font = if khmer { f.body } else { f.num_sm };
                cv.draw_alpha_text(sdc, sec_font, &fmt_num(format!(":{:02}", sec), khmer), mk_rect(bx - sc(24, scale), by - sc(16, scale), bx + sc(24, scale), by + sc(7, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.clock_24h { "24H" } else { "12H" }, mk_rect(bx - sc(22, scale), by + sc(6, scale), bx + sc(22, scale), by + sc(22, scale)), pal.accent3, 240, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
            } else if pal.pop {
                // Warhol Split-Poster: Left hot-pink vertical panel with stacked HH / MM + right yellow/polka comic field
                let off = sc(6, scale).max(5);
                let pw = w - off;
                let ph = h - off;
                let split_x = sc(108, scale);
                cv.fill_rect(2, 2, split_x, ph - 2, pal.accent, 255);
                cv.fill_rect(split_x, 2, split_x + sc(3, scale).max(2), ph - 2, Rgb::new(14, 14, 18), 255);
                cv.draw_alpha_text(sdc, f.num_xl, &hh, mk_rect(sc(6, scale), sc(10, scale), split_x - sc(6, scale), ph / 2 + sc(4, scale)), Rgb::new(255, 255, 255), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.num_xl, &mm, mk_rect(sc(6, scale), ph / 2 - sc(4, scale), split_x - sc(6, scale), ph - sc(10, scale)), Rgb::new(255, 234, 72), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                // Right comic panel: electric cyan day sticker + bold date + yellow circle seconds stamp
                let rx = split_x + sc(12, scale);
                let pill_r = pw - sc(12, scale);
                cv.fill_rect(rx, sc(12, scale), pill_r, sc(38, scale), pal.accent2, 255);
                cv.stroke_rounded_rect(rx, sc(12, scale), pill_r, sc(38, scale), 0.0, 1.8, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                cv.draw_alpha_text(sdc, if khmer { f.small } else { f.badge }, if self.cfg.edit_mode { "DRAG!" } else { day_name }, mk_rect(rx + sc(4, scale), sc(12, scale), pill_r - sc(4, scale), sc(38, scale)), Rgb::new(14, 14, 18), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, sc(1, scale), false);

                cv.draw_alpha_text(sdc, f.title, &date_s, mk_rect(rx, sc(44, scale), pill_r, sc(68, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
                // Chunky yellow seconds sticker circle bottom-right + thick progress bar
                let scx = pill_r - sc(20, scale);
                let scy = ph - sc(26, scale);
                let sr = sc(16, scale) as f32;
                cv.draw_aa_circle_fill(scx as f32, scy as f32, sr, pal.accent3, 255);
                cv.draw_aa_circle_stroke(scx as f32, scy as f32, sr, 2.0, Rgb::new(14, 14, 18), 255);
                cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{:02}", sec), khmer), mk_rect(scx - sc(16, scale), scy - sc(12, scale), scx + sc(16, scale), scy + sc(12, scale)), Rgb::new(14, 14, 18), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                let bar_r = scx - sc(24, scale);
                let bt = ph - sc(30, scale);
                let bb = ph - sc(20, scale);
                cv.fill_rect(rx, bt, bar_r, bb, Rgb::new(255, 255, 255), 255);
                let fw = ((bar_r - rx) as f32 * (sec as f32 / 59.0)) as i32;
                if fw > 2 {
                    cv.fill_rect(rx, bt, rx + fw, bb, pal.accent, 255);
                }
                cv.stroke_rounded_rect(rx, bt, bar_r, bb, 0.0, 1.6, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
            } else if pal.lofi {
                // Cozy Cassette Tape Clock: tape label strip + twin spindle reels flanking centered serif time
                let lbl_t = sc(10, scale);
                let lbl_b = sc(28, scale);
                cv.fill_rounded_rect(pad, lbl_t, w - pad, lbl_b, sc(6, scale) as f32, Rgb::new(48, 40, 74), 215);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "SIDE A · DRAG" } else { "SIDE A  ·  LO-FI" }, mk_rect(pad + sc(8, scale), lbl_t, w - sc(64, scale), lbl_b), pal.accent, 250, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{:02}s", sec), khmer), mk_rect(w - sc(64, scale), lbl_t, w - pad - sc(8, scale), lbl_b), pal.accent2, 240, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                // Twin cozy cassette spindle rings flanking centered time
                let r_y = sc(59, scale) as f32;
                let r_rad = sc(14, scale) as f32;
                for rx_f in [sc(34, scale) as f32, (w - sc(34, scale)) as f32] {
                    cv.draw_aa_circle_fill(rx_f, r_y, r_rad, Rgb::new(18, 15, 34), 220);
                    cv.draw_aa_circle_stroke(rx_f, r_y, r_rad, 1.5, pal.accent, 195);
                    cv.draw_aa_circle_fill(rx_f, r_y, sc(4, scale) as f32, pal.accent2, 225);
                }
                cv.draw_alpha_text(sdc, f.num_xl, &time_s, mk_rect(sc(54, scale), sc(32, scale), w - sc(54, scale), sc(84, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);

                // Lined paper cassette footer
                let fy = h - sc(26, scale);
                cv.fill_rect(pad, fy, w - pad, fy + 1, pal.accent, 90);
                cv.draw_alpha_text(sdc, f.small, &format!("{day_name}  ·  {date_s}"), mk_rect(pad, fy + sc(2, scale), w - pad, h - sc(6, scale)), pal.text_sec, 240, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
            } else if pal.nordic {
                // Scandinavian Architectural Grid: two-tone oversized HH : MM + wide breathing room + hairline + 2-col footer
                let hr_rect = mk_rect(pad, sc(16, scale), w - sc(58, scale), sc(74, scale));
                cv.draw_alpha_text(sdc, f.num_xl, &time_s, hr_rect, pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{:02}", sec), khmer), mk_rect(w - sc(54, scale), sc(24, scale), w - pad, sc(44, scale)), pal.accent, 235, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.clock_24h { "24H" } else { "12H" }, mk_rect(w - sc(54, scale), sc(42, scale), w - pad, sc(58, scale)), pal.text_muted, 210, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);

                // Razor-thin full-width architectural divider + 2-column split footer
                let ry = sc(78, scale);
                cv.fill_rect(pad, ry, w - pad, ry + 1, pal.border, 195);
                let mid = w / 2 - sc(26, scale);
                cv.fill_rect(mid, ry + sc(6, scale), mid + 1, h - sc(12, scale), pal.border, 145);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG" } else { day_name }, mk_rect(pad, ry + sc(5, scale), mid - sc(6, scale), h - sc(8, scale)), pal.accent, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, sc(1, scale), false);
                cv.draw_alpha_text(sdc, f.badge, &date_s, mk_rect(mid + sc(8, scale), ry + sc(5, scale), w - pad, h - sc(8, scale)), pal.text_sec, 235, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
            } else if pal.retro {
                // Retro amber CRT clock: inner phosphor screen well + centered > HH:MM:SS + corner rivets
                let scr_l = sc(14, scale);
                let scr_t = sc(24, scale);
                let scr_r = w - sc(14, scale);
                let scr_b = h - sc(26, scale);
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "[ DRAG.MODE ]" } else { "[ OXIDE.CRT-01 ]" },
                    mk_rect(scr_l, sc(7, scale), scr_r, sc(22, scale)),
                    pal.accent,
                    245,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.clock_24h { "24H" } else { "12H" },
                    mk_rect(scr_l, sc(7, scale), scr_r, sc(22, scale)),
                    pal.text_muted,
                    220,
                    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.fill_rounded_rect(scr_l, scr_t, scr_r, scr_b, 4.0, Rgb::new(10, 7, 4), 220);
                cv.stroke_rounded_rect(scr_l, scr_t, scr_r, scr_b, 4.0, 1.0, pal.border, pal.border, 160);
                let mono_t = if self.cfg.clock_show_seconds {
                    format!(">{time_s}")
                } else {
                    format!(">{hh}:{mm}:{}", fmt_num(format!("{:02}", sec), khmer))
                };
                cv.draw_alpha_text(
                    sdc,
                    f.time_lg,
                    &mono_t,
                    mk_rect(scr_l + sc(4, scale), scr_t, scr_r - sc(4, scale), scr_b),
                    pal.text,
                    255,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &format!("{}  {date_s}", short_day(day_name, khmer)),
                    mk_rect(scr_l, scr_b + sc(4, scale), scr_r, h - sc(8, scale)),
                    pal.text_sec,
                    230,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
            } else {
                // Obsidian: clean rounded modern control card
                let top_tag = if self.cfg.edit_mode {
                    "DRAG TO MOVE"
                } else {
                    day_name
                };
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    top_tag,
                    mk_rect(pad, sc(8, scale), w - pad, sc(25, scale)),
                    if self.cfg.edit_mode { pal.accent } else { pal.text_muted },
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(1, scale),
                    false,
                );
                cv.fill_rounded_rect(
                    sc(8, scale),
                    sc(36, scale),
                    sc(11, scale),
                    sc(66, scale),
                    2.0,
                    pal.accent,
                    255,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.time_lg,
                    &time_s,
                    mk_rect(pad, sc(26, scale), w - pad, sc(72, scale)),
                    pal.text,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    &date_s,
                    mk_rect(pad, sc(70, scale), w - pad, sc(89, scale)),
                    pal.text_sec,
                    235,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                let sec_frac = sec as f32 / 59.0;
                let bl = pad;
                let br = w - pad;
                let bt = h - sc(12, scale);
                let bb = h - sc(9, scale);
                cv.fill_rounded_rect(bl, bt, br, bb, 2.0, pal.track, 210);
                let fw = ((br - bl) as f32 * sec_frac) as i32;
                if fw > 2 {
                    cv.fill_rounded_rect(bl, bt, bl + fw, bb, 2.0, pal.accent, 255);
                }
            }
        }
    }

    fn render_sysmon_canvas(&mut self, cv: &mut RgbaCanvas) {
        let pal = self.palette_for_kind(WidgetKind::SysMon);
        let scale = self.eff_scale_for(WidgetKind::SysMon);
        let w = cv.w;
        let h = cv.h;
        let pad = sc(16, scale);
        let cpu = self.cpu_pct;
        let ram = self.ram_pct;
        let ram_used = self.ram_used_gb;
        let ram_total = self.ram_total_gb;
        let khmer = self.cfg.khmer_numerals;
        let drives = self.drives.clone();
        self.paint_layered_backdrop(cv, &pal, scale);

        let _ = self.ensure_fonts(WidgetKind::SysMon);
        let f = &self.font_slots[WidgetKind::SysMon.idx()].as_ref().unwrap().fonts;
        let sdc = self.scratch_dc;

        unsafe {
            if pal.mond {
                // Editorial floating dual-column CPU | RAM with hairline divider + subtle storage strip below
                let mid = w / 2;
                cv.fill_rect(mid, sc(16, scale), mid + 1, sc(82, scale), pal.accent, 115);
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    "CPU",
                    mk_rect(0, sc(14, scale), mid, sc(30, scale)),
                    pal.text_sec,
                    235,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(3, scale),
                    true,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.time_md,
                    &fmt_num(format!("{cpu}%"), khmer),
                    mk_rect(0, sc(32, scale), mid, sc(68, scale)),
                    pal.text,
                    255,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    true,
                );
                let ml = sc(24, scale);
                let mr = mid - sc(18, scale);
                cv.fill_rect(ml, sc(74, scale), mr, sc(76, scale), pal.track, 90);
                let cw = ((mr - ml) as f32 * cpu as f32 / 100.0) as i32;
                if cw > 1 {
                    cv.fill_rect(ml, sc(74, scale), ml + cw, sc(76, scale), pal.accent, 240);
                }

                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    "RAM",
                    mk_rect(mid, sc(14, scale), w, sc(30, scale)),
                    pal.text_sec,
                    235,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(3, scale),
                    true,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.time_md,
                    &fmt_num(format!("{ram}%"), khmer),
                    mk_rect(mid, sc(32, scale), w, sc(68, scale)),
                    pal.text,
                    255,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    true,
                );
                let rl = mid + sc(18, scale);
                let rr = w - sc(24, scale);
                cv.fill_rect(rl, sc(74, scale), rr, sc(76, scale), pal.track, 90);
                let rw = ((rr - rl) as f32 * ram as f32 / 100.0) as i32;
                if rw > 1 {
                    cv.fill_rect(rl, sc(74, scale), rl + rw, sc(76, scale), pal.accent, 240);
                }

                if !drives.is_empty() {
                    cv.fill_rect(sc(24, scale), sc(92, scale), w - sc(24, scale), sc(93, scale), pal.accent, 75);
                    for (i, d) in drives.iter().take(MAX_DISPLAY_DRIVES).enumerate() {
                        let col = i % 2;
                        let row = i / 2;
                        let cl = if col == 0 { sc(24, scale) } else { mid + sc(12, scale) };
                        let cr = if col == 0 { mid - sc(12, scale) } else { w - sc(24, scale) };
                        let ry = sc(102, scale) + row as i32 * sc(24, scale);
                        let label = fmt_num(
                            format!("{}: {} FREE", d.letter, format_gb_short(d.free_gb)),
                            khmer,
                        );
                        cv.draw_alpha_text(
                            sdc,
                            f.badge,
                            &label,
                            mk_rect(cl, ry, cr, ry + sc(14, scale)),
                            pal.text_sec,
                            235,
                            DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                            sc(1, scale),
                            true,
                        );
                        cv.fill_rect(cl, ry + sc(18, scale), cr, ry + sc(20, scale), pal.track, 85);
                        let dw = ((cr - cl) as f32 * d.pct as f32 / 100.0) as i32;
                        if dw > 1 {
                            cv.fill_rect(cl, ry + sc(18, scale), cl + dw, ry + sc(20, scale), pal.accent, 235);
                        }
                    }
                }
                return;
            }

            if pal.minimal {
                // Frameless Swiss typographic hairline rows (no bulky circles!)
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "SYSTEM · DRAG" } else { "SYSTEM" },
                    mk_rect(pad, sc(10, scale), w - pad, sc(26, scale)),
                    pal.accent,
                    245,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(3, scale),
                    true,
                );
                let mut rows: Vec<(String, String, f32, Rgb)> = vec![
                    ("CPU".to_string(), fmt_num(format!("{cpu}%"), khmer), cpu as f32 / 100.0, pal.accent),
                    (
                        "RAM".to_string(),
                        fmt_num(format!("{ram_used:.1}/{ram_total:.0}G"), khmer),
                        ram as f32 / 100.0,
                        pal.accent2,
                    ),
                ];
                for d in drives.iter().take(MAX_DISPLAY_DRIVES) {
                    rows.push((
                        format!("{}:", d.letter),
                        fmt_num(format!("{}  ({}%)", format_drive_size(d.used_gb, d.total_gb), d.pct), khmer),
                        d.pct as f32 / 100.0,
                        if d.pct >= 88 { Rgb::new(251, 146, 60) } else { pal.accent3 },
                    ));
                }
                let mut y = sc(34, scale);
                let step = sc(26, scale);
                for (name, val, frac, col) in rows {
                    cv.draw_alpha_text(
                        sdc,
                        f.small,
                        &name,
                        mk_rect(pad, y, pad + sc(50, scale), y + sc(16, scale)),
                        pal.text,
                        245,
                        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        sc(1, scale),
                        true,
                    );
                    cv.draw_alpha_text(
                        sdc,
                        f.small,
                        &val,
                        mk_rect(pad + sc(50, scale), y, w - pad, y + sc(16, scale)),
                        pal.text_sec,
                        235,
                        DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        true,
                    );
                    let ly = y + sc(20, scale);
                    cv.fill_rect(pad, ly, w - pad, ly + 1, pal.track, 90);
                    let fw = ((w - pad * 2) as f32 * frac.clamp(0.0, 1.0)) as i32;
                    if fw > 1 {
                        cv.fill_rect(pad, ly, pad + fw, ly + sc(2, scale).max(2), col, 240);
                        cv.draw_aa_circle_fill((pad + fw) as f32, ly as f32 + 0.8, 2.2, col, 255);
                    }
                    y += step;
                }
                return;
            }

            if pal.robik {
                // Robik signature vertical column equalizer meters: CPU | RAM | C: | D: ...
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "PERFORMANCE · DRAG" } else { "PERFORMANCE" },
                    mk_rect(pad, sc(12, scale), w - pad, sc(26, scale)),
                    pal.accent2,
                    250,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    false,
                );
                let mut cols: Vec<(String, String, String, u32, Rgb, Rgb)> = vec![
                    ("CPU".to_string(), format!("{cpu}%"), "LOAD".to_string(), cpu, pal.accent3, pal.accent2),
                    ("RAM".to_string(), format!("{ram}%"), format!("{ram_used:.0}G"), ram, pal.accent, pal.accent2),
                ];
                for d in drives.iter().take(MAX_DISPLAY_DRIVES) {
                    cols.push((
                        format!("{}:", d.letter),
                        format!("{}%", d.pct),
                        format_gb_short(d.free_gb),
                        d.pct,
                        if d.pct >= 88 { Rgb::new(255, 72, 92) } else { pal.accent2 },
                        pal.accent,
                    ));
                }
                let count = cols.len().max(1) as i32;
                let avail_w = w - pad * 2;
                let gap = sc(10, scale);
                let col_w = ((avail_w - gap * (count - 1)) / count).max(sc(26, scale));
                let bar_w = (col_w - sc(12, scale)).clamp(sc(14, scale), sc(24, scale));
                let bar_t = sc(48, scale);
                let bar_b = h - sc(40, scale);
                let bar_h = (bar_b - bar_t).max(20);
                for (i, (lbl, pct_s, sub_s, pct, c_top, c_bot)) in cols.into_iter().enumerate() {
                    let cl = pad + i as i32 * (col_w + gap);
                    let cr = cl + col_w;
                    let bx = cl + (col_w - bar_w) / 2;
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        &pct_s,
                        mk_rect(cl - sc(4, scale), sc(30, scale), cr + sc(4, scale), sc(45, scale)),
                        pal.text,
                        255,
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                    cv.fill_rounded_rect(bx, bar_t, bx + bar_w, bar_b, (bar_w as f32 * 0.4).min(8.0), pal.track, 185);
                    let fill_h = ((bar_h as f32) * (pct.min(100) as f32 / 100.0)).round() as i32;
                    if fill_h > 3 {
                        cv.fill_rounded_rect_grad(
                            bx,
                            bar_b - fill_h,
                            bx + bar_w,
                            bar_b,
                            (bar_w as f32 * 0.4).min(8.0),
                            c_top,
                            c_bot,
                            250,
                            false,
                        );
                    }
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        &lbl,
                        mk_rect(cl - sc(4, scale), h - sc(35, scale), cr + sc(4, scale), h - sc(21, scale)),
                        pal.text,
                        245,
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        &sub_s,
                        mk_rect(cl - sc(6, scale), h - sc(21, scale), cr + sc(6, scale), h - sc(7, scale)),
                        pal.text_muted,
                        220,
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                }
                return;
            }

            if pal.chamfer && !pal.mecha {
                // Cyber tactical HUD matrix: [CPU], [RAM], [C:\], [D:\] with segmented LED strips
                cv.draw_aa_circle_fill(pad as f32 + 3.0, sc(16, scale) as f32, (2.6 * scale).max(2.0), pal.done, 255);
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "HUD // DRAG" } else { "SYS // TELEMETRY" },
                    mk_rect(pad + sc(10, scale), sc(8, scale), w - pad, sc(24, scale)),
                    pal.accent,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.fill_rect(pad, sc(27, scale), w - pad, sc(28, scale), pal.border, 150);

                let mut rows: Vec<(String, String, u32, Rgb)> = vec![
                    ("[CPU]".to_string(), format!("{cpu}%"), cpu, pal.accent),
                    (
                        "[RAM]".to_string(),
                        format!("{ram_used:.1}/{ram_total:.0}G"),
                        ram,
                        pal.accent2,
                    ),
                ];
                for d in drives.iter().take(MAX_DISPLAY_DRIVES) {
                    rows.push((
                        format!("[{}:\\]", d.letter),
                        format_drive_size(d.used_gb, d.total_gb),
                        d.pct,
                        if d.pct >= 88 { pal.accent2 } else { pal.done },
                    ));
                }
                let mut y = sc(35, scale);
                let step = sc(28, scale);
                for (tag, val, pct, col) in rows {
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        &tag,
                        mk_rect(pad, y, pad + sc(58, scale), y + sc(13, scale)),
                        col,
                        250,
                        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        &val,
                        mk_rect(pad + sc(60, scale), y, w - pad, y + sc(13, scale)),
                        pal.text,
                        245,
                        DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                    cv.draw_segmented_bar(pad, y + sc(15, scale), w - pad, y + sc(22, scale), pct as f32 / 100.0, col, pal.track, 20);
                    y += step;
                }
                return;
            }

            if pal.sakura {
                // Japanese Shoji Split: left vertical crimson Kanji ribbon + dual folding-fan 180° arcs + pill drive cards
                let rib_l = sc(14, scale);
                let rib_r = sc(40, scale);
                let rib_t = sc(14, scale);
                let rib_b = h - sc(14, scale);
                cv.fill_rounded_rect(rib_l, rib_t, rib_r, rib_b, sc(7, scale) as f32, pal.accent3, 235);
                cv.stroke_rounded_rect(rib_l + 2, rib_t + 2, rib_r - 2, rib_b - 2, sc(5, scale) as f32, 0.9, pal.accent2, pal.accent2, 175);
                cv.draw_alpha_text(sdc, f.title, "性", mk_rect(rib_l, rib_t + sc(18, scale), rib_r, rib_t + sc(48, scale)), Rgb::new(255, 248, 250), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.title, "能", mk_rect(rib_l, rib_t + sc(52, scale), rib_r, rib_t + sc(82, scale)), pal.accent2, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, "SYS", mk_rect(rib_l, rib_b - sc(26, scale), rib_r, rib_b - sc(8, scale)), Rgb::new(255, 240, 244), 220, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                let content_l = rib_r + sc(14, scale);
                let content_r = w - pad;
                let cw = content_r - content_l;
                let arc_r = sc(34, scale) as f32;
                let arc_y = sc(78, scale) as f32;
                let c1x = content_l as f32 + cw as f32 * 0.25;
                let c2x = content_l as f32 + cw as f32 * 0.75;
                for (cx, pct, lbl, sub, col_a, col_b) in [
                    (c1x, cpu, "CPU", String::new(), pal.accent3, pal.accent),
                    (c2x, ram, "RAM", fmt_num(format!("{ram_used:.0}/{ram_total:.0}G"), khmer), pal.accent, pal.accent2),
                ] {
                    cv.draw_aa_arc(cx, arc_y, arc_r, 5.2 * scale, 180.0, 180.0, pct as f32 / 100.0, pal.track, 200, col_a, col_b);
                    cv.draw_alpha_text(sdc, f.num_sm, &fmt_num(format!("{pct}%"), khmer), mk_rect(cx as i32 - sc(36, scale), arc_y as i32 - sc(24, scale), cx as i32 + sc(36, scale), arc_y as i32 - sc(2, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_alpha_text(sdc, f.badge, lbl, mk_rect(cx as i32 - sc(36, scale), arc_y as i32 + sc(2, scale), cx as i32 + sc(36, scale), arc_y as i32 + sc(16, scale)), pal.accent, 240, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                    if !sub.is_empty() {
                        cv.draw_alpha_text(sdc, f.badge, &sub, mk_rect(cx as i32 - sc(46, scale), arc_y as i32 + sc(14, scale), cx as i32 + sc(46, scale), arc_y as i32 + sc(28, scale)), pal.text_sec, 225, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    }
                }
                if !drives.is_empty() {
                    let show_n = drives.len().min(2) as i32;
                    let gap = sc(8, scale);
                    let card_w = (cw - gap * (show_n - 1)) / show_n.max(1);
                    let ct = h - sc(54, scale);
                    let cb = h - sc(14, scale);
                    for (i, d) in drives.iter().take(2).enumerate() {
                        let cl = content_l + i as i32 * (card_w + gap);
                        let cr = cl + card_w;
                        cv.fill_rounded_rect(cl, ct, cr, cb, sc(8, scale) as f32, pal.surface, 220);
                        cv.stroke_rounded_rect(cl, ct, cr, cb, sc(8, scale) as f32, 0.9, pal.border, pal.accent2, 145);
                        cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{}: {}%", d.letter, d.pct), khmer), mk_rect(cl + sc(6, scale), ct + sc(4, scale), cr - sc(6, scale), ct + sc(18, scale)), pal.text, 250, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                        cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{} free", format_gb_short(d.free_gb)), khmer), mk_rect(cl + sc(6, scale), ct + sc(17, scale), cr - sc(6, scale), ct + sc(30, scale)), pal.text_sec, 230, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                        let bl = cl + sc(6, scale);
                        let br = cr - sc(6, scale);
                        cv.fill_rounded_rect(bl, cb - sc(7, scale), br, cb - sc(4, scale), 1.5, pal.track, 190);
                        let fw = ((br - bl) as f32 * d.pct as f32 / 100.0) as i32;
                        if fw > 2 {
                            cv.fill_rounded_rect_grad(bl, cb - sc(7, scale), bl + fw, cb - sc(4, scale), 1.5, pal.accent3, pal.accent2, 250, true);
                        }
                    }
                }
                return;
            }

            if pal.manga {
                // 2-Panel Manga Grid: Top dual ink-bordered comic boxes (CPU | RAM) + bottom black-ink drive caption rows
                let off = sc(5, scale).max(4);
                let pw = w - off;
                let left_l = sc(16, scale);
                let right_r = pw - sc(12, scale);
                let gap = sc(8, scale);
                let box_w = (right_r - left_l - gap) / 2;
                let box_t = sc(12, scale);
                let box_b = sc(84, scale);
                for (i, (tag, big, sub, pct, hdr_col)) in [
                    ("CPU!!", fmt_num(format!("{cpu}%"), khmer), "LOAD".to_string(), cpu, Rgb::new(16, 16, 20)),
                    ("RAM!!", fmt_num(format!("{ram}%"), khmer), fmt_num(format!("{ram_used:.1}/{ram_total:.0}G"), khmer), ram, pal.accent),
                ].into_iter().enumerate() {
                    let bl = left_l + i as i32 * (box_w + gap);
                    let br = bl + box_w;
                    cv.fill_rect(bl, box_t, br, box_b, Rgb::new(255, 253, 248), 255);
                    cv.fill_rect(bl, box_t, br, box_t + sc(18, scale), hdr_col, 255);
                    cv.draw_alpha_text(sdc, f.badge, tag, mk_rect(bl + sc(4, scale), box_t, br - sc(4, scale), box_t + sc(18, scale)), Rgb::new(255, 252, 246), 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                    cv.draw_alpha_text(sdc, f.time_md, &big, mk_rect(bl + sc(4, scale), box_t + sc(18, scale), br - sc(4, scale), box_b - sc(18, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_alpha_text(sdc, f.badge, &sub, mk_rect(bl + sc(4, scale), box_b - sc(20, scale), br - sc(4, scale), box_b - sc(8, scale)), pal.text_sec, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    let fw = ((box_w - 4) as f32 * pct as f32 / 100.0) as i32;
                    cv.fill_rect(bl + 2, box_b - sc(6, scale), br - 2, box_b - 2, Rgb::new(228, 222, 210), 255);
                    if fw > 2 {
                        cv.fill_rect(bl + 2, box_b - sc(6, scale), bl + 2 + fw, box_b - 2, hdr_col, 255);
                    }
                    cv.stroke_rounded_rect(bl, box_t, br, box_b, 0.0, 2.0, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                }
                let mut dy = sc(92, scale);
                for d in drives.iter().take(MAX_DISPLAY_DRIVES) {
                    cv.fill_rect(left_l, dy, left_l + sc(30, scale), dy + sc(20, scale), Rgb::new(16, 16, 20), 255);
                    cv.draw_alpha_text(sdc, f.badge, &format!("{}:", d.letter), mk_rect(left_l, dy, left_l + sc(30, scale), dy + sc(20, scale)), Rgb::new(255, 252, 246), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    let bar_l = left_l + sc(34, scale);
                    cv.fill_rect(bar_l, dy, right_r, dy + sc(20, scale), Rgb::new(234, 228, 216), 255);
                    let fw = ((right_r - bar_l) as f32 * d.pct as f32 / 100.0) as i32;
                    if fw > 2 {
                        cv.fill_rect(bar_l, dy, bar_l + fw, dy + sc(20, scale), if d.pct >= 85 { pal.accent } else { Rgb::new(34, 34, 42) }, 65);
                    }
                    cv.stroke_rounded_rect(left_l, dy, right_r, dy + sc(20, scale), 0.0, 1.5, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                    cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{}  ({} free)", format_drive_size(d.used_gb, d.total_gb), format_gb_short(d.free_gb)), khmer), mk_rect(bar_l + sc(6, scale), dy, right_r - sc(6, scale), dy + sc(20, scale)), pal.text, 255, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    dy += sc(28, scale);
                }
                return;
            }

            if pal.mecha {
                // 2x2 Tactical Cockpit Tile Matrix (recessed modular instrument bays with corner ticks)
                cv.fill_rect(pad, sc(10, scale), pad + sc(56, scale), sc(24, scale), pal.accent, 255);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG" } else { "EVA-01" }, mk_rect(pad, sc(10, scale), pad + sc(56, scale), sc(24, scale)), Rgb::new(12, 12, 14), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, "COCKPIT MATRIX", mk_rect(pad + sc(64, scale), sc(10, scale), w - pad, sc(24, scale)), pal.accent2, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);

                let mut tiles: Vec<(String, String, String, u32, Rgb)> = vec![
                    ("CORE_CPU".to_string(), fmt_num(format!("{cpu}%"), khmer), "SYNC OK".to_string(), cpu, pal.accent),
                    ("MEM_POOL".to_string(), fmt_num(format!("{ram}%"), khmer), fmt_num(format!("{ram_used:.1}/{ram_total:.0}G"), khmer), ram, pal.accent2),
                ];
                for d in drives.iter().take(2) {
                    tiles.push((
                        format!("DRIVE_{}:", d.letter),
                        fmt_num(format!("{}%", d.pct), khmer),
                        fmt_num(format!("{} FREE", format_gb_short(d.free_gb)), khmer),
                        d.pct,
                        if d.pct >= 88 { pal.accent } else { pal.accent3 },
                    ));
                }
                let gap = sc(8, scale);
                let tw = (w - pad * 2 - gap) / 2;
                let th = sc(62, scale);
                let top0 = sc(32, scale);
                for (i, (tag, big, sub, pct, col)) in tiles.into_iter().enumerate() {
                    let col_i = (i % 2) as i32;
                    let row_i = (i / 2) as i32;
                    let tl = pad + col_i * (tw + gap);
                    let tt = top0 + row_i * (th + gap);
                    let tr = tl + tw;
                    let tb = tt + th;
                    cv.fill_rect(tl, tt, tr, tb, Rgb::new(16, 18, 22), 225);
                    cv.stroke_rounded_rect(tl, tt, tr, tb, 0.0, 1.0, pal.border, pal.border, 185);
                    // Corner tactical bracket ticks
                    cv.fill_rect(tl, tt, tl + sc(8, scale), tt + 2, col, 255);
                    cv.fill_rect(tl, tt, tl + 2, tt + sc(8, scale), col, 255);
                    cv.draw_alpha_text(sdc, f.badge, &tag, mk_rect(tl + sc(7, scale), tt + sc(4, scale), tr - sc(6, scale), tt + sc(17, scale)), col, 250, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_alpha_text(sdc, f.time_md, &big, mk_rect(tl + sc(7, scale), tt + sc(16, scale), tl + sc(74, scale), tt + sc(46, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_alpha_text(sdc, f.badge, &sub, mk_rect(tl + sc(66, scale), tt + sc(24, scale), tr - sc(6, scale), tt + sc(42, scale)), pal.text_sec, 230, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_segmented_bar(tl + sc(7, scale), tb - sc(11, scale), tr - sc(7, scale), tb - sc(5, scale), pct as f32 / 100.0, col, pal.track, 10);
                }
                return;
            }

            if pal.ghibli {
                // Storybook Botanical Ledger: left vertical apothecary glass tubes (CPU & RAM) + right lined parchment drive ledger
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "— DRAG —" } else { "HEARTH & DRIVES" }, mk_rect(pad, sc(12, scale), w - pad, sc(26, scale)), pal.accent, 248, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                cv.fill_rect(sc(22, scale), sc(29, scale), w - sc(22, scale), sc(30, scale), pal.border, 130);

                // Left botanical vertical vials
                let div_x = sc(122, scale);
                let vial_t = sc(52, scale);
                let vial_b = h - sc(32, scale);
                let vial_w = sc(22, scale);
                for (i, (lbl, pct, col_a, col_b)) in [
                    ("CPU", cpu, pal.accent, Rgb::new(250, 224, 150)),
                    ("RAM", ram, pal.accent2, pal.accent),
                ].into_iter().enumerate() {
                    let cx = sc(44, scale) + i as i32 * sc(48, scale);
                    let vl = cx - vial_w / 2;
                    let vr = cx + vial_w / 2;
                    cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{pct}%"), khmer), mk_rect(cx - sc(24, scale), sc(34, scale), cx + sc(24, scale), sc(49, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.fill_rounded_rect(vl, vial_t, vr, vial_b, vial_w as f32 * 0.45, pal.track, 200);
                    let fh = ((vial_b - vial_t - 4) as f32 * pct as f32 / 100.0).round() as i32;
                    if fh > 3 {
                        cv.fill_rounded_rect_grad(vl + 2, vial_b - 2 - fh, vr - 2, vial_b - 2, vial_w as f32 * 0.4, col_b, col_a, 245, false);
                    }
                    cv.stroke_rounded_rect(vl, vial_t, vr, vial_b, vial_w as f32 * 0.45, 1.1, pal.border, pal.accent, 180);
                    cv.draw_alpha_text(sdc, f.badge, lbl, mk_rect(cx - sc(24, scale), vial_b + sc(4, scale), cx + sc(24, scale), h - sc(12, scale)), pal.text_sec, 240, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                }

                // Vertical gold divider + diamond
                cv.fill_rect(div_x, sc(38, scale), div_x + 1, h - sc(18, scale), pal.border, 130);
                cv.draw_diamond(div_x as f32 + 0.5, sc(96, scale) as f32, 2.8 * scale, pal.accent, 230);

                // Right parchment drive & memory ledger
                let rx = div_x + sc(12, scale);
                cv.draw_alpha_text(sdc, f.badge, "MEMORY", mk_rect(rx, sc(36, scale), rx + sc(62, scale), sc(50, scale)), pal.text_muted, 235, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{ram_used:.1}/{ram_total:.0}G"), khmer), mk_rect(rx + sc(54, scale), sc(36, scale), w - pad, sc(50, scale)), pal.text, 250, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.fill_rect(rx, sc(54, scale), w - pad, sc(55, scale), pal.border, 95);

                let mut dy = sc(64, scale);
                for d in drives.iter().take(3) {
                    cv.draw_diamond((rx + sc(3, scale)) as f32, (dy + sc(7, scale)) as f32, 2.3 * scale, pal.accent, 225);
                    cv.draw_alpha_text(sdc, f.badge, &format!("{}:", d.letter), mk_rect(rx + sc(10, scale), dy, rx + sc(34, scale), dy + sc(14, scale)), pal.accent, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{} free", format_gb_short(d.free_gb)), khmer), mk_rect(rx + sc(32, scale), dy, w - pad, dy + sc(14, scale)), pal.text, 245, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.fill_rounded_rect(rx + sc(10, scale), dy + sc(17, scale), w - pad, dy + sc(21, scale), 2.0, pal.track, 195);
                    let fw = ((w - pad - rx - sc(10, scale)) as f32 * d.pct as f32 / 100.0) as i32;
                    if fw > 2 {
                        cv.fill_rounded_rect_grad(rx + sc(10, scale), dy + sc(17, scale), rx + sc(10, scale) + fw, dy + sc(21, scale), 2.0, pal.accent, pal.accent2, 245, true);
                    }
                    dy += sc(31, scale);
                }
                return;
            }

            if pal.vapor {
                // Retro 80s Win95 Arcade Monitor: titlebar header + 3 neon LED score counters + twin synth drive strips above grid
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG.EXE" } else { "SYS_MON.EXE" }, mk_rect(sc(10, scale), sc(3, scale), w - sc(68, scale), sc(20, scale)), Rgb::new(255, 252, 255), 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);

                let d0_pct = drives.first().map(|d| d.pct).unwrap_or(0);
                let d0_tag = drives.first().map(|d| format!("DSK {}:", d.letter)).unwrap_or_else(|| "DSK".to_string());
                let gap = sc(8, scale);
                let bw = (w - pad * 2 - gap * 2) / 3;
                let bt = sc(30, scale);
                let bb = sc(96, scale);
                for (i, (lbl, pct, col)) in [
                    ("CPU".to_string(), cpu, pal.accent),
                    ("RAM".to_string(), ram, pal.accent2),
                    (d0_tag, d0_pct, pal.accent3),
                ].into_iter().enumerate() {
                    let bl = pad + i as i32 * (bw + gap);
                    let br = bl + bw;
                    cv.fill_rounded_rect(bl, bt, br, bb, 4.0, Rgb::new(14, 6, 30), 215);
                    cv.stroke_rounded_rect(bl, bt, br, bb, 4.0, 1.2, col, pal.accent2, 215);
                    cv.draw_alpha_text(sdc, f.badge, &lbl, mk_rect(bl + sc(2, scale), bt + sc(5, scale), br - sc(2, scale), bt + sc(19, scale)), col, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                    cv.draw_alpha_text(sdc, f.time_md, &fmt_num(format!("{pct}%"), khmer), mk_rect(bl + sc(2, scale), bt + sc(19, scale), br - sc(2, scale), bb - sc(12, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);
                    let fw = ((bw - sc(12, scale)) as f32 * pct as f32 / 100.0) as i32;
                    cv.fill_rect(bl + sc(6, scale), bb - sc(8, scale), br - sc(6, scale), bb - sc(5, scale), pal.track, 180);
                    if fw > 1 {
                        cv.fill_rect(bl + sc(6, scale), bb - sc(8, scale), bl + sc(6, scale) + fw, bb - sc(5, scale), col, 255);
                    }
                }
                let mut dy = sc(104, scale);
                for d in drives.iter().take(2) {
                    cv.draw_alpha_text(sdc, f.badge, &format!("{}:", d.letter), mk_rect(pad, dy, pad + sc(28, scale), dy + sc(14, scale)), pal.accent2, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);
                    cv.draw_alpha_text(sdc, f.badge, &fmt_num(format_drive_size(d.used_gb, d.total_gb), khmer), mk_rect(pad + sc(28, scale), dy, w - pad, dy + sc(14, scale)), pal.accent3, 250, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);
                    cv.fill_rounded_rect(pad, dy + sc(15, scale), w - pad, dy + sc(20, scale), 2.0, pal.track, 195);
                    let fw = ((w - pad * 2) as f32 * d.pct as f32 / 100.0) as i32;
                    if fw > 2 {
                        cv.fill_rounded_rect_grad(pad, dy + sc(15, scale), pad + fw, dy + sc(20, scale), 2.0, pal.accent, pal.accent2, 255, true);
                    }
                    dy += sc(26, scale);
                }
                return;
            }

            if pal.summer {
                // Coastal Tide Gauges: Dual wide 180° semicircular tide arcs (CPU coral | RAM aqua) + sandy drive pills above waves
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG" } else { "COASTAL TIDE" }, mk_rect(pad, sc(11, scale), w - pad, sc(25, scale)), pal.accent3, 250, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                let arc_r = sc(40, scale) as f32;
                let arc_y = sc(84, scale) as f32;
                let c1x = w as f32 * 0.28;
                let c2x = w as f32 * 0.72;
                for (cx, pct, lbl, sub, ca, cb) in [
                    (c1x, cpu, "CPU", String::new(), pal.accent, pal.accent3),
                    (c2x, ram, "RAM", fmt_num(format!("{ram_used:.0}/{ram_total:.0}G"), khmer), pal.accent2, pal.accent3),
                ] {
                    cv.draw_aa_arc(cx, arc_y, arc_r, 6.2 * scale, 180.0, 180.0, pct as f32 / 100.0, pal.track, 185, ca, cb);
                    cv.draw_alpha_text(sdc, f.time_md, &fmt_num(format!("{pct}%"), khmer), mk_rect(cx as i32 - sc(40, scale), arc_y as i32 - sc(26, scale), cx as i32 + sc(40, scale), arc_y as i32 - sc(1, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);
                    cv.draw_alpha_text(sdc, f.badge, lbl, mk_rect(cx as i32 - sc(36, scale), arc_y as i32 + sc(2, scale), cx as i32 + sc(36, scale), arc_y as i32 + sc(16, scale)), ca, 250, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                    if !sub.is_empty() {
                        cv.draw_alpha_text(sdc, f.badge, &sub, mk_rect(cx as i32 - sc(46, scale), arc_y as i32 + sc(14, scale), cx as i32 + sc(46, scale), arc_y as i32 + sc(27, scale)), pal.text_sec, 235, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    }
                }
                if !drives.is_empty() {
                    let show_n = drives.len().min(2) as i32;
                    let gap = sc(10, scale);
                    let pw_card = (w - pad * 2 - gap * (show_n - 1)) / show_n.max(1);
                    let pt = h - sc(50, scale);
                    let pb = h - sc(22, scale);
                    for (i, d) in drives.iter().take(2).enumerate() {
                        let pl = pad + i as i32 * (pw_card + gap);
                        let pr = pl + pw_card;
                        cv.fill_rounded_rect(pl, pt, pr, pb, sc(12, scale) as f32, Rgb::new(10, 38, 52), 205);
                        cv.stroke_rounded_rect(pl, pt, pr, pb, sc(12, scale) as f32, 1.0, pal.accent3, pal.accent2, 165);
                        cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{}: {} free", d.letter, format_gb_short(d.free_gb)), khmer), mk_rect(pl + sc(6, scale), pt, pr - sc(6, scale), pb), pal.text, 250, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);
                    }
                }
                return;
            }

            if pal.minecraft {
                // Minecraft Health/Armor Pixel Meters + Hotbar Square Inventory Slots for Drives!
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "[DRAG]" } else { "INVENTORY // STATS" }, mk_rect(pad, sc(16, scale), w - pad, sc(30, scale)), pal.accent, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                // Row 1: CPU crimson Heart-bar cells
                let y1 = sc(34, scale);
                cv.draw_alpha_text(sdc, f.badge, "HP / CPU", mk_rect(pad, y1, pad + sc(90, scale), y1 + sc(13, scale)), Rgb::new(255, 96, 96), 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{cpu}%"), khmer), mk_rect(w - sc(74, scale), y1, w - pad, y1 + sc(13, scale)), pal.text, 255, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_pixel_cell_bar(pad, y1 + sc(15, scale), w - pad, y1 + sc(26, scale), cpu as f32 / 100.0, Rgb::new(224, 54, 54), Rgb::new(255, 162, 162), pal.track, 10);

                // Row 2: RAM diamond-cyan Armor-bar cells
                let y2 = sc(66, scale);
                cv.draw_alpha_text(sdc, f.badge, "ARMOR / RAM", mk_rect(pad, y2, pad + sc(110, scale), y2 + sc(13, scale)), pal.accent2, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{ram_used:.1}/{ram_total:.0}G"), khmer), mk_rect(w - sc(108, scale), y2, w - pad, y2 + sc(13, scale)), pal.accent3, 255, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_pixel_cell_bar(pad, y2 + sc(15, scale), w - pad, y2 + sc(26, scale), ram as f32 / 100.0, pal.accent2, Rgb::new(196, 255, 250), pal.track, 10);

                // Bottom Hotbar: 3D Recessed Square Inventory Slots with Item-Durability Bars
                let slot_t = sc(104, scale);
                let slot_b = h - sc(12, scale);
                let show_n = drives.len().clamp(2, 4) as i32;
                let gap = sc(6, scale);
                let slot_w = (w - pad * 2 - gap * (show_n - 1)) / show_n;
                for i in 0..show_n {
                    let sl = pad + i * (slot_w + gap);
                    let sr = sl + slot_w;
                    cv.fill_rect(sl, slot_t, sr, slot_b, Rgb::new(22, 21, 20), 245);
                    cv.fill_rect(sl, slot_t, sr, slot_t + 2, Rgb::new(10, 10, 10), 255);
                    cv.fill_rect(sl, slot_t, sl + 2, slot_b, Rgb::new(10, 10, 10), 255);
                    cv.fill_rect(sl, slot_b - 2, sr, slot_b, Rgb::new(122, 120, 114), 220);
                    cv.fill_rect(sr - 2, slot_t, sr, slot_b, Rgb::new(122, 120, 114), 220);
                    if let Some(d) = drives.get(i as usize) {
                        cv.draw_alpha_text(sdc, f.badge, &format!("{}:", d.letter), mk_rect(sl + sc(5, scale), slot_t + sc(4, scale), sr - sc(5, scale), slot_t + sc(17, scale)), pal.accent3, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                        cv.draw_alpha_text(sdc, f.num_sm, &fmt_num(format!("{}%", d.pct), khmer), mk_rect(sl + sc(4, scale), slot_t + sc(16, scale), sr - sc(4, scale), slot_b - sc(22, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                        cv.draw_alpha_text(sdc, f.badge, &fmt_num(format_gb_short(d.free_gb), khmer), mk_rect(sl + sc(4, scale), slot_b - sc(23, scale), sr - sc(4, scale), slot_b - sc(11, scale)), pal.text_sec, 235, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                        // Minecraft item durability bar along slot bottom
                        let dl = sl + sc(6, scale);
                        let dr = sr - sc(6, scale);
                        cv.fill_rect(dl, slot_b - sc(8, scale), dr, slot_b - sc(5, scale), Rgb::new(8, 8, 8), 255);
                        let dur_col = if d.pct >= 85 { Rgb::new(240, 72, 62) } else if d.pct >= 65 { pal.accent3 } else { pal.accent };
                        let fw = ((dr - dl) as f32 * d.pct as f32 / 100.0) as i32;
                        if fw > 1 {
                            cv.fill_rect(dl, slot_b - sc(8, scale), dl + fw, slot_b - sc(5, scale), dur_col, 255);
                        }
                    }
                }
                return;
            }

            if pal.y2k {
                // Y2K Liquid-Chrome Pod: Left vertical glossy glass tubes (CPU | RAM) + Right translucent chrome drive pills
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG" } else { "CHROME // MATRIX" }, mk_rect(sc(18, scale), sc(10, scale), w - sc(56, scale), sc(24, scale)), pal.accent2, 250, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);

                let tube_t = sc(44, scale);
                let tube_b = h - sc(28, scale);
                let tube_w = sc(24, scale);
                for (i, (lbl, pct, ca, cb)) in [
                    ("CPU", cpu, pal.accent2, pal.accent),
                    ("RAM", ram, pal.accent3, pal.accent2),
                ].into_iter().enumerate() {
                    let cx = sc(42, scale) + i as i32 * sc(48, scale);
                    cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{pct}%"), khmer), mk_rect(cx - sc(24, scale), sc(27, scale), cx + sc(24, scale), sc(42, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);
                    cv.draw_glossy_vbar(cx - tube_w / 2, tube_t, cx + tube_w / 2, tube_b, pct as f32 / 100.0, ca, cb, pal.track);
                    cv.draw_alpha_text(sdc, f.badge, lbl, mk_rect(cx - sc(24, scale), tube_b + sc(4, scale), cx + sc(24, scale), h - sc(10, scale)), pal.accent3, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                }

                // Right stacked glossy chrome pill pods
                let rx = sc(124, scale);
                let rr = w - sc(18, scale);
                let mut py = sc(32, scale);
                let mut pods: Vec<(String, String, u32, Rgb)> = vec![(
                    "MEM".to_string(),
                    fmt_num(format!("{ram_used:.1}/{ram_total:.0}G"), khmer),
                    ram,
                    pal.accent,
                )];
                for d in drives.iter().take(2) {
                    pods.push((
                        format!("{}:", d.letter),
                        fmt_num(format!("{} free", format_gb_short(d.free_gb)), khmer),
                        d.pct,
                        pal.accent2,
                    ));
                }
                for (tag, val, pct, col) in pods {
                    let pb = py + sc(34, scale);
                    cv.fill_rounded_rect(rx, py, rr, pb, sc(14, scale) as f32, Rgb::new(16, 32, 54), 215);
                    cv.stroke_rounded_rect(rx, py, rr, pb, sc(14, scale) as f32, 1.1, pal.accent3, col, 185);
                    cv.draw_alpha_text(sdc, f.badge, &tag, mk_rect(rx + sc(10, scale), py + sc(4, scale), rx + sc(52, scale), py + sc(18, scale)), col, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_alpha_text(sdc, f.badge, &val, mk_rect(rx + sc(48, scale), py + sc(4, scale), rr - sc(10, scale), py + sc(18, scale)), pal.text, 250, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    let bl = rx + sc(10, scale);
                    let br = rr - sc(10, scale);
                    cv.fill_rounded_rect(bl, pb - sc(10, scale), br, pb - sc(5, scale), 2.5, pal.track, 190);
                    let fw = ((br - bl) as f32 * pct as f32 / 100.0) as i32;
                    if fw > 2 {
                        cv.fill_rounded_rect_grad(bl, pb - sc(10, scale), bl + fw, pb - sc(5, scale), 2.5, pal.accent2, pal.accent3, 255, true);
                    }
                    py += sc(40, scale);
                }
                return;
            }

            if pal.pop {
                // Warhol 2x2 Color-Block Grid: 4 vibrant color-blocked quadrants with thick black borders & giant bold %
                let off = sc(6, scale).max(5);
                let pw = w - off;
                let ph = h - off;
                let pad_p = sc(10, scale);
                let gap = sc(6, scale);
                let qw = (pw - pad_p * 2 - gap) / 2;
                let qh = (ph - pad_p * 2 - gap) / 2;
                let d0 = drives.first();
                let d1 = drives.get(1);
                let quads: [(String, String, String, u32, Rgb, Rgb); 4] = [
                    ("CPU".to_string(), fmt_num(format!("{cpu}%"), khmer), "LOAD".to_string(), cpu, pal.accent, Rgb::new(255, 255, 255)),
                    ("RAM".to_string(), fmt_num(format!("{ram}%"), khmer), fmt_num(format!("{ram_used:.1}/{ram_total:.0}G"), khmer), ram, pal.accent2, Rgb::new(14, 14, 18)),
                    (
                        d0.map(|d| format!("DRIVE {}:", d.letter)).unwrap_or_else(|| "C:".to_string()),
                        fmt_num(format!("{}%", d0.map(|d| d.pct).unwrap_or(0)), khmer),
                        d0.map(|d| fmt_num(format!("{} free", format_gb_short(d.free_gb)), khmer)).unwrap_or_default(),
                        d0.map(|d| d.pct).unwrap_or(0),
                        Rgb::new(255, 232, 74),
                        Rgb::new(14, 14, 18),
                    ),
                    (
                        d1.map(|d| format!("DRIVE {}:", d.letter)).unwrap_or_else(|| "D:".to_string()),
                        fmt_num(format!("{}%", d1.map(|d| d.pct).unwrap_or(0)), khmer),
                        d1.map(|d| fmt_num(format!("{} free", format_gb_short(d.free_gb)), khmer)).unwrap_or_default(),
                        d1.map(|d| d.pct).unwrap_or(0),
                        Rgb::new(255, 255, 255),
                        Rgb::new(14, 14, 18),
                    ),
                ];
                for (i, (lbl, big, sub, pct, qbg, fg)) in quads.into_iter().enumerate() {
                    let ql = pad_p + (i % 2) as i32 * (qw + gap);
                    let qt = pad_p + (i / 2) as i32 * (qh + gap);
                    let qr = ql + qw;
                    let qb = qt + qh;
                    cv.fill_rect(ql, qt, qr, qb, qbg, 255);
                    cv.stroke_rounded_rect(ql, qt, qr, qb, 0.0, 2.2, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                    cv.draw_alpha_text(sdc, f.badge, &lbl, mk_rect(ql + sc(7, scale), qt + sc(5, scale), qr - sc(6, scale), qt + sc(18, scale)), fg, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                    cv.draw_alpha_text(sdc, f.time_md, &big, mk_rect(ql + sc(6, scale), qt + sc(18, scale), qr - sc(6, scale), qb - sc(22, scale)), fg, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_alpha_text(sdc, f.badge, &sub, mk_rect(ql + sc(6, scale), qb - sc(24, scale), qr - sc(6, scale), qb - sc(11, scale)), fg, 230, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    let bl = ql + sc(7, scale);
                    let br = qr - sc(7, scale);
                    cv.fill_rect(bl, qb - sc(9, scale), br, qb - sc(4, scale), Rgb::new(14, 14, 18), 70);
                    let fw = ((br - bl) as f32 * pct as f32 / 100.0) as i32;
                    if fw > 2 {
                        cv.fill_rect(bl, qb - sc(9, scale), bl + fw, qb - sc(4, scale), Rgb::new(14, 14, 18), 235);
                    }
                }
                return;
            }

            if pal.lofi {
                // Cozy Analog Studio Mixer: cassette header + horizontal fader tracks with glowing circular mixer knobs
                cv.fill_rounded_rect(pad, sc(10, scale), w - pad, sc(27, scale), sc(6, scale) as f32, Rgb::new(48, 40, 74), 215);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "MIXER · DRAG" } else { "STUDIO MIXER  ·  LO-FI" }, mk_rect(pad + sc(8, scale), sc(10, scale), w - pad - sc(8, scale), sc(27, scale)), pal.accent, 250, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);

                let mut rows: Vec<(String, String, u32, Rgb)> = vec![
                    ("CH1 CPU".to_string(), fmt_num(format!("{cpu}%"), khmer), cpu, pal.accent),
                    ("CH2 RAM".to_string(), fmt_num(format!("{ram_used:.1}/{ram_total:.0}G"), khmer), ram, pal.accent2),
                ];
                for (idx, d) in drives.iter().take(MAX_DISPLAY_DRIVES).enumerate() {
                    rows.push((
                        format!("CH{} {}:", idx + 3, d.letter),
                        fmt_num(format_drive_size(d.used_gb, d.total_gb), khmer),
                        d.pct,
                        if d.pct >= 88 { pal.accent } else { pal.accent3 },
                    ));
                }
                let mut y = sc(35, scale);
                let step = sc(28, scale);
                for (lbl, val, pct, col) in rows {
                    cv.draw_alpha_text(sdc, f.badge, &lbl, mk_rect(pad, y, pad + sc(78, scale), y + sc(13, scale)), pal.text, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_alpha_text(sdc, f.badge, &val, mk_rect(pad + sc(78, scale), y, w - pad, y + sc(13, scale)), pal.accent3, 245, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_fader_bar(pad + sc(4, scale), y + sc(15, scale), w - pad - sc(4, scale), y + sc(25, scale), pct as f32 / 100.0, col, pal.track, pal.text, scale);
                    y += step;
                }
                return;
            }

            if pal.nordic {
                // Scandinavian Architectural 2-Column Editorial Sheet: big understated CPU/RAM left | hairline | crisp drive ledger right
                let mid = sc(134, scale);
                cv.fill_rect(mid, sc(14, scale), mid + 1, h - sc(14, scale), pal.border, 175);

                // Left top: CPU
                cv.draw_alpha_text(sdc, f.badge, "CPU", mk_rect(pad, sc(14, scale), mid - sc(10, scale), sc(28, scale)), pal.accent, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                cv.draw_alpha_text(sdc, f.time_md, &fmt_num(format!("{cpu}%"), khmer), mk_rect(pad, sc(28, scale), mid - sc(10, scale), sc(60, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.fill_rect(pad, sc(65, scale), mid - sc(14, scale), sc(67, scale), pal.track, 180);
                let cw = ((mid - sc(14, scale) - pad) as f32 * cpu as f32 / 100.0) as i32;
                if cw > 1 {
                    cv.fill_rect(pad, sc(65, scale), pad + cw, sc(67, scale), pal.accent, 245);
                }

                // Left horizontal divider + bottom RAM
                cv.fill_rect(pad, sc(79, scale), mid - sc(14, scale), sc(80, scale), pal.border, 140);
                cv.draw_alpha_text(sdc, f.badge, "RAM", mk_rect(pad, sc(86, scale), mid - sc(10, scale), sc(100, scale)), pal.accent2, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                cv.draw_alpha_text(sdc, f.time_md, &fmt_num(format!("{ram}%"), khmer), mk_rect(pad, sc(100, scale), mid - sc(10, scale), sc(130, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{ram_used:.1}/{ram_total:.0}G"), khmer), mk_rect(pad, sc(132, scale), mid - sc(10, scale), h - sc(12, scale)), pal.text_muted, 230, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                // Right column: Scandinavian Storage Table
                let rx = mid + sc(14, scale);
                cv.draw_alpha_text(sdc, f.badge, "STORAGE", mk_rect(rx, sc(14, scale), w - pad, sc(28, scale)), pal.text_muted, 235, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                let mut dy = sc(36, scale);
                for d in drives.iter().take(3) {
                    cv.fill_rect(rx, dy + sc(4, scale), rx + sc(4, scale), dy + sc(10, scale), pal.accent, 235);
                    cv.draw_alpha_text(sdc, f.badge, &format!("{}:", d.letter), mk_rect(rx + sc(8, scale), dy, rx + sc(34, scale), dy + sc(14, scale)), pal.text, 250, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.draw_alpha_text(sdc, f.badge, &fmt_num(format!("{} free", format_gb_short(d.free_gb)), khmer), mk_rect(rx + sc(32, scale), dy, w - pad, dy + sc(14, scale)), pal.text_sec, 235, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    cv.fill_rect(rx, dy + sc(18, scale), w - pad, dy + sc(21, scale), pal.track, 185);
                    let fw = ((w - pad - rx) as f32 * d.pct as f32 / 100.0) as i32;
                    if fw > 1 {
                        cv.fill_rect(rx, dy + sc(18, scale), rx + fw, dy + sc(21, scale), pal.accent2, 240);
                    }
                    dy += sc(36, scale);
                }
                return;
            }

            if pal.retro {
                // Retro amber CRT htop-style terminal inside recessed phosphor screen well
                let scr_l = sc(12, scale);
                let scr_t = sc(24, scale);
                let scr_r = w - sc(12, scale);
                let scr_b = h - sc(12, scale);
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "[ DRAG.MODE ]" } else { "[ SYS.MONITOR ]" },
                    mk_rect(scr_l, sc(7, scale), scr_r, sc(22, scale)),
                    pal.accent,
                    250,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.fill_rounded_rect(scr_l, scr_t, scr_r, scr_b, 4.0, Rgb::new(10, 7, 4), 222);
                cv.stroke_rounded_rect(scr_l, scr_t, scr_r, scr_b, 4.0, 1.0, pal.border, pal.border, 155);

                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    "RES METER",
                    mk_rect(scr_l + sc(8, scale), scr_t + sc(5, scale), scr_r - sc(70, scale), scr_t + sc(19, scale)),
                    pal.text_muted,
                    235,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    "USE",
                    mk_rect(scr_r - sc(70, scale), scr_t + sc(5, scale), scr_r - sc(8, scale), scr_t + sc(19, scale)),
                    pal.text_muted,
                    235,
                    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                let mut rows: Vec<(String, u32, String, Rgb)> = vec![
                    ("CPU".to_string(), cpu, format!("{cpu:>3}%"), pal.accent),
                    ("MEM".to_string(), ram, format!("{ram_used:.0}/{ram_total:.0}G"), pal.accent2),
                ];
                for d in drives.iter().take(MAX_DISPLAY_DRIVES) {
                    rows.push((
                        format!("{}:\\", d.letter),
                        d.pct,
                        format_drive_size(d.used_gb, d.total_gb),
                        if d.pct >= 88 { pal.accent2 } else { pal.text },
                    ));
                }
                let mut y = scr_t + sc(22, scale);
                let step = sc(21, scale);
                for (name, pct, val, col) in rows {
                    let bar = format_ascii_bar(pct, 10);
                    let line = format!("{name:<3} {bar} {val:>9}");
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        &line,
                        mk_rect(scr_l + sc(8, scale), y, scr_r - sc(6, scale), y + sc(17, scale)),
                        col,
                        250,
                        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                    y += step;
                }
                return;
            }

            if pal.neon {
                // Neon triple-arc deck (CPU, RAM, primary drive) + bottom drive pill chips
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "SYSTEM · DRAG" } else { "SYSTEM DECK" },
                    mk_rect(pad, sc(10, scale), w - pad, sc(24, scale)),
                    pal.accent3,
                    245,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    false,
                );
                let d_ring = sc(60, scale);
                let cy = sc(66, scale);
                let primary_drive = drives.first();
                let ring_count = if primary_drive.is_some() { 3 } else { 2 };
                let avail_w = w - pad * 2;
                let cell_w = avail_w / ring_count;
                let mut gauges = vec![
                    ("CPU".to_string(), cpu, pal.accent),
                    ("RAM".to_string(), ram, pal.accent2),
                ];
                if let Some(pd) = primary_drive {
                    gauges.push((format!("{}: DSK", pd.letter), pd.pct, pal.accent3));
                }
                for (i, (lbl, pct, col)) in gauges.into_iter().enumerate() {
                    let cx = pad + cell_w * i as i32 + cell_w / 2;
                    cv.draw_aa_ring(cx, cy, d_ring, 4.8 * scale, pct as f32 / 100.0, pal.track, 195, col, false);
                    cv.draw_alpha_text(
                        sdc,
                        f.body,
                        &format!("{pct}%"),
                        mk_rect(cx - d_ring / 2, cy - sc(10, scale), cx + d_ring / 2, cy + sc(10, scale)),
                        pal.text,
                        255,
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        &lbl,
                        mk_rect(cx - cell_w / 2, cy + d_ring / 2 + sc(2, scale), cx + cell_w / 2, cy + d_ring / 2 + sc(16, scale)),
                        pal.text_sec,
                        235,
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                }
                if !drives.is_empty() {
                    let pill_t = h - sc(30, scale);
                    let pill_b = h - sc(11, scale);
                    let show_n = drives.len().min(3) as i32;
                    let pgap = sc(6, scale);
                    let pw = (w - pad * 2 - pgap * (show_n - 1)) / show_n;
                    for (i, d) in drives.iter().take(3).enumerate() {
                        let pl = pad + i as i32 * (pw + pgap);
                        cv.fill_rounded_rect(pl, pill_t, pl + pw, pill_b, sc(8, scale) as f32, pal.surface, 225);
                        cv.stroke_rounded_rect(pl, pill_t, pl + pw, pill_b, sc(8, scale) as f32, 1.0, pal.border, pal.accent2, 120);
                        cv.draw_alpha_text(
                            sdc,
                            f.badge,
                            &format!("{}: {} free", d.letter, format_gb_short(d.free_gb)),
                            mk_rect(pl + sc(2, scale), pill_t, pl + pw - sc(2, scale), pill_b),
                            pal.text_sec,
                            245,
                            DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                            0,
                            false,
                        );
                    }
                }
                return;
            }

            // Obsidian: clean modern control card — dual rings on top + sleek storage list below
            cv.draw_alpha_text(
                sdc,
                f.badge,
                if self.cfg.edit_mode { "SYSTEM · DRAG" } else { "SYSTEM" },
                mk_rect(pad, sc(10, scale), w - pad, sc(24, scale)),
                if self.cfg.edit_mode { pal.accent } else { pal.text_muted },
                245,
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                sc(1, scale),
                false,
            );
            let d_ring = sc(64, scale);
            let cy = sc(64, scale);
            let left_cx = w / 4 + sc(8, scale);
            let right_cx = (w * 3) / 4 - sc(8, scale);

            cv.draw_aa_ring(left_cx, cy, d_ring, 5.5 * scale, cpu as f32 / 100.0, pal.track, 220, pal.accent, false);
            cv.draw_alpha_text(
                sdc,
                f.body,
                &fmt_num(format!("{cpu}%"), khmer),
                mk_rect(left_cx - d_ring / 2, cy - sc(10, scale), left_cx + d_ring / 2, cy + sc(10, scale)),
                pal.text,
                255,
                DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                false,
            );
            cv.draw_alpha_text(
                sdc,
                f.badge,
                "CPU",
                mk_rect(left_cx - d_ring / 2, cy + d_ring / 2 + sc(2, scale), left_cx + d_ring / 2, cy + d_ring / 2 + sc(18, scale)),
                pal.text_sec,
                240,
                DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                false,
            );

            cv.draw_aa_ring(right_cx, cy, d_ring, 5.5 * scale, ram as f32 / 100.0, pal.track, 220, pal.accent2, false);
            cv.draw_alpha_text(
                sdc,
                f.body,
                &fmt_num(format!("{ram}%"), khmer),
                mk_rect(right_cx - d_ring / 2, cy - sc(10, scale), right_cx + d_ring / 2, cy + sc(10, scale)),
                pal.text,
                255,
                DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                false,
            );
            cv.draw_alpha_text(
                sdc,
                f.badge,
                &fmt_num(format!("RAM {ram_used:.0}/{ram_total:.0}G"), khmer),
                mk_rect(right_cx - sc(56, scale), cy + d_ring / 2 + sc(2, scale), right_cx + sc(56, scale), cy + d_ring / 2 + sc(18, scale)),
                pal.text_sec,
                240,
                DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                false,
            );

            if !drives.is_empty() {
                cv.fill_rect(pad, sc(122, scale), w - pad, sc(123, scale), pal.border, 160);
                let mut dy = sc(130, scale);
                for d in drives.iter().take(MAX_DISPLAY_DRIVES) {
                    let col = if d.pct >= 88 { Rgb::new(251, 146, 60) } else { pal.accent2 };
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        &format!("{}:", d.letter),
                        mk_rect(pad, dy, pad + sc(28, scale), dy + sc(13, scale)),
                        pal.text,
                        245,
                        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        &fmt_num(format!("{}  ·  {} free", format_drive_size(d.used_gb, d.total_gb), format_gb_short(d.free_gb)), khmer),
                        mk_rect(pad + sc(28, scale), dy, w - pad, dy + sc(13, scale)),
                        pal.text_sec,
                        230,
                        DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                    cv.fill_rounded_rect(pad, dy + sc(17, scale), w - pad, dy + sc(22, scale), 2.5, pal.track, 210);
                    let fw = ((w - pad * 2) as f32 * d.pct as f32 / 100.0) as i32;
                    if fw > 2 {
                        cv.fill_rounded_rect(pad, dy + sc(17, scale), pad + fw, dy + sc(22, scale), 2.5, col, 245);
                    }
                    dy += sc(27, scale);
                }
            }
        }
    }

    fn render_media_canvas(&mut self, cv: &mut RgbaCanvas) {
        let style = self.style_for(WidgetKind::Media);
        let pal = self.palette_for_kind(WidgetKind::Media);
        let scale = self.eff_scale_for(WidgetKind::Media);
        let w = cv.w;
        let h = cv.h;
        let pad = sc(16, scale);
        let snap = self.media.clone();
        let thumb_photo = if self.cfg.media_show_thumbnail {
            snap.thumb.as_ref().map(|t| t.photo.clone())
        } else {
            None
        };
        self.media_hits.clear();
        self.paint_layered_backdrop(cv, &pal, scale);

        let _ = self.ensure_fonts(WidgetKind::Media);
        let f = &self.font_slots[WidgetKind::Media.idx()].as_ref().unwrap().fonts;
        let sdc = self.scratch_dc;

        let title = if snap.has_session {
            snap.title.as_str()
        } else {
            "Nothing playing"
        };
        let sub = if snap.has_session {
            if snap.artist.is_empty() {
                snap.source_app.as_str()
            } else {
                snap.artist.as_str()
            }
        } else {
            "Spotify · Chrome · YouTube"
        };
        let prog = progress_fraction(snap.position_secs, snap.duration_secs);
        let time_txt = if snap.has_session && snap.duration_secs > 0 {
            fmt_num(
                format!("{} / {}", format_mm_ss(snap.position_secs), format_mm_ss(snap.duration_secs)),
                self.cfg.khmer_numerals,
            )
        } else if snap.has_session {
            snap.source_app.clone()
        } else {
            "IDLE".to_string()
        };

        unsafe {
            let tag = if self.cfg.edit_mode {
                "DRAG MEDIA"
            } else if pal.mond {
                if snap.has_session {
                    "NOW PLAYING"
                } else {
                    "MEDIA IDLE"
                }
            } else if style == WidgetStyle::Cyber {
                "AUDIO // STREAM"
            } else if style == WidgetStyle::Retro {
                "[ DECK.01 ]"
            } else if snap.has_session {
                &snap.source_app
            } else {
                "MEDIA"
            };

            if pal.mond {
                let (content_l, content_r) = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(68, scale);
                    let art_l = sc(16, scale);
                    let art_t = (h - sc(10, scale) - art_sz) / 2;
                    cv.blit_pbgra_cover(photo, art_l, art_t, art_l + art_sz, art_t + art_sz, sc(8, scale) as f32);
                    cv.stroke_rounded_rect(art_l, art_t, art_l + art_sz, art_t + art_sz, sc(8, scale) as f32, 1.0, pal.border, pal.accent, 115);
                    (art_l + art_sz + sc(12, scale), w - pad)
                } else {
                    (pad, w - pad)
                };
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    tag,
                    mk_rect(content_l, sc(6, scale), content_r, sc(22, scale)),
                    pal.text_sec,
                    235,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(3, scale),
                    true,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.title,
                    title,
                    mk_rect(content_l, sc(22, scale), content_r, sc(44, scale)),
                    pal.text,
                    255,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    true,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    sub,
                    mk_rect(content_l, sc(43, scale), content_r, sc(61, scale)),
                    pal.text_sec,
                    230,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    true,
                );
                // Translucent pill ensures alpha > 0 so clicks land reliably on frameless skin.
                let pill_w = sc(120, scale);
                let pill_l = (content_l + content_r - pill_w) / 2;
                let pill_t = sc(65, scale);
                let pill_b = sc(95, scale);
                cv.fill_rounded_rect(pill_l, pill_t, pill_l + pill_w, pill_b, sc(15, scale) as f32, Rgb::new(14, 18, 26), 115);
                cv.stroke_rounded_rect(pill_l, pill_t, pill_l + pill_w, pill_b, sc(15, scale) as f32, 1.0, pal.border, pal.border, 90);

                let bw = pill_w / 3;
                for (i, cmd) in [
                    MediaCommand::Previous,
                    MediaCommand::TogglePlayPause,
                    MediaCommand::Next,
                ]
                .into_iter()
                .enumerate()
                {
                    let br = mk_rect(pill_l + i as i32 * bw, pill_t, pill_l + (i as i32 + 1) * bw, pill_b);
                    cv.draw_media_glyph(br, cmd, snap.is_playing, pal.text);
                    if !self.cfg.edit_mode {
                        self.media_hits.push(MediaHit { rect: br, cmd });
                    }
                }
                let bar_y = h - sc(11, scale);
                cv.fill_rect(sc(24, scale), bar_y, w - sc(24, scale), bar_y + 2, pal.track, 95);
                let pw = ((w - sc(48, scale)) as f32 * prog) as i32;
                if pw > 1 {
                    cv.fill_rect(sc(24, scale), bar_y, sc(24, scale) + pw, bar_y + 2, pal.accent, 255);
                }
                return;
            }

            if pal.minimal {
                // Frameless Swiss media strip: left accent stem, light text, unboxed glyphs, hairline scrubber
                cv.fill_rounded_rect(
                    sc(12, scale),
                    sc(16, scale),
                    sc(14, scale),
                    h - sc(22, scale),
                    1.0,
                    pal.accent,
                    230,
                );
                let ctrl_w = sc(84, scale);
                let txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(58, scale);
                    let art_l = sc(22, scale);
                    let art_t = sc(16, scale);
                    cv.blit_pbgra_cover(photo, art_l, art_t, art_l + art_sz, art_t + art_sz, sc(6, scale) as f32);
                    art_l + art_sz + sc(12, scale)
                } else {
                    sc(24, scale)
                };
                let txt_r = w - pad - ctrl_w;
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "MEDIA · DRAG" } else if snap.has_session { &snap.source_app } else { "MEDIA" },
                    mk_rect(txt_l, sc(12, scale), txt_r, sc(26, scale)),
                    pal.accent,
                    235,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    true,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.title,
                    title,
                    mk_rect(txt_l, sc(27, scale), txt_r, sc(50, scale)),
                    pal.text,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    true,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    sub,
                    mk_rect(txt_l, sc(49, scale), txt_r, sc(68, scale)),
                    pal.text_sec,
                    225,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    true,
                );
                let cx0 = w - pad - ctrl_w + sc(4, scale);
                let bw = sc(26, scale);
                for (i, cmd) in [
                    MediaCommand::Previous,
                    MediaCommand::TogglePlayPause,
                    MediaCommand::Next,
                ]
                .into_iter()
                .enumerate()
                {
                    let br = mk_rect(cx0 + i as i32 * bw, sc(26, scale), cx0 + (i as i32 + 1) * bw, sc(58, scale));
                    // Subtle low-alpha hit pad so clicks register reliably on frameless layered window.
                    cv.fill_rounded_rect(br.left, br.top, br.right, br.bottom, sc(12, scale) as f32, Rgb::new(14, 16, 22), 70);
                    cv.draw_media_glyph(br, cmd, snap.is_playing, if i == 1 { pal.accent } else { pal.text });
                    if !self.cfg.edit_mode {
                        self.media_hits.push(MediaHit { rect: br, cmd });
                    }
                }
                let by = h - sc(13, scale);
                let bar_l = sc(24, scale);
                cv.fill_rect(bar_l, by, w - pad, by + 1, pal.track, 90);
                let pw = ((w - pad - bar_l) as f32 * prog) as i32;
                if pw > 1 {
                    cv.fill_rect(bar_l, by, bar_l + pw, by + 2, pal.accent, 245);
                    cv.draw_aa_circle_fill((bar_l + pw) as f32, by as f32 + 0.8, 2.2, pal.accent, 255);
                }
                return;
            }

            if pal.robik {
                // Robik deck: vinyl/disc emblem (or circular album art) on left + info & pill dock on right
                let disc_cx = sc(52, scale) as f32;
                let disc_cy = h as f32 * 0.5 + sc(2, scale) as f32;
                let disc_r = sc(34, scale) as f32;
                if let Some(ref photo) = thumb_photo {
                    let dl = (disc_cx - disc_r).round() as i32;
                    let dt = (disc_cy - disc_r).round() as i32;
                    let dr = (disc_cx + disc_r).round() as i32;
                    let db = (disc_cy + disc_r).round() as i32;
                    cv.blit_pbgra_cover(photo, dl, dt, dr, db, disc_r);
                    cv.draw_aa_circle_stroke(disc_cx, disc_cy, disc_r, 1.8, pal.accent3, 225);
                    cv.draw_aa_circle_stroke(disc_cx, disc_cy, disc_r * 0.24, 1.2, pal.accent, 220);
                    cv.draw_aa_circle_fill(disc_cx, disc_cy, disc_r * 0.10, pal.bg, 255);
                } else {
                    cv.draw_aa_circle_fill(disc_cx, disc_cy, disc_r, Rgb::new(18, 12, 18), 240);
                    cv.draw_aa_circle_stroke(disc_cx, disc_cy, disc_r, 1.8, pal.accent3, 210);
                    cv.draw_aa_circle_stroke(disc_cx, disc_cy, disc_r * 0.72, 1.0, pal.track, 190);
                    cv.draw_aa_circle_stroke(disc_cx, disc_cy, disc_r * 0.48, 1.0, pal.accent2, 110);
                    cv.draw_aa_circle_fill(disc_cx, disc_cy, disc_r * 0.24, pal.accent, 255);
                    cv.draw_aa_circle_fill(disc_cx, disc_cy, disc_r * 0.08, pal.bg, 255);
                }

                let rx = sc(98, scale);
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "DRAG" } else if snap.has_session { &snap.source_app } else { "NOW PLAYING" },
                    mk_rect(rx, sc(14, scale), w - sc(90, scale), sc(28, scale)),
                    pal.accent2,
                    245,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(1, scale),
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &time_txt,
                    mk_rect(w - sc(96, scale), sc(14, scale), w - pad, sc(28, scale)),
                    pal.text_muted,
                    235,
                    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.title,
                    title,
                    mk_rect(rx, sc(28, scale), w - pad, sc(50, scale)),
                    pal.text,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    sub,
                    mk_rect(rx, sc(48, scale), w - pad, sc(66, scale)),
                    pal.text_sec,
                    230,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    false,
                );
                // Sunset progress bar
                let bt = sc(72, scale);
                let bb = sc(76, scale);
                cv.fill_rounded_rect(rx, bt, w - pad, bb, 2.0, pal.track, 215);
                let pw = ((w - pad - rx) as f32 * prog) as i32;
                if pw > 2 {
                    cv.fill_rounded_rect_grad(rx, bt, rx + pw, bb, 2.0, pal.accent3, pal.accent2, 255, true);
                }
                // Bottom pill transport dock
                let pill_w = sc(124, scale);
                let pill_t = sc(84, scale);
                let pill_b = sc(108, scale);
                let pill_l = rx;
                cv.fill_rounded_rect(pill_l, pill_t, pill_l + pill_w, pill_b, sc(12, scale) as f32, pal.surface, 235);
                cv.stroke_rounded_rect(pill_l, pill_t, pill_l + pill_w, pill_b, sc(12, scale) as f32, 1.0, pal.border, pal.accent, 140);
                let bw = pill_w / 3;
                for (i, cmd) in [
                    MediaCommand::Previous,
                    MediaCommand::TogglePlayPause,
                    MediaCommand::Next,
                ]
                .into_iter()
                .enumerate()
                {
                    let br = mk_rect(pill_l + i as i32 * bw, pill_t, pill_l + (i as i32 + 1) * bw, pill_b);
                    cv.draw_media_glyph(br, cmd, snap.is_playing, if i == 1 { pal.accent } else { pal.text });
                    if !self.cfg.edit_mode {
                        self.media_hits.push(MediaHit { rect: br, cmd });
                    }
                }
                return;
            }

            if pal.neon {
                // Neon media deck: optional cover left + text + circular progress-ring Play/Pause button
                let txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(66, scale);
                    let art_t = (h - art_sz) / 2;
                    cv.blit_pbgra_cover(photo, pad, art_t, pad + art_sz, art_t + art_sz, sc(8, scale) as f32);
                    cv.stroke_rounded_rect(pad, art_t, pad + art_sz, art_t + art_sz, sc(8, scale) as f32, 1.2, pal.accent, pal.accent2, 180);
                    pad + art_sz + sc(12, scale)
                } else {
                    pad
                };
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "MEDIA · DRAG" } else if snap.has_session { &snap.source_app } else { "NOW PLAYING" },
                    mk_rect(txt_l, sc(12, scale), w - sc(136, scale), sc(28, scale)),
                    pal.accent3,
                    245,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    false,
                );
                let txt_r = w - sc(142, scale);
                cv.draw_alpha_text(
                    sdc,
                    f.title,
                    title,
                    mk_rect(txt_l, sc(34, scale), txt_r, sc(58, scale)),
                    pal.text,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    sub,
                    mk_rect(txt_l, sc(58, scale), txt_r, sc(78, scale)),
                    pal.text_sec,
                    235,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &time_txt,
                    mk_rect(txt_l, sc(84, scale), txt_r, h - sc(14, scale)),
                    pal.accent2,
                    230,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );

                let play_cx = w - sc(68, scale);
                let play_cy = h / 2;
                let ring_d = sc(58, scale);
                cv.draw_aa_ring(play_cx, play_cy, ring_d, 4.0 * scale, prog, pal.track, 195, pal.accent2, false);
                cv.draw_aa_circle_fill(play_cx as f32, play_cy as f32, sc(20, scale) as f32, pal.accent, 235);
                let play_r = mk_rect(play_cx - sc(20, scale), play_cy - sc(20, scale), play_cx + sc(20, scale), play_cy + sc(20, scale));
                cv.draw_media_glyph(play_r, MediaCommand::TogglePlayPause, snap.is_playing, Rgb::new(250, 252, 255));

                let prev_r = mk_rect(play_cx - sc(58, scale), play_cy - sc(16, scale), play_cx - sc(32, scale), play_cy + sc(16, scale));
                let next_r = mk_rect(play_cx + sc(32, scale), play_cy - sc(16, scale), play_cx + sc(58, scale), play_cy + sc(16, scale));
                cv.draw_media_glyph(prev_r, MediaCommand::Previous, snap.is_playing, pal.text);
                cv.draw_media_glyph(next_r, MediaCommand::Next, snap.is_playing, pal.text);
                if !self.cfg.edit_mode {
                    self.media_hits.push(MediaHit { rect: prev_r, cmd: MediaCommand::Previous });
                    self.media_hits.push(MediaHit { rect: play_r, cmd: MediaCommand::TogglePlayPause });
                    self.media_hits.push(MediaHit { rect: next_r, cmd: MediaCommand::Next });
                }
                return;
            }

            if pal.sakura {
                // Japanese Shoji Music Plaque: left crimson kanji ribbon + centered track + blossom stem + bottom controls
                let rib_l = sc(14, scale);
                let rib_r = sc(38, scale);
                cv.fill_rounded_rect(rib_l, sc(14, scale), rib_r, h - sc(14, scale), sc(6, scale) as f32, pal.accent3, 235);
                cv.draw_alpha_text(sdc, f.title, "音", mk_rect(rib_l, sc(22, scale), rib_r, sc(52, scale)), Rgb::new(255, 248, 250), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.title, "楽", mk_rect(rib_l, sc(56, scale), rib_r, sc(86, scale)), pal.accent2, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                let txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(58, scale);
                    let art_l = rib_r + sc(10, scale);
                    let art_t = sc(16, scale);
                    cv.blit_pbgra_cover(photo, art_l, art_t, art_l + art_sz, art_t + art_sz, sc(8, scale) as f32);
                    cv.stroke_rounded_rect(art_l, art_t, art_l + art_sz, art_t + art_sz, sc(8, scale) as f32, 1.0, pal.border, pal.accent2, 175);
                    art_l + art_sz + sc(10, scale)
                } else {
                    rib_r + sc(12, scale)
                };
                cv.draw_alpha_text(sdc, f.title, title, mk_rect(txt_l, sc(16, scale), w - pad, sc(40, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
                cv.draw_alpha_text(sdc, f.small, sub, mk_rect(txt_l, sc(38, scale), w - pad, sc(58, scale)), pal.text_sec, 235, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);

                let bar_l = rib_r + sc(12, scale);
                let bt = sc(68, scale);
                cv.fill_rounded_rect(bar_l, bt, w - pad, bt + sc(4, scale), 2.0, pal.track, 200);
                let fw = ((w - pad - bar_l) as f32 * prog) as i32;
                if fw > 2 {
                    cv.fill_rounded_rect_grad(bar_l, bt, bar_l + fw, bt + sc(4, scale), 2.0, pal.accent3, pal.accent2, 255, true);
                }
                cv.draw_alpha_text(sdc, f.badge, &time_txt, mk_rect(bar_l, sc(80, scale), w - sc(136, scale), h - sc(12, scale)), pal.accent, 235, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                let pill_w = sc(108, scale);
                let pill_l = w - pad - pill_w;
                let pill_t = sc(80, scale);
                let pill_b = h - sc(12, scale);
                cv.fill_rounded_rect(pill_l, pill_t, pill_l + pill_w, pill_b, sc(12, scale) as f32, pal.surface, 230);
                cv.stroke_rounded_rect(pill_l, pill_t, pill_l + pill_w, pill_b, sc(12, scale) as f32, 1.0, pal.border, pal.accent2, 160);
                let bw = pill_w / 3;
                for (i, cmd) in [MediaCommand::Previous, MediaCommand::TogglePlayPause, MediaCommand::Next].into_iter().enumerate() {
                    let br = mk_rect(pill_l + i as i32 * bw, pill_t, pill_l + (i as i32 + 1) * bw, pill_b);
                    cv.draw_media_glyph(br, cmd, snap.is_playing, if i == 1 { pal.accent } else { pal.text });
                    if !self.cfg.edit_mode {
                        self.media_hits.push(MediaHit { rect: br, cmd });
                    }
                }
                return;
            }

            if pal.ghibli {
                // Storybook Music Box: centered serif title + bottom centered gold emblem controls
                let txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(62, scale);
                    let art_t = (h - art_sz) / 2;
                    cv.blit_pbgra_cover(photo, pad, art_t, pad + art_sz, art_t + art_sz, sc(10, scale) as f32);
                    cv.stroke_rounded_rect(pad, art_t, pad + art_sz, art_t + art_sz, sc(10, scale) as f32, 1.2, pal.border, pal.accent, 190);
                    pad + art_sz + sc(12, scale)
                } else {
                    pad
                };
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "— DRAG —" } else { "— MELODY —" }, mk_rect(txt_l, sc(11, scale), w - pad, sc(25, scale)), pal.accent, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                cv.draw_alpha_text(sdc, f.title, title, mk_rect(txt_l, sc(26, scale), w - pad, sc(48, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
                cv.draw_alpha_text(sdc, f.small, sub, mk_rect(txt_l, sc(47, scale), w - pad, sc(65, scale)), pal.text_sec, 235, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);

                let mid_x = (txt_l + w - pad) / 2;
                let cy = sc(84, scale);
                let play_r = mk_rect(mid_x - sc(16, scale), cy - sc(16, scale), mid_x + sc(16, scale), cy + sc(16, scale));
                cv.draw_aa_circle_fill(mid_x as f32, cy as f32, sc(15, scale) as f32, pal.accent, 240);
                cv.draw_aa_circle_stroke(mid_x as f32, cy as f32, sc(18, scale) as f32, 1.0, pal.border, 170);
                cv.draw_media_glyph(play_r, MediaCommand::TogglePlayPause, snap.is_playing, Rgb::new(16, 30, 26));
                let prev_r = mk_rect(mid_x - sc(50, scale), cy - sc(14, scale), mid_x - sc(24, scale), cy + sc(14, scale));
                let next_r = mk_rect(mid_x + sc(24, scale), cy - sc(14, scale), mid_x + sc(50, scale), cy + sc(14, scale));
                cv.draw_media_glyph(prev_r, MediaCommand::Previous, snap.is_playing, pal.text);
                cv.draw_media_glyph(next_r, MediaCommand::Next, snap.is_playing, pal.text);
                if !self.cfg.edit_mode {
                    self.media_hits.push(MediaHit { rect: prev_r, cmd: MediaCommand::Previous });
                    self.media_hits.push(MediaHit { rect: play_r, cmd: MediaCommand::TogglePlayPause });
                    self.media_hits.push(MediaHit { rect: next_r, cmd: MediaCommand::Next });
                }
                let by = h - sc(13, scale);
                cv.fill_rounded_rect(txt_l + sc(8, scale), by, w - pad - sc(8, scale), by + 3, 1.5, pal.track, 195);
                let fw = ((w - pad - txt_l - sc(16, scale)) as f32 * prog) as i32;
                if fw > 2 {
                    cv.fill_rounded_rect_grad(txt_l + sc(8, scale), by, txt_l + sc(8, scale) + fw, by + 3, 1.5, pal.accent, pal.accent2, 250, true);
                }
                return;
            }

            if pal.vapor {
                // Retro 80s Win95 Synth Player: titlebar AUDIO.EXE + recessed neon screen + bottom arcade transport
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG.EXE" } else { "AUDIO.EXE" }, mk_rect(sc(10, scale), sc(3, scale), w - sc(68, scale), sc(20, scale)), Rgb::new(255, 252, 255), 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                let txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(48, scale);
                    let art_t = sc(28, scale);
                    cv.blit_pbgra_cover(photo, pad, art_t, pad + art_sz, art_t + art_sz, 2.0);
                    cv.stroke_rounded_rect(pad, art_t, pad + art_sz, art_t + art_sz, 2.0, 1.2, pal.accent, pal.accent2, 210);
                    pad + art_sz + sc(10, scale)
                } else {
                    pad
                };
                cv.draw_alpha_text(sdc, f.title, title, mk_rect(txt_l, sc(28, scale), w - sc(112, scale), sc(50, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, true);
                cv.draw_alpha_text(sdc, f.small, sub, mk_rect(txt_l, sc(50, scale), w - sc(112, scale), sc(68, scale)), pal.accent3, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, true);
                cv.draw_alpha_text(sdc, f.badge, &time_txt, mk_rect(w - sc(112, scale), sc(30, scale), w - pad, sc(48, scale)), pal.accent2, 245, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);

                let bar_t = sc(78, scale);
                cv.fill_rect(pad, bar_t, w - pad, bar_t + sc(4, scale), pal.track, 200);
                let fw = ((w - pad * 2) as f32 * prog) as i32;
                if fw > 2 {
                    cv.fill_rounded_rect_grad(pad, bar_t, pad + fw, bar_t + sc(4, scale), 1.0, pal.accent, pal.accent2, 255, true);
                }
                let btn_t = sc(88, scale);
                let btn_b = h - sc(10, scale);
                let gap = sc(8, scale);
                let bw = (w - pad * 2 - gap * 2) / 3;
                for (i, cmd) in [MediaCommand::Previous, MediaCommand::TogglePlayPause, MediaCommand::Next].into_iter().enumerate() {
                    let bl = pad + i as i32 * (bw + gap);
                    let br = mk_rect(bl, btn_t, bl + bw, btn_b);
                    cv.fill_rounded_rect(br.left, br.top, br.right, br.bottom, 3.0, if i == 1 { pal.accent } else { Rgb::new(22, 10, 44) }, 235);
                    cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, 3.0, 1.1, pal.accent2, pal.accent, 210);
                    cv.draw_media_glyph(br, cmd, snap.is_playing, Rgb::new(255, 252, 255));
                    if !self.cfg.edit_mode {
                        self.media_hits.push(MediaHit { rect: br, cmd });
                    }
                }
                return;
            }

            if pal.pop {
                // Warhol Split-Block Deck: left hot-pink panel with big circular sticker Play + right Ben-Day info & cyan bar
                let off = sc(6, scale).max(5);
                let pw = w - off;
                let ph = h - off;
                let split_x = sc(106, scale);
                cv.fill_rect(2, 2, split_x, ph - 2, pal.accent, 255);
                cv.fill_rect(split_x, 2, split_x + sc(3, scale).max(2), ph - 2, Rgb::new(14, 14, 18), 255);

                let play_cx = split_x / 2;
                let play_cy = ph / 2 - sc(10, scale);
                let pr = sc(20, scale) as f32;
                cv.draw_aa_circle_fill(play_cx as f32, play_cy as f32, pr, pal.accent3, 255);
                cv.draw_aa_circle_stroke(play_cx as f32, play_cy as f32, pr, 2.2, Rgb::new(14, 14, 18), 255);
                let play_r = mk_rect(play_cx - sc(20, scale), play_cy - sc(20, scale), play_cx + sc(20, scale), play_cy + sc(20, scale));
                cv.draw_media_glyph(play_r, MediaCommand::TogglePlayPause, snap.is_playing, Rgb::new(14, 14, 18));
                let prev_r = mk_rect(sc(10, scale), ph - sc(32, scale), split_x / 2 - sc(4, scale), ph - sc(8, scale));
                let next_r = mk_rect(split_x / 2 + sc(4, scale), ph - sc(32, scale), split_x - sc(10, scale), ph - sc(8, scale));
                for (r, cmd) in [(prev_r, MediaCommand::Previous), (next_r, MediaCommand::Next)] {
                    cv.fill_rect(r.left, r.top, r.right, r.bottom, Rgb::new(255, 255, 255), 255);
                    cv.stroke_rounded_rect(r.left, r.top, r.right, r.bottom, 0.0, 1.6, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                    cv.draw_media_glyph(r, cmd, snap.is_playing, Rgb::new(14, 14, 18));
                }
                if !self.cfg.edit_mode {
                    self.media_hits.push(MediaHit { rect: prev_r, cmd: MediaCommand::Previous });
                    self.media_hits.push(MediaHit { rect: play_r, cmd: MediaCommand::TogglePlayPause });
                    self.media_hits.push(MediaHit { rect: next_r, cmd: MediaCommand::Next });
                }

                let rx = split_x + sc(12, scale);
                let rr = pw - sc(12, scale);
                let txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(48, scale);
                    cv.blit_pbgra_cover(photo, rx, sc(14, scale), rx + art_sz, sc(14, scale) + art_sz, 0.0);
                    cv.stroke_rounded_rect(rx, sc(14, scale), rx + art_sz, sc(14, scale) + art_sz, 0.0, 1.8, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                    rx + art_sz + sc(10, scale)
                } else {
                    rx
                };
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG!" } else { "NOW PLAYING!" }, mk_rect(txt_l, sc(12, scale), rr, sc(28, scale)), pal.accent, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                cv.draw_alpha_text(sdc, f.title, title, mk_rect(txt_l, sc(28, scale), rr, sc(52, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
                cv.draw_alpha_text(sdc, f.small, sub, mk_rect(txt_l, sc(52, scale), rr, sc(70, scale)), pal.text_sec, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
                let bt = ph - sc(26, scale);
                let bb = ph - sc(15, scale);
                cv.fill_rect(rx, bt, rr, bb, Rgb::new(255, 255, 255), 255);
                let fw = ((rr - rx) as f32 * prog) as i32;
                if fw > 2 {
                    cv.fill_rect(rx, bt, rx + fw, bb, pal.accent2, 255);
                }
                cv.stroke_rounded_rect(rx, bt, rr, bb, 0.0, 1.6, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                return;
            }

            if pal.manga {
                let pw = w - sc(5, scale).max(4);
                cv.fill_rect(sc(14, scale), sc(10, scale), sc(118, scale), sc(28, scale), pal.accent, 255);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG!" } else if pal.pop { "PLAY!" } else { "BGM!!" }, mk_rect(sc(14, scale), sc(10, scale), sc(118, scale), sc(28, scale)), Rgb::new(255, 252, 246), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                cv.draw_alpha_text(sdc, f.badge, &time_txt, mk_rect(pw - sc(108, scale), sc(10, scale), pw - sc(14, scale), sc(28, scale)), pal.text, 245, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

                let ctrl_w = sc(104, scale);
                let txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(52, scale);
                    let art_l = sc(16, scale);
                    let art_t = sc(35, scale);
                    cv.blit_pbgra_cover(photo, art_l, art_t, art_l + art_sz, art_t + art_sz, 0.0);
                    cv.stroke_rounded_rect(art_l, art_t, art_l + art_sz, art_t + art_sz, 0.0, 1.8, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                    art_l + art_sz + sc(10, scale)
                } else {
                    sc(16, scale)
                };
                let txt_r = pw - sc(16, scale) - ctrl_w - sc(8, scale);
                cv.draw_alpha_text(sdc, f.title, title, mk_rect(txt_l, sc(36, scale), txt_r, sc(60, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
                cv.draw_alpha_text(sdc, f.small, sub, mk_rect(txt_l, sc(60, scale), txt_r, sc(80, scale)), pal.text_sec, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);

                let cx0 = pw - sc(14, scale) - ctrl_w;
                let bt = sc(42, scale);
                let bb = sc(76, scale);
                let bw = sc(30, scale);
                for (i, cmd) in [MediaCommand::Previous, MediaCommand::TogglePlayPause, MediaCommand::Next].into_iter().enumerate() {
                    let bl = cx0 + i as i32 * (bw + sc(6, scale));
                    let br = mk_rect(bl, bt, bl + bw, bb);
                    cv.fill_rect(br.left, br.top, br.right, br.bottom, if i == 1 { pal.accent } else { Rgb::new(255, 253, 248) }, 255);
                    cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, 0.0, 1.8, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                    cv.draw_media_glyph(br, cmd, snap.is_playing, if i == 1 { Rgb::new(255, 252, 246) } else { Rgb::new(14, 14, 18) });
                    if !self.cfg.edit_mode {
                        self.media_hits.push(MediaHit { rect: br, cmd });
                    }
                }
                let bar_t = h - sc(26, scale);
                let bar_b = h - sc(17, scale);
                cv.fill_rect(sc(16, scale), bar_t, pw - sc(14, scale), bar_b, Rgb::new(228, 222, 208), 255);
                let fw = ((pw - sc(30, scale)) as f32 * prog) as i32;
                if fw > 2 {
                    cv.fill_rect(sc(16, scale), bar_t, sc(16, scale) + fw, bar_b, pal.accent, 255);
                }
                cv.stroke_rounded_rect(sc(16, scale), bar_t, pw - sc(14, scale), bar_b, 0.0, 1.4, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                return;
            }

            if pal.mecha {
                cv.fill_rect(pad, sc(10, scale), pad + sc(62, scale), sc(24, scale), pal.accent, 255);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG" } else { "AUDIO" }, mk_rect(pad, sc(10, scale), pad + sc(62, scale), sc(24, scale)), Rgb::new(12, 12, 14), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, &time_txt, mk_rect(w - sc(110, scale), sc(10, scale), w - pad, sc(24, scale)), pal.accent2, 245, DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                let ctrl_w = sc(102, scale);
                let txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(52, scale);
                    let art_t = sc(32, scale);
                    cv.blit_pbgra_cover(photo, pad, art_t, pad + art_sz, art_t + art_sz, 0.0);
                    cv.stroke_rounded_rect(pad, art_t, pad + art_sz, art_t + art_sz, 0.0, 1.2, pal.border, pal.accent2, 220);
                    pad + art_sz + sc(10, scale)
                } else {
                    pad
                };
                let txt_r = w - pad - ctrl_w - sc(8, scale);
                cv.draw_alpha_text(sdc, f.title, title, mk_rect(txt_l, sc(36, scale), txt_r, sc(58, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
                cv.draw_alpha_text(sdc, f.small, sub, mk_rect(txt_l, sc(58, scale), txt_r, sc(78, scale)), pal.text_sec, 235, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);
                let cx0 = w - pad - ctrl_w;
                let bt = sc(40, scale);
                let bb = sc(74, scale);
                let bw = sc(30, scale);
                for (i, cmd) in [MediaCommand::Previous, MediaCommand::TogglePlayPause, MediaCommand::Next].into_iter().enumerate() {
                    let bl = cx0 + i as i32 * (bw + sc(6, scale));
                    let br = mk_rect(bl, bt, bl + bw, bb);
                    cv.fill_rect(br.left, br.top, br.right, br.bottom, if i == 1 { pal.accent } else { pal.surface }, 245);
                    cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, 0.0, 1.0, if i == 1 { pal.accent } else { pal.border }, pal.accent2, 210);
                    cv.draw_media_glyph(br, cmd, snap.is_playing, if i == 1 { Rgb::new(12, 12, 14) } else { pal.text });
                    if !self.cfg.edit_mode {
                        self.media_hits.push(MediaHit { rect: br, cmd });
                    }
                }
                cv.draw_segmented_bar(pad, h - sc(26, scale), w - pad, h - sc(18, scale), prog, pal.accent2, pal.track, 24);
                return;
            }

            if pal.retro {
                // Retro amber CRT cassette deck: twin micro reels + recessed track display + bottom keycaps
                let scr_l = sc(14, scale);
                let scr_r = w - sc(14, scale);
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    tag,
                    mk_rect(scr_l, sc(7, scale), w - sc(110, scale), sc(22, scale)),
                    pal.accent,
                    250,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &time_txt,
                    mk_rect(w - sc(110, scale), sc(7, scale), scr_r, sc(22, scale)),
                    pal.text_sec,
                    235,
                    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                let well_t = sc(24, scale);
                let well_b = sc(74, scale);
                cv.fill_rounded_rect(scr_l, well_t, scr_r, well_b, 4.0, Rgb::new(10, 7, 4), 225);
                cv.stroke_rounded_rect(scr_l, well_t, scr_r, well_b, 4.0, 1.0, pal.border, pal.border, 160);
                // Cover art inside recessed well (or twin mini cassette reels when hidden/absent)
                let well_txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = (well_b - well_t - sc(8, scale)).max(24);
                    let art_l = scr_l + sc(6, scale);
                    let art_t = well_t + sc(4, scale);
                    cv.blit_pbgra_cover(photo, art_l, art_t, art_l + art_sz, art_t + art_sz, 2.0);
                    cv.stroke_rounded_rect(art_l, art_t, art_l + art_sz, art_t + art_sz, 2.0, 1.0, pal.accent, pal.border, 185);
                    art_l + art_sz + sc(10, scale)
                } else {
                    for rx in [scr_l + sc(22, scale), scr_l + sc(50, scale)] {
                        let ry = (well_t + well_b) / 2;
                        cv.draw_aa_circle_stroke(rx as f32, ry as f32, sc(9, scale) as f32, 1.5, pal.accent, 230);
                        cv.draw_aa_circle_fill(rx as f32, ry as f32, sc(3, scale) as f32, pal.accent2, 235);
                    }
                    scr_l + sc(70, scale)
                };
                cv.draw_alpha_text(
                    sdc,
                    f.title,
                    &format!(">{title}"),
                    mk_rect(well_txt_l, well_t + sc(4, scale), scr_r - sc(8, scale), well_t + sc(26, scale)),
                    pal.text,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    sub,
                    mk_rect(well_txt_l, well_t + sc(26, scale), scr_r - sc(8, scale), well_b - sc(4, scale)),
                    pal.text_sec,
                    230,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    false,
                );
                cv.draw_segmented_bar(scr_l, sc(80, scale), scr_r, sc(86, scale), prog, pal.accent, pal.track, 24);
                // Bottom tactile keycap buttons
                let btn_t = sc(92, scale);
                let btn_b = h - sc(10, scale);
                let gap = sc(8, scale);
                let bw = (scr_r - scr_l - gap * 2) / 3;
                for (i, (cmd, lbl)) in [
                    (MediaCommand::Previous, "[|<] PREV"),
                    (MediaCommand::TogglePlayPause, if snap.is_playing { "[||] PAUSE" } else { "[ >] PLAY" }),
                    (MediaCommand::Next, "NEXT [>|]"),
                ]
                .into_iter()
                .enumerate()
                {
                    let bl = scr_l + i as i32 * (bw + gap);
                    let br = mk_rect(bl, btn_t, bl + bw, btn_b);
                    cv.fill_rounded_rect(br.left, br.top, br.right, br.bottom, 3.0, if i == 1 { pal.accent } else { pal.surface }, 240);
                    cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, 3.0, 1.0, pal.border, pal.border, 190);
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        lbl,
                        br,
                        if i == 1 { Rgb::new(18, 12, 6) } else { pal.text },
                        255,
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                    if !self.cfg.edit_mode {
                        self.media_hits.push(MediaHit { rect: br, cmd });
                    }
                }
                return;
            }

            if pal.chamfer {
                // Cyber HUD media deck: header strip + recessed track well + sharp square transport pads
                cv.draw_aa_circle_fill(pad as f32 + 3.0, sc(16, scale) as f32, (2.6 * scale).max(2.0), if snap.is_playing { pal.done } else { pal.accent2 }, 255);
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    tag,
                    mk_rect(pad + sc(10, scale), sc(8, scale), w - sc(104, scale), sc(24, scale)),
                    pal.accent,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &time_txt,
                    mk_rect(w - sc(108, scale), sc(8, scale), w - pad, sc(24, scale)),
                    pal.accent2,
                    245,
                    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    false,
                );
                cv.fill_rect(pad, sc(27, scale), w - pad, sc(28, scale), pal.border, 150);

                let ctrl_w = sc(102, scale);
                let well_r = w - pad - ctrl_w - sc(8, scale);
                cv.fill_rounded_rect(pad, sc(35, scale), well_r, sc(84, scale), 2.0, Rgb::new(4, 9, 16), 215);
                cv.stroke_rounded_rect(pad, sc(35, scale), well_r, sc(84, scale), 2.0, 1.0, pal.border, pal.accent, 110);
                let well_txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(41, scale);
                    let art_l = pad + sc(4, scale);
                    let art_t = sc(39, scale);
                    cv.blit_pbgra_cover(photo, art_l, art_t, art_l + art_sz, art_t + art_sz, 0.0);
                    cv.stroke_rounded_rect(art_l, art_t, art_l + art_sz, art_t + art_sz, 0.0, 1.0, pal.accent, pal.accent2, 200);
                    art_l + art_sz + sc(9, scale)
                } else {
                    pad + sc(8, scale)
                };
                cv.draw_alpha_text(
                    sdc,
                    f.title,
                    title,
                    mk_rect(well_txt_l, sc(40, scale), well_r - sc(8, scale), sc(61, scale)),
                    pal.text,
                    255,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    false,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    sub,
                    mk_rect(well_txt_l, sc(61, scale), well_r - sc(8, scale), sc(79, scale)),
                    pal.text_sec,
                    235,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    false,
                );

                let cx_start = w - pad - ctrl_w;
                let btn_y = sc(42, scale);
                let btn_h = sc(34, scale);
                let btn_w = sc(30, scale);
                let gap = sc(6, scale);
                for (i, cmd) in [
                    MediaCommand::Previous,
                    MediaCommand::TogglePlayPause,
                    MediaCommand::Next,
                ]
                .into_iter()
                .enumerate()
                {
                    let bl = cx_start + i as i32 * (btn_w + gap);
                    let br = mk_rect(bl, btn_y, bl + btn_w, btn_y + btn_h);
                    cv.fill_rect(br.left, br.top, br.right, br.bottom, if i == 1 { pal.accent } else { pal.surface }, 245);
                    cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, 0.0, 1.0, if i == 1 { pal.accent } else { pal.border }, pal.accent2, 200);
                    cv.draw_media_glyph(br, cmd, snap.is_playing, if i == 1 { Rgb::new(8, 12, 18) } else { pal.text });
                    if !self.cfg.edit_mode {
                        self.media_hits.push(MediaHit { rect: br, cmd });
                    }
                }
                cv.draw_segmented_bar(pad, h - sc(20, scale), w - pad, h - sc(13, scale), prog, pal.accent, pal.track, 24);
                return;
            }

            if pal.summer || pal.minecraft || pal.y2k || pal.lofi || pal.nordic {
                // Distinct skin-native Media decks for Summer, Minecraft, Y2K, Lo-Fi, Nordic
                let txt_l = if let Some(ref photo) = thumb_photo {
                    let art_sz = sc(58, scale);
                    let art_t = if pal.minecraft { sc(22, scale) } else { (h - art_sz) / 2 };
                    let art_r = if pal.minecraft { 0.0 } else if pal.y2k || pal.summer { art_sz as f32 * 0.5 } else { sc(8, scale) as f32 };
                    cv.blit_pbgra_cover(photo, pad, art_t, pad + art_sz, art_t + art_sz, art_r);
                    cv.stroke_rounded_rect(pad, art_t, pad + art_sz, art_t + art_sz, art_r, 1.4, pal.border, pal.accent, 210);
                    pad + art_sz + sc(12, scale)
                } else if pal.minecraft {
                    let sl = pad;
                    let st = sc(24, scale);
                    let sz = sc(54, scale);
                    cv.fill_rect(sl, st, sl + sz, st + sz, Rgb::new(18, 17, 16), 245);
                    cv.stroke_rounded_rect(sl, st, sl + sz, st + sz, 0.0, 1.4, Rgb::new(112, 110, 104), Rgb::new(12, 12, 12), 230);
                    let dcx = (sl + sz / 2) as f32;
                    let dcy = (st + sz / 2) as f32;
                    cv.draw_aa_circle_fill(dcx, dcy, sc(17, scale) as f32, Rgb::new(28, 30, 34), 255);
                    cv.draw_aa_circle_stroke(dcx, dcy, sc(17, scale) as f32, 1.6, pal.accent, 240);
                    cv.draw_aa_circle_fill(dcx, dcy, sc(6, scale) as f32, pal.accent2, 255);
                    sl + sz + sc(12, scale)
                } else {
                    pad
                };
                let top_y = if pal.minecraft { sc(16, scale) } else { sc(10, scale) };
                let hdr = if self.cfg.edit_mode {
                    "DRAG"
                } else if pal.summer {
                    "BEACH RADIO"
                } else if pal.minecraft {
                    "JUKEBOX"
                } else if pal.y2k {
                    "MP3 // Y2K"
                } else if pal.lofi {
                    "TAPE DECK · LO-FI"
                } else {
                    "AUDIO"
                };
                let ctrl_w = sc(104, scale);
                let txt_r = w - pad - ctrl_w - sc(6, scale);
                cv.draw_alpha_text(sdc, f.badge, hdr, mk_rect(txt_l, top_y, txt_r, top_y + sc(14, scale)), pal.accent, 250, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                cv.draw_alpha_text(sdc, f.title, title, mk_rect(txt_l, top_y + sc(16, scale), txt_r, top_y + sc(40, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, pal.summer || pal.y2k);
                cv.draw_alpha_text(sdc, f.small, sub, mk_rect(txt_l, top_y + sc(40, scale), txt_r, top_y + sc(58, scale)), pal.text_sec, 238, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0, 0, false);

                let cx0 = w - pad - ctrl_w;
                let bt = top_y + sc(18, scale);
                let bb = bt + sc(32, scale);
                let bw = sc(30, scale);
                let icon_on_accent = if pal.accent.luminance() > 145.0 { Rgb::new(14, 16, 22) } else { Rgb::new(250, 252, 255) };
                for (i, cmd) in [MediaCommand::Previous, MediaCommand::TogglePlayPause, MediaCommand::Next].into_iter().enumerate() {
                    let bl = cx0 + i as i32 * (bw + sc(6, scale));
                    let br = mk_rect(bl, bt, bl + bw, bb);
                    let rad = if pal.minecraft { 0.0 } else if pal.y2k || pal.summer || pal.lofi || pal.nordic { sc(15, scale) as f32 } else { sc(8, scale) as f32 };
                    if pal.nordic {
                        cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, rad, if i == 1 { 1.6 } else { 1.0 }, if i == 1 { pal.accent } else { pal.border }, pal.accent2, 230);
                        cv.draw_media_glyph(br, cmd, snap.is_playing, if i == 1 { pal.accent } else { pal.text });
                    } else {
                        cv.fill_rounded_rect(br.left, br.top, br.right, br.bottom, rad, if i == 1 { pal.accent } else { pal.surface }, 240);
                        cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, rad, 1.1, if pal.y2k { pal.accent3 } else { pal.border }, pal.accent2, 200);
                        cv.draw_media_glyph(br, cmd, snap.is_playing, if i == 1 { icon_on_accent } else { pal.text });
                    }
                    if !self.cfg.edit_mode {
                        self.media_hits.push(MediaHit { rect: br, cmd });
                    }
                }
                let bar_y = h - sc(22, scale);
                if pal.minecraft {
                    cv.draw_pixel_cell_bar(pad, bar_y, w - pad, bar_y + sc(8, scale), prog, pal.accent, Rgb::new(188, 255, 136), pal.track, 18);
                } else if pal.lofi {
                    cv.draw_fader_bar(pad, bar_y, w - pad, bar_y + sc(10, scale), prog, pal.accent, pal.track, pal.text, scale);
                } else if pal.nordic {
                    cv.fill_rect(pad, bar_y + sc(4, scale), w - pad, bar_y + sc(6, scale), pal.track, 185);
                    let fw = ((w - pad * 2) as f32 * prog) as i32;
                    if fw > 1 {
                        cv.fill_rect(pad, bar_y + sc(4, scale), pad + fw, bar_y + sc(6, scale), pal.accent, 250);
                    }
                } else {
                    cv.fill_rounded_rect(pad, bar_y + sc(2, scale), w - pad, bar_y + sc(7, scale), 3.0, pal.track, 195);
                    let fw = ((w - pad * 2) as f32 * prog) as i32;
                    if fw > 2 {
                        cv.fill_rounded_rect_grad(pad, bar_y + sc(2, scale), pad + fw, bar_y + sc(7, scale), 3.0, pal.accent, pal.accent2, 255, true);
                    }
                }
                return;
            }

            // Obsidian: clean modern control card
            cv.draw_alpha_text(
                sdc,
                f.badge,
                tag,
                mk_rect(pad, sc(10, scale), w - sc(96, scale), sc(26, scale)),
                if self.cfg.edit_mode { pal.accent } else { pal.text_muted },
                245,
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                pal.frameless,
            );
            cv.draw_alpha_text(
                sdc,
                f.badge,
                &time_txt,
                mk_rect(w - sc(104, scale), sc(10, scale), w - pad, sc(26, scale)),
                pal.text_muted,
                235,
                DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                pal.frameless,
            );

            // Optional album art on left; track title & artist in middle; transport buttons on right
            let txt_l = if let Some(ref photo) = thumb_photo {
                let art_sz = sc(56, scale);
                let art_t = sc(28, scale);
                cv.blit_pbgra_cover(photo, pad, art_t, pad + art_sz, art_t + art_sz, sc(7, scale) as f32);
                cv.stroke_rounded_rect(pad, art_t, pad + art_sz, art_t + art_sz, sc(7, scale) as f32, 1.0, pal.border, pal.accent, 130);
                pad + art_sz + sc(12, scale)
            } else {
                pad
            };
            let ctrl_w = sc(96, scale);
            let txt_r = w - pad - ctrl_w - sc(8, scale);
            cv.draw_alpha_text(
                sdc,
                f.title,
                title,
                mk_rect(txt_l, sc(32, scale), txt_r, sc(56, scale)),
                pal.text,
                255,
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                0,
                pal.frameless,
            );
            cv.draw_alpha_text(
                sdc,
                f.small,
                sub,
                mk_rect(txt_l, sc(56, scale), txt_r, sc(76, scale)),
                pal.text_sec,
                235,
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                0,
                pal.frameless,
            );

            // Controls (Prev / Play-Pause / Next)
            let cx_start = w - pad - ctrl_w;
            let btn_y = sc(38, scale);
            let btn_h = sc(30, scale);
            let btn_w = sc(28, scale);
            let gap = sc(6, scale);
            let icon_on_accent = if pal.accent.luminance() > 145.0 {
                Rgb::new(14, 16, 22)
            } else {
                Rgb::new(250, 252, 255)
            };

            for (i, cmd) in [
                MediaCommand::Previous,
                MediaCommand::TogglePlayPause,
                MediaCommand::Next,
            ]
            .into_iter()
            .enumerate()
            {
                let bl = cx_start + i as i32 * (btn_w + gap);
                let br = mk_rect(bl, btn_y, bl + btn_w, btn_y + btn_h);
                let is_center = i == 1;
                let bg_c = if is_center {
                    pal.accent
                } else if pal.frameless {
                    Rgb::new(18, 22, 30)
                } else {
                    pal.surface
                };
                let bg_a = if is_center {
                    245
                } else if pal.frameless {
                    130
                } else {
                    235
                };
                let rad = if pal.chamfer { 0.0 } else { sc(8, scale) as f32 };
                cv.fill_rounded_rect(br.left, br.top, br.right, br.bottom, rad, bg_c, bg_a);
                if !is_center {
                    cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, rad, 1.0, pal.border, pal.border, if pal.frameless { 100 } else { 180 });
                }
                cv.draw_media_glyph(
                    br,
                    cmd,
                    snap.is_playing,
                    if is_center { icon_on_accent } else { pal.text },
                );
                if !self.cfg.edit_mode {
                    self.media_hits.push(MediaHit { rect: br, cmd });
                }
            }

            // Progress bar along bottom
            let bar_t = h - sc(18, scale);
            let bar_b = h - sc(13, scale);
            if pal.segmented {
                cv.draw_segmented_bar(pad, bar_t, w - pad, bar_b, prog, pal.accent, pal.track, 22);
            } else {
                cv.fill_rounded_rect(pad, bar_t, w - pad, bar_b, 2.5, pal.track, if pal.frameless { 100 } else { 215 });
                let pw = ((w - pad * 2) as f32 * prog) as i32;
                if pw > 2 {
                    cv.fill_rounded_rect_grad(
                        pad,
                        bar_t,
                        pad + pw,
                        bar_b,
                        2.5,
                        pal.accent,
                        if pal.neon || pal.robik { pal.accent2 } else { pal.accent },
                        255,
                        true,
                    );
                }
            }
        }
    }

    fn render_visualizer_canvas(&mut self, cv: &mut RgbaCanvas) {
        let style = self.style_for(WidgetKind::Visualizer);
        let pal = self.palette_for_kind(WidgetKind::Visualizer);
        let scale = self.eff_scale_for(WidgetKind::Visualizer);
        let spec = self.spectrum;
        let mode = self.cfg.visualizer_mode;
        let colors = self.cfg.visualizer_colors;
        self.paint_layered_backdrop(cv, &pal, scale);

        let _ = self.ensure_fonts(WidgetKind::Visualizer);
        let f = &self.font_slots[WidgetKind::Visualizer.idx()].as_ref().unwrap().fonts;
        let sdc = self.scratch_dc;

        paint_visualizer_contents(
            cv,
            &pal,
            style,
            mode,
            colors,
            &spec,
            scale,
            self.cfg.edit_mode,
            Some((sdc, f.badge)),
        );
    }

    fn sync_note_controls(&mut self) {
        if self.note_hwnd.is_invalid() || self.standalone_note_edit.is_invalid() {
            return;
        }
        let scale = self.eff_scale_for(WidgetKind::Note);
        let (bw, bh) = base_size(WidgetKind::Note, self.style_for(WidgetKind::Note));
        let dw = sc(bw, scale);
        let dh = sc(bh, scale);
        let pad = sc(12, scale);
        let show = self.cfg.note.enabled && !self.cfg.edit_mode;
        unsafe {
            let _ = MoveWindow(
                self.standalone_note_edit,
                pad,
                sc(32, scale),
                dw - pad * 2,
                dh - sc(56, scale),
                false,
            );
            if show {
                self.syncing_note_text = true;
                let win_text = self.cfg.note_text.replace('\n', "\r\n");
                let current = read_edit_text(self.standalone_note_edit);
                if current != win_text {
                    let wide = to_wide(&win_text);
                    let _ = SetWindowTextW(self.standalone_note_edit, PCWSTR(wide.as_ptr()));
                }
                self.syncing_note_text = false;
                let _ = ShowWindow(self.standalone_note_edit, SW_SHOWNOACTIVATE);
            } else {
                let _ = ShowWindow(self.standalone_note_edit, SW_HIDE);
            }
        }
    }

    fn sync_todo_controls(&mut self) {
        if self.todo_hwnd.is_invalid() || self.standalone_todo_edit.is_invalid() {
            return;
        }
        let scale = self.eff_scale_for(WidgetKind::Todo);
        let (bw, bh) = base_size(WidgetKind::Todo, self.style_for(WidgetKind::Todo));
        let dw = sc(bw, scale);
        let dh = sc(bh, scale);
        let pad = sc(12, scale);
        let show = self.cfg.todo.enabled && !self.cfg.edit_mode;
        unsafe {
            let _ = MoveWindow(
                self.standalone_todo_edit,
                pad,
                dh - sc(38, scale),
                dw - pad * 2 - sc(36, scale),
                sc(26, scale),
                false,
            );
            let _ = ShowWindow(
                self.standalone_todo_edit,
                if show { SW_SHOWNOACTIVATE } else { SW_HIDE },
            );
        }
    }

    fn render_pomodoro_canvas(&mut self, cv: &mut RgbaCanvas) {
        let pal = self.palette_for_kind(WidgetKind::Pomodoro);
        let scale = self.eff_scale_for(WidgetKind::Pomodoro);
        let w = cv.w;
        let h = cv.h;
        let pad = sc(14, scale);
        let is_break = self.pomo.is_break;
        let accent = if is_break { pal.done } else { pal.accent };
        let total_secs = (if is_break {
            self.cfg.break_minutes
        } else {
            self.cfg.pomodoro_minutes
        }
        .max(1))
            * 60;
        let rem = self.pomo.remaining_secs.min(total_secs);
        let done_frac = 1.0 - (rem as f32 / total_secs as f32);
        let time_s = fmt_num(format_mm_ss(rem), self.cfg.khmer_numerals);
        let mode_lbl = self.pomo.done_banner.unwrap_or(if is_break { "BREAK" } else { "FOCUS" });
        let start_lbl = if self.pomo.running { "Pause" } else { "Start" };
        let on_accent = if accent.luminance() > 145.0 {
            Rgb::new(14, 16, 22)
        } else {
            Rgb::new(250, 252, 255)
        };

        self.pomo_hits.clear();
        self.paint_layered_backdrop(cv, &pal, scale);

        let _ = self.ensure_fonts(WidgetKind::Pomodoro);
        let f = &self.font_slots[WidgetKind::Pomodoro.idx()].as_ref().unwrap().fonts;
        let sdc = self.scratch_dc;

        unsafe {
            if pal.mond {
                // Frameless editorial Pomodoro: centered wide-tracked label, giant countdown, hairline bar + pill controls
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "DRAG TIMER" } else { mode_lbl },
                    mk_rect(pad, sc(12, scale), w - pad, sc(28, scale)),
                    accent,
                    245,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(4, scale),
                    true,
                );
                cv.draw_alpha_text(
                    sdc,
                    f.num_xl,
                    &time_s,
                    mk_rect(pad, sc(28, scale), w - pad, sc(92, scale)),
                    pal.text,
                    255,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    true,
                );
                cv.fill_rect(sc(34, scale), sc(98, scale), w - sc(34, scale), sc(100, scale), pal.track, 95);
                let fw = ((w - sc(68, scale)) as f32 * done_frac) as i32;
                if fw > 1 {
                    cv.fill_rect(sc(34, scale), sc(98, scale), sc(34, scale) + fw, sc(100, scale), accent, 250);
                }
                let btn_t = sc(114, scale);
                let btn_b = sc(142, scale);
                let btn_w = sc(84, scale);
                let rst_w = sc(62, scale);
                let gap = sc(8, scale);
                let x0 = (w - (btn_w + gap + rst_w)) / 2;
                let start_r = mk_rect(x0, btn_t, x0 + btn_w, btn_b);
                let reset_r = mk_rect(start_r.right + gap, btn_t, start_r.right + gap + rst_w, btn_b);
                cv.fill_rounded_rect(start_r.left, start_r.top, start_r.right, start_r.bottom, sc(14, scale) as f32, Rgb::new(14, 18, 26), 130);
                cv.stroke_rounded_rect(start_r.left, start_r.top, start_r.right, start_r.bottom, sc(14, scale) as f32, 1.2, accent, accent, 210);
                cv.fill_rounded_rect(reset_r.left, reset_r.top, reset_r.right, reset_r.bottom, sc(14, scale) as f32, Rgb::new(14, 18, 26), 115);
                cv.stroke_rounded_rect(reset_r.left, reset_r.top, reset_r.right, reset_r.bottom, sc(14, scale) as f32, 1.0, pal.border, pal.border, 120);
                cv.draw_alpha_text(sdc, f.badge, start_lbl, start_r, pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), true);
                cv.draw_alpha_text(sdc, f.badge, "Reset", reset_r, pal.text_sec, 235, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);
                if !self.cfg.edit_mode {
                    self.pomo_hits.push(RectHit { rect: start_r, action: DeskAction::PomodoroStartPause });
                    self.pomo_hits.push(RectHit { rect: reset_r, action: DeskAction::PomodoroReset });
                }
                let flip_r = mk_rect(sc(40, scale), sc(148, scale), w - sc(40, scale), h - sc(8, scale));
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if is_break { "SWITCH TO FOCUS" } else { "SWITCH TO BREAK" },
                    flip_r,
                    pal.text_muted,
                    215,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    true,
                );
                if !self.cfg.edit_mode {
                    self.pomo_hits.push(RectHit { rect: flip_r, action: DeskAction::PomodoroMode(!is_break) });
                }
                return;
            }

            if pal.minimal {
                // Frameless Swiss stem timer
                cv.fill_rounded_rect(sc(14, scale), sc(18, scale), sc(16, scale), h - sc(24, scale), 1.0, accent, 235);
                let lx = sc(28, scale);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "TIMER · DRAG" } else { mode_lbl }, mk_rect(lx, sc(16, scale), w - pad, sc(32, scale)), accent, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(3, scale), true);
                cv.draw_alpha_text(sdc, f.num_xl, &time_s, mk_rect(lx, sc(30, scale), w - pad, sc(86, scale)), pal.text, 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);
                cv.fill_rect(lx, sc(92, scale), w - pad, sc(93, scale), pal.track, 90);
                let fw = ((w - pad - lx) as f32 * done_frac) as i32;
                if fw > 1 {
                    cv.fill_rect(lx, sc(92, scale), lx + fw, sc(94, scale), accent, 245);
                    cv.draw_aa_circle_fill((lx + fw) as f32, sc(93, scale) as f32, 2.4, accent, 255);
                }
                let btn_t = sc(108, scale);
                let btn_b = sc(136, scale);
                let start_r = mk_rect(lx, btn_t, lx + sc(86, scale), btn_b);
                let reset_r = mk_rect(start_r.right + sc(8, scale), btn_t, start_r.right + sc(70, scale), btn_b);
                let flip_r = mk_rect(reset_r.right + sc(8, scale), btn_t, w - pad, btn_b);
                for (r, txt, col, hi) in [
                    (start_r, start_lbl, accent, true),
                    (reset_r, "Reset", pal.text_sec, false),
                    (flip_r, if is_break { "Focus" } else { "Break" }, pal.text_muted, false),
                ] {
                    cv.fill_rounded_rect(r.left, r.top, r.right, r.bottom, sc(6, scale) as f32, Rgb::new(14, 16, 22), 95);
                    if hi {
                        cv.stroke_rounded_rect(r.left, r.top, r.right, r.bottom, sc(6, scale) as f32, 1.0, accent, accent, 200);
                    }
                    cv.draw_alpha_text(sdc, f.badge, txt, r, col, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, true);
                }
                if !self.cfg.edit_mode {
                    self.pomo_hits.push(RectHit { rect: start_r, action: DeskAction::PomodoroStartPause });
                    self.pomo_hits.push(RectHit { rect: reset_r, action: DeskAction::PomodoroReset });
                    self.pomo_hits.push(RectHit { rect: flip_r, action: DeskAction::PomodoroMode(!is_break) });
                }
                return;
            }

            if pal.robik || pal.neon {
                // Horizontal split card: glowing AA ring left + mode / Focus-Break toggle / Start+Reset right
                let r_cx = sc(68, scale);
                let r_cy = h / 2 + sc(2, scale);
                let r_d = sc(98, scale);
                cv.draw_aa_ring(r_cx, r_cy, r_d, 6.0 * scale, done_frac, pal.track, 210, accent, false);
                cv.draw_alpha_text(sdc, f.time_md, &time_s, mk_rect(r_cx - sc(44, scale), r_cy - sc(16, scale), r_cx + sc(44, scale), r_cy + sc(10, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, mode_lbl, mk_rect(r_cx - sc(40, scale), r_cy + sc(10, scale), r_cx + sc(40, scale), r_cy + sc(26, scale)), accent, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);

                let rx = sc(132, scale);
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    if self.cfg.edit_mode { "DRAG TIMER" } else if pal.robik { "POMODORO" } else { "FOCUS DECK" },
                    mk_rect(rx, sc(24, scale), w - pad, sc(40, scale)),
                    if pal.robik { pal.accent2 } else { pal.accent3 },
                    245,
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    sc(2, scale),
                    false,
                );
                let focus_r = mk_rect(rx, sc(48, scale), rx + sc(62, scale), sc(70, scale));
                let break_r = mk_rect(focus_r.right + sc(6, scale), sc(48, scale), focus_r.right + sc(68, scale), sc(70, scale));
                for (r, txt, active, bc) in [
                    (focus_r, "Focus", !is_break, pal.accent),
                    (break_r, "Break", is_break, pal.done),
                ] {
                    cv.fill_rounded_rect(r.left, r.top, r.right, r.bottom, sc(6, scale) as f32, if active { pal.surface } else { pal.bg }, 225);
                    cv.stroke_rounded_rect(r.left, r.top, r.right, r.bottom, sc(6, scale) as f32, 1.0, if active { bc } else { pal.border }, bc, if active { 230 } else { 90 });
                    cv.draw_alpha_text(sdc, f.badge, txt, r, if active { pal.text } else { pal.text_muted }, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                }
                let start_r = mk_rect(rx, sc(84, scale), w - pad, sc(116, scale));
                cv.fill_rounded_rect_grad(
                    start_r.left, start_r.top, start_r.right, start_r.bottom,
                    sc(9, scale) as f32,
                    accent,
                    if pal.neon { pal.accent2 } else { pal.accent3 },
                    245,
                    true,
                );
                cv.draw_alpha_text(sdc, f.body, start_lbl, start_r, on_accent, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                let reset_r = mk_rect(rx, sc(124, scale), w - pad, sc(150, scale));
                cv.fill_rounded_rect(reset_r.left, reset_r.top, reset_r.right, reset_r.bottom, sc(8, scale) as f32, pal.surface, 230);
                cv.stroke_rounded_rect(reset_r.left, reset_r.top, reset_r.right, reset_r.bottom, sc(8, scale) as f32, 1.0, pal.border, pal.border, 170);
                cv.draw_alpha_text(sdc, f.badge, "Reset timer", reset_r, pal.text_sec, 240, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                if !self.cfg.edit_mode {
                    self.pomo_hits.push(RectHit { rect: focus_r, action: DeskAction::PomodoroMode(false) });
                    self.pomo_hits.push(RectHit { rect: break_r, action: DeskAction::PomodoroMode(true) });
                    self.pomo_hits.push(RectHit { rect: start_r, action: DeskAction::PomodoroStartPause });
                    self.pomo_hits.push(RectHit { rect: reset_r, action: DeskAction::PomodoroReset });
                }
                return;
            }

            if pal.ghibli || pal.summer {
                // Semicircular 180° Arch Countdown (Golden Sun-Arch for Ghibli, Coral Tide-Arch for Summer)
                let hdr = if self.cfg.edit_mode {
                    "DRAG TIMER"
                } else if pal.ghibli {
                    "— QUIET FOCUS —"
                } else {
                    "COASTAL TIMER"
                };
                cv.draw_alpha_text(sdc, f.badge, hdr, mk_rect(pad, sc(12, scale), w - pad, sc(26, scale)), if pal.summer { pal.accent3 } else { pal.accent }, 248, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                let arc_cx = w as f32 * 0.5;
                let arc_cy = sc(104, scale) as f32;
                let arc_r = sc(62, scale) as f32;
                cv.draw_aa_arc(arc_cx, arc_cy, arc_r, 6.5 * scale, 180.0, 180.0, done_frac, pal.track, 195, accent, pal.accent2);
                cv.draw_alpha_text(sdc, f.time_lg, &time_s, mk_rect(pad, sc(54, scale), w - pad, sc(98, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, pal.summer);
                cv.draw_alpha_text(sdc, f.badge, mode_lbl, mk_rect(pad, sc(98, scale), w - pad, sc(114, scale)), accent, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);

                let btn_t = sc(124, scale);
                let btn_b = h - sc(22, scale);
                let gap = sc(6, scale);
                let bw = (w - pad * 2 - gap * 2) / 3;
                for (i, (lbl, act, hi)) in [
                    (start_lbl, DeskAction::PomodoroStartPause, true),
                    ("Reset", DeskAction::PomodoroReset, false),
                    (if is_break { "Focus" } else { "Break" }, DeskAction::PomodoroMode(!is_break), false),
                ].into_iter().enumerate() {
                    let bl = pad + i as i32 * (bw + gap);
                    let br = mk_rect(bl, btn_t, bl + bw, btn_b);
                    let rad = sc(12, scale) as f32;
                    cv.fill_rounded_rect(br.left, br.top, br.right, br.bottom, rad, if hi { accent } else { pal.surface }, 235);
                    cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, rad, 1.0, if hi { accent } else { pal.border }, pal.accent2, 185);
                    cv.draw_alpha_text(sdc, f.badge, lbl, br, if hi { on_accent } else { pal.text }, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    if !self.cfg.edit_mode {
                        self.pomo_hits.push(RectHit { rect: br, action: act });
                    }
                }
                return;
            }

            if pal.vapor || pal.minecraft || pal.y2k || pal.lofi || pal.nordic {
                // Skin-native Pomodoros (Win95 Synth, Minecraft XP Slot, Y2K LCD Pill, Lo-Fi Tape Fader, Nordic Grid)
                if pal.vapor {
                    cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG.EXE" } else { "FOCUS.EXE" }, mk_rect(sc(10, scale), sc(3, scale), w - sc(68, scale), sc(20, scale)), Rgb::new(255, 252, 255), 255, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                } else {
                    let hdr = if self.cfg.edit_mode {
                        "DRAG TIMER"
                    } else if pal.minecraft {
                        "FOCUS // XP"
                    } else if pal.y2k {
                        "TIMER // Y2K"
                    } else if pal.lofi {
                        "SIDE B · FOCUS"
                    } else {
                        "POMODORO"
                    };
                    cv.draw_alpha_text(sdc, f.badge, hdr, mk_rect(pad, if pal.minecraft { sc(16, scale) } else { sc(12, scale) }, w - pad, if pal.minecraft { sc(30, scale) } else { sc(26, scale) }), accent, 250, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                }

                let box_t = sc(34, scale);
                let box_b = sc(96, scale);
                if pal.minecraft {
                    cv.fill_rect(pad, box_t, w - pad, box_b, Rgb::new(20, 19, 18), 245);
                    cv.stroke_rounded_rect(pad, box_t, w - pad, box_b, 0.0, 1.4, Rgb::new(112, 110, 104), Rgb::new(10, 10, 10), 235);
                } else if pal.y2k {
                    cv.fill_rounded_rect_grad(pad, box_t, w - pad, box_b, sc(18, scale) as f32, Rgb::new(10, 26, 46), Rgb::new(18, 46, 74), 235, false);
                    cv.stroke_rounded_rect(pad, box_t, w - pad, box_b, sc(18, scale) as f32, 1.3, pal.accent, pal.accent3, 210);
                }
                cv.draw_alpha_text(sdc, f.num_xl, &time_s, mk_rect(pad, box_t, w - pad, box_b - sc(12, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), pal.vapor || pal.y2k);
                cv.draw_alpha_text(sdc, f.badge, mode_lbl, mk_rect(pad, box_b - sc(18, scale), w - pad, box_b), accent, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);

                let bar_y = sc(106, scale);
                if pal.minecraft {
                    cv.draw_pixel_cell_bar(pad, bar_y, w - pad, bar_y + sc(9, scale), done_frac, accent, Rgb::new(188, 255, 136), pal.track, 14);
                } else if pal.lofi {
                    cv.draw_fader_bar(pad, bar_y, w - pad, bar_y + sc(10, scale), done_frac, accent, pal.track, pal.text, scale);
                } else if pal.nordic {
                    cv.fill_rect(pad, bar_y + sc(4, scale), w - pad, bar_y + sc(6, scale), pal.track, 190);
                    let fw = ((w - pad * 2) as f32 * done_frac) as i32;
                    if fw > 1 {
                        cv.fill_rect(pad, bar_y + sc(4, scale), pad + fw, bar_y + sc(6, scale), accent, 250);
                    }
                } else {
                    cv.fill_rounded_rect(pad, bar_y + sc(2, scale), w - pad, bar_y + sc(8, scale), 3.0, pal.track, 195);
                    let fw = ((w - pad * 2) as f32 * done_frac) as i32;
                    if fw > 2 {
                        cv.fill_rounded_rect_grad(pad, bar_y + sc(2, scale), pad + fw, bar_y + sc(8, scale), 3.0, accent, pal.accent2, 255, true);
                    }
                }

                let btn_t = sc(128, scale);
                let btn_b = h - sc(16, scale);
                let gap = sc(6, scale);
                let bw = (w - pad * 2 - gap * 2) / 3;
                let rad = if pal.minecraft || pal.vapor { 2.0 } else if pal.y2k || pal.lofi { sc(14, scale) as f32 } else { sc(5, scale) as f32 };
                for (i, (lbl, act, hi)) in [
                    (start_lbl, DeskAction::PomodoroStartPause, true),
                    ("Reset", DeskAction::PomodoroReset, false),
                    (if is_break { "Focus" } else { "Break" }, DeskAction::PomodoroMode(!is_break), false),
                ].into_iter().enumerate() {
                    let bl = pad + i as i32 * (bw + gap);
                    let br = mk_rect(bl, btn_t, bl + bw, btn_b);
                    if pal.nordic && !hi {
                        cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, rad, 1.0, pal.border, pal.border, 200);
                    } else {
                        cv.fill_rounded_rect(br.left, br.top, br.right, br.bottom, rad, if hi { accent } else { pal.surface }, 240);
                        cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, rad, 1.1, if hi { accent } else { pal.border }, pal.accent2, 200);
                    }
                    cv.draw_alpha_text(sdc, f.badge, lbl, br, if hi { on_accent } else { pal.text }, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    if !self.cfg.edit_mode {
                        self.pomo_hits.push(RectHit { rect: br, action: act });
                    }
                }
                return;
            }

            if pal.sakura {
                let r_cx = sc(68, scale);
                let r_cy = h / 2 + sc(2, scale);
                let r_d = sc(96, scale);
                cv.draw_aa_ring(r_cx, r_cy, r_d, 5.5 * scale, done_frac, pal.track, 210, accent, false);
                cv.draw_alpha_text(sdc, f.time_md, &time_s, mk_rect(r_cx - sc(44, scale), r_cy - sc(16, scale), r_cx + sc(44, scale), r_cy + sc(10, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, mode_lbl, mk_rect(r_cx - sc(40, scale), r_cy + sc(10, scale), r_cx + sc(40, scale), r_cy + sc(26, scale)), accent, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);

                let rx = sc(130, scale);
                let lbl = if self.cfg.edit_mode {
                    "DRAG"
                } else if pal.sakura {
                    "集中 · POMODORO"
                } else if pal.ghibli {
                    "QUIET FOCUS"
                } else {
                    "FOCUS // VAPOR"
                };
                cv.draw_alpha_text(sdc, f.badge, lbl, mk_rect(rx, sc(22, scale), w - pad, sc(38, scale)), if pal.vapor { pal.accent2 } else { pal.accent }, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                let focus_r = mk_rect(rx, sc(46, scale), rx + sc(62, scale), sc(68, scale));
                let break_r = mk_rect(focus_r.right + sc(6, scale), sc(46, scale), focus_r.right + sc(68, scale), sc(68, scale));
                for (r, txt, active, bc) in [
                    (focus_r, "Focus", !is_break, pal.accent),
                    (break_r, "Break", is_break, pal.done),
                ] {
                    cv.fill_rounded_rect(r.left, r.top, r.right, r.bottom, sc(6, scale) as f32, if active { pal.surface } else { pal.bg }, 225);
                    cv.stroke_rounded_rect(r.left, r.top, r.right, r.bottom, sc(6, scale) as f32, 1.0, if active { bc } else { pal.border }, bc, if active { 230 } else { 90 });
                    cv.draw_alpha_text(sdc, f.badge, txt, r, if active { pal.text } else { pal.text_muted }, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                }
                let start_r = mk_rect(rx, sc(82, scale), w - pad, sc(114, scale));
                cv.fill_rounded_rect_grad(start_r.left, start_r.top, start_r.right, start_r.bottom, sc(9, scale) as f32, accent, if pal.sakura { pal.accent3 } else { pal.accent2 }, 245, true);
                cv.draw_alpha_text(sdc, f.body, start_lbl, start_r, on_accent, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                let reset_r = mk_rect(rx, sc(122, scale), w - pad, sc(148, scale));
                cv.fill_rounded_rect(reset_r.left, reset_r.top, reset_r.right, reset_r.bottom, sc(8, scale) as f32, pal.surface, 230);
                cv.stroke_rounded_rect(reset_r.left, reset_r.top, reset_r.right, reset_r.bottom, sc(8, scale) as f32, 1.0, pal.border, pal.border, 170);
                cv.draw_alpha_text(sdc, f.badge, "Reset timer", reset_r, pal.text_sec, 240, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                if !self.cfg.edit_mode {
                    self.pomo_hits.push(RectHit { rect: focus_r, action: DeskAction::PomodoroMode(false) });
                    self.pomo_hits.push(RectHit { rect: break_r, action: DeskAction::PomodoroMode(true) });
                    self.pomo_hits.push(RectHit { rect: start_r, action: DeskAction::PomodoroStartPause });
                    self.pomo_hits.push(RectHit { rect: reset_r, action: DeskAction::PomodoroReset });
                }
                return;
            }

            if pal.manga || pal.pop {
                let pw = w - sc(5, scale).max(4);
                cv.fill_rect(sc(14, scale), sc(12, scale), sc(126, scale), sc(30, scale), accent, 255);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG!" } else { mode_lbl }, mk_rect(sc(14, scale), sc(12, scale), sc(126, scale), sc(30, scale)), Rgb::new(255, 252, 246), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                cv.draw_alpha_text(sdc, f.num_xl, &time_s, mk_rect(sc(16, scale), sc(36, scale), pw - sc(14, scale), sc(98, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                let bt = sc(106, scale);
                let bb = sc(115, scale);
                cv.fill_rect(sc(16, scale), bt, pw - sc(14, scale), bb, Rgb::new(230, 224, 212), 255);
                let fw = ((pw - sc(30, scale)) as f32 * done_frac) as i32;
                if fw > 2 {
                    cv.fill_rect(sc(16, scale), bt, sc(16, scale) + fw, bb, accent, 255);
                }
                cv.stroke_rounded_rect(sc(16, scale), bt, pw - sc(14, scale), bb, 0.0, 1.5, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                let btn_t = sc(128, scale);
                let btn_b = h - sc(22, scale);
                let gap = sc(6, scale);
                let bw = (pw - sc(30, scale) - gap * 2) / 3;
                for (i, (lbl, act, hi)) in [
                    (start_lbl, DeskAction::PomodoroStartPause, true),
                    ("Reset", DeskAction::PomodoroReset, false),
                    (if is_break { "Focus" } else { "Break" }, DeskAction::PomodoroMode(!is_break), false),
                ].into_iter().enumerate() {
                    let bl = sc(16, scale) + i as i32 * (bw + gap);
                    let br = mk_rect(bl, btn_t, bl + bw, btn_b);
                    cv.fill_rect(br.left, br.top, br.right, br.bottom, if hi { accent } else { Rgb::new(255, 253, 248) }, 255);
                    cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, 0.0, 1.8, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                    cv.draw_alpha_text(sdc, f.badge, lbl, br, if hi { Rgb::new(255, 252, 246) } else { pal.text }, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    if !self.cfg.edit_mode {
                        self.pomo_hits.push(RectHit { rect: br, action: act });
                    }
                }
                return;
            }

            if pal.mecha {
                cv.fill_rect(pad, sc(10, scale), pad + sc(62, scale), sc(24, scale), accent, 255);
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "DRAG" } else { "COUNT" }, mk_rect(pad, sc(10, scale), pad + sc(62, scale), sc(24, scale)), Rgb::new(12, 12, 14), 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, mode_lbl, mk_rect(pad + sc(70, scale), sc(10, scale), w - pad, sc(24, scale)), pal.accent2, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(1, scale), false);
                let r_cx = w / 2;
                let r_cy = sc(78, scale);
                let r_d = sc(96, scale);
                cv.draw_aa_ring(r_cx, r_cy, r_d, 6.0 * scale, done_frac, pal.track, 215, accent, true);
                cv.draw_alpha_text(sdc, f.time_md, &time_s, mk_rect(r_cx - sc(46, scale), r_cy - sc(16, scale), r_cx + sc(46, scale), r_cy + sc(12, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                let btn_t = sc(136, scale);
                let btn_b = h - sc(18, scale);
                let gap = sc(6, scale);
                let bw = (w - pad * 2 - gap * 2) / 3;
                for (i, (lbl, act, hi)) in [
                    (if self.pomo.running { "PAUSE" } else { "START" }, DeskAction::PomodoroStartPause, true),
                    ("RESET", DeskAction::PomodoroReset, false),
                    (if is_break { "FOCUS" } else { "BREAK" }, DeskAction::PomodoroMode(!is_break), false),
                ].into_iter().enumerate() {
                    let bl = pad + i as i32 * (bw + gap);
                    let br = mk_rect(bl, btn_t, bl + bw, btn_b);
                    cv.fill_rect(br.left, br.top, br.right, br.bottom, if hi { accent } else { pal.surface }, 245);
                    cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, 0.0, 1.0, if hi { accent } else { pal.border }, pal.accent2, 210);
                    cv.draw_alpha_text(sdc, f.badge, lbl, br, if hi { Rgb::new(12, 12, 14) } else { pal.text }, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    if !self.cfg.edit_mode {
                        self.pomo_hits.push(RectHit { rect: br, action: act });
                    }
                }
                return;
            }

            if pal.retro {
                // Retro CRT timer well + tactile keycap buttons
                cv.draw_alpha_text(sdc, f.badge, if self.cfg.edit_mode { "[ DRAG.MODE ]" } else { "[ POMO.CLK ]" }, mk_rect(pad, sc(7, scale), w - pad, sc(22, scale)), accent, 250, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                let scr_t = sc(25, scale);
                let scr_b = sc(102, scale);
                cv.fill_rounded_rect(pad, scr_t, w - pad, scr_b, 4.0, Rgb::new(10, 7, 4), 224);
                cv.stroke_rounded_rect(pad, scr_t, w - pad, scr_b, 4.0, 1.0, pal.border, pal.border, 160);
                cv.draw_alpha_text(sdc, f.num_xl, &format!(">{time_s}"), mk_rect(pad, scr_t + sc(4, scale), w - pad, scr_t + sc(54, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                cv.draw_alpha_text(sdc, f.badge, mode_lbl, mk_rect(pad, scr_t + sc(54, scale), w - pad, scr_b - sc(4, scale)), accent, 240, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, sc(2, scale), false);
                cv.draw_segmented_bar(pad, sc(110, scale), w - pad, sc(118, scale), done_frac, accent, pal.track, 20);
                let btn_t = sc(126, scale);
                let btn_b = h - sc(12, scale);
                let gap = sc(6, scale);
                let bw = (w - pad * 2 - gap * 2) / 3;
                for (i, (lbl, act, hi)) in [
                    (if self.pomo.running { "PAUSE" } else { "START" }, DeskAction::PomodoroStartPause, true),
                    ("RESET", DeskAction::PomodoroReset, false),
                    (if is_break { "FOCUS" } else { "BREAK" }, DeskAction::PomodoroMode(!is_break), false),
                ]
                .into_iter()
                .enumerate()
                {
                    let bl = pad + i as i32 * (bw + gap);
                    let br = mk_rect(bl, btn_t, bl + bw, btn_b);
                    cv.fill_rounded_rect(br.left, br.top, br.right, br.bottom, 3.0, if hi { accent } else { pal.surface }, 240);
                    cv.stroke_rounded_rect(br.left, br.top, br.right, br.bottom, 3.0, 1.0, pal.border, pal.border, 190);
                    cv.draw_alpha_text(sdc, f.badge, lbl, br, if hi { on_accent } else { pal.text }, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
                    if !self.cfg.edit_mode {
                        self.pomo_hits.push(RectHit { rect: br, action: act });
                    }
                }
                return;
            }

            // Obsidian / Cyber HUD: centered AA ring + Focus/Break + Start/Reset controls
            let header = if self.cfg.edit_mode {
                "TIMER · DRAG"
            } else if pal.chamfer {
                "TMR // FOCUS"
            } else {
                "POMODORO"
            };
            cv.draw_alpha_text(sdc, f.badge, header, mk_rect(pad, sc(8, scale), w - pad, sc(24, scale)), if pal.chamfer { pal.accent } else { pal.text_muted }, 245, DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
            let r_cx = w / 2;
            let r_cy = sc(74, scale);
            let r_d = sc(96, scale);
            cv.draw_aa_ring(r_cx, r_cy, r_d, 6.0 * scale, done_frac, pal.track, 215, accent, pal.segmented);
            cv.draw_alpha_text(sdc, f.time_md, &time_s, mk_rect(r_cx - sc(46, scale), r_cy - sc(18, scale), r_cx + sc(46, scale), r_cy + sc(10, scale)), pal.text, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
            cv.draw_alpha_text(sdc, f.badge, mode_lbl, mk_rect(r_cx - sc(44, scale), r_cy + sc(10, scale), r_cx + sc(44, scale), r_cy + sc(26, scale)), accent, 245, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);

            let rad = if pal.chamfer { 0.0 } else { sc(7, scale) as f32 };
            let btn_y = h - sc(40, scale);
            let btn_b = h - sc(12, scale);
            let gap = sc(6, scale);
            let main_w = sc(96, scale);
            let rst_w = sc(62, scale);
            let flp_w = w - pad * 2 - main_w - rst_w - gap * 2;
            let start_r = mk_rect(pad, btn_y, pad + main_w, btn_b);
            let reset_r = mk_rect(start_r.right + gap, btn_y, start_r.right + gap + rst_w, btn_b);
            let flip_r = mk_rect(reset_r.right + gap, btn_y, reset_r.right + gap + flp_w, btn_b);
            cv.fill_rounded_rect(start_r.left, start_r.top, start_r.right, start_r.bottom, rad, accent, 245);
            cv.fill_rounded_rect(reset_r.left, reset_r.top, reset_r.right, reset_r.bottom, rad, pal.surface, 235);
            cv.stroke_rounded_rect(reset_r.left, reset_r.top, reset_r.right, reset_r.bottom, rad, 1.0, pal.border, pal.border, 190);
            cv.fill_rounded_rect(flip_r.left, flip_r.top, flip_r.right, flip_r.bottom, rad, pal.surface, 235);
            cv.stroke_rounded_rect(flip_r.left, flip_r.top, flip_r.right, flip_r.bottom, rad, 1.0, pal.border, pal.border, 190);
            cv.draw_alpha_text(sdc, f.badge, start_lbl, start_r, on_accent, 255, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
            cv.draw_alpha_text(sdc, f.badge, "Reset", reset_r, pal.text_sec, 240, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
            cv.draw_alpha_text(sdc, f.badge, if is_break { "Focus" } else { "Break" }, flip_r, pal.text_sec, 240, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0, 0, false);
            if !self.cfg.edit_mode {
                self.pomo_hits.push(RectHit { rect: start_r, action: DeskAction::PomodoroStartPause });
                self.pomo_hits.push(RectHit { rect: reset_r, action: DeskAction::PomodoroReset });
                self.pomo_hits.push(RectHit { rect: flip_r, action: DeskAction::PomodoroMode(!is_break) });
            }
        }
    }

    fn render_network_canvas(&mut self, cv: &mut RgbaCanvas) {
        let style = self.style_for(WidgetKind::Network);
        let pal = self.palette_for_kind(WidgetKind::Network);
        let scale = self.eff_scale_for(WidgetKind::Network);
        let w = cv.w;
        let h = cv.h;
        let pad = sc(14, scale);
        let snap = self.net.snapshot.clone();
        self.paint_layered_backdrop(cv, &pal, scale);

        let _ = self.ensure_fonts(WidgetKind::Network);
        let f = &self.font_slots[WidgetKind::Network.idx()].as_ref().unwrap().fonts;
        let sdc = self.scratch_dc;

        let khmer = self.cfg.khmer_numerals;
        let tag = if self.cfg.edit_mode {
            "NET · DRAG"
        } else {
            match style {
                WidgetStyle::Cyber => "NET // UPLINK",
                WidgetStyle::Retro => "[ NET.IO ]",
                WidgetStyle::Mecha => "COMMS_LINK",
                WidgetStyle::Sakura => "通信 // NET",
                WidgetStyle::Manga => "NET!!",
                WidgetStyle::Pop => "SPEED!!",
                WidgetStyle::Summer => "NET // COAST",
                WidgetStyle::Minecraft => "PING // NET",
                WidgetStyle::Y2K => "LINK // Y2K",
                WidgetStyle::LoFi => "NET · FLOW",
                WidgetStyle::Nordic => "NETWORK",
                WidgetStyle::Ghibli => "NETWORK",
                WidgetStyle::Vapor => "DATA // STREAM",
                _ => "NETWORK",
            }
        };

        unsafe {
            let pw = if pal.is_light() { w - sc(5, scale).max(4) } else { w };
            let txt_shadow = pal.frameless || pal.vapor;
            cv.draw_alpha_text(
                sdc,
                f.badge,
                tag,
                mk_rect(pad, sc(9, scale), pw - sc(90, scale), sc(24, scale)),
                if pal.is_light() || pal.mecha || pal.chamfer || pal.neon || pal.vapor || pal.sakura || pal.summer || pal.y2k || pal.minecraft {
                    pal.accent
                } else {
                    pal.text_muted
                },
                245,
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                if pal.mond { sc(2, scale) } else { 0 },
                txt_shadow,
            );
            let adapter_short: String = snap.adapter_name.chars().take(16).collect();
            cv.draw_alpha_text(
                sdc,
                f.badge,
                if adapter_short.is_empty() { "IDLE" } else { &adapter_short },
                mk_rect(pw - sc(116, scale), sc(9, scale), pw - pad, sc(24, scale)),
                pal.text_muted,
                225,
                DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                0,
                txt_shadow,
            );

            // Live Down / Up readouts
            let mid = pw / 2;
            cv.draw_alpha_text(
                sdc,
                f.num_sm,
                &fmt_num(format!("↓ {}", format_rate_compact(snap.down_bps)), khmer),
                mk_rect(pad, sc(26, scale), mid - sc(4, scale), sc(50, scale)),
                pal.accent2,
                255,
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                txt_shadow,
            );
            cv.draw_alpha_text(
                sdc,
                f.num_sm,
                &fmt_num(format!("↑ {}", format_rate_compact(snap.up_bps)), khmer),
                mk_rect(mid + sc(4, scale), sc(26, scale), pw - pad, sc(50, scale)),
                pal.accent,
                255,
                DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                txt_shadow,
            );

            // Dual sparkline graph box
            let gl = pad;
            let gt = sc(56, scale);
            let gr = pw - pad;
            let gb = h - if pal.mecha { sc(16, scale) } else { sc(14, scale) };
            let gh = (gb - gt).max(16) as f32;
            if !pal.frameless {
                cv.fill_rounded_rect(
                    gl,
                    gt,
                    gr,
                    gb,
                    if pal.is_light() || pal.chamfer || pal.minecraft { 0.0 } else { 4.0 },
                    if pal.is_light() { Rgb::new(236, 230, 218) } else { Rgb::new(8, 12, 18) },
                    if pal.is_light() { 235 } else { 150 },
                );
            } else {
                cv.fill_rect(gl, gb - 1, gr, gb, pal.track, 90);
            }
            let max_bps = snap
                .down_hist
                .iter()
                .chain(snap.up_hist.iter())
                .copied()
                .fold(64.0 * 1024.0, f64::max);
            let n = snap.down_hist.len().max(2);
            let dx = (gr - gl - 4).max(1) as f32 / (n - 1) as f32;

            // Subtle download area fill + crisp line
            for i in 0..(n - 1) {
                let x0 = gl as f32 + 2.0 + i as f32 * dx;
                let x1 = gl as f32 + 2.0 + (i + 1) as f32 * dx;
                let d0 = (snap.down_hist[i] / max_bps).clamp(0.0, 1.0) as f32;
                let d1 = (snap.down_hist[i + 1] / max_bps).clamp(0.0, 1.0) as f32;
                let u0 = (snap.up_hist[i] / max_bps).clamp(0.0, 1.0) as f32;
                let u1 = (snap.up_hist[i + 1] / max_bps).clamp(0.0, 1.0) as f32;
                let yd0 = gb as f32 - 2.0 - d0 * (gh - 6.0);
                let yd1 = gb as f32 - 2.0 - d1 * (gh - 6.0);
                let yu0 = gb as f32 - 2.0 - u0 * (gh - 6.0);
                let yu1 = gb as f32 - 2.0 - u1 * (gh - 6.0);

                // Soft vertical wash under down curve
                let fill_x0 = x0.round() as i32;
                let fill_x1 = (x1.round() as i32).max(fill_x0 + 1);
                let top_fill = yd0.min(yd1).round() as i32;
                if gb - top_fill > 2 {
                    cv.fill_rect(fill_x0, top_fill, fill_x1, gb - 1, pal.accent2, 42);
                }
                cv.draw_aa_capsule(x0, yd0, x1, yd1, 1.35 * scale, pal.accent2, 248);
                cv.draw_aa_capsule(x0, yu0, x1, yu1, 1.05 * scale, pal.accent, 215);
            }
        }
    }

    fn render_gpu_canvas(&mut self, cv: &mut RgbaCanvas) {
        let style = self.style_for(WidgetKind::Gpu);
        let pal = self.palette_for_kind(WidgetKind::Gpu);
        let scale = self.eff_scale_for(WidgetKind::Gpu);
        let w = cv.w;
        let h = cv.h;
        let pad = sc(14, scale);
        let snap = self.gpu.snapshot.clone();
        self.paint_layered_backdrop(cv, &pal, scale);

        let _ = self.ensure_fonts(WidgetKind::Gpu);
        let f = &self.font_slots[WidgetKind::Gpu.idx()].as_ref().unwrap().fonts;
        let sdc = self.scratch_dc;

        let khmer = self.cfg.khmer_numerals;
        let tag = if self.cfg.edit_mode {
            "GPU · DRAG"
        } else {
            match style {
                WidgetStyle::Cyber => "GPU // CORE",
                WidgetStyle::Retro => "[ GPU.0 ]",
                WidgetStyle::Mecha => "CORE_GPU",
                WidgetStyle::Sakura => "描写 // GPU",
                WidgetStyle::Manga => "GPU!!",
                WidgetStyle::Pop => "FPS!!",
                WidgetStyle::Minecraft => "RENDER // GPU",
                WidgetStyle::Summer => "GPU // SUN",
                WidgetStyle::Y2K => "GFX // Y2K",
                _ => "GPU & VRAM",
            }
        };

        unsafe {
            let pw = if pal.is_light() { w - sc(5, scale).max(4) } else { w };
            let txt_shadow = pal.frameless || pal.vapor;
            cv.draw_alpha_text(
                sdc,
                f.badge,
                tag,
                mk_rect(pad, sc(9, scale), pw - sc(74, scale), sc(24, scale)),
                if pal.is_light() || pal.mecha || pal.chamfer || pal.neon || pal.vapor || pal.sakura || pal.summer || pal.y2k || pal.minecraft {
                    pal.accent
                } else {
                    pal.text_muted
                },
                245,
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                if pal.mond { sc(2, scale) } else { 0 },
                txt_shadow,
            );
            if let Some(temp) = snap.temp_c {
                let t_col = if temp >= 82 {
                    Rgb::new(248, 113, 113)
                } else if temp >= 70 {
                    Rgb::new(251, 191, 36)
                } else if pal.is_light() {
                    Rgb::new(22, 128, 60)
                } else {
                    pal.done
                };
                let tr = mk_rect(pw - sc(58, scale), sc(8, scale), pw - pad, sc(25, scale));
                if !pal.frameless {
                    cv.fill_rounded_rect(
                        tr.left,
                        tr.top,
                        tr.right,
                        tr.bottom,
                        if pal.is_light() || pal.chamfer || pal.mecha || pal.minecraft { 2.0 } else { 6.0 },
                        if pal.is_light() { pal.bg } else { Rgb::new(10, 14, 20) },
                        215,
                    );
                }
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &fmt_num(format!("{temp}°C"), khmer),
                    tr,
                    t_col,
                    255,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    0,
                    txt_shadow,
                );
            }

            // Left AA ring: GPU load %
            let ring_cx = sc(54, scale);
            let ring_cy = h / 2 + sc(6, scale);
            let ring_d = sc(70, scale);
            cv.draw_aa_ring(
                ring_cx,
                ring_cy,
                ring_d,
                5.4 * scale,
                snap.load_pct as f32 / 100.0,
                pal.track,
                if pal.frameless { 110 } else { 215 },
                pal.accent,
                pal.segmented,
            );
            cv.draw_alpha_text(
                sdc,
                f.num_sm,
                &fmt_num(format!("{}%", snap.load_pct), khmer),
                mk_rect(ring_cx - sc(32, scale), ring_cy - sc(13, scale), ring_cx + sc(32, scale), ring_cy + sc(9, scale)),
                pal.text,
                255,
                DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                txt_shadow,
            );
            cv.draw_alpha_text(
                sdc,
                f.badge,
                "LOAD",
                mk_rect(ring_cx - sc(28, scale), ring_cy + sc(8, scale), ring_cx + sc(28, scale), ring_cy + sc(22, scale)),
                pal.text_muted,
                235,
                DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                txt_shadow,
            );

            // Right column: adapter name + VRAM meter
            let rx = sc(102, scale);
            cv.draw_alpha_text(
                sdc,
                f.title,
                &snap.name,
                mk_rect(rx, sc(36, scale), pw - pad, sc(58, scale)),
                pal.text,
                255,
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                0,
                txt_shadow,
            );
            let vram_label = if snap.vram_total_gb > 0.0 {
                fmt_num(format!("{:.1}/{:.1} GB  ({}%)", snap.vram_used_gb, snap.vram_total_gb, snap.vram_pct), khmer)
            } else {
                "VRAM N/A".to_string()
            };
            cv.draw_alpha_text(
                sdc,
                f.badge,
                "VRAM",
                mk_rect(rx, sc(66, scale), rx + sc(48, scale), sc(80, scale)),
                pal.text_sec,
                240,
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                txt_shadow,
            );
            cv.draw_alpha_text(
                sdc,
                f.badge,
                &vram_label,
                mk_rect(rx + sc(38, scale), sc(66, scale), pw - pad, sc(80, scale)),
                pal.accent2,
                250,
                DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                0,
                txt_shadow,
            );
            let bt = sc(84, scale);
            let bb = sc(92, scale);
            if pal.segmented {
                cv.draw_segmented_bar(rx, bt, pw - pad, bb, snap.vram_pct as f32 / 100.0, pal.accent2, pal.track, 16);
            } else {
                cv.fill_rounded_rect(rx, bt, pw - pad, bb, 3.0, pal.track, if pal.frameless { 100 } else { 215 });
                let fw = ((pw - pad - rx) as f32 * snap.vram_pct as f32 / 100.0) as i32;
                if fw > 2 {
                    cv.fill_rounded_rect_grad(rx, bt, rx + fw, bb, 3.0, pal.accent2, pal.accent, 250, true);
                }
                if pal.is_light() {
                    cv.stroke_rounded_rect(rx, bt, pw - pad, bb, 0.0, 1.3, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                }
            }
        }
    }

    fn render_dock_canvas(&mut self, cv: &mut RgbaCanvas) {
        let pal = self.palette_for_kind(WidgetKind::Dock);
        let scale = self.eff_scale_for(WidgetKind::Dock);
        let w = cv.w;
        let h = cv.h;
        let pad = sc(10, scale);
        let vertical = self.cfg.dock_orientation == DockOrientation::Vertical;
        let items: Vec<DockShortcut> = self.cfg.dock_items.clone();
        self.dock_hits.clear();
        self.paint_layered_backdrop(cv, &pal, scale);

        let _ = self.ensure_fonts(WidgetKind::Dock);
        let f = &self.font_slots[WidgetKind::Dock.idx()].as_ref().unwrap().fonts;
        let sdc = self.scratch_dc;

        unsafe {
            let is_light = pal.is_light();
            let pw = if is_light { w - sc(5, scale).max(4) } else { w };
            let ph = if is_light { h - sc(5, scale).max(4) } else { h };
            let top_pad = if pal.vapor {
                sc(24, scale)
            } else if pal.minecraft {
                sc(14, scale)
            } else {
                sc(10, scale)
            };
            if items.is_empty() {
                if vertical {
                    let cy = (top_pad + ph) / 2;
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        if self.cfg.edit_mode { "DRAG" } else { "DROP" },
                        mk_rect(pad, cy - sc(18, scale), pw - pad, cy),
                        if self.cfg.edit_mode { pal.accent } else { pal.text },
                        240,
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        sc(1, scale),
                        pal.frameless,
                    );
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        if self.cfg.edit_mode { "DOCK" } else { "APPS" },
                        mk_rect(pad, cy, pw - pad, cy + sc(18, scale)),
                        pal.text_muted,
                        230,
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        sc(1, scale),
                        pal.frameless,
                    );
                } else {
                    cv.draw_alpha_text(
                        sdc,
                        f.small,
                        if self.cfg.edit_mode {
                            "DOCK · DRAG TO MOVE"
                        } else {
                            "Drop apps or folders here"
                        },
                        mk_rect(pad, top_pad / 2, pw - pad, ph),
                        if self.cfg.edit_mode { pal.accent } else { pal.text_muted },
                        235,
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        pal.frameless,
                    );
                }
                return;
            }
            let gap = sc(6, scale);
            let n = items.len() as i32;
            let rad = if pal.chamfer || pal.mecha || is_light || pal.minecraft {
                0.0
            } else if pal.y2k {
                sc(12, scale) as f32
            } else {
                sc(10, scale) as f32
            };
            let on_accent = if pal.accent.luminance() > 145.0 {
                Rgb::new(14, 16, 22)
            } else {
                Rgb::new(250, 252, 255)
            };

            let (bw, bh) = if vertical {
                let tile_w = (pw - pad * 2).max(sc(42, scale));
                let avail_h = (ph - top_pad - sc(10, scale)).max(sc(44, scale));
                let tile_h = ((avail_h - gap * (n - 1)) / n).max(sc(38, scale));
                (tile_w, tile_h)
            } else {
                let tile_w = ((pw - pad * 2 - gap * (n - 1)) / n).max(sc(40, scale));
                let tile_h = (ph - top_pad - sc(10, scale)).max(sc(38, scale));
                (tile_w, tile_h)
            };

            for (i, sc_item) in items.into_iter().enumerate() {
                let br = if vertical {
                    let bt = top_pad + i as i32 * (bh + gap);
                    mk_rect(pad, bt, pad + bw, bt + bh)
                } else {
                    let bl = pad + i as i32 * (bw + gap);
                    mk_rect(bl, top_pad, bl + bw, top_pad + bh)
                };
                let bg_c = if pal.frameless {
                    Rgb::new(16, 20, 28)
                } else if is_light {
                    Rgb::new(255, 253, 248)
                } else {
                    pal.surface
                };
                let bg_a = if pal.frameless { 125 } else { 235 };
                cv.fill_rounded_rect(br.left, br.top, br.right, br.bottom, rad, bg_c, bg_a);
                cv.stroke_rounded_rect(
                    br.left,
                    br.top,
                    br.right,
                    br.bottom,
                    rad,
                    if is_light { 1.8 } else { 1.0 },
                    if is_light { Rgb::new(14, 14, 18) } else { pal.border },
                    pal.accent,
                    if pal.frameless { 145 } else { 200 },
                );

                let icon_sz = sc(24, scale).clamp(16, 48).min((bh - sc(22, scale)).max(16));
                let icon_key = (sc_item.path.clone(), icon_sz);
                let cached_icon = self
                    .dock_icon_cache
                    .entry(icon_key)
                    .or_insert_with(|| extract_shell_icon_pbgra(&sc_item.path, icon_sz))
                    .clone();
                if let Some(ref icon_img) = cached_icon {
                    let il = (br.left + br.right - icon_sz) / 2;
                    let it = br.top + sc(5, scale);
                    cv.blit_pbgra_centered(icon_img, il, it, il + icon_sz, it + icon_sz, 0.0);
                } else {
                    let initial = sc_item
                        .label
                        .chars()
                        .next()
                        .unwrap_or('•')
                        .to_uppercase()
                        .to_string();
                    let icon_cx = (br.left + br.right) as f32 * 0.5;
                    let icon_cy = br.top as f32 + sc(17, scale) as f32;
                    let icon_r = sc(10, scale) as f32;
                    cv.draw_aa_circle_fill(icon_cx, icon_cy, icon_r, pal.accent, 235);
                    cv.draw_alpha_text(
                        sdc,
                        f.badge,
                        &initial,
                        mk_rect(br.left, br.top + sc(5, scale), br.right, br.top + sc(29, scale)),
                        on_accent,
                        255,
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        0,
                        false,
                    );
                }
                cv.draw_alpha_text(
                    sdc,
                    f.badge,
                    &sc_item.label,
                    mk_rect(br.left + 2, br.bottom - sc(19, scale), br.right - 2, br.bottom - sc(2, scale)),
                    pal.text,
                    250,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    0,
                    pal.frameless,
                );
                if !self.cfg.edit_mode {
                    self.dock_hits.push(DockHit {
                        rect: br,
                        path: sc_item.path,
                    });
                }
            }
        }
    }

    fn ensure_photo_cached(&mut self, max_w: u32, max_h: u32) -> Option<DecodedPhoto> {
        let Some(ref path) = self.cfg.photo_path else {
            self.photo_cache = None;
            return None;
        };
        if path.as_os_str().is_empty() {
            self.photo_cache = None;
            return None;
        }
        let needs_load = match self.photo_cache {
            Some(ref c) => c.path != *path || c.max_w != max_w || c.max_h != max_h,
            None => true,
        };
        if needs_load {
            let decoded = decode_photo_wic(path, max_w, max_h).ok();
            self.photo_cache = Some(PhotoCache {
                path: path.clone(),
                max_w,
                max_h,
                photo: decoded,
            });
        }
        self.photo_cache.as_ref().and_then(|c| c.photo.clone())
    }

    fn render_photo_canvas(&mut self, cv: &mut RgbaCanvas) {
        let style = self.style_for(WidgetKind::Photo);
        let pal = self.palette_for_kind(WidgetKind::Photo);
        let scale = self.eff_scale_for(WidgetKind::Photo);
        let w = cv.w;
        let h = cv.h;
        let caption = self.cfg.photo_caption.trim().to_string();
        let has_cap = !caption.is_empty();
        let pad = if pal.frameless { sc(4, scale) } else { sc(10, scale) };
        let top_pad = if pal.sakura || pal.mecha || pal.manga { sc(12, scale) } else { pad };
        let bot_pad = if has_cap {
            if pal.mecha { sc(42, scale) } else { sc(34, scale) }
        } else if pal.mecha {
            sc(14, scale)
        } else {
            pad
        };
        let pw = if pal.manga { w - sc(5, scale).max(4) } else { w };
        let ph = if pal.manga { h - sc(5, scale).max(4) } else { h };
        let img_l = pad;
        let img_t = top_pad;
        let img_r = (pw - pad).max(img_l + 8);
        let img_b = (ph - bot_pad).max(img_t + 8);

        self.paint_layered_backdrop(cv, &pal, scale);
        let photo = self.ensure_photo_cached((img_r - img_l) as u32, (img_b - img_t) as u32);
        let _ = self.ensure_fonts(WidgetKind::Photo);
        let f = &self.font_slots[WidgetKind::Photo.idx()].as_ref().unwrap().fonts;
        let sdc = self.scratch_dc;

        if let Some(ref im) = photo {
            let round_r = if pal.chamfer || pal.mecha || pal.manga {
                0.0
            } else {
                sc(10, scale) as f32
            };
            cv.blit_pbgra_centered(im, img_l, img_t, img_r, img_b, round_r);
            if pal.sakura {
                cv.draw_sakura_flower(pw as f32 - sc(22, scale) as f32, sc(22, scale) as f32, sc(11, scale) as f32, 0.35, pal.accent, 210);
            } else if pal.ghibli {
                let dc = sc(12, scale) as f32;
                cv.draw_diamond(dc, dc, sc(3, scale) as f32, pal.accent, 240);
                cv.draw_diamond(pw as f32 - dc, dc, sc(3, scale) as f32, pal.accent, 240);
            }
        } else {
            unsafe {
                let cx = (img_l + img_r) as f32 * 0.5;
                let cy = (img_t + img_b) as f32 * 0.5 - sc(12, scale) as f32;
                cv.draw_aa_circle_stroke(cx, cy, sc(24, scale) as f32, 1.5, pal.accent, 185);
                cv.draw_diamond(cx, cy, sc(8, scale) as f32, pal.accent2, 200);
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    if self.cfg.edit_mode { "PHOTO · DRAG" } else { "Pick PNG/JPG in Widgets" },
                    mk_rect(img_l + 4, (cy + sc(28, scale) as f32) as i32, img_r - 4, img_b - 6),
                    pal.text_sec,
                    235,
                    DT_CENTER.0 | DT_WORDBREAK.0,
                    0,
                    pal.frameless,
                );
            }
        }

        if has_cap {
            unsafe {
                cv.draw_alpha_text(
                    sdc,
                    f.small,
                    &caption,
                    mk_rect(pad, img_b + sc(4, scale), pw - pad, ph - if pal.mecha { sc(10, scale) } else { sc(6, scale) }),
                    if style == WidgetStyle::Manga { pal.text } else { pal.text_sec },
                    250,
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    if pal.mond { sc(2, scale) } else { 0 },
                    pal.frameless,
                );
            }
        }
    }

    fn render_layered(&mut self, kind: WidgetKind, move_pos: Option<POINT>) {
        if !kind.is_layered_dib() {
            return;
        }
        let hwnd = self.hwnd_for(kind);
        if hwnd.is_invalid() {
            return;
        }
        let style = self.style_for(kind);
        let scale = self.eff_scale_for(kind);
        let (bw, bh) = base_size_for_state(
            kind,
            style,
            self.cfg.visualizer_mode,
            self.drives.len(),
            self.cfg.dock_items.len(),
            self.cfg.dock_orientation,
        );
        let w = sc(bw, scale);
        let h = sc(bh, scale);
        let mut cv = RgbaCanvas::new(w, h);
        match kind {
            WidgetKind::Clock => self.render_clock_canvas(&mut cv),
            WidgetKind::SysMon => self.render_sysmon_canvas(&mut cv),
            WidgetKind::Media => self.render_media_canvas(&mut cv),
            WidgetKind::Visualizer => self.render_visualizer_canvas(&mut cv),
            WidgetKind::Pomodoro => self.render_pomodoro_canvas(&mut cv),
            WidgetKind::Network => self.render_network_canvas(&mut cv),
            WidgetKind::Gpu => self.render_gpu_canvas(&mut cv),
            WidgetKind::Dock => self.render_dock_canvas(&mut cv),
            WidgetKind::Photo => self.render_photo_canvas(&mut cv),
            WidgetKind::Desk | WidgetKind::Note | WidgetKind::Todo => return,
        }
        let const_alpha = self.cfg.effective_opacity(self.placement_for(kind));
        unsafe {
            cv.flush_to_layered_window(hwnd, self.scratch_dc, const_alpha, move_pos);
        }
    }

    // ------------------------------------------------------------------------
    // Desk widget (GDI + native child EDIT controls)
    // ------------------------------------------------------------------------

    fn paint_desk_frame(&self, hdc: HDC, client: &RECT, pal: &Palette, style: WidgetStyle) {
        self.paint_card_frame(hdc, client, pal, style, self.eff_scale_for(WidgetKind::Desk));
    }

    fn paint_card_frame(&self, hdc: HDC, client: &RECT, pal: &Palette, style: WidgetStyle, scale: f32) {
        let w = client.right;
        let h = client.bottom;
        let edit_border = Rgb::new(232, 106, 31);
        let border = if self.cfg.edit_mode {
            edit_border
        } else {
            pal.border
        };
        let bw = if self.cfg.edit_mode {
            sc(2, scale).max(2)
        } else {
            1
        };

        unsafe {
            let bg = CreateSolidBrush(pal.bg.to_colorref());
            let _ = FillRect(hdc, client, bg);
            let _ = DeleteObject(HGDIOBJ(bg.0));

            if pal.chamfer {
                draw_chamfer_frame(hdc, w, h, sc(14, scale), pal.bg.to_colorref(), border.to_colorref(), bw);
            } else if pal.is_light() {
                draw_rounded_box(hdc, mk_rect(0, 0, w, h), 0, pal.bg.to_colorref(), border.to_colorref(), bw.max(3));
                let stripe = CreateSolidBrush(pal.accent.to_colorref());
                let _ = FillRect(hdc, &mk_rect(0, 0, sc(6, scale).max(5), h), stripe);
                let _ = DeleteObject(HGDIOBJ(stripe.0));
            } else if pal.gradient_bg {
                // Smooth vertical gradient bands for Robik / Neon
                let bands = 24;
                for i in 0..bands {
                    let y0 = h * i / bands;
                    let y1 = h * (i + 1) / bands;
                    let c = pal.bg.mix(pal.bg2, i as f32 / bands as f32);
                    let b = CreateSolidBrush(c.to_colorref());
                    let _ = FillRect(hdc, &mk_rect(0, y0, w, y1), b);
                    let _ = DeleteObject(HGDIOBJ(b.0));
                }
                let pen = CreatePen(PS_SOLID, bw.max(1), border.to_colorref());
                let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
                let old_b = SelectObject(hdc, windows::Win32::Graphics::Gdi::GetStockObject(windows::Win32::Graphics::Gdi::NULL_BRUSH));
                let _ = RoundRect(hdc, 0, 0, w, h, sc(16, scale), sc(16, scale));
                let _ = SelectObject(hdc, old_b);
                let _ = SelectObject(hdc, old_p);
                let _ = DeleteObject(HGDIOBJ(pen.0));
                if pal.robik {
                    let top_b = CreateSolidBrush(pal.accent.to_colorref());
                    let _ = FillRect(hdc, &mk_rect(0, 0, w, sc(5, scale).max(3)), top_b);
                    let _ = DeleteObject(HGDIOBJ(top_b.0));
                } else if pal.sakura || pal.ghibli {
                    // Inner double-border frame for Sakura & Ghibli GDI cards
                    let inner_col = if pal.sakura { pal.accent2 } else { pal.accent };
                    let pen2 = CreatePen(PS_SOLID, 1, inner_col.to_colorref());
                    let old_p2 = SelectObject(hdc, HGDIOBJ(pen2.0));
                    let old_b2 = SelectObject(hdc, windows::Win32::Graphics::Gdi::GetStockObject(windows::Win32::Graphics::Gdi::NULL_BRUSH));
                    let m = sc(5, scale);
                    let _ = RoundRect(hdc, m, m, w - m, h - m, sc(12, scale), sc(12, scale));
                    let _ = SelectObject(hdc, old_b2);
                    let _ = SelectObject(hdc, old_p2);
                    let _ = DeleteObject(HGDIOBJ(pen2.0));
                } else if pal.vapor {
                    draw_line(hdc, sc(10, scale), h - sc(7, scale), w - sc(10, scale), h - sc(7, scale), pal.accent2.to_colorref(), 1);
                    draw_line(hdc, sc(18, scale), h - sc(3, scale), w - sc(18, scale), h - sc(3, scale), pal.accent.to_colorref(), 1);
                }
            } else if pal.minimal || pal.mond {
                if self.cfg.edit_mode {
                    draw_rounded_box(hdc, mk_rect(0, 0, w, h), sc(16, scale), pal.bg.to_colorref(), border.to_colorref(), bw);
                } else {
                    draw_line(hdc, sc(16, scale), sc(2, scale), w - sc(16, scale), sc(2, scale), pal.border.to_colorref(), 1);
                }
            } else {
                let r = if style == WidgetStyle::Retro {
                    sc(6, scale)
                } else {
                    sc(16, scale)
                };
                draw_rounded_box(hdc, mk_rect(0, 0, w, h), r, pal.bg.to_colorref(), border.to_colorref(), bw);
            }

            if style == WidgetStyle::Retro && !self.cfg.edit_mode {
                draw_rounded_box(
                    hdc,
                    mk_rect(sc(4, scale), sc(4, scale), w - sc(4, scale), h - sc(4, scale)),
                    sc(4, scale),
                    pal.bg.to_colorref(),
                    Rgb::new(72, 46, 20).to_colorref(),
                    1,
                );
            }

            if pal.scanlines {
                let line_col = if style == WidgetStyle::Cyber {
                    Rgb::new(12, 22, 34).to_colorref()
                } else {
                    Rgb::new(28, 20, 12).to_colorref()
                };
                let step = sc(4, scale).max(3);
                let mut y = step;
                while y < h - 2 {
                    draw_line(hdc, 2, y, w - 2, y, line_col, 1);
                    y += step;
                }
            }

            if pal.brackets {
                let bl = sc(14, scale);
                draw_line(hdc, 2, 2, bl, 2, pal.accent.to_colorref(), 2);
                draw_line(hdc, 2, 2, 2, bl, pal.accent.to_colorref(), 2);
                draw_line(hdc, w - bl, h - 3, w - 3, h - 3, pal.accent2.to_colorref(), 2);
                draw_line(hdc, w - 3, h - bl, w - 3, h - 3, pal.accent2.to_colorref(), 2);
            }
        }
    }

    fn paint_desk(&mut self, hdc: HDC, client: &RECT) {
        let style = self.style_for(WidgetKind::Desk);
        let pal = self.palette_for_kind(WidgetKind::Desk);
        let scale = self.eff_scale_for(WidgetKind::Desk);
        let _ = self.ensure_fonts(WidgetKind::Desk);
        let f = &self.font_slots[WidgetKind::Desk.idx()].as_ref().unwrap().fonts;
        self.desk_hits.clear();

        unsafe {
            self.paint_desk_frame(hdc, client, &pal, style);
            let pad = sc(12, scale);
            let tab_y = sc(10, scale);
            let tab_h = sc(24, scale);
            let tabs = match style {
                WidgetStyle::Cyber => ["NOTES", "TASKS", "TIMER"],
                WidgetStyle::Retro => ["[NOTE]", "[TODO]", "[TIME]"],
                WidgetStyle::Mond => ["NOTES", "TO-DO", "FOCUS"],
                _ => ["Notes", "To-Do", "Focus"],
            };
            let tab_gap = sc(4, scale);
            let avail_tab_w = client.right - pad * 2 - tab_gap * 2;
            let tab_w = avail_tab_w / 3;

            for (i, label) in tabs.iter().enumerate() {
                let l = pad + i as i32 * (tab_w + tab_gap);
                let r = mk_rect(l, tab_y, l + tab_w, tab_y + tab_h);
                let active = self.cfg.desk_tab == i as u8;
                if pal.minimal || pal.mond {
                    if active {
                        draw_line(hdc, l + sc(8, scale), r.bottom, r.right - sc(8, scale), r.bottom, pal.accent.to_colorref(), 2);
                    }
                } else {
                    draw_rounded_box(
                        hdc,
                        r,
                        if style == WidgetStyle::Retro {
                            sc(3, scale)
                        } else {
                            sc(8, scale)
                        },
                        if active { pal.surface.to_colorref() } else { pal.bg.to_colorref() },
                        if active { pal.accent.to_colorref() } else { pal.bg.to_colorref() },
                        1,
                    );
                }
                draw_label(
                    hdc,
                    f.small,
                    label,
                    r,
                    if active { pal.text.to_colorref() } else { pal.text_muted.to_colorref() },
                    DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                );
                if !self.cfg.edit_mode {
                    self.desk_hits.push(RectHit {
                        rect: r,
                        action: DeskAction::SwitchTab(i as u8),
                    });
                }
            }

            let div_y = sc(42, scale);
            draw_line(hdc, pad, div_y, client.right - pad, div_y, pal.border.to_colorref(), 1);

            if self.cfg.edit_mode {
                draw_label(
                    hdc,
                    f.body,
                    "Drag anywhere to move\nClick Done dragging when set",
                    mk_rect(pad, sc(96, scale), client.right - pad, client.bottom - pad),
                    Rgb::new(232, 106, 31).to_colorref(),
                    DT_CENTER.0 | DT_WORDBREAK.0,
                );
                return;
            }

            let on_accent = if pal.accent.luminance() > 145.0 {
                Rgb::new(14, 16, 22).to_colorref()
            } else {
                Rgb::new(250, 252, 255).to_colorref()
            };

            match self.cfg.desk_tab {
                0 => {
                    draw_label(
                        hdc,
                        f.badge,
                        if style == WidgetStyle::Retro {
                            "SYNC: LOCAL // OK"
                        } else {
                            "Auto-saved locally"
                        },
                        mk_rect(pad, client.bottom - sc(22, scale), client.right - pad, client.bottom - sc(6, scale)),
                        pal.text_muted.to_colorref(),
                        DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    );
                }
                1 => {
                    let mut y = sc(52, scale);
                    let row_h = sc(30, scale);
                    if self.cfg.todos.is_empty() {
                        draw_label(
                            hdc,
                            f.small,
                            "No tasks yet. Type below and click +.",
                            mk_rect(pad, y + sc(32, scale), client.right - pad, y + sc(72, scale)),
                            pal.text_muted.to_colorref(),
                            DT_CENTER.0 | DT_WORDBREAK.0,
                        );
                    } else {
                        for (i, item) in self.cfg.todos.iter().take(MAX_VISIBLE_TODOS).enumerate() {
                            let chk = mk_rect(pad, y + sc(6, scale), pad + sc(16, scale), y + sc(22, scale));
                            draw_rounded_box(
                                hdc,
                                chk,
                                if pal.chamfer { 0 } else { sc(4, scale) },
                                if item.done { pal.done.to_colorref() } else { pal.input.to_colorref() },
                                if item.done { pal.done.to_colorref() } else { pal.border.to_colorref() },
                                1,
                            );
                            if item.done {
                                draw_label(hdc, f.badge, "✓", chk, pal.bg.to_colorref(), DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0);
                            }
                            let del_r = mk_rect(client.right - pad - sc(20, scale), y + sc(3, scale), client.right - pad, y + sc(25, scale));
                            draw_label(
                                hdc,
                                f.small,
                                &item.text,
                                mk_rect(pad + sc(24, scale), y, del_r.left - sc(4, scale), y + row_h - sc(2, scale)),
                                if item.done { pal.text_muted.to_colorref() } else { pal.text.to_colorref() },
                                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                            );
                            draw_label(hdc, f.small, "×", del_r, pal.text_muted.to_colorref(), DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0);
                            self.desk_hits.push(RectHit { rect: mk_rect(pad, y, del_r.left - sc(2, scale), y + row_h), action: DeskAction::ToggleTodo(i) });
                            self.desk_hits.push(RectHit { rect: del_r, action: DeskAction::DeleteTodo(i) });
                            y += row_h;
                        }
                        if self.cfg.todos.len() > MAX_VISIBLE_TODOS {
                            draw_label(
                                hdc,
                                f.badge,
                                &format!("+{} more in OxideWall → Widgets", self.cfg.todos.len() - MAX_VISIBLE_TODOS),
                                mk_rect(pad, y, client.right - pad, y + sc(16, scale)),
                                pal.text_muted.to_colorref(),
                                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                            );
                        }
                    }

                    let add_btn = mk_rect(client.right - pad - sc(30, scale), client.bottom - sc(38, scale), client.right - pad, client.bottom - sc(12, scale));
                    draw_rounded_box(hdc, add_btn, if pal.chamfer { 0 } else { sc(6, scale) }, pal.accent.to_colorref(), pal.accent.to_colorref(), 1);
                    draw_label(hdc, f.title, "+", add_btn, on_accent, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0);
                    self.desk_hits.push(RectHit { rect: add_btn, action: DeskAction::AddTodo });
                }
                _ => {
                    let is_break = self.pomo.is_break;
                    let accent = if is_break { pal.done } else { pal.accent };
                    let total_secs = (if is_break {
                        self.cfg.break_minutes
                    } else {
                        self.cfg.pomodoro_minutes
                    }
                    .max(1))
                        * 60;
                    let rem = self.pomo.remaining_secs.min(total_secs);
                    let done_frac = 1.0 - (rem as f32 / total_secs as f32);

                    let ring_cx = client.right / 2;
                    let ring_cy = sc(122, scale);
                    let ring_d = sc(134, scale);
                    let scan = if pal.scanlines {
                        let line_col = if style == WidgetStyle::Cyber {
                            Rgb::new(12, 22, 34)
                        } else {
                            Rgb::new(28, 20, 12)
                        };
                        Some((line_col, sc(4, scale).max(3)))
                    } else {
                        None
                    };
                    let desk_track = if pal.minimal || pal.mond {
                        Rgb::new(56, 62, 76)
                    } else {
                        pal.track
                    };
                    draw_desk_aa_ring(
                        hdc,
                        ring_cx,
                        ring_cy,
                        ring_d,
                        if pal.minimal || pal.mond { 3.5 * scale } else { 6.5 * scale },
                        done_frac,
                        pal.bg,
                        pal.bg2,
                        client.bottom,
                        pal.gradient_bg,
                        desk_track,
                        accent,
                        pal.segmented,
                        scan,
                    );

                    draw_label(
                        hdc,
                        f.time_md,
                        &format_mm_ss(rem),
                        mk_rect(ring_cx - sc(54, scale), ring_cy - sc(20, scale), ring_cx + sc(54, scale), ring_cy + sc(12, scale)),
                        pal.text.to_colorref(),
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    );
                    draw_label(
                        hdc,
                        f.badge,
                        self.pomo.done_banner.unwrap_or(if is_break { "BREAK" } else { "FOCUS" }),
                        mk_rect(ring_cx - sc(54, scale), ring_cy + sc(12, scale), ring_cx + sc(54, scale), ring_cy + sc(28, scale)),
                        accent.to_colorref(),
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                    );

                    let pill_y = sc(194, scale);
                    let pill_h = sc(20, scale);
                    let pill_w = sc(62, scale);
                    let mx = (client.right - (pill_w * 2 + sc(6, scale))) / 2;
                    let focus_r = mk_rect(mx, pill_y, mx + pill_w, pill_y + pill_h);
                    let break_r = mk_rect(mx + pill_w + sc(6, scale), pill_y, mx + pill_w * 2 + sc(6, scale), pill_y + pill_h);
                    draw_rounded_box(hdc, focus_r, sc(6, scale), if !is_break { pal.surface.to_colorref() } else { pal.bg.to_colorref() }, if !is_break { pal.accent.to_colorref() } else { pal.border.to_colorref() }, 1);
                    draw_rounded_box(hdc, break_r, sc(6, scale), if is_break { pal.surface.to_colorref() } else { pal.bg.to_colorref() }, if is_break { pal.done.to_colorref() } else { pal.border.to_colorref() }, 1);
                    draw_label(hdc, f.badge, "Focus", focus_r, if !is_break { pal.text.to_colorref() } else { pal.text_muted.to_colorref() }, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0);
                    draw_label(hdc, f.badge, "Break", break_r, if is_break { pal.text.to_colorref() } else { pal.text_muted.to_colorref() }, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0);
                    self.desk_hits.push(RectHit { rect: focus_r, action: DeskAction::PomodoroMode(false) });
                    self.desk_hits.push(RectHit { rect: break_r, action: DeskAction::PomodoroMode(true) });

                    let btn_y = client.bottom - sc(40, scale);
                    let btn_h = sc(28, scale);
                    let gap = sc(8, scale);
                    let main_w = sc(126, scale);
                    let reset_w = sc(78, scale);
                    let start_x = (client.right - (main_w + gap + reset_w)) / 2;
                    let start_r = mk_rect(start_x, btn_y, start_x + main_w, btn_y + btn_h);
                    let reset_r = mk_rect(start_r.right + gap, btn_y, start_r.right + gap + reset_w, btn_y + btn_h);
                    let btn_fg = if accent.luminance() > 145.0 {
                        Rgb::new(14, 16, 22).to_colorref()
                    } else {
                        Rgb::new(250, 252, 255).to_colorref()
                    };
                    draw_rounded_box(hdc, start_r, if pal.chamfer { 0 } else { sc(7, scale) }, accent.to_colorref(), accent.to_colorref(), 1);
                    draw_label(hdc, f.body, if self.pomo.running { "Pause" } else { "Start" }, start_r, btn_fg, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0);
                    draw_rounded_box(hdc, reset_r, if pal.chamfer { 0 } else { sc(7, scale) }, pal.surface.to_colorref(), pal.border.to_colorref(), 1);
                    draw_label(hdc, f.body, "Reset", reset_r, pal.text_sec.to_colorref(), DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0);
                    self.desk_hits.push(RectHit { rect: start_r, action: DeskAction::PomodoroStartPause });
                    self.desk_hits.push(RectHit { rect: reset_r, action: DeskAction::PomodoroReset });
                }
            }
        }
    }

    fn handle_media_click(&self, x: i32, y: i32) {
        if let Some(hit) = self.media_hits.iter().find(|h| pt_in_rect(&h.rect, x, y)) {
            (self.on_media_cmd)(hit.cmd);
        }
    }

    fn paint_note(&mut self, hdc: HDC, client: &RECT) {
        let style = self.style_for(WidgetKind::Note);
        let pal = self.palette_for_kind(WidgetKind::Note);
        let scale = self.eff_scale_for(WidgetKind::Note);
        let _ = self.ensure_fonts(WidgetKind::Note);
        let f = &self.font_slots[WidgetKind::Note.idx()].as_ref().unwrap().fonts;
        unsafe {
            self.paint_card_frame(hdc, client, &pal, style, scale);
            let pad = sc(12, scale);
            let title = if self.cfg.edit_mode {
                "NOTE · DRAG"
            } else {
                match style {
                    WidgetStyle::Cyber => "// QUICK_NOTE",
                    WidgetStyle::Retro => "[ NOTE.TXT ]",
                    WidgetStyle::Mond => "NOTES",
                    _ => "Quick Note",
                }
            };
            draw_label(
                hdc,
                f.badge,
                title,
                mk_rect(pad, sc(8, scale), client.right - pad, sc(26, scale)),
                if self.cfg.edit_mode { Rgb::new(232, 106, 31).to_colorref() } else { pal.accent.to_colorref() },
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
            );
            draw_line(hdc, pad, sc(27, scale), client.right - pad, sc(27, scale), pal.border.to_colorref(), 1);
            if self.cfg.edit_mode {
                draw_label(
                    hdc,
                    f.body,
                    "Drag anywhere to move\nClick Done dragging when set",
                    mk_rect(pad, sc(70, scale), client.right - pad, client.bottom - pad),
                    Rgb::new(232, 106, 31).to_colorref(),
                    DT_CENTER.0 | DT_WORDBREAK.0,
                );
                return;
            }
            draw_label(
                hdc,
                f.badge,
                if style == WidgetStyle::Retro { "SYNC: LOCAL" } else { "Auto-saved locally" },
                mk_rect(pad, client.bottom - sc(20, scale), client.right - pad, client.bottom - sc(5, scale)),
                pal.text_muted.to_colorref(),
                DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
            );
        }
    }

    fn paint_todo(&mut self, hdc: HDC, client: &RECT) {
        let style = self.style_for(WidgetKind::Todo);
        let pal = self.palette_for_kind(WidgetKind::Todo);
        let scale = self.eff_scale_for(WidgetKind::Todo);
        let _ = self.ensure_fonts(WidgetKind::Todo);
        let f = &self.font_slots[WidgetKind::Todo.idx()].as_ref().unwrap().fonts;
        self.todo_hits.clear();
        unsafe {
            self.paint_card_frame(hdc, client, &pal, style, scale);
            let pad = sc(12, scale);
            let title = if self.cfg.edit_mode {
                "TO-DO · DRAG"
            } else {
                match style {
                    WidgetStyle::Cyber => "// TASK_LIST",
                    WidgetStyle::Retro => "[ TODO.LST ]",
                    WidgetStyle::Mond => "TO-DO",
                    _ => "To-Do",
                }
            };
            draw_label(
                hdc,
                f.badge,
                title,
                mk_rect(pad, sc(8, scale), client.right - sc(64, scale), sc(26, scale)),
                if self.cfg.edit_mode { Rgb::new(232, 106, 31).to_colorref() } else { pal.accent.to_colorref() },
                DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
            );
            let done_n = self.cfg.todos.iter().filter(|t| t.done).count();
            draw_label(
                hdc,
                f.badge,
                &format!("{done_n}/{}", self.cfg.todos.len()),
                mk_rect(client.right - sc(64, scale), sc(8, scale), client.right - pad, sc(26, scale)),
                pal.text_muted.to_colorref(),
                DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
            );
            draw_line(hdc, pad, sc(27, scale), client.right - pad, sc(27, scale), pal.border.to_colorref(), 1);
            if self.cfg.edit_mode {
                draw_label(
                    hdc,
                    f.body,
                    "Drag anywhere to move\nClick Done dragging when set",
                    mk_rect(pad, sc(84, scale), client.right - pad, client.bottom - pad),
                    Rgb::new(232, 106, 31).to_colorref(),
                    DT_CENTER.0 | DT_WORDBREAK.0,
                );
                return;
            }
            let mut y = sc(34, scale);
            let row_h = sc(30, scale);
            if self.cfg.todos.is_empty() {
                draw_label(
                    hdc,
                    f.small,
                    "No tasks yet. Type below and click +.",
                    mk_rect(pad, y + sc(32, scale), client.right - pad, y + sc(72, scale)),
                    pal.text_muted.to_colorref(),
                    DT_CENTER.0 | DT_WORDBREAK.0,
                );
            } else {
                for (i, item) in self.cfg.todos.iter().take(MAX_VISIBLE_TODOS).enumerate() {
                    let chk = mk_rect(pad, y + sc(6, scale), pad + sc(16, scale), y + sc(22, scale));
                    draw_rounded_box(
                        hdc,
                        chk,
                        if pal.chamfer { 0 } else { sc(4, scale) },
                        if item.done { pal.done.to_colorref() } else { pal.input.to_colorref() },
                        if item.done { pal.done.to_colorref() } else { pal.border.to_colorref() },
                        1,
                    );
                    if item.done {
                        draw_label(hdc, f.badge, "✓", chk, pal.bg.to_colorref(), DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0);
                    }
                    let del_r = mk_rect(client.right - pad - sc(20, scale), y + sc(3, scale), client.right - pad, y + sc(25, scale));
                    draw_label(
                        hdc,
                        f.small,
                        &item.text,
                        mk_rect(pad + sc(24, scale), y, del_r.left - sc(4, scale), y + row_h - sc(2, scale)),
                        if item.done { pal.text_muted.to_colorref() } else { pal.text.to_colorref() },
                        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0,
                    );
                    draw_label(hdc, f.small, "×", del_r, pal.text_muted.to_colorref(), DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0);
                    self.todo_hits.push(RectHit { rect: mk_rect(pad, y, del_r.left - sc(2, scale), y + row_h), action: DeskAction::ToggleTodo(i) });
                    self.todo_hits.push(RectHit { rect: del_r, action: DeskAction::DeleteTodo(i) });
                    y += row_h;
                }
            }
            let on_accent = if pal.accent.luminance() > 145.0 {
                Rgb::new(14, 16, 22).to_colorref()
            } else {
                Rgb::new(250, 252, 255).to_colorref()
            };
            let add_btn = mk_rect(client.right - pad - sc(30, scale), client.bottom - sc(38, scale), client.right - pad, client.bottom - sc(12, scale));
            draw_rounded_box(hdc, add_btn, if pal.chamfer { 0 } else { sc(6, scale) }, pal.accent.to_colorref(), pal.accent.to_colorref(), 1);
            draw_label(hdc, f.title, "+", add_btn, on_accent, DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0);
            self.todo_hits.push(RectHit { rect: add_btn, action: DeskAction::AddTodo });
        }
    }

    fn apply_desk_action(&mut self, action: DeskAction, from_standalone_todo: bool) {
        match action {
            DeskAction::SwitchTab(tab) => {
                self.cfg.desk_tab = tab.min(2);
                self.sync_desk_controls();
                self.notify_save();
            }
            DeskAction::ToggleTodo(idx) => {
                if let Some(item) = self.cfg.todos.get_mut(idx) {
                    item.done = !item.done;
                    self.notify_save();
                }
            }
            DeskAction::DeleteTodo(idx) => {
                if idx < self.cfg.todos.len() {
                    self.cfg.todos.remove(idx);
                    self.notify_save();
                }
            }
            DeskAction::AddTodo => unsafe {
                let edit = if from_standalone_todo {
                    self.standalone_todo_edit
                } else {
                    self.todo_edit
                };
                let text = read_edit_text(edit).trim().to_string();
                if !text.is_empty() && self.cfg.todos.len() < MAX_TODO_ITEMS {
                    self.cfg.todos.push(TodoItem {
                        text: text.chars().take(120).collect(),
                        done: false,
                    });
                    let empty = to_wide("");
                    let _ = SetWindowTextW(edit, PCWSTR(empty.as_ptr()));
                    self.notify_save();
                }
            },
            DeskAction::PomodoroStartPause => {
                self.pomo.done_banner = None;
                self.pomo.running = !self.pomo.running;
                self.pomo.last_tick = if self.pomo.running {
                    Some(Instant::now())
                } else {
                    None
                };
            }
            DeskAction::PomodoroReset => {
                self.pomo.running = false;
                self.pomo.last_tick = None;
                self.pomo.done_banner = None;
                self.pomo.remaining_secs = (if self.pomo.is_break {
                    self.cfg.break_minutes
                } else {
                    self.cfg.pomodoro_minutes
                }
                .max(1))
                    * 60;
            }
            DeskAction::PomodoroMode(is_break) => {
                self.pomo.is_break = is_break;
                self.pomo.running = false;
                self.pomo.last_tick = None;
                self.pomo.done_banner = None;
                self.pomo.remaining_secs = (if is_break {
                    self.cfg.break_minutes
                } else {
                    self.cfg.pomodoro_minutes
                }
                .max(1))
                    * 60;
            }
        }
        unsafe {
            if !self.desk_hwnd.is_invalid() && self.cfg.desk.enabled {
                let _ = InvalidateRect(self.desk_hwnd, None, false);
            }
            if !self.todo_hwnd.is_invalid() && self.cfg.todo.enabled {
                let _ = InvalidateRect(self.todo_hwnd, None, false);
            }
        }
        if self.cfg.pomodoro.enabled {
            self.render_layered(WidgetKind::Pomodoro, None);
        }
    }

    fn handle_desk_click(&mut self, x: i32, y: i32) {
        if let Some(action) = self.desk_hits.iter().find(|h| pt_in_rect(&h.rect, x, y)).map(|h| h.action) {
            self.apply_desk_action(action, false);
        }
    }

    fn handle_todo_click(&mut self, x: i32, y: i32) {
        if let Some(action) = self.todo_hits.iter().find(|h| pt_in_rect(&h.rect, x, y)).map(|h| h.action) {
            self.apply_desk_action(action, true);
        }
    }

    fn handle_pomo_click(&mut self, x: i32, y: i32) {
        if let Some(action) = self.pomo_hits.iter().find(|h| pt_in_rect(&h.rect, x, y)).map(|h| h.action) {
            self.apply_desk_action(action, false);
        }
    }

    fn handle_dock_click(&self, x: i32, y: i32) {
        if let Some(hit) = self.dock_hits.iter().find(|h| pt_in_rect(&h.rect, x, y)) {
            launch_shortcut(&hit.path);
        }
    }
}

unsafe extern "system" fn widget_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowCtx;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ctx = &*ptr;
    let shared = &mut *ctx.shared;
    let kind = ctx.kind;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => {
            if matches!(kind, WidgetKind::Desk | WidgetKind::Note | WidgetKind::Todo)
                && !shared.cfg.edit_mode
            {
                LRESULT(MA_ACTIVATE as isize)
            } else {
                LRESULT(MA_NOACTIVATE as isize)
            }
        }
        WM_WINDOWPOSCHANGING => {
            let wp = lparam.0 as *mut WINDOWPOS;
            if !wp.is_null() {
                (*wp).hwndInsertAfter = HWND_BOTTOM;
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCHITTEST => {
            if shared.cfg.edit_mode {
                LRESULT(HTCAPTION as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_MOVING => {
            if shared.cfg.edit_mode && shared.cfg.snap_to_grid {
                let r = lparam.0 as *mut RECT;
                if !r.is_null() {
                    let rw = (*r).right - (*r).left;
                    let rh = (*r).bottom - (*r).top;
                    let nx = (((*r).left as f32 / GRID_SIZE as f32).round() as i32) * GRID_SIZE;
                    let ny = (((*r).top as f32 / GRID_SIZE as f32).round() as i32) * GRID_SIZE;
                    (*r).left = nx;
                    (*r).top = ny;
                    (*r).right = nx + rw;
                    (*r).bottom = ny + rh;
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_EXITSIZEMOVE => {
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_ok() {
                match kind {
                    WidgetKind::Clock => {
                        shared.cfg.clock.x = r.left;
                        shared.cfg.clock.y = r.top;
                    }
                    WidgetKind::SysMon => {
                        shared.cfg.sysmon.x = r.left;
                        shared.cfg.sysmon.y = r.top;
                    }
                    WidgetKind::Media => {
                        shared.cfg.media.x = r.left;
                        shared.cfg.media.y = r.top;
                    }
                    WidgetKind::Visualizer => {
                        shared.cfg.visualizer.x = r.left;
                        shared.cfg.visualizer.y = r.top;
                    }
                    WidgetKind::Desk => {
                        shared.cfg.desk.x = r.left;
                        shared.cfg.desk.y = r.top;
                    }
                    WidgetKind::Note => {
                        shared.cfg.note.x = r.left;
                        shared.cfg.note.y = r.top;
                    }
                    WidgetKind::Todo => {
                        shared.cfg.todo.x = r.left;
                        shared.cfg.todo.y = r.top;
                    }
                    WidgetKind::Pomodoro => {
                        shared.cfg.pomodoro.x = r.left;
                        shared.cfg.pomodoro.y = r.top;
                    }
                    WidgetKind::Network => {
                        shared.cfg.network.x = r.left;
                        shared.cfg.network.y = r.top;
                    }
                    WidgetKind::Gpu => {
                        shared.cfg.gpu.x = r.left;
                        shared.cfg.gpu.y = r.top;
                    }
                    WidgetKind::Dock => {
                        shared.cfg.dock.x = r.left;
                        shared.cfg.dock.y = r.top;
                    }
                    WidgetKind::Photo => {
                        shared.cfg.photo.x = r.left;
                        shared.cfg.photo.y = r.top;
                    }
                }
                shared.notify_save();
            }
            LRESULT(0)
        }
        WM_DROPFILES => {
            if kind == WidgetKind::Dock {
                let hdrop = HDROP(wparam.0 as *mut _);
                let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
                let mut added = false;
                for i in 0..count {
                    if shared.cfg.dock_items.len() >= MAX_DOCK_ITEMS {
                        break;
                    }
                    let needed = DragQueryFileW(hdrop, i, None);
                    if needed == 0 {
                        continue;
                    }
                    let mut buf = vec![0u16; needed as usize + 1];
                    let written = DragQueryFileW(hdrop, i, Some(&mut buf));
                    if written == 0 {
                        continue;
                    }
                    let path_str = String::from_utf16_lossy(&buf[..written as usize]);
                    let path = std::path::PathBuf::from(path_str.trim());
                    if path.as_os_str().is_empty() {
                        continue;
                    }
                    let dup = shared.cfg.dock_items.iter().any(|existing| {
                        existing
                            .path
                            .to_string_lossy()
                            .eq_ignore_ascii_case(&path.to_string_lossy())
                    });
                    if dup {
                        continue;
                    }
                    let label = dock_label_from_path(&path);
                    shared.cfg.dock_items.push(DockShortcut { label, path });
                    added = true;
                }
                DragFinish(hdrop);
                if added {
                    shared.render_layered(WidgetKind::Dock, None);
                    shared.notify_save();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if !shared.cfg.edit_mode {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                match kind {
                    WidgetKind::Media => shared.handle_media_click(x, y),
                    WidgetKind::Desk => shared.handle_desk_click(x, y),
                    WidgetKind::Todo => shared.handle_todo_click(x, y),
                    WidgetKind::Pomodoro => shared.handle_pomo_click(x, y),
                    WidgetKind::Dock => shared.handle_dock_click(x, y),
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let brush = match kind {
                WidgetKind::Note => shared.note_brush,
                WidgetKind::Todo => shared.todo_brush,
                _ => shared.desk_brush,
            };
            let pal = shared.palette_for_kind(kind);
            let hdc = HDC(wparam.0 as *mut _);
            SetTextColor(hdc, pal.text.to_colorref());
            SetBkColor(hdc, pal.input.to_colorref());
            LRESULT(brush.0 as isize)
        }
        WM_APP_TODO_ENTER => {
            if matches!(kind, WidgetKind::Desk | WidgetKind::Todo) && !shared.cfg.edit_mode {
                shared.apply_desk_action(DeskAction::AddTodo, kind == WidgetKind::Todo);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if !shared.syncing_note_text {
                let id = (wparam.0 & 0xFFFF) as usize;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                let is_note_edit = (kind == WidgetKind::Desk && id == EDIT_NOTE_ID)
                    || (kind == WidgetKind::Note && id == EDIT_STANDALONE_NOTE_ID);
                if is_note_edit && (code == EN_CHANGE || code == EN_KILLFOCUS) {
                    let src_edit = if kind == WidgetKind::Note {
                        shared.standalone_note_edit
                    } else {
                        shared.note_edit
                    };
                    let other_edit = if kind == WidgetKind::Note {
                        shared.note_edit
                    } else {
                        shared.standalone_note_edit
                    };
                    let raw = read_edit_text(src_edit).replace("\r\n", "\n");
                    let trimmed: String = raw.chars().take(MAX_NOTE_CHARS).collect();
                    if trimmed != shared.cfg.note_text {
                        shared.cfg.note_text = trimmed.clone();
                        if !other_edit.is_invalid() {
                            shared.syncing_note_text = true;
                            let wide = to_wide(&trimmed.replace('\n', "\r\n"));
                            let _ = SetWindowTextW(other_edit, PCWSTR(wide.as_ptr()));
                            shared.syncing_note_text = false;
                        }
                        shared.notify_save();
                    }
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if matches!(kind, WidgetKind::Desk | WidgetKind::Note | WidgetKind::Todo) {
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let w = (client.right - client.left).max(1);
                let h = (client.bottom - client.top).max(1);
                let mem_dc = CreateCompatibleDC(hdc);
                if !mem_dc.is_invalid() {
                    let bmp = CreateCompatibleBitmap(hdc, w, h);
                    if !bmp.is_invalid() {
                        let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));
                        match kind {
                            WidgetKind::Desk => shared.paint_desk(mem_dc, &client),
                            WidgetKind::Note => shared.paint_note(mem_dc, &client),
                            WidgetKind::Todo => shared.paint_todo(mem_dc, &client),
                            _ => {}
                        }
                        let _ = BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                        let _ = SelectObject(mem_dc, old_bmp);
                        let _ = DeleteObject(HGDIOBJ(bmp.0));
                    }
                    let _ = DeleteDC(mem_dc);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn create_widget_window(
    title: PCWSTR,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    click_through: bool,
    ctx_ptr: *mut WindowCtx,
) -> Result<HWND, String> {
    let hinstance = GetModuleHandleW(None).unwrap_or_default();
    let mut ex = WS_EX_LAYERED.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;
    if click_through {
        ex |= WS_EX_TRANSPARENT.0;
    }
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(ex),
        WIDGET_CLASS_NAME,
        title,
        WS_POPUP,
        x,
        y,
        w,
        h,
        HWND::default(),
        None,
        hinstance,
        None,
    )
    .map_err(|e| format!("failed to create widget window: {e}"))?;

    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
    let _ = SetWindowPos(
        hwnd,
        HWND_BOTTOM,
        x,
        y,
        w,
        h,
        SWP_NOACTIVATE | SWP_FRAMECHANGED,
    );
    Ok(hwnd)
}

impl WidgetManager {
    pub fn new(
        control_hwnd: HWND,
        cfg: &WidgetsConfig,
        on_media_cmd: impl Fn(MediaCommand) + 'static,
    ) -> Result<Self, String> {
        unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(widget_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: WIDGET_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let dpi_scale = (GetDpiForSystem() as f32 / 96.0).clamp(1.0, 2.5);
            let desk_style = cfg.effective_style(&cfg.desk);
            let desk_font = cfg.effective_font(&cfg.desk);
            let desk_pal = palette_for(desk_style, cfg.effective_accent(&cfg.desk));
            let desk_brush = CreateSolidBrush(desk_pal.input.to_colorref());
            let note_style = cfg.effective_style(&cfg.note);
            let note_font = cfg.effective_font(&cfg.note);
            let note_pal = palette_for(note_style, cfg.effective_accent(&cfg.note));
            let note_brush = CreateSolidBrush(note_pal.input.to_colorref());
            let todo_style = cfg.effective_style(&cfg.todo);
            let todo_font = cfg.effective_font(&cfg.todo);
            let todo_pal = palette_for(todo_style, cfg.effective_accent(&cfg.todo));
            let todo_brush = CreateSolidBrush(todo_pal.input.to_colorref());
            let scratch_dc = CreateCompatibleDC(HDC::default());

            let mut shared = Box::new(WidgetShared {
                control_hwnd,
                dpi_scale,
                cfg: cfg.clone(),
                dirty_config: false,
                desk_brush,
                applied_desk_style: desk_style,
                applied_desk_font: desk_font,
                applied_note_style: note_style,
                applied_note_font: note_font,
                applied_todo_style: todo_style,
                applied_todo_font: todo_font,
                font_slots: [
                    None, None, None, None, None, None, None, None, None, None, None, None,
                ],
                cpu_prev: None,
                cpu_pct: 0,
                ram_pct: 0,
                ram_used_gb: 0.0,
                ram_total_gb: 0.0,
                drives: Vec::new(),
                drive_tick_counter: 0,
                net: NetworkSampler::default(),
                gpu: GpuSampler::new(),
                photo_cache: None,
                dock_icon_cache: HashMap::new(),
                media: MediaSnapshot::default(),
                media_hits: Vec::new(),
                on_media_cmd: Box::new(on_media_cmd),
                spectrum: AudioSpectrum::default(),
                pomo: PomodoroState {
                    running: false,
                    is_break: false,
                    remaining_secs: cfg.pomodoro_minutes.max(1) * 60,
                    last_tick: None,
                    done_banner: None,
                },
                clock_hwnd: HWND::default(),
                sysmon_hwnd: HWND::default(),
                media_hwnd: HWND::default(),
                visualizer_hwnd: HWND::default(),
                desk_hwnd: HWND::default(),
                note_hwnd: HWND::default(),
                todo_hwnd: HWND::default(),
                pomo_hwnd: HWND::default(),
                network_hwnd: HWND::default(),
                gpu_hwnd: HWND::default(),
                dock_hwnd: HWND::default(),
                photo_hwnd: HWND::default(),
                note_edit: HWND::default(),
                todo_edit: HWND::default(),
                standalone_note_edit: HWND::default(),
                standalone_todo_edit: HWND::default(),
                note_brush,
                todo_brush,
                desk_hits: Vec::new(),
                todo_hits: Vec::new(),
                pomo_hits: Vec::new(),
                dock_hits: Vec::new(),
                syncing_note_text: false,
                scratch_dc,
            });
            shared.sample_system_stats();
            shared.net.sample();

            let shared_ptr: *mut WidgetShared = &mut *shared;
            let mut clock_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Clock,
                shared: shared_ptr,
            });
            let mut sysmon_ctx = Box::new(WindowCtx {
                kind: WidgetKind::SysMon,
                shared: shared_ptr,
            });
            let mut media_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Media,
                shared: shared_ptr,
            });
            let mut vis_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Visualizer,
                shared: shared_ptr,
            });
            let mut desk_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Desk,
                shared: shared_ptr,
            });
            let mut note_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Note,
                shared: shared_ptr,
            });
            let mut todo_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Todo,
                shared: shared_ptr,
            });
            let mut pomo_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Pomodoro,
                shared: shared_ptr,
            });
            let mut net_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Network,
                shared: shared_ptr,
            });
            let mut gpu_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Gpu,
                shared: shared_ptr,
            });
            let mut dock_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Dock,
                shared: shared_ptr,
            });
            let mut photo_ctx = Box::new(WindowCtx {
                kind: WidgetKind::Photo,
                shared: shared_ptr,
            });

            let eff_c = shared.eff_scale_for(WidgetKind::Clock);
            let eff_s = shared.eff_scale_for(WidgetKind::SysMon);
            let eff_m = shared.eff_scale_for(WidgetKind::Media);
            let eff_v = shared.eff_scale_for(WidgetKind::Visualizer);
            let eff_d = shared.eff_scale_for(WidgetKind::Desk);
            let eff_n = shared.eff_scale_for(WidgetKind::Note);
            let eff_t = shared.eff_scale_for(WidgetKind::Todo);
            let eff_p = shared.eff_scale_for(WidgetKind::Pomodoro);
            let eff_net = shared.eff_scale_for(WidgetKind::Network);
            let eff_gpu = shared.eff_scale_for(WidgetKind::Gpu);
            let eff_dock = shared.eff_scale_for(WidgetKind::Dock);
            let eff_ph = shared.eff_scale_for(WidgetKind::Photo);
            let (cw, ch) = base_size(WidgetKind::Clock, cfg.effective_style(&cfg.clock));
            let (sw, sh) = base_size_for_drives(
                WidgetKind::SysMon,
                cfg.effective_style(&cfg.sysmon),
                cfg.visualizer_mode,
                shared.drives.len(),
            );
            let (mw, mh) = base_size(WidgetKind::Media, cfg.effective_style(&cfg.media));
            let (vw, vh) = base_size_for(
                WidgetKind::Visualizer,
                cfg.effective_style(&cfg.visualizer),
                cfg.visualizer_mode,
            );
            let (dw, dh) = base_size(WidgetKind::Desk, desk_style);
            let (nw, nh) = base_size(WidgetKind::Note, note_style);
            let (tw, th) = base_size(WidgetKind::Todo, todo_style);
            let (pw, ph) = base_size(WidgetKind::Pomodoro, cfg.effective_style(&cfg.pomodoro));
            let (net_w, net_h) = base_size(WidgetKind::Network, cfg.effective_style(&cfg.network));
            let (gpu_w, gpu_h) = base_size(WidgetKind::Gpu, cfg.effective_style(&cfg.gpu));
            let (dock_w, dock_h) = base_size_for_state(
                WidgetKind::Dock,
                cfg.effective_style(&cfg.dock),
                cfg.visualizer_mode,
                shared.drives.len(),
                cfg.dock_items.len(),
                cfg.dock_orientation,
            );
            let (ph_w, ph_h) = base_size(WidgetKind::Photo, cfg.effective_style(&cfg.photo));
            let click_through = !cfg.edit_mode;

            shared.clock_hwnd = create_widget_window(
                w!("OxideWallClockWidget"),
                cfg.clock.x,
                cfg.clock.y,
                sc(cw, eff_c),
                sc(ch, eff_c),
                click_through,
                &mut *clock_ctx,
            )?;
            shared.sysmon_hwnd = create_widget_window(
                w!("OxideWallSysMonWidget"),
                cfg.sysmon.x,
                cfg.sysmon.y,
                sc(sw, eff_s),
                sc(sh, eff_s),
                click_through,
                &mut *sysmon_ctx,
            )?;
            shared.media_hwnd = create_widget_window(
                w!("OxideWallMediaWidget"),
                cfg.media.x,
                cfg.media.y,
                sc(mw, eff_m),
                sc(mh, eff_m),
                false,
                &mut *media_ctx,
            )?;
            shared.visualizer_hwnd = create_widget_window(
                w!("OxideWallVisualizerWidget"),
                cfg.visualizer.x,
                cfg.visualizer.y,
                sc(vw, eff_v),
                sc(vh, eff_v),
                click_through,
                &mut *vis_ctx,
            )?;
            shared.desk_hwnd = create_widget_window(
                w!("OxideWallDeskWidget"),
                cfg.desk.x,
                cfg.desk.y,
                sc(dw, eff_d),
                sc(dh, eff_d),
                false,
                &mut *desk_ctx,
            )?;
            shared.note_hwnd = create_widget_window(
                w!("OxideWallNoteWidget"),
                cfg.note.x,
                cfg.note.y,
                sc(nw, eff_n),
                sc(nh, eff_n),
                false,
                &mut *note_ctx,
            )?;
            shared.todo_hwnd = create_widget_window(
                w!("OxideWallTodoWidget"),
                cfg.todo.x,
                cfg.todo.y,
                sc(tw, eff_t),
                sc(th, eff_t),
                false,
                &mut *todo_ctx,
            )?;
            shared.pomo_hwnd = create_widget_window(
                w!("OxideWallPomodoroWidget"),
                cfg.pomodoro.x,
                cfg.pomodoro.y,
                sc(pw, eff_p),
                sc(ph, eff_p),
                false,
                &mut *pomo_ctx,
            )?;
            shared.network_hwnd = create_widget_window(
                w!("OxideWallNetworkWidget"),
                cfg.network.x,
                cfg.network.y,
                sc(net_w, eff_net),
                sc(net_h, eff_net),
                click_through,
                &mut *net_ctx,
            )?;
            shared.gpu_hwnd = create_widget_window(
                w!("OxideWallGpuWidget"),
                cfg.gpu.x,
                cfg.gpu.y,
                sc(gpu_w, eff_gpu),
                sc(gpu_h, eff_gpu),
                click_through,
                &mut *gpu_ctx,
            )?;
            shared.dock_hwnd = create_widget_window(
                w!("OxideWallDockWidget"),
                cfg.dock.x,
                cfg.dock.y,
                sc(dock_w, eff_dock),
                sc(dock_h, eff_dock),
                false,
                &mut *dock_ctx,
            )?;
            DragAcceptFiles(shared.dock_hwnd, true);
            let _ = ChangeWindowMessageFilterEx(shared.dock_hwnd, WM_DROPFILES, MSGFLT_ALLOW, None);
            let _ = ChangeWindowMessageFilterEx(shared.dock_hwnd, 0x0049, MSGFLT_ALLOW, None);
            shared.photo_hwnd = create_widget_window(
                w!("OxideWallPhotoWidget"),
                cfg.photo.x,
                cfg.photo.y,
                sc(ph_w, eff_ph),
                sc(ph_h, eff_ph),
                click_through,
                &mut *photo_ctx,
            )?;

            let pad = sc(12, eff_d);
            let note_edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WINDOW_STYLE(
                    WS_CHILD.0 | WS_BORDER.0 | ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN,
                ),
                pad,
                sc(52, eff_d),
                sc(dw, eff_d) - pad * 2,
                sc(dh, eff_d) - sc(80, eff_d),
                shared.desk_hwnd,
                HMENU(EDIT_NOTE_ID as *mut _),
                hinstance,
                None,
            )
            .unwrap_or_default();
            shared.note_edit = note_edit;

            let todo_edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_BORDER.0 | ES_AUTOHSCROLL),
                pad,
                sc(dh, eff_d) - sc(38, eff_d),
                sc(dw, eff_d) - pad * 2 - sc(36, eff_d),
                sc(26, eff_d),
                shared.desk_hwnd,
                HMENU(EDIT_TODO_ID as *mut _),
                hinstance,
                None,
            )
            .unwrap_or_default();
            shared.todo_edit = todo_edit;
            subclass_todo_edit(shared.todo_edit);

            let n_pad = sc(12, eff_n);
            shared.standalone_note_edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WINDOW_STYLE(
                    WS_CHILD.0 | WS_BORDER.0 | ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN,
                ),
                n_pad,
                sc(32, eff_n),
                sc(nw, eff_n) - n_pad * 2,
                sc(nh, eff_n) - sc(56, eff_n),
                shared.note_hwnd,
                HMENU(EDIT_STANDALONE_NOTE_ID as *mut _),
                hinstance,
                None,
            )
            .unwrap_or_default();

            let t_pad = sc(12, eff_t);
            shared.standalone_todo_edit = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_BORDER.0 | ES_AUTOHSCROLL),
                t_pad,
                sc(th, eff_t) - sc(38, eff_t),
                sc(tw, eff_t) - t_pad * 2 - sc(36, eff_t),
                sc(26, eff_t),
                shared.todo_hwnd,
                HMENU(EDIT_STANDALONE_TODO_ID as *mut _),
                hinstance,
                None,
            )
            .unwrap_or_default();
            subclass_todo_edit(shared.standalone_todo_edit);

            let mut mgr = Self {
                shared,
                ctxs: vec![
                    clock_ctx, sysmon_ctx, media_ctx, vis_ctx, desk_ctx, note_ctx, todo_ctx,
                    pomo_ctx, net_ctx, gpu_ctx, dock_ctx, photo_ctx,
                ],
            };
            mgr.apply_config(cfg);
            Ok(mgr)
        }
    }

    pub fn any_enabled(&self) -> bool {
        self.shared.cfg.clock.enabled
            || self.shared.cfg.sysmon.enabled
            || self.shared.cfg.media.enabled
            || self.shared.cfg.visualizer.enabled
            || self.shared.cfg.desk.enabled
            || self.shared.cfg.note.enabled
            || self.shared.cfg.todo.enabled
            || self.shared.cfg.pomodoro.enabled
            || self.shared.cfg.network.enabled
            || self.shared.cfg.gpu.enabled
            || self.shared.cfg.dock.enabled
            || self.shared.cfg.photo.enabled
    }

    pub fn media_enabled(&self) -> bool {
        self.shared.cfg.media.enabled
    }

    pub fn media_wants_thumbnail(&self) -> bool {
        self.shared.cfg.media_show_thumbnail
    }

    pub fn visualizer_enabled(&self) -> bool {
        self.shared.cfg.visualizer.enabled
    }

    pub fn update_spectrum(&mut self, spec: AudioSpectrum) {
        self.shared.spectrum = spec;
        if self.shared.cfg.visualizer.enabled {
            self.shared.render_layered(WidgetKind::Visualizer, None);
        }
    }

    pub fn update_media(&mut self, snap: MediaSnapshot) {
        if self.shared.media == snap {
            return;
        }
        self.shared.media = snap;
        if self.shared.cfg.media.enabled {
            self.shared.render_layered(WidgetKind::Media, None);
        }
    }

    pub fn take_dirty_config(&mut self) -> Option<WidgetsConfig> {
        if self.shared.dirty_config {
            self.shared.dirty_config = false;
            Some(self.shared.cfg.clone())
        } else {
            None
        }
    }

    pub fn apply_config(&mut self, cfg: &WidgetsConfig) {
        let prev_focus = self.shared.cfg.pomodoro_minutes;
        let prev_break = self.shared.cfg.break_minutes;
        self.shared.cfg = cfg.clone();
        self.shared.refresh_desk_resources();

        if !self.shared.pomo.running
            && (prev_focus != cfg.pomodoro_minutes || prev_break != cfg.break_minutes)
        {
            self.shared.pomo.remaining_secs = (if self.shared.pomo.is_break {
                cfg.break_minutes
            } else {
                cfg.pomodoro_minutes
            }
            .max(1))
                * 60;
        }

        let eff_d = self.shared.eff_scale_for(WidgetKind::Desk);
        let desk_opacity = cfg.effective_opacity(&cfg.desk);
        let click_through = !cfg.edit_mode;

        // Update UpdateLayeredWindow widgets
        for kind in [
            WidgetKind::Clock,
            WidgetKind::SysMon,
            WidgetKind::Media,
            WidgetKind::Visualizer,
            WidgetKind::Pomodoro,
            WidgetKind::Network,
            WidgetKind::Gpu,
            WidgetKind::Dock,
            WidgetKind::Photo,
        ] {
            let hwnd = self.shared.hwnd_for(kind);
            if hwnd.is_invalid() {
                continue;
            }
            let place = self.shared.placement_for(kind).clone();
            let ct = if matches!(kind, WidgetKind::Media | WidgetKind::Pomodoro | WidgetKind::Dock) {
                false
            } else {
                click_through
            };
            unsafe {
                let mut ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                if ct {
                    ex |= WS_EX_TRANSPARENT.0;
                } else {
                    ex &= !WS_EX_TRANSPARENT.0;
                }
                let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, ex as i32);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
            if place.enabled {
                self.shared
                    .render_layered(kind, Some(POINT { x: place.x, y: place.y }));
            }
            unsafe {
                let _ = ShowWindow(
                    hwnd,
                    if place.enabled {
                        SW_SHOWNOACTIVATE
                    } else {
                        SW_HIDE
                    },
                );
                let _ = SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
        }

        // Update Desk widget (uses SetLayeredWindowAttributes so child EDIT controls render natively)
        let desk_hwnd = self.shared.desk_hwnd;
        if !desk_hwnd.is_invalid() {
            let desk_style = self.shared.style_for(WidgetKind::Desk);
            let (bw, bh) = base_size(WidgetKind::Desk, desk_style);
            let dw = sc(bw, eff_d);
            let dh = sc(bh, eff_d);
            unsafe {
                let _ = SetLayeredWindowAttributes(desk_hwnd, COLORREF(0), desk_opacity, LWA_ALPHA);
                apply_desk_region(desk_hwnd, dw, dh, desk_style, eff_d);
                let _ = MoveWindow(desk_hwnd, cfg.desk.x, cfg.desk.y, dw, dh, false);
                let _ = SetWindowPos(
                    desk_hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
                let _ = ShowWindow(
                    desk_hwnd,
                    if cfg.desk.enabled {
                        SW_SHOWNOACTIVATE
                    } else {
                        SW_HIDE
                    },
                );
                let _ = InvalidateRect(desk_hwnd, None, false);
            }
            self.shared.sync_desk_controls();
        }

        // Update standalone Note & To-Do GDI widgets
        for kind in [WidgetKind::Note, WidgetKind::Todo] {
            let hwnd = self.shared.hwnd_for(kind);
            if hwnd.is_invalid() {
                continue;
            }
            let place = self.shared.placement_for(kind).clone();
            let style = self.shared.style_for(kind);
            let eff = self.shared.eff_scale_for(kind);
            let opacity = cfg.effective_opacity(&place);
            let (bw, bh) = base_size(kind, style);
            let ww = sc(bw, eff);
            let wh = sc(bh, eff);
            unsafe {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), opacity, LWA_ALPHA);
                apply_desk_region(hwnd, ww, wh, style, eff);
                let _ = MoveWindow(hwnd, place.x, place.y, ww, wh, false);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
                let _ = ShowWindow(
                    hwnd,
                    if place.enabled {
                        SW_SHOWNOACTIVATE
                    } else {
                        SW_HIDE
                    },
                );
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
        self.shared.sync_note_controls();
        self.shared.sync_todo_controls();
    }

    pub fn tick(&mut self, repaint_stats: bool) {
        let pomo_changed = self.shared.tick_pomodoro();
        if !repaint_stats && !pomo_changed {
            return;
        }
        if repaint_stats && self.shared.cfg.clock.enabled {
            self.shared.render_layered(WidgetKind::Clock, None);
        }
        if repaint_stats && self.shared.cfg.sysmon.enabled {
            self.shared.sample_system_stats();
            self.shared.render_layered(WidgetKind::SysMon, None);
        }
        if repaint_stats && self.shared.cfg.network.enabled {
            self.shared.net.sample();
            self.shared.render_layered(WidgetKind::Network, None);
        }
        if repaint_stats && self.shared.cfg.gpu.enabled {
            self.shared.gpu.sample();
            self.shared.render_layered(WidgetKind::Gpu, None);
        }
        if self.shared.cfg.pomodoro.enabled && (pomo_changed || repaint_stats) {
            self.shared.render_layered(WidgetKind::Pomodoro, None);
        }
        if self.shared.cfg.desk.enabled
            && (pomo_changed || repaint_stats)
            && self.shared.cfg.desk_tab == 2
        {
            unsafe {
                let _ = InvalidateRect(self.shared.desk_hwnd, None, false);
            }
        }
    }

    pub fn save_into(&mut self, config: &mut Config) -> bool {
        if let Some(w) = self.take_dirty_config() {
            config.widgets = w;
            true
        } else {
            false
        }
    }
}

impl Drop for WidgetManager {
    fn drop(&mut self) {
        unsafe {
            for hwnd in [
                self.shared.clock_hwnd,
                self.shared.sysmon_hwnd,
                self.shared.media_hwnd,
                self.shared.visualizer_hwnd,
                self.shared.desk_hwnd,
                self.shared.note_hwnd,
                self.shared.todo_hwnd,
                self.shared.pomo_hwnd,
                self.shared.network_hwnd,
                self.shared.gpu_hwnd,
                self.shared.dock_hwnd,
                self.shared.photo_hwnd,
            ] {
                if !hwnd.is_invalid() {
                    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
            }
            for slot in &mut self.shared.font_slots {
                if let Some(s) = slot.take() {
                    delete_fonts(&s.fonts);
                }
            }
            let _ = DeleteObject(HGDIOBJ(self.shared.desk_brush.0));
            let _ = DeleteObject(HGDIOBJ(self.shared.note_brush.0));
            let _ = DeleteObject(HGDIOBJ(self.shared.todo_brush.0));
            if !self.shared.scratch_dc.is_invalid() {
                let _ = DeleteDC(self.shared.scratch_dc);
            }
        }
        self.ctxs.clear();
    }
}

fn hsv_to_rgb(h_deg: f32, s: f32, v: f32) -> Rgb {
    let h = h_deg.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Rgb::new(
        ((r + m) * 255.0).clamp(0.0, 255.0).round() as u8,
        ((g + m) * 255.0).clamp(0.0, 255.0).round() as u8,
        ((b + m) * 255.0).clamp(0.0, 255.0).round() as u8,
    )
}

fn vis_color(pal: &Palette, colors: VisualizerColors, t: f32, level: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let lv = level.clamp(0.0, 1.0);
    match colors {
        VisualizerColors::Skin => {
            if pal.robik || pal.sakura {
                pal.accent3.mix(pal.accent2, t).mix(pal.accent, lv * 0.25)
            } else {
                pal.accent.mix(pal.accent2, t)
            }
        }
        VisualizerColors::Rainbow => hsv_to_rgb(t * 300.0 + lv * 18.0, 0.86, 0.90 + 0.10 * lv),
        VisualizerColors::Sunset => {
            let violet = Rgb::new(138, 62, 224);
            let coral = Rgb::new(255, 92, 108);
            let gold = Rgb::new(255, 206, 92);
            if t < 0.5 {
                violet.mix(coral, t * 2.0)
            } else {
                coral.mix(gold, (t - 0.5) * 2.0)
            }
        }
        VisualizerColors::Aurora => {
            let emerald = Rgb::new(34, 226, 152);
            let cyan = Rgb::new(56, 200, 255);
            let indigo = Rgb::new(148, 112, 255);
            if t < 0.5 {
                emerald.mix(cyan, t * 2.0)
            } else {
                cyan.mix(indigo, (t - 0.5) * 2.0)
            }
        }
    }
}

fn paint_visualizer_contents(
    cv: &mut RgbaCanvas,
    pal: &Palette,
    style: WidgetStyle,
    mode: VisualizerMode,
    colors: VisualizerColors,
    spec: &AudioSpectrum,
    scale: f32,
    edit_mode: bool,
    header_font: Option<(HDC, HFONT)>,
) {
    let w = cv.w;
    let h = cv.h;
    let show_header = !pal.frameless || edit_mode;
    let draw_header = |cv: &mut RgbaCanvas, side_pad: i32| {
        if show_header {
            if let Some((sdc, badge_font)) = header_font {
                let tag = if edit_mode {
                    "VISUALIZER · DRAG"
                } else {
                    match style {
                        WidgetStyle::Cyber => "AUDIO // SPECTRUM",
                        WidgetStyle::Retro => "[ SPEC.24 ]",
                        WidgetStyle::Robik => "AUDIO PULSE",
                        WidgetStyle::Neon => "SPECTRUM",
                        WidgetStyle::Sakura => "波形  //  SPECTRUM",
                        WidgetStyle::Manga => "SOUND!!",
                        WidgetStyle::Mecha => "EQ // SIGNAL",
                        WidgetStyle::Ghibli => "RESONANCE",
                        WidgetStyle::Vapor => "WAVEFORM",
                        WidgetStyle::Summer => "COAST // WAVE",
                        WidgetStyle::Minecraft => "NOTE BLOCK",
                        WidgetStyle::Y2K => "SYNTH // Y2K",
                        WidgetStyle::Pop => "BEAT!!",
                        WidgetStyle::LoFi => "LO-FI // EQ",
                        WidgetStyle::Nordic => "AUDIO",
                        _ => "AUDIO",
                    }
                };
                unsafe {
                    cv.draw_alpha_text(
                        sdc,
                        badge_font,
                        tag,
                        mk_rect(side_pad, sc(6, scale), w - side_pad, sc(22, scale)),
                        if edit_mode || pal.chamfer || pal.neon || pal.robik {
                            pal.accent
                        } else {
                            pal.text_muted
                        },
                        240,
                        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                        if pal.mond { sc(2, scale) } else { 0 },
                        pal.frameless,
                    );
                }
            }
        }
    };

    match mode {
        VisualizerMode::Bars => {
            let top_pad = if show_header { sc(26, scale) } else { sc(10, scale) };
            let bot_pad = sc(12, scale);
            let side_pad = sc(14, scale);
            let avail_w = (w - side_pad * 2).max(24);
            let avail_h = (h - top_pad - bot_pad).max(16);
            let base_y = top_pad + avail_h;
            draw_header(cv, side_pad);

            let gap = sc(3, scale).max(2);
            let bar_w = ((avail_w - gap * (NUM_SPECTRUM_BARS as i32 - 1)) / NUM_SPECTRUM_BARS as i32)
                .max(3);
            let used_w = bar_w * NUM_SPECTRUM_BARS as i32 + gap * (NUM_SPECTRUM_BARS as i32 - 1);
            let start_x = (w - used_w) / 2;

            let active_alpha = if spec.active_audio { 248u8 } else { 150u8 };
            for i in 0..NUM_SPECTRUM_BARS {
                let bx = start_x + i as i32 * (bar_w + gap);
                let frac = spec.bars[i].clamp(0.0, 1.0);
                let peak_frac = spec.peaks[i].clamp(0.0, 1.0);
                let bh = (avail_h as f32 * frac).round() as i32;
                let t_x = i as f32 / (NUM_SPECTRUM_BARS - 1) as f32;
                let top_col = vis_color(pal, colors, t_x, frac);
                let bot_col = if colors == VisualizerColors::Skin {
                    pal.accent
                } else {
                    vis_color(pal, colors, (t_x * 0.92).max(0.0), 0.1)
                };

                if pal.manga && colors == VisualizerColors::Skin {
                    let bar_h = bh.max(sc(4, scale));
                    let fill_c = if i % 3 == 0 { pal.accent } else { Rgb::new(22, 22, 26) };
                    cv.fill_rect(bx, base_y - bar_h, bx + bar_w, base_y, fill_c, active_alpha);
                    cv.stroke_rounded_rect(bx, base_y - bar_h, bx + bar_w, base_y, 0.0, 1.1, Rgb::new(14, 14, 18), Rgb::new(14, 14, 18), 255);
                } else if pal.segmented {
                    let seg_h = sc(4, scale).max(3);
                    let seg_gap = sc(2, scale).max(1);
                    let max_segs = (avail_h / (seg_h + seg_gap)).max(1);
                    let lit = (frac * max_segs as f32).round() as i32;
                    for sg in 0..max_segs {
                        let sy1 = base_y - sg * (seg_h + seg_gap);
                        let sy0 = sy1 - seg_h;
                        if sg < lit {
                            let sg_t = sg as f32 / max_segs as f32;
                            let sc_col = if colors == VisualizerColors::Skin {
                                pal.accent.mix(pal.accent2, sg_t)
                            } else {
                                vis_color(pal, colors, t_x, sg_t)
                            };
                            cv.fill_rect(bx, sy0, bx + bar_w, sy1, sc_col, active_alpha);
                        } else {
                            cv.fill_rect(bx, sy0, bx + bar_w, sy1, pal.track, 65);
                        }
                    }
                } else {
                    cv.fill_rounded_rect(bx, base_y - 2, bx + bar_w, base_y, 1.0, pal.track, 130);
                    if bh > 2 {
                        cv.fill_rounded_rect_grad(
                            bx,
                            base_y - bh,
                            bx + bar_w,
                            base_y,
                            (bar_w as f32 * 0.38).min(4.0),
                            top_col,
                            bot_col,
                            active_alpha,
                            false,
                        );
                    }
                }

                if peak_frac > 0.04 {
                    let py = base_y - (avail_h as f32 * peak_frac).round() as i32;
                    cv.fill_rect(bx, (py - 2).max(top_pad), bx + bar_w, py.max(top_pad + 2), pal.text, 232);
                }
            }
        }
        VisualizerMode::Mirror => {
            let top_pad = if show_header { sc(26, scale) } else { sc(10, scale) };
            let bot_pad = sc(12, scale);
            let side_pad = sc(14, scale);
            let avail_w = (w - side_pad * 2).max(24);
            let avail_h = (h - top_pad - bot_pad).max(16);
            let mid_y = top_pad + avail_h / 2;
            draw_header(cv, side_pad);

            let gap = sc(3, scale).max(2);
            let bar_w = ((avail_w - gap * (NUM_SPECTRUM_BARS as i32 - 1)) / NUM_SPECTRUM_BARS as i32)
                .max(3);
            let used_w = bar_w * NUM_SPECTRUM_BARS as i32 + gap * (NUM_SPECTRUM_BARS as i32 - 1);
            let start_x = (w - used_w) / 2;
            let active_alpha = if spec.active_audio { 244u8 } else { 145u8 };

            cv.fill_rect(start_x, mid_y, start_x + used_w, mid_y + 1, vis_color(pal, colors, 0.5, 0.5), if spec.active_audio { 155 } else { 90 });
            for i in 0..NUM_SPECTRUM_BARS {
                let bx = start_x + i as i32 * (bar_w + gap);
                let frac = spec.bars[i].clamp(0.0, 1.0);
                let peak = spec.peaks[i].clamp(0.0, 1.0);
                let t_x = i as f32 / (NUM_SPECTRUM_BARS - 1) as f32;
                let half_bh = ((avail_h as f32 * 0.48) * frac).round() as i32;
                let half_draw = half_bh.max(sc(2, scale));
                let col_hi = vis_color(pal, colors, t_x, frac);
                let col_lo = col_hi.mix(pal.text, 0.16);
                let rad = (bar_w as f32 * 0.4).min(3.5);
                cv.fill_rounded_rect_grad(
                    bx,
                    mid_y - half_draw,
                    bx + bar_w,
                    mid_y,
                    rad,
                    col_hi,
                    col_lo,
                    active_alpha,
                    false,
                );
                cv.fill_rounded_rect_grad(
                    bx,
                    mid_y,
                    bx + bar_w,
                    mid_y + half_draw,
                    rad,
                    col_lo,
                    col_hi,
                    (active_alpha as f32 * 0.82) as u8,
                    false,
                );
                if peak > 0.08 {
                    let ph = ((avail_h as f32 * 0.48) * peak).round() as i32;
                    let pt = (mid_y - ph).max(top_pad);
                    let pb = (mid_y + ph).min(top_pad + avail_h);
                    cv.fill_rect(bx, pt, bx + bar_w, pt + 2, pal.text, 210);
                    cv.fill_rect(bx, pb - 2, bx + bar_w, pb, pal.text, 155);
                }
            }
        }
        VisualizerMode::Wave => {
            let top_pad = if show_header { sc(26, scale) } else { sc(10, scale) };
            let bot_pad = sc(12, scale);
            let side_pad = sc(14, scale);
            let avail_w = (w - side_pad * 2).max(24) as f32;
            let avail_h = (h - top_pad - bot_pad).max(16) as f32;
            let mid_y = top_pad as f32 + avail_h * 0.5;
            let amp = avail_h * 0.44;
            draw_header(cv, side_pad);

            let line_a = if spec.active_audio { 248u8 } else { 150u8 };
            cv.fill_rect(side_pad, mid_y.round() as i32, w - side_pad, mid_y.round() as i32 + 1, pal.track, 95);

            let mut pts = [(0.0f32, 0.0f32); NUM_SPECTRUM_BARS];
            for i in 0..NUM_SPECTRUM_BARS {
                let t = i as f32 / (NUM_SPECTRUM_BARS - 1) as f32;
                let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
                // Blend actual oscilloscope waveform with spectrum envelope so steady chords still look alive.
                let env_y = sign * spec.bars[i].clamp(0.0, 1.0) * 0.55;
                let wave_y = spec.wave[i].clamp(-1.0, 1.0) * 0.85;
                let y_off = (wave_y * 0.62 + env_y * 0.62).clamp(-1.0, 1.0) * amp;
                pts[i] = (side_pad as f32 + t * avail_w, mid_y + y_off);
            }

            // Soft filled ribbon under upper spectrum + smooth connected glow wave
            let ribbon_steps = (w - side_pad * 2).max(24);
            for sx in 0..ribbon_steps {
                let t = sx as f32 / (ribbon_steps - 1) as f32;
                let pos = t * (NUM_SPECTRUM_BARS - 1) as f32;
                let i0 = (pos.floor() as usize).min(NUM_SPECTRUM_BARS - 1);
                let i1 = (i0 + 1).min(NUM_SPECTRUM_BARS - 1);
                let frac = pos - i0 as f32;
                let y = pts[i0].1 * (1.0 - frac) + pts[i1].1 * frac;
                let px = side_pad + sx;
                let y_top = y.min(mid_y).round() as i32;
                let y_bot = y.max(mid_y).round() as i32;
                if y_bot > y_top {
                    let c = vis_color(pal, colors, t, ((y - mid_y).abs() / amp).clamp(0.0, 1.0));
                    cv.fill_rect(px, y_top, px + 1, y_bot, c, if spec.active_audio { 72 } else { 32 });
                }
            }

            for i in 0..NUM_SPECTRUM_BARS - 1 {
                let t = (i as f32 + 0.5) / (NUM_SPECTRUM_BARS - 1) as f32;
                let c = vis_color(pal, colors, t, spec.bars[i].max(spec.bars[i + 1]));
                cv.draw_aa_capsule(pts[i].0, pts[i].1, pts[i + 1].0, pts[i + 1].1, (3.2 * scale).max(2.4), c, if spec.active_audio { 72 } else { 30 });
                cv.draw_aa_capsule(pts[i].0, pts[i].1, pts[i + 1].0, pts[i + 1].1, (1.7 * scale).max(1.4), c, line_a);
            }
            for i in 0..NUM_SPECTRUM_BARS {
                if spec.peaks[i] > 0.25 {
                    cv.draw_aa_circle_fill(pts[i].0, pts[i].1, (2.2 * scale).max(1.8), pal.text, 210);
                }
            }
        }
        VisualizerMode::Dots => {
            let top_pad = if show_header { sc(26, scale) } else { sc(10, scale) };
            let bot_pad = sc(12, scale);
            let side_pad = sc(14, scale);
            let avail_w = (w - side_pad * 2).max(24);
            let avail_h = (h - top_pad - bot_pad).max(16);
            draw_header(cv, side_pad);

            let cols = NUM_SPECTRUM_BARS as i32;
            let gap_x = sc(3, scale).max(2);
            let col_w = ((avail_w - gap_x * (cols - 1)) / cols).max(4);
            let used_w = col_w * cols + gap_x * (cols - 1);
            let start_x = (w - used_w) / 2;

            let dot_sz = col_w.min(sc(7, scale).max(4));
            let gap_y = sc(3, scale).max(2);
            let rows = ((avail_h + gap_y) / (dot_sz + gap_y)).clamp(4, 10);
            let used_h = rows * dot_sz + (rows - 1) * gap_y;
            let base_y = top_pad + (avail_h + used_h) / 2;
            let active_alpha = if spec.active_audio { 250u8 } else { 155u8 };

            for i in 0..NUM_SPECTRUM_BARS {
                let cx = start_x + i as i32 * (col_w + gap_x) + col_w / 2;
                let frac = spec.bars[i].clamp(0.0, 1.0);
                let peak = spec.peaks[i].clamp(0.0, 1.0);
                let lit = (frac * rows as f32).round() as i32;
                let peak_row = if peak > 0.05 {
                    ((peak * rows as f32).ceil() as i32 - 1).clamp(0, rows - 1)
                } else {
                    -1
                };
                let t_x = i as f32 / (NUM_SPECTRUM_BARS - 1) as f32;
                let r = (dot_sz as f32 * 0.45).max(1.8);
                for row in 0..rows {
                    let cy = base_y - row * (dot_sz + gap_y) - dot_sz / 2;
                    if row < lit {
                        let c = vis_color(pal, colors, t_x, row as f32 / (rows - 1).max(1) as f32);
                        cv.draw_aa_circle_fill(cx as f32, cy as f32, r, c, active_alpha);
                    } else if row == peak_row {
                        cv.draw_aa_circle_fill(cx as f32, cy as f32, r * 0.85, pal.text, 230);
                    } else {
                        cv.draw_aa_circle_fill(cx as f32, cy as f32, r * 0.72, pal.track, 72);
                    }
                }
            }
        }
        VisualizerMode::Ring => {
            let cx = w as f32 * 0.5;
            let cy = h as f32 * 0.5;
            let min_dim = w.min(h) as f32;
            let r_in = min_dim * 0.24 + spec.energy * min_dim * 0.025;
            let r_max = min_dim * 0.21;
            let ring_d = (r_in * 2.0).round() as i32;
            let thick = (2.4 * scale).max(2.0);
            let ring_col = vis_color(pal, colors, 0.25, spec.energy);
            cv.draw_aa_ring(
                w / 2,
                h / 2,
                ring_d,
                thick,
                1.0,
                pal.track,
                if pal.frameless { 120 } else { 210 },
                ring_col.mix(pal.track, 0.42),
                pal.segmented,
            );
            let ray_r = (2.4 * scale).max(1.9);
            for i in 0..NUM_SPECTRUM_BARS {
                let ang = (i as f32 / NUM_SPECTRUM_BARS as f32) * std::f32::consts::TAU
                    - std::f32::consts::FRAC_PI_2;
                let ca = ang.cos();
                let sa = ang.sin();
                let val = spec.bars[i].clamp(0.0, 1.0);
                let len = (r_max * val).max(sc(3, scale) as f32);
                let x0 = cx + ca * (r_in + 3.0);
                let y0 = cy + sa * (r_in + 3.0);
                let x1 = cx + ca * (r_in + 3.0 + len);
                let y1 = cy + sa * (r_in + 3.0 + len);
                let col = vis_color(pal, colors, i as f32 / NUM_SPECTRUM_BARS as f32, val);
                cv.draw_aa_capsule(x0, y0, x1, y1, ray_r, col, if val > 0.02 { 250 } else { 115 });

                let peak = spec.peaks[i].clamp(0.0, 1.0);
                if peak > 0.06 {
                    let px = cx + ca * (r_in + 6.0 + r_max * peak);
                    let py = cy + sa * (r_in + 6.0 + r_max * peak);
                    cv.draw_aa_capsule(px, py, px, py, (1.5 * scale).max(1.2), pal.text, 235);
                }
            }
            if edit_mode {
                if let Some((sdc, badge_font)) = header_font {
                    unsafe {
                        cv.draw_alpha_text(
                            sdc,
                            badge_font,
                            "DRAG",
                            mk_rect(0, h / 2 - sc(8, scale), w, h / 2 + sc(8, scale)),
                            Rgb::new(232, 106, 31),
                            255,
                            DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                            0,
                            false,
                        );
                    }
                }
            }
        }
        VisualizerMode::Orb => {
            let cx = w as f32 * 0.5;
            let cy = h as f32 * 0.5;
            let min_dim = w.min(h) as f32;
            let energy = spec.energy.clamp(0.0, 1.0);
            let core_r = min_dim * (0.14 + energy * 0.06);
            let halo1_col = vis_color(pal, colors, 0.15, energy);
            let halo2_col = vis_color(pal, colors, 0.72, energy);

            // Outer breathing aura layers
            cv.draw_aa_circle_fill(cx, cy, core_r * 2.15, halo2_col, (26.0 + energy * 40.0) as u8);
            cv.draw_aa_circle_fill(cx, cy, core_r * 1.55, halo1_col, (48.0 + energy * 55.0) as u8);
            cv.draw_aa_circle_stroke(cx, cy, core_r * 1.65, 1.2 * scale, halo2_col, (80.0 + energy * 95.0) as u8);

            // Radial frequency petals radiating symmetrically around the orb
            let petals = NUM_SPECTRUM_BARS;
            for i in 0..petals {
                let ang = (i as f32 / petals as f32) * std::f32::consts::TAU
                    - std::f32::consts::FRAC_PI_2;
                let ca = ang.cos();
                let sa = ang.sin();
                let val = spec.bars[i].clamp(0.0, 1.0);
                let col = vis_color(pal, colors, i as f32 / petals as f32, val);
                let r0 = core_r * 1.06;
                let r1 = r0 + (min_dim * 0.24) * val + sc(2, scale) as f32;
                cv.draw_aa_capsule(cx + ca * r0, cy + sa * r0, cx + ca * r1, cy + sa * r1, (2.8 * scale).max(2.0), col, if val > 0.03 { 235 } else { 95 });
                let peak = spec.peaks[i].clamp(0.0, 1.0);
                if peak > 0.09 {
                    let rp = r0 + (min_dim * 0.24) * peak + sc(5, scale) as f32;
                    cv.draw_aa_circle_fill(cx + ca * rp, cy + sa * rp, (1.6 * scale).max(1.2), pal.text, 225);
                }
            }

            // Luminous inner nucleus
            cv.draw_aa_circle_fill(cx, cy, core_r, halo1_col.mix(pal.text, 0.22), 240);
            cv.draw_aa_circle_fill(cx, cy, core_r * 0.62, pal.text, (165.0 + energy * 75.0).min(245.0) as u8);

            if edit_mode {
                if let Some((sdc, badge_font)) = header_font {
                    unsafe {
                        cv.draw_alpha_text(
                            sdc,
                            badge_font,
                            "DRAG",
                            mk_rect(0, h / 2 - sc(8, scale), w, h / 2 + sc(8, scale)),
                            Rgb::new(232, 106, 31),
                            255,
                            DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0,
                            0,
                            false,
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visualizer_canvas_renders_all_modes_and_colors() {
        let mut spec = AudioSpectrum::default();
        for i in 0..NUM_SPECTRUM_BARS {
            spec.bars[i] = ((i as f32 * 0.45).sin().abs() * 0.85).max(0.12);
            spec.peaks[i] = (spec.bars[i] + 0.1).min(1.0);
            spec.wave[i] = (i as f32 * 0.55).sin() * 0.8;
        }
        spec.energy = 0.65;
        spec.active_audio = true;

        for &mode in VisualizerMode::ALL {
            for &colors in VisualizerColors::ALL {
                let (bw, bh) = base_size_for(WidgetKind::Visualizer, WidgetStyle::Cyber, mode);
                let mut cv = RgbaCanvas::new(bw, bh);
                let pal = palette_for(WidgetStyle::Cyber, None);
                paint_visualizer_contents(
                    &mut cv,
                    &pal,
                    WidgetStyle::Cyber,
                    mode,
                    colors,
                    &spec,
                    1.0,
                    false,
                    None,
                );
                let non_zero = cv.data.chunks_exact(4).filter(|p| p[3] > 20).count();
                assert!(
                    non_zero > 200,
                    "expected non-empty pixels for {mode:?}/{colors:?}, got {non_zero}"
                );
            }
        }
    }

    #[test]
    fn drive_formatting_and_sampling_work() {
        assert_eq!(format_drive_size(387.0, 484.9), "387/485G");
        assert_eq!(format_drive_size(1200.0, 2048.0), "1.2/2.0T");
        assert_eq!(format_gb_short(97.9), "98G");
        assert_eq!(format_gb_short(1536.0), "1.5T");
        assert_eq!(format_ascii_bar(50, 10), "[#####.....]");
        let drives = sample_fixed_drives();
        assert!(!drives.is_empty(), "expected at least one fixed drive");
        assert!(drives.iter().any(|d| d.total_gb > 1.0));
    }

    #[test]
    fn all_eighteen_skins_use_distinct_font_and_size_identity() {
        let mut faces = std::collections::HashSet::new();
        let mut sizes = std::collections::HashSet::new();
        for &s in WidgetStyle::ALL {
            faces.insert(font_face_for(s));
            sizes.insert(base_size(WidgetKind::Clock, s));
        }
        assert_eq!(WidgetStyle::ALL.len(), 18, "expected 18 skins");
        assert_eq!(faces.len(), 18, "expected 18 distinct display font faces");
        assert_eq!(sizes.len(), 18, "expected 18 distinct clock base sizes");
    }

    #[test]
    fn khmer_digit_conversion_and_detection() {
        assert_eq!(to_khmer_digits("0123456789"), "០១២៣៤៥៦៧៨៩");
        assert_eq!(to_khmer_digits("13:05 · 48%"), "១៣:០៥ · ៤៨%");
        assert_eq!(fmt_num("42%".to_string(), false), "42%");
        assert_eq!(fmt_num("42%".to_string(), true), "៤២%");
        assert!(contains_khmer("ថ្ងៃចន្ទ"));
        assert!(contains_khmer("១២:៣៤"));
        assert!(!contains_khmer("MONDAY 12:34"));
        assert!(is_khmer_face("Leelawadee UI"));
        assert!(is_khmer_face("MoolBoran"));
        assert!(!is_khmer_face("Bahnschrift"));
        assert_eq!(short_day("ថ្ងៃចន្ទ", true), "ថ្ងៃចន្ទ");
        assert_eq!(short_day("MONDAY", false), "MON");
    }

    #[test]
    fn dock_horizontal_and_vertical_sizes() {
        let (hw, hh) = preview_size_for_dock(10, WidgetStyle::Obsidian, VisualizerMode::Bars, 4, DockOrientation::Horizontal);
        let (vw, vh) = preview_size_for_dock(10, WidgetStyle::Obsidian, VisualizerMode::Bars, 4, DockOrientation::Vertical);
        assert!(hw > hh, "horizontal dock should be wider than tall: {hw}x{hh}");
        assert!(vh > vw, "vertical dock should be taller than wide: {vw}x{vh}");

        let (ehw, ehh) = preview_size_for_dock(10, WidgetStyle::Obsidian, VisualizerMode::Bars, 0, DockOrientation::Horizontal);
        let (evw, evh) = preview_size_for_dock(10, WidgetStyle::Obsidian, VisualizerMode::Bars, 0, DockOrientation::Vertical);
        assert!(ehw > ehh);
        assert!(evh > evw);
    }
}
