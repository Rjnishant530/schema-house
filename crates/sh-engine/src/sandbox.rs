//! The only place container configurations are built (KTD4 isolation list).
//!
//! Every container SchemaHouse creates comes from [`build_container_config`]:
//! no network, no bind mounts or volumes, no published ports, not privileged,
//! `no-new-privileges`, all capabilities dropped except a small allowlist,
//! memory/CPU/PID limits, an optional size-capped tmpfs data directory and the
//! SchemaHouse labels. `StorageOpt` is never set (overlay2 on ext4 rejects it).

use std::collections::HashMap;

use bollard::models::{ContainerCreateBody, HostConfig, HostConfigLogConfig};
use uuid::Uuid;

use crate::error::EngineError;
use crate::images::{DefaultImage, DiskStrategy, ImageRef};

/// Label present on every SchemaHouse container.
pub const LABEL_APP: &str = "schemahouse";
/// Value of [`LABEL_APP`].
pub const LABEL_APP_VALUE: &str = "1";
/// Label carrying the app session id that created the container.
pub const LABEL_SESSION: &str = "schemahouse.session";
/// Label naming the program that created the container; only
/// `schemahouse-cli` sets it ([`LABEL_OWNER_CLI`]).
pub const LABEL_OWNER: &str = "schemahouse.owner";
/// Value of [`LABEL_OWNER`] on `schemahouse-cli` containers.
pub const LABEL_OWNER_CLI: &str = "cli";
/// Label with the unix time (seconds) after which a CLI container is left
/// over (start + build timeout + grace; KTD6 of the viewer/CLI plan).
pub const LABEL_DEADLINE: &str = "schemahouse.deadline";

/// Capabilities a sandbox may keep. Database entrypoints need these to chown
/// their data directory and drop to the database user (verified empirically
/// with the PostgreSQL image). Anything else is rejected.
pub const ALLOWED_CAPABILITIES: &[&str] = &[
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "SETGID",
    "SETUID",
    "KILL",
];

/// Default capability set kept for database images.
pub const DEFAULT_CAPABILITIES: &[&str] = &["CHOWN", "DAC_OVERRIDE", "FOWNER", "SETGID", "SETUID"];

const MIB: u64 = 1024 * 1024;

/// Resource limits for one sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceLimits {
    /// Hard memory limit including tmpfs pages; swap is disabled (swap = memory).
    pub memory_bytes: u64,
    /// CPU limit in billionths of a CPU (1_000_000_000 = one CPU).
    pub nano_cpus: u64,
    /// Maximum number of processes/threads.
    pub pids: u64,
    /// `/dev/shm` size.
    pub shm_bytes: u64,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        ResourceLimits {
            memory_bytes: 1024 * MIB,
            nano_cpus: 2_000_000_000,
            pids: 512,
            shm_bytes: 128 * MIB,
        }
    }
}

/// A size-capped tmpfs mount for a data directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmpfsMount {
    pub path: String,
    pub size_bytes: u64,
}

/// Description of a sandbox container. Build one with [`SandboxSpec::new`] or
/// [`SandboxSpec::for_default_image`] and adjust the public fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxSpec {
    pub image: ImageRef,
    pub session_id: Uuid,
    /// `KEY=value` pairs (e.g. a generated throwaway superuser password).
    pub env: Vec<(String, String)>,
    /// Override of the image's CMD (entrypoint is kept).
    pub cmd: Option<Vec<String>>,
    pub limits: ResourceLimits,
    /// Size-capped tmpfs data directory, for images that initialize at start.
    pub data_tmpfs: Option<TmpfsMount>,
    /// Extra small tmpfs mounts (e.g. `/tmp` for script uploads), each capped.
    pub extra_tmpfs: Vec<TmpfsMount>,
    /// Capabilities kept after `CapDrop: ALL`; must be in [`ALLOWED_CAPABILITIES`].
    pub capabilities: Vec<String>,
    /// Extra labels (cannot override the SchemaHouse labels).
    pub labels: Vec<(String, String)>,
    /// Container `User` (None = image default).
    pub user: Option<String>,
    /// Container name; None lets Docker choose.
    pub name: Option<String>,
    /// `Some(unix seconds)` marks a `schemahouse-cli` container with
    /// [`LABEL_OWNER`] and [`LABEL_DEADLINE`]; `None` for the app.
    pub cli_deadline: Option<i64>,
}

