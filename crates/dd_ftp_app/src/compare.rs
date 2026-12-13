use std::collections::HashMap;

use dd_ftp_core::FileEntry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareBadge {
    LocalOnly,
    RemoteOnly,
    Equal,
    Differ,
    /// More than one name folds to the same letters, or the two sides differ only by case.
    Ambiguous,
    /// A file and a directory (or other kinds) share a name. Not a content match.
    TypeMismatch,
}

/// `[=]` is size and timestamp only. Equal size with different bytes stays `[=]`.
pub const EQUAL_MEANS: &str = "[=] matches size and timestamp, not contents";

impl CompareBadge {
    pub fn label(self) -> &'static str {
        match self {
            CompareBadge::LocalOnly => "[L]",
            CompareBadge::RemoteOnly => "[R]",
            CompareBadge::Equal => "[=]",
            CompareBadge::Differ => "[≠]",
            CompareBadge::Ambiguous => "[?]",
            CompareBadge::TypeMismatch => "[T]",
        }
    }
}

/// Differences-only hides metadata matches. Every other row stays, including rows with no badge.
pub fn row_visible(badge: Option<CompareBadge>, differences_only: bool) -> bool {
    if !differences_only {
        return true;
    }
    !matches!(badge, Some(CompareBadge::Equal))
}

#[derive(Debug, Clone, Copy)]
pub enum NameHit<'a> {
    Missing,
    One(&'a FileEntry),
    Ambiguous,
}

/// Case-folded groups, skipping `.` / `..`. Two names that fold together stay a group.
pub struct NameIndex<'a> {
    groups: HashMap<String, Vec<&'a FileEntry>>,
}

impl<'a> NameIndex<'a> {
    pub fn get(&self, name: &str) -> NameHit<'a> {
        if name == "." || name == ".." {
            return NameHit::Missing;
        }
        match self
            .groups
            .get(&name.to_ascii_lowercase())
            .map(Vec::as_slice)
        {
            None | Some([]) => NameHit::Missing,
            Some([one]) => NameHit::One(one),
            Some(_) => NameHit::Ambiguous,
        }
    }
}

pub fn index_by_name(entries: &[FileEntry]) -> NameIndex<'_> {
    let mut groups: HashMap<String, Vec<&FileEntry>> = HashMap::new();
    for entry in entries {
        if entry.name == "." || entry.name == ".." {
            continue;
        }
        groups
            .entry(entry.name.to_ascii_lowercase())
            .or_default()
            .push(entry);
    }
    NameIndex { groups }
}

pub fn classify_compare_indexed(
    name: &str,
    local: &NameIndex<'_>,
    remote: &NameIndex<'_>,
) -> Option<CompareBadge> {
    if name == "." || name == ".." {
        return None;
    }
    match (local.get(name), remote.get(name)) {
        (NameHit::Ambiguous, _) | (_, NameHit::Ambiguous) => Some(CompareBadge::Ambiguous),
        (NameHit::One(left), NameHit::One(right)) => Some(classify_pair(left, right)),
        (NameHit::One(_), NameHit::Missing) => Some(CompareBadge::LocalOnly),
        (NameHit::Missing, NameHit::One(_)) => Some(CompareBadge::RemoteOnly),
        (NameHit::Missing, NameHit::Missing) => None,
    }
}

fn classify_pair(left: &FileEntry, right: &FileEntry) -> CompareBadge {
    if left.name != right.name {
        return CompareBadge::Ambiguous;
    }
    if left.kind != right.kind {
        return CompareBadge::TypeMismatch;
    }
    if same_meta(left, right) {
        CompareBadge::Equal
    } else {
        CompareBadge::Differ
    }
}

fn same_meta(left: &FileEntry, right: &FileEntry) -> bool {
    if left.size != right.size {
        return false;
    }
    match (left.modified, right.modified) {
        // A missing timestamp is not a match, even when both sides omit it.
        (Some(left_time), Some(right_time)) => left_time.timestamp() == right_time.timestamp(),
        _ => false,
    }
}

