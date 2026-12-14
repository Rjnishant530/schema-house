//! Startup reaper: removes SchemaHouse containers left behind by earlier
//! sessions (crash, kill, power loss). Containers are recognized by the label
//! `schemahouse=1`; those whose `schemahouse.session` differs from the current
//! session id are orphans (R10, KTD4).
//!
//! `schemahouse-cli` containers also carry `schemahouse.owner=cli` and
//! `schemahouse.deadline` (unix seconds after which the CLI run that made
//! them is surely over). The app spares a CLI container until its deadline,
//! so opening the app during a terminal `build` does not remove that
//! build's database; the CLI's startup cleanup removes only CLI containers
//! past their deadline and never the app's ([`select_expired_cli`]).

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bollard::Docker;
use bollard::models::ContainerSummary;
use bollard::query_parameters::{ListContainersOptionsBuilder, RemoveContainerOptionsBuilder};
use uuid::Uuid;

use crate::error::EngineError;
use crate::sandbox::{
    LABEL_APP, LABEL_APP_VALUE, LABEL_DEADLINE, LABEL_OWNER, LABEL_OWNER_CLI, LABEL_SESSION,
};

/// Result of a reaper run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReapReport {
    /// Container ids removed.
    pub removed: Vec<String>,
    /// (container id, redacted error) for removals that failed.
    pub failed: Vec<(String, String)>,
}

/// Whether container labels carry `schemahouse=1`.
pub fn has_app_label(labels: Option<&HashMap<String, String>>) -> bool {
    labels
        .and_then(|l| l.get(LABEL_APP))
        .is_some_and(|v| v == LABEL_APP_VALUE)
}

/// The value of label `key` on `c`.
fn label<'a>(c: &'a ContainerSummary, key: &str) -> Option<&'a String> {
    c.labels.as_ref().and_then(|l| l.get(key))
}

fn is_schemahouse(c: &ContainerSummary) -> bool {
    has_app_label(c.labels.as_ref())
}

fn is_cli_owned(c: &ContainerSummary) -> bool {
    label(c, LABEL_OWNER).is_some_and(|v| v == LABEL_OWNER_CLI)
}

/// A CLI container whose deadline has passed at `now_unix`. A missing or
/// malformed deadline counts as passed.
fn cli_expired(c: &ContainerSummary, now_unix: i64) -> bool {
    label(c, LABEL_DEADLINE)
        .and_then(|d| d.parse::<i64>().ok())
        .is_none_or(|deadline| now_unix >= deadline)
}

/// Pick orphan container ids: labeled `schemahouse=1`, session label missing
/// or different from `current`, and created at least `min_age` before `now_unix`.
/// A CLI container is an orphan only once its deadline has passed.
///
/// `min_age` protects a concurrently running second app instance's fresh
/// containers; pass `Duration::ZERO` to reap every foreign session.
pub fn select_orphans(
    containers: &[ContainerSummary],
    current: Uuid,
    min_age: Duration,
    now_unix: i64,
) -> Vec<String> {
    let current = current.to_string();
    let min_age = i64::try_from(min_age.as_secs()).unwrap_or(i64::MAX);
    containers
        .iter()
        .filter(|c| {
            let session = label(c, LABEL_SESSION);
            let foreign = session != Some(&current);
            let old_enough = c
                .created
                .is_none_or(|created| now_unix.saturating_sub(created) >= min_age);
            let spared = is_cli_owned(c) && !cli_expired(c, now_unix);
            is_schemahouse(c) && foreign && old_enough && !spared
        })
        .filter_map(|c| c.id.clone())
        .collect()
}

/// The CLI's startup cleanup: ids of SchemaHouse containers owned by the
/// CLI whose deadline has passed at `now_unix`. App containers are never
/// selected (a running app instance may own them).
pub fn select_expired_cli(containers: &[ContainerSummary], now_unix: i64) -> Vec<String> {
    containers
        .iter()
        .filter(|c| is_schemahouse(c) && is_cli_owned(c) && cli_expired(c, now_unix))
        .filter_map(|c| c.id.clone())
        .collect()
}

/// Time since the unix epoch; zero when the clock is before it.
fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn now_unix() -> i64 {
    since_epoch().as_secs() as i64
}

/// The `schemahouse.deadline` for a CLI container: unix seconds `after`
/// from now, on the clock the reaper compares deadlines with.
pub fn cli_deadline(after: Duration) -> i64 {
    i64::try_from(since_epoch().saturating_add(after).as_secs()).unwrap_or(i64::MAX)
}

/// List every container (any state) labeled `schemahouse=1`.
pub async fn list_schemahouse_containers(
    docker: &Docker,
) -> Result<Vec<ContainerSummary>, EngineError> {
    let filters = HashMap::from([(
        "label".to_string(),
        vec![format!("{LABEL_APP}={LABEL_APP_VALUE}")],
    )]);
    docker
        .list_containers(Some(
            ListContainersOptionsBuilder::new()
                .all(true)
                .filters(&filters)
                .build(),
        ))
        .await
        .map_err(|e| EngineError::other(format!("listing containers failed: {e}")))
}

/// Force-remove a container and its anonymous volumes. "Not found" counts as removed.
pub async fn force_remove(docker: &Docker, container_id: &str) -> Result<(), EngineError> {
    let options = RemoveContainerOptionsBuilder::new()
        .force(true)
        .v(true)
        .build();
    match docker.remove_container(container_id, Some(options)).await {
        Ok(()) => Ok(()),
        Err(bollard::errors::Error::DockerResponseServerError {
            status_code: 404, ..
        }) => Ok(()),
        // Already being removed by someone else (e.g. the drop guard).
        Err(bollard::errors::Error::DockerResponseServerError {
            status_code: 409,
            message,
        }) if message.contains("already in progress") => Ok(()),
        Err(e) => Err(EngineError::other(format!(
            "removing container {container_id} failed: {e}"
        ))),
    }
}

