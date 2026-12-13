use std::{
    fs::File,
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use dd_ftp_core::{
    create_private_new, open_append_no_follow, replace_refused, staged_partial, ConnectionInfo,
    EntryKind, FileEntry, LocalStage, ProgressCb, RemoteSession, TransferJob,
};
use ssh2::{
    CheckResult, FileStat, HashType, HostKeyType, KnownHostFileKind, OpenFlags, OpenType,
    RenameFlags, Session,
};
use uuid::Uuid;

const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Display-only host-key prompt payload (fingerprint is unpadded SHA256 base64).
pub struct HostKeyOffer {
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
    pub changed: bool,
}

/// Authenticated SFTP handle. `ssh2::Session` is not Sync; ops serialize on the mutex
/// and run in `spawn_blocking`. UI reuses `inner`; workers reuse a pooled session
/// across jobs and reconnect only on error.
#[derive(Clone, Default)]
pub struct SftpSession {
    inner: Option<Arc<Mutex<Session>>>,
    info: Option<ConnectionInfo>,
    reconnect_count: Arc<AtomicUsize>,
}

impl SftpSession {
    pub fn connection_info(&self) -> Option<&ConnectionInfo> {
        self.info.as_ref()
    }

    /// Disconnected handle tagged with `info`, used by the worker session pool tests.
    pub fn disconnected_for_tests(info: ConnectionInfo) -> Self {
        Self {
            inner: None,
            info: Some(info),
            reconnect_count: Default::default(),
        }
    }
}

fn lock_session(inner: &Arc<Mutex<Session>>) -> Result<std::sync::MutexGuard<'_, Session>> {
    inner
        .lock()
        .map_err(|_| anyhow!("sftp session lock poisoned"))
}

/// TCP connect with an explicit timeout after DNS resolution.
pub fn tcp_connect(host: &str, port: u16, d: Duration) -> Result<TcpStream> {
    let addrs = (host, port)
        .to_socket_addrs()
        .with_context(|| format!("tcp resolve failed: {host}:{port}"))?;
    let mut last_err: Option<anyhow::Error> = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, d) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_err = Some(err.into()),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("tcp connect failed: {host}:{port}")))
}

pub fn known_hosts_path() -> PathBuf {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    PathBuf::from(home.unwrap_or_else(|| ".".into())).join(".ssh/known_hosts")
}

pub fn host_spec(host: &str, port: u16) -> String {
    if port != 22 {
        format!("[{host}]:{port}")
    } else {
        host.to_string()
    }
}

/// SHA256 fingerprint matching `ssh-keygen -lf` (no padding).
pub fn sha256_fingerprint(hash: &[u8]) -> String {
    format!("SHA256:{}", base64_nopad(hash))
}

fn base64_nopad(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut chunks = data.chunks_exact(3);
    for chunk in chunks.by_ref() {
        let n = u32::from(chunk[0]) << 16 | u32::from(chunk[1]) << 8 | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
    }
    let rem = chunks.remainder();
    if rem.len() == 1 {
        let n = u32::from(rem[0]) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
    } else if rem.len() == 2 {
        let n = u32::from(rem[0]) << 16 | u32::from(rem[1]) << 8;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
    }
    out
}

/// Load `known_hosts` (missing file = NotFound) and `check_port`.
pub fn check_host_key(file: &Path, host: &str, port: u16, key: &[u8]) -> CheckResult {
    let Ok(sess) = Session::new() else {
        return CheckResult::Failure;
    };
    let Ok(mut known) = sess.known_hosts() else {
        return CheckResult::Failure;
    };
    if file.exists() {
        if !file.is_file() {
            return CheckResult::Failure;
        }
        if known.read_file(file, KnownHostFileKind::OpenSSH).is_err() {
            return CheckResult::Failure;
        }
    }
    known.check_port(host, port, key)
}

