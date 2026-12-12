use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use mpris::{Metadata, PlaybackStatus as MprisStatus, Player, PlayerFinder};

use super::{Backend, PollOutcome, Wake};
use crate::artwork::{Artwork, ArtworkCache, ArtworkSource, track_key};
use crate::error::{Error, Result};
use crate::manager::ManagerOptions;
use crate::types::{AppInfo, PlaybackStatus, Position, SessionId, SessionInfo, Track};
use crate::util::{file_url, mime};

pub(crate) struct LinuxBackend {
    finder: PlayerFinder,
    wake_rx: Receiver<Wake>,
    artwork: ArtworkCache,
    last_good: HashMap<SessionId, LastGood>,
}

struct LastGood {
    info: SessionInfo,
    failures: u8,
}

pub(crate) fn create(
    options: ManagerOptions,
    wake_rx: Receiver<Wake>,
    _wake_tx: Sender<Wake>,
) -> Result<Box<dyn Backend>> {
    let finder = PlayerFinder::new().map_err(|error| {
        Error::BackendUnavailable(format!("D-Bus session bus unavailable: {error}"))
    })?;

    Ok(Box::new(LinuxBackend {
        finder,
        wake_rx,
        artwork: ArtworkCache::new(&options.artwork),
        last_good: HashMap::new(),
    }))
}

