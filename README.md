# Photon-rs

A Rust rewrite of [Photon](https://github.com/iqbaldalban-93/Photon), an unofficial Google Photos desktop uploader and library manager.

> **Status: early port / core CLI.** This repository is a clean Rust implementation, not a completed feature-equivalent port. Imported-credential authentication, media uploads, and album listing are implemented, but have not been validated against a live Google Photos account. OAuth onboarding, token-binding cryptography, desktop UI, browser library, account sync, and tray integration remain incomplete.

## Goals

- Preserve the original Photon's user-facing workflows and data safety.
- Implement the core in Rust with explicit async task cancellation and resumability.
- Keep the desktop GUI, terminal UI, and browser library as clients of one shared engine.
- Never silently delete source files; destructive actions must be opt-in and recoverable.

## Planned architecture

| Crate/module | Responsibility |
| --- | --- |
| `photon-core` | Configuration, media discovery, metadata, hashing, domain types |
| `photon-gphotos` | Google Photos authentication, API client, upload protocol, albums |
| `photon-engine` | Queued uploads, concurrency control, pause/resume/cancel, retries |
| `photon-storage` | SQLite upload/sync history and migrations |
| `photon-desktop` | Tauri desktop UI, tray, notifications, watched folders |
| `photon-console` | Ratatui terminal interface |
| `photon-web` | Optional browser library |

The current CLI includes media discovery, validated TOML configuration, legacy Go configuration/history migration, EXIF and filename capture-date parsing, SHA-1 fingerprinting, and account-scoped SQLite upload history. The Google Photos client supports imported-credential bearer-token refresh, duplicate checks, streamed media uploads, commits, and album listing/management. `photon upload` runs bounded concurrent workers using the configured upload-thread limit and supports Ctrl-C cancellation. These private API flows still need live-account verification; token-binding credentials and OAuth onboarding are not yet supported. Features are being ported incrementally; see [PORTING.md](docs/PORTING.md).

## Build

Requires a stable Rust toolchain.

```sh
cargo build
cargo test
cargo run -- --help
cargo run -- scan ./photos --recursive
cargo run -- config-init
cargo run -- config-show
cargo run -- date-from-filename ./photos/IMG_20240102_030405.jpg
cargo run -- exif-date ./photos/photo.jpg
cargo run -- resolve-date ./photos/photo.jpg
cargo run -- history-count
cargo run -- fingerprint ./photos/photo.jpg
cargo run -- list-albums
cargo run -- create-album "Holiday"
cargo run -- rename-album ALBUM_KEY "New name"
cargo run -- delete-album ALBUM_KEY
cargo run -- add-to-album ALBUM_KEY MEDIA_KEY_1 MEDIA_KEY_2
cargo run -- remove-from-album ALBUM_KEY MEDIA_KEY_1
cargo run -- upload ./photos --recursive
cargo run -- upload ./photos --recursive --always-deduplicate
```

## Supported media extensions

The scanner recognizes common images, RAW formats, and videos. `scan` is local-only; `upload` sends discovered media to Google Photos.

## Compatibility and data

The Rust port imports a legacy `Photon.config` YAML file into TOML on first load and can import the Go `uploads` table when exactly one credential and a selected account are configured. The YAML file and legacy SQLite table are preserved. Other data-directory assets and multi-account/sync history are not yet migrated. Keep a backup. The Rust CLI's Google Photos flows are not yet verified against a live account, so retain the Go application for production-critical uploads until end-to-end authentication, upload, and recovery tests are complete.

## License

The original project is described in its repository; this rewrite's license and any reuse of original implementation code must be reviewed before redistribution. This repository currently contains a clean-room Rust foundation and references the original project for behavioral requirements.
