use crate::model::{PublishedFile, PublishedFileStatus};

use super::{
    published_committed_file_record::PublishedCommittedFileRecord,
    published_uncommitted_file_record::{PublishedUncommittedFileRecord, PublishedUncommittedFileRecordStatus},
};

/// The stored state a published file ID resolves to.
pub enum PublishedFileRecord {
    Uncommitted(PublishedUncommittedFileRecord),
    Committed(PublishedCommittedFileRecord),
}

impl From<PublishedFileRecord> for PublishedFile {
    fn from(record: PublishedFileRecord) -> Self {
        match record {
            PublishedFileRecord::Uncommitted(file) => file.into(),
            PublishedFileRecord::Committed(file) => file.into(),
        }
    }
}

impl From<PublishedUncommittedFileRecord> for PublishedFile {
    fn from(file: PublishedUncommittedFileRecord) -> Self {
        let status = match file.status {
            PublishedUncommittedFileRecordStatus::Receiving => PublishedFileStatus::Receiving,
            PublishedUncommittedFileRecordStatus::Pending => PublishedFileStatus::Pending,
            PublishedUncommittedFileRecordStatus::Processing => PublishedFileStatus::Processing,
            PublishedUncommittedFileRecordStatus::Canceled => PublishedFileStatus::Canceled,
            PublishedUncommittedFileRecordStatus::Failed | PublishedUncommittedFileRecordStatus::Unknown => PublishedFileStatus::Failed,
        };
        Self {
            id: file.id,
            file_name: file.file_name,
            size: file.size.unwrap_or(file.received_bytes),
            received_bytes: file.received_bytes,
            status,
            root_hash: None,
            failed_reason: file.failed_reason,
            created_at: file.created_at,
            updated_at: file.updated_at,
        }
    }
}

impl From<PublishedCommittedFileRecord> for PublishedFile {
    fn from(file: PublishedCommittedFileRecord) -> Self {
        Self {
            id: file.id,
            file_name: file.file_name,
            size: file.size,
            received_bytes: file.size,
            status: PublishedFileStatus::Committed,
            root_hash: Some(file.root_hash),
            failed_reason: None,
            created_at: file.created_at,
            updated_at: file.updated_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;

    use crate::model::{PublishedFile, PublishedFileStatus};

    use super::{PublishedUncommittedFileRecord, PublishedUncommittedFileRecordStatus};

    #[test]
    fn a_stored_file_with_an_unrecognized_status_is_exposed_as_failed() {
        let record = PublishedUncommittedFileRecord {
            id: "id".to_string(),
            file_path: "/staging/id".to_string(),
            file_name: "a.bin".to_string(),
            size: Some(4),
            received_bytes: 4,
            block_size: 256,
            attrs: None,
            source_owned: true,
            source_modified_at: None,
            priority: 0,
            status: PublishedUncommittedFileRecordStatus::Unknown,
            failed_reason: None,
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
        };

        assert_eq!(PublishedFile::from(record).status, PublishedFileStatus::Failed);
    }
}
