//! U12 / U15 app side: Ask AI panel end to end — AI arrange (AE7) and AI
//! cross-dialect DDL through a fake AI service injected via
//! `Services::ai` (no real CLI is ever started).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use eframe::egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use schemahouse::app::actions::UiAction;
use schemahouse::app::ai_consent;
use schemahouse::app::ai_panel::state::{CANCELLED, NO_DIALECT, NOTHING_SENT};
use schemahouse::app::ai_panel::{self, AiTask, Intent, Phase};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::services::{
    AiJob, AiProbe, NoAi, RecordingBuildRunner, ScriptedDialogs, Services,
};
use schemahouse::app::state::{AppState, Source, Workspace};
use schemahouse::app::{RightPanel, SchemaHouseApp};
use sh_ai::{
    AiError, AiFeature, Arrangement, ArrangementGroup, ArrangementPayload, Availability,
    DdlExportPayload, DdlExportResult, ProviderId, ProviderStatus, flag_non_schema_statements,
    has_consent,
};
use sh_engine::EngineStatus;
use sh_model::{
    Column, DiagramDoc, Dialect, FkAction, ForeignKey, QualifiedName, SchemaModel, Table,
    TableLayout,
};
use sh_project::ScratchSession;

const WAIT: Duration = Duration::from_secs(30);
const EXTRA_FIELD: &str = "your extra instructions (free text, up to 1000 characters)";

