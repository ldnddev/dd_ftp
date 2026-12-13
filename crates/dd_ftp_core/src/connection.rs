use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protocol {
    Sftp,
    Ftp,
    Ftps,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ConnectionInfo {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub protocol: Protocol,
    pub username: String,
    /// Never written by serde. Bookmarks keep this in the keyring, not in TOML.
    #[serde(default, skip_serializing)]
    pub password: Option<String>,
    pub private_key: Option<String>,
    pub initial_path: String,
}

impl std::fmt::Debug for ConnectionInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionInfo")
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("protocol", &self.protocol)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("private_key", &self.private_key)
            .field("initial_path", &self.initial_path)
            .finish()
    }
}

/// Account, host, port, and protocol for the live session.
///
/// The bookmark name is display-only and is not included. Plain FTP uses the
/// words `FTP unencrypted`. The password is never included.
pub fn live_connection_label(info: &ConnectionInfo) -> String {
    let protocol = match info.protocol {
        Protocol::Sftp => "SFTP",
        Protocol::Ftps => "FTPS",
        Protocol::Ftp => "FTP unencrypted",
    };
    format!("{}@{}:{} {protocol}", info.username, info.host, info.port)
}

impl Default for ConnectionInfo {
    fn default() -> Self {
        Self {
            name: "New Site".to_string(),
            host: "127.0.0.1".to_string(),
            port: 22,
            protocol: Protocol::Sftp,
            username: String::new(),
            password: None,
            private_key: None,
            initial_path: "/".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_does_not_include_the_password() {
        let info = ConnectionInfo {
            password: Some("s3cret-value".into()),
            ..ConnectionInfo::default()
        };
        let rendered = format!("{info:?}");
        assert!(!rendered.contains("s3cret-value"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn live_label_names_the_account_and_warns_for_plain_ftp() {
        let ftp = ConnectionInfo {
            name: "Bookmark only".into(),
            host: "files.example".into(),
            port: 21,
            protocol: Protocol::Ftp,
            username: "ada".into(),
            password: Some("s3cret-value".into()),
            ..ConnectionInfo::default()
        };
        let label = live_connection_label(&ftp);
        assert_eq!(label, "ada@files.example:21 FTP unencrypted");
        assert!(!label.contains("Bookmark"));
        assert!(!label.contains("s3cret-value"));
        let sftp = ConnectionInfo {
            protocol: Protocol::Sftp,
            port: 22,
            ..ftp
        };
        assert_eq!(live_connection_label(&sftp), "ada@files.example:22 SFTP");
    }
}
