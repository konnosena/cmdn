//! Reading another program's SQLite database without ever changing it.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, config::DbConfig};

/// How long a read waits while the owner holds a lock.
const BUSY_TIMEOUT: Duration = Duration::from_millis(250);

fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(db.as_os_str());
    name.push(suffix);
    PathBuf::from(name)
}

/// The write-ahead log beside a database, which holds its latest changes.
pub(super) fn wal(db: &Path) -> PathBuf {
    beside(db, "-wal")
}

/// Opens `db` read-only, with `query_only` on, no checkpoint on close and a
/// short wait for locks. None when it is missing or cannot be opened. Each
/// read opens its own connection and drops it, so none stays open.
pub(super) fn open(db: &Path) -> Option<Connection> {
    if !db.is_file() {
        return None;
    }
    // SQLite would create the missing index of a log it finds.
    if wal(db).exists() && !beside(db, "-shm").exists() {
        return None;
    }
    let connection = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    connection.busy_timeout(BUSY_TIMEOUT).ok()?;
    connection
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .ok()?;
    connection
        .execute_batch("PRAGMA query_only = 1; PRAGMA trusted_schema = 0;")
        .ok()?;
    Some(connection)
}

/// Whether the database has a table of that name.
pub(super) fn has_table(connection: &Connection, name: &str) -> bool {
    connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |_| Ok(()),
        )
        .optional()
        .is_ok_and(|found| found.is_some())
}

/// A column's text, or None for NULL or a value of another type.
pub(super) fn text(row: &Row, index: usize) -> Option<String> {
    row.get_ref(index).ok()?.as_str().ok().map(str::to_owned)
}

/// A column's integer, or None for NULL or a value of another type.
pub(super) fn integer(row: &Row, index: usize) -> Option<i64> {
    row.get_ref(index).ok()?.as_i64().ok()
}
