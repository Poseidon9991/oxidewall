<p align="center">
  <img src="assets/logo/oxidewall-app-icon.svg" alt="OxideWall logo" width="112" height="112" />
</p>

<h1 align="center">OxideWall</h1>

<p align="center">
  A lightweight live wallpaper engine and desktop widget suite for Windows 10 and 11, written in Rust.
</p>

<p align="center">
  <img src="assets/screenshots/desktop-demo.jpg" alt="OxideWall running on a Windows desktop with Mond clock, Minimal media controls from Brave, mirrored audio visualizer bars, GPU monitor, and system monitor" width="100%" />
</p>

<p align="center">
  <sub>Live desktop capture with the Mond clock, Minimal media controls reading playback from Brave, live mirrored FFT audio bars, GPU load and VRAM readout, and CPU, RAM, and drive space.</sub>
</p>

OxideWall plays local videos and sandboxed HTML wallpapers behind Windows desktop icons, styles the Windows 11 taskbar, and renders 12 native desktop widgets across 18 skins with Khmer font and numeral support. It does not ship `libmpv`, `ffmpeg`, or Electron. The Inno Setup installer is 4.33 MB.

## Showcase

### Control panel

<p align="center">
  <img src="assets/screenshots/control-panel.png" alt="OxideWall control panel showing Library, Widgets, Taskbar, History, Schedule, and Settings navigation" width="100%" />
</p>

### All 18 unique widget skins

<p align="center">
  <img src="assets/screenshots/skins-showcase.png" alt="All eighteen OxideWall widget skins showing unique Clock and System Monitor designs" width="100%" />
</p>

### Khmer numerals, dates, and fonts on any skin

<p align="center">
  <img src="assets/screenshots/khmer-showcase.png" alt="Khmer numerals, weekdays, months, and fonts rendered across Mond, Summer, Minecraft, and Y2K skins" width="100%" />
</p>

### Audio visualizer modes (6 modes × 4 color palettes)

<p align="center">
  <img src="assets/screenshots/visualizer-modes.png" alt="OxideWall six-mode WASAPI loopback audio visualizer: Bars, Mirror, Wave, Dots, Ring, and Orb" width="100%" />
</p>

### Windows 11 taskbar styling

<p align="center">
  <img src="assets/screenshots/taskbar-showcase.png" alt="Live Windows 11 26H2 taskbar capture across Clear, Blur, Acrylic, Tinted, Clear + Soft Pill, and Restored states" width="100%" />
</p>

## What is inside

### Video and web wallpaper engine

- **Native video playback.** `src/player/mf.rs` decodes local video files (`.mp4`, `.webm`, `.mkv`, `.mov`, `.wmv`, `.avi`) with Windows Media Foundation, Direct3D 11, DXGI, and DirectComposition. It prefers the lowest-VRAM hardware adapter by default so discrete gaming GPUs stay free.
- **1080p optimizer.** `src/optimizer.rs` transcodes high-resolution source videos down to 1080p using Media Foundation's `VideoProcessorMFT`.
- **Sandboxed web wallpapers.** `src/player/web.rs` hosts local `.html` and `.htm` scenes inside WebView2 with a virtual host mapping, blocked remote network access, blocked filesystem access, and a configurable FPS cap (`15`, `30`, `60`, or unlimited). WebView2 only loads when you pick an HTML wallpaper.
- **Multi-monitor layouts.** `src/win32/monitor.rs` supports per-monitor, clone, and span modes.
- **Playback rules and scheduling.** `src/win32/watcher.rs` and `src/scheduler.rs` pause playback on fullscreen windows, maximized windows, or battery power. You can also add per-app rules (`Pause`, `KeepRunning`, or `Mute`), rotating playlists, and time-of-day slots.
- **Fast boot continuity.** `src/lockscreen.rs` saves frame 0 of your active video as both the static Windows desktop wallpaper and the lock screen image so restarts show no sudden jump before motion begins.

### Twelve native desktop widgets

Widgets render with a pure-Rust premultiplied BGRA canvas (`RgbaCanvas` in `src/widgets.rs`) and `UpdateLayeredWindow` for per-pixel alpha transparency. Hidden widgets use 0% CPU. None of them load WebView2.