/// Append one OpenSSH known_hosts line. Never `write_file`.
pub fn append_known_host(
    file: &Path,
    host: &str,
    port: u16,
    key: &[u8],
    key_type: HostKeyType,
) -> Result<()> {
    let sess = Session::new().context("failed to create SSH session for known_hosts")?;
    let mut known = sess
        .known_hosts()
        .context("failed to create known_hosts set")?;
    let spec = host_spec(host, port);
    known
        .add(&spec, key, "", key_type.into())
        .with_context(|| format!("failed to add host key for {spec}"))?;
    let hosts = known.hosts().context("failed to read added host key")?;
    let added = hosts.last().context("known_hosts add produced no entry")?;
    let line = known
        .write_string(added, KnownHostFileKind::OpenSSH)
        .context("failed to format known_hosts line")?;

    if let Some(parent) = file.parent() {
        if !parent.as_os_str().is_empty() {
            let created_parent = !parent.exists();
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
            if created_parent {
                tighten_dir_0700(parent)?;
            }
        }
    }
    if !file.exists() {
        create_known_hosts_0600(file)?;
    }
    let mut out =
        open_append_no_follow(file).with_context(|| format!("cannot append {}", file.display()))?;
    out.write_all(line.as_bytes())?;
    if !line.ends_with('\n') {
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn create_known_hosts_0600(file: &Path) -> Result<()> {
    create_private_new(file).with_context(|| format!("cannot create {}", file.display()))?;
    Ok(())
}

fn tighten_dir_0700(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(dir)
            .with_context(|| format!("cannot stat {}", dir.display()))?
            .permissions();
        perms.set_mode(0o700);
        std::fs::set_permissions(dir, perms)
            .with_context(|| format!("cannot set permissions on {}", dir.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}

fn verify_host_key(
    session: &Session,
    info: &ConnectionInfo,
    on_challenge: &mut Option<Box<dyn FnOnce(HostKeyOffer) -> bool + Send>>,
) -> Result<()> {
    let (key, key_type) = session
        .host_key()
        .context("ssh handshake produced no host key")?;
    let key = key.to_vec();
    let hash = session
        .host_key_hash(HashType::Sha256)
        .context("ssh handshake produced no host key hash")?;
    let full_fp = sha256_fingerprint(hash);
    let fingerprint = full_fp
        .strip_prefix("SHA256:")
        .unwrap_or(full_fp.as_str())
        .to_string();

    let path = known_hosts_path();
    let outcome = check_host_key(&path, &info.host, info.port, &key);
    match outcome {
        CheckResult::Match => Ok(()),
        CheckResult::Failure => {
            bail!("host key check failed for {}:{}", info.host, info.port)
        }
        CheckResult::NotFound | CheckResult::Mismatch => {
            let changed = matches!(outcome, CheckResult::Mismatch);
            let offer = HostKeyOffer {
                host: info.host.clone(),
                port: info.port,
                fingerprint,
                changed,
            };
            let accepted = if let Some(cb) = on_challenge.take() {
                cb(offer)
            } else {
                false
            };
            if !accepted {
                bail!("host key rejected for {}:{}", info.host, info.port);
            }
            append_known_host(&path, &info.host, info.port, &key, key_type)?;
            Ok(())
        }
    }
}

impl SftpSession {
    /// Info-only handle without a live socket. Call `connect` to fill `inner`.
    pub fn with_info(info: ConnectionInfo) -> Self {
        Self {
            inner: None,
            info: Some(info),
            reconnect_count: Arc::new(AtomicUsize::new(0)),
        }
    }

    #[cfg(test)]
    pub fn reconnect_count(&self) -> usize {
        self.reconnect_count.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    fn install_connected_inner_for_test(&mut self) {
        self.reconnect_count.fetch_add(1, Ordering::SeqCst);
        self.inner = Some(Arc::new(Mutex::new(
            Session::new().expect("ssh2 session for test inner"),
        )));
        self.info = Some(ConnectionInfo::default());
    }

    fn open_authenticated_session(
        info: &ConnectionInfo,
        reconnect_count: &Arc<AtomicUsize>,
    ) -> Result<Session> {
        Self::open_authenticated_session_with_handler(info, None, reconnect_count)
    }

    fn open_authenticated_session_with_handler(
        info: &ConnectionInfo,
        mut on_challenge: Option<Box<dyn FnOnce(HostKeyOffer) -> bool + Send>>,
        reconnect_count: &Arc<AtomicUsize>,
    ) -> Result<Session> {
        reconnect_count.fetch_add(1, Ordering::SeqCst);
        let tcp = tcp_connect(info.host.as_str(), info.port, TCP_CONNECT_TIMEOUT)
            .with_context(|| format!("tcp connect failed: {}:{}", info.host, info.port))?;

        let mut session = Session::new().context("failed to create SSH session")?;
        session.set_tcp_stream(tcp);
        session.handshake().context("ssh handshake failed")?;

        verify_host_key(&session, info, &mut on_challenge)?;

        if let Some(key_path) = info.private_key.as_deref() {
            session
                .userauth_pubkey_file(
                    info.username.as_str(),
                    None,
                    Path::new(key_path),
                    info.password.as_deref(),
                )
                .with_context(|| format!("public key auth failed for user {}", info.username))?;
        } else if let Some(password) = info.password.as_deref() {
            session
                .userauth_password(info.username.as_str(), password)
                .with_context(|| format!("password auth failed for user {}", info.username))?;
        } else {
            let mut agent = session.agent().context("failed to open ssh-agent")?;
            agent.connect().context("failed to connect to ssh-agent")?;
            agent
                .list_identities()
                .context("failed to list ssh-agent identities")?;
            let identities = agent
                .identities()
                .context("failed to read ssh-agent identities")?;

            let mut authed = false;
            for identity in identities {
                if agent.userauth(info.username.as_str(), &identity).is_ok() {
                    authed = true;
                    break;
                }
            }

            if !authed {
                bail!(
                    "ssh-agent auth failed for user {} (set password or private_key)",
                    info.username
                );
            }
        }

        if !session.authenticated() {
            bail!("authentication failed for {}", info.username);
        }

        Ok(session)
    }

    fn map_kind(perm: Option<u32>) -> EntryKind {
        match perm.map(|p| p & 0o170000) {
            Some(0o040000) => EntryKind::Directory,
            Some(0o100000) => EntryKind::File,
            Some(0o120000) => EntryKind::Symlink,
            _ => EntryKind::Other,
        }
    }

    fn list_dir_sync(session: &Session, path: &str) -> Result<Vec<FileEntry>> {
        let sftp = session
            .sftp()
            .context("failed to initialize sftp subsystem")?;

        let mut out = Vec::new();
        for (full_path, stat) in sftp
            .readdir(Path::new(path))
            .with_context(|| format!("failed reading remote path: {path}"))?
        {
            let Some(name) = full_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
            else {
                continue;
            };

            if name == "." || name == ".." {
                continue;
            }

            let modified = stat
                .mtime
                .and_then(|ts| DateTime::<Utc>::from_timestamp(ts as i64, 0));

            out.push(FileEntry {
                name,
                path: full_path.to_string_lossy().to_string(),
                kind: Self::map_kind(stat.perm),
                size: stat.size.unwrap_or(0),
                modified,
                permissions: stat.perm.map(|p| format!("{:o}", p & 0o7777)),
            });
        }

        out.sort_by(|a, b| {
            b.is_dir()
                .cmp(&a.is_dir())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        Ok(out)
    }

    fn rename_sync(session: &Session, from: &str, to: &str) -> Result<()> {
        let sftp = session
            .sftp()
            .context("failed to initialize sftp subsystem")?;
        sftp.rename(Path::new(from), Path::new(to), None)
            .with_context(|| format!("failed to rename remote path: {from} -> {to}"))
    }

    fn remove_file_sync(session: &Session, path: &str) -> Result<()> {
        let sftp = session
            .sftp()
            .context("failed to initialize sftp subsystem")?;
        sftp.unlink(Path::new(path))
            .with_context(|| format!("failed to delete remote file: {path}"))
    }

    fn remove_dir_sync(session: &Session, path: &str) -> Result<()> {
        let sftp = session
            .sftp()
            .context("failed to initialize sftp subsystem")?;
        sftp.rmdir(Path::new(path))
            .with_context(|| format!("failed to remove remote directory: {path}"))
    }

    fn create_dir_sync(session: &Session, path: &str) -> Result<()> {
        let sftp = session
            .sftp()
            .context("failed to initialize sftp subsystem")?;
        sftp.mkdir(Path::new(path), 0o755)
            .with_context(|| format!("failed to create remote directory: {path}"))
    }

    fn create_empty_file_sync(session: &Session, path: &str) -> Result<()> {
        let sftp = session
            .sftp()
            .context("failed to initialize sftp subsystem")?;
        // Confirmed replace only. `Sftp::create` is WRITE|TRUNCATE and would
        // erase an existing file. New File uses `create_empty_exclusive_sync`.
        let _remote = sftp
            .create(Path::new(path))
            .with_context(|| format!("failed to create remote file: {path}"))?;
        Ok(())
    }

    fn create_empty_exclusive_sync(session: &Session, path: &str) -> Result<()> {
        let sftp = session
            .sftp()
            .context("failed to initialize sftp subsystem")?;
        let name = Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(path);
        match sftp.open_mode(
            Path::new(path),
            exclusive_create_flags(),
            0o644,
            OpenType::File,
        ) {
            Ok(_remote) => Ok(()),
            Err(err) if sftp_already_exists(&err) => {
                bail!("{}", dd_ftp_core::new_file_exists(name))
            }
            Err(err) => Err(err).with_context(|| format!("failed to create remote file: {path}")),
        }
    }

    pub async fn create_empty_file(&self, path: &str) -> Result<()> {
        let inner = self.inner.clone().context("not connected")?;
        let path = path.to_string();
        tokio::task::spawn_blocking(move || {
            let session = lock_session(&inner)?;
            Self::create_empty_file_sync(&session, &path)
        })
        .await
        .map_err(|e| anyhow!("join error during create_empty_file: {e}"))?
    }

    pub async fn create_empty_exclusive(&self, path: &str) -> Result<()> {
        let inner = self.inner.clone().context("not connected")?;
        let path = path.to_string();
        tokio::task::spawn_blocking(move || {
            let session = lock_session(&inner)?;
            Self::create_empty_exclusive_sync(&session, &path)
        })
        .await
        .map_err(|e| anyhow!("join error during create_empty_exclusive: {e}"))?
    }

    fn set_permissions_sync(session: &Session, path: &str, mode: u32) -> Result<()> {
        let sftp = session
            .sftp()
            .context("failed to initialize sftp subsystem")?;
        // Only `perm` may be Some — libssh2 zeroes other fields if they are set.
        let stat = FileStat {
            size: None,
            uid: None,
            gid: None,
            perm: Some(mode),
            atime: None,
            mtime: None,
        };
        sftp.setstat(Path::new(path), stat)
            .with_context(|| format!("failed to set permissions on {path}"))
    }

    fn upload_sync<F>(
        session: &Session,
        job: &TransferJob,
        cancel: Arc<AtomicBool>,
        mut on_progress: F,
    ) -> Result<()>
    where
        F: FnMut(u64, Option<u64>) + Send + 'static,
    {
        let sftp = session
            .sftp()
            .context("failed to initialize sftp subsystem")?;

        let mut local_file = File::open(&job.local_path)
            .with_context(|| format!("cannot open local file: {}", job.local_path))?;
        let size = local_file.metadata().ok().map(|meta| meta.len());
        let partial = staged_partial(&job.remote_path, &job.id.to_string())
            .map_err(|message| anyhow!(message))?;
        let partial_path = Path::new(&partial);
        let mut remote_file = sftp
            .open_mode(
                partial_path,
                exclusive_create_flags(),
                0o644,
                OpenType::File,
            )
            .with_context(|| format!("cannot create remote partial: {partial}"))?;

        let mut transferred = 0_u64;
        let mut buf = [0_u8; 64 * 1024];
        let write_result = (|| {
            loop {
                if cancel.load(Ordering::Relaxed) {
                    bail!("cancelled");
                }
                let read = local_file.read(&mut buf)?;
                if read == 0 {
                    break;
                }
                remote_file.write_all(&buf[..read])?;
                transferred = transferred.saturating_add(read as u64);
                on_progress(transferred, size);
            }
            if let Some(expected) = size {
                if transferred != expected {
                    bail!("short file: wrote {transferred} of {expected} bytes");
                }
            }
            Ok(())
        })();
        drop(remote_file);
        if let Err(err) = write_result {
            return Err(abandon_partial(&sftp, partial_path, err));
        }

        let flags = RenameFlags::ATOMIC | RenameFlags::OVERWRITE | RenameFlags::NATIVE;
        match sftp.rename(partial_path, Path::new(&job.remote_path), Some(flags)) {
            Ok(()) => Ok(()),
            Err(err) => {
                let reason = replace_refused(&job.remote_path, &err.to_string());
                Err(abandon_partial(&sftp, partial_path, anyhow!(reason)))
            }
        }
    }

    fn download_sync<F>(
        session: &Session,
        job: &TransferJob,
        cancel: Arc<AtomicBool>,
        mut on_progress: F,
    ) -> Result<()>
    where
        F: FnMut(u64, Option<u64>) + Send + 'static,
    {
        let sftp = session
            .sftp()
            .context("failed to initialize sftp subsystem")?;

        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        let remote_path = Path::new(&job.remote_path);
        let mut remote_file = sftp
            .open(remote_path)
            .with_context(|| format!("cannot open remote file: {}", job.remote_path))?;
        let size = sftp
            .stat(remote_path)
            .ok()
            .and_then(|stat| stat.size)
            .or(job.size_bytes);

        let local_path = PathBuf::from(&job.local_path);
        if let Some(parent) = local_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("cannot create local parent dir: {}", parent.display())
                })?;
            }
        }

        let mut stage = LocalStage::begin(&local_path, &job.id.to_string())
            .with_context(|| format!("cannot create local file: {}", local_path.display()))?;
        let mut buf = [0_u8; 64 * 1024];
        let mut transferred = 0_u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(anyhow!(stage.abort(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "cancelled",
                ))));
            }
            let read = match remote_file.read(&mut buf) {
                Ok(read) => read,
                Err(err) => return Err(anyhow!(stage.abort(err))),
            };
            if read == 0 {
                break;
            }
            if let Err(err) = stage.write_all(&buf[..read]) {
                return Err(anyhow!(stage.abort(err)));
            }
            transferred = transferred.saturating_add(read as u64);
            on_progress(transferred, size);
        }
        stage
            .commit(size)
            .map_err(|err| anyhow!(err))
            .with_context(|| format!("cannot commit local file: {}", local_path.display()))?;
        Ok(())
    }

    pub async fn upload_with_progress<F>(
        &self,
        job: &TransferJob,
        cancel: Arc<AtomicBool>,
        on_progress: F,
    ) -> Result<()>
    where
        F: Fn(Uuid, u64, Option<u64>) + Send + Sync + 'static,
    {
        let inner = self.inner.clone().context("not connected")?;
        let job = job.clone();
        let on_progress = Arc::new(on_progress);

        tokio::task::spawn_blocking(move || {
            let on_progress_closure = {
                let on_progress = Arc::clone(&on_progress);
                let job_id = job.id;
                move |transferred: u64, size: Option<u64>| {
                    on_progress(job_id, transferred, size);
                }
            };
            let session = lock_session(&inner)?;
            Self::upload_sync(&session, &job, cancel, on_progress_closure)
        })
        .await
        .map_err(|e| anyhow!("join error during upload_with_progress: {e}"))?
    }

    pub async fn download_with_progress<F>(
        &self,
        job: &TransferJob,
        cancel: Arc<AtomicBool>,
        on_progress: F,
    ) -> Result<()>
    where
        F: Fn(Uuid, u64, Option<u64>) + Send + Sync + 'static,
    {
        let inner = self.inner.clone().context("not connected")?;
        let job = job.clone();
        let on_progress = Arc::new(on_progress);

        tokio::task::spawn_blocking(move || {
            let on_progress_closure = {
                let on_progress = Arc::clone(&on_progress);
                let job_id = job.id;
                move |transferred: u64, size: Option<u64>| {
                    on_progress(job_id, transferred, size);
                }
            };
            let session = lock_session(&inner)?;
            Self::download_sync(&session, &job, cancel, on_progress_closure)
        })
        .await
        .map_err(|e| anyhow!("join error during download_with_progress: {e}"))?
    }
}

