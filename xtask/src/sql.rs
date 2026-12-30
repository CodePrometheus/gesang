use std::{env, fs, io, path::Path};

use sqlx::{
    migrate::Migrator,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
};
use uuid::Uuid;

use crate::Result;

pub(crate) enum Action {
    Prepare,
    Check,
}

pub(crate) fn run(action: Action) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| io::Error::other("repository root is unavailable"))?;
    let run_id = Uuid::new_v4();
    let dir = env::temp_dir().join(format!("gesang-sql-check-{}", run_id.simple()));
    fs::create_dir_all(&dir)?;
    let path = dir.join("platform.sqlite");

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(verify_sqlite_migrations(root, &path))?;

    let verb = match action {
        Action::Prepare => "Prepared",
        Action::Check => "Validated",
    };
    println!("{verb} SQLite source migrations in {}", path.display());
    Ok(())
}

async fn verify_sqlite_migrations(root: &Path, path: &Path) -> Result<()> {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Full)
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new().connect_with(options).await?;
    Migrator::new(root.join("crates/gesang-core/migrations-sqlite").as_path())
        .await?
        .run(&pool)
        .await?;
    let directory = root.join("crates/gesang-services/migrations-sqlite");
    let table = fs::read_to_string(directory.join("table-name"))?;
    let mut services = Migrator::new(directory.as_path()).await?;
    services.dangerous_set_table_name(table.trim().to_owned());
    services.run(&pool).await?;
    let violations: Vec<(String, i64, String, i64)> = sqlx::query_as("PRAGMA foreign_key_check")
        .fetch_all(&pool)
        .await?;
    pool.close().await;
    if !violations.is_empty() {
        return Err(io::Error::other(format!(
            "SQLite foreign key violations after migration: {violations:?}"
        ))
        .into());
    }
    Ok(())
}
