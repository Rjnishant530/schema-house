//! Engine-neutral migration script handed to a dialect driver.

use serde::{Deserialize, Serialize};

/// One migration unit's SQL, ready to apply. Built by `sh-project` from an
/// adapter's `MigrationUnit`, so `sh-engine` never depends on `sh-sources`.
/// `sql` is applied verbatim; it is never normalized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyScript {
    /// The migration unit id (for progress and error reporting).
    pub id: String,
    /// The SQL to execute, unaltered.
    pub sql: String,
    /// Whether the driver should wrap the script in a transaction.
    pub transactional: bool,
}

impl ApplyScript {
    pub fn new(id: impl Into<String>, sql: impl Into<String>, transactional: bool) -> Self {
        ApplyScript {
            id: id.into(),
            sql: sql.into(),
            transactional,
        }
    }
}