/// Remove orphaned SchemaHouse containers from other sessions.
pub async fn reap_orphans(
    docker: &Docker,
    current: Uuid,
    min_age: Duration,
) -> Result<ReapReport, EngineError> {
    let containers = list_schemahouse_containers(docker).await?;
    let report = remove_all(
        docker,
        select_orphans(&containers, current, min_age, now_unix()),
    )
    .await;
    if !report.removed.is_empty() {
        tracing::info!(
            count = report.removed.len(),
            "removed orphaned SchemaHouse containers"
        );
    }
    Ok(report)
}

/// Remove CLI containers past their deadline ([`select_expired_cli`]).
pub async fn reap_expired_cli(docker: &Docker) -> Result<ReapReport, EngineError> {
    let containers = list_schemahouse_containers(docker).await?;
    Ok(remove_all(docker, select_expired_cli(&containers, now_unix())).await)
}

async fn remove_all(docker: &Docker, ids: Vec<String>) -> ReapReport {
    let mut report = ReapReport::default();
    for id in ids {
        match force_remove(docker, &id).await {
            Ok(()) => report.removed.push(id),
            Err(e) => report.failed.push((id, e.to_string())),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_huge_cli_deadline_saturates() {
        assert_eq!(cli_deadline(Duration::MAX), i64::MAX);
        let soon = cli_deadline(Duration::from_secs(60));
        assert!(soon > now_unix() && soon <= now_unix() + 61);
    }

    fn summary(id: &str, labels: &[(&str, &str)], created: Option<i64>) -> ContainerSummary {
        ContainerSummary {
            id: Some(id.to_string()),
            labels: Some(
                labels
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            ),
            created,
            ..Default::default()
        }
    }

    #[test]
    fn selects_foreign_sessions_only() {
        let current = Uuid::new_v4();
        let other = Uuid::new_v4().to_string();
        let cur = current.to_string();
        let list = vec![
            summary(
                "mine",
                &[("schemahouse", "1"), ("schemahouse.session", &cur)],
                Some(0),
            ),
            summary(
                "stale",
                &[("schemahouse", "1"), ("schemahouse.session", &other)],
                Some(0),
            ),
            summary("nosession", &[("schemahouse", "1")], Some(0)),
            summary("unrelated", &[("app", "x")], Some(0)),
            summary(
                "wrongvalue",
                &[("schemahouse", "0"), ("schemahouse.session", &other)],
                Some(0),
            ),
        ];
        let got = select_orphans(&list, current, Duration::ZERO, 1000);
        assert_eq!(got, vec!["stale".to_string(), "nosession".to_string()]);
    }

    #[test]
    fn min_age_spares_fresh_foreign_containers() {
        let current = Uuid::new_v4();
        let other = Uuid::new_v4().to_string();
        let list = vec![
            summary(
                "fresh",
                &[("schemahouse", "1"), ("schemahouse.session", &other)],
                Some(990),
            ),
            summary(
                "old",
                &[("schemahouse", "1"), ("schemahouse.session", &other)],
                Some(100),
            ),
        ];
        let got = select_orphans(&list, current, Duration::from_secs(60), 1000);
        assert_eq!(got, vec!["old".to_string()]);
    }

    fn cli(id: &str, session: &str, deadline: Option<&str>) -> ContainerSummary {
        let mut labels = vec![
            ("schemahouse", "1"),
            ("schemahouse.session", session),
            ("schemahouse.owner", "cli"),
        ];
        if let Some(d) = deadline {
            labels.push(("schemahouse.deadline", d));
        }
        summary(id, &labels, Some(0))
    }

    #[test]
    fn the_app_reaper_spares_a_cli_container_until_its_deadline() {
        let current = Uuid::new_v4();
        let other = Uuid::new_v4().to_string();
        let list = vec![
            cli("live", &other, Some("2000")),
            cli("expired", &other, Some("999")),
            cli("no-deadline", &other, None),
            cli("bad-deadline", &other, Some("soon")),
        ];
        let got = select_orphans(&list, current, Duration::ZERO, 1000);
        assert_eq!(got, ["expired", "no-deadline", "bad-deadline"]);
        // After the deadline the live one goes too.
        let got = select_orphans(&list, current, Duration::ZERO, 2000);
        assert_eq!(got, ["live", "expired", "no-deadline", "bad-deadline"]);
    }

    #[test]
    fn the_cli_cleanup_removes_only_expired_cli_containers() {
        let other = Uuid::new_v4().to_string();
        let list = vec![
            cli("live", &other, Some("2000")),
            cli("expired", &other, Some("999")),
            summary(
                "app",
                &[("schemahouse", "1"), ("schemahouse.session", &other)],
                Some(0),
            ),
            summary(
                "app-owned",
                &[
                    ("schemahouse", "1"),
                    ("schemahouse.session", &other),
                    ("schemahouse.owner", "app"),
                    ("schemahouse.deadline", "1"),
                ],
                Some(0),
            ),
            summary(
                "unrelated",
                &[("schemahouse.owner", "cli"), ("schemahouse.deadline", "1")],
                Some(0),
            ),
        ];
        assert_eq!(select_expired_cli(&list, 1000), ["expired"]);
        assert_eq!(select_expired_cli(&list, 2000), ["live", "expired"]);
    }
}
