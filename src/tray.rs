use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_APP_TRAY: u32 = WM_APP + 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    TogglePause,
    ToggleMute,
    ToggleWidgetEdit,
    Reload,
    Quit,
}

pub struct TrayController {
    _icon: TrayIcon,
    pause_item: CheckMenuItem,
    mute_item: CheckMenuItem,
    edit_widgets_item: CheckMenuItem,
    actions: Arc<Mutex<VecDeque<TrayAction>>>,
}

fn build_brand_icon() -> Result<Icon, String> {
    const ICON_RGBA: &[u8] = include_bytes!("../assets/icon_32.rgba");
    Icon::from_rgba(ICON_RGBA.to_vec(), 32, 32).map_err(|e| format!("failed to build tray icon: {e}"))
}

impl TrayController {
    pub fn new(
        control_hwnd: HWND,
        initial_paused: bool,
        initial_muted: bool,
        initial_edit_widgets: bool,
    ) -> Result<Self, String> {
        let menu = Menu::new();
        let open_item = MenuItem::new("Open OxideWall", true, None);
        let pause_item = CheckMenuItem::new("Pause", true, initial_paused, None);
        let mute_item = CheckMenuItem::new("Mute", true, initial_muted, None);
        let edit_widgets_item =
            CheckMenuItem::new("Edit widgets", true, initial_edit_widgets, None);
        let reload_item = MenuItem::new("Reload", true, None);
        let quit_item = MenuItem::new("Quit", true, None);

        menu.append_items(&[
            &open_item,
            &pause_item,
            &mute_item,
            &edit_widgets_item,
            &reload_item,
            &PredefinedMenuItem::separator(),
            &quit_item,
        ])
        .map_err(|e| format!("failed to populate tray menu: {e}"))?;

        let icon = build_brand_icon()?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("OxideWall")
            .with_icon(icon)
            .build()
            .map_err(|e| format!("failed to create tray icon: {e}"))?;

        let actions = Arc::new(Mutex::new(VecDeque::new()));
        let hwnd_raw = control_hwnd.0 as isize;

        let open_id = open_item.id().clone();
        let pause_id = pause_item.id().clone();
        let mute_id = mute_item.id().clone();
        let edit_widgets_id = edit_widgets_item.id().clone();
        let reload_id = reload_item.id().clone();
        let quit_id = quit_item.id().clone();

        let actions_menu = Arc::clone(&actions);
        MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
            let action = if ev.id == open_id {
                Some(TrayAction::Open)
            } else if ev.id == pause_id {
                Some(TrayAction::TogglePause)
            } else if ev.id == mute_id {
                Some(TrayAction::ToggleMute)
            } else if ev.id == edit_widgets_id {
                Some(TrayAction::ToggleWidgetEdit)
            } else if ev.id == reload_id {
                Some(TrayAction::Reload)
            } else if ev.id == quit_id {
                Some(TrayAction::Quit)
            } else {
                None
            };

            if let Some(a) = action {
                if let Ok(mut q) = actions_menu.lock() {
                    q.push_back(a);
                }
                unsafe {
                    let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_APP_TRAY, WPARAM(0), LPARAM(0));
                }
            }
        }));

        let actions_tray = Arc::clone(&actions);
        TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
            if let TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } = ev
            {
                if let Ok(mut q) = actions_tray.lock() {
                    q.push_back(TrayAction::Open);
                }
                unsafe {
                    let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_APP_TRAY, WPARAM(0), LPARAM(0));
                }
            }
        }));

        Ok(Self {
            _icon: tray,
            pause_item,
            mute_item,
            edit_widgets_item,
            actions,
        })
    }

    pub fn drain_actions(&self) -> Vec<TrayAction> {
        let Ok(mut q) = self.actions.lock() else {
            return Vec::new();
        };
        q.drain(..).collect()
    }

    pub fn set_paused_checked(&self, checked: bool) {
        self.pause_item.set_checked(checked);
    }

    pub fn set_muted_checked(&self, checked: bool) {
        self.mute_item.set_checked(checked);
    }

    pub fn set_edit_widgets_checked(&self, checked: bool) {
        self.edit_widgets_item.set_checked(checked);
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        MenuEvent::set_event_handler::<fn(MenuEvent)>(None);
        TrayIconEvent::set_event_handler::<fn(TrayIconEvent)>(None);
    }
}