/// Classify `name` against both listings. Skips `.` / `..`.
pub fn classify_compare(
    name: &str,
    local: &[FileEntry],
    remote: &[FileEntry],
) -> Option<CompareBadge> {
    if name == "." || name == ".." {
        return None;
    }
    classify_compare_indexed(name, &index_by_name(local), &index_by_name(remote))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use dd_ftp_core::{EntryKind, FileEntry};

    fn fe(name: &str, size: u64, mtime: Option<i64>) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: name.to_string(),
            kind: EntryKind::File,
            size,
            modified: mtime.map(|seconds| Utc.timestamp_opt(seconds, 0).unwrap()),
            permissions: None,
        }
    }

    fn kind(mut entry: FileEntry, kind: EntryKind) -> FileEntry {
        entry.kind = kind;
        entry
    }

    #[test]
    fn same_name_size_mtime_is_equal() {
        let local = vec![fe("a.txt", 10, Some(100))];
        let remote = vec![fe("a.txt", 10, Some(100))];
        assert_eq!(
            classify_compare("a.txt", &local, &remote),
            Some(CompareBadge::Equal)
        );
        assert!(EQUAL_MEANS.contains("size"));
        assert!(EQUAL_MEANS.contains("timestamp"));
        assert!(EQUAL_MEANS.contains("not contents"));
    }

    #[test]
    fn equal_size_and_time_stays_equal_when_bytes_differ() {
        let local = vec![fe("a.txt", 4, Some(100))];
        let remote = vec![fe("a.txt", 4, Some(100))];
        assert_eq!(
            classify_compare("a.txt", &local, &remote),
            Some(CompareBadge::Equal)
        );
    }

    #[test]
    fn mtime_compared_at_second_resolution() {
        let mut local = fe("a.txt", 10, Some(100));
        local.modified = Some(Utc.timestamp_opt(100, 250_000_000).unwrap());
        let mut remote = fe("a.txt", 10, Some(100));
        remote.modified = Some(Utc.timestamp_opt(100, 0).unwrap());
        assert_eq!(
            classify_compare("a.txt", &[local.clone()], &[remote]),
            Some(CompareBadge::Equal)
        );
        let later = fe("a.txt", 10, Some(101));
        assert_eq!(
            classify_compare("a.txt", &[local], &[later]),
            Some(CompareBadge::Differ)
        );
    }

    #[test]
    fn missing_mtime_both_equal_size_is_not_equal() {
        let local = vec![fe("a.txt", 10, None)];
        let remote = vec![fe("a.txt", 10, None)];
        assert_eq!(
            classify_compare("a.txt", &local, &remote),
            Some(CompareBadge::Differ)
        );
    }

    #[test]
    fn same_name_different_size_is_differ() {
        let local = vec![fe("a.txt", 10, Some(100))];
        let remote = vec![fe("a.txt", 20, Some(100))];
        assert_eq!(
            classify_compare("a.txt", &local, &remote),
            Some(CompareBadge::Differ)
        );
    }

    #[test]
    fn local_only_and_remote_only() {
        let local = vec![fe("only-l", 1, None)];
        let remote = vec![fe("only-r", 1, None)];
        assert_eq!(
            classify_compare("only-l", &local, &remote),
            Some(CompareBadge::LocalOnly)
        );
        assert_eq!(
            classify_compare("only-r", &local, &remote),
            Some(CompareBadge::RemoteOnly)
        );
    }

    #[test]
    fn name_match_is_case_insensitive() {
        let local = vec![fe("Foo.TXT", 4, Some(1))];
        let remote = vec![fe("foo.txt", 4, Some(1))];
        assert_eq!(
            classify_compare("Foo.TXT", &local, &remote),
            Some(CompareBadge::Ambiguous)
        );
        assert_eq!(
            classify_compare("foo.txt", &local, &remote),
            Some(CompareBadge::Ambiguous)
        );
        let report = vec![fe("Report", 4, Some(1)), fe("report", 4, Some(1))];
        assert_eq!(
            classify_compare("Report", &report, &[]),
            Some(CompareBadge::Ambiguous)
        );
    }

    #[test]
    fn file_and_directory_with_the_same_name_are_not_equal() {
        let local = vec![fe("box", 4, Some(10))];
        let remote = vec![kind(fe("box", 4, Some(10)), EntryKind::Directory)];
        assert_eq!(
            classify_compare("box", &local, &remote),
            Some(CompareBadge::TypeMismatch)
        );
    }

    #[test]
    fn differences_only_hides_metadata_matches() {
        assert!(!row_visible(Some(CompareBadge::Equal), true));
        assert!(row_visible(Some(CompareBadge::Differ), true));
        assert!(row_visible(Some(CompareBadge::Ambiguous), true));
        assert!(row_visible(Some(CompareBadge::TypeMismatch), true));
        assert!(row_visible(Some(CompareBadge::LocalOnly), true));
        assert!(row_visible(None, true));
        assert!(row_visible(Some(CompareBadge::Equal), false));
    }

    #[test]
    fn skips_dot_and_dotdot() {
        let local = vec![fe(".", 0, None), fe("..", 0, None)];
        let remote = vec![fe(".", 0, None)];
        assert_eq!(classify_compare(".", &local, &remote), None);
        assert_eq!(classify_compare("..", &local, &remote), None);
    }

    #[test]
    fn index_by_name_skips_dots_and_matches_classify() {
        let local = vec![
            fe(".", 0, None),
            fe("a.txt", 10, Some(100)),
            fe("OnlyL", 1, None),
        ];
        let remote = vec![
            fe("..", 0, None),
            fe("A.TXT", 10, Some(100)),
            fe("only-r", 1, None),
        ];
        let local_index = index_by_name(&local);
        let remote_index = index_by_name(&remote);
        assert!(matches!(local_index.get("."), NameHit::Missing));
        assert!(matches!(remote_index.get(".."), NameHit::Missing));
        assert_eq!(
            classify_compare_indexed("a.txt", &local_index, &remote_index),
            classify_compare("a.txt", &local, &remote)
        );
        assert_eq!(
            classify_compare_indexed("a.txt", &local_index, &remote_index),
            Some(CompareBadge::Ambiguous)
        );
        assert_eq!(
            classify_compare_indexed("OnlyL", &local_index, &remote_index),
            Some(CompareBadge::LocalOnly)
        );
    }
}
