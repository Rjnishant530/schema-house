//! U12 (KTD5): the Ask AI panel reducer, without a UI, threads or CLIs.

use std::cell::RefCell;

use schemahouse::app::actions::UiAction;
use schemahouse::app::ai_panel::state::{
    ALREADY_RUNNING, AiEnv, AiPanel, AiPayload, AiTask, AreaSummary, ArrangeSummary, DdlView,
    Effect, Intent, NO_DIALECT, NOTHING_SENT, PanelEvent, Phase, RunRequest, check_instructions,
    convert_targets,
};
use sh_ai::{
    AiFeature, AiMenuState, ArrangementPayload, DdlExportPayload, DdlExportResult,
    ExtraInstructions, ProviderId, flag_non_schema_statements,
};
use sh_model::{Column, Dialect, QualifiedName, SchemaModel, Table};

const EXTRA_FIELD: &str = "your extra instructions (free text, up to 1000 characters)";

/// A scripted app: providers, the open project, recorded consents.
struct Env {
    menu: Option<AiMenuState>,
    key: Option<String>,
    dialect: Option<Dialect>,
    consents: RefCell<Vec<(ProviderId, String, AiFeature)>>,
}

impl Env {
    fn new() -> Self {
        Env {
            menu: Some(AiMenuState {
                active: Some(ProviderId::Claude),
                enabled: true,
                explanation: None,
            }),
            key: Some("/projects/a".into()),
            dialect: Some(Dialect::PostgreSql),
            consents: RefCell::new(Vec::new()),
        }
    }

    fn consented(self, feature: AiFeature) -> Self {
        let key = self.key.clone().unwrap();
        self.consents
            .borrow_mut()
            .push((ProviderId::Claude, key, feature));
        self
    }

    /// Performs the consent effects like the app does.
    fn record(&self, fx: &[Effect]) {
        for e in fx {
            if let Effect::GrantConsent {
                provider,
                project_key,
                feature,
            } = e
            {
                self.consents
                    .borrow_mut()
                    .push((*provider, project_key.clone(), *feature));
            }
        }
    }
}

fn schema() -> SchemaModel {
    let mut s = SchemaModel::new();
    for name in ["customers", "orders"] {
        let mut t = Table::new(QualifiedName::new("public", name));
        t.columns.push(Column::new("id", "integer"));
        s.insert_table(t);
    }
    s
}

impl AiEnv for Env {
    fn menu(&self) -> Option<AiMenuState> {
        self.menu.clone()
    }

    fn project_key(&self) -> Option<String> {
        self.key.clone()
    }

    fn project_dialect(&self) -> Option<Dialect> {
        self.dialect
    }

    fn has_consent(&self, provider: ProviderId, project_key: &str, feature: AiFeature) -> bool {
        self.consents
            .borrow()
            .iter()
            .any(|(p, k, f)| *p == provider && k == project_key && *f == feature)
    }

    fn payload(&self, task: AiTask, extra: Option<ExtraInstructions>) -> Result<AiPayload, String> {
        Ok(match task {
            AiTask::Arrange => AiPayload::Arrange(
                ArrangementPayload::from_schema(&schema(), |_| true).with_extra_instructions(extra),
            ),
            AiTask::Ddl { target } => AiPayload::Ddl(
                DdlExportPayload::new(self.dialect, target, "CREATE TABLE customers (id int);")
                    .with_extra_instructions(extra),
            ),
        })
    }
}

fn start(fx: &[Effect]) -> &RunRequest {
    let starts: Vec<&RunRequest> = fx
        .iter()
        .filter_map(|e| match e {
            Effect::Start(r) => Some(&**r),
            _ => None,
        })
        .collect();
    assert_eq!(starts.len(), 1, "exactly one run starts: {fx:?}");
    starts[0]
}

fn has_start(fx: &[Effect]) -> bool {
    fx.iter().any(|e| matches!(e, Effect::Start(_)))
}

fn dispatches(fx: &[Effect], action: &UiAction) -> bool {
    fx.iter()
        .any(|e| matches!(e, Effect::Dispatch(a) if a == action))
}

fn summary() -> ArrangeSummary {
    ArrangeSummary {
        provider: ProviderId::Claude,
        areas: vec![AreaSummary {
            name: "Sales".into(),
            tables: vec!["customers".into(), "orders".into()],
        }],
    }
}

