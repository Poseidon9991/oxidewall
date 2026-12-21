use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Environment, ICoreWebView2Settings2, ICoreWebView2Settings3,
    ICoreWebView2Settings4, ICoreWebView2_2, ICoreWebView2_3, ICoreWebView2_8,
    COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY_CORS, COREWEBVIEW2_PERMISSION_STATE_DENY,
    COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
};
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler,
    TrySuspendCompletedHandler, WebResourceRequestedEventHandler,
};
use windows::core::{w, Interface, HSTRING, PWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::config::{config_dir, validate_local_web_path};

pub const VIRTUAL_HOST: &str = "oxidewall.local";
const VIRTUAL_ORIGIN: &str = "https://oxidewall.local";

/// Strict default-deny URL allowlist for navigation.
/// Only `https://oxidewall.local` (exact host match) is permitted.
pub fn is_allowed_navigation_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix(VIRTUAL_ORIGIN) else {
        return false;
    };
    rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#')
}

/// Strict default-deny URL allowlist for subresources (`WebResourceRequested`).
/// Allows ONLY the mapped virtual host (`https://oxidewall.local/...`), `data:`, and `blob:`.
/// Blocks `file://`, external `http://`/`https://`, `ws://`, `wss://`, `ftp://`, `edge://`, etc.
pub fn is_allowed_resource_url(url: &str) -> bool {
    if is_allowed_navigation_url(url) {
        return true;
    }
    let lower = url.to_ascii_lowercase();
    lower.starts_with("data:") || lower.starts_with("blob:")
}

/// Minimal percent-encoder for local filenames placed in the virtual host URL path.
fn encode_uri_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

struct WebInner {
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    environment: Option<ICoreWebView2Environment>,
    mapped_folder: Option<PathBuf>,
    pending_url: Option<String>,
    paused: bool,
    muted: bool,
    ready: bool,
    disposed: bool,
}

/// On-demand, sandboxed WebView2 live wallpaper host.
///
/// Sandbox guarantees:
/// - Virtual host mapping: `https://oxidewall.local/` -> selected wallpaper folder only.
/// - Filesystem blocked: `file://` navigation and requests denied; drive roots refused.
/// - Remote network blocked: every non-local resource returns `403 Forbidden`.
/// - IPC blocked: `IsWebMessageEnabled = false`, `AreHostObjectsAllowed = false`.
/// - Popups, DevTools, context menus, and device permissions denied.
pub struct WebPlayer {
    hwnd: HWND,
    inner: Rc<RefCell<WebInner>>,
}

impl WebPlayer {
    pub fn new(hwnd: isize, muted: bool, _volume: u8, fps_cap: u32) -> Result<Self, String> {
        let hwnd = HWND(hwnd as *mut _);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }

        let user_data_dir = config_dir().join("webview_data");
        std::fs::create_dir_all(&user_data_dir)
            .map_err(|e| format!("failed to create webview user data dir: {e}"))?;
        let user_data_h = HSTRING::from(user_data_dir.to_string_lossy().as_ref());

        let inner = Rc::new(RefCell::new(WebInner {
            controller: None,
            webview: None,
            environment: None,
            mapped_folder: None,
            pending_url: None,
            paused: false,
            muted,
            ready: false,
            disposed: false,
        }));

