# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

## [1.10.2] - 2026-12-13

### Fixed
- Changing directory keeps the previous listing until the new one succeeds. FTP create, upload, and download stop when the parent directory cannot be entered.
- New File does not truncate a name that is already there. A replace keeps the current file until the new copy is complete.
- A transfer retry stays on the site that queued it. An unchecked edit or folder scan is not queued, and a download includes every selected folder.
- The header shows the live connection. Plain FTP says unencrypted. Dialogs, marks, and the queue use the same names.
- Compare matches names and metadata, including case and file type. `V` hides rows that already match. Large folder scans stay responsive.
- The Linux window launcher is named `dd_ftp GUI` in the application menu. The terminal launcher stays `dd_ftp`.

## [1.10.1] - 2026-11-28

### Added
- The installer copies the approved desktop icon (SVG and 48/256/512 PNGs) into the hicolor theme and sets `Icon=dd_ftp` on both launchers. Release archives include `assets/icons/`, so a curl install can find them.

## [1.10.0] - 2026-11-27

### Added
- `./install.sh --gui` and `--both` install the desktop client. `--tui` installs the terminal and does not build the window. The README Window section describes that client. Tutorial captions that named F1 as help now say Settings.
- The window compares directories, follows the mouse, and lists every key on Help. Shift+C shows `[L]`, `[R]`, `[=]`, and `[≠]`. Click, shift-click, double-click, the path bar, the wheel, and the scrollbar match the terminal. Help rows are the action, the window chord, and the terminal chord. Toasts cover save, bookmark changes, transfer end, disconnect, and rejected actions.
- The window creates, renames, and deletes remote files and folders, chmods on SFTP, and edits a remote file through a private cache. Large, binary, and newer-remote prompts match the terminal.
- The window queues uploads, downloads, and moves. Directories are walked. The queue shows pending, active, and failed jobs, with retry, cancel, a worker cap, and the overwrite prompt.
- The window loads and saves bookmarks in `sites.toml` with no password field. Passwords stay in the OS keyring. A bookmark can connect, edit, delete, or become the default. `B` saves the form. Auto-connect uses the Session flag. Ctrl+P opens the SSH key picker. Ctrl+K reports keyring health.

## [1.9.0] - 2026-11-26

### Added
- The window's local pane matches the terminal's local browser: sort, filter, hide-dotfiles, marks, page keys, and a path bar.
- The window connects over SFTP, FTP, or FTPS, lists the remote pane, and prompts for an unknown SFTP host key. `DD_FTP_PASS` is removed after it fills the form.

### Changed
- README is the terminal feature spec (protocols, keys, transfers, files, settings). GUI parity is phased in `GUI_PARITY.md`.

## [1.8.4] - 2026-11-25

### Added
- `dd_ftp-gui`, a 1280×800 window. Settings is Themes, Window, Session, and Help. `install.sh` asks for the terminal, the window, or both (`--tui`, `--gui`, `--both`). `INSTALL_GUI=1` installs both. A window-only install leaves the theme file alone.

### Changed
- F1 and F2 toggle one Settings sheet (Themes, Session, Help). F3 opens Session. Uninstall leaves `dd_ftp_theme.yml` in place.
- Bracketed paste lands in the active text field as one insert.

## [1.8.3] - 2026-11-09

### Added
- `install.sh` writes a Linux desktop launcher so the TUI appears in the application menu. `--uninstall` removes that launcher along with the binary and the default theme.

## [1.8.2] - 2026-10-31

### Added
- F2 opens the installed Omarchy themes. Enter applies one, e edits its colors, and a save stores the theme name so the app re-reads colors.toml.
- Theme save, settings save, bookmark changes, transfer completion and failure, disconnect, and action rejections show a toast. Connecting, listing, and transfers in progress stay on the footer.

### Changed
- Toasts match the other ldnddev apps: a 60-column box above the footer, with the status color shifted until the text clears 4.5:1 on the modal background.

## [1.8.1] - 2026-10-19

### Fixed
- Downloads refuse a symlink at the destination, and creating a remote file no longer uses a predictable path under the system temp directory. Folder upload skips file symlinks that point outside the folder. The edit cache is private to your user, and a newly created `~/.ssh` is mode `0700`.
- FTP data connections stay on the server you connected to. A command argument with a newline or NUL is rejected. A plain FTP session says it is unencrypted in the status line.
- Passwords are left out of debug output and out of saved config. `sites.toml` and the app config are mode `0600`, and `DD_FTP_PASS` is removed from this process after startup. Keyring names no longer treat `@` and `_` as the same character.
- The installer stops when `SHA256SUMS` cannot be downloaded, and it refuses an archive member that is absolute or contains `..`.

## [1.8.0] - 2026-10-11

### Changed
- The queue panel sizes to its jobs. With nothing pending, active, or failed it is a 3-row strip (title, worker summary, bottom border), even when that pane is focused. Each visible job adds a row, up to 8, or 12 while the queue pane is focused. File lists take the freed rows.

