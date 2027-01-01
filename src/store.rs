use crate::state::{Job, Status};
use rusqlite::{Connection, OptionalExtension, params};
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum OpenStoreError {
    AlreadyRunning {
        lock_path: PathBuf,
    },
    LockIo {
        lock_path: PathBuf,
        source: io::Error,
    },
    Sqlite(rusqlite::Error),
}

impl fmt::Display for OpenStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenStoreError::AlreadyRunning { lock_path } => write!(
                f,
                "another instance is already running (lock '{}' is held)",
                lock_path.display()
            ),
            OpenStoreError::LockIo { lock_path, source } => write!(
                f,
                "failed to lock database file '{}': {source}",
                lock_path.display()
            ),
            OpenStoreError::Sqlite(err) => write!(f, "sqlite error: {err}"),
        }
    }
}

impl std::error::Error for OpenStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            OpenStoreError::AlreadyRunning { .. } => None,
            OpenStoreError::LockIo { source, .. } => Some(source),
            OpenStoreError::Sqlite(err) => Some(err),
        }
    }
}

impl From<rusqlite::Error> for OpenStoreError {
    fn from(err: rusqlite::Error) -> Self {
        OpenStoreError::Sqlite(err)
    }
}

pub struct JobStore {
    conn: Connection,
    _lock: Option<File>,
}

impl JobStore {
    /// Acquire an exclusive lock on `<path>.lock`, open (or create) the SQLite
    /// database file, initialize schema, and recover any jobs left in `Printing`
    /// from a previous crash/restart to `NeedsReview`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, OpenStoreError> {
        let path = path.as_ref();
        let lock_path = lock_file_path(path);

        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| OpenStoreError::LockIo {
                lock_path: lock_path.clone(),
                source,
            })?;
        }

        // Take the exclusive lock BEFORE opening SQLite or running startup recovery.
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|source| OpenStoreError::LockIo {
                lock_path: lock_path.clone(),
                source,
            })?;

        match lock_file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(OpenStoreError::AlreadyRunning { lock_path });
            }
            Err(TryLockError::Error(source)) => {
                return Err(OpenStoreError::LockIo { lock_path, source });
            }
        }

        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        Self::init(conn, Some(lock_file)).map_err(OpenStoreError::Sqlite)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> rusqlite::Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn, None)
    }

    fn init(conn: Connection, lock: Option<File>) -> rusqlite::Result<Self> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS jobs (
                id             INTEGER PRIMARY KEY AUTOINCREMENT,
                card_type      TEXT    NOT NULL,
                status         TEXT    NOT NULL,
                copies         INTEGER NOT NULL,
                copies_printed INTEGER NOT NULL DEFAULT 0,
                last_error     TEXT,
                front_image    TEXT,
                back_image     TEXT
            );",
        )?;

        // Any job left in Printing when the server starts has an unknown outcome.
        conn.execute(
            "UPDATE jobs
             SET status = ?1, last_error = ?2
             WHERE status = ?3",
            params![
                status_to_str(Status::NeedsReview),
                "server restarted while printing; outcome unknown",
                status_to_str(Status::Printing),
            ],
        )?;

        Ok(Self { conn, _lock: lock })
    }

    pub fn create_job(&self, card_type: &str, copies: u32) -> rusqlite::Result<Job> {
        self.conn.execute(
            "INSERT INTO jobs (card_type, status, copies, copies_printed)
             VALUES (?1, ?2, ?3, 0)",
            params![card_type, status_to_str(Status::InQueue), copies],
        )?;
        let id = u32::try_from(self.conn.last_insert_rowid()).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Integer,
                Box::new(err),
            )
        })?;
        Ok(Job {
            id,
            card_type: card_type.to_owned(),
            status: Status::InQueue,
            copies,
            copies_printed: 0,
            last_error: None,
            front_image: None,
            back_image: None,
            uploading: false,
        })
    }

    pub fn get_job(&self, id: u32) -> rusqlite::Result<Option<Job>> {
        self.conn
            .query_row(
                "SELECT id, card_type, status, copies, copies_printed, last_error, front_image, back_image
                 FROM jobs
                 WHERE id = ?1",
                params![id],
                row_to_job,
            )
            .optional()
    }

    pub fn set_images(
        &self,
        id: u32,
        front_image: &str,
        back_image: Option<&str>,
    ) -> rusqlite::Result<Option<Job>> {
        let changed = self.conn.execute(
            "UPDATE jobs
             SET front_image = ?1, back_image = ?2
             WHERE id = ?3",
            params![front_image, back_image, id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_job(id)
    }

    pub fn set_status(
        &self,
        id: u32,
        status: Status,
        copies_printed: u32,
        last_error: Option<&str>,
    ) -> rusqlite::Result<Option<Job>> {
        let changed = self.conn.execute(
            "UPDATE jobs
             SET status = ?1, copies_printed = ?2, last_error = ?3
             WHERE id = ?4",
            params![status_to_str(status), copies_printed, last_error, id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.get_job(id)
    }

    #[cfg(test)]
    pub fn execute_raw(&self, sql: &str) -> rusqlite::Result<()> {
        self.conn.execute_batch(sql)
    }
}

fn lock_file_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_owned();
    os.push(".lock");
    PathBuf::from(os)
}

fn status_to_str(status: Status) -> &'static str {
    match status {
        Status::InQueue => "InQueue",
        Status::PaymentPending => "PaymentPending",
        Status::Printing => "Printing",
        Status::Printed => "Printed",
        Status::NeedsReview => "NeedsReview",
    }
}

fn status_from_str(raw: &str) -> rusqlite::Result<Status> {
    match raw {
        "InQueue" => Ok(Status::InQueue),
        "PaymentPending" => Ok(Status::PaymentPending),
        "Printing" => Ok(Status::Printing),
        "Printed" => Ok(Status::Printed),
        "NeedsReview" => Ok(Status::NeedsReview),
        other => Err(rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Text,
            format!("unknown job status: {other}").into(),
        )),
    }
}

fn row_to_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    let status_raw: String = row.get(2)?;
    Ok(Job {
        id: row.get(0)?,
        card_type: row.get(1)?,
        status: status_from_str(&status_raw)?,
        copies: row.get(3)?,
        copies_printed: row.get(4)?,
        last_error: row.get(5)?,
        front_image: row.get(6)?,
        back_image: row.get(7)?,
        uploading: false,
    })
}