impl Backend for LinuxBackend {
    fn poll(&mut self) -> Result<PollOutcome> {
        let players = self.finder.find_all().map_err(|error| {
            Error::BackendUnavailable(format!("failed to enumerate MPRIS players: {error}"))
        })?;

        let mut sessions = Vec::with_capacity(players.len());
        let mut seen = HashSet::new();

        for player in &players {
            let id = SessionId::new(player.bus_name());
            seen.insert(id.clone());

            match self.read_player(player, &id) {
                Ok(info) => {
                    self.last_good.insert(
                        id,
                        LastGood {
                            info: info.clone(),
                            failures: 0,
                        },
                    );
                    sessions.push(info);
                }
                Err(error) => {
                    trace_player_error(&id, &error);
                    let mut remove = false;
                    if let Some(last) = self.last_good.get_mut(&id) {
                        last.failures = last.failures.saturating_add(1);
                        if last.failures <= 2 {
                            sessions.push(last.info.clone());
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

        self.last_good.retain(|id, _| seen.contains(id));

        Ok(PollOutcome {
            sessions,
            os_current: None,
        })
    }

    fn wait(&mut self, timeout: Duration) {
        let _ = self.wake_rx.recv_timeout(timeout);
    }
}

impl LinuxBackend {
    fn read_player(&mut self, player: &Player, id: &SessionId) -> Result<SessionInfo> {
        let status = player
            .get_playback_status()
            .map_err(|error| player_error(id, error))?;
        let metadata = player
            .get_metadata()
            .map_err(|error| player_error(id, error))?;
        let position = player.checked_get_position().ok().flatten();
        let rate = player
            .checked_get_playback_rate()
            .ok()
            .flatten()
            .map(sanitize_rate)
            .unwrap_or(1.0);

        let app = AppInfo {
            id: id.as_str().to_owned(),
            name: non_empty(player.identity()),
        };
        let track = self.build_track(id, &metadata, position, rate);

        Ok(SessionInfo {
            id: id.clone(),
            app,
            status: map_status(status),
            track,
        })
    }

    fn build_track(
        &mut self,
        id: &SessionId,
        metadata: &Metadata,
        position: Option<Duration>,
        rate: f64,
    ) -> Option<Track> {
        let title = metadata
            .title()
            .map(str::to_owned)
            .filter(|title| !title.is_empty());
        let artists: Vec<String> = metadata
            .artists()
            .unwrap_or_default()
            .into_iter()
            .map(str::to_owned)
            .filter(|artist| !artist.is_empty())
            .collect();
        let album = metadata
            .album_name()
            .map(str::to_owned)
            .filter(|album| !album.is_empty());
        let album_artist = metadata
            .album_artists()
            .map(|artists| artists.join(", "))
            .filter(|artist| !artist.is_empty());
        let track_number = metadata
            .track_number()
            .and_then(|number| u32::try_from(number).ok());
        let duration = metadata.length().filter(|duration| !duration.is_zero());
        let position = position.map(|position| Position {
            position,
            captured_at: Instant::now(),
            rate,
        });

        let key = track_key(
            title.as_deref(),
            &artists,
            album.as_deref(),
            track_number,
            duration,
        );
        let artwork = self.resolve_artwork(id, &key, metadata.art_url());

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
        art_url: Option<&str>,
    ) -> Option<Artwork> {
        if !self.artwork.enabled() {
            return None;
        }

        let url = art_url?.trim();
        if url.is_empty() {
            return None;
        }

        if let Some(cached) = self.artwork.get(id, key, Some(url)) {
            return Some(cached);
        }

        let max_bytes = self.artwork.max_bytes();

        if let Some(path) = file_url::to_local_path(url) {
            match read_limited(&path, max_bytes) {
                Ok(data) => {
                    let mime = mime::sniff_mime(&data)
                        .map(str::to_owned)
                        .or_else(|| mime::mime_from_path(&path).map(str::to_owned));
                    let artwork = Artwork {
                        mime,
                        source: ArtworkSource::Bytes(Arc::from(data)),
                    };
                    self.artwork.put(
                        id.clone(),
                        key.to_owned(),
                        Some(url.to_owned()),
                        artwork.clone(),
                    );
                    Some(artwork)
                }
                Err(ReadError::TooLarge) => None,
                Err(ReadError::Io) => {
                    // Keep the reference but do not cache the failure.
                    Some(Artwork {
                        mime: None,
                        source: ArtworkSource::Url(url.to_owned()),
                    })
                }
            }
        } else {
            let artwork = Artwork {
                mime: None,
                source: ArtworkSource::Url(url.to_owned()),
            };
            self.artwork.put(
                id.clone(),
                key.to_owned(),
                Some(url.to_owned()),
                artwork.clone(),
            );
            Some(artwork)
        }
    }
}

fn map_status(status: MprisStatus) -> PlaybackStatus {
    match status {
        MprisStatus::Playing => PlaybackStatus::Playing,
        MprisStatus::Paused => PlaybackStatus::Paused,
        MprisStatus::Stopped => PlaybackStatus::Stopped,
    }
}

fn sanitize_rate(rate: f64) -> f64 {
    if rate.is_finite() && rate > 0.0 {
        rate
    } else {
        1.0
    }
}

fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

fn player_error(id: &SessionId, error: impl std::fmt::Display) -> Error {
    Error::BackendUnavailable(format!("{id}: {error}"))
}

fn trace_player_error(id: &SessionId, error: &Error) {
    #[cfg(feature = "tracing")]
    tracing::debug!(session = %id, error = %error, "skipping MPRIS player for this poll");
    #[cfg(not(feature = "tracing"))]
    let _ = (id, error);
}

#[derive(Debug)]
enum ReadError {
    TooLarge,
    Io,
}

fn read_limited(path: &Path, max_bytes: usize) -> std::result::Result<Vec<u8>, ReadError> {
    let metadata = std::fs::metadata(path).map_err(|_| ReadError::Io)?;
    if metadata.len() > max_bytes as u64 {
        return Err(ReadError::TooLarge);
    }

    let data = std::fs::read(path).map_err(|_| ReadError::Io)?;
    if data.len() > max_bytes {
        return Err(ReadError::TooLarge);
    }

    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_are_sanitized() {
        assert_eq!(sanitize_rate(1.5), 1.5);
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(sanitize_rate(invalid), 1.0);
        }
    }

    #[test]
    fn status_mapping_is_complete() {
        assert_eq!(map_status(MprisStatus::Playing), PlaybackStatus::Playing);
        assert_eq!(map_status(MprisStatus::Paused), PlaybackStatus::Paused);
        assert_eq!(map_status(MprisStatus::Stopped), PlaybackStatus::Stopped);
    }

    #[test]
    fn read_limited_accepts_small_files() {
        let file = tempfile::NamedTempFile::new().expect("temp file");
        std::fs::write(file.path(), b"image bytes").expect("write");

        assert_eq!(
            read_limited(file.path(), 1024).expect("read"),
            b"image bytes"
        );
    }

    #[test]
    fn read_limited_rejects_large_files() {
        let file = tempfile::NamedTempFile::new().expect("temp file");
        std::fs::write(file.path(), vec![0u8; 32]).expect("write");

        assert!(matches!(
            read_limited(file.path(), 16),
            Err(ReadError::TooLarge)
        ));
    }

    #[test]
    fn read_limited_reports_missing_files() {
        assert!(matches!(
            read_limited(Path::new("/definitely/missing/cover.jpg"), 1024),
            Err(ReadError::Io)
        ));
    }
}
