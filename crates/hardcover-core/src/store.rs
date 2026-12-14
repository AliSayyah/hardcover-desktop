//! SQLite cache of the signed-in user and their library, so the app can show
//! something instantly on start and work offline.
//!
//! Beside the library it keeps its companions, the last good copy of what
//! the app shows with it (the started series, the books coming soon, the
//! goals, the lists), as JSON per kind and key
//! ([`LibraryCache::save_companion`]). They belong to the account the
//! library does, and go with it.
//!
//! Entries are stored as JSON blobs of [`LibraryEntry`] keyed by `user_book_id`.
//! The database carries a schema version (`PRAGMA user_version`). An older
//! file is upgraded in place by `MIGRATIONS`, so the library still shows
//! instantly after an update; any other version is wiped and rebuilt, since
//! everything in it can be re-downloaded.
//!
//! A sync writes only the rows that changed (see
//! [`LibraryCache::replace_library`]), so the usual sync, which changes a few
//! entries or none, costs a few row writes instead of the whole library.
//!
//! The file holds private notes, so it and its WAL are readable by this user
//! only (0600), deleted rows are overwritten (`secure_delete`), and
//! [`LibraryCache::clear`] folds the WAL back and truncates it. A file that is
//! not a database or is damaged is moved aside (`library.sqlite3.damaged`,
//! one kept) and a new cache is made in its place.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::api::{LibraryEntry, Timestamp, User, UserBookId, UserId};
use crate::{Error, Result};

/// Bump when the table layout or the JSON shape of the stored models changes,
/// and add a step to `MIGRATIONS` for the version being left.
pub const SCHEMA_VERSION: i64 = 2;

