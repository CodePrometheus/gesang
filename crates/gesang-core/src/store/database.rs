use std::{marker::PhantomData, path::Path};

use jiff::Timestamp;
use sqlx::{
    ColumnIndex, Decode, Encode, Row as _, Sqlite, SqlitePool, Type,
    query::Query as SqlxQuery,
    sqlite::{
        SqliteArguments, SqliteConnectOptions, SqliteJournalMode, SqliteRow, SqliteSynchronous,
    },
};

use crate::{Error, Result};

#[derive(Clone, Debug)]
pub(crate) struct Database(SqlitePool);

/// An active host transaction used by coordination checks and by the host's own writes.
#[derive(Debug)]
#[non_exhaustive]
pub enum CoordinationTransaction<'a, 'db> {
    /// An immediate write transaction against the configured coordination file.
    Sqlite(&'a mut sqlx::Transaction<'db, Sqlite>),
}

impl<'a, 'db> From<&'a mut sqlx::Transaction<'db, Sqlite>> for CoordinationTransaction<'a, 'db> {
    fn from(tx: &'a mut sqlx::Transaction<'db, Sqlite>) -> Self {
        Self::Sqlite(tx)
    }
}

pub(crate) struct Transaction(sqlx::Transaction<'static, Sqlite>);

impl Transaction {
    pub(crate) fn coordination(&mut self) -> CoordinationTransaction<'_, 'static> {
        CoordinationTransaction::Sqlite(&mut self.0)
    }

    pub(crate) fn executor(&mut self) -> Executor<'_> {
        Executor::Sqlite(&mut self.0)
    }

    pub(crate) async fn commit(self) -> Result<()> {
        self.0.commit().await?;
        Ok(())
    }
}

impl CoordinationTransaction<'_, '_> {
    pub(crate) fn executor(&mut self) -> Executor<'_> {
        match self {
            Self::Sqlite(connection) => Executor::Sqlite(connection),
        }
    }

    pub(crate) async fn verify(&mut self) -> Result<()> {
        let safe = match self {
            Self::Sqlite(connection) => {
                sqlx::query_scalar::<_, i64>("PRAGMA read_uncommitted")
                    .fetch_one(&mut ***connection)
                    .await?
                    == 0
            }
        };
        if !safe {
            return Err(Error::DurabilityRequired);
        }
        Ok(())
    }
}

impl Database {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self(pool)
    }

    pub(crate) fn pool(&self) -> &SqlitePool {
        &self.0
    }

    pub(crate) async fn open_sqlite(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::{fs::OpenOptions, io::ErrorKind, os::unix::fs::OpenOptionsExt};

            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
            {
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(sqlx::Error::Io(error).into()),
            }
        }
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .foreign_keys(true);
        Ok(Self(SqlitePool::connect_with(options).await?))
    }

    pub(crate) fn executor(&self) -> Executor<'_> {
        Executor::SqlitePool(&self.0)
    }

    pub(crate) async fn verify_transaction(
        &self,
        tx: &mut CoordinationTransaction<'_, '_>,
    ) -> Result<()> {
        tx.verify().await
    }

    pub(crate) async fn begin(&self) -> Result<Transaction> {
        Ok(Transaction(self.0.begin_with("BEGIN IMMEDIATE").await?))
    }

    pub(crate) async fn begin_immediate(&self) -> Result<sqlx::Transaction<'static, Sqlite>> {
        Ok(self.0.begin_with("BEGIN IMMEDIATE").await?)
    }

    pub(crate) async fn begin_read(&self) -> Result<Transaction> {
        Ok(Transaction(self.0.begin().await?))
    }

    pub(crate) async fn migrate(&self) -> Result<()> {
        self.validate_durability().await?;
        let migrator = sqlx::migrate!("./migrations-sqlite");
        self.backup_before_pending_migrations(&migrator).await?;
        migrator.run(&self.0).await?;
        Ok(())
    }

    async fn backup_before_pending_migrations(
        &self,
        migrator: &sqlx::migrate::Migrator,
    ) -> Result<()> {
        // Resolve the backing file path via PRAGMA database_list (empty for :memory: DBs).
        let db_path: Option<String> = sqlx::query_scalar(
            "SELECT file FROM pragma_database_list() WHERE name = 'main' LIMIT 1",
        )
        .fetch_optional(&self.0)
        .await?;
        let Some(db_path) = db_path.filter(|p| !p.trim().is_empty()) else {
            return Ok(());
        };
        let has_migrations_table: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
        )
        .fetch_one(&self.0)
        .await?;
        if has_migrations_table == 0 {
            return Ok(());
        }
        let applied_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations WHERE success = 1")
                .fetch_one(&self.0)
                .await?;
        let total_count = migrator.iter().count() as i64;
        if applied_count <= 0 || applied_count >= total_count {
            return Ok(());
        }
        let latest_version = migrator
            .iter()
            .map(|m| m.version)
            .max()
            .unwrap_or(total_count);
        let backup_path = format!("{db_path}.pre-mig-v{latest_version}.bak");
        if Path::new(&backup_path).exists() {
            return Ok(());
        }
        sqlx::query("VACUUM INTO ?1")
            .bind(&backup_path)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub(crate) async fn validate_durability(&self) -> Result<()> {
        let mut conn = self.0.acquire().await?;
        let (journal, synchronous, foreign_keys): (String, i64, i64) = sqlx::query_as(
            "SELECT journal_mode, synchronous, foreign_keys FROM \
             pragma_journal_mode(), pragma_synchronous(), pragma_foreign_keys()",
        )
        .fetch_one(&mut *conn)
        .await?;
        if !journal.eq_ignore_ascii_case("wal") || synchronous < 2 || foreign_keys != 1 {
            return Err(Error::DurabilityRequired);
        }
        Ok(())
    }
}

