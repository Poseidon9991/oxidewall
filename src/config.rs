use std::fs;
use std::path::{Path, PathBuf};

use directories::{BaseDirs, UserDirs};
use serde::{Deserialize, Serialize};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
pub const MAX_HISTORY_ENTRIES: usize = 20;
pub const MAX_TODO_ITEMS: usize = 30;
pub const MAX_NOTE_CHARS: usize = 2000;
pub const MAX_WIDGET_PRESETS: usize = 20;
pub const MAX_DOCK_ITEMS: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct DockShortcut {
    pub label: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum DockOrientation {
    #[default]
    Horizontal,
    Vertical,
}

impl DockOrientation {
    pub fn label(self) -> &'static str {
        match self {
            DockOrientation::Horizontal => "Horizontal",
            DockOrientation::Vertical => "Vertical",
        }
    }
}

/// Derives a clean, short dock shortcut label from an app, `.lnk`, or folder path.
pub fn dock_label_from_path(path: &Path) -> String {
    let raw = if path.is_dir() {
        path.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().trim_end_matches(['\\', '/']).to_string())
    } else {
        path.file_stem()
            .or_else(|| path.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned())
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "App".to_string()
    } else {
        trimmed.chars().take(14).collect()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum WidgetFont {
    SegoeUI,
    Bahnschrift,
    Consolas,
    Candara,
    Georgia,
    SegoeLight,
    TrebuchetMS,
    Impact,
    Corbel,
    YuGothic,
    SegoePrint,
    OcrA,
    Palatino,
    CenturyGothic,
    LeelawadeeUI,
    KhmerUI,
    DaunPenh,
    MoolBoran,
}

impl WidgetFont {
    pub const ALL: &'static [WidgetFont] = &[
        WidgetFont::SegoeUI,
        WidgetFont::Bahnschrift,
        WidgetFont::Consolas,
        WidgetFont::Candara,
        WidgetFont::Georgia,
        WidgetFont::SegoeLight,
        WidgetFont::TrebuchetMS,
        WidgetFont::Impact,
        WidgetFont::Corbel,
        WidgetFont::YuGothic,
        WidgetFont::SegoePrint,
        WidgetFont::OcrA,
        WidgetFont::Palatino,
        WidgetFont::CenturyGothic,
        WidgetFont::LeelawadeeUI,
        WidgetFont::KhmerUI,
        WidgetFont::DaunPenh,
        WidgetFont::MoolBoran,
    ];

    pub fn display_name(self) -> &'static str {
        match self {
            WidgetFont::SegoeUI => "Segoe UI",
            WidgetFont::Bahnschrift => "Bahnschrift",
            WidgetFont::Consolas => "Consolas",
            WidgetFont::Candara => "Candara",
            WidgetFont::Georgia => "Georgia",
            WidgetFont::SegoeLight => "Segoe Light",
            WidgetFont::TrebuchetMS => "Trebuchet MS",
            WidgetFont::Impact => "Impact",
            WidgetFont::Corbel => "Corbel",
            WidgetFont::YuGothic => "Yu Gothic",
            WidgetFont::SegoePrint => "Segoe Print",
            WidgetFont::OcrA => "OCR A",
            WidgetFont::Palatino => "Palatino",
            WidgetFont::CenturyGothic => "Century Gothic",
            WidgetFont::LeelawadeeUI => "Leelawadee UI (Khmer)",
            WidgetFont::KhmerUI => "Khmer UI",
            WidgetFont::DaunPenh => "DaunPenh (Khmer Serif)",
            WidgetFont::MoolBoran => "MoolBoran (Khmer Display)",
        }
    }

    pub fn face_name(self) -> &'static str {
        match self {
            WidgetFont::SegoeUI => "Segoe UI",
            WidgetFont::Bahnschrift => "Bahnschrift",
            WidgetFont::Consolas => "Consolas",
            WidgetFont::Candara => "Candara",
            WidgetFont::Georgia => "Georgia",
            WidgetFont::SegoeLight => "Segoe UI Light",
            WidgetFont::TrebuchetMS => "Trebuchet MS",
            WidgetFont::Impact => "Impact",
            WidgetFont::Corbel => "Corbel",
            WidgetFont::YuGothic => "Yu Gothic UI",
            WidgetFont::SegoePrint => "Segoe Print",
            WidgetFont::OcrA => "OCR A Extended",
            WidgetFont::Palatino => "Palatino Linotype",
            WidgetFont::CenturyGothic => "Century Gothic",
            WidgetFont::LeelawadeeUI => "Leelawadee UI",
            WidgetFont::KhmerUI => "Khmer UI",
            WidgetFont::DaunPenh => "DaunPenh",
            WidgetFont::MoolBoran => "MoolBoran",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum VisualizerMode {
    #[default]
    Bars,
    Ring,
    Wave,
    Mirror,
    Dots,
    Orb,
}

impl VisualizerMode {
    pub const ALL: &'static [VisualizerMode] = &[
        VisualizerMode::Bars,
        VisualizerMode::Mirror,
        VisualizerMode::Wave,
        VisualizerMode::Dots,
        VisualizerMode::Ring,
        VisualizerMode::Orb,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VisualizerMode::Bars => "Bars",
            VisualizerMode::Ring => "Ring",
            VisualizerMode::Wave => "Wave",
            VisualizerMode::Mirror => "Mirror",
            VisualizerMode::Dots => "Dots",
            VisualizerMode::Orb => "Orb",
        }
    }

    pub fn is_round(self) -> bool {
        matches!(self, VisualizerMode::Ring | VisualizerMode::Orb)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum VisualizerColors {
    #[default]
    Skin,
    Rainbow,
    Sunset,
    Aurora,
}

impl VisualizerColors {
    pub const ALL: &'static [VisualizerColors] = &[
        VisualizerColors::Skin,
        VisualizerColors::Rainbow,
        VisualizerColors::Sunset,
        VisualizerColors::Aurora,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VisualizerColors::Skin => "Skin",
            VisualizerColors::Rainbow => "Rainbow",
            VisualizerColors::Sunset => "Sunset",
            VisualizerColors::Aurora => "Aurora",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WidgetPlacement {
    pub enabled: bool,
    pub x: i32,
    pub y: i32,
    pub style_override: Option<WidgetStyle>,
    pub scale_override: Option<u8>,
    pub opacity_override: Option<u8>,
    pub accent_override: Option<[u8; 3]>,
    pub frameless_override: Option<bool>,
    pub font_override: Option<WidgetFont>,
}

impl Default for WidgetPlacement {
    fn default() -> Self {
        Self {
            enabled: false,
            x: 40,
            y: 40,
            style_override: None,
            scale_override: None,
            opacity_override: None,
            accent_override: None,
            frameless_override: None,
            font_override: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TodoItem {
    pub text: String,
    pub done: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum WidgetStyle {
    #[default]
    Obsidian,
    Mond,
    Robik,
    Minimal,
    Cyber,
    Retro,
    Neon,
    Sakura,
    Manga,
    Mecha,
    Ghibli,
    Vapor,
    Summer,
    Minecraft,
    Y2K,
    Pop,
    LoFi,
    Nordic,
}

impl WidgetStyle {
    pub const ALL: &'static [WidgetStyle] = &[
        WidgetStyle::Obsidian,
        WidgetStyle::Mond,
        WidgetStyle::Robik,
        WidgetStyle::Minimal,
        WidgetStyle::Cyber,
        WidgetStyle::Retro,
        WidgetStyle::Neon,
        WidgetStyle::Sakura,
        WidgetStyle::Manga,
        WidgetStyle::Mecha,
        WidgetStyle::Ghibli,
        WidgetStyle::Vapor,
        WidgetStyle::Summer,
        WidgetStyle::Minecraft,
        WidgetStyle::Y2K,
        WidgetStyle::Pop,
        WidgetStyle::LoFi,
        WidgetStyle::Nordic,
    ];

    pub fn label(self) -> &'static str {
        match self {
            WidgetStyle::Obsidian => "Obsidian",
            WidgetStyle::Mond => "Mond",
            WidgetStyle::Robik => "Robik",
            WidgetStyle::Minimal => "Minimal",
            WidgetStyle::Cyber => "Cyber HUD",
            WidgetStyle::Retro => "Retro CRT",
            WidgetStyle::Neon => "Neon",
            WidgetStyle::Sakura => "Sakura",
            WidgetStyle::Manga => "Manga",
            WidgetStyle::Mecha => "Mecha",
            WidgetStyle::Ghibli => "Ghibli",
            WidgetStyle::Vapor => "Vapor",
            WidgetStyle::Summer => "Summer",
            WidgetStyle::Minecraft => "Minecraft",
            WidgetStyle::Y2K => "Y2K",
            WidgetStyle::Pop => "Pop Art",
            WidgetStyle::LoFi => "Lo-Fi",
            WidgetStyle::Nordic => "Nordic",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WidgetsConfig {
    pub edit_mode: bool,
    pub style: WidgetStyle,
    pub custom_accent: Option<[u8; 3]>,
    pub global_font: Option<WidgetFont>,
    pub khmer_numerals: bool,
    pub font_scale: u8,
    pub snap_to_grid: bool,
    pub opacity: u8,
    pub clock_24h: bool,
    pub clock_show_seconds: bool,
    pub clock: WidgetPlacement,
    pub sysmon: WidgetPlacement,
    pub media: WidgetPlacement,
    pub media_show_thumbnail: bool,
    pub visualizer: WidgetPlacement,
    pub visualizer_mode: VisualizerMode,
    pub visualizer_colors: VisualizerColors,
    pub desk: WidgetPlacement,
    pub note: WidgetPlacement,
    pub todo: WidgetPlacement,
    pub pomodoro: WidgetPlacement,
    pub network: WidgetPlacement,
    pub gpu: WidgetPlacement,
    pub dock: WidgetPlacement,
    pub dock_items: Vec<DockShortcut>,
    pub dock_orientation: DockOrientation,
    pub photo: WidgetPlacement,
    pub photo_path: Option<PathBuf>,
    pub photo_caption: String,
    pub desk_tab: u8,
    pub pomodoro_minutes: u32,
    pub break_minutes: u32,
    pub note_text: String,
    pub todos: Vec<TodoItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WidgetPreset {
    pub name: String,
    pub widgets: WidgetsConfig,
}

impl WidgetsConfig {
    pub fn effective_style(&self, placement: &WidgetPlacement) -> WidgetStyle {
        placement.style_override.unwrap_or(self.style)
    }

    pub fn effective_scale(&self, placement: &WidgetPlacement) -> u8 {
        placement.scale_override.unwrap_or(self.font_scale).clamp(60, 200)
    }

    pub fn effective_opacity(&self, placement: &WidgetPlacement) -> u8 {
        placement.opacity_override.unwrap_or(self.opacity).clamp(110, 255)
    }

    pub fn effective_accent(&self, placement: &WidgetPlacement) -> Option<[u8; 3]> {
        placement.accent_override.or(self.custom_accent)
    }

    pub fn effective_frameless(&self, placement: &WidgetPlacement, skin_default: bool) -> bool {
        placement.frameless_override.unwrap_or(skin_default)
    }

    pub fn effective_font(&self, placement: &WidgetPlacement) -> Option<WidgetFont> {
        placement.font_override.or(self.global_font)
    }

    pub fn apply_preset_preserving_personal(&mut self, preset: &WidgetsConfig) {
        let note = std::mem::take(&mut self.note_text);
        let todos = std::mem::take(&mut self.todos);
        let dock_items = std::mem::take(&mut self.dock_items);
        let dock_orientation = self.dock_orientation;
        let photo_path = self.photo_path.take();
        let photo_caption = std::mem::take(&mut self.photo_caption);
        let global_font = self.global_font;
        let khmer_numerals = self.khmer_numerals;
        *self = preset.clone();
        self.edit_mode = false;
        self.note_text = note;
        self.todos = todos;
        self.dock_items = dock_items;
        self.dock_orientation = dock_orientation;
        self.photo_path = photo_path;
        self.photo_caption = photo_caption;
        self.global_font = global_font;
        self.khmer_numerals = khmer_numerals;
    }
}

pub fn builtin_presets() -> Vec<WidgetPreset> {
    let mut mond = WidgetsConfig::default();
    mond.style = WidgetStyle::Mond;
    mond.clock = WidgetPlacement {
        enabled: true,
        x: 64,
        y: 64,
        scale_override: Some(115),
        frameless_override: Some(true),
        ..Default::default()
    };
    mond.media = WidgetPlacement {
        enabled: true,
        x: 64,
        y: 240,
        style_override: Some(WidgetStyle::Minimal),
        ..Default::default()
    };
    mond.visualizer = WidgetPlacement {
        enabled: true,
        x: 64,
        y: 384,
        style_override: Some(WidgetStyle::Mond),
        ..Default::default()
    };
    mond.visualizer_mode = VisualizerMode::Bars;

    let mut cyber = WidgetsConfig::default();
    cyber.style = WidgetStyle::Cyber;
    cyber.clock = WidgetPlacement {
        enabled: true,
        x: 48,
        y: 48,
        ..Default::default()
    };
    cyber.sysmon = WidgetPlacement {
        enabled: true,
        x: 48,
        y: 192,
        ..Default::default()
    };
    cyber.visualizer = WidgetPlacement {
        enabled: true,
        x: 48,
        y: 368,
        ..Default::default()
    };
    cyber.media = WidgetPlacement {
        enabled: true,
        x: 384,
        y: 48,
        ..Default::default()
    };
    cyber.visualizer_mode = VisualizerMode::Bars;

    let mut robik = WidgetsConfig::default();
    robik.style = WidgetStyle::Robik;
    robik.clock = WidgetPlacement {
        enabled: true,
        x: 48,
        y: 48,
        ..Default::default()
    };
    robik.media = WidgetPlacement {
        enabled: true,
        x: 48,
        y: 208,
        ..Default::default()
    };
    robik.visualizer = WidgetPlacement {
        enabled: true,
        x: 416,
        y: 48,
        ..Default::default()
    };
    robik.visualizer_mode = VisualizerMode::Ring;

    let mut focus = WidgetsConfig::default();
    focus.style = WidgetStyle::Obsidian;
    focus.clock = WidgetPlacement {
        enabled: true,
        x: 48,
        y: 48,
        ..Default::default()
    };
    focus.desk = WidgetPlacement {
        enabled: true,
        x: 48,
        y: 192,
        ..Default::default()
    };
    focus.desk_tab = 2;
    focus.media = WidgetPlacement {
        enabled: true,
        x: 416,
        y: 48,
        ..Default::default()
    };

    let mut summer = WidgetsConfig::default();
    summer.style = WidgetStyle::Summer;
    summer.clock = WidgetPlacement {
        enabled: true,
        x: 48,
        y: 48,
        ..Default::default()
    };
    summer.media = WidgetPlacement {
        enabled: true,
        x: 384,
        y: 48,
        ..Default::default()
    };
    summer.visualizer = WidgetPlacement {
        enabled: true,
        x: 384,
        y: 192,
        ..Default::default()
    };
    summer.visualizer_mode = VisualizerMode::Wave;
    summer.visualizer_colors = VisualizerColors::Sunset;

    let mut mc = WidgetsConfig::default();
    mc.style = WidgetStyle::Minecraft;
    mc.clock = WidgetPlacement {
        enabled: true,
        x: 48,
        y: 48,
        ..Default::default()
    };
    mc.sysmon = WidgetPlacement {
        enabled: true,
        x: 48,
        y: 192,
        ..Default::default()
    };
    mc.gpu = WidgetPlacement {
        enabled: true,
        x: 384,
        y: 192,
        ..Default::default()
    };

    vec![
        WidgetPreset {
            name: "Clean Mond".to_string(),
            widgets: mond,
        },
        WidgetPreset {
            name: "Cyber Gaming".to_string(),
            widgets: cyber,
        },
        WidgetPreset {
            name: "Sunset Robik".to_string(),
            widgets: robik,
        },
        WidgetPreset {
            name: "Study Focus".to_string(),
            widgets: focus,
        },
        WidgetPreset {
            name: "Summer Coast".to_string(),
            widgets: summer,
        },
        WidgetPreset {
            name: "Minecraft Desk".to_string(),
            widgets: mc,
        },
    ]
}

impl Default for WidgetsConfig {
    fn default() -> Self {
        Self {
            edit_mode: false,
            style: WidgetStyle::Obsidian,
            custom_accent: None,
            global_font: None,
            khmer_numerals: false,
            font_scale: 100,
            snap_to_grid: true,
            opacity: 222,
            clock_24h: true,
            clock_show_seconds: false,
            clock: WidgetPlacement {
                enabled: false,
                x: 40,
                y: 40,
                ..Default::default()
            },
            sysmon: WidgetPlacement {
                enabled: false,
                x: 40,
                y: 162,
                ..Default::default()
            },
            media: WidgetPlacement {
                enabled: false,
                x: 320,
                y: 40,
                ..Default::default()
            },
            media_show_thumbnail: true,
            visualizer: WidgetPlacement {
                enabled: false,
                x: 320,
                y: 170,
                ..Default::default()
            },
            visualizer_mode: VisualizerMode::Bars,
            visualizer_colors: VisualizerColors::Skin,
            desk: WidgetPlacement {
                enabled: false,
                x: 40,
                y: 284,
                ..Default::default()
            },
            note: WidgetPlacement {
                enabled: false,
                x: 688,
                y: 40,
                ..Default::default()
            },
            todo: WidgetPlacement {
                enabled: false,
                x: 688,
                y: 256,
                ..Default::default()
            },
            pomodoro: WidgetPlacement {
                enabled: false,
                x: 688,
                y: 512,
                ..Default::default()
            },
            network: WidgetPlacement {
                enabled: false,
                x: 352,
                y: 304,
                ..Default::default()
            },
            gpu: WidgetPlacement {
                enabled: false,
                x: 352,
                y: 448,
                ..Default::default()
            },
            dock: WidgetPlacement {
                enabled: false,
                x: 640,
                y: 896,
                ..Default::default()
            },
            dock_items: Vec::new(),
            dock_orientation: DockOrientation::Horizontal,
            photo: WidgetPlacement {
                enabled: false,
                x: 1024,
                y: 48,
                ..Default::default()
            },
            photo_path: None,
            photo_caption: String::new(),
            desk_tab: 0,
            pomodoro_minutes: 25,
            break_minutes: 5,
            note_text: String::new(),
            todos: Vec::new(),
        }
    }
}
pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mkv", "mov", "wmv", "avi"];
pub const WEB_EXTENSIONS: &[&str] = &["html", "htm"];
pub const SUPPORTED_EXTENSIONS: &[&str] = &["mp4", "webm", "mkv", "mov", "wmv", "avi", "html", "htm"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum ScheduleMode {
    #[default]
    Off,
    Playlist,
    TimeOfDay,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TimeSlot {
    pub start_hour: u8,
    pub start_minute: u8,
    pub video_path: PathBuf,
}

impl Default for TimeSlot {
    fn default() -> Self {
        Self {
            start_hour: 7,
            start_minute: 0,
            video_path: PathBuf::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ScheduleConfig {
    pub mode: ScheduleMode,
    pub interval_minutes: u32,
    pub playlist: Vec<PathBuf>,
    pub time_slots: Vec<TimeSlot>,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            mode: ScheduleMode::Off,
            interval_minutes: 15,
            playlist: Vec::new(),
            time_slots: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonitorConfig {
    pub index: usize,
    pub video_path: PathBuf,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum MonitorLayout {
    #[default]
    PerMonitor,
    Clone,
    Span,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum AppRuleAction {
    #[default]
    Pause,
    KeepRunning,
    Mute,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct AppRule {
    pub exe_name: String,
    pub action: AppRuleAction,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum TaskbarStyle {
    Default,
    #[default]
    Clear,
    Blur,
    Acrylic,
    Tinted,
}

impl TaskbarStyle {
    pub const ALL: &'static [TaskbarStyle] = &[
        TaskbarStyle::Default,
        TaskbarStyle::Clear,
        TaskbarStyle::Blur,
        TaskbarStyle::Acrylic,
        TaskbarStyle::Tinted,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TaskbarStyle::Default => "Default",
            TaskbarStyle::Clear => "Clear",
            TaskbarStyle::Blur => "Blur",
            TaskbarStyle::Acrylic => "Acrylic",
            TaskbarStyle::Tinted => "Tinted",
        }
    }

    pub fn uses_color(self) -> bool {
        matches!(
            self,
            TaskbarStyle::Blur | TaskbarStyle::Acrylic | TaskbarStyle::Tinted
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TaskbarAppearance {
    pub style: TaskbarStyle,
    pub color: [u8; 3],
    pub opacity: u8,
}

impl Default for TaskbarAppearance {
    fn default() -> Self {
        Self {
            style: TaskbarStyle::Clear,
            color: [14, 17, 24],
            opacity: 120,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TaskbarConfig {
    pub enabled: bool,
    pub desktop: TaskbarAppearance,
    pub dynamic_maximized: bool,
    pub maximized: TaskbarAppearance,
    pub floating: bool,
    pub corner_radius: u16,
    pub margin_x: u16,
    pub margin_y: u16,
}

impl Default for TaskbarConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            desktop: TaskbarAppearance {
                style: TaskbarStyle::Clear,
                color: [14, 17, 24],
                opacity: 110,
            },
            dynamic_maximized: true,
            maximized: TaskbarAppearance {
                style: TaskbarStyle::Acrylic,
                color: [18, 20, 26],
                opacity: 205,
            },
            floating: false,
            corner_radius: 14,
            margin_x: 12,
            margin_y: 4,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub wallpaper_dir: PathBuf,
    pub pause_on_fullscreen: bool,
    pub pause_on_maximized: bool,
    pub pause_on_battery: bool,
    pub sync_lockscreen: bool,
    pub sync_desktop_wallpaper: bool,
    pub prefer_igpu: bool,
    pub web_fps_cap: u32,
    pub monitor_layout: MonitorLayout,
    pub app_rules: Vec<AppRule>,
    pub muted: bool,
    pub volume: u8,
    pub start_on_boot: bool,
    pub schedule: ScheduleConfig,
    pub widgets: WidgetsConfig,
    pub taskbar: TaskbarConfig,
    pub widget_presets: Vec<WidgetPreset>,
    pub monitors: Vec<MonitorConfig>,
    pub history: Vec<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        let wallpaper_dir = UserDirs::new()
            .and_then(|d| d.video_dir().map(|v| v.join("Wallpapers")))
            .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public\Videos\Wallpapers"));

        Self {
            wallpaper_dir,
            pause_on_fullscreen: true,
            pause_on_maximized: true,
            pause_on_battery: true,
            sync_lockscreen: false,
            sync_desktop_wallpaper: true,
            prefer_igpu: true,
            web_fps_cap: 30,
            monitor_layout: MonitorLayout::PerMonitor,
            app_rules: Vec::new(),
            muted: true,
            volume: 30,
            start_on_boot: false,
            schedule: ScheduleConfig::default(),
            widgets: WidgetsConfig::default(),
            taskbar: TaskbarConfig::default(),
            widget_presets: Vec::new(),
            monitors: Vec::new(),
            history: Vec::new(),
        }
    }
}

pub fn config_dir() -> PathBuf {
    BaseDirs::new()
        .map(|d| d.config_dir().join("OxideWall"))
        .unwrap_or_else(|| PathBuf::from("OxideWall"))
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn is_supported_video(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| VIDEO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn is_web_wallpaper(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| WEB_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

pub fn is_supported_wallpaper(path: &Path) -> bool {
    is_supported_video(path) || is_web_wallpaper(path)
}

pub fn validate_local_wallpaper_path(path: &Path) -> Result<PathBuf, String> {
    if is_web_wallpaper(path) {
        validate_local_web_path(path)
    } else {
        validate_local_video_path(path)
    }
}

pub fn validate_local_web_path(path: &Path) -> Result<PathBuf, String> {
    if !is_web_wallpaper(path) {
        return Err(format!(
            "unsupported web file type (allowed: {})",
            WEB_EXTENSIONS.join(", ")
        ));
    }
    let meta = fs::metadata(path)
        .map_err(|e| format!("cannot access web wallpaper {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("not a regular file: {}", path.display()));
    }
    let canon = fs::canonicalize(path)
        .map_err(|e| format!("failed to resolve path {}: {e}", path.display()))?;
    let s = canon.to_string_lossy();
    let cleaned = if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() >= 3 && rest.as_bytes()[1] == b':' {
            PathBuf::from(rest)
        } else {
            canon
        }
    } else {
        canon
    };
    // Refuse mounting a drive root directly as a virtual host folder.
    let parent = cleaned
        .parent()
        .ok_or_else(|| "web wallpaper must reside inside a folder".to_string())?;
    if parent.parent().is_none() {
        return Err("refusing to mount a drive root as a web wallpaper folder".to_string());
    }
    Ok(cleaned)
}

pub fn validate_local_video_path(path: &Path) -> Result<PathBuf, String> {
    if !is_supported_video(path) {
        return Err(format!(
            "unsupported file type (allowed: {})",
            SUPPORTED_EXTENSIONS.join(", ")
        ));
    }
    let meta = fs::metadata(path)
        .map_err(|e| format!("cannot access video file {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("not a regular file: {}", path.display()));
    }
    let canon = fs::canonicalize(path)
        .map_err(|e| format!("failed to resolve path {}: {e}", path.display()))?;
    let s = canon.to_string_lossy();
    // Strip Windows extended-length prefix \\?\ for standard drive paths so libmpv handles them cleanly.
    let cleaned = if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() >= 3 && rest.as_bytes()[1] == b':' {
            PathBuf::from(rest)
        } else {
            canon
        }
    } else {
        canon
    };
    Ok(cleaned)
}

impl Config {
    pub fn config_path() -> PathBuf {
        config_path()
    }

    pub fn load() -> Self {
        let path = config_path();
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        if !path.exists() {
            let cfg = Self::default();
            let _ = cfg.save_to(path);
            return cfg;
        }

        if let Ok(meta) = fs::metadata(path) {
            if meta.len() > MAX_CONFIG_BYTES {
                return Self::default();
            }
        }

        let mut cfg = match fs::read_to_string(path) {
            Ok(raw) => toml::from_str::<Config>(&raw).unwrap_or_else(|_| Self::default()),
            Err(_) => Self::default(),
        };
        cfg.volume = cfg.volume.min(100);
        if cfg.web_fps_cap > 0 {
            cfg.web_fps_cap = cfg.web_fps_cap.clamp(15, 120);
        }
        cfg.app_rules.retain(|r| !r.exe_name.trim().is_empty());
        cfg.app_rules.truncate(64);
        cfg.widgets.opacity = cfg.widgets.opacity.clamp(110, 255);
        cfg.widgets.font_scale = cfg.widgets.font_scale.clamp(60, 200);
        for p in [
            &mut cfg.widgets.clock,
            &mut cfg.widgets.sysmon,
            &mut cfg.widgets.media,
            &mut cfg.widgets.visualizer,
            &mut cfg.widgets.desk,
            &mut cfg.widgets.note,
            &mut cfg.widgets.todo,
            &mut cfg.widgets.pomodoro,
            &mut cfg.widgets.network,
            &mut cfg.widgets.gpu,
            &mut cfg.widgets.dock,
            &mut cfg.widgets.photo,
        ] {
            if let Some(ref mut sc) = p.scale_override {
                *sc = (*sc).clamp(60, 200);
            }
            if let Some(ref mut op) = p.opacity_override {
                *op = (*op).clamp(110, 255);
            }
        }
        cfg.widgets.dock_items.truncate(MAX_DOCK_ITEMS);
        cfg.widgets.photo_caption = cfg.widgets.photo_caption.chars().take(48).collect();
        cfg.widget_presets.retain(|pr| !pr.name.trim().is_empty());
        cfg.widget_presets.truncate(MAX_WIDGET_PRESETS);
        cfg.widgets.desk_tab = cfg.widgets.desk_tab.min(2);
        cfg.widgets.pomodoro_minutes = cfg.widgets.pomodoro_minutes.clamp(1, 180);
        cfg.widgets.break_minutes = cfg.widgets.break_minutes.clamp(1, 60);
        if cfg.widgets.note_text.chars().count() > MAX_NOTE_CHARS {
            cfg.widgets.note_text = cfg.widgets.note_text.chars().take(MAX_NOTE_CHARS).collect();
        }
        cfg.widgets.todos.truncate(MAX_TODO_ITEMS);
        cfg.taskbar.corner_radius = cfg.taskbar.corner_radius.min(32);
        cfg.taskbar.margin_x = cfg.taskbar.margin_x.min(240);
        cfg.taskbar.margin_y = cfg.taskbar.margin_y.min(16);
        cfg.schedule.interval_minutes = cfg.schedule.interval_minutes.max(1);
        for slot in &mut cfg.schedule.time_slots {
            slot.start_hour = slot.start_hour.min(23);
            slot.start_minute = slot.start_minute.min(59);
        }
        cfg
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&config_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create config dir {}: {e}", parent.display()))?;
        }

        let content =
            toml::to_string_pretty(self).map_err(|e| format!("failed to serialize config: {e}"))?;
        let tmp_path = path.with_extension("toml.tmp");
        fs::write(&tmp_path, content)
            .map_err(|e| format!("failed to write temp config {}: {e}", tmp_path.display()))?;
        if let Err(e) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("failed to replace config {}: {e}", path.display()));
        }
        Ok(())
    }

    pub fn video_for_monitor(&self, index: usize) -> Option<&Path> {
        self.monitors
            .iter()
            .find(|m| m.index == index)
            .map(|m| m.video_path.as_path())
            .filter(|p| !p.as_os_str().is_empty())
    }

    pub fn set_monitor_video(&mut self, index: usize, path: PathBuf) {
        if let Some(entry) = self.monitors.iter_mut().find(|m| m.index == index) {
            entry.video_path = path;
        } else {
            self.monitors.push(MonitorConfig {
                index,
                video_path: path,
            });
            self.monitors.sort_by_key(|m| m.index);
        }
    }

    pub fn push_history(&mut self, path: PathBuf) {
        if path.as_os_str().is_empty() {
            return;
        }
        let target = path.to_string_lossy();
        self.history
            .retain(|p| !p.to_string_lossy().eq_ignore_ascii_case(&target));
        self.history.insert(0, path);
        self.history.truncate(MAX_HISTORY_ENTRIES);
    }

    pub fn remove_history(&mut self, path: &Path) {
        let target = path.to_string_lossy();
        self.history
            .retain(|p| !p.to_string_lossy().eq_ignore_ascii_case(&target));
    }

    pub fn list_wallpapers(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.wallpaper_dir) else {
            return Vec::new();
        };

        let mut files: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file() && is_supported_wallpaper(p))
            .collect();

        files.sort_by(|a, b| {
            let na = a
                .file_name()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let nb = b
                .file_name()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            na.cmp(&nb)
        });
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spec_toml_example() {
        let raw = r#"
wallpaper_dir = "C:\\Users\\User\\Videos\\Wallpapers"
pause_on_fullscreen = true
pause_on_maximized = true
pause_on_battery = true
sync_lockscreen = false
muted = true
volume = 30
start_on_boot = true

[[monitors]]
index = 0
video_path = "C:\\Users\\User\\Videos\\Wallpapers\\cyberpunk_loop.mp4"
"#;

        let parsed: Config = toml::from_str(raw).expect("spec toml should parse");
        assert_eq!(
            parsed.wallpaper_dir,
            PathBuf::from(r"C:\Users\User\Videos\Wallpapers")
        );
        assert!(parsed.pause_on_fullscreen);
        assert!(parsed.pause_on_maximized);
        assert!(parsed.pause_on_battery);
        assert!(!parsed.sync_lockscreen);
        assert!(parsed.muted);
        assert_eq!(parsed.volume, 30);
        assert!(parsed.start_on_boot);
        assert_eq!(
            parsed.video_for_monitor(0),
            Some(Path::new(
                r"C:\Users\User\Videos\Wallpapers\cyberpunk_loop.mp4"
            ))
        );

        let serialized = toml::to_string_pretty(&parsed).expect("should serialize");
        let reparsed: Config = toml::from_str(&serialized).expect("should reparse");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn defaults_and_supported_extensions() {
        let cfg: Config = toml::from_str("").expect("empty toml should use defaults");
        assert!(cfg.pause_on_fullscreen);
        assert!(cfg.pause_on_maximized);
        assert!(cfg.pause_on_battery);
        assert!(!cfg.sync_lockscreen);
        assert!(cfg.muted);
        assert_eq!(cfg.volume, 30);
        assert!(!cfg.start_on_boot);
        assert!(cfg.monitors.is_empty());

        assert!(is_supported_video(Path::new("loop.mp4")));
        assert!(is_supported_video(Path::new("clip.WEBM")));
        assert!(is_supported_video(Path::new("scene.Mkv")));
        assert!(is_supported_video(Path::new("anim.wmv")));
        assert!(is_supported_video(Path::new("demo.mov")));
        assert!(is_supported_video(Path::new("retro.avi")));
        assert!(!is_supported_video(Path::new("image.png")));
        assert!(!is_supported_video(Path::new("notes.txt")));
        assert!(!is_supported_video(Path::new("noext")));
    }

    #[test]
    fn set_monitor_video_updates_and_sorts() {
        let mut cfg = Config::default();
        cfg.set_monitor_video(1, PathBuf::from("b.mp4"));
        cfg.set_monitor_video(0, PathBuf::from("a.mp4"));
        cfg.set_monitor_video(1, PathBuf::from("c.mp4"));

        assert_eq!(cfg.monitors.len(), 2);
        assert_eq!(cfg.video_for_monitor(0), Some(Path::new("a.mp4")));
        assert_eq!(cfg.video_for_monitor(1), Some(Path::new("c.mp4")));
        assert_eq!(cfg.video_for_monitor(2), None);
    }

    #[test]
    fn validate_local_video_path_rejects_protocols_and_bad_ext() {
        assert!(validate_local_video_path(Path::new("http://evil.example/x.mp4")).is_err());
        assert!(validate_local_video_path(Path::new("avdevice://gdigrab:desktop")).is_err());
        assert!(validate_local_video_path(Path::new("C:\\Windows\\System32\\cmd.exe")).is_err());
        assert!(validate_local_video_path(Path::new("--config=evil")).is_err());
    }

    #[test]
    fn atomic_save_leaves_no_tmp_file() {
        let dir = std::env::temp_dir().join(format!("oxidewall_cfg_test_{}", std::process::id()));
        let cfg_file = dir.join("config.toml");
        let tmp_file = dir.join("config.toml.tmp");
        let mut cfg = Config::default();
        cfg.volume = 55;
        cfg.save_to(&cfg_file).expect("save should succeed");
        assert!(cfg_file.is_file());
        assert!(!tmp_file.exists());
        assert_eq!(Config::load_from(&cfg_file).volume, 55);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_dedupes_orders_and_caps() {
        let mut cfg = Config::default();
        cfg.push_history(PathBuf::from(r"C:\W\one.mp4"));
        cfg.push_history(PathBuf::from(r"C:\W\two.mp4"));
        cfg.push_history(PathBuf::from(r"c:\w\ONE.mp4"));
        assert_eq!(cfg.history.len(), 2);
        assert_eq!(cfg.history[0], PathBuf::from(r"c:\w\ONE.mp4"));
        assert_eq!(cfg.history[1], PathBuf::from(r"C:\W\two.mp4"));

        cfg.remove_history(Path::new(r"C:\W\one.mp4"));
        assert_eq!(cfg.history, vec![PathBuf::from(r"C:\W\two.mp4")]);

        for i in 0..(MAX_HISTORY_ENTRIES + 5) {
            cfg.push_history(PathBuf::from(format!(r"C:\W\item_{i}.mp4")));
        }
        assert_eq!(cfg.history.len(), MAX_HISTORY_ENTRIES);
        assert_eq!(
            cfg.history[0],
            PathBuf::from(format!(r"C:\W\item_{}.mp4", MAX_HISTORY_ENTRIES + 4))
        );
    }

    #[test]
    fn widgets_config_roundtrip_clamp_and_compat() {
        let mut cfg = Config::default();
        cfg.widgets.style = WidgetStyle::Mond;
        cfg.widgets.custom_accent = Some([12, 180, 255]);
        cfg.widgets.font_scale = 125;
        cfg.widgets.snap_to_grid = false;
        cfg.widgets.media.enabled = true;
        cfg.widgets.media.x = 512;
        cfg.widgets.media.y = 96;
        cfg.widgets.media.style_override = Some(WidgetStyle::Robik);
        assert_eq!(cfg.widgets.effective_style(&cfg.widgets.clock), WidgetStyle::Mond);
        assert_eq!(cfg.widgets.effective_style(&cfg.widgets.media), WidgetStyle::Robik);

        let dir = std::env::temp_dir().join(format!("oxidewall_wcfg_test_{}", std::process::id()));
        let cfg_file = dir.join("config.toml");
        cfg.save_to(&cfg_file).expect("save should succeed");
        let loaded = Config::load_from(&cfg_file);
        assert_eq!(loaded.widgets, cfg.widgets);

        // Backward compat + clamping
        std::fs::write(
            &cfg_file,
            r#"
[widgets]
style = "Cyber"
font_scale = 240
opacity = 20
"#,
        )
        .expect("write old toml");
        let clamped = Config::load_from(&cfg_file);
        assert_eq!(clamped.widgets.style, WidgetStyle::Cyber);
        assert_eq!(clamped.widgets.font_scale, 200);
        assert_eq!(clamped.widgets.opacity, 110);
        assert_eq!(clamped.widgets.custom_accent, None);
        assert!(clamped.widgets.snap_to_grid);
        assert!(!clamped.widgets.media.enabled);
        assert_eq!(clamped.widgets.effective_scale(&clamped.widgets.clock), 200);

        let mut custom = Config::default();
        custom.widgets.clock.scale_override = Some(140);
        custom.widgets.sysmon.scale_override = Some(75);
        assert_eq!(custom.widgets.effective_scale(&custom.widgets.clock), 140);
        assert_eq!(custom.widgets.effective_scale(&custom.widgets.sysmon), 75);
        assert_eq!(custom.widgets.effective_scale(&custom.widgets.media), 100);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_widget_overrides_resolve_and_clamp() {
        let mut cfg = Config::default();
        cfg.widgets.opacity = 200;
        cfg.widgets.custom_accent = Some([10, 20, 30]);
        cfg.widgets.visualizer.opacity_override = Some(150);
        cfg.widgets.visualizer.accent_override = Some([0, 255, 128]);
        cfg.widgets.visualizer.frameless_override = Some(true);
        cfg.widgets.visualizer.font_override = Some(WidgetFont::Georgia);

        assert_eq!(cfg.widgets.effective_opacity(&cfg.widgets.visualizer), 150);
        assert_eq!(cfg.widgets.effective_opacity(&cfg.widgets.clock), 200);
        assert_eq!(cfg.widgets.effective_accent(&cfg.widgets.visualizer), Some([0, 255, 128]));
        assert_eq!(cfg.widgets.effective_accent(&cfg.widgets.clock), Some([10, 20, 30]));
        assert!(cfg.widgets.effective_frameless(&cfg.widgets.visualizer, false));
        assert!(!cfg.widgets.effective_frameless(&cfg.widgets.clock, false));
        assert_eq!(cfg.widgets.effective_font(&cfg.widgets.visualizer), Some(WidgetFont::Georgia));
        assert_eq!(cfg.widgets.effective_font(&cfg.widgets.clock), None);

        let dir = std::env::temp_dir().join(format!("oxidewall_ov_test_{}", std::process::id()));
        let cfg_file = dir.join("config.toml");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            &cfg_file,
            r#"
[widgets.visualizer]
enabled = true
opacity_override = 10
scale_override = 250
"#,
        )
        .expect("write");
        let loaded = Config::load_from(&cfg_file);
        assert_eq!(loaded.widgets.visualizer.opacity_override, Some(110));
        assert_eq!(loaded.widgets.visualizer.scale_override, Some(200));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preset_apply_preserves_notes_and_todos() {
        let mut w = WidgetsConfig::default();
        w.note_text = "Keep this note".to_string();
        w.todos = vec![TodoItem {
            text: "Keep this task".to_string(),
            done: false,
        }];
        w.edit_mode = true;

        let preset = builtin_presets().into_iter().find(|p| p.name == "Cyber Gaming").unwrap();
        w.apply_preset_preserving_personal(&preset.widgets);

        assert_eq!(w.style, WidgetStyle::Cyber);
        assert!(!w.edit_mode);
        assert!(w.visualizer.enabled);
        assert_eq!(w.note_text, "Keep this note");
        assert_eq!(w.todos.len(), 1);
        assert_eq!(w.todos[0].text, "Keep this task");
    }

    #[test]
    fn media_thumbnail_and_visualizer_style_defaults_roundtrip() {
        let w = WidgetsConfig::default();
        assert!(w.media_show_thumbnail);
        assert_eq!(w.visualizer_colors, VisualizerColors::Skin);
        let mut cfg = Config::default();
        cfg.widgets.media_show_thumbnail = false;
        cfg.widgets.visualizer_mode = VisualizerMode::Wave;
        cfg.widgets.visualizer_colors = VisualizerColors::Aurora;
        let raw = toml::to_string(&cfg).expect("serialize");
        let back: Config = toml::from_str(&raw).expect("parse");
        assert!(!back.widgets.media_show_thumbnail);
        assert_eq!(back.widgets.visualizer_mode, VisualizerMode::Wave);
        assert_eq!(back.widgets.visualizer_colors, VisualizerColors::Aurora);
        assert!(VisualizerMode::ALL.len() == 6 && VisualizerMode::Orb.is_round());
    }

    #[test]
    fn standalone_widgets_default_and_clamp() {
        let dir = std::env::temp_dir().join(format!("oxidewall_bundlec_test_{}", std::process::id()));
        let cfg_file = dir.join("config.toml");
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(
            &cfg_file,
            r#"
[widgets.note]
enabled = true
scale_override = 240
opacity_override = 50
[widgets.todo]
enabled = true
[widgets.pomodoro]
enabled = true
opacity_override = 90
"#,
        )
        .expect("write");
        let loaded = Config::load_from(&cfg_file);
        assert!(loaded.widgets.note.enabled);
        assert!(loaded.widgets.todo.enabled);
        assert!(loaded.widgets.pomodoro.enabled);
        assert_eq!(loaded.widgets.note.scale_override, Some(200));
        assert_eq!(loaded.widgets.note.opacity_override, Some(110));
        assert_eq!(loaded.widgets.pomodoro.opacity_override, Some(110));
        assert!(!loaded.widgets.desk.enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn khmer_and_new_skins_config_roundtrip() {
        assert_eq!(WidgetStyle::ALL.len(), 18);
        assert!(WidgetFont::ALL.contains(&WidgetFont::LeelawadeeUI));
        assert!(WidgetFont::ALL.contains(&WidgetFont::MoolBoran));

        let mut cfg = Config::default();
        cfg.widgets.global_font = Some(WidgetFont::MoolBoran);
        cfg.widgets.khmer_numerals = true;
        for &st in &[
            WidgetStyle::Summer,
            WidgetStyle::Minecraft,
            WidgetStyle::Y2K,
            WidgetStyle::Pop,
            WidgetStyle::LoFi,
            WidgetStyle::Nordic,
        ] {
            cfg.widgets.style = st;
            let raw = toml::to_string(&cfg).expect("serialize");
            let back: Config = toml::from_str(&raw).expect("parse");
            assert_eq!(back.widgets.style, st);
            assert_eq!(back.widgets.global_font, Some(WidgetFont::MoolBoran));
            assert!(back.widgets.khmer_numerals);
        }

        // Preset application preserves global Khmer font & numeral preferences.
        let preset = builtin_presets()
            .into_iter()
            .find(|p| p.name == "Summer Coast")
            .unwrap();
        cfg.widgets.apply_preset_preserving_personal(&preset.widgets);
        assert_eq!(cfg.widgets.style, WidgetStyle::Summer);
        assert_eq!(cfg.widgets.global_font, Some(WidgetFont::MoolBoran));
        assert!(cfg.widgets.khmer_numerals);
        assert_eq!(
            cfg.widgets.effective_font(&cfg.widgets.clock),
            Some(WidgetFont::MoolBoran)
        );
    }

    #[test]
    fn dock_orientation_and_label_from_path() {
        let mut cfg = Config::default();
        assert_eq!(cfg.widgets.dock_orientation, DockOrientation::Horizontal);
        cfg.widgets.dock_orientation = DockOrientation::Vertical;
        let raw = toml::to_string(&cfg).expect("serialize");
        let back: Config = toml::from_str(&raw).expect("parse");
        assert_eq!(back.widgets.dock_orientation, DockOrientation::Vertical);

        // Preset preserves dock orientation
        let preset = builtin_presets().into_iter().next().unwrap();
        cfg.widgets.apply_preset_preserving_personal(&preset.widgets);
        assert_eq!(cfg.widgets.dock_orientation, DockOrientation::Vertical);

        assert_eq!(dock_label_from_path(Path::new(r"C:\Apps\Discord.exe")), "Discord");
        assert_eq!(dock_label_from_path(Path::new(r"C:\Links\Visual Studio Code.lnk")), "Visual Studio ");
        assert_eq!(dock_label_from_path(Path::new(r"C:\")), "C:");
    }
}
