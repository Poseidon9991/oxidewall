use std::sync::Once;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, EndPaint, FillRect, InvalidateRect, RedrawWindow, HBRUSH, HDC,
    PAINTSTRUCT, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows, FindWindowExW, FindWindowW,
    GetWindowLongPtrW, GetWindowLongW, RegisterClassExW, SendMessageTimeoutW,
    SetLayeredWindowAttributes, SetParent, SetWindowLongPtrW, SetWindowLongW, SetWindowPos,
    GWLP_USERDATA, GWL_EXSTYLE, GWL_STYLE, LWA_ALPHA, SMTO_NORMAL, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ERASEBKGND,
    WM_PAINT, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};

use super::monitor::{get_virtual_screen_origin, virtual_to_parent_rect, MonitorInfo};

const HOST_CLASS_NAME: PCWSTR = w!("OxideWallHostWindow");
const PROGMAN_SPLIT_MSG: u32 = 0x052C;
const FALLBACK_COLOR: COLORREF = COLORREF(0x002F190A); // BGR for #0A192F (dark blue)

static REGISTER_HOST_CLASS: Once = Once::new();

#[derive(Debug, Clone, Copy)]
pub enum DesktopAttachment {
    RaisedDesktop {
        progman: HWND,
        defview: HWND,
        workerw: Option<HWND>,
    },
    ClassicWorkerW {
        progman: HWND,
        workerw: HWND,
    },
}

struct EnumDefViewState {
    container: HWND,
}

unsafe extern "system" fn find_defview_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut EnumDefViewState);
    if let Ok(defview) = FindWindowExW(hwnd, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
    {
        if !defview.is_invalid() {
            state.container = hwnd;
            return BOOL(0);
        }
    }
    BOOL(1)
}

