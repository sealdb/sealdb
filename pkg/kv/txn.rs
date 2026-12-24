use super::kv::Transaction;
use sealdb_errno::{Error, Result};
use std::sync::Mutex;

/// Shared handle for a session-owned KV transaction.
pub struct TxnHandle {
    inner: Mutex<Box<dyn Transaction>>,
    /// Deferred unique-key violation recorded when
    /// `tidb_constraint_check_in_place = 0` lets an explicit optimistic
    /// transaction insert a duplicate row; surfaced at commit.
    deferred_unique_error: Mutex<Option<Error>>,
}

impl TxnHandle {
    pub fn new(txn: Box<dyn Transaction>) -> Self {
        Self {
            inner: Mutex::new(txn),
            deferred_unique_error: Mutex::new(None),
        }
    }

    pub fn with_txn<R>(&self, f: impl FnOnce(&mut dyn Transaction) -> Result<R>) -> Result<R> {
        let mut guard = self.inner.lock().expect("txn handle lock");
        f(guard.as_mut())
    }

    pub fn record_deferred_unique_error(&self, err: Error) {
        let mut slot = self
            .deferred_unique_error
            .lock()
            .expect("txn deferred unique error lock");
        if slot.is_none() {
            *slot = Some(err);
        }
    }

    pub fn take_deferred_unique_error(&self) -> Option<Error> {
        self.deferred_unique_error
            .lock()
            .expect("txn deferred unique error lock")
            .take()
    }
}
