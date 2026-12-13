use std::path::Path;
use std::sync::atomic::Ordering;

use anyhow::Result;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use dd_ftp_app::{
    child_between, parent_dir, parse_octal_mode, reduce, remote_leaf, Action, AppState,
    ChoicePromptKind, FocusPane, PromptKind, QuickConnectField, SelectPolicy, SettingsField,
    TextPromptKind, SETTINGS_HELP, SETTINGS_LAST, SETTINGS_SESSION, SETTINGS_THEMES,
};
use dd_ftp_core::{ConnectionInfo, TransferStatus};
use dd_ftp_storage::SecretStore;
use dd_ftp_ui::LayoutMap;
use ratatui::layout::Rect;

use crate::session::{OverwriteChoice, Runtime, SessionHandle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopControl {
    Continue,
    Quit,
}

pub(crate) fn accept_key_event(key: KeyEvent, app: &AppState) -> bool {
    match key.kind {
        KeyEventKind::Release => false,
        KeyEventKind::Press => true,
        KeyEventKind::Repeat => key_repeat_is_useful(key.code, app),
    }
}

fn key_repeat_is_useful(code: KeyCode, app: &AppState) -> bool {
    if matches!(
        code,
        KeyCode::Up
            | KeyCode::Down
            | KeyCode::Left
            | KeyCode::Right
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Backspace
            | KeyCode::Delete
    ) {
        return true;
    }
    let typing =
        app.show_filter || app.is_text_prompt() || app.show_quick_connect || app.show_settings;
    match code {
        KeyCode::Char(_) if typing => true,
        KeyCode::Char('j' | 'k' | 'h' | 'l') if !typing => true,
        _ => false,
    }
}

pub(crate) fn page_rows_for(rect: Rect) -> usize {
    rect.height.saturating_sub(2).max(1) as usize
}

pub(crate) fn offset_index(current: usize, last: usize, delta: i32) -> usize {
    let next = (current as i64).saturating_add(delta as i64);
    next.clamp(0, last as i64) as usize
}

pub(crate) fn handle_key(
    app: &mut AppState,
    runtime: &mut Runtime,
    key: KeyEvent,
    layout: &LayoutMap,
) -> Result<LoopControl> {
    if key.code == KeyCode::Char('a') && key.modifiers.contains(KeyModifiers::CONTROL) {
        if app.show_prompt
            || app.show_quick_connect
            || app.show_settings
            || app.show_bookmarks
            || app.show_key_picker
        {
            return Ok(LoopControl::Continue);
        }
        reduce(app, Action::MarkAllVisible);
        return Ok(LoopControl::Continue);
    }

    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        if (app.show_settings && app.settings_page == SETTINGS_HELP)
            || app.show_filter
            || app.show_prompt
            || app.show_quick_connect
        {
            return Ok(LoopControl::Continue);
        }
        reduce(
            app,
            Action::SetWorkerView {
                active_count: runtime.worker_active_count,
                running: runtime.worker_active_count > 0,
                cancel_requested: true,
            },
        );
        for flag in &runtime.cancel_flags {
            flag.store(true, Ordering::Relaxed);
        }
        crate::session::park_pending_scan(app, runtime);
        reduce(
            app,
            Action::SetStatus("Cancel requested for active transfers".to_string()),
        );
        return Ok(LoopControl::Continue);
    }

    if matches!(key.code, KeyCode::Char('q') | KeyCode::Char('Q'))
        && key.modifiers.contains(KeyModifiers::CONTROL)
    {
        if app.is_choice_prompt() {
            if let Some(PromptKind::Choice(kind)) = app.prompt_kind {
                match kind {
                    ChoicePromptKind::ConfirmQuit => {
                        crate::session::bump_generation_drop_workers(app, runtime);
                        return Ok(LoopControl::Quit);
                    }
                    ChoicePromptKind::Overwrite => {
                        crate::session::apply_overwrite_choice(
                            app,
                            runtime,
                            OverwriteChoice::Abort,
                        );
                    }
                    ChoicePromptKind::HostKey => {
                        crate::session::reject_host_key(runtime);
                        reduce(app, Action::CancelPrompt);
                    }
                    _ => {
                        if runtime.edit_session.is_some() {
                            let keep = runtime
                                .edit_session
                                .as_ref()
                                .is_some_and(|e| e.fingerprint.is_some());
                            crate::session::cancel_edit(app, runtime, keep);
                        }
                        reduce(app, Action::CancelPrompt);
                    }
                }
            }
        }
        if request_quit(app, runtime) {
            return Ok(LoopControl::Quit);
        }
        return Ok(LoopControl::Continue);
    }

    if !app.any_modal_open()
        && key.code == KeyCode::Char('k')
        && key.modifiers.contains(KeyModifiers::CONTROL)
    {
        crate::bookmarks::run_keyring_health_check(app);
        return Ok(LoopControl::Continue);
    }

    // A confirm stays above the sheet. The sheet must not swallow it.
    if app.show_settings && !app.show_prompt {
        handle_settings_sheet(app, runtime, key, layout);
        return Ok(LoopControl::Continue);
    }

    if !app.any_modal_open() && matches!(key.code, KeyCode::F(1) | KeyCode::F(2)) {
        open_settings_sheet(app, SETTINGS_THEMES);
        return Ok(LoopControl::Continue);
    }

    if !app.any_modal_open() && key.code == KeyCode::F(3) {
        open_settings_sheet(app, SETTINGS_SESSION);
        return Ok(LoopControl::Continue);
    }

    if !app.any_modal_open() && key.code == KeyCode::Char('/') {
        reduce(app, Action::ToggleFilter);
        return Ok(LoopControl::Continue);
    }

    if app.show_filter {
        match key.code {
            KeyCode::Esc => reduce(app, Action::ToggleFilter),
            KeyCode::Enter => reduce(app, Action::CloseFilterKeep),
            KeyCode::Backspace => reduce(app, Action::FilterBackspace),
            KeyCode::Char(ch) => reduce(app, Action::FilterInput(ch)),
            _ => {}
        }
        return Ok(LoopControl::Continue);
    }

    if !app.any_modal_open() && key.code == KeyCode::Char('C') {
        reduce(app, Action::ToggleCompare);
        return Ok(LoopControl::Continue);
    }

    if !app.any_modal_open() && key.code == KeyCode::Char('V') {
        reduce(app, Action::ToggleDifferences);
        return Ok(LoopControl::Continue);
    }

    if app.is_choice_prompt() {
        let Some(PromptKind::Choice(kind)) = app.prompt_kind else {
            return Ok(LoopControl::Continue);
        };
        if kind == ChoicePromptKind::EditConflict {
            match key.code {
                KeyCode::Char('o') | KeyCode::Char('O') | KeyCode::Char('y') => {
                    reduce(app, Action::ConfirmPrompt);
                    if let Some(edit) = runtime.edit_session.clone() {
                        crate::session::enqueue_edit_upload(app, runtime, edit.remote_path);
                    }
                }
                KeyCode::Char('s')
                | KeyCode::Char('S')
                | KeyCode::Char('n')
                | KeyCode::Char('N')
                | KeyCode::Esc => {
                    reduce(app, Action::CancelPrompt);
                    crate::session::cancel_edit(app, runtime, true);
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    reduce(app, Action::CancelPrompt);
                    app.show_prompt = true;
                    app.prompt_kind = Some(PromptKind::Text(TextPromptKind::EditSaveAs));
                    let name = runtime
                        .edit_session
                        .as_ref()
                        .map(|e| {
                            e.remote_path
                                .rsplit('/')
                                .next()
                                .unwrap_or(&e.remote_path)
                                .to_string()
                        })
                        .unwrap_or_default();
                    app.prompt_value = dd_ftp_app::TextField::from_str(&name);
                }
                _ => {}
            }
            return Ok(LoopControl::Continue);
        }
        if kind == ChoicePromptKind::EditCheckFailed {
            match key.code {
                KeyCode::Char('o') | KeyCode::Char('O') => {
                    reduce(app, Action::ConfirmPrompt);
                    if let Some(edit) = runtime.edit_session.clone() {
                        crate::session::enqueue_edit_upload(app, runtime, edit.remote_path);
                    }
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    reduce(app, Action::CancelPrompt);
                    crate::session::start_edit_recheck(app, runtime);
                }
                KeyCode::Char('s') | KeyCode::Char('S') => {
                    reduce(app, Action::CancelPrompt);
                    app.show_prompt = true;
                    app.prompt_kind = Some(PromptKind::Text(TextPromptKind::EditSaveAs));
                    let name = runtime
                        .edit_session
                        .as_ref()
                        .map(|edit| {
                            edit.remote_path
                                .rsplit('/')
                                .next()
                                .unwrap_or(&edit.remote_path)
                                .to_string()
                        })
                        .unwrap_or_default();
                    app.prompt_value = dd_ftp_app::TextField::from_str(&name);
                }
                KeyCode::Char('k')
                | KeyCode::Char('K')
                | KeyCode::Char('n')
                | KeyCode::Char('N')
                | KeyCode::Esc => {
                    reduce(app, Action::CancelPrompt);
                    crate::session::cancel_edit(app, runtime, true);
                }
                _ => {}
            }
            return Ok(LoopControl::Continue);
        }
        if kind == ChoicePromptKind::Overwrite {
            match key.code {
                KeyCode::Enter | KeyCode::Char('s') | KeyCode::Char('S') => {
                    crate::session::apply_overwrite_choice(app, runtime, OverwriteChoice::Skip);
                }
                KeyCode::Char('o') | KeyCode::Char('O') => {
                    crate::session::apply_overwrite_choice(
                        app,
                        runtime,
                        OverwriteChoice::Overwrite,
                    );
                }
                KeyCode::Char('a') => {
                    crate::session::apply_overwrite_choice(
                        app,
                        runtime,
                        OverwriteChoice::OverwriteAll,
                    );
                }
                KeyCode::Char('A') => {
                    crate::session::apply_overwrite_choice(
                        app,
                        runtime,
                        OverwriteChoice::OverwriteNewer,
                    );
                }
                KeyCode::Char('n') => {
                    crate::session::apply_overwrite_choice(app, runtime, OverwriteChoice::SkipAll);
                }
                KeyCode::Char('N') => {
                    crate::session::apply_overwrite_choice(
                        app,
                        runtime,
                        OverwriteChoice::SkipNewer,
                    );
                }
                KeyCode::Esc => {
                    crate::session::apply_overwrite_choice(app, runtime, OverwriteChoice::Abort);
                }
                KeyCode::Char('r') => {
                    crate::session::apply_overwrite_choice(app, runtime, OverwriteChoice::Rename);
                }
                KeyCode::Char('t') | KeyCode::Char('T') => {
                    crate::session::apply_overwrite_choice(
                        app,
                        runtime,
                        OverwriteChoice::RenameNewer,
                    );
                }
                _ => {}
            }
            return Ok(LoopControl::Continue);
        }
        if kind == ChoicePromptKind::CreateCollision {
            match key.code {
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    let name = app.prompt_target.clone().unwrap_or_default();
                    reduce(app, Action::CancelPrompt);
                    app.show_prompt = true;
                    app.prompt_kind = Some(PromptKind::Text(TextPromptKind::CreateFile));
                    let mut field = dd_ftp_app::TextField::from_str(&name);
                    field.anchor = Some(0);
                    app.prompt_value = field;
                }
                KeyCode::Char('o') | KeyCode::Char('O') => {
                    reduce(
                        app,
                        Action::ShowChoicePrompt(ChoicePromptKind::CreateReplace),
                    );
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    reduce(app, Action::CancelPrompt);
                }
                _ => {}
            }
            return Ok(LoopControl::Continue);
        }
        if kind == ChoicePromptKind::CreateReplace {
            match key.code {
                KeyCode::Char('o') | KeyCode::Char('O') => {
                    let name = app.prompt_target.clone().unwrap_or_default();
                    reduce(app, Action::ConfirmPrompt);
                    crate::fs_ops::replace_new_file(app, runtime, &name);
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    reduce(app, Action::CancelPrompt);
                }
                _ => {}
            }
            return Ok(LoopControl::Continue);
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                if kind == ChoicePromptKind::ConfirmDelete {
                    runtime.pending_delete.clear();
                    runtime.cleanup_jobs.clear();
                }
                if kind == ChoicePromptKind::ConfirmEditLarge {
                    crate::session::cancel_edit(app, runtime, false);
                }
                if kind == ChoicePromptKind::ConfirmEditBinary {
                    crate::session::cancel_edit(app, runtime, true);
                }
                if kind == ChoicePromptKind::ReplaceSession {
                    runtime.pending_replace = None;
                }
                crate::session::reject_host_key(runtime);
                reduce(app, Action::CancelPrompt);
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => match kind {
                ChoicePromptKind::ConfirmQuit => {
                    crate::session::bump_generation_drop_workers(app, runtime);
                    return Ok(LoopControl::Quit);
                }
                ChoicePromptKind::ConfirmDelete => {
                    reduce(app, Action::ConfirmPrompt);
                    crate::fs_ops::start_next_delete(app, runtime);
                }
                ChoicePromptKind::ConfirmBookmarkDelete => {
                    let name = app.prompt_target.clone();
                    reduce(app, Action::ConfirmPrompt);
                    if let Some(name) = name {
                        crate::bookmarks::delete_bookmark_named(app, &name);
                    }
                }
                ChoicePromptKind::HostKey => {
                    crate::session::accept_host_key(runtime);
                    reduce(app, Action::ConfirmPrompt);
                }
                ChoicePromptKind::Overwrite | ChoicePromptKind::EditConflict => {}
                ChoicePromptKind::EditCheckFailed => {}
                ChoicePromptKind::CreateCollision | ChoicePromptKind::CreateReplace => {}
                ChoicePromptKind::ConfirmEditLarge => {
                    reduce(app, Action::ConfirmPrompt);
                    crate::session::begin_edit_download(app, runtime);
                }
                ChoicePromptKind::ConfirmEditBinary => {
                    reduce(app, Action::ConfirmPrompt);
                    runtime.editor_ready = true;
                }
                ChoicePromptKind::ReplaceSession => {
                    if crate::session::io_busy(runtime) {
                        return Ok(LoopControl::Continue);
                    }
                    reduce(app, Action::ConfirmPrompt);
                    crate::session::begin_pending_replace(app, runtime);
                }
                ChoicePromptKind::ConfirmDisconnect => {
                    reduce(app, Action::ConfirmPrompt);
                    crate::session::disconnect_session(app, runtime);
                }
            },
            _ => {}
        }
        return Ok(LoopControl::Continue);
    }

    if app.is_text_prompt() {
        match key.code {
            KeyCode::Esc => {
                let renaming = matches!(
                    app.prompt_kind,
                    Some(PromptKind::Text(TextPromptKind::OverwriteRename))
                );
                let edit_save = matches!(
                    app.prompt_kind,
                    Some(PromptKind::Text(TextPromptKind::EditSaveAs))
                );
                reduce(app, Action::CancelPrompt);
                if renaming {
                    crate::session::show_overwrite_prompt(app, runtime);
                }
                if edit_save {
                    crate::session::cancel_edit(app, runtime, true);
                }
            }
            KeyCode::Tab => {
                app.prompt_kind = match app.prompt_kind {
                    Some(PromptKind::Text(TextPromptKind::CreateFile)) => {
                        Some(PromptKind::Text(TextPromptKind::CreateFolder))
                    }
                    Some(PromptKind::Text(TextPromptKind::CreateFolder)) => {
                        Some(PromptKind::Text(TextPromptKind::CreateFile))
                    }
                    other => other,
                };
            }
            KeyCode::Enter => {
                if let Some(PromptKind::Text(kind)) = app.prompt_kind {
                    match kind {
                        TextPromptKind::CreateFile => {
                            let name = app.prompt_value.value.clone();
                            reduce(app, Action::ConfirmPrompt);
                            crate::fs_ops::create_file(app, runtime, &name);
                        }
                        TextPromptKind::CreateFolder => {
                            let name = app.prompt_value.value.clone();
                            reduce(app, Action::ConfirmPrompt);
                            crate::fs_ops::create_folder(app, runtime, &name);
                        }
                        TextPromptKind::Rename => {
                            let new_name = app.prompt_value.value.clone();
                            let target = app.prompt_target.clone();
                            reduce(app, Action::ConfirmPrompt);
                            if let Some(t) = target {
                                crate::fs_ops::rename_item(app, runtime, &t, &new_name);
                            }
                        }
                        TextPromptKind::OverwriteRename => {
                            let new_name = app.prompt_value.value.clone();
                            if crate::session::apply_overwrite_rename(app, runtime, &new_name) {
                                reduce(app, Action::ConfirmPrompt);
                                crate::session::drain_scan_next(app, runtime);
                            }
                        }
                        TextPromptKind::Chmod => {
                            let value = app.prompt_value.value.clone();
                            let target = app.prompt_target.clone();
                            reduce(app, Action::ConfirmPrompt);
                            match parse_octal_mode(&value) {
                                Ok(mode) => {
                                    if let Some(path) = target {
                                        crate::fs_ops::chmod(app, runtime, &path, mode);
                                    }
                                }
                                Err(err) => reduce(app, Action::ShowError(err)),
                            }
                        }
                        TextPromptKind::EditSaveAs => {
                            let new_name = app.prompt_value.value.clone();
                            reduce(app, Action::ConfirmPrompt);
                            match crate::paths::safe_remote_child(&app.remote_cwd, &new_name) {
                                Ok(path) => {
                                    crate::session::enqueue_edit_upload(app, runtime, path);
                                }
                                Err(_) => {
                                    crate::session::cancel_edit(app, runtime, true);
                                    reduce(
                                        app,
                                        Action::ShowError("path escapes directory".to_string()),
                                    );
                                }
                            }
                        }
                    }
                }
            }
            KeyCode::Left => {
                let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                app.prompt_value.move_cursor(-1, shift);
            }
            KeyCode::Right => {
                let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                app.prompt_value.move_cursor(1, shift);
            }
            KeyCode::Home => {
                let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                app.prompt_value.move_home(shift);
            }
            KeyCode::End => {
                let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                app.prompt_value.move_end(shift);
            }
            KeyCode::Delete => {
                app.prompt_value.delete();
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.prompt_value.delete_word_left();
            }
            KeyCode::Backspace => reduce(app, Action::PromptBackspace),
            KeyCode::Char(ch) => reduce(app, Action::PromptInput(ch)),
            _ => {}
        }
        return Ok(LoopControl::Continue);
    }

    if !app.any_modal_open()
        && key.code == KeyCode::Char('n')
        && key.modifiers.contains(KeyModifiers::CONTROL)
    {
        reduce(app, Action::ShowCreatePrompt);
        return Ok(LoopControl::Continue);
    }

    if !app.any_modal_open()
        && key.code == KeyCode::Char('e')
        && key
            .modifiers
            .contains(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        reduce(app, Action::ShowRenamePrompt);
        if let Some(entry) = get_selected_entry(app) {
            app.prompt_target = Some(entry.path.clone());
            app.prompt_value = dd_ftp_app::TextField::from_str(&entry.name);
        }
        return Ok(LoopControl::Continue);
    }

    if !app.any_modal_open()
        && key.code == KeyCode::Delete
        && key.modifiers.contains(KeyModifiers::CONTROL)
    {
        open_delete_prompt(app, runtime);
        return Ok(LoopControl::Continue);
    }

    if app.show_key_picker {
        match key.code {
            KeyCode::Esc => reduce(app, Action::CloseKeyPicker),
            KeyCode::Up | KeyCode::Char('k') => reduce(app, Action::KeyPickerSelectUp),
            KeyCode::Down | KeyCode::Char('j') => reduce(app, Action::KeyPickerSelectDown),
            KeyCode::PageUp => jump_key_picker(app, layout, Jump::Page(-1)),
            KeyCode::PageDown => jump_key_picker(app, layout, Jump::Page(1)),
            KeyCode::Home => jump_key_picker(app, layout, Jump::Home),
            KeyCode::End => jump_key_picker(app, layout, Jump::End),
            KeyCode::Enter => key_picker_activate_selected(app),
            KeyCode::Char('l') | KeyCode::Right => key_picker_enter_dir(app),
            KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => key_picker_go_parent(app),
            _ => {}
        }
        return Ok(LoopControl::Continue);
    }

    if app.show_quick_connect {
        match key.code {
            KeyCode::Esc => reduce(app, Action::ToggleQuickConnect),
            KeyCode::Tab => reduce(app, Action::QuickConnectNextField),
            KeyCode::BackTab => reduce(app, Action::QuickConnectPrevField),
            KeyCode::Left => {
                if app.quick_connect_field == QuickConnectField::Protocol {
                    reduce(app, Action::QuickConnectSetProtocolPrev);
                } else {
                    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                    reduce(app, Action::QuickConnectMoveCursor { dir: -1, shift });
                }
            }
            KeyCode::Right => {
                if app.quick_connect_field == QuickConnectField::Protocol {
                    reduce(app, Action::QuickConnectSetProtocolNext);
                } else {
                    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                    reduce(app, Action::QuickConnectMoveCursor { dir: 1, shift });
                }
            }
            KeyCode::Home => {
                let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                app.qc_field.move_home(shift);
            }
            KeyCode::End => {
                let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                app.qc_field.move_end(shift);
            }
            KeyCode::Delete => {
                app.qc_field.delete();
                app.qc_flush();
            }
            KeyCode::Backspace => reduce(app, Action::QuickConnectBackspace),
            KeyCode::Enter => {
                let mut info = app.quick_connect.clone();
                if info.password.is_none() {
                    if let Ok(Some(secret)) = SecretStore::load_password(
                        &info.name,
                        &info.username,
                        &info.host,
                        info.port,
                    ) {
                        info.password = Some(secret);
                    }
                }
                crate::session::connect_off_thread(app, runtime, info);
                reduce(app, Action::ToggleQuickConnect);
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                app.qc_field.delete_word_left();
                app.qc_flush();
            }
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                crate::bookmarks::save_quick_connect_bookmark(app);
            }
            KeyCode::Char('p') | KeyCode::Char('P')
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                if app.quick_connect_field == QuickConnectField::PrivateKey {
                    open_key_picker(app);
                }
            }
            KeyCode::Char(ch) => {
                reduce(app, Action::QuickConnectInput(ch));
            }
            _ => {}
        }
        return Ok(LoopControl::Continue);
    }

    if app.show_bookmarks {
        match key.code {
            KeyCode::Esc => reduce(app, Action::ToggleBookmarks),
            KeyCode::Char('j') | KeyCode::Down => reduce(app, Action::SelectNextBookmark),
            KeyCode::Char('k') | KeyCode::Up => reduce(app, Action::SelectPrevBookmark),
            KeyCode::PageUp => jump_bookmarks(app, layout, Jump::Page(-1)),
            KeyCode::PageDown => jump_bookmarks(app, layout, Jump::Page(1)),
            KeyCode::Home => jump_bookmarks(app, layout, Jump::Home),
            KeyCode::End => jump_bookmarks(app, layout, Jump::End),
            KeyCode::Enter => {
                if let Some(bm) = app.bookmarks.get(app.selected_bookmark).cloned() {
                    let bm =
                        crate::bookmarks::hydrate_password_from_keyring(app, bm, "bookmark-load");
                    reduce(app, Action::QuickConnectSetFromBookmark(bm));
                    reduce(app, Action::ToggleBookmarks);
                    reduce(app, Action::ToggleQuickConnect);
                }
            }
            KeyCode::Char('c') => {
                if let Some(mut bm) = app.bookmarks.get(app.selected_bookmark).cloned() {
                    if bm.password.is_none() {
                        if let Ok(Some(secret)) =
                            SecretStore::load_password(&bm.name, &bm.username, &bm.host, bm.port)
                        {
                            bm.password = Some(secret);
                        }
                    }
                    crate::session::connect_off_thread(app, runtime, bm);
                    reduce(app, Action::ToggleBookmarks);
                }
            }
            KeyCode::Char('d') => {
                if app.bookmarks.is_empty() {
                    reduce(app, Action::SetStatus("No bookmarks to delete".to_string()));
                } else if let Some(bm) = app.bookmarks.get(app.selected_bookmark) {
                    let name = bm.name.clone();
                    reduce(
                        app,
                        Action::ShowChoicePrompt(ChoicePromptKind::ConfirmBookmarkDelete),
                    );
                    app.prompt_target = Some(name);
                }
            }
            KeyCode::Char('e') => {
                if let Some(bm) = app.bookmarks.get(app.selected_bookmark).cloned() {
                    let bm =
                        crate::bookmarks::hydrate_password_from_keyring(app, bm, "bookmark-edit");
                    reduce(app, Action::QuickConnectSetFromBookmark(bm));
                    reduce(app, Action::ToggleBookmarks);
                    reduce(app, Action::ToggleQuickConnect);
                }
            }
            KeyCode::Char('D') => {
                crate::bookmarks::set_default_bookmark(app);
            }
            _ => {}
        }
        return Ok(LoopControl::Continue);
    }

    match key.code {
        KeyCode::Esc => {
            if app.show_compare {
                reduce(app, Action::ToggleCompare);
            } else if app.marked_live_count(app.focus) > 0 {
                reduce(app, Action::ClearMarks { pane: app.focus });
            }
        }
        KeyCode::Enter => match app.focus {
            FocusPane::Queue => {}
            FocusPane::Local | FocusPane::Remote => {
                if let Some(entry) = get_selected_entry(app) {
                    if entry.kind == dd_ftp_core::EntryKind::Directory {
                        navigate_into_directory(app, runtime);
                    } else if app.focus == FocusPane::Local {
                        crate::session::queue_upload_selected(app, runtime);
                    } else {
                        crate::session::queue_download_selected(app, runtime);
                    }
                }
            }
        },
        KeyCode::Char('n') => {
            reduce(app, Action::ShowCreatePrompt);
        }
        KeyCode::Char('e') => {
            reduce(app, Action::ShowRenamePrompt);
            if let Some(entry) = get_selected_entry(app) {
                app.prompt_target = Some(entry.path.clone());
                app.prompt_value = dd_ftp_app::TextField::from_str(&entry.name);
            }
        }
        KeyCode::Char('E') => {
            crate::session::start_remote_edit(app, runtime);
        }
        KeyCode::Delete => {
            if app.focus == FocusPane::Queue {
                cancel_highlighted_queue_job(app, runtime);
            } else {
                open_delete_prompt(app, runtime);
            }
        }
        KeyCode::Tab => reduce(app, Action::FocusNextPane),
        KeyCode::Char('1') => {
            reduce(app, Action::SetFocus(FocusPane::Local));
            reduce(app, Action::SetStatus("Focus: Local".to_string()));
        }
        KeyCode::Char('2') => {
            reduce(app, Action::SetFocus(FocusPane::Remote));
            reduce(app, Action::SetStatus("Focus: Remote".to_string()));
        }
        KeyCode::Char('3') => {
            reduce(app, Action::SetFocus(FocusPane::Queue));
            reduce(app, Action::SetStatus("Focus: Queue".to_string()));
        }
        KeyCode::Up | KeyCode::Char('k') => {
            if app.focus == FocusPane::Queue {
                reduce(app, Action::SelectUp);
            } else if key.modifiers.contains(KeyModifiers::SHIFT) {
                reduce(app, Action::ExtendMark { dir: -1 });
            } else {
                reduce(app, Action::SelectUp)
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if app.focus == FocusPane::Queue {
                reduce(app, Action::SelectDown);
            } else if key.modifiers.contains(KeyModifiers::SHIFT) {
                reduce(app, Action::ExtendMark { dir: 1 });
            } else {
                reduce(app, Action::SelectDown)
            }
        }
        KeyCode::PageUp => jump_focused(app, layout, Jump::Page(-1)),
        KeyCode::PageDown => jump_focused(app, layout, Jump::Page(1)),
        KeyCode::Home => jump_focused(app, layout, Jump::Home),
        KeyCode::End => jump_focused(app, layout, Jump::End),
        KeyCode::Char('l') => {
            navigate_into_directory(app, runtime);
        }
        KeyCode::Char('h') => {
            navigate_parent_directory(app, runtime);
        }
        KeyCode::Char('r') => {
            refresh_listings(app, runtime);
        }
        KeyCode::Char('b') => {
            reduce(app, Action::SelectNextBookmark);
        }
        KeyCode::Char('B') => {
            crate::bookmarks::save_quick_connect_bookmark(app);
        }
        KeyCode::Char('o') => {
            reduce(app, Action::ToggleQuickConnect);
        }
        KeyCode::Char('m') => {
            reduce(app, Action::ToggleBookmarks);
        }
        KeyCode::Char('M') => {
            crate::session::queue_move_selected(app, runtime);
        }
        KeyCode::Char('c') => {
            if app.connected {
                let counts = crate::session::work_counts(app, runtime);
                if counts.any() {
                    let question = dd_ftp_app::work_question(
                        counts.pending,
                        counts.scanning,
                        counts.active,
                        "Disconnect",
                    );
                    reduce(
                        app,
                        Action::ShowChoicePrompt(ChoicePromptKind::ConfirmDisconnect),
                    );
                    app.prompt_target = Some(question.clone());
                    reduce(app, Action::SetStatus(question));
                } else {
                    crate::session::disconnect_session(app, runtime);
                }
            } else {
                let info = selected_or_quick_connect(app);
                crate::session::connect_off_thread(app, runtime, info);
            }
        }
        KeyCode::Char('u') => {
            crate::session::queue_upload_selected(app, runtime);
        }
        KeyCode::Char('d') => {
            crate::session::queue_download_selected(app, runtime);
        }
        KeyCode::Char('X') => {
            reduce(app, Action::ClearPendingTransfers);
        }
        KeyCode::Char('x') if app.focus == FocusPane::Queue => {
            cancel_highlighted_queue_job(app, runtime);
        }
        KeyCode::Char('R') => {
            let pick = if app.focus == FocusPane::Queue {
                match app
                    .selected_queue_job()
                    .filter(|job| job.status == TransferStatus::Failed)
                    .map(|job| job.id)
                {
                    Some(id) => dd_ftp_app::RetryPick::One(id),
                    None => dd_ftp_app::RetryPick::Last,
                }
            } else {
                dd_ftp_app::RetryPick::Last
            };
            crate::session::retry_transfers(app, runtime, pick);
        }
        KeyCode::Char('A') if app.focus == FocusPane::Queue => {
            crate::session::retry_transfers(app, runtime, dd_ftp_app::RetryPick::All);
        }
        KeyCode::Char(' ') => {
            reduce(app, Action::ToggleMark);
        }
        KeyCode::Char('p') => {
            open_chmod_prompt(app, runtime);
        }
        KeyCode::Char('s') => {
            reduce(app, Action::CycleSort);
        }
        KeyCode::Char('S') => {
            reduce(app, Action::ToggleSortDir);
        }
        KeyCode::Char('.') => {
            reduce(app, Action::ToggleHideDotfiles);
        }
        _ => {}
    }

    Ok(LoopControl::Continue)
}

