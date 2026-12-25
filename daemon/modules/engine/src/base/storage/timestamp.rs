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
