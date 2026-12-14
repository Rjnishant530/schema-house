//! Docker engine discovery (KTD4).
//!
//! Resolution order follows the docker CLI:
//! 1. `DOCKER_HOST` environment variable
//! 2. `DOCKER_CONTEXT` environment variable
//! 3. `currentContext` in `<docker config dir>/config.json`
//! 4. the platform default endpoint (bollard's local default)
//!
//! The docker config dir is `DOCKER_CONFIG` or `~/.docker`. A named context is
//! read from `<config dir>/contexts/meta/<sha256(name)>/meta.json`, key
//! `Endpoints.docker.Host`. The context named `default` means "platform default".
//!
//! Only local endpoints (`unix://`, `npipe://`) are used automatically. `tcp://`
//! and `ssh://` require [`EngineConfig::allow_remote`].
//!
//! Everything here is pure and driven by an injected [`DiscoveryEnv`] so it can
//! be tested without touching the real home directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::error::{EngineError, redact};

/// Platform default endpoint, mirroring `bollard::DEFAULT_DOCKER_HOST`.
#[cfg(windows)]
pub const PLATFORM_DEFAULT_HOST: &str = "npipe:////./pipe/docker_engine";
/// Platform default endpoint, mirroring `bollard::DEFAULT_DOCKER_HOST`.
#[cfg(not(windows))]
pub const PLATFORM_DEFAULT_HOST: &str = "unix:///var/run/docker.sock";

/// The inputs of discovery: home directory and the relevant environment.
#[derive(Debug, Clone, Default)]
pub struct DiscoveryEnv {
    pub home: Option<PathBuf>,
    /// Environment variables; only `DOCKER_HOST`, `DOCKER_CONTEXT` and
    /// `DOCKER_CONFIG` are consulted.
    pub vars: HashMap<String, String>,
}

impl DiscoveryEnv {
    /// Snapshot of the real process environment.
    pub fn from_process() -> Self {
        let vars = ["DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG"]
            .iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
            .collect();
        DiscoveryEnv {
            home: dirs::home_dir(),
            vars,
        }
    }

    fn var(&self, key: &str) -> Option<&str> {
        self.vars
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.trim().is_empty())
    }

    /// `DOCKER_CONFIG` or `<home>/.docker`.
    pub fn config_dir(&self) -> Option<PathBuf> {
        match self.var("DOCKER_CONFIG") {
            Some(dir) => Some(PathBuf::from(dir)),
            None => self.home.as_ref().map(|h| h.join(".docker")),
        }
    }
}

/// User-facing engine settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineConfig {
    /// Allow `tcp://` and `ssh://` endpoints (Settings opt-in, KTD4).
    pub allow_remote: bool,
    /// Time allowed for the initial ping.
    pub ping_timeout: Duration,
    /// Per-request timeout handed to bollard (seconds granularity).
    pub request_timeout: Duration,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            allow_remote: false,
            ping_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(300),
        }
    }
}

/// Where the endpoint came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointSource {
    DockerHostEnv,
    ContextEnv { name: String },
    ConfigContext { name: String },
    PlatformDefault,
}

/// Transport implied by the endpoint URL scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    Unix,
    NamedPipe,
    Tcp,
    Ssh,
    Unknown,
}

impl TransportKind {
    pub fn from_host(host: &str) -> Self {
        let lower = host.trim().to_ascii_lowercase();
        if lower.starts_with("unix://") {
            TransportKind::Unix
        } else if lower.starts_with("npipe://") {
            TransportKind::NamedPipe
        } else if lower.starts_with("tcp://")
            || lower.starts_with("http://")
            || lower.starts_with("https://")
        {
            TransportKind::Tcp
        } else if lower.starts_with("ssh://") {
            TransportKind::Ssh
        } else {
            TransportKind::Unknown
        }
    }

    /// Local transports are used without opt-in.
    pub fn is_local(self) -> bool {
        matches!(self, TransportKind::Unix | TransportKind::NamedPipe)
    }
}