        let inner_env = Rc::clone(&inner);
        let env_handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |hr, env| {
                if hr.is_err() || inner_env.borrow().disposed {
                    return Ok(());
                }
                let Some(env) = env else {
                    return Ok(());
                };
                inner_env.borrow_mut().environment = Some(env.clone());

                let inner_ctrl = Rc::clone(&inner_env);
                let env_for_res = env.clone();
                let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                    move |hr, controller| {
                        if hr.is_err() {
                            return Ok(());
                        }
                        let Some(controller) = controller else {
                            return Ok(());
                        };
                        if inner_ctrl.borrow().disposed {
                            unsafe {
                                let _ = controller.Close();
                            }
                            return Ok(());
                        }

                        unsafe {
                            let mut rect = RECT::default();
                            let _ = GetClientRect(hwnd, &mut rect);
                            let _ = controller.SetBounds(rect);

                            let Ok(webview) = controller.CoreWebView2() else {
                                return Ok(());
                            };

                            harden_webview(&webview, &env_for_res);
                            if fps_cap > 0 {
                                inject_fps_cap_script(&webview, fps_cap.clamp(15, 120));
                            }

                            let (pending_url, mapped_folder, paused, muted) = {
                                let mut state = inner_ctrl.borrow_mut();
                                state.controller = Some(controller.clone());
                                state.webview = Some(webview.clone());
                                state.ready = true;
                                (
                                    state.pending_url.clone(),
                                    state.mapped_folder.clone(),
                                    state.paused,
                                    state.muted,
                                )
                            };

                            if let Ok(wv8) = webview.cast::<ICoreWebView2_8>() {
                                let _ = wv8.SetIsMuted(muted);
                            }

                            if let (Some(folder), Some(url)) = (mapped_folder, pending_url) {
                                mount_and_navigate(&webview, &folder, &url);
                            }

                            let _ = controller.SetIsVisible(!paused);
                        }

                        Ok(())
                    },
                ));

                unsafe {
                    let _ = env.CreateCoreWebView2Controller(hwnd, &ctrl_handler);
                }
                Ok(())
            },
        ));

        unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                None,
                &user_data_h,
                None,
                &env_handler,
            )
            .map_err(|e| format!("WebView2 init failed (is Edge WebView2 Runtime installed?): {e}"))?;
        }

        Ok(Self { hwnd, inner })
    }

    pub fn load_file(&mut self, path: &Path) -> Result<(), String> {
        let safe_path = validate_local_web_path(path)?;
        let folder = safe_path
            .parent()
            .ok_or("web wallpaper must reside inside a folder")?
            .to_path_buf();
        let file_name = safe_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("non-UTF-8 web wallpaper filename")?;
        let url = format!("{VIRTUAL_ORIGIN}/{}", encode_uri_segment(file_name));

        let mut state = self.inner.borrow_mut();
        state.mapped_folder = Some(folder.clone());
        state.pending_url = Some(url.clone());

        if let Some(ref webview) = state.webview {
            unsafe {
                mount_and_navigate(webview, &folder, &url);
            }
        }
        Ok(())
    }

    pub fn is_ready(&self) -> bool {
        self.inner.borrow().ready
    }

    pub fn update_bounds(&self) {
        if let Some(ref controller) = self.inner.borrow().controller {
            unsafe {
                let mut rect = RECT::default();
                if GetClientRect(self.hwnd, &mut rect).is_ok() {
                    let _ = controller.SetBounds(rect);
                }
            }
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        let (controller, webview) = {
            let mut state = self.inner.borrow_mut();
            if state.paused == paused {
                return;
            }
            state.paused = paused;
            (state.controller.clone(), state.webview.clone())
        };

        unsafe {
            if let Some(ctrl) = controller {
                let _ = ctrl.SetIsVisible(!paused);
            }
            if let Some(wv) = webview {
                if let Ok(wv3) = wv.cast::<ICoreWebView2_3>() {
                    if paused {
                        let handler = TrySuspendCompletedHandler::create(Box::new(|_, _| Ok(())));
                        let _ = wv3.TrySuspend(&handler);
                    } else {
                        let _ = wv3.Resume();
                    }
                }
            }
        }
    }

    pub fn set_mute(&self, muted: bool) {
        self.inner.borrow_mut().muted = muted;
        if let Some(ref wv) = self.inner.borrow().webview {
            unsafe {
                if let Ok(wv8) = wv.cast::<ICoreWebView2_8>() {
                    let _ = wv8.SetIsMuted(muted);
                }
            }
        }
    }

    pub fn set_volume(&self, _volume: u8) {
        // WebView2 exposes mute directly; JS audio respects system/webview mute state.
    }
}

