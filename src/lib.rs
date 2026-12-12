#![deny(unsafe_code)]
#![warn(missing_docs)]
#![warn(rust_2018_idioms)]

//! Cross-platform, read-only media session collection.
//!
//! `mediacollector` reads the sessions exposed by Windows SMTC and Linux
//! MPRIS, normalizes them into one model, and lets a caller enumerate every
//! session or select the most relevant one. It is synchronous and does not
//! depend on an async runtime.
//!
//! # Example
//!
//! ```no_run
//! use mediacollector::{Manager, Selection};
//!
//! # fn main() -> Result<(), mediacollector::Error> {
//! let manager = Manager::new()?;
//!
//! for session in manager.snapshot() {
//!     println!("{}: {:?}", session.app.id, session.track);
//! }
//!
//! if let Some(current) = manager.current(&Selection::all()) {
//!     println!("{:?}", current.status);
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Platform support
//!
//! - Windows 10 1809+ through the System Media Transport Controls (SMTC).
//! - Linux through MPRIS2 over D-Bus.
//! - Every other platform compiles, but [`Manager::new`] returns
//!   [`Error::UnsupportedPlatform`]. macOS has no public API for reading
//!   another application's now-playing information.
//!
//! # Events and snapshots
//!
//! [`Manager::snapshot`] always returns the current state and is cheap to
//! call. [`Manager::events`] returns an [`EventReceiver`] that reports
//! session additions, removals, and semantic changes. Position-only
//! recalibration is intentionally silent; use [`SessionInfo::position_at`]
//! to interpolate at the consumer's own cadence.

mod artwork;
mod backend;
mod error;
mod event;
mod manager;
mod selection;
mod types;
mod util;

pub use artwork::{Artwork, ArtworkOptions, ArtworkSource};
pub use error::{Error, EventRecvError, Result};
pub use event::{Event, EventReceiver};
pub use manager::{Manager, ManagerOptions};
pub use selection::Selection;
pub use types::{AppInfo, PlaybackStatus, Position, SessionId, SessionInfo, Track};
