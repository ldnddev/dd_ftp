//! One window: local files, bookmarks, quick connect, and the Settings sheet.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

use dd_ftp_app::compare::{
    CompareBadge, EQUAL_MEANS, classify_compare_indexed, index_by_name, row_visible,
};
use dd_ftp_app::{
    ActionPlan, AppState, OverwritePolicy, PendingFile, SettingsField, SortKey, TextField,
    WORKER_MAX_CONCURRENCY_LIMIT, WalkRoot, action_plan, action_sentence, child_between,
    clamp_worker_concurrency, cmp_file_entries, destination_name_taken, filter_indicator,
    format_modified, format_size, is_dot_or_dotdot, is_public_key_name, parse_octal_mode,
    queue_job_text, transfer_arrow, work_question,
};
use dd_ftp_core::{
    COPIED_SOURCE_RETAINED, ConnectionInfo, EntryKind, FileEntry, Protocol, SourceDelete,
    TransferDirection, TransferJob, TransferStatus, delete_local_source, is_source_retained,
    live_connection_label, reconnect_offer, retry_status,
};
use dd_ftp_transfer::{RetryPick, TransferQueue};
use uuid::Uuid;

use crate::files;
use crate::session::{self, Backend, FsOp, SessionClient, SessionEvent};
use crate::vault::Vault;
use crate::xfer::{self, DrainStep, XferEvent};
use dd_ftp_storage::{AppConfig, SecretStore, SiteConfig, SiteManager};
use gpui::{
    App, ClickEvent, ClipboardItem, Context, FocusHandle, Focusable, FontWeight, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Render, ScrollHandle,
    Styled, TextRun, Window, canvas, div, font, point, prelude::*, px,
};
use ldnddev_theme::{
    ColorField, EXTRA_MODAL_HEADER, EXTRA_SELECTION, EditorKey, EditorOutcome, Palette,
    PickerOutcome, PickerRow, Rgb, ThemeEditor, ThemePicker, ThemeSaveTarget,
};

use crate::batch::{LocalEvent, LocalPump};
use crate::listing::{self, LocalEntry, SegmentAction};
use crate::prefs::{self, GuiSettings};
use crate::shortcuts;
use crate::theme_load::{self, LoadedTheme};

#[cfg(test)]
thread_local! {
    static PAINTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Text handed to the window. Tests read this after a frame, not the status dump.
fn shown(text: impl Into<String>) -> String {
    let text = text.into();
    #[cfg(test)]
    PAINTED.with(|lines| lines.borrow_mut().push(text.clone()));
    text
}

#[cfg(test)]
fn clear_painted() {
    PAINTED.with(|lines| lines.borrow_mut().clear());
}

const THEME_EXTRAS: &[ColorField] = &[EXTRA_MODAL_HEADER, EXTRA_SELECTION];
const PAGE_NAMES: [&str; 4] = ["Themes", "Window", "Session", "Help"];
const BUSY_BARS: [char; 4] = ['▃', '▅', '█', '▅'];
const BUSY_FRAME_MS: u128 = 150;
const CHROME_PX: f32 = 28.0;
const LOCAL_PAGE: usize = 10;
const SCROLL_STEP: usize = 3;
/// Painted rows around the selection. A long listing keeps the rest as spacers.
const LIST_WINDOW: usize = 48;
const FIELD_FONT: f32 = 13.0;
const BOOKMARK_COLUMN: f32 = 360.0;

/// A list the pointer can focus. Wheel moves the selection by [`SCROLL_STEP`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerList {
    Local,
    Remote,
    Queue,
    Help,
    KeyPicker,
}

/// A text field the pointer can place a cursor in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FieldSlot {
    Name,
    Host,
    Port,
    User,
    Password,
    Key,
    Path,
    Prompt,
    Rename,
}

#[derive(Clone, Copy)]
struct FieldDrag {
    slot: FieldSlot,
    /// Window x of the measured text, not of the click.
    origin_x: f32,
}

struct FieldHit {
    origin_x: Cell<f32>,
    bounds: RefCell<Vec<f32>>,
}

struct FormHits {
    name: Rc<FieldHit>,
    host: Rc<FieldHit>,
    port: Rc<FieldHit>,
    user: Rc<FieldHit>,
    password: Rc<FieldHit>,
    key: Rc<FieldHit>,
    path: Rc<FieldHit>,
    prompt: Rc<FieldHit>,
    rename: Rc<FieldHit>,
}

#[derive(Clone, Copy)]
enum Reselect {
    Reset,
    KeepName,
}

struct LocalListJob {
    path: PathBuf,
    select: Reselect,
    previous: Option<String>,
    commit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Themes,
    Window,
    Session,
    Help,
}

impl Page {
    fn index(self) -> usize {
        match self {
            Self::Themes => 0,
            Self::Window => 1,
            Self::Session => 2,
            Self::Help => 3,
        }
    }

    fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Window,
            2 => Self::Session,
            3 => Self::Help,
            _ => Self::Themes,
        }
    }

    fn name(self) -> &'static str {
        PAGE_NAMES[self.index()]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pane {
    Local,
    Remote,
    Bookmarks,
    Name,
    Host,
    Port,
    User,
    Password,
    Key,
    Protocol,
    Path,
    Queue,
}

impl Pane {
    fn cycle(self, dir: i32) -> Self {
        let order = [
            Self::Local,
            Self::Remote,
            Self::Bookmarks,
            Self::Name,
            Self::Host,
            Self::Port,
            Self::User,
            Self::Password,
            Self::Key,
            Self::Protocol,
            Self::Path,
            Self::Queue,
        ];
        let index = order.iter().position(|pane| *pane == self).unwrap_or(0);
        let len = order.len() as i32;
        let next = (index as i32 + dir).rem_euclid(len) as usize;
        order[next]
    }
}

struct Notice {
    message: String,
    at: Instant,
}

enum InFlight {
    Connect,
    List { path: String },
    HostKey,
    Fs,
}

struct ConnectView {
    host: String,
    username: String,
    protocol: Protocol,
}

struct HostKeyPrompt {
    host: String,
    port: u16,
    fingerprint: String,
    changed: bool,
    reply: Sender<bool>,
}

enum FilePrompt {
    Create { folder: bool, field: TextField },
    CreateCollision { name: String, path: String },
    CreateReplace { name: String, path: String },
    Rename { field: TextField },
    Chmod { path: String, field: TextField },
    Delete { jobs: VecDeque<PendingDelete> },
    EditLarge,
    EditBinary,
    EditConflict,
    EditCheckFailed { path: String },
    EditSave { field: TextField },
}

#[derive(Clone)]
struct PendingDelete {
    name: String,
    path: String,
    is_dir: bool,
}

struct EditSession {
    local_path: PathBuf,
    remote_path: String,
    remote_modified: Option<chrono::DateTime<chrono::Utc>>,
    fingerprint: Option<files::FileFingerprint>,
    size_bytes: Option<u64>,
    phase: EditPhase,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditPhase {
    Ready,
    Uploading,
}

enum EditorDone {
    Ok,
    Exit(i32),
    Failed(String),
}

struct KeyPicker {
    cwd: PathBuf,
    entries: Vec<FileEntry>,
    index: usize,
}

struct KeyRow {
    index: usize,
    label: String,
    selected: bool,
}

pub struct ShellOptions {
    pub local_cwd: PathBuf,
    pub gui_path: PathBuf,
    pub app_config_path: PathBuf,
    pub load_app_config: bool,
    pub sites: Vec<ConnectionInfo>,
    pub load_user_sites: bool,
    pub project_root: PathBuf,
    pub home: Option<PathBuf>,
    pub config_home: Option<PathBuf>,
    pub omarchy: ldnddev_theme::OmarchyPaths,
    pub tick: bool,
    pub quit_runtime: bool,
    pub apply_env: bool,
    pub backend: Backend,
    pub sites_path: PathBuf,
    pub default_site: Option<usize>,
    pub vault: Vault,
    pub edit_cache: Option<PathBuf>,
}

impl ShellOptions {
    pub fn production() -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let home = theme_load::home_dir();
        let app_config_path = AppConfig::default_path();
        Self {
            local_cwd: cwd.clone(),
            gui_path: prefs::settings_path(),
            app_config_path,
            load_app_config: true,
            sites: Vec::new(),
            load_user_sites: true,
            project_root: cwd,
            home,
            config_home: ldnddev_theme::default_config_home(),
            omarchy: ldnddev_theme::OmarchyPaths::system(),
            tick: true,
            quit_runtime: true,
            apply_env: true,
            backend: Backend::Live,
            sites_path: SiteManager::default_config_path(),
            default_site: None,
            vault: Vault::live(),
            edit_cache: None,
        }
    }
}

/// A directory the user asked to open and that the listing refused.
#[derive(Clone, Debug, PartialEq, Eq)]
enum NavRetry {
    Local(String),
    Remote(String),
}

pub struct Shell {
    focus: FocusHandle,
    options_tick: bool,
    quit_runtime: bool,
    pub quit: bool,
    confirm_quit: bool,
    confirm_disconnect: bool,
    leave_question: String,
    confirm_replace: Option<ConnectionInfo>,
    pub transfer_active: bool,
    local_cwd: PathBuf,
    entries: Vec<LocalEntry>,
    local_index: usize,
    local_scroll: ScrollHandle,
    show_compare: bool,
    differences_only: bool,
    local_pump: LocalPump,
    local_list_gen: u64,
    local_list_pending: bool,
    local_list_job: Option<LocalListJob>,
    local_walk_gen: u64,
    local_walk_pending: bool,
    walk_cancel: Arc<AtomicBool>,
    dir_snapshot: Option<xfer::DirSnapshot>,
    list_is_fresh: bool,
    local_wake_armed: bool,
    batch_list_calls: u64,
    batch_entry_calls: u64,
    filter_pattern: String,
    filter_open: bool,
    sort_key: SortKey,
    sort_asc: bool,
    marks: HashSet<String>,
    mark_anchor: Option<usize>,
    sites: Vec<ConnectionInfo>,
    sites_path: PathBuf,
    default_site: Option<usize>,
    vault: Vault,
    bookmark_index: usize,
    confirm_delete: Option<String>,
    key_picker: Option<KeyPicker>,
    pane: Pane,
    name: TextField,
    host: TextField,
    port: TextField,
    user: TextField,
    password: TextField,
    private_key: TextField,
    protocol: Protocol,
    path: TextField,
    toasts: Vec<Notice>,
    busy_armed: bool,
    follow_armed: bool,
    project_root: PathBuf,
    home: Option<PathBuf>,
    config_home: Option<PathBuf>,
    omarchy: ldnddev_theme::OmarchyPaths,
    palette: Palette,
    theme_snapshot: Option<Palette>,
    theme_label: String,
    theme_warning: Option<String>,
    follow_stamp: Option<String>,
    gui_path: PathBuf,
    gui: GuiSettings,
    app_config_path: PathBuf,
    settings_open: bool,
    page: Page,
    query: String,
    query_on: bool,
    picker: Option<ThemePicker>,
    editor: Option<ThemeEditor>,
    direct_editor: bool,
    settings_scroll: ScrollHandle,
    window_row: usize,
    session_field: SettingsField,
    session_editor: TextField,
    session_workers: usize,
    session_hide_dotfiles: bool,
    session_overwrite: OverwritePolicy,
    session_auto_connect: bool,
    session_last_local: TextField,
    hide_dotfiles: bool,
    help_scroll: usize,
    test_clipboard: String,
    generation: u64,
    connected: bool,
    remote_cwd: String,
    commit_remote_cwd: bool,
    nav_retry: Option<NavRetry>,
    remote_entries: Vec<FileEntry>,
    remote_index: usize,
    remote_scroll: ScrollHandle,
    remote_reselect: Reselect,
    status: String,
    busy_reason: Option<String>,
    inflight: Option<InFlight>,
    connect_view: Option<ConnectView>,
    host_key: Option<HostKeyPrompt>,
    session: SessionClient,
    engine: xfer::Engine,
    queue: TransferQueue,
    pending_scan: VecDeque<PendingFile>,
    walk_queue: VecDeque<WalkRoot>,
    walk_list: bool,
    batch_skipped: Vec<String>,
    batch_failed: Vec<String>,
    /// Kept until the batch's transfers finish, then put back in the status.
    batch_report: Option<String>,
    batch_policy: OverwritePolicy,
    listed_names: Vec<String>,
    stat_token: u64,
    awaiting_list: bool,
    overwrite: Option<PendingFile>,
    rename_field: Option<TextField>,
    cancels: HashMap<Uuid, Arc<AtomicBool>>,
    cancel_all: bool,
    active_jobs: usize,
    queue_index: usize,
    queue_focus_id: Option<Uuid>,
    queue_scroll: ScrollHandle,
    key_scroll: ScrollHandle,
    scroll_drag: Option<PointerList>,
    field_drag: Option<FieldDrag>,
    field_hits: HashMap<FieldSlot, Rc<FieldHit>>,
    bookmarks_collapsed: bool,
    remote_marks: HashSet<String>,
    active_connection: Option<ConnectionInfo>,
    pending_identity: Option<ConnectionInfo>,
    fs_ok: Option<String>,
    fs_delete: bool,
    pending_delete: VecDeque<PendingDelete>,
    /// Remote move source to delete after the copy committed. Not a transfer.
    cleanup_waiting: Option<TransferJob>,
    file_prompt: Option<FilePrompt>,
    edit: Option<EditSession>,
    edit_relist: bool,
    edit_recheck_pending: bool,
    editor_rx: Option<Receiver<EditorDone>>,
    edit_cache: Option<PathBuf>,
    list_ok_status: Option<String>,
    prefer_remote: Option<String>,
    #[cfg(test)]
    test_editor: Option<files::TestEditor>,
    #[cfg(test)]
    pub last_revealed: Option<(PointerList, usize)>,
}

impl Shell {
    pub fn open(opts: ShellOptions, cx: &mut Context<Self>) -> Self {
        let gui = prefs::load_from(&opts.gui_path);
        let loaded =
            theme_load::load_theme(&opts.project_root, opts.home.as_deref(), &opts.omarchy);
        let env_info = opts.apply_env.then(session::connection_from_env);
        let backend = opts.backend.clone();
        let mut shell = Self {
            focus: cx.focus_handle(),
            options_tick: opts.tick,
            quit_runtime: opts.quit_runtime,
            quit: false,
            confirm_quit: false,
            confirm_disconnect: false,
            leave_question: String::new(),
            confirm_replace: None,
            transfer_active: false,
            local_cwd: opts.local_cwd.clone(),
            entries: Vec::new(),
            local_index: 0,
            local_scroll: ScrollHandle::new(),
            show_compare: false,
            differences_only: false,
            local_pump: LocalPump::spawn(),
            local_list_gen: 0,
            local_list_pending: false,
            local_list_job: None,
            local_walk_gen: 0,
            local_walk_pending: false,
            walk_cancel: Arc::new(AtomicBool::new(false)),
            dir_snapshot: None,
            list_is_fresh: false,
            local_wake_armed: false,
            batch_list_calls: 0,
            batch_entry_calls: 0,
            filter_pattern: String::new(),
            filter_open: false,
            sort_key: SortKey::Name,
            sort_asc: true,
            marks: HashSet::new(),
            mark_anchor: None,
            sites: opts.sites,
            sites_path: opts.sites_path,
            default_site: opts.default_site,
            vault: opts.vault,
            bookmark_index: 0,
            confirm_delete: None,
            key_picker: None,
            pane: Pane::Local,
            name: TextField::from_str(""),
            host: TextField::from_str(""),
            port: TextField::from_str("22"),
            user: TextField::from_str(""),
            password: TextField::from_str(""),
            private_key: TextField::from_str(""),
            protocol: Protocol::Sftp,
            path: TextField::from_str("/"),
            toasts: Vec::new(),
            busy_armed: false,
            follow_armed: false,
            project_root: opts.project_root,
            home: opts.home,
            config_home: opts.config_home,
            omarchy: opts.omarchy,
            palette: loaded.palette,
            theme_snapshot: None,
            theme_label: loaded.label,
            theme_warning: loaded.warning,
            follow_stamp: None,
            gui_path: opts.gui_path,
            gui,
            app_config_path: opts.app_config_path,
            settings_open: false,
            page: Page::Themes,
            query: String::new(),
            query_on: false,
            picker: None,
            editor: None,
            direct_editor: false,
            settings_scroll: ScrollHandle::new(),
            window_row: 0,
            session_field: SettingsField::Editor,
            session_editor: TextField::from_str(""),
            session_workers: 2,
            session_hide_dotfiles: false,
            session_overwrite: OverwritePolicy::Ask,
            session_auto_connect: false,
            session_last_local: TextField::from_str(&opts.local_cwd.display().to_string()),
            hide_dotfiles: false,
            help_scroll: 0,
            test_clipboard: String::new(),
            generation: 0,
            connected: false,
            remote_cwd: "/".to_string(),
            commit_remote_cwd: false,
            nav_retry: None,
            remote_entries: Vec::new(),
            remote_index: 0,
            remote_scroll: ScrollHandle::new(),
            remote_reselect: Reselect::Reset,
            status: "Not connected".to_string(),
            busy_reason: None,
            inflight: None,
            connect_view: None,
            host_key: None,
            session: SessionClient::spawn(backend.clone()),
            engine: xfer::Engine::spawn(backend),
            queue: TransferQueue::default(),
            pending_scan: VecDeque::new(),
            walk_queue: VecDeque::new(),
            walk_list: false,
            batch_skipped: Vec::new(),
            batch_failed: Vec::new(),
            batch_report: None,
            batch_policy: OverwritePolicy::Ask,
            listed_names: Vec::new(),
            stat_token: 0,
            awaiting_list: false,
            overwrite: None,
            rename_field: None,
            cancels: HashMap::new(),
            cancel_all: false,
            active_jobs: 0,
            queue_index: 0,
            queue_focus_id: None,
            queue_scroll: ScrollHandle::new(),
            key_scroll: ScrollHandle::new(),
            scroll_drag: None,
            field_drag: None,
            field_hits: HashMap::new(),
            bookmarks_collapsed: false,
            remote_marks: HashSet::new(),
            active_connection: None,
            pending_identity: None,
            fs_ok: None,
            fs_delete: false,
            pending_delete: VecDeque::new(),
            cleanup_waiting: None,
            file_prompt: None,
            edit: None,
            edit_relist: false,
            edit_recheck_pending: false,
            editor_rx: None,
            edit_cache: opts.edit_cache.clone(),
            list_ok_status: None,
            prefer_remote: None,
            #[cfg(test)]
            test_editor: None,
            #[cfg(test)]
            last_revealed: None,
        };
        shell.follow_stamp = ldnddev_theme::follow_stamp(&shell.omarchy);
        if opts.load_user_sites {
            shell.load_sites();
        }
        shell.absorb_site_passwords();
        if let Some(info) = env_info {
            shell.apply_form(&info);
        }
        shell.apply_startup_bookmark();
        let saved_cwd = if opts.load_app_config {
            shell.load_app_config()
        } else {
            None
        };
        shell.batch_policy = shell.session_overwrite;
        if let Some(path) = saved_cwd.filter(|path| path != &shell.local_cwd) {
            shell.goto_local(path);
        }
        if shell.entries.is_empty() {
            shell.reload_local(Reselect::Reset);
        }
        shell.session_last_local = TextField::from_str(&shell.local_cwd.display().to_string());
        if opts.tick {
            shell.arm_follow(cx);
        }
        if shell.session_auto_connect && !shell.host.value.trim().is_empty() {
            shell.start_connect(cx);
        }
        if shell.gui.reduced_motion {
            cx.set_reduce_motion(true);
        }
        shell
    }

    fn load_app_config(&mut self) -> Option<PathBuf> {
        let Ok(text) = std::fs::read_to_string(&self.app_config_path) else {
            return None;
        };
        let Ok(cfg) = AppConfig::from_toml(&text) else {
            self.push_toast("Could not read dd_ftp.toml".to_string());
            return None;
        };
        self.session_editor = TextField::from_str(&cfg.editor_or_empty());
        self.session_workers = cfg.worker_max_or_default();
        self.session_hide_dotfiles = cfg.hide_dotfiles;
        self.hide_dotfiles = cfg.hide_dotfiles;
        self.session_overwrite = OverwritePolicy::from_config(cfg.overwrite_policy_or_default());
        self.session_auto_connect = cfg.auto_connect_default;
        cfg.last_local_cwd.map(PathBuf::from)
    }

    fn load_sites(&mut self) {
        match SiteManager::load_path(&self.sites_path) {
            Ok(cfg) => {
                self.sites = cfg.sites;
                self.default_site = cfg.default_site;
            }
            Err(err) => self.push_toast(format!("Bookmarks were not read ({err})")),
        }
    }

    fn absorb_site_passwords(&mut self) {
        for site in &mut self.sites {
            if let Some(password) = site.password.take() {
                let _ =
                    self.vault
                        .save(&site.name, &site.username, &site.host, site.port, &password);
            }
        }
    }

    fn apply_startup_bookmark(&mut self) {
        if self.sites.is_empty() {
            return;
        }
        let index = self.default_site.unwrap_or(0).min(self.sites.len() - 1);
        self.bookmark_index = index;
        let site = self.sites[index].clone();
        let site = self.hydrate_password(site, "startup");
        self.apply_form(&site);
    }

    fn site_config(&self) -> SiteConfig {
        SiteConfig {
            sites: self.sites.clone(),
            default_site: self.default_site,
        }
    }

    fn store_sites(
        &mut self,
        config: SiteConfig,
        index: usize,
        message: String,
        err_prefix: &str,
    ) -> bool {
        match SiteManager::save_path(&self.sites_path, &config) {
            Ok(()) => {
                self.sites = config.sites;
                self.default_site = config.default_site;
                self.bookmark_index = index.min(self.sites.len().saturating_sub(1));
                self.status = message.clone();
                self.push_toast(message);
                true
            }
            Err(err) => {
                let message = format!("{err_prefix}: {err}");
                self.status = message.clone();
                self.push_toast(message);
                false
            }
        }
    }

    #[cfg(test)]
    pub fn set_transfer_active(&mut self, active: bool) {
        self.transfer_active = active;
    }

    #[cfg(test)]
    pub fn push_scan_for_test(&mut self) {
        self.pending_scan.push_back(PendingFile::new(
            "/tmp/phase8.txt",
            "/pub/phase8.txt",
            TransferDirection::Upload,
        ));
    }

    #[cfg(test)]
    pub fn pending_scan_len(&self) -> usize {
        self.pending_scan.len()
    }

    #[cfg(test)]
    pub fn hold_local_walk(&self, hold: bool) {
        self.local_pump.hold_walk(hold);
    }

    #[cfg(test)]
    pub fn local_walk_is_pending(&self) -> bool {
        self.local_walk_pending
    }

    #[cfg(test)]
    pub fn local_paint_len(&self) -> usize {
        listing::row_window(self.visible_entries().len(), self.local_index, LIST_WINDOW).len()
    }

    #[cfg(test)]
    pub fn set_overwrite_for_test(&mut self, policy: OverwritePolicy) {
        self.session_overwrite = policy;
        self.batch_policy = policy;
    }

    #[cfg(test)]
    pub fn show_overwrite_for_test(&mut self) {
        self.overwrite = Some(PendingFile::new(
            "/tmp/source.txt",
            "/pub/dest.txt",
            TransferDirection::Upload,
        ));
    }

    /// Strings from the last painted frame. Empty until the window draws.
    #[cfg(test)]
    pub fn take_painted() -> Vec<String> {
        PAINTED.with(|lines| std::mem::take(&mut *lines.borrow_mut()))
    }

    #[cfg(test)]
    pub fn batch_list_calls(&self) -> u64 {
        self.batch_list_calls
    }

    #[cfg(test)]
    pub fn batch_entry_calls(&self) -> u64 {
        self.batch_entry_calls
    }

    #[cfg(test)]
    pub fn fail_retained_for_test(&mut self, local: &str, remote: &str) {
        let mut job = TransferJob::new(local, remote, TransferDirection::Upload);
        job.source_retained = true;
        job.last_error = Some(COPIED_SOURCE_RETAINED.to_string());
        job.delete_source = true;
        self.queue.mark_failed(job);
    }

    #[cfg(test)]
    pub fn stage_failed_pair_for_test(&mut self) -> (Uuid, Uuid) {
        let first = TransferJob::new(
            "/tmp/first.txt",
            "/pub/first.txt",
            TransferDirection::Upload,
        );
        let second = TransferJob::new(
            "/tmp/second.txt",
            "/pub/second.txt",
            TransferDirection::Download,
        );
        let first_id = first.id;
        let second_id = second.id;
        self.queue.mark_failed(first);
        self.queue.mark_failed(second);
        (first_id, second_id)
    }

    #[cfg(test)]
    pub fn dismiss_failed_for_test(&mut self, id: Uuid) {
        self.queue.dismiss_failed(id);
        self.restore_queue_focus();
    }

    #[allow(dead_code)]
    pub fn set_test_clipboard(&mut self, text: impl Into<String>) {
        self.test_clipboard = text.into();
    }

    #[cfg(test)]
    pub fn palette_digest(&self) -> String {
        self.palette
            .colors()
            .iter()
            .map(|(key, color)| format!("{key}={}", color.to_hex()))
            .collect::<Vec<_>>()
            .join(",")
    }

    fn reload_local(&mut self, select: Reselect) {
        let previous = match select {
            Reselect::Reset => None,
            Reselect::KeepName => self.selected_name(),
        };
        self.start_local_list(LocalListJob {
            path: self.local_cwd.clone(),
            select,
            previous,
            commit: false,
        });
    }

    fn start_local_list(&mut self, job: LocalListJob) {
        self.local_list_gen = self.local_list_gen.wrapping_add(1);
        self.local_list_pending = true;
        let path = job.path.clone();
        self.local_list_job = Some(job);
        self.local_pump.list(self.local_list_gen, path);
        #[cfg(test)]
        self.wait_local_list();
    }

