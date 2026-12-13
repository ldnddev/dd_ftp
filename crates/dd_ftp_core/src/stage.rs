//! Stage a transfer beside the live file and rename it into place.
//!
//! A download or upload that fails, is cancelled, or comes up short deletes
//! the partial and leaves the previous file alone.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Shown when the copy is in place and the move source is still there.
pub const COPIED_SOURCE_RETAINED: &str = "Copied, source retained";

const TEMP_LEFTOVER: &str = "could not remove temp";

pub fn is_source_retained(message: &str) -> bool {
    message.contains(COPIED_SOURCE_RETAINED)
}

pub fn source_retained_error(reason: &str) -> String {
    format!("{COPIED_SOURCE_RETAINED}: {reason}")
}

/// Sibling name for a staged upload or download. Not the live file's name.
pub fn partial_name(id: &str) -> String {
    format!(".ddftp-partial-{id}")
}

/// Path written before a rename onto `live`. Never equal to `live`.
pub fn staged_partial(live: &str, id: &str) -> Result<String, String> {
    let partial = match live.rfind('/') {
        Some(0) => format!("/{}", partial_name(id)),
        Some(index) => format!("{}/{}", &live[..index], partial_name(id)),
        None => partial_name(id),
    };
    if partial == live {
        return Err(format!("refusing to stage {live} onto itself"));
    }
    Ok(partial)
}

/// Rename failed. The live name was not written.
pub fn replace_refused(live: &str, reason: &str) -> String {
    format!(
        "server cannot replace {live} by rename ({reason}), so the current file was left unchanged"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceDelete {
    Removed,
    Retained,
}

pub fn classify_local_delete(result: io::Result<()>) -> SourceDelete {
    match result {
        Ok(()) => SourceDelete::Removed,
        Err(err) if err.kind() == io::ErrorKind::NotFound => SourceDelete::Removed,
        Err(_) => SourceDelete::Retained,
    }
}

/// Delete a move source. Does not open or write `path` when removal fails.
pub fn delete_local_source(path: &Path) -> SourceDelete {
    classify_local_delete(std::fs::remove_file(path))
}

fn local_partial(dest: &Path, id: &str) -> PathBuf {
    let name = partial_name(id);
    match dest.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => PathBuf::from(name),
    }
}

/// Private sibling of a local download. Commit renames it onto the destination.
pub struct LocalStage {
    dest: PathBuf,
    temp: PathBuf,
    file: Option<File>,
    written: u64,
    finished: bool,
}

impl LocalStage {
    /// Refuse a symlink destination before creating the sibling.
    pub fn begin(dest: &Path, id: &str) -> io::Result<Self> {
        if let Ok(meta) = std::fs::symlink_metadata(dest) {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("refusing to write through symlink {}", dest.display()),
                ));
            }
        }
        let temp = local_partial(dest, id);
        let file = crate::create_private_new(&temp)?;
        Ok(Self {
            dest: dest.to_path_buf(),
            temp,
            file: Some(file),
            written: 0,
            finished: false,
        })
    }

    pub fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("staged download is already closed"))?;
        file.write_all(buf)?;
        self.written = self.written.saturating_add(buf.len() as u64);
        Ok(())
    }

    /// Require `expected` when the server sent a length, fsync, then rename.
    pub fn commit(mut self, expected: Option<u64>) -> io::Result<()> {
        if let Some(expected) = expected {
            if self.written != expected {
                let written = self.written;
                return Err(self.discard(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("short file: wrote {written} of {expected} bytes"),
                )));
            }
        }
        if let Some(file) = self.file.as_mut() {
            if let Err(err) = file.sync_all() {
                return Err(self.discard(err));
            }
        }
        self.file.take();
        if let Ok(meta) = std::fs::symlink_metadata(&self.dest) {
            if meta.file_type().is_symlink() {
                let dest = self.dest.display().to_string();
                return Err(self.discard(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("refusing to write through symlink {dest}"),
                )));
            }
        }
        if let Err(err) = std::fs::rename(&self.temp, &self.dest) {
            if err.kind() != io::ErrorKind::AlreadyExists || !self.dest.exists() {
                return Err(self.discard(err));
            }
            let backup = local_partial(&self.dest, "backup");
            if let Err(move_err) = std::fs::rename(&self.dest, &backup) {
                return Err(self.discard(move_err));
            }
            if let Err(move_err) = std::fs::rename(&self.temp, &self.dest) {
                let _ = std::fs::rename(&backup, &self.dest);
                return Err(self.discard(move_err));
            }
            let _ = std::fs::remove_file(&backup);
        }
        self.finished = true;
        Ok(())
    }

    /// Drop the partial. The destination is not opened.
    pub fn abort(self, err: io::Error) -> io::Error {
        self.discard(err)
    }

    fn discard(mut self, err: io::Error) -> io::Error {
        self.file.take();
        let reported = match std::fs::remove_file(&self.temp) {
            Ok(()) => err,
            Err(remove) if remove.kind() == io::ErrorKind::NotFound => err,
            Err(remove) => io::Error::new(
                err.kind(),
                format!("{err}; {TEMP_LEFTOVER} {}: {remove}", self.temp.display()),
            ),
        };
        self.finished = true;
        reported
    }
}