fn arranged(id: u64) -> PanelEvent {
    PanelEvent::Arranged {
        id,
        result: Ok(summary()),
    }
}

fn converted(id: u64, target: Dialect, ddl: &str) -> PanelEvent {
    PanelEvent::Converted {
        id,
        result: Ok(DdlView::new(
            ProviderId::Claude,
            target,
            DdlExportResult {
                ddl: ddl.into(),
                flagged: flag_non_schema_statements(ddl, target),
            },
        )),
    }
}

/// Idle → Start(Arrange) → NeedsConsent → Allow → Running → Preview.
fn to_preview(p: &mut AiPanel, env: &Env) -> RunRequest {
    let fx = p.reduce(Intent::Start(AiTask::Arrange), env);
    assert!(fx.is_empty(), "nothing starts before consent: {fx:?}");
    assert!(p.consent().is_some());
    let fx = p.reduce(Intent::Allow, env);
    env.record(&fx);
    let run = start(&fx).clone();
    assert!(p.is_running());
    let fx = p.on_event(arranged(run.id), env);
    assert!(matches!(fx.as_slice(), [Effect::ShowPreview]), "{fx:?}");
    assert!(p.preview().is_some());
    run
}

#[test]
fn arrange_asks_consent_then_runs_previews_and_applies_once() {
    let env = Env::new();
    let mut p = AiPanel::default();
    assert!(matches!(p.phase, Phase::Idle));

    let fx = p.reduce(Intent::Start(AiTask::Arrange), &env);
    assert!(fx.is_empty());
    let pending = p.consent().expect("consent card");
    assert_eq!(pending.task, AiTask::Arrange);
    assert_eq!(pending.project_key, "/projects/a");
    let previewed = pending.request.preview.clone();

    let fx = p.reduce(Intent::Allow, &env);
    assert!(fx.iter().any(|e| matches!(
        e,
        Effect::GrantConsent { provider: ProviderId::Claude, project_key, feature: AiFeature::Arrange }
            if project_key == "/projects/a"
    )));
    let run = start(&fx);
    assert_eq!(run.task, AiTask::Arrange);
    assert_eq!(
        run.payload.prompt(),
        previewed,
        "the consent preview is exactly what is sent"
    );
    let id = run.id;
    assert!(matches!(&p.phase, Phase::Running(r) if r.id == id));

    let fx = p.on_event(arranged(id), &env);
    assert!(matches!(fx.as_slice(), [Effect::ShowPreview]));
    assert_eq!(
        p.preview().unwrap().title(),
        "AI arrangement by Claude Code (1 area)"
    );

    // Apply is the one ApplyArrangement (one undo step in the app).
    let fx = p.reduce(Intent::Apply, &env);
    assert_eq!(fx.len(), 1);
    assert!(dispatches(&fx, &UiAction::ApplyArrangement));
    assert!(matches!(p.phase, Phase::Idle));
}

#[test]
fn discard_clears_the_preview_and_the_status() {
    let env = Env::new();
    let mut p = AiPanel::default();
    to_preview(&mut p, &env);
    p.status = Some("old note".into());
    let fx = p.reduce(Intent::Discard, &env);
    assert!(dispatches(&fx, &UiAction::DiscardArrangement));
    assert!(matches!(p.phase, Phase::Idle));
    assert!(p.status.is_none());
}

#[test]
fn try_again_reruns_the_same_task_and_instructions_without_new_consent() {
    let env = Env::new();
    let mut p = AiPanel::default();
    p.reduce(
        Intent::EditInstructions("Keep the audit log apart.".into()),
        &env,
    );
    let first = to_preview(&mut p, &env);
    // The box changes after the run: Try again still sends the first text.
    p.reduce(Intent::EditInstructions("Something else".into()), &env);

    let fx = p.reduce(Intent::TryAgain, &env);
    assert!(
        dispatches(&fx, &UiAction::DiscardArrangement),
        "the old preview goes"
    );
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::GrantConsent { .. })),
        "no new consent"
    );
    let again = start(&fx);
    assert_eq!(again.task, AiTask::Arrange);
    assert_eq!(again.payload, first.payload, "same task, same instructions");
    assert!(again.payload.prompt().contains("Keep the audit log apart."));
    assert!(again.id > first.id);
    assert!(p.is_running());
}