type Migration = fn(&Transaction<'_>) -> rusqlite::Result<()>;

/// In-place upgrades, as `(version upgraded from, step)`, in order. A file
/// older than the first step, or newer than this build, is wiped instead.
const MIGRATIONS: &[(i64, Migration)] = &[(1, v1_to_v2)];

const FILE_NAME: &str = "library.sqlite3";

pub struct LibraryCache {
    conn: Mutex<Connection>,
    path: Option<PathBuf>,
}

impl std::fmt::Debug for LibraryCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibraryCache")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl LibraryCache {
    /// `$XDG_DATA_HOME/hardcover-desktop/library.sqlite3`.
    ///
    /// # Errors
    ///
    /// Returns an error if the user data directory cannot be located.
    pub fn default_path() -> Result<PathBuf> {
        Ok(crate::project_dirs()?.data_dir().join(FILE_NAME))
    }

    /// Opens (creating if needed) the cache at [`LibraryCache::default_path`].
    ///
    /// # Errors
    ///
    /// Returns an error if the default path cannot be located or the library cache
    /// cannot be opened.
    pub fn open_default() -> Result<Self> {
        Self::open(Self::default_path()?)
    }

    /// Opens (creating if needed) the cache at `path`, creating parent
    /// directories. A file that is not a database, or fails SQLite's quick
    /// check, is moved aside and replaced with an empty cache.
    ///
    /// # Errors
    ///
    /// Returns an error if the database cannot be opened or its schema cannot be
    /// initialized.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match Self::open_file(path) {
            Err(OpenError::Damaged(e)) => {
                eprintln!("hardcover: the library cache was damaged ({e}); starting a new one");
                set_aside(path)?;
                Self::open_file(path).map_err(Error::from)
            }
            opened => opened.map_err(Error::from),
        }
    }

    fn open_file(path: &Path) -> std::result::Result<Self, OpenError> {
        make_private(path)?;
        let conn = Connection::open(path)?;
        // Before any statement, so that a second instance opening the file at
        // the same moment waits for the lock instead of failing at once.
        // rusqlite sets 5 s by default; said here rather than relied on.
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // A cache: a crash may lose the last transactions but never corrupts
        // the file in WAL mode, and everything in it can be downloaded again.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // A file with a valid header can still have damaged pages, which
        // would fail later queries one by one. Reads every page: a few
        // milliseconds for a library of a thousand books.
        let check: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        if check != "ok" {
            return Err(OpenError::Damaged(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                Some(check),
            )));
        }
        Ok(Self::init(conn, Some(path.to_owned()))?)
    }

    /// Opens a temporary library cache in memory.
    ///
    /// # Errors
    ///
    /// Returns an error if SQLite cannot initialize the in-memory cache.
    pub fn open_in_memory() -> Result<Self> {
        Ok(Self::init(Connection::open_in_memory()?, None)?)
    }

    fn init(mut conn: Connection, path: Option<PathBuf>) -> rusqlite::Result<Self> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // Deleted and replaced rows are overwritten with zeros, so private
        // notes don't linger in free pages after an edit or a sign-out.
        conn.pragma_update(None, "secure_delete", true)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version != SCHEMA_VERSION && migrate(&mut conn, version).is_err() {
            conn.execute_batch(
                "DROP TABLE IF EXISTS library_entries;
                 DROP TABLE IF EXISTS sync_state;
                 DROP TABLE IF EXISTS current_user;
                 DROP TABLE IF EXISTS companions;",
            )?;
        }
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS current_user (
                 slot INTEGER PRIMARY KEY CHECK (slot = 0),
                 user_id INTEGER NOT NULL,
                 json TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS library_entries (
                 user_book_id INTEGER PRIMARY KEY,
                 user_id INTEGER NOT NULL,
                 json TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS library_entries_user ON library_entries (user_id);
             CREATE TABLE IF NOT EXISTS sync_state (
                 user_id INTEGER PRIMARY KEY,
                 last_synced_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS companions (
                 kind TEXT NOT NULL,
                 key TEXT NOT NULL,
                 json TEXT NOT NULL,
                 PRIMARY KEY (kind, key)
             );",
        )?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(Self {
            conn: Mutex::new(conn),
            path,
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The last signed-in user, or `None` if the row is absent or unreadable as user JSON.
    ///
    /// # Errors
    ///
    /// Returns an error if SQLite cannot read the cached user row.
    pub fn load_user(&self) -> Result<Option<User>> {
        let json: Option<String> = self
            .conn()
            .query_row("SELECT json FROM current_user WHERE slot = 0", [], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(json.and_then(|j| serde_json::from_str(&j).ok()))
    }

    /// Saves the current account in the library cache.
    ///
    /// # Errors
    ///
    /// Returns an error if the user cannot be serialized or stored.
    pub fn save_user(&self, user: &User) -> Result<()> {
        self.conn().execute(
            "INSERT INTO current_user (slot, user_id, json) VALUES (0, ?1, ?2)
             ON CONFLICT (slot) DO UPDATE SET user_id = excluded.user_id, json = excluded.json",
            params![user.id.get(), to_json(user)?],
        )?;
        Ok(())
    }

    /// `user`'s cached entries, ordered by `user_book_id`. Rows that no longer
    /// decode are skipped.
    ///
    /// # Errors
    ///
    /// Returns an error if SQLite cannot read the library rows.
    pub fn load_library(&self, user: UserId) -> Result<Vec<LibraryEntry>> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT json FROM library_entries WHERE user_id = ?1 ORDER BY user_book_id")?;
        let rows = stmt.query_map([user.get()], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            if let Ok(entry) = serde_json::from_str(&json?) {
                out.push(entry);
            }
        }
        Ok(out)
    }

    /// Replaces everything cached for `user` with `entries` (a full sync) and
    /// records the sync time. Only rows whose JSON changed are written, and
    /// rows no longer in `entries` are deleted.
    ///
    /// # Errors
    ///
    /// Returns an error if serialization or the database transaction fails.
    pub fn replace_library(&self, user: UserId, entries: &[LibraryEntry]) -> Result<()> {
        self.replace_library_at(user, entries, Timestamp::now())
            .map(drop)
    }

    /// Returns how many rows were written or deleted.
    fn replace_library_at(
        &self,
        user: UserId,
        entries: &[LibraryEntry],
        now: Timestamp,
    ) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut stored: HashMap<i64, String> = tx
            .prepare("SELECT user_book_id, json FROM library_entries WHERE user_id = ?1")?
            .query_map([user.get()], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut written = 0;
        {
            let mut upsert = tx.prepare(
                "INSERT OR REPLACE INTO library_entries (user_book_id, user_id, json) VALUES (?1, ?2, ?3)",
            )?;
            for e in entries {
                let id = e.user_book_id.get();
                let json = to_json(e)?;
                if stored.remove(&id).as_ref() != Some(&json) {
                    upsert.execute(params![id, user.get(), json])?;
                    written += 1;
                }
            }
            let mut delete = tx.prepare("DELETE FROM library_entries WHERE user_book_id = ?1")?;
            for id in stored.into_keys() {
                written += delete.execute([id])?;
            }
        }
        tx.execute(
            "INSERT INTO sync_state (user_id, last_synced_at) VALUES (?1, ?2)
             ON CONFLICT (user_id) DO UPDATE SET last_synced_at = excluded.last_synced_at",
            params![user.get(), now.to_string()],
        )?;
        tx.commit()?;
        Ok(written)
    }

    /// Inserts or replaces one entry (e.g. after a mutation), filed under its `user_id`.
    ///
    /// # Errors
    ///
    /// Returns an error if the entry cannot be serialized or stored.
    pub fn upsert(&self, entry: &LibraryEntry) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO library_entries (user_book_id, user_id, json) VALUES (?1, ?2, ?3)",
            params![entry.user_book_id.get(), entry.user_id.get(), to_json(entry)?],
        )?;
        Ok(())
    }

    /// Deletes a library entry from the cache.
    ///
    /// # Errors
    ///
    /// Returns an error if the database cannot remove the entry.
    pub fn remove(&self, id: UserBookId) -> Result<()> {
        self.conn().execute(
            "DELETE FROM library_entries WHERE user_book_id = ?1",
            [id.get()],
        )?;
        Ok(())
    }

    /// When [`LibraryCache::replace_library`] last ran for `user`.
    ///
    /// # Errors
    ///
    /// Returns an error if the sync timestamp cannot be read.
    pub fn last_synced_at(&self, user: UserId) -> Result<Option<Timestamp>> {
        let s: Option<String> = self
            .conn()
            .query_row(
                "SELECT last_synced_at FROM sync_state WHERE user_id = ?1",
                [user.get()],
                |r| r.get(0),
            )
            .optional()?;
        // RFC 3339; earlier versions wrote `+00:00` where this one writes `Z`.
        Ok(s.and_then(|s| s.parse::<Timestamp>().ok()))
    }

    /// Saves `value` as the companion `kind`/`key`, replacing what was there.
    ///
    /// # Errors
    ///
    /// Returns an error if `value` cannot be serialized or stored.
    pub fn save_companion<T: serde::Serialize>(
        &self,
        kind: &str,
        key: &str,
        value: &T,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT INTO companions (kind, key, json) VALUES (?1, ?2, ?3)
             ON CONFLICT (kind, key) DO UPDATE SET json = excluded.json",
            params![kind, key, to_json(value)?],
        )?;
        Ok(())
    }

    /// Forgets the companion `kind`/`key`.
    ///
    /// # Errors
    ///
    /// Returns an error if SQLite cannot delete the row.
    pub fn remove_companion(&self, kind: &str, key: &str) -> Result<()> {
        self.conn().execute(
            "DELETE FROM companions WHERE kind = ?1 AND key = ?2",
            params![kind, key],
        )?;
        Ok(())
    }

    /// Every companion of `kind`, by key. Rows that no longer decode are
    /// skipped.
    ///
    /// # Errors
    ///
    /// Returns an error if SQLite cannot read the rows.
    pub fn load_companions<T: serde::de::DeserializeOwned>(
        &self,
        kind: &str,
    ) -> Result<Vec<(String, T)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT key, json FROM companions WHERE kind = ?1 ORDER BY key")?;
        let rows = stmt.query_map([kind], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (key, json) = row?;
            if let Ok(value) = serde_json::from_str(&json) {
                out.push((key, value));
            }
        }
        Ok(out)
    }

    /// Forgets everything (use on sign-out), leaving none of it readable in
    /// the files: deleted rows are overwritten (`secure_delete`), the WAL,
    /// which still holds the old pages, is checkpointed and truncated, and a
    /// damaged file set aside is deleted.
    ///
    /// # Errors
    ///
    /// Returns an error if SQLite cannot clear the cache tables, or another
    /// connection (a second instance) keeps the WAL from being truncated.
    pub fn clear(&self) -> Result<()> {
        let conn = self.conn();
        conn.execute_batch(
            "DELETE FROM library_entries; DELETE FROM sync_state; DELETE FROM current_user;
             DELETE FROM companions;",
        )?;
        if let Some(path) = &self.path {
            // A damaged file set aside holds the old library too.
            match std::fs::remove_file(aside_path(path)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
            let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
            if busy != 0 {
                return Err(Error::Storage(
                    "the library cache is in use by another instance, so its log was not cleared"
                        .into(),
                ));
            }
        }
        Ok(())
    }
}