pub(crate) enum Executor<'a> {
    Sqlite(&'a mut sqlx::SqliteConnection),
    SqlitePool(&'a SqlitePool),
}

// The macro expands shared coordination SQL fragments for SQLite under its writer lock.
macro_rules! statement {
    ($($part:tt),+ $(,)?) => {
        concat!($($crate::store::database::fragment!($part)),+)
    };
}

macro_rules! fragment {
    (clock) => {
        "(CAST(ROUND(unixepoch('subsec') * 1000) AS INTEGER) * 1000)"
    };
    ((lease $parameter:literal)) => {
        concat!(
            "(",
            $crate::store::database::fragment!(clock),
            " + $",
            stringify!($parameter),
            " * 1000)",
        )
    };
    ([$_unused:literal, $sqlite:literal]) => {
        $sqlite
    };
    ($sql:literal) => {
        $sql
    };
}

pub(crate) use {fragment, statement};

pub(crate) enum Target<'e> {
    Connection(&'e mut sqlx::SqliteConnection),
    Pool(&'e SqlitePool),
}

pub(crate) struct Query<'e, 'q> {
    target: Target<'e>,
    query: SqlxQuery<'q, Sqlite, SqliteArguments>,
}

pub(crate) struct Row(SqliteRow);

impl Row {
    pub(crate) fn try_get<'r, T, I>(&'r self, index: I) -> sqlx::Result<T>
    where
        T: Type<Sqlite> + Decode<'r, Sqlite>,
        I: ColumnIndex<SqliteRow>,
    {
        self.0.try_get(index)
    }

    pub(crate) fn timestamp(&self, column: &str) -> sqlx::Result<Timestamp> {
        sqlite_timestamp(column, self.0.try_get(column)?)
    }

    pub(crate) fn optional_timestamp(&self, column: &str) -> sqlx::Result<Option<Timestamp>> {
        self.0
            .try_get::<Option<i64>, _>(column)?
            .map(|value| sqlite_timestamp(column, value))
            .transpose()
    }
}

fn sqlite_timestamp(column: &str, micros: i64) -> sqlx::Result<Timestamp> {
    Timestamp::from_microsecond(micros).map_err(|source| sqlx::Error::ColumnDecode {
        index: column.into(),
        source: source.into(),
    })
}

pub(crate) fn query<'e, 'q>(executor: Executor<'e>, sql: &'static str) -> Query<'e, 'q> {
    let target = match executor {
        Executor::Sqlite(conn) => Target::Connection(conn),
        Executor::SqlitePool(pool) => Target::Pool(pool),
    };
    Query {
        target,
        query: sqlx::query(sql),
    }
}

impl Query<'_, '_> {
    pub(crate) fn bind<'v, T>(mut self, value: T) -> Self
    where
        T: Type<Sqlite> + Encode<'v, Sqlite>,
    {
        self.query = self.query.bind(value);
        self
    }

    pub(crate) fn bind_timestamp(self, value: Timestamp) -> Self {
        self.bind_optional_timestamp(Some(value))
    }

    pub(crate) fn bind_optional_timestamp(self, value: Option<Timestamp>) -> Self {
        // SQLite stores Unix microseconds, flooring negative fractional values.
        self.bind(value.map(|time| time.as_nanosecond().div_euclid(1_000) as i64))
    }

    pub(crate) async fn execute(self) -> sqlx::Result<u64> {
        let result = match self.target {
            Target::Connection(conn) => self.query.execute(conn).await?,
            Target::Pool(pool) => self.query.execute(pool).await?,
        };
        Ok(result.rows_affected())
    }

    pub(crate) async fn fetch_one(self) -> sqlx::Result<Row> {
        let row = match self.target {
            Target::Connection(conn) => self.query.fetch_one(conn).await?,
            Target::Pool(pool) => self.query.fetch_one(pool).await?,
        };
        Ok(Row(row))
    }

    pub(crate) async fn fetch_optional(self) -> sqlx::Result<Option<Row>> {
        let row = match self.target {
            Target::Connection(conn) => self.query.fetch_optional(conn).await?,
            Target::Pool(pool) => self.query.fetch_optional(pool).await?,
        };
        Ok(row.map(Row))
    }

    pub(crate) async fn fetch_all(self) -> sqlx::Result<Vec<Row>> {
        let rows = match self.target {
            Target::Connection(conn) => self.query.fetch_all(conn).await?,
            Target::Pool(pool) => self.query.fetch_all(pool).await?,
        };
        Ok(rows.into_iter().map(Row).collect())
    }
}

pub(crate) struct ScalarQuery<'e, 'q, T>(Query<'e, 'q>, PhantomData<T>);

pub(crate) fn query_scalar<'e, 'q, T>(
    executor: Executor<'e>,
    sql: &'static str,
) -> ScalarQuery<'e, 'q, T> {
    ScalarQuery(query(executor, sql), PhantomData)
}

impl<T> ScalarQuery<'_, '_, T>
where
    T: Type<Sqlite> + for<'r> Decode<'r, Sqlite>,
{
    pub(crate) fn bind<'v, V>(self, value: V) -> Self
    where
        V: Type<Sqlite> + Encode<'v, Sqlite>,
    {
        Self(self.0.bind(value), self.1)
    }

    pub(crate) async fn fetch_one(self) -> sqlx::Result<T> {
        self.0.fetch_one().await?.try_get(0)
    }

    pub(crate) async fn fetch_optional(self) -> sqlx::Result<Option<T>> {
        self.0
            .fetch_optional()
            .await?
            .map(|row| row.try_get(0))
            .transpose()
    }

    pub(crate) async fn fetch_all(self) -> sqlx::Result<Vec<T>> {
        self.0
            .fetch_all()
            .await?
            .iter()
            .map(|row| row.try_get(0))
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod timestamp_tests {
    use super::*;

    const LEGACY_TIMESTAMPS: [(&str, i64); 4] = [
        ("1969-12-31T23:59:58.123456789Z", -1_876_544),
        ("1969-12-31T23:59:59.999999999Z", -1),
        ("1999-12-31T23:59:59.999999999Z", 946_684_799_999_999),
        ("2026-11-20T16:00:00.120300400+08:00", 1_795_161_600_120_300),
    ];

    #[tokio::test]
    async fn sqlite_timestamps_match_legacy_microseconds() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        for (input, micros) in LEGACY_TIMESTAMPS {
            let row = query(
                Executor::SqlitePool(&pool),
                "SELECT $1 AS actual, $2 AS legacy, $3 AS absent",
            )
            .bind_timestamp(input.parse().unwrap())
            .bind(micros)
            .bind_optional_timestamp(None)
            .fetch_one()
            .await
            .unwrap();
            assert_eq!(row.try_get::<i64, _>("actual").unwrap(), micros, "{input}");
            let legacy = row.timestamp("legacy").unwrap();
            assert_eq!(legacy, Timestamp::from_microsecond(micros).unwrap());
            assert_eq!(row.optional_timestamp("actual").unwrap(), Some(legacy));
            assert_eq!(row.optional_timestamp("absent").unwrap(), None);
        }
    }
}
