//! Docker runtime manager: connect, ensure images, start sandboxes, run
//! commands, remove containers (KTD4 lifecycle).
//!
//! ```text
//! ImageCheck -> (Pulling) -> Creating -> Starting -> Ready -> Applying... -> Removing
//! ```
//! [`DockerRuntime::ensure_image`] covers ImageCheck/Pulling,
//! [`DockerRuntime::start_sandbox`] covers Creating/Starting,
//! [`SandboxContainer::wait_ready`] covers Ready, [`SandboxContainer::exec`]
//! covers Applying/Introspecting, and [`SandboxContainer::remove`] (or the
//! drop guard) covers Removing.

use std::time::Duration;

use bollard::query_parameters::{CreateContainerOptionsBuilder, CreateImageOptionsBuilder};
use bollard::{API_DEFAULT_VERSION, Docker};
use futures_util::StreamExt;
use uuid::Uuid;

use crate::discovery::{
    DiscoveryEnv, Endpoint, EngineConfig, EngineStatus, TransportKind, classify_connect_failure,
    failure_of, gate, resolve_endpoint,
};
use crate::error::{EngineError, redact};
use crate::exec::{self, ExecOutput, ExecRequest, ReadinessProbe, ReadyReport};
use crate::images::ImageRef;
use crate::reaper::{self, ReapReport};
use crate::sandbox::{SandboxSpec, build_container_config};

/// Whether `ensure_image` found the image or had to pull it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageStatus {
    Present,
    Pulled,
}

/// One progress event of an image pull.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullProgress {
    /// Layer id, when the event concerns one layer.
    pub id: Option<String>,
    /// Docker's status text (`Downloading`, `Pull complete`, ...).
    pub status: Option<String>,
    pub current: Option<i64>,
    pub total: Option<i64>,
}

/// Connected Docker engine for one app session.
#[derive(Debug, Clone)]
pub struct DockerRuntime {
    docker: Docker,
    endpoint: Endpoint,
    server_version: Option<String>,
    session_id: Uuid,
    /// Set by `schemahouse-cli`: its containers' deadline label.
    cli_deadline: Option<i64>,
}

impl DockerRuntime {
    /// Resolve the endpoint (KTD4 discovery), apply the remote gate, connect
    /// and ping. Errors classify as missing / not running / remote not allowed.
    pub async fn connect(
        env: &DiscoveryEnv,
        cfg: &EngineConfig,
        session_id: Uuid,
    ) -> Result<Self, EngineError> {
        let endpoint = resolve_endpoint(env)?;
        gate(&endpoint, cfg)?;
        let config_present = env.config_dir().is_some_and(|d| d.is_dir());
        let timeout = cfg.request_timeout.as_secs().max(1);

        let docker = connect_transport(&endpoint, timeout).map_err(|e| match e {
            ConnectError::Bollard(err) => classify_connect_failure(
                &endpoint,
                failure_of(&err),
                config_present,
                &err.to_string(),
            ),
            ConnectError::Engine(err) => err,
        })?;

        match tokio::time::timeout(cfg.ping_timeout, docker.ping()).await {
            Err(_) => {
                return Err(EngineError::EngineNotRunning(redact(&format!(
                    "{}: no answer within {}s",
                    endpoint.host,
                    cfg.ping_timeout.as_secs()
                ))));
            }
            Ok(Err(err)) => {
                return Err(classify_connect_failure(
                    &endpoint,
                    failure_of(&err),
                    config_present,
                    &err.to_string(),
                ));
            }
            Ok(Ok(_)) => {}
        }

        let version = tokio::time::timeout(cfg.ping_timeout, docker.version())
            .await
            .ok()
            .and_then(Result::ok);
        if let Some(v) = &version
            && let Some(os) = &v.os
            && !os.eq_ignore_ascii_case("linux")
        {
            return Err(EngineError::other(format!(
                "Docker is running {os} containers; switch the engine to Linux containers"
            )));
        }

        Ok(DockerRuntime {
            docker,
            endpoint,
            server_version: version.and_then(|v| v.version),
            session_id,
            cli_deadline: None,
        })
    }

