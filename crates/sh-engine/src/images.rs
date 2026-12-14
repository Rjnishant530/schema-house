//! Default per-dialect images (digest-pinned) and image-override trust (KTD4).
//!
//! Digests are the multi-arch index digests reported by
//! `docker buildx imagetools inspect <tag>` on 2026-11-27, except SQL Server,
//! whose `2022-latest` tag is a single linux/amd64 manifest (it runs emulated
//! on Apple silicon).

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::EngineError;

/// Server dialects that run in Docker. SQLite runs in-process and has no image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ServerDialect {
    Postgres,
    MySql,
    MariaDb,
    CockroachDb,
    ClickHouse,
    SqlServer,
    Oracle,
}

impl ServerDialect {
    pub const ALL: [ServerDialect; 7] = [
        ServerDialect::Postgres,
        ServerDialect::MySql,
        ServerDialect::MariaDb,
        ServerDialect::CockroachDb,
        ServerDialect::ClickHouse,
        ServerDialect::SqlServer,
        ServerDialect::Oracle,
    ];

    /// The model dialect this server runs.
    pub fn dialect(self) -> sh_model::Dialect {
        use sh_model::Dialect;
        match self {
            ServerDialect::Postgres => Dialect::PostgreSql,
            ServerDialect::MySql => Dialect::MySql,
            ServerDialect::MariaDb => Dialect::MariaDb,
            ServerDialect::CockroachDb => Dialect::CockroachDb,
            ServerDialect::ClickHouse => Dialect::ClickHouse,
            ServerDialect::SqlServer => Dialect::SqlServer,
            ServerDialect::Oracle => Dialect::Oracle,
        }
    }

    /// Stable string key (`"postgresql"`, `"mysql"`, ...): the model
    /// dialect's [`sh_model::Dialect::id`].
    pub fn key(self) -> &'static str {
        self.dialect().id()
    }

    pub fn from_key(key: &str) -> Option<Self> {
        let k = key.trim().to_ascii_lowercase();
        Some(match k.as_str() {
            "postgresql" | "postgres" => ServerDialect::Postgres,
            "mysql" => ServerDialect::MySql,
            "mariadb" => ServerDialect::MariaDb,
            "cockroachdb" | "cockroach" => ServerDialect::CockroachDb,
            "clickhouse" => ServerDialect::ClickHouse,
            "sqlserver" | "mssql" => ServerDialect::SqlServer,
            "oracle" => ServerDialect::Oracle,
            _ => return None,
        })
    }
}

/// How a dialect's disk usage is bounded (KTD4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskStrategy {
    /// The image initializes its data directory at start: mount a size-capped
    /// tmpfs at this path (counted in the memory limit).
    TmpfsDataDir { path: &'static str },
    /// The image ships prebuilt data files: poll the writable-layer size.
    PollWritableLayer,
}

/// A default image for one dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultImage {
    pub dialect: ServerDialect,
    /// Repository, e.g. `postgres` or `mcr.microsoft.com/mssql/server`.
    pub repository: &'static str,
    pub tag: &'static str,
    /// `sha256:<hex>`.
    pub digest: &'static str,
    pub disk: DiskStrategy,
}

impl DefaultImage {
    pub fn image_ref(&self) -> ImageRef {
        ImageRef {
            repository: self.repository.to_string(),
            tag: Some(self.tag.to_string()),
            digest: Some(self.digest.to_string()),
        }
    }
}