/// How long a statement waits for another connection's lock.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Why [`LibraryCache::open_file`] failed: a damaged file is set aside and
/// replaced; anything else is reported.
enum OpenError {
    Damaged(rusqlite::Error),
    Other(Error),
}

impl From<rusqlite::Error> for OpenError {
    fn from(e: rusqlite::Error) -> Self {
        let damaged = matches!(
            e.sqlite_error_code(),
            Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
        );
        if damaged {
            Self::Damaged(e)
        } else {
            Self::Other(e.into())
        }
    }
}

impl From<std::io::Error> for OpenError {
    fn from(e: std::io::Error) -> Self {
        Self::Other(e.into())
    }
}

impl From<OpenError> for Error {
    fn from(e: OpenError) -> Self {
        match e {
            OpenError::Damaged(e) => e.into(),
            OpenError::Other(e) => e,
        }
    }
}

/// The files SQLite keeps beside the database.
fn companions(path: &Path) -> [PathBuf; 3] {
    ["-wal", "-shm", "-journal"].map(|suffix| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    })
}

/// Creates the database file readable by this user only, and makes an
/// existing one (and its WAL) so. SQLite gives the files it creates beside
/// the database the database's mode.
fn make_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(path)?;
        for file in std::iter::once(path.to_owned()).chain(companions(path)) {
            match std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Where a damaged database is set aside.
fn aside_path(path: &Path) -> PathBuf {
    let mut aside = path.as_os_str().to_owned();
    aside.push(".damaged");
    PathBuf::from(aside)
}

/// Moves a damaged database aside, replacing the one set aside before, and
/// deletes its WAL and journal, which belong to it.
fn set_aside(path: &Path) -> std::io::Result<()> {
    std::fs::rename(path, aside_path(path))?;
    for file in companions(path) {
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// Upgrades a file at `version` to [`SCHEMA_VERSION`] in one transaction.
/// `Err` (nothing changed) when there is no path from `version`.
fn migrate(conn: &mut Connection, version: i64) -> rusqlite::Result<()> {
    let first = MIGRATIONS.iter().position(|(from, _)| *from == version);
    let Some(first) = first.filter(|_| version < SCHEMA_VERSION) else {
        return Err(rusqlite::Error::InvalidQuery);
    };
    let tx = conn.transaction()?;
    for (_, step) in &MIGRATIONS[first..] {
        step(&tx)?;
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()
}

/// Rewrites each entry's JSON in place with `edit`. Rows that are not JSON
/// objects are left alone; loading skips them.
fn rewrite_entries(
    tx: &Transaction<'_>,
    edit: impl Fn(&mut serde_json::Map<String, Value>),
) -> rusqlite::Result<()> {
    let rows: Vec<(i64, String)> = tx
        .prepare("SELECT user_book_id, json FROM library_entries")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut update = tx.prepare("UPDATE library_entries SET json = ?2 WHERE user_book_id = ?1")?;
    for (id, json) in rows {
        let Ok(Value::Object(mut entry)) = serde_json::from_str(&json) else {
            continue;
        };
        edit(&mut entry);
        update.execute(params![id, Value::Object(entry).to_string()])?;
    }
    Ok(())
}

/// 0.1.x kept only the latest read, as `current_read`; entries now keep every
/// read in `reads`. The other new fields default when absent.
fn v1_to_v2(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    rewrite_entries(tx, |entry| {
        let reads = match entry.remove("current_read") {
            Some(read @ Value::Object(_)) => vec![read],
            _ => Vec::new(),
        };
        entry.insert("reads".into(), Value::Array(reads));
    })
}

fn to_json<T: serde::Serialize>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|e| Error::Storage(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::*;

    fn entry(id: i64, user: i64, status: ReadingStatus) -> LibraryEntry {
        let mut book = BookSummary::new(BookId::new(100 + id), format!("Synthetic {id}"));
        book.authors = vec!["Jane Quill".into()];
        book.cover = Some(Cover::new("https://assets.hardcover.app/x.jpg"));
        let mut e = LibraryEntry::new(UserBookId::new(id), UserId::new(user), book, status);
        e.rating = Rating::new(3.5);
        let mut read = ReadSession::new(ReadId::new(900 + id));
        read.started_at = crate::time::date(2024, 1, 2);
        read.progress_percent = Some(12.5);
        e.upsert_read(read);
        let mut past = ReadSession::new(ReadId::new(950 + id));
        past.started_at = crate::time::date(2019, 5, 1);
        past.finished_at = crate::time::date(2019, 6, 1);
        e.upsert_read(past);
        e.private_notes = Some("Lent to a friend".into());
        e.privacy = Some(Privacy::FollowersOnly);
        e.date_added = crate::time::date(2023, 12, 31);
        e.updated_at = Some(Timestamp::now());
        e
    }

    /// The library rows and companions an earlier version saved (chrono's
    /// serde: fractions padded to 3, 6 or 9 digits, `Z`) read at the same
    /// days and moments: a library entry and its reads, a goal, a vibe and a
    /// follow.
    #[test]
    fn rows_saved_by_an_earlier_version_read() {
        use crate::{FollowedSeries, Goal, Vibe};
        let at = |s: &str| s.parse::<Timestamp>().unwrap();
        let client = crate::demo::client();

        let mut row = serde_json::to_value(entry(1, 1, ReadingStatus::Read)).unwrap();
        row["updated_at"] = "2026-12-14T10:00:00.120Z".into();
        row["date_added"] = "2023-12-31".into();
        let past = row["reads"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|r| !r["finished_at"].is_null())
            .unwrap();
        past["started_at"] = "2019-05-01".into();
        past["finished_at"] = "2019-06-01".into();
        let e: LibraryEntry = serde_json::from_value(row).unwrap();
        assert_eq!(e.updated_at, Some(at("2026-12-14T10:00:00.12Z")));
        assert_eq!(e.date_added, crate::time::date(2023, 12, 31));
        assert!(e.reads.iter().any(|r| {
            r.started_at == crate::time::date(2019, 5, 1)
                && r.finished_at == crate::time::date(2019, 6, 1)
        }));

        let mut goal = serde_json::to_value(&client.goals().unwrap()[0]).unwrap();
        goal["start"] = "2026-01-01".into();
        goal["end"] = "2027-01-01".into();
        goal["completed_at"] = "2026-11-02T08:15:30.123456Z".into();
        let goal: Goal = serde_json::from_value(goal).unwrap();
        assert_eq!(goal.start, crate::time::date(2026, 1, 1).unwrap());
        assert_eq!(goal.end, crate::time::date(2027, 1, 1).unwrap());
        assert_eq!(goal.completed_at, Some(at("2026-11-02T08:15:30.123456Z")));

        let mut vibe = serde_json::to_value(&client.system_vibes().unwrap()[0]).unwrap();
        vibe["built_at"] = "2026-12-13T06:30:00Z".into();
        let vibe: Vibe = serde_json::from_value(vibe).unwrap();
        assert_eq!(vibe.built_at, Some(at("2026-12-13T06:30:00Z")));

        let mut follow = serde_json::to_value(&client.followed_series().unwrap()[0]).unwrap();
        follow["followed_at"] = "2026-12-01T19:45:12.500Z".into();
        let follow: FollowedSeries = serde_json::from_value(follow).unwrap();
        assert_eq!(follow.followed_at, Some(at("2026-12-01T19:45:12.5Z")));
    }

    /// The sync time an earlier version wrote (chrono's `to_rfc3339`, with
    /// `+00:00`) still reads.
    #[test]
    fn a_sync_time_written_by_an_earlier_version_reads() {
        let c = LibraryCache::open_in_memory().unwrap();
        let me = UserId::new(1);
        c.conn()
            .execute(
                "INSERT INTO sync_state (user_id, last_synced_at) VALUES (?1, ?2)",
                rusqlite::params![me.get(), "2026-12-14T10:00:00.123456789+00:00"],
            )
            .unwrap();
        assert_eq!(
            c.last_synced_at(me).unwrap().unwrap().to_string(),
            "2026-12-14T10:00:00.123456789Z"
        );
    }

    #[test]
    fn round_trip() {
        let c = LibraryCache::open_in_memory().unwrap();
        let me = UserId::new(1);
        assert_eq!(c.load_library(me).unwrap(), []);
        assert!(c.last_synced_at(me).unwrap().is_none());

        let entries = vec![
            entry(2, 1, ReadingStatus::Read),
            entry(1, 1, ReadingStatus::CurrentlyReading),
        ];
        c.replace_library(me, &entries).unwrap();
        let loaded = c.load_library(me).unwrap();
        assert_eq!(loaded, vec![entries[1].clone(), entries[0].clone()]);
        assert!(c.last_synced_at(me).unwrap().is_some());

        let mut changed = entries[0].clone();
        changed.status = ReadingStatus::Paused;
        c.upsert(&changed).unwrap();
        c.upsert(&entry(3, 1, ReadingStatus::WantToRead)).unwrap();
        c.upsert(&entry(4, 2, ReadingStatus::WantToRead)).unwrap(); // another user
        let loaded = c.load_library(me).unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[1].status, ReadingStatus::Paused);

        c.remove(UserBookId::new(3)).unwrap();
        assert_eq!(c.load_library(me).unwrap().len(), 2);

        // A full sync replaces only that user's rows.
        c.replace_library(me, &[entry(5, 1, ReadingStatus::Read)])
            .unwrap();
        assert_eq!(c.load_library(me).unwrap().len(), 1);
        assert_eq!(c.load_library(UserId::new(2)).unwrap().len(), 1);
    }

    #[test]
    fn a_sync_writes_only_what_changed() {
        let c = LibraryCache::open_in_memory().unwrap();
        let me = UserId::new(1);
        let now = Timestamp::now();
        let mut entries: Vec<_> = (1..=4)
            .map(|id| entry(id, 1, ReadingStatus::Read))
            .collect();
        c.upsert(&entry(9, 2, ReadingStatus::Read)).unwrap(); // another user
        assert_eq!(c.replace_library_at(me, &entries, now).unwrap(), 4);
        assert_eq!(
            c.replace_library_at(me, &entries, now).unwrap(),
            0,
            "an unchanged library writes no rows"
        );

        // One changed, one removed, one added; the order does not matter.
        entries[1].status = ReadingStatus::Paused;
        entries.remove(2);
        entries.push(entry(5, 1, ReadingStatus::WantToRead));
        entries.reverse();
        assert_eq!(c.replace_library_at(me, &entries, now).unwrap(), 3);
        let loaded = c.load_library(me).unwrap();
        let ids: Vec<i64> = loaded.iter().map(|e| e.user_book_id.get()).collect();
        assert_eq!(ids, [1, 2, 4, 5]);
        assert_eq!(loaded[1].status, ReadingStatus::Paused);
        assert_eq!(c.load_library(UserId::new(2)).unwrap().len(), 1);
        assert!(c.last_synced_at(me).unwrap().is_some());

        // An empty library still records the sync, and deletes every row.
        assert_eq!(c.replace_library_at(me, &[], now).unwrap(), 4);
        assert_eq!(c.load_library(me).unwrap(), []);
    }

    #[test]
    fn user_round_trip_and_clear() {
        let c = LibraryCache::open_in_memory().unwrap();
        assert!(c.load_user().unwrap().is_none());
        let mut u = User::new(UserId::new(1), "reader");
        u.name = Some("A. Reader".into());
        c.save_user(&u).unwrap();
        c.save_user(&u).unwrap();
        assert_eq!(c.load_user().unwrap(), Some(u));
        c.replace_library(UserId::new(1), &[entry(1, 1, ReadingStatus::Read)])
            .unwrap();
        c.clear().unwrap();
        assert!(c.load_user().unwrap().is_none());
        assert_eq!(c.load_library(UserId::new(1)).unwrap(), []);
        assert!(c.last_synced_at(UserId::new(1)).unwrap().is_none());
    }

    #[test]
    fn persists_on_disk_and_wipes_on_version_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/library.sqlite3");
        {
            let c = LibraryCache::open(&path).unwrap();
            c.replace_library(UserId::new(1), &[entry(1, 1, ReadingStatus::Read)])
                .unwrap();
        }
        {
            let c = LibraryCache::open(&path).unwrap();
            assert_eq!(c.load_library(UserId::new(1)).unwrap().len(), 1);
            c.conn().pragma_update(None, "user_version", 999).unwrap();
        }
        let c = LibraryCache::open(&path).unwrap();
        assert_eq!(c.load_library(UserId::new(1)).unwrap(), []);
    }

    /// A cache as 0.1.x wrote it: version 1, one `current_read` per entry.
    fn write_v1_cache(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            r#"CREATE TABLE current_user (
                   slot INTEGER PRIMARY KEY CHECK (slot = 0),
                   user_id INTEGER NOT NULL,
                   json TEXT NOT NULL
               );
               CREATE TABLE library_entries (
                   user_book_id INTEGER PRIMARY KEY,
                   user_id INTEGER NOT NULL,
                   json TEXT NOT NULL
               );
               CREATE INDEX library_entries_user ON library_entries (user_id);
               CREATE TABLE sync_state (
                   user_id INTEGER PRIMARY KEY,
                   last_synced_at TEXT NOT NULL
               );
               INSERT INTO current_user VALUES (0, 7, '{"id":7,"username":"reader","name":null,"avatar":null}');
               INSERT INTO sync_state VALUES (7, '2026-10-01T08:00:00+00:00');
               INSERT INTO library_entries VALUES (1, 7, '{"user_book_id":1,"user_id":7,"book":{"id":101,"title":"Synthetic One","subtitle":null,"authors":["Jane Quill"],"cover":null,"pages":320,"release_year":1999,"slug":"synthetic-one","average_rating":3.9,"users_count":12},"status":"CurrentlyReading","rating":null,"edition":{"id":5001,"title":null,"pages":400,"audio_seconds":null,"cover":null,"format":"Paperback"},"current_read":{"id":901,"started_at":"2026-09-01","finished_at":null,"progress_pages":120,"progress_seconds":null,"progress_percent":30.0,"edition_id":5001},"date_added":"2026-08-30","updated_at":"2026-09-02T10:00:00Z"}');
               INSERT INTO library_entries VALUES (2, 7, '{"user_book_id":2,"user_id":7,"book":{"id":102,"title":"Synthetic Two","subtitle":null,"authors":[],"cover":null,"pages":null,"release_year":null,"slug":null,"average_rating":null,"users_count":null},"status":"WantToRead","rating":null,"edition":null,"current_read":null,"date_added":"2026-08-31","updated_at":null}');
               INSERT INTO library_entries VALUES (3, 7, 'not json');
               PRAGMA user_version = 1;"#,
        )
        .unwrap();
    }

    #[test]
    fn a_v1_cache_is_upgraded_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        write_v1_cache(&path);

        let c = LibraryCache::open(&path).unwrap();
        let version: i64 = c
            .conn()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let me = UserId::new(7);
        assert_eq!(c.load_user().unwrap().unwrap().username, "reader");
        assert!(c.last_synced_at(me).unwrap().is_some());

        let loaded = c.load_library(me).unwrap();
        assert_eq!(
            loaded.len(),
            2,
            "the row that was not JSON is still skipped"
        );
        let reading = &loaded[0];
        assert_eq!(reading.reads.len(), 1);
        let read = reading.current_read().unwrap();
        assert_eq!(read.id, ReadId::new(901));
        assert_eq!(read.progress_pages, Some(120));
        assert_eq!(read.edition_id, Some(EditionId::new(5001)));
        assert_eq!(
            reading.edition.as_ref().unwrap().format.as_deref(),
            Some("Paperback")
        );
        assert_eq!(reading.privacy, None);
        assert_eq!(reading.private_notes, None);
        assert_eq!(loaded[1].reads, []);

        // Reopening finds the current version and changes nothing.
        drop(c);
        let c = LibraryCache::open(&path).unwrap();
        assert_eq!(c.load_library(me).unwrap(), loaded);
    }

    #[test]
    fn a_file_that_is_not_a_database_is_set_aside_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        std::fs::write(
            &path,
            b"this is not a database, just some bytes long enough",
        )
        .unwrap();

        let c = LibraryCache::open(&path).unwrap();
        c.replace_library(UserId::new(1), &[entry(1, 1, ReadingStatus::Read)])
            .unwrap();
        assert_eq!(c.load_library(UserId::new(1)).unwrap().len(), 1);
        assert_eq!(
            std::fs::read(aside_path(&path)).unwrap(),
            b"this is not a database, just some bytes long enough"
        );
    }

    #[test]
    fn a_damaged_database_is_set_aside_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        {
            let c = LibraryCache::open(&path).unwrap();
            let entries: Vec<_> = (1..=200)
                .map(|id| entry(id, 1, ReadingStatus::Read))
                .collect();
            c.replace_library(UserId::new(1), &entries).unwrap();
        }
        // Cut short, as a full disk or a crash of the file system might
        // leave it: the header is intact, most pages are gone.
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.len() > 16 * 4096, "several pages to lose");
        std::fs::write(&path, &bytes[..bytes.len() / 3]).unwrap();

        let c = LibraryCache::open(&path).unwrap();
        assert_eq!(c.load_library(UserId::new(1)).unwrap(), []);
        c.upsert(&entry(1, 1, ReadingStatus::Read)).unwrap();
        assert!(aside_path(&path).is_file());
    }

    #[test]
    fn opening_waits_for_another_instance_holding_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        // A file another instance has just created, not yet in WAL mode,
        // and is writing to.
        let other = Connection::open(&path).unwrap();
        other
            .execute_batch("CREATE TABLE t (x); BEGIN EXCLUSIVE; INSERT INTO t VALUES (1);")
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        let opened = LibraryCache::open(&path);
        release.join().unwrap();
        assert!(opened.is_ok(), "{opened:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_database_and_its_wal_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;

        let c = LibraryCache::open(&path).unwrap();
        c.replace_library(UserId::new(1), &[entry(1, 1, ReadingStatus::Read)])
            .unwrap();
        let [wal, shm, _] = companions(&path);
        for file in [&path, &wal, &shm] {
            assert_eq!(mode(file), 0o600, "{}", file.display());
        }
        drop(c);

        // A file an earlier build made with the umask is made private too.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _c = LibraryCache::open(&path).unwrap();
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn clearing_leaves_nothing_readable_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        let c = LibraryCache::open(&path).unwrap();
        let mut noted = entry(1, 1, ReadingStatus::Read);
        // Long enough to spill into overflow pages.
        noted.private_notes = Some("MARGINALIA-".repeat(1_000));
        let mut u = User::new(UserId::new(1), "SECRETREADER");
        u.name = Some("A. Reader".into());
        c.save_user(&u).unwrap();
        c.replace_library(UserId::new(1), &[noted, entry(2, 1, ReadingStatus::Read)])
            .unwrap();
        c.save_companion("lists", "", &"PRIVATE-LIST-NAME").unwrap();
        let on_disk = |needle: &[u8]| {
            std::iter::once(path.clone())
                .chain(companions(&path))
                .filter_map(|file| std::fs::read(file).ok())
                .any(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
        };
        assert!(on_disk(b"MARGINALIA-"));
        // And a damaged file an earlier launch set aside.
        std::fs::write(aside_path(&path), b"MARGINALIA- from a damaged file").unwrap();

        c.clear().unwrap();
        assert!(!aside_path(&path).exists());
        // With the connection still open, as it is after signing out.
        assert!(!on_disk(b"MARGINALIA-"), "the notes are still in the file");
        assert!(
            !on_disk(b"SECRETREADER"),
            "the account is still in the file"
        );
        assert!(!on_disk(b"Synthetic 2"), "a title is still in the file");
        assert!(
            !on_disk(b"PRIVATE-LIST-NAME"),
            "a companion is still in the file"
        );
        // Still a working cache.
        c.upsert(&entry(3, 1, ReadingStatus::Read)).unwrap();
        assert_eq!(c.load_library(UserId::new(1)).unwrap().len(), 1);
    }

    /// A cache made before the companions table gets it at the next open,
    /// keeping its library: no version bump needed.
    #[test]
    fn a_cache_without_companions_gains_them_and_keeps_its_library() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        let me = UserId::new(1);
        {
            let c = LibraryCache::open(&path).unwrap();
            c.replace_library(me, &[entry(1, 1, ReadingStatus::Read)])
                .unwrap();
            c.conn().execute_batch("DROP TABLE companions").unwrap();
        }
        let c = LibraryCache::open(&path).unwrap();
        assert_eq!(c.load_library(me).unwrap().len(), 1);
        c.save_companion("goals", "", &vec![1, 2]).unwrap();
        let goals: Vec<(String, Vec<i32>)> = c.load_companions("goals").unwrap();
        assert_eq!(goals, [(String::new(), vec![1, 2])]);
    }

    #[test]
    fn companions_round_trip_by_kind_and_key() {
        let c = LibraryCache::open_in_memory().unwrap();
        c.save_companion("series", "2", &vec![2]).unwrap();
        c.save_companion("series", "1", &vec![1]).unwrap();
        c.save_companion("series", "1", &vec![1, 1]).unwrap();
        c.save_companion("goals", "", &vec![9]).unwrap();
        c.save_companion("series", "3", &"not a list").unwrap();
        let series: Vec<(String, Vec<i32>)> = c.load_companions("series").unwrap();
        assert_eq!(
            series,
            [("1".to_owned(), vec![1, 1]), ("2".to_owned(), vec![2])],
            "replaced, by key, undecodable rows skipped"
        );
        c.remove_companion("series", "1").unwrap();
        assert_eq!(c.load_companions::<Vec<i32>>("series").unwrap().len(), 1);
        c.clear().unwrap();
        assert!(c.load_companions::<Vec<i32>>("goals").unwrap().is_empty());
    }

    #[test]
    fn undecodable_rows_are_skipped() {
        let c = LibraryCache::open_in_memory().unwrap();
        c.upsert(&entry(1, 1, ReadingStatus::Read)).unwrap();
        c.conn()
            .execute(
                "INSERT INTO library_entries VALUES (2, 1, '{\"old\":true}')",
                [],
            )
            .unwrap();
        assert_eq!(c.load_library(UserId::new(1)).unwrap().len(), 1);
    }
}
