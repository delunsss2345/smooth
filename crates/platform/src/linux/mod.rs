//! The Linux side, with the same module names as on Windows where the job is the same.
pub mod desktop;
pub mod downloads;
pub mod files;
mod inotify;
pub mod sqlite;
pub mod stats;
pub mod util;
pub mod wins;

pub type Error = std::io::Error;
pub type Result<T> = std::result::Result<T, Error>;
