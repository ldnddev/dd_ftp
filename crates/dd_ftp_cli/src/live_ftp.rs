//! One plain-FTP session on 127.0.0.1. SFTP and FTPS are not started here.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dd_ftp_app::{AppState, RetryPick};
use dd_ftp_core::{ConnectionInfo, Protocol, TransferDirection, TransferJob, TransferStatus};
use dd_ftp_ftp::UnifiedFtpSession;

const KEEP_BYTES: &[u8] = b"KEEP-BYTES";
const SLOW_SIZE: u64 = 1_048_576;

struct Shared {
    stop: Arc<AtomicBool>,
    stor: Arc<AtomicUsize>,
    retr: Arc<AtomicUsize>,
    keep: Arc<Mutex<Vec<u8>>>,
}

struct Fixture {
    port: u16,
    shared: Shared,
    thread: Option<JoinHandle<()>>,
}

impl Fixture {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback ftp");
        listener
            .set_nonblocking(true)
            .expect("ftp listener nonblocking");
        let port = listener.local_addr().expect("ftp port").port();
        let shared = Shared {
            stop: Arc::new(AtomicBool::new(false)),
            stor: Arc::new(AtomicUsize::new(0)),
            retr: Arc::new(AtomicUsize::new(0)),
            keep: Arc::new(Mutex::new(KEEP_BYTES.to_vec())),
        };
        let background = Shared {
            stop: Arc::clone(&shared.stop),
            stor: Arc::clone(&shared.stor),
            retr: Arc::clone(&shared.retr),
            keep: Arc::clone(&shared.keep),
        };
        let thread = thread::Builder::new()
            .name("dd-ftp-fixture".into())
            .spawn(move || serve(listener, background))
            .expect("spawn ftp fixture");
        Self {
            port,
            shared,
            thread: Some(thread),
        }
    }

    fn stor_count(&self) -> usize {
        self.shared.stor.load(Ordering::Relaxed)
    }

    fn retr_count(&self) -> usize {
        self.shared.retr.load(Ordering::Relaxed)
    }

    fn keep_bytes(&self) -> Vec<u8> {
        self.shared.keep.lock().expect("keep bytes").clone()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(listener: TcpListener, shared: Shared) {
    while !shared.stop.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nodelay(true);
                let _ = serve_client(stream, &shared);
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
}

fn serve_client(mut stream: TcpStream, shared: &Shared) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    write_all(&mut stream, b"220 dd_ftp fixture\r\n")?;
    let mut cwd = "/".to_string();
    let mut passive: Option<TcpListener> = None;
    loop {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let line = match read_command(&mut stream) {
            Ok(line) => line,
            Err(_) => break,
        };
        let (verb, arg) = split_command(&line);
        match verb.as_str() {
            "USER" => write_all(&mut stream, b"331 password required\r\n")?,
            "PASS" => write_all(&mut stream, b"230 logged in\r\n")?,
            "CWD" => match normalize_cwd(&cwd, &arg) {
                Some(next) => {
                    cwd = next;
                    write_all(&mut stream, b"250 CWD successful\r\n")?;
                }
                None => write_all(&mut stream, b"550 denied\r\n")?,
            },
            "PWD" => write_all(&mut stream, format!("257 \"{cwd}\"\r\n").as_bytes())?,
            "PASV" => passive = Some(open_passive(&mut stream)?),
            "LIST" => {
                let keep_len = shared.keep.lock().expect("keep bytes").len();
                let body = list_text(&cwd, keep_len);
                transfer(&mut stream, &mut passive, |data| {
                    data.write_all(body.as_bytes())?;
                    data.flush()
                })?;
            }
            "RETR" => {
                shared.retr.fetch_add(1, Ordering::Relaxed);
                let hold = arg == "slow.bin";
                transfer(&mut stream, &mut passive, |data| {
                    if hold {
                        // Stay open after a short body so the client observes cancel
                        // instead of a clean short-file EOF.
                        data.write_all(&[b'x'; 1024])?;
                        data.flush()?;
                        hold_open(data);
                    }
                    Ok(())
                })?;
            }
            "STOR" => {
                shared.stor.fetch_add(1, Ordering::Relaxed);
                let name = arg;
                let keep = Arc::clone(&shared.keep);
                transfer(&mut stream, &mut passive, |data| {
                    let bytes = read_to_end(data)?;
                    if name == "keep.txt" {
                        *keep.lock().expect("keep bytes") = bytes;
                    }
                    Ok(())
                })?;
            }
            "SIZE" => {
                let line = if arg == "slow.bin" {
                    format!("213 {SLOW_SIZE}\r\n")
                } else if arg == "keep.txt" {
                    let n = shared.keep.lock().expect("keep bytes").len();
                    format!("213 {n}\r\n")
                } else {
                    "550 denied\r\n".to_string()
                };
                write_all(&mut stream, line.as_bytes())?;
            }
            "QUIT" => {
                write_all(&mut stream, b"221 goodbye\r\n")?;
                break;
            }
            _ => write_all(&mut stream, b"502 command not implemented\r\n")?,
        }
    }
    Ok(())
}

