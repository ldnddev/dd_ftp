use std::path::Path;

use dd_ftp_app::{plan_new_file, reduce, Action, AppState, CreateTarget, NewFilePlan};
use dd_ftp_core::{new_file_exists, FileEntry, RemoteSession};

use crate::paths::safe_local_child;
use crate::paths::safe_remote_child;
use crate::session::{io_busy, FsKind, PendingDelete, Runtime, SessionHandle};

pub(crate) fn chmod(app: &mut AppState, runtime: &mut Runtime, path: &str, mode: u32) {
    if io_busy(runtime) {
        return;
    }
    if !app.connected {
        reduce(app, Action::SetStatus("Not connected".to_string()));
        return;
    }
    let path = path.to_string();
    runtime.begin_fs(app, FsKind::Chmod, true, format!("chmod {:o} {path}", mode));
    runtime.spawn_remote_fs(FsKind::Chmod, move |handle| async move {
        let mut handle = handle;
        let result = match &mut handle {
            Some(SessionHandle::Sftp(s)) => s.set_permissions(&path, mode).await,
            Some(SessionHandle::Ftp(f)) => f.set_permissions(&path, mode).await,
            None => Err(anyhow::anyhow!("not connected")),
        };
        (handle, result)
    });
}

pub(crate) fn create_file(app: &mut AppState, runtime: &mut Runtime, name: &str) {
    start_new_file(app, runtime, name, false);
}

pub(crate) fn replace_new_file(app: &mut AppState, runtime: &mut Runtime, name: &str) {
    start_new_file(app, runtime, name, true);
}

fn start_new_file(app: &mut AppState, runtime: &mut Runtime, name: &str, replace: bool) {
    if io_busy(runtime) {
        return;
    }
    match app.focus {
        dd_ftp_app::FocusPane::Local => {
            let path = match safe_local_child(Path::new(&app.local_cwd), name) {
                Ok(p) => p,
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    return;
                }
            };
            if !replace {
                let present = local_name_present(&path, &app.local_entries, name);
                if !accept_new_file_plan(app, name, CreateTarget::Local, present) {
                    return;
                }
            }
            runtime.begin_fs(
                app,
                FsKind::CreateFile,
                false,
                format!("Created file: {name}"),
            );
            let file_name = name.to_string();
            runtime.spawn_local_fs(FsKind::CreateFile, move || {
                if replace {
                    dd_ftp_core::create_no_follow(&path)
                        .map(|_| ())
                        .map_err(Into::into)
                } else {
                    match dd_ftp_core::create_user_new(&path) {
                        Ok(_) => Ok(()),
                        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                            Err(anyhow::anyhow!("{}", new_file_exists(&file_name)))
                        }
                        Err(err) => Err(err.into()),
                    }
                }
            });
        }
        dd_ftp_app::FocusPane::Remote => {
            if !app.connected {
                reduce(app, Action::SetStatus("Not connected".to_string()));
                return;
            }
            let path = match safe_remote_child(&app.remote_cwd, name) {
                Ok(p) => p,
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    return;
                }
            };
            let target = match runtime.handle {
                Some(SessionHandle::Ftp(_)) => CreateTarget::Ftp,
                Some(SessionHandle::Sftp(_)) => CreateTarget::Sftp,
                None => {
                    reduce(app, Action::SetStatus("Not connected".to_string()));
                    return;
                }
            };
            if !replace {
                let present = remote_name_present(&app.remote_entries, name);
                if !accept_new_file_plan(app, name, target, present) {
                    return;
                }
            }
            runtime.begin_fs(
                app,
                FsKind::CreateFile,
                true,
                format!("Created file: {name}"),
            );
            runtime.spawn_remote_fs(FsKind::CreateFile, move |handle| async move {
                let mut handle = handle;
                let result = match &mut handle {
                    Some(SessionHandle::Ftp(f)) => {
                        if replace {
                            f.create_empty_file(&path).await
                        } else {
                            f.create_empty_file_if_absent(&path).await
                        }
                    }
                    Some(SessionHandle::Sftp(s)) => {
                        if replace {
                            s.create_empty_file(&path).await
                        } else {
                            s.create_empty_exclusive(&path).await
                        }
                    }
                    None => Err(anyhow::anyhow!("not connected")),
                };
                (handle, result)
            });
        }
        _ => {}
    }
}

