use jiff::{Timestamp, civil::DateTime as CivilDateTime, tz::TimeZone};
use sqlx::{
    Decode, Encode, Sqlite, Type,
    encode::IsNull,
    error::BoxDynError,
    sqlite::{SqliteArgumentsBuffer, SqliteTypeInfo, SqliteValueRef},
};

const FORMAT: &str = "%F %T%.f";

/// A `Timestamp` stored in SQLite as the naive UTC text that SQLx's chrono support wrote.
///
/// SQLx has no jiff support, so this type converts between `Timestamp` and the legacy
/// `YYYY-MM-DD HH:MM:SS[.fraction]` text format for the SQLite `TIMESTAMP` columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct StoredTimestamp(Timestamp);

impl From<Timestamp> for StoredTimestamp {
    fn from(value: Timestamp) -> Self {
        Self(value)
    }
}

impl From<StoredTimestamp> for Timestamp {
    fn from(value: StoredTimestamp) -> Self {
        value.0
    }
}

impl Type<Sqlite> for StoredTimestamp {
    fn type_info() -> SqliteTypeInfo {
        <String as Type<Sqlite>>::type_info()
    }

    fn compatible(ty: &SqliteTypeInfo) -> bool {
        <String as Type<Sqlite>>::compatible(ty)
    }
}

impl Encode<'_, Sqlite> for StoredTimestamp {
    fn encode_by_ref(&self, buf: &mut SqliteArgumentsBuffer) -> std::result::Result<IsNull, BoxDynError> {
        let text = self.0.to_zoned_datetime(TimeZone::UTC).strftime(FORMAT).to_string();
        <String as Encode<Sqlite>>::encode(text, buf)
    }
}

impl<'r> Decode<'r, Sqlite> for StoredTimestamp {
    fn decode(value: SqliteValueRef<'r>) -> std::result::Result<Self, BoxDynError> {
        let text = <&str as Decode<Sqlite>>::decode(value)?;
        let value = CivilDateTime::strptime(FORMAT, text)?;
        Ok(Self(value.to_zoned_datetime(TimeZone::UTC)?.timestamp()))
    }
}

#[cfg(test)]
mod tests {
    use testresult::TestResult;

    use super::*;

    // Compatibility: rows are sorted by the stored text, so the test reads and writes the text itself.
    #[tokio::test]
    async fn stored_timestamp_round_trips_through_timestamp_columns() -> TestResult {
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await?;
        sqlx::query("CREATE TABLE events (id INTEGER PRIMARY KEY, created_at TIMESTAMP NOT NULL)")
            .execute(&db)
            .await?;
        for (id, text) in [(1, "2026-09-30 00:00:00"), (2, "2026-09-30 00:00:00.120"), (3, "2026-09-29 23:59:59.999999999")] {
            sqlx::query("INSERT INTO events (id, created_at) VALUES (?, ?)").bind(id).bind(text).execute(&db).await?;
        }

        let rows: Vec<(i64, StoredTimestamp)> = sqlx::query_as("SELECT id, created_at FROM events ORDER BY created_at ASC").fetch_all(&db).await?;
        let ordered: Vec<(i64, Timestamp)> = rows.into_iter().map(|(id, timestamp)| (id, timestamp.into())).collect();
        assert_eq!(
            ordered,
            vec![
                (3, "2026-09-29T23:59:59.999999999Z".parse::<Timestamp>()?),
                (1, "2026-09-30T00:00:00Z".parse::<Timestamp>()?),
                (2, "2026-09-30T00:00:00.12Z".parse::<Timestamp>()?),
            ]
        );

        let inserted = StoredTimestamp::from("2026-09-30T00:00:00.123456789Z".parse::<Timestamp>()?);
        sqlx::query("INSERT INTO events (id, created_at) VALUES (?, ?)").bind(4).bind(inserted).execute(&db).await?;
        let written: String = sqlx::query_scalar("SELECT created_at FROM events WHERE id = 4").fetch_one(&db).await?;
        assert_eq!(written, "2026-09-30 00:00:00.123456789");
        let stored: StoredTimestamp = sqlx::query_scalar("SELECT created_at FROM events WHERE id = 4").fetch_one(&db).await?;
        assert_eq!(Timestamp::from(stored), "2026-09-30T00:00:00.123456789Z".parse::<Timestamp>()?);

        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM events ORDER BY created_at ASC").fetch_all(&db).await?;
        assert_eq!(ids, vec![3, 1, 2, 4]);
        Ok(())
    }

    // Compatibility: databases hold the text that was written before jiff.
    #[tokio::test]
    async fn stored_timestamp_reads_naive_utc_text_written_before_jiff() -> TestResult {
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await?;
        for (text, expected_text, expected) in [
            ("2026-09-30 00:00:00", "2026-09-30 00:00:00", "2026-09-30T00:00:00Z"),
            ("2026-09-30 00:00:00.120", "2026-09-30 00:00:00.12", "2026-09-30T00:00:00.12Z"),
            ("2026-09-30 00:00:00.123456789", "2026-09-30 00:00:00.123456789", "2026-09-30T00:00:00.123456789Z"),
        ] {
            let stored: StoredTimestamp = sqlx::query_scalar("SELECT ?1").bind(text).fetch_one(&db).await?;
            let timestamp = Timestamp::from(stored);
            assert_eq!(timestamp, expected.parse::<Timestamp>()?);

            let written: String = sqlx::query_scalar("SELECT ?1").bind(StoredTimestamp::from(timestamp)).fetch_one(&db).await?;
            assert_eq!(written, expected_text);

            let seconds: i64 = sqlx::query_scalar("SELECT CAST(strftime('%s', ?1) AS INTEGER)").bind(&written).fetch_one(&db).await?;
            assert_eq!(seconds, timestamp.as_second());
        }
        Ok(())
    }
}