fn open_passive(stream: &mut TcpStream) -> std::io::Result<TcpListener> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let p1 = port >> 8;
    let p2 = port & 0xff;
    write_all(
        stream,
        format!("227 Entering Passive Mode (127,0,0,1,{p1},{p2})\r\n").as_bytes(),
    )?;
    Ok(listener)
}

fn transfer<F>(
    stream: &mut TcpStream,
    passive: &mut Option<TcpListener>,
    body: F,
) -> std::io::Result<()>
where
    F: FnOnce(&mut TcpStream) -> std::io::Result<()>,
{
    let Some(listener) = passive.take() else {
        write_all(stream, b"425 no passive port\r\n")?;
        return Ok(());
    };
    listener.set_nonblocking(true)?;
    let start = Instant::now();
    let mut accepted = None;
    while start.elapsed() < Duration::from_secs(2) {
        match listener.accept() {
            Ok((sock, _)) => {
                accepted = Some(sock);
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => return Err(err),
        }
    }
    let Some(mut data) = accepted else {
        write_all(stream, b"425 cannot open data connection\r\n")?;
        return Ok(());
    };
    let _ = data.set_nodelay(true);
    write_all(stream, b"150 Opening data connection\r\n")?;
    body(&mut data)?;
    drop(data);
    write_all(stream, b"226 Transfer complete\r\n")?;
    Ok(())
}

fn list_text(cwd: &str, keep_len: usize) -> String {
    if cwd == "/pub" {
        format!("-rw-r--r-- 1 user group {SLOW_SIZE} Jan  2 12:00 slow.bin\r\n")
    } else {
        format!(
            "-rw-r--r-- 1 user group {keep_len} Jan  2 12:00 keep.txt\r\n\
             drwxr-xr-x 2 user group 4096 Jan  2  2025 pub\r\n"
        )
    }
}

fn normalize_cwd(current: &str, arg: &str) -> Option<String> {
    let raw = if arg.starts_with('/') {
        arg.to_string()
    } else if current == "/" {
        format!("/{arg}")
    } else {
        format!("{current}/{arg}")
    };
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            parts.pop();
            continue;
        }
        parts.push(part);
    }
    let path = if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    };
    if path == "/" || path == "/pub" {
        Some(path)
    } else {
        None
    }
}

fn split_command(line: &str) -> (String, String) {
    let line = line.trim();
    match line.split_once(' ') {
        Some((verb, arg)) => (verb.to_ascii_uppercase(), arg.trim().to_string()),
        None => (line.to_ascii_uppercase(), String::new()),
    }
}

fn read_command(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte)?;
        if n == 0 {
            break;
        }
        buf.push(byte[0]);
        if byte[0] == b'\n' || buf.len() > 512 {
            break;
        }
    }
    if buf.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "ftp client closed",
        ));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn read_to_end(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut out = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => break,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(err) => return Err(err),
        }
    }
    Ok(out)
}

fn hold_open(stream: &mut TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 64];
    let _ = stream.read(&mut buf);
}

struct ScratchDir(std::path::PathBuf);

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_all(stream: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    stream.write_all(bytes)?;
    stream.flush()
}

