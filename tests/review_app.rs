//! Migration review U8 (R1-R4, R10, R12, R24; F1, F2, F3; AE4, AE5, AE8;
//! KTD15): starting, running and leaving a schema review from the app.
//! Git answers come from `FakeReviewGit` (the chip from `FakeGit`); one
//! test runs the real `git` in a temp repository (skipped without git 2.44
//! or later).

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui_kittest::kittest::Queryable;
use schemahouse::app::actions::UiAction;
use schemahouse::app::command_registry::{CommandId, command};
use schemahouse::app::dialogs::Dialog;
use schemahouse::app::export_dialog::{ExportDialog, ExportFormat};
use schemahouse::app::prefs::Prefs;
use schemahouse::app::review::{self, ReviewPhase, ReviewSession, picker};
use schemahouse::app::services::{
    FakeGit, FakeReviewGit, GitProbe, RealBuildRunner, RealGit, ReviewGit, ReviewOp,
    ScriptedDialogs, Services,
};
use schemahouse::app::state::{AppState, CanvasRequest, Workspace};
use schemahouse::app::{AppEvent, SchemaHouseApp};
use schemahouse::canvas::DocCommand;
use sh_engine::EngineStatus;
use sh_export::{PngScale, SvgOptions};
use sh_model::{Dialect, QualifiedName, Snapshot};
use sh_project::{
    BaseChoice, BaseError, BaseFacts, BaseMode, FullRefName, GitHead, GitStatus, HeadFacts, Oid,
    OpenOptions, RefInfo, RefKind, RepoStatus, ReviewBase, Staleness, UnknownReason,
};
use sh_review::{ImageScope, plain_text};

const WAIT: Duration = Duration::from_secs(60);

fn q(name: &str) -> QualifiedName {
    QualifiedName::unqualified(name)
}

fn oid(c: char) -> Oid {
    Oid::parse(&c.to_string().repeat(40)).unwrap()
}

fn ws(s: &AppState) -> &Workspace {
    s.workspace.as_ref().expect("a workspace is open")
}

fn session(s: &AppState) -> &ReviewSession {
    s.review_session().expect("a review is open")
}

fn file_bytes(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    support::SCHEMAHOUSE_FILES
        .iter()
        .map(|f| (f.to_string(), std::fs::read(dir.join(f)).ok()))
        .collect()
}

fn write_unit(migrations: &Path, stem: &str, sql: &str) {
    std::fs::write(
        migrations.join(format!("{stem}.sql")),
        format!("-- migrate:up\n{sql}\n-- migrate:down\n"),
    )
    .unwrap();
}

const UNITS: [(&str, &str); 3] = [
    (
        "20240101090001_accounts",
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, email TEXT, name TEXT);",
    ),
    (
        "20240101090002_orders",
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, account_id INTEGER REFERENCES accounts (id), total INTEGER);",
    ),
    (
        "20240101090003_audit_log",
        "CREATE TABLE audit_log (id INTEGER PRIMARY KEY, account_id INTEGER REFERENCES accounts (id), action TEXT);",
    ),
];

fn repo_status(branch: &str) -> GitStatus {
    GitStatus::Repo(RepoStatus {
        head: GitHead::Branch(branch.into()),
        head_commit: Some("222222222222".into()),
        prefix: "db/migrations/".into(),
        files: Vec::new(),
    })
}

/// A built dbmate SQLite project (executed in-process) in a fake
/// repository, opened with `chip` as the git chip and `review` as the
/// review's git.
struct Project {
    _rt: tokio::runtime::Runtime,
    _tmp: tempfile::TempDir,
    s: AppState,
    chip: FakeGit,
    dir: PathBuf,
}

fn open_project(chip: FakeGit, review: Arc<dyn ReviewGit>) -> Project {
    open_project_with(chip, review, |root| {
        std::fs::create_dir_all(root.join(".git")).unwrap()
    })
}

fn open_project_with(
    chip: FakeGit,
    review: Arc<dyn ReviewGit>,
    setup: impl FnOnce(&Path),
) -> Project {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    let dir = root.join("db/migrations");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(root.join(".env"), "DATABASE_URL=sqlite:db/app.sqlite3\n").unwrap();
    for (stem, sql) in UNITS {
        write_unit(&dir, stem, sql);
    }
    setup(&root);
    let s = open_state(&rt, tmp.path(), &dir, Arc::new(chip.clone()), review);
    Project {
        _rt: rt,
        _tmp: tmp,
        s,
        chip,
        dir,
    }
}

fn open_state(
    rt: &tokio::runtime::Runtime,
    home: &Path,
    dir: &Path,
    chip: Arc<dyn GitProbe>,
    review: Arc<dyn ReviewGit>,
) -> AppState {
    let mut services = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "no Docker in this test".into(),
        },
        Arc::new(RealBuildRunner {
            session_id: uuid::Uuid::nil(),
        }),
    );
    services.open_options = OpenOptions {
        home: Some(home.to_path_buf()),
    };
    services.git = chip;
    services.review_git = review;
    let mut s = AppState::new(services, Prefs::default());
    s.dispatch(UiAction::OpenPath(dir.to_path_buf()));
    settle_build(&mut s);
    assert!(
        s.run_until(WAIT, |s| s.git_status().is_some() && !s.git.is_running()),
        "git status known"
    );
    s
}

/// Answers the open's prompts (dialect, trust) and waits for a built,
/// idle workspace.
fn settle_build(s: &mut AppState) {
    assert!(s.run_until(WAIT, |s| s.busy.is_none()
        && (s.dialog.is_some()
            || s.workspace.as_ref().is_some_and(|w| w.snapshot.is_some()))));
    if let Some(Dialog::Dialect { .. }) = &s.dialog {
        s.dispatch(UiAction::SetDialect(Dialect::Sqlite));
        assert!(s.run_until(WAIT, |s| s.busy.is_none()
            && (s.dialog.is_some()
                || s.workspace.as_ref().is_some_and(|w| w.snapshot.is_some()))));
    }
    if s.dialog.as_ref().is_some_and(|d| d.kind() == "trust") {
        s.dispatch(UiAction::TrustFolder);
    }
    assert!(
        s.run_until(WAIT, |s| s.workspace.as_ref().is_some_and(|w| {
            w.snapshot.is_some() && !w.build.is_busy() && !w.applying
        })),
        "built: dialog = {:?}",
        s.dialog.as_ref().map(|d| d.kind())
    );
    s.dialog = None;
}

fn head_snapshot(s: &AppState) -> Snapshot {
    ws(s).snapshot.clone().expect("a head snapshot")
}

/// The head with `audit_log` (and its migration) taken out and a
/// `legacy_sessions` table that the head no longer has.
fn base_without_audit(head: &Snapshot) -> Snapshot {
    let mut base = head.clone();
    base.schema.tables.remove(&q("audit_log"));
    base.built_from.retain(|b| !b.unit_id.contains("audit_log"));
    let mut legacy = base.schema.tables[&q("accounts")].clone();
    legacy.name = q("legacy_sessions");
    legacy.primary_key = None;
    legacy.columns.truncate(1);
    legacy.columns[0].name = "session_token".into();
    base.schema.tables.insert(q("legacy_sessions"), legacy);
    base
}

/// The head with `accounts` called `users` (a heuristic rename
/// suggestion `users` -> `accounts`).
fn base_with_users(head: &Snapshot) -> Snapshot {
    let mut base = head.clone();
    let mut users = base.schema.tables.remove(&q("accounts")).unwrap();
    users.name = q("users");
    base.schema.tables.insert(q("users"), users);
    for t in base.schema.tables.values_mut() {
        for fk in &mut t.foreign_keys {
            if fk.referenced_table == q("accounts") {
                fk.referenced_table = q("users");
            }
        }
    }
    base
}