impl SandboxSpec {
    pub fn new(image: ImageRef, session_id: Uuid) -> Self {
        SandboxSpec {
            image,
            session_id,
            env: Vec::new(),
            cmd: None,
            limits: ResourceLimits::default(),
            data_tmpfs: None,
            extra_tmpfs: Vec::new(),
            capabilities: DEFAULT_CAPABILITIES.iter().map(|s| s.to_string()).collect(),
            labels: Vec::new(),
            user: None,
            name: None,
            cli_deadline: None,
        }
    }

    /// Spec for a dialect's default image, with its data directory as tmpfs
    /// when the dialect initializes at start. `data_cap_bytes` sizes that tmpfs.
    pub fn for_default_image(
        default: &DefaultImage,
        session_id: Uuid,
        data_cap_bytes: u64,
    ) -> Self {
        let mut spec = SandboxSpec::new(default.image_ref(), session_id);
        if let DiskStrategy::TmpfsDataDir { path } = default.disk {
            spec.data_tmpfs = Some(TmpfsMount {
                path: path.to_string(),
                size_bytes: data_cap_bytes,
            });
        }
        spec
    }
}

fn tmpfs_options(m: &TmpfsMount, exec: bool) -> String {
    // Docker accepts size in bytes; nosuid/nodev always, noexec for data dirs.
    let mut opts = format!("rw,nosuid,nodev,size={}", m.size_bytes);
    if !exec {
        opts.push_str(",noexec");
    }
    opts
}

fn to_i64(v: u64, what: &str) -> Result<i64, EngineError> {
    i64::try_from(v).map_err(|_| EngineError::other(format!("{what} is too large")))
}

/// Build the container configuration for a sandbox. The ONLY constructor of
/// container configs in SchemaHouse.
pub fn build_container_config(spec: &SandboxSpec) -> Result<ContainerCreateBody, EngineError> {
    let limits = spec.limits;
    if limits.memory_bytes < 64 * MIB {
        return Err(EngineError::other("memory limit must be at least 64 MiB"));
    }
    if limits.nano_cpus == 0 || limits.pids == 0 {
        return Err(EngineError::other("CPU and PID limits must be non-zero"));
    }

    let mut tmpfs = HashMap::new();
    let mut tmpfs_total = 0u64;
    if let Some(m) = &spec.data_tmpfs {
        validate_mount(m)?;
        tmpfs_total += m.size_bytes;
        tmpfs.insert(m.path.clone(), tmpfs_options(m, false));
    }
    for m in &spec.extra_tmpfs {
        validate_mount(m)?;
        if tmpfs.contains_key(&m.path) {
            return Err(EngineError::other(format!(
                "duplicate tmpfs path {}",
                m.path
            )));
        }
        tmpfs_total += m.size_bytes;
        tmpfs.insert(m.path.clone(), tmpfs_options(m, false));
    }
    // tmpfs pages are charged to the container's memory cgroup; leave room
    // for the database itself.
    if tmpfs_total + 64 * MIB > limits.memory_bytes {
        return Err(EngineError::other(
            "tmpfs sizes must leave at least 64 MiB of the memory limit for the database",
        ));
    }

    let mut cap_add = Vec::new();
    for cap in &spec.capabilities {
        let c = cap.trim().to_ascii_uppercase();
        let c = c.strip_prefix("CAP_").unwrap_or(&c).to_string();
        if !ALLOWED_CAPABILITIES.contains(&c.as_str()) {
            return Err(EngineError::other(format!(
                "capability {cap} is not allowed in a sandbox"
            )));
        }
        if !cap_add.contains(&c) {
            cap_add.push(c);
        }
    }

    let mut labels: HashMap<String, String> = HashMap::new();
    for (k, v) in &spec.labels {
        if k == LABEL_APP || k.starts_with("schemahouse.") {
            return Err(EngineError::other(format!("label {k} is reserved")));
        }
        labels.insert(k.clone(), v.clone());
    }
    labels.insert(LABEL_APP.to_string(), LABEL_APP_VALUE.to_string());
    labels.insert(LABEL_SESSION.to_string(), spec.session_id.to_string());
    if let Some(deadline) = spec.cli_deadline {
        labels.insert(LABEL_OWNER.to_string(), LABEL_OWNER_CLI.to_string());
        labels.insert(LABEL_DEADLINE.to_string(), deadline.to_string());
    }

    let mut env = Vec::with_capacity(spec.env.len());
    for (k, v) in &spec.env {
        if k.is_empty() || k.contains('=') || k.chars().any(char::is_whitespace) {
            return Err(EngineError::other(format!("invalid environment key {k:?}")));
        }
        env.push(format!("{k}={v}"));
    }

    let memory = to_i64(limits.memory_bytes, "memory limit")?;
    let host_config = HostConfig {
        network_mode: Some("none".to_string()),
        privileged: Some(false),
        publish_all_ports: Some(false),
        port_bindings: None,
        binds: None,
        mounts: None,
        volumes_from: None,
        cap_drop: Some(vec!["ALL".to_string()]),
        cap_add: Some(cap_add),
        security_opt: Some(vec!["no-new-privileges:true".to_string()]),
        memory: Some(memory),
        memory_swap: Some(memory),
        nano_cpus: Some(to_i64(limits.nano_cpus, "CPU limit")?),
        pids_limit: Some(to_i64(limits.pids, "PID limit")?),
        shm_size: Some(to_i64(limits.shm_bytes, "shm size")?),
        tmpfs: (!tmpfs.is_empty()).then_some(tmpfs),
        ipc_mode: Some("private".to_string()),
        auto_remove: Some(false),
        readonly_rootfs: Some(false),
        storage_opt: None,
        log_config: Some(HostConfigLogConfig {
            typ: Some("json-file".to_string()),
            config: Some(HashMap::from([
                ("max-size".to_string(), "5m".to_string()),
                ("max-file".to_string(), "1".to_string()),
            ])),
        }),
        ..Default::default()
    };

    Ok(ContainerCreateBody {
        image: Some(spec.image.to_string()),
        env: Some(env),
        cmd: spec.cmd.clone(),
        user: spec.user.clone(),
        labels: Some(labels),
        network_disabled: Some(true),
        exposed_ports: None,
        volumes: None,
        attach_stdin: Some(false),
        attach_stdout: Some(false),
        attach_stderr: Some(false),
        open_stdin: Some(false),
        tty: Some(false),
        host_config: Some(host_config),
        ..Default::default()
    })
}

