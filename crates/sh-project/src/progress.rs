//! Progress reporting and cancellation for a running build (KTD9).
//!
//! The build job reports typed [`BuildProgress`] events through a callback;
//! the app forwards them over its `AppEvent` channel. A [`CancelToken`] is
//! shared between the UI (which cancels) and the job (which checks it between
//! steps and then releases the throwaway database).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sh_model::SourceKind;
use tokio::sync::Notify;

/// One step of a build, in the order they occur.
///
/// An executed build reports `ImageCheck`, any `Pulling` events,
/// `ContainerStarting` (server dialects only; in-process SQLite skips the
/// image and container steps), `Ready`, `Applying` once per unit,
/// `Introspecting`, then `Done`. A parse-only build reports `Parsing` then
/// `Done`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildProgress {
    /// Checking whether the database image is present locally.
    ImageCheck { image: String },
    /// The image is being pulled (one event per Docker progress message).
    Pulling {
        /// Layer id, when the event concerns one layer.
        layer: Option<String>,
        /// Docker's status text (`Downloading`, `Pull complete`, ...).
        status: Option<String>,
        current: Option<i64>,
        total: Option<i64>,
    },
    /// The sandboxed container is being created and started.
    ContainerStarting,
    /// The throwaway database accepts connections.
    Ready,
    /// Applying unit `n` of `total` (1-based).
    Applying {
        n: usize,
        total: usize,
        unit_id: String,
    },
    /// Reading the schema back out of the database.
    Introspecting,
    /// Parse-only: parsing SQL text without a database.
    Parsing { source: SourceKind },
    /// The build finished successfully.
    Done,
}

/// The progress callback a build reports to.
pub type ProgressFn<'a> = &'a (dyn Fn(BuildProgress) + Send + Sync);

/// Cooperative cancellation shared between the UI and a build job.
///
/// Cloning shares the same flag. Cancelling is permanent for the token; use a
/// new token per build.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    inner: Arc<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation. Idempotent; wakes every waiter.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Resolves once [`cancel`](Self::cancel) has been called (immediately if
    /// it already was).
    pub async fn cancelled(&self) {
        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            // Register before checking the flag so a concurrent `cancel`
            // cannot slip between the check and the wait.
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn cancelled_resolves_for_waiters_and_late_callers() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        let waiter = {
            let t = token.clone();
            tokio::spawn(async move { t.cancelled().await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        token.cancel();
        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("waiter woke")
            .unwrap();
        assert!(token.is_cancelled());
        // Already cancelled: returns at once.
        tokio::time::timeout(Duration::from_millis(100), token.cancelled())
            .await
            .expect("immediate");
    }
}
