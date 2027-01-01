# AGENTS.md

Pumice is a native Windows 11 x64 Markdown desktop editor written in Rust (edition 2024, resolver 3) and GPUI (`0.2.2`). Each window hosts document tabs in one or two panes. Within each tab, Live (block-virtualized) and Source (line-virtualized) modes share one source text, selection, and undo/redo history.

For deeper local design notes (when present; `/docs/` is gitignored), see [docs/architecture.md](docs/architecture.md) and [docs/requirements.md](docs/requirements.md).

## Workspace & Layering

The workspace has three crates with strict one-way dependencies:

```text
app/ ─▶ features/ ─▶ ui/ ─▶ {pumice-core, pumice-storage}
                              pumice-storage ─▶ pumice-core
```

- `crates/core` (`pumice-core`): Pure logic—`Document` (`Rope`, UTF-8/UTF-16, undo/redo), `markdown/` (`emoji`, `guard`, `html`, `image_syntax`, `math`, `model`, `parse`, `patch`, `query`, `scanners`, `stats` aligned with Typora 1.14.9), `blocks` (`BlockTree`, `BlockMetrics`), `rows`, `search` (`FindOptions`, `find_matches_with`, `expand_replacement`, `replace_all_matches`), `list/`, `table`, `wrap`, `highlight/`, and `edit_rules/`. No UI or filesystem I/O.
- `crates/storage` (`pumice-storage`): Persistence under `%LOCALAPPDATA%\Pumice` (`settings.json` including `workspace_session`, `drafts/` with per-tab `session-<window_id>-<tab_id>.json` metadata and readable source archives, `draft-assets/` for regular file-based images), `shortcuts` (customizable command catalog, key canonicalization & conflict resolution), atomic file I/O with BOM & SHA-256 conflict detection, Typora-compatible picture path resolution/formatting & copy/save/move, and `library/` folder scan/filter/sort/search/watcher.
- `crates/desktop` (`pumice`): GPUI desktop application:
  - `src/ui/`: Business-agnostic UI primitives, `anim`, `caret`, `clipboard` (Win32 multi-format `CF_HDROP` / `CF_HTML` / lossless images / `CF_DIBV5` / `CF_DIB` read & write), `external_drag` (Win32 OLE `IShellItem` / `SHDoDragDrop`), `ole_drop` (Win32 OLE `IDropTarget` + `IDropTargetHelper` + `AsyncQueue`), `shortcuts` (`ActiveShortcuts` via GPUI `Global`, read via `AppShortcuts`), `safe_text`, `smooth_scroll`, `table`, `tooltip`, and `theme/` (`ActiveTheme` injected via GPUI `Global`, read via `cx.theme()`).
  - `src/features/`: Independent `gpui::Entity<T>` modules (`editor`, `sidebar`, `outline`, `settings`, `table`) communicating upward via `EventEmitter` only. Must not reverse-import `app/` or `Workspace`. Inside `editor` and `table`, sub-components integrate via Host traits (`TableHost`, `CodeBlockHost`, `PictureHost`).
  - `src/app/`: Top-level `Workspace` orchestrator, standalone singleton `SettingsWindow`, and multi-window `AppHub` (`workspace.rs`, `panes.rs`, `tabs_bar.rs`, `empty_workspace.rs`, `settings_window.rs`, `hub.rs`, `file_menu.rs`, `view_menu.rs`, `editor_context_menu.rs`, `quick_open.rs`, `rename_modal.rs`, `table_modal.rs`, `image_folder_modal.rs`, `drop.rs`, `files.rs`, `http.rs`, `bindings.rs`, `titlebar.rs`, `content_footer.rs`, `editor_toolbar.rs`, `find_bar.rs`, `sidebar_hover.rs`, `palette.rs`, `toast.rs`, `zoom_bar.rs`, `welcome.rs`).

## Critical Invariants

