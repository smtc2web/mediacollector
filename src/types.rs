use std::fmt;
use std::time::{Duration, Instant};

use crate::artwork::Artwork;

/// An opaque, runtime-scoped identifier for one media session.
///
/// The string is stable for the lifetime of the session, but is not intended
/// to be persisted across application or player restarts. On Linux it is the
/// MPRIS bus name; on Windows it is the AUMID, with a `#n` suffix when an
/// application exposes more than one session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(String);

impl SessionId {
    /// Creates a session id from a backend-provided string.
    ///
    /// Normal callers receive ids from [`SessionInfo::id`]; this constructor
    /// exists for adapters and tests.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the backend representation of this id.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The application that owns a media session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AppInfo {
    /// Windows: the AUMID. Linux: the MPRIS bus name.
    pub id: String,
    /// A human-readable name. On Windows this is the store package display
    /// name when available; on Linux it is the MPRIS `Identity`.
    pub name: Option<String>,
}

impl AppInfo {
    /// Returns the display name when available, otherwise the raw id.
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}

/// The playback state reported by a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlaybackStatus {
    /// The player is actively playing.
    Playing,
    /// The player is paused.
    Paused,
    /// The player is stopped, or its media is closed.
    Stopped,
    /// The player did not report a recognizable state.
    Unknown,
}

impl PlaybackStatus {
    /// Returns `true` only for [`PlaybackStatus::Playing`].
    pub fn is_playing(self) -> bool {
        matches!(self, Self::Playing)
    }
}

/// A snapshot of one media session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    /// The session identifier.
    pub id: SessionId,
    /// The owning application.
    pub app: AppInfo,
    /// The current playback state.
    pub status: PlaybackStatus,
    /// The current track, or `None` when the player reports no metadata.
    pub track: Option<Track>,
}

impl SessionInfo {
    /// Interpolates the current playback position.
    ///
    /// Returns `None` when the player does not report a position. When the
    /// status is not [`PlaybackStatus::Playing`], the captured position is
    /// returned unchanged. The result is clamped to the track duration when
    /// one is known.
    pub fn position_at(&self, now: Instant) -> Option<Duration> {
        let track = self.track.as_ref()?;
        let position = track.position?;

        let raw = if self.status.is_playing() {
            position.at(now)
        } else {
            position.position
        };

        Some(match track.duration {
            Some(duration) if !duration.is_zero() => raw.min(duration),
            _ => raw,
        })
    }
}

/// Metadata and playback position for one track.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    /// The track title, when reported.
    pub title: Option<String>,
    /// The artists. MPRIS reports an array; SMTC usually reports one
    /// already-joined string.
    pub artists: Vec<String>,
    /// The album name.
    pub album: Option<String>,
    /// The album artist, in display form.
    pub album_artist: Option<String>,
    /// The track number, normalized to a positive integer.
    pub track_number: Option<u32>,
    /// The total duration, when known.
    pub duration: Option<Duration>,
    /// The position anchor reported by the player.
    pub position: Option<Position>,
    /// Cover art, when the backend could resolve it.
    pub artwork: Option<Artwork>,
}

/// A playback position captured at a monotonic instant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    /// The position reported by the player.
    pub position: Duration,
    /// The monotonic instant at which `position` was observed.
    pub captured_at: Instant,
    /// The playback rate. Values that are not finite or not positive are
    /// treated as `1.0` by [`Position::at`].
    pub rate: f64,
}

impl Position {
    /// Extrapolates the position to `now`.
    ///
    /// This does not check the playback status or clamp to a duration; use
    /// [`SessionInfo::position_at`] for the higher-level behavior.
    pub fn at(&self, now: Instant) -> Duration {
        if !self.rate.is_finite() || self.rate <= 0.0 {
            return self.position;
        }

        let elapsed = now
            .saturating_duration_since(self.captured_at)
            .as_secs_f64();
        let seconds = elapsed * self.rate;
        if !seconds.is_finite() || seconds <= 0.0 {
            return self.position;
        }

        // Guard against absurd values overflowing `Duration::from_secs_f64`.
        let seconds = seconds.min(1.0e12);
        self.position
            .saturating_add(Duration::from_secs_f64(seconds))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(position: Position, duration: Option<Duration>) -> Track {
        Track {
            title: Some("Song".into()),
            artists: vec!["Artist".into()],
            album: None,
            album_artist: None,
            track_number: None,
            duration,
            position: Some(position),
            artwork: None,
        }
    }

    fn session(status: PlaybackStatus, track: Track) -> SessionInfo {
        SessionInfo {
            id: SessionId::new("test"),
            app: AppInfo {
                id: "test".into(),
                name: Some("Test".into()),
            },
            status,
            track: Some(track),
        }
    }

    #[test]
    fn position_advances_with_rate() {
        let start = Instant::now();
        let position = Position {
            position: Duration::from_secs(10),
            captured_at: start,
            rate: 2.0,
        };

        assert_eq!(
            position.at(start + Duration::from_secs(5)),
            Duration::from_secs(20)
        );
    }

    #[test]
    fn position_does_not_advance_for_invalid_rate() {
        let start = Instant::now();
        for rate in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let position = Position {
                position: Duration::from_secs(10),
                captured_at: start,
                rate,
            };
            assert_eq!(
                position.at(start + Duration::from_secs(5)),
                Duration::from_secs(10)
            );
        }
    }

    #[test]
    fn position_does_not_go_backwards() {
        let start = Instant::now();
        let position = Position {
            position: Duration::from_secs(10),
            captured_at: start,
            rate: 1.0,
        };
        let before = start
            .checked_sub(Duration::from_secs(5))
            .expect("instant arithmetic");

        assert_eq!(position.at(before), Duration::from_secs(10));
    }

    #[test]
    fn session_position_freezes_when_not_playing() {
        let start = Instant::now();
        let position = Position {
            position: Duration::from_secs(30),
            captured_at: start,
            rate: 1.0,
        };
        let info = session(
            PlaybackStatus::Paused,
            track(position, Some(Duration::from_secs(120))),
        );

        assert_eq!(
            info.position_at(start + Duration::from_secs(10)),
            Some(Duration::from_secs(30))
        );
    }

    #[test]
    fn session_position_clamps_to_duration() {
        let start = Instant::now();
        let position = Position {
            position: Duration::from_secs(30),
            captured_at: start,
            rate: 10.0,
        };
        let info = session(
            PlaybackStatus::Playing,
            track(position, Some(Duration::from_secs(45))),
        );

        assert_eq!(
            info.position_at(start + Duration::from_secs(10)),
            Some(Duration::from_secs(45))
        );
    }

    #[test]
    fn session_without_position_returns_none() {
        let start = Instant::now();
        let mut info = session(
            PlaybackStatus::Playing,
            track(
                Position {
                    position: Duration::ZERO,
                    captured_at: start,
                    rate: 1.0,
                },
                None,
            ),
        );
        info.track.as_mut().expect("track").position = None;

        assert_eq!(info.position_at(start), None);
    }
}
