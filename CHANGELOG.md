# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.0.6] - 2026-12-26

### Fixed

- Only quit on `Event::Gone` when the active Tern surface itself has closed (`!session.is_open(sf)`), avoiding premature exits when Tern evicts settled child nodes under its pane retention budget ([c6d78b8](https://github.com/nanyuantingfeng/tern-agy/commit/c6d78b8)).
- Prune stale `session_names` / `session_titles` entries on full session list refreshes and clear `pending_session` notifications on ACP startup failure ([c6d78b8](https://github.com/nanyuantingfeng/tern-agy/commit/c6d78b8)).

### Performance

- Eliminate duplicate `ToolCallUpdate` allocations (`ToolStep::call: Arc<ToolCallUpdate>`, in-place `Arc::make_mut` updates, zero-clone `CachedToolRender`), release multi-MB transcript `InlineImage::data` base64 buffers after uploading to Tern blobs, and share attached/queued/retry image payloads via `Arc<str>` ([c6d78b8](https://github.com/nanyuantingfeng/tern-agy/commit/c6d78b8)).
- Remove redundant 4 Hz `!dirty` DOM rebuilds while busy/connecting (relying on Tern's native client-side `elapsed` and `tool` timers), cache permission card renders (`PermissionPromptEvent`), `InspectTarget` payloads (`Arc`), and `ThoughtEntry` topic summaries, step prompt history without cloning all past prompts, and cache `active` state in memory inside `tern-plugin/agyx-restore` ([c6d78b8](https://github.com/nanyuantingfeng/tern-agy/commit/c6d78b8)).

## [1.0.5] - 2026-12-19

### Added

- Support mid-turn interrupt-and-steer (`Alt+Enter` / `Ctrl+Enter` / `Cmd+Enter`, composer `Steer` button, and queue `Steer` / `Steer all` actions): cancels the active ACP turn and immediately dispatches the steering prompt once cancellation settles, preserving the prompt back to the queue if aborted or disconnected ([be96102](https://github.com/nanyuantingfeng/tern-agy/commit/be96102)).
- Support batch queue delivery (`Batch all` default, switchable to `One-by-one` in `/settings` → **Queued follow-up delivery**) and explicit `Send all (N)` / `Steer all (N)` buttons in the queue strip and `/queue` modal, merging queued prompt texts in order and deduplicating attached files, directories, and images ([be96102](https://github.com/nanyuantingfeng/tern-agy/commit/be96102)).

## [1.0.4] - 2026-12-19

### Added

- Persist per-`TERN_PANE` ACP session bindings under `~/.local/state/agyx/pane-sessions/<pane_id>.json` with clean-exit vs. interrupted-exit tracking so `agyx` automatically restores its prior session when relaunched in an interrupted Tern pane ([e50097f](https://github.com/nanyuantingfeng/tern-agy/commit/e50097f)).
- Add `-r` / `--resume <id>`, `--restore [id]`, and `--new` CLI flags and preserve non-session launch flags (`--model`, `--mode`, `--thinking`, `--no-sandbox`, `--add-dir`, etc.) for restoration ([e50097f](https://github.com/nanyuantingfeng/tern-agy/commit/e50097f)).
- Bundle the optional [`tern-plugin/agyx-restore`](tern-plugin/agyx-restore) Tern host plugin to automatically relaunch active `agyx` shell panes with `--restore <sessionId>` after a Tern session daemon restart ([e50097f](https://github.com/nanyuantingfeng/tern-agy/commit/e50097f)).

### Changed

- Load or resume an initial ACP session directly after `initialize` instead of creating a throwaway empty `session/new` first, falling back gracefully to `session/new` if the previous session is no longer available ([e50097f](https://github.com/nanyuantingfeng/tern-agy/commit/e50097f)).

## [1.0.3] - 2026-12-16

### Fixed

- Abort ACP permission and elicitation cancellation-watcher Tokio tasks when requests are answered, cancelled, or cleaned up, and abort lingering prompt tasks on shutdown timeout ([4614b01](https://github.com/nanyuantingfeng/tern-agy/commit/4614b01)).
- Evict both `conversations` and `ui_states` in `SessionStateManager::evict_oldest`, prune unused `image_blobs` across session switches/deletions/submissions, and scope message image blob keys by session ID to avoid cross-session collisions ([4614b01](https://github.com/nanyuantingfeng/tern-agy/commit/4614b01)).
- Bound `read_workspace_text_preview` reads to `max_bytes + 1`, release buffer capacity on oversized OSC 5522 clipboard pastes and clean up unexpected error statuses, cap `AttachmentSizeCache` at 512 entries, and set `kill_on_drop(true)` on timed-out `tern` / desktop-notification child processes ([4614b01](https://github.com/nanyuantingfeng/tern-agy/commit/4614b01)).

### Performance

- Cache per-`ToolStep` render summaries, unified diff hunks, output previews, and shared `Arc` inspect payloads (`InspectTarget::Diff`/`Tool`), eliminating redundant per-frame `O(M*N)` LCS diff recomputation and large clones ([4614b01](https://github.com/nanyuantingfeng/tern-agy/commit/4614b01)).
- Eliminate per-frame base64 image cloning in `ensure_all_image_blobs`, avoid full `SessionUiState` / transcript clones on draft submit, retry, and export, and reduce idle polling wakeups when a Tern session waker is available ([4614b01](https://github.com/nanyuantingfeng/tern-agy/commit/4614b01)).
- Optimize `@` workspace filtering (`PreparedNeedle` hoisting and top-`k` selection), incremental UTF-16 inline token scanning, zero-allocation ASCII case-insensitive `/find` search, lazy `draft_key` cursor metrics, zero-copy streaming text chunks, and cached command catalog / parsed `/usage` quota rows / window title sync ([4614b01](https://github.com/nanyuantingfeng/tern-agy/commit/4614b01)).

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
