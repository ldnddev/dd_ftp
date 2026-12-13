//! Transfer workers for the window. The fake backend copies bytes in process.
//! A live backend uses its own SFTP or FTP sessions and reuses them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use dd_ftp_app::{OverwritePolicy, PendingFile};
#[cfg(test)]
use dd_ftp_core::COPIED_SOURCE_RETAINED;
use dd_ftp_core::{
    ConnectionInfo, FileEntry, LocalStage, Protocol, RemoteSession, SourceDelete,
    TransferDirection, TransferJob, delete_local_source, is_source_retained, replace_refused,
    source_retained_error, staged_partial,
};
use dd_ftp_ftp::UnifiedFtpSession;
use dd_ftp_protocols::SftpSession;
use uuid::Uuid;

use crate::session::{self, Backend, FakeTree};

const CHUNK: usize = 64 * 1024;
const PROGRESS_MIN: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainStep {
    Enqueue,
    Skip,
    Prompt,
    RenameAuto,
}

pub fn should_spawn(
    connected: bool,
    cancel_requested: bool,
    active: usize,
    max: usize,
    pending_len: usize,
) -> bool {
    connected && !cancel_requested && active < max && pending_len > 0
}

pub fn should_emit_progress(last: Option<Instant>, now: Instant, complete: bool) -> bool {
    if complete {
        return true;
    }
    match last {
        None => true,
        Some(then) => now.saturating_duration_since(then) >= PROGRESS_MIN,
    }
}

pub fn session_identity_eq(left: &ConnectionInfo, right: &ConnectionInfo) -> bool {
    left.protocol == right.protocol
        && left.host == right.host
        && left.port == right.port
        && left.username == right.username
        && left.private_key == right.private_key
}