/// A resolved Docker endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// Endpoint URL, e.g. `npipe:////./pipe/dockerDesktopLinuxEngine`.
    pub host: String,
    pub kind: TransportKind,
    pub source: EndpointSource,
}

impl Endpoint {
    fn new(host: impl Into<String>, source: EndpointSource) -> Self {
        let host = host.into();
        Endpoint {
            kind: TransportKind::from_host(&host),
            host,
            source,
        }
    }
}

#[derive(Debug, Deserialize)]
struct DockerConfigFile {
    #[serde(rename = "currentContext", default)]
    current_context: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ContextMeta {
    #[serde(rename = "Name", default)]
    name: Option<String>,
    #[serde(rename = "Endpoints", default)]
    endpoints: HashMap<String, ContextEndpoint>,
}

#[derive(Debug, Deserialize)]
struct ContextEndpoint {
    #[serde(rename = "Host", default)]
    host: Option<String>,
}

/// Directory name docker uses for a context: hex sha256 of the name.
pub fn context_dir_name(name: &str) -> String {
    let digest = Sha256::digest(name.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Resolve the endpoint the docker CLI would use, without connecting.
pub fn resolve_endpoint(env: &DiscoveryEnv) -> Result<Endpoint, EngineError> {
    if let Some(host) = env.var("DOCKER_HOST") {
        return Ok(Endpoint::new(host.trim(), EndpointSource::DockerHostEnv));
    }
    if let Some(name) = env.var("DOCKER_CONTEXT") {
        let name = name.trim().to_string();
        return endpoint_for_context(
            env,
            &name,
            EndpointSource::ContextEnv { name: name.clone() },
        );
    }
    if let Some(name) = current_context_from_config(env)? {
        return endpoint_for_context(
            env,
            &name,
            EndpointSource::ConfigContext { name: name.clone() },
        );
    }
    Ok(Endpoint::new(
        PLATFORM_DEFAULT_HOST,
        EndpointSource::PlatformDefault,
    ))
}

fn current_context_from_config(env: &DiscoveryEnv) -> Result<Option<String>, EngineError> {
    let Some(dir) = env.config_dir() else {
        return Ok(None);
    };
    let path = dir.join("config.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(EngineError::other(format!(
                "cannot read Docker config {}: {e}",
                path.display()
            )));
        }
    };
    // A malformed config.json is ignored like a missing one would be: the
    // docker CLI also refuses it, but discovery should still be able to try
    // the platform default and classify the engine.
    let parsed: DockerConfigFile = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    Ok(parsed
        .current_context
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty()))
}

fn endpoint_for_context(
    env: &DiscoveryEnv,
    name: &str,
    source: EndpointSource,
) -> Result<Endpoint, EngineError> {
    if name == "default" {
        return Ok(Endpoint::new(PLATFORM_DEFAULT_HOST, source));
    }
    let Some(dir) = env.config_dir() else {
        return Err(EngineError::EngineMissing(format!(
            "Docker context \"{name}\" is selected but no Docker config directory was found"
        )));
    };
    let meta_path = dir
        .join("contexts")
        .join("meta")
        .join(context_dir_name(name))
        .join("meta.json");
    let host = read_context_host(&meta_path, name)?;
    Ok(Endpoint::new(host, source))
}

fn read_context_host(meta_path: &Path, name: &str) -> Result<String, EngineError> {
    let text = std::fs::read_to_string(meta_path).map_err(|_| {
        EngineError::EngineMissing(format!(
            "Docker context \"{name}\" is selected but its metadata is missing"
        ))
    })?;
    let meta: ContextMeta = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| EngineError::other(format!("Docker context \"{name}\" is malformed: {e}")))?;
    if let Some(n) = &meta.name
        && n != name
    {
        return Err(EngineError::other(format!(
            "Docker context metadata names \"{n}\", expected \"{name}\""
        )));
    }
    meta.endpoints
        .get("docker")
        .and_then(|e| e.host.clone())
        .filter(|h| !h.trim().is_empty())
        .ok_or_else(|| {
            EngineError::other(format!("Docker context \"{name}\" has no docker endpoint"))
        })
}

