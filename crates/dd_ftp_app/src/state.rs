use std::cell::RefCell;
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use dd_ftp_core::{ConnectionInfo, FileEntry, TransferDirection, TransferJob};
use dd_ftp_transfer::TransferQueue;

use crate::{TextField, Toast};

/// Listing sort key. One global key for both panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Date,
}

impl SortKey {
    pub fn next(self) -> Self {
        match self {
            SortKey::Name => SortKey::Size,
            SortKey::Size => SortKey::Date,
            SortKey::Date => SortKey::Name,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Size => "size",
            SortKey::Date => "date",
        }
    }
}

/// Parse chmod input as octal. Accepts `755`, `0755`, and `0o755`; masks with `0o7777`.
pub fn parse_octal_mode(input: &str) -> Result<u32, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("invalid chmod mode".to_string());
    }
    let digits = trimmed
        .strip_prefix("0o")
        .or_else(|| trimmed.strip_prefix("0O"))
        .unwrap_or(trimmed);
    let mode = u32::from_str_radix(digits, 8).map_err(|_| "invalid chmod mode".to_string())?;
    Ok(mode & 0o7777)
}

pub fn is_dot_or_dotdot(name: &str) -> bool {
    name == "." || name == ".."
}

/// True for `*.pub` names. The picker dims these; SSH auth wants the private key.
pub fn is_public_key_name(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".pub")
}

/// How to place `selected_*` after a listing or filter change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectPolicy {
    /// Keep the previously selected *name* if it is still visible; else clamp.
    PreserveName,
    /// Keep the numeric index, clamp to `visible_len.saturating_sub(1)`.
    Clamp,
    /// Select 0 (first visible row: `.` locally, or the first real entry remotely).
    Reset,
}

/// Built-in header taglines used when the theme supplies no `header_quotes`.
pub const DEFAULT_HEADER_QUOTES: [&str; 5] = [
    "Moving bytes so you don't have to.",
    "Remote files, local comfort.",
    "Drag, drop, transfer, repeat.",
    "Your packets are in good hands.",
    "Now serving: the whole filesystem.",
];

/// Time-seeded (XOR PID) index: stable within a run, varies per launch.
fn header_seed() -> usize {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as usize)
        .unwrap_or(0)
        ^ std::process::id() as usize
}

/// Pick a random built-in header tagline once per launch (LDNDDEV TUI standard).
pub fn random_header_copy() -> String {
    DEFAULT_HEADER_QUOTES[header_seed() % DEFAULT_HEADER_QUOTES.len()].to_string()
}

