use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows::Foundation::{
    AsyncStatus, DateTime, IAsyncOperation, IAsyncOperationWithProgress, TimeSpan,
    TypedEventHandler,
};
use windows::Management::Deployment::PackageManager;
use windows::Media::Control::{
    CurrentSessionChangedEventArgs, GlobalSystemMediaTransportControlsSession as SmtcSession,
    GlobalSystemMediaTransportControlsSessionManager as SmtcManager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as SmtcMediaProperties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as SmtcPlaybackStatus,
    MediaPropertiesChangedEventArgs, PlaybackInfoChangedEventArgs, SessionsChangedEventArgs,
    TimelinePropertiesChangedEventArgs,
};
use windows::Storage::Streams::{
    Buffer, DataReader, IRandomAccessStreamReference, InputStreamOptions,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

use super::{Backend, PollOutcome, Wake};
use crate::artwork::{Artwork, ArtworkCache, ArtworkSource, track_key};
use crate::error::{Error, Result};
use crate::manager::ManagerOptions;
use crate::types::{AppInfo, PlaybackStatus, Position, SessionId, SessionInfo, Track};
use crate::util::{display_name, mime};

const THUMBNAIL_SOURCE: &str = "thumbnail";

/// How long to wait for a WinRT async operation to leave the `Started` state.
const ASYNC_TIMEOUT: Duration = Duration::from_secs(5);
/// Sleep between two `Status()` probes.
const ASYNC_POLL_INTERVAL: Duration = Duration::from_millis(2);

/// Waits for a WinRT operation to finish before reading its result.
///
/// `windows` 0.101 exposes only the raw COM members of `IAsyncOperation`:
/// calling `GetResults()` while the operation is still `Started` fails with
/// `E_ILLEGAL_METHOD_CALL` (0x8000_000E), so the completion state has to be
/// polled first. Once the operation has settled, `GetResults()` returns either
/// the value or the error the operation actually failed with.
fn await_async<TResult: windows::core::RuntimeType>(
    operation: &IAsyncOperation<TResult>,
) -> std::result::Result<TResult, windows::core::Error> {
    wait_until_settled(|| operation.Status(), || operation.Cancel())?;
    operation.GetResults()
}

/// Same as [`await_async`] for operations that report progress.
fn await_async_with_progress<
    TResult: windows::core::RuntimeType,
    TProgress: windows::core::RuntimeType,
>(
    operation: &IAsyncOperationWithProgress<TResult, TProgress>,
) -> std::result::Result<TResult, windows::core::Error> {
    wait_until_settled(|| operation.Status(), || operation.Cancel())?;
    operation.GetResults()
}

/// Polls the completion state until the operation leaves `Started`, so that
/// `GetResults()` is only ever called on a settled operation.
fn wait_until_settled(
    status: impl Fn() -> std::result::Result<AsyncStatus, windows::core::Error>,
    cancel: impl Fn() -> std::result::Result<(), windows::core::Error>,
) -> std::result::Result<(), windows::core::Error> {
    let deadline = Instant::now() + ASYNC_TIMEOUT;
    while matches!(status(), Ok(AsyncStatus::Started)) {
        if Instant::now() >= deadline {
            let _ = cancel();
            return Err(windows::core::Error::new(
                windows::core::HRESULT(0x8000_4004_u32 as _),
                "SMTC operation did not complete in time",
            ));
        }
        thread::sleep(ASYNC_POLL_INTERVAL);
    }
    Ok(())
}

pub(crate) fn create(
    options: ManagerOptions,
    wake_rx: Receiver<Wake>,
    wake_tx: Sender<Wake>,
) -> Result<Box<dyn Backend>> {
    let apartment = Apartment::init();

    let manager = SmtcManager::RequestAsync()
        .and_then(|operation| await_async(&operation))
        .map_err(|error| {
            Error::BackendUnavailable(format!("SMTC session manager unavailable: {error}"))
        })?;

    let mut backend = WindowsBackend {
        manager,
        wake_rx,
        wake_tx,
        sessions: HashMap::new(),
        last_good: HashMap::new(),
        artwork: ArtworkCache::new(&options.artwork),
        resolve_app_names: options.resolve_app_names,
        name_cache: HashMap::new(),
        package_manager: None,
        sessions_token: None,
        current_token: None,
        _sessions_handler: None,
        _current_handler: None,
        _apartment: apartment,
    };

    backend.subscribe_manager()?;
    Ok(Box::new(backend))
}

impl Backend for WindowsBackend {
    fn poll(&mut self) -> Result<PollOutcome> {
        let sessions = self
            .manager
            .GetSessions()
            .map_err(|error| Error::BackendUnavailable(format!("GetSessions failed: {error}")))?;

        let mut output = Vec::new();
        let mut seen = HashSet::new();
        let mut counts: HashMap<String, usize> = HashMap::new();

        for session in sessions {
            let aumid = session
                .SourceAppUserModelId()
                .map(|value| value.to_string_lossy())
                .unwrap_or_default();

            let count = counts.entry(aumid.clone()).or_insert(0);
            *count += 1;
            let id = if *count == 1 {
                SessionId::new(aumid.clone())
            } else {
                SessionId::new(format!("{aumid}#{}", *count))
            };
            seen.insert(id.clone());

            if !self.sessions.contains_key(&id) {
                if let Some(handlers) = subscribe_session(&session, self.wake_tx.clone()) {
                    self.sessions.insert(
                        id.clone(),
                        SessionEntry {
                            session: session.clone(),
                            aumid: aumid.clone(),
                            handlers,
                        },
                    );
                }
            }

            match self.read_session(&session, &id, &aumid) {
                Ok(info) => {
                    self.last_good.insert(
                        id,
                        LastGood {
                            info: info.clone(),
                            failures: 0,
                        },
                    );
                    output.push(info);
                }
                Err(error) => {
                    trace_session_error(&id, &error);
                    let mut remove = false;
                    if let Some(last) = self.last_good.get_mut(&id) {
                        last.failures = last.failures.saturating_add(1);
                        if last.failures <= 2 {
                            output.push(last.info.clone());
                        } else {
                            remove = true;
                        }
                    }
                    if remove {
                        self.last_good.remove(&id);
                    }
                }
            }
        }

        let vanished: Vec<SessionId> = self
            .sessions
            .keys()
            .filter(|id| !seen.contains(*id))
            .cloned()
            .collect();
        for id in vanished {
            if let Some(entry) = self.sessions.remove(&id) {
                unsubscribe_session(&entry.session, &entry.handlers);
            }
            self.last_good.remove(&id);
        }

        let os_current = self
            .manager
            .GetCurrentSession()
            .ok()
            .and_then(|session| session.SourceAppUserModelId().ok())
            .map(|value| value.to_string_lossy())
            .and_then(|aumid| {
                self.sessions
                    .iter()
                    .find(|(_, entry)| entry.aumid == aumid)
                    .map(|(id, _)| id.clone())
            });

        Ok(PollOutcome {
            sessions: output,
            os_current,
        })
    }

    fn wait(&mut self, timeout: Duration) {
        let _ = self.wake_rx.recv_timeout(timeout);
    }
}

impl WindowsBackend {
    fn subscribe_manager(&mut self) -> Result<()> {
        let wake_sessions = self.wake_tx.clone();
        let sessions_handler: TypedEventHandler<SmtcManager, SessionsChangedEventArgs> =
            TypedEventHandler::new(move |_sender, _args| {
                let _ = wake_sessions.send(());
                Ok(())
            });
        let sessions_token = self
            .manager
            .SessionsChanged(&sessions_handler)
            .map_err(|error| {
                Error::Initialization(format!("subscribe SessionsChanged failed: {error}"))
            })?;
        self._sessions_handler = Some(sessions_handler);
        self.sessions_token = Some(sessions_token);

        let wake_current = self.wake_tx.clone();
        let current_handler: TypedEventHandler<SmtcManager, CurrentSessionChangedEventArgs> =
            TypedEventHandler::new(move |_sender, _args| {
                let _ = wake_current.send(());
                Ok(())
            });
        if let Ok(token) = self.manager.CurrentSessionChanged(&current_handler) {
            self._current_handler = Some(current_handler);
            self.current_token = Some(token);
        }

        Ok(())
    }

    fn read_session(
        &mut self,
        session: &SmtcSession,
        id: &SessionId,
        aumid: &str,
    ) -> Result<SessionInfo> {
        let playback = session
            .GetPlaybackInfo()
            .map_err(|error| session_error(id, error))?;
        let status = playback
            .PlaybackStatus()
            .map(map_status)
            .unwrap_or(PlaybackStatus::Unknown);
        let rate = playback
            .PlaybackRate()
            .ok()
            .and_then(|value| value.Value().ok())
            .map(sanitize_rate)
            .unwrap_or(1.0);

        let media = session
            .TryGetMediaPropertiesAsync()
            .and_then(|operation| await_async(&operation))
            .map_err(|error| session_error(id, error))?;

        let (duration, position) = timeline(session, rate);
        let track = self.build_track(id, &media, duration, position);
        let app = AppInfo {
            id: aumid.to_owned(),
            name: self.app_name(aumid),
        };

        Ok(SessionInfo {
            id: id.clone(),
            app,
            status,
            track,
        })
    }

    fn build_track(
        &mut self,
        id: &SessionId,
        media: &SmtcMediaProperties,
        duration: Option<Duration>,
        position: Option<Position>,
    ) -> Option<Track> {
        let title = media
            .Title()
            .ok()
            .map(|value| value.to_string_lossy())
            .filter(|value| !value.is_empty());
        let artists: Vec<String> = media
            .Artist()
            .ok()
            .map(|value| value.to_string_lossy())
            .filter(|value| !value.is_empty())
            .map(|artist| vec![artist])
            .unwrap_or_default();
        let album = media
            .AlbumTitle()
            .ok()
            .map(|value| value.to_string_lossy())
            .filter(|value| !value.is_empty());
        let album_artist = media
            .AlbumArtist()
            .ok()
            .map(|value| value.to_string_lossy())
            .filter(|value| !value.is_empty());
        let track_number = media
            .TrackNumber()
            .ok()
            .and_then(|number| u32::try_from(number).ok())
            .filter(|number| *number > 0);

        let key = track_key(
            title.as_deref(),
            &artists,
            album.as_deref(),
            track_number,
            duration,
        );
        let thumbnail = media.Thumbnail().ok();
        let artwork = self.resolve_artwork(id, &key, thumbnail.as_ref());

        if title.is_none()
            && artists.is_empty()
            && album.is_none()
            && album_artist.is_none()
            && track_number.is_none()
            && duration.is_none()
            && position.is_none()
            && artwork.is_none()
        {
            return None;
        }

        Some(Track {
            title,
            artists,
            album,
            album_artist,
            track_number,
            duration,
            position,
            artwork,
        })
    }

    fn resolve_artwork(
        &mut self,
        id: &SessionId,
        key: &str,
        thumbnail: Option<&IRandomAccessStreamReference>,
    ) -> Option<Artwork> {
        if !self.artwork.enabled() {
            return None;
        }

        let thumbnail = thumbnail?;

        if let Some(cached) = self.artwork.get(id, key, Some(THUMBNAIL_SOURCE)) {
            return Some(cached);
        }

        let bytes = fetch_thumbnail(thumbnail, self.artwork.max_bytes())?;
        let mime = mime::sniff_mime(&bytes).map(str::to_owned);
        let artwork = Artwork {
            mime,
            source: ArtworkSource::Bytes(Arc::from(bytes)),
        };
        self.artwork.put(
            id.clone(),
            key.to_owned(),
            Some(THUMBNAIL_SOURCE.to_owned()),
            artwork.clone(),
        );
        Some(artwork)
    }

    fn app_name(&mut self, aumid: &str) -> Option<String> {
        if aumid.is_empty() {
            return None;
        }

        if let Some(cached) = self.name_cache.get(aumid) {
            return cached.clone();
        }

        let name = if self.resolve_app_names && display_name::is_store_app(aumid) {
            self.resolve_store_name(aumid)
                .unwrap_or_else(|| display_name::fallback_display_name(aumid))
        } else {
            display_name::fallback_display_name(aumid)
        };
        let name = if name.is_empty() { None } else { Some(name) };
        self.name_cache.insert(aumid.to_owned(), name.clone());
        name
    }

    fn resolve_store_name(&mut self, aumid: &str) -> Option<String> {
        if self.package_manager.is_none() {
            self.package_manager = PackageManager::new().ok();
        }
        let manager = self.package_manager.as_ref()?;
        let family = aumid.split('!').next()?;

        let packages = manager.FindPackages().ok()?;
        for package in packages {
            let package_id = match package.Id() {
                Ok(id) => id,
                Err(_) => continue,
            };
            let family_name = match package_id.FamilyName() {
                Ok(name) => name.to_string_lossy(),
                Err(_) => continue,
            };
            if family_name.as_str() != family {
                continue;
            }

            let display = match package.DisplayName() {
                Ok(name) => name.to_string_lossy(),
                Err(_) => continue,
            };
            if !display.is_empty() && display != family_name {
                return Some(display);
            }
        }

        None
    }
}

impl Drop for WindowsBackend {
    fn drop(&mut self) {
        for (_, entry) in self.sessions.drain() {
            unsubscribe_session(&entry.session, &entry.handlers);
        }

        if let Some(token) = self.sessions_token.take() {
            let _ = self.manager.RemoveSessionsChanged(token);
        }
        if let Some(token) = self.current_token.take() {
            let _ = self.manager.RemoveCurrentSessionChanged(token);
        }
    }
}

struct WindowsBackend {
    manager: SmtcManager,
    wake_rx: Receiver<Wake>,
    wake_tx: Sender<Wake>,
    sessions: HashMap<SessionId, SessionEntry>,
    last_good: HashMap<SessionId, LastGood>,
    artwork: ArtworkCache,
    resolve_app_names: bool,
    name_cache: HashMap<String, Option<String>>,
    package_manager: Option<PackageManager>,
    sessions_token: Option<i64>,
    current_token: Option<i64>,
    _sessions_handler: Option<TypedEventHandler<SmtcManager, SessionsChangedEventArgs>>,
    _current_handler: Option<TypedEventHandler<SmtcManager, CurrentSessionChangedEventArgs>>,
    _apartment: Apartment,
}

struct SessionEntry {
    session: SmtcSession,
    aumid: String,
    handlers: SessionHandlers,
}

#[allow(dead_code)]
struct SessionHandlers {
    playback: TypedEventHandler<SmtcSession, PlaybackInfoChangedEventArgs>,
    playback_token: i64,
    media: TypedEventHandler<SmtcSession, MediaPropertiesChangedEventArgs>,
    media_token: i64,
    timeline: TypedEventHandler<SmtcSession, TimelinePropertiesChangedEventArgs>,
    timeline_token: i64,
}

struct LastGood {
    info: SessionInfo,
    failures: u8,
}

struct Apartment {
    initialized: bool,
}

impl Apartment {
    fn init() -> Self {
        Self {
            initialized: initialize_apartment(),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.initialized {
            uninitialize_apartment();
        }
    }
}

#[allow(unsafe_code)]
fn initialize_apartment() -> bool {
    // WinRT calls from the watcher thread need an apartment. We own this
    // thread, so initializing MTA here is safe; a changed mode means someone
    // else already configured it and we leave it alone.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() }
}

#[allow(unsafe_code)]
fn uninitialize_apartment() {
    unsafe { RoUninitialize() };
}

fn subscribe_session(session: &SmtcSession, wake_tx: Sender<Wake>) -> Option<SessionHandlers> {
    let playback_wake = wake_tx.clone();
    let playback: TypedEventHandler<SmtcSession, PlaybackInfoChangedEventArgs> =
        TypedEventHandler::new(move |_sender, _args| {
            let _ = playback_wake.send(());
            Ok(())
        });
    let playback_token = session.PlaybackInfoChanged(&playback).ok()?;

    let media_wake = wake_tx.clone();
    let media: TypedEventHandler<SmtcSession, MediaPropertiesChangedEventArgs> =
        TypedEventHandler::new(move |_sender, _args| {
            let _ = media_wake.send(());
            Ok(())
        });
    let media_token = match session.MediaPropertiesChanged(&media) {
        Ok(token) => token,
        Err(_) => {
            let _ = session.RemovePlaybackInfoChanged(playback_token);
            return None;
        }
    };

    let timeline_wake = wake_tx;
    let timeline: TypedEventHandler<SmtcSession, TimelinePropertiesChangedEventArgs> =
        TypedEventHandler::new(move |_sender, _args| {
            let _ = timeline_wake.send(());
            Ok(())
        });
    let timeline_token = match session.TimelinePropertiesChanged(&timeline) {
        Ok(token) => token,
        Err(_) => {
            let _ = session.RemovePlaybackInfoChanged(playback_token);
            let _ = session.RemoveMediaPropertiesChanged(media_token);
            return None;
        }
    };

    Some(SessionHandlers {
        playback,
        playback_token,
        media,
        media_token,
        timeline,
        timeline_token,
    })
}

fn unsubscribe_session(session: &SmtcSession, handlers: &SessionHandlers) {
    let _ = session.RemovePlaybackInfoChanged(handlers.playback_token);
    let _ = session.RemoveMediaPropertiesChanged(handlers.media_token);
    let _ = session.RemoveTimelinePropertiesChanged(handlers.timeline_token);
}

fn fetch_thumbnail(thumbnail: &IRandomAccessStreamReference, max_bytes: usize) -> Option<Vec<u8>> {
    let stream = thumbnail
        .OpenReadAsync()
        .and_then(|operation| await_async(&operation))
        .ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > max_bytes as u64 {
        return None;
    }

    let buffer = Buffer::Create(size as u32).ok()?;
    let buffer = stream
        .ReadAsync(&buffer, size as u32, InputStreamOptions::ReadAhead)
        .and_then(|operation| await_async_with_progress(&operation))
        .ok()?;
    let reader = DataReader::FromBuffer(&buffer).ok()?;
    let length = buffer.Length().ok()? as usize;
    let mut data = vec![0u8; length];
    reader.ReadBytes(&mut data).ok()?;
    Some(data)
}

fn timeline(session: &SmtcSession, rate: f64) -> (Option<Duration>, Option<Position>) {
    let Ok(timeline) = session.GetTimelineProperties() else {
        return (None, None);
    };

    let start = timeline
        .StartTime()
        .ok()
        .map(time_span)
        .unwrap_or(Duration::ZERO);
    let duration = timeline.EndTime().ok().map(time_span).and_then(|end| {
        let duration = end.saturating_sub(start);
        if duration.is_zero() {
            None
        } else {
            Some(duration)
        }
    });
    let captured_at = timeline
        .LastUpdatedTime()
        .ok()
        .and_then(instant_from_datetime)
        .unwrap_or_else(Instant::now);
    let position = timeline.Position().ok().map(time_span).map(|raw| Position {
        position: raw.saturating_sub(start),
        captured_at,
        rate,
    });

    (duration, position)
}

fn time_span(value: TimeSpan) -> Duration {
    if value.duration <= 0 {
        Duration::ZERO
    } else {
        Duration::from_nanos((value.duration as u64).saturating_mul(100))
    }
}

fn instant_from_datetime(value: DateTime) -> Option<Instant> {
    let nanos = value.unix_nanos();
    if nanos <= 0 {
        return None;
    }

    let nanos = u64::try_from(nanos).ok()?;
    let system = SystemTime::UNIX_EPOCH.checked_add(Duration::from_nanos(nanos))?;
    let age = SystemTime::now().duration_since(system).ok()?;
    Instant::now().checked_sub(age)
}

fn map_status(status: SmtcPlaybackStatus) -> PlaybackStatus {
    if status == SmtcPlaybackStatus::Playing {
        PlaybackStatus::Playing
    } else if status == SmtcPlaybackStatus::Paused {
        PlaybackStatus::Paused
    } else if status == SmtcPlaybackStatus::Stopped || status == SmtcPlaybackStatus::Closed {
        PlaybackStatus::Stopped
    } else {
        PlaybackStatus::Unknown
    }
}

fn sanitize_rate(rate: f64) -> f64 {
    if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        1.0
    }
}

fn session_error(id: &SessionId, error: impl std::fmt::Display) -> Error {
    Error::BackendUnavailable(format!("{id}: {error}"))
}

fn trace_session_error(id: &SessionId, error: &Error) {
    #[cfg(feature = "tracing")]
    tracing::debug!(session = %id, error = %error, "skipping SMTC session for this poll");
    #[cfg(not(feature = "tracing"))]
    let _ = (id, error);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_are_sanitized() {
        assert_eq!(sanitize_rate(1.25), 1.25);
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(sanitize_rate(invalid), 1.0);
        }
    }

    #[test]
    fn time_spans_convert_to_durations() {
        assert_eq!(time_span(TimeSpan { duration: 0 }), Duration::ZERO);
        assert_eq!(
            time_span(TimeSpan {
                duration: 10_000_000
            }),
            Duration::from_secs(1)
        );
    }
}
