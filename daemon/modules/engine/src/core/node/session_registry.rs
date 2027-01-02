use std::{collections::HashMap, sync::Arc};

use tokio::sync::RwLock as TokioRwLock;

use crate::core::session::model::SessionHandshakeType;

use super::session_status::SessionStatus;

/// 登録の結果。
#[derive(Debug, PartialEq, Eq)]
pub enum Registration {
    /// 同じ相手との Session がなく、そのまま登録した。
    Added,
    /// 既存の Session を止めて、新しい Session に入れ替えた。
    Replaced,
    /// 既存の Session を残し、新しい Session は登録しなかった。
    Rejected,
}

/// 確立済みの Session を、相手の node ID ごとに高々 1 つだけ保持する。
///
/// 互いに同時に接続すると、同じ相手との Session が 2 本できる。
/// このとき、node ID が小さい側から張った Session を残す規則にすると、
/// 両側が追加の message なしに同じ Session を選ぶ。
#[derive(Default)]
pub struct SessionRegistry {
    sessions: TokioRwLock<HashMap<Vec<u8>, Arc<SessionStatus>>>,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(&self, my_id: &[u8], other_id: &[u8], status: &Arc<SessionStatus>) -> Registration {
        let mut sessions = self.sessions.write().await;

        let Some(existing) = sessions.get(other_id) else {
            sessions.insert(other_id.to_vec(), status.clone());
            return Registration::Added;
        };

        let preferred = Self::preferred_handshake_type(my_id, other_id);
        if !Self::replaces(&preferred, &existing.session.handshake_type, &status.session.handshake_type) {
            return Registration::Rejected;
        }

        existing.cancellation_token.cancel();
        sessions.insert(other_id.to_vec(), status.clone());
        Registration::Replaced
    }

    /// 自分が登録した Session のときだけ消す。
    /// 入れ替えで後から登録された Session は、元の Session の終了では消さない。
    pub async fn unregister(&self, other_id: &[u8], status: &Arc<SessionStatus>) {
        let mut sessions = self.sessions.write().await;
        if sessions.get(other_id).is_some_and(|current| Arc::ptr_eq(current, status)) {
            sessions.remove(other_id);
        }
    }

    pub async fn count_by_handshake_type(&self, handshake_type: &SessionHandshakeType) -> usize {
        self.sessions
            .read()
            .await
            .values()
            .filter(|status| status.session.handshake_type == *handshake_type)
            .count()
    }

    pub async fn ids(&self) -> Vec<Vec<u8>> {
        self.sessions.read().await.keys().cloned().collect()
    }

    pub async fn statuses(&self) -> Vec<(Vec<u8>, Arc<SessionStatus>)> {
        self.sessions.read().await.iter().map(|(id, status)| (id.clone(), status.clone())).collect()
    }

    /// 重複したときに残す Session の向き。node ID が小さい側では Connected、大きい側では Accepted になる。
    fn preferred_handshake_type(my_id: &[u8], other_id: &[u8]) -> SessionHandshakeType {
        SessionHandshakeType::preferred_between(my_id, other_id)
    }

    /// 新しい Session が既存の Session を入れ替えるかどうか。
    /// 優先する向きの Session が新しい側だけのときに入れ替え、それ以外は既存を残す。
    fn replaces(preferred: &SessionHandshakeType, existing: &SessionHandshakeType, new: &SessionHandshakeType) -> bool {
        SessionHandshakeType::replaces(preferred, existing, new)
    }
}

#[cfg(test)]
mod tests {
    use testresult::TestResult;

    use omnius_core_omnikit::generated::omni_sign::{OmniSignType, OmniSigner};
    use omnius_core_omnikit::model::omni_addr::OmniAddr;

    use crate::{
        base::connection::stream::framed::FramedStream,
        core::session::model::{Session, SessionType},
    };

    use super::*;

    const SMALL: &[u8] = &[1];
    const LARGE: &[u8] = &[2];

    // Concurrency: when two nodes dial each other at once, both have to keep the same Session and close the other one.
    #[tokio::test]
    async fn register_keeps_the_session_that_the_smaller_id_dialed() -> TestResult {
        use Registration::{Rejected, Replaced};
        use SessionHandshakeType::{Accepted, Connected};

        // The node with the smaller ID keeps the Session that it dialed, and the node with the larger ID keeps the one that it accepted.
        let cases = [
            (SMALL, LARGE, Accepted, Connected, Replaced),
            (SMALL, LARGE, Connected, Accepted, Rejected),
            (LARGE, SMALL, Connected, Accepted, Replaced),
            (LARGE, SMALL, Accepted, Connected, Rejected),
            (SMALL, LARGE, Connected, Connected, Rejected),
            (SMALL, LARGE, Accepted, Accepted, Rejected),
            (LARGE, SMALL, Connected, Connected, Rejected),
            (LARGE, SMALL, Accepted, Accepted, Rejected),
        ];
        for (my_id, other_id, existing_type, new_type, expected) in cases {
            let case = format!("{my_id:?} has {existing_type:?} and gets {new_type:?}");
            let registry = SessionRegistry::new();
            let existing = session_status(existing_type)?;
            let new = session_status(new_type)?;

            assert_eq!(registry.register(my_id, other_id, &existing).await, Registration::Added, "{case}");
            assert_eq!(registry.register(my_id, other_id, &new).await, expected, "{case}");

            assert_eq!(existing.cancellation_token.is_cancelled(), expected == Replaced, "{case}");
            assert!(!new.cancellation_token.is_cancelled(), "{case}");
            let kept = if expected == Replaced { &new } else { &existing };
            let statuses = registry.statuses().await;
            assert_eq!(statuses.len(), 1, "{case}");
            assert!(Arc::ptr_eq(&statuses[0].1, kept), "{case}");
        }
        Ok(())
    }

    // Concurrency: a replaced Session that ends late must not remove the one that replaced it.
    #[tokio::test]
    async fn unregister_does_not_remove_a_session_that_replaced_it() -> TestResult {
        let registry = SessionRegistry::new();
        let replaced = session_status(SessionHandshakeType::Accepted)?;
        let replacing = session_status(SessionHandshakeType::Connected)?;

        registry.register(SMALL, LARGE, &replaced).await;
        registry.register(SMALL, LARGE, &replacing).await;

        registry.unregister(LARGE, &replaced).await;
        assert_eq!(registry.ids().await.len(), 1);

        registry.unregister(LARGE, &replacing).await;
        assert_eq!(registry.ids().await.len(), 0);

        Ok(())
    }

    fn session_status(handshake_type: SessionHandshakeType) -> Result<Arc<SessionStatus>, Box<dyn std::error::Error>> {
        let (local, _peer) = tokio::io::duplex(1024);
        let (reader, writer) = tokio::io::split(local);

        let signer = OmniSigner::new(OmniSignType::Ed25519_Sha3_256_Base64Url, "test")?;
        let session = Session {
            typ: SessionType::NodeFinder,
            address: OmniAddr::create_tcp("127.0.0.1".parse()?, 1),
            handshake_type,
            cert: signer.sign(b"test")?,
            stream: FramedStream::new(reader, writer, SessionType::NodeFinder.max_frame_length()),
            _accept_permit: None,
        };

        Ok(Arc::new(SessionStatus::new(session)))
    }
}