fn qn(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn table(name: &str, fk_to: Option<&str>) -> Table {
    let mut t = Table::new(qn(name));
    t.columns.push(Column::new("id", "integer"));
    if let Some(to) = fk_to {
        t.columns.push(Column::new(format!("{to}_id"), "integer"));
        t.foreign_keys.push(ForeignKey {
            name: None,
            columns: vec![format!("{to}_id")],
            referenced_table: qn(to),
            referenced_columns: vec!["id".into()],
            on_delete: FkAction::NoAction,
            on_update: FkAction::NoAction,
        });
    }
    t.comment = Some("a comment that must never be sent for arrange".into());
    t
}

fn schema() -> SchemaModel {
    let mut s = SchemaModel::new();
    s.insert_table(table("customers", None));
    s.insert_table(table("orders", Some("customers")));
    s.insert_table(table("audit_log", None));
    s
}

fn doc_in(dialect: Option<Dialect>) -> DiagramDoc {
    let mut d = DiagramDoc::new("plain-sql", dialect);
    d.tables.insert(qn("customers"), TableLayout::at(0, 0));
    d.tables.insert(qn("orders"), TableLayout::at(400, 0));
    d.tables.insert(qn("audit_log"), TableLayout::at(800, 0));
    d
}

fn doc() -> DiagramDoc {
    doc_in(Some(Dialect::PostgreSql))
}

fn claude(availability: Availability) -> ProviderStatus {
    ProviderStatus {
        provider: ProviderId::Claude,
        binary: Some(PathBuf::from("C:/fake/bin/claude.exe")),
        probe: None,
        availability,
    }
}

fn experimental() -> Availability {
    Availability::Experimental {
        reason: "claude 9.9.9 has not passed the tool-free verification".into(),
    }
}

type ArrangeFn =
    dyn Fn(&AiJob<'_>, &ArrangementPayload) -> Result<Arrangement, AiError> + Send + Sync;
type DdlFn =
    dyn Fn(&AiJob<'_>, &DdlExportPayload) -> Result<DdlExportResult, AiError> + Send + Sync;

/// A fake AI service: fixed providers, scripted answers, and a log of every
/// prompt that would have been sent.
struct FakeAi {
    providers: Vec<ProviderStatus>,
    arrange: Box<ArrangeFn>,
    ddl: Box<DdlFn>,
    sent: Mutex<Vec<String>>,
}

impl FakeAi {
    fn new(providers: Vec<ProviderStatus>) -> Self {
        FakeAi {
            providers,
            arrange: Box::new(|_, _| panic!("unexpected arrange call")),
            ddl: Box::new(|_, _| panic!("unexpected ddl call")),
            sent: Mutex::new(Vec::new()),
        }
    }

    fn sent(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

impl AiProbe for FakeAi {
    fn providers(&self) -> Vec<ProviderStatus> {
        self.providers.clone()
    }

    fn arrange(&self, job: &AiJob<'_>, p: &ArrangementPayload) -> Result<Arrangement, AiError> {
        // Like sh_ai::arrange: consent is checked before anything is sent.
        assert!(
            has_consent(
                job.consents,
                job.provider,
                job.project_key,
                AiFeature::Arrange
            ),
            "the app called the AI without consent"
        );
        self.sent.lock().unwrap().push(p.prompt());
        (self.arrange)(job, p)
    }

    fn export_ddl(
        &self,
        job: &AiJob<'_>,
        p: &DdlExportPayload,
    ) -> Result<DdlExportResult, AiError> {
        assert!(has_consent(
            job.consents,
            job.provider,
            job.project_key,
            AiFeature::DdlExport
        ));
        self.sent.lock().unwrap().push(p.prompt());
        (self.ddl)(job, p)
    }
}

struct Env {
    _rt: tokio::runtime::Runtime,
    tmp: tempfile::TempDir,
    state: AppState,
}

fn scratch(tmp: &tempfile::TempDir, name: &str, doc: DiagramDoc) -> Workspace {
    let path = tmp.path().join(format!("{name}.schemahouse.toml"));
    let mut ws = Workspace::new(Source::Scratch(Box::new(ScratchSession {
        path,
        doc: doc.clone(),
    })));
    ws.schema = Some(schema());
    ws.doc = Some(doc);
    ws
}

/// An app state with a pasted-SQL workspace holding `schema()`/`doc`.
fn env_with(ai: Arc<dyn AiProbe>, prefs: Prefs, doc: DiagramDoc) -> Env {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut services = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "test".into(),
        },
        Arc::new(RecordingBuildRunner::default()),
    );
    services.ai = ai;
    services.dialogs = Box::new(ScriptedDialogs::default());
    let mut state = AppState::new(services, prefs);
    state.workspace = Some(scratch(&tmp, "shop", doc));
    Env {
        _rt: rt,
        tmp,
        state,
    }
}

fn env(ai: Arc<dyn AiProbe>, prefs: Prefs) -> Env {
    env_with(ai, prefs, doc())
}

fn opted_in() -> Prefs {
    let mut p = Prefs::default();
    p.ai.experimental_opt_in = vec![ProviderId::Claude];
    p
}

fn shown_doc(s: &AppState) -> DiagramDoc {
    s.workspace.as_ref().unwrap().doc.clone().unwrap()
}

fn sales_group(tables: Vec<QualifiedName>) -> Arrangement {
    Arrangement {
        groups: vec![ArrangementGroup {
            name: "Sales".into(),
            tables,
            order: Some(0),
        }],
    }
}

fn with_consent(mut prefs: Prefs, e_key: &str, feature: AiFeature) -> Prefs {
    ai_consent::grant(&mut prefs, ProviderId::Claude, e_key, feature);
    prefs
}

fn scratch_key(tmp: &tempfile::TempDir) -> String {
    tmp.path()
        .join("shop.schemahouse.toml")
        .to_string_lossy()
        .into_owned()
}

fn panel(i: Intent) -> UiAction {
    UiAction::AiPanel(i)
}

fn is_failed(s: &AppState) -> bool {
    matches!(s.ai_panel.phase, Phase::Failed { .. })
}

fn failure(s: &AppState) -> String {
    match &s.ai_panel.phase {
        Phase::Failed { message, .. } => message.clone(),
        other => panic!("not failed: {other:?}"),
    }
}

#[test]
fn ae7_without_consent_shows_the_field_list_and_declining_sends_nothing() {
    let fake = Arc::new(FakeAi::new(vec![claude(experimental())]));
    let mut e = env(fake.clone(), opted_in());
    let s = &mut e.state;
    let before = shown_doc(s);

    s.dispatch(UiAction::AiArrange);
    assert_eq!(s.right_panel, RightPanel::Ai, "Ask AI opens");
    assert!(s.run_until(WAIT, |s| s.ai_panel.consent().is_some()));
    let pending = s.ai_panel.consent().unwrap();
    assert_eq!(pending.task, AiTask::Arrange);
    assert_eq!(pending.request.provider, ProviderId::Claude);
    assert_eq!(
        pending.request.fields,
        &[
            "table names",
            "schema names",
            "foreign-key pairs",
            EXTRA_FIELD
        ]
    );
    assert!(pending.request.preview.contains("customers"));
    assert!(
        !pending.request.preview.contains("must never be sent"),
        "comments are not part of the arrange payload"
    );

    s.dispatch(panel(Intent::Deny));
    assert!(s.ai_panel.consent().is_none());
    assert!(!s.ai_panel.is_running());
    assert!(s.prefs.ai.consents.is_empty());
    std::thread::sleep(Duration::from_millis(200));
    s.pump_events();
    assert!(fake.sent().is_empty(), "declining sends nothing");
    assert!(s.arrange.is_none());
    assert_eq!(shown_doc(s), before);
    assert_eq!(s.ai_panel.status.as_deref(), Some(NOTHING_SENT));
}

#[test]
fn ae7_with_consent_previews_and_applies_as_one_undo_step() {
    let mut fake = FakeAi::new(vec![claude(experimental())]);
    fake.arrange = Box::new(|_, _| Ok(sales_group(vec![qn("customers"), qn("orders")])));
    let fake = Arc::new(fake);
    let mut e = env(fake.clone(), opted_in());
    let s = &mut e.state;
    let before = shown_doc(s);

    s.dispatch(UiAction::AiArrange);
    assert!(s.run_until(WAIT, |s| s.ai_panel.consent().is_some()));
    s.dispatch(panel(Intent::Allow));
    assert_eq!(s.prefs.ai.consents.len(), 1, "consent is remembered");
    assert!(s.prefs_dirty);
    assert!(s.ai_panel.is_running(), "progress in the panel with Cancel");

    assert!(s.run_until(WAIT, |s| s.arrange.is_some()));
    assert!(!s.ai_panel.is_running());
    let summary = s.ai_panel.preview().expect("panel shows the preview");
    assert_eq!(summary.title(), "AI arrangement by Claude Code (1 area)");
    assert_eq!(summary.areas[0].name, "Sales");
    assert_eq!(summary.areas[0].tables, vec!["customers", "orders"]);
    let sent = fake.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("\"customers\"") && !sent[0].contains("must never be sent"));

    // Preview only: the document is unchanged; the areas are drawn dashed
    // on the canvas from `state.arrange`.
    assert_eq!(shown_doc(s), before);
    let preview = s.arrange.clone().unwrap();
    assert_eq!(preview.label, summary.title());
    assert_eq!(preview.positions.len(), 3, "every visible table is placed");
    assert_eq!(preview.areas.len(), 1);
    let area = &preview.areas[0];
    assert_eq!(area.id, "ai-sales");
    assert_eq!(area.area.label, "Sales");
    assert_eq!(area.members, vec![qn("customers"), qn("orders")]);

    // Apply = one undo step with positions, the area and memberships.
    s.dispatch(panel(Intent::Apply));
    assert!(matches!(s.ai_panel.phase, Phase::Idle));
    assert!(s.arrange.is_none());
    let ws = s.workspace.as_ref().unwrap();
    assert_eq!(ws.history.undo_len(), 1);
    let applied = ws.doc.clone().unwrap();
    assert!(applied.areas.contains_key("ai-sales"));
    assert_eq!(
        applied.tables[&qn("orders")].area.as_deref(),
        Some("ai-sales")
    );
    assert_eq!(applied.tables[&qn("audit_log")].area, None);
    for (q, (x, y)) in &preview.positions {
        assert_eq!((applied.tables[q].x, applied.tables[q].y), (*x, *y));
    }
    s.dispatch(UiAction::Undo);
    assert_eq!(shown_doc(s), before, "one undo restores everything");

    // The consent covers the next request: it runs right away.
    s.dispatch(UiAction::AiArrange);
    assert!(s.ai_panel.consent().is_none());
    assert!(s.ai_panel.is_running());
    assert!(s.run_until(WAIT, |s| s.arrange.is_some()));
    assert_eq!(fake.sent().len(), 2);
    s.ai_panel.status = Some("an old note".into());
    s.dispatch(panel(Intent::Discard));
    assert!(s.arrange.is_none(), "Discard clears the preview");
    assert!(s.ai_panel.status.is_none(), "and the status");
    assert!(matches!(s.ai_panel.phase, Phase::Idle));
    assert_eq!(shown_doc(s), before, "Discard leaves the diagram unchanged");
}

#[test]
fn extra_instructions_are_sent_and_try_again_reuses_them_without_new_consent() {
    let mut fake = FakeAi::new(vec![claude(experimental())]);
    fake.arrange = Box::new(|_, _| Ok(sales_group(vec![qn("customers"), qn("orders")])));
    let fake = Arc::new(fake);
    let mut e = env(fake.clone(), opted_in());
    let s = &mut e.state;
    s.dispatch(panel(Intent::EditInstructions(
        "Keep the audit log apart.".into(),
    )));
    s.dispatch(UiAction::AiArrange);
    assert!(s.run_until(WAIT, |s| s.ai_panel.consent().is_some()));
    let c = s.ai_panel.consent().unwrap();
    assert!(c.request.preview.contains("Keep the audit log apart."));
    s.dispatch(panel(Intent::Allow));
    assert!(s.run_until(WAIT, |s| s.ai_panel.preview().is_some()));
    assert!(fake.sent()[0].contains("Keep the audit log apart."));

    s.dispatch(panel(Intent::EditInstructions("Something else".into())));
    s.dispatch(panel(Intent::TryAgain));
    assert!(s.arrange.is_none(), "the old preview goes");
    assert!(s.ai_panel.consent().is_none(), "no new consent question");
    assert!(s.ai_panel.is_running());
    assert!(s.run_until(WAIT, |s| s.ai_panel.preview().is_some()));
    let sent = fake.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1], sent[0], "same task, same instructions");
    assert_eq!(s.prefs.ai.consents.len(), 1);
}