fn facts(commit: char, branch: &str) -> (BaseFacts, HeadFacts) {
    (
        BaseFacts {
            commit: oid(commit),
            label: "main".into(),
            mode: BaseMode::MergeBase,
            multiple_merge_bases: false,
            is_head: false,
        },
        HeadFacts {
            branch: Some(branch.into()),
            commit: Some(oid('2')),
        },
    )
}

fn review_base(snapshot: Snapshot) -> ReviewBase {
    let (base, head) = facts('1', "feature/audit");
    ReviewBase {
        base,
        head,
        snapshot,
        doc: None,
        notices: Vec::new(),
        renames: Vec::new(),
    }
}

/// A project whose review git answers `base(head)` and a fresh staleness.
fn project_with_base(base: impl FnOnce(&Snapshot) -> Snapshot) -> (Project, FakeReviewGit) {
    let git = FakeReviewGit::default();
    let p = open_project(
        FakeGit::new(repo_status("feature/audit")),
        Arc::new(git.clone()),
    );
    git.set_load(Ok(review_base(base(&head_snapshot(&p.s)))));
    git.set_staleness(Staleness::Fresh);
    (p, git)
}

/// Starts a review and waits until it settled: shown with its staleness
/// known, failed, or picking.
fn start(s: &mut AppState) {
    s.dispatch(UiAction::StartReview);
    assert!(
        s.in_review(),
        "the review opened: {:?}",
        s.toasts.last().map(|t| &t.text)
    );
    settle(s);
}

fn settle(s: &mut AppState) {
    assert!(
        s.run_until(WAIT, |s| {
            match s.review_session().map(ReviewSession::phase) {
                Some(ReviewPhase::Shown(c)) => c.staleness().is_some(),
                Some(ReviewPhase::Loading) => false,
                _ => true,
            }
        }),
        "the review settled"
    );
}

fn shown_tables(s: &AppState) -> Vec<QualifiedName> {
    ws(s).shown().unwrap().0.tables.keys().cloned().collect()
}

// ------------------------------------------------------------ F1, R3, R12

/// F1 (R1-R3, R12): with a valid base the command opens the review; the
/// header names the base and the head, the workspace is read-only and the
/// shown diagram is the review scene (the removed table as a ghost).
#[test]
fn f1_the_review_opens_with_base_and_head_and_is_read_only() {
    let (p, git) = project_with_base(base_without_audit);
    let mut s = p.s;
    assert_eq!(command(CommandId::StartReview).disabled_reason(&s), None);
    start(&mut s);
    let c = session(&s).comparison().expect("a comparison");
    let h = c.review().header();
    assert_eq!(
        plain_text(&h.base_segments()),
        "main (merge-base 111111111111)"
    );
    assert_eq!(
        plain_text(&h.head_segments()),
        "working copy of feature/audit"
    );
    assert_eq!(c.review().counts().tables_added, 1);
    assert_eq!(c.review().counts().tables_removed, 1);
    assert!(ws(&s).read_only());
    assert!(
        shown_tables(&s).contains(&q("legacy_sessions")),
        "ghost shown"
    );
    assert!(
        !ws(&s)
            .schema
            .as_ref()
            .unwrap()
            .tables
            .contains_key(&q("legacy_sessions")),
        "the live schema is untouched"
    );
    assert_eq!(git.calls(ReviewOp::Load), 1);
    assert_eq!(git.choices(ReviewOp::Load), vec![BaseChoice::Default]);
    assert_eq!(git.calls(ReviewOp::Staleness), 1);
    assert_eq!(session(&s).export_block_reason(), None);

    // The header is on screen.
    let mut h = support::app_harness(
        SchemaHouseApp::with_state(s),
        eframe::egui::vec2(1280.0, 800.0),
    );
    h.run();
    h.get_by_label("Base: main (merge-base 111111111111)");
    h.get_by_label("Head: working copy of feature/audit");
    // The chip popover offers the command too.
    h.state_mut().state.dispatch(UiAction::ExitReview);
    h.run();
    assert!(!h.state().state.in_review());
    assert!(!ws(&h.state().state).read_only());
}

// ------------------------------------------------------------ R4

/// R4: with the chip hidden (git missing) the command is disabled with
/// the reason, and dispatching it only says why.
#[test]
fn the_command_is_disabled_while_the_chip_is_hidden() {
    let p = open_project(FakeGit::missing(), Arc::new(FakeReviewGit::default()));
    let mut s = p.s;
    let reason = command(CommandId::StartReview).disabled_reason(&s);
    assert_eq!(
        reason.as_deref(),
        review::git_reason(Some(&GitStatus::Unknown(UnknownReason::GitNotFound)))
    );
    s.dispatch(UiAction::StartReview);
    assert!(!s.in_review());
    assert_eq!(s.toasts.last().map(|t| t.text.as_str()), reason.as_deref());
    // Not a repository either.
    let workspace = ws(&s).id;
    s.handle_event(AppEvent::Git {
        workspace,
        status: GitStatus::NotARepo,
    });
    assert!(
        command(CommandId::StartReview)
            .disabled_reason(&s)
            .is_some()
    );
}

/// R4: a DBML document has no git base.
#[test]
fn a_dbml_document_says_reviews_need_a_migrations_project() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("shop.dbml");
    std::fs::write(&path, "Table users {\n  id int [pk]\n}\n").unwrap();
    let mut services = Services::fake(
        rt.handle().clone(),
        EngineStatus::NotRunning {
            detail: "none".into(),
        },
        Arc::new(RealBuildRunner {
            session_id: uuid::Uuid::nil(),
        }),
    );
    services.open_options = OpenOptions {
        home: Some(tmp.path().to_path_buf()),
    };
    let mut s = AppState::new(services, Prefs::default());
    s.dispatch(UiAction::CreateDbml {
        path,
        dialect: Dialect::PostgreSql,
    });
    assert!(s.run_until(WAIT, |s| {
        s.workspace
            .as_ref()
            .is_some_and(|w| w.dbml.job.is_none() && w.schema.is_some())
    }));
    assert_eq!(
        command(CommandId::StartReview)
            .disabled_reason(&s)
            .as_deref(),
        Some(review::NEEDS_PROJECT)
    );
}

/// KTD15: never started over a modal dialog (such as the diff preview);
/// history and the review exclude each other.
#[test]
fn the_review_waits_for_dialogs_and_history() {
    let (p, git) = project_with_base(base_without_audit);
    let mut s = p.s;
    s.dialog = Some(Dialog::message("Diff", "a dialog is open"));
    assert_eq!(
        command(CommandId::StartReview)
            .disabled_reason(&s)
            .as_deref(),
        Some(review::CLOSE_DIALOG_FIRST)
    );
    s.dispatch(UiAction::StartReview);
    assert!(!s.in_review());
    s.dialog = None;
    start(&mut s);
    assert_eq!(s.history_entry_reason(), Some(review::REVIEW_OPEN));
    s.dispatch(UiAction::OpenHistoryAtEnd);
    assert!(!s.in_history(), "history waits for the review");
    s.dispatch(UiAction::ExitReview);
    assert_eq!(git.calls(ReviewOp::Load), 1);
}

// ------------------------------------------------------------ AE5, R10, R12

