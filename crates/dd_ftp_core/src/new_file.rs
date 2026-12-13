//! Stable sentences for a New File that must not truncate an existing name.
//!
//! Protocol crates return these strings. The terminal and the window turn them
//! into the collision prompt or the "nothing was written" status.

pub const NEW_FILE_EXISTS_PREFIX: &str = "NEW_FILE_EXISTS:";
pub const NEW_FILE_UNPROVEN_PREFIX: &str = "NEW_FILE_UNPROVEN:";

pub fn new_file_exists(name: &str) -> String {
    format!("{NEW_FILE_EXISTS_PREFIX} {name}")
}

pub fn new_file_unproven(name: &str, reason: &str) -> String {
    format!("{NEW_FILE_UNPROVEN_PREFIX} {name}: {reason}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewFileFailure {
    Exists(String),
    Unproven { name: String, reason: String },
}

pub fn parse_new_file_failure(err: &str) -> Option<NewFileFailure> {
    let err = err.trim();
    if let Some(rest) = err.strip_prefix(NEW_FILE_EXISTS_PREFIX) {
        let name = rest.trim();
        if name.is_empty() {
            None
        } else {
            Some(NewFileFailure::Exists(name.to_string()))
        }
    } else if let Some(rest) = err.strip_prefix(NEW_FILE_UNPROVEN_PREFIX) {
        let rest = rest.trim();
        if rest.is_empty() {
            return None;
        }
        let (name, reason) = match rest.split_once(':') {
            Some((name, reason)) => (name.trim(), reason.trim()),
            None => (rest, "listing failed"),
        };
        if name.is_empty() {
            None
        } else {
            Some(NewFileFailure::Unproven {
                name: name.to_string(),
                reason: reason.to_string(),
            })
        }
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_exists_and_unproven_and_ignores_other_errors() {
        assert_eq!(
            parse_new_file_failure(&new_file_exists("keep.txt")),
            Some(NewFileFailure::Exists("keep.txt".into()))
        );
        assert_eq!(
            parse_new_file_failure(&new_file_unproven("keep.txt", "list failed")),
            Some(NewFileFailure::Unproven {
                name: "keep.txt".into(),
                reason: "list failed".into(),
            })
        );
        assert_eq!(parse_new_file_failure("FTP create file failed"), None);
        assert_eq!(parse_new_file_failure("  "), None);
    }
}