impl Drop for WebPlayer {
    fn drop(&mut self) {
        let (controller, webview) = {
            let mut state = self.inner.borrow_mut();
            state.disposed = true;
            state.environment.take();
            (state.controller.take(), state.webview.take())
        };
        unsafe {
            if let Some(wv) = webview {
                if let Ok(wv3) = wv.cast::<ICoreWebView2_3>() {
                    let host_h = HSTRING::from(VIRTUAL_HOST);
                    let _ = wv3.ClearVirtualHostNameToFolderMapping(&host_h);
                }
            }
            if let Some(ctrl) = controller {
                let _ = ctrl.Close();
            }
        }
    }
}

unsafe fn inject_fps_cap_script(webview: &ICoreWebView2, fps_cap: u32) {
    let script = format!(
        r#"(()=>{{const minDt=1000/{fps_cap};const orig=window.requestAnimationFrame.bind(window);let last=0;window.requestAnimationFrame=cb=>{{const now=performance.now();const wait=minDt-(now-last);if(wait<=1){{return orig(ts=>{{last=ts;cb(ts);}});}}return setTimeout(()=>orig(ts=>{{last=ts;cb(ts);}}),wait);}};}})();"#
    );
    let script_h = HSTRING::from(script);
    let handler = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(|_, _| Ok(())));
    let _ = webview.AddScriptToExecuteOnDocumentCreated(&script_h, &handler);
}

unsafe fn mount_and_navigate(webview: &ICoreWebView2, folder: &Path, url: &str) {
    let host_h = HSTRING::from(VIRTUAL_HOST);
    let folder_h = HSTRING::from(folder.to_string_lossy().as_ref());
    if let Ok(wv3) = webview.cast::<ICoreWebView2_3>() {
        let _ = wv3.SetVirtualHostNameToFolderMapping(
            &host_h,
            &folder_h,
            COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY_CORS,
        );
    }
    let url_h = HSTRING::from(url);
    let _ = webview.Navigate(&url_h);
}

