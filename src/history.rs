use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadRecord {
    pub account: String,
    pub path: String,
    pub size: i64,
    pub mtime: i64,
    pub sha1: Vec<u8>,
    pub media_key: String,
    pub uploaded_at: i64,
}

pub struct HistoryStore {
    connection: Mutex<Connection>,
}

impl HistoryStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create history directory {}", parent.display())
            })?;
        }
        let connection = Connection::open(path)
            .with_context(|| format!("failed to open upload history {}", path.display()))?;
        connection
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA synchronous=NORMAL;
                 PRAGMA busy_timeout=5000;
                 CREATE TABLE IF NOT EXISTS uploads_v2 (
                     account TEXT NOT NULL,
                     path TEXT NOT NULL,
                     size INTEGER NOT NULL,
                     mtime INTEGER NOT NULL,
                     sha1 BLOB NOT NULL,
                     media_key TEXT NOT NULL,
                     uploaded_at INTEGER NOT NULL,
                     fresh INTEGER NOT NULL DEFAULT 1,
                     PRIMARY KEY (account, path, size, mtime)
                 );
                 CREATE INDEX IF NOT EXISTS idx_uploads_v2_uploaded_at
                     ON uploads_v2(uploaded_at);",
            )
            .context("failed to initialize upload history schema")?;

        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn lookup(
        &self,
        account: &str,
        path: &str,
        size: i64,
        mtime: i64,
    ) -> Result<Option<UploadRecord>> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("history lock poisoned"))?;
        connection
            .query_row(
                "SELECT account, path, size, mtime, sha1, media_key, uploaded_at
                 FROM uploads_v2
                 WHERE account = ?1 AND path = ?2 AND size = ?3 AND mtime = ?4",
                params![account, path, size, mtime],
                |row| {
                    Ok(UploadRecord {
                        account: row.get(0)?,
                        path: row.get(1)?,
                        size: row.get(2)?,
                        mtime: row.get(3)?,
                        sha1: row.get(4)?,
                        media_key: row.get(5)?,
                        uploaded_at: row.get(6)?,
                    })
                },
            )
            .optional()
            .context("failed to query upload history")
    }

    /// Record a completed upload. A fresh upload replaces the matching record;
    /// importing a known remote item never overwrites a newer record.
    pub fn record(&self, record: &UploadRecord, fresh: bool) -> Result<()> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("history lock poisoned"))?;
        let verb = if fresh {
            "INSERT OR REPLACE"
        } else {
            "INSERT OR IGNORE"
        };
        let sql = format!(
            "{verb} INTO uploads_v2
             (account, path, size, mtime, sha1, media_key, uploaded_at, fresh)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
        );
        connection
            .execute(
                &sql,
                params![
                    record.account,
                    record.path,
                    record.size,
                    record.mtime,
                    record.sha1,
                    record.media_key,
                    record.uploaded_at,
                    if fresh { 1_i64 } else { 0_i64 },
                ],
            )
            .context("failed to record upload history")?;
        Ok(())
    }

    /// Import the legacy single-account Go history table without dropping it.
    /// Repeated calls are safe because the v2 primary key ignores duplicates.
    pub fn import_legacy_uploads(&self, account: &str) -> Result<u64> {
        if account.trim().is_empty() {
            return Ok(0);
        }
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("history lock poisoned"))?;
        let exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'uploads')",
            [],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(0);
        }
        let imported = connection.execute(
            "INSERT OR IGNORE INTO uploads_v2
             (account, path, size, mtime, sha1, media_key, uploaded_at, fresh)
             SELECT ?1, path, size, mtime, sha1, media_key, uploaded_at, 1 FROM uploads",
            [account],
        )?;
        Ok(imported as u64)
    }

    pub fn count(&self) -> Result<i64> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("history lock poisoned"))?;
        connection
            .query_row("SELECT COUNT(*) FROM uploads_v2", [], |row| row.get(0))
            .context("failed to count upload history")
    }

    pub fn clear(&self) -> Result<()> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| anyhow::anyhow!("history lock poisoned"))?;
        connection
            .execute("DELETE FROM uploads_v2", [])
            .context("failed to clear upload history")?;
        Ok(())
    }
}