fn live_info(port: u16) -> ConnectionInfo {
    ConnectionInfo {
        name: "Fixture".into(),
        host: "127.0.0.1".into(),
        port,
        protocol: Protocol::Ftp,
        username: "ada".into(),
        password: Some("pw".into()),
        private_key: None,
        initial_path: "/".into(),
    }
}

#[test]
fn loopback_ftp_create_denied_cancel_and_wrong_site() {
    let fixture = Fixture::start();
    let port = fixture.port;
    let runtime = tokio::runtime::Runtime::new().expect("tokio runtime");
    let outcome = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(8), exercise(&fixture, port)).await
    });
    drop(fixture);
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(err)) => panic!("loopback ftp failed: {err:#}"),
        Err(_) => panic!("loopback ftp timed out"),
    }
}

async fn exercise(fixture: &Fixture, port: u16) -> anyhow::Result<()> {
    let info = live_info(port);
    let mut session = UnifiedFtpSession::new();
    session.connect(info.clone()).await?;

    let created = session.create_empty_file_if_absent("/keep.txt").await;
    let err = created.expect_err("existing name must not be stored");
    let rendered = format!("{err:#}");
    assert!(
        rendered.contains("NEW_FILE_EXISTS:"),
        "create collision did not refuse: {rendered}"
    );
    assert!(rendered.contains("keep.txt"), "{rendered}");
    assert_eq!(fixture.stor_count(), 0, "STOR ran for an existing name");
    assert_eq!(fixture.keep_bytes(), KEEP_BYTES);

    let denied = session.list_dir("/denied").await;
    let err = denied.expect_err("denied cwd must fail");
    let rendered = format!("{err:#}");
    assert!(rendered.contains("FTP cwd failed"), "{rendered}");
    let root = session.list_dir("/").await?;
    assert!(
        root.iter().any(|entry| entry.name == "keep.txt"),
        "listing after a denied cwd lost keep.txt"
    );

    let dir = ScratchDir(
        std::env::temp_dir().join(format!("dd_ftp_live_ftp_{}_{port}", std::process::id())),
    );
    std::fs::create_dir_all(&dir.0).expect("local dir");
    let dest = dir.0.join("slow.bin");
    std::fs::write(&dest, b"OLD-BYTES").expect("seed local file");
    let mut job = TransferJob::new(
        dest.to_string_lossy().as_ref(),
        "/pub/slow.bin",
        TransferDirection::Download,
    );
    job.size_bytes = Some(SLOW_SIZE);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let downloaded = session
        .download_with_progress(&job, cancel, move |_id, _transferred, _size| {
            flag.store(true, Ordering::Relaxed);
        })
        .await;
    let err = downloaded.expect_err("cancelled download must fail");
    let rendered = format!("{err:#}");
    assert!(rendered.contains("cancelled"), "{rendered}");
    assert_eq!(std::fs::read(&dest).expect("local bytes"), b"OLD-BYTES");
    let partials = std::fs::read_dir(&dir.0)
        .expect("local dir")
        .filter_map(|entry| entry.ok())
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains("ddftp-partial")
        });
    assert!(!partials, "cancelled download left a partial");
    let retr_after_cancel = fixture.retr_count();
    assert_eq!(retr_after_cancel, 1);

    let mut other = info.clone();
    other.host = "other.example".into();
    other.name = "Other".into();
    other.password = None;
    let mut queued = TransferJob::new(
        dest.to_string_lossy().as_ref(),
        "/pub/slow.bin",
        TransferDirection::Download,
    );
    queued.stamp_site(&other);
    let mut app = AppState::default();
    app.queue.mark_failed(queued);
    let plan = app.queue.plan_retry(RetryPick::Last, Some(&info));
    assert!(
        plan.recheck.is_empty(),
        "wrong-site retry must not transfer"
    );
    assert!(!plan.refused.is_empty());
    assert!(plan.cleanup.is_empty());
    assert_eq!(app.queue.failed.len(), 1);
    assert_eq!(app.queue.failed[0].status, TransferStatus::Failed);
    assert_eq!(fixture.retr_count(), retr_after_cancel);

    let _ = session.disconnect().await;
    Ok(())
}