/// AE5 (R10, R12): a migration on disk that is not built shows "1
/// migration not built yet" with Rebuild; dragging a table changes
/// nothing; the SchemaHouse files are byte-identical after exit.
#[test]
fn ae5_an_unbuilt_migration_warns_and_dragging_changes_nothing() {
    let (p, _git) = project_with_base(base_without_audit);
    let mut s = p.s;
    write_unit(
        &p.dir,
        "20240101090004_coupons",
        "CREATE TABLE coupons (id INTEGER PRIMARY KEY);",
    );
    s.inspect(false);
    assert!(s.run_until(WAIT, |s| ws(s).pending_new.is_some()));
    let before = file_bytes(&p.dir);
    let doc = ws(&s).doc.clone();
    start(&mut s);
    let notices: Vec<String> = session(&s)
        .comparison()
        .unwrap()
        .review()
        .notices()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        notices
            .iter()
            .any(|n| n.starts_with("1 migration not built yet")),
        "{notices:?}"
    );
    assert_eq!(
        command(CommandId::RunNewMigrations).disabled_reason(&s),
        None
    );
    s.dispatch(UiAction::CanvasDoc(DocCommand::MoveTables {
        moves: vec![(q("accounts"), 900, 900)],
    }));
    s.tick(Instant::now() + Duration::from_secs(5));
    assert_eq!(ws(&s).doc, doc, "dragging changes nothing");
    s.dispatch(UiAction::ExitReview);
    s.tick(Instant::now() + Duration::from_secs(5));
    assert_eq!(file_bytes(&p.dir), before, "nothing written");

    // On screen: the warning and its Rebuild button.
    start(&mut s);
    let mut h = support::app_harness(
        SchemaHouseApp::with_state(s),
        eframe::egui::vec2(1280.0, 800.0),
    );
    h.run();
    assert!(
        h.query_by_label_contains("1 migration not built yet")
            .is_some(),
        "drift warning shown"
    );
    h.get_by_label("Run new migrations");
}

/// R12: every doc-editing action is a no-op during a review (sidebar,
/// inspector, palette commands, AI arrange, autosave), and the commands
/// say why. A pending edit made before the review is saved when it starts.
#[test]
fn doc_editing_actions_are_no_ops_during_a_review() {
    let (p, _git) = project_with_base(base_without_audit);
    let mut s = p.s;
    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(q("orders"), 4000, 4000)],
    }));
    assert!(ws(&s).autosave.is_dirty());
    start(&mut s);
    assert!(
        !ws(&s).autosave.is_dirty(),
        "the pending edit was saved first"
    );
    let toml = std::fs::read(p.dir.join("schemahouse.toml")).unwrap();
    assert!(String::from_utf8_lossy(&toml).contains("4000"));
    let doc = ws(&s).doc.clone();
    let undo = ws(&s).history.undo_len();
    for id in [
        CommandId::Undo,
        CommandId::Redo,
        CommandId::Save,
        CommandId::ArrangeAll,
        CommandId::AddNote,
        CommandId::AiArrange,
    ] {
        assert_eq!(
            command(id).disabled_reason(&s).as_deref(),
            Some(review::READ_ONLY),
            "{id:?}"
        );
    }
    for a in [
        UiAction::Doc(DocCommand::MoveTables {
            moves: vec![(q("orders"), 0, 0)],
        }),
        UiAction::CanvasDoc(DocCommand::MoveTables {
            moves: vec![(q("orders"), 1, 1)],
        }),
        UiAction::Undo,
        UiAction::Redo,
        UiAction::SaveNow,
        UiAction::AddNote,
        UiAction::AiArrange,
        UiAction::Arrange(sh_layout::LayoutScope::All),
        UiAction::FocusOn(q("orders")),
    ] {
        s.dispatch(a.clone());
        assert_eq!(
            s.toasts.last().map(|t| t.text.as_str()),
            Some(review::READ_ONLY),
            "{a:?}"
        );
    }
    s.tick(Instant::now() + Duration::from_secs(10));
    assert!(s.arrange.is_none());
    assert!(!s.export.open);
    assert_eq!(ws(&s).doc, doc);
    assert_eq!(ws(&s).history.undo_len(), undo);
    assert_eq!(std::fs::read(p.dir.join("schemahouse.toml")).unwrap(), toml);
}

// ------------------------------------------------------------ AE4, AE8, F3

/// AE4 (R7, F3): a base without a snapshot names the commit, shows the
/// head with no highlights, and offers "Choose another base" and "Exit
/// review", not "Retry".
#[test]
fn ae4_a_base_without_a_snapshot_shows_no_highlights() {
    let (p, git) = project_with_base(base_without_audit);
    let mut s = p.s;
    git.set_load(Err(BaseError::NoSnapshot { commit: oid('3') }));
    start(&mut s);
    let e = session(&s).failure().expect("failed");
    let text = review::failure_text(e);
    assert!(text.contains("333333333333"), "{text}");
    assert!(text.contains("no SchemaHouse snapshot"), "{text}");
    assert!(!review::offers_retry(e));
    assert_eq!(
        ws(&s).shown().unwrap().0,
        ws(&s).schema.as_ref().unwrap(),
        "the head diagram, unmarked"
    );
    assert_eq!(
        session(&s).export_block_reason(),
        Some(review::NO_COMPARISON)
    );
    assert_eq!(git.calls(ReviewOp::Staleness), 0);

    let mut h = support::app_harness(
        SchemaHouseApp::with_state(s),
        eframe::egui::vec2(1280.0, 800.0),
    );
    h.run();
    assert!(h.query_by_label_contains("333333333333").is_some());
    h.get_by_label(review::CHOOSE_ANOTHER_BASE);
    // The overlay's and the bar's.
    assert_eq!(h.query_all_by_label(review::EXIT_REVIEW).count(), 2);
    assert!(h.query_by_label(review::RETRY).is_none());
}

/// AE8 (R9): an object not available locally suggests fetching it with
/// the developer's git tool; Retry is offered and loads again.
#[test]
fn ae8_a_base_not_available_locally_suggests_fetching() {
    let (p, git) = project_with_base(base_without_audit);
    let mut s = p.s;
    let ok = git.answers().load.clone();
    git.set_load(Err(BaseError::NotLocal {
        what: "schemahouse.snapshot.json".into(),
    }));
    start(&mut s);
    let e = session(&s).failure().expect("failed");
    assert!(
        review::failure_text(e).contains("fetch it with your git tool"),
        "{}",
        review::failure_text(e)
    );
    assert!(review::offers_retry(e));
    git.set_load(ok);
    s.dispatch(UiAction::RetryReview);
    settle(&mut s);
    assert!(session(&s).comparison().is_some());
    assert_eq!(git.calls(ReviewOp::Load), 2);
}

// ------------------------------------------------------------ picker

fn refs(n: usize) -> Vec<RefInfo> {
    (0..n)
        .map(|i| {
            let (name, kind) = match i % 3 {
                0 => (format!("refs/heads/feature/{i}"), RefKind::Branch),
                1 => (format!("refs/remotes/origin/feature/{i}"), RefKind::Remote),
                _ => (format!("refs/tags/v{i}"), RefKind::Tag),
            };
            RefInfo {
                name: FullRefName::parse(&name).unwrap(),
                kind,
                commit: oid('4'),
            }
        })
        .collect()
}

