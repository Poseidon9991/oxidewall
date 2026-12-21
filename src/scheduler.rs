use std::path::{Path, PathBuf};

use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::config::TimeSlot;

pub fn current_local_hm() -> (u8, u8) {
    let st = unsafe { GetLocalTime() };
    (st.wHour as u8, st.wMinute as u8)
}

/// Returns the active time-of-day slot video for `(hour, minute)`.
/// Handles midnight wrap-around (e.g., a 21:00 slot stays active at 02:00 until 06:00).
pub fn pick_time_of_day_video(slots: &[TimeSlot], hour: u8, minute: u8) -> Option<&Path> {
    let valid: Vec<&TimeSlot> = slots
        .iter()
        .filter(|s| !s.video_path.as_os_str().is_empty())
        .collect();
    if valid.is_empty() {
        return None;
    }

    let now_min = (hour.min(23) as u16) * 60 + (minute.min(59) as u16);

    let mut sorted = valid;
    sorted.sort_by_key(|s| (s.start_hour.min(23) as u16) * 60 + (s.start_minute.min(59) as u16));

    // Latest slot whose start <= now; otherwise wrap to the last slot of the previous day.
    let mut chosen = *sorted.last()?;
    for slot in sorted {
        let slot_min = (slot.start_hour.min(23) as u16) * 60 + (slot.start_minute.min(59) as u16);
        if slot_min <= now_min {
            chosen = slot;
        }
    }

    Some(chosen.video_path.as_path())
}

/// Advances cyclically to the next video in `playlist`.
pub fn next_playlist_video<'a>(
    playlist: &'a [PathBuf],
    current: Option<&Path>,
) -> Option<&'a Path> {
    if playlist.is_empty() {
        return None;
    }
    if let Some(cur) = current {
        let cur_s = cur.to_string_lossy();
        if let Some(pos) = playlist
            .iter()
            .position(|p| p.to_string_lossy().eq_ignore_ascii_case(&cur_s))
        {
            return Some(playlist[(pos + 1) % playlist.len()].as_path());
        }
    }
    Some(playlist[0].as_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_of_day_handles_wrap_around() {
        let slots = vec![
            TimeSlot {
                start_hour: 18,
                start_minute: 0,
                video_path: PathBuf::from("sunset.mp4"),
            },
            TimeSlot {
                start_hour: 6,
                start_minute: 30,
                video_path: PathBuf::from("morning.mp4"),
            },
            TimeSlot {
                start_hour: 21,
                start_minute: 0,
                video_path: PathBuf::from("night.mp4"),
            },
        ];

        assert_eq!(
            pick_time_of_day_video(&slots, 2, 0),
            Some(Path::new("night.mp4"))
        );
        assert_eq!(
            pick_time_of_day_video(&slots, 6, 29),
            Some(Path::new("night.mp4"))
        );
        assert_eq!(
            pick_time_of_day_video(&slots, 6, 30),
            Some(Path::new("morning.mp4"))
        );
        assert_eq!(
            pick_time_of_day_video(&slots, 19, 15),
            Some(Path::new("sunset.mp4"))
        );
        assert_eq!(
            pick_time_of_day_video(&slots, 23, 59),
            Some(Path::new("night.mp4"))
        );
    }

    #[test]
    fn playlist_advances_cyclically() {
        let pl = vec![
            PathBuf::from("a.mp4"),
            PathBuf::from("b.mp4"),
            PathBuf::from("c.mp4"),
        ];
        assert_eq!(next_playlist_video(&pl, None), Some(Path::new("a.mp4")));
        assert_eq!(
            next_playlist_video(&pl, Some(Path::new("a.mp4"))),
            Some(Path::new("b.mp4"))
        );
        assert_eq!(
            next_playlist_video(&pl, Some(Path::new("C.MP4"))),
            Some(Path::new("a.mp4"))
        );
        assert_eq!(
            next_playlist_video(&pl, Some(Path::new("other.mp4"))),
            Some(Path::new("a.mp4"))
        );
    }
}