    /// Engine status for the UI; never panics and never fails.
    pub async fn status(env: &DiscoveryEnv, cfg: &EngineConfig) -> EngineStatus {
        match DockerRuntime::connect(env, cfg, Uuid::nil()).await {
            Ok(rt) => EngineStatus::Ready {
                endpoint: rt.endpoint,
                server_version: rt.server_version,
            },
            Err(e) => EngineStatus::from_error(&e),
        }
    }

    /// Wrap an already-connected client (tests, custom transports).
    pub fn from_docker(docker: Docker, endpoint: Endpoint, session_id: Uuid) -> Self {
        DockerRuntime {
            docker,
            endpoint,
            server_version: None,
            session_id,
            cli_deadline: None,
        }
    }

    /// Marks every container this runtime starts as `schemahouse-cli`'s,
    /// left over after `deadline` (unix seconds). See [`crate::reaper`].
    pub fn with_cli_deadline(mut self, deadline: i64) -> Self {
        self.cli_deadline = Some(deadline);
        self
    }

    pub fn docker(&self) -> &Docker {
        &self.docker
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn server_version(&self) -> Option<&str> {
        self.server_version.as_deref()
    }

    pub fn session_id(&self) -> Uuid {
        self.session_id
    }

    /// Is the image present locally?
    pub async fn image_present(&self, image: &ImageRef) -> Result<bool, EngineError> {
        match self.docker.inspect_image(&image.to_string()).await {
            Ok(_) => Ok(true),
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => Ok(false),
            Err(e) => Err(EngineError::other(format!("image inspect failed: {e}"))),
        }
    }

    /// Inspect first; pull only when missing, streaming progress. A pull
    /// that fails for network reasons is [`EngineError::ImageUnavailableOffline`].
    pub async fn ensure_image(
        &self,
        image: &ImageRef,
        mut on_progress: impl FnMut(&PullProgress),
    ) -> Result<ImageStatus, EngineError> {
        if self.image_present(image).await? {
            return Ok(ImageStatus::Present);
        }
        let reference = image.to_string();
        let options = CreateImageOptionsBuilder::new()
            .from_image(&reference)
            .build();
        let mut stream = self.docker.create_image(Some(options), None, None);
        while let Some(item) = stream.next().await {
            match item {
                Ok(info) => {
                    let detail = info.progress_detail.unwrap_or_default();
                    on_progress(&PullProgress {
                        id: info.id,
                        status: info.status,
                        current: detail.current,
                        total: detail.total,
                    });
                }
                Err(e) => return Err(classify_pull_error(&reference, &e.to_string())),
            }
        }
        if self.image_present(image).await? {
            Ok(ImageStatus::Pulled)
        } else {
            Err(EngineError::other(format!(
                "pull of {reference} finished but the image is not present"
            )))
        }
    }

    /// Create and start a sandbox container (config from `sandbox.rs` only).
    /// The container carries this runtime's session id and CLI deadline,
    /// whatever `spec` says.
    /// If starting fails, the container is removed before returning.
    pub async fn start_sandbox(&self, spec: &SandboxSpec) -> Result<SandboxContainer, EngineError> {
        let mut spec = spec.clone();
        spec.session_id = self.session_id;
        spec.cli_deadline = self.cli_deadline;
        let config = build_container_config(&spec)?;
        let options = spec
            .name
            .as_deref()
            .map(|n| CreateContainerOptionsBuilder::new().name(n).build());
        let created = self
            .docker
            .create_container(options, config)
            .await
            .map_err(|e| EngineError::other(format!("container create failed: {e}")))?;
        let container = SandboxContainer {
            docker: self.docker.clone(),
            id: created.id,
            handle: tokio::runtime::Handle::try_current().ok(),
            removed: false,
        };
        if let Err(e) = self.docker.start_container(&container.id, None).await {
            let err = EngineError::other(format!("container start failed: {e}"));
            container.remove().await.ok();
            return Err(err);
        }
        Ok(container)
    }

    /// Remove containers of other (dead) sessions. See [`reaper::select_orphans`].
    pub async fn reap_orphans(&self, min_age: Duration) -> Result<ReapReport, EngineError> {
        reaper::reap_orphans(&self.docker, self.session_id, min_age).await
    }
}

enum ConnectError {
    Bollard(bollard::errors::Error),
    Engine(EngineError),
}

fn connect_transport(endpoint: &Endpoint, timeout: u64) -> Result<Docker, ConnectError> {
    match endpoint.kind {
        TransportKind::NamedPipe => connect_pipe(&endpoint.host, timeout),
        TransportKind::Unix => connect_unix(&endpoint.host, timeout),
        TransportKind::Tcp => {
            Docker::connect_with_http(&endpoint.host, timeout, API_DEFAULT_VERSION)
                .map_err(ConnectError::Bollard)
        }
        TransportKind::Ssh => Err(ConnectError::Engine(EngineError::other(format!(
            "ssh:// Docker endpoints are not supported yet ({})",
            endpoint.host
        )))),
        TransportKind::Unknown => Err(ConnectError::Engine(EngineError::other(format!(
            "unsupported Docker endpoint {}",
            endpoint.host
        )))),
    }
}

#[cfg(windows)]
fn connect_pipe(host: &str, timeout: u64) -> Result<Docker, ConnectError> {
    Docker::connect_with_named_pipe(host, timeout, API_DEFAULT_VERSION)
        .map_err(ConnectError::Bollard)
}

#[cfg(not(windows))]
fn connect_pipe(host: &str, _timeout: u64) -> Result<Docker, ConnectError> {
    Err(ConnectError::Engine(EngineError::other(format!(
        "named pipe endpoint {host} is only available on Windows"
    ))))
}

#[cfg(unix)]
fn connect_unix(host: &str, timeout: u64) -> Result<Docker, ConnectError> {
    Docker::connect_with_unix(host, timeout, API_DEFAULT_VERSION).map_err(ConnectError::Bollard)
}

#[cfg(not(unix))]
fn connect_unix(host: &str, _timeout: u64) -> Result<Docker, ConnectError> {
    Err(ConnectError::Engine(EngineError::other(format!(
        "unix socket endpoint {host} is not available on this platform"
    ))))
}

/// Classify an image pull failure: network problems mean "unavailable offline".
pub fn classify_pull_error(image: &str, message: &str) -> EngineError {
    const NETWORK_MARKERS: &[&str] = &[
        "no such host",
        "dial tcp",
        "i/o timeout",
        "connection refused",
        "connection reset",
        "network is unreachable",
        "tls handshake timeout",
        "temporary failure in name resolution",
        "could not resolve",
        "context deadline exceeded",
        "client.timeout exceeded",
        "server misbehaving",
        "proxyconnect",
        "no route to host",
    ];
    let lower = message.to_ascii_lowercase();
    if NETWORK_MARKERS.iter().any(|m| lower.contains(m)) {
        EngineError::ImageUnavailableOffline {
            image: image.to_string(),
            detail: redact(message),
        }
    } else {
        EngineError::other(format!("pulling {image} failed: {message}"))
    }
}

/// A running sandbox. Removal is guaranteed: call [`SandboxContainer::remove`],
/// or dropping the value spawns a forced removal on the tokio runtime that
/// created it (best effort; the startup reaper catches anything left).
#[derive(Debug)]
pub struct SandboxContainer {
    docker: Docker,
    id: String,
    handle: Option<tokio::runtime::Handle>,
    removed: bool,
}

impl SandboxContainer {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Upload a script file (BOM stripped) and return its in-container path.
    pub async fn upload_script(
        &self,
        file_name: &str,
        contents: &[u8],
    ) -> Result<String, EngineError> {
        exec::upload_file(
            &self.docker,
            &self.id,
            exec::SCRIPT_DIR,
            file_name,
            contents,
        )
        .await
    }