/// R2, KTD4: "Change base" reopens the picker over a shown review; typing
/// filters a 5,000-ref list; `master^{/add}` shows the KTD4 reason inline
/// and makes no git call; a listed ref loads that base.
#[test]
fn the_picker_filters_refs_and_checks_typed_text_without_git() {
    let (p, git) = project_with_base(base_without_audit);
    let mut s = p.s;
    git.set_refs(Ok(refs(5_000)));
    start(&mut s);
    s.dispatch(UiAction::ChangeReviewBase);
    assert!(s.run_until(WAIT, |s| matches!(
        session(s).picker().map(|p| &p.refs),
        Some(picker::RefList::Ready(_))
    )));
    let all = session(&s).picker().unwrap().rows().len();
    assert_eq!(all, 5_000 + 3, "three group headings");
    s.dispatch(UiAction::SetReviewPickerQuery("feature/12".into()));
    let rows = session(&s).picker().unwrap().rows();
    assert!(rows.len() < 100 && rows.len() > 2, "{}", rows.len());
    let calls = (
        git.calls(ReviewOp::Load),
        git.calls(ReviewOp::Resolve),
        git.calls(ReviewOp::Refs),
    );
    s.dispatch(UiAction::ChooseReviewBase(BaseChoice::Typed {
        input: "master^{/add}".into(),
        mode: BaseMode::MergeBase,
    }));
    let picker = session(&s).picker().expect("still open");
    assert!(picker.typed_error.is_some(), "the reason shows inline");
    assert_eq!(
        (
            git.calls(ReviewOp::Load),
            git.calls(ReviewOp::Resolve),
            git.calls(ReviewOp::Refs)
        ),
        calls,
        "no git call"
    );
    let full_name = FullRefName::parse("refs/tags/v2").unwrap();
    s.dispatch(UiAction::ChooseReviewBase(BaseChoice::Ref {
        full_name: full_name.clone(),
        mode: BaseMode::Tip,
    }));
    assert!(session(&s).picker().is_none());
    settle(&mut s);
    assert_eq!(
        git.choices(ReviewOp::Load).last(),
        Some(&BaseChoice::Ref {
            full_name,
            mode: BaseMode::Tip
        })
    );

    // On screen.
    s.dispatch(UiAction::ChangeReviewBase);
    assert!(s.run_until(WAIT, |s| matches!(
        session(s).picker().map(|p| &p.refs),
        Some(picker::RefList::Ready(_))
    )));
    let mut h = support::app_harness(
        SchemaHouseApp::with_state(s),
        eframe::egui::vec2(1280.0, 800.0),
    );
    h.run();
    h.get_by_label(picker::group_label(RefKind::Branch));
}

/// R2, KTD5: with no default branch the picker is the first screen;
/// closing it ends the review.
#[test]
fn no_default_branch_opens_the_picker_first() {
    let (p, git) = project_with_base(base_without_audit);
    let mut s = p.s;
    git.set_load(Err(BaseError::NoDefaultBranch));
    git.set_refs(Ok(refs(3)));
    start(&mut s);
    assert!(matches!(session(&s).phase(), ReviewPhase::Picking));
    let message = session(&s).picker().unwrap().message.clone();
    assert_eq!(
        message.as_deref(),
        Some("No default branch found; choose a base")
    );
    s.dispatch(UiAction::CloseReviewPicker);
    assert!(!s.in_review());
}

// ------------------------------------------------------------ lifecycle

/// The next review job result, without handling it (other events are
/// handled).
fn next_review_event(s: &mut AppState) -> AppEvent {
    loop {
        let e = s.next_event(WAIT).expect("an event");
        if matches!(e, AppEvent::Review { .. }) {
            return e;
        }
        s.handle_event(e);
    }
}

/// KTD15: a base result arriving after the developer switched base, or
/// after the project closed, is dropped; exiting cancels the in-flight
/// call.
#[test]
fn stale_results_are_dropped_and_exit_cancels() {
    let (p, git) = project_with_base(base_without_audit);
    let mut s = p.s;
    s.dispatch(UiAction::StartReview);
    let old = next_review_event(&mut s);
    // The developer switched base meanwhile.
    git.block(ReviewOp::Load);
    s.dispatch(UiAction::ChooseReviewBase(BaseChoice::Typed {
        input: "v1".into(),
        mode: BaseMode::Tip,
    }));
    s.handle_event(old);
    assert!(
        matches!(session(&s).phase(), ReviewPhase::Loading),
        "the old result was dropped"
    );
    // Exiting cancels the blocked call.
    // The second load is waiting in the fake.
    assert!(s.run_until(WAIT, |_| git.calls(ReviewOp::Load) == 2));
    let token = git.tokens().last().cloned().unwrap();
    assert!(!token.is_cancelled());
    s.dispatch(UiAction::ExitReview);
    assert!(token.is_cancelled());
    git.release(ReviewOp::Load);

    // A result for a closed project is dropped too.
    start(&mut s);
    git.set_staleness(Staleness::Fresh);
    s.dispatch(UiAction::ExitReview);
    s.dispatch(UiAction::StartReview);
    let late = next_review_event(&mut s);
    s.close_workspace();
    s.handle_event(late);
    assert!(s.workspace.is_none() && !s.in_review());
}

/// KTD15: a rebuild Apply recomputes the review locally, keeps a declined
/// rename and does not rerun the staleness job.
#[test]
fn a_rebuild_apply_recomputes_and_keeps_a_declined_rename() {
    let (p, git) = project_with_base(base_with_users);
    let mut s = p.s;
    start(&mut s);
    let c = session(&s).comparison().unwrap();
    assert!(
        c.review()
            .accepted()
            .renames
            .contains(&(q("users"), q("accounts"))),
        "the suggestion starts accepted"
    );
    s.dispatch(UiAction::SetReviewRename {
        from: q("users"),
        to: q("accounts"),
        accepted: false,
    });
    assert!(
        session(&s)
            .comparison()
            .unwrap()
            .review()
            .accepted()
            .renames
            .is_empty()
    );
    let stale_calls = git.calls(ReviewOp::Staleness);
    let loads = git.calls(ReviewOp::Load);

    // A new migration, run and applied during the review.
    write_unit(
        &p.dir,
        "20240101090004_coupons",
        "CREATE TABLE coupons (id INTEGER PRIMARY KEY);",
    );
    s.inspect(false);
    assert!(s.run_until(WAIT, |s| ws(s).pending_new.is_some()));
    s.dispatch(UiAction::RunNewMigrations);
    assert!(s.run_until(WAIT, |s| {
        s.dialog
            .as_ref()
            .is_some_and(|d| d.kind() == "diff_preview")
    }));
    assert!(s.in_review(), "the diff preview opens on top of the review");
    let accepted = match s.dialog.as_ref() {
        Some(Dialog::DiffPreview(d)) => d.accepted.clone(),
        _ => unreachable!(),
    };
    s.dispatch(UiAction::ApplyUpdate(accepted));
    assert!(s.run_until(WAIT, |s| {
        let w = ws(s);
        !w.applying
            && !w.build.is_busy()
            && w.snapshot
                .as_ref()
                .is_some_and(|snap| snap.schema.tables.contains_key(&q("coupons")))
    }));
    s.tick(Instant::now());
    let c = session(&s).comparison().expect("still shown");
    assert!(
        c.review().changes().added_tables.contains(&q("coupons")),
        "recomputed with the new head"
    );
    assert!(
        c.review().accepted().renames.is_empty(),
        "the rename stays declined"
    );
    assert_eq!(
        git.calls(ReviewOp::Staleness),
        stale_calls,
        "no new staleness job"
    );
    assert_eq!(git.calls(ReviewOp::Load), loads, "no new load");
}