/// Pick a random tagline from a theme-supplied `header_quotes` list, falling
/// back to the built-in list when empty.
pub fn random_header_copy_from(quotes: &[String]) -> String {
    let pool: Vec<&str> = quotes
        .iter()
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .collect();
    if pool.is_empty() {
        return random_header_copy();
    }
    pool[header_seed() % pool.len()].to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Local,
    Remote,
    Queue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextPromptKind {
    CreateFile,
    CreateFolder,
    Rename,
    Chmod,
    OverwriteRename,
    EditSaveAs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoicePromptKind {
    ConfirmQuit,
    ConfirmDelete,
    ConfirmBookmarkDelete,
    HostKey,
    Overwrite,
    ConfirmEditLarge,
    ConfirmEditBinary,
    EditConflict,
    /// The remote recheck failed. Nothing is uploaded until the user chooses.
    EditCheckFailed,
    /// New File found an existing name. Choose another name, replace, or cancel.
    CreateCollision,
    /// Confirmed replace of a New File collision. Overwrite or cancel.
    CreateReplace,
    /// A new connection was requested while one is already live.
    ReplaceSession,
    /// Disconnect was requested while pending, scanning, or active work exists.
    ConfirmDisconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverwritePolicy {
    #[default]
    Ask,
    OverwriteAll,
    SkipAll,
    /// Remaining dest-newer conflicts are overwritten; other conflicts still ask.
    OverwriteNewer,
    /// Remaining dest-newer conflicts are skipped; other conflicts still ask.
    SkipNewer,
    /// Remaining dest-newer conflicts get an auto unique name; other conflicts still ask.
    RenameNewer,
}

impl OverwritePolicy {
    pub fn from_config(s: &str) -> Self {
        match s {
            "skip_all" | "skip" => Self::SkipAll,
            "overwrite_all" | "overwrite" => Self::OverwriteAll,
            _ => Self::Ask,
        }
    }

    pub fn to_config(self) -> &'static str {
        match self {
            Self::SkipAll => "skip_all",
            Self::OverwriteAll => "overwrite_all",
            _ => "ask",
        }
    }

    pub fn settings_label(self) -> &'static str {
        match self {
            Self::SkipAll => "skip all",
            Self::OverwriteAll => "overwrite all",
            _ => "ask",
        }
    }

    pub fn settings_next(self) -> Self {
        match self {
            Self::Ask => Self::SkipAll,
            Self::SkipAll => Self::OverwriteAll,
            _ => Self::Ask,
        }
    }

    pub fn settings_prev(self) -> Self {
        match self {
            Self::OverwriteAll => Self::SkipAll,
            Self::SkipAll => Self::Ask,
            _ => Self::OverwriteAll,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsField {
    #[default]
    Editor,
    Workers,
    HideDotfiles,
    Overwrite,
    AutoConnect,
    LastLocalCwd,
}

impl SettingsField {
    pub fn next(self) -> Self {
        match self {
            Self::Editor => Self::Workers,
            Self::Workers => Self::HideDotfiles,
            Self::HideDotfiles => Self::Overwrite,
            Self::Overwrite => Self::AutoConnect,
            Self::AutoConnect => Self::LastLocalCwd,
            Self::LastLocalCwd => Self::Editor,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Editor => Self::LastLocalCwd,
            Self::Workers => Self::Editor,
            Self::HideDotfiles => Self::Workers,
            Self::Overwrite => Self::HideDotfiles,
            Self::AutoConnect => Self::Overwrite,
            Self::LastLocalCwd => Self::AutoConnect,
        }
    }

    pub fn is_text(self) -> bool {
        matches!(self, Self::Editor | Self::LastLocalCwd)
    }
}

pub const WORKER_MAX_CONCURRENCY_LIMIT: usize = 8;

pub fn clamp_worker_concurrency(n: usize) -> usize {
    n.clamp(1, WORKER_MAX_CONCURRENCY_LIMIT)
}

/// One ordering for both panes. `.` then `..`, then the sort key.
/// Name sort keeps directories above files and reverses names only.
pub fn cmp_file_entries(
    a: &FileEntry,
    b: &FileEntry,
    key: SortKey,
    asc: bool,
) -> std::cmp::Ordering {
    let rank = |name: &str| -> u8 {
        if name == "." {
            0
        } else if name == ".." {
            1
        } else {
            2
        }
    };
    let special = rank(&a.name).cmp(&rank(&b.name));
    if special != std::cmp::Ordering::Equal {
        return special;
    }
    match key {
        SortKey::Name => {
            let dirs = b.is_dir().cmp(&a.is_dir());
            let names = a.name.to_lowercase().cmp(&b.name.to_lowercase());
            dirs.then(if asc { names } else { names.reverse() })
        }
        SortKey::Size => {
            let sizes = a.size.cmp(&b.size);
            let names = a.name.to_lowercase().cmp(&b.name.to_lowercase());
            let ord = sizes.then(names);
            if asc {
                ord
            } else {
                ord.reverse()
            }
        }
        SortKey::Date => {
            let dates = a.modified.cmp(&b.modified);
            let names = a.name.to_lowercase().cmp(&b.name.to_lowercase());
            let ord = dates.then(names);
            if asc {
                ord
            } else {
                ord.reverse()
            }
        }
    }
}

/// One file discovered by a folder scan. Enqueued only after drain + overwrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFile {
    pub local_path: String,
    pub remote_path: String,
    pub direction: TransferDirection,
    pub size_bytes: Option<u64>,
    pub source_modified: Option<DateTime<Utc>>,
    pub dest_modified: Option<DateTime<Utc>>,
    pub delete_source: bool,
    /// True only after a conflict check. An unchecked file must not become a job.
    pub checked: bool,
}

/// A directory to walk. Never passed to enqueue as a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkRoot {
    pub remote_path: String,
    pub local_root: String,
    pub delete_source: bool,
}

/// A destination name is taken when the live listing or another queued path already uses it.
pub fn destination_name_taken(name: &str, live: &[String], queued: &[String]) -> bool {
    live.iter().any(|item| item == name) || queued.iter().any(|item| item == name)
}

impl PendingFile {
    pub fn new(
        local_path: impl Into<String>,
        remote_path: impl Into<String>,
        direction: TransferDirection,
    ) -> Self {
        Self {
            local_path: local_path.into(),
            remote_path: remote_path.into(),
            direction,
            size_bytes: None,
            source_modified: None,
            dest_modified: None,
            delete_source: false,
            checked: false,
        }
    }

    pub fn dest_is_newer(&self) -> bool {
        match (self.source_modified, self.dest_modified) {
            (Some(source), Some(dest)) => dest > source,
            _ => false,
        }
    }

    pub fn from_job(job: &TransferJob) -> Self {
        Self {
            local_path: job.local_path.clone(),
            remote_path: job.remote_path.clone(),
            direction: job.direction,
            size_bytes: job.size_bytes,
            source_modified: None,
            dest_modified: None,
            delete_source: job.delete_source,
            checked: false,
        }
    }
}

/// Display snapshot of the overwrite ChoicePrompt. Remaining files live on the CLI run stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverwritePrompt {
    pub current: PendingFile,
    pub remaining: Vec<PendingFile>,
    pub apply_all: OverwritePolicy,
}

/// Display-only host-key prompt. The oneshot lives in CLI `in_flight`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyView {
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
    pub changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    Text(TextPromptKind),
    Choice(ChoicePromptKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuickConnectField {
    Name,
    Host,
    Port,
    Username,
    Password,
    PrivateKey,
    Protocol,
    Path,
}

impl QuickConnectField {
    pub fn next(self) -> Self {
        match self {
            QuickConnectField::Name => QuickConnectField::Host,
            QuickConnectField::Host => QuickConnectField::Port,
            QuickConnectField::Port => QuickConnectField::Username,
            QuickConnectField::Username => QuickConnectField::Password,
            QuickConnectField::Password => QuickConnectField::PrivateKey,
            QuickConnectField::PrivateKey => QuickConnectField::Protocol,
            QuickConnectField::Protocol => QuickConnectField::Path,
            QuickConnectField::Path => QuickConnectField::Name,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            QuickConnectField::Name => QuickConnectField::Path,
            QuickConnectField::Host => QuickConnectField::Name,
            QuickConnectField::Port => QuickConnectField::Host,
            QuickConnectField::Username => QuickConnectField::Port,
            QuickConnectField::Password => QuickConnectField::Username,
            QuickConnectField::PrivateKey => QuickConnectField::Password,
            QuickConnectField::Protocol => QuickConnectField::PrivateKey,
            QuickConnectField::Path => QuickConnectField::Protocol,
        }
    }
}

/// Settings sheet pages. Themes is first. Help is last.
pub const SETTINGS_THEMES: u8 = 0;
pub const SETTINGS_SESSION: u8 = 1;
pub const SETTINGS_HELP: u8 = 2;
pub const SETTINGS_LAST: u8 = 2;

#[derive(Debug)]
pub struct AppState {
    pub connected: bool,
    pub local_cwd: String,
    /// Child name to select on the next local listing. Consumed by `SetLocalEntries`.
    pub prefer_local_name: Option<String>,
    /// Child name to select on the next remote listing. Consumed by `SetRemoteEntries`.
    pub prefer_remote_name: Option<String>,
    pub remote_cwd: String,
    pub local_entries: Vec<FileEntry>,
    pub remote_entries: Vec<FileEntry>,
    pub selected_local: usize,
    pub selected_remote: usize,
    pub focus: FocusPane,
    /// Last focused file pane (`Local` or `Remote`). Filter-bar counts use this when Queue is focused.
    pub last_file_pane: FocusPane,
    pub header_copy: String,
    /// The Settings sheet (Themes, Session, Help) is open.
    pub show_settings: bool,
    pub settings_page: u8,
    pub theme_editor: Option<ldnddev_theme::ThemeEditor>,
    pub theme_picker: Option<ldnddev_theme::ThemePicker>,
    pub omarchy_paths: ldnddev_theme::OmarchyPaths,
    pub follow_stamp: Option<String>,
    pub help_scroll: usize,
    pub help_scroll_max: usize,
    /// Keep the highlighted settings row on screen on the next paint.
    pub settings_follow: bool,
    pub show_quick_connect: bool,
    pub show_key_picker: bool,
    pub key_picker_cwd: String,
    pub key_picker_entries: Vec<FileEntry>,
    pub key_picker_selected: usize,
    pub show_bookmarks: bool,
    pub show_filter: bool,
    pub show_compare: bool,
    /// When compare is on, hide rows whose badge is `[=]`.
    pub differences_only: bool,
    pub show_prompt: bool,
    pub prompt_kind: Option<PromptKind>,
    pub prompt_value: TextField,
    pub prompt_target: Option<String>,
    pub filter_pattern: String,
    pub mouse_pos: Option<(u16, u16)>,
    pub quick_connect: ConnectionInfo,
    pub quick_connect_field: QuickConnectField,
    /// Derived editing view of the currently focused quick-connect field.
    /// Invariant: call `qc_hydrate()` before reading and `qc_flush()` after
    /// mutating, and re-hydrate whenever `quick_connect` or
    /// `quick_connect_field` is changed directly.
    pub qc_field: TextField,
    /// Configured editor from `~/.config/ldnddev/dd_ftp.toml` (env still wins at use).
    pub editor: String,
    pub settings_editor: TextField,
    pub settings_field: SettingsField,
    pub settings_workers: usize,
    pub settings_hide_dotfiles: bool,
    pub settings_overwrite: OverwritePolicy,
    pub settings_auto_connect: bool,
    pub settings_last_local: TextField,
    pub auto_connect_default: bool,
    pub default_overwrite_policy: OverwritePolicy,
    pub worker_running: bool,
    pub worker_active_count: usize,
    pub worker_max_concurrency: usize,
    pub worker_cancel_requested: bool,
    pub bookmarks: Vec<ConnectionInfo>,
    pub selected_bookmark: usize,
    pub active_connection: Option<ConnectionInfo>,
    pub status: String,
    /// True while connect/list/fs/scan IO or a transfer worker is in flight.
    pub busy: bool,
    pub toast: Option<Toast>,
    pub queue_scroll: usize,
    pub selected_queue: usize,
    pub queue: TransferQueue,
    /// Host-key ChoicePrompt fields. Oneshot is not stored here.
    pub host_key: Option<HostKeyView>,
    /// Overwrite ChoicePrompt fields. pending_scan on the CLI run stack is source of truth.
    pub overwrite: Option<OverwritePrompt>,
    pub hide_dotfiles: bool,
    pub sort_key: SortKey,
    pub sort_asc: bool,
    pub marked_local: HashSet<String>,
    pub marked_remote: HashSet<String>,
    pub mark_anchor_local: Option<usize>,
    pub mark_anchor_remote: Option<usize>,
    pub visible_local_cache: RefCell<Option<VisibleCache>>,
    pub visible_remote_cache: RefCell<Option<VisibleCache>>,
}

#[derive(Debug, Clone)]
pub struct VisibleCache {
    entries_ptr: usize,
    entries_len: usize,
    filter: String,
    hide_dotfiles: bool,
    sort_key: SortKey,
    sort_asc: bool,
    idx: Vec<usize>,
}

impl VisibleCache {
    fn matches(
        &self,
        entries: &[FileEntry],
        filter: &str,
        hide_dotfiles: bool,
        sort_key: SortKey,
        sort_asc: bool,
    ) -> bool {
        self.entries_ptr == entries.as_ptr() as usize
            && self.entries_len == entries.len()
            && self.filter == filter
            && self.hide_dotfiles == hide_dotfiles
            && self.sort_key == sort_key
            && self.sort_asc == sort_asc
    }
}

impl AppState {
    /// Clears an expired toast. Returns true when the toast was removed.
    pub fn expire_toast(&mut self) -> bool {
        if self.toast.as_ref().is_some_and(Toast::is_expired) {
            self.toast = None;
            true
        } else {
            false
        }
    }

    pub fn qc_active_value(&self) -> String {
        use crate::QuickConnectField as F;
        match self.quick_connect_field {
            F::Name => self.quick_connect.name.clone(),
            F::Host => self.quick_connect.host.clone(),
            F::Port => self.quick_connect.port.to_string(),
            F::Username => self.quick_connect.username.clone(),
            F::Password => self.quick_connect.password.clone().unwrap_or_default(),
            F::PrivateKey => self.quick_connect.private_key.clone().unwrap_or_default(),
            F::Path => self.quick_connect.initial_path.clone(),
            F::Protocol => String::new(),
        }
    }

    pub fn qc_hydrate(&mut self) {
        self.qc_field = TextField::from_str(&self.qc_active_value());
    }

    pub fn qc_flush(&mut self) {
        use crate::QuickConnectField as F;
        let v = self.qc_field.value.clone();
        match self.quick_connect_field {
            F::Name => self.quick_connect.name = v,
            F::Host => self.quick_connect.host = v,
            F::Port => self.quick_connect.port = v.parse().unwrap_or(0),
            F::Username => self.quick_connect.username = v,
            F::Password => self.quick_connect.password = Some(v),
            F::PrivateKey => self.quick_connect.private_key = Some(v),
            F::Path => self.quick_connect.initial_path = v,
            F::Protocol => {}
        }
    }

    pub fn any_modal_open(&self) -> bool {
        self.show_settings
            || self.show_filter
            || self.show_prompt
            || self.show_quick_connect
            || self.show_bookmarks
            || self.show_key_picker
    }

    /// Copy live session prefs into the Session page drafts.
    pub fn hydrate_settings_drafts(&mut self) {
        self.settings_field = SettingsField::Editor;
        self.settings_editor = TextField::from_str(&self.editor);
        self.settings_workers = clamp_worker_concurrency(self.worker_max_concurrency);
        self.settings_hide_dotfiles = self.hide_dotfiles;
        self.settings_overwrite = self.default_overwrite_policy;
        self.settings_auto_connect = self.auto_connect_default;
        self.settings_last_local = TextField::from_str(&self.local_cwd);
    }

    pub fn is_text_prompt(&self) -> bool {
        matches!(self.prompt_kind, Some(PromptKind::Text(_)))
    }

    pub fn is_choice_prompt(&self) -> bool {
        matches!(self.prompt_kind, Some(PromptKind::Choice(_)))
    }

    pub fn entry_visible(name: &str, pattern: &str) -> bool {
        pattern.is_empty() || name.to_lowercase().contains(&pattern.to_lowercase())
    }

    fn hide_dotfile(name: &str, hide: bool) -> bool {
        hide && name.starts_with('.') && !is_dot_or_dotdot(name)
    }

    fn cmp_entries(a: &FileEntry, b: &FileEntry, key: SortKey, asc: bool) -> std::cmp::Ordering {
        cmp_file_entries(a, b, key, asc)
    }

    fn visible_indices(
        entries: &[FileEntry],
        pattern: &str,
        hide_dotfiles: bool,
        sort_key: SortKey,
        sort_asc: bool,
    ) -> Vec<usize> {
        let mut idx: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| Self::entry_visible(&e.name, pattern))
            .filter(|(_, e)| !Self::hide_dotfile(&e.name, hide_dotfiles))
            .map(|(i, _)| i)
            .collect();
        idx.sort_by(|&ia, &ib| Self::cmp_entries(&entries[ia], &entries[ib], sort_key, sort_asc));
        idx
    }

    fn cached_visible<'a>(
        cache: &RefCell<Option<VisibleCache>>,
        entries: &'a [FileEntry],
        pattern: &str,
        hide_dotfiles: bool,
        sort_key: SortKey,
        sort_asc: bool,
    ) -> Vec<&'a FileEntry> {
        let idx = {
            let mut slot = cache.borrow_mut();
            let hit = slot
                .as_ref()
                .is_some_and(|c| c.matches(entries, pattern, hide_dotfiles, sort_key, sort_asc));
            if !hit {
                *slot = Some(VisibleCache {
                    entries_ptr: entries.as_ptr() as usize,
                    entries_len: entries.len(),
                    filter: pattern.to_string(),
                    hide_dotfiles,
                    sort_key,
                    sort_asc,
                    idx: Self::visible_indices(entries, pattern, hide_dotfiles, sort_key, sort_asc),
                });
            }
            slot.as_ref().expect("cache filled").idx.clone()
        };
        idx.iter().map(|&i| &entries[i]).collect()
    }

    pub fn visible_local(&self) -> Vec<&FileEntry> {
        let rows = Self::cached_visible(
            &self.visible_local_cache,
            &self.local_entries,
            &self.filter_pattern,
            self.hide_dotfiles,
            self.sort_key,
            self.sort_asc,
        );
        self.without_equal_rows(rows)
    }

    pub fn visible_remote(&self) -> Vec<&FileEntry> {
        let rows = Self::cached_visible(
            &self.visible_remote_cache,
            &self.remote_entries,
            &self.filter_pattern,
            self.hide_dotfiles,
            self.sort_key,
            self.sort_asc,
        );
        self.without_equal_rows(rows)
    }

    fn without_equal_rows<'a>(&'a self, rows: Vec<&'a FileEntry>) -> Vec<&'a FileEntry> {
        if !self.show_compare || !self.differences_only {
            return rows;
        }
        let local = crate::compare::index_by_name(&self.local_entries);
        let remote = crate::compare::index_by_name(&self.remote_entries);
        rows.into_iter()
            .filter(|entry| {
                crate::compare::row_visible(
                    crate::compare::classify_compare_indexed(&entry.name, &local, &remote),
                    true,
                )
            })
            .collect()
    }

    /// Picker always shows dotfiles and sorts by name (dirs first).
    pub fn visible_key_picker(&self) -> Vec<&FileEntry> {
        let idx = Self::visible_indices(&self.key_picker_entries, "", false, SortKey::Name, true);
        idx.iter().map(|&i| &self.key_picker_entries[i]).collect()
    }

    pub fn sort_title_suffix(&self) -> String {
        let arrow = if self.sort_asc { "↑" } else { "↓" };
        let mut s = format!("sort: {}{}", self.sort_key.label(), arrow);
        if self.hide_dotfiles {
            s.push_str("  hidden-dotfiles");
        }
        s
    }

    pub fn visible_queue(&self) -> Vec<&dd_ftp_core::TransferJob> {
        self.queue
            .active
            .iter()
            .chain(self.queue.pending.iter())
            .chain(self.queue.failed.iter())
            .collect()
    }

    pub fn selected_queue_job(&self) -> Option<&dd_ftp_core::TransferJob> {
        self.visible_queue().get(self.selected_queue).copied()
    }

    pub fn settings_text_mut(&mut self) -> Option<&mut TextField> {
        match self.settings_field {
            SettingsField::Editor => Some(&mut self.settings_editor),
            SettingsField::LastLocalCwd => Some(&mut self.settings_last_local),
            _ => None,
        }
    }

    pub fn selected_local_entry(&self) -> Option<&FileEntry> {
        self.visible_local().get(self.selected_local).copied()
    }

    pub fn selected_remote_entry(&self) -> Option<&FileEntry> {
        self.visible_remote().get(self.selected_remote).copied()
    }

    pub fn selected_key_picker_entry(&self) -> Option<&FileEntry> {
        self.visible_key_picker()
            .get(self.key_picker_selected)
            .copied()
    }

    pub fn marked_live_count(&self, pane: FocusPane) -> usize {
        let (entries, marks) = match pane {
            FocusPane::Local => (&self.local_entries, &self.marked_local),
            FocusPane::Remote => (&self.remote_entries, &self.marked_remote),
            FocusPane::Queue => return 0,
        };
        entries
            .iter()
            .filter(|e| marks.contains(&e.path) && !is_dot_or_dotdot(&e.name))
            .count()
    }

    /// Visible marks, or the focused visible row when none of those marks show.
    /// Marks the filter hid are named on [`action_plan_for`] and are not targets.
    pub fn action_plan_for(&self, pane: FocusPane) -> crate::ActionPlan {
        let (entries, visible, marks, focused) = match pane {
            FocusPane::Local => (
                &self.local_entries,
                self.visible_local(),
                &self.marked_local,
                self.selected_local_entry(),
            ),
            FocusPane::Remote => (
                &self.remote_entries,
                self.visible_remote(),
                &self.marked_remote,
                self.selected_remote_entry(),
            ),
            FocusPane::Queue => return crate::ActionPlan::default(),
        };
        let all: Vec<(&str, &str)> = entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry.name.as_str()))
            .collect();
        let shown: Vec<(&str, &str)> = visible
            .iter()
            .map(|entry| (entry.path.as_str(), entry.name.as_str()))
            .collect();
        let focused = focused.map(|entry| (entry.path.as_str(), entry.name.as_str()));
        crate::action_plan(&all, &shown, marks, focused)
    }

    pub fn entries_for_action(&self, pane: FocusPane) -> Vec<&FileEntry> {
        let entries = match pane {
            FocusPane::Local => &self.local_entries,
            FocusPane::Remote => &self.remote_entries,
            FocusPane::Queue => return Vec::new(),
        };
        let plan = self.action_plan_for(pane);
        plan.targets
            .iter()
            .filter_map(|path| entries.iter().find(|entry| &entry.path == path))
            .collect()
    }

    pub fn entries_for_transfer(&self, pane: FocusPane) -> Vec<&FileEntry> {
        self.entries_for_action(pane)
    }

    pub fn set_focus(&mut self, pane: FocusPane) {
        if pane != FocusPane::Queue {
            self.last_file_pane = pane;
        }
        self.focus = pane;
    }

    pub fn filter_count_pane(&self) -> FocusPane {
        match self.focus {
            FocusPane::Local | FocusPane::Remote => self.focus,
            FocusPane::Queue => self.last_file_pane,
        }
    }

    #[cfg(test)]
    fn visible_local_cache_valid(&self) -> bool {
        self.visible_local_cache.borrow().as_ref().is_some_and(|c| {
            c.matches(
                &self.local_entries,
                &self.filter_pattern,
                self.hide_dotfiles,
                self.sort_key,
                self.sort_asc,
            )
        })
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            connected: false,
            local_cwd: ".".to_string(),
            prefer_local_name: None,
            prefer_remote_name: None,
            remote_cwd: "/".to_string(),
            local_entries: vec![],
            remote_entries: vec![],
            selected_local: 0,
            selected_remote: 0,
            focus: FocusPane::Local,
            last_file_pane: FocusPane::Local,
            header_copy: random_header_copy(),
            show_settings: false,
            settings_page: SETTINGS_THEMES,
            theme_editor: None,
            theme_picker: None,
            omarchy_paths: ldnddev_theme::OmarchyPaths::system(),
            follow_stamp: None,
            help_scroll: 0,
            help_scroll_max: 0,
            settings_follow: false,
            show_quick_connect: false,
            show_key_picker: false,
            key_picker_cwd: String::new(),
            key_picker_entries: vec![],
            key_picker_selected: 0,
            show_bookmarks: false,
            show_filter: false,
            show_compare: false,
            differences_only: false,
            show_prompt: false,
            prompt_kind: None,
            prompt_value: TextField::default(),
            prompt_target: None,
            filter_pattern: String::new(),
            mouse_pos: None,
            quick_connect: ConnectionInfo::default(),
            quick_connect_field: QuickConnectField::Name,
            qc_field: TextField::default(),
            editor: String::new(),
            settings_editor: TextField::default(),
            settings_field: SettingsField::Editor,
            settings_workers: 2,
            settings_hide_dotfiles: false,
            settings_overwrite: OverwritePolicy::Ask,
            settings_auto_connect: false,
            settings_last_local: TextField::default(),
            auto_connect_default: false,
            default_overwrite_policy: OverwritePolicy::Ask,
            worker_running: false,
            worker_active_count: 0,
            worker_max_concurrency: 2,
            worker_cancel_requested: false,
            bookmarks: vec![],
            selected_bookmark: 0,
            active_connection: None,
            status: "Ready".to_string(),
            busy: false,
            toast: None,
            queue_scroll: 0,
            selected_queue: 0,
            queue: TransferQueue::default(),
            host_key: None,
            overwrite: None,
            hide_dotfiles: false,
            sort_key: SortKey::Name,
            sort_asc: true,
            marked_local: HashSet::new(),
            marked_remote: HashSet::new(),
            mark_anchor_local: None,
            mark_anchor_remote: None,
            visible_local_cache: RefCell::new(None),
            visible_remote_cache: RefCell::new(None),
        }
    }
}

