//! The profile database through Turso (ADR-006): open, back up, check migrations,
//! and map rows to the JSON the Sequelize models handed to the renderer.

pub mod query;
pub mod rows;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use turso::{Builder, Connection, Database};

/// Every migration in `src/main/db/migrations`, as `SequelizeMeta` stores them.
pub const MIGRATIONS: [&str; 21] = [
    "1703902823343-create-audio.js",
    "1703902826529-create-video.js",
    "1703902843307-create-recording.js",
    "1703902870618-create-pronunciation-assessment.js",
    "1703902890550-create-conversation.js",
    "1703902896874-create-message.js",
    "1703902906296-create-speech.js",
    "1703902919847-cache-object.js",
    "1704030985573-create-transcription.js",
    "1713590784186-create-segment.js",
    "1713690537982-create-note.js",
    "1718164365171-add-language-column.js",
    "1722039161323-create-chats.js",
    "1725411577564-create-user-setting.js",
    "1726781106038-modify-chat.js",
    "1728902475236-add-deleted-at-to-recordings.js",
    "1729731114150-create-documents.js",
    "1730343273827-add-section-and-segment-to-speeches.js",
    "1788701024340-create-learning-studio.js",
    "1788789600000-add-learning-map-brief.js",
    "1788876000000-create-local-study-data.js",
];

const SCHEMA: &str = include_str!("schema.sql");
/// Rust-owned tables, applied after the schema check on every open (ADR-030).
const EXTENSIONS: &str = include_str!("extensions.sql");
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Db {
    database: Database,
}

impl Db {
    /// Open the profile database. A file still in rollback-journal mode has never been
    /// opened by Turso, which converts it to WAL for good, so it is copied first (ADR-012).
    pub async fn open(path: &Path, backup_dir: &Path) -> Result<Self, String> {
        let existed = path.exists();
        if existed && is_rollback_journal(path)? {
            backup_before_first_open(path, backup_dir)?;
        }
        let database = Builder::new_local(&path.display().to_string())
            .build()
            .await
            .map_err(|error| format!("Failed to open database: {error}"))?;
        let db = Self { database };
        let conn = db.conn()?;
        db.ensure_schema(&conn, existed).await?;
        conn.execute_batch(EXTENSIONS)
            .await
            .map_err(|error| format!("Failed to create the Rust-owned tables: {error}"))?;
        Ok(db)
    }

    /// One connection per task, each with the busy timeout `research/turso.md` measured.
    pub fn conn(&self) -> Result<Connection, String> {
        let conn = self
            .database
            .connect()
            .map_err(|error| format!("Failed to connect: {error}"))?;
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(|error| error.to_string())?;
        Ok(conn)
    }

    /// A new file gets the final schema; an existing one must already carry every
    /// migration, because the migrations themselves are not ported (ADR-013).
    async fn ensure_schema(&self, conn: &Connection, existed: bool) -> Result<(), String> {
        let has_meta = rows::query_scalar(
            conn,
            "SELECT count(*) FROM sqlite_master WHERE lower(name) = 'sequelizemeta'",
            vec![],
        )
        .await?
        .and_then(|value| value.as_i64())
        .unwrap_or(0)
            > 0;
        if !has_meta {
            if existed
                && rows::query_scalar(conn, "SELECT count(*) FROM sqlite_master", vec![])
                    .await?
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0)
                    > 0
            {
                return Err(
                    "Database has tables but no SequelizeMeta; open it once in the Electron app"
                        .into(),
                );
            }
            conn.execute_batch(SCHEMA)
                .await
                .map_err(|error| format!("Failed to create schema: {error}"))?;
            for name in MIGRATIONS {
                conn.execute("INSERT INTO SequelizeMeta (name) VALUES (?1)", [name])
                    .await
                    .map_err(|error| format!("Failed to record migration: {error}"))?;
            }
            return Ok(());
        }
        let applied = rows::query_column(conn, "SELECT name FROM SequelizeMeta", vec![]).await?;
        let pending: Vec<&str> = MIGRATIONS
            .iter()
            .copied()
            .filter(|name| !applied.iter().any(|done| done == name))
            .collect();
        if pending.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "Database needs migrations the Rust app does not run ({}); open it once in the Electron app",
                pending.join(", ")
            ))
        }
    }
}

