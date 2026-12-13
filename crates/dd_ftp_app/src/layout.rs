//! Shared path, width, and size formatting for both clients.

use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Display width in terminal cells.
pub fn cell_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Fit `text` into `max_width` cells, keeping the tail after a one-cell ellipsis.
///
/// The tail is what makes `report-v1.pdf` and `report-v2.pdf` stay distinct.
pub fn fit_cells(text: &str, max_width: usize) -> String {
    if cell_width(text) <= max_width {
        return text.to_string();
    }
    const ELLIPSIS: char = '…';
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return ELLIPSIS.to_string();
    }
    let budget = max_width - 1;
    let mut width = 0usize;
    let mut start = text.len();
    for (index, ch) in text.char_indices().rev() {
        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + ch_width > budget {
            break;
        }
        width += ch_width;
        start = index;
    }
    format!("{ELLIPSIS}{}", &text[start..])
}

/// Readable size, matching the terminal columns: `B` is omitted, then K/M/G/T.
pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        return bytes.to_string();
    }
    let (scaled, label) = if bytes >= 1024u64.pow(4) {
        (bytes as f64 / 1024f64.powi(4), "T")
    } else if bytes >= 1024u64.pow(3) {
        (bytes as f64 / 1024f64.powi(3), "G")
    } else if bytes >= 1024u64.pow(2) {
        (bytes as f64 / 1024f64.powi(2), "M")
    } else {
        (bytes as f64 / 1024.0, "K")
    };
    if scaled >= 10.0 {
        format!("{scaled:.0}{label}")
    } else {
        format!("{scaled:.1}{label}")
    }
}

pub fn format_modified(modified: Option<DateTime<Utc>>) -> String {
    modified
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// Parent directory, or `None` at the filesystem root and for `.`.
pub fn parent_dir(path: &str) -> Option<PathBuf> {
    let parent = Path::new(path).parent()?;
    if parent.as_os_str().is_empty() {
        None
    } else {
        Some(parent.to_path_buf())
    }
}

/// When `target` is a strict ancestor of `source`, the next component of `source`.
pub fn child_between(source: &str, target: &str) -> Option<String> {
    let mut parts = Path::new(source).components();
    for part in Path::new(target).components() {
        if parts.next() != Some(part) {
            return None;
        }
    }
    match parts.next() {
        Some(Component::Normal(name)) => Some(name.to_string_lossy().into_owned()),
        _ => None,
    }
}

/// Last path component of a remote path. `/` has none.
pub fn remote_leaf(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let name = trimmed.rsplit('/').next().unwrap_or("");
    if name.is_empty() || name == "." || name == ".." {
        None
    } else {
        Some(name.to_string())
    }
}

/// Startup directory. A missing, empty, or `.` saved path is the process directory.
pub fn resolve_startup_cwd(saved: Option<&str>, current: &Path) -> PathBuf {
    let Some(saved) = saved
        .map(str::trim)
        .filter(|saved| !saved.is_empty() && *saved != ".")
    else {
        return current.to_path_buf();
    };
    let path = Path::new(saved);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        current.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{reduce, Action, AppState, SelectPolicy};
    use dd_ftp_core::{EntryKind, FileEntry};

    #[test]
    fn long_pdf_names_keep_distinct_tails() {
        let v1 = fit_cells("long-filename-for-report-v1.pdf", 12);
        let v2 = fit_cells("long-filename-for-report-v2.pdf", 12);
        assert_ne!(v1, v2);
        assert!(v1.ends_with("v1.pdf"), "{v1}");
        assert!(v2.ends_with("v2.pdf"), "{v2}");
        assert!(v1.starts_with('…'));
        assert!(cell_width(&v1) <= 12);
        assert!(cell_width(&v2) <= 12);
    }

    #[test]
    fn wide_characters_count_as_two_cells() {
        assert_eq!(cell_width("你"), 2);
        assert_eq!(fit_cells("你好世界", 3), "…界");
    }

    #[test]
    fn size_units_match_the_terminal() {
        assert_eq!(format_size(0), "0");
        assert_eq!(format_size(1023), "1023");
        assert_eq!(format_size(1536), "1.5K");
        assert_eq!(format_size(12 * 1024), "12K");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0M");
    }

    #[test]
    fn parent_stops_at_root_and_dot() {
        assert_eq!(parent_dir("/tmp/a").unwrap(), Path::new("/tmp"));
        assert!(parent_dir("/").is_none());
        assert!(parent_dir(".").is_none());
    }

    #[test]
    fn child_between_is_the_directory_just_left() {
        assert_eq!(
            child_between("/work/a/b/c", "/work/a/b").as_deref(),
            Some("c")
        );
        assert_eq!(child_between("/work/a/b", "/work/a").as_deref(), Some("b"));
        assert_eq!(child_between("/work/a", "/work/a/b"), None);
        assert_eq!(child_between("/work/a", "/work/a"), None);
        assert_eq!(child_between("/work/a", "/other"), None);
    }

    #[test]
    fn startup_cwd_uses_the_process_directory() {
        let current = Path::new("/work/project");
        assert_eq!(resolve_startup_cwd(None, current), current);
        assert_eq!(resolve_startup_cwd(Some(""), current), current);
        assert_eq!(resolve_startup_cwd(Some("."), current), current);
        assert_eq!(resolve_startup_cwd(Some("."), current), current);
        assert_eq!(
            resolve_startup_cwd(Some("saved"), current),
            Path::new("/work/project/saved")
        );
        assert_eq!(
            resolve_startup_cwd(Some("/var/ftp"), current),
            Path::new("/var/ftp")
        );
    }

    #[test]
    fn listing_selects_the_preferred_child_name() {
        let mut state = AppState {
            prefer_local_name: Some("b".into()),
            ..Default::default()
        };
        reduce(
            &mut state,
            Action::SetLocalEntries {
                entries: vec![dir("."), dir(".."), dir("a"), dir("b")],
                select: SelectPolicy::PreserveName,
            },
        );
        assert_eq!(state.selected_local_entry().unwrap().name, "b");
        assert!(state.prefer_local_name.is_none());
    }

    fn dir(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: name.to_string(),
            kind: EntryKind::Directory,
            size: 0,
            modified: None,
            permissions: None,
        }
    }
}
