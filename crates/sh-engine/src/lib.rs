//! SchemaHouse database engine layer.
//!
//! The Docker runtime: discovery, digest-pinned images with trust-gated
//! overrides, sandboxed throwaway containers, script upload and exec,
//! readiness, removal and the orphan reaper (KTD4, KTD5).
//!
//! On top of it, [`drivers`] apply migrations and introspect every supported
//! dialect behind one [`drivers::Session`]: the server dialects run in
//! containers built on [`runtime::DockerRuntime`] and
//! [`runtime::SandboxContainer`], SQLite runs in-process. [`catalog`] holds
//! the catalog queries and their JSON-to-model mapping.

pub mod catalog;
pub mod discovery;
pub mod drivers;
pub mod error;
pub mod exec;
pub mod images;
pub mod reaper;
pub mod runtime;
pub mod sandbox;

pub use discovery::{DiscoveryEnv, Endpoint, EngineConfig, EngineStatus, TransportKind};
pub use drivers::{
    DialectDriver, DriverError, INTROSPECTOR_VERSION, MySqlFlavor, Session, SessionOptions,
    SqliteLimits,
};
pub use error::{EngineError, redact};
pub use exec::{DiskWatch, ExecOutput, ExecRequest, ReadinessProbe, ReadyReport};
pub use images::{
    DefaultImage, DiskStrategy, ImageDecision, ImageRef, ImageTrust, ServerDialect, TrustStore,
    decide_image, default_image,
};
pub use reaper::ReapReport;
pub use runtime::{DockerRuntime, ImageStatus, PullProgress, SandboxContainer};
pub use sandbox::{ResourceLimits, SandboxSpec, TmpfsMount};