fn refresh_listings(app: &mut AppState, runtime: &mut Runtime) {
    if let Some(retry) = runtime.nav_retry.clone() {
        match retry {
            crate::session::NavRetry::Local(path) => {
                crate::session::request_local_list(
                    runtime,
                    path.clone(),
                    SelectPolicy::Reset,
                    Some(format!("Local cwd: {path}")),
                );
            }
            crate::session::NavRetry::Remote(path) => {
                if app.connected && !crate::session::io_busy(runtime) {
                    runtime.list_ok_status = Some(format!("Remote cwd: {path}"));
                    runtime.list_err_prefix = "Remote enter failed".to_string();
                    crate::session::list_remote(app, runtime, path, SelectPolicy::Reset, true);
                }
            }
        }
        return;
    }

    let local_status = if app.connected && !crate::session::io_busy(runtime) {
        None
    } else {
        Some("Refreshed local listing".to_string())
    };
    crate::session::request_local_list(
        runtime,
        app.local_cwd.clone(),
        SelectPolicy::PreserveName,
        local_status,
    );

    if app.connected && !crate::session::io_busy(runtime) {
        runtime.list_ok_status = Some("Refreshed local + remote listing".to_string());
        runtime.list_err_prefix = "Remote refresh failed".to_string();
        crate::session::list_remote(
            app,
            runtime,
            app.remote_cwd.clone(),
            SelectPolicy::PreserveName,
            false,
        );
    }
}

