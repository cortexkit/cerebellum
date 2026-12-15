//! Read-only filesystem and SQLite operations. The helper supplies all path
//! components, SQL and request deadlines.

mod directory;
mod sqlite;
#[cfg(test)]
mod tests;
mod vfs;
mod vnode;

pub use directory::StoreDirectory;
#[cfg(any(test, feature = "test-support"))]
pub use sqlite::{SqliteOpenResult, SqliteOpenTest};
pub use sqlite::{SqlitePreflight, SqlitePreflightError, SqliteReader};
#[cfg(any(test, feature = "test-support"))]
pub use vnode::SqliteVnodeOpen;

pub use rusqlite::{
    types::Value as SqliteValue, Error as SqliteError, ErrorCode as SqliteErrorCode,
    Result as SqliteResult, Row as SqliteRow,
};
