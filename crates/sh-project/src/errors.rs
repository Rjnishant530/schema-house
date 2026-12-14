//! Classified build failures (R11).
//!
//! Every variant names the step that failed, so the UI can say "Docker is
//! not running", "migration 12 (`0012_x.sql`) failed: <database error>" or
//! "the build timed out", and never overwrite the saved diagram. Messages are
//! credential-redacted: database and engine text goes through
//! [`sh_engine::redact`] when it is mapped in.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sh_engine::{DriverError, EngineError, redact};
use sh_model::Dialect;
use sh_sources::{AdapterError, SubstitutionError};

/// Why the Docker engine cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineUnavailableReason {
    /// No Docker installation was found.
    Missing,
    /// Docker is installed but its engine does not answer.
    NotRunning,
    /// The active Docker endpoint is remote and remote engines are not allowed.
    RemoteNotAllowed,
}

/// A failed build. Nothing is persisted when a build fails (R11).
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// The migration source could not be read or is unsupported. Raised
    /// before any database starts.
    #[error(transparent)]
    Adapter(#[from] AdapterError),

    /// Placeholders need throwaway values the project does not define
    /// (KTD7). Raised before any database starts; the app asks for them
    /// once, stores them in local preferences and retries. `names` are
    /// sorted; no value is ever part of the message.
    #[error("values are needed for {}", names.join(", "))]
    NeedsValues { names: Vec<String> },

    /// Docker is missing, not running, or remote and not allowed. A
    /// parse-only build (`BuildMode::ParseOnly`) still works.
    #[error("{}", engine_unavailable_message(*reason, detail))]
    EngineUnavailable {
        reason: EngineUnavailableReason,
        detail: String,
    },

    /// The database image is not present and could not be pulled.
    #[error("the database image {image} is not available offline: {detail}")]
    ImageUnavailableOffline { image: String, detail: String },

    /// The repository overrides the database image and the developer has not
    /// confirmed that image yet.
    #[error("the image override {image} needs your confirmation before it can run")]
    NeedsImageTrust { repo_id: String, image: String },

    /// The dialect's image license must be accepted in Settings first (SQL
    /// Server's EULA). Raised before any image is checked or pulled.
    #[error("{}", eula_message(product))]
    EulaNotAccepted {
        /// The licensed product, e.g. "Microsoft SQL Server".
        product: String,
    },

    /// The throwaway database exited during start-up, before it became
    /// ready (e.g. Oracle Database inside the network-less sandbox). A
    /// parse-only build still works.
    #[error("the throwaway database could not start: {0}")]
    DatabaseCannotStart(String),

    /// No database driver exists for the dialect yet.
    #[error("building {} databases is not supported yet", .0.display_name())]
    UnsupportedDialect(Dialect),

    /// The database rejected a migration.
    #[error("migration {}failed: {db_message}", unit_label(unit_id, file.as_deref()))]
    UnitFailed {
        unit_id: String,
        /// The migration file (absent for pasted DDL).
        file: Option<PathBuf>,
        /// The database's error, redacted.
        db_message: String,
    },

    /// A migration needs a database extension the image does not ship.
    #[error("migration {}needs the database extension \"{name}\", which the image does not include", unit_label(unit_id, file.as_deref()))]
    ExtensionNotAvailable {
        unit_id: String,
        file: Option<PathBuf>,
        name: String,
    },

    /// A wall-clock limit elapsed: a migration, introspection, database
    /// start-up, or the whole build.
    #[error("{}", timeout_message(unit_id.as_deref(), file.as_deref(), what, *after))]
    Timeout {
        /// The migration running when the limit elapsed, if any.
        unit_id: Option<String>,
        file: Option<PathBuf>,
        /// The step that timed out ("the build", "introspection", ...).
        what: String,
        after: Duration,
    },

    /// The throwaway database ran out of its disk budget.
    #[error("the throwaway database ran out of disk space{}: {detail}", unit_id.as_deref().map(|u| format!(" in migration {}", unit_label(u, file.as_deref()).trim_end())).unwrap_or_default())]
    DiskLimitExceeded {
        unit_id: Option<String>,
        file: Option<PathBuf>,
        detail: String,
    },

    /// Preparing the database before the first migration failed.
    #[error("preparing the throwaway database failed: {0}")]
    DatabaseSetup(String),

    /// Reading the schema out of the database failed.
    #[error("reading the schema from the database failed: {0}")]
    IntrospectionFailed(String),

    /// The developer cancelled the build.
    #[error("the build was cancelled")]
    Cancelled,

    /// The resulting schema exceeds SchemaHouse's size limits.
    #[error("the schema is too large to save: {0}")]
    Limits(String),

    /// Any other engine failure (container start, exec plumbing, ...).
    #[error("the database engine failed: {0}")]
    Engine(String),
}

