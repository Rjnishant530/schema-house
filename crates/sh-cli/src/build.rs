//! `build <folder>` (R6-R12, KTD4-KTD6): the app's Run then Apply through
//! the shared `sh_pipeline::build_and_apply`, with flag-backed prefs.
//! Status refusals and an in-sync diagram return before any engine work;
//! every gate runs before Docker is contacted; nothing is written unless
//! the build succeeded. Ctrl-C (and SIGTERM) cancels, waits for the build
//! to drain, then removes this session's containers.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sh_engine::SessionOptions;
use sh_model::Dialect;
use sh_pipeline::{
    CommittedStatus, EngineFactory, EngineSettings, MaintainOptions, MaintainOutcome, Owner,
    Purpose, Refusal, StatusClass, build_and_apply, needs_docker, reap_expired_cli, sweep_session,
};
use sh_project::{BuildError, BuildMode, CancelToken, ProjectError, SessionEngine};
use sh_sources::Registry;
use uuid::Uuid;

use crate::exit::Outcome;
use crate::open::open;
use crate::prefs::{CliPrefs, VALUE_PREFIX};

/// How long after its build's timeout a CLI container counts as left over
/// (the `schemahouse.deadline` label, KTD6).
const DEADLINE_GRACE: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone)]
pub struct BuildArgs {
    pub folder: PathBuf,
    pub dialect: Option<Dialect>,
    pub accept_mssql_eula: bool,
    pub parse_only: bool,
    pub allow_remote_docker: bool,
    pub timeout: Duration,
}

pub fn run(args: BuildArgs, registry: &Registry, prefs: CliPrefs) -> Outcome {
    let committed = match open(&args.folder, registry) {
        Ok(c) => c,
        Err(refused) => return refused,
    };
    if committed.class == StatusClass::InSync {
        return in_sync();
    }
    if committed.class.is_unbuildable() {
        return crate::check::outcome(&committed);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => return Outcome::internal(format!("could not start the runtime: {e}")),
    };
    runtime.block_on(build(&committed, &args, registry, &prefs))
}

async fn build(
    committed: &CommittedStatus,
    args: &BuildArgs,
    registry: &Registry,
    prefs: &CliPrefs,
) -> Outcome {
    let options = MaintainOptions {
        dialect: args.dialect,
        mode: if args.parse_only {
            BuildMode::ParseOnly
        } else {
            BuildMode::Auto
        },
        timeout: args.timeout,
        accept_mssql_eula: args.accept_mssql_eula,
    };
    let session_id = Uuid::new_v4();
    let engines = CliEngines {
        settings: EngineSettings {
            session_id,
            allow_remote: args.allow_remote_docker,
            owner: Owner::Cli {
                deadline: deadline(args.timeout),
            },
        },
        docker_used: AtomicBool::new(false),
    };
    let doc = committed.document();
    let cancel = CancelToken::new();
    let build = build_and_apply(
        committed,
        doc.as_ref(),
        registry,
        prefs,
        &options,
        &engines,
        &cancel,
        |_| {},
    );
    tokio::pin!(build);
    let result = tokio::select! {
        out = &mut build => out,
        () = shutdown_signal() => {
            cancel.cancel();
            build.await
        }
    };
    let mut outcome = outcome_of(result);
    if engines.docker_used.load(Ordering::SeqCst)
        && let Err(e) = sweep_session(session_id, args.allow_remote_docker).await
        && outcome.exit != crate::exit::Exit::BuildFailed
    {
        outcome = outcome.detail(format!(
            "warning: could not check for leftover containers: {e}"
        ));
    }
    outcome
}

/// Unix seconds after which this run's containers are surely left over.
fn deadline(timeout: Duration) -> i64 {
    sh_engine::reaper::cli_deadline(timeout.saturating_add(DEADLINE_GRACE))
}

/// The real engines, labelled as this CLI run's. Asked only after every
/// gate passed; before the first Docker build it removes CLI containers
/// left past their deadline by hard-killed runs (KTD6).
struct CliEngines {
    settings: EngineSettings,
    docker_used: AtomicBool,
}

impl EngineFactory for CliEngines {
    type Engine = SessionEngine;