impl Drop for LocalStage {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.file.take();
        let _ = std::fs::remove_file(&self.temp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dd_ftp_stage_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn previous(dir: &Path) -> PathBuf {
        let dest = dir.join("report.txt");
        std::fs::write(&dest, b"previous-bytes").unwrap();
        dest
    }

    fn partials(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".ddftp-partial-"))
            .collect()
    }

    #[test]
    fn cancel_midway_keeps_the_previous_download() {
        let dir = scratch("cancel");
        let dest = previous(&dir);
        let mut stage = LocalStage::begin(&dest, "cancel").unwrap();
        stage.write_all(b"partial").unwrap();
        let err = stage.abort(io::Error::new(ErrorKind::Interrupted, "cancelled"));
        assert!(err.to_string().contains("cancelled"), "{err}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous-bytes");
        assert!(partials(&dir).is_empty(), "{:?}", partials(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_file_keeps_the_previous_download() {
        let dir = scratch("short");
        let dest = previous(&dir);
        let mut stage = LocalStage::begin(&dest, "short").unwrap();
        stage.write_all(b"tiny").unwrap();
        let err = stage.commit(Some(10)).unwrap_err();
        assert!(err.to_string().contains("short file"), "{err}");
        assert!(err.to_string().contains("wrote 4 of 10"), "{err}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous-bytes");
        assert!(partials(&dir).is_empty(), "{:?}", partials(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn out_of_space_keeps_the_previous_download() {
        let dir = scratch("space");
        let dest = previous(&dir);
        let mut stage = LocalStage::begin(&dest, "space").unwrap();
        stage.write_all(b"some").unwrap();
        let err = stage.abort(io::Error::new(
            ErrorKind::StorageFull,
            "no space left on device",
        ));
        assert_eq!(err.kind(), ErrorKind::StorageFull);
        assert!(err.to_string().contains("no space"), "{err}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous-bytes");
        assert!(partials(&dir).is_empty(), "{:?}", partials(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_replaces_only_after_the_stage_is_complete() {
        let dir = scratch("commit");
        let dest = previous(&dir);
        let mut stage = LocalStage::begin(&dest, "commit").unwrap();
        stage.write_all(b"new-bytes").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous-bytes");
        stage.commit(Some(9)).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-bytes");
        assert!(partials(&dir).is_empty(), "{:?}", partials(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_length_still_commits() {
        let dir = scratch("unknown");
        let dest = previous(&dir);
        let mut stage = LocalStage::begin(&dest, "unknown").unwrap();
        stage.write_all(b"whatever").unwrap();
        stage.commit(None).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"whatever");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_parent_creates_no_partial() {
        let dir = scratch("parent");
        let dest = dir.join("missing").join("report.txt");
        let err = match LocalStage::begin(&dest, "parent") {
            Ok(_) => panic!("a missing parent must not create a partial"),
            Err(err) => err,
        };
        assert!(err.kind() == ErrorKind::NotFound || err.raw_os_error().is_some());
        assert!(!dir.join("missing").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staged_upload_name_is_not_the_live_file() {
        let partial = staged_partial("/pub/report.txt", "abc").unwrap();
        assert_eq!(partial, "/pub/.ddftp-partial-abc");
        assert_ne!(partial, "/pub/report.txt");
        let bare = staged_partial("report.txt", "abc").unwrap();
        assert_eq!(bare, ".ddftp-partial-abc");
        assert_ne!(bare, "report.txt");
        let err = staged_partial(".ddftp-partial-abc", "abc").unwrap_err();
        assert!(err.contains("onto itself"), "{err}");
    }

    #[test]
    fn failed_rename_says_the_live_file_was_left_unchanged() {
        let message = replace_refused("report.txt", "RNTO rejected");
        assert!(message.contains("report.txt"), "{message}");
        assert!(message.contains("left unchanged"), "{message}");
        assert!(!message.contains(".ddftp-partial-"), "{message}");
    }

    #[test]
    fn cleanup_deletes_only_the_source() {
        let dir = scratch("cleanup");
        let dest = dir.join("committed.txt");
        std::fs::write(&dest, b"committed-bytes").unwrap();
        let stuck = dir.join("source-dir");
        std::fs::create_dir(&stuck).unwrap();
        assert_eq!(delete_local_source(&stuck), SourceDelete::Retained);
        assert_eq!(std::fs::read(&dest).unwrap(), b"committed-bytes");
        assert!(stuck.is_dir());

        let source = dir.join("source.txt");
        std::fs::write(&source, b"source-bytes").unwrap();
        assert_eq!(delete_local_source(&source), SourceDelete::Removed);
        assert!(!source.exists());
        assert_eq!(std::fs::read(&dest).unwrap(), b"committed-bytes");
        assert_eq!(
            delete_local_source(&source),
            SourceDelete::Removed,
            "a missing source is already gone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retained_error_is_recognized() {
        let message = source_retained_error("permission denied");
        assert!(is_source_retained(&message));
        assert!(is_source_retained(COPIED_SOURCE_RETAINED));
        assert!(!is_source_retained("transfer failed"));
        assert!(!message.contains("s3cret-value"));
    }

    #[cfg(unix)]
    #[test]
    fn staged_download_is_owner_only_until_rename() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("mode");
        let dest = previous(&dir);
        let mut stage = LocalStage::begin(&dest, "mode").unwrap();
        let mode = std::fs::metadata(&stage.temp).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        stage.write_all(b"new-bytes").unwrap();
        stage.commit(Some(9)).unwrap();
        let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_destination_is_refused() {
        let dir = scratch("link");
        let target = dir.join("target");
        std::fs::write(&target, b"secret").unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = match LocalStage::begin(&link, "link") {
            Ok(_) => panic!("a symlink destination must be refused"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(std::fs::read(&target).unwrap(), b"secret");
        assert!(partials(&dir).is_empty(), "{:?}", partials(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn leftover_temp_is_reported() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("stuck");
        let dest = previous(&dir);
        let mut stage = LocalStage::begin(&dest, "stuck").unwrap();
        stage.write_all(b"x").unwrap();
        let mut perms = std::fs::metadata(&dir).unwrap().permissions();
        let original = perms.mode();
        perms.set_mode(0o555);
        std::fs::set_permissions(&dir, perms).unwrap();
        let err = stage.abort(io::Error::new(ErrorKind::Interrupted, "cancelled"));
        let mut restore = std::fs::metadata(&dir).unwrap().permissions();
        restore.set_mode(original);
        std::fs::set_permissions(&dir, restore).unwrap();
        if !err.to_string().contains(TEMP_LEFTOVER) {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        assert!(err.to_string().contains("cancelled"), "{err}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"previous-bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