fn eula_message(product: &str) -> String {
    // "Microsoft SQL Server" reads as "SQL Server requires accepting
    // Microsoft's EULA ...".
    match product.strip_prefix("Microsoft ") {
        Some(name) => {
            format!("{name} requires accepting Microsoft's EULA in Settings before it can run")
        }
        None => format!("{product} requires accepting its EULA in Settings before it can run"),
    }
}

fn engine_unavailable_message(reason: EngineUnavailableReason, detail: &str) -> String {
    let head = match reason {
        EngineUnavailableReason::Missing => "Docker is not installed",
        EngineUnavailableReason::NotRunning => "Docker is not running",
        EngineUnavailableReason::RemoteNotAllowed => {
            "the active Docker engine is remote and remote engines are not allowed"
        }
    };
    if detail.is_empty() {
        head.to_string()
    } else {
        format!("{head} ({detail})")
    }
}

/// `"<id> (<file name>) "`, or `"<id> "` without a file. The id is omitted
/// when it is the file name already (plain-SQL units).
fn unit_label(unit_id: &str, file: Option<&Path>) -> String {
    let name = file
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned());
    match name {
        Some(n) if n != unit_id => format!("{unit_id} ({n}) "),
        _ => format!("{unit_id} "),
    }
}

fn timeout_message(
    unit_id: Option<&str>,
    file: Option<&Path>,
    what: &str,
    after: Duration,
) -> String {
    match unit_id {
        Some(u) => format!(
            "migration {}timed out after {}",
            unit_label(u, file),
            human_duration(after)
        ),
        None => format!("{what} timed out after {}", human_duration(after)),
    }
}

fn human_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs == 0 {
        format!("{} ms", d.as_millis())
    } else if secs < 120 {
        format!("{secs} s")
    } else {
        format!("{} min", secs / 60)
    }
}

impl From<SubstitutionError> for BuildError {
    fn from(e: SubstitutionError) -> Self {
        match e {
            SubstitutionError::NeedsValues { names } => BuildError::NeedsValues { names },
            SubstitutionError::Adapter(e) => BuildError::Adapter(e),
        }
    }
}