pub fn resolve_conflict(dest_exists: bool, dest_newer: bool, policy: OverwritePolicy) -> DrainStep {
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

pub fn uniquify_filename(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && !ext.contains('/') => {
            (stem.to_string(), format!(".{ext}"))
        }
        _ => (name.to_string(), String::new()),
    };
    for index in 1..10_000 {
        let candidate = format!("{stem}-{index}{ext}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    format!("{stem}-copy{ext}")
}

pub fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

pub fn replace_base(path: &str, name: &str) -> String {
    match path.rfind(['/', '\\']) {
        Some(index) => format!("{}{name}", &path[..=index]),
        None => name.to_string(),
    }
}

pub fn safe_local_child(parent: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        anyhow::bail!("path escapes directory");
    }
    Ok(parent.join(name))
}

pub fn dest_is_newer(source: Option<DateTime<Utc>>, dest: Option<DateTime<Utc>>) -> bool {
    match (source, dest) {
        (Some(source), Some(dest)) => dest > source,
        _ => false,
    }
}

/// One directory listing reused for every file in that directory during a batch.
#[derive(Clone, Debug)]
pub struct DirSnapshot {
    pub key: String,
    pub names: Vec<String>,
    pub modified: HashMap<String, Option<DateTime<Utc>>>,
}

pub fn dest_from_snapshot(snapshot: &DirSnapshot, name: &str) -> DestStat {
    DestStat {
        exists: snapshot.modified.contains_key(name),
        modified: snapshot.modified.get(name).copied().flatten(),
        names: snapshot.names.clone(),
    }
}

/// Local recursive walk. A directory symlink is skipped. A file symlink is
/// followed only when the target stays inside this folder.
#[allow(dead_code)]
pub fn walk_local_files(root: &Path, remote_root: &str) -> Result<Vec<PendingFile>> {
    let cancel = AtomicBool::new(false);
    let hold = AtomicBool::new(false);
    let stop = AtomicBool::new(false);
    walk_local_files_until(root, remote_root, &cancel, &hold, &stop)
}

/// `hold` pauses the walk so the UI thread can still take keys. `cancel` or
/// `stop` ends it without reading the rest of the tree.
pub fn walk_local_files_until(
    root: &Path,
    remote_root: &str,
    cancel: &AtomicBool,
    hold: &AtomicBool,
    stop: &AtomicBool,
) -> Result<Vec<PendingFile>> {
    while hold.load(Ordering::Relaxed) {
        if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        thread::sleep(Duration::from_millis(5));
    }
    if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let root_canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut stack = vec![(root.to_path_buf(), remote_root.to_string())];
    while let Some((local_dir, remote_dir)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
            return Ok(out);
        }
        let read = std::fs::read_dir(&local_dir)
            .with_context(|| format!("read_dir {}", local_dir.display()))?;
        for entry in read.flatten() {
            if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                return Ok(out);
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str == "." || name_str == ".." {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            let kind = meta.file_type();
            if kind.is_symlink() {
                let Ok(target) = std::fs::canonicalize(entry.path()) else {
                    continue;
                };
                if !target.starts_with(&root_canon) || target.is_dir() {
                    continue;
                }
            }
            if kind.is_dir() {
                let child_remote = session::join_remote(&remote_dir, name_str.as_ref())?;
                stack.push((entry.path(), child_remote));
            } else {
                let remote_path = session::join_remote(&remote_dir, name_str.as_ref())?;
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

#[derive(Clone, Debug)]
pub struct DestStat {
    pub exists: bool,
    pub modified: Option<DateTime<Utc>>,
    pub names: Vec<String>,
}

pub enum XferEvent {
    Progress {
        generation: u64,
        id: Uuid,
        transferred: u64,
        size: Option<u64>,
    },
    Finished {
        generation: u64,
        job: TransferJob,
        error: Option<String>,
        cancelled: bool,
    },
    Listed {
        generation: u64,
        token: u64,
        entries: Vec<FileEntry>,
        error: Option<String>,
    },
}

struct RunJob {
    generation: u64,
    job: TransferJob,
    info: ConnectionInfo,
    cancel: Arc<AtomicBool>,
    pool_max: usize,
}

struct ListJob {
    generation: u64,
    token: u64,
    info: ConnectionInfo,
    path: String,
}

enum Cmd {
    Run(RunJob),
    List(ListJob),
    DropPool,
    Shutdown,
}

pub struct Engine {
    cmd_tx: Sender<Cmd>,
    evt_rx: Receiver<XferEvent>,
    fake: Option<Arc<Mutex<FakeTree>>>,
}

impl Engine {
    pub fn spawn(backend: Backend) -> Self {
        let fake = match &backend {
            Backend::Fake(tree) => Some(Arc::clone(tree)),
            Backend::Live => None,
        };
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        let worker_fake = fake.clone();
        thread::Builder::new()
            .name("dd-ftp-xfer".into())
            .spawn(move || engine_loop(worker_fake, cmd_rx, evt_tx))
            .expect("spawn transfer engine");
        Self {
            cmd_tx,
            evt_rx,
            fake,
        }
    }

    pub fn fake(&self) -> Option<Arc<Mutex<FakeTree>>> {
        self.fake.clone()
    }

    pub fn run(
        &self,
        generation: u64,
        job: TransferJob,
        info: ConnectionInfo,
        cancel: Arc<AtomicBool>,
        pool_max: usize,
    ) {
        let _ = self.cmd_tx.send(Cmd::Run(RunJob {
            generation,
            job,
            info,
            cancel,
            pool_max,
        }));
    }

    pub fn list_remote(&self, generation: u64, token: u64, info: ConnectionInfo, path: String) {
        let _ = self.cmd_tx.send(Cmd::List(ListJob {
            generation,
            token,
            info,
            path,
        }));
    }

    pub fn drop_pool(&self) {
        let _ = self.cmd_tx.send(Cmd::DropPool);
    }

    pub fn try_recv(&self) -> Result<XferEvent, TryRecvError> {
        self.evt_rx.try_recv()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(Cmd::Shutdown);
    }
}

fn engine_loop(
    fake: Option<Arc<Mutex<FakeTree>>>,
    cmd_rx: Receiver<Cmd>,
    evt_tx: Sender<XferEvent>,
) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("dd-ftp-xfer-net")
        .build()
        .expect("transfer runtime");
    let pool = Arc::new(Mutex::new(Vec::<Pooled>::new()));
    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            Cmd::Shutdown => {
                pool.lock().unwrap_or_else(|err| err.into_inner()).clear();
                break;
            }
            Cmd::DropPool => {
                pool.lock().unwrap_or_else(|err| err.into_inner()).clear();
            }
            Cmd::List(job) => {
                let evt_tx = evt_tx.clone();
                let fake = fake.clone();
                let handle = runtime.handle().clone();
                let pool = Arc::clone(&pool);
                thread::spawn(move || {
                    let outcome = if let Some(tree) = fake {
                        let tree = tree.lock().unwrap_or_else(|err| err.into_inner());
                        tree.dirs
                            .get(&job.path)
                            .cloned()
                            .ok_or_else(|| anyhow!("failed reading remote path: {}", job.path))
                    } else {
                        handle.block_on(live_list(&pool, job.info, &job.path))
                    };
                    let event = match outcome {
                        Ok(entries) => XferEvent::Listed {
                            generation: job.generation,
                            token: job.token,
                            entries,
                            error: None,
                        },
                        Err(err) => XferEvent::Listed {
                            generation: job.generation,
                            token: job.token,
                            entries: Vec::new(),
                            error: Some(err.to_string()),
                        },
                    };
                    let _ = evt_tx.send(event);
                });
            }
            Cmd::Run(job) => {
                let evt_tx = evt_tx.clone();
                let fake = fake.clone();
                let handle = runtime.handle().clone();
                let pool = Arc::clone(&pool);
                thread::spawn(move || run_job(fake, handle, pool, job, evt_tx));
            }
        }
    }
}

struct ProgressSink {
    tx: Sender<XferEvent>,
    generation: u64,
    id: Uuid,
    last: Mutex<Option<Instant>>,
}

impl ProgressSink {
    fn emit(&self, transferred: u64, size: Option<u64>) {
        let now = Instant::now();
        let complete = size.is_some_and(|total| transferred >= total);
        let mut last = self.last.lock().unwrap_or_else(|err| err.into_inner());
        if !should_emit_progress(*last, now, complete) {
            return;
        }
        *last = Some(now);
        let _ = self.tx.send(XferEvent::Progress {
            generation: self.generation,
            id: self.id,
            transferred,
            size,
        });
    }
}

fn run_job(
    fake: Option<Arc<Mutex<FakeTree>>>,
    handle: tokio::runtime::Handle,
    pool: Arc<Mutex<Vec<Pooled>>>,
    job: RunJob,
    evt_tx: Sender<XferEvent>,
) {
    let generation = job.generation;
    let cancel = Arc::clone(&job.cancel);
    let progress = ProgressSink {
        tx: evt_tx.clone(),
        generation,
        id: job.job.id,
        last: Mutex::new(None),
    };
    let outcome = if let Some(tree) = fake {
        fake_transfer(&tree, &job.job, &cancel, &progress)
    } else {
        handle.block_on(live_transfer(
            &pool,
            job.info,
            &job.job,
            Arc::clone(&cancel),
            job.pool_max,
            &progress,
        ))
    };
    let cancelled = cancel.load(Ordering::Relaxed);
    let error = match outcome {
        Ok(()) => None,
        Err(err) => Some(err.to_string()),
    };
    let _ = evt_tx.send(XferEvent::Finished {
        generation,
        job: job.job,
        error,
        cancelled,
    });
}

fn fake_transfer(
    tree: &Arc<Mutex<FakeTree>>,
    job: &TransferJob,
    cancel: &AtomicBool,
    progress: &ProgressSink,
) -> Result<()> {
    loop {
        let hold = tree
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .hold_transfers;
        if !hold {
            break;
        }
        if cancel.load(Ordering::Relaxed) {
            anyhow::bail!("cancelled");
        }
        thread::sleep(Duration::from_millis(10));
    }
    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("cancelled");
    }
    match job.direction {
        TransferDirection::Upload => {
            let bytes = std::fs::read(&job.local_path)
                .with_context(|| format!("cannot open local file: {}", job.local_path))?;
            let size = Some(bytes.len() as u64);
            let mut transferred = 0_u64;
            while transferred < bytes.len() as u64 {
                if cancel.load(Ordering::Relaxed) {
                    anyhow::bail!("cancelled");
                }
                transferred = transferred
                    .saturating_add(CHUNK as u64)
                    .min(bytes.len() as u64);
                progress.emit(transferred, size);
            }
            progress.emit(bytes.len() as u64, size);
            let partial = staged_partial(&job.remote_path, &job.id.to_string())
                .map_err(anyhow::Error::msg)?;
            let refuse = {
                let mut guard = tree.lock().unwrap_or_else(|err| err.into_inner());
                guard.put_bytes(&partial, &bytes);
                let refuse = guard.refuse_rename;
                if refuse {
                    guard.remove_bytes(&partial);
                }
                refuse
            };
            if cancel.load(Ordering::Relaxed) {
                tree.lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .remove_bytes(&partial);
                anyhow::bail!("cancelled");
            }
            if refuse {
                anyhow::bail!("{}", replace_refused(&job.remote_path, "rename refused"));
            }
            tree.lock()
                .unwrap_or_else(|err| err.into_inner())
                .put_bytes(&job.remote_path, &bytes);
            tree.lock()
                .unwrap_or_else(|err| err.into_inner())
                .remove_bytes(&partial);
            if job.delete_source {
                let fail = tree
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .fail_source_delete;
                if fail {
                    anyhow::bail!("{}", source_retained_error("could not delete source"));
                }
                if delete_local_source(Path::new(&job.local_path)) == SourceDelete::Retained {
                    anyhow::bail!("{}", source_retained_error("could not delete source"));
                }
            }
            Ok(())
        }
        TransferDirection::Download => {
            let (bytes, stop_after, fail_write, short_download) = {
                let guard = tree.lock().unwrap_or_else(|err| err.into_inner());
                let bytes = guard
                    .files
                    .get(&job.remote_path)
                    .cloned()
                    .with_context(|| format!("remote file is missing: {}", job.remote_path))?;
                (
                    bytes,
                    guard.stop_download_after,
                    guard.fail_download_write,
                    guard.short_download,
                )
            };
            let path = Path::new(&job.local_path);
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            let mut stage = LocalStage::begin(path, &job.id.to_string())?;
            if fail_write {
                let err =
                    std::io::Error::new(std::io::ErrorKind::StorageFull, "no space left on device");
                anyhow::bail!("{}", stage.abort(err));
            }
            let size = Some(bytes.len() as u64);
            let write_limit = if short_download {
                bytes.len().saturating_sub(1) as u64
            } else {
                bytes.len() as u64
            };
            let mut transferred = 0_u64;
            while transferred < write_limit {
                if cancel.load(Ordering::Relaxed) {
                    let err = std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled");
                    anyhow::bail!("{}", stage.abort(err));
                }
                let next = transferred.saturating_add(CHUNK as u64).min(write_limit);
                if let Err(err) = stage.write_all(&bytes[transferred as usize..next as usize]) {
                    anyhow::bail!("{}", stage.abort(err));
                }
                transferred = next;
                progress.emit(transferred, size);
                if stop_after.is_some_and(|limit| transferred >= limit) {
                    let err = std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled");
                    anyhow::bail!("{}", stage.abort(err));
                }
            }
            stage.commit(size)?;
            if job.delete_source {
                let fail = tree
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .fail_source_delete;
                if fail {
                    anyhow::bail!("{}", source_retained_error("could not delete source"));
                }
                tree.lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .remove_bytes(&job.remote_path);
            }
            Ok(())
        }
    }
}

enum Pooled {
    Sftp(SftpSession),
    Ftp(Box<UnifiedFtpSession>),
}

impl Pooled {
    fn info(&self) -> Option<ConnectionInfo> {
        match self {
            Self::Sftp(session) => session.connection_info().cloned(),
            Self::Ftp(session) => session.connection_info().cloned(),
        }
    }
}

fn take_pooled(pool: &Mutex<Vec<Pooled>>, info: &ConnectionInfo) -> Option<Pooled> {
    let mut pool = pool.lock().unwrap_or_else(|err| err.into_inner());
    let index = pool.iter().position(|slot| {
        slot.info()
            .is_some_and(|current| session_identity_eq(&current, info))
    })?;
    Some(pool.swap_remove(index))
}

fn return_pooled(pool: &Mutex<Vec<Pooled>>, session: Pooled, info: &ConnectionInfo, max: usize) {
    if session
        .info()
        .is_none_or(|current| !session_identity_eq(&current, info))
    {
        return;
    }
    let mut pool = pool.lock().unwrap_or_else(|err| err.into_inner());
    if pool.len() >= max.max(1) {
        return;
    }
    pool.push(session);
}

async fn connect_pooled(info: ConnectionInfo) -> Result<Pooled> {
    match info.protocol {
        Protocol::Sftp => {
            let mut session = SftpSession::default();
            session.connect(info).await?;
            Ok(Pooled::Sftp(session))
        }
        Protocol::Ftp | Protocol::Ftps => {
            let mut session = UnifiedFtpSession::new();
            session.connect(info).await?;
            Ok(Pooled::Ftp(Box::new(session)))
        }
    }
}

async fn live_list(
    pool: &Mutex<Vec<Pooled>>,
    info: ConnectionInfo,
    path: &str,
) -> Result<Vec<FileEntry>> {
    let mut session = match take_pooled(pool, &info) {
        Some(session) => session,
        None => connect_pooled(info.clone()).await?,
    };
    let listed = match &mut session {
        Pooled::Sftp(session) => session.list_dir(path).await,
        Pooled::Ftp(session) => session.list_dir(path).await,
    };
    return_pooled(pool, session, &info, 8);
    listed
}

async fn live_transfer(
    pool: &Mutex<Vec<Pooled>>,
    info: ConnectionInfo,
    job: &TransferJob,
    cancel: Arc<AtomicBool>,
    pool_max: usize,
    progress: &ProgressSink,
) -> Result<()> {
    let pooled = take_pooled(pool, &info);
    let reused = pooled.is_some();
    let mut session = match pooled {
        Some(session) => session,
        None => connect_pooled(info.clone()).await?,
    };
    let mut outcome = transfer_one(&mut session, job, Arc::clone(&cancel), progress).await;
    if outcome.is_err() && reused && !cancel.load(Ordering::Relaxed) && !is_retained(&outcome) {
        disconnect_pooled(&mut session).await;
        session = connect_pooled(info.clone()).await?;
        outcome = transfer_one(&mut session, job, Arc::clone(&cancel), progress).await;
    }
    if outcome.is_ok() && job.delete_source {
        outcome = remove_committed_source(&mut session, job).await;
    }
    if outcome.is_ok() {
        return_pooled(pool, session, &info, pool_max);
        Ok(())
    } else {
        disconnect_pooled(&mut session).await;
        outcome
    }
}

fn is_retained(result: &Result<()>) -> bool {
    result
        .as_ref()
        .err()
        .is_some_and(|err| is_source_retained(&err.to_string()))
}

async fn remove_committed_source(session: &mut Pooled, job: &TransferJob) -> Result<()> {
    let removed = match job.direction {
        TransferDirection::Upload => {
            std::fs::remove_file(&job.local_path).map_err(anyhow::Error::from)
        }
        TransferDirection::Download => match session {
            Pooled::Sftp(session) => session.remove_file(&job.remote_path).await,
            Pooled::Ftp(session) => session.remove_file(&job.remote_path).await,
        },
    };
    match removed {
        Ok(()) => Ok(()),
        Err(err)
            if err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io_err| io_err.kind() == std::io::ErrorKind::NotFound)
                || err.to_string().to_ascii_lowercase().contains("not found") =>
        {
            Ok(())
        }
        Err(err) => Err(anyhow!("{}", source_retained_error(&err.to_string()))),
    }
}