    async fn engine(
        &self,
        dialect: Dialect,
        mode: BuildMode,
        options: SessionOptions,
    ) -> SessionEngine {
        if needs_docker(dialect, mode) {
            self.docker_used.store(true, Ordering::SeqCst);
            // Failing to reach Docker here is reported by the connection
            // the build makes next.
            let _ = reap_expired_cli(self.settings.allow_remote).await;
        }
        self.settings.engine(dialect, mode, options).await
    }
}

/// Resolves on Ctrl-C, or SIGTERM on Unix. Never resolves when no handler
/// can be installed.
async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let term = async {
            match signal(SignalKind::terminate()) {
                Ok(mut s) => {
                    s.recv().await;
                }
                Err(_) => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            () = ctrl_c => {}
            () = term => {}
        }
    }
    #[cfg(not(unix))]
    ctrl_c.await;
}

fn in_sync() -> Outcome {
    Outcome::success("in sync: nothing to build; no file written")
}

/// Maps the shared build-and-apply's outcome to KTD12.
fn outcome_of(result: MaintainOutcome) -> Outcome {
    match result {
        MaintainOutcome::NothingToDo => in_sync(),
        MaintainOutcome::Written { purpose, files, .. } => {
            let what = match purpose {
                Purpose::First => "first build",
                Purpose::Update => "updated",
            };
            Outcome::success(format!(
                "built: {what}, wrote {} file{}",
                files.len(),
                if files.len() == 1 { "" } else { "s" }
            ))
            .details(
                files
                    .iter()
                    .map(|f| crate::output::value(&f.display().to_string()).into_owned()),
            )
        }
        MaintainOutcome::KeptExecuted => Outcome::success(
            "kept the executed snapshot: a parse-only result never replaces it; no file written",
        ),
        MaintainOutcome::Refused(r) => refused(&r),
        MaintainOutcome::Failed(e) => failed(&e),
        MaintainOutcome::NotSaved(e) => {
            Outcome::internal(format!("the build succeeded but saving failed: {e}"))
        }
    }
}

fn refused(r: &Refusal) -> Outcome {
    let hint = match r {
        Refusal::Gate(ProjectError::NeedsImageTrust { image, .. }) => {
            Some(format!("pass --allow-image {image} to run this image"))
        }
        Refusal::EulaNotAccepted => {
            Some("pass --accept-mssql-eula to accept the SQL Server EULA".into())
        }
        Refusal::AmbiguousDialect { .. } => Some("pass --dialect with one of them".into()),
        Refusal::Status(_)
        | Refusal::ReadOnly(_)
        | Refusal::DialectMismatch { .. }
        | Refusal::Gate(_) => None,
    };
    Outcome::input_error(r).details(hint)
}

fn failed(e: &BuildError) -> Outcome {
    match e {
        BuildError::NeedsValues { names } => Outcome::input_error(e).details(
            names
                .iter()
                .map(|n| format!("set the environment variable {VALUE_PREFIX}{n}")),
        ),
        BuildError::NeedsImageTrust { image, .. } => {
            Outcome::input_error(e).detail(format!("pass --allow-image {image} to run this image"))
        }
        BuildError::EulaNotAccepted { .. } => {
            Outcome::input_error(e).detail("pass --accept-mssql-eula to accept the SQL Server EULA")
        }
        BuildError::Adapter(_) => Outcome::input_error(e),
        _ => Outcome::build_failed(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::Exit;

    #[test]
    fn build_errors_map_to_ktd12() {
        let cases = [
            (BuildError::Cancelled, Exit::BuildFailed),
            (
                BuildError::NeedsValues {
                    names: vec!["x".into()],
                },
                Exit::InputError,
            ),
            (
                BuildError::EulaNotAccepted {
                    product: "Microsoft SQL Server".into(),
                },
                Exit::InputError,
            ),
            (
                BuildError::UnitFailed {
                    unit_id: "1".into(),
                    file: None,
                    db_message: "boom".into(),
                },
                Exit::BuildFailed,
            ),
        ];
        for (e, exit) in cases {
            assert_eq!(outcome_of(MaintainOutcome::Failed(e)).exit, exit);
        }
        assert_eq!(
            outcome_of(MaintainOutcome::Refused(Refusal::EulaNotAccepted)).exit,
            Exit::InputError
        );
        assert_eq!(outcome_of(MaintainOutcome::NothingToDo).exit, Exit::Success);
        assert_eq!(
            outcome_of(MaintainOutcome::KeptExecuted).exit,
            Exit::Success
        );
    }
}
