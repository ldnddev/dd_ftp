//! Local directory reads run off the UI thread. The shell polls [`LocalPump`].

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};

use dd_ftp_app::PendingFile;

use crate::listing::{self, LocalEntry};
use crate::xfer;

pub enum LocalEvent {
    Listed {
        generation: u64,
        path: PathBuf,
        entries: Result<Vec<LocalEntry>, String>,
    },
    Walked {
        generation: u64,
        files: Result<Vec<PendingFile>, String>,
    },
}

enum Cmd {
    List {
        generation: u64,
        path: PathBuf,
    },
    Walk {
        generation: u64,
        roots: Vec<(PathBuf, String)>,
        delete_source: bool,
        cancel: Arc<AtomicBool>,
    },
    Shutdown,
}

pub struct LocalPump {
    tx: Sender<Cmd>,
    rx: Receiver<LocalEvent>,
    hold: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl LocalPump {
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        let hold = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let hold_worker = Arc::clone(&hold);
        let stop_worker = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name("dd-ftp-local".into())
            .spawn(move || pump_loop(cmd_rx, evt_tx, hold_worker, stop_worker))
            .expect("spawn local listing thread");
        Self {
            tx: cmd_tx,
            rx: evt_rx,
            hold,
            stop,
            join: Some(join),
        }
    }

    pub fn list(&self, generation: u64, path: PathBuf) {
        let _ = self.tx.send(Cmd::List { generation, path });
    }

    pub fn walk(
        &self,
        generation: u64,
        roots: Vec<(PathBuf, String)>,
        delete_source: bool,
        cancel: Arc<AtomicBool>,
    ) {
        let _ = self.tx.send(Cmd::Walk {
            generation,
            roots,
            delete_source,
            cancel,
        });
    }

    #[cfg(test)]
    pub fn hold_walk(&self, hold: bool) {
        self.hold.store(hold, Ordering::Relaxed);
    }

    pub fn try_recv(&self) -> Result<LocalEvent, TryRecvError> {
        self.rx.try_recv()
    }
}

impl Drop for LocalPump {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.hold.store(false, Ordering::Relaxed);
        let _ = self.tx.send(Cmd::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn pump_loop(
    cmd_rx: Receiver<Cmd>,
    evt_tx: Sender<LocalEvent>,
    hold: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    while let Ok(cmd) = cmd_rx.recv() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match cmd {
            Cmd::Shutdown => break,
            Cmd::List { generation, path } => {
                let entries = listing::list_dir(&path).map_err(|err| err.to_string());
                let _ = evt_tx.send(LocalEvent::Listed {
                    generation,
                    path,
                    entries,
                });
            }
            Cmd::Walk {
                generation,
                roots,
                delete_source,
                cancel,
            } => {
                let files = walk_roots(&roots, delete_source, &cancel, &hold, &stop);
                let _ = evt_tx.send(LocalEvent::Walked { generation, files });
            }
        }
    }
}

fn walk_roots(
    roots: &[(PathBuf, String)],
    delete_source: bool,
    cancel: &AtomicBool,
    hold: &AtomicBool,
    stop: &AtomicBool,
) -> Result<Vec<PendingFile>, String> {
    let mut files = Vec::new();
    for (local_root, remote_root) in roots {
        if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
            return Ok(files);
        }
        let mut walked = xfer::walk_local_files_until(local_root, remote_root, cancel, hold, stop)
            .map_err(|err| err.to_string())?;
        for file in &mut walked {
            file.delete_source = delete_source;
        }
        files.append(&mut walked);
    }
    Ok(files)
}