#[test]
fn invalid_ai_output_changes_nothing_and_try_again_reruns() {
    let mut fake = FakeAi::new(vec![claude(experimental())]);
    fake.arrange = Box::new(|_, _| {
        Err(AiError::InvalidOutput {
            raw: "not json\nsecond line".into(),
            reason: "expected value".into(),
        })
    });
    let fake = Arc::new(fake);
    let mut e = env(fake.clone(), opted_in());
    let key = scratch_key(&e.tmp);
    e.state.prefs = with_consent(opted_in(), &key, AiFeature::Arrange);
    let s = &mut e.state;
    let before = shown_doc(s);

    s.dispatch(UiAction::AiArrange);
    assert!(s.run_until(WAIT, is_failed));
    assert_eq!(fake.sent().len(), 1);
    let message = failure(s);
    assert!(!message.contains('\n'), "one-line error: {message}");
    assert!(message.contains("invalid output"), "{message}");
    assert!(s.arrange.is_none());
    assert!(!s.ai_panel.is_running());
    assert_eq!(shown_doc(s), before);
    assert_eq!(s.workspace.as_ref().unwrap().history.undo_len(), 0);

    s.dispatch(panel(Intent::TryAgain));
    assert!(s.run_until(WAIT, |s| fake.sent().len() == 2 && is_failed(s)));
}

