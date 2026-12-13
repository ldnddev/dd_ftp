use crate::{
    clamp_worker_concurrency, is_dot_or_dotdot, is_public_key_name, Action, AppState,
    ChoicePromptKind, FocusPane, PromptKind, QuickConnectField, SelectPolicy, SettingsField,
    TextField, TextPromptKind, Toast, WORKER_MAX_CONCURRENCY_LIMIT,
};
use dd_ftp_core::{reconnect_offer, retry_status, FileEntry, Protocol, COPIED_SOURCE_RETAINED};
use dd_ftp_transfer::{RetryPick, RetryPlan};

/// Footer status stays for live progress. Results the user can miss there
/// also become a toast. Focus changes and the startup theme line do not.
fn status_toast_level(msg: &str) -> Option<crate::ToastLevel> {
    let s = msg.to_ascii_lowercase();
    if s.is_empty()
        || s.starts_with("focus:")
        || s.starts_with("theme loaded")
        || s.starts_with("listing ")
        || s.starts_with("uploading")
        || s.starts_with("downloading")
        || s.starts_with("queue:")
        || s.starts_with("connecting")
        || s.starts_with("transfer active")
        || s.starts_with("bookmark:")
    {
        return None;
    }
    // Absence and rejection, including "no failed ...", before the fail check.
    if s.starts_with("no ")
        || s.contains("not connected")
        || s.contains("nothing")
        || s.contains("cannot")
        || s.contains("already")
        || s.contains("not found")
        || s.contains("not a ")
    {
        return Some(crate::ToastLevel::Warning);
    }
    if s.starts_with("requeued") || s.starts_with("cancel") {
        return Some(crate::ToastLevel::Info);
    }
    if s.contains("removed") || s.contains("dismissed") || s.contains("cleared") {
        return Some(crate::ToastLevel::Success);
    }
    if s.contains("fail") || s.contains("error") || s.contains("invalid") {
        return Some(crate::ToastLevel::Error);
    }
    if s.contains("saved")
        || s.contains("complete")
        || s.contains("deleted")
        || s.contains("updated")
        || s == "disconnected"
        || s.starts_with("loaded ")
    {
        return Some(crate::ToastLevel::Success);
    }
    if s.contains("connect") {
        return None;
    }
    Some(crate::ToastLevel::Info)
}

fn set_status(state: &mut AppState, msg: impl Into<String>) {
    let msg = msg.into();
    if let Some(level) = status_toast_level(&msg) {
        state.toast = Some(Toast::at(level, msg.clone()));
    }
    state.status = msg;
}

fn resolve_select(
    current: usize,
    visible: &[&FileEntry],
    previous_name: Option<&str>,
    policy: SelectPolicy,
) -> usize {
    let last = visible.len().saturating_sub(1);
    match policy {
        SelectPolicy::Reset => 0,
        SelectPolicy::Clamp => current.min(last),
        SelectPolicy::PreserveName => previous_name
            .and_then(|name| visible.iter().position(|e| e.name == name))
            .unwrap_or(current.min(last)),
    }
}

fn finish_retry(state: &mut AppState, plan: RetryPlan, keep_job: bool) {
    if plan.recheck.is_empty() && plan.refused.is_empty() {
        if !plan.cleanup.is_empty() {
            set_status(state, COPIED_SOURCE_RETAINED);
            return;
        }
        if !plan.cleanup_blocked.is_empty() {
            set_status(
                state,
                format!(
                    "{COPIED_SOURCE_RETAINED}. {}.",
                    reconnect_offer(&plan.cleanup_blocked)
                ),
            );
            return;
        }
        set_status(state, "No failed transfer to retry");
        return;
    }
    if !plan.recheck.is_empty() {
        state.worker_cancel_requested = false;
    }
    let keep = if keep_job {
        plan.recheck.last().map(|job| job.id)
    } else {
        None
    };
    let n = plan.recheck.len();
    let refused = plan.refused.clone();
    for job in plan.recheck {
        state.queue.enqueue(job);
    }
    if n == 0 {
        set_status(state, retry_status(0, &refused));
    } else if refused.is_empty() {
        set_status(
            state,
            format!(
                "Requeued {n} failed transfer(s). Pending: {}",
                state.queue.pending.len()
            ),
        );
    } else {
        set_status(
            state,
            format!("Requeued {n}. {}.", dd_ftp_core::reconnect_offer(&refused)),
        );
    }
    preserve_queue_selection(state, keep);
}

fn preserve_queue_selection(state: &mut AppState, keep: Option<uuid::Uuid>) {
    if let Some(id) = keep {
        if let Some(i) = state.visible_queue().iter().position(|j| j.id == id) {
            state.selected_queue = i;
            return;
        }
    }
    let last = state.visible_queue().len().saturating_sub(1);
    state.selected_queue = state.selected_queue.min(last);
}

fn close_key_picker(state: &mut AppState) {
    state.show_key_picker = false;
    state.key_picker_entries.clear();
    state.key_picker_selected = 0;
}

fn key_picker_index(visible: &[&FileEntry], prefer: Option<&str>, prefer_ssh: bool) -> usize {
    if let Some(name) = prefer {
        if let Some(i) = visible.iter().position(|e| e.name == name) {
            return i;
        }
    }
    if prefer_ssh {
        if let Some(i) = visible.iter().position(|e| e.name == ".ssh" && e.is_dir()) {
            return i;
        }
    }
    visible
        .iter()
        .position(|e| !is_dot_or_dotdot(&e.name))
        .unwrap_or(0)
}

fn mark_visible_range(state: &mut AppState, pane: FocusPane, from: usize, to: usize) {
    let (lo, hi) = if from <= to { (from, to) } else { (to, from) };
    let paths: Vec<String> = match pane {
        FocusPane::Local => state
            .visible_local()
            .into_iter()
            .enumerate()
            .filter(|(i, e)| *i >= lo && *i <= hi && !is_dot_or_dotdot(&e.name))
            .map(|(_, e)| e.path.clone())
            .collect(),
        FocusPane::Remote => state
            .visible_remote()
            .into_iter()
            .enumerate()
            .filter(|(i, e)| *i >= lo && *i <= hi && !is_dot_or_dotdot(&e.name))
            .map(|(_, e)| e.path.clone())
            .collect(),
        FocusPane::Queue => return,
    };
    let marks = match pane {
        FocusPane::Local => &mut state.marked_local,
        FocusPane::Remote => &mut state.marked_remote,
        FocusPane::Queue => return,
    };
    for path in paths {
        marks.insert(path);
    }
}

fn preserve_filter_selection(
    state: &mut AppState,
    local_name: Option<String>,
    remote_name: Option<String>,
) {
    let idx = {
        let visible = state.visible_local();
        resolve_select(
            state.selected_local,
            &visible,
            local_name.as_deref(),
            SelectPolicy::PreserveName,
        )
    };
    state.selected_local = idx;
    let idx = {
        let visible = state.visible_remote();
        resolve_select(
            state.selected_remote,
            &visible,
            remote_name.as_deref(),
            SelectPolicy::PreserveName,
        )
    };
    state.selected_remote = idx;
}

