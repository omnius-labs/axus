use jiff::Timestamp;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::model::{SubscribedFile, SubscribedFileStatus};

#[derive(Clone)]
pub struct SubscribedFileRecord {
    pub id: String,
    pub root_hash: OmniHash,
    pub output_directory: String,
    pub output_name: String,
    pub rank: u32,
    pub block_count_downloaded: u32,
    pub block_count_total: u32,
    pub attrs: Option<String>,
    pub priority: i64,
    pub status: SubscribedFileRecordStatus,
    pub failed_reason: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl SubscribedFileRecord {
    /// root block を復号する前は root の rank が分からないため、file と root block の rank にこの値を使う
    pub const UNKNOWN_ROOT_RANK: u32 = u32::MAX;

    const TEMPORARY_SEPARATOR: &str = ".axus-";
    const TEMPORARY_SUFFIX: &str = ".part";

    pub fn temporary_output_name(output_name: &str, id: &str) -> String {
        format!(".{output_name}{}{id}{}", Self::TEMPORARY_SEPARATOR, Self::TEMPORARY_SUFFIX)
    }

    pub fn temporary_output_path(&self) -> std::path::PathBuf {
        std::path::Path::new(&self.output_directory).join(Self::temporary_output_name(&self.output_name, &self.id))
    }

    pub fn is_reserved_output_name(name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        let Some(name) = name.strip_prefix('.').and_then(|name| name.strip_suffix(Self::TEMPORARY_SUFFIX)) else {
            return false;
        };
        let Some((entry, id)) = name.rsplit_once(Self::TEMPORARY_SEPARATOR) else {
            return false;
        };
        let mut parts = id.split('.');
        let (Some(seconds), Some(nanos), Some(random), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        let (Ok(seconds_value), Ok(nanos_value)) = (seconds.parse::<i64>(), nanos.parse::<u32>()) else {
            return false;
        };
        !entry.is_empty()
            && seconds_value.to_string() == seconds
            && format!("{nanos_value:09}") == nanos
            && nanos_value < 1_000_000_000
            && random.len().is_multiple_of(2)
            && random.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }

    pub fn output_path(&self) -> std::path::PathBuf {
        std::path::Path::new(&self.output_directory).join(&self.output_name)
    }
}

impl From<SubscribedFileRecord> for SubscribedFile {
    fn from(file: SubscribedFileRecord) -> Self {
        let status = match file.status {
            SubscribedFileRecordStatus::Downloading => SubscribedFileStatus::Downloading,
            SubscribedFileRecordStatus::Decoding => SubscribedFileStatus::Decoding,
            SubscribedFileRecordStatus::Finalizing => SubscribedFileStatus::Finalizing,
            SubscribedFileRecordStatus::Completed => SubscribedFileStatus::Completed,
            SubscribedFileRecordStatus::Canceled => SubscribedFileStatus::Canceled,
            SubscribedFileRecordStatus::Failed | SubscribedFileRecordStatus::Unknown => SubscribedFileStatus::Failed,
        };
        Self {
            id: file.id,
            root_hash: file.root_hash,
            output_name: file.output_name,
            rank: (file.rank != SubscribedFileRecord::UNKNOWN_ROOT_RANK).then_some(file.rank),
            block_count_downloaded: file.block_count_downloaded,
            block_count_total: file.block_count_total,
            status,
            failed_reason: file.failed_reason,
            created_at: file.created_at,
            updated_at: file.updated_at,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum SubscribedFileRecordStatus {
    Unknown,
    Downloading,
    Decoding,
    Finalizing,
    Completed,
    Failed,
    Canceled,
}

impl SubscribedFileRecordStatus {
    /// Whether the row still has work to do. A row that has ended never becomes active again.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Downloading | Self::Decoding | Self::Finalizing)
    }
}

impl sqlx::Type<sqlx::Sqlite> for SubscribedFileRecordStatus {
    fn type_info() -> <sqlx::Sqlite as sqlx::Database>::TypeInfo {
        <str as sqlx::Type<sqlx::Sqlite>>::type_info()
    }
}

impl sqlx::Encode<'_, sqlx::Sqlite> for SubscribedFileRecordStatus {
    fn encode_by_ref(&self, buf: &mut <sqlx::Sqlite as sqlx::Database>::ArgumentBuffer) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        let s = match self {
            SubscribedFileRecordStatus::Unknown => "Unknown",
            SubscribedFileRecordStatus::Downloading => "Downloading",
            SubscribedFileRecordStatus::Decoding => "Decoding",
            SubscribedFileRecordStatus::Finalizing => "Finalizing",
            SubscribedFileRecordStatus::Completed => "Completed",
            SubscribedFileRecordStatus::Failed => "Failed",
            SubscribedFileRecordStatus::Canceled => "Canceled",
        };
        <&str as sqlx::Encode<sqlx::Sqlite>>::encode_by_ref(&s, buf)
    }
}

impl sqlx::Decode<'_, sqlx::Sqlite> for SubscribedFileRecordStatus {
    fn decode(value: <sqlx::Sqlite as sqlx::Database>::ValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
        let s = <String as sqlx::Decode<sqlx::Sqlite>>::decode(value)?;
        match s.as_str() {
            "Downloading" => Ok(SubscribedFileRecordStatus::Downloading),
            "Decoding" => Ok(SubscribedFileRecordStatus::Decoding),
            "Finalizing" => Ok(SubscribedFileRecordStatus::Finalizing),
            "Completed" => Ok(SubscribedFileRecordStatus::Completed),
            "Failed" => Ok(SubscribedFileRecordStatus::Failed),
            "Canceled" => Ok(SubscribedFileRecordStatus::Canceled),
            _ => Ok(SubscribedFileRecordStatus::Unknown),
        }
    }
}

#[derive(Clone)]
pub struct SubscribedBlockRecord {
    pub root_hash: OmniHash,
    pub block_hash: OmniHash,
    pub rank: u32,
    pub index: u32,
    pub downloaded: bool,
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use omnius_core_base::tsid::Tsid;
    use omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType;

