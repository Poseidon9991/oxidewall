pub mod mf;
pub mod web;

use std::path::Path;

use mf::MfPlayer;
use web::WebPlayer;

/// On-demand hybrid wallpaper engine:
/// - `Video`: built-in Windows Media Foundation + DirectComposition (0 WebView2 overhead).
/// - `Web`: sandboxed Edge WebView2 (spawned only when a `.html`/`.htm` wallpaper is active).
pub enum WallpaperPlayer {
    Video(MfPlayer),
    Web(WebPlayer),
}

impl WallpaperPlayer {
    pub fn new_video(
        hwnd: isize,
        muted: bool,
        volume: u8,
        prefer_igpu: bool,
        on_mf_wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        MfPlayer::new(hwnd, muted, volume, prefer_igpu, on_mf_wake).map(WallpaperPlayer::Video)
    }

    pub fn new_web(hwnd: isize, muted: bool, volume: u8, fps_cap: u32) -> Result<Self, String> {
        WebPlayer::new(hwnd, muted, volume, fps_cap).map(WallpaperPlayer::Web)
    }

    pub fn load_file(&mut self, path: &Path) -> Result<(), String> {
        match self {
            WallpaperPlayer::Video(v) => v.load_file(path),
            WallpaperPlayer::Web(w) => w.load_file(path),
        }
    }

    pub fn pump_events(&mut self) -> Result<bool, u32> {
        match self {
            WallpaperPlayer::Video(v) => v.pump_events(),
            WallpaperPlayer::Web(_) => Ok(true),
        }
    }

    pub fn is_web(&self) -> bool {
        matches!(self, WallpaperPlayer::Web(_))
    }

    pub fn is_video_bound(&self) -> bool {
        match self {
            WallpaperPlayer::Video(v) => v.is_swapchain_bound(),
            WallpaperPlayer::Web(w) => w.is_ready(),
        }
    }

    pub fn needs_recreate_for_mute(&self, muted: bool) -> bool {
        match self {
            WallpaperPlayer::Video(v) => !muted && v.is_force_muted(),
            WallpaperPlayer::Web(_) => false,
        }
    }

    pub fn engine_name(&self) -> &'static str {
        match self {
            WallpaperPlayer::Video(v) => {
                if v.is_swapchain_bound() {
                    "OxideWall Native (DComp)"
                } else {
                    "OxideWall Native (loading)"
                }
            }
            WallpaperPlayer::Web(w) => {
                if w.is_ready() {
                    "WebView2 (Sandboxed)"
                } else {
                    "WebView2 (loading)"
                }
            }
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        match self {
            WallpaperPlayer::Video(v) => v.set_paused(paused),
            WallpaperPlayer::Web(w) => w.set_paused(paused),
        }
    }

    pub fn set_mute(&self, muted: bool) {
        match self {
            WallpaperPlayer::Video(v) => v.set_mute(muted),
            WallpaperPlayer::Web(w) => w.set_mute(muted),
        }
    }

    pub fn set_volume(&self, volume: u8) {
        match self {
            WallpaperPlayer::Video(v) => v.set_volume(volume),
            WallpaperPlayer::Web(w) => w.set_volume(volume),
        }
    }

    #[allow(dead_code)]
    pub fn update_bounds(&self) {
        match self {
            WallpaperPlayer::Video(v) => v.update_video_layout(),
            WallpaperPlayer::Web(w) => w.update_bounds(),
        }
    }
}