pub fn reduce(state: &mut AppState, action: Action) {
    match action {
        Action::Connect(info) => {
            set_status(state, format!("Connecting to {}...", info.host));
        }
        Action::Disconnect => {
            state.connected = false;
            set_status(state, "Disconnected");
        }
        Action::SetConnected(value) => {
            state.connected = value;
            set_status(state, if value { "Connected" } else { "Disconnected" });
        }
        Action::SetLocalEntries { entries, select } => {
            let previous_name = state
                .prefer_local_name
                .take()
                .or_else(|| state.selected_local_entry().map(|e| e.name.clone()));
            state.local_entries = entries;
            if select == SelectPolicy::Reset {
                state.marked_local.clear();
            } else {
                state
                    .marked_local
                    .retain(|p| state.local_entries.iter().any(|e| &e.path == p));
            }
            let idx = {
                let visible = state.visible_local();
                resolve_select(
                    state.selected_local,
                    &visible,
                    previous_name.as_deref(),
                    select,
                )
            };
            state.selected_local = idx;
        }
        Action::SetRemoteEntries { entries, select } => {
            let previous_name = state
                .prefer_remote_name
                .take()
                .or_else(|| state.selected_remote_entry().map(|e| e.name.clone()));
            state.remote_entries = entries;
            if select == SelectPolicy::Reset {
                state.marked_remote.clear();
            } else {
                state
                    .marked_remote
                    .retain(|p| state.remote_entries.iter().any(|e| &e.path == p));
            }
            let idx = {
                let visible = state.visible_remote();
                resolve_select(
                    state.selected_remote,
                    &visible,
                    previous_name.as_deref(),
                    select,
                )
            };
            state.selected_remote = idx;
        }
        Action::SetBookmarks(bookmarks) => {
            state.bookmarks = bookmarks;
            state.selected_bookmark = 0;
        }
        Action::SelectNextBookmark => {
            if !state.bookmarks.is_empty() {
                state.selected_bookmark = (state.selected_bookmark + 1) % state.bookmarks.len();
                let bm = &state.bookmarks[state.selected_bookmark];
                let label = format!("Bookmark: {} ({})", bm.name, bm.host);
                set_status(state, label);
            } else {
                set_status(state, "No bookmarks saved");
            }
        }
        Action::SelectPrevBookmark => {
            if !state.bookmarks.is_empty() {
                if state.selected_bookmark == 0 {
                    state.selected_bookmark = state.bookmarks.len().saturating_sub(1);
                } else {
                    state.selected_bookmark -= 1;
                }
                let bm = &state.bookmarks[state.selected_bookmark];
                let label = format!("Bookmark: {} ({})", bm.name, bm.host);
                set_status(state, label);
            } else {
                set_status(state, "No bookmarks saved");
            }
        }
        Action::ToggleQuickConnect => {
            state.show_quick_connect = !state.show_quick_connect;
            if state.show_quick_connect {
                state.show_bookmarks = false;
                state.quick_connect_field = QuickConnectField::Name;
                state.qc_hydrate();
            } else {
                close_key_picker(state);
            }
        }
        Action::ToggleBookmarks => {
            state.show_bookmarks = !state.show_bookmarks;
            if state.show_bookmarks {
                state.show_quick_connect = false;
                close_key_picker(state);
            }
        }
        Action::OpenKeyPicker {
            cwd,
            entries,
            prefer,
        } => {
            state.show_key_picker = true;
            state.key_picker_cwd = cwd;
            state.key_picker_entries = entries;
            let idx = {
                let visible = state.visible_key_picker();
                key_picker_index(&visible, prefer.as_deref(), true)
            };
            state.key_picker_selected = idx;
            state.quick_connect_field = QuickConnectField::PrivateKey;
            state.qc_hydrate();
        }
        Action::CloseKeyPicker => {
            close_key_picker(state);
        }
        Action::SetKeyPickerEntries {
            cwd,
            entries,
            select,
            prefer,
        } => {
            let previous_name = state.selected_key_picker_entry().map(|e| e.name.clone());
            state.key_picker_cwd = cwd;
            state.key_picker_entries = entries;
            let idx = {
                let visible = state.visible_key_picker();
                match select {
                    SelectPolicy::PreserveName => resolve_select(
                        state.key_picker_selected,
                        &visible,
                        previous_name.as_deref(),
                        SelectPolicy::PreserveName,
                    ),
                    SelectPolicy::Clamp => resolve_select(
                        state.key_picker_selected,
                        &visible,
                        None,
                        SelectPolicy::Clamp,
                    ),
                    SelectPolicy::Reset => key_picker_index(&visible, prefer.as_deref(), false),
                }
            };
            state.key_picker_selected = idx;
        }
        Action::KeyPickerSelectUp => {
            if state.key_picker_selected > 0 {
                state.key_picker_selected -= 1;
            }
        }
        Action::KeyPickerSelectDown => {
            let last = state.visible_key_picker().len().saturating_sub(1);
            if state.key_picker_selected < last {
                state.key_picker_selected += 1;
            }
        }
        Action::KeyPickerSelectIndex(index) => {
            let last = state.visible_key_picker().len().saturating_sub(1);
            state.key_picker_selected = index.min(last);
        }
        Action::KeyPickerConfirm => {
            let Some(entry) = state.selected_key_picker_entry().cloned() else {
                return;
            };
            if is_dot_or_dotdot(&entry.name) || entry.is_dir() {
                return;
            }
            let warn_pub = is_public_key_name(&entry.name);
            state.quick_connect.private_key = Some(entry.path);
            state.quick_connect_field = QuickConnectField::PrivateKey;
            state.qc_hydrate();
            close_key_picker(state);
            if warn_pub {
                state.toast = Some(Toast::warning(
                    "This looks like a public key; SSH needs the private key (no .pub)."
                        .to_string(),
                ));
            }
        }
        Action::QuickConnectNextField => {
            state.quick_connect_field = state.quick_connect_field.next();
            state.qc_hydrate();
        }
        Action::QuickConnectPrevField => {
            state.quick_connect_field = state.quick_connect_field.prev();
            state.qc_hydrate();
        }
        Action::QuickConnectInput(ch) => {
            if state.quick_connect_field != QuickConnectField::Port || ch.is_ascii_digit() {
                state.qc_field.insert_char(ch);
                state.qc_flush();
            }
        }
        Action::QuickConnectBackspace => {
            state.qc_field.backspace();
            state.qc_flush();
        }
        Action::QuickConnectSyncField => {
            state.qc_hydrate();
        }
        Action::QuickConnectBeginSelect(i) => {
            state.qc_field.begin_drag(i);
        }
        Action::QuickConnectExtendSelect(i) => {
            state.qc_field.extend_drag(i);
        }
        Action::QuickConnectMoveCursor { dir, shift } => {
            state.qc_field.move_cursor(dir, shift);
        }
        Action::QuickConnectSetProtocolNext => {
            state.quick_connect.protocol = match state.quick_connect.protocol {
                Protocol::Sftp => Protocol::Ftp,
                Protocol::Ftp => Protocol::Ftps,
                Protocol::Ftps => Protocol::Sftp,
            };
        }
        Action::QuickConnectSetProtocolPrev => {
            state.quick_connect.protocol = match state.quick_connect.protocol {
                Protocol::Sftp => Protocol::Ftps,
                Protocol::Ftp => Protocol::Sftp,
                Protocol::Ftps => Protocol::Ftp,
            };
        }
        Action::QuickConnectSetFromBookmark(info) => {
            state.quick_connect = info;
            state.quick_connect_field = QuickConnectField::Name;
            state.qc_hydrate();
            set_status(state, "Loaded bookmark into quick connect");
        }
        Action::QueueTransfer(job) => {
            let keep = state.selected_queue_job().map(|j| j.id);
            state.worker_cancel_requested = false;
            state.queue.enqueue(job);
            set_status(
                state,
                format!("Queue: {} pending", state.queue.pending.len()),
            );
            preserve_queue_selection(state, keep);
        }
        Action::StartNextTransfer => {
            let keep = state.selected_queue_job().map(|j| j.id);
            if let Some(job) = state.queue.start_next() {
                set_status(state, format!("Transfer active: {}", job.id));
            } else {
                set_status(state, "Queue is empty");
            }
            preserve_queue_selection(state, keep);
        }
        Action::MarkTransferCompleted(job) => {
            let keep = state.selected_queue_job().map(|j| j.id);
            state.queue.mark_completed(job);
            set_status(
                state,
                format!(
                    "Transfer complete. Pending: {} Active: {}",
                    state.queue.pending.len(),
                    state.queue.active.len()
                ),
            );
            preserve_queue_selection(state, keep);
        }
        Action::MarkTransferFailed(job) => {
            let keep = state.selected_queue_job().map(|j| j.id);
            state.queue.mark_failed(job);
            set_status(
                state,
                format!(
                    "Transfer failed. Pending: {} Active: {}",
                    state.queue.pending.len(),
                    state.queue.active.len()
                ),
            );
            preserve_queue_selection(state, keep);
        }
        Action::MarkTransferCancelled(job) => {
            let keep = state.selected_queue_job().map(|j| j.id);
            state.queue.mark_cancelled(job);
            set_status(
                state,
                format!(
                    "Transfer cancelled. Pending: {} Active: {}",
                    state.queue.pending.len(),
                    state.queue.active.len()
                ),
            );
            preserve_queue_selection(state, keep);
        }
        Action::RetryLastFailed => {
            let active = state.active_connection.clone();
            let plan = state.queue.plan_retry(RetryPick::Last, active.as_ref());
            finish_retry(state, plan, true);
        }
        Action::RetryFailed(id) => {
            let active = state.active_connection.clone();
            let plan = state.queue.plan_retry(RetryPick::One(id), active.as_ref());
            finish_retry(state, plan, true);
        }
        Action::RetryAllFailed => {
            let active = state.active_connection.clone();
            let plan = state.queue.plan_retry(RetryPick::All, active.as_ref());
            finish_retry(state, plan, false);
        }
        Action::RemoveQueueJob(id) => {
            if state.queue.remove_pending(id).is_some() {
                set_status(state, "Removed pending transfer");
                preserve_queue_selection(state, None);
            } else if state.queue.dismiss_failed(id).is_some() {
                set_status(state, "Dismissed failed transfer");
                preserve_queue_selection(state, None);
            }
        }
        Action::UpdateTransferProgress {
            job_id,
            transferred_bytes,
            size_bytes,
        } => {
            state
                .queue
                .update_active_progress(job_id, transferred_bytes, size_bytes);
        }
        Action::ClearPendingTransfers => {
            let keep = state.selected_queue_job().map(|j| j.id);
            let removed = state.queue.clear_pending();
            set_status(state, format!("Cleared {removed} pending transfer(s)"));
            preserve_queue_selection(state, keep);
        }
        Action::SetWorkerView {
            active_count,
            running,
            cancel_requested,
        } => {
            state.worker_active_count = active_count;
            state.worker_running = running;
            state.worker_cancel_requested = cancel_requested;
        }
        Action::SetStatus(msg) => {
            set_status(state, msg);
        }
        Action::SetBusy(value) => {
            state.busy = value;
        }
        Action::ShowError(msg) => {
            state.toast = Some(Toast::error(msg.clone()));
            state.status = format!("Error: {msg}");
        }
        Action::ClearError => {
            state.toast = None;
        }
        Action::SetFocus(pane) => {
            state.set_focus(pane);
        }
        Action::SelectIndex { pane, index } => match pane {
            FocusPane::Local => {
                let last = state.visible_local().len().saturating_sub(1);
                state.selected_local = index.min(last);
            }
            FocusPane::Remote => {
                let last = state.visible_remote().len().saturating_sub(1);
                state.selected_remote = index.min(last);
            }
            FocusPane::Queue => {
                let last = state.visible_queue().len().saturating_sub(1);
                state.selected_queue = index.min(last);
            }
        },
        Action::HelpScroll(delta) => {
            state.settings_follow = false;
            if delta < 0 {
                state.help_scroll = state
                    .help_scroll
                    .saturating_sub(delta.unsigned_abs() as usize);
            } else {
                state.help_scroll = state.help_scroll.saturating_add(delta as usize);
            }
        }
        Action::QueueScroll(delta) => {
            let last = state.visible_queue().len().saturating_sub(1);
            if delta < 0 {
                state.selected_queue = state
                    .selected_queue
                    .saturating_sub(delta.unsigned_abs() as usize);
            } else {
                state.selected_queue = state
                    .selected_queue
                    .saturating_add(delta as usize)
                    .min(last);
            }
        }
        Action::FocusNextPane => {
            let next = match state.focus {
                FocusPane::Local => FocusPane::Remote,
                FocusPane::Remote => FocusPane::Queue,
                FocusPane::Queue => FocusPane::Local,
            };
            state.set_focus(next);
        }
        Action::ToggleHelp => {
            if state.show_settings && state.settings_page == crate::SETTINGS_HELP {
                state.show_settings = false;
            } else {
                state.show_settings = true;
                state.settings_page = crate::SETTINGS_HELP;
                state.help_scroll = 0;
                state.settings_follow = true;
            }
        }
        Action::ToggleThemeDebug => {
            if state.show_settings && state.settings_page == crate::SETTINGS_THEMES {
                state.show_settings = false;
            } else {
                state.show_settings = true;
                state.settings_page = crate::SETTINGS_THEMES;
                state.help_scroll = 0;
                state.settings_follow = true;
            }
        }
        Action::ToggleSettings => {
            if state.show_settings && state.settings_page == crate::SETTINGS_SESSION {
                state.show_settings = false;
            } else {
                if !state.show_settings {
                    state.hydrate_settings_drafts();
                }
                state.show_settings = true;
                state.settings_page = crate::SETTINGS_SESSION;
                state.settings_field = SettingsField::Editor;
                state.help_scroll = 0;
                state.settings_follow = true;
            }
        }
        Action::SettingsNextField => {
            state.settings_field = state.settings_field.next();
            state.settings_follow = true;
        }
        Action::SettingsPrevField => {
            state.settings_field = state.settings_field.prev();
            state.settings_follow = true;
        }
        Action::SettingsSelectField(field) => {
            state.settings_field = field;
            state.settings_follow = true;
        }
        Action::SettingsCycleValue(dir) => match state.settings_field {
            SettingsField::Workers => {
                let n = state.settings_workers as i32;
                let next = if dir < 0 {
                    if n <= 1 {
                        WORKER_MAX_CONCURRENCY_LIMIT as i32
                    } else {
                        n - 1
                    }
                } else if n >= WORKER_MAX_CONCURRENCY_LIMIT as i32 {
                    1
                } else {
                    n + 1
                };
                state.settings_workers = clamp_worker_concurrency(next as usize);
            }
            SettingsField::HideDotfiles => {
                state.settings_hide_dotfiles = !state.settings_hide_dotfiles;
            }
            SettingsField::Overwrite => {
                state.settings_overwrite = if dir < 0 {
                    state.settings_overwrite.settings_prev()
                } else {
                    state.settings_overwrite.settings_next()
                };
            }
            SettingsField::AutoConnect => {
                state.settings_auto_connect = !state.settings_auto_connect;
            }
            SettingsField::Editor | SettingsField::LastLocalCwd => {}
        },
        Action::SettingsInput(ch) => {
            if let Some(tf) = state.settings_text_mut() {
                tf.insert_char(ch);
            }
        }
        Action::SettingsBackspace => {
            if let Some(tf) = state.settings_text_mut() {
                tf.backspace();
            }
        }
        Action::SettingsMoveCursor { dir, shift } => {
            if let Some(tf) = state.settings_text_mut() {
                tf.move_cursor(dir, shift);
            }
        }
        Action::SettingsBeginSelect(idx) => {
            if let Some(tf) = state.settings_text_mut() {
                tf.begin_drag(idx);
            }
        }
        Action::SettingsExtendSelect(idx) => {
            if let Some(tf) = state.settings_text_mut() {
                tf.extend_drag(idx);
            }
        }
        Action::ApplySettings {
            editor,
            worker_max_concurrency,
            hide_dotfiles,
            overwrite,
            auto_connect,
        } => {
            state.editor = editor;
            state.worker_max_concurrency = clamp_worker_concurrency(worker_max_concurrency);
            state.default_overwrite_policy = overwrite;
            state.auto_connect_default = auto_connect;
            if state.hide_dotfiles != hide_dotfiles {
                let local_name = state.selected_local_entry().map(|e| e.name.clone());
                let remote_name = state.selected_remote_entry().map(|e| e.name.clone());
                state.hide_dotfiles = hide_dotfiles;
                preserve_filter_selection(state, local_name, remote_name);
            }
        }
        Action::SetEditor(value) => {
            state.editor = value;
        }
        Action::SelectUp => match state.focus {
            FocusPane::Local => {
                if state.selected_local > 0 {
                    state.selected_local -= 1;
                }
            }
            FocusPane::Remote => {
                if state.selected_remote > 0 {
                    state.selected_remote -= 1;
                }
            }
            FocusPane::Queue => {
                if state.selected_queue > 0 {
                    state.selected_queue -= 1;
                }
            }
        },
        Action::SelectDown => match state.focus {
            FocusPane::Local => {
                if state.selected_local < state.visible_local().len().saturating_sub(1) {
                    state.selected_local += 1;
                }
            }
            FocusPane::Remote => {
                if state.selected_remote < state.visible_remote().len().saturating_sub(1) {
                    state.selected_remote += 1;
                }
            }
            FocusPane::Queue => {
                if state.selected_queue < state.visible_queue().len().saturating_sub(1) {
                    state.selected_queue += 1;
                }
            }
        },
        Action::ToggleFilter => {
            let local_name = state.selected_local_entry().map(|e| e.name.clone());
            let remote_name = state.selected_remote_entry().map(|e| e.name.clone());
            state.show_filter = !state.show_filter;
            if !state.show_filter {
                state.filter_pattern.clear();
            }
            preserve_filter_selection(state, local_name, remote_name);
        }
        Action::FilterInput(ch) => {
            let local_name = state.selected_local_entry().map(|e| e.name.clone());
            let remote_name = state.selected_remote_entry().map(|e| e.name.clone());
            state.filter_pattern.push(ch);
            preserve_filter_selection(state, local_name, remote_name);
        }
        Action::FilterBackspace => {
            let local_name = state.selected_local_entry().map(|e| e.name.clone());
            let remote_name = state.selected_remote_entry().map(|e| e.name.clone());
            state.filter_pattern.pop();
            preserve_filter_selection(state, local_name, remote_name);
        }
        Action::ClearFilter => {
            let local_name = state.selected_local_entry().map(|e| e.name.clone());
            let remote_name = state.selected_remote_entry().map(|e| e.name.clone());
            state.filter_pattern.clear();
            preserve_filter_selection(state, local_name, remote_name);
        }
        Action::CloseFilterKeep => {
            state.show_filter = false;
        }
        Action::MarkAllVisible => {
            let pane = state.filter_count_pane();
            let paths: Vec<String> = match pane {
                FocusPane::Local => state
                    .visible_local()
                    .into_iter()
                    .filter(|e| !is_dot_or_dotdot(&e.name))
                    .map(|e| e.path.clone())
                    .collect(),
                FocusPane::Remote => state
                    .visible_remote()
                    .into_iter()
                    .filter(|e| !is_dot_or_dotdot(&e.name))
                    .map(|e| e.path.clone())
                    .collect(),
                FocusPane::Queue => Vec::new(),
            };
            if paths.is_empty() {
                return;
            }
            let marks = match pane {
                FocusPane::Local => &mut state.marked_local,
                FocusPane::Remote => &mut state.marked_remote,
                FocusPane::Queue => return,
            };
            for path in paths {
                marks.insert(path);
            }
        }
        Action::ToggleCompare => {
            state.show_compare = !state.show_compare;
            if !state.show_compare {
                state.differences_only = false;
            }
        }
        Action::ToggleDifferences => {
            state.differences_only = !state.differences_only;
            if state.differences_only {
                state.show_compare = true;
            }
            let local_len = state.visible_local().len();
            if local_len == 0 {
                state.selected_local = 0;
            } else if state.selected_local >= local_len {
                state.selected_local = local_len - 1;
            }
            let remote_len = state.visible_remote().len();
            if remote_len == 0 {
                state.selected_remote = 0;
            } else if state.selected_remote >= remote_len {
                state.selected_remote = remote_len - 1;
            }
        }
        Action::ShowCreatePrompt => {
            state.show_prompt = true;
            state.prompt_kind = Some(PromptKind::Text(TextPromptKind::CreateFile));
            state.prompt_value = TextField::default();
            state.prompt_target = None;
        }
        Action::ShowRenamePrompt => {
            state.show_prompt = true;
            state.prompt_kind = Some(PromptKind::Text(TextPromptKind::Rename));
            state.prompt_value = TextField::default();
            // Target will be set based on current selection
            state.prompt_target = None;
        }
        Action::ShowChmodPrompt { mode } => {
            state.show_prompt = true;
            state.prompt_kind = Some(PromptKind::Text(TextPromptKind::Chmod));
            state.prompt_value = TextField::from_str(&mode);
            state.prompt_target = None;
        }
        Action::ToggleMark => {
            let info = match state.focus {
                FocusPane::Local => state
                    .selected_local_entry()
                    .map(|e| (e.path.clone(), is_dot_or_dotdot(&e.name))),
                FocusPane::Remote => state
                    .selected_remote_entry()
                    .map(|e| (e.path.clone(), is_dot_or_dotdot(&e.name))),
                FocusPane::Queue => None,
            };
            if let Some((path, skip)) = info {
                if !skip {
                    let (marks, anchor, selected) = match state.focus {
                        FocusPane::Local => (
                            &mut state.marked_local,
                            &mut state.mark_anchor_local,
                            state.selected_local,
                        ),
                        FocusPane::Remote => (
                            &mut state.marked_remote,
                            &mut state.mark_anchor_remote,
                            state.selected_remote,
                        ),
                        FocusPane::Queue => return,
                    };
                    if !marks.remove(&path) {
                        marks.insert(path);
                    }
                    *anchor = Some(selected);
                }
            }
        }
        Action::ExtendMark { dir } => {
            let pane = state.focus;
            if pane == FocusPane::Queue {
                return;
            }
            let (selected, visible_len) = match pane {
                FocusPane::Local => (state.selected_local, state.visible_local().len()),
                FocusPane::Remote => (state.selected_remote, state.visible_remote().len()),
                FocusPane::Queue => return,
            };
            if dir < 0 && selected == 0 {
                return;
            }
            if dir > 0 && selected >= visible_len.saturating_sub(1) {
                return;
            }
            match pane {
                FocusPane::Local => {
                    if state.mark_anchor_local.is_none() {
                        state.mark_anchor_local = Some(selected);
                    }
                    if dir < 0 {
                        state.selected_local = selected - 1;
                    } else {
                        state.selected_local = selected + 1;
                    }
                    let from = state.mark_anchor_local.unwrap_or(state.selected_local);
                    mark_visible_range(state, pane, from, state.selected_local);
                }
                FocusPane::Remote => {
                    if state.mark_anchor_remote.is_none() {
                        state.mark_anchor_remote = Some(selected);
                    }
                    if dir < 0 {
                        state.selected_remote = selected - 1;
                    } else {
                        state.selected_remote = selected + 1;
                    }
                    let from = state.mark_anchor_remote.unwrap_or(state.selected_remote);
                    mark_visible_range(state, pane, from, state.selected_remote);
                }
                FocusPane::Queue => {}
            }
        }
        Action::MarkRange { pane, from, to } => {
            match pane {
                FocusPane::Local => state.mark_anchor_local = Some(from),
                FocusPane::Remote => state.mark_anchor_remote = Some(from),
                FocusPane::Queue => {}
            }
            mark_visible_range(state, pane, from, to);
        }
        Action::ClearMarks { pane } => match pane {
            FocusPane::Local => {
                state.marked_local.clear();
                state.mark_anchor_local = None;
            }
            FocusPane::Remote => {
                state.marked_remote.clear();
                state.mark_anchor_remote = None;
            }
            FocusPane::Queue => {}
        },
        Action::CycleSort => {
            let local_name = state.selected_local_entry().map(|e| e.name.clone());
            let remote_name = state.selected_remote_entry().map(|e| e.name.clone());
            state.sort_key = state.sort_key.next();
            preserve_filter_selection(state, local_name, remote_name);
        }
        Action::ToggleSortDir => {
            let local_name = state.selected_local_entry().map(|e| e.name.clone());
            let remote_name = state.selected_remote_entry().map(|e| e.name.clone());
            state.sort_asc = !state.sort_asc;
            preserve_filter_selection(state, local_name, remote_name);
        }
        Action::ToggleHideDotfiles => {
            let local_name = state.selected_local_entry().map(|e| e.name.clone());
            let remote_name = state.selected_remote_entry().map(|e| e.name.clone());
            state.hide_dotfiles = !state.hide_dotfiles;
            preserve_filter_selection(state, local_name, remote_name);
        }
        Action::ShowDeletePrompt => {
            state.show_prompt = true;
            state.prompt_kind = Some(PromptKind::Choice(ChoicePromptKind::ConfirmDelete));
            state.prompt_target = None;
        }
        Action::ShowChoicePrompt(kind) => {
            state.show_prompt = true;
            state.prompt_kind = Some(PromptKind::Choice(kind));
        }
        Action::SetOverwritePolicy(policy) => {
            if let Some(ow) = state.overwrite.as_mut() {
                ow.apply_all = policy;
            }
        }
        Action::PromptInput(ch) => {
            state.prompt_value.insert_char(ch);
        }
        Action::PromptBackspace => {
            state.prompt_value.backspace();
        }
        Action::ConfirmPrompt => {
            state.show_prompt = false;
            state.prompt_kind = None;
            state.prompt_value = TextField::default();
            state.prompt_target = None;
            state.host_key = None;
            state.overwrite = None;
        }
        Action::CancelPrompt => {
            state.show_prompt = false;
            state.prompt_kind = None;
            state.prompt_value = TextField::default();
            state.prompt_target = None;
            state.host_key = None;
            state.overwrite = None;
        }
        Action::CreateFile(_)
        | Action::CreateFolder(_)
        | Action::RenameItem(_, _)
        | Action::DeleteItem(_) => {
            // These are handled by the main loop, not the reducer
        }
    }
}