#[test]
fn try_again_after_a_failure_reruns() {
    let env = Env::new().consented(AiFeature::Arrange);
    let mut p = AiPanel::default();
    let fx = p.reduce(Intent::Start(AiTask::Arrange), &env);
    let id = start(&fx).id;
    p.on_event(
        PanelEvent::Arranged {
            id,
            result: Err("claude returned invalid output".into()),
        },
        &env,
    );
    assert!(matches!(&p.phase, Phase::Failed { message, .. } if message.contains("invalid")));
    assert!(p.can_try_again());
    let fx = p.reduce(Intent::TryAgain, &env);
    assert_eq!(start(&fx).task, AiTask::Arrange);
}

#[test]
fn cancel_then_a_late_result_is_dropped() {
    let env = Env::new().consented(AiFeature::Arrange);
    let mut p = AiPanel::default();
    let fx = p.reduce(Intent::Start(AiTask::Arrange), &env);
    let run = start(&fx).clone();
    let fx = p.reduce(Intent::Cancel, &env);
    assert!(matches!(fx.as_slice(), [Effect::Cancel(_)]));
    if let [Effect::Cancel(token)] = fx.as_slice() {
        token.cancel();
    }
    assert!(
        run.cancel.is_cancelled(),
        "the run's own token is cancelled"
    );
    assert!(matches!(p.phase, Phase::Idle));

    let fx = p.on_event(arranged(run.id), &env);
    assert!(fx.is_empty());
    assert!(matches!(p.phase, Phase::Idle), "late result dropped");
    let fx = p.on_event(
        PanelEvent::Arranged {
            id: run.id,
            result: Err("cancelled".into()),
        },
        &env,
    );
    assert!(fx.is_empty());
    assert!(matches!(p.phase, Phase::Idle));
}

#[test]
fn closing_the_panel_keeps_the_run_and_reopening_shows_it() {
    let env = Env::new().consented(AiFeature::Arrange);
    let mut p = AiPanel::default();
    let fx = p.reduce(Intent::Start(AiTask::Arrange), &env);
    let id = start(&fx).id;
    assert!(p.reduce(Intent::Close, &env).is_empty());
    assert!(p.is_running());
    assert!(p.reduce(Intent::Open, &env).is_empty());
    assert!(matches!(&p.phase, Phase::Running(r) if r.id == id));
    // The result still lands.
    p.on_event(arranged(id), &env);
    assert!(p.preview().is_some());
}

#[test]
fn reset_cancels_the_run_and_forgets_everything() {
    let env = Env::new().consented(AiFeature::Arrange);
    let mut p = AiPanel::default();
    p.reduce(Intent::EditInstructions("text".into()), &env);
    let fx = p.reduce(Intent::Start(AiTask::Arrange), &env);
    let run = start(&fx).clone();
    let fx = p.reset();
    assert!(matches!(fx.as_slice(), [Effect::Cancel(_)]));
    assert!(matches!(p.phase, Phase::Idle));
    assert!(p.instructions.is_empty());
    assert!(!p.can_try_again());
    assert!(p.on_event(arranged(run.id), &env).is_empty());
    assert!(matches!(p.phase, Phase::Idle));
    // Run ids keep counting after a reset.
    let fx = p.reduce(Intent::Start(AiTask::Arrange), &env);
    assert!(start(&fx).id > run.id);
}

#[test]
fn consent_for_project_a_allowed_after_switching_to_b_sends_and_records_nothing() {
    let mut env = Env::new();
    let mut p = AiPanel::default();
    p.reduce(Intent::Start(AiTask::Arrange), &env);
    assert!(p.consent().is_some());

    // Without a reset (belt and braces): the card belongs to project A.
    env.key = Some("/projects/b".into());
    let fx = p.reduce(Intent::Allow, &env);
    assert!(fx.is_empty(), "{fx:?}");
    assert!(!has_start(&fx));
    assert!(matches!(p.phase, Phase::Idle));

    // With the reset `close_workspace` does.
    env.key = Some("/projects/a".into());
    p.reduce(Intent::Start(AiTask::Arrange), &env);
    assert!(p.consent().is_some());
    p.reset();
    env.key = Some("/projects/b".into());
    let fx = p.reduce(Intent::Allow, &env);
    assert!(fx.is_empty());
    assert!(env.consents.borrow().is_empty());
}

