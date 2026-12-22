use std::{path::Path, sync::Arc};

use tokio_util::bytes::Bytes;

use omnius_core_base::tsid::TsidProvider;

use crate::prelude::*;

pub struct KeyValueRocksdbStorage {
    db: Arc<rocksdb::TransactionDB<rocksdb::MultiThreaded>>,
    tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>,
}

impl KeyValueRocksdbStorage {
    fn write_options() -> rocksdb::WriteOptions {
        let mut options = rocksdb::WriteOptions::default();
        options.set_sync(true);
        options.disable_wal(false);
        options
    }

    #[allow(unused)]
    pub async fn new<P: AsRef<Path>>(state_dir: P, tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>) -> Result<Self> {
        Self::open(state_dir, &Self::db_options(), tsid_provider).await
    }

    fn db_options() -> rocksdb::Options {
        let mut options = rocksdb::Options::default();
        options.create_if_missing(true);
        options.create_missing_column_families(true);
        options.set_atomic_flush(true);
        options
    }

    async fn open<P: AsRef<Path>>(state_dir: P, db_opts: &rocksdb::Options, tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>>) -> Result<Self> {
        tokio::fs::create_dir_all(&state_dir).await?;

        let names_opts = rocksdb::Options::default();

        let metas_opts = rocksdb::Options::default();

        let mut blocks_opts = rocksdb::Options::default();
        blocks_opts.set_enable_blob_files(true);
        blocks_opts.set_enable_blob_gc(true);
        blocks_opts.set_blob_compression_type(rocksdb::DBCompressionType::None);

        let cfs = vec![
            rocksdb::ColumnFamilyDescriptor::new(rocksdb::DEFAULT_COLUMN_FAMILY_NAME, rocksdb::Options::default()),
            rocksdb::ColumnFamilyDescriptor::new("names", names_opts),
            rocksdb::ColumnFamilyDescriptor::new("metas", metas_opts),
            rocksdb::ColumnFamilyDescriptor::new("blocks", blocks_opts),
        ];

        let txn_db_opts = rocksdb::TransactionDBOptions::default();

        let db = Arc::new(rocksdb::TransactionDB::open_cf_descriptors(db_opts, &txn_db_opts, state_dir, cfs)?);

        Ok(Self { db, tsid_provider })
    }

    #[allow(unused)]
    pub async fn rename_key<K>(&self, old_key: K, new_key: K, overwrite: bool) -> Result<()>
    where
        K: AsRef<[u8]>,
    {
        let old_name = old_key.as_ref().to_vec();
        let new_name = new_key.as_ref().to_vec();

        let db = self.db.clone();

        tokio::task::spawn_blocking(move || {
            let txn = db.transaction_opt(&Self::write_options(), &rocksdb::TransactionOptions::default());

            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_blocks = db.cf_handle("blocks").expect("missing CF");
            let cf_metas = db.cf_handle("metas").expect("missing CF");

            let (old_id, new_id) = if old_name <= new_name {
                let old_id = txn.get_for_update_cf(&cf_names, &old_name, true)?;
                let new_id = txn.get_for_update_cf(&cf_names, &new_name, true)?;
                (old_id, new_id)
            } else {
                let new_id = txn.get_for_update_cf(&cf_names, &new_name, true)?;
                let old_id = txn.get_for_update_cf(&cf_names, &old_name, true)?;
                (old_id, new_id)
            };

            if let Some(old_id) = old_id {
                if let Some(new_id) = new_id {
                    if overwrite {
                        txn.delete_cf(&cf_blocks, &new_id)?;
                        txn.delete_cf(&cf_metas, &new_id)?;

                        txn.put_cf(&cf_names, &new_name, &old_id)?;
                        txn.delete_cf(&cf_names, &old_name)?;
                    } else {
                        return Err(Error::new(ErrorKind::AlreadyExists));
                    }
                } else {
                    txn.put_cf(&cf_names, new_name, &old_id)?;
                    txn.delete_cf(&cf_names, old_name)?;
                }
            } else {
                return Err(Error::new(ErrorKind::NotFound));
            }

            txn.commit()?;

            Ok(())
        })
        .await?
    }