| Widget | What it displays or does |
| --- | --- |
| Clock and date | 12-hour or 24-hour time, optional seconds, day, and date. Click-through when locked. |
| System monitor | Live CPU load, RAM usage, and fixed-drive storage (`C:`, `D:`, up to four drives, auto-scaled in GB or TB). |
| Media (Now Playing) | Windows SMTC session metadata from Brave, Chrome, Edge, Firefox, Spotify, or VLC, with previous, play or pause, and next buttons plus an optional toggleable album or video thumbnail (`media_show_thumbnail`). |
| Audio visualizer | WASAPI loopback capture fed into a pure-Rust 512-point Hann-windowed radix-2 Cooley-Tukey FFT mapped to 24 logarithmic bands. Supports 6 modes (`Bars`, `Mirror`, `Wave`, `Dots`, `Ring`, `Orb`) and 4 palettes (`Skin`, `Rainbow`, `Sunset`, `Aurora`), and sends zero frame updates during silence. |
| Network speed | Live download and upload rates plus a 28-point dual sparkline from 64-bit `GetIfTable2` counters. |
| GPU and VRAM | Adapter name, GPU utilization, dedicated VRAM usage, and NVIDIA temperature via runtime-loaded `nvml.dll`. Falls back to DXGI and PDH 3D counters on AMD and Intel. |
| Shortcut dock | Up to eight clickable launcher buttons in **Horizontal** or **Vertical** layout that open apps or folders through `ShellExecuteW` on click only. Supports native drag-and-drop (`WM_DROPFILES` onto the desktop dock or dropping `.exe`/`.lnk`/folders into the control panel) and item reordering. |
| Sticky photo card | Local `.png`, `.jpg`, `.jpeg`, `.webp`, `.bmp`, or `.gif` images decoded through Windows Imaging Component (WIC) in premultiplied BGRA32, preserving PNG alpha cutouts. Optional caption. |
| Quick note | Standalone multiline scratchpad synced with the Desk Hub. |
| To-do list | Standalone checklist with completion counter, toggle, delete, and add input synced with the Desk Hub. |
| Pomodoro timer | Standalone focus and break timer rendered with per-pixel alpha so frameless skins draw no background box. |
| Desk hub | Single tabbed card combining notes, to-do items, and the Pomodoro timer. |

### Eighteen widget skins

Every skin uses its own display font face, layout geometry, and procedural artwork. You can set a global font across all widgets or override the skin, font, frame mode (`Default`, `Card`, or `Frameless`), scale (`60%` to `200%`), opacity (`43%` to `100%`), and accent color per widget.

- **Obsidian.** `Segoe UI` rounded control card with circular gauges and clean storage bars.
- **Mond.** `Bahnschrift` frameless uppercase typography with optical pixel centering.
- **Robik.** `Trebuchet MS` card with a clipped gradient top ribbon, split stacked clock, vertical equalizer meters, and a vinyl media emblem.
- **Minimal.** `Segoe UI Light` and `Corbel` frameless layout with hairline progress bars and unboxed media glyphs.
- **Cyber HUD.** `Impact` and `Consolas` chamfered panel with scanlines, corner brackets, and segmented LED meters.
- **Retro CRT.** `Consolas` double-bordered amber terminal with recessed screen wells and block meters.
- **Neon.** `Candara` violet-to-cyan gradient card with a circular seconds dial and a progress ring around the play button.
- **Sakura.** `Georgia` and `Yu Gothic UI` Japanese Ema card with a vertical crimson Kanji seal, blossom seconds pillar, 180° folding-fan gauges, and pill drive cards.
- **Manga.** `Segoe Print` and `Yu Gothic UI` light comic strip with a crimson spine, speech-bubble seconds callout, and a two-panel black-ink stat grid.
- **Mecha.** `OCR A Extended` and `Consolas` gunmetal cockpit with hazard stripes, telemetry seconds sidebar, and a 2×2 tactical cockpit module matrix.
- **Ghibli.** `Palatino Linotype` storybook double-gold frame with a 180° golden sun-arch pocket watch, vertical botanical apothecary vials, and a parchment drive ledger.
- **Vapor.** `Century Gothic` retro 80s Win95 synthwave window with a gradient titlebar, centered horizon clock, arcade LED counters, and a receding cyan grid.
- **Summer.** `Arial Rounded MT Bold` and `Calibri` tropical beach boarding pass with transparent semicircular edge notches, sun dial, 180° coastal tide arcs, and layered waves.
- **Minecraft.** `Lucida Console` and `Consolas` 3D stone-beveled inventory panel with a pixel grass rim, recessed Overworld clock slot, HP/Armor pixel cells, and hotbar durability drive slots.
- **Y2K.** `Verdana` and `Tahoma` liquid chrome MP3 capsule (`r=24` pill shell) with an icy pill LCD screen, metallic seconds bubble, vertical glossy glass tubes, and starbursts.
- **Pop Art.** `Arial Black` and `Franklin Gothic Medium` Warhol split-poster with Ben-Day polka dots, hot-pink offset shadow, and a 2×2 color-block quadrant grid.
- **Lo-Fi.** `Cambria` and `Calibri` rainy indigo windowpane with desk-lamp glow, twin cassette tape spindles, and analog studio mixer fader knobs.
- **Nordic.** `Franklin Gothic Book` Scandinavian architectural grid card (`r=6`) with a left frost stitch, split footer clock, and two-column minimalist data ledger.