#[test]
fn a_conversion_result_is_gone_after_reset() {
    let env = Env::new().consented(AiFeature::DdlExport);
    let mut p = AiPanel::default();
    p.reduce(Intent::ChooseConvert, &env);
    let fx = p.reduce(Intent::Send, &env);
    let run = start(&fx).clone();
    p.on_event(
        converted(run.id, Dialect::MySql, "CREATE TABLE t (id INT);"),
        &env,
    );
    assert!(p.ddl().is_some());
    p.reset();
    assert!(p.ddl().is_none());
    assert!(p.convert_target.is_none());
}

#[test]
fn flagged_result_needs_review_and_a_new_result_resets_it() {
    let env = Env::new().consented(AiFeature::DdlExport);
    let mut p = AiPanel::default();
    p.reduce(Intent::PickTarget(Dialect::MySql), &env);
    let fx = p.reduce(Intent::Send, &env);
    let r = start(&fx);
    assert_eq!(
        r.task,
        AiTask::Ddl {
            target: Dialect::MySql
        }
    );
    let ddl = "CREATE TABLE t (id INT);\nGRANT ALL ON t TO public;\n";
    p.on_event(converted(r.id, Dialect::MySql, ddl), &env);
    let v = p.ddl().unwrap();
    assert!(v.result.has_warnings());
    assert!(!v.can_copy_or_save());

    p.reduce(Intent::ToggleReviewed, &env);
    assert!(p.ddl().unwrap().can_copy_or_save());

    // Send again: the new result starts unreviewed.
    let fx = p.reduce(Intent::Send, &env);
    let id = start(&fx).id;
    p.on_event(converted(id, Dialect::MySql, ddl), &env);
    assert!(!p.ddl().unwrap().reviewed);
    assert!(!p.ddl().unwrap().can_copy_or_save());

    // A different target drops the result (and with it the checkbox).
    p.reduce(Intent::ToggleReviewed, &env);
    p.reduce(Intent::PickTarget(Dialect::Sqlite), &env);
    assert!(p.ddl().is_none());
    assert_eq!(p.convert_target, Some(Dialect::Sqlite));
}

#[test]
fn consent_card_lists_the_extra_instructions_field_and_previews_them() {
    let env = Env::new();
    let mut p = AiPanel::default();
    p.reduce(
        Intent::EditInstructions("Group billing tables together.".into()),
        &env,
    );
    p.reduce(Intent::Start(AiTask::Arrange), &env);
    let c = p.consent().unwrap();
    assert!(c.request.fields.contains(&EXTRA_FIELD));
    assert!(c.request.preview.contains("Group billing tables together."));
    assert_eq!(
        c.payload.extra_instructions().map(|e| e.as_str()),
        Some("Group billing tables together.")
    );

    p.reduce(Intent::Deny, &env);
    p.reduce(Intent::PickTarget(Dialect::Oracle), &env);
    p.reduce(Intent::Send, &env);
    let c = p.consent().unwrap();
    assert_eq!(c.request.feature, AiFeature::DdlExport);
    assert!(c.request.fields.contains(&EXTRA_FIELD));
}

#[test]
fn over_limit_instructions_block_every_start() {
    let env = Env::new().consented(AiFeature::Arrange);
    let mut p = AiPanel::default();
    let long = "x".repeat(1_200);
    p.reduce(Intent::EditInstructions(long.clone()), &env);
    let check = check_instructions(&long);
    assert_eq!(check.chars, 1_200);
    let msg = check.error.expect("over the limit").to_string();
    assert!(msg.contains("1200") && msg.contains("1000"), "{msg}");
    assert!(!p.can_start());

    let fx = p.reduce(Intent::Start(AiTask::Arrange), &env);
    assert!(fx.is_empty(), "never truncated and sent");
    assert_eq!(p.status.as_deref(), Some(msg.as_str()));
    assert!(matches!(p.phase, Phase::Idle));

    // Cleaned text is what counts: control characters don't.
    let check = check_instructions("ab\u{200B}c\u{0007}");
    assert_eq!(check.chars, 3);
    assert!(check.error.is_none());
}

#[test]
fn a_project_without_dialect_cannot_convert() {
    let mut env = Env::new();
    env.dialect = None;
    let mut p = AiPanel::default();
    let fx = p.reduce(Intent::ChooseConvert, &env);
    assert!(fx.is_empty());
    assert_eq!(p.status.as_deref(), Some(NO_DIALECT));
    assert!(p.convert_target.is_none());
    assert!(p.reduce(Intent::Send, &env).is_empty());
}