fn validate_mount(m: &TmpfsMount) -> Result<(), EngineError> {
    if !m.path.starts_with('/') || m.path.contains(',') || m.path.contains(':') {
        return Err(EngineError::other(format!("invalid tmpfs path {}", m.path)));
    }
    if m.size_bytes == 0 {
        return Err(EngineError::other("tmpfs size cap must be non-zero"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::{ServerDialect, default_image};

    fn pg_spec() -> SandboxSpec {
        let mut spec = SandboxSpec::for_default_image(
            default_image(ServerDialect::Postgres),
            Uuid::nil(),
            256 * MIB,
        );
        spec.env
            .push(("POSTGRES_PASSWORD".into(), "throwaway".into()));
        spec
    }

    #[test]
    fn config_is_isolated() {
        let cfg = build_container_config(&pg_spec()).unwrap();
        let hc = cfg.host_config.as_ref().unwrap();
        assert_eq!(hc.network_mode.as_deref(), Some("none"));
        assert_eq!(cfg.network_disabled, Some(true));
        assert_eq!(hc.privileged, Some(false));
        assert_eq!(hc.publish_all_ports, Some(false));
        assert!(hc.port_bindings.is_none());
        assert!(cfg.exposed_ports.is_none());
        assert!(hc.binds.is_none());
        assert!(hc.mounts.is_none());
        assert!(hc.volumes_from.is_none());
        assert!(cfg.volumes.is_none());
        assert!(hc.storage_opt.is_none(), "StorageOpt must never be set");
        assert_eq!(
            hc.security_opt.as_deref(),
            Some(&["no-new-privileges:true".to_string()][..])
        );
        assert_eq!(hc.cap_drop.as_deref(), Some(&["ALL".to_string()][..]));
        let caps = hc.cap_add.as_ref().unwrap();
        assert!(
            caps.iter()
                .all(|c| ALLOWED_CAPABILITIES.contains(&c.as_str()))
        );
        assert!(!caps.iter().any(|c| c == "SYS_ADMIN" || c == "NET_RAW"));
        assert_eq!(cfg.tty, Some(false));
        assert_eq!(hc.auto_remove, Some(false));
    }

    #[test]
    fn config_has_limits_and_tmpfs_cap() {
        let cfg = build_container_config(&pg_spec()).unwrap();
        let hc = cfg.host_config.unwrap();
        let mem = ResourceLimits::default().memory_bytes as i64;
        assert_eq!(hc.memory, Some(mem));
        assert_eq!(hc.memory_swap, Some(mem));
        assert_eq!(hc.nano_cpus, Some(2_000_000_000));
        assert_eq!(hc.pids_limit, Some(512));
        let tmpfs = hc.tmpfs.unwrap();
        let opts = tmpfs
            .get("/var/lib/postgresql/data")
            .expect("data dir tmpfs");
        assert!(opts.contains(&format!("size={}", 256 * MIB)), "{opts}");
        assert!(opts.contains("noexec") && opts.contains("nosuid"));
    }

    #[test]
    fn config_has_labels_and_pinned_image() {
        let session = Uuid::new_v4();
        let mut spec = pg_spec();
        spec.session_id = session;
        spec.labels.push(("purpose".into(), "test".into()));
        let cfg = build_container_config(&spec).unwrap();
        let labels = cfg.labels.unwrap();
        assert_eq!(labels.get(LABEL_APP).map(String::as_str), Some("1"));
        assert_eq!(labels.get(LABEL_SESSION), Some(&session.to_string()));
        assert_eq!(labels.get("purpose").map(String::as_str), Some("test"));
        assert_eq!(
            labels.get(LABEL_OWNER),
            None,
            "app containers name no owner"
        );
        assert!(cfg.image.unwrap().contains("@sha256:"));
        assert_eq!(
            cfg.env.unwrap(),
            vec!["POSTGRES_PASSWORD=throwaway".to_string()]
        );
    }

    #[test]
    fn cli_containers_carry_their_owner_and_deadline() {
        let mut spec = pg_spec();
        spec.cli_deadline = Some(1_700_000_000);
        let labels = build_container_config(&spec).unwrap().labels.unwrap();
        assert_eq!(labels.get(LABEL_OWNER).map(String::as_str), Some("cli"));
        assert_eq!(
            labels.get(LABEL_DEADLINE).map(String::as_str),
            Some("1700000000")
        );
        // Repo-supplied labels can't fake them.
        let mut spoof = pg_spec();
        spoof
            .labels
            .push((LABEL_DEADLINE.into(), "99999999999".into()));
        assert!(build_container_config(&spoof).is_err());
    }

    #[test]
    fn prebuilt_images_get_no_data_tmpfs() {
        let spec = SandboxSpec::for_default_image(
            default_image(ServerDialect::SqlServer),
            Uuid::nil(),
            256 * MIB,
        );
        assert!(spec.data_tmpfs.is_none());
        let mut spec = spec;
        spec.limits.memory_bytes = 2048 * MIB;
        let cfg = build_container_config(&spec).unwrap();
        assert!(cfg.host_config.unwrap().tmpfs.is_none());
    }

    #[test]
    fn rejects_dangerous_or_inconsistent_specs() {
        let mut s = pg_spec();
        s.capabilities.push("SYS_ADMIN".into());
        assert!(build_container_config(&s).is_err());

        let mut s = pg_spec();
        s.labels.push((LABEL_SESSION.into(), "spoof".into()));
        assert!(build_container_config(&s).is_err());

        let mut s = pg_spec();
        s.data_tmpfs.as_mut().unwrap().size_bytes = 4096 * MIB;
        assert!(
            build_container_config(&s).is_err(),
            "tmpfs larger than memory"
        );

        let mut s = pg_spec();
        s.data_tmpfs.as_mut().unwrap().path = "/data:rw".into();
        assert!(build_container_config(&s).is_err());

        let mut s = pg_spec();
        s.env.push(("A=B".into(), "x".into()));
        assert!(build_container_config(&s).is_err());

        let mut s = pg_spec();
        s.limits.pids = 0;
        assert!(build_container_config(&s).is_err());
    }

    #[test]
    fn capability_names_are_normalized() {
        let mut s = pg_spec();
        s.capabilities = vec!["cap_chown".into(), "CHOWN".into(), "setuid".into()];
        let cfg = build_container_config(&s).unwrap();
        assert_eq!(
            cfg.host_config.unwrap().cap_add.unwrap(),
            vec!["CHOWN".to_string(), "SETUID".to_string()]
        );
    }
}
