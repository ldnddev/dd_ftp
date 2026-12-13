use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::connection::{ConnectionInfo, Protocol};

/// Site a transfer was queued against. No password. Bookmark is display only.
/// Identity is the worker-pool tuple: protocol, host, port, username, key path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSite {
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub private_key: Option<String>,
    #[serde(default)]
    pub bookmark: String,
}

impl Default for JobSite {
    fn default() -> Self {
        Self {
            protocol: Protocol::Sftp,
            host: String::new(),
            port: 22,
            username: String::new(),
            private_key: None,
            bookmark: String::new(),
        }
    }
}

impl JobSite {
    pub fn from_connection(info: &ConnectionInfo) -> Self {
        Self {
            protocol: info.protocol,
            host: info.host.clone(),
            port: info.port,
            username: info.username.clone(),
            private_key: info.private_key.clone(),
            bookmark: info.name.clone(),
        }
    }

    pub fn same_site(&self, info: &ConnectionInfo) -> bool {
        self.same_identity(&Self::from_connection(info))
    }

    pub fn same_identity(&self, other: &JobSite) -> bool {
        self.protocol == other.protocol
            && self.host == other.host
            && self.port == other.port
            && self.username == other.username
            && self.private_key == other.private_key
    }

    /// Bookmark when it is set, otherwise `user@host:port`.
    pub fn reconnect_label(&self) -> String {
        let bookmark = self.bookmark.trim();
        if !bookmark.is_empty() {
            return bookmark.to_string();
        }
        if self.username.is_empty() {
            format!("{}:{}", self.host, self.port)
        } else {
            format!("{}@{}:{}", self.username, self.host, self.port)
        }
    }
}

/// `Reconnect to prod` or `Reconnect to prod (2), bea@other:21 (1)`.
pub fn reconnect_offer(sites: &[JobSite]) -> String {
    let mut groups: Vec<(JobSite, usize)> = Vec::new();
    for site in sites {
        if let Some(group) = groups
            .iter_mut()
            .find(|(existing, _)| existing.same_identity(site))
        {
            group.1 += 1;
        } else {
            groups.push((site.clone(), 1));
        }
    }
    let show_counts = groups.len() > 1 || groups.first().is_some_and(|(_, count)| *count > 1);
    let parts: Vec<String> = groups
        .iter()
        .map(|(site, count)| {
            if show_counts {
                format!("{} ({count})", site.reconnect_label())
            } else {
                site.reconnect_label()
            }
        })
        .collect();
    format!("Reconnect to {}", parts.join(", "))
}

pub fn retry_status(recheck: usize, refused: &[JobSite]) -> String {
    if recheck == 0 {
        if refused.is_empty() {
            return "No failed transfer to retry".to_string();
        }
        return format!("{}. Nothing was transferred.", reconnect_offer(refused));
    }
    if refused.is_empty() {
        return format!("Rechecking {recheck} before write.");
    }
    format!(
        "Rechecking {recheck} before write. {}.",
        reconnect_offer(refused)
    )
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum TransferDirection {
    Upload,
    Download,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum TransferStatus {
    Pending,
    Active,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferJob {
    pub id: Uuid,
    pub local_path: String,
    pub remote_path: String,
    pub direction: TransferDirection,
    pub size_bytes: Option<u64>,
    pub transferred_bytes: u64,
    pub status: TransferStatus,
    pub retries: u8,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_error: Option<String>,
    /// After a successful transfer, delete the source (move).
    pub delete_source: bool,
    /// After a successful download, open the local file in $EDITOR and upload on change.
    pub edit_after: bool,
    /// The copy is in place and the move source is still there. A retry only deletes it.
    #[serde(default)]
    pub source_retained: bool,
    /// Stamped at enqueue. Missing on older values, which match no live connection.
    #[serde(default)]
    pub site: JobSite,
}

impl TransferJob {
    pub fn new(
        local_path: impl Into<String>,
        remote_path: impl Into<String>,
        direction: TransferDirection,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            local_path: local_path.into(),
            remote_path: remote_path.into(),
            direction,
            size_bytes: None,
            transferred_bytes: 0,
            status: TransferStatus::Pending,
            retries: 0,
            created_at: now,
            updated_at: now,
            last_error: None,
            delete_source: false,
            edit_after: false,
            source_retained: false,
            site: JobSite::default(),
        }
    }

    pub fn stamp_site(&mut self, info: &ConnectionInfo) {
        self.site = JobSite::from_connection(info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, host: &str, user: &str) -> ConnectionInfo {
        ConnectionInfo {
            name: name.into(),
            host: host.into(),
            port: 22,
            protocol: Protocol::Sftp,
            username: user.into(),
            password: Some("s3cret-value".into()),
            private_key: None,
            initial_path: "/".into(),
        }
    }

    #[test]
    fn same_site_ignores_password_and_bookmark() {
        let prod = info("prod", "a.example", "ada");
        let mut other_label = prod.clone();
        other_label.name = "other".into();
        other_label.password = Some("different".into());
        other_label.initial_path = "/var".into();
        let site = JobSite::from_connection(&prod);
        assert!(site.same_site(&other_label));
        assert_eq!(site.reconnect_label(), "prod");
        let rendered = format!("{site:?}");
        assert!(!rendered.contains("s3cret-value"));
        assert!(!rendered.contains("different"));

        let mut other_host = prod.clone();
        other_host.host = "b.example".into();
        assert!(!site.same_site(&other_host));

        let mut keyed = prod.clone();
        keyed.private_key = Some("/keys/id".into());
        assert!(!site.same_site(&keyed));
    }

    #[test]
    fn label_uses_the_account_when_the_bookmark_is_blank() {
        let mut bare = info("  ", "c.example", "cy");
        bare.port = 21;
        bare.protocol = Protocol::Ftp;
        let site = JobSite::from_connection(&bare);
        assert_eq!(site.reconnect_label(), "cy@c.example:21");
        let mut anon = bare.clone();
        anon.username.clear();
        assert_eq!(
            JobSite::from_connection(&anon).reconnect_label(),
            "c.example:21"
        );
    }

    #[test]
    fn retry_status_groups_refused_sites_and_hides_the_password() {
        let prod = JobSite::from_connection(&info("prod", "a.example", "ada"));
        let mut other = JobSite::from_connection(&info("", "b.example", "bea"));
        other.port = 21;
        other.protocol = Protocol::Ftp;
        let status = retry_status(0, &[prod.clone(), prod.clone(), other]);
        assert_eq!(
            status,
            "Reconnect to prod (2), bea@b.example:21 (1). Nothing was transferred."
        );
        assert!(!status.contains("s3cret-value"));
        assert_eq!(
            retry_status(1, &[prod]),
            "Rechecking 1 before write. Reconnect to prod."
        );
        assert_eq!(retry_status(0, &[]), "No failed transfer to retry");
        assert!(!JobSite::default().same_site(&info("prod", "a.example", "ada")));
    }
}