#[cfg(test)]
mod qc_tests {
    use super::*;
    use crate::{AppState, QuickConnectField};

    #[test]
    fn qc_field_change_hydrates_text_field() {
        let mut s = AppState::default();
        s.quick_connect.host = "example.com".into();
        s.quick_connect_field = QuickConnectField::Host;
        reduce(&mut s, Action::QuickConnectSyncField); // hydrate active field
        assert_eq!(s.qc_field.value, "example.com");
        assert_eq!(s.qc_field.cursor, 11);
    }

    #[test]
    fn qc_backspace_with_selection_clears_field() {
        let mut s = AppState::default();
        s.quick_connect.host = "abc".into();
        s.quick_connect_field = QuickConnectField::Host;
        reduce(&mut s, Action::QuickConnectSyncField);
        s.qc_field.anchor = Some(0);
        s.qc_field.cursor = 3; // whole value selected
        reduce(&mut s, Action::QuickConnectBackspace);
        assert_eq!(s.quick_connect.host, "");
    }
}

#[cfg(test)]
mod prompt_tests {
    use super::*;
    use crate::{AppState, OverwritePolicy};

    #[test]
    fn prompt_input_inserts_at_cursor() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ShowCreatePrompt);
        reduce(&mut s, Action::PromptInput('a'));
        reduce(&mut s, Action::PromptInput('b'));
        assert_eq!(s.prompt_value.value, "ab");
        assert_eq!(s.prompt_value.cursor, 2);
    }

    #[test]
    fn confirm_quit_is_choice_and_does_not_touch_prompt_value() {
        let mut s = AppState {
            prompt_value: TextField::from_str("keep-me"),
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::ShowChoicePrompt(ChoicePromptKind::ConfirmQuit),
        );
        assert!(s.show_prompt);
        assert_eq!(
            s.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::ConfirmQuit))
        );
        assert_eq!(s.prompt_value.value, "keep-me");
        reduce(&mut s, Action::CancelPrompt);
        assert!(!s.show_prompt);
        assert_eq!(s.prompt_kind, None);
    }

    #[test]
    fn confirm_delete_is_choice_and_does_not_touch_prompt_value() {
        let mut s = AppState {
            prompt_value: TextField::from_str("keep-me"),
            ..Default::default()
        };
        reduce(&mut s, Action::ShowDeletePrompt);
        assert!(s.show_prompt);
        assert_eq!(
            s.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::ConfirmDelete))
        );
        assert_eq!(s.prompt_value.value, "keep-me");
        reduce(&mut s, Action::CancelPrompt);
        assert!(!s.show_prompt);
        assert_eq!(s.prompt_kind, None);
    }

    #[test]
    fn confirm_bookmark_delete_is_choice_and_does_not_touch_prompt_value() {
        let mut s = AppState {
            prompt_value: TextField::from_str("keep-me"),
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::ShowChoicePrompt(ChoicePromptKind::ConfirmBookmarkDelete),
        );
        assert!(s.show_prompt);
        assert_eq!(
            s.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::ConfirmBookmarkDelete))
        );
        assert_eq!(s.prompt_value.value, "keep-me");
        reduce(&mut s, Action::CancelPrompt);
        assert!(!s.show_prompt);
        assert_eq!(s.prompt_kind, None);
    }

    #[test]
    fn host_key_is_choice_and_does_not_touch_prompt_value() {
        let mut s = AppState {
            prompt_value: TextField::from_str("keep-me"),
            host_key: Some(crate::HostKeyView {
                host: "example.com".into(),
                port: 22,
                fingerprint: "abcd".into(),
                changed: false,
            }),
            ..Default::default()
        };
        reduce(&mut s, Action::ShowChoicePrompt(ChoicePromptKind::HostKey));
        assert!(s.show_prompt);
        assert_eq!(
            s.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::HostKey))
        );
        assert_eq!(s.prompt_value.value, "keep-me");
        reduce(&mut s, Action::CancelPrompt);
        assert!(!s.show_prompt);
        assert_eq!(s.prompt_kind, None);
        assert!(s.host_key.is_none());
    }

    fn pending(name: &str) -> crate::PendingFile {
        let mut file = crate::PendingFile::new(
            format!("/tmp/{name}"),
            format!("/pub/{name}"),
            dd_ftp_core::TransferDirection::Upload,
        );
        file.size_bytes = Some(1);
        file
    }

    #[test]
    fn overwrite_default_policy_is_skip() {
        let mut s = AppState {
            prompt_value: TextField::from_str("keep-me"),
            overwrite: Some(crate::OverwritePrompt {
                current: pending("a.txt"),
                remaining: vec![pending("b.txt")],
                apply_all: OverwritePolicy::Ask,
            }),
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::ShowChoicePrompt(ChoicePromptKind::Overwrite),
        );
        assert!(s.show_prompt);
        assert_eq!(
            s.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::Overwrite))
        );
        assert_eq!(s.prompt_value.value, "keep-me");
        assert_eq!(
            s.overwrite.as_ref().map(|o| o.apply_all),
            Some(OverwritePolicy::Ask)
        );
    }

    #[test]
    fn overwrite_all_applies_to_remaining() {
        let mut s = AppState {
            overwrite: Some(crate::OverwritePrompt {
                current: pending("a.txt"),
                remaining: vec![pending("b.txt"), pending("c.txt")],
                apply_all: OverwritePolicy::Ask,
            }),
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::ShowChoicePrompt(ChoicePromptKind::Overwrite),
        );
        reduce(
            &mut s,
            Action::SetOverwritePolicy(OverwritePolicy::OverwriteAll),
        );
        let ow = s.overwrite.as_ref().expect("overwrite snapshot");
        assert_eq!(ow.apply_all, OverwritePolicy::OverwriteAll);
        assert_eq!(ow.remaining.len(), 2);
        assert_eq!(ow.remaining[0].remote_path, "/pub/b.txt");
        assert_eq!(ow.remaining[1].remote_path, "/pub/c.txt");
    }

    #[test]
    fn overwrite_esc_leaves_already_queued_jobs() {
        use dd_ftp_core::{TransferDirection, TransferJob};
        let mut s = AppState::default();
        reduce(
            &mut s,
            Action::QueueTransfer(TransferJob::new(
                "/tmp/kept",
                "/pub/kept",
                TransferDirection::Upload,
            )),
        );
        assert_eq!(s.queue.pending.len(), 1);
        s.overwrite = Some(crate::OverwritePrompt {
            current: pending("conflict.txt"),
            remaining: vec![pending("later.txt")],
            apply_all: OverwritePolicy::Ask,
        });
        reduce(
            &mut s,
            Action::ShowChoicePrompt(ChoicePromptKind::Overwrite),
        );
        reduce(&mut s, Action::CancelPrompt);
        assert!(!s.show_prompt);
        assert_eq!(s.prompt_kind, None);
        assert!(s.overwrite.is_none());
        assert_eq!(s.queue.pending.len(), 1);
        assert_eq!(s.queue.pending[0].remote_path, "/pub/kept");
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::*;
    use crate::AppState;

    #[test]
    fn toggle_help_twice_closes() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ToggleHelp);
        assert!(s.show_settings);
        assert_eq!(s.settings_page, crate::SETTINGS_HELP);
        reduce(&mut s, Action::ToggleHelp);
        assert!(!s.show_settings);
    }

    #[test]
    fn toggle_theme_debug_twice_closes() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ToggleThemeDebug);
        assert!(s.show_settings);
        assert_eq!(s.settings_page, crate::SETTINGS_THEMES);
        reduce(&mut s, Action::ToggleThemeDebug);
        assert!(!s.show_settings);
    }

    #[test]
    fn toggle_settings_hydrates_editor_and_closes_other_overlays() {
        let mut s = AppState {
            editor: "hx".into(),
            ..Default::default()
        };
        reduce(&mut s, Action::ToggleSettings);
        assert!(s.show_settings);
        assert_eq!(s.settings_page, crate::SETTINGS_SESSION);
        assert_eq!(s.settings_field, SettingsField::Editor);
        assert_eq!(s.settings_editor.value, "hx");
        reduce(&mut s, Action::SettingsInput('x'));
        assert_eq!(s.settings_editor.value, "hxx");
        reduce(&mut s, Action::SetEditor("nvim".into()));
        assert_eq!(s.editor, "nvim");
        reduce(&mut s, Action::ToggleSettings);
        assert!(!s.show_settings);
    }

    #[test]
    fn toggle_settings_hydrates_all_drafts() {
        let mut s = AppState {
            editor: "nvim".into(),
            worker_max_concurrency: 4,
            hide_dotfiles: true,
            default_overwrite_policy: crate::OverwritePolicy::SkipAll,
            auto_connect_default: true,
            local_cwd: "/tmp/ftp".into(),
            ..Default::default()
        };
        reduce(&mut s, Action::ToggleSettings);
        assert_eq!(s.settings_field, SettingsField::Editor);
        assert_eq!(s.settings_editor.value, "nvim");
        assert_eq!(s.settings_workers, 4);
        assert!(s.settings_hide_dotfiles);
        assert_eq!(s.settings_overwrite, crate::OverwritePolicy::SkipAll);
        assert!(s.settings_auto_connect);
        assert_eq!(s.settings_last_local.value, "/tmp/ftp");
    }

    #[test]
    fn settings_tab_cycles_and_wraps() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ToggleSettings);
        assert_eq!(s.settings_field, SettingsField::Editor);
        reduce(&mut s, Action::SettingsNextField);
        assert_eq!(s.settings_field, SettingsField::Workers);
        reduce(&mut s, Action::SettingsPrevField);
        assert_eq!(s.settings_field, SettingsField::Editor);
        reduce(&mut s, Action::SettingsPrevField);
        assert_eq!(s.settings_field, SettingsField::LastLocalCwd);
        reduce(&mut s, Action::SettingsNextField);
        assert_eq!(s.settings_field, SettingsField::Editor);
    }

    #[test]
    fn settings_cycle_workers_wraps_and_input_targets_active_text() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ToggleSettings);
        reduce(&mut s, Action::SettingsSelectField(SettingsField::Workers));
        assert_eq!(s.settings_workers, 2);
        reduce(&mut s, Action::SettingsCycleValue(1));
        assert_eq!(s.settings_workers, 3);
        s.settings_workers = WORKER_MAX_CONCURRENCY_LIMIT;
        reduce(&mut s, Action::SettingsCycleValue(1));
        assert_eq!(s.settings_workers, 1);
        reduce(&mut s, Action::SettingsCycleValue(-1));
        assert_eq!(s.settings_workers, WORKER_MAX_CONCURRENCY_LIMIT);

        reduce(
            &mut s,
            Action::SettingsSelectField(SettingsField::LastLocalCwd),
        );
        s.settings_last_local = crate::TextField::from_str("/tmp");
        reduce(&mut s, Action::SettingsInput('x'));
        assert_eq!(s.settings_last_local.value, "/tmpx");
        assert_eq!(s.settings_editor.value, "");
    }

    #[test]
    fn apply_settings_updates_live_fields() {
        let mut s = AppState::default();
        reduce(
            &mut s,
            Action::ApplySettings {
                editor: "hx".into(),
                worker_max_concurrency: 99,
                hide_dotfiles: true,
                overwrite: crate::OverwritePolicy::OverwriteAll,
                auto_connect: true,
            },
        );
        assert_eq!(s.editor, "hx");
        assert_eq!(s.worker_max_concurrency, WORKER_MAX_CONCURRENCY_LIMIT);
        assert!(s.hide_dotfiles);
        assert_eq!(
            s.default_overwrite_policy,
            crate::OverwritePolicy::OverwriteAll
        );
        assert!(s.auto_connect_default);
    }

    #[test]
    fn toggle_help_switches_off_themes() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ToggleThemeDebug);
        assert!(s.show_settings);
        assert_eq!(s.settings_page, crate::SETTINGS_THEMES);
        reduce(&mut s, Action::ToggleHelp);
        assert!(s.show_settings);
        assert_eq!(s.settings_page, crate::SETTINGS_HELP);
    }

    #[test]
    fn toggle_compare_closes_compare() {
        let mut s = AppState {
            show_compare: true,
            differences_only: true,
            ..Default::default()
        };
        reduce(&mut s, Action::ToggleCompare);
        assert!(!s.show_compare);
        assert!(!s.differences_only);
    }

    #[test]
    fn differences_only_hides_metadata_matches_and_turns_compare_on() {
        use chrono::{TimeZone, Utc};
        use dd_ftp_core::{EntryKind, FileEntry};

        let when = Utc.timestamp_opt(10, 0).unwrap();
        let file = |name: &str| FileEntry {
            name: name.to_string(),
            path: format!("/{name}"),
            kind: EntryKind::File,
            size: 4,
            modified: Some(when),
            permissions: None,
        };
        let mut state = AppState {
            local_entries: vec![file("same.txt"), file("only.txt")],
            remote_entries: vec![file("same.txt")],
            selected_local: 1,
            ..Default::default()
        };
        reduce(&mut state, Action::ToggleDifferences);
        assert!(state.show_compare);
        assert!(state.differences_only);
        let names: Vec<_> = state
            .visible_local()
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["only.txt"]);
        assert_eq!(state.selected_local, 0);
        reduce(&mut state, Action::ToggleDifferences);
        assert!(state.show_compare);
        assert!(!state.differences_only);
        assert_eq!(state.visible_local().len(), 2);
    }

    #[test]
    fn toggle_theme_debug_switches_off_help() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ToggleHelp);
        reduce(&mut s, Action::ToggleThemeDebug);
        assert!(s.show_settings);
        assert_eq!(s.settings_page, crate::SETTINGS_THEMES);
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use crate::{AppState, SelectPolicy};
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

    #[test]
    fn select_down_does_not_walk_into_filtered_out_rows() {
        let mut s = AppState {
            local_entries: vec![fe("foo"), fe("skip"), fe("food")],
            filter_pattern: "foo".into(),
            selected_local: 0,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(&mut s, Action::SelectDown);
        assert_eq!(s.selected_local, 1);
        assert_eq!(s.selected_local_entry().unwrap().name, "food");
        reduce(&mut s, Action::SelectDown);
        assert_eq!(s.selected_local, 1);
        assert_eq!(s.selected_local_entry().unwrap().name, "food");
    }

    #[test]
    fn set_remote_entries_reset_selects_index_zero() {
        let mut s = AppState {
            remote_entries: vec![fe("old")],
            selected_remote: 0,
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::SetRemoteEntries {
                entries: vec![fe("a"), fe("b"), fe("c")],
                select: SelectPolicy::Reset,
            },
        );
        assert_eq!(s.selected_remote, 0);
        assert_eq!(s.selected_remote_entry().unwrap().name, "a");
    }

    #[test]
    fn set_remote_entries_preserve_name_keeps_row_when_refresh_prepends() {
        let mut s = AppState {
            remote_entries: vec![fe("keep"), fe("z")],
            selected_remote: 0,
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::SetRemoteEntries {
                entries: vec![fe("new"), fe("keep"), fe("z")],
                select: SelectPolicy::PreserveName,
            },
        );
        assert_eq!(s.selected_remote_entry().unwrap().name, "keep");
        assert_eq!(s.selected_remote, 0);
    }

    #[test]
    fn focus_next_pane_remembers_last_file_pane_across_queue() {
        let mut s = AppState::default();
        reduce(&mut s, Action::FocusNextPane);
        assert_eq!(s.focus, FocusPane::Remote);
        assert_eq!(s.last_file_pane, FocusPane::Remote);
        reduce(&mut s, Action::FocusNextPane);
        assert_eq!(s.focus, FocusPane::Queue);
        assert_eq!(s.last_file_pane, FocusPane::Remote);
        assert_eq!(s.filter_count_pane(), FocusPane::Remote);
        reduce(&mut s, Action::FocusNextPane);
        assert_eq!(s.focus, FocusPane::Local);
        assert_eq!(s.last_file_pane, FocusPane::Local);
    }

    #[test]
    fn set_local_entries_preserve_name_clamps_when_row_vanishes() {
        let mut s = AppState {
            local_entries: vec![fe("keep"), fe("gone")],
            selected_local: 1,
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::SetLocalEntries {
                entries: vec![fe("keep")],
                select: SelectPolicy::PreserveName,
            },
        );
        assert_eq!(s.selected_local, 0);
        assert_eq!(s.selected_local_entry().unwrap().name, "keep");
    }
}