/// KTD15: when focus comes back and the base ref moved, the review says
/// "Base moved" and offers Refresh; nothing recomputes and copy/export
/// wait until Refresh. A HEAD switch to another branch does the same, and
/// after Refresh the header names the new branch.
#[test]
fn a_moved_base_or_head_waits_for_refresh() {
    let (p, git) = project_with_base(base_without_audit);
    let mut s = p.s;
    start(&mut s);
    // Nothing moved: no notice.
    s.check_review_base();
    assert!(s.run_until(WAIT, |_| git.calls(ReviewOp::Resolve) == 1));
    s.run_until(Duration::from_millis(300), |_| false);
    assert!(!session(&s).comparison().unwrap().moved());

    // The base ref moved.
    git.set_resolve(Some(Ok(facts('5', "feature/audit"))));
    s.check_review_base();
    assert!(s.run_until(WAIT, |s| session(s).comparison().unwrap().moved()));
    assert_eq!(
        session(&s).export_block_reason(),
        Some(review::REFRESH_FIRST)
    );
    assert_eq!(git.calls(ReviewOp::Load), 1, "nothing recomputes");
    s.dispatch(UiAction::RefreshReview);
    settle(&mut s);
    assert!(!session(&s).comparison().unwrap().moved());
    assert_eq!(git.calls(ReviewOp::Load), 2);

    // HEAD switched to another branch.
    git.set_resolve(Some(Ok(facts('1', "feature/other"))));
    s.check_review_base();
    assert!(s.run_until(WAIT, |s| session(s).comparison().unwrap().moved()));
    let mut moved = review_base(base_without_audit(&head_snapshot(&s)));
    moved.head.branch = Some("feature/other".into());
    git.set_load(Ok(moved));
    git.set_resolve(None);
    s.dispatch(UiAction::RefreshReview);
    settle(&mut s);
    let h = session(&s).comparison().unwrap().review().header().clone();
    assert_eq!(
        plain_text(&h.head_segments()),
        "working copy of feature/other"
    );
    assert_eq!(session(&s).export_block_reason(), None);
}

/// R8, KTD8: copy and export wait for the staleness check, and are on
/// after `Fresh`, `Stale` or `NotChecked`. The result is cached per base
/// commit, so loading the same base again checks nothing.
#[test]
fn copy_and_export_wait_for_the_staleness_check() {
    for staleness in [
        Staleness::Fresh,
        Staleness::Stale {
            missing: 2,
            differing: 0,
            extra: 0,
            settings_differ: false,
        },
        Staleness::NotChecked {
            reason: "unknown adapter".into(),
        },
    ] {
        let (p, git) = project_with_base(base_without_audit);
        let mut s = p.s;
        git.set_staleness(staleness.clone());
        git.block(ReviewOp::Staleness);
        s.dispatch(UiAction::StartReview);
        assert!(s.run_until(WAIT, |s| session(s).comparison().is_some()));
        assert_eq!(
            session(&s).export_block_reason(),
            Some(review::CHECKING_BASE)
        );
        git.release(ReviewOp::Staleness);
        settle(&mut s);
        assert_eq!(session(&s).export_block_reason(), None, "{staleness:?}");
        let notices = session(&s)
            .comparison()
            .unwrap()
            .review()
            .notices()
            .to_vec();
        match &staleness {
            Staleness::Fresh => assert!(notices.is_empty(), "{notices:?}"),
            other => assert_eq!(
                notices.first().map(ToString::to_string),
                other.notice(),
                "the warning reaches the review"
            ),
        }
        s.dispatch(UiAction::RetryReview);
        settle(&mut s);
        assert_eq!(git.calls(ReviewOp::Staleness), 1, "cached per base commit");
    }
}

/// R12: exit restores the viewport and the selection of entry.
#[test]
fn exit_restores_the_view_and_the_selection() {
    let (p, _git) = project_with_base(base_without_audit);
    let mut h = support::app_harness(
        SchemaHouseApp::with_state(p.s),
        eframe::egui::vec2(1280.0, 800.0),
    );
    h.run();
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(q("orders")));
    h.run();
    h.state_mut().canvas.zoom_to(0.5);
    h.run();
    let view = h.state().canvas.view_rect();
    h.state_mut().state.dispatch(UiAction::StartReview);
    h.run();
    settle(&mut h.state_mut().state);
    h.run();
    assert_eq!(session(&h.state().state).saved_view(), Some(view));
    h.state_mut().canvas.zoom_to(2.0);
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(q("accounts")));
    h.run();
    h.state_mut().state.dispatch(UiAction::ExitReview);
    assert!(
        h.state()
            .state
            .canvas_requests
            .contains(&CanvasRequest::RestoreView(view))
    );
    h.run();
    assert_eq!(h.state().canvas.view_rect(), view, "view restored");
    assert_eq!(h.state().state.sidebar.selected, Some(q("orders")));
    assert!(h.state().canvas.selection().contains(&q("orders")));
}

/// U9 (R13, R14): the whole canvas draws the review's marks, ghost and
/// legend while it is shown, and none of them after exit.
#[test]
fn the_canvas_draws_the_review_marks_until_exit() {
    let (p, _git) = project_with_base(base_without_audit);
    let mut h = support::app_harness(
        SchemaHouseApp::with_state(p.s),
        eframe::egui::vec2(1280.0, 800.0),
    );
    h.run();
    h.state_mut().state.dispatch(UiAction::StartReview);
    h.run();
    settle(&mut h.state_mut().state);
    h.run();
    h.get_by_label("audit_log: + added");
    h.get_by_label("legacy_sessions: - removed");
    h.get_by_label(schemahouse::canvas::REVIEW_LEGEND);
    let ghost = h
        .state()
        .canvas
        .review_look(&q("legacy_sessions"))
        .expect("the ghost is drawn");
    assert!(ghost.ghost);
    h.state_mut().state.dispatch(UiAction::ExitReview);
    h.run();
    assert!(h.query_by_label("audit_log: + added").is_none());
    assert!(
        h.query_by_label(schemahouse::canvas::REVIEW_LEGEND)
            .is_none()
    );
    let geometry = h.state().canvas.geometry().unwrap();
    assert!(geometry.table(&q("legacy_sessions")).is_none(), "no ghost");
}

/// The git chip's own calls are unchanged by a review session.
#[test]
fn a_review_adds_no_chip_calls() {
    let (p, _git) = project_with_base(base_without_audit);
    let mut s = p.s;
    let calls = p.chip.calls();
    start(&mut s);
    s.check_review_base();
    s.run_until(Duration::from_millis(300), |_| false);
    s.dispatch(UiAction::ExitReview);
    assert_eq!(p.chip.calls(), calls);
}

// ------------------------------------------------------------ real git

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Git 2.44 or later is installed.
fn git_ok() -> bool {
    let Ok(out) = Command::new("git").arg("--version").output() else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut nums = text
        .split_whitespace()
        .nth(2)
        .unwrap_or("")
        .split('.')
        .map(|n| n.parse::<u32>().unwrap_or(0));
    let (major, minor) = (nums.next().unwrap_or(0), nums.next().unwrap_or(0));
    (major, minor) >= (2, 44)
}

