# Porting plan

This plan tracks the behavioral surface documented by the Go Photon application. Checkboxes indicate implementation status in this Rust repository, not design intent.

## Foundation

- [x] Rust project and CLI entry point
- [x] Supported-media extension scanner and signature checks for ambiguous `.ts`, `.mod`, and `.tod` files
- [x] Rust configuration model, defaults, validation, TOML persistence, and config-path resolution
- [x] Import legacy Go YAML `Photon.config` into TOML on first load (source file preserved)
- [x] Portable `data` directory detection and Go data-file migration (history, resume state, library data, and config)
- [x] SQLite upload-history v2 schema, account-scoped lookup/record/count/clear, and legacy single-account Go table import (source table preserved)
- [x] SHA-1 file fingerprinting (canonical path, size, mtime, content hash)
- [x] Persistent fingerprint cache and hash reuse
- [x] Filename capture-date parsing (camera timestamps, date-only names, Unix milliseconds)
- [x] EXIF capture-date extraction from JPEG/TIFF, including timezone offsets
- [x] Config-driven upload timestamp precedence: EXIF, filename, then filesystem mtime

## Google Photos integration

- [ ] OAuth cookie exchange / account onboarding and secure credential storage
- [x] Bearer-token refresh/cache for imported credentials, expiry skew, and 401 invalidation (token-binding aliases explicitly rejected until ported)
- [x] Account listing and selection for imported multiple credentials (tokens never displayed)
- [x] HTTP transport for hash check, upload-token request, streamed media transfer, and commit; proxy support and injectable bearer-token provider
- [ ] Token-binding cryptography and full auth error coverage
- [x] Minimal Protocol Buffers wire codec for Google Photos API request/response payloads
- [ ] Resumable upload-token / media transfer / commit pipeline
- [x] Duplicate detection by remote hash
- [x] Album listing request, authenticated client method, and `list-albums` CLI command
- [x] Parse album metadata from Google Photos library-state responses
- [x] Album creation, add/remove/rename/delete requests, and response parsing
- [x] Album batching planner (500 items/request, 20,000 items/album) with split-name behavior

## Upload engine

- [x] Sequential CLI batch queue (`upload-queue` processes paths in order; a failed batch stops the queue)
- [x] Bounded concurrent workers (1–32)
- [x] Adaptive concurrency: reduce by one on transient retry; restore one worker after five clean file completions
- [x] Streamed per-file upload byte progress with throttled updates
- [x] Aggregate transfer progress, rolling speed, ETA, and CLI progress events
- [x] Cooperative cancellation of active upload requests and while waiting for an upload slot
- [x] Persist incomplete batches and remaining sequential queue batches atomically; `photon resume` continues the active batch then queued batches
- [x] Pause the worker queue between files with `photon upload-pause` / `photon upload-unpause` (in-flight requests finish)
- [x] Skip a file before its upload starts with `photon upload-skip PATH` (in-flight uploads finish)
- [x] Remove files from future persisted queue batches with `photon queue-remove PATH`
- [x] Retry transient upload requests and automatically retry failed files once
- [x] Optional move-to-trash only after verified successful upload

## Other workflows

- [x] Watched-folder monitoring with settle/debounce behavior, recursive discovery, configured albums, and startup scan
- [x] Watched-folder CLI management: add/list/remove/enable/disable and album reassignment
- [x] Account-sync engine core: source/target/history traits, per-target SHA-1 duplicate lookup, bounded workers, temporary downloads, pause/resume/cancel, and status accounting\n- [ ] Google Photos source/target adapters, durable per-target sync-history schema, and account-sync CLI
- [ ] Browser library server and web UI
- [ ] Desktop UI, tray lifecycle, and system notifications
- [ ] Terminal dashboard and keyboard navigation

## Verification

- [x] Unit tests for configuration defaults, validation, persistence, legacy YAML migration, media detection, and filename timestamps
- [x] Unit tests for EXIF metadata, timezone offsets, and upload timestamp fallback
- [x] Unit tests for upload history (account isolation, identity lookup, idempotent legacy import, fresh-record precedence, and clear)
- [ ] Mocked HTTP tests for authentication and upload protocol
- [x] Unit tests for album Protocol Buffers request/response layouts
- [x] Adaptive concurrency tests (backoff, recovery, limits, slot wake-up, and cancellation)
- [x] Resume-batch serialization, incomplete-file tracking, durable queued-batch recovery, legacy resume-file compatibility, owner-only permissions, and resume CLI parsing
- [ ] End-to-end integration tests for interruption and restart recovery
- [x] Cross-platform CI (Linux, Windows, macOS)
- [ ] Documented migration and backup procedure

## Porting principles

1. Port behavior, not Go implementation details.
2. Keep network operations behind testable traits and mock all remote interactions in tests.
3. Persist state transitions before reporting work as complete.
4. Cancellation and pause must be cooperative and must not corrupt an in-flight upload.
5. Do not delete or move originals until remote commit success is confirmed.
6. Treat Google Photos' undocumented/private endpoints as unstable and isolate them behind one client module.
