# Changelog

All notable changes to this project are documented here.

## 0.0.3 - 2026-12-18

### Added

- GitHub Actions release pipeline (`.github/workflows/release.yml`): pushing a
  `vX.Y.Z` tag verifies the crate, publishes it to crates.io, and creates a
  GitHub release with the packaged `.crate` attached.
- crates.io Trusted Publishing via OIDC (`rust-lang/crates-io-auth-action`); no
  long-lived crates.io token is stored in the repository. Setup and the release
  checklist live in `docs/releasing.md`.
- CI now also runs `cargo package`, so packaging failures are caught before a
  release, and superseded pull-request runs are cancelled.

## 0.0.2 - 2026-12-15

### Fixed

- Windows SMTC backend: WinRT async results are now read only after the
  operation settles. `windows` 0.101 exposes just the raw COM members of
  `IAsyncOperation`, so calling `GetResults()` immediately after starting the
  operation failed with `E_ILLEGAL_METHOD_CALL` (0x8000000E) and every
  `Manager::new()` returned `Error::BackendUnavailable` — no sessions were ever
  reported. `RequestAsync`, `TryGetMediaPropertiesAsync`, and the thumbnail
  `OpenReadAsync` / `ReadAsync` pair all wait on `Status()` now (2 ms polling,
  5 s deadline, then `Cancel`).
- Linux MPRIS backend: `file://` artwork URLs are decoded without the `url`
  crate, so percent-encoded paths (spaces, CJK, `\` separators) resolve to a
  real file instead of a literal `%20` path, and a non-`file` scheme is rejected
  rather than treated as a path. This also drops the idna/ICU dependency chain
  that needed Rust 1.86/1.88 and broke the 1.85 MSRV build.

## 0.0.1 - 2026-12-12

Initial extraction.

### Added

- `Manager` with a synchronous watcher thread, `snapshot()`, `current()`, and
  `EventReceiver`; no async runtime dependency.
- Unified `SessionInfo` / `Track` / `Position` / `PlaybackStatus` / `Artwork`
  model with multiple-artist support and monotonic position interpolation.
- Windows SMTC backend: multi-session enumeration, per-session events, OS
  current-session tie-break, package display-name resolution, thumbnail bytes.
- Linux MPRIS backend: player enumeration, metadata/status/position polling,
  instance-level artwork LRU, percent-decoded `file://` artwork.
- `Selection` with smtc2web-compatible application filters.
- Bounded, coalescing event queue; lifecycle events are preserved.
- Optional `tracing` instrumentation and `vendored-dbus` feature.
- Unit tests, a Linux fake-MPRIS integration test, examples, and CI for
  Linux/Windows, MSRV 1.85, clippy, rustdoc, and Windows arm64.