#[test]
fn groupings_naming_a_hidden_table_are_rejected_by_layout() {
    let mut fake = FakeAi::new(vec![claude(experimental())]);
    fake.arrange = Box::new(|_, _| Ok(sales_group(vec![qn("audit_log")])));
    let fake = Arc::new(fake);
    let mut e = env(fake.clone(), opted_in());
    let key = scratch_key(&e.tmp);
    e.state.prefs = with_consent(opted_in(), &key, AiFeature::Arrange);
    let s = &mut e.state;
    // A (misbehaving) answer naming a hidden table: sh-layout rejects it.
    let ws = s.workspace.as_mut().unwrap();
    ws.doc
        .as_mut()
        .unwrap()
        .tables
        .get_mut(&qn("audit_log"))
        .unwrap()
        .hidden = true;
    let before = shown_doc(s);
    s.dispatch(UiAction::AiArrange);
    assert!(s.run_until(WAIT, is_failed));
    assert!(fake.sent()[0].contains("orders"));
    assert!(
        !fake.sent()[0].contains("audit_log"),
        "hidden tables are not sent"
    );
    assert!(s.arrange.is_none());
    assert_eq!(shown_doc(s), before);
}

/// A fake whose arrange call blocks until released or cancelled.
fn blocking_fake(release: Arc<AtomicBool>) -> FakeAi {
    let mut fake = FakeAi::new(vec![claude(experimental())]);
    fake.arrange = Box::new(move |job, _| {
        while !job.cancel.is_cancelled() && !release.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
        if job.cancel.is_cancelled() {
            return Err(AiError::Cancelled);
        }
        Ok(sales_group(vec![qn("customers"), qn("orders")]))
    });
    fake
}

#[test]
fn cancel_kills_the_request_and_a_late_result_is_dropped() {
    let release = Arc::new(AtomicBool::new(false));
    let fake = Arc::new(blocking_fake(release.clone()));
    let mut e = env(fake.clone(), opted_in());
    let key = scratch_key(&e.tmp);
    e.state.prefs = with_consent(opted_in(), &key, AiFeature::Arrange);
    let s = &mut e.state;
    s.dispatch(UiAction::AiArrange);
    assert!(s.run_until(WAIT, |s| s.ai_panel.is_running()));
    let token = s.ai_panel.running().unwrap().cancel.clone();
    assert!(s.run_until(WAIT, |_| !fake.sent().is_empty()));
    s.dispatch(UiAction::CancelAi);
    assert!(token.is_cancelled(), "the CLI is killed");
    assert!(!s.ai_panel.is_running());
    assert_eq!(s.ai_panel.status.as_deref(), Some(CANCELLED));
    std::thread::sleep(Duration::from_millis(200));
    s.pump_events();
    assert!(s.arrange.is_none());
    assert!(
        matches!(s.ai_panel.phase, Phase::Idle),
        "the cancelled result is dropped"
    );
}