pub fn resolve_desktop_attachment() -> Result<DesktopAttachment, String> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null())
            .map_err(|e| format!("FindWindowW(Progman) failed: {e}"))?;
        if progman.is_invalid() {
            return Err("Progman window not found".to_string());
        }

        // Split Progman/WorkerW hierarchy (safe to invoke repeatedly).
        let _ = SendMessageTimeoutW(
            progman,
            PROGMAN_SPLIT_MSG,
            WPARAM(0xD),
            LPARAM(0x1),
            SMTO_NORMAL,
            1000,
            None,
        );

        let defview_in_progman =
            FindWindowExW(progman, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
                .unwrap_or_default();
        let workerw_in_progman =
            FindWindowExW(progman, HWND::default(), w!("WorkerW"), PCWSTR::null())
                .unwrap_or_default();
        let progman_ex = GetWindowLongW(progman, GWL_EXSTYLE) as u32;
        let has_noredirection = (progman_ex & WS_EX_NOREDIRECTIONBITMAP.0) != 0;

        // Windows 11 24H2+ / 26H2 raised desktop.
        if !defview_in_progman.is_invalid() && (!workerw_in_progman.is_invalid() || has_noredirection)
        {
            return Ok(DesktopAttachment::RaisedDesktop {
                progman,
                defview: defview_in_progman,
                workerw: if workerw_in_progman.is_invalid() {
                    None
                } else {
                    Some(workerw_in_progman)
                },
            });
        }

        // Classic Windows 10 / pre-24H2 Windows 11 path.
        let mut state = EnumDefViewState {
            container: HWND::default(),
        };
        let _ = EnumWindows(
            Some(find_defview_proc),
            LPARAM(&mut state as *mut EnumDefViewState as isize),
        );

        if !state.container.is_invalid() {
            let sibling_workerw = FindWindowExW(
                HWND::default(),
                state.container,
                w!("WorkerW"),
                PCWSTR::null(),
            )
            .unwrap_or_default();
            if !sibling_workerw.is_invalid() {
                return Ok(DesktopAttachment::ClassicWorkerW {
                    progman,
                    workerw: sibling_workerw,
                });
            }
        }

        // Final fallback if SHELLDLL_DefView is directly under Progman without WorkerW.
        if !defview_in_progman.is_invalid() {
            return Ok(DesktopAttachment::RaisedDesktop {
                progman,
                defview: defview_in_progman,
                workerw: None,
            });
        }

        Err("failed to locate desktop WorkerW/SHELLDLL_DefView hierarchy".to_string())
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let has_video = GetWindowLongPtrW(hwnd, GWLP_USERDATA) != 0;
    match msg {
        WM_ERASEBKGND => {
            if has_video {
                return LRESULT(1);
            }
            let hdc = HDC(wparam.0 as *mut _);
            let mut rect = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
            let brush = CreateSolidBrush(FALLBACK_COLOR);
            let _ = FillRect(hdc, &rect, brush);
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(brush);
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !has_video {
                let brush = CreateSolidBrush(FALLBACK_COLOR);
                let _ = FillRect(hdc, &ps.rcPaint, brush);
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(brush);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn ensure_host_class_registered() {
    REGISTER_HOST_CLASS.call_once(|| unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinstance.into(),
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: HOST_CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

pub struct HostWindow {
    pub hwnd: HWND,
    pub has_video: bool,
}

impl HostWindow {
    pub fn create_and_attach(
        monitor: &MonitorInfo,
        attachment: &DesktopAttachment,
    ) -> Result<Self, String> {
        ensure_host_class_registered();

        let (virt_x, virt_y) = get_virtual_screen_origin();
        let (rel_x, rel_y, w, h) = virtual_to_parent_rect(&monitor.rect, virt_x, virt_y);

        unsafe {
            let hinstance = GetModuleHandleW(None).unwrap_or_default();

            let hwnd = match *attachment {
                DesktopAttachment::RaisedDesktop {
                    progman, defview, ..
                } => {
                    let ex_style = WINDOW_EX_STYLE(
                        WS_EX_LAYERED.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0,
                    );
                    let initial_style =
                        WINDOW_STYLE(WS_POPUP.0 | WS_CLIPSIBLINGS.0 | WS_CLIPCHILDREN.0);

                    let hwnd = CreateWindowExW(
                        ex_style,
                        HOST_CLASS_NAME,
                        w!("OxideWallHost"),
                        initial_style,
                        rel_x,
                        rel_y,
                        w,
                        h,
                        HWND::default(),
                        None,
                        hinstance,
                        None,
                    )
                    .map_err(|e| format!("CreateWindowExW failed for monitor {}: {e}", monitor.index))?;

                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);

                    let child_style = (WS_CHILD.0
                        | WS_VISIBLE.0
                        | WS_CLIPSIBLINGS.0
                        | WS_CLIPCHILDREN.0) as i32;
                    let _ = SetWindowLongW(hwnd, GWL_STYLE, child_style);
                    let _ = SetParent(hwnd, progman);
                    let _ = SetWindowPos(
                        hwnd,
                        defview,
                        rel_x,
                        rel_y,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
                    );
                    hwnd
                }
                DesktopAttachment::ClassicWorkerW { workerw, .. } => {
                    let ex_style = WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0);
                    let style = WINDOW_STYLE(
                        WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPSIBLINGS.0 | WS_CLIPCHILDREN.0,
                    );

                    let hwnd = CreateWindowExW(
                        ex_style,
                        HOST_CLASS_NAME,
                        w!("OxideWallHost"),
                        style,
                        rel_x,
                        rel_y,
                        w,
                        h,
                        workerw,
                        None,
                        hinstance,
                        None,
                    )
                    .map_err(|e| format!("CreateWindowExW failed for monitor {}: {e}", monitor.index))?;

                    let _ = SetParent(hwnd, workerw);
                    let _ = SetWindowPos(
                        hwnd,
                        HWND::default(),
                        rel_x,
                        rel_y,
                        w,
                        h,
                        SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
                    );
                    hwnd
                }
            };

            Ok(Self {
                hwnd,
                has_video: false,
            })
        }
    }

    pub fn set_has_video(&mut self, has_video: bool) {
        self.has_video = has_video;
        unsafe {
            let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, if has_video { 1 } else { 0 });
            let _ = InvalidateRect(self.hwnd, None, true);
        }
    }

    #[allow(dead_code)]
    pub fn reposition(&self, monitor: &MonitorInfo) {
        let (virt_x, virt_y) = get_virtual_screen_origin();
        let (rel_x, rel_y, w, h) = virtual_to_parent_rect(&monitor.rect, virt_x, virt_y);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND::default(),
                rel_x,
                rel_y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    pub fn destroy(self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

pub fn refresh_desktop(attachment: Option<&DesktopAttachment>) {
    unsafe {
        if let Some(att) = attachment {
            match *att {
                DesktopAttachment::RaisedDesktop {
                    progman, workerw, ..
                } => {
                    let _ = RedrawWindow(
                        progman,
                        None,
                        None,
                        RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                    );
                    if let Some(w) = workerw {
                        let _ = RedrawWindow(
                            w,
                            None,
                            None,
                            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                        );
                    }
                }
                DesktopAttachment::ClassicWorkerW { progman, workerw } => {
                    let _ = RedrawWindow(
                        workerw,
                        None,
                        None,
                        RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                    );
                    let _ = RedrawWindow(
                        progman,
                        None,
                        None,
                        RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                    );
                }
            }
        }
        let _ = InvalidateRect(HWND::default(), None, true);
    }
}