/// Default images, one per server dialect.
pub const DEFAULT_IMAGES: [DefaultImage; 7] = [
    DefaultImage {
        dialect: ServerDialect::Postgres,
        repository: "postgres",
        tag: "17-alpine",
        digest: "sha256:f9cf3e1f0066f0eb0c48707d864f0ac5941e9ff454a072077d97a4d278d07d73",
        disk: DiskStrategy::TmpfsDataDir {
            path: "/var/lib/postgresql/data",
        },
    },
    DefaultImage {
        dialect: ServerDialect::MySql,
        repository: "mysql",
        tag: "8.4",
        digest: "sha256:8c233bad33d520a7aae1c1e619c3a9775f4a1ba2d463d692fada04ec7f40be00",
        disk: DiskStrategy::TmpfsDataDir {
            path: "/var/lib/mysql",
        },
    },
    DefaultImage {
        dialect: ServerDialect::MariaDb,
        repository: "mariadb",
        tag: "11.4",
        digest: "sha256:a8992b5e5404d11e03c54a31d0c1bdea3fd116d283aa6d1a627551f29045309b",
        disk: DiskStrategy::TmpfsDataDir {
            path: "/var/lib/mysql",
        },
    },
    DefaultImage {
        dialect: ServerDialect::CockroachDb,
        repository: "cockroachdb/cockroach",
        tag: "latest-v25.4",
        digest: "sha256:e13b6302b93dc8b5c29102b3611af4ce433947ce0536eb932846150780e83433",
        disk: DiskStrategy::TmpfsDataDir {
            path: "/cockroach/cockroach-data",
        },
    },
    DefaultImage {
        dialect: ServerDialect::ClickHouse,
        repository: "clickhouse/clickhouse-server",
        tag: "25.8",
        digest: "sha256:0152dd511befe6a2c2ef53e930726179669b08116da78500b37c51c96ff5ee77",
        disk: DiskStrategy::TmpfsDataDir {
            path: "/var/lib/clickhouse",
        },
    },
    DefaultImage {
        dialect: ServerDialect::SqlServer,
        repository: "mcr.microsoft.com/mssql/server",
        tag: "2022-latest",
        digest: "sha256:4525e3efac9f3e241cb003bb2ff2a82818b502f37e12049d788b1a9fa7e13b7f",
        disk: DiskStrategy::PollWritableLayer,
    },
    DefaultImage {
        dialect: ServerDialect::Oracle,
        repository: "gvenzl/oracle-free",
        tag: "23-slim",
        digest: "sha256:48a3d9db7fa7c2a2fdbdf5fff7502c93e807349a2d625718fe61668cc3daa844",
        disk: DiskStrategy::PollWritableLayer,
    },
];

/// The default image for a dialect.
pub fn default_image(dialect: ServerDialect) -> &'static DefaultImage {
    DEFAULT_IMAGES
        .iter()
        .find(|d| d.dialect == dialect)
        .expect("every server dialect has a default image")
}

/// A parsed image reference: `repository[:tag][@sha256:digest]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImageRef {
    pub repository: String,
    pub tag: Option<String>,
    pub digest: Option<String>,
}

impl ImageRef {
    /// Parse and validate an image reference.
    pub fn parse(input: &str) -> Result<Self, EngineError> {
        let s = input.trim();
        let bad = |why: &str| EngineError::other(format!("invalid image reference \"{s}\": {why}"));
        if s.is_empty() {
            return Err(bad("empty"));
        }
        if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(bad("contains whitespace"));
        }
        let (name, digest) = match s.split_once('@') {
            Some((n, d)) => {
                let hex = d
                    .strip_prefix("sha256:")
                    .ok_or_else(|| bad("digest must be sha256:<hex>"))?;
                if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(bad("digest must be 64 hex characters"));
                }
                (n, Some(d.to_ascii_lowercase()))
            }
            None => (s, None),
        };
        let last_slash = name.rfind('/').map_or(0, |i| i + 1);
        let (repository, tag) = match name[last_slash..].rfind(':') {
            Some(i) => {
                let split = last_slash + i;
                (&name[..split], Some(name[split + 1..].to_string()))
            }
            None => (name, None),
        };
        if repository.is_empty() || repository.starts_with('/') || repository.ends_with('/') {
            return Err(bad("missing repository"));
        }
        if !repository
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':'))
        {
            return Err(bad("invalid repository characters"));
        }
        if let Some(t) = &tag
            && (t.is_empty()
                || t.len() > 128
                || !t
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
        {
            return Err(bad("invalid tag"));
        }
        Ok(ImageRef {
            repository: repository.to_string(),
            tag,
            digest,
        })
    }

    pub fn is_digest_pinned(&self) -> bool {
        self.digest.is_some()
    }
}

