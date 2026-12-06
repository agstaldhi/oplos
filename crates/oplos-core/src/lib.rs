pub mod config;
pub mod error;
pub mod protocol;
pub mod queue;
pub mod types;

pub use config::{AppConfig, AppPaths};
pub use error::{AppError, ErrorSeverity};
pub use protocol::{Command, Event, PlaylistOp, YtDlpStatus};
pub use queue::PlayQueue;
pub use types::*;