#[cfg(test)]
mod worker_flag_tests {
    use super::*;
    use crate::AppState;
    use dd_ftp_core::{ConnectionInfo, Protocol, TransferDirection, TransferJob};

    fn site() -> ConnectionInfo {
        ConnectionInfo {
            name: "prod".into(),
            host: "a.example".into(),
            port: 22,
            protocol: Protocol::Sftp,
            username: "ada".into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/".into(),
        }
    }

    #[test]
    fn queue_transfer_clears_worker_cancel_requested() {
        let mut s = AppState {
            worker_cancel_requested: true,
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::QueueTransfer(TransferJob::new(
                "/tmp/a",
                "/pub/a",
                TransferDirection::Upload,
            )),
        );
        assert!(!s.worker_cancel_requested);
        assert_eq!(s.queue.pending.len(), 1);
    }

    #[test]
    fn retry_of_a_retained_source_does_not_requeue() {
        let info = site();
        let mut s = AppState {
            active_connection: Some(info.clone()),
            ..Default::default()
        };
        let mut fail = TransferJob::new("/tmp/move", "/pub/move", TransferDirection::Upload);
        fail.stamp_site(&info);
        fail.source_retained = true;
        fail.delete_source = true;
        fail.last_error = Some(dd_ftp_core::COPIED_SOURCE_RETAINED.into());
        s.queue.mark_failed(fail);
        reduce(&mut s, Action::RetryLastFailed);
        assert!(s.queue.pending.is_empty());
        assert!(s.queue.active.is_empty());
        assert_eq!(s.queue.failed.len(), 1);
        assert!(s.queue.failed[0].source_retained);
        assert!(
            s.status.contains(dd_ftp_core::COPIED_SOURCE_RETAINED),
            "{}",
            s.status
        );
        assert!(!s.status.contains("s3cret-value"));
    }

