use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::{DataReader, IInputStream};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::telemetry::{decode_image_bytes_wic, DecodedPhoto};

pub const WM_APP_MEDIA_UPDATE: u32 = WM_APP + 6;
const MAX_THUMB_STREAM_BYTES: u32 = 8 * 1024 * 1024;
const MAX_THUMB_FETCH_TRIES: u32 = 6;

/// Cover art decoded to premultiplied BGRA. Equality compares only the content id so
/// snapshot comparisons never walk pixel data.
#[derive(Clone)]
pub struct MediaThumb {
    pub id: u64,
    pub photo: DecodedPhoto,
}

impl PartialEq for MediaThumb {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for MediaThumb {}

impl std::fmt::Debug for MediaThumb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MediaThumb({}x{}, id={})", self.photo.w, self.photo.h, self.id)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaSnapshot {
    pub has_session: bool,
    pub title: String,
    pub artist: String,
    pub source_app: String,
    pub is_playing: bool,
    pub position_secs: u32,
    pub duration_secs: u32,
    pub thumb: Option<Arc<MediaThumb>>,
}

impl MediaSnapshot {
    #[allow(dead_code)]
    pub fn progress_fraction(&self) -> f32 {
        progress_fraction(self.position_secs, self.duration_secs)
    }
}

pub fn progress_fraction(position_secs: u32, duration_secs: u32) -> f32 {
    if duration_secs == 0 {
        return 0.0;
    }
    (position_secs as f32 / duration_secs as f32).clamp(0.0, 1.0)
}

pub fn prettify_source_app(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("spotify") {
        return "Spotify".to_string();
    }
    if lower.contains("chrome") {
        return "Chrome".to_string();
    }
    if lower.contains("msedge") || lower.contains("edge") {
        return "Edge".to_string();
    }
    if lower.contains("firefox") {
        return "Firefox".to_string();
    }
    if lower.contains("vlc") {
        return "VLC".to_string();
    }
    if lower.contains("youtube") {
        return "YouTube".to_string();
    }
    if lower.contains("applemusic") || lower.contains("itunes") {
        return "Apple Music".to_string();
    }
    if lower.contains("musicbee") {
        return "MusicBee".to_string();
    }
    if lower.contains("foobar") {
        return "foobar2000".to_string();
    }
    if lower.contains("zune") || lower.contains("mediaplayer") {
        return "Media Player".to_string();
    }

    let trimmed = raw
        .rsplit(['\\', '/', '!'])
        .next()
        .unwrap_or(raw)
        .trim();
    let no_ext = trimmed
        .strip_suffix(".exe")
        .or_else(|| trimmed.strip_suffix(".EXE"))
        .unwrap_or(trimmed);
    let clean = no_ext
        .split('.')
        .next()
        .unwrap_or(no_ext)
        .replace(['_', '-'], " ");
    let clean = clean.trim();
    if clean.is_empty() {
        "Media".to_string()
    } else {
        clean.chars().take(24).collect()
    }
}

#[derive(Debug, Clone, Copy)]
pub enum MediaCommand {
    TogglePlayPause,
    Next,
    Previous,
}

enum WorkerMsg {
    Command(MediaCommand),
    Wake,
}

pub struct MediaController {
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    want_thumb: Arc<AtomicBool>,
    snapshot: Arc<Mutex<MediaSnapshot>>,
    cmd_tx: Option<mpsc::Sender<WorkerMsg>>,
    join: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct ThumbState {
    key: String,
    thumb: Option<Arc<MediaThumb>>,
    tries: u32,
}

fn fetch_thumbnail(
    props: &GlobalSystemMediaTransportControlsSessionMediaProperties,
    key: &str,
) -> Option<MediaThumb> {
    let reference = props.Thumbnail().ok()?;
    let stream = reference.OpenReadAsync().ok()?.get().ok()?;
    let size = u32::try_from(stream.Size().ok()?).ok()?;
    if size == 0 || size > MAX_THUMB_STREAM_BYTES {
        return None;
    }
    let input: IInputStream = stream.cast().ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    let loaded = reader.LoadAsync(size).ok()?.get().ok()?;
    if loaded == 0 {
        return None;
    }
    let mut buf = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut buf).ok()?;
    let photo = decode_image_bytes_wic(&buf, 320, 320).ok()?;
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    buf.len().hash(&mut hasher);
    Some(MediaThumb {
        id: hasher.finish(),
        photo,
    })
}

struct TimelineTracker {
    track_key: String,
    base_pos_secs: u32,
    duration_secs: u32,
    is_playing: bool,
    captured_at: Instant,
}

impl TimelineTracker {
    fn new() -> Self {
        Self {
            track_key: String::new(),
            base_pos_secs: 0,
            duration_secs: 0,
            is_playing: false,
            captured_at: Instant::now(),
        }
    }