    pub async fn rename_keys<K>(&self, renames: &[(K, K)], deletions: &[K]) -> Result<()>
    where
        K: AsRef<[u8]>,
    {
        let renames: Vec<_> = renames.iter().map(|(old, new)| (old.as_ref().to_vec(), new.as_ref().to_vec())).collect();
        let deletions: Vec<_> = deletions.iter().map(|key| key.as_ref().to_vec()).collect();
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_blocks = db.cf_handle("blocks").expect("missing CF");
            let cf_metas = db.cf_handle("metas").expect("missing CF");
            let txn = db.transaction_opt(&Self::write_options(), &rocksdb::TransactionOptions::default());

            // 単一 key の rename と同じ順で lock し、削除と移動をまとめて確定する。
            let mut names: Vec<_> = renames.iter().flat_map(|(old, new)| [old, new]).chain(deletions.iter()).collect();
            names.sort();
            names.dedup();
            for name in names {
                txn.get_for_update_cf(&cf_names, name, true)?;
            }
            for name in deletions {
                if let Some(id) = txn.get_cf(&cf_names, &name)? {
                    txn.delete_cf(&cf_names, name)?;
                    txn.delete_cf(&cf_blocks, &id)?;
                    txn.delete_cf(&cf_metas, &id)?;
                }
            }
            for (old, new) in renames {
                let id = txn.get_cf(&cf_names, &old)?.ok_or_else(|| Error::new(ErrorKind::NotFound))?;
                if txn.get_cf(&cf_names, &new)?.is_some() {
                    return Err(Error::new(ErrorKind::AlreadyExists));
                }
                txn.put_cf(&cf_names, new, id)?;
                txn.delete_cf(&cf_names, old)?;
            }
            txn.commit()?;
            Ok(())
        })
        .await?
    }

    #[allow(unused)]
    pub async fn contains_key<K>(&self, key: K) -> Result<bool>
    where
        K: AsRef<[u8]>,
    {
        let name = key.as_ref().to_vec();
        let db = self.db.clone();

        tokio::task::spawn_blocking(move || -> Result<bool> {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let res = db.get_cf(&cf_names, &name)?;
            Ok(res.is_some())
        })
        .await?
    }

    #[allow(unused)]
    pub fn get_keys(&self) -> Result<BlobStorageKeyIterator<'_>> {
        let cf_names = self.db.cf_handle("names").expect("missing CF");
        let mut iter = self.db.raw_iterator_cf(&cf_names);
        iter.seek_to_first();
        let iter = BlobStorageKeyIterator::new(iter);
        Ok(iter)
    }

    #[allow(unused)]
    pub async fn put_value_with_meta<K>(&self, key: K, value: Bytes, meta: Bytes, overwrite: bool) -> Result<()>
    where
        K: AsRef<[u8]>,
    {
        let name = key.as_ref().to_vec();
        let block = value.clone();
        let meta = meta.clone();
        let db = self.db.clone();
        let tsid_provider = self.tsid_provider.clone();

        tokio::task::spawn_blocking(move || {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_blocks = db.cf_handle("blocks").expect("missing CF");
            let cf_metas = db.cf_handle("metas").expect("missing CF");

            let txn = db.transaction_opt(&Self::write_options(), &rocksdb::TransactionOptions::default());

            if !overwrite {
                let id = match txn.get_cf(&cf_names, &name)? {
                    Some(id) => id,
                    None => return Err(Error::new(ErrorKind::AlreadyExists)),
                };

                txn.put_cf(&cf_blocks, &id, &block)?;
                txn.put_cf(&cf_metas, &id, &meta)?;
            } else {
                let id = match txn.get_cf(&cf_names, &name)? {
                    Some(id) => id,
                    None => {
                        let mut tsid_provider = tsid_provider.lock();
                        let tsid = tsid_provider.create();
                        let id = tsid.to_string().into_bytes();
                        txn.put_cf(&cf_names, &name, &id)?;
                        id
                    }
                };

                txn.put_cf(&cf_blocks, &id, &block)?;
                txn.put_cf(&cf_metas, &id, &meta)?;
            }

            txn.commit()?;

            Ok(())
        })
        .await?
    }

    #[allow(unused)]
    pub async fn get_value_with_meta<K>(&self, name: K) -> Result<Option<StoredBlob>>
    where
        K: AsRef<[u8]>,
    {
        let name = name.as_ref().to_vec();
        let db = self.db.clone();

        tokio::task::spawn_blocking(move || -> Result<Option<StoredBlob>> {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_blocks = db.cf_handle("blocks").expect("missing CF");
            let cf_metas = db.cf_handle("metas").expect("missing CF");

            let id = match db.get_cf(&cf_names, &name)? {
                Some(id) => id,
                None => return Ok(None),
            };

            let Some(value) = db.get_cf(&cf_blocks, &id)? else {
                return Ok(None);
            };

            let meta = db.get_cf(&cf_metas, &id)?;

            Ok(Some(StoredBlob { value, meta }))
        })
        .await?
    }

    #[allow(unused)]
    pub async fn put_value<K>(&self, key: K, value: Bytes, overwrite: bool) -> Result<()>
    where
        K: AsRef<[u8]>,
    {
        let name = key.as_ref().to_vec();
        let block = value.clone();
        let db = self.db.clone();
        let tsid_provider = self.tsid_provider.clone();

        tokio::task::spawn_blocking(move || {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_blocks = db.cf_handle("blocks").expect("missing CF");

            let txn = db.transaction_opt(&Self::write_options(), &rocksdb::TransactionOptions::default());

            if !overwrite {
                let id = match txn.get_cf(&cf_names, &name)? {
                    Some(id) => id,
                    None => return Err(Error::new(ErrorKind::AlreadyExists)),
                };

                txn.put_cf(&cf_blocks, &id, &block)?;
            } else {
                let id = match txn.get_cf(&cf_names, &name)? {
                    Some(id) => id,
                    None => {
                        let mut tsid_provider = tsid_provider.lock();
                        let tsid = tsid_provider.create();
                        let id = tsid.to_string().into_bytes();
                        txn.put_cf(&cf_names, &name, &id)?;
                        id
                    }
                };

                txn.put_cf(&cf_blocks, &id, &block)?;
            }

            txn.commit()?;

            Ok(())
        })
        .await?
    }

    #[allow(unused)]
    pub async fn get_value<K>(&self, name: K) -> Result<Option<Vec<u8>>>
    where
        K: AsRef<[u8]>,
    {
        let name = name.as_ref().to_vec();
        let db = self.db.clone();

        tokio::task::spawn_blocking(move || -> Result<Option<Vec<u8>>> {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_blocks = db.cf_handle("blocks").expect("missing CF");

            let id = match db.get_cf(&cf_names, &name)? {
                Some(id) => id,
                None => return Ok(None),
            };

            let value = db.get_cf(&cf_blocks, &id)?;

            Ok(value)
        })
        .await?
    }

    #[allow(unused)]
    pub async fn put_meta<K>(&self, name: K, meta: Bytes) -> Result<()>
    where
        K: AsRef<[u8]>,
    {
        let name = name.as_ref().to_vec();
        let meta = meta.clone();
        let db = self.db.clone();

        tokio::task::spawn_blocking(move || -> Result<()> {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_metas = db.cf_handle("metas").expect("missing CF");

            let txn = db.transaction_opt(&Self::write_options(), &rocksdb::TransactionOptions::default());

            let id = match txn.get_cf(&cf_names, &name)? {
                Some(id) => id,
                None => return Err(Error::new(ErrorKind::NotFound).with_message("key is not found")),
            };

            txn.put_cf(&cf_metas, &id, &meta)?;
            txn.commit()?;

            Ok(())
        })
        .await?
    }

    #[allow(unused)]
    pub async fn get_meta<K>(&self, name: K) -> Result<Option<Vec<u8>>>
    where
        K: AsRef<[u8]>,
    {
        let name = name.as_ref().to_vec();
        let db = self.db.clone();

        tokio::task::spawn_blocking(move || -> Result<Option<Vec<u8>>> {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_metas = db.cf_handle("metas").expect("missing CF");

            let id = match db.get_cf(&cf_names, &name)? {
                Some(id) => id,
                None => return Ok(None),
            };

            let value = db.get_cf(&cf_metas, &id)?;

            Ok(value)
        })
        .await?
    }

    #[allow(unused)]
    pub async fn delete<K>(&self, name: K) -> Result<()>
    where
        K: AsRef<[u8]>,
    {
        let name = name.as_ref().to_vec();
        let db = self.db.clone();

        tokio::task::spawn_blocking(move || -> Result<()> {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_blocks = db.cf_handle("blocks").expect("missing CF");
            let cf_metas = db.cf_handle("metas").expect("missing CF");

            let txn = db.transaction_opt(&Self::write_options(), &rocksdb::TransactionOptions::default());

            let id = match txn.get_cf(&cf_names, &name)? {
                Some(id) => id,
                None => return Ok(()),
            };

            txn.delete_cf(&cf_names, name)?;
            txn.delete_cf(&cf_metas, &id)?;
            txn.delete_cf(&cf_blocks, &id)?;

            txn.commit()?;

            Ok(())
        })
        .await?
    }

    #[allow(unused)]
    pub async fn delete_bulk<K>(&self, names: &[K]) -> Result<()>
    where
        K: AsRef<[u8]>,
    {
        let names_owned: Vec<Vec<u8>> = names.iter().map(|n| n.as_ref().to_vec()).collect();
        let db = self.db.clone();

        tokio::task::spawn_blocking(move || -> Result<()> {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_blocks = db.cf_handle("blocks").expect("missing CF");
            let cf_metas = db.cf_handle("metas").expect("missing CF");

            let mut batch = rocksdb::WriteBatchWithTransaction::default();

            for name in &names_owned {
                let id = match db.get_cf(&cf_names, name)? {
                    Some(id) => id,
                    None => continue,
                };

                batch.delete_cf(&cf_names, name);
                batch.delete_cf(&cf_metas, &id);
                batch.delete_cf(&cf_blocks, &id);
            }

            db.write_opt(batch, &Self::write_options())?;

            Ok(())
        })
        .await?
    }

    #[allow(unused)]
    pub async fn shrink<T>(&self, exclude_key_fn: T) -> Result<()>
    where
        T: Fn(&[u8]) -> bool + Send + Sync + 'static,
    {
        let db = self.db.clone();
        #[allow(clippy::type_complexity)]
        let func: Arc<dyn Fn(&[u8]) -> bool + Send + Sync> = Arc::new(exclude_key_fn);

        tokio::task::spawn_blocking(move || -> Result<()> {
            let cf_names = db.cf_handle("names").expect("missing CF");
            let cf_blocks = db.cf_handle("blocks").expect("missing CF");
            let cf_metas = db.cf_handle("metas").expect("missing CF");

            let mut iter = db.raw_iterator_cf(&cf_names);
            iter.seek_to_first();

            let mut batch = rocksdb::WriteBatchWithTransaction::default();

            while let Some(name) = iter.key()
                && let Some(id) = iter.value()
            {
                if !(func)(name) {
                    batch.delete_cf(&cf_names, name);
                    batch.delete_cf(&cf_metas, id);
                    batch.delete_cf(&cf_blocks, id);
                }
                iter.next();
            }

            iter.status()?;

            db.write_opt(batch, &Self::write_options())?;

            Ok(())
        })
        .await?
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct StoredBlob {
    pub value: Vec<u8>,
    pub meta: Option<Vec<u8>>,
}

pub struct BlobStorageKeyIterator<'a> {
    iter: rocksdb::DBRawIteratorWithThreadMode<'a, rocksdb::TransactionDB<rocksdb::MultiThreaded>>,
}

