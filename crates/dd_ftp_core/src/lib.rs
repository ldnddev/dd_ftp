pub mod connection;
pub mod error;
pub mod filesystem;
pub mod local_open;
pub mod new_file;
pub mod stage;
pub mod traits;
pub mod transfer;

pub use connection::{live_connection_label, ConnectionInfo, Protocol};
pub use error::CoreError;
pub use filesystem::{EntryKind, FileEntry};
pub use local_open::{
    create_no_follow, create_private_new, create_user_new, open_append_no_follow,
};
pub use new_file::{
    new_file_exists, new_file_unproven, parse_new_file_failure, NewFileFailure,
    NEW_FILE_EXISTS_PREFIX, NEW_FILE_UNPROVEN_PREFIX,
};
pub use stage::{
    classify_local_delete, delete_local_source, is_source_retained, replace_refused,
    source_retained_error, staged_partial, LocalStage, SourceDelete, COPIED_SOURCE_RETAINED,
};
pub use traits::{ProgressCb, RemoteSession};
pub use transfer::{
    reconnect_offer, retry_status, JobSite, TransferDirection, TransferJob, TransferStatus,
};
