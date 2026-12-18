# mediacollector

[![CI](https://github.com/smtc2web/mediacollector/actions/workflows/ci.yml/badge.svg)](https://github.com/smtc2web/mediacollector/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/mediacollector.svg)](https://crates.io/crates/mediacollector)
[![docs.rs](https://docs.rs/mediacollector/badge.svg)](https://docs.rs/mediacollector)
[![MSRV](https://img.shields.io/badge/MSRV-1.85-blue.svg)](Cargo.toml)

Cross-platform, read-only media session collection for Rust.

`mediacollector` reads the sessions exposed by Windows SMTC and Linux MPRIS,
normalizes them into one model, and lets a caller enumerate every session or
select the most relevant one. It is synchronous and runtime-agnostic: no
Tokio, no async executor, no global state.

> Status: `0.0.x` experimental. The public API may change between 0.0 releases
> while the first two consumers are migrated.

## Platform support

| Platform | Source | Status |
| --- | --- | --- |
| Windows 10 1809+ | SMTC (System Media Transport Controls) | Supported |
| Linux | MPRIS2 over D-Bus | Supported |
| macOS | — | Not supported |
| Android / iOS / Web | — | Not supported |

macOS does not expose a public API for reading another application's
now-playing information. `MPNowPlayingInfoCenter` is write-only, and the
private `MediaRemote` framework is unreliable and not App Store safe. The
crate still compiles on macOS, but `Manager::new()` returns
`Error::UnsupportedPlatform`.

## What it gives you

- A single `SessionInfo` model for title, artists, album, album artist, track
  number, duration, position, playback status, application identity, and
  artwork.
- Multiple sessions as first-class data: `snapshot()` returns all of them.
- `current(&Selection)` with an application filter and a deterministic
  ranking (playing, track present, OS current session, most recently changed).
- Event notifications for session add/remove and semantic updates.
- Positions that can be interpolated at the consumer's own cadence with
  `SessionInfo::position_at`.
- Cover art resolved to raw bytes or preserved as a URL; no HTTP client and no
  global cache.

The library intentionally does **not** expose playback control, HTTP artwork
fetching, `data:` URIs, `mm:ss` formatting, or `serde` derives. Those belong to
the consumer.

## Install

```toml
[dependencies]
mediacollector = "0.0.3"
```

`0.0.1` is unusable on Windows: the SMTC backend read each WinRT async result
too early, so every query returned `BackendUnavailable`. Pin `0.0.2` or newer
there. Linux worked apart from `file://` artwork URLs, whose percent-encoding is
decoded properly only from this release on.

To work against the repository instead of the registry:

```toml
[dependencies]
mediacollector = { path = "../mediacollector" }
```

On Linux the library links against the system D-Bus library through the
`mpris` crate. For static or musl builds, enable the vendored D-Bus feature:

```toml
mediacollector = { version = "0.0.3", features = ["vendored-dbus"] }
```

## Quick start

```rust,no_run
use std::time::Instant;
use mediacollector::{Manager, Selection};

fn main() -> Result<(), mediacollector::Error> {
    let manager = Manager::new()?;

    for session in manager.snapshot() {
        println!("{}: {:?}", session.app.display_name(), session.track);
    }

    if let Some(current) = manager.current(&Selection::all()) {
        if let Some(position) = current.position_at(Instant::now()) {
            println!("{} at {position:?}", current.app.display_name());
        }
    }

    Ok(())
}
```

### Events

```rust,no_run
use std::time::Duration;
use mediacollector::{Event, Manager};

let manager = Manager::new()?;
let events = manager.events();

loop {
    match events.recv_timeout(Duration::from_secs(1)) {
        Ok(Event::SessionAdded(info)) => println!("added: {}", info.app.display_name()),
        Ok(Event::SessionUpdated(info)) => println!("updated: {}", info.app.display_name()),
        Ok(Event::SessionRemoved(id)) => println!("removed: {id}"),
        Ok(_) => {}
        Err(mediacollector::EventRecvError::Timeout) => continue,
        Err(_) => break,
    }
}
```

`Manager::events()` returns an independent receiver, so a consumer thread can
block on it while another thread owns and eventually drops the manager.

### Filtering

`Selection::with_app_filter` accepts one pattern per line, matched
case-insensitively against the application id and display name. `*` or an
empty filter matches every session.

```rust,no_run
use mediacollector::{Manager, Selection};

let manager = Manager::new()?;
let current = manager.current(&Selection::with_app_filter("spotify\nvlc"));
```

The filter is a pure selection helper, not a manager setting. Changing the
filter never restarts the watcher; pass a new `Selection` whenever you need
one.

## Position semantics

The watcher calibrates the position anchor in the background (500 ms while
something is playing, 1 s otherwise) but does not emit a tick event for it.
Call `SessionInfo::position_at(now)` whenever you render:

- `Playing`: interpolates with the reported playback rate.
- Anything else: returns the frozen position.
- The result is clamped to the track duration.

Seek discontinuities larger than one second are reported as
`Event::SessionUpdated`.

## Artwork

- Windows thumbnails and readable Linux `file://` paths are returned as
  `ArtworkSource::Bytes` with a sniffed MIME type.
- `http(s)` and unreadable URLs are returned as `ArtworkSource::Url`; the
  library never fetches them.
- Each manager has a bounded artwork cache (32 tracks by default, 10 MiB per
  image).
- The library reads files referenced by local MPRIS players. Do not forward
  that data to untrusted clients without considering the path's sensitivity.

## Features

| Feature | Default | Description |
| --- | --- | --- |
| `tracing` | no | Emit debug/warn events through the `tracing` facade. The library does not install a subscriber. |
| `vendored-dbus` | no | Build libdbus from source via `mpris/dbus-vendored` (Linux). |

## MSRV

Rust 1.85 (edition 2024). The Linux integration tests use `mpris-server`
(a dev-dependency) which currently requires a newer compiler; run those on
stable. The library itself is checked on 1.85 in CI.

## Development

```bash
# Linux: integration tests need a private session bus
dbus-run-session -- cargo test --all-targets

# Formatting, linting, docs
cargo fmt --check
cargo clippy --all-targets --features tracing -- -D warnings
cargo doc --no-deps --features tracing
```

Windows integration tests are not automated: they need a real SMTC session.
Use `cargo run --example sessions` / `cargo run --example watch` for a manual
smoke test.

The design notes live in `docs/design.md`.

## Releasing

Pushing a `vX.Y.Z` tag runs `.github/workflows/release.yml`: it checks the tag
against `Cargo.toml` and `CHANGELOG.md`, verifies the crate, publishes to
crates.io through Trusted Publishing (OIDC, no stored token), and creates a
GitHub release with the packaged `.crate` attached. See
[`docs/releasing.md`](docs/releasing.md) for the one-time crates.io and GitHub
environment setup and the step-by-step release checklist.

## License

MIT. See [LICENSE](LICENSE).
