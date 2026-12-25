use jiff::Timestamp;

use omnius_core_omnikit::generated::omni_hash::OmniHash;

#[derive(Clone)]
pub struct SubscribedFile {
    pub id: String,
    pub root_hash: OmniHash,
    pub output_directory: String,
    pub output_name: String,
    pub rank: u32,
    pub block_count_downloaded: u32,
    pub block_count_total: u32,
    pub attrs: Option<String>,
    pub priority: i64,
    pub status: SubscribedFileStatus,
    pub failed_reason: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl SubscribedFile {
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
            && (nanos_value < 1_000_000_000 || (nanos_value < 2_000_000_000 && seconds_value.rem_euclid(60) == 59))
            && random.len().is_multiple_of(2)
            && random.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }

    pub fn output_path(&self) -> std::path::PathBuf {
        std::path::Path::new(&self.output_directory).join(&self.output_name)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum SubscribedFileStatus {
    Unknown,
    Downloading,
    Decoding,
    Finalizing,
    Completed,
    Failed,
    Canceled,
}

impl sqlx::Type<sqlx::Sqlite> for SubscribedFileStatus {
    fn type_info() -> <sqlx::Sqlite as sqlx::Database>::TypeInfo {
        <str as sqlx::Type<sqlx::Sqlite>>::type_info()
    }
}

impl sqlx::Encode<'_, sqlx::Sqlite> for SubscribedFileStatus {
    fn encode_by_ref(&self, buf: &mut <sqlx::Sqlite as sqlx::Database>::ArgumentBuffer) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        let s = match self {
            SubscribedFileStatus::Unknown => "Unknown",
            SubscribedFileStatus::Downloading => "Downloading",
            SubscribedFileStatus::Decoding => "Decoding",
            SubscribedFileStatus::Finalizing => "Finalizing",
            SubscribedFileStatus::Completed => "Completed",
            SubscribedFileStatus::Failed => "Failed",
            SubscribedFileStatus::Canceled => "Canceled",
        };
        <&str as sqlx::Encode<sqlx::Sqlite>>::encode_by_ref(&s, buf)
    }
}

impl sqlx::Decode<'_, sqlx::Sqlite> for SubscribedFileStatus {
    fn decode(value: <sqlx::Sqlite as sqlx::Database>::ValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
        let s = <String as sqlx::Decode<sqlx::Sqlite>>::decode(value)?;
        match s.as_str() {
            "Downloading" => Ok(SubscribedFileStatus::Downloading),
            "Decoding" => Ok(SubscribedFileStatus::Decoding),
            "Finalizing" => Ok(SubscribedFileStatus::Finalizing),
            "Completed" => Ok(SubscribedFileStatus::Completed),
            "Failed" => Ok(SubscribedFileStatus::Failed),
            "Canceled" => Ok(SubscribedFileStatus::Canceled),
            _ => Ok(SubscribedFileStatus::Unknown),
        }
    }
}

#[derive(Clone)]
pub struct SubscribedBlock {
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
            let name = SubscribedFile::temporary_output_name(entry, &id);
            assert!(SubscribedFile::is_reserved_output_name(&name), "{name}");
            assert!(SubscribedFile::is_reserved_output_name(&name.to_ascii_uppercase()), "{name}");
        }
    }
}