#[test]
fn an_ai_arrange_landing_after_the_canvas_changed_shows_no_preview() {
    let release = Arc::new(AtomicBool::new(false));
    let fake = Arc::new(blocking_fake(release.clone()));
    let mut e = env(fake.clone(), opted_in());
    let key = scratch_key(&e.tmp);
    e.state.prefs = with_consent(opted_in(), &key, AiFeature::Arrange);
    let s = &mut e.state;
    s.dispatch(UiAction::AiArrange);
    assert!(s.run_until(WAIT, |s| s.ai_panel.is_running()));
    assert!(s.run_until(WAIT, |_| !fake.sent().is_empty()));

    s.dispatch(UiAction::FocusOn(qn("orders")));
    assert!(!s.surface_is_whole(), "a focus canvas is shown");
    release.store(true, Ordering::SeqCst);
    assert!(s.run_until(WAIT, |s| !s.ai_panel.is_running()));
    assert!(
        s.arrange.is_none(),
        "a whole-diagram arrangement never previews on a focus canvas"
    );
    assert!(s.ai_panel.preview().is_none());
    assert!(
        failure(s).contains("canvas changed"),
        "{:?}",
        s.ai_panel.phase
    );
}

#[test]
fn closing_the_panel_keeps_the_run_and_reopening_shows_it() {
    let release = Arc::new(AtomicBool::new(false));
    let fake = Arc::new(blocking_fake(release.clone()));
    let mut e = env(fake.clone(), opted_in());
    let key = scratch_key(&e.tmp);
    e.state.prefs = with_consent(opted_in(), &key, AiFeature::Arrange);
    let s = &mut e.state;
    s.dispatch(UiAction::AiArrange);
    assert!(s.run_until(WAIT, |s| s.ai_panel.is_running()));
    let token = s.ai_panel.running().unwrap().cancel.clone();
    assert!(s.run_until(WAIT, |_| !fake.sent().is_empty()));

    s.dispatch(UiAction::ToggleAiPanel);
    assert_eq!(s.right_panel, RightPanel::Inspector);
    assert!(s.ai_panel.is_running(), "closing never cancels (R22)");
    assert!(!token.is_cancelled());

    s.dispatch(UiAction::ToggleAiPanel);
    assert_eq!(s.right_panel, RightPanel::Ai);
    assert!(s.ai_panel.is_running(), "reopening shows the run");

    release.store(true, Ordering::SeqCst);
    assert!(s.run_until(WAIT, |s| s.ai_panel.preview().is_some()));
}

#[test]
fn consent_pending_for_a_then_switching_to_b_allow_sends_and_records_nothing() {
    let fake = Arc::new(FakeAi::new(vec![claude(experimental())]));
    let mut e = env(fake.clone(), opted_in());
    let s = &mut e.state;
    s.dispatch(UiAction::AiArrange);
    assert!(s.run_until(WAIT, |s| s.ai_panel.consent().is_some()));

    // Project B replaces A.
    s.close_workspace();
    s.workspace = Some(scratch(&e.tmp, "other", doc()));
    assert!(s.ai_panel.consent().is_none(), "the card is gone");
    s.dispatch(panel(Intent::Allow));
    std::thread::sleep(Duration::from_millis(200));
    s.pump_events();
    assert!(s.prefs.ai.consents.is_empty(), "nothing recorded for B");
    assert!(fake.sent().is_empty(), "nothing sent");
    assert!(!s.ai_panel.is_running());
}

fn ddl_fake(answer: &'static str) -> FakeAi {
    let mut fake = FakeAi::new(vec![claude(experimental())]);
    fake.ddl = Box::new(move |_, p| {
        Ok(DdlExportResult {
            ddl: answer.into(),
            flagged: flag_non_schema_statements(answer, p.target_dialect),
        })
    });
    fake
}

#[test]
fn a_ddl_result_from_a_is_gone_after_switching_to_b() {
    let fake = Arc::new(ddl_fake("CREATE TABLE customers (id INT);\n"));
    let mut e = env(fake.clone(), opted_in());
    let key = scratch_key(&e.tmp);
    e.state.prefs = with_consent(opted_in(), &key, AiFeature::DdlExport);
    let s = &mut e.state;
    s.dispatch(UiAction::AiExportDdl(Dialect::MySql));
    s.dispatch(panel(Intent::Send));
    assert!(s.run_until(WAIT, |s| s.ai_panel.ddl().is_some()));
    s.close_workspace();
    s.workspace = Some(scratch(&e.tmp, "other", doc()));
    assert!(s.ai_panel.ddl().is_none());
    assert!(s.ai_panel.status.is_none());
    assert!(s.ai_panel.convert_target.is_none());
    assert!(matches!(s.ai_panel.phase, Phase::Idle));
}

#[test]
fn no_cli_found_explains_in_the_panel() {
    let mut e = env(Arc::new(NoAi), Prefs::default());
    let s = &mut e.state;
    s.dispatch(UiAction::AiArrange);
    assert!(s.run_until(WAIT, |s| s.ai_providers.is_some() && !s.ai_panel.probing));
    let menu = ai_panel::menu_state(s).unwrap();
    assert!(!menu.enabled);
    assert_eq!(
        menu.explanation.as_deref(),
        Some(sh_ai::providers::NONE_FOUND_EXPLANATION)
    );
    assert_eq!(s.right_panel, RightPanel::Ai);
    assert_eq!(
        s.ai_panel.status.as_deref(),
        Some(sh_ai::providers::NONE_FOUND_EXPLANATION)
    );
    assert!(s.ai_panel.consent().is_none());
    assert!(!s.ai_panel.is_running());
}