    #[test]
    fn retry_last_failed_clears_worker_cancel_requested() {
        let info = site();
        let mut s = AppState {
            worker_cancel_requested: true,
            active_connection: Some(info.clone()),
            ..Default::default()
        };
        let mut job = TransferJob::new("/tmp/a", "/pub/a", TransferDirection::Upload);
        job.stamp_site(&info);
        s.queue.mark_failed(job);
        reduce(&mut s, Action::RetryLastFailed);
        assert!(!s.worker_cancel_requested);
        assert_eq!(s.queue.pending.len(), 1);
        assert!(!s.status.contains("s3cret-value"));
    }

    #[test]
    fn set_connected_true_does_not_clear_worker_cancel_requested() {
        let mut s = AppState {
            worker_cancel_requested: true,
            ..Default::default()
        };
        reduce(&mut s, Action::SetConnected(true));
        assert!(s.connected);
        assert!(s.worker_cancel_requested);
    }

    #[test]
    fn set_worker_view_zeros_and_sets_cancel() {
        let mut s = AppState {
            worker_active_count: 2,
            worker_running: true,
            worker_cancel_requested: false,
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::SetWorkerView {
                active_count: 0,
                running: false,
                cancel_requested: true,
            },
        );
        assert_eq!(s.worker_active_count, 0);
        assert!(!s.worker_running);
        assert!(s.worker_cancel_requested);
    }
}