fn reporter(progress: &ProgressSink) -> impl Fn(Uuid, u64, Option<u64>) + Send + Sync + 'static {
    let tx = progress.tx.clone();
    let generation = progress.generation;
    let id = progress.id;
    let last = Arc::new(Mutex::new(None));
    move |_job: Uuid, transferred: u64, size: Option<u64>| {
        let now = Instant::now();
        let complete = size.is_some_and(|total| transferred >= total);
        let mut last = last.lock().unwrap_or_else(|err| err.into_inner());
        if !should_emit_progress(*last, now, complete) {
            return;
        }
        *last = Some(now);
        let _ = tx.send(XferEvent::Progress {
            generation,
            id,
            transferred,
            size,
        });
    }
}

async fn transfer_one(
    session: &mut Pooled,
    job: &TransferJob,
    cancel: Arc<AtomicBool>,
    progress: &ProgressSink,
) -> Result<()> {
    match session {
        Pooled::Sftp(session) => match job.direction {
            TransferDirection::Upload => {
                SftpSession::upload_with_progress(session, job, cancel, reporter(progress)).await
            }
            TransferDirection::Download => {
                SftpSession::download_with_progress(session, job, cancel, reporter(progress)).await
            }
        },
        Pooled::Ftp(session) => match job.direction {
            TransferDirection::Upload => {
                UnifiedFtpSession::upload_with_progress(session, job, cancel, reporter(progress))
                    .await
            }
            TransferDirection::Download => {
                UnifiedFtpSession::download_with_progress(session, job, cancel, reporter(progress))
                    .await
            }
        },
    }
}