#[test]
fn experimental_provider_needs_the_opt_in() {
    let fake = Arc::new(FakeAi::new(vec![claude(experimental())]));
    let mut e = env(fake.clone(), Prefs::default());
    let s = &mut e.state;
    s.dispatch(UiAction::AiArrange);
    assert!(s.run_until(WAIT, |s| s.ai_providers.is_some() && !s.ai_panel.probing));
    let menu = ai_panel::menu_state(s).unwrap();
    assert!(
        !menu.enabled,
        "experimental adapters are disabled by default"
    );
    assert!(
        menu.explanation
            .as_deref()
            .unwrap()
            .contains("Enable an experimental provider in Settings")
    );
    assert!(s.ai_panel.consent().is_none());
    assert!(fake.sent().is_empty());

    // The panel's opt-in enables it (consent still comes first).
    s.dispatch(UiAction::SetAiExperimental(ProviderId::Claude, true));
    assert!(s.prefs_dirty);
    assert!(ai_panel::menu_state(s).unwrap().enabled);
    s.dispatch(UiAction::AiArrange);
    assert!(s.ai_panel.consent().is_some());
}

// ------------------------------------------------------------------ DDL

#[test]
fn ai_ddl_needs_ddl_consent_and_grant_is_flagged_and_never_saved_automatically() {
    let fake = Arc::new(ddl_fake(
        "CREATE TABLE customers (id INT);\nGRANT ALL ON customers TO public;\n",
    ));
    let mut e = env(fake.clone(), opted_in());
    let out = e.tmp.path().join("converted.sql");
    let s = &mut e.state;

    // The export dialog / palette open the panel with the target chosen;
    // nothing runs before Send.
    s.dispatch(UiAction::AiExportDdl(Dialect::MySql));
    assert_eq!(s.right_panel, RightPanel::Ai);
    assert_eq!(s.ai_panel.convert_target, Some(Dialect::MySql));
    assert!(s.run_until(WAIT, |s| s.ai_providers.is_some()));
    assert!(s.ai_panel.consent().is_none());
    s.dispatch(panel(Intent::Send));
    assert!(s.run_until(WAIT, |s| s.ai_panel.consent().is_some()));
    let pending = s.ai_panel.consent().unwrap();
    assert_eq!(pending.request.feature, AiFeature::DdlExport);
    assert_eq!(
        pending.request.fields,
        sh_ai::fields_for(AiFeature::DdlExport)
    );
    assert!(pending.request.fields.contains(&EXTRA_FIELD));
    assert!(
        pending.request.preview.contains("CREATE TABLE"),
        "the preview is the deterministic DDL"
    );
    s.dispatch(panel(Intent::Allow));
    assert!(s.run_until(WAIT, |s| s.ai_panel.ddl().is_some()));
    let sent = fake.sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("TARGET DIALECT: MySQL") || sent[0].contains("(mysql)"));

    let view = s.ai_panel.ddl().unwrap();
    assert!(view.result.has_warnings());
    assert!(
        view.result
            .flagged
            .iter()
            .any(|f| f.keyword.starts_with("GRANT"))
    );
    assert!(!view.can_copy_or_save(), "flagged DDL needs review first");

    // Nothing was written anywhere.
    let files: Vec<_> = std::fs::read_dir(e.tmp.path()).unwrap().collect();
    assert!(files.is_empty(), "never saved automatically");

    // Save as… is refused until the flagged statements are reviewed.
    s.services.dialogs = Box::new(ScriptedDialogs {
        saves: Mutex::new(vec![out.clone()].into()),
        ..Default::default()
    });
    s.dispatch(UiAction::SaveAiDdl);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!out.exists());
    s.dispatch(panel(Intent::ToggleReviewed));
    s.dispatch(UiAction::SaveAiDdl);
    assert!(s.run_until(WAIT, |s| {
        s.toasts.iter().any(|t| t.text.starts_with("Saved"))
    }));
    let saved = std::fs::read_to_string(&out).unwrap();
    assert!(saved.contains("GRANT ALL"));

    // A new result starts unreviewed again.
    s.dispatch(panel(Intent::Send));
    assert!(s.ai_panel.is_running());
    assert!(s.run_until(WAIT, |s| s.ai_panel.ddl().is_some()));
    assert!(!s.ai_panel.ddl().unwrap().can_copy_or_save());
}

// ------------------------------------------------------------------ UI