### Khmer typography and numerals

Khmer works independently of the active skin—you can keep any layout (`Mond`, `Summer`, `Minecraft`, `Y2K`, and the rest) while switching fonts or numerals:

- **Four Windows Khmer fonts.** Select `Leelawadee UI`, `Khmer UI`, `DaunPenh`, or `MoolBoran` as a global font (`global_font`) or per-widget override.
- **Khmer numerals and dates.** Enabling `khmer_numerals` renders digits as `០-៩` plus Khmer weekdays and months across widgets without changing the skin artwork.
- **Shaping and sizing safeguards.** When text contains Khmer glyphs on a non-Khmer skin font, `RgbaCanvas::draw_alpha_text` switches to `Leelawadee UI` and zeroes `SetTextCharacterExtra` so Uniscribe keeps coeng subscripts and vowel signs intact. `MoolBoran` and `DaunPenh` receive a `1.42x` optical height boost, and `MoolBoran` drops faux-bold on small labels to stay crisp.

### Windows 11 taskbar styling

`src/win32/taskbar.rs` and the companion pure-Rust XAML diagnostics TAP DLL (`tap/src/lib.rs`, `oxidewall_tap.dll`) style the live Windows 11 taskbar without restarting Explorer:

- **Five appearance modes.** `Default`, `Clear`, `Blur`, `Acrylic`, and `Tinted` with configurable RGB tint color and alpha.
- **Floating rounded dock.** Optional `floating` mode with adjustable `corner_radius`, `margin_x`, and `margin_y` via `SetWindowRgn`.
- **Dynamic maximized override.** Switch to a separate taskbar appearance automatically when a window is maximized (`dynamic_maximized`).
- **Clean restore and upgrades.** Disabling taskbar styling restores stock appearance. Inno Setup uses `CloseApplicationsFilter=*.exe` plus in-place NTFS rename so upgrades never prompt to close Windows Explorer.

### Layout tools and presets

- **Interactive 16:9 preview.** Drag any enabled widget inside the **Widgets** page preview to position it against your primary monitor resolution with optional 16-pixel grid snapping.
- **Presets.** Ships with six built-in presets (`Clean Mond`, `Cyber Gaming`, `Sunset Robik`, `Study Focus`, `Summer Coast`, `Minecraft Desk`), custom save and delete slots (up to 20), and JSON or TOML import and export. Applying a preset keeps your notes, to-do items, dock shortcuts, photo, global font, and Khmer numeral setting.

## How it works

OxideWall runs as a single binary (`oxidewall.exe`) that serves two roles. Running it normally opens the control panel built with `eframe` and `egui`. Running it with `--daemon` starts the background wallpaper and widget service, connects to the Windows tray, and exposes a named pipe at `\\.\pipe\oxidewall_ipc` for live commands.