/// R1, R2, R24 with the real git: a snapshot committed on `trunk` (not a
/// default branch name, so the picker comes first) and a branch whose
/// working copy adds `audit_log`.
#[test]
fn real_git_review_against_a_trunk_branch() {
    if !git_ok() {
        eprintln!("skipped: git 2.44 or later is not installed");
        return;
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    let dir = root.join("db/migrations");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(root.join(".env"), "DATABASE_URL=sqlite:db/app.sqlite3\n").unwrap();
    for (stem, sql) in &UNITS[..2] {
        write_unit(&dir, stem, sql);
    }
    git(&root, &["init", "-q", "-b", "trunk"]);
    git(&root, &["config", "user.email", "dev@example.invalid"]);
    git(&root, &["config", "user.name", "Dev"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    // The first build writes the SchemaHouse files.
    let s = open_state(
        &rt,
        tmp.path(),
        &dir,
        Arc::new(RealGit::default()),
        Arc::new(RealGit::default()),
    );
    drop(s);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "base"]);
    git(&root, &["checkout", "-q", "-b", "feature/audit"]);
    write_unit(&dir, UNITS[2].0, UNITS[2].1);

    let mut s = open_state(
        &rt,
        tmp.path(),
        &dir,
        Arc::new(RealGit::default()),
        Arc::new(RealGit::default()),
    );
    // The new migration: run and applied.
    if ws(&s).pending_new.is_some() {
        s.dispatch(UiAction::RunNewMigrations);
    }
    assert!(s.run_until(WAIT, |s| {
        s.dialog
            .as_ref()
            .is_some_and(|d| d.kind() == "diff_preview")
    }));
    let accepted = match s.dialog.as_ref() {
        Some(Dialog::DiffPreview(d)) => d.accepted.clone(),
        _ => unreachable!(),
    };
    s.dispatch(UiAction::ApplyUpdate(accepted));
    assert!(s.run_until(WAIT, |s| {
        let w = ws(s);
        !w.applying
            && !w.build.is_busy()
            && w.snapshot
                .as_ref()
                .is_some_and(|snap| snap.schema.tables.contains_key(&q("audit_log")))
    }));
    assert!(
        s.run_until(WAIT, |s| s.git_repo().is_some()),
        "the chip shows"
    );
    start(&mut s);
    assert!(matches!(session(&s).phase(), ReviewPhase::Picking));
    s.dispatch(UiAction::ChooseReviewBase(BaseChoice::Ref {
        full_name: FullRefName::parse("refs/heads/trunk").unwrap(),
        mode: BaseMode::MergeBase,
    }));
    settle(&mut s);
    let c = session(&s).comparison().unwrap_or_else(|| {
        panic!(
            "compared: {:?}",
            session(&s).failure().map(review::failure_text)
        )
    });
    assert_eq!(c.review().counts().tables_added, 1);
    assert_eq!(c.review().counts().tables_removed, 0);
    assert_eq!(
        plain_text(&c.review().header().head_segments()),
        "working copy of feature/audit"
    );
    assert_eq!(c.staleness(), Some(&Staleness::Fresh));
    let head = git(&root, &["rev-parse", "HEAD"]);
    assert_eq!(
        c.base().base.commit.as_str(),
        head.trim(),
        "merge-base = HEAD"
    );
}

// ------------------------------------------------------------ U13: header,
// change panel, review-aware views

/// An app harness on `s` with its review started and settled.
fn review_harness(mut s: AppState) -> egui_kittest::Harness<'static, SchemaHouseApp> {
    start(&mut s);
    let mut h = support::app_harness(
        SchemaHouseApp::with_state(s),
        eframe::egui::vec2(1400.0, 900.0),
    );
    h.run();
    h
}

fn review_of(s: &AppState) -> &sh_review::Review {
    session(s).comparison().expect("a comparison").review()
}

/// Covers AE2 (R17): unticking the rename in the panel shows `users` as a
/// ghost and `accounts` as added, and moves no table.
#[test]
fn ae2_unticking_the_rename_in_the_panel_shows_a_ghost_and_an_added_table() {
    let (p, _git) = project_with_base(base_with_users);
    let mut h = review_harness(p.s);
    let rects = |h: &egui_kittest::Harness<'_, SchemaHouseApp>| -> Vec<_> {
        let g = h.state().canvas.geometry().unwrap();
        ["accounts", "orders", "audit_log"]
            .iter()
            .map(|n| g.table(&q(n)).unwrap().rect)
            .collect()
    };
    let before = rects(&h);
    let candidate = review_of(&h.state().state).changes().rename_candidates[0].clone();
    let label = review::panel::rename_label(&candidate);
    assert_eq!(
        label,
        "Rename users → accounts (suggested: 100% of columns match)"
    );
    h.get_by_label(&label).click();
    h.run();
    let s = &h.state().state;
    assert!(review_of(s).accepted().renames.is_empty());
    assert_eq!(
        *review_of(s).table_state(&q("accounts")),
        sh_review::TableState::Added
    );
    assert!(h.state().canvas.review_look(&q("users")).unwrap().ghost);
    h.get_by_label("+ accounts (added)");
    h.get_by_label("- users (removed)");
    assert_eq!(rects(&h), before, "no table moved");
}

/// Covers AE6 (R11): the header shows the provenance notice.
#[test]
fn ae6_the_header_shows_the_provenance_notice() {
    let (p, _git) = project_with_base(|head| {
        let mut base = base_without_audit(head);
        base.provenance.executed = !head.provenance.executed;
        base
    });
    let h = review_harness(p.s);
    let notice = review_of(&h.state().state)
        .notices()
        .iter()
        .find(|n| matches!(n, sh_review::Notice::ProvenanceDiffers { .. }))
        .expect("a provenance notice")
        .to_string();
    assert!(notice.starts_with("The two sides were produced differently"));
    h.get_by_label(&notice);
}

/// R19, KTD17: "changed only" hides an unchanged table two hops away and
/// keeps a direct neighbour; a search matching the hidden table says so;
/// a selected table that becomes hidden is deselected.
#[test]
fn changed_only_hides_far_tables_and_search_reports_hidden_matches() {
    let (p, _git) = project_with_base(base_without_audit);
    let mut h = review_harness(p.s);
    h.state_mut()
        .state
        .dispatch(UiAction::SelectTable(q("orders")));
    h.run();
    assert!(h.state().canvas.selection().contains(&q("orders")));
    h.get_by_label(review::panel::CHANGED_ONLY).click();
    h.run();
    h.run();
    let s = &h.state().state;
    assert!(review_of(s).changed_only());
    let doc = ws(s).shown().unwrap().1;
    // `orders` → `accounts` ← `audit_log` (added): two hops away.
    assert!(doc.is_hidden(&q("orders")), "two hops away");
    assert!(!doc.is_hidden(&q("accounts")), "a direct neighbour");
    assert!(
        h.state()
            .canvas
            .geometry()
            .unwrap()
            .table(&q("orders"))
            .is_none()
    );
    assert!(
        !h.state().canvas.selection().contains(&q("orders")),
        "deselected"
    );
    assert_ne!(s.sidebar.selected, Some(q("orders")));

    h.state_mut().state.sidebar.search = "orders".into();
    h.run();
    h.get_by_label(&review::panel::hidden_matches_text(1));
    assert_eq!(
        review::panel::hidden_matches_text(1),
        "1 match hidden by the filter"
    );
    assert_eq!(
        review::panel::hidden_matches_text(2),
        "2 matches hidden by the filter"
    );

    // Off again: the table is back.
    h.get_by_label(review::panel::CHANGED_ONLY).click();
    h.run();
    assert!(
        !ws(&h.state().state)
            .shown()
            .unwrap()
            .1
            .is_hidden(&q("orders"))
    );
}

/// R18: selecting a panel entry pans to and selects its table; keyboard
/// Down then Enter does the same for the next entry, and Space toggles a
/// rename.
#[test]
fn panel_entries_select_their_table_by_pointer_and_keyboard() {
    let (p, _git) = project_with_base(base_without_audit);
    let mut h = review_harness(p.s);
    h.get_by_label("+ audit_log (added)").click();
    h.run();
    assert!(h.state().canvas.selection().contains(&q("audit_log")));
    assert_eq!(h.state().state.sidebar.selected, Some(q("audit_log")));

    h.get_by_label("+ audit_log (added)").focus();
    h.run();
    h.key_press(eframe::egui::Key::ArrowDown);
    h.run();
    h.key_press(eframe::egui::Key::Enter);
    h.run();
    assert!(
        h.state().canvas.selection().contains(&q("legacy_sessions")),
        "{:?}",
        h.state().canvas.selection()
    );
    let view = h.state().canvas.view_rect();
    let ghost = h
        .state()
        .canvas
        .geometry()
        .unwrap()
        .table(&q("legacy_sessions"))
        .unwrap()
        .rect;
    let center = eframe::egui::pos2(
        (ghost.min.x + ghost.max.x) / 2.0,
        (ghost.min.y + ghost.max.y) / 2.0,
    );
    assert!(view.contains(center), "panned to the ghost");
}

