//! Test doubles for the build pipeline and project-service tests. Not part
//! of the stable API.
//!
//! [`FakeEngine`] behaves like a throwaway database without starting one:
//! it records every call ([`FakeLog`]), returns a fixed schema, and can fail
//! at start, at a chosen unit or at introspection, delay units, or run a hook
//! after each unit (e.g. to cancel the build).

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use sh_engine::DriverError;
use sh_model::{ApplyScript, Dialect, SchemaModel};

use crate::engine::{BuildEngine, EngineSession};
use crate::progress::{BuildProgress, ProgressFn};

/// What the fake engine was asked to do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FakeLog {
    /// Dialects of every `start` call (also failed ones).
    pub started: Vec<Dialect>,
    /// Ids passed to `prepare`.
    pub prepared: Vec<String>,
    /// Ids of units whose `apply` was called (also the failing one).
    pub applied: Vec<String>,
    /// The SQL of every `apply` call, in order.
    pub applied_sql: Vec<String>,
    pub introspected: usize,
    /// Sessions released with `finish` (container removed).
    pub removed: usize,
}

type ApplyHook = Arc<dyn Fn(usize, &str) + Send + Sync>;

#[derive(Clone, Default)]
struct Behavior {
    schema: SchemaModel,
    image_digest: Option<String>,
    start_error: Option<DriverError>,
    /// 1-based unit index that fails.
    fail_unit: Option<(usize, DriverError)>,
    introspect_error: Option<DriverError>,
    apply_delay: Option<Duration>,
    start_delay: Option<Duration>,
    after_apply: Option<ApplyHook>,
}

/// A scripted [`BuildEngine`]. Clones share the log.
#[derive(Clone)]
pub struct FakeEngine {
    behavior: Behavior,
    log: Arc<Mutex<FakeLog>>,
}

impl Default for FakeEngine {
    fn default() -> Self {
        Self::new(SchemaModel::default())
    }
}

impl FakeEngine {
    /// Succeeds and introspects `schema`.
    pub fn new(schema: SchemaModel) -> Self {
        FakeEngine {
            behavior: Behavior {
                schema,
                image_digest: Some(
                    "sha256:0000000000000000000000000000000000000000000000000000000000000000"
                        .into(),
                ),
                ..Behavior::default()
            },
            log: Arc::default(),
        }
    }

    pub fn with_image_digest(mut self, digest: Option<&str>) -> Self {
        self.behavior.image_digest = digest.map(str::to_string);
        self
    }

    /// `start` fails (e.g. `DriverError::Engine(EngineError::EngineMissing(..))`).
    pub fn fail_start(mut self, err: DriverError) -> Self {
        self.behavior.start_error = Some(err);
        self
    }

    /// Unit number `n` (1-based) fails with `err`.
    pub fn fail_unit(mut self, n: usize, err: DriverError) -> Self {
        self.behavior.fail_unit = Some((n, err));
        self
    }

    pub fn fail_introspect(mut self, err: DriverError) -> Self {
        self.behavior.introspect_error = Some(err);
        self
    }

    /// Every `apply` takes this long.
    pub fn apply_delay(mut self, delay: Duration) -> Self {
        self.behavior.apply_delay = Some(delay);
        self
    }

    /// `start` takes this long (e.g. a slow image pull).
    pub fn start_delay(mut self, delay: Duration) -> Self {
        self.behavior.start_delay = Some(delay);
        self
    }

    /// Called after each successful `apply` with the 1-based unit number and id.
    pub fn after_apply(mut self, hook: impl Fn(usize, &str) + Send + Sync + 'static) -> Self {
        self.behavior.after_apply = Some(Arc::new(hook));
        self
    }

    /// A copy of the call log.
    pub fn log(&self) -> FakeLog {
        lock(&self.log).clone()
    }
}

fn lock(log: &Mutex<FakeLog>) -> MutexGuard<'_, FakeLog> {
    log.lock().unwrap_or_else(|e| e.into_inner())
}

/// A session of [`FakeEngine`].
pub struct FakeSession {
    behavior: Behavior,
    log: Arc<Mutex<FakeLog>>,
    applied: usize,
}

impl BuildEngine for FakeEngine {
    type Session = FakeSession;

    async fn start(
        &self,
        dialect: Dialect,
        progress: ProgressFn<'_>,
    ) -> Result<FakeSession, DriverError> {
        lock(&self.log).started.push(dialect);
        if let Some(e) = &self.behavior.start_error {
            return Err(e.clone());
        }
        if dialect != Dialect::Sqlite {
            progress(BuildProgress::ImageCheck {
                image: "fake/db:1".into(),
            });
            progress(BuildProgress::ContainerStarting);
        }
        if let Some(d) = self.behavior.start_delay {
            tokio::time::sleep(d).await;
        }
        Ok(FakeSession {
            behavior: self.behavior.clone(),
            log: self.log.clone(),
            applied: 0,
        })
    }
}

impl EngineSession for FakeSession {
    fn image_digest(&self) -> Option<String> {
        self.behavior.image_digest.clone()
    }

    fn introspector_version(&self) -> String {
        "fake-introspector/1".into()
    }

    async fn prepare(&mut self, scripts: &[ApplyScript]) -> Result<(), DriverError> {
        lock(&self.log).prepared = scripts.iter().map(|s| s.id.clone()).collect();
        Ok(())
    }

    async fn apply(&mut self, script: &ApplyScript) -> Result<(), DriverError> {
        self.applied += 1;
        let n = self.applied;
        {
            let mut log = lock(&self.log);
            log.applied.push(script.id.clone());
            log.applied_sql.push(script.sql.clone());
        }
        if let Some(d) = self.behavior.apply_delay {
            tokio::time::sleep(d).await;
        }
        if let Some((at, err)) = &self.behavior.fail_unit
            && *at == n
        {
            return Err(err.clone());
        }
        if let Some(hook) = &self.behavior.after_apply {
            hook(n, &script.id);
        }
        Ok(())
    }

    async fn introspect(&mut self) -> Result<SchemaModel, DriverError> {
        lock(&self.log).introspected += 1;
        match &self.behavior.introspect_error {
            Some(e) => Err(e.clone()),
            None => Ok(self.behavior.schema.clone()),
        }
    }

    async fn finish(self) -> Result<(), DriverError> {
        lock(&self.log).removed += 1;
        Ok(())
    }
}