fn harness(state: AppState) -> Harness<'static, SchemaHouseApp> {
    Harness::builder()
        .with_size(egui::vec2(1280.0, 860.0))
        .build_ui_state(
            |ui, app: &mut SchemaHouseApp| app.show(ui),
            SchemaHouseApp::with_state(state),
        )
}

#[test]
fn ui_arrange_menu_entry_is_disabled_when_no_cli_is_found() {
    let mut e = env(Arc::new(NoAi), Prefs::default());
    e.state.dispatch(UiAction::ProbeAi);
    assert!(
        e.state
            .run_until(WAIT, |s| s.ai_providers.is_some() && !s.ai_panel.probing)
    );
    let mut h = harness(e.state);
    h.run_steps(2);
    // The Arrange menu lives in the top bar's overflow menu (U6).
    h.get_by_label("More actions").click();
    h.run_steps(2);
    h.get_by_label("Arrange").click();
    h.run_steps(2);
    let entry = h.get_by_label("AI arrange…");
    assert!(entry.accesskit_node().is_disabled());
    h.get_by_label_contains("No supported AI CLI was found");
}

#[test]
fn ui_panel_without_cli_disables_the_tasks_and_explains() {
    let mut e = env(Arc::new(NoAi), Prefs::default());
    e.state.dispatch(UiAction::ToggleAiPanel);
    assert!(
        e.state
            .run_until(WAIT, |s| s.ai_providers.is_some() && !s.ai_panel.probing)
    );
    let mut h = harness(e.state);
    h.run_steps(2);
    assert!(
        h.get_by_label(ai_panel::view::ARRANGE_TITLE)
            .accesskit_node()
            .is_disabled()
    );
    h.get_by_label_contains("No supported AI CLI was found");
    h.get_by_label("Open Settings");
}

#[test]
fn ui_consent_card_lists_the_fields_inline() {
    let fake = Arc::new(FakeAi::new(vec![claude(experimental())]));
    let mut e = env(fake.clone(), opted_in());
    e.state.dispatch(panel(Intent::EditInstructions(
        "Group billing tables.".into(),
    )));
    e.state.dispatch(UiAction::AiArrange);
    assert!(e.state.run_until(WAIT, |s| s.ai_panel.consent().is_some()));
    let mut h = harness(e.state);
    h.run_steps(2);
    h.get_by_label("Send to AI?");
    h.get_by_label_contains("will send the following to claude");
    h.get_by_label("• table names");
    h.get_by_label("• schema names");
    h.get_by_label("• foreign-key pairs");
    h.get_by_label(&format!("• {EXTRA_FIELD}"));
    // The instructions are shown read-only (and are in the box below).
    assert!(
        h.query_all_by_label("Group billing tables.")
            .any(|n| n.accesskit_node().role() == Role::Label)
    );
    h.get_by_label("Show the exact text that is sent");
    h.get_by_label("Don't send").click();
    h.run_steps(2);
    assert!(h.state().state.ai_panel.consent().is_none());
    assert!(fake.sent().is_empty());
}

#[test]
fn ui_arrange_preview_has_apply_discard_and_try_again() {
    let mut fake = FakeAi::new(vec![claude(experimental())]);
    fake.arrange = Box::new(|_, _| Ok(sales_group(vec![qn("customers"), qn("orders")])));
    let fake = Arc::new(fake);
    let mut e = env(fake.clone(), opted_in());
    let key = scratch_key(&e.tmp);
    e.state.prefs = with_consent(opted_in(), &key, AiFeature::Arrange);
    let mut h = harness(e.state);
    h.run_steps(2);
    h.state_mut().state.dispatch(UiAction::ToggleAiPanel);
    h.run_steps(2);
    assert!(
        h.state_mut()
            .state
            .run_until(WAIT, |s| s.ai_providers.is_some())
    );
    h.run_steps(2);
    h.get_by_label(ai_panel::view::ARRANGE_TITLE).click();
    h.run_steps(2);
    assert!(
        h.state_mut()
            .state
            .run_until(WAIT, |s| s.ai_panel.preview().is_some())
    );
    h.run_steps(2);
    h.get_by_label("AI arrangement by Claude Code (1 area)");
    h.get_by_label_contains("dashed boxes on the canvas");
    h.get_by_label("Try again");
    h.get_by_label("Discard AI arrangement");
    h.get_by_label("Apply AI arrangement").click();
    h.run_steps(2);
    let s = &h.state().state;
    assert!(s.arrange.is_none());
    assert_eq!(s.workspace.as_ref().unwrap().history.undo_len(), 1);
}

