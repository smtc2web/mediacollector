use std::fmt;

/// Errors returned while constructing or observing a [`crate::Manager`].
///
/// Runtime backend failures are retried inside the watcher thread and are not
/// surfaced as events. The variants here are meant for the caller to handle
/// at construction time.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The current target has no supported media backend.
    #[error("platform is not supported")]
    UnsupportedPlatform,

    /// The platform backend could not be reached (no session bus, no SMTC
    /// manager, and so on).
    #[error("media backend unavailable: {0}")]
    BackendUnavailable(String),

    /// The watcher thread could not be initialized.
    #[error("initialization failed: {0}")]
    Initialization(String),

    /// [`crate::ManagerOptions`] contained an invalid value.
    #[error("invalid manager options: {0}")]
    InvalidOptions(String),

    /// An I/O operation failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Convenience result type for crate operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Why an [`EventReceiver`](crate::EventReceiver) call did not return an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventRecvError {
    /// The timeout elapsed before an event arrived.
    Timeout,
    /// The manager was dropped and no events remain.
    Closed,
}

impl fmt::Display for EventRecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("timed out waiting for an event"),
            Self::Closed => f.write_str("the media manager is closed"),
        }
    }
}

impl std::error::Error for EventRecvError {}