impl fmt::Display for ImageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.repository)?;
        if let Some(t) = &self.tag {
            write!(f, ":{t}")?;
        }
        if let Some(d) = &self.digest {
            write!(f, "@{d}")?;
        }
        Ok(())
    }
}

/// Local record of which repo-provided image overrides the developer confirmed.
///
/// Keyed by (repository id, full image reference) so that changing the value
/// in `schemahouse.toml` asks again.
pub trait TrustStore {
    fn is_trusted(&self, repo_id: &str, image: &str) -> bool;
}

/// In-memory / serializable trust store, suitable for local preferences.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageTrust {
    entries: BTreeSet<(String, String)>,
}

impl ImageTrust {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the developer's confirmation of `image` for `repo_id`.
    pub fn trust(&mut self, repo_id: &str, image: &str) {
        self.entries.insert((repo_id.to_string(), normalize(image)));
    }

    pub fn revoke(&mut self, repo_id: &str, image: &str) {
        self.entries
            .remove(&(repo_id.to_string(), normalize(image)));
    }
}

impl TrustStore for ImageTrust {
    fn is_trusted(&self, repo_id: &str, image: &str) -> bool {
        self.entries
            .contains(&(repo_id.to_string(), normalize(image)))
    }
}

fn normalize(image: &str) -> String {
    image.trim().to_string()
}

/// Which image a build should use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageDecision {
    /// No override: the digest-pinned default.
    Default(ImageRef),
    /// A confirmed override.
    Override(ImageRef),
    /// An override the developer has not confirmed yet. Nothing may be pulled.
    NeedsTrust { repo_id: String, image: String },
}

impl ImageDecision {
    /// The image to use, or [`EngineError::NeedsTrust`].
    pub fn into_image(self) -> Result<ImageRef, EngineError> {
        match self {
            ImageDecision::Default(r) | ImageDecision::Override(r) => Ok(r),
            ImageDecision::NeedsTrust { repo_id, image } => {
                Err(EngineError::NeedsTrust { repo_id, image })
            }
        }
    }
}

