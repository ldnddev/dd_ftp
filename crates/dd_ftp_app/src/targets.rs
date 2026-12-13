//! Visible action targets, filter text, queue lines, and leave questions.
//!
//! A mark that the filter hid is named and is not a target. The focused visible
//! row is the target only when no visible mark exists.

use std::collections::HashSet;

use dd_ftp_core::{TransferDirection, TransferJob, TransferStatus, COPIED_SOURCE_RETAINED};

use crate::state::is_dot_or_dotdot;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ActionPlan {
    /// Paths the action will use, in visible order.
    pub targets: Vec<String>,
    /// Names for `targets`, same order.
    pub target_names: Vec<String>,
    /// Names of marked rows the current filter hid. Never used as targets.
    pub hidden_names: Vec<String>,
}

/// `all` and `visible` are `(path, name)` in listing order. `marks` holds paths.
pub fn action_plan(
    all: &[(&str, &str)],
    visible: &[(&str, &str)],
    marks: &HashSet<String>,
    focused: Option<(&str, &str)>,
) -> ActionPlan {
    let visible_paths: HashSet<&str> = visible.iter().map(|(path, _)| *path).collect();
    let mut targets = Vec::new();
    let mut target_names = Vec::new();
    for (path, name) in visible {
        if is_dot_or_dotdot(name) {
            continue;
        }
        if marks.contains(*path) {
            targets.push((*path).to_string());
            target_names.push((*name).to_string());
        }
    }
    if targets.is_empty() {
        if let Some((path, name)) = focused {
            if !is_dot_or_dotdot(name) {
                targets.push(path.to_string());
                target_names.push(name.to_string());
            }
        }
    }
    let mut hidden_names = Vec::new();
    for (path, name) in all {
        if is_dot_or_dotdot(name) {
            continue;
        }
        if marks.contains(*path) && !visible_paths.contains(path) {
            hidden_names.push((*name).to_string());
        }
    }
    ActionPlan {
        targets,
        target_names,
        hidden_names,
    }
}

/// Empty when there is nothing to do, so a caller can leave the previous status.
pub fn action_sentence(verb: &str, plan: &ActionPlan) -> String {
    if plan.target_names.is_empty() {
        return String::new();
    }
    let names = plan.target_names.join(", ");
    if plan.hidden_names.is_empty() {
        format!("{verb} {names}.")
    } else {
        format!(
            "{verb} {names}. Hidden marks not used ({}): {}.",
            plan.hidden_names.len(),
            plan.hidden_names.join(", ")
        )
    }
}

/// `caret` is set while the filter field is open (`█` in the terminal, `_` in the window).
pub fn filter_indicator(pattern: &str, caret: Option<char>, matches: usize) -> String {
    if !pattern.is_empty() && matches == 0 {
        format!("No matches for {pattern}. Esc clears the filter.")
    } else if let Some(caret) = caret {
        format!("Filter: {pattern}{caret}  {matches} matches  Esc clear")
    } else {
        format!("Filter: {pattern}  {matches} matches  Esc clear")
    }
}

pub fn work_question(pending: usize, scanning: usize, active: usize, verb: &str) -> String {
    format!("{verb}? {pending} pending, {scanning} scanning, {active} active. y confirm | n cancel")
}

/// Source path then destination path. The arrow follows the transfer direction.
pub fn transfer_arrow(job: &TransferJob) -> (String, String) {
    match job.direction {
        TransferDirection::Upload => (job.local_path.clone(), job.remote_path.clone()),
        TransferDirection::Download => (job.remote_path.clone(), job.local_path.clone()),
    }
}

pub fn transfer_progress(job: &TransferJob) -> String {
    if let Some(size) = job.size_bytes {
        if size > 0 {
            let pct = ((job.transferred_bytes as f64 / size as f64) * 100.0).clamp(0.0, 100.0);
            let bars_total = 8usize;
            let filled = ((pct / 100.0) * bars_total as f64).round() as usize;
            let empty = bars_total.saturating_sub(filled);
            format!("{}{} {:>3.0}%", "#".repeat(filled), "-".repeat(empty), pct)
        } else {
            "-------- 0%".to_string()
        }
    } else {
        format!("{}B", job.transferred_bytes)
    }
}

/// Cleanup deletes a retained source. It does not start another copy.
pub fn failed_suffix(job: &TransferJob) -> Option<String> {
    if job.status != TransferStatus::Failed {
        return None;
    }
    if job.source_retained
        || job
            .last_error
            .as_deref()
            .is_some_and(|message| message.contains(COPIED_SOURCE_RETAINED))
    {
        Some(format!("{COPIED_SOURCE_RETAINED}  Cleanup"))
    } else {
        let reason = job.last_error.as_deref().unwrap_or("failed");
        Some(format!("failed: {reason}  Retry  Dismiss"))
    }
}