#[test]
fn ui_ai_ddl_result_shows_the_warning_and_gates_copy_and_save() {
    let fake = Arc::new(ddl_fake("GRANT ALL ON customers TO public;\n"));
    let mut e = env(fake.clone(), opted_in());
    let key = scratch_key(&e.tmp);
    e.state.prefs = with_consent(opted_in(), &key, AiFeature::DdlExport);
    e.state.dispatch(UiAction::AiExportDdl(Dialect::Sqlite));
    e.state.dispatch(panel(Intent::Send));
    assert!(e.state.run_until(WAIT, |s| s.ai_panel.ddl().is_some()));
    let mut h = harness(e.state);
    h.run_steps(2);
    h.get_by_label_contains("statement(s) are not schema DDL");
    h.get_by_label_contains("#1 GRANT");
    h.get_by_label_contains("Converted by Claude Code");
    assert!(h.get_by_label("Save as…").accesskit_node().is_disabled());
    assert!(h.get_by_label("Copy").accesskit_node().is_disabled());
    h.get_by_label("I reviewed the flagged statements").click();
    h.run_steps(2);
    assert!(!h.get_by_label("Save as…").accesskit_node().is_disabled());
    assert!(!h.get_by_label("Copy").accesskit_node().is_disabled());
    // No floating AI window remains.
    assert_eq!(h.query_all_by_label_contains("(AI-generated)").count(), 0);
}

#[test]
fn ui_over_limit_instructions_show_the_message_and_disable_run() {
    let fake = Arc::new(FakeAi::new(vec![claude(experimental())]));
    let mut e = env(fake.clone(), opted_in());
    e.state.dispatch(UiAction::ToggleAiPanel);
    assert!(e.state.run_until(WAIT, |s| s.ai_providers.is_some()));
    e.state.dispatch(panel(Intent::PickTarget(Dialect::MySql)));
    let mut h = harness(e.state);
    h.run_steps(2);
    assert!(!h.get_by_label("Send").accesskit_node().is_disabled());
    h.get_by_label(ai_panel::view::INSTRUCTIONS_LABEL).focus();
    h.run_steps(1);
    h.event(egui::Event::Paste("x".repeat(1_200)));
    h.run_steps(2);
    assert_eq!(h.state().state.ai_panel.instructions.chars().count(), 1_200);
    h.get_by_label_contains("1200 characters long; the limit is 1000");
    h.get_by_label("1200 / 1000");
    assert!(h.get_by_label("Send").accesskit_node().is_disabled());
    // The Arrange card is disabled too.
    h.state_mut().state.dispatch(panel(Intent::New));
    h.run_steps(2);
    assert!(
        h.get_by_label(ai_panel::view::ARRANGE_TITLE)
            .accesskit_node()
            .is_disabled()
    );
    assert!(fake.sent().is_empty());
}

#[test]
fn ui_pasted_sql_without_dialect_disables_convert_with_the_reason() {
    let fake = Arc::new(FakeAi::new(vec![claude(experimental())]));
    let mut e = env_with(fake, opted_in(), doc_in(None));
    e.state.dispatch(UiAction::ToggleAiPanel);
    assert!(e.state.run_until(WAIT, |s| s.ai_providers.is_some()));
    let mut h = harness(e.state);
    h.run_steps(2);
    assert!(
        h.get_by_label(ai_panel::view::CONVERT_TITLE)
            .accesskit_node()
            .is_disabled()
    );
    h.get_by_label(NO_DIALECT);
    assert!(
        !h.get_by_label(ai_panel::view::ARRANGE_TITLE)
            .accesskit_node()
            .is_disabled()
    );
}

#[test]
fn ui_provider_select_is_disabled_while_a_request_runs() {
    let release = Arc::new(AtomicBool::new(false));
    let fake = Arc::new(blocking_fake(release.clone()));
    let mut e = env(fake.clone(), opted_in());
    let key = scratch_key(&e.tmp);
    e.state.prefs = with_consent(opted_in(), &key, AiFeature::Arrange);
    e.state.dispatch(UiAction::ToggleAiPanel);
    assert!(e.state.run_until(WAIT, |s| s.ai_providers.is_some()));
    let mut h = harness(e.state);
    h.run_steps(2);
    assert!(!h.get_by_role(Role::ComboBox).accesskit_node().is_disabled());
    h.get_by_value("claude (Claude Code), experimental");
    h.state_mut().state.dispatch(UiAction::AiArrange);
    h.run_steps(2);
    assert!(h.state().state.ai_panel.is_running());
    assert!(h.get_by_role(Role::ComboBox).accesskit_node().is_disabled());
    h.get_by_label("Cancel AI request");
    assert!(h.get_by_label("New").accesskit_node().is_disabled());
    release.store(true, Ordering::SeqCst);
    assert!(
        h.state_mut()
            .state
            .run_until(WAIT, |s| s.ai_panel.preview().is_some())
    );
    h.run_steps(2);
    assert!(!h.get_by_role(Role::ComboBox).accesskit_node().is_disabled());
}