#[cfg(test)]
mod reduce_table_tests {
    use super::*;
    use crate::{AppState, SelectPolicy};
    use dd_ftp_core::{
        ConnectionInfo, EntryKind, FileEntry, Protocol, TransferDirection, TransferJob,
        TransferStatus,
    };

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

    fn job(local: &str, remote: &str) -> TransferJob {
        TransferJob::new(local, remote, TransferDirection::Upload)
    }

    fn site() -> ConnectionInfo {
        ConnectionInfo {
            name: "prod".into(),
            host: "a.example".into(),
            port: 22,
            protocol: Protocol::Sftp,
            username: "ada".into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/".into(),
        }
    }

    fn on_site(state: &mut AppState, mut job: TransferJob) -> TransferJob {
        let info = site();
        job.stamp_site(&info);
        state.active_connection = Some(info);
        job
    }

    #[test]
    fn set_local_entries_policies() {
        struct Case {
            name: &'static str,
            initial: &'static [&'static str],
            selected: usize,
            next: &'static [&'static str],
            policy: SelectPolicy,
            want_name: &'static str,
            want_idx: usize,
        }
        let cases = [
            Case {
                name: "preserve_name",
                initial: &["a", "keep", "z"],
                selected: 1,
                next: &["new", "keep", "z"],
                policy: SelectPolicy::PreserveName,
                want_name: "keep",
                want_idx: 0,
            },
            Case {
                name: "reset",
                initial: &["a", "b"],
                selected: 1,
                next: &["x", "y", "z"],
                policy: SelectPolicy::Reset,
                want_name: "x",
                want_idx: 0,
            },
            Case {
                name: "clamp",
                initial: &["a", "b", "c"],
                selected: 2,
                next: &["only"],
                policy: SelectPolicy::Clamp,
                want_name: "only",
                want_idx: 0,
            },
        ];
        for case in cases {
            let mut s = AppState {
                local_entries: case.initial.iter().map(|n| fe(n)).collect(),
                selected_local: case.selected,
                ..Default::default()
            };
            reduce(
                &mut s,
                Action::SetLocalEntries {
                    entries: case.next.iter().map(|n| fe(n)).collect(),
                    select: case.policy,
                },
            );
            assert_eq!(s.selected_local, case.want_idx, "{}", case.name);
            assert_eq!(
                s.selected_local_entry().unwrap().name,
                case.want_name,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn set_remote_entries_policies() {
        struct Case {
            name: &'static str,
            initial: &'static [&'static str],
            selected: usize,
            next: &'static [&'static str],
            policy: SelectPolicy,
            want_name: &'static str,
            want_idx: usize,
        }
        let cases = [
            Case {
                name: "preserve_name",
                initial: &["a", "keep", "z"],
                selected: 1,
                next: &["new", "keep", "z"],
                policy: SelectPolicy::PreserveName,
                want_name: "keep",
                want_idx: 0,
            },
            Case {
                name: "reset",
                initial: &["a", "b"],
                selected: 1,
                next: &["x", "y", "z"],
                policy: SelectPolicy::Reset,
                want_name: "x",
                want_idx: 0,
            },
            Case {
                name: "clamp",
                initial: &["a", "b", "c"],
                selected: 2,
                next: &["only"],
                policy: SelectPolicy::Clamp,
                want_name: "only",
                want_idx: 0,
            },
        ];
        for case in cases {
            let mut s = AppState {
                remote_entries: case.initial.iter().map(|n| fe(n)).collect(),
                selected_remote: case.selected,
                ..Default::default()
            };
            reduce(
                &mut s,
                Action::SetRemoteEntries {
                    entries: case.next.iter().map(|n| fe(n)).collect(),
                    select: case.policy,
                },
            );
            assert_eq!(s.selected_remote, case.want_idx, "{}", case.name);
            assert_eq!(
                s.selected_remote_entry().unwrap().name,
                case.want_name,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn select_up_down_at_bounds() {
        let mut s = AppState {
            local_entries: vec![fe("a"), fe("b"), fe("c")],
            selected_local: 0,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(&mut s, Action::SelectUp);
        assert_eq!(s.selected_local, 0);
        reduce(&mut s, Action::SelectDown);
        reduce(&mut s, Action::SelectDown);
        reduce(&mut s, Action::SelectDown);
        assert_eq!(s.selected_local, 2);
        reduce(&mut s, Action::SelectDown);
        assert_eq!(s.selected_local, 2);

        s.focus = FocusPane::Remote;
        s.remote_entries = vec![fe("r0"), fe("r1")];
        s.selected_remote = 0;
        reduce(&mut s, Action::SelectUp);
        assert_eq!(s.selected_remote, 0);
        reduce(&mut s, Action::SelectDown);
        reduce(&mut s, Action::SelectDown);
        assert_eq!(s.selected_remote, 1);
    }

    #[test]
    fn select_index_pages_and_clamps_to_last() {
        let mut s = AppState {
            local_entries: vec![fe("a"), fe("b"), fe("c"), fe("d"), fe("e")],
            selected_local: 0,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::SelectIndex {
                pane: FocusPane::Local,
                index: 3,
            },
        );
        assert_eq!(s.selected_local, 3);
        reduce(
            &mut s,
            Action::SelectIndex {
                pane: FocusPane::Local,
                index: usize::MAX,
            },
        );
        assert_eq!(s.selected_local, 4);
        reduce(
            &mut s,
            Action::SelectIndex {
                pane: FocusPane::Local,
                index: 0,
            },
        );
        assert_eq!(s.selected_local, 0);
    }

    #[test]
    fn toggle_filter_clears_pattern() {
        let mut s = AppState {
            filter_pattern: "foo".into(),
            show_filter: true,
            ..Default::default()
        };
        reduce(&mut s, Action::ToggleFilter);
        assert!(!s.show_filter);
        assert!(s.filter_pattern.is_empty());
    }

    #[test]
    fn close_filter_keep_leaves_pattern() {
        let mut s = AppState {
            filter_pattern: "foo".into(),
            show_filter: true,
            ..Default::default()
        };
        reduce(&mut s, Action::CloseFilterKeep);
        assert!(!s.show_filter);
        assert_eq!(s.filter_pattern, "foo");
    }

    #[test]
    fn queue_transfer_increments_pending_and_clears_cancel() {
        let mut s = AppState {
            worker_cancel_requested: true,
            ..Default::default()
        };
        reduce(&mut s, Action::QueueTransfer(job("/tmp/a", "/pub/a")));
        assert_eq!(s.queue.pending.len(), 1);
        assert!(!s.worker_cancel_requested);
    }

    #[test]
    fn set_connected_true_does_not_clear_cancel_flag() {
        let mut s = AppState {
            worker_cancel_requested: true,
            ..Default::default()
        };
        reduce(&mut s, Action::SetConnected(true));
        assert!(s.connected);
        assert!(s.worker_cancel_requested);
    }

    #[test]
    fn mark_transfer_completed_moves_active() {
        let mut s = AppState::default();
        let j = job("/tmp/a", "/pub/a");
        reduce(&mut s, Action::QueueTransfer(j.clone()));
        let started = s.queue.start_next().expect("started");
        assert_eq!(s.queue.active.len(), 1);
        reduce(&mut s, Action::MarkTransferCompleted(started));
        assert!(s.queue.active.is_empty());
        assert_eq!(s.queue.completed.len(), 1);
        assert_eq!(s.queue.completed[0].status, TransferStatus::Completed);
    }

    #[test]
    fn update_transfer_progress_writes_active_bytes() {
        let mut s = AppState::default();
        let j = job("/tmp/a", "/pub/a");
        reduce(&mut s, Action::QueueTransfer(j));
        let started = s.queue.start_next().expect("started");
        reduce(
            &mut s,
            Action::UpdateTransferProgress {
                job_id: started.id,
                transferred_bytes: 42,
                size_bytes: Some(100),
            },
        );
        assert_eq!(s.queue.active[0].transferred_bytes, 42);
        assert_eq!(s.queue.active[0].size_bytes, Some(100));
    }

    #[test]
    fn clear_pending_transfers_empties_pending() {
        let mut s = AppState::default();
        reduce(&mut s, Action::QueueTransfer(job("/tmp/a", "/pub/a")));
        reduce(&mut s, Action::QueueTransfer(job("/tmp/b", "/pub/b")));
        reduce(&mut s, Action::ClearPendingTransfers);
        assert!(s.queue.pending.is_empty());
    }

    #[test]
    fn queue_select_up_down_and_retry_all() {
        let mut s = AppState::default();
        s.set_focus(FocusPane::Queue);
        reduce(&mut s, Action::QueueTransfer(job("/tmp/a", "/pub/a")));
        reduce(&mut s, Action::QueueTransfer(job("/tmp/b", "/pub/b")));
        let fail = on_site(&mut s, job("/tmp/c", "/pub/c"));
        let fail_id = fail.id;
        s.queue.mark_failed(fail);
        assert_eq!(s.visible_queue().len(), 3);
        reduce(&mut s, Action::SelectDown);
        reduce(&mut s, Action::SelectDown);
        assert_eq!(s.selected_queue, 2);
        assert_eq!(s.selected_queue_job().map(|j| j.id), Some(fail_id));
        reduce(&mut s, Action::RetryAllFailed);
        assert!(s.queue.failed.is_empty());
        assert_eq!(s.queue.pending.len(), 3);
        reduce(
            &mut s,
            Action::SelectIndex {
                pane: FocusPane::Queue,
                index: 1,
            },
        );
        let drop_id = s.selected_queue_job().unwrap().id;
        reduce(&mut s, Action::RemoveQueueJob(drop_id));
        assert_eq!(s.queue.pending.len(), 2);
        assert!(s.selected_queue < s.visible_queue().len() || s.visible_queue().is_empty());
    }

    #[test]
    fn queue_scroll_moves_selection() {
        let mut s = AppState::default();
        reduce(&mut s, Action::QueueTransfer(job("/tmp/a", "/pub/a")));
        reduce(&mut s, Action::QueueTransfer(job("/tmp/b", "/pub/b")));
        reduce(&mut s, Action::QueueTransfer(job("/tmp/c", "/pub/c")));
        reduce(&mut s, Action::QueueScroll(2));
        assert_eq!(s.selected_queue, 2);
        reduce(&mut s, Action::QueueScroll(-1));
        assert_eq!(s.selected_queue, 1);
        reduce(&mut s, Action::QueueScroll(99));
        assert_eq!(s.selected_queue, 2);
    }

    #[test]
    fn retry_failed_moves_that_job_to_pending() {
        let mut s = AppState::default();
        let a = on_site(&mut s, job("/tmp/a", "/pub/a"));
        let b = on_site(&mut s, job("/tmp/b", "/pub/b"));
        let a_id = a.id;
        s.queue.mark_failed(a);
        s.queue.mark_failed(b);
        reduce(&mut s, Action::RetryFailed(a_id));
        assert_eq!(s.queue.pending.len(), 1);
        assert_eq!(s.queue.pending[0].id, a_id);
        assert_eq!(s.queue.failed.len(), 1);
        assert_eq!(s.selected_queue_job().map(|j| j.id), Some(a_id));
    }

    #[test]
    fn retry_on_a_different_site_stays_failed() {
        let mut s = AppState {
            worker_cancel_requested: true,
            ..Default::default()
        };
        let home = on_site(&mut s, job("/tmp/a", "/pub/a"));
        let mut away = job("/tmp/b", "/pub/b");
        away.stamp_site(&ConnectionInfo {
            name: String::new(),
            host: "b.example".into(),
            port: 21,
            protocol: Protocol::Ftp,
            username: "bea".into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/".into(),
        });
        s.active_connection = Some(ConnectionInfo {
            name: "backup".into(),
            host: "c.example".into(),
            port: 22,
            protocol: Protocol::Sftp,
            username: "cy".into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/".into(),
        });
        s.queue.mark_failed(home);
        s.queue.mark_failed(away);
        reduce(&mut s, Action::RetryAllFailed);
        assert!(s.worker_cancel_requested);
        assert!(s.queue.pending.is_empty());
        assert_eq!(s.queue.failed.len(), 2);
        assert!(s.status.contains("prod (1)"));
        assert!(s.status.contains("bea@b.example:21 (1)"));
        assert!(s.status.contains("Nothing was transferred"));
        assert!(!s.status.contains("s3cret-value"));
    }

    #[test]
    fn set_busy_toggles_working_flag() {
        let mut s = AppState::default();
        assert!(!s.busy);
        reduce(&mut s, Action::SetBusy(true));
        assert!(s.busy);
        reduce(&mut s, Action::SetBusy(false));
        assert!(!s.busy);
    }

    #[test]
    fn show_error_sets_toast_and_status() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ShowError("boom".into()));
        assert!(s.toast.is_some());
        assert!(s.status.contains("boom"));
    }

    #[test]
    fn status_messages_pick_toast_levels() {
        let cases = [
            (
                "Theme saved to /tmp/dd_ftp_theme.yml",
                Some(crate::ToastLevel::Success),
            ),
            ("Theme loaded: global", None),
            ("Not connected", Some(crate::ToastLevel::Warning)),
            ("Connected", None),
            (
                "No failed transfer to retry",
                Some(crate::ToastLevel::Warning),
            ),
            (
                "Save bookmark failed: denied",
                Some(crate::ToastLevel::Error),
            ),
            (
                "Requeued last failed transfer. Pending: 1",
                Some(crate::ToastLevel::Info),
            ),
            ("Listing /tmp", None),
            ("Focus: Local", None),
            (
                "Dismissed failed transfer",
                Some(crate::ToastLevel::Success),
            ),
        ];
        for (msg, want) in cases {
            let mut s = AppState::default();
            reduce(&mut s, Action::SetStatus(msg.into()));
            assert_eq!(s.toast.as_ref().map(|toast| toast.level), want, "{msg}");
        }
    }

    #[test]
    fn disconnect_toasts_success() {
        let mut s = AppState::default();
        reduce(&mut s, Action::Disconnect);
        assert_eq!(s.status, "Disconnected");
        assert_eq!(
            s.toast.as_ref().map(|toast| toast.level),
            Some(crate::ToastLevel::Success)
        );
    }

    #[test]
    fn set_focus_updates_focus_and_last_file_pane() {
        let mut s = AppState::default();
        reduce(&mut s, Action::SetFocus(FocusPane::Remote));
        assert_eq!(s.focus, FocusPane::Remote);
        assert_eq!(s.last_file_pane, FocusPane::Remote);
        reduce(&mut s, Action::SetFocus(FocusPane::Queue));
        assert_eq!(s.focus, FocusPane::Queue);
        assert_eq!(s.last_file_pane, FocusPane::Remote);
    }

    #[test]
    fn toggle_compare_flips() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ToggleCompare);
        assert!(s.show_compare);
        reduce(&mut s, Action::ToggleCompare);
        assert!(!s.show_compare);
    }

    #[test]
    fn set_worker_view_copies_counters() {
        let mut s = AppState::default();
        reduce(
            &mut s,
            Action::SetWorkerView {
                active_count: 2,
                running: true,
                cancel_requested: true,
            },
        );
        assert_eq!(s.worker_active_count, 2);
        assert!(s.worker_running);
        assert!(s.worker_cancel_requested);
    }
}