impl SftpSession {
    pub async fn connect_with_host_key_handler<F>(
        &mut self,
        info: ConnectionInfo,
        handler: F,
    ) -> Result<()>
    where
        F: FnOnce(HostKeyOffer) -> bool + Send + 'static,
    {
        let probe_info = info.clone();
        let reconnect_count = Arc::clone(&self.reconnect_count);
        let session = tokio::task::spawn_blocking(move || {
            Self::open_authenticated_session_with_handler(
                &probe_info,
                Some(Box::new(handler)),
                &reconnect_count,
            )
        })
        .await
        .map_err(|e| anyhow!("join error during connect: {e}"))??;

        self.inner = Some(Arc::new(Mutex::new(session)));
        self.info = Some(info);
        Ok(())
    }
}

#[async_trait]
impl RemoteSession for SftpSession {
    async fn connect(&mut self, info: ConnectionInfo) -> Result<()> {
        let probe_info = info.clone();
        let reconnect_count = Arc::clone(&self.reconnect_count);

        let session = tokio::task::spawn_blocking(move || {
            Self::open_authenticated_session(&probe_info, &reconnect_count)
        })
        .await
        .map_err(|e| anyhow!("join error during connect: {e}"))??;

        self.inner = Some(Arc::new(Mutex::new(session)));
        self.info = Some(info);

        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        self.inner = None;
        self.info = None;
        Ok(())
    }

