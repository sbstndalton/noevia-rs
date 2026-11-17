//! `diary_migration.LegacyWriteGuard`: once the import has activated app-managed storage, an
//! old in-flight request can no longer write to the retired corpus.

use crate::{CorpusBackend, Entry, Error, Put, PutOutcome};

/// The managed store's migration lock and activation flag, as the guard needs them.
pub trait MigrationGate {
    /// Run `f` under the tenant's migration lock (`managed.migration_lock()`).
    fn locked<R>(&self, f: &mut dyn FnMut() -> Result<R, Error>) -> Result<R, Error>;
    /// `managed.active()`.
    fn active(&self) -> Result<bool, Error>;
}

pub const MOVED_PUT: &str =
    "Diary moved into the app. Reload before writing; this request was not saved to the old corpus.";
pub const MOVED_TRANSACTION: &str =
    "Diary moved into the app. Reload before writing; no new write was queued.";
pub const MOVED_DIRECTORY: &str = "Diary moved into the app. Reload before writing.";

/// A legacy backend whose writes check, under the migration lock, that the tenant has not moved.
pub struct LegacyWriteGuard<B, M> {
    pub backend: B,
    pub managed: M,
}

impl<B: CorpusBackend, M: MigrationGate> LegacyWriteGuard<B, M> {
    pub fn new(backend: B, managed: M) -> Self {
        Self { backend, managed }
    }

    /// `write_transaction()`: run `body` under the migration lock unless the tenant moved.
    pub fn write_transaction<R>(
        &self,
        body: &mut dyn FnMut() -> Result<R, Error>,
    ) -> Result<R, Error> {
        self.managed.locked(&mut || {
            if self.managed.active()? {
                return Err(Error::Runtime(MOVED_TRANSACTION.into()));
            }
            body()
        })
    }
}

impl<B: CorpusBackend, M: MigrationGate> CorpusBackend for LegacyWriteGuard<B, M> {
    fn get(&self, path: &str) -> Result<Option<(Vec<u8>, Option<String>)>, Error> {
        self.backend.get(path)
    }

    fn get_text(&self, path: &str) -> Result<Option<(String, Option<String>)>, Error> {
        self.backend.get_text(path)
    }

    fn bounded(&self) -> bool {
        self.backend.bounded()
    }

    fn get_bounded(
        &self,
        path: &str,
        limit: i64,
    ) -> Result<Option<(Vec<u8>, Option<String>)>, Error> {
        self.backend.get_bounded(path, limit)
    }

    fn put(&self, path: &str, data: &[u8], put: &Put) -> Result<PutOutcome, Error> {
        self.managed.locked(&mut || {
            if self.managed.active()? {
                return Err(Error::Runtime(MOVED_PUT.into()));
            }
            self.backend.put(path, data, put)
        })
    }

    fn can_create_directory(&self) -> bool {
        self.backend.can_create_directory()
    }

    fn create_directory(&self, path: &str) -> Result<(), Error> {
        self.managed.locked(&mut || {
            if self.managed.active()? {
                return Err(Error::Runtime(MOVED_DIRECTORY.into()));
            }
            self.backend.create_directory(path)
        })
    }

    fn exists(&self, path: &str) -> Result<bool, Error> {
        self.backend.exists(path)
    }

    fn list_dir(&self, path: &str) -> Result<Vec<Entry>, Error> {
        self.backend.list_dir(path)
    }

    fn close(&self) {
        self.backend.close();
    }
}
