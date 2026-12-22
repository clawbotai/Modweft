//! Initializes and configures SQLite storage.
use std::{
    str::FromStr,
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    SqlitePool,
};

use crate::Result;

use super::{migrations, writer::WriteCoordinator};

#[derive(Clone)]
pub struct Store {
    pub(super) detailed_logging: Arc<AtomicBool>,
    pub(crate) pool: SqlitePool,
    pub(crate) writes: WriteCoordinator,
}

impl Store {
    pub async fn connect(database_url: &str) -> Result<Self> {
        let options = SqliteConnectOptions::from_str(database_url)?
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .pragma("temp_store", "MEMORY")
            .pragma("cache_size", "-32000")
            .pragma("mmap_size", "134217728")
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(options)
            .await?;
        migrations::run(&pool).await?;
        let value: String = sqlx::query_scalar(
            "SELECT value_json FROM service_settings WHERE setting_key = 'llm_detailed_logging'",
        )
        .fetch_one(&pool)
        .await?;
        Ok(Self {
            detailed_logging: Arc::new(AtomicBool::new(serde_json::from_str(&value)?)),
            pool,
            writes: WriteCoordinator::default(),
        })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn logging_flag_is_shared_and_reloaded_on_connect() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", dir.path().join("logging.db").display());
        let store = Store::connect(&url).await.unwrap();
        assert!(!store.detailed_logging());
        store.clone().set_detailed_logging(true).await.unwrap();
        assert!(store.detailed_logging());
        store.pool.close().await;
        let reopened = Store::connect(&url).await.unwrap();
        assert!(reopened.detailed_logging());
        reopened.set_detailed_logging(false).await.unwrap();
        assert!(!reopened.detailed_logging());
    }
}
