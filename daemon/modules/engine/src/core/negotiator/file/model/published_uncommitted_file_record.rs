use jiff::Timestamp;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

#[derive(Clone)]
pub struct PublishedUncommittedFileRecord {
    pub id: String,
    pub file_path: String,
    pub file_name: String,
    pub size: Option<i64>,
    pub received_bytes: i64,
    pub block_size: u32,
    pub attrs: Option<String>,
    pub source_owned: bool,
    pub source_modified_at: Option<i64>,
    pub priority: i64,
    pub status: PublishedUncommittedFileRecordStatus,
    pub failed_reason: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishedUncommittedFileRecordStatus {
    Unknown,
    Receiving,
    Pending,
    Processing,
    Failed,
    Canceled,
}

impl sqlx::Type<sqlx::Sqlite> for PublishedUncommittedFileRecordStatus {
    fn type_info() -> <sqlx::Sqlite as sqlx::Database>::TypeInfo {
        <str as sqlx::Type<sqlx::Sqlite>>::type_info()
    }
}

impl sqlx::Encode<'_, sqlx::Sqlite> for PublishedUncommittedFileRecordStatus {
    fn encode_by_ref(&self, buf: &mut <sqlx::Sqlite as sqlx::Database>::ArgumentBuffer) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        let s = match self {
            PublishedUncommittedFileRecordStatus::Unknown => "Unknown",
            PublishedUncommittedFileRecordStatus::Receiving => "Receiving",
            PublishedUncommittedFileRecordStatus::Pending => "Pending",
            PublishedUncommittedFileRecordStatus::Processing => "Processing",
            PublishedUncommittedFileRecordStatus::Failed => "Failed",
            PublishedUncommittedFileRecordStatus::Canceled => "Canceled",
        };
        <&str as sqlx::Encode<sqlx::Sqlite>>::encode_by_ref(&s, buf)
    }
}

impl sqlx::Decode<'_, sqlx::Sqlite> for PublishedUncommittedFileRecordStatus {
    fn decode(value: <sqlx::Sqlite as sqlx::Database>::ValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
        let s = <String as sqlx::Decode<'_, sqlx::Sqlite>>::decode(value)?;
        match s.as_str() {
            "Receiving" => Ok(PublishedUncommittedFileRecordStatus::Receiving),
            "Pending" => Ok(PublishedUncommittedFileRecordStatus::Pending),
            "Processing" => Ok(PublishedUncommittedFileRecordStatus::Processing),
            "Failed" => Ok(PublishedUncommittedFileRecordStatus::Failed),
            "Canceled" => Ok(PublishedUncommittedFileRecordStatus::Canceled),
            _ => Ok(PublishedUncommittedFileRecordStatus::Unknown),
        }
    }
}

#[derive(Clone)]
pub struct PublishedUncommittedBlockRecord {
    pub file_id: String,
    pub block_hash: OmniHash,
    pub rank: u32,
    pub index: u32,
}