/// Apply the remote opt-in gate (KTD4).
pub fn gate(endpoint: &Endpoint, cfg: &EngineConfig) -> Result<(), EngineError> {
    match endpoint.kind {
        TransportKind::Unix | TransportKind::NamedPipe => Ok(()),
        TransportKind::Tcp | TransportKind::Ssh if cfg.allow_remote => Ok(()),
        TransportKind::Tcp | TransportKind::Ssh => Err(EngineError::RemoteNotAllowed {
            endpoint: redact(&endpoint.host),
        }),
        TransportKind::Unknown => Err(EngineError::other(format!(
            "unsupported Docker endpoint scheme: {}",
            endpoint.host
        ))),
    }
}

/// Engine status for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineStatus {
    Ready {
        endpoint: Endpoint,
        server_version: Option<String>,
    },
    Missing {
        detail: String,
    },
    NotRunning {
        detail: String,
    },
    RemoteNotAllowed {
        endpoint: String,
    },
    Error {
        detail: String,
    },
}

impl EngineStatus {
    /// Map a connection error onto a status.
    pub fn from_error(err: &EngineError) -> Self {
        match err {
            EngineError::EngineMissing(d) => EngineStatus::Missing { detail: d.clone() },
            EngineError::EngineNotRunning(d) => EngineStatus::NotRunning { detail: d.clone() },
            EngineError::RemoteNotAllowed { endpoint } => EngineStatus::RemoteNotAllowed {
                endpoint: endpoint.clone(),
            },
            other => EngineStatus::Error {
                detail: other.to_string(),
            },
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, EngineStatus::Ready { .. })
    }
}

/// Why connecting/pinging failed, reduced to what classification needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectFailure {
    /// The socket file or named pipe does not exist.
    EndpointAbsent,
    /// The endpoint exists but did not answer (refused, timed out, bad response).
    NoAnswer,
}

/// Decide between "missing" and "not running".
///
/// An absent endpoint means "missing" unless there are signs Docker is
/// installed (a Docker config directory exists, or the endpoint was chosen
/// explicitly via env or context); then the engine is merely not running.
pub fn classify_connect_failure(
    endpoint: &Endpoint,
    failure: ConnectFailure,
    docker_config_present: bool,
    detail: &str,
) -> EngineError {
    let detail = redact(&format!("{}: {detail}", endpoint.host));
    match failure {
        ConnectFailure::NoAnswer => EngineError::EngineNotRunning(detail),
        ConnectFailure::EndpointAbsent => {
            let explicit = !matches!(endpoint.source, EndpointSource::PlatformDefault);
            if explicit || docker_config_present {
                EngineError::EngineNotRunning(detail)
            } else {
                EngineError::EngineMissing(detail)
            }
        }
    }
}