- **Coordinates**: All core and editor positions are UTF-8 byte offsets with half-open `Range<usize>`. IME (`features/editor/input.rs`) converts UTF-16 ↔ UTF-8 through `Document::to_utf16` and `Document::from_utf16`.
- **Async Staleness Guards**: `generation` increments on document load; `revision` increments on edits and undo/redo. Async parse and disk-check results must validate both before applying.
- **Edit Entry & Viewport Stability**: All editor mutations go through `EditorView::replace_with` (`features/editor/commands/edit.rs`), using `diff_block_splice` to preserve measured `ListState` bounds instead of resetting all items. Outline/TOC/`#anchor` jumps run a 240ms `ease_out_quint` animation driven in `render_editor_viewport` (`features/editor/render/viewport.rs`).
- **Focus & Esc Chain**: Opening or switching document tabs leaves the editor unfocused (caret hidden) until clicked. `Workspace::dismiss` (`app/workspace.rs`) cancels any active tab or sidebar drag before closing overlays in strict priority order (file menu → view menu → tab context menu → editor context menu [submenu → main menu] → rename / insert-table / image-folder modal → quick open → sidebar menus → inline rename/create → palette → content-footer word-count popover / editor toolbar menus → zoom bar [cancel edit → close] → tab list → find bar → sidebar search → floating sidebar → lightbox → footnote preview → table/code-block/IME → emoji/fence suggest → emoji/math/diagram/HTML/picture edit). A focused lightbox handles `Esc` in its own key context. Single-line `ui::Field` inputs use their own `Field` key context (fixed `Ctrl+C/X/V/A` and basic navigation) isolated from customizable `Editor` shortcuts. The standalone `SettingsWindow` (`app/settings_window.rs`) runs its own Esc chain (inline shortcut record → key-search recording → shortcut context menu → glob modal → dropdown → clear shortcut search → clear global search → validate & close window).
- **Tab ownership**: Bind each document and its editor to a stable `TabId`. Async file reads and writes resolve that ID before applying results. The focused pane supplies the status bar, sidebar, outline, find bar, and editor toolbar.
- **Persistence Compatibility**: Keep field-level `serde` backward compatibility on `settings.json` and current per-tab draft metadata (`#[serde(default)]` for new fields). Startup clears obsolete draft formats and their exclusive archives.
- **Spacing Single Source**: Editor vertical block spacing in `features/editor/layout.rs` must reuse `pumice_core::blocks::{BlockMetrics, PARAGRAPH_GAP, LIST_ITEM_GAP, margins_for}`.
- **Toggle Hit Target**: Boolean switches must use `ui::ToggleSwitch` (composed inside non-interactive `ui::SwitchRow`). Never bind `on_click` or `PointingHand` to an enclosing setting row/card; only clicking the `38×22px` switch capsule toggles state.

## Build & Verification

Requires Windows 11 with Rust MSVC toolchain (>= 1.95, pinned in `rust-toolchain.toml`), Visual Studio C++ Build Tools, and Windows SDK (`fxc.exe` is required for release builds; set `GPUI_FXC_PATH` if not in `PATH`).

Do not run a full or release build after every edit; pick the cheapest check that fits the change:

- **While editing**: rely on IDE / rust-analyzer diagnostics. Run `cargo check --locked -p <crate>` only to confirm a change compiles; it skips codegen and linking and is much cheaper than `cargo build`.
- **After a logic change**: run targeted tests for the touched crate/module (e.g. `cargo test --locked -p pumice-core <filter>`). Reserve `cargo test --workspace --locked` for acceptance points, PR readiness, or when explicitly requested.
- **When you need to run the app or validate linking / GPUI shader compilation**: `cargo build --locked -p pumice` (debug build). Use `--release` only for release or performance verification.
- **Before handoff / acceptance**: `cargo test --workspace --locked`, and a release build only if packaging or performance matters.

`cargo check` and `cargo test` verify types, borrowing, traits, macro expansion and test logic; `cargo build` adds codegen and linking but does not prove runtime behavior. Report only the checks that actually ran.

```powershell
cargo check --locked -p pumice
cargo test --workspace --locked
cargo test --locked -p pumice-core
cargo test --locked -p pumice-storage
cargo build --release --locked -p pumice
```

## Repo Conventions

- All source and documentation files use UTF-8; code comments are written in Simplified Chinese.
- Do not create git commits unless explicitly requested by the maintainer.
