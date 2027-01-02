use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use parking_lot::Mutex;
use tokio::sync::Mutex as TokioMutex;

/// One lock per output destination, so a long write of one subscribed file delays only the operations on that destination.
#[derive(Default)]
pub struct OutputLocks {
    locks: Mutex<HashMap<PathBuf, Arc<TokioMutex<()>>>>,
}

impl OutputLocks {
    pub fn get(&self, destination: &Path) -> Arc<TokioMutex<()>> {
        let mut locks = self.locks.lock();
        // Only the map holds an unused lock, so a held or awaited lock stays in place.
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        locks.entry(destination.to_path_buf()).or_default().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Concurrency: nothing outside shows that the locks pile up, one for every destination ever used.
    #[test]
    fn an_unused_lock_is_dropped() {
        let locks = OutputLocks::default();
        drop(locks.get(Path::new("a")));
        let _held = locks.get(Path::new("b"));

        assert_eq!(locks.locks.lock().len(), 1);
    }
}