#[test]
fn convert_targets_leave_out_the_project_dialect() {
    let t = convert_targets(Some(Dialect::PostgreSql));
    assert_eq!(t.len(), 7);
    assert!(!t.contains(&Dialect::PostgreSql));
    assert_eq!(t[0], Dialect::MySql);
    assert_eq!(
        convert_targets(Some(Dialect::MySql))[0],
        Dialect::PostgreSql
    );

    let env = Env::new();
    let mut p = AiPanel::default();
    p.reduce(Intent::ChooseConvert, &env);
    assert_eq!(p.convert_target, Some(Dialect::MySql));
    p.reduce(Intent::PickTarget(Dialect::PostgreSql), &env);
    assert_eq!(
        p.convert_target,
        Some(Dialect::MySql),
        "the project's own dialect is not a target"
    );
}

#[test]
fn a_task_waits_for_the_probe_then_continues() {
    let mut env = Env::new();
    env.menu = None;
    let mut p = AiPanel::default();
    let fx = p.reduce(Intent::Open, &env);
    assert!(matches!(fx.as_slice(), [Effect::Probe]));
    assert!(matches!(p.phase, Phase::Probing { waiting: None }));
    p.reduce(Intent::Start(AiTask::Arrange), &env);
    assert!(matches!(
        p.phase,
        Phase::Probing {
            waiting: Some(AiTask::Arrange)
        }
    ));
    env.menu = Env::new().menu;
    p.on_event(PanelEvent::ProvidersUpdated, &env);
    assert!(p.consent().is_some());
}

#[test]
fn no_usable_provider_explains_and_sends_nothing() {
    let mut env = Env::new();
    env.menu = Some(AiMenuState {
        active: None,
        enabled: false,
        explanation: Some(sh_ai::providers::NONE_FOUND_EXPLANATION.into()),
    });
    let mut p = AiPanel::default();
    let fx = p.reduce(Intent::Start(AiTask::Arrange), &env);
    assert!(fx.is_empty());
    assert_eq!(
        p.status.as_deref(),
        Some(sh_ai::providers::NONE_FOUND_EXPLANATION)
    );
}

#[test]
fn dont_send_sends_nothing() {
    let env = Env::new();
    let mut p = AiPanel::default();
    p.reduce(Intent::Start(AiTask::Arrange), &env);
    let fx = p.reduce(Intent::Deny, &env);
    assert!(fx.is_empty());
    assert!(matches!(p.phase, Phase::Idle));
    assert_eq!(p.status.as_deref(), Some(NOTHING_SENT));
    assert!(env.consents.borrow().is_empty());
}

#[test]
fn one_run_at_a_time_and_new_waits_for_it() {
    let env = Env::new().consented(AiFeature::Arrange);
    let mut p = AiPanel::default();
    let fx = p.reduce(Intent::Start(AiTask::Arrange), &env);
    let id = start(&fx).id;
    assert!(!p.can_start());
    let fx = p.reduce(Intent::Start(AiTask::Arrange), &env);
    assert!(fx.is_empty());
    assert_eq!(p.status.as_deref(), Some(ALREADY_RUNNING));
    assert!(p.reduce(Intent::New, &env).is_empty());
    assert!(
        p.reduce(Intent::PickTarget(Dialect::MySql), &env)
            .is_empty()
    );
    assert!(matches!(&p.phase, Phase::Running(r) if r.id == id));
}

#[test]
fn a_target_picked_while_probing_is_kept_and_send_waits_for_the_probe() {
    let mut env = Env::new();
    env.menu = None;
    let mut p = AiPanel::default();
    p.reduce(Intent::Open, &env);
    p.reduce(Intent::PickTarget(Dialect::MySql), &env);
    assert_eq!(p.convert_target, Some(Dialect::MySql));
    assert!(p.reduce(Intent::Send, &env).is_empty());
    env.menu = Env::new().menu;
    p.on_event(PanelEvent::ProvidersUpdated, &env);
    let c = p.consent().expect("consent after the probe");
    assert_eq!(
        c.task,
        AiTask::Ddl {
            target: Dialect::MySql
        }
    );
}