fn accept_new_file_plan(
    app: &mut AppState,
    name: &str,
    target: CreateTarget,
    present: Option<bool>,
) -> bool {
    match plan_new_file(target, present) {
        NewFilePlan::Exclusive | NewFilePlan::StorEmpty => true,
        NewFilePlan::Collision => {
            crate::session::show_create_collision(app, name);
            false
        }
        NewFilePlan::Unproven => {
            reduce(
                app,
                Action::SetStatus(format!(
                    "Couldn't prove {name} is free, so nothing was written."
                )),
            );
            false
        }
    }
}

fn local_name_present(path: &Path, entries: &[FileEntry], name: &str) -> Option<bool> {
    if entries.iter().any(|entry| entry.name == name) {
        return Some(true);
    }
    match std::fs::symlink_metadata(path) {
        Ok(_) => Some(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

fn remote_name_present(entries: &[FileEntry], name: &str) -> Option<bool> {
    Some(entries.iter().any(|entry| entry.name == name))
}

pub(crate) fn create_folder(app: &mut AppState, runtime: &mut Runtime, name: &str) {
    if io_busy(runtime) {
        return;
    }
    match app.focus {
        dd_ftp_app::FocusPane::Local => {
            let path = match safe_local_child(Path::new(&app.local_cwd), name) {
                Ok(p) => p,
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    return;
                }
            };
            runtime.begin_fs(
                app,
                FsKind::CreateFolder,
                false,
                format!("Created folder: {name}"),
            );
            runtime.spawn_local_fs(FsKind::CreateFolder, move || {
                std::fs::create_dir(&path).map_err(Into::into)
            });
        }
        dd_ftp_app::FocusPane::Remote => {
            if !app.connected {
                reduce(app, Action::SetStatus("Not connected".to_string()));
                return;
            }
            let path = match safe_remote_child(&app.remote_cwd, name) {
                Ok(p) => p,
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    return;
                }
            };
            runtime.begin_fs(
                app,
                FsKind::CreateFolder,
                true,
                format!("Created folder: {name}"),
            );
            runtime.spawn_remote_fs(FsKind::CreateFolder, move |handle| async move {
                let mut handle = handle;
                let result = match &mut handle {
                    Some(SessionHandle::Ftp(f)) => f.create_dir(&path).await,
                    Some(SessionHandle::Sftp(s)) => s.create_dir(&path).await,
                    None => Err(anyhow::anyhow!("not connected")),
                };
                (handle, result)
            });
        }
        _ => {}
    }
}

pub(crate) fn rename_item(
    app: &mut AppState,
    runtime: &mut Runtime,
    _target: &str,
    new_name: &str,
) {
    if io_busy(runtime) {
        return;
    }
    match app.focus {
        dd_ftp_app::FocusPane::Local => {
            let old_name = match app.selected_local_entry() {
                Some(e) => e.name.clone(),
                None => {
                    reduce(app, Action::SetStatus("No item selected".to_string()));
                    return;
                }
            };
            let from = match safe_local_child(Path::new(&app.local_cwd), &old_name) {
                Ok(p) => p,
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    return;
                }
            };
            let new_path = match safe_local_child(Path::new(&app.local_cwd), new_name) {
                Ok(p) => p,
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    return;
                }
            };
            runtime.begin_fs(
                app,
                FsKind::Rename,
                false,
                format!("Renamed to: {new_name}"),
            );
            runtime.spawn_local_fs(FsKind::Rename, move || {
                std::fs::rename(&from, &new_path).map_err(Into::into)
            });
        }
        dd_ftp_app::FocusPane::Remote => {
            if !app.connected {
                reduce(app, Action::SetStatus("Not connected".to_string()));
                return;
            }
            let old_name = match app.selected_remote_entry() {
                Some(e) => e.name.clone(),
                None => {
                    reduce(app, Action::SetStatus("No item selected".to_string()));
                    return;
                }
            };
            let from = match safe_remote_child(&app.remote_cwd, &old_name) {
                Ok(p) => p,
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    return;
                }
            };
            let to = match safe_remote_child(&app.remote_cwd, new_name) {
                Ok(p) => p,
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    return;
                }
            };
            runtime.begin_fs(app, FsKind::Rename, true, format!("Renamed to: {new_name}"));
            runtime.spawn_remote_fs(FsKind::Rename, move |handle| async move {
                let mut handle = handle;
                let result = match &mut handle {
                    Some(SessionHandle::Ftp(f)) => f.rename(&from, &to).await,
                    Some(SessionHandle::Sftp(s)) => s.rename(&from, &to).await,
                    None => Err(anyhow::anyhow!("not connected")),
                };
                (handle, result)
            });
        }
        _ => {}
    }
}

