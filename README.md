# Photon-rs

A Rust rewrite of [Photon](https://github.com/iqbaldalban-93/Photon), an unofficial Google Photos desktop uploader and library manager.

> **Status: early port / foundation.** This repository is a clean Rust implementation, not a completed feature-equivalent port. Google Photos authentication and upload protocol, desktop UI, browser library, account sync, and tray integration remain to be ported and verified.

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

The current foundation includes media discovery (including signature checks for ambiguous video extensions), validated TOML configuration, first-load import of the original Go YAML `Photon.config` (the source file is preserved), and filename capture-date parsing. EXIF capture-date extraction (JPEG/TIFF) is implemented; the Google Photos workflows are not implemented yet. Features are being ported incrementally; see [PORTING.md](docs/PORTING.md).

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
```

## Supported media extensions

The scanner recognizes common images, RAW formats, and videos. It does not upload anything or contact Google Photos.

## Compatibility and data

The original Go application stores configuration and upload history in its Photon data directory. This port does not yet read or migrate those files. Keep the original data directory backed up and continue using the Go application for production uploads until the Rust implementation explicitly documents migration and feature parity.

## License

The original project is described in its repository; this rewrite's license and any reuse of original implementation code must be reviewed before redistribution. This repository currently contains a clean-room Rust foundation and references the original project for behavioral requirements.