    use super::*;

    // Data loss: a destination that looks like a temporary output would be overwritten or swept.
    #[test]
    fn generated_temporary_names_are_reserved() {
        let id = Tsid {
            timestamp: Timestamp::from_nanosecond(1_700_000_000_000_000_001).unwrap(),
            random_bytes: vec![255; 16],
        }
        .to_string();
        for entry in ["output", ".hidden", "日本語", "nested.axus-name.part"] {
            let name = SubscribedFileRecord::temporary_output_name(entry, &id);
            assert!(SubscribedFileRecord::is_reserved_output_name(&name), "{name}");
            assert!(SubscribedFileRecord::is_reserved_output_name(&name.to_ascii_uppercase()), "{name}");
        }
    }

    // The sentinel is a valid u32, so exposing it as a rank would not fail anywhere.
    #[test]
    fn the_rank_is_exposed_only_after_the_root_block_is_decoded() {
        for (stored, exposed) in [(SubscribedFileRecord::UNKNOWN_ROOT_RANK, None), (0, Some(0)), (2, Some(2))] {
            let file = SubscribedFile::from(record(stored, SubscribedFileRecordStatus::Downloading));
            assert_eq!(file.rank, exposed, "{stored}");
        }
    }

    #[test]
    fn a_stored_file_with_an_unrecognized_status_is_exposed_as_failed() {
        let file = SubscribedFile::from(record(0, SubscribedFileRecordStatus::Unknown));
        assert_eq!(file.status, SubscribedFileStatus::Failed);
    }

    fn record(rank: u32, status: SubscribedFileRecordStatus) -> SubscribedFileRecord {
        SubscribedFileRecord {
            id: "id".to_string(),
            root_hash: OmniHash::compute_hash(OmniHashAlgorithmType::Sha3_256, b"root"),
            output_directory: "/downloads".to_string(),
            output_name: "a.bin".to_string(),
            rank,
            block_count_downloaded: 0,
            block_count_total: 1,
            attrs: None,
            priority: 0,
            status,
            failed_reason: None,
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
        }
    }
}