pub(crate) fn queue_deletes_for_pane(app: &mut AppState, runtime: &mut Runtime) -> usize {
    let remote = matches!(app.focus, dd_ftp_app::FocusPane::Remote);
    let cwd_local = app.local_cwd.clone();
    let cwd_remote = app.remote_cwd.clone();
    let entries: Vec<dd_ftp_core::FileEntry> = app
        .entries_for_action(app.focus)
        .into_iter()
        .cloned()
        .collect();
    runtime.pending_delete.clear();
    runtime.cleanup_jobs.clear();
    for entry in entries {
        if entry.name == "." || entry.name == ".." {
            continue;
        }
        let path = if remote {
            match safe_remote_child(&cwd_remote, &entry.name) {
                Ok(p) => p,
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    continue;
                }
            }
        } else {
            match safe_local_child(Path::new(&cwd_local), &entry.name) {
                Ok(p) => p.to_string_lossy().into_owned(),
                Err(_) => {
                    reduce(app, Action::ShowError("path escapes directory".to_string()));
                    continue;
                }
            }
        };
        runtime.pending_delete.push_back(PendingDelete {
            name: entry.name.clone(),
            path,
            is_dir: entry.is_dir(),
            remote,
        });
    }
    runtime.pending_delete.len()
}

pub(crate) fn delete_summary(runtime: &Runtime) -> String {
    let n = runtime.pending_delete.len();
    let dirs = runtime.pending_delete.iter().filter(|d| d.is_dir).count();
    let files = n.saturating_sub(dirs);
    match (n, files, dirs) {
        (0, _, _) => "nothing".to_string(),
        (1, _, _) => format!("'{}'", runtime.pending_delete[0].name),
        (_, _, 0) => format!("{n} files"),
        (_, 0, _) => format!("{n} folders"),
        _ => format!("{n} items ({files} files, {dirs} folders)"),
    }
}

pub(crate) fn start_next_delete(app: &mut AppState, runtime: &mut Runtime) {
    if io_busy(runtime) {
        return;
    }
    let Some(job) = runtime.pending_delete.front().cloned() else {
        return;
    };
    delete_pending(app, runtime, job);
}

pub(crate) fn delete_pending(app: &mut AppState, runtime: &mut Runtime, job: PendingDelete) {
    if io_busy(runtime) {
        return;
    }
    if job.remote {
        if !app.connected {
            reduce(app, Action::SetStatus("Not connected".to_string()));
            runtime.pending_delete.clear();
            runtime.cleanup_jobs.clear();
            return;
        }
        let path = job.path.clone();
        let is_dir = job.is_dir;
        runtime.begin_fs(app, FsKind::Delete, true, format!("Deleted: {path}"));
        runtime.spawn_remote_fs(FsKind::Delete, move |handle| async move {
            let mut handle = handle;
            let result = match &mut handle {
                Some(SessionHandle::Ftp(f)) => {
                    if is_dir {
                        f.remove_dir(&path).await
                    } else {
                        f.remove_file(&path).await
                    }
                }
                Some(SessionHandle::Sftp(s)) => {
                    if is_dir {
                        s.remove_dir(&path).await
                    } else {
                        s.remove_file(&path).await
                    }
                }
                None => Err(anyhow::anyhow!("not connected")),
            };
            (handle, result)
        });
    } else {
        let target_path = Path::new(&job.path).to_path_buf();
        let target_str = job.path.clone();
        let is_dir = job.is_dir;
        runtime.begin_fs(app, FsKind::Delete, false, format!("Deleted: {target_str}"));
        runtime.spawn_local_fs(FsKind::Delete, move || {
            if is_dir {
                std::fs::remove_dir(&target_path).map_err(Into::into)
            } else {
                std::fs::remove_file(&target_path).map_err(Into::into)
            }
        });
    }
}
