//! Ownership of a transaction that changes what the program keeps in memory.

use super::{DbError, Transaction};

enum Phase {
    Preparing,
    Unconfirmed,
    Published,
}

/// Kept outside the pool and any timeout. The affected entries can be
/// discovered under the transaction's locks, as in a Group removal.
#[must_use = "keep the owner until the bounded operation answers"]
pub(crate) struct PendingWrite<T, F: Fn(&T)> {
    pub(crate) affected: T,
    forget: F,
    phase: Phase,
}

impl<T, F: Fn(&T)> PendingWrite<T, F> {
    pub(crate) fn new(affected: T, forget: F) -> Self {
        Self {
            affected,
            forget,
            phase: Phase::Preparing,
        }
    }

    /// From just before COMMIT is sent, losing the caller must forget the
    /// change. Publish a confirmed result without another suspension point.
    pub(crate) async fn commit(
        &mut self,
        transaction: Transaction<'_>,
        publish: impl FnOnce(&mut T),
    ) -> Result<(), DbError> {
        self.phase = Phase::Unconfirmed;
        transaction.commit().await?;
        publish(&mut self.affected);
        self.phase = Phase::Published;
        Ok(())
    }

    /// Preserve the conservative recovery on database errors, including
    /// checkout and statement failures. A domain refusal is a known answer.
    pub(crate) fn answer<R>(mut self, result: Result<R, DbError>) -> Result<R, DbError> {
        if result.is_err() && matches!(self.phase, Phase::Preparing) {
            self.phase = Phase::Unconfirmed;
        }
        result
    }
}

impl<T, F: Fn(&T)> Drop for PendingWrite<T, F> {
    fn drop(&mut self) {
        if let Phase::Unconfirmed = self.phase {
            (self.forget)(&self.affected);
        }
    }
}