impl BuildError {
    /// Short stable identifier for UI mapping and logs.
    pub fn kind(&self) -> &'static str {
        match self {
            BuildError::Adapter(_) => "adapter",
            BuildError::NeedsValues { .. } => "needs_values",
            BuildError::EngineUnavailable { .. } => "engine_unavailable",
            BuildError::ImageUnavailableOffline { .. } => "image_unavailable_offline",
            BuildError::NeedsImageTrust { .. } => "needs_image_trust",
            BuildError::EulaNotAccepted { .. } => "eula_not_accepted",
            BuildError::DatabaseCannotStart(_) => "database_cannot_start",
            BuildError::UnsupportedDialect(_) => "unsupported_dialect",
            BuildError::UnitFailed { .. } => "unit_failed",
            BuildError::ExtensionNotAvailable { .. } => "extension_not_available",
            BuildError::Timeout { .. } => "timeout",
            BuildError::DiskLimitExceeded { .. } => "disk_limit_exceeded",
            BuildError::DatabaseSetup(_) => "database_setup",
            BuildError::IntrospectionFailed(_) => "introspection_failed",
            BuildError::Cancelled => "cancelled",
            BuildError::Limits(_) => "limits",
            BuildError::Engine(_) => "engine",
        }
    }

    /// The migration unit the failure is attributed to, if any.
    pub fn unit_id(&self) -> Option<&str> {
        match self {
            BuildError::UnitFailed { unit_id, .. }
            | BuildError::ExtensionNotAvailable { unit_id, .. } => Some(unit_id),
            BuildError::Timeout { unit_id, .. } | BuildError::DiskLimitExceeded { unit_id, .. } => {
                unit_id.as_deref()
            }
            _ => None,
        }
    }

    /// The migration file the failure is attributed to, if any.
    pub fn file(&self) -> Option<&Path> {
        match self {
            BuildError::UnitFailed { file, .. }
            | BuildError::ExtensionNotAvailable { file, .. }
            | BuildError::Timeout { file, .. }
            | BuildError::DiskLimitExceeded { file, .. } => file.as_deref(),
            _ => None,
        }
    }

    /// Whether a parse-only build is the sensible fallback (Docker or the
    /// dialect's database cannot be used at all, R11). Not for an
    /// unaccepted EULA: accepting it in Settings is the fix.
    pub fn offers_parse_only(&self) -> bool {
        matches!(
            self,
            BuildError::EngineUnavailable { .. }
                | BuildError::ImageUnavailableOffline { .. }
                | BuildError::UnsupportedDialect(_)
                | BuildError::DatabaseCannotStart(_)
        )
    }

    /// Map an engine-layer error. `file_of` resolves a unit id to its file.
    pub(crate) fn from_driver(err: DriverError, file_of: impl Fn(&str) -> Option<PathBuf>) -> Self {
        match err {
            DriverError::Engine(e) => BuildError::from_engine(e),
            DriverError::UnitFailed {
                unit_id,
                db_message,
            } => BuildError::UnitFailed {
                file: file_of(&unit_id),
                db_message: redact(&db_message),
                unit_id,
            },
            DriverError::ExtensionNotAvailable { unit_id, name } => {
                BuildError::ExtensionNotAvailable {
                    file: file_of(&unit_id),
                    name: redact(&name),
                    unit_id,
                }
            }
            DriverError::Timeout {
                unit_id,
                what,
                after,
            } => BuildError::Timeout {
                file: unit_id.as_deref().and_then(&file_of),
                unit_id,
                what: redact(&what),
                after,
            },
            DriverError::DiskLimitExceeded { unit_id, detail } => BuildError::DiskLimitExceeded {
                file: unit_id.as_deref().and_then(&file_of),
                unit_id,
                detail: redact(&detail),
            },
            DriverError::Setup(s) => BuildError::DatabaseSetup(redact(&s)),
            DriverError::Introspection(s) => BuildError::IntrospectionFailed(redact(&s)),
            DriverError::UnsupportedDialect(d) => BuildError::UnsupportedDialect(d),
            DriverError::InvalidState(s) => BuildError::Engine(redact(&s)),
        }
    }

    /// Map a Docker runtime error that happened outside any unit.
    pub(crate) fn from_engine(err: EngineError) -> Self {
        match err {
            EngineError::EngineMissing(d) => BuildError::EngineUnavailable {
                reason: EngineUnavailableReason::Missing,
                detail: redact(&d),
            },
            EngineError::EngineNotRunning(d) => BuildError::EngineUnavailable {
                reason: EngineUnavailableReason::NotRunning,
                detail: redact(&d),
            },
            EngineError::RemoteNotAllowed { endpoint } => BuildError::EngineUnavailable {
                reason: EngineUnavailableReason::RemoteNotAllowed,
                detail: redact(&endpoint),
            },
            EngineError::ImageUnavailableOffline { image, detail } => {
                BuildError::ImageUnavailableOffline {
                    image: redact(&image),
                    detail: redact(&detail),
                }
            }
            EngineError::NeedsTrust { repo_id, image } => BuildError::NeedsImageTrust {
                repo_id,
                image: redact(&image),
            },
            EngineError::Timeout { what, after } => BuildError::Timeout {
                unit_id: None,
                file: None,
                what: redact(&what),
                after,
            },
            EngineError::DiskLimitExceeded { detail, .. } => BuildError::DiskLimitExceeded {
                unit_id: None,
                file: None,
                detail: redact(&detail),
            },
            EngineError::EulaNotAccepted { product } => BuildError::EulaNotAccepted { product },
            // The database exited before it became ready (sh-engine's
            // readiness wait, or Oracle's network-less start-up failure).
            EngineError::StartFailed { detail } => BuildError::DatabaseCannotStart(redact(&detail)),
            other => BuildError::Engine(redact(&other.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_file(_: &str) -> Option<PathBuf> {
        None
    }

    #[test]
    fn unit_failure_names_file_and_redacts() {
        let err = BuildError::from_driver(
            DriverError::UnitFailed {
                unit_id: "12".into(),
                db_message: "ERROR: syntax error near postgres://u:hunter2@h/db".into(),
            },
            |_| Some(PathBuf::from("db/migrations/12_users.sql")),
        );
        let text = err.to_string();
        assert!(text.contains("12 (12_users.sql)"), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
        assert_eq!(err.unit_id(), Some("12"));
        assert_eq!(err.kind(), "unit_failed");
    }

    #[test]
    fn plain_sql_unit_label_is_not_repeated() {
        let err = BuildError::UnitFailed {
            unit_id: "001_a.sql".into(),
            file: Some(PathBuf::from("x/001_a.sql")),
            db_message: "boom".into(),
        };
        assert_eq!(err.to_string(), "migration 001_a.sql failed: boom");
    }

    #[test]
    fn engine_errors_classify() {
        let e = BuildError::from_engine(EngineError::EngineNotRunning("npipe".into()));
        assert!(matches!(
            e,
            BuildError::EngineUnavailable {
                reason: EngineUnavailableReason::NotRunning,
                ..
            }
        ));
        assert!(e.offers_parse_only());
        assert_eq!(e.to_string(), "Docker is not running (npipe)");
        let e = BuildError::from_engine(EngineError::NeedsTrust {
            repo_id: "r".into(),
            image: "evil:1".into(),
        });
        assert_eq!(e.kind(), "needs_image_trust");
        let e = BuildError::from_driver(
            DriverError::Timeout {
                unit_id: Some("7".into()),
                what: "migration 7 (command `psql`)".into(),
                after: Duration::from_secs(300),
            },
            no_file,
        );
        assert_eq!(e.kind(), "timeout");
        assert_eq!(e.unit_id(), Some("7"));
        assert!(e.to_string().contains("5 min"), "{e}");
    }

    #[test]
    fn eula_and_start_failures_classify() {
        let e = BuildError::from_driver(
            DriverError::Engine(EngineError::EulaNotAccepted {
                product: "Microsoft SQL Server".into(),
            }),
            no_file,
        );
        assert_eq!(e.kind(), "eula_not_accepted");
        assert_eq!(
            e.to_string(),
            "SQL Server requires accepting Microsoft's EULA in Settings before it can run"
        );
        assert!(!e.offers_parse_only());
        let e = BuildError::from_engine(EngineError::EulaNotAccepted {
            product: "Acme DB".into(),
        });
        assert_eq!(
            e.to_string(),
            "Acme DB requires accepting its EULA in Settings before it can run"
        );

        let e = BuildError::from_engine(EngineError::StartFailed {
            detail: "container exited with code 1 before becoming ready: password postgres://u:hunter2@h/db"
                .into(),
        });
        assert_eq!(e.kind(), "database_cannot_start");
        assert!(e.offers_parse_only());
        assert!(!e.to_string().contains("hunter2"), "{e}");

        let e = BuildError::from_engine(EngineError::Other("exec plumbing broke".into()));
        assert_eq!(e.kind(), "engine");
        assert!(!e.offers_parse_only());
    }
}