async fn disconnect_pooled(session: &mut Pooled) {
    match session {
        Pooled::Sftp(session) => {
            let _ = session.disconnect().await;
        }
        Pooled::Ftp(session) => {
            let _ = session.disconnect().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn temp_dir(prefix: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "{prefix}_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn spawn_gate_matches_the_worker_cap() {
        assert!(should_spawn(true, false, 1, 2, 3));
        assert!(!should_spawn(true, false, 2, 2, 3));
        assert!(!should_spawn(true, true, 0, 2, 3));
        assert!(!should_spawn(false, false, 0, 2, 3));
        assert!(!should_spawn(true, false, 0, 2, 0));
    }

    #[test]
    fn progress_emits_the_first_sample_then_waits() {
        let start = Instant::now();
        assert!(should_emit_progress(None, start, false));
        assert!(!should_emit_progress(
            Some(start),
            start + Duration::from_millis(50),
            false
        ));
        assert!(should_emit_progress(
            Some(start),
            start + Duration::from_millis(100),
            false
        ));
        assert!(should_emit_progress(
            Some(start),
            start + Duration::from_millis(10),
            true
        ));
    }

    #[test]
    fn conflict_policy_table() {
        assert_eq!(
            resolve_conflict(false, false, OverwritePolicy::Ask),
            DrainStep::Enqueue
        );
        assert_eq!(
            resolve_conflict(true, false, OverwritePolicy::Ask),
            DrainStep::Prompt
        );
        assert_eq!(
            resolve_conflict(true, true, OverwritePolicy::SkipAll),
            DrainStep::Skip
        );
        assert_eq!(
            resolve_conflict(true, true, OverwritePolicy::OverwriteAll),
            DrainStep::Enqueue
        );
        assert_eq!(
            resolve_conflict(true, true, OverwritePolicy::SkipNewer),
            DrainStep::Skip
        );
        assert_eq!(
            resolve_conflict(true, false, OverwritePolicy::SkipNewer),
            DrainStep::Prompt
        );
        assert_eq!(
            resolve_conflict(true, true, OverwritePolicy::OverwriteNewer),
            DrainStep::Enqueue
        );
        assert_eq!(
            resolve_conflict(true, true, OverwritePolicy::RenameNewer),
            DrainStep::RenameAuto
        );
    }

    #[test]
    fn snapshot_keeps_directory_names_and_a_replacement_can_use_a_fresh_mtime() {
        let old = DateTime::<Utc>::from_timestamp(10, 0);
        let fresh = DateTime::<Utc>::from_timestamp(90, 0);
        let mut modified = HashMap::new();
        modified.insert("a.txt".to_string(), old);
        let snapshot = DirSnapshot {
            key: "remote:/".to_string(),
            names: vec!["a.txt".to_string(), "b.txt".to_string()],
            modified,
        };
        let cached = dest_from_snapshot(&snapshot, "a.txt");
        assert!(cached.exists);
        assert_eq!(cached.modified, old);
        assert_eq!(cached.names, snapshot.names);
        let replaced = DestStat {
            exists: true,
            modified: fresh,
            names: snapshot.names.clone(),
        };
        assert_eq!(replaced.modified, fresh);
        assert_eq!(replaced.names.len(), 2);
        assert!(!dest_from_snapshot(&snapshot, "missing.txt").exists);
    }

    #[test]
    fn cancel_stops_a_ten_thousand_file_walk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("batch");
        std::fs::create_dir(&root).unwrap();
        for index in 0..10_000 {
            std::fs::write(root.join(format!("f{index:05}.txt")), b"x").unwrap();
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let hold = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let cancel_walk = Arc::clone(&cancel);
        let hold_walk = Arc::clone(&hold);
        let stop_walk = Arc::clone(&stop);
        let started = Instant::now();
        let handle = thread::spawn(move || {
            walk_local_files_until(&root, "/pub", &cancel_walk, &hold_walk, &stop_walk)
        });
        thread::sleep(Duration::from_millis(30));
        cancel.store(true, Ordering::Relaxed);
        let files = handle.join().unwrap().unwrap();
        assert!(files.is_empty());
        assert!(started.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn identity_ignores_password_and_label() {
        let mut left = ConnectionInfo {
            name: "one".into(),
            host: "files.example".into(),
            port: 22,
            protocol: Protocol::Sftp,
            username: "ada".into(),
            password: Some("secret".into()),
            private_key: None,
            initial_path: "/".into(),
        };
        let right = ConnectionInfo {
            name: "other".into(),
            password: None,
            ..left.clone()
        };
        assert!(session_identity_eq(&left, &right));
        left.port = 21;
        assert!(!session_identity_eq(&left, &right));
    }

    #[test]
    fn folder_upload_skips_a_symlink_that_leaves_the_tree() {
        let root = temp_dir("dd_ftp_gui_walk");
        let tree = root.join("folder");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(root.join("secret.txt"), b"nope").unwrap();
        std::fs::write(tree.join("ok.txt"), b"yes").unwrap();
        std::os::unix::fs::symlink(root.join("secret.txt"), tree.join("leak")).unwrap();
        std::os::unix::fs::symlink(tree.join("ok.txt"), tree.join("inside")).unwrap();
        std::os::unix::fs::symlink("..", tree.join("loop")).unwrap();
        let files = walk_local_files(&tree, "/pub").unwrap();
        let remotes: Vec<&str> = files.iter().map(|file| file.remote_path.as_str()).collect();
        assert!(remotes.contains(&"/pub/ok.txt"), "{remotes:?}");
        assert!(remotes.contains(&"/pub/inside"), "{remotes:?}");
        assert!(
            !remotes
                .iter()
                .any(|path| path.contains("secret") || path.contains("leak"))
        );
        assert!(!remotes.iter().any(|path| path.contains("loop")));
    }

    fn progress_sink() -> ProgressSink {
        let (tx, _rx) = mpsc::channel();
        ProgressSink {
            tx,
            generation: 1,
            id: Uuid::nil(),
            last: Mutex::new(None),
        }
    }

    fn download_job(dest: &Path) -> TransferJob {
        TransferJob::new(
            dest.to_string_lossy().to_string(),
            "/report.txt",
            TransferDirection::Download,
        )
    }

    #[test]
    fn cancelled_short_and_full_disk_keep_the_previous_download() {
        let dir = temp_dir("dd_ftp_stage_dl");
        let dest = dir.join("report.txt");
        std::fs::write(&dest, b"previous-bytes").unwrap();
        let tree = Arc::new(Mutex::new(FakeTree::empty()));
        tree.lock()
            .unwrap()
            .put_bytes("/report.txt", b"brand-new-bytes");
        let job = download_job(&dest);
        let cancel = AtomicBool::new(false);

        tree.lock().unwrap().stop_download_after = Some(1);
        let err = fake_transfer(&tree, &job, &cancel, &progress_sink()).unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous-bytes");

        tree.lock().unwrap().stop_download_after = None;
        tree.lock().unwrap().short_download = true;
        let err = fake_transfer(&tree, &job, &cancel, &progress_sink()).unwrap_err();
        assert!(err.to_string().contains("short file"), "{err}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous-bytes");

        tree.lock().unwrap().short_download = false;
        tree.lock().unwrap().fail_download_write = true;
        let err = fake_transfer(&tree, &job, &cancel, &progress_sink()).unwrap_err();
        assert!(err.to_string().contains("no space"), "{err}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous-bytes");
        assert!(is_source_retained(COPIED_SOURCE_RETAINED));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_refusal_and_source_delete_do_not_recopy() {
        let dir = temp_dir("dd_ftp_stage_up");
        let source = dir.join("move.txt");
        std::fs::write(&source, b"new-bytes").unwrap();
        let tree = Arc::new(Mutex::new(FakeTree::empty()));
        tree.lock().unwrap().put_bytes("/move.txt", b"remote-bytes");
        tree.lock().unwrap().refuse_rename = true;
        let job = TransferJob::new(
            source.to_string_lossy().to_string(),
            "/move.txt",
            TransferDirection::Upload,
        );
        let cancel = AtomicBool::new(false);
        let err = fake_transfer(&tree, &job, &cancel, &progress_sink()).unwrap_err();
        assert!(err.to_string().contains("left unchanged"), "{err}");
        assert_eq!(
            tree.lock().unwrap().bytes("/move.txt"),
            Some(&b"remote-bytes"[..])
        );
        let partials: Vec<_> = tree
            .lock()
            .unwrap()
            .files
            .keys()
            .filter(|path| path.contains(".ddftp-partial-"))
            .cloned()
            .collect();
        assert!(partials.is_empty(), "{partials:?}");

        tree.lock().unwrap().refuse_rename = false;
        tree.lock().unwrap().fail_source_delete = true;
        let mut move_job = job;
        move_job.delete_source = true;
        let err = fake_transfer(&tree, &move_job, &cancel, &progress_sink()).unwrap_err();
        assert!(is_source_retained(&err.to_string()), "{err}");
        assert_eq!(
            tree.lock().unwrap().bytes("/move.txt"),
            Some(&b"new-bytes"[..])
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"new-bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
