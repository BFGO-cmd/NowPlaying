use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStatus {
    Playing,
    Paused,
    Stopped,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct MediaSnapshot {
    pub has_session: bool,
    pub title: String,
    pub artist: String,
    pub status: PlaybackStatus,
    pub cover_id: u64,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub last_sync: Instant,
}

impl Default for MediaSnapshot {
    fn default() -> Self {
        Self {
            has_session: false,
            title: String::new(),
            artist: String::new(),
            status: PlaybackStatus::Unknown,
            cover_id: 0,
            position_secs: 0.0,
            duration_secs: 0.0,
            last_sync: Instant::now(),
        }
    }
}

impl MediaSnapshot {
    /// Returns an extrapolated playback position in seconds so the progress bar moves smoothly.
    pub fn estimated_position_secs(&self) -> f64 {
        let pos = if self.status == PlaybackStatus::Playing {
            self.position_secs + self.last_sync.elapsed().as_secs_f64()
        } else {
            self.position_secs
        };
        if self.duration_secs > 0.0 {
            pos.clamp(0.0, self.duration_secs)
        } else {
            pos.max(0.0)
        }
    }
}

#[derive(Debug, Default)]
pub struct MediaState {
    pub snapshot: MediaSnapshot,
    /// One-shot buffer moved to the UI thread on track change, then freed immediately.
    pub pending_cover: Option<Vec<u8>>,
}

impl MediaState {
    pub fn take_for_ui(&mut self) -> (MediaSnapshot, Option<Vec<u8>>) {
        (self.snapshot.clone(), self.pending_cover.take())
    }
}

struct PollTracker {
    last_track_key: String,
    cover_counter: u64,
    cover_retry_count: u8,
    has_cover: bool,
    last_raw_pos: f64,
    last_raw_updated_ut: i64,
    last_status: PlaybackStatus,
}

impl Default for PollTracker {
    fn default() -> Self {
        Self {
            last_track_key: String::new(),
            cover_counter: 0,
            cover_retry_count: 0,
            has_cover: false,
            last_raw_pos: -1.0,
            last_raw_updated_ut: 0,
            last_status: PlaybackStatus::Unknown,
        }
    }
}

pub fn spawn_media_watcher() -> Arc<Mutex<MediaState>> {
    let state = Arc::new(Mutex::new(MediaState::default()));
    let state_clone = Arc::clone(&state);

    thread::Builder::new()
        .name("smtc-watcher".to_string())
        .stack_size(256 * 1024)
        .spawn(move || {
            run_smtc_loop(state_clone);
        })
        .expect("Failed to spawn SMTC watcher thread");

    state
}

fn run_smtc_loop(state: Arc<Mutex<MediaState>>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let mut manager: Option<GlobalSystemMediaTransportControlsSessionManager> = None;
    let mut tracker = PollTracker::default();

    loop {
        if manager.is_none() {
            manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
                .ok()
                .and_then(|op| op.get().ok());
        }

        if let Some(ref mgr) = manager {
            match mgr.GetCurrentSession() {
                Ok(session) => {
                    poll_session(&session, &state, &mut tracker);
                }
                Err(_) => {
                    if !tracker.last_track_key.is_empty() || tracker.has_cover {
                        tracker.last_track_key.clear();
                        tracker.has_cover = false;
                        tracker.cover_retry_count = 0;
                        tracker.last_raw_pos = -1.0;
                        tracker.last_raw_updated_ut = 0;
                        tracker.last_status = PlaybackStatus::Stopped;
                        tracker.cover_counter = tracker.cover_counter.wrapping_add(1);
                    }

                    if let Ok(mut guard) = state.lock() {
                        guard.snapshot.has_session = false;
                        guard.snapshot.title.clear();
                        guard.snapshot.artist.clear();
                        guard.snapshot.status = PlaybackStatus::Stopped;
                        guard.snapshot.cover_id = tracker.cover_counter;
                        guard.snapshot.position_secs = 0.0;
                        guard.snapshot.duration_secs = 0.0;
                        guard.snapshot.last_sync = Instant::now();
                        guard.pending_cover = None;
                    }
                }
            }
        }

        thread::sleep(Duration::from_millis(350));
    }
}

fn current_universal_time_ticks() -> i64 {
    let ft = unsafe { GetSystemTimeAsFileTime() };
    ((ft.dwHighDateTime as u64) << 32 | (ft.dwLowDateTime as u64)) as i64
}

fn poll_session(
    session: &GlobalSystemMediaTransportControlsSession,
    state: &Arc<Mutex<MediaState>>,
    tracker: &mut PollTracker,
) {
    let status = session
        .GetPlaybackInfo()
        .ok()
        .and_then(|info| info.PlaybackStatus().ok())
        .map(map_status)
        .unwrap_or(PlaybackStatus::Unknown);

    let (raw_pos_secs, duration_secs, last_updated_ut) = session
        .GetTimelineProperties()
        .ok()
        .map(|tl| {
            let start = tl.StartTime().map(|t| t.Duration).unwrap_or(0);
            let end = tl.EndTime().map(|t| t.Duration).unwrap_or(0);
            let pos = tl.Position().map(|t| t.Duration).unwrap_or(0);
            let updated = tl.LastUpdatedTime().map(|dt| dt.UniversalTime).unwrap_or(0);
            let dur = (end - start).max(0) as f64 / 10_000_000.0;
            let cur = (pos - start).max(0) as f64 / 10_000_000.0;
            (cur, dur, updated)
        })
        .unwrap_or((0.0, 0.0, 0));

    let props = match session
        .TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|op| op.get().ok())
    {
        Some(p) => p,
        None => return,
    };

    let title = props.Title().map(|s| s.to_string()).unwrap_or_default();
    let artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
    let album = props.AlbumTitle().map(|s| s.to_string()).unwrap_or_default();

    let track_key = format!("{title}\0{artist}\0{album}");
    let track_changed = track_key != tracker.last_track_key;
    let mut fetched_cover: Option<Option<Vec<u8>>> = None;

    if track_changed {
        tracker.last_track_key = track_key;
        tracker.cover_retry_count = 0;
        let bytes = read_thumbnail(&props);
        tracker.has_cover = bytes.is_some();
        tracker.cover_counter = tracker.cover_counter.wrapping_add(1);
        fetched_cover = Some(bytes);
    } else if !tracker.has_cover && tracker.cover_retry_count < 6 {
        tracker.cover_retry_count += 1;
        if let Some(bytes) = read_thumbnail(&props) {
            tracker.has_cover = true;
            tracker.cover_counter = tracker.cover_counter.wrapping_add(1);
            fetched_cover = Some(Some(bytes));
        }
    }

    let raw_pos_changed = (raw_pos_secs - tracker.last_raw_pos).abs() > 0.05
        || last_updated_ut != tracker.last_raw_updated_ut;
    let status_changed = status != tracker.last_status;

    tracker.last_raw_pos = raw_pos_secs;
    tracker.last_raw_updated_ut = last_updated_ut;
    tracker.last_status = status;

    if let Ok(mut guard) = state.lock() {
        guard.snapshot.has_session = !title.is_empty() || !artist.is_empty();
        guard.snapshot.title = title;
        guard.snapshot.artist = artist;
        guard.snapshot.duration_secs = duration_secs;

        if let Some(cover_opt) = fetched_cover {
            guard.pending_cover = cover_opt;
            guard.snapshot.cover_id = tracker.cover_counter;
        }

        let now_ut = current_universal_time_ticks();
        let has_valid_timestamp = last_updated_ut > 0
            && now_ut >= last_updated_ut
            && ((now_ut - last_updated_ut) as f64 / 10_000_000.0)
                <= duration_secs.max(3600.0) + 60.0;

        if track_changed || raw_pos_changed {
            let mut pos = raw_pos_secs;
            if status == PlaybackStatus::Playing && has_valid_timestamp {
                let delta = (now_ut - last_updated_ut) as f64 / 10_000_000.0;
                pos += delta;
            }
            if duration_secs > 0.0 {
                pos = pos.clamp(0.0, duration_secs);
            }
            guard.snapshot.position_secs = pos;
            guard.snapshot.last_sync = Instant::now();
        } else if status_changed {
            let est = guard.snapshot.estimated_position_secs();
            guard.snapshot.position_secs = if status == PlaybackStatus::Playing && has_valid_timestamp
            {
                let delta = (now_ut - last_updated_ut) as f64 / 10_000_000.0;
                let synced = raw_pos_secs + delta;
                if duration_secs > 0.0 {
                    synced.clamp(0.0, duration_secs)
                } else {
                    synced
                }
            } else {
                est
            };
            guard.snapshot.last_sync = Instant::now();
        }

        guard.snapshot.status = status;
    }
}

fn map_status(s: GlobalSystemMediaTransportControlsSessionPlaybackStatus) -> PlaybackStatus {
    match s {
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => PlaybackStatus::Playing,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => PlaybackStatus::Paused,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped
        | GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed => PlaybackStatus::Stopped,
        _ => PlaybackStatus::Unknown,
    }
}

fn read_thumbnail(
    props: &GlobalSystemMediaTransportControlsSessionMediaProperties,
) -> Option<Vec<u8>> {
    let thumb_ref = props.Thumbnail().ok()?;
    let stream = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > 16 * 1024 * 1024 {
        return None;
    }

    let input_stream = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input_stream).ok()?;
    let loaded = reader.LoadAsync(size as u32).ok()?.get().ok()?;
    if loaded == 0 {
        return None;
    }

    let mut buffer = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut buffer).ok()?;
    Some(buffer)
}