pub(crate) fn navigate_local_path(app: &mut AppState, runtime: &mut Runtime, path: String) {
    if path == app.local_cwd {
        return;
    }
    let child = child_between(&app.local_cwd, &path);
    let select = if child.is_some() {
        app.prefer_local_name = child;
        SelectPolicy::PreserveName
    } else {
        app.prefer_local_name = None;
        SelectPolicy::Reset
    };
    crate::session::request_local_list(
        runtime,
        path.clone(),
        select,
        Some(format!("Local cwd: {path}")),
    );
}

pub(crate) fn navigate_remote_path(app: &mut AppState, runtime: &mut Runtime, path: String) {
    if !app.connected {
        reduce(app, Action::SetStatus("Not connected".to_string()));
        return;
    }
    if crate::session::io_busy(runtime) {
        return;
    }
    if path == app.remote_cwd {
        return;
    }
    let child = child_between(&app.remote_cwd, &path);
    let select = if child.is_some() {
        app.prefer_remote_name = child;
        SelectPolicy::PreserveName
    } else {
        app.prefer_remote_name = None;
        SelectPolicy::Reset
    };
    runtime.list_ok_status = Some(format!("Remote cwd: {path}"));
    runtime.list_err_prefix = "Remote enter failed".to_string();
    crate::session::list_remote(app, runtime, path, select, true);
}

pub(crate) fn navigate_into_directory(app: &mut AppState, runtime: &mut Runtime) {
    match app.focus {
        dd_ftp_app::FocusPane::Local => {
            if let Some(entry) = app.selected_local_entry().cloned() {
                if entry.name == "." {
                    return;
                }
                if entry.name == ".." || entry.kind == dd_ftp_core::EntryKind::Directory {
                    navigate_local_path(app, runtime, entry.path);
                }
            }
        }
        dd_ftp_app::FocusPane::Remote => {
            if !app.connected {
                reduce(app, Action::SetStatus("Not connected".to_string()));
                return;
            }
            if crate::session::io_busy(runtime) {
                return;
            }

            if let Some(entry) = app.selected_remote_entry().cloned() {
                if entry.kind == dd_ftp_core::EntryKind::Directory {
                    if entry.name == "." {
                        return;
                    }
                    if entry.name == ".." {
                        navigate_parent_directory(app, runtime);
                        return;
                    }
                    let next = match crate::paths::safe_remote_child(&app.remote_cwd, &entry.name) {
                        Ok(p) => p,
                        Err(_) => {
                            reduce(app, Action::ShowError("path escapes directory".to_string()));
                            return;
                        }
                    };
                    navigate_remote_path(app, runtime, next);
                } else {
                    reduce(
                        app,
                        Action::SetStatus(format!("'{}' is not a directory", entry.name)),
                    );
                }
            }
        }
        dd_ftp_app::FocusPane::Queue => {}
    }
}

pub(crate) fn navigate_parent_directory(app: &mut AppState, runtime: &mut Runtime) {
    match app.focus {
        dd_ftp_app::FocusPane::Local => {
            let Some(parent) = parent_dir(&app.local_cwd) else {
                return;
            };
            let parent = parent.to_string_lossy().into_owned();
            if parent == app.local_cwd {
                return;
            }
            app.prefer_local_name = Path::new(&app.local_cwd)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            crate::session::request_local_list(
                runtime,
                parent.clone(),
                SelectPolicy::PreserveName,
                Some(format!("Local cwd: {parent}")),
            );
        }
        dd_ftp_app::FocusPane::Remote => {
            if !app.connected {
                reduce(app, Action::SetStatus("Not connected".to_string()));
                return;
            }
            if crate::session::io_busy(runtime) {
                return;
            }

            let parent = crate::paths::parent_remote_path(&app.remote_cwd);
            if parent == app.remote_cwd {
                return;
            }
            app.prefer_remote_name = remote_leaf(&app.remote_cwd);
            runtime.list_ok_status = Some(format!("Remote cwd: {parent}"));
            runtime.list_err_prefix = "Remote parent failed".to_string();
            crate::session::list_remote(app, runtime, parent, SelectPolicy::PreserveName, true);
        }
        dd_ftp_app::FocusPane::Queue => {}
    }
}