/// Decide the image for a dialect given an optional repo-committed override.
///
/// Pure: performs no I/O and never pulls.
pub fn decide_image(
    dialect: ServerDialect,
    override_image: Option<&str>,
    repo_id: &str,
    trust: &dyn TrustStore,
) -> Result<ImageDecision, EngineError> {
    match override_image.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(ImageDecision::Default(default_image(dialect).image_ref())),
        Some(raw) => {
            let parsed = ImageRef::parse(raw)?;
            if trust.is_trusted(repo_id, raw) {
                Ok(ImageDecision::Override(parsed))
            } else {
                Ok(ImageDecision::NeedsTrust {
                    repo_id: repo_id.to_string(),
                    image: raw.to_string(),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_dialect_has_a_pinned_default() {
        for d in ServerDialect::ALL {
            let img = default_image(d);
            let r = img.image_ref();
            assert!(r.is_digest_pinned(), "{d:?}");
            let reparsed = ImageRef::parse(&r.to_string()).unwrap();
            assert_eq!(reparsed, r);
            assert_eq!(ServerDialect::from_key(d.key()), Some(d));
            assert_eq!(crate::drivers::server_dialect(d.dialect()), Some(d));
        }
    }

    #[test]
    fn keys_are_stable() {
        let keys: Vec<&str> = ServerDialect::ALL.iter().map(|d| d.key()).collect();
        assert_eq!(
            keys,
            [
                "postgresql",
                "mysql",
                "mariadb",
                "cockroachdb",
                "clickhouse",
                "sqlserver",
                "oracle"
            ]
        );
    }

    #[test]
    fn parse_variants() {
        let r = ImageRef::parse("postgres").unwrap();
        assert_eq!(
            (r.repository.as_str(), r.tag, r.digest),
            ("postgres", None, None)
        );
        let r = ImageRef::parse("localhost:5000/team/pg:16").unwrap();
        assert_eq!(r.repository, "localhost:5000/team/pg");
        assert_eq!(r.tag.as_deref(), Some("16"));
        let d = format!("sha256:{}", "a".repeat(64));
        let r = ImageRef::parse(&format!("localhost:5000/pg@{d}")).unwrap();
        assert_eq!(r.repository, "localhost:5000/pg");
        assert_eq!(r.tag, None);
        assert_eq!(r.digest.as_deref(), Some(d.as_str()));
        assert!(ImageRef::parse("").is_err());
        assert!(ImageRef::parse("pg:16 ; rm").is_err());
        assert!(ImageRef::parse("pg@sha256:abc").is_err());
        assert!(ImageRef::parse("pg@md5:abc").is_err());
        assert!(ImageRef::parse("pg:").is_err());
    }

    #[test]
    fn no_override_uses_default() {
        let d = decide_image(ServerDialect::Postgres, None, "repo-1", &ImageTrust::new()).unwrap();
        assert_eq!(
            d,
            ImageDecision::Default(default_image(ServerDialect::Postgres).image_ref())
        );
        let d = decide_image(
            ServerDialect::MySql,
            Some("  "),
            "repo-1",
            &ImageTrust::new(),
        )
        .unwrap();
        assert!(matches!(d, ImageDecision::Default(_)));
    }

    #[test]
    fn untrusted_override_needs_trust_and_changed_value_asks_again() {
        let mut trust = ImageTrust::new();
        let d = decide_image(
            ServerDialect::Postgres,
            Some("postgis/postgis:16-3.4"),
            "r",
            &trust,
        )
        .unwrap();
        assert_eq!(
            d,
            ImageDecision::NeedsTrust {
                repo_id: "r".into(),
                image: "postgis/postgis:16-3.4".into()
            }
        );
        assert!(matches!(
            d.into_image(),
            Err(EngineError::NeedsTrust { .. })
        ));

        trust.trust("r", "postgis/postgis:16-3.4");
        let d = decide_image(
            ServerDialect::Postgres,
            Some("postgis/postgis:16-3.4"),
            "r",
            &trust,
        )
        .unwrap();
        assert!(matches!(d, ImageDecision::Override(_)));

        // Different value: asks again.
        let d = decide_image(
            ServerDialect::Postgres,
            Some("postgis/postgis:17-3.5"),
            "r",
            &trust,
        )
        .unwrap();
        assert!(matches!(d, ImageDecision::NeedsTrust { .. }));
        // Same value, other repo: asks again.
        let d = decide_image(
            ServerDialect::Postgres,
            Some("postgis/postgis:16-3.4"),
            "other",
            &trust,
        )
        .unwrap();
        assert!(matches!(d, ImageDecision::NeedsTrust { .. }));

        trust.revoke("r", "postgis/postgis:16-3.4");
        assert!(!trust.is_trusted("r", "postgis/postgis:16-3.4"));
    }

    #[test]
    fn invalid_override_is_an_error_not_a_trust_prompt() {
        let err = decide_image(
            ServerDialect::Postgres,
            Some("bad image"),
            "r",
            &ImageTrust::new(),
        )
        .unwrap_err();
        assert_eq!(err.kind(), "other");
    }

    #[test]
    fn trust_store_round_trips_through_serde() {
        let mut t = ImageTrust::new();
        t.trust("r", "x/y:1");
        let json = serde_json::to_string(&t).unwrap();
        let back: ImageTrust = serde_json::from_str(&json).unwrap();
        assert!(back.is_trusted("r", "x/y:1"));
    }
}