unsafe fn harden_webview(webview: &ICoreWebView2, env: &ICoreWebView2Environment) {
    // 1. Lock down settings: block IPC (postMessage), host objects, DevTools, context menus.
    if let Ok(settings) = webview.Settings() {
        let _ = settings.SetIsScriptEnabled(true);
        let _ = settings.SetIsWebMessageEnabled(false);
        let _ = settings.SetAreDefaultScriptDialogsEnabled(false);
        let _ = settings.SetIsStatusBarEnabled(false);
        let _ = settings.SetAreDevToolsEnabled(false);
        let _ = settings.SetAreDefaultContextMenusEnabled(false);
        let _ = settings.SetAreHostObjectsAllowed(false);
        let _ = settings.SetIsZoomControlEnabled(false);
        let _ = settings.SetIsBuiltInErrorPageEnabled(false);

        if let Ok(s2) = settings.cast::<ICoreWebView2Settings2>() {
            let _ = s2.SetUserAgent(w!("OxideWall-Sandbox/1.0"));
        }
        if let Ok(s3) = settings.cast::<ICoreWebView2Settings3>() {
            let _ = s3.SetAreBrowserAcceleratorKeysEnabled(false);
        }
        if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
            let _ = s4.SetIsPasswordAutosaveEnabled(false);
            let _ = s4.SetIsGeneralAutofillEnabled(false);
        }
    }

    // 2. Block all navigations outside https://oxidewall.local/.
    let mut tok = Default::default();
    let nav_handler = NavigationStartingEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            let mut uri_ptr = PWSTR::null();
            if args.Uri(&mut uri_ptr).is_ok() && !uri_ptr.is_null() {
                let uri = uri_ptr.to_string().unwrap_or_default();
                let _ = windows::Win32::System::Com::CoTaskMemFree(Some(uri_ptr.0 as *const _));
                if !is_allowed_navigation_url(&uri) {
                    let _ = args.SetCancel(true);
                }
            } else {
                let _ = args.SetCancel(true);
            }
        }
        Ok(())
    }));
    let _ = webview.add_NavigationStarting(&nav_handler, &mut tok);

    // 3. Block all remote network / file:// subresources (fetch, XHR, script, img, ws, wss, etc.).
    let _ = webview.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL);
    let env_for_block = env.clone();
    let res_handler = WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
        if let Some(args) = args {
            let allow = (|| -> bool {
                let Ok(req) = args.Request() else {
                    return false;
                };
                let mut uri_ptr = PWSTR::null();
                if req.Uri(&mut uri_ptr).is_err() || uri_ptr.is_null() {
                    return false;
                }
                let uri = uri_ptr.to_string().unwrap_or_default();
                let _ = windows::Win32::System::Com::CoTaskMemFree(Some(uri_ptr.0 as *const _));
                is_allowed_resource_url(&uri)
            })();

            if !allow {
                if let Ok(resp) = env_for_block.CreateWebResourceResponse(
                    None,
                    403,
                    w!("Forbidden"),
                    w!("Content-Type: text/plain"),
                ) {
                    let _ = args.SetResponse(&resp);
                }
            }
        }
        Ok(())
    }));
    let _ = webview.add_WebResourceRequested(&res_handler, &mut tok);

    // 4. Block all popup / new-window requests.
    let popup_handler = NewWindowRequestedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            let _ = args.SetHandled(true);
        }
        Ok(())
    }));
    let _ = webview.add_NewWindowRequested(&popup_handler, &mut tok);

    // 5. Deny all runtime permissions (camera, mic, geolocation, clipboard, notifications, etc.).
    let perm_handler = PermissionRequestedEventHandler::create(Box::new(|_, args| {
        if let Some(args) = args {
            let _ = args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
        }
        Ok(())
    }));
    let _ = webview.add_PermissionRequested(&perm_handler, &mut tok);

    // Clear browsing data check via ICoreWebView2_2 if needed (keeps user_data_dir isolated).
    let _ = webview.cast::<ICoreWebView2_2>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_blocks_external_file_ipc_and_lookalike_hosts() {
        assert!(is_allowed_navigation_url("https://oxidewall.local"));
        assert!(is_allowed_navigation_url("https://oxidewall.local/"));
        assert!(is_allowed_navigation_url("https://oxidewall.local/index.html"));
        assert!(is_allowed_navigation_url("https://oxidewall.local/app.js?v=1"));

        // Lookalike / spoofed domain bypass attempts MUST be blocked.
        assert!(!is_allowed_navigation_url("https://oxidewall.local.evil.com/x"));
        assert!(!is_allowed_navigation_url("https://oxidewall.local@evil.com/x"));
        assert!(!is_allowed_navigation_url("http://oxidewall.local/index.html"));

        // Remote network & filesystem schemes MUST be blocked.
        assert!(!is_allowed_navigation_url("file:///C:/Windows/win.ini"));
        assert!(!is_allowed_navigation_url("https://example.com/"));
        assert!(!is_allowed_navigation_url("http://127.0.0.1:8080/"));
        assert!(!is_allowed_navigation_url("edge://settings"));
        assert!(!is_allowed_navigation_url("javascript:alert(1)"));

        // Subresources allow data: and blob: ONLY in addition to virtual host.
        assert!(is_allowed_resource_url("https://oxidewall.local/style.css"));
        assert!(is_allowed_resource_url("data:image/svg+xml;base64,AAAA"));
        assert!(is_allowed_resource_url("blob:https://oxidewall.local/1234"));
        assert!(!is_allowed_resource_url("https://cdn.example.com/three.js"));
        assert!(!is_allowed_resource_url("wss://evil.example/socket"));
        assert!(!is_allowed_resource_url("file:///C:/secret.txt"));
    }

    #[test]
    fn encode_uri_segment_handles_spaces_and_symbols() {
        assert_eq!(encode_uri_segment("my widget.html"), "my%20widget.html");
        assert_eq!(encode_uri_segment("clock_v1-a.htm"), "clock_v1-a.htm");
    }
}
