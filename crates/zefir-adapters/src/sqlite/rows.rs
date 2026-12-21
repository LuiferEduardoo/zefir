//! Shared error and column mapping helpers for the SQLite repositories.

use std::num::{NonZeroU16, NonZeroU32};
use std::str::FromStr;
use std::time::Duration;

use sqlx::Row;
use sqlx::Sqlite;
use sqlx::sqlite::SqliteRow;
use zefir_domain::Timestamp;
use zefir_domain::ports::RepositoryError;

pub(super) fn map_err(err: sqlx::Error) -> RepositoryError {
    if let sqlx::Error::Database(db) = &err
        && (db.is_unique_violation() || db.is_foreign_key_violation() || db.is_check_violation())
    {
        return RepositoryError::Conflict(db.message().to_owned());
    }
    RepositoryError::Backend(Box::new(err))
}

pub(super) fn corrupt(what: &str, err: impl std::fmt::Display) -> RepositoryError {
    RepositoryError::Corrupt(format!("{what}: {err}"))
}

pub(super) fn not_found(entity: &'static str, id: &impl ToString) -> RepositoryError {
    RepositoryError::NotFound {
        entity,
        id: id.to_string(),
    }
}

pub(super) fn get<'r, T>(row: &'r SqliteRow, column: &str) -> Result<T, RepositoryError>
where
    T: sqlx::Decode<'r, Sqlite> + sqlx::Type<Sqlite>,
{
    row.try_get(column).map_err(|e| corrupt(column, e))
}

pub(super) fn parse<T>(row: &SqliteRow, column: &str) -> Result<T, RepositoryError>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    let raw: String = get(row, column)?;
    raw.parse().map_err(|e| corrupt(column, e))
}

pub(super) fn millis(duration: Duration) -> Result<i64, RepositoryError> {
    i64::try_from(duration.as_millis()).map_err(|e| corrupt("duration", e))
}

pub(super) fn duration(row: &SqliteRow, column: &str) -> Result<Duration, RepositoryError> {
    let ms: i64 = get(row, column)?;
    u64::try_from(ms)
        .map(Duration::from_millis)
        .map_err(|e| corrupt(column, e))
}

pub(super) fn timestamp(row: &SqliteRow, column: &str) -> Result<Timestamp, RepositoryError> {
    get::<i64>(row, column).map(Timestamp::from_millis)
}

pub(super) fn port(row: &SqliteRow, column: &str) -> Result<Option<NonZeroU16>, RepositoryError> {
    get::<Option<i64>>(row, column)?
        .map(|p| {
            u16::try_from(p)
                .ok()
                .and_then(NonZeroU16::new)
                .ok_or_else(|| corrupt(column, format!("invalid port {p}")))
        })
        .transpose()
}

pub(super) fn threshold(row: &SqliteRow, column: &str) -> Result<NonZeroU32, RepositoryError> {
    let value: i64 = get(row, column)?;
    u32::try_from(value)
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| corrupt(column, format!("invalid threshold {value}")))
}