    #[cfg(test)]
    fn wait_local_list(&mut self) {
        let start = Instant::now();
        while self.local_list_pending && start.elapsed() < Duration::from_secs(2) {
            match self.local_pump.try_recv() {
                Ok(event) => self.apply_local_event(event),
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
    }

    fn apply_local_event(&mut self, event: LocalEvent) {
        match event {
            LocalEvent::Listed {
                generation,
                path,
                entries,
            } => {
                if generation != self.local_list_gen {
                    return;
                }
                // A listing for another directory is stale even when the
                // generation matches. Leave the job pending for the real one.
                if self
                    .local_list_job
                    .as_ref()
                    .is_some_and(|job| job.path != path)
                {
                    return;
                }
                self.local_list_pending = false;
                let Some(job) = self.local_list_job.take() else {
                    return;
                };
                match entries {
                    Ok(rows) => self.apply_local_list(job, rows),
                    Err(_) => self.fail_local_list(job),
                }
            }
            LocalEvent::Walked { generation, files } => {
                if generation != self.local_walk_gen {
                    return;
                }
                self.local_walk_pending = false;
                if self.cancel_all {
                    return;
                }
                match files {
                    Ok(files) if files.is_empty() => {
                        self.finish_batch_if_idle();
                        self.pump_workers();
                    }
                    Ok(files) => {
                        self.pending_scan.extend(files);
                        self.drain_scan();
                    }
                    Err(err) => {
                        self.status = err.clone();
                        self.push_toast(err);
                    }
                }
            }
        }
    }

    fn apply_local_list(&mut self, job: LocalListJob, entries: Vec<LocalEntry>) {
        if job.commit {
            self.local_cwd = job.path;
            self.entries = entries;
            self.marks.clear();
            self.mark_anchor = None;
            if matches!(self.nav_retry, Some(NavRetry::Local(_))) {
                self.nav_retry = None;
            }
            self.reselect(job.previous);
            self.reveal(PointerList::Local);
            self.status = format!("Local cwd: {}", self.local_cwd.display());
            return;
        }
        self.entries = entries;
        match job.select {
            Reselect::Reset => {
                self.marks.clear();
                self.mark_anchor = None;
            }
            Reselect::KeepName => {
                self.marks
                    .retain(|path| self.entries.iter().any(|entry| &entry.path_key() == path));
            }
        }
        self.reselect(job.previous);
    }

    fn clamp_list_selection(&mut self) {
        let local_len = self.visible_entries().len();
        if local_len == 0 {
            self.local_index = 0;
        } else if self.local_index >= local_len {
            self.local_index = local_len - 1;
        }
        let remote_len = self.remote_rows().len();
        if remote_len == 0 {
            self.remote_index = 0;
        } else if self.remote_index >= remote_len {
            self.remote_index = remote_len - 1;
        }
    }

    fn fail_local_list(&mut self, job: LocalListJob) {
        if job.commit {
            self.nav_retry = Some(NavRetry::Local(job.path.display().to_string()));
            self.status = format!(
                "Couldn't open {}. Still in {}.",
                job.path.display(),
                self.local_cwd.display()
            );
            return;
        }
        self.status = format!("Couldn't open {}.", job.path.display());
    }

    fn visible_entries(&self) -> Vec<LocalEntry> {
        let rows = listing::visible(
            &self.entries,
            &self.filter_pattern,
            self.hide_dotfiles,
            self.sort_key,
            self.sort_asc,
        );
        if !self.show_compare || !self.differences_only {
            return rows;
        }
        let badges = self.compare_badges();
        rows.into_iter()
            .filter(|entry| row_visible(badges.get(&entry.name).copied(), true))
            .collect()
    }

    fn selected_name(&self) -> Option<String> {
        self.visible_entries()
            .get(self.local_index)
            .map(|entry| entry.name.clone())
    }

    fn selected_entry(&self) -> Option<LocalEntry> {
        self.visible_entries().get(self.local_index).cloned()
    }

    fn reselect(&mut self, previous: Option<String>) {
        let visible = self.visible_entries();
        if visible.is_empty() {
            self.local_index = 0;
            return;
        }
        if let Some(name) = previous.as_deref() {
            if let Some(index) = visible.iter().position(|entry| entry.name == name) {
                self.local_index = index;
                return;
            }
            if self.local_index >= visible.len() {
                self.local_index = visible.len() - 1;
            }
            return;
        }
        self.local_index = 0;
    }

    fn goto_local(&mut self, path: PathBuf) {
        if path == self.local_cwd {
            return;
        }
        let previous = child_between(
            &self.local_cwd.display().to_string(),
            &path.display().to_string(),
        );
        self.start_local_list(LocalListJob {
            path,
            select: Reselect::Reset,
            previous,
            commit: true,
        });
    }

    fn parent_local(&mut self) {
        let Some(parent) = self.local_cwd.parent() else {
            return;
        };
        if parent.as_os_str().is_empty() {
            return;
        }
        self.goto_local(parent.to_path_buf());
    }

    fn follow_segment(&mut self, index: usize, double: bool) {
        let segments = listing::split_local_path(&self.local_cwd);
        match listing::segment_action(&segments, index, double) {
            Some(SegmentAction::Parent) => self.parent_local(),
            Some(SegmentAction::Goto(target)) => self.goto_local(PathBuf::from(target)),
            None => {}
        }
    }

    pub fn activate_path_segment(&mut self, index: usize, double: bool) {
        self.pane = Pane::Local;
        self.follow_segment(index, double);
    }

    pub fn activate_remote_segment(&mut self, index: usize, double: bool, cx: &mut Context<Self>) {
        if !self.connected || self.inflight.is_some() {
            return;
        }
        self.pane = Pane::Remote;
        let segments = listing::split_remote_path(&self.remote_cwd);
        match listing::segment_action(&segments, index, double) {
            Some(SegmentAction::Parent) => self.parent_remote(cx),
            Some(SegmentAction::Goto(target)) if target != self.remote_cwd => {
                let child = child_between(&self.remote_cwd, &target);
                let select = if child.is_some() {
                    self.prefer_remote = child;
                    Reselect::KeepName
                } else {
                    self.prefer_remote = None;
                    Reselect::Reset
                };
                self.request_remote_list(target, select, true, cx);
            }
            Some(SegmentAction::Goto(_)) | None => {}
        }
    }

    fn clear_focused_marks(&mut self) {
        match self.pane {
            Pane::Local => {
                self.marks.clear();
                self.mark_anchor = None;
            }
            Pane::Remote => self.remote_marks.clear(),
            _ => {}
        }
    }

    fn modal_blocks_pointer(&self) -> bool {
        self.settings_open
            || self.confirm_quit
            || self.confirm_disconnect
            || self.confirm_replace.is_some()
            || self.confirm_delete.is_some()
            || self.file_prompt.is_some()
            || self.overwrite.is_some()
            || self.rename_field.is_some()
            || self.host_key.is_some()
            || self.key_picker.is_some()
    }

    pub fn pointer_row(
        &mut self,
        list: PointerList,
        index: usize,
        shift: bool,
        double: bool,
        cx: &mut Context<Self>,
    ) {
        if self.modal_blocks_pointer() && !matches!(list, PointerList::KeyPicker) {
            return;
        }
        match list {
            PointerList::Local => self.pointer_local(index, shift, double),
            PointerList::Remote => self.pointer_remote(index, shift, double, cx),
            PointerList::Queue => {
                let len = self.queue_rows().len();
                if index < len {
                    self.pane = Pane::Queue;
                    self.queue_index = index;
                    self.remember_queue_focus();
                    self.reveal(PointerList::Queue);
                }
            }
            PointerList::Help => {}
            PointerList::KeyPicker => {
                self.set_key_picker_index(index);
                if double {
                    self.activate_key_picker();
                }
            }
        }
    }

    fn pointer_local(&mut self, index: usize, shift: bool, double: bool) {
        let len = self.visible_entries().len();
        if index >= len {
            return;
        }
        let prev = self.local_index;
        self.pane = Pane::Local;
        self.local_index = index;
        if shift {
            self.mark_range(prev, index);
        }
        if double {
            let is_dir = self
                .visible_entries()
                .get(index)
                .is_some_and(|entry| entry.is_dir());
            if is_dir {
                self.enter_local();
            } else {
                self.queue_upload();
            }
        }
        self.reveal(PointerList::Local);
    }

    fn pointer_remote(&mut self, index: usize, shift: bool, double: bool, cx: &mut Context<Self>) {
        let len = self.remote_rows().len();
        if index >= len {
            return;
        }
        let prev = self.remote_index;
        self.pane = Pane::Remote;
        self.remote_index = index;
        if shift {
            self.mark_remote_range(prev, index);
        }
        if double {
            self.enter_remote(cx);
        }
        self.reveal(PointerList::Remote);
    }

    fn mark_remote_range(&mut self, from: usize, to: usize) {
        let (lo, hi) = if from <= to { (from, to) } else { (to, from) };
        for (index, entry) in self.remote_rows().into_iter().enumerate() {
            if index >= lo
                && index <= hi
                && let Some(key) = self.remote_mark_key(&entry)
            {
                self.remote_marks.insert(key);
            }
        }
    }

    pub fn pointer_wheel(&mut self, list: PointerList, up: bool) {
        if self.modal_blocks_pointer()
            && !matches!(list, PointerList::Help | PointerList::KeyPicker)
        {
            return;
        }
        let dir = if up { -1 } else { 1 };
        match list {
            PointerList::Local => {
                self.pane = Pane::Local;
                for _ in 0..SCROLL_STEP {
                    self.move_selection(dir);
                }
                self.reveal(PointerList::Local);
            }
            PointerList::Remote => {
                self.pane = Pane::Remote;
                for _ in 0..SCROLL_STEP {
                    self.move_remote(dir);
                }
                self.reveal(PointerList::Remote);
            }
            PointerList::Queue => {
                self.pane = Pane::Queue;
                for _ in 0..SCROLL_STEP {
                    self.move_queue(dir);
                }
                self.reveal(PointerList::Queue);
            }
            PointerList::Help => {
                if up {
                    self.help_scroll = self.help_scroll.saturating_sub(SCROLL_STEP);
                } else {
                    self.help_scroll = self.help_scroll.saturating_add(SCROLL_STEP);
                }
            }
            PointerList::KeyPicker => {
                let delta = if up {
                    -(SCROLL_STEP as i32)
                } else {
                    SCROLL_STEP as i32
                };
                self.move_key_picker(delta);
            }
        }
    }

    pub fn drag_scrollbar(&mut self, list: PointerList, fraction: f32) {
        if self.modal_blocks_pointer()
            && !matches!(list, PointerList::Help | PointerList::KeyPicker)
        {
            return;
        }
        let fraction = fraction.clamp(0.0, 1.0);
        let index_at = |len: usize| -> usize {
            if len == 0 {
                return 0;
            }
            let last = len - 1;
            ((fraction * last as f32).round() as usize).min(last)
        };
        match list {
            PointerList::Local => {
                self.pane = Pane::Local;
                self.jump_local(index_at(self.visible_entries().len()));
                self.reveal(PointerList::Local);
            }
            PointerList::Remote => {
                self.pane = Pane::Remote;
                self.remote_index = index_at(self.remote_rows().len());
                self.reveal(PointerList::Remote);
            }
            PointerList::Queue => {
                self.pane = Pane::Queue;
                self.queue_index = index_at(self.queue_rows().len());
                self.remember_queue_focus();
                self.reveal(PointerList::Queue);
            }
            PointerList::Help => {
                self.help_scroll = index_at(shortcuts::lines().len());
            }
            PointerList::KeyPicker => {
                let len = self
                    .key_picker
                    .as_ref()
                    .map(|picker| picker.entries.len())
                    .unwrap_or(0);
                self.set_key_picker_index(index_at(len));
            }
        }
    }

    pub fn pointer_field(&mut self, slot: FieldSlot, index: usize, extend: bool) {
        self.focus_field(slot);
        let Some(field) = self.field_slot_mut(slot) else {
            return;
        };
        if extend {
            field.extend_drag(index);
        } else {
            field.begin_drag(index);
        }
    }

    #[cfg(test)]
    pub fn field_marks(&self, slot: FieldSlot) -> Option<(usize, Option<usize>)> {
        let field = self.field_slot(slot)?;
        Some((field.cursor, field.anchor))
    }

    fn focus_field(&mut self, slot: FieldSlot) {
        match slot {
            FieldSlot::Name => self.pane = Pane::Name,
            FieldSlot::Host => self.pane = Pane::Host,
            FieldSlot::Port => self.pane = Pane::Port,
            FieldSlot::User => self.pane = Pane::User,
            FieldSlot::Password => self.pane = Pane::Password,
            FieldSlot::Key => self.pane = Pane::Key,
            FieldSlot::Path => self.pane = Pane::Path,
            FieldSlot::Prompt | FieldSlot::Rename => {}
        }
    }

    fn field_slot(&self, slot: FieldSlot) -> Option<&TextField> {
        match slot {
            FieldSlot::Name => Some(&self.name),
            FieldSlot::Host => Some(&self.host),
            FieldSlot::Port => Some(&self.port),
            FieldSlot::User => Some(&self.user),
            FieldSlot::Password => Some(&self.password),
            FieldSlot::Key => Some(&self.private_key),
            FieldSlot::Path => Some(&self.path),
            FieldSlot::Prompt => self.file_prompt_field(),
            FieldSlot::Rename => self.rename_field.as_ref(),
        }
    }

    fn field_slot_mut(&mut self, slot: FieldSlot) -> Option<&mut TextField> {
        match slot {
            FieldSlot::Name => Some(&mut self.name),
            FieldSlot::Host => Some(&mut self.host),
            FieldSlot::Port => Some(&mut self.port),
            FieldSlot::User => Some(&mut self.user),
            FieldSlot::Password => Some(&mut self.password),
            FieldSlot::Key => Some(&mut self.private_key),
            FieldSlot::Path => Some(&mut self.path),
            FieldSlot::Prompt => self.file_prompt_field_mut(),
            FieldSlot::Rename => self.rename_field.as_mut(),
        }
    }

    fn file_prompt_field(&self) -> Option<&TextField> {
        match self.file_prompt.as_ref()? {
            FilePrompt::Create { field, .. }
            | FilePrompt::Rename { field }
            | FilePrompt::Chmod { field, .. }
            | FilePrompt::EditSave { field } => Some(field),
            FilePrompt::Delete { .. }
            | FilePrompt::EditLarge
            | FilePrompt::EditBinary
            | FilePrompt::EditConflict
            | FilePrompt::EditCheckFailed { .. }
            | FilePrompt::CreateCollision { .. }
            | FilePrompt::CreateReplace { .. } => None,
        }
    }

    fn move_queue(&mut self, dir: i32) {
        let len = self.queue_rows().len();
        if len == 0 {
            return;
        }
        if dir < 0 {
            self.queue_index = self.queue_index.saturating_sub(1);
        } else {
            self.queue_index = (self.queue_index + 1).min(len - 1);
        }
        self.remember_queue_focus();
        self.reveal(PointerList::Queue);
    }

    fn compare_badges(&self) -> HashMap<String, CompareBadge> {
        let mut badges = HashMap::new();
        if !self.show_compare {
            return badges;
        }
        let local_files: Vec<FileEntry> = self
            .entries
            .iter()
            .map(|entry| entry.to_file_entry())
            .collect();
        let local_index = index_by_name(&local_files);
        let remote_index = index_by_name(&self.remote_entries);
        for entry in local_files.iter().chain(self.remote_entries.iter()) {
            if let Some(badge) = classify_compare_indexed(&entry.name, &local_index, &remote_index)
            {
                badges.insert(entry.name.clone(), badge);
            }
        }
        badges
    }

    fn reveal(&mut self, list: PointerList) {
        let index = match list {
            PointerList::Local => self.local_index,
            PointerList::Remote => self.remote_index,
            PointerList::Queue => self.queue_index,
            PointerList::Help | PointerList::KeyPicker => return,
        };
        match list {
            PointerList::Local => {
                let child = listing::painted_child_index(
                    self.visible_entries().len(),
                    self.local_index,
                    LIST_WINDOW,
                );
                self.local_scroll.scroll_to_item(child);
            }
            PointerList::Remote => {
                let child = listing::painted_child_index(
                    self.remote_rows().len(),
                    self.remote_index,
                    LIST_WINDOW,
                );
                self.remote_scroll.scroll_to_item(child);
            }
            PointerList::Queue => self.queue_scroll.scroll_to_item(index),
            PointerList::Help | PointerList::KeyPicker => {}
        }
        #[cfg(test)]
        {
            self.last_revealed = Some((list, index));
        }
    }

    fn scroll_bounds(&self, list: PointerList) -> gpui::Bounds<gpui::Pixels> {
        match list {
            PointerList::Local => self.local_scroll.bounds(),
            PointerList::Remote => self.remote_scroll.bounds(),
            PointerList::Queue => self.queue_scroll.bounds(),
            PointerList::Help => self.settings_scroll.bounds(),
            PointerList::KeyPicker => self.key_scroll.bounds(),
        }
    }

    fn drag_from_y(&mut self, list: PointerList, y: gpui::Pixels) {
        let bounds = self.scroll_bounds(list);
        let height = f32::from(bounds.size.height);
        let top = f32::from(bounds.origin.y);
        let fraction = if height <= 0.0 {
            0.0
        } else {
            ((f32::from(y) - top) / height).clamp(0.0, 1.0)
        };
        self.drag_scrollbar(list, fraction);
    }

    fn form_hits(&mut self) -> FormHits {
        FormHits {
            name: self.field_hit(FieldSlot::Name),
            host: self.field_hit(FieldSlot::Host),
            port: self.field_hit(FieldSlot::Port),
            user: self.field_hit(FieldSlot::User),
            password: self.field_hit(FieldSlot::Password),
            key: self.field_hit(FieldSlot::Key),
            path: self.field_hit(FieldSlot::Path),
            prompt: self.field_hit(FieldSlot::Prompt),
            rename: self.field_hit(FieldSlot::Rename),
        }
    }

    fn field_hit(&mut self, slot: FieldSlot) -> Rc<FieldHit> {
        self.field_hits
            .entry(slot)
            .or_insert_with(|| {
                Rc::new(FieldHit {
                    origin_x: Cell::new(0.0),
                    bounds: RefCell::new(vec![0.0]),
                })
            })
            .clone()
    }

    /// Place the caret from a window x and the measured glyph boundaries.
    pub fn click_field(&mut self, slot: FieldSlot, window_x: f32, extend: bool) {
        let (origin, bounds) = self
            .field_hits
            .get(&slot)
            .map(|hit| (hit.origin_x.get(), hit.bounds.borrow().clone()))
            .unwrap_or((0.0, vec![0.0]));
        let index = crate::caret::caret_at(&bounds, window_x - origin);
        self.field_drag = Some(FieldDrag {
            slot,
            origin_x: origin,
        });
        self.pointer_field(slot, index, extend);
    }

    #[cfg(test)]
    pub fn set_field_measure(&mut self, slot: FieldSlot, origin_x: f32, bounds: Vec<f32>) {
        let hit = self.field_hit(slot);
        hit.origin_x.set(origin_x);
        *hit.bounds.borrow_mut() = bounds;
    }

    #[cfg(test)]
    pub fn clipboard_text(&self) -> &str {
        &self.test_clipboard
    }

    #[cfg(test)]
    pub fn drag_field_x(&mut self, x: f32) {
        self.drag_field_to(px(x));
    }

    #[cfg(test)]
    pub fn select_host_for_test(&mut self, lo: usize, hi: usize) {
        self.pane = Pane::Host;
        self.host.anchor = Some(lo);
        self.host.cursor = hi;
    }

    fn drag_field_to(&mut self, x: gpui::Pixels) {
        let Some(drag) = self.field_drag else {
            return;
        };
        let bounds = self
            .field_hits
            .get(&drag.slot)
            .map(|hit| hit.bounds.borrow().clone())
            .unwrap_or_else(|| vec![0.0]);
        let index = crate::caret::caret_at(&bounds, f32::from(x) - drag.origin_x);
        if let Some(field) = self.field_slot_mut(drag.slot) {
            field.extend_drag(index);
        }
    }

    fn reject(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.status = message.clone();
        self.push_toast(message);
    }

    fn push_toast(&mut self, message: String) {
        self.toasts.push(Notice {
            message,
            at: Instant::now(),
        });
        if self.toasts.len() > 4 {
            let extra = self.toasts.len() - 4;
            self.toasts.drain(0..extra);
        }
    }

    pub fn poll_jobs(&mut self) {
        let now = Instant::now();
        self.toasts
            .retain(|notice| now.duration_since(notice.at) < Duration::from_secs(5));
        while let Ok(event) = self.session.try_recv() {
            self.apply_event(event);
        }
        while let Ok(event) = self.engine.try_recv() {
            self.apply_xfer(event);
        }
        self.poll_local();
        self.poll_editor();
    }

    fn poll_local(&mut self) {
        while let Ok(event) = self.local_pump.try_recv() {
            self.apply_local_event(event);
        }
    }

    fn arm_local_wake(&mut self, cx: &mut Context<Self>) {
        if !self.options_tick || self.local_wake_armed {
            return;
        }
        if !self.local_list_pending && !self.local_walk_pending {
            return;
        }
        self.local_wake_armed = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.local_wake_armed = false;
                shell.poll_jobs();
                cx.notify();
            });
        })
        .detach();
    }

    fn header_busy(&self) -> bool {
        self.busy_reason.is_some() || self.transfer_active
    }

    fn header_busy_text(&self) -> Option<String> {
        if !self.header_busy() {
            return None;
        }
        let mark = Self::busy_label(Self::now_ms(), self.gui.reduced_motion);
        match &self.busy_reason {
            Some(reason) => Some(format!("{mark} {reason}")),
            None => Some(mark),
        }
    }

    pub fn busy_label(now_ms: u128, reduced: bool) -> String {
        if reduced {
            return "d_d".to_string();
        }
        let bar = BUSY_BARS[(now_ms / BUSY_FRAME_MS) as usize % BUSY_BARS.len()];
        format!("{bar} d_d {bar}")
    }

    fn now_ms() -> u128 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    }

    fn arm_busy(&mut self, cx: &mut Context<Self>) {
        if !self.options_tick || self.busy_armed || !self.header_busy() {
            return;
        }
        self.busy_armed = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let Ok(keep) = this.update(cx, |shell, cx| {
                    shell.poll_jobs();
                    let keep = shell.header_busy();
                    if !keep {
                        shell.busy_armed = false;
                    }
                    cx.notify();
                    keep
                }) else {
                    break;
                };
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    fn arm_follow(&mut self, cx: &mut Context<Self>) {
        if !self.options_tick || self.follow_armed {
            return;
        }
        self.follow_armed = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if this
                    .update(cx, |shell, cx| {
                        shell.refresh_follow();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn refresh_follow(&mut self) {
        if self.settings_open {
            return;
        }
        if !matches!(
            self.palette.omarchy,
            Some(ldnddev_theme::OmarchyChoice::Follow)
        ) {
            return;
        }
        let stamp = ldnddev_theme::follow_stamp(&self.omarchy);
        if stamp == self.follow_stamp {
            return;
        }
        self.apply_loaded(theme_load::load_theme(
            &self.project_root,
            self.home.as_deref(),
            &self.omarchy,
        ));
        self.follow_stamp = stamp;
    }

    fn apply_loaded(&mut self, loaded: LoadedTheme) {
        self.palette = loaded.palette;
        self.theme_label = loaded.label;
        self.theme_warning = loaded.warning;
    }

    pub fn connect(&mut self, cx: &mut Context<Self>) {
        self.start_connect(cx);
    }

    fn connect_or_disconnect(&mut self, cx: &mut Context<Self>) {
        if self.host_key.is_some() || self.connected {
            if self.connected && self.has_work() {
                self.ask_leave("Disconnect");
                self.confirm_disconnect = true;
                return;
            }
            self.disconnect_session();
            return;
        }
        self.start_connect(cx);
    }

    fn form_connection(&self) -> ConnectionInfo {
        let password = {
            let value = self.password.value.clone();
            if value.is_empty() { None } else { Some(value) }
        };
        let key = self.private_key.value.trim().to_string();
        ConnectionInfo {
            name: self.name.value.trim().to_string(),
            host: self.host.value.trim().to_string(),
            port: self.port.value.trim().parse::<u16>().unwrap_or(0),
            protocol: self.protocol,
            username: self.user.value.trim().to_string(),
            password,
            private_key: if key.is_empty() { None } else { Some(key) },
            initial_path: session::normalize_remote(&self.path.value),
        }
    }

    fn start_connect(&mut self, cx: &mut Context<Self>) {
        let info = self.form_connection();
        self.start_connect_info(info, cx);
    }

    fn start_connect_info(&mut self, info: ConnectionInfo, cx: &mut Context<Self>) {
        if info.name.trim().is_empty() {
            self.reject("Connect failed: label/name is required");
            return;
        }
        if info.host.trim().is_empty() {
            self.reject("Connect failed: host is required");
            return;
        }
        if info.username.trim().is_empty() {
            self.reject("Connect failed: username is required");
            return;
        }
        if info.port == 0 {
            self.reject("Connect failed: port must be > 0");
            return;
        }
        if self.host_key.is_some() {
            self.reject("Finish the host key prompt first");
            return;
        }
        if self.connected {
            let live = self.live_label();
            self.confirm_replace = Some(info);
            let (pending, scanning, active) = self.work_counts();
            self.status = if pending > 0 || scanning > 0 || active > 0 {
                format!(
                    "Replace {live}? {pending} pending, {scanning} scanning, {active} active. The current session stays until the new listing succeeds. y confirm | n cancel"
                )
            } else {
                format!("Replace {live}? The current session stays until the new listing succeeds.")
            };
            return;
        }
        self.begin_connect(info, cx);
    }

    fn begin_connect(&mut self, info: ConnectionInfo, cx: &mut Context<Self>) {
        let path = session::normalize_remote(&info.initial_path);
        let generation = self.bump_generation();
        self.pending_identity = Some(info.clone());
        self.busy_reason = Some("busy: connecting".to_string());
        self.inflight = Some(InFlight::Connect);
        self.session.connect(generation, info, path);
        self.arm_busy(cx);
    }

    fn live_label(&self) -> String {
        self.active_connection
            .as_ref()
            .map(live_connection_label)
            .unwrap_or_else(|| "disconnected".to_string())
    }

    fn connect_button_label(&self) -> &'static str {
        if self.connected {
            "Disconnect"
        } else {
            "Connect"
        }
    }

    fn disconnect_session(&mut self) {
        let was_connected = self.connected;
        if let Some(prompt) = self.host_key.take() {
            let _ = prompt.reply.send(false);
        }
        let generation = self.bump_generation();
        self.connected = false;
        self.remote_entries.clear();
        self.remote_index = 0;
        self.remote_marks.clear();
        self.show_compare = false;
        self.differences_only = false;
        self.inflight = None;
        self.busy_reason = None;
        self.connect_view = None;
        self.active_connection = None;
        self.file_prompt = None;
        self.pending_delete.clear();
        self.cleanup_waiting = None;
        self.fs_delete = false;
        self.fs_ok = None;
        self.list_ok_status = None;
        self.prefer_remote = None;
        self.edit_relist = false;
        self.edit_recheck_pending = false;
        self.confirm_replace = None;
        self.pending_identity = None;
        self.edit = None;
        self.editor_rx = None;
        self.stop_transfers();
        self.engine.drop_pool();
        self.status = "Disconnected".to_string();
        if was_connected {
            self.push_toast(self.status.clone());
        }
        self.session.disconnect(generation);
    }

    fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn apply_form(&mut self, info: &ConnectionInfo) {
        self.name = TextField::from_str(&info.name);
        self.host = TextField::from_str(&info.host);
        self.port = TextField::from_str(&info.port.to_string());
        self.user = TextField::from_str(&info.username);
        self.password = TextField::from_str(info.password.as_deref().unwrap_or(""));
        self.private_key = TextField::from_str(info.private_key.as_deref().unwrap_or(""));
        self.protocol = info.protocol;
        self.path = TextField::from_str(if info.initial_path.is_empty() {
            "/"
        } else {
            &info.initial_path
        });
    }

    #[cfg(test)]
    pub fn fill_quick_connect(&mut self, info: &ConnectionInfo) {
        self.apply_form(info);
    }

    #[cfg(test)]
    pub fn push_stale_listing(&mut self, name: &str) {
        self.apply_event(SessionEvent::Listed {
            generation: self.generation.wrapping_sub(1),
            path: self.remote_cwd.clone(),
            entries: vec![session::entry(name, false)],
        });
    }

    fn password_secret(&self) -> Option<&str> {
        let value = self.password.value.as_str();
        if value.is_empty() { None } else { Some(value) }
    }

    fn connected_status_line(&self) -> String {
        let view = self.connect_view.as_ref();
        let host = view
            .map(|view| view.host.as_str())
            .unwrap_or(self.host.value.as_str());
        let username = view
            .map(|view| view.username.as_str())
            .unwrap_or(self.user.value.as_str());
        let protocol = view.map(|view| view.protocol).unwrap_or(self.protocol);
        session::connected_status(protocol, host, username, &self.remote_cwd)
    }

    fn apply_event(&mut self, event: SessionEvent) {
        match event {
            SessionEvent::HostKey {
                generation,
                host,
                port,
                fingerprint,
                changed,
                reply,
            } => {
                if generation != self.generation {
                    let _ = reply.send(false);
                    return;
                }
                self.busy_reason = Some("busy: waiting for host key".to_string());
                self.inflight = Some(InFlight::HostKey);
                self.host_key = Some(HostKeyPrompt {
                    host,
                    port,
                    fingerprint,
                    changed,
                    reply,
                });
            }
            SessionEvent::Connected {
                generation,
                path,
                entries,
            } => {
                let pending = matches!(self.inflight, Some(InFlight::Connect | InFlight::HostKey));
                if generation != self.generation || !pending {
                    return;
                }
                self.inflight = None;
                self.busy_reason = None;
                self.host_key = None;
                if let Some(info) = self.pending_identity.take() {
                    self.connect_view = Some(ConnectView {
                        host: info.host.clone(),
                        username: info.username.clone(),
                        protocol: info.protocol,
                    });
                    self.active_connection = Some(info);
                }
                self.connected = true;
                self.remote_cwd = path;
                self.finish_remote_list(entries, Reselect::Reset);
                self.status = self.connected_status_line();
                self.resume_edit_recheck();
            }
            SessionEvent::Listed {
                generation,
                path,
                entries,
            } => {
                let pending = matches!(
                    &self.inflight,
                    Some(InFlight::List { path: listed }) if listed == &path
                );
                if generation != self.generation || !pending {
                    return;
                }
                self.inflight = None;
                self.busy_reason = None;
                let select = self.remote_reselect;
                let edit_relist = self.edit_relist;
                self.edit_relist = false;
                let commit = self.commit_remote_cwd;
                self.commit_remote_cwd = false;
                if commit {
                    self.remote_cwd = path.clone();
                    if matches!(self.nav_retry, Some(NavRetry::Remote(_))) {
                        self.nav_retry = None;
                    }
                }
                self.finish_remote_list(entries.clone(), select);
                if edit_relist {
                    self.list_ok_status = None;
                    self.finish_edit_after_relist(&entries);
                } else if let Some(status) = self.list_ok_status.take() {
                    self.status = status;
                } else {
                    self.status = format!("Remote cwd: {}", self.remote_cwd);
                }
                self.resume_edit_recheck();
            }
            SessionEvent::Failed {
                generation,
                message,
            } => {
                if generation != self.generation {
                    return;
                }
                let replacing = self.pending_identity.take().is_some() && self.connected;
                let list_path = match &self.inflight {
                    Some(InFlight::List { path }) => Some(path.clone()),
                    _ => None,
                };
                let commit = self.commit_remote_cwd;
                self.commit_remote_cwd = false;
                let message = session::redact(&message, self.password_secret());
                self.inflight = None;
                self.busy_reason = None;
                self.host_key = None;
                self.list_ok_status = None;
                if replacing {
                    self.status = message.clone();
                    self.push_toast(message);
                    self.resume_edit_recheck();
                    return;
                }
                if list_path.is_some() {
                    self.prefer_remote = None;
                }
                if !self.connected {
                    self.remote_entries.clear();
                    self.remote_index = 0;
                    self.active_connection = None;
                }
                if self.edit_relist {
                    self.edit_relist = false;
                    let detail = message
                        .strip_prefix("Remote list failed: ")
                        .unwrap_or(message.as_str())
                        .to_string();
                    self.note_edit_recheck_failed(&detail);
                } else if commit
                    && list_path
                        .as_ref()
                        .is_some_and(|path| path != &self.remote_cwd)
                {
                    let path = list_path.expect("list path");
                    self.nav_retry = Some(NavRetry::Remote(path.clone()));
                    let notice = format!("Couldn't open {path}. Still in {}.", self.remote_cwd);
                    self.status = notice.clone();
                    self.push_toast(notice);
                    self.resume_edit_recheck();
                } else {
                    self.status = message.clone();
                    self.push_toast(message);
                    self.resume_edit_recheck();
                }
            }
            SessionEvent::Operated { generation, error } => {
                if generation != self.generation || !matches!(self.inflight, Some(InFlight::Fs)) {
                    return;
                }
                self.inflight = None;
                self.busy_reason = None;
                if let Some(err) = error {
                    let message = session::redact(&err, self.password_secret());
                    self.pending_delete.clear();
                    self.fs_delete = false;
                    if self.cleanup_waiting.take().is_some() {
                        self.status = COPIED_SOURCE_RETAINED.to_string();
                        self.push_toast(self.status.clone());
                        self.resume_edit_recheck();
                        return;
                    }
                    if let Some(failure) = dd_ftp_core::parse_new_file_failure(&message) {
                        match failure {
                            dd_ftp_core::NewFileFailure::Exists(name) => {
                                let path = session::join_remote(&self.remote_cwd, &name)
                                    .unwrap_or_else(|_| name.clone());
                                self.show_create_collision(name, path);
                            }
                            dd_ftp_core::NewFileFailure::Unproven { name, reason } => {
                                let notice = format!(
                                    "Couldn't prove {name} is free ({reason}), so nothing was written."
                                );
                                self.status = notice.clone();
                                self.push_toast(notice);
                            }
                        }
                        self.resume_edit_recheck();
                        return;
                    }
                    self.status = message.clone();
                    self.push_toast(message);
                    self.resume_edit_recheck();
                    return;
                }
                if let Some(status) = self.fs_ok.take() {
                    self.dir_snapshot = None;
                    self.list_is_fresh = false;
                    self.status = status.clone();
                    self.list_ok_status = Some(status);
                }
                if self.fs_delete {
                    self.pending_delete.pop_front();
                    if let Some(job) = self.cleanup_waiting.take() {
                        if let Some(mut existing) = self.queue.dismiss_failed(job.id) {
                            existing.source_retained = false;
                            existing.last_error = None;
                            self.queue.mark_completed(existing);
                        }
                        self.fs_delete = false;
                        self.status = "Source removed".to_string();
                        self.push_toast(self.status.clone());
                        self.relist_remote();
                        return;
                    }
                    if let Some(next) = self.pending_delete.front().cloned() {
                        self.list_ok_status = None;
                        self.dispatch_delete(next);
                        return;
                    }
                    self.fs_delete = false;
                }
                self.relist_remote();
            }
            SessionEvent::Disconnected { generation } => {
                if generation != self.generation {
                    return;
                }
                self.inflight = None;
                self.busy_reason = None;
            }
        }
    }

    fn finish_remote_list(&mut self, entries: Vec<FileEntry>, select: Reselect) {
        let previous = self
            .remote_rows()
            .get(self.remote_index)
            .map(|entry| entry.name.clone());
        self.remote_entries = entries;
        let rows = self.remote_rows();
        let prefer = self.prefer_remote.take();
        self.remote_index = match select {
            Reselect::Reset => 0,
            Reselect::KeepName => prefer
                .or(previous)
                .as_ref()
                .and_then(|name| rows.iter().position(|row| &row.name == name))
                .unwrap_or(0),
        };
        if self.remote_index >= rows.len() {
            self.remote_index = 0;
        }
        self.reveal(PointerList::Remote);
    }

    fn remote_listing(&self) -> Vec<FileEntry> {
        if !self.connected {
            return Vec::new();
        }
        let mut rows = vec![
            nav_entry(".", &self.remote_cwd),
            nav_entry("..", &session::parent_remote(&self.remote_cwd)),
        ];
        rows.extend(self.remote_entries.iter().cloned());
        rows.sort_by(|a, b| cmp_file_entries(a, b, self.sort_key, self.sort_asc));
        rows
    }

    fn name_visible(&self, name: &str) -> bool {
        AppState::entry_visible(name, &self.filter_pattern)
            && !(self.hide_dotfiles && name.starts_with('.') && !is_dot_or_dotdot(name))
    }

    fn remote_rows(&self) -> Vec<FileEntry> {
        let rows: Vec<FileEntry> = self
            .remote_listing()
            .into_iter()
            .filter(|entry| self.name_visible(&entry.name))
            .collect();
        if !self.show_compare || !self.differences_only {
            return rows;
        }
        let badges = self.compare_badges();
        rows.into_iter()
            .filter(|entry| row_visible(badges.get(&entry.name).copied(), true))
            .collect()
    }

    fn reselect_remote(&mut self, previous: Option<String>) {
        let rows = self.remote_rows();
        if rows.is_empty() {
            self.remote_index = 0;
            return;
        }
        if let Some(name) = previous.as_deref() {
            if let Some(index) = rows.iter().position(|entry| entry.name == name) {
                self.remote_index = index;
                return;
            }
            if self.remote_index >= rows.len() {
                self.remote_index = rows.len() - 1;
            }
            return;
        }
        self.remote_index = 0;
    }

    fn request_remote_list(
        &mut self,
        path: String,
        select: Reselect,
        commit: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.connected || self.inflight.is_some() {
            return;
        }
        self.commit_remote_cwd = commit;
        self.list_ok_status = None;
        self.remote_reselect = select;
        self.busy_reason = Some("busy: listing remote".to_string());
        self.inflight = Some(InFlight::List { path: path.clone() });
        self.session.list(self.generation, path);
        self.arm_busy(cx);
    }

    fn enter_remote(&mut self, cx: &mut Context<Self>) {
        if !self.connected {
            self.reject("Not connected");
            return;
        }
        if self.inflight.is_some() {
            return;
        }
        let Some(entry) = self.remote_rows().get(self.remote_index).cloned() else {
            return;
        };
        if entry.name == "." {
            return;
        }
        if entry.name == ".." {
            self.parent_remote(cx);
            return;
        }
        if !entry.is_dir() {
            self.queue_download();
            return;
        }
        let next = match session::join_remote(&self.remote_cwd, &entry.name) {
            Ok(path) => path,
            Err(_) => {
                self.status = "path escapes directory".to_string();
                return;
            }
        };
        let child = child_between(&self.remote_cwd, &next);
        let select = if child.is_some() {
            self.prefer_remote = child;
            Reselect::KeepName
        } else {
            self.prefer_remote = None;
            Reselect::Reset
        };
        self.request_remote_list(next, select, true, cx);
    }

    fn parent_remote(&mut self, cx: &mut Context<Self>) {
        if !self.connected || self.inflight.is_some() {
            return;
        }
        let next = session::parent_remote(&self.remote_cwd);
        if next == self.remote_cwd {
            return;
        }
        self.prefer_remote = dd_ftp_app::remote_leaf(&self.remote_cwd);
        self.request_remote_list(next, Reselect::KeepName, true, cx);
    }

    fn refresh_remote(&mut self, cx: &mut Context<Self>) {
        if !self.connected || self.inflight.is_some() {
            return;
        }
        if let Some(NavRetry::Remote(path)) = self.nav_retry.clone() {
            self.request_remote_list(path, Reselect::Reset, true, cx);
            return;
        }
        let path = self.remote_cwd.clone();
        self.request_remote_list(path, Reselect::KeepName, false, cx);
    }

    fn move_remote(&mut self, dir: i32) {
        let len = self.remote_rows().len();
        if len == 0 {
            return;
        }
        if dir < 0 {
            self.remote_index = self.remote_index.saturating_sub(1);
        } else {
            self.remote_index = (self.remote_index + 1).min(len - 1);
        }
        self.reveal(PointerList::Remote);
    }

    fn host_key_key(&mut self, key: &str, cx: &mut Context<Self>) {
        let answer = match key {
            "y" | "enter" => Some(true),
            "n" | "escape" => Some(false),
            _ => None,
        };
        let Some(answer) = answer else {
            return;
        };
        if let Some(prompt) = self.host_key.take() {
            let _ = prompt.reply.send(answer);
            self.busy_reason = Some("busy: connecting".to_string());
            self.inflight = Some(InFlight::Connect);
            self.arm_busy(cx);
        }
    }

    fn queue_upload(&mut self) {
        self.enqueue_direction(TransferDirection::Upload, false);
    }

    fn queue_download(&mut self) {
        self.enqueue_direction(TransferDirection::Download, false);
    }

    fn queue_move(&mut self) {
        match self.pane {
            Pane::Local => self.enqueue_direction(TransferDirection::Upload, true),
            Pane::Remote => self.enqueue_direction(TransferDirection::Download, true),
            _ => {}
        }
    }

    fn enqueue_direction(&mut self, direction: TransferDirection, delete_source: bool) {
        if !self.connected {
            self.reject("Not connected");
            return;
        }
        if self.inflight.is_some() || self.awaiting_list {
            self.status = self
                .busy_reason
                .clone()
                .unwrap_or_else(|| "busy: preparing transfers".to_string());
            return;
        }
        self.cancel_all = false;
        self.clear_batch_report();
        if self.pending_scan.is_empty() && self.overwrite.is_none() {
            self.batch_policy = self.session_overwrite;
            self.dir_snapshot = None;
            self.list_is_fresh = false;
        }
        let verb = if delete_source {
            "Moving"
        } else {
            match direction {
                TransferDirection::Upload => "Uploading",
                TransferDirection::Download => "Downloading",
            }
        };
        let sentence = match direction {
            TransferDirection::Upload => action_sentence(verb, &self.local_action_plan()),
            TransferDirection::Download => action_sentence(verb, &self.remote_action_plan()),
        };
        let walk_before = self.walk_queue.len();
        let awaiting_before = self.awaiting_list;
        let local_walk_before = self.local_walk_pending;
        let built = match direction {
            TransferDirection::Upload => self.uploads_from_local(delete_source),
            TransferDirection::Download => self.downloads_from_remote(delete_source),
        };
        match built {
            Ok(files) => {
                let walk_started = self.walk_queue.len() > walk_before
                    || (self.awaiting_list && !awaiting_before)
                    || (self.local_walk_pending && !local_walk_before);
                if files.is_empty() && !walk_started {
                    return;
                }
                if !files.is_empty() {
                    self.pending_scan.extend(files);
                    self.drain_scan();
                }
                if self.overwrite.is_none() && !sentence.is_empty() {
                    self.status = sentence;
                }
            }
            Err(err) => {
                self.status = err.to_string();
                self.push_toast(self.status.clone());
            }
        }
    }

    fn uploads_from_local(&mut self, delete_source: bool) -> Result<Vec<PendingFile>, String> {
        let mut files = Vec::new();
        let mut roots = Vec::new();
        for entry in self.local_action_entries() {
            if is_dot_or_dotdot(&entry.name) {
                continue;
            }
            if entry.is_dir() {
                let remote_root = session::join_remote(&self.remote_cwd, &entry.name)
                    .map_err(|err| err.to_string())?;
                roots.push((entry.path.clone(), remote_root));
            } else {
                let remote_path = session::join_remote(&self.remote_cwd, &entry.name)
                    .map_err(|err| err.to_string())?;
                let mut file =
                    PendingFile::new(entry.path_key(), remote_path, TransferDirection::Upload);
                file.size_bytes = Some(entry.size);
                file.source_modified = entry.modified;
                file.delete_source = delete_source;
                files.push(file);
            }
        }
        if !roots.is_empty() {
            self.begin_local_walk(roots, delete_source);
        }
        Ok(files)
    }

    fn begin_local_walk(&mut self, roots: Vec<(PathBuf, String)>, delete_source: bool) {
        self.walk_cancel.store(true, Ordering::Relaxed);
        self.local_walk_gen = self.local_walk_gen.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.walk_cancel = Arc::clone(&cancel);
        self.local_walk_pending = true;
        self.local_pump
            .walk(self.local_walk_gen, roots, delete_source, cancel);
        self.status = "busy: scanning folder".to_string();
    }

    fn downloads_from_remote(&mut self, delete_source: bool) -> Result<Vec<PendingFile>, String> {
        let mut files = Vec::new();
        let mut roots = Vec::new();
        for entry in self.remote_action_entries() {
            if is_dot_or_dotdot(&entry.name) {
                continue;
            }
            let remote_path = session::join_remote(&self.remote_cwd, &entry.name)
                .map_err(|err| err.to_string())?;
            if entry.is_dir() {
                let local_root = xfer::safe_local_child(&self.local_cwd, &entry.name)
                    .map_err(|err| err.to_string())?;
                roots.push(WalkRoot {
                    remote_path,
                    local_root: local_root.display().to_string(),
                    delete_source,
                });
            } else {
                let local_path = xfer::safe_local_child(&self.local_cwd, &entry.name)
                    .map_err(|err| err.to_string())?;
                let mut file = PendingFile::new(
                    local_path.to_string_lossy().to_string(),
                    remote_path,
                    TransferDirection::Download,
                );
                file.size_bytes = Some(entry.size);
                file.source_modified = entry.modified;
                file.delete_source = delete_source;
                files.push(file);
            }
        }
        if roots.is_empty() {
            return Ok(files);
        }
        self.pending_scan.extend(files);
        self.walk_queue.extend(roots);
        if let Some(info) = self.active_connection.clone() {
            self.list_walk_front(info);
        }
        Ok(Vec::new())
    }

    fn list_walk_front(&mut self, info: ConnectionInfo) {
        let Some(root) = self.walk_queue.front() else {
            return;
        };
        let remote = root.remote_path.clone();
        self.stat_token = self.stat_token.wrapping_add(1);
        self.awaiting_list = true;
        self.walk_list = true;
        self.engine
            .list_remote(self.generation, self.stat_token, info, remote);
        self.status = "busy: scanning folder".to_string();
    }

    fn plan_from_pairs(
        all: &[(String, String)],
        visible: &[(String, String)],
        marks: &HashSet<String>,
        focused: Option<(String, String)>,
    ) -> ActionPlan {
        let all_refs: Vec<(&str, &str)> = all
            .iter()
            .map(|(path, name)| (path.as_str(), name.as_str()))
            .collect();
        let visible_refs: Vec<(&str, &str)> = visible
            .iter()
            .map(|(path, name)| (path.as_str(), name.as_str()))
            .collect();
        let focused = focused
            .as_ref()
            .map(|(path, name)| (path.as_str(), name.as_str()));
        action_plan(&all_refs, &visible_refs, marks, focused)
    }

    fn local_action_plan(&self) -> ActionPlan {
        let all: Vec<(String, String)> = self
            .entries
            .iter()
            .map(|entry| (entry.path_key(), entry.name.clone()))
            .collect();
        let visible = self.visible_entries();
        let shown: Vec<(String, String)> = visible
            .iter()
            .map(|entry| (entry.path_key(), entry.name.clone()))
            .collect();
        let focused = visible
            .get(self.local_index)
            .map(|entry| (entry.path_key(), entry.name.clone()));
        Self::plan_from_pairs(&all, &shown, &self.marks, focused)
    }

    fn local_action_entries(&self) -> Vec<LocalEntry> {
        let visible = self.visible_entries();
        let plan = self.local_action_plan();
        plan.targets
            .iter()
            .filter_map(|path| {
                visible
                    .iter()
                    .find(|entry| &entry.path_key() == path)
                    .cloned()
            })
            .collect()
    }

    fn remote_pair(&self, entry: &FileEntry) -> Option<(String, String)> {
        self.remote_mark_key(entry)
            .map(|key| (key, entry.name.clone()))
    }

    fn remote_action_plan(&self) -> ActionPlan {
        let all_entries = self.remote_listing();
        let visible = self.remote_rows();
        let all: Vec<(String, String)> = all_entries
            .iter()
            .filter_map(|entry| self.remote_pair(entry))
            .collect();
        let shown: Vec<(String, String)> = visible
            .iter()
            .filter_map(|entry| self.remote_pair(entry))
            .collect();
        let focused = visible
            .get(self.remote_index)
            .and_then(|entry| self.remote_pair(entry));
        Self::plan_from_pairs(&all, &shown, &self.remote_marks, focused)
    }

    fn remote_action_entries(&self) -> Vec<FileEntry> {
        let visible = self.remote_rows();
        let plan = self.remote_action_plan();
        plan.targets
            .iter()
            .filter_map(|key| {
                visible
                    .iter()
                    .find(|entry| self.remote_mark_key(entry).as_ref() == Some(key))
                    .cloned()
            })
            .collect()
    }

    fn remote_mark_key(&self, entry: &FileEntry) -> Option<String> {
        if is_dot_or_dotdot(&entry.name) {
            return None;
        }
        session::join_remote(&self.remote_cwd, &entry.name).ok()
    }

    fn toggle_remote_mark(&mut self) {
        let Some(entry) = self.remote_rows().get(self.remote_index).cloned() else {
            return;
        };
        let Some(key) = self.remote_mark_key(&entry) else {
            return;
        };
        if !self.remote_marks.insert(key.clone()) {
            self.remote_marks.remove(&key);
        }
    }

    fn drain_scan(&mut self) {
        if self.cancel_all
            || self.overwrite.is_some()
            || self.rename_field.is_some()
            || self.awaiting_list
        {
            return;
        }
        if !self.walk_queue.is_empty()
            && let Some(info) = self.active_connection.clone()
        {
            self.list_walk_front(info);
            return;
        }
        while let Some(file) = self.pending_scan.front().cloned() {
            let stat = match file.direction {
                TransferDirection::Download => Some(self.stat_download(&file)),
                TransferDirection::Upload => self.stat_upload(&file),
            };
            let Some(stat) = stat else {
                return;
            };
            if !self.apply_dest_stat(stat) {
                return;
            }
        }
        self.finish_batch_if_idle();
        self.pump_workers();
    }

    fn stat_one_local(&self, path: &Path) -> xfer::DestStat {
        let exists = std::fs::symlink_metadata(path).is_ok();
        let modified = if exists {
            std::fs::metadata(path)
                .ok()
                .and_then(|meta| meta.modified().ok())
                .map(chrono::DateTime::<chrono::Utc>::from)
        } else {
            None
        };
        xfer::DestStat {
            exists,
            modified,
            names: Vec::new(),
        }
    }

    fn snapshot_local_dir(&self, parent: &Path, key: &str) -> Option<xfer::DirSnapshot> {
        let read = std::fs::read_dir(parent).ok()?;
        let mut names = Vec::new();
        let mut modified = HashMap::new();
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .map(chrono::DateTime::<chrono::Utc>::from);
            names.push(name.clone());
            modified.insert(name, mtime);
        }
        Some(xfer::DirSnapshot {
            key: key.to_string(),
            names,
            modified,
        })
    }

    fn stat_download(&mut self, file: &PendingFile) -> xfer::DestStat {
        let path = Path::new(&file.local_path);
        let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        else {
            return self.stat_one_local(path);
        };
        let key = format!("local:{}", parent.display());
        let cached = self
            .dir_snapshot
            .as_ref()
            .is_some_and(|snap| snap.key == key);
        if !cached {
            match self.snapshot_local_dir(parent, &key) {
                Some(snap) => self.dir_snapshot = Some(snap),
                None => return self.stat_one_local(path),
            }
        }
        let name = xfer::base_name(&file.local_path);
        self.dir_snapshot
            .as_ref()
            .filter(|snap| snap.key == key)
            .map(|snap| xfer::dest_from_snapshot(snap, name))
            .unwrap_or_else(|| self.stat_one_local(path))
    }

    fn stat_upload(&mut self, file: &PendingFile) -> Option<xfer::DestStat> {
        let parent = session::parent_remote(&file.remote_path);
        let name = xfer::base_name(&file.remote_path).to_string();
        let key = format!("remote:{parent}");
        if let Some(stat) = self
            .dir_snapshot
            .as_ref()
            .filter(|snap| snap.key == key)
            .map(|snap| xfer::dest_from_snapshot(snap, &name))
        {
            return Some(stat);
        }
        if self.engine.fake().is_some() {
            let snap = self.fake_parent_snapshot(&parent, &key);
            self.dir_snapshot = Some(snap);
            return self
                .dir_snapshot
                .as_ref()
                .map(|snap| xfer::dest_from_snapshot(snap, &name));
        }
        self.request_upload_stat(file);
        None
    }

    fn fake_parent_snapshot(&mut self, parent: &str, key: &str) -> xfer::DirSnapshot {
        self.batch_list_calls = self.batch_list_calls.saturating_add(1);
        let handle = self.engine.fake().expect("fake upload tree");
        let tree = handle.lock().unwrap_or_else(|err| err.into_inner());
        let names = tree.dir_names(parent);
        let mut modified = HashMap::new();
        if let Some(rows) = tree.dirs.get(parent) {
            for entry in rows {
                modified.insert(entry.name.clone(), entry.modified);
            }
        }
        for name in &names {
            modified.entry(name.clone()).or_insert(None);
        }
        xfer::DirSnapshot {
            key: key.to_string(),
            names,
            modified,
        }
    }

    fn store_remote_rows(&mut self, parent: &str, entries: &[FileEntry]) {
        let mut names = Vec::with_capacity(entries.len());
        let mut modified = HashMap::with_capacity(entries.len());
        for entry in entries {
            names.push(entry.name.clone());
            modified.insert(entry.name.clone(), entry.modified);
        }
        self.dir_snapshot = Some(xfer::DirSnapshot {
            key: format!("remote:{parent}"),
            names,
            modified,
        });
    }

    fn cached_dest_exists(&self, file: &PendingFile) -> bool {
        let (key, name) = match file.direction {
            TransferDirection::Upload => (
                format!("remote:{}", session::parent_remote(&file.remote_path)),
                xfer::base_name(&file.remote_path).to_string(),
            ),
            TransferDirection::Download => {
                let path = Path::new(&file.local_path);
                let Some(parent) = path.parent() else {
                    return false;
                };
                (
                    format!("local:{}", parent.display()),
                    xfer::base_name(&file.local_path).to_string(),
                )
            }
        };
        self.dir_snapshot
            .as_ref()
            .is_some_and(|snap| snap.key == key && snap.modified.contains_key(&name))
    }

    fn restat_local_file(&mut self, file: &mut PendingFile) {
        let stat = self.stat_one_local(Path::new(&file.local_path));
        file.dest_modified = stat.modified;
        let name = xfer::base_name(&file.local_path).to_string();
        if let Some(snap) = self.dir_snapshot.as_mut() {
            if stat.exists {
                snap.modified.insert(name, stat.modified);
            } else {
                snap.modified.remove(&name);
            }
        }
    }

    fn restat_fake_upload(&mut self, file: &mut PendingFile) {
        let parent = session::parent_remote(&file.remote_path);
        let name = xfer::base_name(&file.remote_path).to_string();
        let Some(tree) = self.engine.fake() else {
            return;
        };
        self.batch_entry_calls = self.batch_entry_calls.saturating_add(1);
        let tree = tree.lock().unwrap_or_else(|err| err.into_inner());
        let found = tree.dir_entry(&parent, &name);
        let exists = found.is_some();
        let modified = found.and_then(|entry| entry.modified);
        drop(tree);
        file.dest_modified = modified;
        if let Some(snap) = self.dir_snapshot.as_mut() {
            if exists {
                snap.modified.insert(name, modified);
            } else {
                snap.modified.remove(&name);
            }
        }
    }

    fn request_upload_stat(&mut self, file: &PendingFile) {
        let Some(info) = self.active_connection.clone() else {
            self.reject("Not connected");
            return;
        };
        let parent = session::parent_remote(&file.remote_path);
        self.stat_token = self.stat_token.wrapping_add(1);
        self.awaiting_list = true;
        self.engine
            .list_remote(self.generation, self.stat_token, info, parent);
        self.status = "busy: preparing transfers".to_string();
    }

    fn apply_dest_stat(&mut self, stat: xfer::DestStat) -> bool {
        let Some(mut file) = self.pending_scan.front().cloned() else {
            return true;
        };
        self.listed_names = stat.names;
        file.dest_modified = stat.modified;
        if let Some(front) = self.pending_scan.front_mut() {
            front.dest_modified = stat.modified;
        }
        let newer = xfer::dest_is_newer(file.source_modified, stat.modified);
        match xfer::resolve_conflict(stat.exists, newer, self.batch_policy) {
            DrainStep::Enqueue => {
                self.pending_scan.pop_front();
                self.enqueue_resolved(file)
            }
            DrainStep::Skip => {
                self.list_is_fresh = false;
                self.pending_scan.pop_front();
                self.batch_skipped.push(file.remote_path);
                true
            }
            DrainStep::Prompt => {
                self.list_is_fresh = false;
                self.overwrite = Some(file);
                self.status = "Destination exists".to_string();
                false
            }
            DrainStep::RenameAuto => {
                self.pending_scan.pop_front();
                self.auto_rename(&mut file);
                self.enqueue_resolved(file)
            }
        }
    }

    fn auto_rename(&self, file: &mut PendingFile) {
        let current = match file.direction {
            TransferDirection::Upload => xfer::base_name(&file.remote_path),
            TransferDirection::Download => xfer::base_name(&file.local_path),
        };
        let mut names = self.listed_names.clone();
        names.extend(self.queued_basenames(file.direction, false));
        let renamed =
            xfer::uniquify_filename(current, |name| names.iter().any(|taken| taken == name));
        match file.direction {
            TransferDirection::Upload => {
                file.remote_path = xfer::replace_base(&file.remote_path, &renamed);
            }
            TransferDirection::Download => {
                file.local_path = xfer::replace_base(&file.local_path, &renamed);
            }
        }
    }

    fn queued_basenames(&self, direction: TransferDirection, skip_front: bool) -> Vec<String> {
        let mut names = Vec::new();
        for (index, file) in self.pending_scan.iter().enumerate() {
            if (skip_front && index == 0) || file.direction != direction {
                continue;
            }
            let path = match direction {
                TransferDirection::Upload => file.remote_path.as_str(),
                TransferDirection::Download => file.local_path.as_str(),
            };
            names.push(xfer::base_name(path).to_string());
        }
        for job in self.queue.pending.iter().chain(self.queue.active.iter()) {
            if job.direction != direction {
                continue;
            }
            let path = match direction {
                TransferDirection::Upload => job.remote_path.as_str(),
                TransferDirection::Download => job.local_path.as_str(),
            };
            names.push(xfer::base_name(path).to_string());
        }
        names
    }

    fn name_in_use(&self, name: &str, direction: TransferDirection) -> bool {
        let mut live = self.listed_names.clone();
        if direction == TransferDirection::Download
            && let Some(file) = self.pending_scan.front()
        {
            let parent = Path::new(&file.local_path)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.local_cwd.clone());
            if parent.join(name).exists() {
                live.push(name.to_string());
            }
        }
        let queued = self.queued_basenames(direction, true);
        destination_name_taken(name, &live, &queued)
    }

    fn enqueue_resolved(&mut self, mut file: PendingFile) -> bool {
        if self.cached_dest_exists(&file) {
            match file.direction {
                TransferDirection::Download => self.restat_local_file(&mut file),
                TransferDirection::Upload if self.engine.fake().is_some() => {
                    self.restat_fake_upload(&mut file);
                }
                TransferDirection::Upload if self.list_is_fresh => {}
                TransferDirection::Upload => {
                    self.pending_scan.push_front(file);
                    self.request_upload_stat_from_front();
                    return false;
                }
            }
        }
        self.list_is_fresh = false;
        file.checked = true;
        self.enqueue_file(file);
        true
    }

    fn request_upload_stat_from_front(&mut self) {
        let Some(file) = self.pending_scan.front().cloned() else {
            return;
        };
        self.request_upload_stat(&file);
    }

    fn enqueue_file(&mut self, file: PendingFile) {
        if !file.checked {
            return;
        }
        let mut job = TransferJob::new(file.local_path, file.remote_path, file.direction);
        job.size_bytes = file.size_bytes;
        job.delete_source = file.delete_source;
        if let Some(info) = self.active_connection.as_ref() {
            job.stamp_site(info);
        }
        self.queue.enqueue(job);
        self.status = format!("Queue: {} pending", self.queue.pending.len());
    }

    fn finish_batch_if_idle(&mut self) {
        if self.pending_scan.is_empty()
            && self.walk_queue.is_empty()
            && self.overwrite.is_none()
            && !self.awaiting_list
            && !self.local_walk_pending
        {
            self.batch_policy = self.session_overwrite;
            self.publish_batch_report();
        }
    }

    fn record_failed(&mut self, path: &str, error: &str) {
        self.batch_failed.push(format!("{path} ({error})"));
    }

    fn publish_batch_report(&mut self) {
        if self.batch_skipped.is_empty() && self.batch_failed.is_empty() {
            return;
        }
        let mut parts = Vec::new();
        if !self.batch_skipped.is_empty() {
            parts.push(format!("Skipped {}", self.batch_skipped.join(", ")));
        }
        if !self.batch_failed.is_empty() {
            parts.push(format!("Failed {}", self.batch_failed.join(", ")));
        }
        let sentence = session::redact(&parts.join(". "), self.password_secret());
        self.batch_skipped.clear();
        self.batch_failed.clear();
        self.status = sentence.clone();
        self.push_toast(sentence.clone());
        if self.active_jobs > 0 || !self.queue.pending.is_empty() || !self.queue.active.is_empty() {
            self.batch_report = Some(sentence);
        }
    }

    fn restore_batch_report(&mut self) {
        if self.active_jobs != 0
            || !self.queue.pending.is_empty()
            || !self.queue.active.is_empty()
            || !self.pending_scan.is_empty()
            || !self.walk_queue.is_empty()
            || self.overwrite.is_some()
            || self.awaiting_list
            || self.local_walk_pending
        {
            return;
        }
        let Some(report) = self.batch_report.take() else {
            return;
        };
        self.status = report.clone();
        if matches!(self.inflight, Some(InFlight::List { .. })) {
            self.list_ok_status = Some(report);
        }
    }

    fn clear_batch_report(&mut self) {
        self.batch_skipped.clear();
        self.batch_failed.clear();
        self.batch_report = None;
    }

    fn overwrite_key(&mut self, key: &str) {
        match key {
            "s" => self.resolve_overwrite(DrainStep::Skip, false),
            "o" => self.resolve_overwrite(DrainStep::Enqueue, false),
            "a" => {
                self.batch_policy = OverwritePolicy::OverwriteAll;
                self.resolve_overwrite(DrainStep::Enqueue, true);
            }
            "n" => {
                self.batch_policy = OverwritePolicy::SkipAll;
                self.resolve_overwrite(DrainStep::Skip, true);
            }
            "shift-a" => {
                self.batch_policy = OverwritePolicy::OverwriteNewer;
                self.resolve_overwrite(DrainStep::Enqueue, true);
            }
            "shift-n" => {
                self.batch_policy = OverwritePolicy::SkipNewer;
                self.resolve_overwrite(DrainStep::Skip, true);
            }
            "t" => {
                self.batch_policy = OverwritePolicy::RenameNewer;
                self.resolve_overwrite(DrainStep::RenameAuto, true);
            }
            "r" => self.open_rename(),
            "escape" => {
                self.overwrite = None;
                self.pending_scan.clear();
                self.clear_batch_report();
                self.batch_policy = self.session_overwrite;
                self.status = "Transfer batch aborted".to_string();
                self.pump_workers();
            }
            _ => {}
        }
    }

    fn resolve_overwrite(&mut self, step: DrainStep, clear_prompt: bool) {
        if clear_prompt {
            self.overwrite = None;
        }
        let Some(mut file) = self.pending_scan.pop_front() else {
            self.overwrite = None;
            self.drain_scan();
            return;
        };
        self.overwrite = None;
        let resume = match step {
            DrainStep::Enqueue => self.enqueue_resolved(file),
            DrainStep::Skip => {
                self.list_is_fresh = false;
                self.batch_skipped.push(file.remote_path);
                true
            }
            DrainStep::RenameAuto => {
                self.auto_rename(&mut file);
                self.enqueue_resolved(file)
            }
            DrainStep::Prompt => {
                self.list_is_fresh = false;
                self.pending_scan.push_front(file);
                false
            }
        };
        if resume {
            self.drain_scan();
        }
    }

    fn open_rename(&mut self) {
        let Some(file) = self.pending_scan.front() else {
            return;
        };
        let name = match file.direction {
            TransferDirection::Upload => xfer::base_name(&file.remote_path),
            TransferDirection::Download => xfer::base_name(&file.local_path),
        };
        self.rename_field = Some(TextField::from_str(name));
        self.overwrite = None;
    }

    fn rename_key(&mut self, key: &str) {
        match key {
            "escape" => {
                self.rename_field = None;
                if let Some(file) = self.pending_scan.front().cloned() {
                    self.overwrite = Some(file);
                }
            }
            "enter" => {
                let name = self
                    .rename_field
                    .as_ref()
                    .map(|field| field.value.trim().to_string())
                    .unwrap_or_default();
                if session::join_remote("/", &name).is_err() {
                    self.status = "path escapes directory".to_string();
                    return;
                }
                let Some(direction) = self.pending_scan.front().map(|file| file.direction) else {
                    self.rename_field = None;
                    return;
                };
                if self.name_in_use(&name, direction) {
                    self.status = format!("{name} is already in use. Choose another name.");
                    return;
                }
                self.rename_field = None;
                if let Some(file) = self.pending_scan.front_mut() {
                    match file.direction {
                        TransferDirection::Upload => {
                            file.remote_path = xfer::replace_base(&file.remote_path, &name);
                        }
                        TransferDirection::Download => {
                            file.local_path = xfer::replace_base(&file.local_path, &name);
                        }
                    }
                }
                self.drain_scan();
            }
            "backspace" => {
                if let Some(field) = self.rename_field.as_mut() {
                    field.backspace();
                }
            }
            _ => {
                if let Some(ch) = typed_char(key)
                    && let Some(field) = self.rename_field.as_mut()
                {
                    field.insert_char(ch);
                }
            }
        }
    }

    fn pump_workers(&mut self) {
        if self.connected {
            let refused = self
                .queue
                .refuse_other_sites(self.active_connection.as_ref());
            if !refused.is_empty() && self.queue.pending.is_empty() {
                self.status = retry_status(0, &refused);
            }
        }
        let max = self.session_workers.max(1);
        let info = self.active_connection.clone();
        while xfer::should_spawn(
            self.connected,
            self.cancel_all,
            self.active_jobs,
            max,
            self.queue.pending.len(),
        ) {
            let Some(info) = info.clone() else {
                break;
            };
            let Some(job) = self.queue.start_next() else {
                break;
            };
            let cancel = Arc::new(AtomicBool::new(false));
            self.cancels.insert(job.id, Arc::clone(&cancel));
            self.active_jobs = self.active_jobs.saturating_add(1);
            let direction = match job.direction {
                TransferDirection::Upload => "upload",
                TransferDirection::Download => "download",
            };
            self.status = format!("Processing {direction}: {}", job.remote_path);
            self.engine.run(self.generation, job, info, cancel, max);
        }
        self.sync_transfer_flag();
        self.restore_queue_focus();
    }

    fn apply_xfer(&mut self, event: XferEvent) {
        match event {
            XferEvent::Progress {
                generation,
                id,
                transferred,
                size,
            } => {
                if generation != self.generation {
                    return;
                }
                self.queue.update_active_progress(id, transferred, size);
            }
            XferEvent::Finished {
                generation,
                mut job,
                error,
                cancelled,
            } => {
                if generation != self.generation {
                    return;
                }
                self.cancels.remove(&job.id);
                self.active_jobs = self.active_jobs.saturating_sub(1);
                let completed_ok =
                    error.is_none() && !cancelled && !self.cancel_all && !job.edit_after;
                if error.as_deref().is_some_and(is_source_retained) {
                    job.source_retained = true;
                    job.last_error = Some(COPIED_SOURCE_RETAINED.to_string());
                    self.queue.mark_failed(job);
                    self.status = COPIED_SOURCE_RETAINED.to_string();
                    self.push_toast(self.status.clone());
                    self.reload_local(Reselect::KeepName);
                    self.sync_transfer_flag();
                    self.restore_queue_focus();
                    self.resume_edit_recheck();
                    return;
                }
                if cancelled || self.cancel_all {
                    job.last_error = Some("Cancelled by user".to_string());
                    self.queue.mark_cancelled(job);
                    self.status = "Cancelled by user".to_string();
                    self.push_toast(self.status.clone());
                } else if let Some(err) = error {
                    let message =
                        session::redact(&format!("Transfer failed: {err}"), self.password_secret());
                    job.last_error = Some(message.clone());
                    self.queue.mark_failed(job);
                    self.status = message.clone();
                    self.push_toast(message);
                } else {
                    let edit_download =
                        job.edit_after && job.direction == TransferDirection::Download;
                    let edit_upload = self.edit.as_ref().is_some_and(|edit| {
                        edit.phase == EditPhase::Uploading
                            && job.direction == TransferDirection::Upload
                            && edit.local_path == Path::new(&job.local_path)
                    });
                    let direction = job.direction;
                    let local_path = job.local_path.clone();
                    self.queue.mark_completed(job);
                    if edit_download {
                        self.after_edit_download();
                    } else {
                        if edit_upload {
                            let _ = std::fs::remove_file(local_path);
                            self.edit = None;
                        }
                        let name = match direction {
                            TransferDirection::Upload => "upload",
                            TransferDirection::Download => "download",
                        };
                        self.status = format!("{name} complete");
                        self.push_toast(self.status.clone());
                        self.reload_local(Reselect::KeepName);
                        if self.connected && self.inflight.is_none() {
                            let path = self.remote_cwd.clone();
                            self.commit_remote_cwd = false;
                            self.remote_reselect = Reselect::KeepName;
                            self.busy_reason = Some("busy: listing remote".to_string());
                            self.inflight = Some(InFlight::List { path: path.clone() });
                            self.session.list(self.generation, path);
                        }
                    }
                }
                self.resume_edit_recheck();
                self.pump_workers();
                self.restore_queue_focus();
                if completed_ok {
                    self.restore_batch_report();
                }
            }
            XferEvent::Listed {
                generation,
                token,
                entries,
                error,
            } => {
                if generation != self.generation || token != self.stat_token {
                    return;
                }
                self.awaiting_list = false;
                if let Some(err) = error {
                    let walking = self.walk_list;
                    self.walk_list = false;
                    if walking {
                        let path = self
                            .walk_queue
                            .front()
                            .map(|root| root.remote_path.clone())
                            .unwrap_or_default();
                        self.record_failed(&path, &err);
                        self.walk_queue.pop_front();
                    } else {
                        self.pending_scan.pop_front();
                        let message = session::redact(
                            &format!("Remote list failed: {err}"),
                            self.password_secret(),
                        );
                        self.status = message.clone();
                        self.push_toast(message);
                    }
                    if walking
                        && self.walk_queue.front().is_some()
                        && let Some(info) = self.active_connection.clone()
                    {
                        self.list_walk_front(info);
                        return;
                    }
                    self.drain_scan();
                    return;
                }
                if self.walk_list {
                    self.walk_list = false;
                    self.fold_live_listing(entries);
                    return;
                }
                let Some(file) = self.pending_scan.front() else {
                    return;
                };
                let name = xfer::base_name(&file.remote_path).to_string();
                let parent = session::parent_remote(&file.remote_path);
                self.store_remote_rows(&parent, &entries);
                self.list_is_fresh = true;
                let stat = self
                    .dir_snapshot
                    .as_ref()
                    .map(|snap| xfer::dest_from_snapshot(snap, &name))
                    .unwrap_or(xfer::DestStat {
                        exists: false,
                        modified: None,
                        names: Vec::new(),
                    });
                if self.apply_dest_stat(stat) {
                    self.drain_scan();
                }
            }
        }
    }

    fn fold_live_listing(&mut self, entries: Vec<FileEntry>) {
        let Some(root) = self.walk_queue.pop_front() else {
            self.drain_scan();
            return;
        };
        let local_root = PathBuf::from(&root.local_root);
        let remote_root = root.remote_path.clone();
        for entry in entries {
            if is_dot_or_dotdot(&entry.name) {
                continue;
            }
            let remote_path = match session::join_remote(&remote_root, &entry.name) {
                Ok(path) => path,
                Err(err) => {
                    self.record_failed(&entry.name, &err.to_string());
                    continue;
                }
            };
            let local_path = match xfer::safe_local_child(&local_root, &entry.name) {
                Ok(path) => path,
                Err(err) => {
                    self.record_failed(&remote_path, &err.to_string());
                    continue;
                }
            };
            if entry.is_dir() {
                self.walk_queue.push_back(WalkRoot {
                    remote_path,
                    local_root: local_path.display().to_string(),
                    delete_source: root.delete_source,
                });
            } else {
                self.pending_scan.push_back(PendingFile {
                    local_path: local_path.to_string_lossy().into_owned(),
                    remote_path,
                    direction: TransferDirection::Download,
                    size_bytes: Some(entry.size),
                    source_modified: entry.modified,
                    dest_modified: None,
                    delete_source: root.delete_source,
                    checked: false,
                });
            }
        }
        if self.walk_queue.front().is_some()
            && let Some(info) = self.active_connection.clone()
        {
            self.list_walk_front(info);
            return;
        }
        self.drain_scan();
    }

    fn queue_rows(&self) -> Vec<TransferJob> {
        let mut rows = Vec::new();
        rows.extend(self.queue.active.iter().cloned());
        rows.extend(self.queue.pending.iter().cloned());
        rows.extend(self.queue.failed.iter().cloned());
        rows
    }

    fn queue_key(&mut self, key: &str) {
        let len = self.queue_rows().len();
        match key {
            "up" | "k" if key != "k" || self.gui.vim_keys => {
                self.queue_index = self.queue_index.saturating_sub(1);
                self.remember_queue_focus();
                self.reveal(PointerList::Queue);
            }
            "down" | "j" if key != "j" || self.gui.vim_keys => {
                if len > 0 {
                    self.queue_index = (self.queue_index + 1).min(len - 1);
                }
                self.remember_queue_focus();
                self.reveal(PointerList::Queue);
            }
            "home" => {
                self.queue_index = 0;
                self.remember_queue_focus();
                self.reveal(PointerList::Queue);
            }
            "end" => {
                self.queue_index = len.saturating_sub(1);
                self.remember_queue_focus();
                self.reveal(PointerList::Queue);
            }
            "pageup" | "page-up" => {
                self.queue_index = self.queue_index.saturating_sub(LOCAL_PAGE);
                self.remember_queue_focus();
                self.reveal(PointerList::Queue);
            }
            "pagedown" | "page-down" => {
                if len > 0 {
                    self.queue_index = (self.queue_index + LOCAL_PAGE).min(len - 1);
                }
                self.remember_queue_focus();
                self.reveal(PointerList::Queue);
            }
            "x" | "delete" => self.cancel_highlighted(),
            "shift-a" => self.retry_picked(RetryPick::All),
            _ => {}
        }
    }

    fn cancel_highlighted(&mut self) {
        let Some(job) = self.queue_rows().get(self.queue_index).cloned() else {
            return;
        };
        match job.status {
            TransferStatus::Pending => {
                self.queue.remove_pending(job.id);
            }
            TransferStatus::Failed => {
                self.queue.dismiss_failed(job.id);
            }
            TransferStatus::Active => {
                if let Some(flag) = self.cancels.get(&job.id) {
                    flag.store(true, Ordering::Relaxed);
                    self.status = "Cancel requested for highlighted transfer".to_string();
                }
            }
            _ => {}
        }
        self.restore_queue_focus();
    }

    fn clear_pending(&mut self) {
        let count = self.queue.clear_pending();
        self.status = format!("Cleared {count} pending");
        self.sync_transfer_flag();
        self.restore_queue_focus();
    }

    fn retry_failed_jobs(&mut self) {
        let pick = if self.pane == Pane::Queue {
            match self
                .queue_rows()
                .get(self.queue_index)
                .filter(|job| job.status == TransferStatus::Failed)
                .map(|job| job.id)
            {
                Some(id) => RetryPick::One(id),
                None => RetryPick::Last,
            }
        } else {
            RetryPick::Last
        };
        self.retry_picked(pick);
    }

    fn retry_picked(&mut self, pick: RetryPick) {
        let active = self.active_connection.clone();
        let plan = self.queue.plan_retry(pick, active.as_ref());
        let cleaning = !plan.cleanup.is_empty();
        if cleaning {
            self.settle_cleanups(plan.cleanup);
        }
        if plan.recheck.is_empty() {
            if !cleaning {
                if plan.cleanup_blocked.is_empty() {
                    self.status = retry_status(0, &plan.refused);
                } else {
                    self.status = format!(
                        "{COPIED_SOURCE_RETAINED}. {}.",
                        reconnect_offer(&plan.cleanup_blocked)
                    );
                }
            }
            self.restore_queue_focus();
            return;
        }
        self.cancel_all = false;
        let count = plan.recheck.len();
        let refused = plan.refused.clone();
        for job in plan.recheck {
            self.pending_scan.push_back(PendingFile::from_job(&job));
        }
        self.status = retry_status(count, &refused);
        self.drain_scan();
        self.restore_queue_focus();
    }

    /// Delete a retained move source. Does not enqueue the transfer again.
    fn settle_cleanups(&mut self, jobs: Vec<TransferJob>) {
        for job in jobs {
            match job.direction {
                TransferDirection::Upload => {
                    match delete_local_source(Path::new(&job.local_path)) {
                        SourceDelete::Removed => {
                            if let Some(mut existing) = self.queue.dismiss_failed(job.id) {
                                existing.source_retained = false;
                                existing.last_error = None;
                                self.queue.mark_completed(existing);
                            }
                            self.status = "Source removed".to_string();
                            self.push_toast(self.status.clone());
                        }
                        SourceDelete::Retained => {
                            if let Some(existing) =
                                self.queue.failed.iter_mut().find(|item| item.id == job.id)
                            {
                                existing.source_retained = true;
                                existing.last_error = Some(COPIED_SOURCE_RETAINED.to_string());
                            }
                            self.status = COPIED_SOURCE_RETAINED.to_string();
                            self.push_toast(self.status.clone());
                        }
                    }
                }
                TransferDirection::Download => {
                    if self.pending_delete.is_empty() && self.cleanup_waiting.is_none() {
                        let name = job
                            .remote_path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&job.remote_path)
                            .to_string();
                        let path = job.remote_path.clone();
                        self.cleanup_waiting = Some(job);
                        self.dispatch_delete(PendingDelete {
                            name,
                            path,
                            is_dir: false,
                        });
                    } else {
                        self.status = COPIED_SOURCE_RETAINED.to_string();
                    }
                }
            }
        }
    }

    fn cancel_transfers(&mut self) {
        self.cancel_all = true;
        for flag in self.cancels.values() {
            flag.store(true, Ordering::Relaxed);
        }
        self.walk_list = false;
        self.overwrite = None;
        self.rename_field = None;
        self.awaiting_list = false;
        self.stat_token = self.stat_token.wrapping_add(1);
        self.walk_cancel.store(true, Ordering::Relaxed);
        self.local_walk_gen = self.local_walk_gen.wrapping_add(1);
        self.local_walk_pending = false;
        self.dir_snapshot = None;
        self.list_is_fresh = false;
        self.status = "Cancel requested for active transfers".to_string();
        self.sync_transfer_flag();
    }

    fn stop_transfers(&mut self) {
        self.cancel_transfers();
        self.pending_scan.clear();
        self.walk_queue.clear();
        self.clear_batch_report();
        self.walk_list = false;
        self.queue.clear_pending();
        for job in std::mem::take(&mut self.queue.active) {
            self.queue.mark_cancelled(job);
        }
        self.active_jobs = 0;
        self.sync_transfer_flag();
    }

    fn sync_transfer_flag(&mut self) {
        self.transfer_active = self.active_jobs > 0 || !self.queue.active.is_empty();
    }

    fn work_counts(&self) -> (usize, usize, usize) {
        let pending = self.queue.pending.len();
        let mut active = self.queue.active.len().max(self.active_jobs);
        if self.transfer_active && active == 0 {
            active = 1;
        }
        let scanning =
            self.pending_scan.len() + self.walk_queue.len() + usize::from(self.local_walk_pending);
        (pending, scanning, active)
    }

    fn has_work(&self) -> bool {
        let (pending, scanning, active) = self.work_counts();
        pending > 0 || scanning > 0 || active > 0
    }

    fn ask_leave(&mut self, verb: &str) {
        let (pending, scanning, active) = self.work_counts();
        self.leave_question = work_question(pending, scanning, active, verb);
        self.status = self.leave_question.clone();
    }

    fn remember_queue_focus(&mut self) {
        self.queue_focus_id = self.queue_rows().get(self.queue_index).map(|job| job.id);
    }

    fn restore_queue_focus(&mut self) {
        let rows = self.queue_rows();
        if let Some(id) = self.queue_focus_id
            && let Some(index) = rows.iter().position(|job| job.id == id)
        {
            self.queue_index = index;
            return;
        }
        let len = rows.len();
        if len == 0 {
            self.queue_index = 0;
        } else if self.queue_index >= len {
            self.queue_index = len - 1;
        }
    }

    fn queue_row_text(&self, job: &TransferJob) -> String {
        let (source, dest) = transfer_arrow(job);
        let speed_eta = match self.queue.speed_and_eta(job.id) {
            Some((speed, Some(eta))) if speed > 0.0 && job.size_bytes.is_some() => {
                format!("{speed:.0} B/s ETA {}s", eta.as_secs())
            }
            _ => "ETA --:--".to_string(),
        };
        queue_job_text(job, &source, &dest, &speed_eta)
    }

    fn filter_bar_text(&self) -> String {
        if !self.filter_open && self.filter_pattern.is_empty() {
            return String::new();
        }
        let caret = if self.filter_open { Some('_') } else { None };
        let matches = if self.pane == Pane::Remote {
            self.remote_rows().len()
        } else {
            self.visible_entries().len()
        };
        filter_indicator(&self.filter_pattern, caret, matches)
    }

    fn request_quit(&mut self) {
        if self.has_work() {
            self.ask_leave("Quit");
            self.confirm_quit = true;
        } else {
            self.quit = true;
        }
    }

    pub fn window_should_close(&mut self) -> bool {
        if self.quit {
            return true;
        }
        self.request_quit();
        self.quit
    }

    fn footer_text(&self) -> String {
        if self.settings_open || self.confirm_quit || self.confirm_disconnect {
            "F1: Settings  Esc: Close  Ctrl+Q: Quit".to_string()
        } else {
            "F1: Settings  Ctrl+Q: Quit".to_string()
        }
    }

    fn editing_hex(&self) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|editor| editor.editing_hex)
    }

    fn body_text_focused(&self) -> bool {
        matches!(
            self.pane,
            Pane::Name
                | Pane::Host
                | Pane::Port
                | Pane::User
                | Pane::Password
                | Pane::Key
                | Pane::Path
        )
    }

    fn settings_text_focused(&self) -> bool {
        self.settings_open
            && self.page == Page::Session
            && self.session_field.is_text()
            && self.query.is_empty()
            && !self.query_on
    }

    fn text_field_mut(&mut self) -> Option<&mut TextField> {
        if self.settings_open {
            if self.query_on {
                return None;
            }
            return match self.session_field {
                SettingsField::Editor => Some(&mut self.session_editor),
                SettingsField::LastLocalCwd => Some(&mut self.session_last_local),
                _ => None,
            };
        }
        match self.pane {
            Pane::Name => Some(&mut self.name),
            Pane::Host => Some(&mut self.host),
            Pane::Port => Some(&mut self.port),
            Pane::User => Some(&mut self.user),
            Pane::Password => Some(&mut self.password),
            Pane::Key => Some(&mut self.private_key),
            Pane::Path => Some(&mut self.path),
            _ => None,
        }
    }

    pub fn handle_key(&mut self, key: &str, cx: &mut Context<Self>) {
        self.poll_jobs();
        let key = key.to_ascii_lowercase();
        if key == "ctrl-v" {
            let text = self.test_clipboard.clone();
            if !text.is_empty() {
                self.paste_text(&text);
            }
            return;
        }
        if self.confirm_quit || self.confirm_disconnect {
            match key.as_str() {
                "enter" | "y" => {
                    let disconnect = self.confirm_disconnect;
                    self.confirm_quit = false;
                    self.confirm_disconnect = false;
                    if disconnect {
                        self.disconnect_session();
                    } else {
                        self.stop_transfers();
                        self.quit = true;
                    }
                }
                "escape" | "n" => {
                    self.confirm_quit = false;
                    self.confirm_disconnect = false;
                }
                _ => {}
            }
            return;
        }
        if self.confirm_delete.is_some() {
            match key.as_str() {
                "enter" | "y" => self.delete_confirmed_bookmark(),
                "escape" | "n" => self.confirm_delete = None,
                _ => {}
            }
            return;
        }
        if let Some(info) = self.confirm_replace.clone() {
            match key.as_str() {
                "enter" | "y" => {
                    self.confirm_replace = None;
                    self.begin_connect(info, cx);
                }
                "escape" | "n" => {
                    self.confirm_replace = None;
                    self.status = "Replacement cancelled".to_string();
                }
                _ => {}
            }
            return;
        }
        if key == "ctrl-c" {
            if self.copy_focused_field(cx) {
                return;
            }
            if self.cancel_is_blocked() {
                return;
            }
            self.cancel_transfers();
            return;
        }
        if self.file_prompt.is_some() {
            self.file_prompt_key(&key);
            return;
        }
        if key == "ctrl-q" {
            self.request_quit();
            return;
        }
        if self.overwrite.is_some() {
            self.overwrite_key(&key);
            return;
        }
        if self.rename_field.is_some() {
            self.rename_key(&key);
            return;
        }
        if key == "ctrl-k" {
            self.report_keyring();
            return;
        }
        if key == "q" && !self.settings_open && !self.body_text_focused() {
            return;
        }
        if self.settings_open {
            self.settings_key(&key, cx);
            return;
        }
        if is_settings_toggle(&key) {
            self.open_settings(Page::Themes);
            return;
        }
        if key == "f3" {
            self.open_settings(Page::Session);
            return;
        }
        if self.key_picker.is_some() {
            self.key_picker_key(&key);
            return;
        }
        if key == "ctrl-p" && self.pane == Pane::Key {
            self.open_key_picker();
            return;
        }
        self.body_key(&key, cx);
        if self.header_busy() {
            self.arm_busy(cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if is_paste(event) {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.paste_text(&text);
            }
            cx.notify();
            return;
        }
        self.handle_key(&chord(event), cx);
        cx.notify();
    }

    fn copy_focused_field(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.focused_copy_text() else {
            return false;
        };
        self.test_clipboard = text.clone();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    fn focused_copy_text(&self) -> Option<String> {
        if let Some(field) = self.file_prompt_field() {
            return Some(copied_value(field));
        }
        if let Some(field) = self.rename_field.as_ref() {
            return Some(copied_value(field));
        }
        if self.settings_open && self.settings_text_focused() {
            let field = match self.session_field {
                SettingsField::Editor => &self.session_editor,
                SettingsField::LastLocalCwd => &self.session_last_local,
                _ => return None,
            };
            return Some(copied_value(field));
        }
        if self.filter_open {
            return Some(self.filter_pattern.clone());
        }
        if self.query_on {
            return Some(self.query.clone());
        }
        if self.body_text_focused() {
            let slot = field_slot_for(self.pane)?;
            return self.field_slot(slot).map(copied_value);
        }
        None
    }

    fn cancel_is_blocked(&self) -> bool {
        (self.settings_open && self.page == Page::Help)
            || self.host_key.is_some()
            || self.overwrite.is_some()
            || self.rename_field.is_some()
            || self.file_prompt.is_some()
    }

    fn paste_text(&mut self, text: &str) {
        if let Some(field) = self.file_prompt_field_mut() {
            for ch in text.chars() {
                if ch != '\n' && ch != '\r' {
                    field.insert_char(ch);
                }
            }
            return;
        }
        if self.editing_hex() {
            if let Some(editor) = self.editor.as_mut() {
                for ch in text.chars() {
                    if ch.is_ascii_hexdigit() || ch == '#' {
                        let _ = editor.handle(EditorKey::Char(ch), false);
                    }
                }
            }
            return;
        }
        if self.query_on {
            self.query.push_str(&text.replace(['\n', '\r'], ""));
            return;
        }
        let Some(field) = self.text_field_mut() else {
            return;
        };
        for ch in text.chars() {
            if ch == '\n' || ch == '\r' {
                continue;
            }
            field.insert_char(ch);
        }
    }

    fn body_key(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.host_key.is_some() {
            self.host_key_key(key, cx);
            return;
        }
        if key == "tab" {
            self.pane = self.pane.cycle(1);
            return;
        }
        if key == "shift-tab" {
            self.pane = self.pane.cycle(-1);
            return;
        }
        if !self.body_text_focused() && !self.filter_open {
            match key {
                "1" => {
                    self.pane = Pane::Local;
                    return;
                }
                "2" => {
                    self.pane = Pane::Remote;
                    return;
                }
                "3" => {
                    self.pane = Pane::Queue;
                    return;
                }
                "u" => {
                    self.queue_upload();
                    return;
                }
                "d" if self.pane != Pane::Bookmarks => {
                    self.queue_download();
                    return;
                }
                "shift-m" => {
                    self.queue_move();
                    return;
                }
                "shift-x" => {
                    self.clear_pending();
                    return;
                }
                "shift-r" => {
                    self.retry_failed_jobs();
                    return;
                }
                "c" => {
                    if self.pane == Pane::Bookmarks {
                        self.connect_bookmark(cx);
                    } else {
                        self.connect_or_disconnect(cx);
                    }
                    return;
                }
                "b" => {
                    self.cycle_bookmark();
                    return;
                }
                "shift-b" => {
                    self.save_bookmark();
                    return;
                }
                "shift-c" => {
                    self.show_compare = !self.show_compare;
                    if !self.show_compare {
                        self.differences_only = false;
                    }
                    self.clamp_list_selection();
                    return;
                }
                "shift-v" => {
                    self.differences_only = !self.differences_only;
                    if self.differences_only {
                        self.show_compare = true;
                    }
                    self.clamp_list_selection();
                    return;
                }
                "escape" => {
                    if self.show_compare {
                        self.show_compare = false;
                        self.differences_only = false;
                    } else {
                        self.clear_focused_marks();
                    }
                    return;
                }
                _ => {}
            }
        }
        if key == "escape" && self.filter_open {
            self.local_key(key);
            return;
        }
        match self.pane {
            Pane::Local => self.local_key(key),
            Pane::Remote => self.remote_key(key, cx),
            Pane::Bookmarks => self.bookmark_key(key),
            Pane::Queue => self.queue_key(key),
            Pane::Name
            | Pane::Host
            | Pane::Port
            | Pane::User
            | Pane::Password
            | Pane::Key
            | Pane::Path => self.form_key(key, cx),
            Pane::Protocol => self.protocol_key(key, cx),
        }
    }

    fn remote_key(&mut self, key: &str, cx: &mut Context<Self>) {
        let vim = self.gui.vim_keys;
        match key {
            "up" | "k" if key != "k" || vim => self.move_remote(-1),
            "down" | "j" if key != "j" || vim => self.move_remote(1),
            "enter" => self.enter_remote(cx),
            "backspace" | "h" if key != "h" || vim => self.parent_remote(cx),
            "r" => self.refresh_remote(cx),
            "ctrl-a" => self.mark_remote_visible(),
            "home" | "g" if key != "g" || vim => self.jump_remote(0),
            "end" | "shift-g" if key != "shift-g" || vim => {
                let last = self.remote_rows().len().saturating_sub(1);
                self.jump_remote(last);
            }
            "pageup" | "page-up" => {
                self.jump_remote(self.remote_index.saturating_sub(LOCAL_PAGE));
            }
            "pagedown" | "page-down" => {
                let last = self.remote_rows().len().saturating_sub(1);
                self.jump_remote((self.remote_index + LOCAL_PAGE).min(last));
            }
            "space" => self.toggle_remote_mark(),
            "n" | "ctrl-n" => self.open_create(),
            "e" | "ctrl-alt-e" => self.open_item_rename(),
            "shift-e" => self.start_remote_edit(),
            "p" => self.open_chmod(),
            "delete" | "ctrl-delete" => self.open_remote_delete(),
            _ => {}
        }
    }

    fn local_key(&mut self, key: &str) {
        if key == "/" {
            self.toggle_filter();
            return;
        }
        if self.filter_open {
            self.filter_key(key);
            return;
        }
        let vim = self.gui.vim_keys;
        match key {
            "ctrl-a" => self.mark_all_visible(),
            "." => self.toggle_hide(),
            "s" => self.cycle_sort(),
            "shift-s" => self.toggle_sort_dir(),
            "r" => {
                if let Some(NavRetry::Local(path)) = self.nav_retry.clone() {
                    self.goto_local(PathBuf::from(path));
                } else {
                    self.reload_local(Reselect::KeepName);
                }
            }
            "h" if vim => self.parent_local(),
            "l" if vim => self.enter_local(),
            "up" | "k" if key != "k" || vim => self.move_selection(-1),
            "down" | "j" if key != "j" || vim => self.move_selection(1),
            "shift-up" | "shift-k" => self.extend_mark(-1),
            "shift-down" | "shift-j" => self.extend_mark(1),
            "home" | "g" if key != "g" || vim => self.jump_local(0),
            "end" | "shift-g" if key != "shift-g" || vim => {
                let last = self.visible_entries().len().saturating_sub(1);
                self.jump_local(last);
            }
            "pageup" | "page-up" => {
                self.jump_local(self.local_index.saturating_sub(LOCAL_PAGE));
            }
            "pagedown" | "page-down" => {
                let last = self.visible_entries().len().saturating_sub(1);
                self.jump_local((self.local_index + LOCAL_PAGE).min(last));
            }
            "space" => self.toggle_mark(),
            "enter" => self.enter_local(),
            _ => {}
        }
    }

    fn filter_key(&mut self, key: &str) {
        let previous_remote = self
            .remote_rows()
            .get(self.remote_index)
            .map(|entry| entry.name.clone());
        match key {
            "escape" => self.toggle_filter(),
            "enter" => self.filter_open = false,
            "backspace" => {
                let previous = self.selected_name();
                self.filter_pattern.pop();
                self.reselect(previous);
                self.reselect_remote(previous_remote);
            }
            _ => {
                if let Some(ch) = filter_char(key) {
                    let previous = self.selected_name();
                    self.filter_pattern.push(ch);
                    self.reselect(previous);
                    self.reselect_remote(previous_remote);
                }
            }
        }
    }

    fn toggle_filter(&mut self) {
        let previous = self.selected_name();
        let previous_remote = self
            .remote_rows()
            .get(self.remote_index)
            .map(|entry| entry.name.clone());
        self.filter_open = !self.filter_open;
        if !self.filter_open {
            self.filter_pattern.clear();
        }
        self.reselect(previous);
        self.reselect_remote(previous_remote);
    }

    fn toggle_hide(&mut self) {
        let previous = self.selected_name();
        let previous_remote = self
            .remote_rows()
            .get(self.remote_index)
            .map(|entry| entry.name.clone());
        self.hide_dotfiles = !self.hide_dotfiles;
        self.reselect(previous);
        self.reselect_remote(previous_remote);
    }

    fn cycle_sort(&mut self) {
        let previous = self.selected_name();
        self.sort_key = self.sort_key.next();
        self.reselect(previous);
    }

    fn toggle_sort_dir(&mut self) {
        let previous = self.selected_name();
        self.sort_asc = !self.sort_asc;
        self.reselect(previous);
    }

    fn move_selection(&mut self, dir: i32) {
        let len = self.visible_entries().len();
        if len == 0 {
            return;
        }
        if dir < 0 {
            self.local_index = self.local_index.saturating_sub(1);
        } else {
            self.local_index = (self.local_index + 1).min(len - 1);
        }
        self.reveal(PointerList::Local);
    }

    fn jump_local(&mut self, index: usize) {
        let len = self.visible_entries().len();
        if len == 0 {
            self.local_index = 0;
            self.reveal(PointerList::Local);
            return;
        }
        self.local_index = index.min(len - 1);
        self.reveal(PointerList::Local);
    }

    fn toggle_mark(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if is_dot_or_dotdot(&entry.name) {
            return;
        }
        let path = entry.path_key();
        if !self.marks.remove(&path) {
            self.marks.insert(path);
        }
        self.mark_anchor = Some(self.local_index);
    }

    fn extend_mark(&mut self, dir: i32) {
        let len = self.visible_entries().len();
        if len == 0 {
            return;
        }
        let selected = self.local_index;
        if dir < 0 && selected == 0 {
            return;
        }
        if dir > 0 && selected + 1 >= len {
            return;
        }
        if self.mark_anchor.is_none() {
            self.mark_anchor = Some(selected);
        }
        self.local_index = if dir < 0 { selected - 1 } else { selected + 1 };
        let from = self.mark_anchor.unwrap_or(self.local_index);
        self.mark_range(from, self.local_index);
    }

    fn mark_range(&mut self, from: usize, to: usize) {
        let (lo, hi) = if from <= to { (from, to) } else { (to, from) };
        for (index, entry) in self.visible_entries().into_iter().enumerate() {
            if index >= lo && index <= hi && !is_dot_or_dotdot(&entry.name) {
                self.marks.insert(entry.path_key());
            }
        }
    }

    fn mark_all_visible(&mut self) {
        for entry in self.visible_entries() {
            if !is_dot_or_dotdot(&entry.name) {
                self.marks.insert(entry.path_key());
            }
        }
    }

    fn mark_remote_visible(&mut self) {
        for entry in self.remote_rows() {
            if let Some(key) = self.remote_mark_key(&entry) {
                self.remote_marks.insert(key);
            }
        }
    }

    fn jump_remote(&mut self, index: usize) {
        let len = self.remote_rows().len();
        if len == 0 {
            self.remote_index = 0;
            self.reveal(PointerList::Remote);
            return;
        }
        self.remote_index = index.min(len - 1);
        self.reveal(PointerList::Remote);
    }

    fn enter_local(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if entry.is_dir() {
            if entry.name != "." {
                self.goto_local(entry.path);
            }
            return;
        }
        self.queue_upload();
    }

    fn bookmark_key(&mut self, key: &str) {
        let len = self.sites.len();
        let vim = self.gui.vim_keys;
        match key {
            "up" | "k" if len > 0 && (key != "k" || vim) => {
                self.bookmark_index = self.bookmark_index.saturating_sub(1);
            }
            "down" | "j" if len > 0 && (key != "j" || vim) => {
                self.bookmark_index = (self.bookmark_index + 1).min(len - 1);
            }
            "enter" => self.fill_from_bookmark(),
            "e" => self.load_bookmark_into_form("bookmark-edit"),
            "d" => self.ask_delete_bookmark(),
            "shift-d" => self.set_default_bookmark(),
            "home" if len > 0 => self.bookmark_index = 0,
            "end" if len > 0 => self.bookmark_index = len - 1,
            "pageup" | "page-up" if len > 0 => {
                self.bookmark_index = self.bookmark_index.saturating_sub(LOCAL_PAGE);
            }
            "pagedown" | "page-down" if len > 0 => {
                self.bookmark_index = (self.bookmark_index + LOCAL_PAGE).min(len - 1);
            }
            _ => {}
        }
    }

    fn fill_from_bookmark(&mut self) {
        self.load_bookmark_into_form("bookmark-load");
    }

    fn load_bookmark_into_form(&mut self, context: &str) {
        let Some(site) = self.sites.get(self.bookmark_index).cloned() else {
            return;
        };
        let site = self.hydrate_password(site, context);
        let host = site.host.clone();
        self.apply_form(&site);
        self.status = "Loaded bookmark into quick connect".to_string();
        self.push_toast(format!("Bookmark {host}"));
    }

    fn hydrate_password(&mut self, mut info: ConnectionInfo, context: &str) -> ConnectionInfo {
        if info.password.is_some() {
            return info;
        }
        match self
            .vault
            .load(&info.name, &info.username, &info.host, info.port)
        {
            Ok(Some(secret)) => info.password = Some(secret),
            Ok(None) => {
                self.status = format!(
                    "No keyring password found ({context}) for {}@{}:{}",
                    info.username, info.host, info.port
                );
            }
            Err(err) => {
                let message = session::redact(
                    &format!(
                        "Keyring load failed ({context}) for {}@{}:{}: {err}",
                        info.username, info.host, info.port
                    ),
                    None,
                );
                self.status = message.clone();
                self.push_toast(message);
            }
        }
        info
    }

    fn save_bookmark(&mut self) {
        let mut info = self.form_connection();
        if info.name.is_empty()
            || info.host.is_empty()
            || info.username.is_empty()
            || info.port == 0
        {
            let message = "Cannot save bookmark: host/user/port required".to_string();
            self.status = message.clone();
            self.push_toast(message);
            return;
        }
        let secret_status = if let Some(password) = info.password.clone() {
            if let Err(err) =
                self.vault
                    .save(&info.name, &info.username, &info.host, info.port, &password)
            {
                let message =
                    session::redact(&format!("Save secret failed: {err}"), Some(&password));
                self.status = message.clone();
                self.push_toast(message);
                return;
            }
            let key =
                SecretStore::primary_key_for(&info.name, &info.username, &info.host, info.port);
            match self
                .vault
                .load(&info.name, &info.username, &info.host, info.port)
            {
                Ok(Some(_)) => format!("Password saved to keyring (verified key: {key})"),
                Ok(None) => {
                    let message = format!(
                        "Password save reported success, but verification lookup returned no entry (key: {key})"
                    );
                    self.push_toast(message.clone());
                    message
                }
                Err(err) => {
                    let message = session::redact(
                        &format!("Password save verification failed for key {key}: {err}"),
                        Some(&password),
                    );
                    self.push_toast(message.clone());
                    message
                }
            }
        } else {
            "No password provided (bookmark saved without keyring secret)".to_string()
        };
        info.password = None;
        let mut config = self.site_config();
        let (index, updated) = crate::bookmarks::upsert(&mut config, info);
        let verb = if updated {
            "Updated bookmark"
        } else {
            "Saved bookmark"
        };
        let _ = self.store_sites(
            config,
            index,
            format!("{verb} | {secret_status}"),
            "Save bookmark failed",
        );
    }

    fn cycle_bookmark(&mut self) {
        if self.sites.is_empty() {
            self.reject("No bookmarks saved");
            return;
        }
        self.bookmark_index = (self.bookmark_index + 1) % self.sites.len();
        let site = &self.sites[self.bookmark_index];
        self.status = format!("Bookmark: {} ({})", site.name, site.host);
    }

    fn connect_bookmark(&mut self, cx: &mut Context<Self>) {
        let Some(mut info) = self.sites.get(self.bookmark_index).cloned() else {
            self.reject("No bookmarks saved");
            return;
        };
        if info.password.is_none()
            && let Ok(Some(secret)) =
                self.vault
                    .load(&info.name, &info.username, &info.host, info.port)
        {
            info.password = Some(secret);
        }
        self.start_connect_info(info, cx);
    }

    fn ask_delete_bookmark(&mut self) {
        if self.sites.is_empty() {
            self.reject("No bookmarks to delete");
            return;
        }
        let Some(site) = self.sites.get(self.bookmark_index) else {
            return;
        };
        self.confirm_delete = Some(site.name.clone());
    }

    fn delete_confirmed_bookmark(&mut self) {
        let Some(name) = self.confirm_delete.take() else {
            return;
        };
        let mut config = self.site_config();
        let Some(removed) = crate::bookmarks::remove_named(&mut config, &name) else {
            self.status = format!("Bookmark not found: {name}");
            return;
        };
        let _ = self.vault.delete(
            &removed.name,
            &removed.username,
            &removed.host,
            removed.port,
        );
        let message = format!("Deleted bookmark: {}", removed.name);
        let _ = self.store_sites(config, 0, message, "Delete bookmark failed");
    }

    fn set_default_bookmark(&mut self) {
        if self.sites.is_empty() {
            self.reject("No bookmarks to set as default");
            return;
        }
        let mut config = self.site_config();
        if !crate::bookmarks::make_default(&mut config, self.bookmark_index) {
            self.status = "Invalid bookmark selection".to_string();
            return;
        }
        let _ = self.store_sites(
            config,
            0,
            "Default bookmark updated".to_string(),
            "Set default failed",
        );
    }

    fn report_keyring(&mut self) {
        match self.vault.health() {
            Ok(()) => {
                self.status = "Keyring backend detected: password persistence enabled".to_string();
            }
            Err(err) => {
                let message = format!(
                    "Keyring backend unavailable. Password persistence disabled. Details: {err}"
                );
                self.status = message.clone();
                self.push_toast(message);
            }
        }
    }

    fn open_key_picker(&mut self) {
        let cwd = crate::keys::start_dir(self.home.as_deref(), &self.private_key.value);
        self.load_key_picker(cwd, None);
    }

    fn load_key_picker(&mut self, cwd: PathBuf, prefer: Option<String>) {
        let prefer = prefer.or_else(|| crate::keys::prefer_name(&self.private_key.value, &cwd));
        let entries = match crate::keys::list_dir(&cwd) {
            Ok(entries) => entries,
            Err(_) => {
                self.status = match self.key_picker.as_ref() {
                    Some(picker) if picker.cwd != cwd => format!(
                        "Couldn't open {}. Still in {}.",
                        cwd.display(),
                        picker.cwd.display()
                    ),
                    Some(picker) => format!("Couldn't open {}.", picker.cwd.display()),
                    None => format!("Couldn't open {}.", cwd.display()),
                };
                return;
            }
        };
        let index = prefer
            .as_ref()
            .and_then(|name| entries.iter().position(|entry| entry.name == *name))
            .unwrap_or(0);
        self.key_picker = Some(KeyPicker {
            cwd,
            entries,
            index,
        });
    }

    fn key_picker_key(&mut self, key: &str) {
        let vim = self.gui.vim_keys;
        match key {
            "escape" => self.key_picker = None,
            "enter" => self.activate_key_picker(),
            "backspace" | "h" if key != "h" || vim => self.key_picker_parent(),
            "l" if vim => self.activate_key_picker(),
            "up" | "k" if key != "k" || vim => self.move_key_picker(-1),
            "down" | "j" if key != "j" || vim => self.move_key_picker(1),
            "home" => self.set_key_picker_index(0),
            "end" => {
                let last = self
                    .key_picker
                    .as_ref()
                    .map(|picker| picker.entries.len().saturating_sub(1))
                    .unwrap_or(0);
                self.set_key_picker_index(last);
            }
            "pageup" | "page-up" => self.move_key_picker(-(LOCAL_PAGE as i32)),
            "pagedown" | "page-down" => self.move_key_picker(LOCAL_PAGE as i32),
            _ => {}
        }
    }

    fn move_key_picker(&mut self, delta: i32) {
        let Some(picker) = self.key_picker.as_mut() else {
            return;
        };
        let last = picker.entries.len().saturating_sub(1);
        let next = if delta < 0 {
            picker.index.saturating_sub(delta.unsigned_abs() as usize)
        } else {
            picker.index.saturating_add(delta as usize).min(last)
        };
        picker.index = next.min(last);
    }

    fn set_key_picker_index(&mut self, index: usize) {
        let Some(picker) = self.key_picker.as_mut() else {
            return;
        };
        let last = picker.entries.len().saturating_sub(1);
        picker.index = index.min(last);
    }

    fn key_picker_parent(&mut self) {
        let Some(picker) = self.key_picker.as_ref() else {
            return;
        };
        let Some(parent) = picker.cwd.parent().map(|path| path.to_path_buf()) else {
            return;
        };
        if parent.as_os_str().is_empty() || parent == picker.cwd {
            return;
        }
        let came_from = picker
            .cwd
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        self.load_key_picker(parent, came_from);
    }

    fn activate_key_picker(&mut self) {
        let Some((cwd, entry)) = self.key_picker.as_ref().and_then(|picker| {
            picker
                .entries
                .get(picker.index)
                .cloned()
                .map(|entry| (picker.cwd.clone(), entry))
        }) else {
            return;
        };
        if entry.is_dir() {
            if entry.name == "." {
                self.load_key_picker(cwd, Some(".".to_string()));
                return;
            }
            if entry.name == ".." {
                self.key_picker_parent();
                return;
            }
            self.load_key_picker(PathBuf::from(&entry.path), None);
            return;
        }
        let warn = is_public_key_name(&entry.name);
        self.private_key = TextField::from_str(&entry.path);
        self.key_picker = None;
        if warn {
            self.push_toast(
                "This looks like a public key; SSH needs the private key (no .pub).".to_string(),
            );
        }
    }

    #[cfg(test)]
    pub fn stored_secret(&self) -> Option<String> {
        let info = self.form_connection();
        self.vault
            .load(&info.name, &info.username, &info.host, info.port)
            .ok()
            .flatten()
    }

    fn form_key(&mut self, key: &str, cx: &mut Context<Self>) {
        if key == "enter" {
            self.connect(cx);
            return;
        }
        let Some(field) = self.text_field_mut() else {
            return;
        };
        match key {
            "backspace" => field.backspace(),
            "delete" => field.delete(),
            "left" => field.move_cursor(-1, false),
            "right" => field.move_cursor(1, false),
            "home" => field.move_home(false),
            "end" => field.move_end(false),
            "up" => field.move_home(false),
            "down" => field.move_end(false),
            _ => {
                if let Some(ch) = typed_char(key) {
                    field.insert_char(ch);
                }
            }
        }
    }

    fn protocol_key(&mut self, key: &str, cx: &mut Context<Self>) {
        match key {
            "left" => self.cycle_protocol(-1),
            "right" | "space" => self.cycle_protocol(1),
            "enter" => self.connect(cx),
            _ => {}
        }
    }

    fn cycle_protocol(&mut self, dir: i32) {
        let current_default = default_port(self.protocol);
        self.protocol = if dir < 0 {
            match self.protocol {
                Protocol::Sftp => Protocol::Ftps,
                Protocol::Ftp => Protocol::Sftp,
                Protocol::Ftps => Protocol::Ftp,
            }
        } else {
            match self.protocol {
                Protocol::Sftp => Protocol::Ftp,
                Protocol::Ftp => Protocol::Ftps,
                Protocol::Ftps => Protocol::Sftp,
            }
        };
        if self.port.value.trim().parse::<u16>().ok() == Some(current_default)
            || self.port.value.trim().is_empty()
        {
            self.port = TextField::from_str(&default_port(self.protocol).to_string());
        }
    }

    fn open_settings(&mut self, page: Page) {
        if self.settings_open {
            if page == Page::Session {
                self.page = Page::Session;
                self.session_field = SettingsField::Editor;
                self.help_scroll = 0;
            }
            return;
        }
        self.theme_snapshot = Some(self.palette.clone());
        self.settings_open = true;
        self.page = page;
        self.query.clear();
        self.query_on = false;
        self.help_scroll = 0;
        self.hydrate_session();
        self.build_theme_ui();
    }

    fn hydrate_session(&mut self) {
        self.session_field = SettingsField::Editor;
        self.session_last_local = TextField::from_str(&self.local_cwd.display().to_string());
        self.session_hide_dotfiles = self.hide_dotfiles;
    }

    fn build_theme_ui(&mut self) {
        let picker = ThemePicker::new(self.palette.clone(), THEME_EXTRAS, self.omarchy.clone());
        if picker.lists_omarchy() {
            self.picker = Some(picker);
            self.editor = None;
            self.direct_editor = false;
        } else {
            self.picker = None;
            self.direct_editor = true;
            self.editor = Some(ThemeEditor::new(self.palette.clone(), THEME_EXTRAS));
        }
    }

    fn close_settings(&mut self, revert: bool) {
        if !self.settings_open {
            return;
        }
        if revert {
            if let Some(snapshot) = self.theme_snapshot.take() {
                self.palette = snapshot;
            }
        } else {
            self.theme_snapshot = None;
        }
        self.settings_open = false;
        self.picker = None;
        self.editor = None;
        self.direct_editor = false;
        self.query.clear();
        self.query_on = false;
        self.page = Page::Themes;
        self.help_scroll = 0;
    }

    fn settings_key(&mut self, key: &str, cx: &mut Context<Self>) {
        if is_settings_toggle(key) {
            self.close_settings(true);
            return;
        }
        if key == "f3" {
            self.page = Page::Session;
            self.session_field = SettingsField::Editor;
            self.query.clear();
            self.query_on = false;
            return;
        }
        if self.query_on || !self.query.is_empty() {
            self.search_key(key);
            return;
        }
        if key == "/" && !self.editing_hex() && !self.settings_text_focused() {
            self.query_on = true;
            return;
        }
        if self.try_page_key(key) {
            return;
        }
        match self.page {
            Page::Themes => self.themes_key(key),
            Page::Window => self.window_key(key, cx),
            Page::Session => self.session_key(key),
            Page::Help => self.help_key(key),
        }
    }

    fn search_key(&mut self, key: &str) {
        match key {
            "escape" => {
                self.query.clear();
                self.query_on = false;
            }
            "backspace" => {
                self.query.pop();
            }
            "enter" => {
                if let Some(page) = self.result_page() {
                    self.query.clear();
                    self.query_on = false;
                    self.page = page;
                }
            }
            "up" | "down" => {}
            _ => {
                if let Some(ch) = typed_char(key) {
                    self.query_on = true;
                    self.query.push(ch);
                }
            }
        }
    }

    fn result_page(&self) -> Option<Page> {
        let query = self.query.to_lowercase();
        if query.is_empty() {
            return None;
        }
        for (label, page) in [
            ("themes", Page::Themes),
            ("density", Page::Window),
            ("vim", Page::Window),
            ("window", Page::Window),
            ("workers", Page::Session),
            ("editor", Page::Session),
            ("hide dotfiles", Page::Session),
            ("session", Page::Session),
            ("help", Page::Help),
            ("settings", Page::Help),
        ] {
            if label.contains(&query) || query.contains(label) {
                return Some(page);
            }
        }
        None
    }

    fn try_page_key(&mut self, key: &str) -> bool {
        if self.page == Page::Session && (key == "tab" || key == "shift-tab") {
            return false;
        }
        if self.editing_hex() && (key == "[" || key == "]") {
            return false;
        }
        if self.page == Page::Themes && self.editor.is_some() && (key == "[" || key == "]") {
            return false;
        }
        if self.page == Page::Session && self.session_field.is_text() && (key == "[" || key == "]")
        {
            return false;
        }
        let dir = match key {
            "tab" | "]" => 1,
            "shift-tab" | "[" => -1,
            _ => return false,
        };
        let next = self.page.index() as i32 + dir;
        let next = next.rem_euclid(PAGE_NAMES.len() as i32) as usize;
        self.page = Page::from_index(next);
        self.session_field = SettingsField::Editor;
        self.help_scroll = 0;
        true
    }

    fn themes_key(&mut self, key: &str) {
        if key == "t" && !self.editing_hex() {
            self.toggle_save_target();
            return;
        }
        if key == "escape" {
            self.theme_escape();
            return;
        }
        if self.editor.is_some() {
            self.editor_key(key);
        } else if self.picker.is_some() {
            self.picker_key(key);
        }
    }

    fn theme_escape(&mut self) {
        if self.editor.is_some() {
            if self.editing_hex() {
                self.editor_key("escape");
                return;
            }
            if self.picker.is_some() {
                if let Some(editor) = self.editor.as_mut() {
                    editor.revert();
                }
                let (palette, target) = self
                    .editor
                    .as_ref()
                    .map(|editor| (editor.palette.clone(), editor.save_target))
                    .unwrap();
                self.editor = None;
                if let Some(picker) = self.picker.as_mut() {
                    picker.palette = palette.clone();
                    picker.save_target = target;
                }
                self.palette = palette;
                return;
            }
            self.close_settings(true);
            return;
        }
        self.close_settings(true);
    }

    fn editor_key(&mut self, key: &str) {
        let Some(ek) = editor_key(key) else {
            return;
        };
        let outcome = {
            let Some(editor) = self.editor.as_mut() else {
                return;
            };
            editor.handle(ek, key.starts_with("shift-"))
        };
        match outcome {
            EditorOutcome::PaletteChanged => self.sync_editor_palette(),
            EditorOutcome::RequestSave => self.save_theme(),
            EditorOutcome::Closed { .. } => self.theme_escape_after_editor_closed(),
            EditorOutcome::HexError(msg) => self.push_toast(msg),
            EditorOutcome::None => {}
        }
    }

    fn theme_escape_after_editor_closed(&mut self) {
        if self.picker.is_some() {
            let (palette, target) = self
                .editor
                .as_ref()
                .map(|editor| (editor.palette.clone(), editor.save_target))
                .unwrap_or_else(|| (self.palette.clone(), ThemeSaveTarget::Global));
            self.editor = None;
            if let Some(picker) = self.picker.as_mut() {
                picker.palette = palette.clone();
                picker.save_target = target;
            }
            self.palette = palette;
        } else {
            self.close_settings(true);
        }
    }

    fn sync_editor_palette(&mut self) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let palette = editor.palette.clone();
        let target = editor.save_target;
        if let Some(picker) = self.picker.as_mut() {
            picker.palette = palette.clone();
            picker.save_target = target;
        }
        self.palette = palette;
    }

    fn picker_key(&mut self, key: &str) {
        let moved = matches!(
            key,
            "up" | "down"
                | "j"
                | "k"
                | "g"
                | "shift-g"
                | "pageup"
                | "pagedown"
                | "page-up"
                | "page-down"
        );
        if (key == "j" || key == "k" || key == "g" || key == "shift-g") && !self.gui.vim_keys {
            return;
        }
        if key == "pageup" || key == "page-up" || key == "pagedown" || key == "page-down" {
            let step = if key.starts_with("pageu") || key == "page-up" {
                -8
            } else {
                8
            };
            if let Some(picker) = self.picker.as_mut() {
                let next = picker.selected as i32 + step;
                let last = picker.rows.len().saturating_sub(1) as i32;
                picker.select(next.clamp(0, last) as usize);
            }
            self.preview_theme();
            return;
        }
        let Some(ek) = editor_key(key) else {
            return;
        };
        let outcome = {
            let Some(picker) = self.picker.as_mut() else {
                return;
            };
            picker.handle(ek)
        };
        if moved {
            self.preview_theme();
            return;
        }
        match outcome {
            PickerOutcome::Applied => self.copy_picker_palette(),
            PickerOutcome::EditColors => self.open_color_editor(),
            PickerOutcome::RequestSave => self.save_theme(),
            PickerOutcome::Error(msg) => self.push_toast(msg),
            PickerOutcome::Closed { .. } => self.close_settings(true),
            PickerOutcome::None => {}
        }
    }

    fn preview_theme(&mut self) {
        let palette = {
            let Some(picker) = self.picker.as_mut() else {
                return;
            };
            let _ = picker.preview_selected();
            picker.palette.clone()
        };
        self.palette = palette;
    }

    fn copy_picker_palette(&mut self) {
        if let Some(picker) = self.picker.as_ref() {
            self.palette = picker.palette.clone();
        }
    }

    fn open_color_editor(&mut self) {
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        let mut editor = ThemeEditor::new(picker.palette.clone(), THEME_EXTRAS);
        editor.save_target = picker.save_target;
        self.editor = Some(editor);
    }

    fn toggle_save_target(&mut self) {
        if let Some(editor) = self.editor.as_mut() {
            editor.save_target = editor.save_target.toggled();
            let target = editor.save_target;
            if let Some(picker) = self.picker.as_mut() {
                picker.save_target = target;
            }
            return;
        }
        if let Some(picker) = self.picker.as_mut() {
            picker.save_target = picker.save_target.toggled();
        }
    }

    fn save_target(&self) -> ThemeSaveTarget {
        if let Some(editor) = &self.editor {
            editor.save_target
        } else if let Some(picker) = &self.picker {
            picker.save_target
        } else {
            ThemeSaveTarget::Global
        }
    }

    fn save_theme(&mut self) {
        let palette = if let Some(editor) = &self.editor {
            editor.palette.clone()
        } else if let Some(picker) = &self.picker {
            picker.palette.clone()
        } else {
            self.palette.clone()
        };
        let fields = self
            .editor
            .as_ref()
            .map(|editor| editor.fields.clone())
            .unwrap_or_else(|| {
                let mut fields = ldnddev_theme::COLOR_FIELDS.to_vec();
                fields.extend_from_slice(THEME_EXTRAS);
                fields
            });
        let target = self.save_target();
        match ldnddev_theme::save_theme(
            &palette,
            &self.project_root,
            theme_load::THEME_FILE,
            target,
            self.config_home.as_deref(),
            &fields,
        ) {
            Ok(path) => {
                self.palette = palette;
                self.theme_label = path.display().to_string();
                self.theme_warning = None;
                self.push_toast(format!("Theme saved to {}", path.display()));
            }
            Err(err) => self.push_toast(format!("Theme was not saved ({err})")),
        }
    }

    fn window_key(&mut self, key: &str, cx: &mut Context<Self>) {
        let vim = self.gui.vim_keys;
        match key {
            "escape" => self.close_settings(true),
            "up" | "k" if key != "k" || vim => {
                self.window_row = self.window_row.saturating_sub(1);
            }
            "down" | "j" if key != "j" || vim => {
                self.window_row = (self.window_row + 1).min(2);
            }
            "left" | "right" | "space" | "enter" => self.toggle_window_row(cx),
            _ => {}
        }
    }

    fn toggle_window_row(&mut self, cx: &mut Context<Self>) {
        match self.window_row {
            0 => self.gui.density = self.gui.density.toggled(),
            1 => self.gui.vim_keys = !self.gui.vim_keys,
            _ => {
                self.gui.reduced_motion = !self.gui.reduced_motion;
                cx.set_reduce_motion(self.gui.reduced_motion);
            }
        }
        if let Err(err) = prefs::save_to(&self.gui_path, &self.gui) {
            self.push_toast(format!("gui.json was not saved ({err})"));
        }
    }

    #[cfg(test)]
    pub fn click_session_row(&mut self, index: usize) {
        self.select_session_row(index);
    }

    fn select_session_row(&mut self, index: usize) {
        self.session_field = match index {
            0 => SettingsField::Editor,
            1 => SettingsField::Workers,
            2 => SettingsField::HideDotfiles,
            3 => SettingsField::Overwrite,
            4 => SettingsField::AutoConnect,
            _ => SettingsField::LastLocalCwd,
        };
    }

    fn session_focus_index(&self) -> usize {
        match self.session_field {
            SettingsField::Editor => 0,
            SettingsField::Workers => 1,
            SettingsField::HideDotfiles => 2,
            SettingsField::Overwrite => 3,
            SettingsField::AutoConnect => 4,
            SettingsField::LastLocalCwd => 5,
        }
    }

    fn session_rows(&self) -> Vec<String> {
        let rows = [
            format!("Editor {}", self.session_editor.value),
            format!("Workers {}", self.session_workers),
            format!(
                "Hide dotfiles {}",
                if self.session_hide_dotfiles {
                    "on"
                } else {
                    "off"
                }
            ),
            format!("Overwrite {}", self.session_overwrite.settings_label()),
            format!(
                "Auto-connect {}",
                if self.session_auto_connect {
                    "on"
                } else {
                    "off"
                }
            ),
            format!("Last local path {}", self.session_last_local.value),
        ];
        let focus = self.session_focus_index();
        rows.into_iter()
            .enumerate()
            .map(|(index, text)| {
                let mark = if index == focus { ">" } else { " " };
                format!("{mark} {text}")
            })
            .collect()
    }

    fn settings_hint(&self) -> String {
        if self.query_on || !self.query.trim().is_empty() {
            return "Enter opens the match   Esc clears the search".to_string();
        }
        match self.page {
            Page::Themes => {
                "j/k move   Enter apply   e colors   t Global/Local   y/s save   Esc revert"
                    .to_string()
            }
            Page::Window => "j/k move   Left/Right/Space/Enter toggle   Esc close".to_string(),
            Page::Session => {
                "Tab cycle   Left/Right/Space change   Enter save   Esc cancel".to_string()
            }
            Page::Help => "j/k or wheel scroll   Home/End jump   Esc close".to_string(),
        }
    }

    fn offer_save(&self) -> bool {
        let name = self.name.value.trim();
        let port_ok = self
            .port
            .value
            .parse::<u16>()
            .ok()
            .is_some_and(|port| port != 0);
        port_ok
            && !name.is_empty()
            && !self.host.value.trim().is_empty()
            && !self.user.value.trim().is_empty()
            && !self.sites.iter().any(|site| site.name == name)
    }

    fn offer_browse_key(&self) -> bool {
        self.private_key.value.trim().is_empty() && self.protocol != Protocol::Ftp
    }

    fn action_offers(&self) -> Vec<&'static str> {
        let mut offers = Vec::new();
        if !self.connected {
            offers.push("Connect to a server");
        }
        if self.offer_save() {
            offers.push("Save bookmark");
        }
        if self.offer_browse_key() {
            offers.push("Browse key");
        }
        offers
    }

    fn transfer_label(&self, upload: bool) -> String {
        let count = if upload {
            self.local_action_plan().targets.len()
        } else {
            self.remote_action_plan().targets.len()
        };
        if upload {
            format!("Upload {count}  u")
        } else {
            format!("Download {count}  d")
        }
    }

    fn background_blocked(&self) -> bool {
        self.modal_blocks_pointer()
    }

    pub fn press_labeled(&mut self, label: &str, cx: &mut Context<Self>) {
        let background = matches!(
            label,
            "Connect to a server"
                | "Save bookmark"
                | "Browse key"
                | "Hide bookmarks"
                | "Show bookmarks"
                | "Upload"
                | "Download"
        );
        if background && self.background_blocked() {
            return;
        }
        match label {
            "Accept" => self.host_key_key("y", cx),
            "Reject" => self.host_key_key("n", cx),
            "Skip" => self.overwrite_key("s"),
            "Overwrite" => self.overwrite_key("o"),
            "Rename" => self.overwrite_key("r"),
            "Abort" => self.overwrite_key("escape"),
            "Delete" => {
                if self.confirm_delete.is_some() {
                    self.delete_confirmed_bookmark();
                } else {
                    self.file_prompt_key("y");
                }
            }
            "Cancel" => {
                if self.confirm_delete.is_some() {
                    self.confirm_delete = None;
                } else {
                    self.file_prompt_key("escape");
                }
            }
            "Connect to a server" => {
                if self.host.value.trim().is_empty() || self.user.value.trim().is_empty() {
                    self.pane = Pane::Host;
                    self.status = "Enter the host, then Connect".to_string();
                } else {
                    self.connect_or_disconnect(cx);
                }
            }
            "Save bookmark" => self.save_bookmark(),
            "Browse key" => {
                self.pane = Pane::Key;
                self.open_key_picker();
            }
            "Hide bookmarks" | "Show bookmarks" => {
                if self.connected {
                    self.bookmarks_collapsed = !self.bookmarks_collapsed;
                }
            }
            "Upload" => self.queue_upload(),
            "Download" => self.queue_download(),
            _ => {}
        }
    }

    fn session_key(&mut self, key: &str) {
        match key {
            "escape" => self.close_settings(true),
            "enter" => self.save_session(),
            "tab" | "down" => self.session_field = self.session_field.next(),
            "shift-tab" | "up" => self.session_field = self.session_field.prev(),
            "left" | "right" | "space" if !self.session_field.is_text() => {
                let dir = if key == "left" { -1 } else { 1 };
                self.cycle_session(dir);
            }
            _ if self.session_field.is_text() => self.session_text_key(key),
            _ => {}
        }
    }

    fn session_text_key(&mut self, key: &str) {
        let Some(field) = (match self.session_field {
            SettingsField::Editor => Some(&mut self.session_editor),
            SettingsField::LastLocalCwd => Some(&mut self.session_last_local),
            _ => None,
        }) else {
            return;
        };
        match key {
            "backspace" => field.backspace(),
            "delete" => field.delete(),
            "left" => field.move_cursor(-1, false),
            "right" => field.move_cursor(1, false),
            "home" => field.move_home(false),
            "end" => field.move_end(false),
            _ => {
                if let Some(ch) = typed_char(key) {
                    field.insert_char(ch);
                }
            }
        }
    }

    fn cycle_session(&mut self, dir: i32) {
        match self.session_field {
            SettingsField::Workers => {
                let n = self.session_workers as i32;
                let limit = WORKER_MAX_CONCURRENCY_LIMIT as i32;
                let next = if dir < 0 {
                    if n <= 1 { limit } else { n - 1 }
                } else if n >= limit {
                    1
                } else {
                    n + 1
                };
                self.session_workers = clamp_worker_concurrency(next as usize);
            }
            SettingsField::HideDotfiles => {
                self.session_hide_dotfiles = !self.session_hide_dotfiles;
            }
            SettingsField::Overwrite => {
                self.session_overwrite = if dir < 0 {
                    self.session_overwrite.settings_prev()
                } else {
                    self.session_overwrite.settings_next()
                };
            }
            SettingsField::AutoConnect => {
                self.session_auto_connect = !self.session_auto_connect;
            }
            SettingsField::Editor | SettingsField::LastLocalCwd => {}
        }
    }

    fn save_session(&mut self) {
        let editor = self.session_editor.value.trim().to_string();
        let last_local = self.session_last_local.value.trim().to_string();
        let overwrite = self.session_overwrite.to_config();
        let cfg = AppConfig {
            editor: if editor.is_empty() {
                None
            } else {
                Some(editor)
            },
            worker_max_concurrency: Some(self.session_workers as u32),
            last_local_cwd: if last_local.is_empty() {
                None
            } else {
                Some(last_local.clone())
            },
            hide_dotfiles: self.session_hide_dotfiles,
            overwrite_policy: if overwrite == "ask" {
                None
            } else {
                Some(overwrite.to_string())
            },
            auto_connect_default: self.session_auto_connect,
        };
        let Ok(text) = cfg.to_toml() else {
            self.push_toast("Settings were not saved".to_string());
            return;
        };
        if prefs::write_private(&self.app_config_path, &text).is_err() {
            self.push_toast(format!(
                "Settings were not saved to {}",
                self.app_config_path.display()
            ));
            return;
        }
        self.hide_dotfiles = self.session_hide_dotfiles;
        if !last_local.is_empty() {
            let path = PathBuf::from(&last_local);
            if path != self.local_cwd {
                self.goto_local(path);
            } else {
                self.reload_local(Reselect::KeepName);
            }
        } else {
            self.reload_local(Reselect::KeepName);
        }
        self.push_toast(format!(
            "Settings saved to {}",
            self.app_config_path.display()
        ));
        self.close_settings(true);
    }

    fn help_key(&mut self, key: &str) {
        let vim = self.gui.vim_keys;
        match key {
            "escape" => self.close_settings(true),
            "down" | "j" if key != "j" || vim => {
                self.help_scroll = self.help_scroll.saturating_add(1);
            }
            "up" | "k" if key != "k" || vim => {
                self.help_scroll = self.help_scroll.saturating_sub(1);
            }
            "g" if vim => self.help_scroll = 0,
            _ => {}
        }
    }

    fn select_theme(&mut self, index: usize) {
        if let Some(picker) = self.picker.as_mut() {
            picker.select(index);
        }
        self.preview_theme();
    }

    #[cfg(test)]
    pub fn visible_text(&self) -> String {
        self.lines().join("\n")
    }

    #[cfg(test)]
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push("dd_ftp".to_string());
        lines.push(format!("live:{}", self.live_label()));
        lines.push(format!("button:{}", self.connect_button_label()));
        lines.push(format!("transfer:{}", self.transfer_label(true)));
        lines.push(format!("transfer:{}", self.transfer_label(false)));
        for offer in self.action_offers() {
            lines.push(format!("action:{offer}"));
        }
        lines.push(format!(
            "bookmarks:{}",
            if self.bookmarks_collapsed {
                "collapsed"
            } else {
                "360"
            }
        ));
        lines.push(format!("local-index:{}", self.local_index));
        lines.push(format!("pane:{:?}", self.pane));
        lines.push(format!("marks:{}", self.marks.len()));
        lines.push(format!("remote-marks:{}", self.remote_marks.len()));
        #[cfg(test)]
        if let Some((list, index)) = self.last_revealed {
            lines.push(format!("reveal:{list:?}:{index}"));
        }
        if let Some(busy) = self.header_busy_text() {
            lines.push(busy);
        }
        lines.push(format!("footer:{}", self.footer_text()));
        lines.push(format!("local:{}", self.local_cwd.display()));
        let segments = listing::split_local_path(&self.local_cwd);
        lines.push(format!(
            "path-bar:{}",
            segments
                .iter()
                .map(|segment| format!("{}=>{}", segment.label, segment.target))
                .collect::<Vec<_>>()
                .join("|")
        ));
        lines.push(format!(
            "sort:{} {}",
            self.sort_key.label(),
            if self.sort_asc { "asc" } else { "desc" }
        ));
        lines.push(format!(
            "filter{}:{}",
            if self.filter_open { "-open" } else { "" },
            self.filter_pattern
        ));
        let filter_bar = self.filter_bar_text();
        if !filter_bar.is_empty() {
            lines.push(format!("filter-bar:{filter_bar}"));
        }
        lines.push(format!(
            "compare:{}",
            if self.show_compare { "on" } else { "off" }
        ));
        lines.push(format!(
            "compare-diff:{}",
            if self.differences_only { "on" } else { "off" }
        ));
        if self.show_compare {
            lines.push(format!("compare-note:{EQUAL_MEANS}"));
        }
        let badges = self.compare_badges();
        for (index, entry) in self.visible_entries().iter().enumerate() {
            let cursor = if index == self.local_index && self.pane == Pane::Local {
                ">"
            } else {
                " "
            };
            let star = if self.marks.contains(&entry.path_key()) {
                "*"
            } else {
                " "
            };
            lines.push(format!(
                "{cursor}{star} {}  {}  {}",
                entry.name,
                entry.size,
                entry.marker()
            ));
            if let Some(badge) = badges.get(&entry.name) {
                lines.push(format!("compare-local:{}={}", entry.name, badge.label()));
            }
        }
        if self.connected {
            lines.push(format!("remote:{}", self.remote_cwd));
        } else {
            lines.push("remote:disconnected".to_string());
        }
        lines.push(format!("status:{}", self.status));
        if let Some(prompt) = &self.host_key {
            lines.push(format!(
                "host-key:{} {}:{} changed:{}",
                prompt.fingerprint, prompt.host, prompt.port, prompt.changed
            ));
            lines.push("prompt-button:Accept".to_string());
            lines.push("prompt-button:Reject".to_string());
        }
        for (index, entry) in self.remote_rows().iter().enumerate() {
            let cursor = if index == self.remote_index && self.pane == Pane::Remote {
                ">"
            } else {
                " "
            };
            let kind = if entry.is_dir() { "dir" } else { "file" };
            let star = if self
                .remote_mark_key(entry)
                .is_some_and(|key| self.remote_marks.contains(&key))
            {
                "*"
            } else {
                " "
            };
            lines.push(format!(
                "remote-row:{cursor}{star} {}  {}  {kind}",
                entry.name, entry.size
            ));
            if let Some(badge) = badges.get(&entry.name) {
                lines.push(format!("compare-remote:{}={}", entry.name, badge.label()));
            }
        }
        lines.push(format!(
            "default:{}",
            self.default_site
                .map(|index| index.to_string())
                .unwrap_or_else(|| "none".to_string())
        ));
        if self.sites.is_empty() {
            lines.push("No bookmarks".to_string());
        }
        for (index, site) in self.sites.iter().enumerate() {
            let mark = if index == self.bookmark_index {
                ">"
            } else {
                " "
            };
            let star = if self.default_site == Some(index) {
                "*"
            } else {
                " "
            };
            lines.push(format!(
                "bookmark-row:{mark}{star} {}  {}@{}:{}  {}",
                site.name,
                site.username,
                site.host,
                site.port,
                protocol_label(site.protocol)
            ));
        }
        if let Some(name) = &self.confirm_delete {
            lines.push(format!("confirm:delete {name}"));
            lines.push("prompt-button:Delete".to_string());
            lines.push("prompt-button:Cancel".to_string());
        }
        if self.confirm_replace.is_some() {
            lines.push(format!("confirm:replace {}", self.live_label()));
        }
        lines.push(format!(
            "queue:pending={} active={} failed={} completed={} workers={}",
            self.queue.pending.len(),
            self.queue.active.len(),
            self.queue.failed.len(),
            self.queue.completed.len(),
            self.session_workers
        ));
        for (index, job) in self.queue_rows().iter().enumerate() {
            let mark = if index == self.queue_index && self.pane == Pane::Queue {
                ">"
            } else {
                " "
            };
            lines.push(format!("queue-row:{mark} {}", self.queue_row_text(job)));
        }
        if let Some(file) = &self.overwrite {
            let newer = xfer::dest_is_newer(file.source_modified, file.dest_modified);
            lines.push(format!(
                "overwrite:{} newer:{newer}",
                xfer::base_name(&file.remote_path)
            ));
            lines.push("prompt-button:Skip".to_string());
            lines.push("prompt-button:Overwrite".to_string());
            lines.push("prompt-button:Rename".to_string());
            lines.push("prompt-button:Abort".to_string());
        }
        if let Some(field) = &self.rename_field {
            lines.push(format!("rename:{}", field.value));
        }
        if let Some(line) = self.file_prompt_line() {
            lines.push(line);
            if matches!(self.file_prompt, Some(FilePrompt::Delete { .. })) {
                lines.push("prompt-button:Delete".to_string());
                lines.push("prompt-button:Cancel".to_string());
            }
        }
        if let Some(picker) = &self.key_picker {
            lines.push(format!("key-picker:{}", picker.cwd.display()));
            for (index, entry) in picker.entries.iter().enumerate() {
                let mark = if index == picker.index { ">" } else { " " };
                let kind = if entry.is_dir() { "dir" } else { "file" };
                lines.push(format!("key-row:{mark} {}  {kind}", entry.name));
            }
        }
        lines.push(format!("name:{}", self.name.value));
        lines.push(format!("host:{}", self.host.value));
        lines.push(format!("port:{}", self.port.value));
        lines.push(format!("user:{}", self.user.value));
        lines.push(format!("pass:{}", mask(&self.password.value)));
        lines.push(format!("key:{}", self.private_key.value));
        lines.push(format!("protocol:{}", protocol_label(self.protocol)));
        lines.push(format!("path:{}", self.path.value));
        if let Some(slot) = field_slot_for(self.pane)
            && let Some(field) = self.field_slot(slot)
        {
            let name = caret_name(slot);
            lines.push(format!("caret:{name}:{}", field.cursor));
            if let Some((lo, hi)) = field.selected_range() {
                lines.push(format!("selection:{name}:{lo}-{hi}"));
            }
        }
        for notice in &self.toasts {
            lines.push(format!("toast:{}", notice.message));
        }
        if self.confirm_quit || self.confirm_disconnect {
            lines.push(self.leave_question.clone());
        }
        if self.settings_open {
            lines.push("settings-panel:right:70".to_string());
            lines.push("settings-nav:Themes,Window,Session,Help".to_string());
            let page = if !self.query.trim().is_empty() {
                "Results"
            } else {
                self.page.name()
            };
            lines.push(format!("settings-page:{page}"));
            lines.push(format!("settings-hint:{}", self.settings_hint()));
            lines.push("Settings".to_string());
            for (index, label) in PAGE_NAMES.iter().enumerate() {
                let mark = if self.query.trim().is_empty() && self.page.index() == index {
                    ">"
                } else {
                    " "
                };
                lines.push(format!("{mark} {label}"));
            }
            if !self.query.trim().is_empty() {
                lines.push("Results".to_string());
            } else {
                match self.page {
                    Page::Themes => self.push_theme_lines(&mut lines),
                    Page::Window => {
                        lines.push(format!("Density {}", self.gui.density.label()));
                        lines.push(format!(
                            "Vim keys {}",
                            if self.gui.vim_keys { "on" } else { "off" }
                        ));
                        lines.push(format!(
                            "Reduced motion {}",
                            if self.gui.reduced_motion { "on" } else { "off" }
                        ));
                        lines.push("Comfortable".to_string());
                        lines.push("Compact".to_string());
                    }
                    Page::Session => {
                        lines.extend(self.session_rows());
                    }
                    Page::Help => {
                        lines.push(format!("help-scroll:{}", self.help_scroll));
                        lines.extend(shortcuts::lines());
                    }
                }
            }
        }
        lines
    }

    #[cfg(test)]
    fn push_theme_lines(&self, lines: &mut Vec<String>) {
        lines.push(format!("Source: {}", self.theme_label));
        let status = self
            .theme_warning
            .clone()
            .unwrap_or_else(|| "OK (loaded cleanly)".to_string());
        lines.push(format!("Status: {status}"));
        let word = match self.save_target() {
            ThemeSaveTarget::Global => "Global",
            ThemeSaveTarget::Local => "Local",
        };
        lines.push(format!("Save to {word}"));
        if let Some(editor) = &self.editor {
            lines.push("Theme color editor".to_string());
            lines.push(if self.direct_editor { "Revert" } else { "Back" }.to_string());
            for (index, field) in editor.fields.iter().enumerate() {
                let hex = editor
                    .palette
                    .get(field.key)
                    .map(|color| color.to_hex())
                    .unwrap_or_else(|| "#000000".to_string());
                let mark = if index == editor.selected { ">" } else { " " };
                lines.push(format!("{mark} {} {hex}", field.key));
            }
            lines.push(format!("Hex: {}", editor.hex_draft));
        } else if let Some(picker) = &self.picker {
            lines.push("theme-list:flow".to_string());
            for (index, row) in picker.rows.iter().enumerate() {
                let mark = if index == picker.selected { ">" } else { " " };
                lines.push(format!("{mark} {}", theme_row_label(row)));
            }
            lines.push("Edit colors…".to_string());
        }
        lines.push("Save".to_string());
    }

    fn row_h(&self) -> f32 {
        self.gui.density.row()
    }

    fn remote_busy(&self) -> bool {
        self.inflight.is_some() || self.awaiting_list || !self.pending_scan.is_empty()
    }

    fn open_create(&mut self) {
        if self.pane != Pane::Remote {
            return;
        }
        if !self.connected {
            self.reject("Not connected");
            return;
        }
        if self.remote_busy() {
            self.status = self
                .busy_reason
                .clone()
                .unwrap_or_else(|| "busy: file op".to_string());
            return;
        }
        self.file_prompt = Some(FilePrompt::Create {
            folder: false,
            field: TextField::from_str(""),
        });
    }

    fn open_item_rename(&mut self) {
        if self.pane != Pane::Remote {
            return;
        }
        if !self.connected {
            self.reject("Not connected");
            return;
        }
        let Some(entry) = self.remote_rows().get(self.remote_index).cloned() else {
            self.reject("No item selected");
            return;
        };
        if is_dot_or_dotdot(&entry.name) {
            self.reject("No item selected");
            return;
        }
        self.file_prompt = Some(FilePrompt::Rename {
            field: TextField::from_str(&entry.name),
        });
    }

    fn open_chmod(&mut self) {
        if self.pane != Pane::Remote {
            return;
        }
        if !self.connected {
            self.reject("Not connected");
            return;
        }
        let protocol = self
            .active_connection
            .as_ref()
            .map(|info| info.protocol)
            .unwrap_or(self.protocol);
        if protocol != Protocol::Sftp {
            self.reject("chmod is SFTP-only");
            return;
        }
        let Some(entry) = self.remote_rows().get(self.remote_index).cloned() else {
            self.reject("Nothing selected");
            return;
        };
        if is_dot_or_dotdot(&entry.name) {
            return;
        }
        self.file_prompt = Some(FilePrompt::Chmod {
            path: entry.path,
            field: TextField::from_str(entry.permissions.as_deref().unwrap_or("")),
        });
    }

    fn open_remote_delete(&mut self) {
        if !self.connected {
            self.reject("Not connected");
            return;
        }
        let mut jobs = VecDeque::new();
        for entry in self.remote_action_entries() {
            if is_dot_or_dotdot(&entry.name) {
                continue;
            }
            match session::join_remote(&self.remote_cwd, &entry.name) {
                Ok(path) => {
                    let is_dir = entry.is_dir();
                    jobs.push_back(PendingDelete {
                        name: entry.name,
                        path,
                        is_dir,
                    });
                }
                Err(_) => {
                    self.status = "path escapes directory".to_string();
                    self.push_toast(self.status.clone());
                }
            }
        }
        if jobs.is_empty() {
            self.reject("Nothing selected to delete");
            return;
        }
        self.file_prompt = Some(FilePrompt::Delete { jobs });
    }

    fn file_prompt_key(&mut self, key: &str) {
        let Some(prompt) = self.file_prompt.take() else {
            return;
        };
        match prompt {
            FilePrompt::Create {
                mut folder,
                mut field,
            } => {
                if key == "tab" {
                    folder = !folder;
                    self.file_prompt = Some(FilePrompt::Create { folder, field });
                    return;
                }
                if key == "escape" {
                    return;
                }
                if key == "enter" {
                    self.confirm_create(folder, field.value);
                    return;
                }
                type_prompt_field(key, &mut field);
                self.file_prompt = Some(FilePrompt::Create { folder, field });
            }
            FilePrompt::CreateCollision { name, path } => match key {
                "c" => {
                    self.file_prompt = Some(FilePrompt::Create {
                        folder: false,
                        field: selected_name_field(&name),
                    });
                }
                "o" => {
                    self.file_prompt = Some(FilePrompt::CreateReplace { name, path });
                }
                "n" | "escape" => {}
                _ => {
                    self.file_prompt = Some(FilePrompt::CreateCollision { name, path });
                }
            },
            FilePrompt::CreateReplace { name, path } => match key {
                "o" => self.dispatch_new_file(name, path, true),
                "n" | "escape" => {}
                _ => {
                    self.file_prompt = Some(FilePrompt::CreateReplace { name, path });
                }
            },
            FilePrompt::Rename { mut field } => {
                if key == "escape" {
                    return;
                }
                if key == "enter" {
                    self.confirm_rename(field.value);
                    return;
                }
                type_prompt_field(key, &mut field);
                self.file_prompt = Some(FilePrompt::Rename { field });
            }
            FilePrompt::Chmod { path, mut field } => {
                if key == "escape" {
                    return;
                }
                if key == "enter" {
                    self.confirm_chmod(path, field.value);
                    return;
                }
                type_prompt_field(key, &mut field);
                self.file_prompt = Some(FilePrompt::Chmod { path, field });
            }
            FilePrompt::Delete { jobs } => match key {
                "y" | "enter" => {
                    self.cleanup_waiting = None;
                    self.pending_delete = jobs;
                    self.fs_delete = true;
                    if let Some(next) = self.pending_delete.front().cloned() {
                        self.dispatch_delete(next);
                    }
                }
                "n" | "escape" => {}
                _ => self.file_prompt = Some(FilePrompt::Delete { jobs }),
            },
            FilePrompt::EditLarge => match key {
                "y" | "enter" => self.begin_edit_download(),
                "n" | "escape" => self.cancel_edit(false),
                _ => self.file_prompt = Some(FilePrompt::EditLarge),
            },
            FilePrompt::EditBinary => match key {
                "y" | "enter" => self.launch_editor(),
                "n" | "escape" => self.cancel_edit(true),
                _ => self.file_prompt = Some(FilePrompt::EditBinary),
            },
            FilePrompt::EditConflict => match key {
                "o" | "y" => {
                    if let Some(path) = self.edit.as_ref().map(|edit| edit.remote_path.clone()) {
                        self.enqueue_edit_upload(path);
                    }
                }
                "s" | "n" | "escape" => self.cancel_edit(true),
                "r" => {
                    self.file_prompt = Some(FilePrompt::EditSave {
                        field: TextField::from_str(""),
                    });
                }
                _ => self.file_prompt = Some(FilePrompt::EditConflict),
            },
            FilePrompt::EditCheckFailed { path } => match key {
                "o" => {
                    if let Some(remote) = self.edit.as_ref().map(|edit| edit.remote_path.clone()) {
                        self.enqueue_edit_upload(remote);
                    }
                }
                "r" => self.start_edit_recheck(),
                "s" => {
                    let name = self
                        .edit
                        .as_ref()
                        .map(|edit| {
                            edit.remote_path
                                .rsplit('/')
                                .next()
                                .unwrap_or(edit.remote_path.as_str())
                                .to_string()
                        })
                        .unwrap_or_default();
                    self.file_prompt = Some(FilePrompt::EditSave {
                        field: TextField::from_str(&name),
                    });
                }
                "k" | "n" | "escape" => self.cancel_edit(true),
                _ => self.file_prompt = Some(FilePrompt::EditCheckFailed { path }),
            },
            FilePrompt::EditSave { mut field } => {
                if key == "escape" {
                    self.cancel_edit(true);
                    return;
                }
                if key == "enter" {
                    self.confirm_edit_save(field.value);
                    return;
                }
                type_prompt_field(key, &mut field);
                self.file_prompt = Some(FilePrompt::EditSave { field });
            }
        }
    }

    fn confirm_create(&mut self, folder: bool, name: String) {
        let path = match session::join_remote(&self.remote_cwd, &name) {
            Ok(path) => path,
            Err(_) => {
                self.note_error("path escapes directory");
                return;
            }
        };
        if folder {
            if !self.begin_fs(
                FsOp::CreateDir { path },
                format!("Created folder: {name}"),
                "Creating…",
            ) {
                self.file_prompt = Some(FilePrompt::Create {
                    folder,
                    field: TextField::from_str(&name),
                });
            }
            return;
        }
        let present = self.remote_entries.iter().any(|entry| entry.name == name);
        let target = match self.active_connection.as_ref().map(|info| info.protocol) {
            Some(Protocol::Ftp | Protocol::Ftps) => dd_ftp_app::CreateTarget::Ftp,
            _ => dd_ftp_app::CreateTarget::Sftp,
        };
        match dd_ftp_app::plan_new_file(target, Some(present)) {
            dd_ftp_app::NewFilePlan::Collision => self.show_create_collision(name, path),
            dd_ftp_app::NewFilePlan::Unproven => {
                let notice = format!("Couldn't prove {name} is free, so nothing was written.");
                self.status = notice.clone();
                self.push_toast(notice);
            }
            dd_ftp_app::NewFilePlan::Exclusive | dd_ftp_app::NewFilePlan::StorEmpty => {
                self.dispatch_new_file(name, path, false);
            }
        }
    }

    fn show_create_collision(&mut self, name: String, path: String) {
        if let Some(index) = self.remote_rows().iter().position(|row| row.name == name) {
            self.remote_index = index;
        }
        self.status = format!("'{name}' already exists.");
        self.file_prompt = Some(FilePrompt::CreateCollision { name, path });
    }

    fn dispatch_new_file(&mut self, name: String, path: String, replace: bool) {
        if !self.begin_fs(
            FsOp::CreateFile {
                path: path.clone(),
                replace,
            },
            format!("Created file: {name}"),
            "Creating…",
        ) {
            self.file_prompt = Some(if replace {
                FilePrompt::CreateReplace { name, path }
            } else {
                FilePrompt::Create {
                    folder: false,
                    field: TextField::from_str(&name),
                }
            });
        }
    }

    fn confirm_rename(&mut self, name: String) {
        let Some(entry) = self.remote_rows().get(self.remote_index).cloned() else {
            self.reject("No item selected");
            return;
        };
        if is_dot_or_dotdot(&entry.name) {
            self.reject("No item selected");
            return;
        }
        let from = match session::join_remote(&self.remote_cwd, &entry.name) {
            Ok(path) => path,
            Err(_) => {
                self.note_error("path escapes directory");
                return;
            }
        };
        let to = match session::join_remote(&self.remote_cwd, &name) {
            Ok(path) => path,
            Err(_) => {
                self.note_error("path escapes directory");
                return;
            }
        };
        self.prefer_remote = Some(name.clone());
        if !self.begin_fs(
            FsOp::Rename { from, to },
            format!("Renamed to: {name}"),
            "Renaming…",
        ) {
            self.prefer_remote = None;
            self.file_prompt = Some(FilePrompt::Rename {
                field: TextField::from_str(&name),
            });
        }
    }

    fn confirm_chmod(&mut self, path: String, value: String) {
        match parse_octal_mode(&value) {
            Ok(mode) => {
                if !self.begin_fs(
                    FsOp::Chmod {
                        path: path.clone(),
                        mode,
                    },
                    format!("chmod {:o} {path}", mode),
                    "Setting permissions…",
                ) {
                    self.file_prompt = Some(FilePrompt::Chmod {
                        path,
                        field: TextField::from_str(&value),
                    });
                }
            }
            Err(err) => self.note_error(&err),
        }
    }

    fn confirm_edit_save(&mut self, name: String) {
        let path = match session::join_remote(&self.remote_cwd, &name) {
            Ok(path) => path,
            Err(_) => {
                self.cancel_edit(true);
                self.note_error("path escapes directory");
                return;
            }
        };
        if let Some(edit) = self.edit.as_mut() {
            edit.remote_path = path.clone();
        }
        self.enqueue_edit_upload(path);
    }

    fn begin_fs(&mut self, op: FsOp, ok: String, working: &str) -> bool {
        if !self.connected {
            self.reject("Not connected");
            return false;
        }
        if self.remote_busy() {
            self.status = self
                .busy_reason
                .clone()
                .unwrap_or_else(|| "busy: file op".to_string());
            return false;
        }
        self.fs_ok = Some(ok);
        self.fs_delete = false;
        self.busy_reason = Some("busy: file op".to_string());
        self.inflight = Some(InFlight::Fs);
        self.status = working.to_string();
        self.session.operate(self.generation, op);
        true
    }

    fn dispatch_delete(&mut self, job: PendingDelete) {
        if !self.connected {
            self.reject("Not connected");
            self.pending_delete.clear();
            self.cleanup_waiting = None;
            self.fs_delete = false;
            return;
        }
        let op = if job.is_dir {
            FsOp::RemoveDir {
                path: job.path.clone(),
            }
        } else {
            FsOp::RemoveFile {
                path: job.path.clone(),
            }
        };
        self.fs_ok = Some(format!("Deleted: {}", job.path));
        self.fs_delete = true;
        self.busy_reason = Some("busy: file op".to_string());
        self.inflight = Some(InFlight::Fs);
        self.status = "Deleting…".to_string();
        self.session.operate(self.generation, op);
    }

    fn relist_remote(&mut self) {
        if !self.connected || self.inflight.is_some() {
            return;
        }
        let path = self.remote_cwd.clone();
        self.commit_remote_cwd = false;
        self.remote_reselect = Reselect::KeepName;
        self.busy_reason = Some("busy: listing remote".to_string());
        self.inflight = Some(InFlight::List { path: path.clone() });
        self.session.list(self.generation, path);
    }

    fn note_error(&mut self, message: &str) {
        self.status = message.to_string();
        self.push_toast(self.status.clone());
    }

    fn start_remote_edit(&mut self) {
        if !self.connected {
            self.reject("Not connected");
            return;
        }
        if self.pane != Pane::Remote {
            self.reject("Focus a remote file to edit");
            return;
        }
        if self.edit.is_some() {
            self.reject("Already preparing an edit");
            return;
        }
        if self.remote_busy() {
            self.status = self
                .busy_reason
                .clone()
                .unwrap_or_else(|| "busy: file op".to_string());
            return;
        }
        if self.remote_marks.len() > 1 {
            self.reject("Edit one file at a time");
            return;
        }
        let Some(entry) = self.remote_action_entries().into_iter().next() else {
            self.reject("Nothing selected to edit");
            return;
        };
        if entry.is_dir() || is_dot_or_dotdot(&entry.name) {
            self.reject("Cannot edit a directory");
            return;
        }
        let remote_path = match session::join_remote(&self.remote_cwd, &entry.name) {
            Ok(path) => path,
            Err(_) => {
                self.note_error("path escapes directory");
                return;
            }
        };
        let host = self
            .active_connection
            .as_ref()
            .map(|info| info.host.clone())
            .unwrap_or_else(|| "remote".to_string());
        let port = self
            .active_connection
            .as_ref()
            .map(|info| info.port)
            .unwrap_or(0);
        let root = files::cache_root(self.edit_cache.as_deref());
        let local_path = files::edit_cache_path(&root, &host, port, &remote_path);
        self.edit = Some(EditSession {
            local_path,
            remote_path,
            remote_modified: entry.modified,
            fingerprint: None,
            size_bytes: Some(entry.size),
            phase: EditPhase::Ready,
        });
        if entry.size > files::EDIT_SIZE_WARN_BYTES {
            self.file_prompt = Some(FilePrompt::EditLarge);
            return;
        }
        self.begin_edit_download();
    }

    fn begin_edit_download(&mut self) {
        let Some(edit) = self.edit.as_ref() else {
            return;
        };
        let local = edit.local_path.clone();
        let remote = edit.remote_path.clone();
        let size = edit.size_bytes;
        let root = files::cache_root(self.edit_cache.as_deref());
        if let Err(err) = files::prepare_edit_cache(&local, &root) {
            self.edit = None;
            self.note_error(&format!("Cannot create edit cache: {err}"));
            return;
        }
        let mut job = TransferJob::new(
            local.to_string_lossy().to_string(),
            remote.clone(),
            TransferDirection::Download,
        );
        job.size_bytes = size;
        job.edit_after = true;
        if let Some(info) = self.active_connection.as_ref() {
            job.stamp_site(info);
        }
        self.cancel_all = false;
        self.queue.enqueue(job);
        self.pump_workers();
        self.status = format!("Downloading for edit: {remote}");
    }

    fn after_edit_download(&mut self) {
        let Some(local) = self.edit.as_ref().map(|edit| edit.local_path.clone()) else {
            return;
        };
        if let Err(err) = files::tighten_edit_file(&local) {
            self.note_error(&format!("Cannot protect edit cache: {err}"));
            return;
        }
        if let Some(edit) = self.edit.as_mut() {
            edit.fingerprint = files::fingerprint(&local);
            edit.phase = EditPhase::Ready;
        }
        if files::looks_binary(&local) {
            self.file_prompt = Some(FilePrompt::EditBinary);
            return;
        }
        self.launch_editor();
    }

    fn launch_editor(&mut self) {
        #[cfg(test)]
        if let Some(editor) = self.test_editor.take() {
            self.apply_test_editor(editor);
            self.finish_editor();
            return;
        }
        let Some(edit) = self.edit.as_ref() else {
            return;
        };
        let path = edit.local_path.clone();
        let spec = files::resolve_editor(&self.session_editor.value);
        let (tx, rx) = std::sync::mpsc::channel();
        self.editor_rx = Some(rx);
        std::thread::spawn(move || {
            let done = match files::run_editor(&path, &spec) {
                Ok(status) if status.success() => EditorDone::Ok,
                Ok(status) => EditorDone::Exit(status.code().unwrap_or(-1)),
                Err(err) => EditorDone::Failed(err.to_string()),
            };
            let _ = tx.send(done);
        });
    }

    fn poll_editor(&mut self) {
        let ready = self.editor_rx.as_ref().and_then(|rx| rx.try_recv().ok());
        if ready.is_some() {
            self.editor_rx = None;
        }
        let Some(done) = ready else {
            return;
        };
        match done {
            EditorDone::Ok => self.finish_editor(),
            EditorDone::Exit(code) => {
                self.keep_edit_error(&format!("Editor exited {code}"));
            }
            EditorDone::Failed(err) => {
                self.keep_edit_error(&format!("Could not run editor ({err})"));
            }
        }
    }

    fn keep_edit_error(&mut self, reason: &str) {
        let Some(path) = self.edit.as_ref().map(|edit| edit.local_path.clone()) else {
            return;
        };
        let message = format!("{reason}; file kept at {}", path.display());
        self.status = message.clone();
        self.push_toast(message);
    }

    fn finish_editor(&mut self) {
        let Some(edit) = self.edit.as_ref() else {
            return;
        };
        let local = edit.local_path.clone();
        let changed = files::fingerprint(&local) != edit.fingerprint;
        if !changed {
            self.reject("No edits to upload");
            self.cancel_edit(false);
            return;
        }
        self.start_edit_recheck();
    }

    fn start_edit_recheck(&mut self) {
        let Some(edit) = self.edit.as_ref() else {
            return;
        };
        let local = edit.local_path.clone();
        let remote = edit.remote_path.clone();
        if !self.connected {
            let message = format!("Disconnected; edit kept at {}", local.display());
            self.status = message.clone();
            self.push_toast(message);
            return;
        }
        if self.inflight.is_some() {
            self.edit_recheck_pending = true;
            self.status = "Waiting to recheck the remote file".to_string();
            return;
        }
        let parent = session::parent_remote(&remote);
        self.list_ok_status = None;
        self.edit_relist = true;
        self.edit_recheck_pending = false;
        self.commit_remote_cwd = false;
        self.remote_reselect = Reselect::KeepName;
        self.busy_reason = Some("busy: listing remote".to_string());
        self.inflight = Some(InFlight::List {
            path: parent.clone(),
        });
        self.session.list(self.generation, parent);
    }

    fn resume_edit_recheck(&mut self) {
        if self.inflight.is_some() || !self.edit_recheck_pending || !self.connected {
            return;
        }
        self.edit_recheck_pending = false;
        self.start_edit_recheck();
    }

    fn note_edit_recheck_failed(&mut self, detail: &str) {
        self.edit_recheck_pending = false;
        let path = self
            .edit
            .as_ref()
            .map(|edit| edit.local_path.display().to_string())
            .unwrap_or_default();
        self.file_prompt = Some(FilePrompt::EditCheckFailed { path: path.clone() });
        let notice = format!(
            "Could not recheck the remote file ({detail}). Edit kept at {path}. The check failed, so nothing was uploaded."
        );
        self.status = notice.clone();
        self.push_toast(notice);
    }

    fn finish_edit_after_relist(&mut self, entries: &[FileEntry]) {
        let Some(edit) = self.edit.as_ref() else {
            return;
        };
        let name = edit
            .remote_path
            .rsplit('/')
            .next()
            .unwrap_or(edit.remote_path.as_str())
            .to_string();
        let remote_now = entries
            .iter()
            .find(|entry| entry.name == name)
            .and_then(|entry| entry.modified);
        let previous = edit.remote_modified;
        let remote_path = edit.remote_path.clone();
        if xfer::dest_is_newer(previous, remote_now) {
            self.file_prompt = Some(FilePrompt::EditConflict);
            return;
        }
        self.enqueue_edit_upload(remote_path);
    }

    fn enqueue_edit_upload(&mut self, remote_path: String) {
        let Some(edit) = self.edit.as_mut() else {
            return;
        };
        edit.phase = EditPhase::Uploading;
        let local = edit.local_path.clone();
        let size = std::fs::metadata(&local).ok().map(|meta| meta.len());
        let mut job = TransferJob::new(
            local.to_string_lossy().to_string(),
            remote_path,
            TransferDirection::Upload,
        );
        job.size_bytes = size;
        if let Some(info) = self.active_connection.as_ref() {
            job.stamp_site(info);
        }
        self.cancel_all = false;
        self.queue.enqueue(job);
        self.pump_workers();
        self.status = "Uploading edit...".to_string();
    }

    fn cancel_edit(&mut self, keep: bool) {
        self.editor_rx = None;
        self.edit_relist = false;
        self.edit_recheck_pending = false;
        let Some(edit) = self.edit.take() else {
            return;
        };
        if keep {
            self.status = format!("Edit cancelled; file kept at {}", edit.local_path.display());
        } else {
            let _ = std::fs::remove_file(&edit.local_path);
        }
    }

    #[cfg(test)]
    pub(crate) fn scan_len(&self) -> usize {
        self.pending_scan.len()
    }

    #[cfg(test)]
    pub(crate) fn push_scan(&mut self, file: PendingFile) {
        self.pending_scan.push_back(file);
    }

    #[cfg(test)]
    pub(crate) fn stage_failed_upload(
        &mut self,
        local: &Path,
        remote: &str,
        site: Option<&ConnectionInfo>,
    ) {
        let mut job = TransferJob::new(
            local.to_string_lossy().to_string(),
            remote,
            TransferDirection::Upload,
        );
        job.delete_source = true;
        if let Some(info) = site.or(self.active_connection.as_ref()) {
            job.stamp_site(info);
        }
        job.last_error = Some("move failed".into());
        self.queue.mark_failed(job);
    }

    #[cfg(test)]
    pub(crate) fn stage_retained_upload(&mut self, local: &Path, remote: &str) {
        let mut job = TransferJob::new(
            local.to_string_lossy().to_string(),
            remote,
            TransferDirection::Upload,
        );
        job.delete_source = true;
        job.source_retained = true;
        job.last_error = Some(COPIED_SOURCE_RETAINED.into());
        if let Some(info) = self.active_connection.as_ref() {
            job.stamp_site(info);
        }
        self.queue.mark_failed(job);
    }

    #[cfg(test)]
    pub(crate) fn active_for_test(&self) -> Option<ConnectionInfo> {
        self.active_connection.clone()
    }

    #[cfg(test)]
    pub(crate) fn switch_site_for_test(&mut self, info: ConnectionInfo) {
        self.active_connection = Some(info);
        self.connected = true;
    }

    #[cfg(test)]
    fn apply_test_editor(&mut self, editor: files::TestEditor) {
        let Some(local) = self.edit.as_ref().map(|edit| edit.local_path.clone()) else {
            return;
        };
        let remote = self.edit.as_ref().map(|edit| edit.remote_path.clone());
        match editor {
            files::TestEditor::Keep => {}
            files::TestEditor::Write(bytes) => {
                let _ = std::fs::write(&local, bytes);
            }
            files::TestEditor::WriteNewer(bytes) => {
                let _ = std::fs::write(&local, bytes);
                if let Some(remote) = remote
                    && let Some(tree) = self.engine.fake()
                {
                    let when = chrono::Utc::now() + chrono::Duration::seconds(60);
                    tree.lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .touch_modified(&remote, when);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_test_editor(&mut self, editor: files::TestEditor) {
        self.test_editor = Some(editor);
    }

    fn file_prompt_field_mut(&mut self) -> Option<&mut TextField> {
        match self.file_prompt.as_mut()? {
            FilePrompt::Create { field, .. }
            | FilePrompt::Rename { field }
            | FilePrompt::Chmod { field, .. }
            | FilePrompt::EditSave { field } => Some(field),
            FilePrompt::Delete { .. }
            | FilePrompt::EditLarge
            | FilePrompt::EditBinary
            | FilePrompt::EditConflict
            | FilePrompt::EditCheckFailed { .. }
            | FilePrompt::CreateCollision { .. }
            | FilePrompt::CreateReplace { .. } => None,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn file_prompt_line(&self) -> Option<String> {
        let prompt = self.file_prompt.as_ref()?;
        Some(match prompt {
            FilePrompt::Create { folder, field } => {
                if *folder {
                    format!("create:folder:{}", field.value)
                } else {
                    format!("create:file:{}", field.value)
                }
            }
            FilePrompt::Rename { field } => format!("fs-rename:{}", field.value),
            FilePrompt::Chmod { field, .. } => format!("chmod:{}", field.value),
            FilePrompt::Delete { jobs } => {
                let names: Vec<String> = jobs.iter().map(|job| job.name.clone()).collect();
                let dirs = jobs.iter().filter(|job| job.is_dir).count();
                format!("confirm:remove {}", files::delete_summary(&names, dirs))
            }
            FilePrompt::EditLarge => {
                let size = self
                    .edit
                    .as_ref()
                    .and_then(|edit| edit.size_bytes)
                    .unwrap_or(0);
                format!("edit-large:{}", files::large_edit_label(size))
            }
            FilePrompt::EditBinary => "edit-binary".to_string(),
            FilePrompt::EditConflict => "edit-conflict".to_string(),
            FilePrompt::EditCheckFailed { path } => format!("edit-check-failed:{path}"),
            FilePrompt::EditSave { field } => format!("edit-save:{}", field.value),
            FilePrompt::CreateCollision { name, .. } => format!("create-collision:{name}"),
            FilePrompt::CreateReplace { name, .. } => format!("create-replace:{name}"),
        })
    }

    fn file_prompt_message(&self) -> Option<String> {
        let prompt = self.file_prompt.as_ref()?;
        Some(match prompt {
            FilePrompt::Create { folder, field } => {
                let kind = if *folder { "folder" } else { "file" };
                format!(
                    "Create {kind}: {}. Tab switches file and folder. Enter creates it. Esc cancels.",
                    field.value
                )
            }
            FilePrompt::Rename { field } => format!(
                "Rename to {}. Enter renames it. Esc cancels.",
                field.value
            ),
            FilePrompt::Chmod { path, field } => {
                format!("chmod {path} mode {}. Enter applies it. Esc cancels.", field.value)
            }
            FilePrompt::Delete { jobs } => {
                let names: Vec<String> = jobs.iter().map(|job| job.name.clone()).collect();
                let dirs = jobs.iter().filter(|job| job.is_dir).count();
                format!(
                    "Delete '{}'? (y/n)",
                    files::delete_summary(&names, dirs)
                )
            }
            FilePrompt::EditLarge => {
                let size = self.edit.as_ref().and_then(|edit| edit.size_bytes).unwrap_or(0);
                format!(
                    "File is {}. Download and edit anyway? (y/n)",
                    files::large_edit_label(size)
                )
            }
            FilePrompt::EditBinary => {
                "This file looks binary. Open it in $EDITOR anyway? (y/n)".to_string()
            }
            FilePrompt::EditConflict => {
                "The remote file changed while you were editing. o overwrite, s skip, r save as, Esc cancel.".to_string()
            }
            FilePrompt::EditCheckFailed { path } => format!(
                "The remote check failed, so nothing was uploaded. Edit kept at {path}. r retry check, s save as, k keep local, o upload anyway."
            ),
            FilePrompt::EditSave { field } => format!(
                "Save edit as {}. Enter uploads it. Esc keeps the local copy.",
                field.value
            ),
            FilePrompt::CreateCollision { name, .. } => format!(
                "'{name}' already exists. c choose another name, o replace, Esc cancel."
            ),
            FilePrompt::CreateReplace { name, .. } => format!(
                "Replace '{name}'? This overwrites the existing file. o overwrite, Esc cancel."
            ),
        })
    }
}

fn selected_name_field(name: &str) -> TextField {
    let mut field = TextField::from_str(name);
    if !name.is_empty() {
        field.anchor = Some(0);
    }
    field
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.poll_jobs();
        self.arm_local_wake(cx);
        #[cfg(test)]
        clear_painted();
        let hits = self.form_hits();
        if self.quit && self.quit_runtime {
            cx.quit();
        }
        let paint = paint_of(&self.palette);
        if self.settings_open && self.page == Page::Help && self.query.trim().is_empty() {
            self.settings_scroll
                .set_offset(point(px(0.0), px(-(self.help_scroll as f32 * 24.0))));
        }
        let row = self.row_h();
        let footer = self.footer_text();
        let busy = self.header_busy_text();
        let badges = self.compare_badges();
        let local_focused = self.pane == Pane::Local;
        let local_visible = self.visible_entries();
        let local_total = local_visible.len();
        let local_window = listing::row_window(local_total, self.local_index, LIST_WINDOW);
        let local_start = local_window.start;
        let entries: Vec<ListedRow> = local_visible[local_window]
            .iter()
            .enumerate()
            .map(|(offset, entry)| {
                let index = local_start + offset;
                let star = if self.marks.contains(&entry.path_key()) {
                    "* "
                } else {
                    ""
                };
                let badge = badges
                    .get(&entry.name)
                    .map(|badge| format!("{} ", badge.label()))
                    .unwrap_or_default();
                ListedRow {
                    index,
                    pointer: local_focused && index == self.local_index,
                    name: format!("{badge}{star}{}", entry.name),
                    size: format_size(entry.size),
                    modified: format_modified(entry.modified),
                    kind: entry.marker().to_string(),
                    selected: index == self.local_index,
                }
            })
            .collect();
        let path_segments = listing::split_local_path(&self.local_cwd);
        let marked = self.marks.len();
        let mut sort_label = if marked > 0 {
            format!(
                "Local  {} {}  {marked} marked",
                self.sort_key.label(),
                if self.sort_asc { "asc" } else { "desc" }
            )
        } else {
            format!(
                "Local  {} {}",
                self.sort_key.label(),
                if self.sort_asc { "asc" } else { "desc" }
            )
        };
        if self.show_compare {
            sort_label.push_str("  ");
            sort_label.push_str(EQUAL_MEANS);
            if self.differences_only {
                sort_label.push_str("  differences");
            }
        }
        let filter_label = self.filter_bar_text();
        let sites: Vec<(usize, String, bool)> = self
            .sites
            .iter()
            .enumerate()
            .map(|(index, site)| {
                (
                    index,
                    format!(
                        "{}  {}@{}:{}  {}",
                        site.name,
                        site.username,
                        site.host,
                        site.port,
                        protocol_label(site.protocol)
                    ),
                    index == self.bookmark_index,
                )
            })
            .collect();
        let pass = mask(&self.password.value);
        let protocol = protocol_label(self.protocol).to_string();
        let remote_marked = self.remote_marks.len();
        let remote_title = if self.connected {
            if remote_marked > 0 {
                format!("Remote  {}  {remote_marked} marked", self.remote_cwd)
            } else {
                format!("Remote  {}", self.remote_cwd)
            }
        } else if remote_marked > 0 {
            format!("Remote  disconnected  {remote_marked} marked")
        } else {
            "Remote  disconnected".to_string()
        };
        let remote_segments = listing::split_remote_path(&self.remote_cwd);
        let remote_focused = self.pane == Pane::Remote;
        let remote_visible = self.remote_rows();
        let remote_total = remote_visible.len();
        let remote_window = listing::row_window(remote_total, self.remote_index, LIST_WINDOW);
        let remote_start = remote_window.start;
        let remote_rows: Vec<ListedRow> = remote_visible[remote_window]
            .iter()
            .enumerate()
            .map(|(offset, entry)| {
                let index = remote_start + offset;
                let kind = if entry.is_dir() { "dir" } else { "file" };
                let star = if self
                    .remote_mark_key(entry)
                    .is_some_and(|key| self.remote_marks.contains(&key))
                {
                    "* "
                } else {
                    ""
                };
                let badge = badges
                    .get(&entry.name)
                    .map(|badge| format!("{} ", badge.label()))
                    .unwrap_or_default();
                ListedRow {
                    index,
                    pointer: remote_focused && index == self.remote_index,
                    name: format!("{badge}{star}{}", entry.name),
                    size: format_size(entry.size),
                    modified: format_modified(entry.modified),
                    kind: kind.to_string(),
                    selected: index == self.remote_index,
                }
            })
            .collect();
        let remote_scroll = self.remote_scroll.clone();
        let host_key = self.host_key.as_ref().map(|prompt| {
            format!(
                "Accept host key {} for {}:{}?{}",
                prompt.fingerprint,
                prompt.host,
                prompt.port,
                if prompt.changed {
                    " The key changed."
                } else {
                    ""
                }
            )
        });
        let toasts: Vec<String> = self
            .toasts
            .iter()
            .map(|notice| notice.message.clone())
            .collect();
        let confirm = self.confirm_quit || self.confirm_disconnect;
        let leave_question = self.leave_question.clone();
        let delete_name = self.confirm_delete.clone();
        let queue_label = format!(
            "Queue  {} pending  {} active  {} failed",
            self.queue.pending.len(),
            self.queue.active.len(),
            self.queue.failed.len()
        );
        let queue_jobs: Vec<(usize, String, bool)> = self
            .queue_rows()
            .into_iter()
            .enumerate()
            .map(|(index, job)| (index, self.queue_row_text(&job), index == self.queue_index))
            .collect();
        let overwrite_label = self.overwrite.as_ref().map(|file| {
            format!(
                "Destination exists: {}. s skip, o overwrite, r rename, a overwrite the rest, n skip the rest, A overwrite newer, N skip newer, t rename newer, Esc abort.",
                xfer::base_name(&file.remote_path)
            )
        });
        let file_prompt = self.file_prompt_message();
        let picker_rows = self.key_picker.as_ref().map(|picker| {
            let rows = picker
                .entries
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    let kind = if entry.is_dir() { "dir" } else { "file" };
                    KeyRow {
                        index,
                        label: format!("{}  {kind}", entry.name),
                        selected: index == picker.index,
                    }
                })
                .collect::<Vec<_>>();
            (picker.cwd.display().to_string(), rows)
        });
        let settings = self.settings_open.then(|| self.settings_view());
        let local_scroll = self.local_scroll.clone();
        let queue_scroll = self.queue_scroll.clone();
        let pane = self.pane;
        let live = self.live_label();
        let button_label = self.connect_button_label();

        let mut list = div()
            .id("local-list")
            .absolute()
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&local_scroll)
            .flex()
            .flex_col()
            .on_scroll(cx.listener(|shell, event: &gpui::ScrollEvent, _, cx| {
                let up = event.delta.pixel_delta(px(16.0)).y > px(0.0);
                shell.pointer_wheel(PointerList::Local, up);
                cx.stop_propagation();
                cx.notify();
            }));
        if local_start > 0 {
            list = list.child(
                div()
                    .id("local-spacer-above")
                    .h(px(row * local_start as f32)),
            );
        }
        for entry in &entries {
            let index = entry.index;
            let on = entry.selected;
            list = list.child(
                div()
                    .id(("local-row", index))
                    .h(px(row))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(on && pane == Pane::Local, |row| row.bg(paint.row))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, event: &MouseDownEvent, _, cx| {
                            shell.pointer_row(
                                PointerList::Local,
                                index,
                                event.modifiers.shift,
                                event.click_count >= 2,
                                cx,
                            );
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(name_size_modified(entry, paint)),
            );
        }
        let local_tail = local_total.saturating_sub(local_start + entries.len());
        if local_tail > 0 {
            list = list.child(
                div()
                    .id("local-spacer-below")
                    .h(px(row * local_tail as f32)),
            );
        }

        let connected = self.connected;
        let bookmarks_collapsed = self.bookmarks_collapsed && connected;
        let offers = self.action_offers();
        let upload_label = self.transfer_label(true);
        let download_label = self.transfer_label(false);
        let name_field = editor_snap(&self.name);
        let host_field = editor_snap(&self.host);
        let port_field = editor_snap(&self.port);
        let user_field = editor_snap(&self.user);
        let pass_field = EditorSnap {
            value: pass.clone(),
            cursor: self.password.cursor,
            selection: self.password.selected_range(),
        };
        let key_field = editor_snap(&self.private_key);
        let path_snap = editor_snap(&self.path);
        let prompt_snap = self.file_prompt_field().map(editor_snap);
        let rename_snap = self.rename_field.as_ref().map(editor_snap);
        let file_delete = matches!(self.file_prompt, Some(FilePrompt::Delete { .. }));

        let mut bookmarks = div().flex().flex_col();
        if sites.is_empty() {
            bookmarks = bookmarks.child(
                div()
                    .h(px(row))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .text_color(paint.secondary)
                    .child("No bookmarks"),
            );
        }
        for (index, label, on) in sites {
            bookmarks = bookmarks.child(
                div()
                    .id(("bookmark", index))
                    .h(px(row))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(on, |row| row.bg(paint.selected))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |shell, event: &MouseDownEvent, _, cx| {
                            if shell.modal_blocks_pointer() {
                                return;
                            }
                            shell.pane = Pane::Bookmarks;
                            shell.bookmark_index = index;
                            if event.click_count >= 2 {
                                shell.fill_from_bookmark();
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(label),
            );
        }

        let mut column = div()
            .id("shell")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|shell, event: &KeyDownEvent, _, cx| {
                shell.on_key_down(event, cx);
            }))
            .on_mouse_move(cx.listener(|shell, event: &MouseMoveEvent, _, cx| {
                let mut changed = false;
                if let Some(list) = shell.scroll_drag {
                    shell.drag_from_y(list, event.position.y);
                    changed = true;
                }
                if shell.field_drag.is_some() && event.dragging() {
                    shell.drag_field_to(event.position.x);
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|shell, _: &gpui::MouseUpEvent, _, cx| {
                    if shell.scroll_drag.take().is_some() || shell.field_drag.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(paint.base)
            .text_color(paint.text)
            .text_size(px(13.0))
            .child(header_bar(&live, busy.as_deref(), paint))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .flex()
                            .flex_col()
                            .border_r_1()
                            .border_color(if pane == Pane::Local {
                                paint.active
                            } else {
                                paint.border
                            })
                            .child(local_path_bar(cx, &path_segments, &sort_label, row, paint))
                            .when(!filter_label.is_empty(), |column| {
                                column.child(
                                    div()
                                        .h(px(row))
                                        .px(px(8.0))
                                        .flex()
                                        .items_center()
                                        .text_color(paint.secondary)
                                        .child(filter_label.clone()),
                                )
                            })
                            .child(column_header(row, paint))
                            .child(
                                div()
                                    .flex_1()
                                    .min_h(px(0.0))
                                    .flex()
                                    .flex_row()
                                    .child(div().flex_1().relative().child(list))
                                    .child(scroll_rail(cx, PointerList::Local, paint)),
                            ),
                    )
                    .child(remote_column(
                        cx,
                        RemoteColumn {
                            title: &remote_title,
                            segments: &remote_segments,
                            rows: &remote_rows,
                            row_start: remote_start,
                            row_total: remote_total,
                            offers: &offers,
                            upload: &upload_label,
                            download: &download_label,
                            row_h: row,
                            paint,
                            pane,
                            scroll: &remote_scroll,
                        },
                    ))
                    .child(bookmark_side(
                        window,
                        cx,
                        bookmarks,
                        Side {
                            collapsed: bookmarks_collapsed,
                            connected,
                            fields: &ConnectFields {
                                name: &name_field,
                                host: &host_field,
                                port: &port_field,
                                user: &user_field,
                                pass: &pass_field,
                                key: &key_field,
                                protocol: &protocol,
                                path: &path_snap,
                                offers: &offers,
                            },
                            hits: &hits,
                            button: button_label,
                            chrome: Chrome { row, paint, pane },
                        },
                    )),
            );
        for (index, message) in toasts.iter().enumerate() {
            column = column.child(
                div()
                    .absolute()
                    .bottom(px(row + 8.0 + (index as f32 * 28.0)))
                    .right(px(12.0))
                    .px(px(8.0))
                    .h(px(24.0))
                    .flex()
                    .items_center()
                    .bg(paint.raised)
                    .border_1()
                    .border_color(paint.border)
                    .child(message.clone()),
            );
        }
        if confirm {
            column = column.child(confirm_box(cx, &leave_question, paint));
        }
        if let Some(message) = host_key {
            column = column.child(host_key_box(cx, &message, paint));
        }
        if let Some(name) = delete_name {
            column = column.child(delete_box(cx, &name, paint));
        }
        if let Some(message) = overwrite_label {
            column = column.child(overwrite_box(cx, &message, paint));
        }
        if let Some(snap) = &rename_snap {
            column = column.child(rename_box(window, cx, snap, hits.rename.clone(), paint));
        }
        if let Some(message) = file_prompt {
            column = column.child(file_prompt_box(
                window,
                cx,
                &message,
                prompt_snap.as_ref(),
                file_delete,
                hits.prompt.clone(),
                paint,
            ));
        }
        if let Some((cwd, rows)) = picker_rows {
            column = column.child(key_picker_box(cx, &cwd, &rows, paint, &self.key_scroll));
        }
        if let Some(settings) = settings {
            column = column.child(settings_panel(
                cx,
                &settings,
                row,
                paint,
                &self.settings_scroll,
            ));
        }
        column
            .child(queue_strip(
                cx,
                &queue_label,
                &queue_jobs,
                row,
                paint,
                pane,
                &queue_scroll,
            ))
            .child(
                div()
                    .h(px(CHROME_PX))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .border_t_1()
                    .border_color(paint.border)
                    .bg(paint.panel)
                    .text_color(paint.secondary)
                    .child(footer),
            )
    }
}

struct SettingsView {
    page_name: String,
    nav_on: Option<usize>,
    hint: String,
    reduced: String,
    session_focus: usize,
    theme_rows: Vec<(usize, String, bool)>,
    editor: bool,
    direct_editor: bool,
    editor_rows: Vec<(usize, String, bool)>,
    hex: String,
    source: String,
    save_to: String,
    density: String,
    vim: String,
    window_row: usize,
    session: Vec<String>,
    help: Vec<String>,
    query: String,
}

impl Shell {
    fn settings_view(&self) -> SettingsView {
        let page_name = if !self.query.trim().is_empty() {
            "Results".to_string()
        } else {
            self.page.name().to_string()
        };
        let mut theme_rows = Vec::new();
        let mut editor_rows = Vec::new();
        let mut hex = String::new();
        if let Some(editor) = &self.editor {
            for (index, field) in editor.fields.iter().enumerate() {
                let color = editor
                    .palette
                    .get(field.key)
                    .map(|color| color.to_hex())
                    .unwrap_or_else(|| "#000000".to_string());
                editor_rows.push((
                    index,
                    format!("{} {color}", field.key),
                    index == editor.selected,
                ));
            }
            hex = editor.hex_draft.clone();
        } else if let Some(picker) = &self.picker {
            for (index, row) in picker.rows.iter().enumerate() {
                theme_rows.push((index, theme_row_label(row), index == picker.selected));
            }
        }
        let word = match self.save_target() {
            ThemeSaveTarget::Global => "Global",
            ThemeSaveTarget::Local => "Local",
        };
        SettingsView {
            page_name,
            nav_on: self.query.trim().is_empty().then_some(self.page.index()),
            hint: self.settings_hint(),
            reduced: format!(
                "Reduced motion {}",
                if self.gui.reduced_motion { "on" } else { "off" }
            ),
            session_focus: self.session_focus_index(),
            theme_rows,
            editor: self.editor.is_some(),
            direct_editor: self.direct_editor,
            editor_rows,
            hex,
            source: self.theme_label.clone(),
            save_to: format!("Save to {word}"),
            density: format!("Density {}", self.gui.density.label()),
            vim: format!("Vim keys {}", if self.gui.vim_keys { "on" } else { "off" }),
            window_row: self.window_row,
            session: self.session_rows(),
            help: shortcuts::lines(),
            query: self.query.clone(),
        }
    }
}

#[derive(Clone, Copy)]
struct Paint {
    base: gpui::Hsla,
    panel: gpui::Hsla,
    text: gpui::Hsla,
    secondary: gpui::Hsla,
    border: gpui::Hsla,
    selected: gpui::Hsla,
    /// Row fill that stays distinct from the pane it sits on.
    row: gpui::Hsla,
    active: gpui::Hsla,
    raised: gpui::Hsla,
}

fn paint_of(palette: &Palette) -> Paint {
    let base = rgb_key(palette, "base_background", Rgb::new(0x11, 0x11, 0x18));
    let panel = rgb_key(palette, "body_background", Rgb::new(0x16, 0x16, 0x20));
    let selected = rgb_key(palette, "selected_background", Rgb::new(0x20, 0x60, 0xA0));
    Paint {
        base: hsla(base),
        panel: hsla(panel),
        text: hsla_key(palette, "text_primary", Rgb::new(0xF5, 0xF6, 0xF7)),
        secondary: hsla_key(palette, "text_secondary", Rgb::new(0xB0, 0xB4, 0xBA)),
        border: hsla_key(palette, "border_default", Rgb::new(0x3A, 0x3A, 0x44)),
        selected: hsla(selected),
        row: hsla(distinct_row(base, panel, selected)),
        active: hsla_key(palette, "border_active", Rgb::new(0x64, 0xB4, 0xF5)),
        raised: hsla_key(palette, "modal_background", Rgb::new(0x1C, 0x1C, 0x28)),
    }
}

fn rgb_key(palette: &Palette, key: &str, fallback: Rgb) -> Rgb {
    palette.get(key).unwrap_or(fallback)
}

/// Use the other pane fill when the theme's selected color matches one of them.
fn distinct_row(base: Rgb, body: Rgb, selected: Rgb) -> Rgb {
    if selected == base && body != base {
        body
    } else if selected == body {
        base
    } else {
        selected
    }
}

fn hsla_key(palette: &Palette, key: &str, fallback: Rgb) -> gpui::Hsla {
    hsla(palette.get(key).unwrap_or(fallback))
}

fn hsla(color: Rgb) -> gpui::Hsla {
    gpui::Rgba {
        r: f32::from(color.r) / 255.0,
        g: f32::from(color.g) / 255.0,
        b: f32::from(color.b) / 255.0,
        a: 1.0,
    }
    .into()
}

fn local_path_bar(
    cx: &mut Context<Shell>,
    segments: &[listing::PathSegment],
    sort_label: &str,
    row: f32,
    paint: Paint,
) -> gpui::Div {
    let mut bar = div()
        .h(px(row))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .overflow_hidden()
        .border_b_1()
        .border_color(paint.border)
        .child(
            div()
                .font_weight(FontWeight::BOLD)
                .mr(px(8.0))
                .child(sort_label.to_string()),
        );
    for (index, segment) in segments.iter().enumerate() {
        if index > 0 && segments[index - 1].label != "/" {
            bar = bar.child(div().text_color(paint.secondary).child("/"));
        }
        let label = segment.label.clone();
        bar = bar.child(
            div()
                .id(("path-seg", index))
                .cursor_pointer()
                .child(label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, event: &MouseDownEvent, _, cx| {
                        if shell.modal_blocks_pointer() {
                            return;
                        }
                        shell.activate_path_segment(index, event.click_count >= 2);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ),
        );
    }
    bar
}

fn header_bar(identity: &str, busy: Option<&str>, paint: Paint) -> gpui::Div {
    let mut bar = div()
        .h(px(CHROME_PX))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .bg(paint.raised)
        .border_b_1()
        .border_color(paint.border)
        .child(div().font_weight(FontWeight::BOLD).child("dd_ftp"));
    if let Some(busy) = busy {
        bar = bar.child(busy.to_string());
    }
    bar.child(div().flex_1()).child(
        div()
            .text_color(paint.secondary)
            .overflow_hidden()
            .whitespace_nowrap()
            .child(shown(identity.to_string())),
    )
}

struct ListedRow {
    index: usize,
    pointer: bool,
    name: String,
    size: String,
    modified: String,
    kind: String,
    selected: bool,
}

fn name_size_modified(row: &ListedRow, paint: Paint) -> gpui::Div {
    let prefix = if row.pointer { "▶ " } else { "  " };
    div()
        .flex_1()
        .min_w(px(0.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .overflow_hidden()
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(shown(format!("{prefix}{}", row.name))),
        )
        .child(
            div()
                .w(px(56.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .flex()
                .justify_end()
                .text_color(paint.secondary)
                .child(row.size.clone()),
        )
        .child(
            div()
                .w(px(132.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(paint.secondary)
                .child(row.modified.clone()),
        )
        .child(
            div()
                .w(px(36.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(paint.secondary)
                .child(row.kind.clone()),
        )
}

fn column_header(row_h: f32, paint: Paint) -> gpui::Div {
    let header = ListedRow {
        index: 0,
        pointer: false,
        name: "Name".to_string(),
        size: "Size".to_string(),
        modified: "Modified".to_string(),
        kind: String::new(),
        selected: false,
    };
    div()
        .h(px(row_h))
        .px(px(8.0))
        .flex()
        .items_center()
        .font_weight(FontWeight::BOLD)
        .text_color(paint.secondary)
        .border_b_1()
        .border_color(paint.border)
        .child(name_size_modified(&header, paint))
}

struct EditorSnap {
    value: String,
    cursor: usize,
    selection: Option<(usize, usize)>,
}

fn editor_snap(field: &TextField) -> EditorSnap {
    EditorSnap {
        value: field.value.clone(),
        cursor: field.cursor,
        selection: field.selected_range(),
    }
}

struct ConnectFields<'a> {
    name: &'a EditorSnap,
    host: &'a EditorSnap,
    port: &'a EditorSnap,
    user: &'a EditorSnap,
    pass: &'a EditorSnap,
    key: &'a EditorSnap,
    protocol: &'a str,
    path: &'a EditorSnap,
    offers: &'a [&'static str],
}

#[derive(Clone, Copy)]
struct Chrome {
    row: f32,
    paint: Paint,
    pane: Pane,
}

struct Side<'a> {
    collapsed: bool,
    connected: bool,
    fields: &'a ConnectFields<'a>,
    hits: &'a FormHits,
    button: &'a str,
    chrome: Chrome,
}

struct FieldSpec<'a> {
    label: &'a str,
    which: Pane,
    slot: FieldSlot,
    snap: &'a EditorSnap,
    hit: Rc<FieldHit>,
}

struct Measured<'a> {
    value: &'a str,
    slot: FieldSlot,
    focused: bool,
    cursor: usize,
    selection: Option<(usize, usize)>,
    hit: Rc<FieldHit>,
    paint: Paint,
}

fn snap_measured<'a>(
    snap: &'a EditorSnap,
    slot: FieldSlot,
    focused: bool,
    hit: Rc<FieldHit>,
    paint: Paint,
) -> Measured<'a> {
    Measured {
        value: &snap.value,
        slot,
        focused,
        cursor: snap.cursor,
        selection: snap.selection,
        hit,
        paint,
    }
}

fn bookmark_side(
    window: &mut Window,
    cx: &mut Context<Shell>,
    bookmarks: gpui::Div,
    side: Side<'_>,
) -> gpui::Div {
    let paint = side.chrome.paint;
    if side.collapsed {
        return div()
            .w(px(28.0))
            .h_full()
            .flex()
            .flex_col()
            .bg(paint.panel)
            .child(action_button(
                cx,
                "show-bookmarks",
                "Show bookmarks".to_string(),
                "Show bookmarks",
                paint,
            ));
    }
    let mut header = div()
        .h(px(side.chrome.row))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .font_weight(FontWeight::BOLD)
        .child("Bookmarks".to_string());
    if side.connected {
        header = header.child(div().flex_1()).child(action_button(
            cx,
            "hide-bookmarks",
            "Hide bookmarks".to_string(),
            "Hide bookmarks",
            paint,
        ));
    }
    div()
        .w(px(BOOKMARK_COLUMN))
        .h_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(paint.panel)
        .child(header)
        .child(
            div()
                .id("bookmarks")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .child(bookmarks),
        )
        .child(connect_form(window, cx, side))
}

fn connect_form(window: &mut Window, cx: &mut Context<Shell>, side: Side<'_>) -> gpui::Div {
    let Side {
        fields,
        hits,
        button,
        chrome,
        ..
    } = side;
    let paint = chrome.paint;
    let row = chrome.row;
    let pane = chrome.pane;
    let field = |label, which, slot, snap, hit| FieldSpec {
        label,
        which,
        slot,
        snap,
        hit,
    };
    let mut form = div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .p(px(8.0))
        .border_t_1()
        .border_color(paint.border)
        .child(field_row(
            window,
            cx,
            field(
                "Name",
                Pane::Name,
                FieldSlot::Name,
                fields.name,
                hits.name.clone(),
            ),
            chrome,
        ))
        .child(field_row(
            window,
            cx,
            field(
                "Host",
                Pane::Host,
                FieldSlot::Host,
                fields.host,
                hits.host.clone(),
            ),
            chrome,
        ))
        .child(field_row(
            window,
            cx,
            field(
                "Port",
                Pane::Port,
                FieldSlot::Port,
                fields.port,
                hits.port.clone(),
            ),
            chrome,
        ))
        .child(field_row(
            window,
            cx,
            field(
                "User",
                Pane::User,
                FieldSlot::User,
                fields.user,
                hits.user.clone(),
            ),
            chrome,
        ))
        .child(field_row(
            window,
            cx,
            field(
                "Password",
                Pane::Password,
                FieldSlot::Password,
                fields.pass,
                hits.password.clone(),
            ),
            chrome,
        ))
        .child(field_row(
            window,
            cx,
            field(
                "Private key",
                Pane::Key,
                FieldSlot::Key,
                fields.key,
                hits.key.clone(),
            ),
            chrome,
        ))
        .child(plain_row(
            cx,
            "Protocol",
            fields.protocol,
            Pane::Protocol,
            pane,
            row,
            paint,
        ))
        .child(field_row(
            window,
            cx,
            field(
                "Path",
                Pane::Path,
                FieldSlot::Path,
                fields.path,
                hits.path.clone(),
            ),
            chrome,
        ));
    for (index, offer) in fields.offers.iter().enumerate() {
        form = form.child(action_button(
            cx,
            ("form-offer", index),
            (*offer).to_string(),
            offer,
            paint,
        ));
    }
    form.child(
        div()
            .id("connect-button")
            .h(px(row))
            .px(px(8.0))
            .mt(px(4.0))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(paint.selected)
            .child(button.to_string())
            .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| {
                if !shell.modal_blocks_pointer() {
                    shell.connect_or_disconnect(cx);
                }
                cx.stop_propagation();
                cx.notify();
            })),
    )
}

fn action_button(
    cx: &mut Context<Shell>,
    id: impl Into<gpui::ElementId>,
    text: String,
    action: &'static str,
    paint: Paint,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(28.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .cursor_pointer()
        .bg(paint.raised)
        .border_1()
        .border_color(paint.border)
        .child(shown(text))
        .on_click(cx.listener(move |shell, _: &ClickEvent, _, cx| {
            shell.press_labeled(action, cx);
            cx.stop_propagation();
            cx.notify();
        }))
}

fn plain_row(
    cx: &mut Context<Shell>,
    label: &str,
    value: &str,
    which: Pane,
    current: Pane,
    row: f32,
    paint: Paint,
) -> gpui::Stateful<gpui::Div> {
    let on = current == which;
    div()
        .id(label.to_string())
        .h(px(row))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .cursor_pointer()
        .when(on, |row| row.bg(paint.selected))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _: &MouseDownEvent, _, cx| {
                shell.pane = which;
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .child(
            div()
                .w(px(96.0))
                .text_color(paint.secondary)
                .child(label.to_string()),
        )
        .child(value.to_string())
}

fn field_row(
    window: &mut Window,
    cx: &mut Context<Shell>,
    field: FieldSpec<'_>,
    chrome: Chrome,
) -> gpui::Stateful<gpui::Div> {
    let on = chrome.pane == field.which;
    let which = field.which;
    div()
        .id(field.label.to_string())
        .h(px(chrome.row))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .cursor_pointer()
        .when(on, |row| row.bg(chrome.paint.selected))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, _: &MouseDownEvent, _, cx| {
                shell.pane = which;
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .child(
            div()
                .w(px(96.0))
                .text_color(chrome.paint.secondary)
                .child(field.label.to_string()),
        )
        .child(measured_value(
            window,
            cx,
            snap_measured(field.snap, field.slot, on, field.hit, chrome.paint),
        ))
}

/// Glyph boundaries for `text` at the field font. Empty text is a single origin.
fn measure_text(window: &Window, text: &str) -> Vec<f32> {
    if text.is_empty() {
        return vec![0.0];
    }
    let run = TextRun {
        len: text.len(),
        font: font(".SystemUIFont"),
        color: gpui::Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let layout = window
        .text_system()
        .layout_line(text, px(FIELD_FONT), &[run], None);
    crate::caret::char_bounds(text, |byte| f32::from(layout.x_for_index(byte)))
}

fn measured_value(
    window: &mut Window,
    cx: &mut Context<Shell>,
    measured: Measured<'_>,
) -> gpui::Stateful<gpui::Div> {
    let Measured {
        value,
        slot,
        focused,
        cursor,
        selection,
        hit,
        paint,
    } = measured;
    let bounds = measure_text(window, value);
    *hit.bounds.borrow_mut() = bounds.clone();
    let caret_x = bounds.get(cursor).copied().unwrap_or(0.0);
    let highlight = selection.and_then(|(lo, hi)| {
        let left = *bounds.get(lo)?;
        let right = *bounds.get(hi)?;
        Some((left, (right - left).max(0.0)))
    });
    let origin = hit.clone();
    let mut value_el = div()
        .id(field_value_id(slot))
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .relative()
        .child(
            canvas(
                move |bounds, _, _| {
                    origin.origin_x.set(f32::from(bounds.origin.x));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        );
    if focused && let Some((left, width)) = highlight {
        value_el = value_el.child(
            div()
                .absolute()
                .left(px(left))
                .top(px(0.0))
                .w(px(width))
                .h_full()
                .bg(paint.selected),
        );
    }
    if focused {
        value_el = value_el.child(
            div()
                .absolute()
                .left(px(caret_x))
                .top(px(4.0))
                .w(px(1.0))
                .h(px(16.0))
                .bg(paint.text),
        );
    }
    value_el.child(value.to_string()).on_mouse_down(
        MouseButton::Left,
        cx.listener(move |shell, event: &MouseDownEvent, _, cx| {
            shell.click_field(slot, f32::from(event.position.x), event.modifiers.shift);
            cx.stop_propagation();
            cx.notify();
        }),
    )
}

fn remote_actions(
    cx: &mut Context<Shell>,
    offers: &[&'static str],
    upload: &str,
    download: &str,
    paint: Paint,
) -> gpui::Div {
    let mut row = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .gap(px(4.0))
        .px(px(8.0))
        .py(px(4.0));
    for (index, offer) in offers.iter().enumerate() {
        row = row.child(action_button(
            cx,
            ("remote-offer", index),
            (*offer).to_string(),
            offer,
            paint,
        ));
    }
    row.child(action_button(
        cx,
        "remote-upload",
        upload.to_string(),
        "Upload",
        paint,
    ))
    .child(action_button(
        cx,
        "remote-download",
        download.to_string(),
        "Download",
        paint,
    ))
}

fn field_value_id(slot: FieldSlot) -> &'static str {
    match slot {
        FieldSlot::Name => "field-name",
        FieldSlot::Host => "field-host",
        FieldSlot::Port => "field-port",
        FieldSlot::User => "field-user",
        FieldSlot::Password => "field-pass",
        FieldSlot::Key => "field-key",
        FieldSlot::Path => "field-path",
        FieldSlot::Prompt => "field-prompt",
        FieldSlot::Rename => "field-rename",
    }
}

struct RemoteColumn<'a> {
    title: &'a str,
    segments: &'a [listing::PathSegment],
    rows: &'a [ListedRow],
    row_start: usize,
    row_total: usize,
    offers: &'a [&'static str],
    upload: &'a str,
    download: &'a str,
    row_h: f32,
    paint: Paint,
    pane: Pane,
    scroll: &'a ScrollHandle,
}

fn remote_column(cx: &mut Context<Shell>, column: RemoteColumn<'_>) -> gpui::Div {
    let RemoteColumn {
        title,
        segments,
        rows,
        row_start,
        row_total,
        offers,
        upload,
        download,
        row_h: row,
        paint,
        pane,
        scroll,
    } = column;
    let mut list = div()
        .id("remote-list")
        .absolute()
        .size_full()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .flex()
        .flex_col()
        .on_scroll(cx.listener(|shell, event: &gpui::ScrollEvent, _, cx| {
            let up = event.delta.pixel_delta(px(16.0)).y > px(0.0);
            shell.pointer_wheel(PointerList::Remote, up);
            cx.stop_propagation();
            cx.notify();
        }));
    if row_start > 0 {
        list = list.child(
            div()
                .id("remote-spacer-above")
                .h(px(row * row_start as f32)),
        );
    }
    for row_entry in rows {
        let index = row_entry.index;
        let on = row_entry.selected;
        list = list.child(
            div()
                .id(("remote-row", index))
                .h(px(row))
                .px(px(8.0))
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .cursor_pointer()
                .when(on && pane == Pane::Remote, |row| row.bg(paint.row))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, event: &MouseDownEvent, _, cx| {
                        shell.pointer_row(
                            PointerList::Remote,
                            index,
                            event.modifiers.shift,
                            event.click_count >= 2,
                            cx,
                        );
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(name_size_modified(row_entry, paint)),
        );
    }
    let remote_tail = row_total.saturating_sub(row_start + rows.len());
    if remote_tail > 0 {
        list = list.child(
            div()
                .id("remote-spacer-below")
                .h(px(row * remote_tail as f32)),
        );
    }
    div()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .flex()
        .flex_col()
        .border_r_1()
        .border_color(if pane == Pane::Remote {
            paint.active
        } else {
            paint.border
        })
        .child(remote_path_bar(cx, segments, row, paint))
        .child(
            div()
                .h(px(row))
                .px(px(8.0))
                .flex()
                .items_center()
                .font_weight(FontWeight::BOLD)
                .child(title.to_string()),
        )
        .child(remote_actions(cx, offers, upload, download, paint))
        .child(column_header(row, paint))
        .child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_row()
                .child(div().flex_1().relative().child(list))
                .child(scroll_rail(cx, PointerList::Remote, paint)),
        )
}

fn remote_path_bar(
    cx: &mut Context<Shell>,
    segments: &[listing::PathSegment],
    row: f32,
    paint: Paint,
) -> gpui::Div {
    let mut bar = div()
        .h(px(row))
        .px(px(8.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.0))
        .overflow_hidden()
        .border_b_1()
        .border_color(paint.border);
    for (index, segment) in segments.iter().enumerate() {
        if index > 0 && segments[index - 1].label != "/" {
            bar = bar.child(div().text_color(paint.secondary).child("/"));
        }
        let label = segment.label.clone();
        bar = bar.child(
            div()
                .id(("remote-path", index))
                .cursor_pointer()
                .child(label)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, event: &MouseDownEvent, _, cx| {
                        if shell.modal_blocks_pointer() {
                            return;
                        }
                        shell.activate_remote_segment(index, event.click_count >= 2, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ),
        );
    }
    bar
}

fn scroll_rail(
    cx: &mut Context<Shell>,
    list: PointerList,
    paint: Paint,
) -> gpui::Stateful<gpui::Div> {
    let id = match list {
        PointerList::Local => "local-rail",
        PointerList::Remote => "remote-rail",
        PointerList::Queue => "queue-rail",
        PointerList::Help => "help-rail",
        PointerList::KeyPicker => "key-rail",
    };
    div()
        .id(id)
        .w(px(10.0))
        .h_full()
        .bg(paint.panel)
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |shell, event: &MouseDownEvent, _, cx| {
                shell.scroll_drag = Some(list);
                shell.drag_from_y(list, event.position.y);
                cx.stop_propagation();
                cx.notify();
            }),
        )
}

fn field_slot_for(pane: Pane) -> Option<FieldSlot> {
    match pane {
        Pane::Name => Some(FieldSlot::Name),
        Pane::Host => Some(FieldSlot::Host),
        Pane::Port => Some(FieldSlot::Port),
        Pane::User => Some(FieldSlot::User),
        Pane::Password => Some(FieldSlot::Password),
        Pane::Key => Some(FieldSlot::Key),
        Pane::Path => Some(FieldSlot::Path),
        _ => None,
    }
}

fn host_key_box(cx: &mut Context<Shell>, message: &str, paint: Paint) -> gpui::Stateful<gpui::Div> {
    div()
        .id("host-key")
        .absolute()
        .top(px(80.0))
        .left(px(80.0))
        .w(px(480.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .bg(paint.raised)
        .border_1()
        .border_color(paint.border)
        .occlude()
        .on_click(cx.listener(|_shell, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
        }))
        .child(message.to_string())
        .child("y accepts and appends known_hosts. n or Esc rejects.")
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(action_button(
                    cx,
                    "host-key-accept",
                    "Accept".to_string(),
                    "Accept",
                    paint,
                ))
                .child(action_button(
                    cx,
                    "host-key-reject",
                    "Reject".to_string(),
                    "Reject",
                    paint,
                )),
        )
}

fn queue_strip(
    cx: &mut Context<Shell>,
    title: &str,
    rows: &[(usize, String, bool)],
    row_h: f32,
    paint: Paint,
    pane: Pane,
    scroll: &ScrollHandle,
) -> gpui::Stateful<gpui::Div> {
    let mut list = div()
        .id("queue")
        .flex()
        .flex_col()
        .max_h(px(row_h * 4.0))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .on_scroll(cx.listener(|shell, event: &gpui::ScrollEvent, _, cx| {
            let up = event.delta.pixel_delta(px(16.0)).y > px(0.0);
            shell.pointer_wheel(PointerList::Queue, up);
            cx.stop_propagation();
            cx.notify();
        }));
    for (index, label, on) in rows {
        let index = *index;
        list = list.child(
            div()
                .id(("queue-row", index))
                .h(px(row_h))
                .px(px(8.0))
                .flex()
                .items_center()
                .cursor_pointer()
                .when(*on && pane == Pane::Queue, |row| row.bg(paint.row))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, event: &MouseDownEvent, _, cx| {
                        shell.pointer_row(
                            PointerList::Queue,
                            index,
                            event.modifiers.shift,
                            false,
                            cx,
                        );
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(label.clone()),
        );
    }
    div()
        .id("queue-strip")
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(if pane == Pane::Queue {
            paint.active
        } else {
            paint.border
        })
        .bg(paint.panel)
        .child(
            div()
                .h(px(row_h))
                .px(px(8.0))
                .flex()
                .items_center()
                .font_weight(FontWeight::BOLD)
                .child(title.to_string()),
        )
        .child(div().flex().flex_row().child(list).child(scroll_rail(
            cx,
            PointerList::Queue,
            paint,
        )))
}

fn type_prompt_field(key: &str, field: &mut TextField) {
    match key {
        "backspace" => field.backspace(),
        "delete" => field.delete(),
        _ => {
            if let Some(ch) = typed_char(key) {
                field.insert_char(ch);
            }
        }
    }
}

fn file_prompt_box(
    window: &mut Window,
    cx: &mut Context<Shell>,
    message: &str,
    field: Option<&EditorSnap>,
    delete_buttons: bool,
    hit: Rc<FieldHit>,
    paint: Paint,
) -> gpui::Stateful<gpui::Div> {
    let mut box_el = div()
        .id("file-prompt")
        .absolute()
        .top(px(80.0))
        .left(px(80.0))
        .w(px(560.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .bg(paint.raised)
        .border_1()
        .border_color(paint.border)
        .occlude()
        .on_click(cx.listener(|_shell, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
        }))
        .child(message.to_string());
    if let Some(field) = field {
        box_el = box_el.child(measured_value(
            window,
            cx,
            snap_measured(field, FieldSlot::Prompt, true, hit, paint),
        ));
    }
    if delete_buttons {
        box_el = box_el.child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(action_button(
                    cx,
                    "file-delete",
                    "Delete".to_string(),
                    "Delete",
                    paint,
                ))
                .child(action_button(
                    cx,
                    "file-cancel",
                    "Cancel".to_string(),
                    "Cancel",
                    paint,
                )),
        );
    }
    box_el
}

fn overwrite_box(
    cx: &mut Context<Shell>,
    message: &str,
    paint: Paint,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id("overwrite")
        .absolute()
        .top(px(80.0))
        .left(px(80.0))
        .w(px(520.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .bg(paint.raised)
        .border_1()
        .border_color(paint.border)
        .occlude()
        .on_click(cx.listener(|_shell, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
        }))
        .child(message.to_string())
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(action_button(
                    cx,
                    "overwrite-skip",
                    "Skip".to_string(),
                    "Skip",
                    paint,
                ))
                .child(action_button(
                    cx,
                    "overwrite-replace",
                    "Overwrite".to_string(),
                    "Overwrite",
                    paint,
                ))
                .child(action_button(
                    cx,
                    "overwrite-rename",
                    "Rename".to_string(),
                    "Rename",
                    paint,
                ))
                .child(action_button(
                    cx,
                    "overwrite-abort",
                    "Abort".to_string(),
                    "Abort",
                    paint,
                )),
        )
}

fn rename_box(
    window: &mut Window,
    cx: &mut Context<Shell>,
    field: &EditorSnap,
    hit: Rc<FieldHit>,
    paint: Paint,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id("overwrite-rename")
        .absolute()
        .top(px(120.0))
        .left(px(80.0))
        .w(px(420.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .bg(paint.raised)
        .border_1()
        .border_color(paint.border)
        .occlude()
        .on_click(cx.listener(|_shell, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
        }))
        .child("Rename to")
        .child(measured_value(
            window,
            cx,
            snap_measured(field, FieldSlot::Rename, true, hit, paint),
        ))
        .child("Enter saves the name. Esc returns to the overwrite prompt.")
}

fn delete_box(cx: &mut Context<Shell>, name: &str, paint: Paint) -> gpui::Stateful<gpui::Div> {
    div()
        .id("confirm-delete")
        .absolute()
        .top(px(80.0))
        .left(px(80.0))
        .w(px(420.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .bg(paint.raised)
        .border_1()
        .border_color(paint.border)
        .occlude()
        .on_click(cx.listener(|_shell, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
        }))
        .child(format!("Delete bookmark '{name}'?"))
        .child("y deletes it. n or Esc cancels.")
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(action_button(
                    cx,
                    "bookmark-delete",
                    "Delete".to_string(),
                    "Delete",
                    paint,
                ))
                .child(action_button(
                    cx,
                    "bookmark-cancel",
                    "Cancel".to_string(),
                    "Cancel",
                    paint,
                )),
        )
}

fn key_picker_box(
    cx: &mut Context<Shell>,
    cwd: &str,
    rows: &[KeyRow],
    paint: Paint,
    scroll: &ScrollHandle,
) -> gpui::Stateful<gpui::Div> {
    let mut list = div()
        .id("key-list")
        .flex()
        .flex_col()
        .overflow_y_scroll()
        .max_h(px(240.0))
        .track_scroll(scroll)
        .on_scroll(cx.listener(|shell, event: &gpui::ScrollEvent, _, cx| {
            let up = event.delta.pixel_delta(px(16.0)).y > px(0.0);
            shell.pointer_wheel(PointerList::KeyPicker, up);
            cx.stop_propagation();
            cx.notify();
        }));
    for row in rows {
        let index = row.index;
        list = list.child(
            div()
                .id(("key-row", index))
                .h(px(22.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .cursor_pointer()
                .when(row.selected, |row| row.bg(paint.selected))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |shell, event: &MouseDownEvent, _, cx| {
                        shell.pointer_row(
                            PointerList::KeyPicker,
                            index,
                            false,
                            event.click_count >= 2,
                            cx,
                        );
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(row.label.clone()),
        );
    }
    div()
        .id("key-picker")
        .absolute()
        .top(px(64.0))
        .left(px(64.0))
        .w(px(480.0))
        .max_h(px(360.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .bg(paint.raised)
        .border_1()
        .border_color(paint.border)
        .occlude()
        .on_click(cx.listener(|_shell, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
        }))
        .child(format!("Private key  {cwd}"))
        .child(list)
        .child("Enter selects a file. Esc closes.")
}

fn confirm_box(cx: &mut Context<Shell>, question: &str, paint: Paint) -> gpui::Stateful<gpui::Div> {
    div()
        .id("confirm-quit")
        .absolute()
        .top(px(80.0))
        .left(px(80.0))
        .w(px(420.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .bg(paint.raised)
        .border_1()
        .border_color(paint.border)
        .occlude()
        .on_click(cx.listener(|_shell, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
        }))
        .child(question.to_string())
        .child("Enter confirms. Esc cancels. A bare q does not quit.")
}

fn settings_panel(
    cx: &mut Context<Shell>,
    settings: &SettingsView,
    row: f32,
    paint: Paint,
    scroll: &ScrollHandle,
) -> gpui::Stateful<gpui::Div> {
    let mut nav = div()
        .w(px(200.0))
        .h_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .border_r_1()
        .border_color(paint.border)
        .child(
            div()
                .id("settings-search")
                .h(px(36.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .cursor_pointer()
                .text_color(paint.secondary)
                .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| {
                    shell.query_on = true;
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(if settings.query.is_empty() {
                    "Search".to_string()
                } else {
                    settings.query.clone()
                }),
        );
    for (index, label) in PAGE_NAMES.iter().enumerate() {
        let on = settings.nav_on == Some(index);
        let mark = if on { ">" } else { " " };
        nav = nav.child(
            div()
                .id(("settings-nav", index))
                .h(px(32.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .cursor_pointer()
                .when(on, |row| row.bg(paint.selected))
                .on_click(cx.listener(move |shell, _: &ClickEvent, _, cx| {
                    shell.page = Page::from_index(index);
                    shell.query.clear();
                    shell.query_on = false;
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(format!("{mark} {label}")),
        );
    }

    let mut scroll_el = div()
        .id("settings-scroll")
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .on_scroll(cx.listener(|shell, event: &gpui::ScrollEvent, _, cx| {
            if shell.page == Page::Help && shell.query.trim().is_empty() {
                let up = event.delta.pixel_delta(px(16.0)).y > px(0.0);
                shell.pointer_wheel(PointerList::Help, up);
                cx.stop_propagation();
                cx.notify();
            }
        }));
    if settings.page_name == "Themes" && !settings.editor {
        for (index, label, on) in &settings.theme_rows {
            let index = *index;
            scroll_el = scroll_el.child(
                div()
                    .id(("theme-row", index))
                    .h(px(28.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(*on, |row| row.bg(paint.selected))
                    .on_click(cx.listener(move |shell, _: &ClickEvent, _, cx| {
                        shell.select_theme(index);
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .child(label.clone()),
            );
        }
        scroll_el = scroll_el
            .child(settings_line(
                format!("Source: {}", settings.source),
                paint.secondary,
            ))
            .child(settings_line(settings.save_to.clone(), paint.text))
            .child(settings_line("Edit colors…".to_string(), paint.text))
            .child(settings_line("Save".to_string(), paint.text));
    } else if settings.page_name == "Themes" {
        scroll_el = scroll_el.child(editor_column(settings, paint));
    } else if settings.page_name == "Window" {
        scroll_el = scroll_el.child(window_column(cx, settings, paint));
    } else if settings.page_name == "Session" {
        scroll_el = scroll_el.child(session_column(cx, settings, row, paint));
    } else if settings.page_name == "Help" {
        scroll_el = scroll_el.child(help_column(settings, paint));
    } else {
        scroll_el = scroll_el.child(settings_line("Results".to_string(), paint.text));
    }

    div()
        .id("settings-panel")
        .occlude()
        .absolute()
        .top(px(CHROME_PX))
        .right(px(0.0))
        .bottom(px(CHROME_PX))
        .w(gpui::relative(0.7))
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(paint.panel)
        .text_color(paint.text)
        .border_l_1()
        .border_color(paint.border)
        .on_click(cx.listener(|_shell, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
        }))
        .child(
            div()
                .h(px(48.0))
                .px(px(16.0))
                .flex()
                .items_center()
                .gap(px(12.0))
                .border_b_1()
                .border_color(paint.border)
                .child("Settings")
                .child(div().flex_1())
                .child(div().text_color(paint.secondary).child("F1"))
                .child(
                    div()
                        .id("settings-close")
                        .px(px(8.0))
                        .cursor_pointer()
                        .child("Close")
                        .on_click(cx.listener(|shell, _: &ClickEvent, _, cx| {
                            shell.close_settings(true);
                            cx.stop_propagation();
                            cx.notify();
                        })),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_row()
                .overflow_hidden()
                .child(nav)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .h_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(
                            div()
                                .h(px(28.0))
                                .px(px(8.0))
                                .flex()
                                .items_center()
                                .font_weight(FontWeight::BOLD)
                                .bg(paint.raised)
                                .border_b_1()
                                .border_color(paint.border)
                                .child(settings.page_name.clone()),
                        )
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(4.0))
                                .text_color(paint.secondary)
                                .child(shown(settings.hint.clone())),
                        )
                        .child(scroll_el),
                ),
        )
}

fn editor_column(settings: &SettingsView, paint: Paint) -> gpui::Div {
    let mut col = div().flex().flex_col().p(px(8.0)).gap(px(4.0));
    col = col.child("Theme color editor".to_string());
    col = col.child(if settings.direct_editor {
        "Revert".to_string()
    } else {
        "Back".to_string()
    });
    for (_index, label, on) in &settings.editor_rows {
        col = col.child(
            div()
                .h(px(28.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .when(*on, |row| row.bg(paint.selected))
                .child(label.clone()),
        );
    }
    col.child(format!("Hex: {}", settings.hex))
        .child(settings.save_to.clone())
        .child("Save".to_string())
}

fn window_column(cx: &mut Context<Shell>, settings: &SettingsView, paint: Paint) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(8.0))
        .child(option_box(
            cx,
            "Density",
            &settings.density,
            settings.window_row == 0,
            0,
            paint,
        ))
        .child(option_box(
            cx,
            "Vim keys",
            &settings.vim,
            settings.window_row == 1,
            1,
            paint,
        ))
        .child(option_box(
            cx,
            "Reduced motion",
            &settings.reduced,
            settings.window_row == 2,
            2,
            paint,
        ))
}

fn option_box(
    cx: &mut Context<Shell>,
    title: &str,
    value: &str,
    on: bool,
    row: usize,
    paint: Paint,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(("window-option", row))
        .border_1()
        .border_color(paint.border)
        .cursor_pointer()
        .when(on, |row| row.bg(paint.selected))
        .on_click(cx.listener(move |shell, _: &ClickEvent, _, cx| {
            shell.window_row = row;
            shell.toggle_window_row(cx);
            cx.stop_propagation();
            cx.notify();
        }))
        .child(
            div()
                .h(px(28.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .font_weight(FontWeight::BOLD)
                .bg(paint.raised)
                .border_b_1()
                .border_color(paint.border)
                .child(title.to_string()),
        )
        .child(div().p(px(8.0)).child(value.to_string()))
}

fn session_column(
    cx: &mut Context<Shell>,
    settings: &SettingsView,
    row: f32,
    paint: Paint,
) -> gpui::Div {
    let focus = settings.session_focus;
    let mut col = div().flex().flex_col().p(px(8.0));
    for (index, line) in settings.session.iter().enumerate() {
        col = col.child(
            div()
                .id(("session-row", index))
                .h(px(row))
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .cursor_pointer()
                .when(index == focus, |row| row.bg(paint.selected))
                .on_click(cx.listener(move |shell, _: &ClickEvent, _, cx| {
                    shell.select_session_row(index);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(line.clone()),
        );
    }
    col.child(
        div()
            .mt(px(8.0))
            .text_color(paint.secondary)
            .child("Saved to ~/.config/ldnddev/dd_ftp.toml (not the theme file)"),
    )
    .child(
        div()
            .text_color(paint.secondary)
            .child(shown(settings.hint.clone())),
    )
}

fn help_column(settings: &SettingsView, paint: Paint) -> gpui::Div {
    let mut body = div().flex().flex_col();
    let mut section = String::new();
    for line in &settings.help {
        if !line.contains('·') {
            if !section.is_empty() {
                body = body.child(div().h(px(12.0)));
            }
            section = line.clone();
            body = body.child(
                div()
                    .h(px(28.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .font_weight(FontWeight::BOLD)
                    .bg(paint.raised)
                    .border_b_1()
                    .border_color(paint.border)
                    .child(line.clone()),
            );
        } else {
            body = body.child(
                div()
                    .h(px(24.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .child(line.clone()),
            );
        }
    }
    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(8.0))
        .child(div().border_1().border_color(paint.border).child(body))
}

fn settings_line(text: String, color: gpui::Hsla) -> gpui::Div {
    div()
        .h(px(28.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .text_color(color)
        .child(text)
}

fn theme_row_label(row: &PickerRow) -> String {
    match row {
        PickerRow::Follow { name } => format!("Follow desktop {name}"),
        PickerRow::Theme(theme) => theme.name.clone(),
        PickerRow::Custom => "Custom".to_string(),
    }
}

fn nav_entry(name: &str, path: &str) -> FileEntry {
    FileEntry {
        name: name.to_string(),
        path: path.to_string(),
        kind: EntryKind::Directory,
        size: 0,
        modified: None,
        permissions: None,
    }
}

fn mask(value: &str) -> String {
    "*".repeat(value.chars().count())
}

fn copied_value(field: &TextField) -> String {
    if let Some((lo, hi)) = field.selected_range() {
        field.value.chars().skip(lo).take(hi - lo).collect()
    } else {
        field.value.clone()
    }
}

/// Dump name for a caret. Never the word "password".
#[cfg(test)]
fn caret_name(slot: FieldSlot) -> &'static str {
    match slot {
        FieldSlot::Name => "name",
        FieldSlot::Host => "host",
        FieldSlot::Port => "port",
        FieldSlot::User => "user",
        FieldSlot::Password => "pass",
        FieldSlot::Key => "key",
        FieldSlot::Path => "path",
        FieldSlot::Prompt => "prompt",
        FieldSlot::Rename => "rename",
    }
}

fn protocol_label(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Sftp => "sftp",
        Protocol::Ftp => "ftp",
        Protocol::Ftps => "ftps",
    }
}

fn default_port(protocol: Protocol) -> u16 {
    match protocol {
        Protocol::Sftp => 22,
        Protocol::Ftp => 21,
        Protocol::Ftps => 990,
    }
}

fn is_settings_toggle(key: &str) -> bool {
    matches!(key, "f1" | "f2" | "ctrl-/" | "ctrl-,")
}

fn editor_key(key: &str) -> Option<EditorKey> {
    match key {
        "up" | "k" => Some(EditorKey::Up),
        "down" | "j" => Some(EditorKey::Down),
        "left" | "h" => Some(EditorKey::Left),
        "right" | "l" => Some(EditorKey::Right),
        "tab" => Some(EditorKey::Tab),
        "enter" => Some(EditorKey::Enter),
        "escape" => Some(EditorKey::Esc),
        "backspace" => Some(EditorKey::Backspace),
        "g" => Some(EditorKey::Char('g')),
        "shift-g" => Some(EditorKey::Char('G')),
        "space" => Some(EditorKey::Char(' ')),
        other => {
            let mut chars = other.chars();
            let ch = chars.next()?;
            if chars.next().is_none() {
                Some(EditorKey::Char(ch))
            } else {
                None
            }
        }
    }
}

fn filter_char(key: &str) -> Option<char> {
    if let Some(rest) = key.strip_prefix("shift-") {
        let mut chars = rest.chars();
        let ch = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        return Some(if ch.is_ascii_alphabetic() {
            ch.to_ascii_uppercase()
        } else {
            ch
        });
    }
    if key == "space" {
        return Some(' ');
    }
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || ch.is_control() {
        return None;
    }
    Some(ch)
}

fn typed_char(key: &str) -> Option<char> {
    if key == "space" {
        return Some(' ');
    }
    if let Some(rest) = key.strip_prefix("shift-")
        && rest.len() == 1
        && let Some(ch) = rest.chars().next()
        && ch.is_ascii_alphabetic()
    {
        return Some(ch.to_ascii_uppercase());
    }
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() || ch.is_control() {
        return None;
    }
    Some(ch)
}

fn is_paste(event: &KeyDownEvent) -> bool {
    let mods = event.keystroke.modifiers;
    (mods.control || mods.platform) && event.keystroke.key.eq_ignore_ascii_case("v")
}

fn chord(event: &KeyDownEvent) -> String {
    let mut parts = Vec::new();
    let mods = event.keystroke.modifiers;
    if mods.control || mods.platform {
        parts.push("ctrl".to_string());
    }
    if mods.shift {
        parts.push("shift".to_string());
    }
    if mods.alt {
        parts.push("alt".to_string());
    }
    parts.push(event.keystroke.key.to_ascii_lowercase());
    parts.join("-")
}

#[cfg(test)]
mod paint_tests {
    use super::*;

    #[test]
    fn distinct_row_uses_the_other_fill_when_selected_matches() {
        let base = Rgb::new(0x0f, 0x11, 0x14);
        let body = Rgb::new(0x2a, 0x2d, 0x31);
        assert_eq!(distinct_row(base, body, base), body);
        assert_eq!(distinct_row(base, body, body), base);
        let picked = Rgb::new(0x3a, 0x44, 0x50);
        assert_eq!(distinct_row(base, body, picked), picked);
        assert_eq!(distinct_row(base, base, base), base);
    }
}