/// R17: Space on a rename entry unticks it.
#[test]
fn space_on_a_rename_entry_toggles_it() {
    let (p, _git) = project_with_base(base_with_users);
    let mut h = review_harness(p.s);
    let entry = "→ accounts (renamed from users, suggested)";
    h.get_by_label(entry).focus();
    h.run();
    h.key_press(eframe::egui::Key::Space);
    h.run();
    assert!(review_of(&h.state().state).accepted().renames.is_empty());
}

/// KTD15: search, the sidebar, the palette and the inspector see the
/// ghost; after exit they show the head again.
#[test]
fn views_show_the_review_scene_and_the_head_after_exit() {
    let (p, _git) = project_with_base(base_without_audit);
    let mut h = review_harness(p.s);
    h.state_mut().state.sidebar.search = "legacy".into();
    h.run();
    let matches = h.state().state.search_matches().unwrap();
    assert_eq!(
        matches.into_iter().collect::<Vec<_>>(),
        vec![q("legacy_sessions")]
    );
    h.state_mut().state.palette.query = "legacy".into();
    let hits = schemahouse::app::palette::results(&h.state().state);
    assert_eq!(hits.tables.len(), 1);
    // The sidebar row, then the inspector with the base columns, read-only.
    h.get_by_label("legacy_sessions").click();
    h.run();
    assert_eq!(h.state().state.sidebar.selected, Some(q("legacy_sessions")));
    h.get_by_label("Table legacy_sessions");
    h.get_by_label(review::GHOST_NOTE);
    assert!(h.query_by_label_contains("session_token").is_some());
    let tables = |h: &egui_kittest::Harness<'_, SchemaHouseApp>| {
        ws(&h.state().state).shown().unwrap().0.tables.len()
    };
    assert_eq!(tables(&h), 4, "the head's three tables and the ghost");

    h.state_mut().state.dispatch(UiAction::ExitReview);
    h.run();
    let s = &h.state().state;
    assert!(
        s.search_matches().unwrap().is_empty(),
        "no ghost after exit"
    );
    assert!(schemahouse::app::palette::results(s).tables.is_empty());
    assert_eq!(tables(&h), 3);
    assert_eq!(s.sidebar.selected, None, "the ghost is not inspected");
    h.get_by_label_contains("3 tables");
}

/// KTD12: a ref name with U+202E renders in the header as visible
/// `\u{202E}`.
#[test]
fn the_header_escapes_a_bidi_control_in_the_ref_name() {
    let git = FakeReviewGit::default();
    let p = open_project(
        FakeGit::new(repo_status("feature/audit")),
        Arc::new(git.clone()),
    );
    let mut base = review_base(base_without_audit(&head_snapshot(&p.s)));
    base.base.label = "ma\u{202E}in".into();
    git.set_load(Ok(base));
    git.set_staleness(Staleness::Fresh);
    let h = review_harness(p.s);
    h.get_by_label("Base: ma\\u{202E}in (merge-base 111111111111)");
}

/// Escape clears the search before it exits the review.
#[test]
fn escape_closes_search_before_it_exits_the_review() {
    let (p, _git) = project_with_base(base_without_audit);
    let mut h = review_harness(p.s);
    h.state_mut().state.sidebar.search = "orders".into();
    h.run();
    h.key_press(eframe::egui::Key::Escape);
    h.run();
    assert!(h.state().state.sidebar.search.is_empty());
    assert!(h.state().state.in_review());
    h.key_press(eframe::egui::Key::Escape);
    h.run();
    assert!(!h.state().state.in_review());
}

// ------------------------------------------------------------ U10: copy and export
// (R20, R22, R23; F1, AE3, AE7; KTD13, KTD17)

/// The text the last frame put on the clipboard.
fn copied(h: &egui_kittest::Harness<'_, SchemaHouseApp>) -> Option<String> {
    h.output()
        .platform_output
        .commands
        .iter()
        .find_map(|c| match c {
            eframe::egui::OutputCommand::CopyText(t) => Some(t.clone()),
            _ => None,
        })
}

/// Clicks the header's "Copy Markdown" and returns what it copied.
fn copy_markdown(h: &mut egui_kittest::Harness<'_, SchemaHouseApp>) -> String {
    h.get_by_label(command(CommandId::CopyReviewMarkdown).label)
        .click();
    // The click's frame dispatches the copy, a job renders the Markdown.
    h.step();
    assert!(
        h.state_mut()
            .state
            .run_until(WAIT, |s| !session(s).output_busy()),
        "the Markdown job finished"
    );
    h.step();
    let text = copied(h).expect("the Markdown was copied");
    h.run();
    text
}

fn script_save(s: &mut AppState, path: &Path) {
    s.services.dialogs = Box::new(ScriptedDialogs {
        saves: std::sync::Mutex::new(vec![path.to_path_buf()].into()),
        ..Default::default()
    });
}

/// Opens the export dialog of the review and writes `format` to `path`.
fn export_review(s: &mut AppState, format: ExportFormat, path: &Path) -> Vec<u8> {
    s.dispatch(UiAction::OpenExport);
    assert!(
        s.export.open,
        "the dialog opened: {:?}",
        s.toasts.last().map(|t| &t.text)
    );
    s.export.format = format;
    script_save(s, path);
    ExportDialog::export(s, &BTreeSet::new());
    assert!(s.export.busy, "export started: {:?}", s.export.error);
    assert!(s.run_until(WAIT, |s| !s.export.busy));
    assert_eq!(s.export.error, None);
    std::fs::read(path).unwrap()
}

/// Waits for the PNG size check and returns its result.
fn measure(s: &mut AppState) -> Result<(u32, u32), String> {
    ExportDialog::check_size(s, &BTreeSet::new());
    assert!(s.run_until(WAIT, |s| {
        s.export.size.as_ref().is_some_and(|c| c.result.is_some())
    }));
    s.export.size.clone().unwrap().result.unwrap()
}

/// Covers F1 (R20): copying the Markdown twice gives identical text equal
/// to `sh-review`'s, and "Save Markdown" writes exactly those bytes (LF,
/// no BOM), even on Windows.
#[test]
fn f1_copy_markdown_twice_and_save_the_same_bytes() {
    let (p, _git) = project_with_base(base_without_audit);
    let out = p.dir.join("..").join("review.md");
    let mut h = review_harness(p.s);
    let first = copy_markdown(&mut h);
    let second = copy_markdown(&mut h);
    assert_eq!(first, second);
    assert_eq!(first, sh_review::markdown(review_of(&h.state().state)));
    assert!(first.starts_with("## Schema review\n"), "{first}");

    let s = &mut h.state_mut().state;
    script_save(s, &out);
    s.dispatch(UiAction::SaveReviewMarkdown);
    assert!(s.run_until(WAIT, |s| !session(s).output_busy()));
    let bytes = std::fs::read(&out).expect("the Markdown file was written");
    assert_eq!(bytes, first.as_bytes());
    assert!(!bytes.contains(&b'\r'), "LF line endings");
    assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]), "no BOM");
    assert!(
        s.toasts.last().is_some_and(|t| t.text.starts_with("Saved")),
        "{:?}",
        s.toasts.last().map(|t| &t.text)
    );
}

