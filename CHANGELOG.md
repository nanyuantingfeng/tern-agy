# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.0.2] - 2026-12-13

### Fixed

- Render follow-up single/multi-select options as full-width vertical wrapping buttons inside the follow-up modal so long labels no longer clip at the right edge ([e8aff81](https://github.com/nanyuantingfeng/tern-agy/commit/e8aff81)).
- Style the tool approval badge as a pill capsule with centered vertical alignment while preserving Tern's native theme colors ([e8aff81](https://github.com/nanyuantingfeng/tern-agy/commit/e8aff81)).

## [1.0.1] - 2026-12-12

### Fixed

- Complete `/` slash commands (including ACP skills without `input.hint`) into the composer as `/<name> ` on `Tab` instead of immediately submitting them ([810665c](https://github.com/nanyuantingfeng/tern-agy/commit/810665c)).

### Changed

- Remove unused `install.sh` script in favor of Homebrew, prebuilt shell installer, and `cargo install --path . --locked` ([a6baf94](https://github.com/nanyuantingfeng/tern-agy/commit/a6baf94)).

### Documentation

- Clarify `Tab` slash-command completion behavior in `/keys` and `README.md` ([810665c](https://github.com/nanyuantingfeng/tern-agy/commit/810665c)).

## [1.0.0] - 2026-12-12

### Added

- Initial Rust release of `agyx`, a native Tern Surface Protocol (`tern-sdk`) frontend for the official Antigravity CLI (`agy acp --sandbox`) over ACP v1 ([873e0e2](https://github.com/nanyuantingfeng/tern-agy/commit/873e0e2)).
- Native Tern integrations: OSC 7501 program status, OSC 2 dynamic pane titles, OSC 5522 rich clipboard paste, OSC 9 + desktop notifications, `tern open --split right`, and automatic non-Tern fallback to `agy` ([873e0e2](https://github.com/nanyuantingfeng/tern-agy/commit/873e0e2)).
- Automated multi-platform release builds (macOS `arm64`/`x86_64`, Linux `arm64`/`x86_64`), shell installer, and Homebrew tap publishing (`nanyuantingfeng/homebrew-tap`) via `cargo-dist` ([3422fdf](https://github.com/nanyuantingfeng/tern-agy/commit/3422fdf)).