## [1.7.0] - 2026-09-28

### Added
- PageUp / PageDown / Home / End jump by page or to the first/last row in file lists, help, the queue, bookmarks, and the SSH key picker
- F3 settings persist worker count, last local path, hide-dotfiles, overwrite default, and auto-connect of the default bookmark to `~/.config/ldnddev/dd_ftp.toml`
- Queue pane selection: click a row, `A` retries all failed jobs, `x` / Delete cancels or removes the highlighted job
- Ctrl+a marks every visible row in the focused file pane; filter Enter keeps the pattern when closing the bar
- Click a Local/Remote path-bar segment to cd there; double-click the current segment to go to the parent

### Changed
- Transfer workers reuse a connected SFTP/FTP session across jobs and reconnect only when a reused session fails
- The UI waits on terminal events, transfer progress, and IO together, so bars and listings update without a 150ms poll
- Disconnect and quit cancel workers in the background instead of waiting up to two seconds on the key path
- Local directory listings run off the UI thread; browse and refresh stay available while a folder scan fills the queue
- Transfer progress is sent at most every 100ms (the last chunk is always sent)
- Status names the busy reason (`busy: scanning folder`, `busy: listing remote`, …) instead of a bare `busy`
- File lists keep a cached filter/sort view and rebuild only when the listing, filter, or sort changes
- The TUI redraws only after a state change, a resize, scrollbar hover, or the 150ms busy pulse; idle mouse motion, key-release, and toast wait ticks skip a frame

## [1.6.1] - 2026-09-17

### Fixed
- Vendored `ldnddev_theme` in `crates/ldnddev_theme` so GitHub releases and `install.sh` no longer need a sibling repo

## [1.6.0] - 2026-09-17

### Added
- F2 live theme editor (shared `ldnddev_theme`): preview tokens, save to local or global `dd_ftp_theme.yml`

## [1.5.0] - 2026-09-17

### Added
- Remote edit (`E`): download to cache, open `$VISUAL`/`$EDITOR`, upload on change; prompts for large/binary files and remote-changed conflicts
- Settings panel (`F3`) saves `editor` to `~/.config/ldnddev/dd_ftp.toml` (`$VISUAL`/`$EDITOR` still override)

## [1.4.0] - 2026-09-16

### Added
- Delete and move use the marked set (or the focused row); pane titles show a mark count
- Shift+j/k and Shift+click extend a mark range; Esc clears marks when no modal/compare is open
- Overwrite prompt can apply skip / overwrite / auto-rename to remaining **newer** destinations (`N` / `A` / `t`)

## [1.3.0] - 2026-09-15

### Added
- Curl one-line installer that downloads the matching GitHub package for this OS/CPU, with a source-build fallback
- GitHub Actions release workflow that publishes Linux, macOS, and Windows packages plus checksums
- Working loader animation (`▃ d_d ▃` → `▅ d_d ▅` → `█ d_d █`) in the header, footer, and queue while connect, list, file ops, scan, or transfers run

## [1.2.0] - 2026-09-04

### Added
- Unique cancel key (`Ctrl+C`); `C` stays directory compare; F1/F2 toggle closed; Enter opens dirs and queues files
- Recursive folder upload/download with overwrite/skip/rename prompts (default skip)
- SFTP host-key TOFU against `~/.ssh/known_hosts`; path-escape guards on local and remote names
- File list columns (name, size, date, permissions); disconnected remote empty state; error toasts
- Multi-select (Space), SFTP chmod (`p`), sort (`s`/`S`), hide-dotfiles (`.`), transfer speed/ETA
- Help overlay and README generated from a single `KEYMAP` table; compare badges in existing lists

### Changed
- Selection indexes the visible (filtered) list; FTP downloads use `cwd + name` instead of the raw LIST line
- Connect, list, and file operations run off the UI thread; UI SFTP session is persistent; FTP transfers stream with progress/cancel
- CLI split into modules; live protocol sessions moved out of `AppState` into a CLI `Runtime`; `RemoteSession` implemented for FTP/FTPS

### Fixed
- Dead cancel keybind shadowed by compare; empty remote refresh leaving stale listings; post-transfer SFTP-only relist
- Filter highlight/action desync; leftover DEBUG delete status; theme reloaded from disk every frame

## [Unreleased] - 2026-06-16

### Added
- Remote file operations now fully wired over the `RemoteSession` trait for SFTP and FTP/FTPS:
  - rename remote files/directories
  - delete remote files and directories (`rmdir` vs `unlink`/`rm` chosen by entry kind)
  - create remote directories (`mkdir`)
- New trait methods on `dd_ftp_core::RemoteSession`: `rename`, `remove_file`, `remove_dir`, `create_dir` (implemented in `SftpSession` via `ssh2`, and as inherent methods on `UnifiedFtpSession` via `async_ftp`)
- Mouse support in input fields: click-to-position caret and click+drag text selection, with cursor and selection rendering
- Keyboard cursor editing in input fields (arrows, Home/End, word delete, selection)
- `TextField` cursor + selection model now backs the prompt and Quick Connect fields
- Toast notifications and visual alignment to the shared `LDNDDEV_TUI_VISUAL_STANDARD.md` (theme tokens, layout, spacing)