    fn update(
        &mut self,
        track_key: &str,
        reported_pos: u32,
        reported_dur: u32,
        is_playing: bool,
    ) -> u32 {
        let now = Instant::now();
        let changed = self.track_key != track_key
            || self.base_pos_secs != reported_pos
            || self.duration_secs != reported_dur
            || self.is_playing != is_playing;

        if changed {
            self.track_key = track_key.to_string();
            self.base_pos_secs = reported_pos;
            self.duration_secs = reported_dur;
            self.is_playing = is_playing;
            self.captured_at = now;
        }

        let pos = if self.is_playing {
            let elapsed = now.saturating_duration_since(self.captured_at).as_secs() as u32;
            self.base_pos_secs.saturating_add(elapsed)
        } else {
            self.base_pos_secs
        };

        if self.duration_secs > 0 {
            pos.min(self.duration_secs)
        } else {
            pos
        }
    }
}

fn pick_session(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
) -> Option<GlobalSystemMediaTransportControlsSession> {
    let current = manager.GetCurrentSession().ok();
    if let Some(ref s) = current {
        if let Ok(info) = s.GetPlaybackInfo() {
            if let Ok(status) = info.PlaybackStatus() {
                if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing {
                    return current;
                }
            }
        }
    }

    if let Ok(sessions) = manager.GetSessions() {
        if let Ok(count) = sessions.Size() {
            for i in 0..count {
                if let Ok(s) = sessions.GetAt(i) {
                    if let Ok(info) = s.GetPlaybackInfo() {
                        if let Ok(status) = info.PlaybackStatus() {
                            if status
                                == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing
                            {
                                return Some(s);
                            }
                        }
                    }
                }
            }
        }
    }

    current
}