fn cancel_highlighted_queue_job(app: &mut AppState, runtime: &mut Runtime) {
    let Some((id, status)) = app.selected_queue_job().map(|j| (j.id, j.status)) else {
        return;
    };
    match status {
        TransferStatus::Pending | TransferStatus::Failed => {
            reduce(app, Action::RemoveQueueJob(id));
        }
        TransferStatus::Active => {
            if let Some(flag) = runtime.job_cancels.get(&id) {
                flag.store(true, Ordering::Relaxed);
                reduce(
                    app,
                    Action::SetStatus("Cancel requested for highlighted transfer".to_string()),
                );
            }
        }
        _ => {}
    }
}

fn save_settings(app: &mut AppState, runtime: &mut Runtime) {
    let editor = app.settings_editor.value.trim().to_string();
    let last_local = app.settings_last_local.value.trim().to_string();
    let overwrite = app.settings_overwrite.to_config();
    let cfg = dd_ftp_storage::AppConfig {
        editor: if editor.is_empty() {
            None
        } else {
            Some(editor.clone())
        },
        worker_max_concurrency: Some(app.settings_workers as u32),
        last_local_cwd: if last_local.is_empty() {
            None
        } else {
            Some(last_local.clone())
        },
        hide_dotfiles: app.settings_hide_dotfiles,
        overwrite_policy: if overwrite == "ask" {
            None
        } else {
            Some(overwrite.to_string())
        },
        auto_connect_default: app.settings_auto_connect,
    };
    match cfg.save_to_default_path() {
        Ok(path) => {
            reduce(
                app,
                Action::ApplySettings {
                    editor: cfg.editor_or_empty(),
                    worker_max_concurrency: app.settings_workers,
                    hide_dotfiles: app.settings_hide_dotfiles,
                    overwrite: app.settings_overwrite,
                    auto_connect: app.settings_auto_connect,
                },
            );
            close_settings_sheet(app);
            runtime.default_overwrite_policy = app.default_overwrite_policy;
            if !crate::session::drain_busy(runtime) {
                runtime.overwrite_policy = app.default_overwrite_policy;
            }
            if !last_local.is_empty() && last_local != app.local_cwd {
                crate::session::request_local_list(
                    runtime,
                    last_local.clone(),
                    SelectPolicy::Reset,
                    Some(format!("Local cwd: {last_local}")),
                );
            }
            reduce(
                app,
                Action::SetStatus(format!("Settings saved to {}", path.display())),
            );
        }
        Err(err) => {
            reduce(
                app,
                Action::ShowError(format!("Could not save settings: {err}")),
            );
        }
    }
}

pub(crate) fn selected_or_quick_connect(app: &mut AppState) -> ConnectionInfo {
    quick_connect_info(app)
}

pub(crate) fn quick_connect_info(app: &mut AppState) -> ConnectionInfo {
    crate::bookmarks::hydrate_password_from_keyring(app, app.quick_connect.clone(), "quick-connect")
}

pub(crate) fn request_quit(app: &mut AppState, runtime: &crate::session::Runtime) -> bool {
    let counts = crate::session::work_counts(app, runtime);
    if counts.any() || app.worker_running {
        let active = if counts.active == 0 && app.worker_running {
            1
        } else {
            counts.active
        };
        let question = dd_ftp_app::work_question(counts.pending, counts.scanning, active, "Quit");
        reduce(app, Action::ShowChoicePrompt(ChoicePromptKind::ConfirmQuit));
        app.prompt_target = Some(question);
        false
    } else {
        true
    }
}

pub(crate) fn get_selected_entry(app: &AppState) -> Option<dd_ftp_core::FileEntry> {
    match app.focus {
        dd_ftp_app::FocusPane::Local => app.selected_local_entry().cloned(),
        dd_ftp_app::FocusPane::Remote => app.selected_remote_entry().cloned(),
        _ => None,
    }
}

pub(crate) fn open_chmod_prompt(app: &mut AppState, runtime: &Runtime) {
    if app.focus != FocusPane::Remote {
        return;
    }
    match runtime.handle.as_ref() {
        Some(SessionHandle::Sftp(_)) => {
            if let Some(entry) = app.selected_remote_entry() {
                if entry.name == "." || entry.name == ".." {
                    return;
                }
                let mode = entry.permissions.clone().unwrap_or_default();
                let path = entry.path.clone();
                reduce(app, Action::ShowChmodPrompt { mode });
                app.prompt_target = Some(path);
            } else {
                reduce(app, Action::SetStatus("Nothing selected".to_string()));
            }
        }
        Some(SessionHandle::Ftp(_)) => {
            reduce(app, Action::ShowError("chmod is SFTP-only".to_string()));
        }
        None => {
            reduce(app, Action::SetStatus("Not connected".to_string()));
        }
    }
}

pub(crate) fn open_delete_prompt(app: &mut AppState, runtime: &mut Runtime) {
    let n = crate::fs_ops::queue_deletes_for_pane(app, runtime);
    if n == 0 {
        reduce(
            app,
            Action::SetStatus("Nothing selected to delete".to_string()),
        );
        return;
    }
    let summary = crate::fs_ops::delete_summary(runtime);
    reduce(app, Action::ShowDeletePrompt);
    app.prompt_target = Some(summary);
}

pub(crate) fn open_key_picker(app: &mut AppState) {
    app.qc_flush();
    let start = crate::paths::key_picker_start_dir(app.quick_connect.private_key.as_deref());
    let entries = match crate::paths::local_list(&start) {
        Ok(entries) => entries,
        Err(err) => {
            reduce(
                app,
                Action::ShowError(format!("Couldn't open {start}: {err}")),
            );
            return;
        }
    };
    let prefer =
        crate::paths::key_picker_prefer_name(app.quick_connect.private_key.as_deref(), &start);
    reduce(
        app,
        Action::OpenKeyPicker {
            cwd: start,
            entries,
            prefer,
        },
    );
}

fn key_picker_load(app: &mut AppState, cwd: String, select: SelectPolicy, prefer: Option<String>) {
    let entries = match crate::paths::local_list(&cwd) {
        Ok(entries) => entries,
        Err(err) => {
            let message = if app.show_key_picker && cwd != app.key_picker_cwd {
                crate::session::couldnt_open(&cwd, &app.key_picker_cwd)
            } else {
                format!("Couldn't open {cwd}: {err}")
            };
            reduce(app, Action::ShowError(message));
            return;
        }
    };
    reduce(
        app,
        Action::SetKeyPickerEntries {
            cwd,
            entries,
            select,
            prefer,
        },
    );
}

pub(crate) fn key_picker_activate_selected(app: &mut AppState) {
    let Some(entry) = app.selected_key_picker_entry().cloned() else {
        return;
    };
    if entry.is_dir() {
        if entry.name == "." {
            key_picker_load(
                app,
                app.key_picker_cwd.clone(),
                SelectPolicy::PreserveName,
                None,
            );
            return;
        }
        let came_from = if entry.name == ".." {
            Path::new(&app.key_picker_cwd)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        } else {
            None
        };
        key_picker_load(app, entry.path, SelectPolicy::Reset, came_from);
        return;
    }
    reduce(app, Action::KeyPickerConfirm);
}

fn key_picker_enter_dir(app: &mut AppState) {
    if app.selected_key_picker_entry().is_some_and(|e| e.is_dir()) {
        key_picker_activate_selected(app);
    }
}

pub(crate) fn key_picker_go_parent(app: &mut AppState) {
    let parent = Path::new(&app.key_picker_cwd)
        .parent()
        .map(|p| p.to_string_lossy().into_owned());
    let Some(parent) = parent.filter(|p| !p.is_empty() && p != &app.key_picker_cwd) else {
        return;
    };
    let came_from = Path::new(&app.key_picker_cwd)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    key_picker_load(app, parent, SelectPolicy::Reset, came_from);
}

fn open_settings_sheet(app: &mut AppState, page: u8) {
    let opening = !app.show_settings;
    if opening {
        dd_ftp_ui::open_theme_ui(app);
        app.hydrate_settings_drafts();
        app.show_settings = true;
    }
    if opening || app.settings_page != page {
        app.settings_page = page;
        app.help_scroll = 0;
        app.settings_follow = true;
        if page == SETTINGS_SESSION {
            app.settings_field = SettingsField::Editor;
        }
    }
}

fn close_settings_sheet(app: &mut AppState) {
    dd_ftp_ui::close_theme(app, true);
    app.show_settings = false;
    app.settings_page = SETTINGS_THEMES;
    app.help_scroll = 0;
    app.settings_follow = false;
}

fn handle_settings_sheet(
    app: &mut AppState,
    runtime: &mut Runtime,
    key: KeyEvent,
    layout: &LayoutMap,
) {
    if matches!(key.code, KeyCode::F(1) | KeyCode::F(2)) {
        close_settings_sheet(app);
        return;
    }
    if key.code == KeyCode::F(3) {
        open_settings_sheet(app, SETTINGS_SESSION);
        return;
    }
    if key.code == KeyCode::PageDown {
        let rows = sheet_page_rows(layout);
        scroll_settings(app, rows);
        return;
    }
    if key.code == KeyCode::PageUp {
        let rows = sheet_page_rows(layout);
        scroll_settings(app, -rows);
        return;
    }
    match app.settings_page {
        SETTINGS_HELP => handle_help_page(app, key),
        SETTINGS_SESSION => handle_session_page(app, runtime, key),
        _ => handle_themes_page(app, key),
    }
}

fn sheet_page_rows(layout: &LayoutMap) -> i32 {
    layout
        .help
        .map(|area| i32::from(area.height).max(1))
        .unwrap_or(10)
}

fn scroll_settings(app: &mut AppState, delta: i32) {
    app.settings_follow = false;
    if delta < 0 {
        app.help_scroll = app
            .help_scroll
            .saturating_sub(delta.unsigned_abs() as usize);
    } else {
        app.help_scroll = app
            .help_scroll
            .saturating_add(delta as usize)
            .min(app.help_scroll_max);
    }
}

fn change_settings_page(app: &mut AppState, dir: isize) {
    let next = (app.settings_page as isize + dir).clamp(0, SETTINGS_LAST as isize) as u8;
    if next != app.settings_page {
        app.settings_page = next;
        app.settings_field = SettingsField::Editor;
        app.help_scroll = 0;
        app.settings_follow = true;
    }
}

fn editing_theme_hex(app: &AppState) -> bool {
    app.theme_editor
        .as_ref()
        .is_some_and(|editor| editor.editing_hex)
}

/// Tab, Shift-Tab, `[`, and `]` change page. A hex field keeps the brackets.
fn settings_section_key(app: &mut AppState, key: KeyEvent) -> bool {
    let Some(dir) = settings_section_dir(key) else {
        return false;
    };
    let tab = matches!(key.code, KeyCode::Tab | KeyCode::BackTab);
    if !tab && editing_theme_hex(app) {
        return false;
    }
    change_settings_page(app, dir);
    true
}

fn settings_section_dir(key: KeyEvent) -> Option<isize> {
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
    {
        return None;
    }
    match key.code {
        KeyCode::BackTab => Some(-1),
        KeyCode::Tab => {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                Some(-1)
            } else {
                Some(1)
            }
        }
        KeyCode::Char(']') => Some(1),
        KeyCode::Char('[') => Some(-1),
        _ => None,
    }
}

fn save_target_key(app: &AppState, key: KeyEvent) -> bool {
    if editing_theme_hex(app) || key.modifiers.contains(KeyModifiers::CONTROL) {
        return false;
    }
    matches!(key.code, KeyCode::Char('t') | KeyCode::Char('T'))
}

fn toggle_save_target(app: &mut AppState) {
    let from_editor = if let Some(editor) = app.theme_editor.as_mut() {
        editor.save_target = editor.save_target.toggled();
        Some(editor.save_target)
    } else {
        None
    };
    if let Some(target) = from_editor {
        if let Some(picker) = app.theme_picker.as_mut() {
            picker.save_target = target;
        }
        return;
    }
    if let Some(picker) = app.theme_picker.as_mut() {
        picker.save_target = picker.save_target.toggled();
    }
}

fn handle_help_page(app: &mut AppState, key: KeyEvent) {
    if settings_section_key(app, key) {
        return;
    }
    match key.code {
        KeyCode::Esc => close_settings_sheet(app),
        KeyCode::Down | KeyCode::Char('j') => scroll_settings(app, 1),
        KeyCode::Up | KeyCode::Char('k') => scroll_settings(app, -1),
        KeyCode::Home | KeyCode::Char('g') => app.help_scroll = 0,
        KeyCode::End | KeyCode::Char('G') => app.help_scroll = app.help_scroll_max,
        _ => {}
    }
}