/// Inspect a bollard error chain for "the socket/pipe does not exist".
pub fn failure_of(err: &(dyn std::error::Error + 'static)) -> ConnectFailure {
    if let Some(bollard::errors::Error::SocketNotFoundError(_)) =
        err.downcast_ref::<bollard::errors::Error>()
    {
        return ConnectFailure::EndpointAbsent;
    }
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = cur {
        if let Some(io) = e.downcast_ref::<std::io::Error>()
            && io.kind() == std::io::ErrorKind::NotFound
        {
            return ConnectFailure::EndpointAbsent;
        }
        let text = e.to_string().to_ascii_lowercase();
        if text.contains("os error 2")
            || text.contains("cannot find the file")
            || text.contains("no such file or directory")
            || text.contains("socket not found")
        {
            return ConnectFailure::EndpointAbsent;
        }
        cur = e.source();
    }
    ConnectFailure::NoAnswer
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn env_with(home: &Path, vars: &[(&str, &str)]) -> DiscoveryEnv {
        DiscoveryEnv {
            home: Some(home.to_path_buf()),
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    fn write_context(config_dir: &Path, name: &str, host: &str) {
        let dir = config_dir
            .join("contexts")
            .join("meta")
            .join(context_dir_name(name));
        fs::create_dir_all(&dir).unwrap();
        let meta = serde_json::json!({
            "Name": name,
            "Metadata": {},
            "Endpoints": { "docker": { "Host": host, "SkipTLSVerify": false } }
        });
        fs::write(dir.join("meta.json"), meta.to_string()).unwrap();
    }

    fn write_config(config_dir: &Path, current: &str) {
        fs::create_dir_all(config_dir).unwrap();
        fs::write(
            config_dir.join("config.json"),
            format!(r#"{{"auths":{{}},"currentContext":"{current}"}}"#),
        )
        .unwrap();
    }

    #[test]
    fn context_dir_name_is_sha256_hex() {
        // Matches the directory Docker Desktop creates for "desktop-linux".
        assert_eq!(
            context_dir_name("desktop-linux"),
            "fe9c6bd7a66301f49ca9b6a70b217107cd1284598bfc254700c989b916da791e"
        );
    }

    #[test]
    fn falls_back_to_platform_default() {
        let home = tempfile::tempdir().unwrap();
        let ep = resolve_endpoint(&env_with(home.path(), &[])).unwrap();
        assert_eq!(ep.host, PLATFORM_DEFAULT_HOST);
        assert_eq!(ep.source, EndpointSource::PlatformDefault);
        assert!(ep.kind.is_local());
    }

    #[test]
    fn reads_current_context_from_config() {
        let home = tempfile::tempdir().unwrap();
        let cfg = home.path().join(".docker");
        write_config(&cfg, "colima");
        write_context(
            &cfg,
            "colima",
            "unix:///Users/me/.colima/default/docker.sock",
        );
        let ep = resolve_endpoint(&env_with(home.path(), &[])).unwrap();
        assert_eq!(ep.host, "unix:///Users/me/.colima/default/docker.sock");
        assert_eq!(ep.kind, TransportKind::Unix);
        assert_eq!(
            ep.source,
            EndpointSource::ConfigContext {
                name: "colima".into()
            }
        );
    }

    #[test]
    fn precedence_docker_host_then_context_env_then_config() {
        let home = tempfile::tempdir().unwrap();
        let cfg = home.path().join(".docker");
        write_config(&cfg, "a");
        write_context(&cfg, "a", "unix:///a.sock");
        write_context(&cfg, "b", "npipe:////./pipe/b");

        let ep = resolve_endpoint(&env_with(
            home.path(),
            &[("DOCKER_HOST", "unix:///env.sock"), ("DOCKER_CONTEXT", "b")],
        ))
        .unwrap();
        assert_eq!(ep.host, "unix:///env.sock");
        assert_eq!(ep.source, EndpointSource::DockerHostEnv);

        let ep = resolve_endpoint(&env_with(home.path(), &[("DOCKER_CONTEXT", "b")])).unwrap();
        assert_eq!(ep.host, "npipe:////./pipe/b");
        assert_eq!(ep.kind, TransportKind::NamedPipe);

        let ep = resolve_endpoint(&env_with(home.path(), &[])).unwrap();
        assert_eq!(ep.host, "unix:///a.sock");
    }

    #[test]
    fn default_context_means_platform_default() {
        let home = tempfile::tempdir().unwrap();
        write_config(&home.path().join(".docker"), "default");
        let ep = resolve_endpoint(&env_with(home.path(), &[])).unwrap();
        assert_eq!(ep.host, PLATFORM_DEFAULT_HOST);
    }

    #[test]
    fn docker_config_env_overrides_home() {
        let home = tempfile::tempdir().unwrap();
        let alt = tempfile::tempdir().unwrap();
        write_config(alt.path(), "x");
        write_context(alt.path(), "x", "unix:///x.sock");
        let ep = resolve_endpoint(&env_with(
            home.path(),
            &[("DOCKER_CONFIG", alt.path().to_str().unwrap())],
        ))
        .unwrap();
        assert_eq!(ep.host, "unix:///x.sock");
    }

    #[test]
    fn missing_context_metadata_is_engine_missing() {
        let home = tempfile::tempdir().unwrap();
        write_config(&home.path().join(".docker"), "gone");
        let err = resolve_endpoint(&env_with(home.path(), &[])).unwrap_err();
        assert!(matches!(err, EngineError::EngineMissing(_)), "{err:?}");
    }

    #[test]
    fn malformed_config_is_ignored() {
        let home = tempfile::tempdir().unwrap();
        let cfg = home.path().join(".docker");
        fs::create_dir_all(&cfg).unwrap();
        fs::write(cfg.join("config.json"), "{not json").unwrap();
        let ep = resolve_endpoint(&env_with(home.path(), &[])).unwrap();
        assert_eq!(ep.source, EndpointSource::PlatformDefault);
    }

    #[test]
    fn ssh_context_needs_remote_opt_in() {
        let home = tempfile::tempdir().unwrap();
        let cfg = home.path().join(".docker");
        write_config(&cfg, "remote");
        write_context(&cfg, "remote", "ssh://me@build-box");
        let ep = resolve_endpoint(&env_with(home.path(), &[])).unwrap();
        assert_eq!(ep.kind, TransportKind::Ssh);

        let err = gate(&ep, &EngineConfig::default()).unwrap_err();
        assert!(matches!(err, EngineError::RemoteNotAllowed { .. }));
        assert!(matches!(
            EngineStatus::from_error(&err),
            EngineStatus::RemoteNotAllowed { .. }
        ));
        assert!(!EngineStatus::from_error(&err).is_ready());

        let opted_in = EngineConfig {
            allow_remote: true,
            ..EngineConfig::default()
        };
        assert!(gate(&ep, &opted_in).is_ok());
    }

    #[test]
    fn tcp_needs_opt_in_and_local_does_not() {
        let tcp = Endpoint::new("tcp://10.0.0.5:2375", EndpointSource::DockerHostEnv);
        assert!(gate(&tcp, &EngineConfig::default()).is_err());
        let pipe = Endpoint::new(
            "npipe:////./pipe/docker_engine",
            EndpointSource::DockerHostEnv,
        );
        assert!(gate(&pipe, &EngineConfig::default()).is_ok());
        let weird = Endpoint::new("fd://3", EndpointSource::DockerHostEnv);
        assert!(gate(&weird, &EngineConfig::default()).is_err());
    }

    #[test]
    fn remote_endpoint_credentials_are_redacted() {
        let tcp = Endpoint::new("tcp://u:secret@h:2376", EndpointSource::DockerHostEnv);
        let err = gate(&tcp, &EngineConfig::default()).unwrap_err();
        assert!(!err.to_string().contains("secret"));
    }

    #[test]
    fn classify_missing_vs_not_running() {
        let default = Endpoint::new(PLATFORM_DEFAULT_HOST, EndpointSource::PlatformDefault);
        assert!(matches!(
            classify_connect_failure(&default, ConnectFailure::EndpointAbsent, false, "x"),
            EngineError::EngineMissing(_)
        ));
        assert!(matches!(
            classify_connect_failure(&default, ConnectFailure::EndpointAbsent, true, "x"),
            EngineError::EngineNotRunning(_)
        ));
        let ctx = Endpoint::new(
            "unix:///x.sock",
            EndpointSource::ConfigContext { name: "c".into() },
        );
        assert!(matches!(
            classify_connect_failure(&ctx, ConnectFailure::EndpointAbsent, false, "x"),
            EngineError::EngineNotRunning(_)
        ));
        assert!(matches!(
            classify_connect_failure(&default, ConnectFailure::NoAnswer, false, "x"),
            EngineError::EngineNotRunning(_)
        ));
    }

    #[test]
    fn failure_of_detects_absent_endpoints() {
        let e = bollard::errors::Error::SocketNotFoundError("/x.sock".into());
        assert_eq!(failure_of(&e), ConnectFailure::EndpointAbsent);
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "pipe");
        assert_eq!(failure_of(&io), ConnectFailure::EndpointAbsent);
        let refused = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
        assert_eq!(failure_of(&refused), ConnectFailure::NoAnswer);
    }
}