    async fn list_dir(&mut self, path: &str) -> Result<Vec<FileEntry>> {
        let inner = self.inner.clone().context("not connected")?;
        let path = path.to_string();

        tokio::task::spawn_blocking(move || {
            let session = lock_session(&inner)?;
            Self::list_dir_sync(&session, &path)
        })
        .await
        .map_err(|e| anyhow!("join error during list_dir: {e}"))?
    }

    async fn upload(&mut self, job: &TransferJob) -> Result<()> {
        RemoteSession::upload_with_progress(
            self,
            job,
            Arc::new(AtomicBool::new(false)),
            Box::new(|_id, _tx, _size| {}),
        )
        .await
    }

    async fn download(&mut self, job: &TransferJob) -> Result<()> {
        RemoteSession::download_with_progress(
            self,
            job,
            Arc::new(AtomicBool::new(false)),
            Box::new(|_id, _tx, _size| {}),
        )
        .await
    }

    async fn upload_with_progress(
        &mut self,
        job: &TransferJob,
        cancel: Arc<AtomicBool>,
        on_progress: ProgressCb,
    ) -> Result<()> {
        SftpSession::upload_with_progress(self, job, cancel, on_progress).await
    }

    async fn download_with_progress(
        &mut self,
        job: &TransferJob,
        cancel: Arc<AtomicBool>,
        on_progress: ProgressCb,
    ) -> Result<()> {
        SftpSession::download_with_progress(self, job, cancel, on_progress).await
    }

