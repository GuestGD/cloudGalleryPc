use crate::storage::config::AppConfig;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DB_NAME: &str = "cloud_gallery.db";

fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn open_db(db_path: &PathBuf) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::default())?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(conn)
}

pub fn init(db_path: &PathBuf) -> rusqlite::Result<()> {
    let conn = open_db(db_path)?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS vaults (
            id TEXT PRIMARY KEY,
            provider TEXT NOT NULL,
            title TEXT NOT NULL,
            config_json TEXT NOT NULL DEFAULT '{}',
            sync_cursor TEXT NOT NULL DEFAULT '0'
        );

        CREATE TABLE IF NOT EXISTS cloud_items (
            item_key TEXT PRIMARY KEY,
            vault_id TEXT NOT NULL,
            remote_id TEXT NOT NULL,
            msg_id INTEGER NOT NULL,
            title TEXT NOT NULL,
            size INTEGER NOT NULL,
            ext TEXT NOT NULL,
            date INTEGER NOT NULL,
            text TEXT NOT NULL DEFAULT '',
            tags_json TEXT NOT NULL DEFAULT '[]',
            url TEXT NOT NULL DEFAULT '',
            url_fetched_at INTEGER NOT NULL DEFAULT 0,
            provider_meta_json TEXT NOT NULL DEFAULT '{}',
            sync_status TEXT NOT NULL DEFAULT 'pending',
            error_message TEXT NOT NULL DEFAULT '',
            local_path TEXT NOT NULL DEFAULT '',
            downloaded_at INTEGER NOT NULL DEFAULT 0
        );

        CREATE INDEX IF NOT EXISTS idx_cloud_items_vault_status
            ON cloud_items(vault_id, sync_status);
        CREATE INDEX IF NOT EXISTS idx_cloud_items_vault_msg
            ON cloud_items(vault_id, msg_id);
        "#,
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct CloudItemInput {
    pub item_key: String,
    pub remote_id: String,
    pub msg_id: i64,
    pub title: String,
    pub size: i64,
    pub ext: String,
    pub date: i64,
    pub text: String,
    pub tags_json: String,
    pub url: String,
    pub provider_meta_json: String,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub total_items: i64,
    pub downloaded_count: i64,
    pub pending_count: i64,
    pub deleted_locally_count: i64,
    pub error_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecentItem {
    pub item_key: String,
    pub title: String,
    pub size: i64,
    pub ext: String,
    pub date: i64,
    pub sync_status: String,
    pub error_message: String,
    pub local_path: String,
}

pub struct Db {
    db_path: PathBuf,
}

impl Db {
    pub fn new(app_data_dir: &PathBuf) -> Self {
        Self {
            db_path: app_data_dir.join(DB_NAME),
        }
    }

    pub fn init(&self) -> rusqlite::Result<()> {
        init(&self.db_path)
    }

    pub fn upsert_vault(&self, vault_id: &str, provider: &str, title: &str, config_json: &str, sync_cursor: &str) -> rusqlite::Result<()> {
        let conn = open_db(&self.db_path)?;
        conn.execute(
            r#"
            INSERT INTO vaults (id, provider, title, config_json, sync_cursor)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(id) DO UPDATE SET
                provider = excluded.provider,
                title = excluded.title,
                config_json = excluded.config_json,
                sync_cursor = excluded.sync_cursor
            "#,
            params![vault_id, provider, title, config_json, sync_cursor],
        )?;
        Ok(())
    }

    pub fn get_sync_cursor(&self, vault_id: &str) -> rusqlite::Result<i64> {
        let conn = open_db(&self.db_path)?;
        let row: Option<i64> = conn.query_row(
            "SELECT sync_cursor FROM vaults WHERE id = ?1",
            params![vault_id],
            |r| r.get(0),
        ).optional()?;
        Ok(row.unwrap_or(0))
    }

    pub fn get_max_msg_id(&self, vault_id: &str) -> rusqlite::Result<Option<i64>> {
        let conn = open_db(&self.db_path)?;
        let row: Option<Option<i64>> = conn.query_row(
            "SELECT MAX(msg_id) FROM cloud_items WHERE vault_id = ?1",
            params![vault_id],
            |r| r.get(0),
        ).optional()?;
        Ok(row.flatten())
    }

    pub fn upsert_items(&self, vault_id: &str, items: &[CloudItemInput]) -> rusqlite::Result<usize> {
        let mut conn = open_db(&self.db_path)?;
        let tx = conn.transaction()?;
        let mut count = 0;
        for item in items {
            tx.execute(
                r#"
                INSERT INTO cloud_items (
                    item_key, vault_id, remote_id, msg_id, title, size, ext, date,
                    text, tags_json, url, url_fetched_at, provider_meta_json, sync_status
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                ON CONFLICT(item_key) DO UPDATE SET
                    remote_id = excluded.remote_id,
                    msg_id = excluded.msg_id,
                    title = excluded.title,
                    size = excluded.size,
                    ext = excluded.ext,
                    date = excluded.date,
                    text = excluded.text,
                    tags_json = excluded.tags_json,
                    url = excluded.url,
                    url_fetched_at = excluded.url_fetched_at,
                    provider_meta_json = excluded.provider_meta_json
                "#,
                params![
                    item.item_key, vault_id, item.remote_id, item.msg_id, item.title,
                    item.size, item.ext, item.date, item.text, item.tags_json,
                    item.url, now_ts(), item.provider_meta_json, "pending"
                ],
            )?;
            count += 1;
        }
        tx.commit()?;
        Ok(count)

    }

    pub fn get_pending_items(&self, vault_id: &str) -> rusqlite::Result<Vec<CloudItemRow>> {
        let conn = open_db(&self.db_path)?;
        let mut stmt = conn.prepare(
            "SELECT item_key, remote_id, msg_id, title, size, ext, date, text, tags_json, url, local_path
             FROM cloud_items WHERE vault_id = ?1 AND sync_status = 'pending'
             ORDER BY date DESC"
        )?;
        let rows = stmt.query_map(params![vault_id], |r| {
            Ok(CloudItemRow {
                item_key: r.get(0)?,
                remote_id: r.get(1)?,
                msg_id: r.get(2)?,
                title: r.get(3)?,
                size: r.get(4)?,
                ext: r.get(5)?,
                date: r.get(6)?,
                text: r.get(7)?,
                tags_json: r.get(8)?,
                url: r.get(9)?,
                local_path: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_downloaded_items(&self, vault_id: &str) -> rusqlite::Result<Vec<CloudItemRow>> {
        let conn = open_db(&self.db_path)?;
        let mut stmt = conn.prepare(
            "SELECT item_key, remote_id, msg_id, title, size, ext, date, text, tags_json, url, local_path
             FROM cloud_items WHERE vault_id = ?1 AND sync_status = 'downloaded'
             ORDER BY date DESC"
        )?;
        let rows = stmt.query_map(params![vault_id], |r| {
            Ok(CloudItemRow {
                item_key: r.get(0)?,
                remote_id: r.get(1)?,
                msg_id: r.get(2)?,
                title: r.get(3)?,
                size: r.get(4)?,
                ext: r.get(5)?,
                date: r.get(6)?,
                text: r.get(7)?,
                tags_json: r.get(8)?,
                url: r.get(9)?,
                local_path: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn mark_downloaded(&self, item_key: &str, local_path: &str) -> rusqlite::Result<()> {
        let conn = open_db(&self.db_path)?;
        conn.execute(
            "UPDATE cloud_items SET sync_status = 'downloaded', local_path = ?1, downloaded_at = ?2, error_message = '' WHERE item_key = ?3",
            params![local_path, now_ts(), item_key],
        )?;
        Ok(())
    }

    pub fn mark_pending(&self, item_key: &str) -> rusqlite::Result<()> {
        let conn = open_db(&self.db_path)?;
        conn.execute(
            "UPDATE cloud_items SET sync_status = 'pending', local_path = '', error_message = '' WHERE item_key = ?1",
            params![item_key],
        )?;
        Ok(())
    }

    pub fn mark_error(&self, item_key: &str, error_message: &str) -> rusqlite::Result<()> {
        let conn = open_db(&self.db_path)?;
        conn.execute(
            "UPDATE cloud_items SET sync_status = 'error', error_message = ?1 WHERE item_key = ?2",
            params![error_message, item_key],
        )?;
        Ok(())
    }

    pub fn update_item_url(&self, item_key: &str, url: &str) -> rusqlite::Result<()> {
        let conn = open_db(&self.db_path)?;
        conn.execute(
            "UPDATE cloud_items SET url = ?1, url_fetched_at = ?2 WHERE item_key = ?3",
            params![url, now_ts(), item_key],
        )?;
        Ok(())
    }

    pub fn mark_deleted_locally(&self, item_key: &str) -> rusqlite::Result<()> {
        let conn = open_db(&self.db_path)?;
        conn.execute(
            "UPDATE cloud_items SET sync_status = 'deleted_locally', local_path = '' WHERE item_key = ?1",
            params![item_key],
        )?;
        Ok(())
    }

    pub fn reset_errors_to_pending(&self, vault_id: &str) -> rusqlite::Result<usize> {
        let conn = open_db(&self.db_path)?;
        let n = conn.execute(
            "UPDATE cloud_items SET sync_status = 'pending', error_message = '' WHERE vault_id = ?1 AND sync_status = 'error'",
            params![vault_id],
        )?;
        Ok(n)
    }

    pub fn get_stats(&self, vault_id: &str) -> rusqlite::Result<Stats> {
        let conn = open_db(&self.db_path)?;
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM cloud_items WHERE vault_id = ?1",
            params![vault_id],
            |r| r.get(0),
        ).unwrap_or(0);
        let downloaded: i64 = conn.query_row(
            "SELECT COUNT(*) FROM cloud_items WHERE vault_id = ?1 AND sync_status = 'downloaded'",
            params![vault_id],
            |r| r.get(0),
        ).unwrap_or(0);
        let pending: i64 = conn.query_row(
            "SELECT COUNT(*) FROM cloud_items WHERE vault_id = ?1 AND sync_status = 'pending'",
            params![vault_id],
            |r| r.get(0),
        ).unwrap_or(0);
        let deleted: i64 = conn.query_row(
            "SELECT COUNT(*) FROM cloud_items WHERE vault_id = ?1 AND sync_status = 'deleted_locally'",
            params![vault_id],
            |r| r.get(0),
        ).unwrap_or(0);
        let error: i64 = conn.query_row(
            "SELECT COUNT(*) FROM cloud_items WHERE vault_id = ?1 AND sync_status = 'error'",
            params![vault_id],
            |r| r.get(0),
        ).unwrap_or(0);
        Ok(Stats {
            total_items: total,
            downloaded_count: downloaded,
            pending_count: pending,
            deleted_locally_count: deleted,
            error_count: error,
        })
    }

    pub fn get_recent_items(&self, vault_id: &str, limit: i64) -> rusqlite::Result<Vec<RecentItem>> {
        let conn = open_db(&self.db_path)?;
        let mut stmt = conn.prepare(
            "SELECT item_key, title, size, ext, date, sync_status, error_message, local_path
             FROM cloud_items WHERE vault_id = ?1
             ORDER BY date DESC
             LIMIT ?2"
        )?;
        let rows = stmt.query_map(params![vault_id, limit], |r| {
            Ok(RecentItem {
                item_key: r.get(0)?,
                title: r.get(1)?,
                size: r.get(2)?,
                ext: r.get(3)?,
                date: r.get(4)?,
                sync_status: r.get(5)?,
                error_message: r.get(6)?,
                local_path: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_error_items(&self, vault_id: &str, limit: usize) -> rusqlite::Result<Vec<RecentItem>> {
        let conn = open_db(&self.db_path)?;
        let mut stmt = conn.prepare(
            "SELECT item_key, title, size, ext, date, sync_status, error_message, local_path
             FROM cloud_items WHERE vault_id = ?1 AND sync_status = 'error'
             ORDER BY date DESC, msg_id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![vault_id, limit], |r| {
            Ok(RecentItem {
                item_key: r.get(0)?,
                title: r.get(1)?,
                size: r.get(2)?,
                ext: r.get(3)?,
                date: r.get(4)?,
                sync_status: r.get(5)?,
                error_message: r.get(6)?,
                local_path: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn save_vault_config(&self, vault_id: &str, config: &AppConfig) -> rusqlite::Result<()> {
        let config_json = serde_json::to_string(config).unwrap_or_default();
        let conn = open_db(&self.db_path)?;
        conn.execute(
            "UPDATE vaults SET config_json = ?1 WHERE id = ?2",
            params![config_json, vault_id],
        )?;
        Ok(())
    }

    pub fn reset_deleted_locally_to_pending(&self, vault_id: &str) -> rusqlite::Result<usize> {
        let conn = open_db(&self.db_path)?;
        let n = conn.execute(
            "UPDATE cloud_items SET sync_status = 'pending', local_path = '', error_message = '' WHERE vault_id = ?1 AND sync_status = 'deleted_locally'",
            params![vault_id],
        )?;
        Ok(n)
    }
}

#[derive(Debug, Clone)]
pub struct CloudItemRow {
    pub item_key: String,
    pub remote_id: String,
    pub msg_id: i64,
    pub title: String,
    pub size: i64,
    pub ext: String,
    pub date: i64,
    pub text: String,
    pub tags_json: String,
    pub url: String,
    pub local_path: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_db() -> (Db, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "cloudgallery_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&dir);
        let db = Db::new(&dir);
        db.init().unwrap();
        (db, dir)
    }

    fn sample_item() -> CloudItemInput {
        CloudItemInput {
            item_key: "vk_default:doc1_2".to_string(),
            remote_id: "doc1_2".to_string(),
            msg_id: 10,
            title: "тестовый файл".to_string(),
            size: 1234,
            ext: ".txt".to_string(),
            date: 1700000000,
            text: "текст #тег".to_string(),
            tags_json: r##"["#тег"]"##.to_string(),
            url: "https://example.com/f.txt".to_string(),
            provider_meta_json: r#"{}"#.to_string(),
        }
    }

    #[test]
    fn test_upsert_and_stats() {
        let (db, _dir) = temp_db();
        let vault = "vault_test";
        db.upsert_vault(vault, "vk", "VK", "{}", "0").unwrap();
        let n = db.upsert_items(vault, &[sample_item()]).unwrap();
        assert_eq!(n, 1);

        let stats = db.get_stats(vault).unwrap();
        assert_eq!(stats.total_items, 1);
        assert_eq!(stats.pending_count, 1);
        assert_eq!(stats.downloaded_count, 0);
    }

    #[test]
    fn test_mark_downloaded_and_pending() {
        let (db, _dir) = temp_db();
        let vault = "vault_test";
        db.upsert_vault(vault, "vk", "VK", "{}", "0").unwrap();
        db.upsert_items(vault, &[sample_item()]).unwrap();

        let key = "vk_default:doc1_2";
        db.mark_downloaded(key, "/tmp/file.txt").unwrap();
        let stats = db.get_stats(vault).unwrap();
        assert_eq!(stats.downloaded_count, 1);
        assert_eq!(stats.pending_count, 0);

        db.mark_error(key, "some error").unwrap();
        let stats = db.get_stats(vault).unwrap();
        assert_eq!(stats.error_count, 1);
        assert_eq!(stats.downloaded_count, 0);

        let n = db.reset_errors_to_pending(vault).unwrap();
        assert_eq!(n, 1);
        let stats = db.get_stats(vault).unwrap();
        assert_eq!(stats.pending_count, 1);
        assert_eq!(stats.error_count, 0);
    }

    #[test]
    fn test_get_pending_items() {
        let (db, _dir) = temp_db();
        let vault = "vault_test";
        db.upsert_vault(vault, "vk", "VK", "{}", "0").unwrap();
        db.upsert_items(vault, &[sample_item()]).unwrap();

        let pending = db.get_pending_items(vault).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].item_key, "vk_default:doc1_2");
        assert_eq!(pending[0].msg_id, 10);
    }

    #[test]
    fn test_max_msg_id() {
        let (db, _dir) = temp_db();
        let vault = "vault_test";
        db.upsert_vault(vault, "vk", "VK", "{}", "0").unwrap();
        assert_eq!(db.get_max_msg_id(vault).unwrap(), None);

        db.upsert_items(vault, &[sample_item()]).unwrap();
        assert_eq!(db.get_max_msg_id(vault).unwrap(), Some(10));
    }
}