    /// Upload into a specific directory (must exist in the container).
    pub async fn upload_file(
        &self,
        dir: &str,
        file_name: &str,
        contents: &[u8],
    ) -> Result<String, EngineError> {
        exec::upload_file(&self.docker, &self.id, dir, file_name, contents).await
    }

    /// Run a command; see [`exec::run_exec`].
    pub async fn exec(&self, req: &ExecRequest) -> Result<ExecOutput, EngineError> {
        exec::run_exec(&self.docker, &self.id, req).await
    }

    /// Run a command and fail on a non-zero or missing exit code.
    pub async fn exec_checked(&self, req: &ExecRequest) -> Result<ExecOutput, EngineError> {
        self.exec(req).await?.into_result()
    }

    /// Wait for the driver's TCP-loopback readiness probe to pass.
    pub async fn wait_ready(&self, probe: &ReadinessProbe) -> Result<ReadyReport, EngineError> {
        exec::wait_ready(&self.docker, &self.id, probe).await
    }

    /// Current writable-layer size in bytes (`SizeRw`).
    pub async fn writable_layer_size(&self) -> Result<u64, EngineError> {
        exec::writable_layer_size(&self.docker, &self.id).await
    }

    /// Fail with [`EngineError::DiskLimitExceeded`] when the writable layer exceeds `limit_bytes`.
    pub async fn check_disk(&self, limit_bytes: u64) -> Result<u64, EngineError> {
        let used = self.writable_layer_size().await?;
        if used > limit_bytes {
            Err(EngineError::DiskLimitExceeded {
                limit_bytes: Some(limit_bytes),
                used_bytes: Some(used),
                detail: format!("container writable layer is {used} bytes, limit {limit_bytes}"),
            })
        } else {
            Ok(used)
        }
    }