    async fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let inner = self.inner.clone().context("not connected")?;
        let from = from.to_string();
        let to = to.to_string();

        tokio::task::spawn_blocking(move || {
            let session = lock_session(&inner)?;
            Self::rename_sync(&session, &from, &to)
        })
        .await
        .map_err(|e| anyhow!("join error during rename: {e}"))?
    }

    async fn remove_file(&mut self, path: &str) -> Result<()> {
        let inner = self.inner.clone().context("not connected")?;
        let path = path.to_string();

        tokio::task::spawn_blocking(move || {
            let session = lock_session(&inner)?;
            Self::remove_file_sync(&session, &path)
        })
        .await
        .map_err(|e| anyhow!("join error during remove_file: {e}"))?
    }

    async fn remove_dir(&mut self, path: &str) -> Result<()> {
        let inner = self.inner.clone().context("not connected")?;
        let path = path.to_string();

        tokio::task::spawn_blocking(move || {
            let session = lock_session(&inner)?;
            Self::remove_dir_sync(&session, &path)
        })
        .await
        .map_err(|e| anyhow!("join error during remove_dir: {e}"))?
    }

    async fn create_dir(&mut self, path: &str) -> Result<()> {
        let inner = self.inner.clone().context("not connected")?;
        let path = path.to_string();

        tokio::task::spawn_blocking(move || {
            let session = lock_session(&inner)?;
            Self::create_dir_sync(&session, &path)
        })
        .await
        .map_err(|e| anyhow!("join error during create_dir: {e}"))?
    }

    async fn set_permissions(&mut self, path: &str, mode: u32) -> Result<()> {
        let inner = self.inner.clone().context("not connected")?;
        let path = path.to_string();

        tokio::task::spawn_blocking(move || {
            let session = lock_session(&inner)?;
            Self::set_permissions_sync(&session, &path, mode)
        })
        .await
        .map_err(|e| anyhow!("join error during set_permissions: {e}"))?
    }
}

