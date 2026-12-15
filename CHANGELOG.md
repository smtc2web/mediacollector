# Changelog

All notable changes to this project are documented here.

## Unreleased

### Fixed

- Windows SMTC backend: WinRT async results are now read only after the
  operation settles. `windows` 0.101 exposes just the raw COM members of
  `IAsyncOperation`, so calling `GetResults()` immediately after starting the
  operation failed with `E_ILLEGAL_METHOD_CALL` (0x8000000E) and every
  `Manager::new()` returned `Error::BackendUnavailable` — no sessions were ever
  reported. `RequestAsync`, `TryGetMediaPropertiesAsync`, and the thumbnail
  `OpenReadAsync` / `ReadAsync` pair all wait on `Status()` now (2 ms polling,
  5 s deadline, then `Cancel`).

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