fn handle_session_page(app: &mut AppState, runtime: &mut Runtime, key: KeyEvent) {
    if !app.settings_field.is_text() {
        if let Some(dir) = match key.code {
            KeyCode::Char(']') => Some(1),
            KeyCode::Char('[') => Some(-1),
            _ => None,
        } {
            change_settings_page(app, dir);
            return;
        }
    }
    match key.code {
        KeyCode::Esc => close_settings_sheet(app),
        KeyCode::Enter => save_settings(app, runtime),
        KeyCode::Tab | KeyCode::Down => reduce(app, Action::SettingsNextField),
        KeyCode::BackTab | KeyCode::Up => reduce(app, Action::SettingsPrevField),
        KeyCode::Backspace if app.settings_field.is_text() => {
            reduce(app, Action::SettingsBackspace);
        }
        KeyCode::Left => {
            if app.settings_field.is_text() {
                let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                reduce(app, Action::SettingsMoveCursor { dir: -1, shift });
            } else {
                reduce(app, Action::SettingsCycleValue(-1));
            }
        }
        KeyCode::Right => {
            if app.settings_field.is_text() {
                let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                reduce(app, Action::SettingsMoveCursor { dir: 1, shift });
            } else {
                reduce(app, Action::SettingsCycleValue(1));
            }
        }
        KeyCode::Home if app.settings_field.is_text() => {
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
            if let Some(tf) = app.settings_text_mut() {
                tf.move_home(shift);
            }
        }
        KeyCode::End if app.settings_field.is_text() => {
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
            if let Some(tf) = app.settings_text_mut() {
                tf.move_end(shift);
            }
        }
        KeyCode::Delete if app.settings_field.is_text() => {
            if let Some(tf) = app.settings_text_mut() {
                tf.delete();
            }
        }
        KeyCode::Char(' ') if !app.settings_field.is_text() => {
            reduce(app, Action::SettingsCycleValue(1));
        }
        KeyCode::Char(ch) if app.settings_field.is_text() => {
            reduce(app, Action::SettingsInput(ch));
        }
        _ => {}
    }
}

fn handle_themes_page(app: &mut AppState, key: KeyEvent) {
    if settings_section_key(app, key) {
        return;
    }
    if save_target_key(app, key) {
        toggle_save_target(app);
        return;
    }
    if app.theme_editor.is_some() || app.theme_picker.is_some() {
        handle_theme_overlay(app, key);
    } else if key.code == KeyCode::Esc {
        close_settings_sheet(app);
    }
}

fn handle_theme_overlay(app: &mut AppState, key: KeyEvent) {
    let Some(ek) = map_editor_key(key) else {
        return;
    };
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    if app.theme_editor.is_some() {
        dispatch_theme_editor(app, ek, shift);
    } else {
        dispatch_theme_picker(app, ek);
    }
}

fn theme_motion(key: ldnddev_theme::EditorKey) -> bool {
    matches!(
        key,
        ldnddev_theme::EditorKey::Down
            | ldnddev_theme::EditorKey::Up
            | ldnddev_theme::EditorKey::Char('j')
            | ldnddev_theme::EditorKey::Char('k')
            | ldnddev_theme::EditorKey::Char('g')
            | ldnddev_theme::EditorKey::Char('G')
    )
}

fn preview_theme_row(app: &mut AppState) {
    let outcome = {
        let Some(picker) = app.theme_picker.as_mut() else {
            return;
        };
        picker.preview_selected()
    };
    match outcome {
        ldnddev_theme::PickerOutcome::Applied => {
            if let Some(picker) = app.theme_picker.as_ref() {
                let palette = picker.palette.clone();
                dd_ftp_ui::apply_live_theme(&palette);
            }
        }
        ldnddev_theme::PickerOutcome::Error(msg) => {
            reduce(app, Action::ShowError(msg));
        }
        _ => {}
    }
}

fn dispatch_theme_picker(app: &mut AppState, ek: ldnddev_theme::EditorKey) {
    let outcome = {
        let Some(picker) = app.theme_picker.as_mut() else {
            return;
        };
        picker.handle(ek)
    };
    match outcome {
        ldnddev_theme::PickerOutcome::Applied => {
            if let Some(picker) = app.theme_picker.as_ref() {
                let palette = picker.palette.clone();
                dd_ftp_ui::apply_live_theme(&palette);
            }
        }
        ldnddev_theme::PickerOutcome::EditColors => {
            let Some(picker) = app.theme_picker.as_ref() else {
                return;
            };
            let mut editor = ldnddev_theme::ThemeEditor::new(
                picker.palette.clone(),
                dd_ftp_ui::extra_theme_fields(),
            );
            editor.save_target = picker.save_target;
            app.theme_editor = Some(editor);
        }
        ldnddev_theme::PickerOutcome::RequestSave => {
            let saved = app
                .theme_picker
                .as_ref()
                .map(|picker| (picker.palette.clone(), picker.save_target));
            if let Some((palette, target)) = saved {
                let fields = theme_fields(app);
                save_theme_palette(app, &palette, target, &fields);
            }
        }
        ldnddev_theme::PickerOutcome::Error(msg) => {
            reduce(app, Action::ShowError(msg));
        }
        ldnddev_theme::PickerOutcome::Closed { .. } => dismiss_theme(app),
        ldnddev_theme::PickerOutcome::None => {
            if theme_motion(ek) {
                preview_theme_row(app);
                app.settings_follow = true;
            }
        }
    }
}

fn dispatch_theme_editor(app: &mut AppState, ek: ldnddev_theme::EditorKey, shift: bool) {
    let outcome = {
        let Some(editor) = app.theme_editor.as_mut() else {
            return;
        };
        editor.handle(ek, shift)
    };
    match outcome {
        ldnddev_theme::EditorOutcome::PaletteChanged => {
            let Some(editor) = app.theme_editor.as_ref() else {
                return;
            };
            let palette = editor.palette.clone();
            let target = editor.save_target;
            if let Some(picker) = app.theme_picker.as_mut() {
                picker.palette = palette.clone();
                picker.save_target = target;
            }
            dd_ftp_ui::apply_live_theme(&palette);
        }
        ldnddev_theme::EditorOutcome::RequestSave => {
            let saved = app.theme_editor.as_ref().map(|editor| {
                (
                    editor.palette.clone(),
                    editor.save_target,
                    editor.fields.clone(),
                )
            });
            if let Some((palette, target, fields)) = saved {
                save_theme_palette(app, &palette, target, &fields);
            }
        }
        ldnddev_theme::EditorOutcome::Closed { .. } => {
            if app.theme_picker.is_some() {
                if let Some(editor) = app.theme_editor.take() {
                    let palette = editor.palette.clone();
                    let target = editor.save_target;
                    if let Some(picker) = app.theme_picker.as_mut() {
                        picker.palette = palette.clone();
                        picker.save_target = target;
                    }
                    dd_ftp_ui::apply_live_theme(&palette);
                }
            } else {
                dismiss_theme(app);
            }
        }
        ldnddev_theme::EditorOutcome::HexError(msg) => {
            reduce(app, Action::ShowError(msg));
        }
        ldnddev_theme::EditorOutcome::None => {
            let editing = app
                .theme_editor
                .as_ref()
                .is_some_and(|editor| editor.editing_hex);
            if theme_motion(ek) && !editing {
                app.settings_follow = true;
            }
        }
    }
}

fn dismiss_theme(app: &mut AppState) {
    close_settings_sheet(app);
}

fn theme_fields(app: &AppState) -> Vec<ldnddev_theme::ColorField> {
    if let Some(editor) = app.theme_editor.as_ref() {
        return editor.fields.clone();
    }
    let mut fields = ldnddev_theme::COLOR_FIELDS.to_vec();
    for extra in dd_ftp_ui::extra_theme_fields() {
        if !fields.iter().any(|field| field.key == extra.key) {
            fields.push(*extra);
        }
    }
    fields
}

fn save_theme_palette(
    app: &mut AppState,
    palette: &ldnddev_theme::Palette,
    target: ldnddev_theme::ThemeSaveTarget,
    fields: &[ldnddev_theme::ColorField],
) {
    let root = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    match ldnddev_theme::save_theme(
        palette,
        &root,
        "dd_ftp_theme.yml",
        target,
        ldnddev_theme::default_config_home().as_deref(),
        fields,
    ) {
        Ok(path) => {
            let source = match target {
                ldnddev_theme::ThemeSaveTarget::Local => dd_ftp_ui::ThemeSource::Local,
                ldnddev_theme::ThemeSaveTarget::Global => dd_ftp_ui::ThemeSource::Global,
            };
            dd_ftp_ui::apply_saved_theme(palette, source, path.clone());
            app.follow_stamp = ldnddev_theme::follow_stamp(&app.omarchy_paths);
            app.theme_editor = None;
            app.theme_picker = None;
            app.show_settings = false;
            app.settings_page = SETTINGS_THEMES;
            app.help_scroll = 0;
            app.settings_follow = false;
            reduce(
                app,
                Action::SetStatus(format!("Theme saved to {}", path.display())),
            );
        }
        Err(err) => {
            reduce(
                app,
                Action::ShowError(format!("Could not save theme: {err}")),
            );
        }
    }
}

/// One bracketed paste into the field that would receive typed characters.
/// Newlines and other controls are dropped. A selection is replaced once,
/// then the rest of the paste appends.
pub(crate) fn paste_text(app: &mut AppState, raw: &str) {
    let chars: Vec<char> = raw
        .chars()
        .filter(|ch| ch.is_ascii_graphic() || *ch == ' ')
        .collect();
    if chars.is_empty() {
        return;
    }
    if app.is_text_prompt() {
        for ch in chars {
            reduce(app, Action::PromptInput(ch));
        }
        return;
    }
    if app.show_settings && !app.show_prompt {
        if app.settings_page == SETTINGS_THEMES
            && app
                .theme_editor
                .as_ref()
                .is_some_and(|editor| editor.editing_hex)
        {
            for ch in chars {
                dispatch_theme_editor(app, ldnddev_theme::EditorKey::Char(ch), false);
            }
        } else if app.settings_page == SETTINGS_SESSION && app.settings_field.is_text() {
            for ch in chars {
                reduce(app, Action::SettingsInput(ch));
            }
        }
        return;
    }
    if app.show_filter {
        for ch in chars {
            reduce(app, Action::FilterInput(ch));
        }
        return;
    }
    if app.show_quick_connect {
        for ch in chars {
            reduce(app, Action::QuickConnectInput(ch));
        }
    }
}

fn map_editor_key(key: KeyEvent) -> Option<ldnddev_theme::EditorKey> {
    Some(match key.code {
        KeyCode::Up => ldnddev_theme::EditorKey::Up,
        KeyCode::Down => ldnddev_theme::EditorKey::Down,
        KeyCode::Left => ldnddev_theme::EditorKey::Left,
        KeyCode::Right => ldnddev_theme::EditorKey::Right,
        KeyCode::Tab => ldnddev_theme::EditorKey::Tab,
        KeyCode::Enter => ldnddev_theme::EditorKey::Enter,
        KeyCode::Esc => ldnddev_theme::EditorKey::Esc,
        KeyCode::Backspace => ldnddev_theme::EditorKey::Backspace,
        KeyCode::Char(c) => ldnddev_theme::EditorKey::Char(c),
        _ => return None,
    })
}

#[cfg(test)]
mod connect_info_tests {
    use super::*;
    use dd_ftp_core::Protocol;

    #[test]
    fn bracketed_paste_is_one_insert_in_the_filter() {
        let mut app = AppState::default();
        app.show_filter = true;
        paste_text(&mut app, "ab\r\ncd\u{1b}e");
        assert_eq!(app.filter_pattern, "abcde");
    }

    #[test]
    fn bracketed_paste_replaces_a_prompt_selection_once() {
        let mut app = AppState::default();
        app.show_prompt = true;
        app.prompt_kind = Some(PromptKind::Text(TextPromptKind::Rename));
        app.prompt_value = dd_ftp_app::TextField {
            value: "hello".into(),
            cursor: 4,
            anchor: Some(1),
        };
        paste_text(&mut app, "XY");
        assert_eq!(app.prompt_value.value, "hXYo");
    }