fn abandon_partial(sftp: &ssh2::Sftp, partial: &Path, err: anyhow::Error) -> anyhow::Error {
    match sftp.unlink(partial) {
        Ok(()) => err,
        Err(remove) => anyhow!(
            "{err}; could not remove temp {}: {remove}",
            partial.display()
        ),
    }
}

/// New File flags. `EXCLUSIVE` fails when the name exists. `TRUNCATE` is not set.
pub(crate) fn exclusive_create_flags() -> OpenFlags {
    OpenFlags::WRITE | OpenFlags::EXCLUSIVE
}

fn sftp_already_exists(err: &ssh2::Error) -> bool {
    err.message() == "file already exists"
}

#[cfg(test)]
mod exclusive_create_tests {
    use super::*;

    #[test]
    fn exclusive_new_file_flags_do_not_truncate() {
        let flags = exclusive_create_flags();
        assert!(flags.contains(OpenFlags::EXCLUSIVE));
        assert!(flags.contains(OpenFlags::WRITE));
        assert!(!flags.contains(OpenFlags::TRUNCATE));
        let truncating = OpenFlags::WRITE | OpenFlags::TRUNCATE;
        assert!(truncating.contains(OpenFlags::TRUNCATE));
        assert!(!truncating.contains(OpenFlags::EXCLUSIVE));
    }
}

