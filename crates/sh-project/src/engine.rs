//! The database side of a build, behind a small trait so the orchestrator can
//! be tested with a fake (`crate::testing::FakeEngine`) and run for real over
//! [`sh_engine::Session`] ([`SessionEngine`]).
//!
//! `sh_engine::DialectDriver` is not object-safe (async methods returning
//! `impl Future`), so [`BuildEngine`] is used as a generic parameter.

use std::future::Future;

use sh_engine::drivers::{self, DialectDriver, Session, SessionOptions};
use sh_engine::{DockerRuntime, DriverError, EngineError, ImageRef, default_image};
use sh_model::{ApplyScript, Dialect, SchemaModel};

use crate::progress::{BuildProgress, ProgressFn};

/// Starts throwaway databases.
pub trait BuildEngine: Send + Sync {
    type Session: EngineSession;

    /// Start a throwaway database for `dialect` and wait until it is ready.
    /// Reports `ImageCheck`, `Pulling` and `ContainerStarting` as it goes
    /// (the orchestrator reports `Ready` afterwards).
    ///
    /// The orchestrator may drop this future when the build is cancelled or
    /// times out; implementations must then release anything they started
    /// (sh-engine's container drop guard does).
    fn start(
        &self,
        dialect: Dialect,
        progress: ProgressFn<'_>,
    ) -> impl Future<Output = Result<Self::Session, DriverError>> + Send;
}

/// One running throwaway database. Call order: `prepare` once with every
/// script, `apply` per unit in order, `introspect`, then `finish` (always,
/// also after an error).
pub trait EngineSession: Send {
    /// Digest of the image the database runs from (`sha256:...`), recorded
    /// in the snapshot provenance. `None` for in-process databases.
    fn image_digest(&self) -> Option<String>;

    /// Identifies the introspection logic (snapshot provenance).
    fn introspector_version(&self) -> String {
        sh_engine::INTROSPECTOR_VERSION.to_string()
    }

    fn prepare(
        &mut self,
        scripts: &[ApplyScript],
    ) -> impl Future<Output = Result<(), DriverError>> + Send;

    fn apply(
        &mut self,
        script: &ApplyScript,
    ) -> impl Future<Output = Result<(), DriverError>> + Send;

    fn introspect(&mut self) -> impl Future<Output = Result<SchemaModel, DriverError>> + Send;

    /// Remove the container / delete the temp database.
    fn finish(self) -> impl Future<Output = Result<(), DriverError>> + Send
    where
        Self: Sized;
}

/// The real engine: [`sh_engine::Session`] over a connected Docker runtime
/// (server dialects) or in-process (SQLite).
///
/// The caller connects Docker once (`DockerRuntime::connect`) and passes the
/// outcome, including a failure: SQLite builds still work without Docker,
/// and server-dialect builds then fail with the classified connect error
/// (`BuildError::EngineUnavailable`). The image in `options.image` must
/// already have passed the override trust gate (`sh_engine::decide_image`).
#[derive(Debug)]
pub struct SessionEngine {
    docker: Result<DockerRuntime, EngineError>,
    options: SessionOptions,
}

impl SessionEngine {
    pub fn new(docker: Result<DockerRuntime, EngineError>, options: SessionOptions) -> Self {
        SessionEngine { docker, options }
    }

    /// An engine without Docker (SQLite only).
    pub fn without_docker(options: SessionOptions) -> Self {
        Self::new(
            Err(EngineError::EngineMissing(
                "no Docker engine was connected".into(),
            )),
            options,
        )
    }

    pub fn docker(&self) -> Result<&DockerRuntime, &EngineError> {
        self.docker.as_ref()
    }
}

/// A running [`Session`] plus its resolved image digest.
#[derive(Debug)]
pub struct DatabaseSession {
    session: Session,
    image_digest: Option<String>,
}

impl BuildEngine for SessionEngine {
    type Session = DatabaseSession;

    async fn start(
        &self,
        dialect: Dialect,
        progress: ProgressFn<'_>,
    ) -> Result<DatabaseSession, DriverError> {
        if !drivers::is_supported(dialect) {
            return Err(DriverError::UnsupportedDialect(dialect));
        }
        // Docker-free checks (SQL Server's EULA) before any image is
        // inspected or pulled: `Session::start` checks too, but only after
        // `ensure_image` below.
        drivers::preflight(dialect, &self.options)?;
        let Some(server) = drivers::server_dialect(dialect) else {
            // In-process (SQLite): no image, no container.
            let session = Session::start(dialect, None, &self.options).await?;
            return Ok(DatabaseSession {
                session,
                image_digest: None,
            });
        };
        let rt = self
            .docker
            .as_ref()
            .map_err(|e| DriverError::Engine(e.clone()))?;
        // Same choice as the drivers make: the trusted override, else the
        // digest-pinned default.
        let image = self
            .options
            .image
            .clone()
            .unwrap_or_else(|| default_image(server).image_ref());
        progress(BuildProgress::ImageCheck {
            image: image.to_string(),
        });
        rt.ensure_image(&image, |p| {
            progress(BuildProgress::Pulling {
                layer: p.id.clone(),
                status: p.status.clone(),
                current: p.current,
                total: p.total,
            })
        })
        .await?;
        progress(BuildProgress::ContainerStarting);
        let session = Session::start(dialect, Some(rt), &self.options).await?;
        let image_digest = match session.image() {
            Some(img) => resolve_digest(rt, img).await,
            None => None,
        };
        Ok(DatabaseSession {
            session,
            image_digest,
        })
    }
}

/// The image's digest: from a pinned reference, else from the local image's
/// repo digests, else its image id. `None` if the engine cannot tell.
async fn resolve_digest(rt: &DockerRuntime, image: &ImageRef) -> Option<String> {
    if let Some(d) = &image.digest {
        return Some(d.clone());
    }
    let inspect = rt.docker().inspect_image(&image.to_string()).await.ok()?;
    let repo_digest = inspect.repo_digests.as_ref().and_then(|digests| {
        digests
            .iter()
            .filter_map(|d| d.split_once('@'))
            .find(|(repo, _)| *repo == image.repository)
            .or_else(|| digests.iter().find_map(|d| d.split_once('@')))
            .map(|(_, digest)| digest.to_string())
    });
    repo_digest.or(inspect.id)
}

impl EngineSession for DatabaseSession {
    fn image_digest(&self) -> Option<String> {
        self.image_digest.clone()
    }

    async fn prepare(&mut self, scripts: &[ApplyScript]) -> Result<(), DriverError> {
        self.session.prepare(scripts).await
    }

    async fn apply(&mut self, script: &ApplyScript) -> Result<(), DriverError> {
        self.session.apply(script).await
    }

    async fn introspect(&mut self) -> Result<SchemaModel, DriverError> {
        self.session.introspect().await
    }

    async fn finish(self) -> Result<(), DriverError> {
        self.session.finish().await
    }
}