pub fn default_history_path() -> Result<PathBuf> {
    let config = crate::config::config_path()?;
    let directory = config
        .parent()
        .context("configuration path has no parent directory")?;
    Ok(directory.join("history.db"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(account: &str, uploaded_at: i64) -> UploadRecord {
        UploadRecord {
            account: account.into(),
            path: "/photos/one.jpg".into(),
            size: 1024,
            mtime: 1_700_000_000,
            sha1: vec![1, 2, 3, 4],
            media_key: "media-key".into(),
            uploaded_at,
        }
    }

    #[test]
    fn records_and_looks_up_upload_by_account_and_file_identity() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::open(&dir.path().join("history.db")).unwrap();
        let upload = record("one@example.com", 1_700_000_100);
        store.record(&upload, true).unwrap();

        assert_eq!(
            store
                .lookup(&upload.account, &upload.path, upload.size, upload.mtime)
                .unwrap(),
            Some(upload)
        );
        assert_eq!(store.count().unwrap(), 1);
    }

    #[test]
    fn upload_history_is_scoped_to_account() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::open(&dir.path().join("history.db")).unwrap();
        let upload = record("one@example.com", 1_700_000_100);
        store.record(&upload, true).unwrap();

        assert!(
            store
                .lookup("two@example.com", &upload.path, upload.size, upload.mtime)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn imported_existing_upload_does_not_overwrite_a_fresh_record() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::open(&dir.path().join("history.db")).unwrap();
        let fresh = record("one@example.com", 1_700_000_200);
        store.record(&fresh, true).unwrap();
        let existing = record("one@example.com", 1_600_000_000);
        store.record(&existing, false).unwrap();

        assert_eq!(
            store
                .lookup(&fresh.account, &fresh.path, fresh.size, fresh.mtime)
                .unwrap(),
            Some(fresh)
        );
        assert_eq!(store.count().unwrap(), 1);
    }

    #[test]
    fn imports_legacy_go_uploads_table_without_dropping_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        {
            let legacy = Connection::open(&path).unwrap();
            legacy
                .execute_batch(
                    "CREATE TABLE uploads (
                        path TEXT NOT NULL,
                        size INTEGER NOT NULL,
                        mtime INTEGER NOT NULL,
                        sha1 BLOB NOT NULL,
                        media_key TEXT NOT NULL,
                        uploaded_at INTEGER NOT NULL
                    );
                    INSERT INTO uploads VALUES (
                        '/photos/one.jpg', 1024, 1700000000, X'01020304',
                        'media-key', 1700000100
                    );",
                )
                .unwrap();
        }
        let store = HistoryStore::open(&path).unwrap();
        assert_eq!(
            store.import_legacy_uploads("one@example.com").unwrap(),
            1
        );
        assert_eq!(
            store.import_legacy_uploads("one@example.com").unwrap(),
            0
        );
        let imported = store
            .lookup("one@example.com", "/photos/one.jpg", 1024, 1_700_000_000)
            .unwrap()
            .unwrap();
        assert_eq!(imported.media_key, "media-key");
        assert_eq!(store.count().unwrap(), 1);

        let connection = Connection::open(&path).unwrap();
        let legacy_exists: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'uploads')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(legacy_exists);
    }

    #[test]
    fn clear_removes_all_upload_records() {
        let dir = tempfile::tempdir().unwrap();
        let store = HistoryStore::open(&dir.path().join("history.db")).unwrap();
        store
            .record(&record("one@example.com", 1_700_000_100), true)
            .unwrap();
        store.clear().unwrap();
        assert_eq!(store.count().unwrap(), 0);
    }
}
