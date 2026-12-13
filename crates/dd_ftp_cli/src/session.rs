use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use anyhow::Result;
use chrono::{DateTime, Utc};
use dd_ftp_app::{
    destination_name_taken, is_dot_or_dotdot, reduce, Action, AppState, ChoicePromptKind,
    FocusPane, HostKeyView, OverwritePolicy, OverwritePrompt, PendingFile, PromptKind, RetryPick,
    SelectPolicy, TextPromptKind, Toast,
};
use dd_ftp_core::{
    delete_local_source, parse_new_file_failure, reconnect_offer, retry_status, ConnectionInfo,
    FileEntry, NewFileFailure, Protocol, RemoteSession, SourceDelete, TransferDirection,
    TransferJob, COPIED_SOURCE_RETAINED,
};
use dd_ftp_ftp::UnifiedFtpSession;
use dd_ftp_protocols::SftpSession;
use tokio::{sync::mpsc, task::JoinHandle};

use crate::paths::{local_list, parent_remote_path, safe_local_child, safe_remote_child};

#[allow(clippy::large_enum_variant)]
pub(crate) enum SessionHandle {
    Sftp(SftpSession),
    Ftp(UnifiedFtpSession),
}

impl std::fmt::Debug for SessionHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sftp(_) => f.write_str("Sftp"),
            Self::Ftp(_) => f.write_str("Ftp"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FsKind {
    CreateFile,
    CreateFolder,
    Rename,
    Delete,
    Chmod,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingDelete {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub remote: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingEdit {
    pub local_path: PathBuf,
    pub remote_path: String,
    pub remote_modified: Option<DateTime<Utc>>,
    pub fingerprint: Option<crate::edit::FileFingerprint>,
    pub size_bytes: Option<u64>,
}

pub(crate) enum InFlight {
    Connect {
        generation: u64,
    },
    List {
        generation: u64,
        path: String,
    },
    HostKey {
        generation: u64,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    Fs {
        generation: u64,
        kind: FsKind,
    },
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum ConnectOk {
    Sftp {
        info: ConnectionInfo,
        session: SftpSession,
        entries: Vec<FileEntry>,
    },
    Ftp {
        info: ConnectionInfo,
        session: UnifiedFtpSession,
        entries: Vec<FileEntry>,
    },
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum IoMessage {
    ConnectDone {
        generation: u64,
        result: Result<ConnectOk, anyhow::Error>,
    },
    ListDone {
        generation: u64,
        path: String,
        result: Result<Vec<FileEntry>, anyhow::Error>,
    },
    FsDone {
        generation: u64,
        kind: FsKind,
        result: Result<(), anyhow::Error>,
    },
    HostKeyChallenge {
        generation: u64,
        host: String,
        port: u16,
        fingerprint: String,
        changed: bool,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    ScanItem {
        generation: u64,
        file: PendingFile,
    },
    ScanDone {
        generation: u64,
    },
    ScanError {
        generation: u64,
        error: String,
    },
    LocalListDone {
        generation: u64,
        path: String,
        result: Result<Vec<FileEntry>, String>,
        select: SelectPolicy,
        ok_status: Option<String>,
    },
}

/// A directory the user asked to open and that the listing refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NavRetry {
    Local(String),
    Remote(String),
}

pub(crate) fn couldnt_open(path: &str, current: &str) -> String {
    format!("Couldn't open {path}. Still in {current}.")
}

/// CLI-owned sockets and in-flight IO. No `dyn RemoteSession`.
pub(crate) struct Runtime {
    pub generation: u64,
    pub handle: Option<SessionHandle>,
    pub cancel_flags: Vec<Arc<AtomicBool>>,
    pub job_cancels: HashMap<uuid::Uuid, Arc<AtomicBool>>,
    pub worker_handles: Vec<JoinHandle<()>>,
    /// Connected transfer sessions reused across jobs. Separate from `handle`
    /// (the UI listing session).
    pub worker_sessions: Vec<SessionHandle>,
    pub in_flight: Option<InFlight>,
    /// Folder walk generation. Independent of `in_flight` so the UI session
    /// can list while a scan fills `pending_scan`.
    pub scan_generation: Option<u64>,
    pub local_list_gen: u64,
    pub local_list_pending: bool,
    pub pending_scan: VecDeque<PendingFile>,
    pub io_tx: mpsc::UnboundedSender<IoMessage>,
    pub park: Arc<Mutex<Option<SessionHandle>>>,
    pub list_select: SelectPolicy,
    pub list_ok_status: Option<String>,
    pub list_err_prefix: String,
    pub fs_remote: bool,
    pub fs_ok_status: String,
    pub overwrite_policy: OverwritePolicy,
    /// Fresh-drain default from F3 settings. In-flight drain policy is not overwritten.
    pub default_overwrite_policy: OverwritePolicy,
    pub drain_list: bool,
    pub drain_mkdir: bool,
    pub mkdir_queue: VecDeque<String>,
    pub worker_active_count: usize,
    pub pending_delete: VecDeque<PendingDelete>,
    /// Move sources whose copy committed. Paired with a following remote delete.
    pub cleanup_jobs: VecDeque<TransferJob>,
    pub listed_dest_names: HashSet<String>,
    /// Parent whose listing is reused for the rest of this upload batch.
    pub listed_parent: Option<String>,
    pub listed_rows: Vec<FileEntry>,
    /// The in-flight list is a fresh recheck of a file we are about to replace.
    pub replace_recheck: bool,
    pub scan_delete_source: bool,
    pub edit_session: Option<PendingEdit>,
    pub editor_ready: bool,
    pub edit_check_remote: bool,
    /// The editor finished while the session was busy. List again before any upload.
    pub edit_recheck_pending: bool,
    /// The in-flight remote list is a navigation. Refresh and edit recheck leave this false.
    pub commit_remote_cwd: bool,
    /// Remote path requested by a connect. Assigned only after the listing succeeds.
    pub pending_remote_cwd: Option<String>,
    pub nav_retry: Option<NavRetry>,
    /// UI session parked while a replacement connect is in flight.
    pub replaced: Option<SessionHandle>,
    /// Connection waiting for the replace confirmation.
    pub pending_replace: Option<ConnectionInfo>,
}

impl Runtime {
    pub fn new(io_tx: mpsc::UnboundedSender<IoMessage>) -> Self {
        Self {
            generation: 0,
            handle: None,
            cancel_flags: Vec::new(),
            job_cancels: HashMap::new(),
            worker_handles: Vec::new(),
            worker_sessions: Vec::new(),
            in_flight: None,
            scan_generation: None,
            local_list_gen: 0,
            local_list_pending: false,
            pending_scan: VecDeque::new(),
            io_tx,
            park: Arc::new(Mutex::new(None)),
            list_select: SelectPolicy::PreserveName,
            list_ok_status: None,
            list_err_prefix: "Remote list failed".to_string(),
            fs_remote: false,
            fs_ok_status: String::new(),
            overwrite_policy: OverwritePolicy::Ask,
            default_overwrite_policy: OverwritePolicy::Ask,
            drain_list: false,
            drain_mkdir: false,
            mkdir_queue: VecDeque::new(),
            worker_active_count: 0,
            pending_delete: VecDeque::new(),
            cleanup_jobs: VecDeque::new(),
            listed_dest_names: HashSet::new(),
            listed_parent: None,
            listed_rows: Vec::new(),
            replace_recheck: false,
            scan_delete_source: false,
            edit_session: None,
            editor_ready: false,
            edit_check_remote: false,
            edit_recheck_pending: false,
            commit_remote_cwd: false,
            pending_remote_cwd: None,
            nav_retry: None,
            replaced: None,
            pending_replace: None,
        }
    }

    pub fn sync_worker_view(&self, app: &mut AppState) -> bool {
        let active_count = self.worker_active_count;
        let running = active_count > 0;
        if app.worker_active_count == active_count && app.worker_running == running {
            return false;
        }
        reduce(
            app,
            Action::SetWorkerView {
                active_count,
                running,
                cancel_requested: app.worker_cancel_requested,
            },
        );
        true
    }

    /// Connect/list/fs/scan (not host-key prompts) or an active transfer worker.
    pub fn is_working(&self) -> bool {
        self.worker_active_count > 0
            || !self.pending_delete.is_empty()
            || self.edit_session.is_some()
            || self.scan_generation.is_some()
            || self.local_list_pending
            || matches!(
                self.in_flight,
                Some(InFlight::Connect { .. } | InFlight::List { .. } | InFlight::Fs { .. })
            )
    }

    pub fn sync_busy(&self, app: &mut AppState) -> bool {
        let busy = self.is_working();
        if app.busy == busy {
            return false;
        }
        reduce(app, Action::SetBusy(busy));
        true
    }

    pub fn request_list(
        &mut self,
        app: &mut AppState,
        path: String,
        select: SelectPolicy,
        drain: bool,
        commit_cwd: bool,
    ) {
        if io_busy(self) {
            return;
        }
        self.list_select = select;
        self.drain_list = drain;
        self.commit_remote_cwd = commit_cwd && !drain;
        let gen = self.generation;
        self.in_flight = Some(InFlight::List {
            generation: gen,
            path: path.clone(),
        });
        if !drain {
            reduce(app, Action::SetStatus(format!("Listing {path}...")));
        }

        let handle = self.handle.take();
        let io_tx = self.io_tx.clone();
        let park = self.park.clone();

        tokio::spawn(async move {
            let mut handle = handle;
            let path_msg = path.clone();
            let result = tokio::time::timeout(Duration::from_secs(30), async {
                match &mut handle {
                    Some(SessionHandle::Sftp(s)) => s.list_dir(&path).await,
                    Some(SessionHandle::Ftp(f)) => f.list_dir(&path).await,
                    None => Err(anyhow::anyhow!("not connected")),
                }
            })
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("list timed out")));

            if let Some(h) = handle {
                if let Ok(mut g) = park.lock() {
                    *g = Some(h);
                }
            }
            let _ = io_tx.send(IoMessage::ListDone {
                generation: gen,
                path: path_msg,
                result,
            });
        });
    }

    pub fn request_fs(&mut self, app: &mut AppState, kind: FsKind, path: String) {
        if io_busy(self) {
            return;
        }
        self.drain_mkdir = true;
        self.begin_fs(app, kind, true, format!("Creating folder: {path}"));
        self.spawn_remote_fs(kind, move |handle| async move {
            let mut handle = handle;
            let result = match &mut handle {
                Some(SessionHandle::Sftp(s)) => s.create_dir(&path).await,
                Some(SessionHandle::Ftp(f)) => f.create_dir(&path).await,
                None => Err(anyhow::anyhow!("not connected")),
            };
            (handle, result)
        });
    }

    pub fn begin_fs(&mut self, app: &mut AppState, kind: FsKind, remote: bool, ok_status: String) {
        self.fs_remote = remote;
        self.fs_ok_status = ok_status;
        self.in_flight = Some(InFlight::Fs {
            generation: self.generation,
            kind,
        });
        let status = match kind {
            FsKind::CreateFile | FsKind::CreateFolder => "Creating…",
            FsKind::Rename => "Renaming…",
            FsKind::Delete => "Deleting…",
            FsKind::Chmod => "Setting permissions…",
        };
        reduce(app, Action::SetStatus(status.to_string()));
    }

    pub fn spawn_local_fs(&self, kind: FsKind, work: impl FnOnce() -> Result<()> + Send + 'static) {
        let gen = self.generation;
        let io_tx = self.io_tx.clone();
        tokio::task::spawn_blocking(move || {
            let result = work();
            let _ = io_tx.send(IoMessage::FsDone {
                generation: gen,
                kind,
                result,
            });
        });
    }

    pub fn spawn_remote_fs<F, Fut>(&mut self, kind: FsKind, work: F)
    where
        F: FnOnce(Option<SessionHandle>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = (Option<SessionHandle>, Result<()>)> + Send,
    {
        let gen = self.generation;
        let io_tx = self.io_tx.clone();
        let park = self.park.clone();
        let handle = self.handle.take();
        tokio::spawn(async move {
            let (handle, result) = work(handle).await;
            if let Some(h) = handle {
                if let Ok(mut g) = park.lock() {
                    *g = Some(h);
                }
            }
            let _ = io_tx.send(IoMessage::FsDone {
                generation: gen,
                kind,
                result,
            });
        });
    }
}

/// UI session is parked or connecting (list/fs/connect/host-key). Folder scan
/// and local listings use their own slots and do not set this.
pub(crate) fn io_busy(runtime: &Runtime) -> bool {
    runtime.in_flight.is_some()
}

pub(crate) struct WorkCounts {
    pub pending: usize,
    pub scanning: usize,
    pub active: usize,
}

impl WorkCounts {
    pub(crate) fn any(&self) -> bool {
        self.pending > 0 || self.scanning > 0 || self.active > 0
    }
}

/// Pending queue rows, a folder scan that has not become jobs yet, and active jobs.
pub(crate) fn work_counts(app: &AppState, runtime: &Runtime) -> WorkCounts {
    let active = app.queue.active.len().max(app.worker_active_count);
    let scanning = runtime.pending_scan.len()
        + usize::from(runtime.scan_generation.is_some())
        + usize::from(runtime.drain_list)
        + usize::from(runtime.drain_mkdir);
    WorkCounts {
        pending: app.queue.pending.len(),
        scanning,
        active,
    }
}

pub(crate) fn drain_busy(runtime: &Runtime) -> bool {
    !runtime.pending_scan.is_empty()
        || runtime.scan_generation.is_some()
        || runtime.drain_list
        || runtime.drain_mkdir
}

pub(crate) fn busy_status(runtime: &Runtime) -> String {
    match &runtime.in_flight {
        Some(InFlight::Connect { .. }) => "busy: connecting".to_string(),
        Some(InFlight::List { .. }) => "busy: listing remote".to_string(),
        Some(InFlight::HostKey { .. }) => "busy: waiting for host key".to_string(),
        Some(InFlight::Fs { kind, .. }) => match kind {
            FsKind::CreateFile | FsKind::CreateFolder => "busy: creating".to_string(),
            FsKind::Rename => "busy: renaming".to_string(),
            FsKind::Delete => "busy: deleting".to_string(),
            FsKind::Chmod => "busy: setting permissions".to_string(),
        },
        None => {
            if runtime.scan_generation.is_some() {
                "busy: scanning folder".to_string()
            } else if drain_busy(runtime) {
                "busy: preparing transfers".to_string()
            } else {
                "busy".to_string()
            }
        }
    }
}

fn reset_overwrite_policy(runtime: &mut Runtime) {
    runtime.overwrite_policy = runtime.default_overwrite_policy;
}

pub(crate) fn clear_scan_state(runtime: &mut Runtime) {
    runtime.pending_scan.clear();
    runtime.scan_generation = None;
    reset_overwrite_policy(runtime);
    runtime.mkdir_queue.clear();
    runtime.drain_list = false;
    runtime.drain_mkdir = false;
    clear_listed_parent(runtime);
}

fn clear_listed_parent(runtime: &mut Runtime) {
    runtime.listed_parent = None;
    runtime.listed_rows.clear();
    runtime.replace_recheck = false;
}

fn bump_generation(runtime: &mut Runtime) {
    runtime.generation = runtime.generation.wrapping_add(1);
    clear_scan_state(runtime);
    drop_sessions(std::mem::take(&mut runtime.worker_sessions));
}

fn drop_worker_handles(handles: &mut Vec<JoinHandle<()>>) {
    let taken = std::mem::take(handles);
    if taken.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            for handle in taken {
                let _ = handle.await;
            }
        })
        .await;
    });
}

fn drop_sessions(sessions: Vec<SessionHandle>) {
    if sessions.is_empty() {
        return;
    }
    tokio::spawn(async move {
        for session in sessions {
            disconnect_handle(session).await;
        }
    });
}

fn spawn_disconnect(handle: Option<SessionHandle>) {
    let Some(handle) = handle else {
        return;
    };
    tokio::spawn(async move {
        disconnect_handle(handle).await;
    });
}

async fn disconnect_handle(handle: SessionHandle) {
    match handle {
        SessionHandle::Ftp(mut ftp) => {
            let _ = ftp.disconnect().await;
        }
        SessionHandle::Sftp(mut sftp) => {
            let _ = sftp.disconnect().await;
        }
    }
}

pub(crate) fn bump_generation_drop_workers(app: &mut AppState, runtime: &mut Runtime) {
    bump_generation(runtime);
    for flag in runtime.cancel_flags.iter() {
        flag.store(true, Ordering::Relaxed);
    }
    runtime.worker_active_count = 0;
    reduce(
        app,
        Action::SetWorkerView {
            active_count: 0,
            running: false,
            cancel_requested: true,
        },
    );
    let active = std::mem::take(&mut app.queue.active);
    for job in active {
        reduce(app, Action::MarkTransferCancelled(job));
    }
    reduce(app, Action::ClearPendingTransfers);
    drop_worker_handles(&mut runtime.worker_handles);
    runtime.cancel_flags.clear();
    runtime.job_cancels.clear();
}

pub(crate) fn request_local_list(
    runtime: &mut Runtime,
    path: String,
    select: SelectPolicy,
    ok_status: Option<String>,
) {
    runtime.local_list_gen = runtime.local_list_gen.wrapping_add(1);
    let gen = runtime.local_list_gen;
    runtime.local_list_pending = true;
    let io_tx = runtime.io_tx.clone();
    tokio::task::spawn_blocking(move || {
        let result = local_list(&path).map_err(|err| err.to_string());
        let _ = io_tx.send(IoMessage::LocalListDone {
            generation: gen,
            path,
            result,
            select,
            ok_status,
        });
    });
}

fn take_parked(park: &Arc<Mutex<Option<SessionHandle>>>) -> Option<SessionHandle> {
    park.lock().ok().and_then(|mut g| g.take())
}

fn drop_ui_sessions(runtime: &mut Runtime) {
    runtime.handle = None;
    let _ = take_parked(&runtime.park);
}

pub(crate) fn accept_host_key(runtime: &mut Runtime) {
    if let Some(InFlight::HostKey { generation, reply }) = runtime.in_flight.take() {
        let _ = reply.send(true);
        runtime.in_flight = Some(InFlight::Connect { generation });
    }
}

pub(crate) fn reject_host_key(runtime: &mut Runtime) {
    if let Some(InFlight::HostKey { generation, reply }) = runtime.in_flight.take() {
        let _ = reply.send(false);
        runtime.in_flight = Some(InFlight::Connect { generation });
    }
}

pub(crate) fn list_remote(
    app: &mut AppState,
    runtime: &mut Runtime,
    path: String,
    select: SelectPolicy,
    commit_cwd: bool,
) {
    runtime.request_list(app, path, select, false, commit_cwd);
}

pub(crate) fn relist_remote(app: &mut AppState, runtime: &mut Runtime) {
    runtime.list_ok_status = runtime.fs_ok_status.clone().into();
    runtime.list_err_prefix = "Remote list failed".to_string();
    list_remote(
        app,
        runtime,
        app.remote_cwd.clone(),
        SelectPolicy::PreserveName,
        false,
    );
}

pub(crate) fn request_list(
    app: &mut AppState,
    runtime: &mut Runtime,
    path: String,
    select: SelectPolicy,
    drain: bool,
) {
    runtime.request_list(app, path, select, drain, false);
}

pub(crate) fn request_fs(app: &mut AppState, runtime: &mut Runtime, kind: FsKind, path: String) {
    runtime.request_fs(app, kind, path);
}

fn connected_status(info: &ConnectionInfo, cwd: &str) -> String {
    let via = match info.protocol {
        Protocol::Ftp => "FTP (unencrypted)",
        Protocol::Ftps => "FTPS",
        Protocol::Sftp => "SFTP",
    };
    format!(
        "Connected via {via} to {} as {} (cwd: {cwd})",
        info.host, info.username
    )
}

pub(crate) fn handle_io_message(app: &mut AppState, runtime: &mut Runtime, msg: IoMessage) {
    match msg {
        IoMessage::ConnectDone { generation, result } => {
            let matches_inflight = matches!(
                runtime.in_flight,
                Some(InFlight::Connect { generation: g } | InFlight::HostKey { generation: g, .. })
                    if g == generation
            );
            if generation != runtime.generation || !matches_inflight {
                return;
            }
            runtime.in_flight = None;
            let pending_cwd = runtime.pending_remote_cwd.take();
            match result {
                Ok(ConnectOk::Sftp {
                    info,
                    session: sftp,
                    entries,
                }) => {
                    finish_connected(
                        app,
                        runtime,
                        info,
                        SessionHandle::Sftp(sftp),
                        entries,
                        pending_cwd,
                    );
                }
                Ok(ConnectOk::Ftp {
                    info,
                    session: ftp,
                    entries,
                }) => {
                    finish_connected(
                        app,
                        runtime,
                        info,
                        SessionHandle::Ftp(ftp),
                        entries,
                        pending_cwd,
                    );
                }
                Err(err) => {
                    if let Some(previous) = runtime.replaced.take() {
                        runtime.handle = Some(previous);
                        reduce(app, Action::ShowError(err.to_string()));
                    } else if app.connected {
                        reduce(app, Action::ShowError(err.to_string()));
                    } else {
                        drop_ui_sessions(runtime);
                        reduce(app, Action::SetConnected(false));
                        reduce(app, Action::ShowError(err.to_string()));
                    }
                }
            }
            maybe_resume_drain(app, runtime);
        }
        IoMessage::ListDone {
            generation,
            path,
            result,
        } => {
            let parked = take_parked(&runtime.park);
            if generation != runtime.generation {
                return;
            }
            if runtime.handle.is_none() {
                runtime.handle = parked;
            }
            let matches_inflight = matches!(
                &runtime.in_flight,
                Some(InFlight::List { generation: g, path: p })
                    if *g == generation && *p == path
            );
            if !matches_inflight {
                return;
            }
            runtime.in_flight = None;
            let commit_cwd = std::mem::replace(&mut runtime.commit_remote_cwd, false);
            if runtime.drain_list {
                runtime.drain_list = false;
                handle_drain_list_result(app, runtime, result);
                return;
            }
            if runtime.edit_check_remote {
                runtime.edit_check_remote = false;
                match result {
                    Ok(entries) => {
                        let select = runtime.list_select;
                        reduce(
                            app,
                            Action::SetRemoteEntries {
                                entries: entries.clone(),
                                select,
                            },
                        );
                        finish_edit_after_relist(app, runtime, &entries);
                    }
                    Err(err) => {
                        show_edit_check_failed(app, runtime, &err.to_string());
                    }
                }
                maybe_resume_drain(app, runtime);
                return;
            }
            match result {
                Ok(entries) => {
                    if commit_cwd {
                        app.remote_cwd = path;
                        if matches!(runtime.nav_retry, Some(NavRetry::Remote(_))) {
                            runtime.nav_retry = None;
                        }
                    }
                    let select = runtime.list_select;
                    reduce(app, Action::SetRemoteEntries { entries, select });
                    if let Some(status) = runtime.list_ok_status.take() {
                        reduce(app, Action::SetStatus(status));
                    }
                }
                Err(err) => {
                    runtime.list_ok_status = None;
                    app.prefer_remote_name = None;
                    if commit_cwd && path != app.remote_cwd {
                        runtime.nav_retry = Some(NavRetry::Remote(path.clone()));
                        reduce(app, Action::SetStatus(couldnt_open(&path, &app.remote_cwd)));
                    } else {
                        reduce(
                            app,
                            Action::ShowError(format!("{}: {err}", runtime.list_err_prefix)),
                        );
                    }
                }
            }
            maybe_resume_drain(app, runtime);
        }
        IoMessage::FsDone {
            generation,
            kind,
            result,
        } => {
            let parked = take_parked(&runtime.park);
            if generation != runtime.generation {
                return;
            }
            if runtime.handle.is_none() {
                runtime.handle = parked;
            }
            let matches_inflight = matches!(
                runtime.in_flight,
                Some(InFlight::Fs { generation: g, kind: k }) if g == generation && k == kind
            );
            if !matches_inflight {
                return;
            }
            runtime.in_flight = None;
            if runtime.drain_mkdir {
                runtime.drain_mkdir = false;
                handle_drain_mkdir_result(app, runtime, result);
                return;
            }
            match result {
                Ok(()) => {
                    let status = runtime.fs_ok_status.clone();
                    reduce(app, Action::SetStatus(status));
                    if kind == FsKind::Delete && !runtime.pending_delete.is_empty() {
                        runtime.pending_delete.pop_front();
                        if let Some(job) = runtime.cleanup_jobs.pop_front() {
                            if let Some(mut existing) = app.queue.dismiss_failed(job.id) {
                                existing.source_retained = false;
                                existing.last_error = None;
                                reduce(app, Action::MarkTransferCompleted(existing));
                            }
                            reduce(app, Action::SetStatus("Source removed".to_string()));
                        }
                    }
                    if !runtime.fs_remote {
                        request_local_list(
                            runtime,
                            app.local_cwd.clone(),
                            SelectPolicy::PreserveName,
                            None,
                        );
                    }
                    if !runtime.pending_scan.is_empty() {
                        maybe_resume_drain(app, runtime);
                    } else if !runtime.pending_delete.is_empty() {
                        crate::fs_ops::start_next_delete(app, runtime);
                    } else if runtime.fs_remote && app.connected {
                        relist_remote(app, runtime);
                    }
                }
                Err(err) => {
                    if kind == FsKind::Delete {
                        if runtime.cleanup_jobs.pop_front().is_some() {
                            runtime.cleanup_jobs.clear();
                            runtime.pending_delete.clear();
                            reduce(app, Action::SetStatus(COPIED_SOURCE_RETAINED.to_string()));
                            maybe_resume_drain(app, runtime);
                            return;
                        }
                        runtime.pending_delete.clear();
                    }
                    if kind == FsKind::CreateFile {
                        if let Some(failure) = parse_new_file_failure(&err.to_string()) {
                            match failure {
                                NewFileFailure::Exists(name) => {
                                    show_create_collision(app, &name);
                                }
                                NewFileFailure::Unproven { name, reason } => {
                                    reduce(
                                        app,
                                        Action::SetStatus(format!(
                                            "Couldn't prove {name} is free ({reason}), so nothing was written."
                                        )),
                                    );
                                }
                            }
                            maybe_resume_drain(app, runtime);
                            return;
                        }
                    }
                    reduce(app, Action::ShowError(format!("{err}")));
                    maybe_resume_drain(app, runtime);
                }
            }
        }
        IoMessage::HostKeyChallenge {
            generation,
            host,
            port,
            fingerprint,
            changed,
            reply,
        } => {
            if generation != runtime.generation
                || matches!(runtime.in_flight, Some(InFlight::HostKey { .. }))
                || !matches!(
                    runtime.in_flight,
                    Some(InFlight::Connect { generation: g }) if g == generation
                )
            {
                let _ = reply.send(false);
                return;
            }
            runtime.in_flight = Some(InFlight::HostKey { generation, reply });
            app.host_key = Some(HostKeyView {
                host,
                port,
                fingerprint,
                changed,
            });
            reduce(app, Action::ShowChoicePrompt(ChoicePromptKind::HostKey));
        }
        IoMessage::ScanItem { generation, file } => {
            if generation != runtime.generation || runtime.scan_generation != Some(generation) {
                return;
            }
            apply_scan_item(&mut runtime.pending_scan, file, runtime.scan_delete_source);
        }
        IoMessage::ScanDone { generation } => {
            if generation != runtime.generation || runtime.scan_generation != Some(generation) {
                return;
            }
            runtime.scan_generation = None;
            if app.worker_cancel_requested {
                park_pending_scan(app, runtime);
                return;
            }
            drain_scan_next(app, runtime);
        }
        IoMessage::ScanError { generation, error } => {
            if generation != runtime.generation || runtime.scan_generation != Some(generation) {
                return;
            }
            runtime.scan_generation = None;
            clear_scan_state(runtime);
            reduce(app, Action::ShowError(format!("Scan failed: {error}")));
        }
        IoMessage::LocalListDone {
            generation,
            path,
            result,
            select,
            ok_status,
        } => {
            if generation != runtime.local_list_gen {
                return;
            }
            runtime.local_list_pending = false;
            match result {
                Ok(entries) => {
                    let previous = app.local_cwd.clone();
                    let arrived = path != previous;
                    if arrived
                        || matches!(&runtime.nav_retry, Some(NavRetry::Local(failed)) if failed == &path)
                    {
                        if matches!(runtime.nav_retry, Some(NavRetry::Local(_))) {
                            runtime.nav_retry = None;
                        }
                    }
                    app.local_cwd = path;
                    reduce(app, Action::SetLocalEntries { entries, select });
                    if let Some(status) = ok_status {
                        reduce(app, Action::SetStatus(status));
                    }
                }
                Err(err) => {
                    app.prefer_local_name = None;
                    if path != app.local_cwd {
                        runtime.nav_retry = Some(NavRetry::Local(path.clone()));
                        reduce(app, Action::SetStatus(couldnt_open(&path, &app.local_cwd)));
                    } else {
                        reduce(
                            app,
                            Action::SetStatus(format!("Couldn't open {path}: {err}")),
                        );
                    }
                }
            }
        }
    }
}

pub(crate) fn disconnect_session(app: &mut AppState, runtime: &mut Runtime) {
    if runtime.edit_session.is_some() {
        cancel_edit(app, runtime, true);
    }
    if let Some(InFlight::HostKey { reply, .. }) = runtime.in_flight.take() {
        let _ = reply.send(false);
    }
    runtime.in_flight = None;
    bump_generation_drop_workers(app, runtime);
    reduce(app, Action::CancelPrompt);
    let parked = take_parked(&runtime.park);
    let handle = runtime.handle.take();
    let replaced = runtime.replaced.take();
    runtime.pending_replace = None;
    spawn_disconnect(handle);
    spawn_disconnect(parked);
    spawn_disconnect(replaced);
    reduce(app, Action::Disconnect);
    reduce(
        app,
        Action::SetRemoteEntries {
            entries: vec![],
            select: SelectPolicy::Reset,
        },
    );
    app.active_connection = None;
    reduce(app, Action::SetStatus("Disconnected".to_string()));
}

pub(crate) fn connect_off_thread(app: &mut AppState, runtime: &mut Runtime, info: ConnectionInfo) {
    if io_busy(runtime) {
        return;
    }
    if info.name.trim().is_empty() {
        reduce(
            app,
            Action::SetStatus("Connect failed: label/name is required".to_string()),
        );
        return;
    }
    if info.host.trim().is_empty() {
        reduce(
            app,
            Action::SetStatus("Connect failed: host is required".to_string()),
        );
        return;
    }
    if info.username.trim().is_empty() {
        reduce(
            app,
            Action::SetStatus("Connect failed: username is required".to_string()),
        );
        return;
    }
    if info.port == 0 {
        reduce(
            app,
            Action::SetStatus("Connect failed: port must be > 0".to_string()),
        );
        return;
    }

    if app.connected || runtime.handle.is_some() {
        runtime.pending_replace = Some(info);
        reduce(
            app,
            Action::ShowChoicePrompt(ChoicePromptKind::ReplaceSession),
        );
        let live = app
            .active_connection
            .as_ref()
            .map(dd_ftp_core::live_connection_label)
            .unwrap_or_else(|| "the current session".to_string());
        let counts = work_counts(app, runtime);
        let question = if counts.any() {
            format!(
                "Replace {live}? {} pending, {} scanning, {} active. The current session stays until the new listing succeeds. y confirm | n cancel",
                counts.pending, counts.scanning, counts.active
            )
        } else {
            format!("Replace {live}? The current session stays until the new listing succeeds.")
        };
        app.prompt_target = Some(question.clone());
        reduce(app, Action::SetStatus(question));
        return;
    }
    start_connect_attempt(app, runtime, info, false);
}

pub(crate) fn begin_pending_replace(app: &mut AppState, runtime: &mut Runtime) {
    let Some(info) = runtime.pending_replace.take() else {
        return;
    };
    if io_busy(runtime) {
        runtime.pending_replace = Some(info);
        return;
    }
    start_connect_attempt(app, runtime, info, true);
}

fn start_connect_attempt(
    app: &mut AppState,
    runtime: &mut Runtime,
    info: ConnectionInfo,
    replacing: bool,
) {
    if replacing {
        runtime.replaced = runtime.handle.take();
        runtime.generation = runtime.generation.wrapping_add(1);
        clear_scan_state(runtime);
    } else {
        let leftover_workers = runtime.worker_active_count > 0
            || !app.queue.active.is_empty()
            || !runtime.worker_handles.is_empty();
        if leftover_workers {
            bump_generation_drop_workers(app, runtime);
        } else {
            bump_generation(runtime);
        }
    }
    let gen = runtime.generation;
    runtime.in_flight = Some(InFlight::Connect { generation: gen });

    let list_path = if info.initial_path.trim().is_empty() {
        "/".to_string()
    } else {
        info.initial_path.clone()
    };
    runtime.pending_remote_cwd = Some(list_path.clone());
    reduce(app, Action::Connect(info.clone()));
    let io_tx = runtime.io_tx.clone();
    tokio::spawn(async move {
        let label = format!(
            "{}@{}:{} via {:?}",
            info.username, info.host, info.port, info.protocol
        );
        let result = connect_task(info, list_path, gen, io_tx.clone())
            .await
            .map_err(|err| anyhow::anyhow!("Connect failed for {label} -> {err}"));
        let _ = io_tx.send(IoMessage::ConnectDone {
            generation: gen,
            result,
        });
    });
}

fn finish_connected(
    app: &mut AppState,
    runtime: &mut Runtime,
    info: ConnectionInfo,
    handle: SessionHandle,
    entries: Vec<dd_ftp_core::FileEntry>,
    pending_cwd: Option<String>,
) {
    if let Some(previous) = runtime.replaced.take() {
        spawn_disconnect(Some(previous));
    }
    runtime.handle = Some(handle);
    if let Some(cwd) = pending_cwd {
        app.remote_cwd = cwd;
    }
    reduce(app, Action::SetConnected(true));
    reduce(
        app,
        Action::SetRemoteEntries {
            entries,
            select: SelectPolicy::Reset,
        },
    );
    app.active_connection = Some(info.clone());
    reduce(
        app,
        Action::SetStatus(connected_status(&info, &app.remote_cwd)),
    );
}

async fn connect_task(
    info: ConnectionInfo,
    list_path: String,
    generation: u64,
    io_tx: mpsc::UnboundedSender<IoMessage>,
) -> Result<ConnectOk> {
    match info.protocol {
        Protocol::Sftp => {
            let mut session = SftpSession::default();
            let io_tx_h = io_tx.clone();
            session
                .connect_with_host_key_handler(info.clone(), move |offer| {
                    let (reply, rx) = tokio::sync::oneshot::channel();
                    let _ = io_tx_h.send(IoMessage::HostKeyChallenge {
                        generation,
                        host: offer.host,
                        port: offer.port,
                        fingerprint: offer.fingerprint,
                        changed: offer.changed,
                        reply,
                    });
                    tokio::runtime::Handle::current()
                        .block_on(rx)
                        .unwrap_or(false)
                })
                .await?;
            let entries = session.list_dir(&list_path).await?;
            Ok(ConnectOk::Sftp {
                info,
                session,
                entries,
            })
        }
        Protocol::Ftp | Protocol::Ftps => {
            let mut unified = UnifiedFtpSession::new();
            unified.connect(info.clone()).await?;
            let entries = unified.list_dir(&list_path).await?;
            Ok(ConnectOk::Ftp {
                info,
                session: unified,
                entries,
            })
        }
    }
}

pub(crate) fn connection_info_from_env() -> ConnectionInfo {
    let host = std::env::var("DD_FTP_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let name = std::env::var("DD_FTP_NAME").unwrap_or_else(|_| host.clone());
    let port = std::env::var("DD_FTP_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(22);
    let username = std::env::var("DD_FTP_USER").unwrap_or_else(|_| "user".to_string());
    let password = std::env::var("DD_FTP_PASS").ok();
    // The editor and any other child inherit this process environment.
    // Drop the password after copying it into the connection.
    std::env::remove_var("DD_FTP_PASS");
    let private_key = std::env::var("DD_FTP_KEY").ok();
    let initial_path = std::env::var("DD_FTP_PATH").unwrap_or_else(|_| "/".to_string());

    ConnectionInfo {
        name,
        host,
        port,
        protocol: Protocol::Sftp,
        username,
        password,
        private_key,
        initial_path,
    }
}

fn pane_entries_for_action(app: &AppState, pane: FocusPane) -> Vec<FileEntry> {
    app.entries_for_action(pane).into_iter().cloned().collect()
}

pub(crate) fn queue_upload_selected(app: &mut AppState, runtime: &mut Runtime) {
    if !app.connected {
        reduce(app, Action::SetStatus("Not connected".to_string()));
        return;
    }

    let note = dd_ftp_app::action_sentence("Uploading", &app.action_plan_for(FocusPane::Local));
    let entries = pane_entries_for_action(app, FocusPane::Local);
    enqueue_selected(
        app,
        runtime,
        entries,
        TransferDirection::Upload,
        false,
        Some(note),
    );
}

pub(crate) fn queue_download_selected(app: &mut AppState, runtime: &mut Runtime) {
    if !app.connected {
        reduce(app, Action::SetStatus("Not connected".to_string()));
        return;
    }

    let note = dd_ftp_app::action_sentence("Downloading", &app.action_plan_for(FocusPane::Remote));
    let entries = pane_entries_for_action(app, FocusPane::Remote);
    enqueue_selected(
        app,
        runtime,
        entries,
        TransferDirection::Download,
        false,
        Some(note),
    );
}

pub(crate) fn queue_move_selected(app: &mut AppState, runtime: &mut Runtime) {
    if !app.connected {
        reduce(app, Action::SetStatus("Not connected".to_string()));
        return;
    }
    match app.focus {
        FocusPane::Local => {
            let note =
                dd_ftp_app::action_sentence("Moving", &app.action_plan_for(FocusPane::Local));
            let entries = pane_entries_for_action(app, FocusPane::Local);
            enqueue_selected(
                app,
                runtime,
                entries,
                TransferDirection::Upload,
                true,
                Some(note),
            );
        }
        FocusPane::Remote => {
            let note =
                dd_ftp_app::action_sentence("Moving", &app.action_plan_for(FocusPane::Remote));
            let entries = pane_entries_for_action(app, FocusPane::Remote);
            enqueue_selected(
                app,
                runtime,
                entries,
                TransferDirection::Download,
                true,
                Some(note),
            );
        }
        FocusPane::Queue => {}
    }
}

pub(crate) fn start_remote_edit(app: &mut AppState, runtime: &mut Runtime) {
    if !app.connected {
        reduce(app, Action::SetStatus("Not connected".to_string()));
        return;
    }
    if app.focus != FocusPane::Remote {
        reduce(
            app,
            Action::SetStatus("Focus a remote file to edit".to_string()),
        );
        return;
    }
    if runtime.edit_session.is_some() {
        reduce(
            app,
            Action::SetStatus("Already preparing an edit".to_string()),
        );
        return;
    }
    if io_busy(runtime) || drain_busy(runtime) {
        reduce(app, Action::SetStatus(busy_status(runtime)));
        return;
    }
    let marked = app.marked_live_count(FocusPane::Remote);
    if marked > 1 {
        reduce(
            app,
            Action::SetStatus("Edit one file at a time".to_string()),
        );
        return;
    }
    let Some(entry) = pane_entries_for_action(app, FocusPane::Remote)
        .into_iter()
        .next()
    else {
        reduce(
            app,
            Action::SetStatus("Nothing selected to edit".to_string()),
        );
        return;
    };
    if entry.is_dir() || is_dot_or_dotdot(&entry.name) {
        reduce(
            app,
            Action::SetStatus("Cannot edit a directory".to_string()),
        );
        return;
    }
    let remote_path = match safe_remote_child(&app.remote_cwd, &entry.name) {
        Ok(p) => p,
        Err(_) => {
            reduce(app, Action::ShowError("path escapes directory".to_string()));
            return;
        }
    };
    let host = app
        .active_connection
        .as_ref()
        .map(|c| c.host.as_str())
        .unwrap_or("remote");
    let port = app.active_connection.as_ref().map(|c| c.port).unwrap_or(0);
    let local_path = crate::edit::edit_cache_path(host, port, &remote_path);
    runtime.edit_session = Some(PendingEdit {
        local_path,
        remote_path,
        remote_modified: entry.modified,
        fingerprint: None,
        size_bytes: Some(entry.size),
    });
    if entry.size > crate::edit::EDIT_SIZE_WARN_BYTES {
        app.prompt_target = Some(format!("{:.1} MB", entry.size as f64 / (1024.0 * 1024.0)));
        reduce(
            app,
            Action::ShowChoicePrompt(ChoicePromptKind::ConfirmEditLarge),
        );
        return;
    }
    begin_edit_download(app, runtime);
}

pub(crate) fn begin_edit_download(app: &mut AppState, runtime: &mut Runtime) {
    let Some(edit) = runtime.edit_session.clone() else {
        return;
    };
    if let Err(err) = crate::edit::prepare_edit_cache(&edit.local_path) {
        runtime.edit_session = None;
        reduce(
            app,
            Action::ShowError(format!("Cannot create edit cache: {err}")),
        );
        return;
    }
    reduce(
        app,
        Action::SetWorkerView {
            active_count: runtime.worker_active_count,
            running: runtime.worker_active_count > 0,
            cancel_requested: false,
        },
    );
    let mut job = TransferJob::new(
        edit.local_path.to_string_lossy().into_owned(),
        edit.remote_path.clone(),
        TransferDirection::Download,
    );
    job.size_bytes = edit.size_bytes;
    job.edit_after = true;
    if let Some(info) = app.active_connection.as_ref() {
        job.stamp_site(info);
    }
    app.queue.pending.insert(0, job);
    reduce(
        app,
        Action::SetStatus(format!("Downloading for edit: {}", edit.remote_path)),
    );
}

pub(crate) fn on_edit_download_complete(app: &mut AppState, runtime: &mut Runtime) {
    let Some(edit) = runtime.edit_session.as_mut() else {
        return;
    };
    if let Err(err) = crate::edit::tighten_edit_file(&edit.local_path) {
        reduce(
            app,
            Action::ShowError(format!("Cannot protect edit cache: {err}")),
        );
        return;
    }
    edit.fingerprint = crate::edit::fingerprint(&edit.local_path);
    if crate::edit::looks_binary(&edit.local_path) {
        reduce(
            app,
            Action::ShowChoicePrompt(ChoicePromptKind::ConfirmEditBinary),
        );
        return;
    }
    runtime.editor_ready = true;
}

pub(crate) fn cancel_edit(app: &mut AppState, runtime: &mut Runtime, keep_temp: bool) {
    if let Some(edit) = runtime.edit_session.take() {
        if !keep_temp {
            let _ = std::fs::remove_file(&edit.local_path);
        } else {
            reduce(
                app,
                Action::SetStatus(format!(
                    "Edit cancelled; file kept at {}",
                    edit.local_path.display()
                )),
            );
        }
    }
    runtime.editor_ready = false;
    runtime.edit_check_remote = false;
}

pub(crate) fn enqueue_edit_upload(app: &mut AppState, runtime: &mut Runtime, remote_path: String) {
    let Some(edit) = runtime.edit_session.as_ref() else {
        return;
    };
    let mut job = TransferJob::new(
        edit.local_path.to_string_lossy().into_owned(),
        remote_path,
        TransferDirection::Upload,
    );
    job.size_bytes = std::fs::metadata(&edit.local_path).ok().map(|m| m.len());
    if let Some(info) = app.active_connection.as_ref() {
        job.stamp_site(info);
    }
    app.queue.pending.insert(0, job);
    reduce(app, Action::SetStatus("Uploading edit...".to_string()));
}

pub(crate) fn finish_edit_after_editor(app: &mut AppState, runtime: &mut Runtime, changed: bool) {
    if !changed {
        reduce(app, Action::SetStatus("No edits to upload".to_string()));
        cancel_edit(app, runtime, false);
        return;
    }
    start_edit_recheck(app, runtime);
}

pub(crate) fn start_edit_recheck(app: &mut AppState, runtime: &mut Runtime) {
    if runtime.edit_session.is_none() {
        return;
    }
    if !app.connected {
        if let Some(edit) = &runtime.edit_session {
            reduce(
                app,
                Action::ShowError(format!(
                    "Disconnected; edit kept at {}",
                    edit.local_path.display()
                )),
            );
        }
        return;
    }
    if io_busy(runtime) {
        runtime.edit_recheck_pending = true;
        reduce(
            app,
            Action::SetStatus("Waiting to recheck the remote file".to_string()),
        );
        return;
    }
    let parent = runtime
        .edit_session
        .as_ref()
        .map(|edit| parent_remote_path(&edit.remote_path))
        .unwrap_or_else(|| app.remote_cwd.clone());
    runtime.edit_recheck_pending = false;
    runtime.edit_check_remote = true;
    runtime.list_ok_status = None;
    runtime.list_err_prefix = "Remote list failed".to_string();
    list_remote(app, runtime, parent, SelectPolicy::PreserveName, false);
}

fn show_edit_check_failed(app: &mut AppState, runtime: &Runtime, detail: &str) {
    let path = runtime
        .edit_session
        .as_ref()
        .map(|edit| edit.local_path.display().to_string())
        .unwrap_or_default();
    app.prompt_target = Some(path.clone());
    reduce(
        app,
        Action::ShowChoicePrompt(ChoicePromptKind::EditCheckFailed),
    );
    reduce(
        app,
        Action::SetStatus(format!(
            "Could not recheck the remote file ({detail}). Edit kept at {path}. The check failed, so nothing was uploaded."
        )),
    );
}

pub(crate) fn finish_edit_after_relist(
    app: &mut AppState,
    runtime: &mut Runtime,
    entries: &[FileEntry],
) {
    let Some(edit) = runtime.edit_session.clone() else {
        return;
    };
    let name = remote_basename(&edit.remote_path);
    let remote_now = entries
        .iter()
        .find(|e| e.name == name)
        .and_then(|e| e.modified);
    if dest_is_newer(edit.remote_modified, remote_now) {
        reduce(
            app,
            Action::ShowChoicePrompt(ChoicePromptKind::EditConflict),
        );
        return;
    }
    enqueue_edit_upload(app, runtime, edit.remote_path);
}

fn enqueue_selected(
    app: &mut AppState,
    runtime: &mut Runtime,
    mut entries: Vec<FileEntry>,
    direction: TransferDirection,
    delete_source: bool,
    note: Option<String>,
) {
    match entries.len() {
        0 => {}
        1 => enqueue_entry(
            app,
            runtime,
            entries.remove(0),
            direction,
            delete_source,
            note,
        ),
        _ => enqueue_entries(app, runtime, entries, direction, delete_source, note),
    }
}

pub(crate) fn enqueue_entry(
    app: &mut AppState,
    runtime: &mut Runtime,
    entry: FileEntry,
    direction: TransferDirection,
    delete_source: bool,
    note: Option<String>,
) {
    enqueue_entries(app, runtime, vec![entry], direction, delete_source, note);
}

fn pending_from_entry(
    app: &AppState,
    entry: &FileEntry,
    direction: TransferDirection,
) -> anyhow::Result<PendingFile> {
    let (local_path, remote_path) = match direction {
        TransferDirection::Upload => {
            let remote_path = safe_remote_child(&app.remote_cwd, &entry.name)?;
            (entry.path.clone(), remote_path)
        }
        TransferDirection::Download => {
            let local_path = safe_local_child(Path::new(&app.local_cwd), &entry.name)?
                .to_string_lossy()
                .to_string();
            let remote_path = safe_remote_child(&app.remote_cwd, &entry.name)?;
            (local_path, remote_path)
        }
    };
    Ok(PendingFile {
        local_path,
        remote_path,
        direction,
        size_bytes: Some(entry.size),
        source_modified: entry.modified,
        dest_modified: None,
        delete_source: false,
        checked: false,
    })
}

pub(crate) fn enqueue_entries(
    app: &mut AppState,
    runtime: &mut Runtime,
    entries: Vec<FileEntry>,
    direction: TransferDirection,
    delete_source: bool,
    note: Option<String>,
) {
    if drain_busy(runtime) || io_busy(runtime) {
        reduce(app, Action::SetStatus(busy_status(runtime)));
        return;
    }
    let entries: Vec<FileEntry> = entries
        .into_iter()
        .filter(|e| e.name != "." && e.name != "..")
        .collect();
    if entries.is_empty() {
        return;
    }
    // User-facing u/d/Enter: clear cancel so spawn may run. Drain enqueue does not.
    reduce(
        app,
        Action::SetWorkerView {
            active_count: runtime.worker_active_count,
            running: runtime.worker_active_count > 0,
            cancel_requested: false,
        },
    );

    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for entry in entries {
        if entry.kind == dd_ftp_core::EntryKind::Directory {
            dirs.push(entry);
        } else {
            files.push(entry);
        }
    }

    for file in files {
        match pending_from_entry(app, &file, direction) {
            Ok(mut pending) => {
                pending.delete_source = delete_source;
                runtime.pending_scan.push_back(pending);
            }
            Err(_) => reduce(app, Action::ShowError("path escapes directory".to_string())),
        }
    }

    if !dirs.is_empty() {
        start_scan_entries(app, runtime, dirs, direction, delete_source);
        return;
    }
    drain_scan_next(app, runtime);
    if let Some(note) = note {
        if !note.is_empty() {
            reduce(app, Action::SetStatus(note));
        }
    }
}

pub(crate) fn apply_scan_item(
    pending_scan: &mut VecDeque<PendingFile>,
    mut file: PendingFile,
    delete_source: bool,
) {
    file.delete_source = delete_source;
    pending_scan.push_back(file);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverwriteChoice {
    Skip,
    Overwrite,
    OverwriteAll,
    SkipAll,
    Abort,
    Rename,
    OverwriteNewer,
    SkipNewer,
    RenameNewer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DrainEvent {
    BeginDownload { dest_exists: bool, dest_newer: bool },
    BeginUpload,
    UploadList { dest_exists: bool, dest_newer: bool },
    UploadParentMissing,
    UploadParentsCreated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DrainStep {
    ListParent(String),
    CreateParents,
    Enqueue,
    Skip,
    Prompt,
    RenameAuto,
}

pub(crate) fn dest_is_newer(source: Option<DateTime<Utc>>, dest: Option<DateTime<Utc>>) -> bool {
    match (source, dest) {
        (Some(source), Some(dest)) => dest > source,
        _ => false,
    }
}

pub(crate) fn local_mtime(path: &str) -> Option<DateTime<Utc>> {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(DateTime::<Utc>::from)
}

pub(crate) fn uniquify_filename(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() && !e.contains('/') => {
            (s.to_string(), format!(".{e}"))
        }
        _ => (name.to_string(), String::new()),
    };
    for n in 1..10_000 {
        let candidate = format!("{stem}-{n}{ext}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    format!("{stem}-copy{ext}")
}

pub(crate) fn resolve_conflict(
    dest_exists: bool,
    dest_newer: bool,
    policy: OverwritePolicy,
) -> DrainStep {
    if !dest_exists {
        return DrainStep::Enqueue;
    }
    match policy {
        OverwritePolicy::Ask => DrainStep::Prompt,
        OverwritePolicy::OverwriteAll => DrainStep::Enqueue,
        OverwritePolicy::SkipAll => DrainStep::Skip,
        OverwritePolicy::OverwriteNewer => {
            if dest_newer {
                DrainStep::Enqueue
            } else {
                DrainStep::Prompt
            }
        }
        OverwritePolicy::SkipNewer => {
            if dest_newer {
                DrainStep::Skip
            } else {
                DrainStep::Prompt
            }
        }
        OverwritePolicy::RenameNewer => {
            if dest_newer {
                DrainStep::RenameAuto
            } else {
                DrainStep::Prompt
            }
        }
    }
}

pub(crate) fn drain_step(
    file: &PendingFile,
    event: DrainEvent,
    policy: OverwritePolicy,
) -> DrainStep {
    match (file.direction, event) {
        (
            TransferDirection::Download,
            DrainEvent::BeginDownload {
                dest_exists,
                dest_newer,
            },
        ) => resolve_conflict(dest_exists, dest_newer, policy),
        (TransferDirection::Upload, DrainEvent::BeginUpload) => {
            DrainStep::ListParent(parent_remote_path(&file.remote_path))
        }
        (
            TransferDirection::Upload,
            DrainEvent::UploadList {
                dest_exists,
                dest_newer,
            },
        ) => resolve_conflict(dest_exists, dest_newer, policy),
        (TransferDirection::Upload, DrainEvent::UploadParentMissing) => DrainStep::CreateParents,
        (TransferDirection::Upload, DrainEvent::UploadParentsCreated) => {
            resolve_conflict(false, false, policy)
        }
        _ => DrainStep::Skip,
    }
}

pub(crate) fn remote_mkdir_chain(cwd: &str, dest_parent: &str) -> anyhow::Result<Vec<String>> {
    if dest_parent == cwd || dest_parent.is_empty() {
        return Ok(Vec::new());
    }
    let cwd_trim = cwd.trim_end_matches('/');
    let prefix = if cwd_trim.is_empty() { "/" } else { cwd_trim };
    let rel = dest_parent
        .strip_prefix(prefix)
        .unwrap_or(dest_parent)
        .trim_start_matches('/');
    if rel.is_empty() {
        return Ok(Vec::new());
    }
    let mut acc = if prefix.is_empty() {
        "/".to_string()
    } else {
        prefix.to_string()
    };
    let mut out = Vec::new();
    for comp in rel.split('/') {
        if comp.is_empty() {
            continue;
        }
        acc = safe_remote_child(&acc, comp)?;
        out.push(acc.clone());
    }
    Ok(out)
}

fn remote_basename(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

pub(crate) fn enqueue_pending_file(app: &mut AppState, file: PendingFile) {
    if !file.checked {
        return;
    }
    let mut job = TransferJob::new(file.local_path, file.remote_path, file.direction);
    job.size_bytes = file.size_bytes;
    job.delete_source = file.delete_source;
    if let Some(info) = app.active_connection.as_ref() {
        job.stamp_site(info);
    }
    // Drain enqueue must not clear worker_cancel_requested (QueueTransfer does).
    app.queue.enqueue(job);
    reduce(
        app,
        Action::SetStatus(format!("Queue: {} pending", app.queue.pending.len())),
    );
}

fn enqueue_resolved(app: &mut AppState, mut file: PendingFile) {
    file.checked = true;
    enqueue_pending_file(app, file);
}

/// Retry stays on the job's site. A match goes through the conflict check before a write.
pub(crate) fn retry_transfers(app: &mut AppState, runtime: &mut Runtime, pick: RetryPick) {
    let active = app.active_connection.clone();
    let plan = app.queue.plan_retry(pick, active.as_ref());
    let cleaning = !plan.cleanup.is_empty();
    if cleaning {
        settle_cleanups(app, runtime, plan.cleanup);
    }
    if plan.recheck.is_empty() {
        if !cleaning {
            if plan.cleanup_blocked.is_empty() {
                reduce(app, Action::SetStatus(retry_status(0, &plan.refused)));
            } else {
                reduce(
                    app,
                    Action::SetStatus(format!(
                        "{COPIED_SOURCE_RETAINED}. {}.",
                        reconnect_offer(&plan.cleanup_blocked)
                    )),
                );
            }
        }
        return;
    }
    reduce(
        app,
        Action::SetWorkerView {
            active_count: runtime.worker_active_count,
            running: runtime.worker_active_count > 0,
            cancel_requested: false,
        },
    );
    let n = plan.recheck.len();
    let refused = plan.refused.clone();
    for job in plan.recheck {
        runtime.pending_scan.push_back(PendingFile::from_job(&job));
    }
    reduce(app, Action::SetStatus(retry_status(n, &refused)));
    drain_scan_next(app, runtime);
}

/// Delete retained move sources. Does not enqueue a transfer or list the destination.
fn settle_cleanups(app: &mut AppState, runtime: &mut Runtime, jobs: Vec<TransferJob>) {
    for job in jobs {
        match job.direction {
            TransferDirection::Upload => {
                match delete_local_source(std::path::Path::new(&job.local_path)) {
                    SourceDelete::Removed => {
                        if let Some(mut existing) = app.queue.dismiss_failed(job.id) {
                            existing.source_retained = false;
                            existing.last_error = None;
                            reduce(app, Action::MarkTransferCompleted(existing));
                        }
                        reduce(app, Action::SetStatus("Source removed".to_string()));
                    }
                    SourceDelete::Retained => {
                        if let Some(existing) =
                            app.queue.failed.iter_mut().find(|item| item.id == job.id)
                        {
                            existing.source_retained = true;
                            existing.last_error = Some(COPIED_SOURCE_RETAINED.to_string());
                        }
                        reduce(app, Action::SetStatus(COPIED_SOURCE_RETAINED.to_string()));
                    }
                }
            }
            TransferDirection::Download => {
                if !runtime.pending_delete.is_empty() || !runtime.cleanup_jobs.is_empty() {
                    reduce(app, Action::SetStatus(COPIED_SOURCE_RETAINED.to_string()));
                    continue;
                }
                let name = job
                    .remote_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&job.remote_path)
                    .to_string();
                let path = job.remote_path.clone();
                runtime.cleanup_jobs.push_back(job);
                runtime.pending_delete.push_back(PendingDelete {
                    name,
                    path,
                    is_dir: false,
                    remote: true,
                });
                reduce(app, Action::SetStatus("Removing source".to_string()));
            }
        }
    }
    if !runtime.pending_delete.is_empty() && runtime.in_flight.is_none() {
        crate::fs_ops::start_next_delete(app, runtime);
    }
}

/// Leave unchecked scan rows where they are. Cancel must not make them runnable.
pub(crate) fn park_pending_scan(app: &mut AppState, runtime: &mut Runtime) {
    let _ = app;
    runtime.mkdir_queue.clear();
    reset_overwrite_policy(runtime);
}

pub(crate) fn maybe_resume_drain(app: &mut AppState, runtime: &mut Runtime) {
    if runtime.edit_recheck_pending && !io_busy(runtime) {
        runtime.edit_recheck_pending = false;
        start_edit_recheck(app, runtime);
        return;
    }
    if app.worker_cancel_requested {
        return;
    }
    if runtime.scan_generation.is_some() {
        return;
    }
    if !runtime.pending_scan.is_empty() {
        drain_scan_next(app, runtime);
        return;
    }
    if !runtime.pending_delete.is_empty() {
        crate::fs_ops::start_next_delete(app, runtime);
    }
}

pub(crate) fn drain_scan_next(app: &mut AppState, runtime: &mut Runtime) {
    if app.worker_cancel_requested {
        return;
    }
    if io_busy(runtime) {
        return;
    }
    if app.is_choice_prompt()
        || matches!(
            app.prompt_kind,
            Some(PromptKind::Text(TextPromptKind::OverwriteRename))
        )
    {
        return;
    }

    loop {
        let Some(file) = runtime.pending_scan.front().cloned() else {
            reset_overwrite_policy(runtime);
            runtime.mkdir_queue.clear();
            clear_listed_parent(runtime);
            return;
        };
        match file.direction {
            TransferDirection::Download => {
                let dest_exists = Path::new(&file.local_path).exists();
                let dest_modified = if dest_exists {
                    local_mtime(&file.local_path)
                } else {
                    None
                };
                if let Some(front) = runtime.pending_scan.front_mut() {
                    front.dest_modified = dest_modified;
                }
                let dest_newer = dest_is_newer(file.source_modified, dest_modified);
                match drain_step(
                    &file,
                    DrainEvent::BeginDownload {
                        dest_exists,
                        dest_newer,
                    },
                    runtime.overwrite_policy,
                ) {
                    DrainStep::Enqueue => {
                        runtime.pending_scan.pop_front();
                        enqueue_resolved(app, file);
                    }
                    DrainStep::Skip => {
                        runtime.pending_scan.pop_front();
                    }
                    DrainStep::Prompt => {
                        show_overwrite_prompt(app, runtime);
                        return;
                    }
                    DrainStep::RenameAuto => {
                        if let Some(mut file) = runtime.pending_scan.pop_front() {
                            apply_auto_rename(app, runtime, &mut file);
                            enqueue_resolved(app, file);
                        }
                    }
                    _ => return,
                }
            }
            TransferDirection::Upload => {
                let parent =
                    match drain_step(&file, DrainEvent::BeginUpload, runtime.overwrite_policy) {
                        DrainStep::ListParent(parent) => parent,
                        _ => return,
                    };
                let cached = runtime.listed_parent.as_deref();
                if upload_list_use(cached, &parent, false, false, runtime.replace_recheck)
                    == UploadListUse::Request
                {
                    request_list(app, runtime, parent, SelectPolicy::PreserveName, true);
                    return;
                }
                let dest_name = remote_basename(&file.remote_path);
                let dest_entry = runtime
                    .listed_rows
                    .iter()
                    .find(|entry| entry.name == dest_name);
                let dest_exists = dest_entry.is_some();
                let dest_modified = dest_entry.and_then(|entry| entry.modified);
                if let Some(front) = runtime.pending_scan.front_mut() {
                    front.dest_modified = dest_modified;
                }
                let dest_newer = dest_is_newer(file.source_modified, dest_modified);
                let step = drain_step(
                    &file,
                    DrainEvent::UploadList {
                        dest_exists,
                        dest_newer,
                    },
                    runtime.overwrite_policy,
                );
                let replacing = matches!(step, DrainStep::Enqueue);
                match upload_list_use(
                    runtime.listed_parent.as_deref(),
                    &parent,
                    dest_exists,
                    replacing,
                    runtime.replace_recheck,
                ) {
                    UploadListUse::Recheck => {
                        runtime.replace_recheck = true;
                        runtime.listed_parent = None;
                        runtime.listed_rows.clear();
                        request_list(app, runtime, parent, SelectPolicy::PreserveName, true);
                        return;
                    }
                    UploadListUse::Request => {
                        request_list(app, runtime, parent, SelectPolicy::PreserveName, true);
                        return;
                    }
                    UploadListUse::Reuse => {
                        if !apply_drain_conflict(app, runtime, file, dest_exists, dest_newer) {
                            return;
                        }
                    }
                }
            }
        }
    }
}

pub(crate) fn handle_drain_list_result(
    app: &mut AppState,
    runtime: &mut Runtime,
    result: Result<Vec<FileEntry>, anyhow::Error>,
) {
    if app.worker_cancel_requested {
        return;
    }
    let Some(file) = runtime.pending_scan.front().cloned() else {
        return;
    };
    let dest_name = remote_basename(&file.remote_path);
    match result {
        Ok(entries) => {
            let parent = parent_remote_path(&file.remote_path);
            runtime.listed_parent = Some(parent);
            runtime.listed_rows = entries.clone();
            runtime.listed_dest_names = entries.iter().map(|e| e.name.clone()).collect();
            runtime.replace_recheck = false;
            let dest_entry = entries.iter().find(|e| e.name == dest_name);
            let dest_exists = dest_entry.is_some();
            let dest_modified = dest_entry.and_then(|e| e.modified);
            if let Some(front) = runtime.pending_scan.front_mut() {
                front.dest_modified = dest_modified;
            }
            let dest_newer = dest_is_newer(file.source_modified, dest_modified);
            if apply_drain_conflict(app, runtime, file, dest_exists, dest_newer) {
                drain_scan_next(app, runtime);
            }
        }
        Err(err) => {
            let parent = parent_remote_path(&file.remote_path);
            if parent == app.remote_cwd {
                reduce(app, Action::ShowError(format!("Remote list failed: {err}")));
                runtime.pending_scan.pop_front();
                drain_scan_next(app, runtime);
                return;
            }
            match drain_step(
                &file,
                DrainEvent::UploadParentMissing,
                runtime.overwrite_policy,
            ) {
                DrainStep::CreateParents => match remote_mkdir_chain(&app.remote_cwd, &parent) {
                    Ok(chain) if !chain.is_empty() => {
                        runtime.mkdir_queue = chain.into();
                        drain_mkdir_next(app, runtime);
                    }
                    Ok(_) => {
                        if apply_drain_conflict(app, runtime, file, false, false) {
                            drain_scan_next(app, runtime);
                        }
                    }
                    Err(_) => {
                        reduce(app, Action::ShowError("path escapes directory".to_string()));
                        runtime.pending_scan.pop_front();
                        drain_scan_next(app, runtime);
                    }
                },
                _ => {
                    runtime.pending_scan.pop_front();
                    drain_scan_next(app, runtime);
                }
            }
        }
    }
}

fn apply_drain_conflict(
    app: &mut AppState,
    runtime: &mut Runtime,
    file: PendingFile,
    dest_exists: bool,
    dest_newer: bool,
) -> bool {
    match drain_step(
        &file,
        DrainEvent::UploadList {
            dest_exists,
            dest_newer,
        },
        runtime.overwrite_policy,
    ) {
        DrainStep::Enqueue => {
            runtime.pending_scan.pop_front();
            enqueue_resolved(app, file);
            true
        }
        DrainStep::Skip => {
            runtime.pending_scan.pop_front();
            true
        }
        DrainStep::Prompt => {
            show_overwrite_prompt(app, runtime);
            false
        }
        DrainStep::RenameAuto => {
            if let Some(mut file) = runtime.pending_scan.pop_front() {
                apply_auto_rename(app, runtime, &mut file);
                enqueue_resolved(app, file);
            }
            true
        }
        _ => false,
    }
}

/// One parent listing covers every file in that directory. A later replacement
/// asks for a fresh listing. The first listing of a parent is already fresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UploadListUse {
    Request,
    Recheck,
    Reuse,
}

pub(crate) fn upload_list_use(
    cached_parent: Option<&str>,
    parent: &str,
    exists: bool,
    replacing: bool,
    recheck_inflight: bool,
) -> UploadListUse {
    if !cached_parent.is_some_and(|cached| cached == parent) {
        return UploadListUse::Request;
    }
    if exists && replacing && !recheck_inflight {
        return UploadListUse::Recheck;
    }
    UploadListUse::Reuse
}

pub(crate) fn is_already_exists_error(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(ioe) = cause.downcast_ref::<std::io::Error>() {
            if ioe.kind() == std::io::ErrorKind::AlreadyExists {
                return true;
            }
        }
    }
    let msg = err.to_string().to_lowercase();
    msg.contains("already exists")
        || msg.contains("file exists")
        || msg.contains("directory exists")
        || msg.contains("folder exists")
        || msg.contains("file exist")
}

pub(crate) fn drain_mkdir_outcome(result: Result<(), anyhow::Error>) -> Result<(), anyhow::Error> {
    match result {
        Ok(()) => Ok(()),
        Err(err) if is_already_exists_error(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

pub(crate) fn handle_drain_mkdir_result(
    app: &mut AppState,
    runtime: &mut Runtime,
    result: Result<(), anyhow::Error>,
) {
    if app.worker_cancel_requested {
        return;
    }
    match drain_mkdir_outcome(result) {
        Ok(()) => {
            clear_listed_parent(runtime);
            runtime.mkdir_queue.pop_front();
            if runtime.mkdir_queue.is_empty() {
                if let Some(file) = runtime.pending_scan.front().cloned() {
                    match drain_step(
                        &file,
                        DrainEvent::UploadParentsCreated,
                        runtime.overwrite_policy,
                    ) {
                        DrainStep::Enqueue => {
                            runtime.pending_scan.pop_front();
                            enqueue_resolved(app, file);
                        }
                        DrainStep::Skip => {
                            runtime.pending_scan.pop_front();
                        }
                        DrainStep::Prompt => {
                            show_overwrite_prompt(app, runtime);
                            return;
                        }
                        DrainStep::RenameAuto => {
                            if let Some(mut file) = runtime.pending_scan.pop_front() {
                                apply_auto_rename(app, runtime, &mut file);
                                enqueue_resolved(app, file);
                            }
                        }
                        _ => {}
                    }
                }
                drain_scan_next(app, runtime);
            } else {
                drain_mkdir_next(app, runtime);
            }
        }
        Err(err) => {
            reduce(
                app,
                Action::ShowError(format!("Create folder failed: {err}")),
            );
            runtime.mkdir_queue.clear();
            runtime.pending_scan.pop_front();
            drain_scan_next(app, runtime);
        }
    }
}

fn drain_mkdir_next(app: &mut AppState, runtime: &mut Runtime) {
    if app.worker_cancel_requested {
        return;
    }
    let Some(path) = runtime.mkdir_queue.front().cloned() else {
        drain_scan_next(app, runtime);
        return;
    };
    request_fs(app, runtime, FsKind::CreateFolder, path);
}

pub(crate) fn show_create_collision(app: &mut AppState, name: &str) {
    reduce(
        app,
        Action::ShowChoicePrompt(ChoicePromptKind::CreateCollision),
    );
    app.prompt_target = Some(name.to_string());
    select_visible_name(app, name);
    reduce(app, Action::SetStatus(format!("'{name}' already exists.")));
}

fn select_visible_name(app: &mut AppState, name: &str) {
    match app.focus {
        FocusPane::Local => {
            if let Some(index) = app
                .visible_local()
                .iter()
                .position(|entry| entry.name == name)
            {
                app.selected_local = index;
            }
        }
        FocusPane::Remote => {
            if let Some(index) = app
                .visible_remote()
                .iter()
                .position(|entry| entry.name == name)
            {
                app.selected_remote = index;
            }
        }
        FocusPane::Queue => {}
    }
}

pub(crate) fn show_overwrite_prompt(app: &mut AppState, runtime: &Runtime) {
    let Some(current) = runtime.pending_scan.front().cloned() else {
        return;
    };
    let remaining: Vec<PendingFile> = runtime.pending_scan.iter().skip(1).cloned().collect();
    app.overwrite = Some(OverwritePrompt {
        current,
        remaining,
        apply_all: runtime.overwrite_policy,
    });
    reduce(app, Action::ShowChoicePrompt(ChoicePromptKind::Overwrite));
}

pub(crate) fn apply_overwrite_choice(
    app: &mut AppState,
    runtime: &mut Runtime,
    choice: OverwriteChoice,
) {
    match choice {
        OverwriteChoice::Skip => {
            reduce(app, Action::CancelPrompt);
            runtime.pending_scan.pop_front();
            drain_scan_next(app, runtime);
        }
        OverwriteChoice::Overwrite => {
            reduce(app, Action::CancelPrompt);
            if let Some(file) = runtime.pending_scan.pop_front() {
                enqueue_resolved(app, file);
            }
            drain_scan_next(app, runtime);
        }
        OverwriteChoice::OverwriteAll => {
            runtime.overwrite_policy = OverwritePolicy::OverwriteAll;
            reduce(
                app,
                Action::SetOverwritePolicy(OverwritePolicy::OverwriteAll),
            );
            reduce(app, Action::CancelPrompt);
            if let Some(file) = runtime.pending_scan.pop_front() {
                enqueue_resolved(app, file);
            }
            drain_scan_next(app, runtime);
        }
        OverwriteChoice::SkipAll => {
            runtime.overwrite_policy = OverwritePolicy::SkipAll;
            reduce(app, Action::SetOverwritePolicy(OverwritePolicy::SkipAll));
            reduce(app, Action::CancelPrompt);
            runtime.pending_scan.pop_front();
            drain_scan_next(app, runtime);
        }
        OverwriteChoice::Abort => {
            clear_scan_state(runtime);
            reduce(app, Action::CancelPrompt);
        }
        OverwriteChoice::OverwriteNewer => {
            runtime.overwrite_policy = OverwritePolicy::OverwriteNewer;
            reduce(
                app,
                Action::SetOverwritePolicy(OverwritePolicy::OverwriteNewer),
            );
            reduce(app, Action::CancelPrompt);
            if let Some(file) = runtime.pending_scan.pop_front() {
                enqueue_resolved(app, file);
            }
            drain_scan_next(app, runtime);
        }
        OverwriteChoice::SkipNewer => {
            runtime.overwrite_policy = OverwritePolicy::SkipNewer;
            reduce(app, Action::SetOverwritePolicy(OverwritePolicy::SkipNewer));
            reduce(app, Action::CancelPrompt);
            runtime.pending_scan.pop_front();
            drain_scan_next(app, runtime);
        }
        OverwriteChoice::RenameNewer => {
            runtime.overwrite_policy = OverwritePolicy::RenameNewer;
            reduce(
                app,
                Action::SetOverwritePolicy(OverwritePolicy::RenameNewer),
            );
            reduce(app, Action::CancelPrompt);
            if let Some(mut file) = runtime.pending_scan.pop_front() {
                apply_auto_rename(app, runtime, &mut file);
                enqueue_resolved(app, file);
            }
            drain_scan_next(app, runtime);
        }
        OverwriteChoice::Rename => {
            reduce(app, Action::CancelPrompt);
            app.show_prompt = true;
            app.prompt_kind = Some(PromptKind::Text(TextPromptKind::OverwriteRename));
            let current_name = runtime
                .pending_scan
                .front()
                .map(|f| match f.direction {
                    TransferDirection::Upload => remote_basename(&f.remote_path),
                    TransferDirection::Download => Path::new(&f.local_path)
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default(),
                })
                .unwrap_or_default();
            app.prompt_value = dd_ftp_app::TextField::from_str(&current_name);
        }
    }
}

/// Apply a rename dest. `false` keeps the rename prompt open and the file at front.
pub(crate) fn apply_overwrite_rename(
    app: &mut AppState,
    runtime: &mut Runtime,
    new_name: &str,
) -> bool {
    let Some(mut file) = runtime.pending_scan.front().cloned() else {
        return true;
    };
    match file.direction {
        TransferDirection::Upload => {
            let parent = parent_remote_path(&file.remote_path);
            match safe_remote_child(&parent, new_name) {
                Ok(p) => file.remote_path = p,
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    return false;
                }
            }
        }
        TransferDirection::Download => {
            let parent = Path::new(&file.local_path)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(&app.local_cwd));
            match safe_local_child(&parent, new_name) {
                Ok(p) => file.local_path = p.to_string_lossy().to_string(),
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    return false;
                }
            }
        }
    }
    let live;
    let queued;
    match file.direction {
        TransferDirection::Upload => {
            live = runtime.listed_dest_names.iter().cloned().collect();
            queued = queued_dest_names(app, runtime, TransferDirection::Upload);
        }
        TransferDirection::Download => {
            let parent = Path::new(&file.local_path)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(&app.local_cwd));
            live = if parent.join(new_name).exists() {
                vec![new_name.to_string()]
            } else {
                Vec::new()
            };
            queued = queued_dest_names(app, runtime, TransferDirection::Download);
        }
    }
    if destination_name_taken(new_name, &live, &queued) {
        reduce(
            app,
            Action::SetStatus(format!(
                "{new_name} is already in use. Choose another name."
            )),
        );
        return false;
    }
    if let Some(front) = runtime.pending_scan.front_mut() {
        *front = file;
    }
    true
}

fn queued_dest_names(
    app: &AppState,
    runtime: &Runtime,
    direction: TransferDirection,
) -> Vec<String> {
    let mut names = Vec::new();
    for (index, file) in runtime.pending_scan.iter().enumerate() {
        if index == 0 || file.direction != direction {
            continue;
        }
        names.push(dest_basename(file));
    }
    for job in app.queue.pending.iter().chain(app.queue.active.iter()) {
        if job.direction != direction {
            continue;
        }
        let path = match direction {
            TransferDirection::Upload => job.remote_path.as_str(),
            TransferDirection::Download => job.local_path.as_str(),
        };
        names.push(remote_basename(path));
    }
    names
}

fn dest_basename(file: &PendingFile) -> String {
    match file.direction {
        TransferDirection::Upload => remote_basename(&file.remote_path),
        TransferDirection::Download => Path::new(&file.local_path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| remote_basename(&file.local_path)),
    }
}

fn job_dest_basenames(app: &AppState, direction: TransferDirection) -> HashSet<String> {
    app.queue
        .pending
        .iter()
        .chain(app.queue.active.iter())
        .filter(|job| job.direction == direction)
        .map(|job| {
            let path = match direction {
                TransferDirection::Upload => job.remote_path.as_str(),
                TransferDirection::Download => job.local_path.as_str(),
            };
            remote_basename(path)
        })
        .collect()
}

fn apply_auto_rename(app: &AppState, runtime: &mut Runtime, file: &mut PendingFile) {
    match file.direction {
        TransferDirection::Download => {
            let parent = Path::new(&file.local_path)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(&app.local_cwd));
            let name = Path::new(&file.local_path)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| remote_basename(&file.local_path));
            let queued_jobs = job_dest_basenames(app, TransferDirection::Download);
            let queued_scan: HashSet<String> = runtime
                .pending_scan
                .iter()
                .filter(|item| item.direction == TransferDirection::Download)
                .map(dest_basename)
                .collect();
            let unique = uniquify_filename(&name, |candidate| {
                parent.join(candidate).exists()
                    || queued_jobs.contains(candidate)
                    || queued_scan.contains(candidate)
            });
            if let Ok(p) = safe_local_child(&parent, &unique) {
                file.local_path = p.to_string_lossy().to_string();
            }
        }
        TransferDirection::Upload => {
            let parent = parent_remote_path(&file.remote_path);
            let name = remote_basename(&file.remote_path);
            let queued_scan: HashSet<String> = runtime
                .pending_scan
                .iter()
                .map(|item| remote_basename(&item.remote_path))
                .collect();
            let queued_jobs = job_dest_basenames(app, TransferDirection::Upload);
            let unique = uniquify_filename(&name, |candidate| {
                runtime.listed_dest_names.contains(candidate)
                    || queued_scan.contains(candidate)
                    || queued_jobs.contains(candidate)
            });
            if let Ok(p) = safe_remote_child(&parent, &unique) {
                runtime.listed_dest_names.insert(unique);
                file.remote_path = p;
            }
        }
    }
}

pub(crate) fn start_scan_entries(
    app: &mut AppState,
    runtime: &mut Runtime,
    entries: Vec<FileEntry>,
    direction: TransferDirection,
    delete_source: bool,
) {
    if io_busy(runtime) || runtime.scan_generation.is_some() {
        return;
    }
    let entries: Vec<FileEntry> = entries
        .into_iter()
        .filter(|e| e.name != "." && e.name != "..")
        .collect();
    if entries.is_empty() {
        return;
    }
    let gen = runtime.generation;
    runtime.scan_delete_source = delete_source;
    runtime.scan_generation = Some(gen);
    let label = if entries.len() == 1 {
        entries[0].name.clone()
    } else {
        format!("{} items", entries.len())
    };
    let msg = format!("Scanning {label}...");
    app.toast = Some(Toast::info(msg.clone()));
    reduce(app, Action::SetStatus(msg));

    let io_tx = runtime.io_tx.clone();
    match direction {
        TransferDirection::Upload => {
            let mut roots = Vec::new();
            for entry in &entries {
                match safe_remote_child(&app.remote_cwd, &entry.name) {
                    Ok(remote_root) => roots.push((PathBuf::from(&entry.path), remote_root)),
                    Err(_) => {
                        runtime.scan_generation = None;
                        reduce(app, Action::ShowError("path escapes directory".to_string()));
                        drain_scan_next(app, runtime);
                        return;
                    }
                }
            }
            tokio::task::spawn_blocking(move || {
                let mut all = Vec::new();
                for (local_root, remote_root) in roots {
                    match walk_local_files(&local_root, &remote_root) {
                        Ok(files) => all.extend(files),
                        Err(err) => {
                            let _ = io_tx.send(IoMessage::ScanError {
                                generation: gen,
                                error: err.to_string(),
                            });
                            return;
                        }
                    }
                }
                for file in all {
                    let _ = io_tx.send(IoMessage::ScanItem {
                        generation: gen,
                        file,
                    });
                }
                let _ = io_tx.send(IoMessage::ScanDone { generation: gen });
            });
        }
        TransferDirection::Download => {
            let Some(info) = app.active_connection.clone() else {
                runtime.scan_generation = None;
                reduce(app, Action::SetStatus("Not connected".to_string()));
                drain_scan_next(app, runtime);
                return;
            };
            let mut roots = Vec::new();
            for entry in &entries {
                let remote_root = match safe_remote_child(&app.remote_cwd, &entry.name) {
                    Ok(p) => p,
                    Err(_) => {
                        runtime.scan_generation = None;
                        reduce(app, Action::ShowError("path escapes directory".to_string()));
                        drain_scan_next(app, runtime);
                        return;
                    }
                };
                let local_root = match safe_local_child(Path::new(&app.local_cwd), &entry.name) {
                    Ok(p) => p,
                    Err(_) => {
                        runtime.scan_generation = None;
                        reduce(app, Action::ShowError("path escapes directory".to_string()));
                        drain_scan_next(app, runtime);
                        return;
                    }
                };
                roots.push((remote_root, local_root));
            }
            tokio::spawn(async move {
                match walk_remote_files(info, roots, gen, io_tx.clone()).await {
                    Ok(()) => {
                        let _ = io_tx.send(IoMessage::ScanDone { generation: gen });
                    }
                    Err(err) => {
                        let _ = io_tx.send(IoMessage::ScanError {
                            generation: gen,
                            error: err.to_string(),
                        });
                    }
                }
            });
        }
    }
}

/// Local recursive walk. Reads only; never creates destination directories.
pub(crate) fn walk_local_files(root: &Path, remote_root: &str) -> anyhow::Result<Vec<PendingFile>> {
    let mut out = Vec::new();
    let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut stack = vec![(root.to_path_buf(), remote_root.to_string())];
    while let Some((local_dir, remote_dir)) = stack.pop() {
        let rd = match std::fs::read_dir(&local_dir) {
            Ok(rd) => rd,
            Err(err) => anyhow::bail!("read_dir {}: {err}", local_dir.display()),
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == "." || name_str == ".." {
                continue;
            }
            let meta = match std::fs::symlink_metadata(entry.path()) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                // Follow a file symlink only when its target stays inside this
                // walk. Directory links and links that leave the tree are skipped
                // so a planted symlink cannot upload or recurse outside the folder.
                let Ok(target) = std::fs::canonicalize(entry.path()) else {
                    continue;
                };
                if !target.starts_with(&root_canon) || target.is_dir() {
                    continue;
                }
            }
            if ft.is_dir() {
                let child_remote = safe_remote_child(&remote_dir, name_str.as_ref())?;
                stack.push((entry.path(), child_remote));
            } else {
                let remote_path = safe_remote_child(&remote_dir, name_str.as_ref())?;
                out.push(PendingFile {
                    local_path: entry.path().to_string_lossy().into_owned(),
                    remote_path,
                    direction: TransferDirection::Upload,
                    size_bytes: Some(meta.len()),
                    source_modified: meta.modified().ok().map(DateTime::<Utc>::from),
                    dest_modified: None,
                    delete_source: false,
                    checked: false,
                });
            }
        }
    }
    Ok(out)
}

async fn walk_remote_files(
    info: ConnectionInfo,
    roots: Vec<(String, PathBuf)>,
    generation: u64,
    tx: mpsc::UnboundedSender<IoMessage>,
) -> Result<()> {
    let mut stack = roots;
    match info.protocol {
        Protocol::Sftp => {
            let mut session = SftpSession::default();
            session.connect(info).await?;
            while let Some((remote_dir, local_dir)) = stack.pop() {
                let entries = session.list_dir(&remote_dir).await?;
                push_remote_entries(
                    &mut stack,
                    &tx,
                    generation,
                    &remote_dir,
                    &local_dir,
                    entries,
                )?;
            }
            Ok(())
        }
        Protocol::Ftp | Protocol::Ftps => {
            let mut unified = UnifiedFtpSession::new();
            unified.connect(info).await?;
            let mut walk_err = None;
            while let Some((remote_dir, local_dir)) = stack.pop() {
                match unified.list_dir(&remote_dir).await {
                    Ok(entries) => {
                        if let Err(err) = push_remote_entries(
                            &mut stack,
                            &tx,
                            generation,
                            &remote_dir,
                            &local_dir,
                            entries,
                        ) {
                            walk_err = Some(err);
                            break;
                        }
                    }
                    Err(err) => {
                        walk_err = Some(err);
                        break;
                    }
                }
            }
            unified.disconnect().await.ok();
            match walk_err {
                Some(err) => Err(err),
                None => Ok(()),
            }
        }
    }
}

fn push_remote_entries(
    stack: &mut Vec<(String, PathBuf)>,
    tx: &mpsc::UnboundedSender<IoMessage>,
    generation: u64,
    remote_dir: &str,
    local_dir: &Path,
    entries: Vec<FileEntry>,
) -> Result<()> {
    for entry in entries {
        if entry.name == "." || entry.name == ".." {
            continue;
        }
        if entry.is_dir() {
            let child_remote = safe_remote_child(remote_dir, &entry.name)?;
            let child_local = safe_local_child(local_dir, &entry.name)?;
            stack.push((child_remote, child_local));
        } else {
            let remote_path = safe_remote_child(remote_dir, &entry.name)?;
            let local_path = safe_local_child(local_dir, &entry.name)?;
            let _ = tx.send(IoMessage::ScanItem {
                generation,
                file: PendingFile {
                    local_path: local_path.to_string_lossy().into_owned(),
                    remote_path,
                    direction: TransferDirection::Download,
                    size_bytes: Some(entry.size),
                    source_modified: entry.modified,
                    dest_modified: None,
                    delete_source: false,
                    checked: false,
                },
            });
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn test_runtime() -> (Runtime, mpsc::UnboundedReceiver<IoMessage>) {
    let (io_tx, io_rx) = mpsc::unbounded_channel();
    let mut runtime = Runtime::new(io_tx);
    runtime.generation = 1;
    (runtime, io_rx)
}

#[cfg(test)]
mod scan_tests {
    use std::path::{Component, Path};

    use super::*;
    use chrono::{DateTime, Utc};
    use dd_ftp_app::{
        reduce, Action, AppState, OverwritePolicy, PendingFile, PromptKind, SelectPolicy,
        TextPromptKind,
    };
    use dd_ftp_core::TransferDirection;

    fn pending_upload(local: &str, remote: &str) -> PendingFile {
        let mut file = PendingFile::new(local, remote, TransferDirection::Upload);
        file.size_bytes = Some(1);
        file
    }

    #[test]
    fn walk_local_tree_emits_nested_and_hidden_never_dotdot() {
        let root = std::env::temp_dir().join(format!(
            "dd_ftp_walk_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let nested = root.join("a").join("b");
        std::fs::create_dir_all(&nested).expect("nested dir");
        std::fs::write(nested.join("c.txt"), b"hi").expect("c.txt");
        std::fs::write(root.join("a").join(".hidden"), b"dot").expect(".hidden");

        let files = walk_local_files(&root.join("a"), "/pub/a").expect("walk");
        let names: Vec<String> = files
            .iter()
            .map(|f| {
                Path::new(&f.local_path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(files.len(), 2, "expected c.txt and .hidden, got {names:?}");
        assert!(names.contains(&"c.txt".to_string()));
        assert!(names.contains(&".hidden".to_string()));
        assert!(!names.iter().any(|n| n == "." || n == ".."));
        assert!(files.iter().any(|f| f.remote_path == "/pub/a/b/c.txt"));
        assert!(files.iter().any(|f| f.remote_path == "/pub/a/.hidden"));
        for f in &files {
            for comp in Path::new(&f.remote_path).components() {
                if let Component::Normal(name) = comp {
                    let n = name.to_string_lossy();
                    if n != "pub" {
                        assert!(
                            safe_remote_child("/pub", n.as_ref()).is_ok()
                                || n == "a"
                                || n == "b"
                                || n == "c.txt"
                                || n == ".hidden",
                            "unsafe dest component {n}"
                        );
                    }
                }
            }
        }

        // Walk helper reads only: fixture tree is unchanged (no dest create_dir).
        assert!(nested.join("c.txt").is_file());
        assert!(root.join("a").join(".hidden").is_file());
        assert!(!root.join("pub").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_item_only_appends_to_pending_scan() {
        let mut pending = VecDeque::new();
        let app = AppState::default();
        let file = pending_upload("/tmp/a/b/c.txt", "/pub/a/b/c.txt");
        apply_scan_item(&mut pending, file, false);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].remote_path, "/pub/a/b/c.txt");
        assert!(
            app.queue.pending.is_empty(),
            "ScanItem must not enqueue; queue.pending={}",
            app.queue.pending.len()
        );
    }

    #[test]
    fn clear_scan_state_restores_default_overwrite_policy() {
        let (mut runtime, _rx) = test_runtime();
        runtime.default_overwrite_policy = OverwritePolicy::SkipAll;
        runtime.overwrite_policy = OverwritePolicy::OverwriteAll;
        runtime
            .pending_scan
            .push_back(pending_upload("/tmp/a", "/pub/a"));
        runtime.listed_parent = Some("/pub".to_string());
        runtime.listed_rows.push(FileEntry {
            name: "a".to_string(),
            path: "/pub/a".to_string(),
            kind: dd_ftp_core::EntryKind::File,
            size: 1,
            modified: None,
            permissions: None,
        });
        runtime.replace_recheck = true;
        clear_scan_state(&mut runtime);
        assert!(runtime.pending_scan.is_empty());
        assert_eq!(runtime.overwrite_policy, OverwritePolicy::SkipAll);
        assert!(runtime.listed_parent.is_none());
        assert!(runtime.listed_rows.is_empty());
        assert!(!runtime.replace_recheck);
    }

    #[test]
    fn upload_list_reuses_one_parent_and_rechecks_a_later_replacement() {
        assert_eq!(
            upload_list_use(None, "/pub", false, false, false),
            UploadListUse::Request
        );
        assert_eq!(
            upload_list_use(Some("/other"), "/pub", true, true, false),
            UploadListUse::Request
        );
        assert_eq!(
            upload_list_use(Some("/pub"), "/pub", false, true, false),
            UploadListUse::Reuse
        );
        assert_eq!(
            upload_list_use(Some("/pub"), "/pub", true, false, false),
            UploadListUse::Reuse
        );
        assert_eq!(
            upload_list_use(Some("/pub"), "/pub", true, true, false),
            UploadListUse::Recheck
        );
        assert_eq!(
            upload_list_use(Some("/pub"), "/pub", true, true, true),
            UploadListUse::Reuse
        );
    }

    #[test]
    fn nested_upload_drain_waits_for_mkdir_before_enqueue() {
        let file = pending_upload("/tmp/a/b/c.txt", "/pub/a/b/c.txt");
        assert_eq!(
            drain_step(&file, DrainEvent::BeginUpload, OverwritePolicy::Ask),
            DrainStep::ListParent("/pub/a/b".into())
        );
        assert_eq!(
            drain_step(&file, DrainEvent::UploadParentMissing, OverwritePolicy::Ask),
            DrainStep::CreateParents
        );
        let chain = remote_mkdir_chain("/pub", "/pub/a/b").expect("chain");
        assert_eq!(chain, vec!["/pub/a".to_string(), "/pub/a/b".to_string()]);
        assert_eq!(
            drain_step(
                &file,
                DrainEvent::UploadParentsCreated,
                OverwritePolicy::Ask
            ),
            DrainStep::Enqueue
        );
        assert!(matches!(
            drain_step(
                &file,
                DrainEvent::UploadList {
                    dest_exists: false,
                    dest_newer: false,
                },
                OverwritePolicy::Ask
            ),
            DrainStep::Enqueue
        ));
    }

    #[test]
    fn uniquify_filename_inserts_numeric_suffix() {
        let taken = |name: &str| name == "a.txt" || name == "a-1.txt";
        assert_eq!(uniquify_filename("b.txt", taken), "b.txt");
        assert_eq!(uniquify_filename("a.txt", taken), "a-2.txt");
        assert_eq!(uniquify_filename(".gitignore", taken), ".gitignore");
    }

    #[test]
    fn dest_is_newer_requires_both_timestamps() {
        let older = DateTime::<Utc>::from_timestamp(1, 0);
        let newer = DateTime::<Utc>::from_timestamp(2, 0);
        assert!(!dest_is_newer(None, newer));
        assert!(!dest_is_newer(older, None));
        assert!(!dest_is_newer(newer, older));
        assert!(dest_is_newer(older, newer));
    }

    #[test]
    fn overwrite_default_skip_and_overwrite_all_remaining() {
        let file = pending_upload("/tmp/a.txt", "/pub/a.txt");
        assert_eq!(
            resolve_conflict(true, false, OverwritePolicy::Ask),
            DrainStep::Prompt
        );
        assert_eq!(
            drain_step(
                &file,
                DrainEvent::UploadList {
                    dest_exists: true,
                    dest_newer: false
                },
                OverwritePolicy::Ask
            ),
            DrainStep::Prompt
        );
        assert_eq!(
            drain_step(
                &file,
                DrainEvent::UploadList {
                    dest_exists: true,
                    dest_newer: false
                },
                OverwritePolicy::OverwriteAll
            ),
            DrainStep::Enqueue
        );
        assert_eq!(
            drain_step(
                &file,
                DrainEvent::UploadList {
                    dest_exists: true,
                    dest_newer: false
                },
                OverwritePolicy::SkipAll
            ),
            DrainStep::Skip
        );
        assert_eq!(
            drain_step(
                &file,
                DrainEvent::UploadList {
                    dest_exists: false,
                    dest_newer: false
                },
                OverwritePolicy::SkipAll
            ),
            DrainStep::Enqueue
        );
        assert_eq!(
            resolve_conflict(true, true, OverwritePolicy::SkipNewer),
            DrainStep::Skip
        );
        assert_eq!(
            resolve_conflict(true, true, OverwritePolicy::OverwriteNewer),
            DrainStep::Enqueue
        );
        assert_eq!(
            resolve_conflict(true, true, OverwritePolicy::RenameNewer),
            DrainStep::RenameAuto
        );
        assert_eq!(
            resolve_conflict(true, false, OverwritePolicy::SkipNewer),
            DrainStep::Prompt
        );
    }

    #[test]
    fn is_working_is_true_for_io_and_workers_not_host_key() {
        let (mut runtime, _rx) = test_runtime();
        assert!(!runtime.is_working());

        runtime.in_flight = Some(InFlight::Connect { generation: 1 });
        assert!(runtime.is_working());

        runtime.in_flight = Some(InFlight::List {
            generation: 1,
            path: "/".into(),
        });
        assert!(runtime.is_working());

        runtime.in_flight = None;
        runtime.worker_active_count = 1;
        assert!(runtime.is_working());

        runtime.worker_active_count = 0;
        let (reply, _rx) = tokio::sync::oneshot::channel();
        runtime.in_flight = Some(InFlight::HostKey {
            generation: 1,
            reply,
        });
        assert!(!runtime.is_working());
    }

    #[test]
    fn scan_item_is_generation_stamped_and_types_exist() {
        let file = pending_upload("/tmp/a.txt", "/pub/a.txt");
        let msg = IoMessage::ScanItem {
            generation: 7,
            file: file.clone(),
        };
        match msg {
            IoMessage::ScanItem { generation, file } => {
                assert_eq!(generation, 7);
                assert_eq!(file.remote_path, "/pub/a.txt");
            }
            _ => panic!("expected ScanItem"),
        }
        let (mut runtime, _rx) = test_runtime();
        runtime.scan_generation = Some(7);
        runtime.pending_scan.push_back(file);
        assert!(!runtime.pending_scan.is_empty());
        assert!(drain_busy(&runtime));
        assert!(!io_busy(&runtime));
        assert!(runtime.is_working());
    }

    #[test]
    fn safe_child_applied_to_every_walk_dest() {
        let files = {
            let root = std::env::temp_dir().join(format!(
                "dd_ftp_walk_safe_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(root.join("a").join("b")).expect("dirs");
            std::fs::write(root.join("a").join("b").join("c.txt"), b"x").expect("file");
            let files = walk_local_files(&root.join("a"), "/pub/a").expect("walk");
            let _ = std::fs::remove_dir_all(&root);
            files
        };
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].remote_path, "/pub/a/b/c.txt");
        assert_eq!(safe_remote_child("/pub/a", "b").unwrap(), "/pub/a/b");
        assert_eq!(
            safe_remote_child("/pub/a/b", "c.txt").unwrap(),
            "/pub/a/b/c.txt"
        );
        assert!(safe_remote_child("/pub/a", "..").is_err());
        assert!(safe_local_child(Path::new("/tmp/pane"), "..").is_err());
    }

    #[test]
    fn overwrite_esc_does_not_clear_queued_jobs() {
        let mut app = AppState::default();
        reduce(
            &mut app,
            Action::QueueTransfer(TransferJob::new(
                "/tmp/kept",
                "/pub/kept",
                TransferDirection::Upload,
            )),
        );
        let (mut runtime, _rx) = test_runtime();
        runtime
            .pending_scan
            .push_back(pending_upload("/tmp/conflict", "/pub/conflict"));
        apply_overwrite_choice(&mut app, &mut runtime, OverwriteChoice::Abort);
        assert!(runtime.pending_scan.is_empty());
        assert_eq!(app.queue.pending.len(), 1);
        assert_eq!(app.queue.pending[0].remote_path, "/pub/kept");
    }

    #[test]
    fn already_exists_mkdir_is_success_and_does_not_drop_file() {
        assert!(is_already_exists_error(&anyhow::anyhow!(
            "failed to create remote directory: File exists"
        )));
        assert!(is_already_exists_error(&anyhow::anyhow!(
            "550 Directory already exists"
        )));
        assert!(!is_already_exists_error(&anyhow::anyhow!(
            "permission denied"
        )));
        assert!(drain_mkdir_outcome(Err(anyhow::anyhow!("File exists"))).is_ok());
        assert!(drain_mkdir_outcome(Err(anyhow::anyhow!("permission denied"))).is_err());

        let mut app = AppState::default();
        let (mut runtime, _rx) = test_runtime();
        runtime
            .pending_scan
            .push_back(pending_upload("/tmp/a/b/c.txt", "/pub/a/b/c.txt"));
        runtime.mkdir_queue.push_back("/pub/a/b".into());
        handle_drain_mkdir_result(&mut app, &mut runtime, Err(anyhow::anyhow!("File exists")));
        assert!(
            runtime.pending_scan.is_empty(),
            "exists is success: file is enqueued, not dropped"
        );
        assert_eq!(app.queue.pending.len(), 1);
        assert_eq!(app.queue.pending[0].remote_path, "/pub/a/b/c.txt");
    }

    #[test]
    fn unsafe_overwrite_rename_keeps_file_and_prompt() {
        let mut app = AppState {
            connected: true,
            local_cwd: "/tmp".into(),
            remote_cwd: "/pub".into(),
            show_prompt: true,
            prompt_kind: Some(PromptKind::Text(TextPromptKind::OverwriteRename)),
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime
            .pending_scan
            .push_back(pending_upload("/tmp/a.txt", "/pub/a.txt"));
        assert!(!apply_overwrite_rename(&mut app, &mut runtime, ".."));
        assert_eq!(runtime.pending_scan.len(), 1);
        assert_eq!(runtime.pending_scan[0].remote_path, "/pub/a.txt");
        assert!(app.show_prompt);
        assert_eq!(
            app.prompt_kind,
            Some(PromptKind::Text(TextPromptKind::OverwriteRename))
        );
    }

    #[cfg(unix)]
    #[test]
    fn walk_local_skips_symlink_dirs() {
        let root = std::env::temp_dir().join(format!(
            "dd_ftp_walk_symlink_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let real = root.join("a").join("real");
        std::fs::create_dir_all(&real).expect("dirs");
        std::fs::write(real.join("ok.txt"), b"ok").expect("file");
        std::os::unix::fs::symlink("..", root.join("a").join("loop")).expect("symlink dir");
        let files = walk_local_files(&root.join("a"), "/pub/a").expect("walk");
        let names: Vec<_> = files
            .iter()
            .map(|f| {
                Path::new(&f.local_path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, vec!["ok.txt".to_string()]);
        assert!(!files.iter().any(|f| f.local_path.contains("/loop/")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn walk_local_skips_file_symlinks_that_leave_the_tree() {
        let root = std::env::temp_dir().join(format!(
            "dd_ftp_walk_file_link_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let tree = root.join("tree");
        std::fs::create_dir_all(&tree).expect("tree");
        std::fs::write(root.join("secret.txt"), b"secret").expect("secret");
        std::fs::write(tree.join("ok.txt"), b"ok").expect("ok");
        std::os::unix::fs::symlink(root.join("secret.txt"), tree.join("leak")).expect("leak");
        std::os::unix::fs::symlink(tree.join("ok.txt"), tree.join("inside")).expect("inside");

        let files = walk_local_files(&tree, "/pub").expect("walk");
        let names: Vec<_> = files
            .iter()
            .map(|f| {
                Path::new(&f.local_path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(names.iter().any(|n| n == "ok.txt"));
        assert!(names.iter().any(|n| n == "inside"));
        assert!(!names.iter().any(|n| n == "leak"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn download_jobs_must_not_contain_a_list_line_path() {
        use dd_ftp_core::{EntryKind, FileEntry};
        let dir = std::env::temp_dir().join(format!(
            "dd_ftp_dl_path_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut app = AppState {
            connected: true,
            local_cwd: dir.to_string_lossy().into_owned(),
            remote_cwd: "/pub".into(),
            remote_entries: vec![FileEntry {
                name: "file.bin".into(),
                path: "-rw-r--r-- 1 user group 123 Jan 01 file.bin".into(),
                kind: EntryKind::File,
                size: 123,
                modified: None,
                permissions: None,
            }],
            selected_remote: 0,
            ..Default::default()
        };

        let (mut runtime, _rx) = test_runtime();
        queue_download_selected(&mut app, &mut runtime);

        let job = app.queue.pending.first().expect("download job queued");
        assert_eq!(job.remote_path, "/pub/file.bin");
        assert!(
            !job.remote_path.contains("-rw-"),
            "download remote_path must not be a LIST line, got {}",
            job.remote_path
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enqueue_refuses_whole_set_when_io_busy() {
        use dd_ftp_core::{EntryKind, FileEntry};
        let mut app = AppState {
            connected: true,
            local_cwd: "/tmp".into(),
            remote_cwd: "/pub".into(),
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime.in_flight = Some(InFlight::Fs {
            generation: 1,
            kind: FsKind::Chmod,
        });
        let file = FileEntry {
            name: "a.txt".into(),
            path: "/tmp/a.txt".into(),
            kind: EntryKind::File,
            size: 1,
            modified: None,
            permissions: None,
        };
        let dir = FileEntry {
            name: "d".into(),
            path: "/tmp/d".into(),
            kind: EntryKind::Directory,
            size: 0,
            modified: None,
            permissions: None,
        };
        enqueue_entries(
            &mut app,
            &mut runtime,
            vec![file, dir],
            TransferDirection::Upload,
            false,
            None,
        );
        assert!(
            runtime.pending_scan.is_empty(),
            "must not push files when dirs cannot scan"
        );
        assert_eq!(app.status, "busy: setting permissions");
        assert!(matches!(
            runtime.in_flight,
            Some(InFlight::Fs {
                kind: FsKind::Chmod,
                ..
            })
        ));
    }

    #[test]
    fn sync_worker_view_and_busy_are_nops_when_unchanged() {
        let mut app = AppState::default();
        let (mut runtime, _rx) = test_runtime();
        assert!(!runtime.sync_worker_view(&mut app));
        assert!(!runtime.sync_busy(&mut app));
        runtime.worker_active_count = 1;
        assert!(runtime.sync_worker_view(&mut app));
        assert!(app.worker_running);
        assert!(runtime.sync_busy(&mut app));
        assert!(app.busy);
        assert!(!runtime.sync_worker_view(&mut app));
        assert!(!runtime.sync_busy(&mut app));
    }

    #[test]
    fn io_busy_excludes_folder_scan() {
        let (mut runtime, _rx) = test_runtime();
        runtime.scan_generation = Some(1);
        assert!(!io_busy(&runtime));
        assert!(drain_busy(&runtime));
        assert!(runtime.is_working());
        runtime.scan_generation = None;
        runtime.in_flight = Some(InFlight::List {
            generation: 1,
            path: "/pub".into(),
        });
        assert!(io_busy(&runtime));
        assert!(!drain_busy(&runtime));
    }

    #[test]
    fn list_done_applies_while_scan_pending() {
        use dd_ftp_core::{EntryKind, FileEntry};
        let mut app = AppState {
            connected: true,
            remote_cwd: "/pub".into(),
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime.in_flight = Some(InFlight::List {
            generation: 1,
            path: "/pub".into(),
        });
        runtime.scan_generation = Some(1);
        runtime
            .pending_scan
            .push_back(pending_upload("/tmp/a.txt", "/pub/a.txt"));
        handle_io_message(
            &mut app,
            &mut runtime,
            IoMessage::ListDone {
                generation: 1,
                path: "/pub".into(),
                result: Ok(vec![FileEntry {
                    name: "shown.txt".into(),
                    path: "/pub/shown.txt".into(),
                    kind: EntryKind::File,
                    size: 1,
                    modified: None,
                    permissions: None,
                }]),
            },
        );
        assert_eq!(app.remote_entries.len(), 1);
        assert_eq!(app.remote_entries[0].name, "shown.txt");
        assert!(runtime.scan_generation.is_some());
        assert_eq!(runtime.pending_scan.len(), 1);
        assert!(runtime.in_flight.is_none());
    }

    #[test]
    fn local_list_done_ignores_stale_generation() {
        use dd_ftp_core::{EntryKind, FileEntry};
        let mut app = AppState {
            local_cwd: "/tmp".into(),
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime.local_list_gen = 3;
        runtime.local_list_pending = true;
        handle_io_message(
            &mut app,
            &mut runtime,
            IoMessage::LocalListDone {
                generation: 2,
                path: "/tmp".into(),
                result: Ok(vec![FileEntry {
                    name: "stale.txt".into(),
                    path: "/tmp/stale.txt".into(),
                    kind: EntryKind::File,
                    size: 1,
                    modified: None,
                    permissions: None,
                }]),
                select: SelectPolicy::Reset,
                ok_status: Some("stale".into()),
            },
        );
        assert!(app.local_entries.is_empty());
        assert!(runtime.local_list_pending);
        assert_ne!(app.status, "stale");

        handle_io_message(
            &mut app,
            &mut runtime,
            IoMessage::LocalListDone {
                generation: 3,
                path: "/tmp".into(),
                result: Ok(vec![FileEntry {
                    name: "fresh.txt".into(),
                    path: "/tmp/fresh.txt".into(),
                    kind: EntryKind::File,
                    size: 1,
                    modified: None,
                    permissions: None,
                }]),
                select: SelectPolicy::Reset,
                ok_status: Some("Local cwd: /tmp".into()),
            },
        );
        assert!(!runtime.local_list_pending);
        assert_eq!(app.local_entries.len(), 1);
        assert_eq!(app.local_entries[0].name, "fresh.txt");
        assert_eq!(app.status, "Local cwd: /tmp");
    }

    #[test]
    fn denied_remote_list_keeps_the_previous_directory() {
        use dd_ftp_core::{EntryKind, FileEntry};
        let stay = FileEntry {
            name: "stay.txt".into(),
            path: "/pub/stay.txt".into(),
            kind: EntryKind::File,
            size: 4,
            modified: None,
            permissions: None,
        };
        let mut app = AppState {
            connected: true,
            remote_cwd: "/pub".into(),
            remote_entries: vec![stay.clone()],
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime.generation = 1;
        runtime.commit_remote_cwd = true;
        runtime.in_flight = Some(InFlight::List {
            generation: 1,
            path: "/pub/nope".into(),
        });
        handle_io_message(
            &mut app,
            &mut runtime,
            IoMessage::ListDone {
                generation: 1,
                path: "/pub/nope".into(),
                result: Err(anyhow::anyhow!("permission denied")),
            },
        );
        assert_eq!(app.remote_cwd, "/pub");
        assert_eq!(app.remote_entries.len(), 1);
        assert_eq!(app.remote_entries[0].name, stay.name);
        assert_eq!(app.status, "Couldn't open /pub/nope. Still in /pub.");
        assert_eq!(
            runtime.nav_retry,
            Some(NavRetry::Remote("/pub/nope".into()))
        );
        assert!(!runtime.commit_remote_cwd);

        runtime.in_flight = Some(InFlight::List {
            generation: 1,
            path: "/pub/ok".into(),
        });
        runtime.commit_remote_cwd = true;
        handle_io_message(
            &mut app,
            &mut runtime,
            IoMessage::ListDone {
                generation: 1,
                path: "/pub/ok".into(),
                result: Ok(vec![FileEntry {
                    name: "inside.txt".into(),
                    path: "/pub/ok/inside.txt".into(),
                    kind: EntryKind::File,
                    size: 1,
                    modified: None,
                    permissions: None,
                }]),
            },
        );
        assert_eq!(app.remote_cwd, "/pub/ok");
        assert_eq!(app.remote_entries[0].name, "inside.txt");
        assert!(runtime.nav_retry.is_none());
    }

    #[test]
    fn denied_local_list_keeps_rows_until_a_later_success() {
        use dd_ftp_core::{EntryKind, FileEntry};
        let stay = FileEntry {
            name: "stay.txt".into(),
            path: "/tmp/stay.txt".into(),
            kind: EntryKind::File,
            size: 2,
            modified: None,
            permissions: None,
        };
        let mut app = AppState {
            local_cwd: "/tmp".into(),
            local_entries: vec![stay.clone()],
            selected_local: 0,
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime.local_list_gen = 1;
        runtime.local_list_pending = true;
        handle_io_message(
            &mut app,
            &mut runtime,
            IoMessage::LocalListDone {
                generation: 1,
                path: "/tmp/nope".into(),
                result: Err("Permission denied".into()),
                select: SelectPolicy::Reset,
                ok_status: Some("Local cwd: /tmp/nope".into()),
            },
        );
        assert_eq!(app.local_cwd, "/tmp");
        assert_eq!(app.local_entries.len(), 1);
        assert_eq!(app.local_entries[0].name, stay.name);
        assert_eq!(app.selected_local, 0);
        assert_eq!(app.status, "Couldn't open /tmp/nope. Still in /tmp.");
        assert_eq!(runtime.nav_retry, Some(NavRetry::Local("/tmp/nope".into())));
        assert!(!runtime.local_list_pending);

        runtime.local_list_gen = 2;
        runtime.local_list_pending = true;
        handle_io_message(
            &mut app,
            &mut runtime,
            IoMessage::LocalListDone {
                generation: 2,
                path: "/tmp/ok".into(),
                result: Ok(vec![FileEntry {
                    name: "inside.txt".into(),
                    path: "/tmp/ok/inside.txt".into(),
                    kind: EntryKind::File,
                    size: 1,
                    modified: None,
                    permissions: None,
                }]),
                select: SelectPolicy::Reset,
                ok_status: Some("Local cwd: /tmp/ok".into()),
            },
        );
        assert_eq!(app.local_cwd, "/tmp/ok");
        assert_eq!(app.local_entries[0].name, "inside.txt");
        assert!(runtime.nav_retry.is_none());
        assert_eq!(app.status, "Local cwd: /tmp/ok");
    }

    #[test]
    fn enqueue_refuses_when_scanning() {
        use dd_ftp_core::{EntryKind, FileEntry};
        let mut app = AppState {
            connected: true,
            local_cwd: "/tmp".into(),
            remote_cwd: "/pub".into(),
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime.scan_generation = Some(1);
        let file = FileEntry {
            name: "a.txt".into(),
            path: "/tmp/a.txt".into(),
            kind: EntryKind::File,
            size: 1,
            modified: None,
            permissions: None,
        };
        enqueue_entries(
            &mut app,
            &mut runtime,
            vec![file],
            TransferDirection::Upload,
            false,
            None,
        );
        assert!(runtime.pending_scan.is_empty());
        assert_eq!(app.status, "busy: scanning folder");
    }

    #[test]
    fn bump_generation_drop_workers_with_no_handles_is_sync() {
        let mut app = AppState::default();
        let (mut runtime, _rx) = test_runtime();
        bump_generation_drop_workers(&mut app, &mut runtime);
        assert_eq!(runtime.generation, 2);
        assert!(runtime.worker_handles.is_empty());
        assert!(runtime.scan_generation.is_none());
    }

    #[test]
    fn maybe_resume_drain_waits_while_scanning() {
        let mut app = AppState {
            connected: true,
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime.scan_generation = Some(1);
        runtime
            .pending_scan
            .push_back(pending_upload("/tmp/a.txt", "/pub/a.txt"));
        maybe_resume_drain(&mut app, &mut runtime);
        assert_eq!(runtime.pending_scan.len(), 1);
        assert!(app.queue.pending.is_empty());
    }

    fn edit_file(dir: &std::path::Path) -> (PendingEdit, std::path::PathBuf) {
        let local = dir.join("notes.txt");
        std::fs::write(&local, b"edited").unwrap();
        let edit = PendingEdit {
            local_path: local.clone(),
            remote_path: "/notes.txt".into(),
            remote_modified: None,
            fingerprint: None,
            size_bytes: Some(6),
        };
        (edit, local)
    }

    #[test]
    fn unchecked_file_is_not_enqueued() {
        let mut app = AppState::default();
        enqueue_pending_file(&mut app, pending_upload("/tmp/a.txt", "/pub/a.txt"));
        assert!(app.queue.pending.is_empty());
    }

    #[test]
    fn failed_edit_recheck_keeps_the_local_file_until_upload_is_explicit() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use dd_ftp_ui::LayoutMap;

        let dir = std::env::temp_dir().join(format!(
            "dd_ftp_edit_check_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (edit, local) = edit_file(&dir);
        let mut app = AppState {
            connected: true,
            remote_cwd: "/".into(),
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime.edit_session = Some(edit);
        runtime.edit_check_remote = true;
        runtime.in_flight = Some(InFlight::List {
            generation: 1,
            path: "/".into(),
        });
        handle_io_message(
            &mut app,
            &mut runtime,
            IoMessage::ListDone {
                generation: 1,
                path: "/".into(),
                result: Err(anyhow::anyhow!("permission denied")),
            },
        );
        assert!(app.queue.pending.is_empty());
        assert!(matches!(
            app.prompt_kind,
            Some(PromptKind::Choice(
                dd_ftp_app::ChoicePromptKind::EditCheckFailed
            ))
        ));
        assert_eq!(
            app.prompt_target.as_deref(),
            Some(local.display().to_string()).as_deref()
        );
        assert!(app.status.contains("check failed"), "{}", app.status);
        assert!(
            app.status.contains(&local.display().to_string()),
            "{}",
            app.status
        );
        assert!(!runtime.edit_recheck_pending);

        let layout = LayoutMap::default();
        crate::events::handle_key(
            &mut app,
            &mut runtime,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
            &layout,
        )
        .unwrap();
        assert!(app.queue.pending.is_empty());

        crate::events::handle_key(
            &mut app,
            &mut runtime,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE),
            &layout,
        )
        .unwrap();
        assert_eq!(app.queue.pending.len(), 1);
        assert_eq!(app.queue.pending[0].remote_path, "/notes.txt");
        assert!(app.status.contains("Uploading edit"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keep_local_and_escape_do_not_upload_after_a_failed_check() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use dd_ftp_ui::LayoutMap;

        let dir = std::env::temp_dir().join(format!(
            "dd_ftp_edit_keep_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (edit, local) = edit_file(&dir);
        let mut app = AppState {
            connected: true,
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime.edit_session = Some(edit);
        runtime.edit_check_remote = true;
        runtime.in_flight = Some(InFlight::List {
            generation: 1,
            path: "/".into(),
        });
        handle_io_message(
            &mut app,
            &mut runtime,
            IoMessage::ListDone {
                generation: 1,
                path: "/".into(),
                result: Err(anyhow::anyhow!("permission denied")),
            },
        );
        let layout = LayoutMap::default();
        crate::events::handle_key(
            &mut app,
            &mut runtime,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &layout,
        )
        .unwrap();
        assert!(app.queue.pending.is_empty());
        assert!(runtime.edit_session.is_none());
        assert!(local.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn busy_edit_waits_for_the_session_and_does_not_upload() {
        let dir = std::env::temp_dir().join(format!(
            "dd_ftp_edit_busy_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (edit, _) = edit_file(&dir);
        let mut app = AppState {
            connected: true,
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime.edit_session = Some(edit);
        runtime.in_flight = Some(InFlight::List {
            generation: 1,
            path: "/pub".into(),
        });
        finish_edit_after_editor(&mut app, &mut runtime, true);
        assert!(runtime.edit_recheck_pending);
        assert!(!runtime.edit_check_remote);
        assert!(app.queue.pending.is_empty());
        assert!(app.status.contains("Waiting to recheck"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn idle_edit_recheck_starts_a_list_and_does_not_upload() {
        let dir = std::env::temp_dir().join(format!(
            "dd_ftp_edit_idle_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (edit, _) = edit_file(&dir);
        let mut app = AppState {
            connected: true,
            remote_cwd: "/".into(),
            ..Default::default()
        };
        let (mut runtime, mut rx) = test_runtime();
        runtime.edit_session = Some(edit);
        runtime.edit_recheck_pending = true;
        maybe_resume_drain(&mut app, &mut runtime);
        assert!(!runtime.edit_recheck_pending);
        assert!(runtime.edit_check_remote);
        assert!(matches!(runtime.in_flight, Some(InFlight::List { .. })));
        assert!(app.queue.pending.is_empty());
        let msg = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("list done")
            .expect("message");
        assert!(matches!(msg, IoMessage::ListDone { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parked_scan_stays_unchecked_when_another_transfer_is_queued() {
        use dd_ftp_core::{EntryKind, FileEntry};

        let mut app = AppState {
            connected: true,
            remote_cwd: "/pub".into(),
            worker_cancel_requested: true,
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        runtime
            .pending_scan
            .push_back(pending_upload("/tmp/notes.txt", "/pub/notes.txt"));
        runtime
            .pending_scan
            .push_back(pending_upload("/tmp/notes-copy.txt", "/pub/notes.txt"));
        park_pending_scan(&mut app, &mut runtime);
        assert_eq!(runtime.pending_scan.len(), 2);
        assert!(app.queue.pending.is_empty());

        app.worker_cancel_requested = false;
        let mut other = pending_upload("/tmp/other.txt", "/pub/other.txt");
        other.checked = true;
        enqueue_pending_file(&mut app, other);
        handle_drain_list_result(
            &mut app,
            &mut runtime,
            Ok(vec![
                FileEntry {
                    name: "notes.txt".into(),
                    path: "/pub/notes.txt".into(),
                    kind: EntryKind::File,
                    size: 4,
                    modified: None,
                    permissions: None,
                },
                FileEntry {
                    name: "report.txt".into(),
                    path: "/pub/report.txt".into(),
                    kind: EntryKind::File,
                    size: 4,
                    modified: None,
                    permissions: None,
                },
            ]),
        );
        assert_eq!(app.queue.pending.len(), 1);
        assert_eq!(app.queue.pending[0].remote_path, "/pub/other.txt");
        assert_eq!(runtime.pending_scan.len(), 2);
        assert!(matches!(
            app.prompt_kind,
            Some(PromptKind::Choice(dd_ftp_app::ChoicePromptKind::Overwrite))
        ));
        assert!(!apply_overwrite_rename(
            &mut app,
            &mut runtime,
            "report.txt"
        ));
        assert!(!apply_overwrite_rename(&mut app, &mut runtime, "other.txt"));
        assert_eq!(
            runtime
                .pending_scan
                .front()
                .map(|file| file.remote_path.as_str()),
            Some("/pub/notes.txt")
        );
        assert_eq!(app.queue.pending.len(), 1);
        assert!(apply_overwrite_rename(&mut app, &mut runtime, "fresh.txt"));
        assert_eq!(
            runtime
                .pending_scan
                .front()
                .map(|file| file.remote_path.as_str()),
            Some("/pub/fresh.txt")
        );
        assert_eq!(app.queue.pending.len(), 1);
        assert!(!runtime.pending_scan.front().unwrap().checked);
    }

    #[test]
    fn auto_rename_skips_a_queued_job_name() {
        let mut app = AppState::default();
        app.queue.enqueue(dd_ftp_core::TransferJob::new(
            "/tmp/queued.txt",
            "/pub/notes.txt",
            TransferDirection::Upload,
        ));
        let (mut runtime, _rx) = test_runtime();
        let mut file = pending_upload("/tmp/new.txt", "/pub/notes.txt");
        apply_auto_rename(&app, &mut runtime, &mut file);
        assert_eq!(remote_basename(&file.remote_path), "notes-1.txt");
    }
}