impl<'a> BlobStorageKeyIterator<'a> {
    fn new(iter: rocksdb::DBRawIteratorWithThreadMode<'a, rocksdb::TransactionDB<rocksdb::MultiThreaded>>) -> Self {
        Self { iter }
    }

    pub fn status(&self) -> Result<()> {
        self.iter.status()?;
        Ok(())
    }
}

impl Iterator for BlobStorageKeyIterator<'_> {
    type Item = Box<[u8]>;

    fn next(&mut self) -> Option<Box<[u8]>> {
        let key = self.iter.key();
        if let Some(key) = key {
            let key: Box<[u8]> = Box::from(key);
            self.iter.next();
            Some(key)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use rand::{
        SeedableRng as _,
        rngs::{ChaCha20Rng, SysRng},
    };
    use rand_core::UnwrapErr;
    use tempfile::tempdir;
    use testresult::TestResult;
    use tokio_util::bytes::Bytes;

    use omnius_core_base::{clock::FakeClockUtc, tsid::TsidProviderImpl};

    use super::*;

    async fn create_test_storage() -> TestResult<(tempfile::TempDir, KeyValueRocksdbStorage)> {
        create_test_storage_with(&KeyValueRocksdbStorage::db_options()).await
    }

    async fn create_test_storage_with(options: &rocksdb::Options) -> TestResult<(tempfile::TempDir, KeyValueRocksdbStorage)> {
        let temp_dir = tempdir()?;
        let clock = FakeClockUtc::new("2000-01-01T00:00:00Z".parse::<Timestamp>()?);
        let tsid_provider: Arc<Mutex<dyn TsidProvider + Send + Sync>> = Arc::new(Mutex::new(TsidProviderImpl::new(clock, ChaCha20Rng::from_rng(&mut UnwrapErr(SysRng)), 8)));
        let storage = KeyValueRocksdbStorage::open(temp_dir.path(), options, tsid_provider).await?;
        Ok((temp_dir, storage))
    }

    fn wal_stat(options: &rocksdb::Options, name: &str) -> u64 {
        let statistics = options.get_statistics().unwrap();
        statistics
            .lines()
            .find(|line| line.starts_with(&format!("{name} ")))
            .unwrap()
            .split_whitespace()
            .last()
            .unwrap()
            .parse()
            .unwrap()
    }

    #[tokio::test]
    async fn all_writes_sync_the_wal() -> TestResult<()> {
        let mut options = KeyValueRocksdbStorage::db_options();
        options.enable_statistics();
        let (_temp_dir, storage) = create_test_storage_with(&options).await?;
        // A write that is not synced can be lost in a power failure, which no other test would notice.
        macro_rules! durable_write {
            ($operation:expr) => {{
                let synced = wal_stat(&options, "rocksdb.wal.synced");
                let bytes = wal_stat(&options, "rocksdb.wal.bytes");
                $operation.await?;
                assert!(wal_stat(&options, "rocksdb.wal.synced") > synced);
                assert!(wal_stat(&options, "rocksdb.wal.bytes") > bytes);
            }};
        }
        durable_write!(storage.put_value("a", Bytes::from_static(b"value"), true));
        durable_write!(storage.put_value("a", Bytes::from_static(b"updated"), false));
        durable_write!(storage.put_value_with_meta("b", Bytes::from_static(b"value"), Bytes::from_static(b"meta"), true));
        durable_write!(storage.put_meta("a", Bytes::from_static(b"meta")));
        durable_write!(storage.put_value("bulk_old", Bytes::from_static(b"value"), true));
        durable_write!(storage.rename_keys(&[("bulk_old", "bulk_new")], &[]));
        durable_write!(storage.delete("bulk_new"));
        durable_write!(storage.rename_key("a", "c", false));
        durable_write!(storage.delete("c"));
        durable_write!(storage.delete_bulk(&["b"]));
        durable_write!(storage.put_value("orphan", Bytes::from_static(b"value"), true));
        durable_write!(storage.shrink(|_| false));
        assert!(storage.get_keys()?.next().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn batch_rename_rolls_back_deletions_and_syncs_on_commit() -> TestResult<()> {
        let mut options = KeyValueRocksdbStorage::db_options();
        options.enable_statistics();
        let (dir, storage) = create_test_storage_with(&options).await?;
        storage
            .put_value_with_meta("stale", Bytes::from_static(b"old"), Bytes::from_static(b"old meta"), true)
            .await?;
        storage.put_value_with_meta("u1", Bytes::from_static(b"one"), Bytes::from_static(b"meta"), true).await?;
        storage.put_value("u2", Bytes::from_static(b"two"), true).await?;
        let result = storage.rename_keys(&[("u1", "c1"), ("missing", "c2")], &["stale"]).await;
        assert_eq!(result.unwrap_err().kind(), &ErrorKind::NotFound);
        assert_eq!(storage.get_value("u1").await?, Some(b"one".to_vec()));
        assert_eq!(storage.get_value("stale").await?, Some(b"old".to_vec()));
        assert_eq!(storage.get_meta("stale").await?, Some(b"old meta".to_vec()));
        assert!(!storage.contains_key("c1").await?);
        let synced = wal_stat(&options, "rocksdb.wal.synced");
        storage.rename_keys(&[("u1", "c1"), ("u2", "c2")], &["stale"]).await?;
        assert!(wal_stat(&options, "rocksdb.wal.synced") > synced);
        let ids = storage.tsid_provider.clone();
        drop(storage);
        let storage = KeyValueRocksdbStorage::new(dir.path(), ids).await?;
        assert_eq!(storage.get_keys()?.count(), 2);
        assert_eq!(storage.get_value("c1").await?, Some(b"one".to_vec()));
        assert_eq!(storage.get_meta("c1").await?, Some(b"meta".to_vec()));
        assert_eq!(storage.get_value("c2").await?, Some(b"two".to_vec()));
        assert!(!storage.contains_key("stale").await?);
        Ok(())
    }

    #[tokio::test]
    async fn rename_key_moves_the_value_and_replaces_only_with_overwrite() -> TestResult<()> {
        let (_temp_dir, storage) = create_test_storage().await?;
        storage.put_value("source", Bytes::from_static(b"source value"), true).await?;
        storage.put_value("taken", Bytes::from_static(b"taken value"), true).await?;

        let result = storage.rename_key("source", "taken", false).await;
        assert_eq!(result.unwrap_err().kind(), &ErrorKind::AlreadyExists);
        assert_eq!(storage.get_value("source").await?, Some(b"source value".to_vec()));
        assert_eq!(storage.get_value("taken").await?, Some(b"taken value".to_vec()));

        for (from, to, overwrite) in [("source", "free", false), ("free", "taken", true)] {
            storage.rename_key(from, to, overwrite).await?;
            assert_eq!(storage.get_value(from).await?, None, "{from} -> {to}");
            assert_eq!(storage.get_value(to).await?, Some(b"source value".to_vec()), "{from} -> {to}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_missing_key_reads_as_absent_and_cannot_be_changed() -> TestResult<()> {
        let (_temp_dir, storage) = create_test_storage().await?;
        assert!(!storage.contains_key("missing").await?);
        assert_eq!(storage.get_value("missing").await?, None);
        assert_eq!(storage.get_meta("missing").await?, None);
        assert_eq!(storage.get_value_with_meta("missing").await?, None);

        let rename = storage.rename_key("missing", "new", false).await;
        assert_eq!(rename.unwrap_err().kind(), &ErrorKind::NotFound);
        let put_meta = storage.put_meta("missing", Bytes::from_static(b"meta")).await;
        assert_eq!(put_meta.unwrap_err().kind(), &ErrorKind::NotFound);
        Ok(())
    }

    #[tokio::test]
    async fn a_value_is_stored_with_or_without_a_meta() -> TestResult<()> {
        let (_temp_dir, storage) = create_test_storage().await?;
        storage.put_value("plain", Bytes::from_static(b"value"), true).await?;
        storage.put_value("meta later", Bytes::from_static(b"value"), true).await?;
        storage.put_meta("meta later", Bytes::from_static(b"meta")).await?;
        storage
            .put_value_with_meta("meta at once", Bytes::from_static(b"value"), Bytes::from_static(b"meta"), true)
            .await?;

        for (key, meta) in [("plain", None), ("meta later", Some(b"meta".to_vec())), ("meta at once", Some(b"meta".to_vec()))] {
            assert!(storage.contains_key(key).await?, "{key}");
            assert_eq!(storage.get_value(key).await?, Some(b"value".to_vec()), "{key}");
            assert_eq!(storage.get_meta(key).await?, meta, "{key}");
            let blob = StoredBlob { value: b"value".to_vec(), meta };
            assert_eq!(storage.get_value_with_meta(key).await?, Some(blob), "{key}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn putting_an_existing_key_updates_it_whatever_overwrite_says() -> TestResult<()> {
        let (_temp_dir, storage) = create_test_storage().await?;
        storage.put_value("value", Bytes::from_static(b"old"), true).await?;
        storage.put_value_with_meta("both", Bytes::from_static(b"old"), Bytes::from_static(b"old"), true).await?;

        for (overwrite, new) in [(false, "kept id"), (true, "new id")] {
            let new = Bytes::from_static(new.as_bytes());
            storage.put_value("value", new.clone(), overwrite).await?;
            storage.put_value_with_meta("both", new.clone(), new.clone(), overwrite).await?;
            assert_eq!(storage.get_value("value").await?, Some(new.to_vec()), "overwrite: {overwrite}");
            assert_eq!(storage.get_value("both").await?, Some(new.to_vec()), "overwrite: {overwrite}");
            assert_eq!(storage.get_meta("both").await?, Some(new.to_vec()), "overwrite: {overwrite}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_missing_key_does_not_stop_a_delete() -> TestResult<()> {
        let (_temp_dir, storage) = create_test_storage().await?;
        for key in ["one", "two", "three", "kept"] {
            storage.put_value(key, Bytes::from_static(b"value"), true).await?;
        }
        storage.delete("missing").await?;
        storage.delete("one").await?;
        storage.delete_bulk(&["two", "missing", "three"]).await?;
        assert_eq!(storage.get_keys()?.collect::<Vec<_>>(), vec![Box::from(b"kept".as_slice())]);
        Ok(())
    }

    #[tokio::test]
    async fn shrink_deletes_the_keys_that_the_filter_does_not_keep() -> TestResult<()> {
        let (_temp_dir, storage) = create_test_storage().await?;
        for key in ["keep1", "drop1", "keep2", "drop2"] {
            storage.put_value(key, Bytes::from_static(b"value"), true).await?;
        }
        storage.shrink(|key| key.starts_with(b"keep")).await?;
        let keys: Vec<Box<[u8]>> = storage.get_keys()?.collect();
        assert_eq!(keys, vec![Box::from(b"keep1".as_slice()), Box::from(b"keep2".as_slice())]);
        Ok(())
    }
}