/// Covers AE3 (R8, R23): with a stale base the exported SVG carries the
/// warning in its legend, and is `sh-review`'s image for the default scope.
#[test]
fn ae3_a_stale_base_puts_the_warning_in_the_exported_svg() {
    let (p, git) = project_with_base(base_without_audit);
    git.set_staleness(Staleness::Stale {
        missing: 2,
        differing: 0,
        extra: 0,
        settings_differ: false,
    });
    let out = p.dir.join("..").join("review.svg");
    let mut s = p.s;
    start(&mut s);
    assert_eq!(s.export.review_scope, ImageScope::ChangedAndNeighbours);
    let svg = String::from_utf8(export_review(&mut s, ExportFormat::Svg, &out)).unwrap();
    assert!(
        svg.contains("Base snapshot is stale: 2 migrations at this commit are not in it"),
        "{svg}"
    );
    let expected = sh_review::review_svg(
        review_of(&s),
        ImageScope::ChangedAndNeighbours,
        &SvgOptions::default(),
    );
    assert_eq!(svg, expected);
    assert!(s.toasts.iter().any(|t| t.text.starts_with("Exported")));
}

/// R19, R23, KTD13: with no changes the image is the legend alone, as SVG
/// and as PNG.
#[test]
fn an_export_with_no_changes_is_the_legend_alone() {
    let (p, _git) = project_with_base(Snapshot::clone);
    let dir = p.dir.join("..");
    let mut s = p.s;
    start(&mut s);
    assert!(review_of(&s).is_empty());
    let svg =
        String::from_utf8(export_review(&mut s, ExportFormat::Svg, &dir.join("e.svg"))).unwrap();
    assert!(svg.contains(sh_review::NO_SCHEMA_CHANGES), "{svg}");
    for table in ["accounts", "orders", "audit_log"] {
        assert!(!svg.contains(table), "{table} is not drawn");
    }
    let png = export_review(&mut s, ExportFormat::Png, &dir.join("e.png"));
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
}

/// R23: an oversized whole-diagram PNG at 4x is refused with the export
/// dialog's "too large" message before anything is rendered or a file is
/// asked for; the default scope (changed tables and neighbours) fits.
#[test]
fn an_oversized_whole_review_png_is_refused_before_rendering() {
    let (p, _git) = project_with_base(base_without_audit);
    let out = p.dir.join("..").join("huge.png");
    let mut s = p.s;
    // `orders` is two hops from every change: far away (to the left, as the
    // ghost is placed right of the diagram), and only in the whole diagram.
    s.dispatch(UiAction::Doc(DocCommand::MoveTables {
        moves: vec![(q("orders"), -10_000, 0)],
    }));
    start(&mut s);
    s.dispatch(UiAction::OpenExport);
    s.export.format = ExportFormat::Png;
    s.export.scale = PngScale::X4;
    s.export.review_scope = ImageScope::Whole;
    let msg = measure(&mut s).unwrap_err();
    assert!(msg.contains("PNG too large"), "{msg}");
    script_save(&mut s, &out);
    ExportDialog::export(&mut s, &BTreeSet::new());
    assert!(!s.export.busy, "blocked before asking for a file");
    assert_eq!(s.export.error.as_deref(), Some(msg.as_str()));
    assert!(!out.exists());

    s.export.review_scope = ImageScope::ChangedAndNeighbours;
    s.export.error = None;
    let r = measure(&mut s);
    assert!(r.is_ok(), "{r:?}");
}

/// KTD17 (R19, R23): "changed only" is a view filter: a whole-diagram
/// export still draws the unchanged table two hops away, and the default
/// scope gives the same bytes with the filter on or off.
#[test]
fn changed_only_never_changes_the_exported_image() {
    let (p, _git) = project_with_base(base_without_audit);
    let dir = p.dir.join("..");
    let mut s = p.s;
    start(&mut s);
    let off = export_review(&mut s, ExportFormat::Svg, &dir.join("off.svg"));
    s.dispatch(UiAction::SetReviewChangedOnly(true));
    assert!(review_of(&s).changed_only());
    let on = export_review(&mut s, ExportFormat::Svg, &dir.join("on.svg"));
    assert_eq!(on, off, "the default scope ignores the filter");
    assert!(!String::from_utf8_lossy(&on).contains("orders"));

    s.export.review_scope = ImageScope::Whole;
    let whole = export_review(&mut s, ExportFormat::Svg, &dir.join("whole.svg"));
    assert!(
        String::from_utf8_lossy(&whole).contains("orders"),
        "the whole diagram includes the table the filter hides"
    );
}

/// R8, KTD8 (shared with U8): while the staleness check runs, copy, save
/// and export are off with the reason, and the actions do nothing.
#[test]
fn copy_and_export_are_off_while_the_base_is_checked() {
    let (p, git) = project_with_base(base_without_audit);
    let out = p.dir.join("..").join("early.md");
    let mut s = p.s;
    git.block(ReviewOp::Staleness);
    s.dispatch(UiAction::StartReview);
    let shown = s.run_until(WAIT, |s| session(s).comparison().is_some());
    let reasons: Vec<_> = [
        CommandId::CopyReviewMarkdown,
        CommandId::SaveReviewMarkdown,
        CommandId::Export,
    ]
    .into_iter()
    .map(|id| command(id).disabled_reason(&s))
    .collect();
    script_save(&mut s, &out);
    let mut toasts = Vec::new();
    for a in [
        UiAction::CopyReviewMarkdown,
        UiAction::SaveReviewMarkdown,
        UiAction::OpenExport,
    ] {
        s.dispatch(a);
        toasts.push(s.toasts.last().map(|t| t.text.clone()));
    }
    let busy = session(&s).output_busy();
    let opened = s.export.open;
    // Released before asserting, so a failure can't leave the job blocked.
    git.release(ReviewOp::Staleness);
    settle(&mut s);

    assert!(shown);
    let checking = Some(review::CHECKING_BASE.to_string());
    assert_eq!(reasons, vec![checking.clone(); 3]);
    assert_eq!(toasts, vec![checking; 3]);
    assert!(!busy, "no Markdown job");
    assert!(!opened, "the dialog stayed closed");
    assert!(!out.exists());

    for id in [
        CommandId::CopyReviewMarkdown,
        CommandId::SaveReviewMarkdown,
        CommandId::Export,
    ] {
        assert_eq!(command(id).disabled_reason(&s), None, "{id:?}");
    }
    s.dispatch(UiAction::ExitReview);
    assert_eq!(
        command(CommandId::CopyReviewMarkdown)
            .disabled_reason(&s)
            .as_deref(),
        Some(review::NOT_IN_REVIEW)
    );
}

/// R23: in a review the export dialog offers SVG and PNG with the review
/// scopes (changed tables and neighbours preselected), not SQL or DBML.
#[test]
fn the_review_export_dialog_offers_the_review_scopes() {
    let (p, _git) = project_with_base(base_without_audit);
    let mut s = p.s;
    start(&mut s);
    s.export.format = ExportFormat::Sql;
    s.dispatch(UiAction::OpenExport);
    assert_eq!(
        s.export.format,
        ExportFormat::Svg,
        "SQL is not a review export"
    );
    s.export.format = ExportFormat::Html;
    s.dispatch(UiAction::OpenExport);
    assert_eq!(
        s.export.format,
        ExportFormat::Svg,
        "HTML is not a review export"
    );
    let mut h = egui_kittest::Harness::builder()
        .with_size(eframe::egui::vec2(800.0, 600.0))
        .build_ui_state(
            |ui, s: &mut AppState| ExportDialog::ui(&ui.ctx().clone(), s, &BTreeSet::new(), 0),
            s,
        );
    h.run_steps(2);
    h.get_by_label(review::export::SCOPE_CHANGED);
    assert!(h.query_by_label("SQL").is_none());
    assert!(h.query_by_label("DBML").is_none());
    assert!(
        h.query_by_label("HTML").is_none(),
        "HTML is not a review export"
    );
    assert!(h.query_by_label_contains("Selected tables").is_none());
    h.get_by_label(review::export::SCOPE_WHOLE).click();
    h.run_steps(2);
    assert_eq!(h.state().export.review_scope, ImageScope::Whole);
}