/// Bytes 18 and 19 of the SQLite header are 1 for rollback journal and 2 for WAL.
fn is_rollback_journal(path: &Path) -> Result<bool, String> {
    let header =
        fs::read(path).map_err(|error| format!("Failed to read database header: {error}"))?;
    Ok(header.len() >= 20 && header[18] == 1 && header[19] == 1)
}

fn backup_before_first_open(path: &Path, backup_dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(backup_dir)
        .map_err(|error| format!("Failed to create backup folder: {error}"))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let destination = backup_dir.join(format!("{name}.pre-turso.{}", crate::profile::now_millis()));
    fs::copy(path, &destination).map_err(|error| format!("Failed to back up database: {error}"))?;
    Ok(destination)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on setup errors")]
mod tests {
    use super::*;

    #[tokio::test]
    async fn new_database_gets_the_schema_and_every_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("enjoy_database_dev.sqlite");
        let db = Db::open(&path, &dir.path().join("backup")).await.unwrap();
        let conn = db.conn().unwrap();
        let applied = rows::query_column(
            &conn,
            "SELECT name FROM SequelizeMeta ORDER BY name",
            vec![],
        )
        .await
        .unwrap();
        assert_eq!(applied, MIGRATIONS.map(String::from).to_vec());
        let tables = rows::query_column(
            &conn,
            "SELECT name FROM sqlite_master WHERE type = 'table' AND lower(name) = 'user_settings'",
            vec![],
        )
        .await
        .unwrap();
        assert_eq!(tables, vec!["user_settings".to_string()]);
        drop(conn);
        drop(db);
        // Reopening an up-to-date file needs no backup: it is already WAL.
        Db::open(&path, &dir.path().join("backup")).await.unwrap();
        assert!(!dir.path().join("backup").exists());
    }

    #[tokio::test]
    async fn pending_migrations_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.sqlite");
        {
            let db = Db::open(&path, &dir.path().join("backup")).await.unwrap();
            db.conn()
                .unwrap()
                .execute(
                    "DELETE FROM SequelizeMeta WHERE name LIKE '1788876000000%'",
                    (),
                )
                .await
                .unwrap();
        }
        let error = Db::open(&path, &dir.path().join("backup"))
            .await
            .err()
            .unwrap();
        assert!(
            error.contains("1788876000000-create-local-study-data.js"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn the_rust_owned_tables_exist_once_however_often_the_file_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("enjoy_database_dev.sqlite");
        for _ in 0..2 {
            let db = Db::open(&path, &dir.path().join("backup")).await.unwrap();
            let conn = db.conn().unwrap();
            let names = rows::query_column(
                &conn,
                "SELECT name FROM sqlite_master WHERE name LIKE 'collection%' ORDER BY name",
                vec![],
            )
            .await
            .unwrap();
            assert_eq!(
                names,
                [
                    "collection_items",
                    "collection_items_target",
                    "collections",
                    "collections_kind_name"
                ]
            );
        }
    }

    #[tokio::test]
    async fn an_existing_database_without_the_tables_gets_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.sqlite");
        {
            let db = Db::open(&path, &dir.path().join("backup")).await.unwrap();
            let conn = db.conn().unwrap();
            conn.execute("DROP TABLE collection_items", ())
                .await
                .unwrap();
            conn.execute("DROP TABLE collections", ()).await.unwrap();
        }
        let db = Db::open(&path, &dir.path().join("backup")).await.unwrap();
        let count = rows::query_scalar(
            &db.conn().unwrap(),
            "SELECT count(*) FROM sqlite_master WHERE name IN ('collections', 'collection_items')",
            vec![],
        )
        .await
        .unwrap();
        assert_eq!(count, Some(serde_json::json!(2)));
    }
}
