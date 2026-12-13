//! One New File decision for the terminal and the window.
//!
//! Local and SFTP can fail the open when the name appears. FTP cannot: a missing
//! or failed listing means do not `STOR`.

use dd_ftp_core::Protocol;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateTarget {
    Local,
    Sftp,
    Ftp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewFilePlan {
    /// Open with an exclusive create. The filesystem or SFTP server is the proof.
    Exclusive,
    /// FTP only, and only when a listing just proved the name is absent.
    StorEmpty,
    /// The name is already present. Ask before any write.
    Collision,
    /// FTP could not prove the name is free. Do not write.
    Unproven,
}

impl NewFilePlan {
    pub fn writes(self) -> bool {
        matches!(self, Self::Exclusive | Self::StorEmpty)
    }
}

pub fn create_target_for_protocol(protocol: Protocol) -> CreateTarget {
    match protocol {
        Protocol::Sftp => CreateTarget::Sftp,
        Protocol::Ftp | Protocol::Ftps => CreateTarget::Ftp,
    }
}

/// `name_present` is `Some(true)` when the current listing or a local stat sees
/// the name, `Some(false)` when that check says it is absent, and `None` when
/// the check could not be made.
pub fn plan_new_file(target: CreateTarget, name_present: Option<bool>) -> NewFilePlan {
    if name_present == Some(true) {
        return NewFilePlan::Collision;
    }
    match target {
        CreateTarget::Local | CreateTarget::Sftp => NewFilePlan::Exclusive,
        CreateTarget::Ftp => match name_present {
            Some(false) => NewFilePlan::StorEmpty,
            _ => NewFilePlan::Unproven,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_never_writes_a_collision_or_an_unproven_ftp_name() {
        let cases = [
            (CreateTarget::Local, Some(true), NewFilePlan::Collision),
            (CreateTarget::Local, Some(false), NewFilePlan::Exclusive),
            (CreateTarget::Local, None, NewFilePlan::Exclusive),
            (CreateTarget::Sftp, Some(true), NewFilePlan::Collision),
            (CreateTarget::Sftp, Some(false), NewFilePlan::Exclusive),
            (CreateTarget::Sftp, None, NewFilePlan::Exclusive),
            (CreateTarget::Ftp, Some(true), NewFilePlan::Collision),
            (CreateTarget::Ftp, Some(false), NewFilePlan::StorEmpty),
            (CreateTarget::Ftp, None, NewFilePlan::Unproven),
        ];
        for (target, present, want) in cases {
            let plan = plan_new_file(target, present);
            assert_eq!(plan, want, "{target:?} {present:?}");
            assert_eq!(
                plan.writes(),
                matches!(want, NewFilePlan::Exclusive | NewFilePlan::StorEmpty)
            );
        }
        assert!(!NewFilePlan::Collision.writes());
        assert!(!NewFilePlan::Unproven.writes());
        assert_eq!(
            create_target_for_protocol(Protocol::Ftps),
            CreateTarget::Ftp
        );
        assert_eq!(
            create_target_for_protocol(Protocol::Sftp),
            CreateTarget::Sftp
        );
    }
}