#[cfg(test)]
mod host_key_tests {
    use super::*;
    use ssh2::CheckResult;
    use std::time::Instant;

    fn temp_known_hosts(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "dd_ftp_kh_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_file(&path);
        path
    }

    fn ed25519_blob(raw32: &[u8; 32]) -> Vec<u8> {
        let mut v = Vec::new();
        let t = b"ssh-ed25519";
        v.extend_from_slice(&(t.len() as u32).to_be_bytes());
        v.extend_from_slice(t);
        v.extend_from_slice(&(32u32).to_be_bytes());
        v.extend_from_slice(raw32);
        v
    }

    fn check_kind(result: CheckResult) -> &'static str {
        match result {
            CheckResult::Match => "match",
            CheckResult::Mismatch => "mismatch",
            CheckResult::NotFound => "notfound",
            CheckResult::Failure => "failure",
        }
    }

    #[test]
    fn check_port_match_notfound_mismatch_failure() {
        let path = temp_known_hosts("check");
        let key = ed25519_blob(&[1u8; 32]);
        let other = ed25519_blob(&[2u8; 32]);

        assert_eq!(
            check_kind(check_host_key(&path, "example.com", 22, &key)),
            "notfound",
            "missing file is unknown, not accept"
        );

        append_known_host(&path, "example.com", 22, &key, HostKeyType::Ed25519)
            .expect("append port 22");
        assert_eq!(
            check_kind(check_host_key(&path, "example.com", 22, &key)),
            "match"
        );
        assert_eq!(
            check_kind(check_host_key(&path, "example.com", 22, &other)),
            "mismatch"
        );

        let path_alt = temp_known_hosts("port");
        append_known_host(&path_alt, "example.com", 2222, &key, HostKeyType::Ed25519)
            .expect("append port 2222");
        assert_eq!(
            check_kind(check_host_key(&path_alt, "example.com", 22, &key)),
            "notfound",
            "[host]:2222 must not match port 22"
        );
        assert_eq!(
            check_kind(check_host_key(&path_alt, "example.com", 2222, &key)),
            "match"
        );

        let fail_dir = std::env::temp_dir().join(format!(
            "dd_ftp_kh_dir_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&fail_dir).expect("dir");
        assert_eq!(
            check_kind(check_host_key(&fail_dir, "example.com", 22, &key)),
            "failure"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&path_alt);
        let _ = std::fs::remove_dir_all(&fail_dir);
    }

    #[test]
    fn append_does_not_drop_a_pre_existing_comment_line() {
        let path = temp_known_hosts("comment");
        std::fs::write(&path, "# keep this comment\n").expect("seed comment");
        let key = ed25519_blob(&[3u8; 32]);
        append_known_host(&path, "example.com", 22, &key, HostKeyType::Ed25519).expect("append");
        let contents = std::fs::read_to_string(&path).expect("read");
        assert!(
            contents.contains("# keep this comment"),
            "append must not rewrite/drop comments, got {contents:?}"
        );
        assert!(contents.contains("example.com"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn tcp_connect_blackhole_returns_quickly() {
        let start = Instant::now();
        let _ = tcp_connect("192.0.2.1", 1, Duration::from_millis(200));
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "connect_timeout should return within ~2s, took {:?}",
            start.elapsed()
        );
    }
}

#[cfg(test)]
mod persistent_session_tests {
    use super::*;

    #[tokio::test]
    async fn inner_is_some_after_connect() {
        let mut s = SftpSession::default();
        assert!(s.inner.is_none());
        s.install_connected_inner_for_test();
        assert!(s.inner.is_some());
        assert_eq!(s.reconnect_count(), 1);
    }

    #[tokio::test]
    async fn reconnect_count_stays_1_across_two_list_dirs() {
        let mut s = SftpSession::default();
        s.install_connected_inner_for_test();
        assert_eq!(s.reconnect_count(), 1);
        let _ = s.list_dir("/").await;
        let _ = s.list_dir("/pub").await;
        assert_eq!(
            s.reconnect_count(),
            1,
            "list_dir must reuse inner and not call open_authenticated_session"
        );
    }
}