    #[test]
    fn selected_or_quick_connect_uses_form_not_bookmark() {
        let mut app = AppState {
            bookmarks: vec![ConnectionInfo {
                name: "saved".into(),
                host: "bookmark.example".into(),
                port: 22,
                protocol: Protocol::Sftp,
                username: "bmuser".into(),
                password: Some("bmpass".into()),
                private_key: None,
                initial_path: "/".into(),
            }],
            selected_bookmark: 0,
            quick_connect: ConnectionInfo {
                host: "form.example".into(),
                username: "formuser".into(),
                password: Some("formpass".into()),
                ..ConnectionInfo::default()
            },
            ..Default::default()
        };

        let info = selected_or_quick_connect(&mut app);
        assert_eq!(info.host, "form.example");
        assert_eq!(info.username, "formuser");

        let info = quick_connect_info(&mut app);
        assert_eq!(info.host, "form.example");
        assert_eq!(info.username, "formuser");
    }
}

#[cfg(test)]
mod key_picker_io_tests {
    use super::*;
    use std::sync::{atomic::AtomicBool, Arc};

    use crate::session::test_runtime;
    use dd_ftp_core::{ConnectionInfo, TransferDirection, TransferJob};

    #[test]
    fn navigate_local_path_same_cwd_is_noop() {
        let mut app = AppState {
            local_cwd: "/tmp".into(),
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        navigate_local_path(&mut app, &mut runtime, "/tmp".into());
        assert!(!runtime.local_list_pending);
        assert_eq!(app.local_cwd, "/tmp");
    }

    #[test]
    fn navigate_remote_path_disconnected_sets_status() {
        let mut app = AppState {
            connected: false,
            remote_cwd: "/".into(),
            ..Default::default()
        };
        let (mut runtime, _rx) = test_runtime();
        navigate_remote_path(&mut app, &mut runtime, "/pub".into());
        assert_eq!(app.remote_cwd, "/");
        assert_eq!(app.status, "Not connected");
    }

    #[tokio::test]
    async fn navigate_local_path_sets_cwd() {
        use std::time::Duration;

        let dir = unique_temp("dd_ftp_path_click");
        let nested = dir.join("a").join("b");
        std::fs::create_dir_all(&nested).expect("nested");
        let mut app = AppState::default();
        let (mut runtime, mut rx) = test_runtime();
        let started = app.local_cwd.clone();
        navigate_local_path(
            &mut app,
            &mut runtime,
            nested.to_string_lossy().into_owned(),
        );
        assert_eq!(app.local_cwd, started);
        assert!(runtime.local_list_pending);
        let msg = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("local list")
            .expect("message");
        match msg {
            crate::session::IoMessage::LocalListDone {
                path,
                generation,
                result,
                ..
            } => {
                assert_eq!(Path::new(&path), nested.as_path());
                assert_eq!(generation, runtime.local_list_gen);
                crate::session::handle_io_message(
                    &mut app,
                    &mut runtime,
                    crate::session::IoMessage::LocalListDone {
                        path,
                        generation,
                        result,
                        select: dd_ftp_app::SelectPolicy::Reset,
                        ok_status: Some(format!("Local cwd: {}", nested.display())),
                    },
                );
            }
            _ => panic!("expected LocalListDone"),
        }
        assert_eq!(app.local_cwd, nested.to_string_lossy());
        assert!(app.local_entries.iter().any(|entry| entry.name == "."));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parent_of_dot_does_not_start_a_list() {
        let mut app = AppState::default();
        assert_eq!(app.local_cwd, ".");
        let (mut runtime, _rx) = test_runtime();
        navigate_parent_directory(&mut app, &mut runtime);
        assert!(!runtime.local_list_pending);
        assert_eq!(app.local_cwd, ".");
    }

    #[tokio::test]
    async fn parent_navigation_selects_the_directory_just_left() {
        use std::time::Duration;

        let dir = unique_temp("dd_ftp_parent");
        let leaf = dir.join("a").join("b").join("c");
        std::fs::create_dir_all(&leaf).expect("nested");
        let mut app = AppState {
            local_cwd: leaf.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let (mut runtime, mut rx) = test_runtime();
        for expected in ["c", "b", "a"] {
            navigate_parent_directory(&mut app, &mut runtime);
            let msg = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("local list")
                .expect("message");
            match &msg {
                crate::session::IoMessage::LocalListDone { select, .. } => {
                    assert_eq!(*select, dd_ftp_app::SelectPolicy::PreserveName);
                }
                _ => panic!("expected LocalListDone"),
            }
            crate::session::handle_io_message(&mut app, &mut runtime, msg);
            assert_eq!(
                app.selected_local_entry().map(|entry| entry.name.as_str()),
                Some(expected)
            );
        }
        assert_eq!(app.local_cwd, dir.to_string_lossy());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_highlighted_pending_removes_and_active_sets_flag() {
        let mut app = AppState::default();
        app.set_focus(FocusPane::Queue);
        let pending = TransferJob::new("/tmp/p", "/pub/p", TransferDirection::Upload);
        let active = TransferJob::new("/tmp/a", "/pub/a", TransferDirection::Upload);
        let active_id = active.id;
        app.queue.enqueue(active);
        app.queue.start_next();
        app.queue.enqueue(pending);
        app.selected_queue = 1;
        let (mut runtime, _rx) = test_runtime();
        cancel_highlighted_queue_job(&mut app, &mut runtime);
        assert_eq!(app.queue.pending.len(), 0);
        assert_eq!(app.queue.active.len(), 1);

        app.selected_queue = 0;
        let flag = Arc::new(AtomicBool::new(false));
        runtime.job_cancels.insert(active_id, flag.clone());
        cancel_highlighted_queue_job(&mut app, &mut runtime);
        assert!(flag.load(Ordering::Relaxed));
        assert_eq!(app.queue.active.len(), 1);
    }

    fn unique_temp(prefix: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn open_key_picker_starts_in_existing_key_parent() {
        let dir = unique_temp("dd_ftp_picker_open");
        let ssh = dir.join(".ssh");
        std::fs::create_dir(&ssh).expect(".ssh");
        let key = ssh.join("id_ed25519");
        std::fs::write(&key, b"x").expect("key");

        let mut app = AppState {
            show_quick_connect: true,
            quick_connect: ConnectionInfo {
                private_key: Some(key.to_string_lossy().into_owned()),
                ..ConnectionInfo::default()
            },
            quick_connect_field: QuickConnectField::PrivateKey,
            ..Default::default()
        };
        app.qc_hydrate();
        open_key_picker(&mut app);

        assert!(app.show_key_picker);
        assert_eq!(
            Path::new(&app.key_picker_cwd),
            ssh.canonicalize().expect("canon").as_path()
        );
        assert_eq!(
            app.selected_key_picker_entry().map(|e| e.name.as_str()),
            Some("id_ed25519")
        );

        key_picker_go_parent(&mut app);
        assert_eq!(
            Path::new(&app.key_picker_cwd),
            dir.canonicalize().expect("canon parent").as_path()
        );
        assert_eq!(
            app.selected_key_picker_entry().map(|e| e.name.as_str()),
            Some(".ssh")
        );

        key_picker_activate_selected(&mut app);
        assert_eq!(
            Path::new(&app.key_picker_cwd),
            ssh.canonicalize().expect("canon ssh").as_path()
        );

        key_picker_activate_selected(&mut app);
        assert!(!app.show_key_picker);
        let got = app.quick_connect.private_key.expect("key path");
        assert_eq!(
            Path::new(&got).file_name().and_then(|n| n.to_str()),
            Some("id_ed25519")
        );
        assert!(Path::new(&got).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offset_index_clamps_and_pages() {
        assert_eq!(offset_index(0, 9, -1), 0);
        assert_eq!(offset_index(0, 9, 5), 5);
        assert_eq!(offset_index(8, 9, 5), 9);
        assert_eq!(offset_index(3, 9, -10), 0);
        assert_eq!(offset_index(0, 0, 5), 0);
    }

    #[tokio::test]
    async fn local_enter_during_scan_requests_list() {
        use dd_ftp_core::{EntryKind, FileEntry};
        use std::time::Duration;

        let dir = unique_temp("dd_ftp_nav_scan");
        let child = dir.join("sub");
        std::fs::create_dir(&child).expect("sub");
        let mut app = AppState {
            focus: FocusPane::Local,
            local_cwd: dir.to_string_lossy().into_owned(),
            local_entries: vec![FileEntry {
                name: "sub".into(),
                path: child.to_string_lossy().into_owned(),
                kind: EntryKind::Directory,
                size: 0,
                modified: None,
                permissions: None,
            }],
            selected_local: 0,
            ..Default::default()
        };
        let (mut runtime, mut rx) = crate::session::test_runtime();
        runtime.scan_generation = Some(1);
        assert!(crate::session::drain_busy(&runtime));
        navigate_into_directory(&mut app, &mut runtime);
        assert_eq!(app.local_cwd, dir.to_string_lossy());
        assert!(runtime.local_list_pending);
        let msg = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("local list")
            .expect("message");
        match msg {
            crate::session::IoMessage::LocalListDone {
                path, generation, ..
            } => {
                assert_eq!(Path::new(&path), child.as_path());
                assert_eq!(generation, runtime.local_list_gen);
            }
            _ => panic!("expected LocalListDone"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn denied_local_navigation_keeps_the_directory_and_r_retries_it() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        let dir = unique_temp("dd_ftp_nav_denied");
        std::fs::write(dir.join("stay.txt"), b"stay").expect("stay");
        let denied = dir.join("nope");
        std::fs::create_dir(&denied).expect("nope");
        let mut perms = std::fs::metadata(&denied).expect("meta").permissions();
        perms.set_mode(0o000);
        std::fs::set_permissions(&denied, perms).expect("chmod");

        let mut app = AppState {
            local_cwd: dir.to_string_lossy().into_owned(),
            local_entries: crate::paths::local_list(dir.to_str().expect("utf8")).expect("list"),
            ..Default::default()
        };
        let kept = app.local_entries.len();
        let (mut runtime, mut rx) = test_runtime();
        navigate_local_path(
            &mut app,
            &mut runtime,
            denied.to_string_lossy().into_owned(),
        );
        assert_eq!(app.local_cwd, dir.to_string_lossy());
        let msg = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("local list")
            .expect("message");
        crate::session::handle_io_message(&mut app, &mut runtime, msg);
        let mut perms = std::fs::metadata(&denied).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&denied, perms).expect("restore");

        if app.local_cwd != dir.to_string_lossy() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        assert_eq!(app.local_entries.len(), kept);
        assert!(app
            .local_entries
            .iter()
            .any(|entry| entry.name == "stay.txt"));
        assert_eq!(
            app.status,
            format!(
                "Couldn't open {}. Still in {}.",
                denied.display(),
                dir.display()
            )
        );
        assert!(matches!(
            runtime.nav_retry,
            Some(crate::session::NavRetry::Local(ref path)) if Path::new(path) == denied.as_path()
        ));

        super::refresh_listings(&mut app, &mut runtime);
        let retry = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("retry list")
            .expect("message");
        match retry {
            crate::session::IoMessage::LocalListDone { path, .. } => {
                assert_eq!(Path::new(&path), denied.as_path());
            }
            _ => panic!("expected LocalListDone"),
        }
        assert_eq!(app.local_cwd, dir.to_string_lossy());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accept_key_event_drops_release_and_toggle_repeat() {
        let app = AppState::default();
        let press = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE);
        assert!(accept_key_event(press, &app));
        let mut release = press;
        release.kind = KeyEventKind::Release;
        assert!(!accept_key_event(release, &app));
        let mut repeat_space = press;
        repeat_space.kind = KeyEventKind::Repeat;
        assert!(!accept_key_event(repeat_space, &app));
        let mut repeat_down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        repeat_down.kind = KeyEventKind::Repeat;
        assert!(accept_key_event(repeat_down, &app));
    }
}

#[derive(Debug, Clone, Copy)]
enum Jump {
    Page(i32),
    Home,
    End,
}

fn jump_key_picker(app: &mut AppState, layout: &LayoutMap, jump: Jump) {
    let last = app.visible_key_picker().len().saturating_sub(1);
    let rows = page_rows_for(layout.key_picker_list);
    let index = match jump {
        Jump::Home => 0,
        Jump::End => last,
        Jump::Page(dir) => offset_index(
            app.key_picker_selected,
            last,
            dir.saturating_mul(rows as i32),
        ),
    };
    reduce(app, Action::KeyPickerSelectIndex(index));
}

fn jump_bookmarks(app: &mut AppState, _layout: &LayoutMap, jump: Jump) {
    if app.bookmarks.is_empty() {
        return;
    }
    let last = app.bookmarks.len().saturating_sub(1);
    let rows = 8usize;
    app.selected_bookmark = match jump {
        Jump::Home => 0,
        Jump::End => last,
        Jump::Page(dir) => {
            offset_index(app.selected_bookmark, last, dir.saturating_mul(rows as i32))
        }
    };
}

fn jump_focused(app: &mut AppState, layout: &LayoutMap, jump: Jump) {
    match app.focus {
        FocusPane::Queue => {
            let last = app.visible_queue().len().saturating_sub(1);
            let rows = page_rows_for(layout.queue_list);
            let target = match jump {
                Jump::Home => 0,
                Jump::End => last,
                Jump::Page(dir) => {
                    offset_index(app.selected_queue, last, dir.saturating_mul(rows as i32))
                }
            };
            reduce(
                app,
                Action::SelectIndex {
                    pane: FocusPane::Queue,
                    index: target,
                },
            );
        }
        pane => {
            let (current, last, rows) = match pane {
                FocusPane::Local => (
                    app.selected_local,
                    app.visible_local().len().saturating_sub(1),
                    page_rows_for(layout.local_list),
                ),
                FocusPane::Remote => (
                    app.selected_remote,
                    app.visible_remote().len().saturating_sub(1),
                    page_rows_for(layout.remote_list),
                ),
                FocusPane::Queue => unreachable!(),
            };
            let index = match jump {
                Jump::Home => 0,
                Jump::End => last,
                Jump::Page(dir) => offset_index(current, last, dir.saturating_mul(rows as i32)),
            };
            reduce(app, Action::SelectIndex { pane, index });
        }
    }
}

#[cfg(test)]
mod new_file_tests {
    use std::time::Duration;

    use super::*;
    use crate::session::test_runtime;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use dd_ftp_app::{ChoicePromptKind, PromptKind, TextPromptKind};
    use dd_ftp_core::EntryKind;

    fn unique_temp(prefix: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn local_file(name: &str, path: &std::path::Path, kind: EntryKind) -> dd_ftp_core::FileEntry {
        dd_ftp_core::FileEntry {
            name: name.to_string(),
            path: path.display().to_string(),
            kind,
            size: 0,
            modified: None,
            permissions: None,
        }
    }

    #[tokio::test]
    async fn new_file_keeps_bytes_when_the_name_exists_or_appears() {
        let dir = unique_temp("dd_ftp_new_file");
        let keep = dir.join("keep.txt");
        std::fs::write(&keep, b"exact-bytes").unwrap();
        let mut app = AppState::default();
        app.set_focus(FocusPane::Local);
        app.local_cwd = dir.to_string_lossy().into_owned();
        app.local_entries = vec![
            local_file(".", &dir, EntryKind::Directory),
            local_file("keep.txt", &keep, EntryKind::File),
        ];
        let (mut runtime, mut rx) = test_runtime();
        crate::fs_ops::create_file(&mut app, &mut runtime, "keep.txt");
        assert!(runtime.in_flight.is_none());
        assert!(matches!(
            app.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::CreateCollision))
        ));
        assert_eq!(app.prompt_target.as_deref(), Some("keep.txt"));
        assert_eq!(
            app.selected_local_entry().map(|entry| entry.name.as_str()),
            Some("keep.txt")
        );
        assert_eq!(std::fs::read(&keep).unwrap(), b"exact-bytes");

        let layout = LayoutMap::default();
        super::handle_key(
            &mut app,
            &mut runtime,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
            &layout,
        )
        .unwrap();
        assert!(matches!(
            app.prompt_kind,
            Some(PromptKind::Text(TextPromptKind::CreateFile))
        ));
        assert_eq!(app.prompt_value.value, "keep.txt");
        assert_eq!(app.prompt_value.anchor, Some(0));
        assert_eq!(std::fs::read(&keep).unwrap(), b"exact-bytes");

        reduce(&mut app, Action::CancelPrompt);
        app.local_entries.retain(|entry| entry.name != "keep.txt");
        crate::fs_ops::create_file(&mut app, &mut runtime, "keep.txt");
        assert!(runtime.in_flight.is_none());
        assert!(matches!(
            app.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::CreateCollision))
        ));
        assert_eq!(std::fs::read(&keep).unwrap(), b"exact-bytes");

        reduce(&mut app, Action::CancelPrompt);
        crate::fs_ops::create_file(&mut app, &mut runtime, "fresh.txt");
        assert!(runtime.in_flight.is_some());
        let msg = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("create finished")
            .expect("create message");
        match &msg {
            crate::session::IoMessage::FsDone { result, .. } => {
                assert!(result.is_ok(), "{result:?}");
            }
            _ => panic!("expected FsDone"),
        }
        crate::session::handle_io_message(&mut app, &mut runtime, msg);
        assert_eq!(std::fs::read(dir.join("fresh.txt")).unwrap(), b"");
        assert_eq!(std::fs::read(&keep).unwrap(), b"exact-bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn replace_confirm_overwrites_and_cancel_keeps_bytes() {
        let dir = unique_temp("dd_ftp_new_file_replace");
        let keep = dir.join("keep.txt");
        std::fs::write(&keep, b"exact-bytes").unwrap();
        let mut app = AppState::default();
        app.set_focus(FocusPane::Local);
        app.local_cwd = dir.to_string_lossy().into_owned();
        app.local_entries = vec![local_file("keep.txt", &keep, dd_ftp_core::EntryKind::File)];
        let (mut runtime, mut rx) = test_runtime();
        let layout = LayoutMap::default();
        crate::fs_ops::create_file(&mut app, &mut runtime, "keep.txt");
        super::handle_key(
            &mut app,
            &mut runtime,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &layout,
        )
        .unwrap();
        assert!(app.prompt_kind.is_none());
        assert_eq!(std::fs::read(&keep).unwrap(), b"exact-bytes");

        crate::fs_ops::create_file(&mut app, &mut runtime, "keep.txt");
        super::handle_key(
            &mut app,
            &mut runtime,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE),
            &layout,
        )
        .unwrap();
        assert!(matches!(
            app.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::CreateReplace))
        ));
        assert_eq!(std::fs::read(&keep).unwrap(), b"exact-bytes");
        assert!(runtime.in_flight.is_none());

        super::handle_key(
            &mut app,
            &mut runtime,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE),
            &layout,
        )
        .unwrap();
        assert!(runtime.in_flight.is_some());
        let msg = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("replace finished")
            .expect("replace message");
        match &msg {
            crate::session::IoMessage::FsDone { result, .. } => {
                assert!(result.is_ok(), "{result:?}");
            }
            _ => panic!("expected FsDone"),
        }
        crate::session::handle_io_message(&mut app, &mut runtime, msg);
        assert_eq!(std::fs::read(&keep).unwrap(), b"");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod site_retry_tests {
    use std::time::Duration;

    use super::*;
    use crate::session::{test_runtime, InFlight};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use dd_ftp_app::{ChoicePromptKind, FocusPane, PendingFile, PromptKind};
    use dd_ftp_core::{
        ConnectionInfo, EntryKind, FileEntry, Protocol, TransferDirection, TransferJob,
    };

    fn unique_temp(prefix: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn site(name: &str, host: &str, port: u16, protocol: Protocol, user: &str) -> ConnectionInfo {
        ConnectionInfo {
            name: name.into(),
            host: host.into(),
            port,
            protocol,
            username: user.into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/".into(),
        }
    }

    fn press(app: &mut AppState, runtime: &mut crate::session::Runtime, code: KeyCode) {
        super::handle_key(
            app,
            runtime,
            KeyEvent::new(code, KeyModifiers::NONE),
            &dd_ftp_ui::LayoutMap::default(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn retry_stays_on_the_original_site_and_rechecks_before_write() {
        let dir = unique_temp("dd_ftp_site_retry");
        let source = dir.join("move.txt");
        std::fs::write(&source, b"exact-bytes").unwrap();
        let prod = site("prod", "a.example", 22, Protocol::Sftp, "ada");
        let backup = site("backup", "b.example", 22, Protocol::Sftp, "bea");
        let other = site("", "c.example", 21, Protocol::Ftp, "cy");

        let mut move_job = TransferJob::new(
            source.to_string_lossy().to_string(),
            "/pub/move.txt",
            TransferDirection::Upload,
        );
        move_job.delete_source = true;
        move_job.stamp_site(&prod);
        move_job.last_error = Some("move failed".into());

        let mut other_job = TransferJob::new(
            source.to_string_lossy().to_string(),
            "/pub/other.txt",
            TransferDirection::Upload,
        );
        other_job.delete_source = true;
        other_job.stamp_site(&other);

        let mut app = AppState {
            connected: true,
            focus: FocusPane::Queue,
            active_connection: Some(backup),
            ..Default::default()
        };
        app.queue.mark_failed(move_job);
        app.queue.mark_failed(other_job);
        let (mut runtime, mut rx) = test_runtime();

        press(&mut app, &mut runtime, KeyCode::Char('R'));
        assert!(app.queue.pending.is_empty());
        assert!(app.queue.active.is_empty());
        assert_eq!(app.queue.failed.len(), 2);
        assert!(app.status.contains("Reconnect to prod"));
        assert!(app.status.contains("Nothing was transferred"));
        assert!(!app.status.contains("s3cret-value"));
        assert_eq!(std::fs::read(&source).unwrap(), b"exact-bytes");
        assert!(runtime.in_flight.is_none());

        press(&mut app, &mut runtime, KeyCode::Char('A'));
        assert!(app.queue.pending.is_empty());
        assert_eq!(app.queue.failed.len(), 2);
        assert!(app.status.contains("prod (1)"));
        assert!(app.status.contains("cy@c.example:21 (1)"));
        assert!(!app.status.contains("s3cret-value"));
        assert_eq!(std::fs::read(&source).unwrap(), b"exact-bytes");

        app.active_connection = Some(prod);
        app.selected_queue = 0;
        press(&mut app, &mut runtime, KeyCode::Char('R'));
        assert!(
            app.queue.pending.is_empty(),
            "write waits for the conflict check"
        );
        assert!(app.status.contains("Rechecking 1 before write"));
        match &runtime.in_flight {
            Some(InFlight::List { path, .. }) => assert_eq!(path, "/pub"),
            _ => panic!("expected a destination listing before the write"),
        }
        assert_eq!(runtime.pending_scan.len(), 1);
        assert!(runtime.pending_scan[0].delete_source);

        crate::session::handle_drain_list_result(
            &mut app,
            &mut runtime,
            Ok(vec![FileEntry {
                name: "move.txt".into(),
                path: "/pub/move.txt".into(),
                kind: EntryKind::File,
                size: 4,
                modified: None,
                permissions: None,
            }]),
        );
        assert!(matches!(
            app.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::Overwrite))
        ));
        assert!(app.queue.pending.is_empty());
        assert!(app.queue.active.is_empty());
        assert_eq!(std::fs::read(&source).unwrap(), b"exact-bytes");
        assert!(source.exists());
        assert_eq!(app.queue.failed.len(), 1);
        assert_eq!(
            app.queue.failed[0].site.reconnect_label(),
            "cy@c.example:21"
        );

        let _ = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retained_source_retry_does_not_rewrite_the_destination() {
        let dir = unique_temp("dd_ftp_retained");
        let source = dir.join("source-dir");
        std::fs::create_dir(&source).unwrap();
        let kept = dir.join("committed.txt");
        std::fs::write(&kept, b"committed-bytes").unwrap();
        let prod = site("prod", "a.example", 22, Protocol::Sftp, "ada");
        let mut job = TransferJob::new(
            source.to_string_lossy().to_string(),
            "/pub/move.txt",
            TransferDirection::Upload,
        );
        job.delete_source = true;
        job.source_retained = true;
        job.stamp_site(&prod);
        job.last_error = Some(dd_ftp_core::COPIED_SOURCE_RETAINED.into());
        let mut app = AppState {
            connected: true,
            focus: FocusPane::Queue,
            active_connection: Some(prod),
            ..Default::default()
        };
        app.queue.mark_failed(job);
        let (mut runtime, _rx) = test_runtime();

        press(&mut app, &mut runtime, KeyCode::Char('R'));
        assert!(app.queue.pending.is_empty());
        assert!(app.queue.active.is_empty());
        assert!(runtime.pending_scan.is_empty());
        assert!(runtime.in_flight.is_none());
        assert!(source.is_dir());
        assert_eq!(std::fs::read(&kept).unwrap(), b"committed-bytes");
        assert_eq!(app.queue.failed.len(), 1);
        assert!(app.queue.failed[0].source_retained);
        assert!(
            app.status.contains(dd_ftp_core::COPIED_SOURCE_RETAINED),
            "{}",
            app.status
        );
        assert!(!app.status.contains("s3cret-value"));

        press(&mut app, &mut runtime, KeyCode::Char('R'));
        assert!(app.queue.pending.is_empty());
        assert!(runtime.pending_scan.is_empty());
        assert!(runtime.in_flight.is_none());
        assert_eq!(std::fs::read(&kept).unwrap(), b"committed-bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disconnect_during_a_scan_asks_and_cancel_leaves_the_batch() {
        let mut app = AppState {
            connected: true,
            active_connection: Some(site("desk", "files.example", 22, Protocol::Sftp, "ada")),
            ..Default::default()
        };
        app.queue.enqueue(TransferJob::new(
            "/tmp/a.txt",
            "/pub/a.txt",
            TransferDirection::Upload,
        ));
        let (mut runtime, _rx) = test_runtime();
        runtime.pending_scan.push_back(PendingFile::new(
            "/tmp/b.txt",
            "/pub/b.txt",
            TransferDirection::Upload,
        ));
        press(&mut app, &mut runtime, KeyCode::Char('c'));
        assert!(matches!(
            app.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::ConfirmDisconnect))
        ));
        assert!(app.status.contains("Disconnect?"), "{}", app.status);
        assert!(app.status.contains("1 pending"), "{}", app.status);
        assert!(app.status.contains("1 scanning"), "{}", app.status);
        assert_eq!(runtime.pending_scan.len(), 1);
        assert_eq!(app.queue.pending.len(), 1);
        press(&mut app, &mut runtime, KeyCode::Char('n'));
        assert!(app.prompt_kind.is_none());
        assert!(app.connected);
        assert_eq!(runtime.pending_scan.len(), 1);
        assert_eq!(app.queue.pending.len(), 1);
    }

    #[test]
    fn replace_during_a_scan_shows_counts_and_cancel_leaves_the_batch() {
        let live = site("desk", "files.example", 22, Protocol::Sftp, "ada");
        let mut app = AppState {
            connected: true,
            active_connection: Some(live),
            ..Default::default()
        };
        app.queue.enqueue(TransferJob::new(
            "/tmp/a.txt",
            "/pub/a.txt",
            TransferDirection::Upload,
        ));
        let (mut runtime, _rx) = test_runtime();
        runtime.pending_scan.push_back(PendingFile::new(
            "/tmp/b.txt",
            "/pub/b.txt",
            TransferDirection::Upload,
        ));
        crate::session::connect_off_thread(
            &mut app,
            &mut runtime,
            site("other", "other.example", 22, Protocol::Sftp, "bea"),
        );
        assert!(matches!(
            app.prompt_kind,
            Some(PromptKind::Choice(ChoicePromptKind::ReplaceSession))
        ));
        let question = app.prompt_target.clone().unwrap_or_default();
        assert!(question.contains("1 pending"), "{question}");
        assert!(question.contains("1 scanning"), "{question}");
        assert!(question.contains("0 active"), "{question}");
        assert!(runtime.pending_replace.is_some());
        press(&mut app, &mut runtime, KeyCode::Char('n'));
        assert!(runtime.pending_replace.is_none());
        assert!(app.prompt_kind.is_none());
        assert!(app.connected);
        assert_eq!(runtime.pending_scan.len(), 1);
        assert_eq!(app.queue.pending.len(), 1);
    }

    #[test]
    fn filtered_remote_move_names_hidden_marks_and_skips_them() {
        let dir = unique_temp("dd_ftp_filter_move");
        let file = |name: &str, path: &str| FileEntry {
            name: name.into(),
            path: path.into(),
            kind: EntryKind::File,
            size: 4,
            modified: None,
            permissions: None,
        };
        let mut app = AppState {
            connected: true,
            focus: FocusPane::Remote,
            remote_cwd: "/remote".into(),
            local_cwd: dir.display().to_string(),
            remote_entries: vec![
                file("a.txt", "/remote/a.txt"),
                file("b.txt", "/remote/b.txt"),
            ],
            filter_pattern: "b".into(),
            selected_remote: 0,
            ..Default::default()
        };
        app.marked_remote.insert("/remote/a.txt".into());
        let (mut runtime, _rx) = test_runtime();
        press(&mut app, &mut runtime, KeyCode::Char('M'));
        assert!(
            app.status
                .contains("Moving b.txt. Hidden marks not used (1): a.txt."),
            "{}",
            app.status
        );
        assert!(runtime
            .pending_scan
            .iter()
            .all(|file| !file.remote_path.contains("a.txt")));
        assert!(app
            .queue
            .pending
            .iter()
            .all(|job| !job.remote_path.contains("a.txt") && !job.local_path.contains("a.txt")));
        assert!(app
            .queue
            .pending
            .iter()
            .any(|job| job.remote_path.contains("b.txt")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod theme_overlay_tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ldnddev_theme::PickerRow;
    use ratatui::style::Color;
    use std::path::PathBuf;

    struct RestoreTheme;

    impl Drop for RestoreTheme {
        fn drop(&mut self) {
            let _ = dd_ftp_ui::reload_theme();
        }
    }

    fn body_hex() -> String {
        match dd_ftp_ui::cached_theme().theme.body_background {
            Color::Rgb(r, g, b) => format!("#{r:02X}{g:02X}{b:02X}"),
            _ => String::new(),
        }
    }

    fn press(app: &mut AppState, code: KeyCode) {
        let (mut runtime, _rx) = crate::session::test_runtime();
        let layout = LayoutMap::default();
        handle_key(
            app,
            &mut runtime,
            KeyEvent::new(code, KeyModifiers::NONE),
            &layout,
        )
        .expect("key");
    }

    #[test]
    fn f2_lists_omarchy_themes_and_esc_reverts() {
        let _theme = dd_ftp_ui::lock_theme_cache();
        let _restore = RestoreTheme;
        let dir = std::env::temp_dir().join(format!(
            "dd_ftp_omarchy_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let _cleanup = scopeguard_dir(&dir);
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../ldnddev_theme/tests/fixtures/omarchy/tokyo-night/colors.toml");
        std::fs::create_dir_all(dir.join("stock/tokyo-night")).expect("mkdir");
        std::fs::copy(&src, dir.join("stock/tokyo-night/colors.toml")).expect("copy");
        std::fs::create_dir_all(dir.join("state/theme")).expect("state");
        std::fs::write(dir.join("state/theme.name"), "tokyo-night\n").expect("name");
        std::fs::copy(&src, dir.join("state/theme/colors.toml")).expect("current");

        dd_ftp_ui::apply_live_theme(&ldnddev_theme::Palette::builtin());
        let mut app = AppState {
            omarchy_paths: ldnddev_theme::OmarchyPaths::from_root(&dir),
            ..Default::default()
        };
        let before = body_hex();

        press(&mut app, KeyCode::F(2));
        assert!(app.show_settings);
        assert_eq!(app.settings_page, dd_ftp_app::SETTINGS_THEMES);
        assert!(app.theme_picker.is_some());
        assert!(app.theme_editor.is_none());
        let picker = app.theme_picker.as_ref().expect("picker");
        assert!(matches!(
            picker.rows.get(picker.selected),
            Some(PickerRow::Custom)
        ));
        assert_eq!(picker.save_target, ldnddev_theme::ThemeSaveTarget::Global);

        press(&mut app, KeyCode::Enter);
        assert_eq!(body_hex(), before);

        press(&mut app, KeyCode::Char('g'));
        assert_eq!(body_hex(), "#1A1B26");
        let selected_before_page = app.theme_picker.as_ref().expect("picker").selected;
        press(&mut app, KeyCode::PageDown);
        assert_eq!(
            app.theme_picker.as_ref().expect("picker").selected,
            selected_before_page
        );

        press(&mut app, KeyCode::Char('t'));
        assert_eq!(
            app.theme_picker.as_ref().expect("picker").save_target,
            ldnddev_theme::ThemeSaveTarget::Local
        );
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(
            app.theme_picker.as_ref().expect("picker").save_target,
            ldnddev_theme::ThemeSaveTarget::Global
        );

        press(&mut app, KeyCode::Tab);
        assert_eq!(app.settings_page, dd_ftp_app::SETTINGS_SESSION);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.settings_field, dd_ftp_app::SettingsField::Workers);
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.settings_page, dd_ftp_app::SETTINGS_HELP);
        press(&mut app, KeyCode::Esc);
        assert!(!app.show_settings);
        assert_eq!(body_hex(), before);

        press(&mut app, KeyCode::F(1));
        assert!(app.show_settings);
        assert_eq!(app.settings_page, dd_ftp_app::SETTINGS_THEMES);
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(body_hex(), "#1A1B26");
        press(&mut app, KeyCode::Char('e'));
        assert!(app.theme_editor.is_some());
        assert!(app.theme_picker.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(app.show_settings);
        assert!(app.theme_editor.is_none());
        assert!(app.theme_picker.is_some());
        press(&mut app, KeyCode::F(1));
        assert!(!app.show_settings);
        assert!(app.theme_picker.is_none());
        assert_eq!(body_hex(), before);

        press(&mut app, KeyCode::F(2));
        assert!(app.show_settings);
        press(&mut app, KeyCode::F(2));
        assert!(!app.show_settings);
        assert_eq!(body_hex(), before);

        press(&mut app, KeyCode::F(3));
        assert!(app.show_settings);
        assert_eq!(app.settings_page, dd_ftp_app::SETTINGS_SESSION);
        assert!(app.theme_picker.is_some() || app.theme_editor.is_some());
        press(&mut app, KeyCode::F(3));
        assert!(app.show_settings);
        assert_eq!(app.settings_page, dd_ftp_app::SETTINGS_SESSION);
        let workers = app.worker_max_concurrency;
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Right);
        assert_ne!(app.settings_workers, workers);
        assert_eq!(app.worker_max_concurrency, workers);
        press(&mut app, KeyCode::Esc);
        assert!(!app.show_settings);
        assert_eq!(app.worker_max_concurrency, workers);
        assert_eq!(body_hex(), before);
    }

    #[test]
    fn ctrl_q_quits_from_the_sheet_and_bare_q_does_not() {
        let mut app = AppState {
            omarchy_paths: ldnddev_theme::OmarchyPaths::from_root(std::path::Path::new(
                "/nonexistent/dd_ftp_sheet",
            )),
            ..Default::default()
        };
        press(&mut app, KeyCode::F(1));
        assert!(app.show_settings);
        let (mut runtime, _rx) = crate::session::test_runtime();
        let layout = LayoutMap::default();
        let stayed = handle_key(
            &mut app,
            &mut runtime,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            &layout,
        )
        .expect("q");
        assert_eq!(stayed, LoopControl::Continue);
        assert!(app.show_settings);
        let quit = handle_key(
            &mut app,
            &mut runtime,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL),
            &layout,
        )
        .expect("ctrl+q");
        assert_eq!(quit, LoopControl::Quit);
    }

    #[test]
    fn f1_closes_and_reverts_a_nudged_color() {
        let _theme = dd_ftp_ui::lock_theme_cache();
        let _restore = RestoreTheme;
        dd_ftp_ui::apply_live_theme(&ldnddev_theme::Palette::builtin());
        let mut app = AppState {
            omarchy_paths: ldnddev_theme::OmarchyPaths::from_root(std::path::Path::new(
                "/nonexistent/dd_ftp_sheet",
            )),
            ..Default::default()
        };
        let before = body_hex();
        press(&mut app, KeyCode::F(1));
        assert!(app.theme_editor.is_some());
        assert!(app.theme_picker.is_none());
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('+'));
        assert_ne!(body_hex(), before);
        press(&mut app, KeyCode::F(1));
        assert!(!app.show_settings);
        assert_eq!(body_hex(), before);
    }

    struct RmDir(PathBuf);

    fn scopeguard_dir(path: &std::path::Path) -> RmDir {
        std::fs::create_dir_all(path).expect("tmpdir");
        RmDir(path.to_path_buf())
    }

    impl Drop for RmDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