#[cfg(test)]
mod visible_tests {
    use super::*;
    use crate::{reduce, Action};
    use dd_ftp_core::{EntryKind, FileEntry};

    fn fe(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: name.to_string(),
            kind: EntryKind::File,
            size: 0,
            modified: None,
            permissions: None,
        }
    }

    fn fe_size(name: &str, size: u64) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: name.to_string(),
            kind: EntryKind::File,
            size,
            modified: None,
            permissions: None,
        }
    }

    fn dir(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: name.to_string(),
            kind: EntryKind::Directory,
            size: 0,
            modified: None,
            permissions: None,
        }
    }

    #[test]
    fn visible_local_cache_hits_until_filter_or_listing_changes() {
        let mut s = AppState {
            local_entries: vec![fe("a"), fe("Foo"), fe("bar")],
            ..Default::default()
        };
        assert!(!s.visible_local_cache_valid());
        let first: Vec<&str> = s.visible_local().iter().map(|e| e.name.as_str()).collect();
        assert!(s.visible_local_cache_valid());
        let second: Vec<&str> = s.visible_local().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(first, second);
        assert_eq!(first, vec!["a", "bar", "Foo"]);

        s.filter_pattern = "foo".into();
        assert!(!s.visible_local_cache_valid());
        let filtered: Vec<&str> = s.visible_local().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(filtered, vec!["Foo"]);
        assert!(s.visible_local_cache_valid());

        s.local_entries.push(fe("food"));
        assert!(!s.visible_local_cache_valid());
        let after_push: Vec<&str> = s.visible_local().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(after_push, vec!["Foo", "food"]);
    }

    #[test]
    fn visible_local_table() {
        struct Case {
            pattern: &'static str,
            want: &'static [&'static str],
        }
        let entries = vec![fe("a"), fe("Foo"), fe("afoo"), fe("bar")];
        let cases = [
            Case {
                pattern: "",
                want: &["a", "afoo", "bar", "Foo"],
            },
            Case {
                pattern: "foo",
                want: &["afoo", "Foo"],
            },
        ];
        for case in cases {
            let s = AppState {
                local_entries: entries.clone(),
                filter_pattern: case.pattern.to_string(),
                ..Default::default()
            };
            let names: Vec<&str> = s.visible_local().iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, case.want, "pattern {:?}", case.pattern);
        }
    }

    #[test]
    fn hide_dotfiles_drops_gitignore_but_keeps_dotdot() {
        let s = AppState {
            local_entries: vec![dir("."), dir(".."), fe(".gitignore"), fe("readme")],
            hide_dotfiles: true,
            ..Default::default()
        };
        let names: Vec<&str> = s.visible_local().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec![".", "..", "readme"]);
        assert!(!names.contains(&".gitignore"));
        assert!(names.contains(&".."));
    }

    #[test]
    fn sort_by_size_descending() {
        let s = AppState {
            local_entries: vec![fe_size("a", 10), fe_size("b", 30), fe_size("c", 20)],
            sort_key: SortKey::Size,
            sort_asc: false,
            ..Default::default()
        };
        let names: Vec<&str> = s.visible_local().iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["b", "c", "a"]);
    }

    #[test]
    fn entries_for_transfer_falls_back_when_no_live_marked_path() {
        let mut s = AppState {
            local_entries: vec![fe("a"), fe("b")],
            selected_local: 1,
            focus: FocusPane::Local,
            ..Default::default()
        };
        s.marked_local.insert("/gone".into());
        let names: Vec<&str> = s
            .entries_for_transfer(FocusPane::Local)
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["b"],
            "stale marks must fall back to focused row"
        );

        s.marked_local.clear();
        s.marked_local.insert("a".into());
        s.local_entries[0].path = "a".into();
        let names: Vec<&str> = s
            .entries_for_transfer(FocusPane::Local)
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, vec!["a"]);
    }

    #[test]
    fn filtered_mark_is_not_a_transfer_target() {
        let s = AppState {
            local_entries: vec![fe("a"), fe("b")],
            filter_pattern: "b".into(),
            selected_local: 0,
            focus: FocusPane::Local,
            marked_local: {
                let mut marks = std::collections::HashSet::new();
                marks.insert("a".to_string());
                marks
            },
            ..Default::default()
        };
        let names: Vec<&str> = s
            .entries_for_action(FocusPane::Local)
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["b"]);
        let plan = s.action_plan_for(FocusPane::Local);
        assert_eq!(plan.hidden_names, vec!["a".to_string()]);
    }

    #[test]
    fn parse_octal_mode_table() {
        struct Case {
            input: &'static str,
            want: Result<u32, ()>,
        }
        let cases = [
            Case {
                input: "755",
                want: Ok(0o755),
            },
            Case {
                input: "0755",
                want: Ok(0o755),
            },
            Case {
                input: "0o755",
                want: Ok(0o755),
            },
            Case {
                input: "zzz",
                want: Err(()),
            },
            Case {
                input: "17777",
                want: Ok(0o7777),
            },
        ];
        for case in cases {
            let got = parse_octal_mode(case.input);
            match case.want {
                Ok(mode) => assert_eq!(got, Ok(mode), "input {:?}", case.input),
                Err(()) => assert!(got.is_err(), "input {:?} should err", case.input),
            }
        }
        assert_eq!(parse_octal_mode("77777").unwrap(), 0o7777);
        assert_eq!(0o77777 & 0o7777, 0o7777);
    }

    #[test]
    fn visible_local_selection_clamps_when_pattern_shrinks_list_to_one() {
        let mut s = AppState {
            local_entries: vec![fe("a"), fe("b"), fe("c")],
            selected_local: 2,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(&mut s, Action::FilterInput('a'));
        assert_eq!(s.visible_local().len(), 1);
        assert_eq!(s.selected_local, 0);
        assert_eq!(s.selected_local_entry().map(|e| e.name.as_str()), Some("a"));
    }

    #[test]
    fn filter_count_pane_uses_last_file_pane_when_queue_focused() {
        let mut s = AppState::default();
        assert_eq!(s.filter_count_pane(), FocusPane::Local);
        s.set_focus(FocusPane::Remote);
        assert_eq!(s.last_file_pane, FocusPane::Remote);
        s.set_focus(FocusPane::Queue);
        assert_eq!(s.focus, FocusPane::Queue);
        assert_eq!(s.last_file_pane, FocusPane::Remote);
        assert_eq!(s.filter_count_pane(), FocusPane::Remote);
        s.set_focus(FocusPane::Local);
        assert_eq!(s.filter_count_pane(), FocusPane::Local);
    }

    #[test]
    fn overwrite_policy_config_round_trip_and_settings_cycle() {
        assert_eq!(OverwritePolicy::from_config("ask"), OverwritePolicy::Ask);
        assert_eq!(
            OverwritePolicy::from_config("skip_all"),
            OverwritePolicy::SkipAll
        );
        assert_eq!(
            OverwritePolicy::from_config("overwrite_all"),
            OverwritePolicy::OverwriteAll
        );
        assert_eq!(OverwritePolicy::from_config("nope"), OverwritePolicy::Ask);
        assert_eq!(OverwritePolicy::Ask.to_config(), "ask");
        assert_eq!(OverwritePolicy::SkipAll.to_config(), "skip_all");
        assert_eq!(OverwritePolicy::OverwriteAll.to_config(), "overwrite_all");
        assert_eq!(
            OverwritePolicy::Ask.settings_next(),
            OverwritePolicy::SkipAll
        );
        assert_eq!(
            OverwritePolicy::SkipAll.settings_next(),
            OverwritePolicy::OverwriteAll
        );
        assert_eq!(
            OverwritePolicy::OverwriteAll.settings_next(),
            OverwritePolicy::Ask
        );
        assert_eq!(
            OverwritePolicy::Ask.settings_prev(),
            OverwritePolicy::OverwriteAll
        );
    }

    #[test]
    fn a_renamed_destination_is_taken_when_live_or_queued() {
        let live = vec!["report.txt".to_string()];
        let queued = vec!["notes.txt".to_string()];
        assert!(destination_name_taken("report.txt", &live, &queued));
        assert!(destination_name_taken("notes.txt", &live, &queued));
        assert!(!destination_name_taken("fresh.txt", &live, &queued));
        let file = PendingFile::new("/tmp/a", "/pub/a", dd_ftp_core::TransferDirection::Upload);
        assert!(!file.checked);
    }
}