    /// Last lines of the container log (redacted).
    pub async fn logs_tail(&self, lines: usize) -> Result<String, EngineError> {
        exec::logs_tail(&self.docker, &self.id, lines).await
    }

    /// Force-remove the container (and anonymous volumes) now.
    pub async fn remove(mut self) -> Result<(), EngineError> {
        let result = reaper::force_remove(&self.docker, &self.id).await;
        if result.is_ok() {
            self.removed = true;
        }
        result
    }
}

impl Drop for SandboxContainer {
    fn drop(&mut self) {
        if self.removed {
            return;
        }
        let docker = self.docker.clone();
        let id = std::mem::take(&mut self.id);
        let task = async move {
            if let Err(e) = reaper::force_remove(&docker, &id).await {
                tracing::warn!(container = %id, error = %e, "drop-guard removal failed");
            }
        };
        let handle = self
            .handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok());
        match handle {
            Some(h) => {
                h.spawn(task);
            }
            None => {
                // No runtime available: remove on a short-lived helper thread.
                std::thread::spawn(move || {
                    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        rt.block_on(task);
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_pull_errors_classify_as_unavailable_offline() {
        let msg = "Get \"https://registry-1.docker.io/v2/\": dial tcp: lookup registry-1.docker.io on 192.168.65.7:53: no such host";
        let err = classify_pull_error("postgres:17-alpine@sha256:abc", msg);
        assert!(
            matches!(err, EngineError::ImageUnavailableOffline { .. }),
            "{err:?}"
        );
        let err = classify_pull_error("x", "net/http: TLS handshake timeout");
        assert_eq!(err.kind(), "image_unavailable_offline");
    }

    #[test]
    fn other_pull_errors_are_not_offline() {
        let err = classify_pull_error(
            "nope/nope:1",
            "pull access denied for nope/nope, repository does not exist",
        );
        assert_eq!(err.kind(), "other");
    }

    #[tokio::test]
    async fn unreachable_engine_classifies_without_panicking() {
        let home = tempfile::tempdir().unwrap();
        let host = if cfg!(windows) {
            "npipe:////./pipe/schemahouse_no_such_engine"
        } else {
            "unix:///nonexistent/schemahouse/docker.sock"
        };
        let env = DiscoveryEnv {
            home: Some(home.path().to_path_buf()),
            vars: [("DOCKER_HOST".to_string(), host.to_string())].into(),
        };
        let cfg = EngineConfig {
            ping_timeout: Duration::from_secs(5),
            ..EngineConfig::default()
        };
        let err = DockerRuntime::connect(&env, &cfg, Uuid::new_v4())
            .await
            .unwrap_err();
        assert!(
            matches!(err, EngineError::EngineNotRunning(_)),
            "explicit DOCKER_HOST that is absent => not running, got {err:?}"
        );
        let status = DockerRuntime::status(&env, &cfg).await;
        assert!(
            matches!(status, EngineStatus::NotRunning { .. }),
            "{status:?}"
        );
    }

    #[tokio::test]
    async fn remote_endpoint_is_refused_before_connecting() {
        let env = DiscoveryEnv {
            home: None,
            vars: [(
                "DOCKER_HOST".to_string(),
                "tcp://192.0.2.1:2375".to_string(),
            )]
            .into(),
        };
        let status = DockerRuntime::status(&env, &EngineConfig::default()).await;
        assert!(matches!(status, EngineStatus::RemoteNotAllowed { .. }));
    }
}
