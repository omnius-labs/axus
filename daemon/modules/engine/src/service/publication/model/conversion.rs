use chrono::{DateTime, Utc};

use omnius_core_omnikit::generated::omni_hash::OmniHash;

use crate::model::{Publication, PublicationStatus};

use super::{PublishedUncommittedFile, PublishedUncommittedFileStatus};

impl Publication {
    pub(crate) fn from_uncommitted(file: PublishedUncommittedFile) -> Self {
        let status = match file.status {
            PublishedUncommittedFileStatus::Receiving => PublicationStatus::Receiving,
            PublishedUncommittedFileStatus::Pending => PublicationStatus::Pending,
            PublishedUncommittedFileStatus::Processing => PublicationStatus::Processing,
            PublishedUncommittedFileStatus::Canceled => PublicationStatus::Canceled,
            PublishedUncommittedFileStatus::Failed | PublishedUncommittedFileStatus::Unknown => PublicationStatus::Failed,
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

    pub(crate) fn from_committed(id: String, file_name: String, size: i64, root_hash: OmniHash, created_at: DateTime<Utc>, updated_at: DateTime<Utc>) -> Self {
        Self {
            id,
            file_name,
            size,
            received_bytes: size,
            status: PublicationStatus::Committed,
            root_hash: Some(root_hash),
            failed_reason: None,
            created_at,
            updated_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;
    use omnius_core_omnikit::generated::omni_hash::OmniHashAlgorithmType;

    use super::*;

    fn uncommitted(status: PublishedUncommittedFileStatus, size: Option<i64>) -> PublishedUncommittedFile {
        PublishedUncommittedFile {
            id: "id".to_string(),
            file_path: "/staging/id".to_string(),
            file_name: "a.bin".to_string(),
            size,
            received_bytes: 3,
            block_size: 1024,
            attrs: None,
            source_owned: true,
            source_modified_at: None,
            priority: 0,
            status,
            failed_reason: Some("why".to_string()),
            created_at: Utc.timestamp_opt(1, 0).unwrap(),
            updated_at: Utc.timestamp_opt(2, 0).unwrap(),
        }
    }

    #[test]
    fn an_uncommitted_file_reports_its_status_and_counts_without_a_root_hash() {
        for (stored, public) in [
            (PublishedUncommittedFileStatus::Receiving, PublicationStatus::Receiving),
            (PublishedUncommittedFileStatus::Pending, PublicationStatus::Pending),
            (PublishedUncommittedFileStatus::Processing, PublicationStatus::Processing),
            (PublishedUncommittedFileStatus::Canceled, PublicationStatus::Canceled),
            (PublishedUncommittedFileStatus::Failed, PublicationStatus::Failed),
            (PublishedUncommittedFileStatus::Unknown, PublicationStatus::Failed),
        ] {
            let publication = Publication::from_uncommitted(uncommitted(stored, Some(10)));
            assert_eq!(publication.status, public);
            assert_eq!((publication.size, publication.received_bytes), (10, 3));
            assert!(publication.root_hash.is_none());
        }
        assert_eq!(Publication::from_uncommitted(uncommitted(PublishedUncommittedFileStatus::Receiving, None)).size, 3);
    }

    #[test]
    fn a_committed_file_is_fully_received_and_carries_its_root_hash() {
        let root_hash = OmniHash {
            typ: OmniHashAlgorithmType::Sha3_256,
            value: vec![2; 32],
        };
        let publication = Publication::from_committed(
            "id".to_string(),
            "a.bin".to_string(),
            10,
            root_hash.clone(),
            Utc.timestamp_opt(1, 0).unwrap(),
            Utc.timestamp_opt(2, 0).unwrap(),
        );
        assert_eq!(publication.status, PublicationStatus::Committed);
        assert_eq!((publication.size, publication.received_bytes), (10, 10));
        assert_eq!(publication.root_hash, Some(root_hash));
        assert!(publication.failed_reason.is_none());
    }
}