#[cfg(test)]
mod mark_sort_chmod_tests {
    use super::*;
    use crate::{is_dot_or_dotdot, parse_octal_mode, AppState, SelectPolicy, SortKey};
    use dd_ftp_core::{EntryKind, FileEntry};

    fn fe(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: format!("/{name}"),
            kind: EntryKind::File,
            size: 0,
            modified: None,
            permissions: None,
        }
    }

    fn dir(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: format!("/{name}"),
            kind: EntryKind::Directory,
            size: 0,
            modified: None,
            permissions: None,
        }
    }

    #[test]
    fn mark_all_visible_skips_dot_and_hidden() {
        let mut s = AppState {
            local_entries: vec![dir("."), dir(".."), fe("a"), fe("b"), fe(".secret")],
            hide_dotfiles: true,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(&mut s, Action::MarkAllVisible);
        assert!(s.marked_local.contains("/a"));
        assert!(s.marked_local.contains("/b"));
        assert!(!s.marked_local.contains("/."));
        assert!(!s.marked_local.contains("/.."));
        assert!(!s.marked_local.contains("/.secret"));
        assert_eq!(s.marked_local.len(), 2);

        s.filter_pattern = "a".into();
        s.marked_local.clear();
        reduce(&mut s, Action::MarkAllVisible);
        assert!(s.marked_local.contains("/a"));
        assert!(!s.marked_local.contains("/b"));
    }

    #[test]
    fn toggle_mark_adds_and_removes_path() {
        let mut s = AppState {
            local_entries: vec![fe("a"), fe("b")],
            selected_local: 0,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(&mut s, Action::ToggleMark);
        assert!(s.marked_local.contains("/a"));
        reduce(&mut s, Action::ToggleMark);
        assert!(!s.marked_local.contains("/a"));
        assert!(s.marked_local.is_empty());
    }

    #[test]
    fn extend_mark_covers_range_from_anchor() {
        let mut s = AppState {
            local_entries: vec![fe("a"), fe("b"), fe("c")],
            selected_local: 0,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(&mut s, Action::ExtendMark { dir: 1 });
        assert_eq!(s.selected_local, 1);
        assert!(s.marked_local.contains("/a"));
        assert!(s.marked_local.contains("/b"));
        reduce(&mut s, Action::ExtendMark { dir: 1 });
        assert_eq!(s.selected_local, 2);
        assert!(s.marked_local.contains("/c"));
        assert_eq!(s.marked_live_count(FocusPane::Local), 3);
    }

    #[test]
    fn set_entries_reset_clears_marks() {
        let mut s = AppState {
            local_entries: vec![fe("a")],
            selected_local: 0,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(&mut s, Action::ToggleMark);
        assert!(!s.marked_local.is_empty());
        reduce(
            &mut s,
            Action::SetLocalEntries {
                entries: vec![fe("a"), fe("b")],
                select: SelectPolicy::Reset,
            },
        );
        assert!(s.marked_local.is_empty());

        s.remote_entries = vec![fe("r")];
        s.selected_remote = 0;
        s.focus = FocusPane::Remote;
        reduce(&mut s, Action::ToggleMark);
        assert!(!s.marked_remote.is_empty());
        reduce(
            &mut s,
            Action::SetRemoteEntries {
                entries: vec![fe("r"), fe("s")],
                select: SelectPolicy::Reset,
            },
        );
        assert!(s.marked_remote.is_empty());
    }

    #[test]
    fn set_entries_preserve_name_keeps_marks() {
        let mut s = AppState {
            local_entries: vec![fe("a")],
            selected_local: 0,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(&mut s, Action::ToggleMark);
        reduce(
            &mut s,
            Action::SetLocalEntries {
                entries: vec![fe("a"), fe("b")],
                select: SelectPolicy::PreserveName,
            },
        );
        assert!(s.marked_local.contains("/a"));
    }

    #[test]
    fn set_entries_preserve_name_prunes_stale_marks() {
        let mut s = AppState {
            local_entries: vec![fe("a"), fe("b")],
            selected_local: 0,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(&mut s, Action::ToggleMark);
        s.selected_local = 1;
        reduce(&mut s, Action::ToggleMark);
        assert!(s.marked_local.contains("/a"));
        assert!(s.marked_local.contains("/b"));
        reduce(
            &mut s,
            Action::SetLocalEntries {
                entries: vec![fe("b"), fe("c")],
                select: SelectPolicy::PreserveName,
            },
        );
        assert!(!s.marked_local.contains("/a"));
        assert!(s.marked_local.contains("/b"));

        s.remote_entries = vec![fe("r")];
        s.selected_remote = 0;
        s.focus = FocusPane::Remote;
        reduce(&mut s, Action::ToggleMark);
        reduce(
            &mut s,
            Action::SetRemoteEntries {
                entries: vec![fe("other")],
                select: SelectPolicy::PreserveName,
            },
        );
        assert!(s.marked_remote.is_empty());
    }

    #[test]
    fn toggle_mark_does_not_mark_dot_or_dotdot() {
        let mut s = AppState {
            local_entries: vec![dir("."), dir(".."), fe("a")],
            selected_local: 0,
            focus: FocusPane::Local,
            ..Default::default()
        };
        reduce(&mut s, Action::ToggleMark);
        assert!(s.marked_local.is_empty());
        s.selected_local = 1;
        reduce(&mut s, Action::ToggleMark);
        assert!(s.marked_local.is_empty());
        s.selected_local = 2;
        reduce(&mut s, Action::ToggleMark);
        assert!(s.marked_local.contains("/a"));
        assert!(is_dot_or_dotdot("."));
        assert!(is_dot_or_dotdot(".."));
    }

    #[test]
    fn show_chmod_prompt_opens_with_selected_mode_string() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ShowChmodPrompt { mode: "755".into() });
        assert!(s.show_prompt);
        assert_eq!(s.prompt_kind, Some(PromptKind::Text(TextPromptKind::Chmod)));
        assert_eq!(s.prompt_value.value, "755");
    }

    #[test]
    fn octal_parse_table_and_mask() {
        assert_eq!(parse_octal_mode("755").unwrap(), 0o755);
        assert_eq!(parse_octal_mode("0755").unwrap(), 0o755);
        assert_eq!(parse_octal_mode("0o755").unwrap(), 0o755);
        assert!(parse_octal_mode("zzz").is_err());
        assert_eq!(parse_octal_mode("17777").unwrap(), 0o7777);
        assert_eq!(parse_octal_mode("77777").unwrap() & 0o7777, 0o7777);
    }

    #[test]
    fn cycle_sort_and_hide_dotfiles() {
        let mut s = AppState::default();
        assert_eq!(s.sort_key, SortKey::Name);
        assert!(s.sort_asc);
        reduce(&mut s, Action::CycleSort);
        assert_eq!(s.sort_key, SortKey::Size);
        reduce(&mut s, Action::CycleSort);
        assert_eq!(s.sort_key, SortKey::Date);
        reduce(&mut s, Action::CycleSort);
        assert_eq!(s.sort_key, SortKey::Name);
        reduce(&mut s, Action::ToggleSortDir);
        assert!(!s.sort_asc);
        reduce(&mut s, Action::ToggleHideDotfiles);
        assert!(s.hide_dotfiles);
    }
}

#[cfg(test)]
mod key_picker_tests {
    use super::*;
    use crate::{is_public_key_name, AppState, QuickConnectField, SelectPolicy};
    use dd_ftp_core::{EntryKind, FileEntry};

    fn file(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: format!("/home/u/{name}"),
            kind: EntryKind::File,
            size: 0,
            modified: None,
            permissions: None,
        }
    }

    fn dir(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: format!("/home/u/{name}"),
            kind: EntryKind::Directory,
            size: 0,
            modified: None,
            permissions: None,
        }
    }

    fn listing() -> Vec<FileEntry> {
        vec![
            dir("."),
            dir(".."),
            dir(".ssh"),
            file("id_ed25519"),
            file("id_ed25519.pub"),
            file(".bashrc"),
        ]
    }

    #[test]
    fn open_prefers_ssh_dir_when_no_name() {
        let mut s = AppState {
            show_quick_connect: true,
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: None,
            },
        );
        assert!(s.show_key_picker);
        assert_eq!(s.quick_connect_field, QuickConnectField::PrivateKey);
        assert_eq!(
            s.selected_key_picker_entry().map(|e| e.name.as_str()),
            Some(".ssh")
        );
    }

    #[test]
    fn open_prefers_existing_key_name() {
        let mut s = AppState::default();
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: Some("id_ed25519".into()),
            },
        );
        assert_eq!(
            s.selected_key_picker_entry().map(|e| e.name.as_str()),
            Some("id_ed25519")
        );
    }

    #[test]
    fn visible_picker_shows_dotfiles_even_when_hidden_in_panes() {
        let mut s = AppState {
            hide_dotfiles: true,
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: None,
            },
        );
        let names: Vec<_> = s
            .visible_key_picker()
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert!(names.contains(&".ssh"));
        assert!(names.contains(&".bashrc"));
    }

    #[test]
    fn confirm_file_sets_path_and_closes() {
        let mut s = AppState {
            show_quick_connect: true,
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: Some("id_ed25519".into()),
            },
        );
        reduce(&mut s, Action::KeyPickerConfirm);
        assert!(!s.show_key_picker);
        assert!(s.show_quick_connect);
        assert_eq!(
            s.quick_connect.private_key.as_deref(),
            Some("/home/u/id_ed25519")
        );
        assert_eq!(s.qc_field.value, "/home/u/id_ed25519");
        assert!(s.toast.is_none());
    }

    #[test]
    fn confirm_pub_sets_path_with_warning() {
        let mut s = AppState::default();
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: Some("id_ed25519.pub".into()),
            },
        );
        reduce(&mut s, Action::KeyPickerConfirm);
        assert_eq!(
            s.quick_connect.private_key.as_deref(),
            Some("/home/u/id_ed25519.pub")
        );
        assert!(s.toast.is_some());
        assert!(is_public_key_name("id_ed25519.pub"));
    }

    #[test]
    fn confirm_directory_is_noop() {
        let mut s = AppState::default();
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: Some(".ssh".into()),
            },
        );
        reduce(&mut s, Action::KeyPickerConfirm);
        assert!(s.show_key_picker);
        assert!(s.quick_connect.private_key.is_none());
    }

    #[test]
    fn confirm_dot_is_noop() {
        let mut s = AppState::default();
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: Some(".".into()),
            },
        );
        reduce(&mut s, Action::KeyPickerConfirm);
        assert!(s.show_key_picker);
        assert!(s.quick_connect.private_key.is_none());
    }

    #[test]
    fn close_picker_leaves_quick_connect_open() {
        let mut s = AppState {
            show_quick_connect: true,
            ..Default::default()
        };
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: None,
            },
        );
        reduce(&mut s, Action::CloseKeyPicker);
        assert!(!s.show_key_picker);
        assert!(s.show_quick_connect);
    }

    #[test]
    fn closing_quick_connect_closes_picker() {
        let mut s = AppState::default();
        reduce(&mut s, Action::ToggleQuickConnect);
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: None,
            },
        );
        assert!(s.show_key_picker);
        reduce(&mut s, Action::ToggleQuickConnect);
        assert!(!s.show_quick_connect);
        assert!(!s.show_key_picker);
    }

    #[test]
    fn select_up_down_clamp() {
        let mut s = AppState::default();
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: Some(".".into()),
            },
        );
        assert_eq!(s.key_picker_selected, 0);
        reduce(&mut s, Action::KeyPickerSelectUp);
        assert_eq!(s.key_picker_selected, 0);
        let last = s.visible_key_picker().len().saturating_sub(1);
        reduce(&mut s, Action::KeyPickerSelectIndex(last));
        reduce(&mut s, Action::KeyPickerSelectDown);
        assert_eq!(s.key_picker_selected, last);
    }

    #[test]
    fn set_entries_reset_uses_prefer_not_ssh() {
        let mut s = AppState::default();
        reduce(
            &mut s,
            Action::OpenKeyPicker {
                cwd: "/home/u".into(),
                entries: listing(),
                prefer: None,
            },
        );
        reduce(
            &mut s,
            Action::SetKeyPickerEntries {
                cwd: "/home/u/.ssh".into(),
                entries: vec![dir("."), dir(".."), file("id_ed25519")],
                select: SelectPolicy::Reset,
                prefer: None,
            },
        );
        assert_eq!(s.key_picker_cwd, "/home/u/.ssh");
        assert_eq!(
            s.selected_key_picker_entry().map(|e| e.name.as_str()),
            Some("id_ed25519")
        );
    }
}