```text
oxidewall.exe (control panel)
        |
        | JSON lines over \\.\pipe\oxidewall_ipc
        v
oxidewall.exe --daemon (background service)
  |- src/win32/desktop.rs   Attaches player windows to WorkerW behind desktop icons
  |- src/player/mf.rs       D3D11 + DXGI + DirectComposition + Media Foundation video loop
  |- src/player/web.rs      Sandboxed WebView2 host for local HTML wallpapers
  |- src/win32/watcher.rs   Tracks fullscreen apps, maximized windows, battery, and app rules
  |- src/win32/taskbar.rs   Controls taskbar modes, floating dock region, and TAP shared memory
  |- tap/src/lib.rs         In-process Windows 11 XAML TAP DLL (`oxidewall_tap.dll`)
  |- src/scheduler.rs       Drives playlist rotation and time-of-day switching
  |- src/widgets.rs         Pure-Rust RgbaCanvas renderer and Win32 layered widget windows
  |- src/audio.rs           WASAPI loopback capture and 512-point FFT thread
  |- src/media.rs           Windows SMTC session listener and transport commands
  |- src/telemetry.rs       GetIfTable2 network, NVML/DXGI/PDH GPU, WIC photo, ShellExecuteW dock
  |- src/lockscreen.rs      Copies video frame 0 to static desktop wallpaper and lock screen
  `- src/config.rs          TOML config load, validation, clamping, and preset storage
```

### Desktop attachment and rendering

On Windows, desktop icons live inside a `SHELLDLL_DefView` window. `src/win32/desktop.rs` sends `0x052C` to `Progman` so Explorer spawns a `WorkerW` layer behind the icons, then parents each wallpaper swap chain or WebView2 window inside that layer. Desktop widgets stay as independent layered tool windows pinned to `HWND_BOTTOM`, above the wallpaper and below normal app windows.

### Low resource design

- No bundled media engine or browser binary. Every decoder uses Windows built-in APIs.
- No continuous polling of audio or web runtimes when those widgets or wallpapers are disabled.
- The occlusion watcher pauses playback and freezes telemetry ticks when a fullscreen or maximized window hides the desktop.
- Config lives locally in `%APPDATA%\OxideWall\config.toml` with bounds clamping on load and no outbound telemetry.

## Build from source

Requirements:

- Windows 10 or Windows 11 (x64).
- Rust toolchain (stable, MSVC target).
- Optional: Inno Setup 6 to compile the Windows installer.

Clone the repository and build a release binary:

```powershell
git clone https://github.com/Poseidon9991/oxidewall.git
cd oxidewall
cargo build --release
```

Run the unit tests:

```powershell
cargo test
```

Start the app:

```powershell
.\target\release\oxidewall.exe
```

Build the per-user Windows installer (`dist\OxideWall-Setup-0.1.0.exe`):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File installer\build-installer.ps1
```

The installer deploys to `%LOCALAPPDATA%\Programs\OxideWall`, adds a startup entry under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\OxideWall`, creates Start Menu shortcuts, and stops any running `oxidewall.exe` before upgrading or uninstalling.

## Regenerating the codebase facts

Use these commands to confirm the counts referenced in this document:

```powershell
cargo test --quiet
```

The suite reports 45 passed, 0 failed, and 1 ignored (`transcodes_local_4k_video_to_1080p`, which expects a local 4K sample).

## Project layout

```text
assets/logo/          Final SVG symbol and app icon variants
assets/screenshots/   README showcase captures (desktop, UI, skins, Khmer, visualizer, taskbar)
assets/               Compiled ICO and raw RGBA icons embedded by build.rs
installer/            Inno Setup script and PowerShell build script
src/player/           Media Foundation video engine and WebView2 host
src/ui/               eframe control panel and custom vector icons
src/win32/            WorkerW attachment, monitor math, occlusion watcher, taskbar control
src/                  Daemon, IPC, widgets, audio FFT, telemetry, media, scheduler, config
tap/                  Pure-Rust Windows 11 XAML TAP DLL (oxidewall_tap.dll)
```

## Notes and limitations

- Multi-monitor `Clone` and `Span` paths are implemented against Win32 virtual screen bounds but have only been exercised on a single-display setup so far.
- Proprietary Wallpaper Engine `.pkg` scenes and Live2D runtimes are not supported.
- GPU temperature requires `nvml.dll` from an NVIDIA driver installation. AMD and Intel GPUs report load and VRAM through DXGI and PDH without temperature.