fn read_snapshot(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    tracker: &mut TimelineTracker,
    want_thumb: bool,
    thumb_state: &mut ThumbState,
) -> MediaSnapshot {
    let Some(session) = pick_session(manager) else {
        tracker.track_key.clear();
        thumb_state.key.clear();
        thumb_state.thumb = None;
        return MediaSnapshot::default();
    };

    let source_app = session
        .SourceAppUserModelId()
        .ok()
        .map(|h| prettify_source_app(&h.to_string()))
        .unwrap_or_else(|| "Media".to_string());

    let props = session
        .TryGetMediaPropertiesAsync()
        .and_then(|op| op.get())
        .ok();
    let (title, artist) = match props {
        Some(ref props) => {
            let t = props
                .Title()
                .ok()
                .map(|h| h.to_string().trim().to_string())
                .unwrap_or_default();
            let mut a = props
                .Artist()
                .ok()
                .map(|h| h.to_string().trim().to_string())
                .unwrap_or_default();
            if a.is_empty() {
                a = props
                    .AlbumArtist()
                    .ok()
                    .map(|h| h.to_string().trim().to_string())
                    .unwrap_or_default();
            }
            (t, a)
        }
        None => (String::new(), String::new()),
    };

    let is_playing = session
        .GetPlaybackInfo()
        .and_then(|i| i.PlaybackStatus())
        .map(|st| st == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
        .unwrap_or(false);

    let (reported_pos, reported_dur) = match session.GetTimelineProperties() {
        Ok(tl) => {
            let start = tl.StartTime().map(|d| d.Duration).unwrap_or(0);
            let end = tl.EndTime().map(|d| d.Duration).unwrap_or(0);
            let pos = tl.Position().map(|d| d.Duration).unwrap_or(0);
            let dur_s = ((end.saturating_sub(start)).max(0) / 10_000_000) as u32;
            let pos_s = ((pos.saturating_sub(start)).max(0) / 10_000_000) as u32;
            (pos_s, dur_s)
        }
        Err(_) => (0, 0),
    };

    let key = format!("{source_app}\0{title}\0{artist}");
    let position_secs = tracker.update(&key, reported_pos, reported_dur, is_playing);

    if want_thumb {
        if thumb_state.key != key {
            thumb_state.key = key.clone();
            thumb_state.thumb = None;
            thumb_state.tries = 0;
        }
        if thumb_state.thumb.is_none() && thumb_state.tries < MAX_THUMB_FETCH_TRIES {
            thumb_state.tries += 1;
            if let Some(ref p) = props {
                thumb_state.thumb = fetch_thumbnail(p, &key).map(Arc::new);
            }
        }
    } else {
        thumb_state.key.clear();
        thumb_state.thumb = None;
        thumb_state.tries = 0;
    }

    MediaSnapshot {
        has_session: true,
        title: if title.is_empty() {
            source_app.clone()
        } else {
            title
        },
        artist,
        source_app,
        is_playing,
        position_secs,
        duration_secs: reported_dur,
        thumb: thumb_state.thumb.clone(),
    }
}

fn execute_command(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    cmd: MediaCommand,
) {
    let Some(session) = pick_session(manager) else {
        return;
    };
    match cmd {
        MediaCommand::TogglePlayPause => {
            if let Ok(op) = session.TryTogglePlayPauseAsync() {
                let _ = op.get();
            }
        }
        MediaCommand::Next => {
            if let Ok(op) = session.TrySkipNextAsync() {
                let _ = op.get();
            }
        }
        MediaCommand::Previous => {
            if let Ok(op) = session.TrySkipPreviousAsync() {
                let _ = op.get();
            }
        }
    }
}

impl MediaController {
    pub fn new(control_hwnd: HWND) -> Self {
        let active = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let want_thumb = Arc::new(AtomicBool::new(false));
        let snapshot = Arc::new(Mutex::new(MediaSnapshot::default()));
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerMsg>();

        let active_w = Arc::clone(&active);
        let stop_w = Arc::clone(&stop);
        let want_thumb_w = Arc::clone(&want_thumb);
        let snap_w = Arc::clone(&snapshot);
        let hwnd_raw = control_hwnd.0 as isize;

        let join = thread::spawn(move || unsafe {
            let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mut manager: Option<GlobalSystemMediaTransportControlsSessionManager> = None;
            let mut tracker = TimelineTracker::new();
            let mut thumb_state = ThumbState::default();
            let mut last_snap = MediaSnapshot::default();
            let mut retry_after = Instant::now();

            while !stop_w.load(Ordering::SeqCst) {
                let is_active = active_w.load(Ordering::SeqCst);
                let timeout = if is_active {
                    Duration::from_millis(500)
                } else {
                    Duration::from_secs(2)
                };

                let mut got_cmd = false;
                match cmd_rx.recv_timeout(timeout) {
                    Ok(WorkerMsg::Command(cmd)) => {
                        got_cmd = true;
                        if manager.is_none() {
                            if let Ok(op) =
                                GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
                            {
                                manager = op.get().ok();
                            }
                        }
                        if let Some(ref mgr) = manager {
                            execute_command(mgr, cmd);
                        }
                    }
                    Ok(WorkerMsg::Wake) => {}
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }

                if stop_w.load(Ordering::SeqCst) {
                    break;
                }

                if !active_w.load(Ordering::SeqCst) && !got_cmd {
                    continue;
                }

                if manager.is_none() && Instant::now() >= retry_after {
                    match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
                        .and_then(|op| op.get())
                    {
                        Ok(mgr) => manager = Some(mgr),
                        Err(_) => retry_after = Instant::now() + Duration::from_secs(3),
                    }
                }

                if let Some(ref mgr) = manager {
                    let next = read_snapshot(
                        mgr,
                        &mut tracker,
                        want_thumb_w.load(Ordering::SeqCst),
                        &mut thumb_state,
                    );
                    if next != last_snap {
                        last_snap = next.clone();
                        if let Ok(mut guard) = snap_w.lock() {
                            *guard = next;
                        }
                        let _ = PostMessageW(
                            HWND(hwnd_raw as *mut _),
                            WM_APP_MEDIA_UPDATE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }

            drop(manager);
            if com_hr.is_ok() {
                CoUninitialize();
            }
        });

        Self {
            active,
            stop,
            want_thumb,
            snapshot,
            cmd_tx: Some(cmd_tx),
            join: Some(join),
        }
    }

    pub fn set_want_thumbnail(&self, want: bool) {
        let prev = self.want_thumb.swap(want, Ordering::SeqCst);
        if want && !prev {
            if let Some(ref tx) = self.cmd_tx {
                let _ = tx.send(WorkerMsg::Wake);
            }
        }
    }

    pub fn set_active(&self, active: bool) {
        let prev = self.active.swap(active, Ordering::SeqCst);
        if active && !prev {
            if let Some(ref tx) = self.cmd_tx {
                let _ = tx.send(WorkerMsg::Wake);
            }
        }
    }

    pub fn snapshot(&self) -> MediaSnapshot {
        self.snapshot
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn send_command(&self, cmd: MediaCommand) {
        if let Some(ref tx) = self.cmd_tx {
            let _ = tx.send(WorkerMsg::Command(cmd));
        }
    }
}

impl Drop for MediaController {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.active.store(false, Ordering::SeqCst);
        self.cmd_tx.take();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prettify_source_app_maps_common_apps() {
        assert_eq!(prettify_source_app("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(prettify_source_app("chrome.exe"), "Chrome");
        assert_eq!(prettify_source_app("MSEdge"), "Edge");
        assert_eq!(prettify_source_app("MozillaFirefox.exe"), "Firefox");
        assert_eq!(prettify_source_app("C:\\Program Files\\VideoLAN\\VLC\\vlc.exe"), "VLC");
        assert_eq!(prettify_source_app("Custom_App.exe"), "Custom App");
        assert_eq!(prettify_source_app(""), "Media");
    }

    #[test]
    fn progress_fraction_handles_bounds() {
        assert_eq!(progress_fraction(0, 0), 0.0);
        assert_eq!(progress_fraction(10, 0), 0.0);
        assert!((progress_fraction(50, 100) - 0.5).abs() < 0.001);
        assert_eq!(progress_fraction(150, 100), 1.0);
    }
}