### Changed
- New-item prompt: `Ctrl+n` opens a single prompt; `Tab` toggles between File and Folder (replaces `Ctrl+Shift+N`, which conflicted with terminal emulators such as WezTerm)
- Remote create-file now uploads the staged empty file synchronously before cleanup, so the file reliably exists on the server
- Remote create/rename/delete refresh the remote pane listing on success

### Fixed
- Remote rename was a no-op stub ("not implemented") — now performs the operation
- Remote delete was a no-op stub — now deletes files and directories
- Remote folder creation was a no-op stub — now creates the directory
- Remote file creation race: the temp source file was deleted immediately after queuing, so the async worker uploaded nothing; create now completes before the temp is removed
- Remote paths for create/rename/delete are built from `remote_cwd` + entry name (correct for FTP, whose `FileEntry.path` holds the raw `LIST` line) instead of relying on `entry.path`
- Scrollbar drag includes cancelled jobs in the queue total; mouse-wheel list scroll is guarded behind open modals

## [v0.4.0-phase4] - 2026-04-04

### Added
- FTPS explicit TLS support in unified crate `dd_ftp_ftp` using `async_ftp` secure mode (`AUTH TLS` upgrade before auth)
- FTPS transfer path now supports:
  - connect
  - list (`NLST`)
  - upload
  - download
- FTPS root trust setup with compatible rustls stack (`tokio-rustls 0.23`, `webpki-roots 0.22`)

### Changed
- Unified FTP/FTPS crate is now the primary runtime path for FTP-family transfers
- Removed active FTP/FTPS implementations from `dd_ftp_protocols` exports (SFTP-only exports remain)
- Dependency alignment for FTPS compatibility:
  - `async_ftp` now uses `secure` feature
  - `tokio-rustls` pinned to `0.23` to match `async_ftp` secure API
  - `webpki-roots` pinned to `0.22`
- Linux keyring backend now explicitly enabled via `keyring` feature set (`linux-native-sync-persistent`) for durable password persistence

### Added
- Parallel transfer worker scheduling in CLI runtime (up to `worker_max_concurrency`, default `2`)
- Queue header now reports active worker usage (`active/max`)
- Queue pane now renders per-job rows (active/pending/failed) with compact progress bars and truncation
- Queue pane expands when focused to show more rows (A/P/F) with improved density
- Theme file support in UI with lookup order:
  - `./dd_ftp_theme.yml`
  - `~/.config/ldnddev/dd_ftp_theme.yml`

### Fixed
- FTPS compile/runtime blockers from mixed rustls API generations (0.20 vs 0.23+ styles)
- Type inference issue in `retr(...)` callback return type for FTPS downloads
- Bookmark edit/save flow now updates existing bookmark records instead of returning "Bookmark already exists"
- Bookmark password persistence now survives app restarts on Linux with keyring backend enabled
- Added keyring health check UX + error modal diagnostics to expose backend failures clearly

## [v0.3.0-phase3] - 2026-04-04

### Added
- Real SFTP upload/download operations in `dd_ftp_protocols::SftpSession`
- Async background transfer worker with queue-driven processing
- Transfer progress events (bytes + optional percent)
- Queue lifecycle states: pending, active, completed, failed, cancelled
- Queue controls: clear pending (`X`), retry last failed (`R`), cancel active (`C`)
- F1 help modal with dim backdrop + Esc close
- Quick Connect modal (`o`) with fields:
  - Name/Label
  - Host
  - Port
  - Username
  - Password (masked)
  - Protocol
  - Initial Path
- Bookmark modal (`m`) with actions:
  - connect (`c`)
  - load/edit (`e` / Enter)
  - delete (`d`)
  - set default (`D`)
- Bookmark persistence to `~/.config/dd_ftp/sites.toml`
- `default_site` support in bookmark storage

### Changed
- Connection flow now bookmark-first with quick-connect fallback
- Header action now context-aware: `[c] connect` / `[c] disconnect`
- `c` key now toggles connect/disconnect when already connected
- Quick Connect save key changed to `Ctrl+S` (prevents conflict while typing `s`)
- Quick Connect now defaults focus to Name/Label field
- Bookmark display now prefers Name/Label over host/IP
- Queue panel now shows worker state + active/next/failed summaries

### Fixed
- Queue not processing automatically (worker now starts automatically)
- Multiple dependency/import build blockers across workspace crates
- Modal input conflict with save shortcut
- Quick Connect field focus behavior

### Known Limitations
- FTP/FTPS protocol runtime support remains deferred (SFTP is production path)
- Multi-worker parallel transfer scheduling not yet enabled
- Bookmark inline edit form is still mediated through Quick Connect modal
