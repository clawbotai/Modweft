use sqlx::SqlitePool;

pub(super) async fn run(pool: &SqlitePool) -> crate::Result<()> {
    sqlx::migrate!("./migrations").run(pool).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::migrate::Migrator;

    #[tokio::test]
    async fn upgrades_existing_database_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("existing.db").display()
        );
        let pool = SqlitePool::connect(&url).await.unwrap();
        let migrations = sqlx::migrate!("./migrations");
        let previous = Migrator {
            migrations: migrations
                .iter()
                .filter(|m| m.version <= 9)
                .cloned()
                .collect::<Vec<_>>()
                .into(),
            ..Migrator::DEFAULT
        };
        previous.run(&pool).await.unwrap();
        pool.close().await;
        let pool = SqlitePool::connect(&url).await.unwrap();
        run(&pool).await.unwrap();
        run(&pool).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name IN ('llm_calls_conversation_created','cursor_run_traces_route_received')").fetch_one(&pool).await.unwrap();
        assert_eq!(count, 2);
    }
}