pub fn queue_job_text(job: &TransferJob, source: &str, dest: &str, speed_eta: &str) -> String {
    let direction = match job.direction {
        TransferDirection::Upload => "up",
        TransferDirection::Download => "down",
    };
    let mut line = format!(
        "{direction} {source} -> {dest} [{}] {speed_eta} r{}",
        transfer_progress(job),
        job.retries
    );
    if let Some(suffix) = failed_suffix(job) {
        line.push_str("  ");
        line.push_str(&suffix);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use dd_ftp_core::TransferDirection;

    fn rows<'a>(items: &'a [(&'a str, &'a str)]) -> &'a [(&'a str, &'a str)] {
        items
    }

    #[test]
    fn hidden_mark_is_named_and_the_focused_visible_row_is_the_target() {
        let all = [("a", "a"), ("b", "b"), ("c", "c")];
        let visible = [("b", "b")];
        let mut marks = HashSet::new();
        marks.insert("a".to_string());
        let plan = action_plan(rows(&all), rows(&visible), &marks, Some(("b", "b")));
        assert_eq!(plan.targets, vec!["b".to_string()]);
        assert_eq!(plan.target_names, vec!["b".to_string()]);
        assert_eq!(plan.hidden_names, vec!["a".to_string()]);
        assert_eq!(
            action_sentence("Moving", &plan),
            "Moving b. Hidden marks not used (1): a."
        );
    }

    #[test]
    fn visible_marks_win_over_the_focused_row() {
        let all = [("a", "a"), ("b", "b")];
        let mut marks = HashSet::new();
        marks.insert("a".to_string());
        let plan = action_plan(rows(&all), rows(&all), &marks, Some(("b", "b")));
        assert_eq!(plan.targets, vec!["a".to_string()]);
        assert!(plan.hidden_names.is_empty());
    }

    #[test]
    fn dots_are_not_targets() {
        let all = [(".", "."), ("..", "..")];
        let mut marks = HashSet::new();
        marks.insert(".".to_string());
        let plan = action_plan(rows(&all), rows(&all), &marks, Some((".", ".")));
        assert!(plan.targets.is_empty());
        assert!(action_sentence("Moving", &plan).is_empty());
    }

    #[test]
    fn filter_text_keeps_the_clear_action() {
        assert_eq!(
            filter_indicator("alp", Some('█'), 2),
            "Filter: alp█  2 matches  Esc clear"
        );
        assert_eq!(
            filter_indicator("alp", None, 2),
            "Filter: alp  2 matches  Esc clear"
        );
        assert_eq!(
            filter_indicator("zzz", Some('_'), 0),
            "No matches for zzz. Esc clears the filter."
        );
    }

    #[test]
    fn work_question_includes_the_three_counts() {
        assert_eq!(
            work_question(2, 1, 0, "Quit"),
            "Quit? 2 pending, 1 scanning, 0 active. y confirm | n cancel"
        );
    }

    #[test]
    fn arrow_follows_direction_and_a_retained_source_is_cleanup() {
        let down = TransferJob::new(
            "/tmp/notes.txt",
            "/pub/notes.txt",
            TransferDirection::Download,
        );
        let (source, dest) = transfer_arrow(&down);
        assert_eq!(source, "/pub/notes.txt");
        assert_eq!(dest, "/tmp/notes.txt");
        let up = TransferJob::new(
            "/tmp/notes.txt",
            "/pub/notes.txt",
            TransferDirection::Upload,
        );
        let text = queue_job_text(&up, "/tmp/notes.txt", "/pub/notes.txt", "ETA --:--");
        assert!(
            text.contains("up /tmp/notes.txt -> /pub/notes.txt"),
            "{text}"
        );
        assert!(text.contains("ETA --:--"), "{text}");

        let mut failed = TransferJob::new("/tmp/a", "/pub/a", TransferDirection::Upload);
        failed.status = TransferStatus::Failed;
        failed.last_error = Some("disk full".into());
        let failed_text = queue_job_text(&failed, "/tmp/a", "/pub/a", "ETA --:--");
        assert!(
            failed_text.contains("failed: disk full  Retry  Dismiss"),
            "{failed_text}"
        );

        let mut retained = TransferJob::new("/tmp/a", "/pub/a", TransferDirection::Upload);
        retained.status = TransferStatus::Failed;
        retained.source_retained = true;
        retained.last_error = Some(COPIED_SOURCE_RETAINED.into());
        let cleanup = queue_job_text(&retained, "/tmp/a", "/pub/a", "ETA --:--");
        assert!(
            cleanup.contains("Copied, source retained  Cleanup"),
            "{cleanup}"
        );
        assert!(!cleanup.contains("Retry"), "{cleanup}");
    }
}
