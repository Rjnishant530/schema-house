//! R14 perf: a geometry + cull pass for a synthetic 1,000-table /
//! 1,500-foreign-key schema stays within the frame budget. Focus-views U7,
//! U8, U11 (Success Criteria): a focus at the R4 limit appears within 1 s,
//! path results within 100 ms, and a frame of that focus's subset canvas
//! stays within the same 16 ms median frame budget.
//!
//! The 16 ms median bound is asserted for optimized builds
//! (`cargo test --release -p schemahouse --test canvas_perf`); debug builds
//! assert a generous bound and print the timings.
//!
//! The same generator writes `fixtures/large-1000` (a dbmate + SQLite
//! project): `large_fixture_is_up_to_date` checks the committed files, and
//! `SCHEMAHOUSE_REGEN_FIXTURES=1` rewrites them.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2, Rect, Vec2};
use schemahouse::app::theme::ColorTheme;
use schemahouse::canvas::render::{Lod, cull};
use schemahouse::canvas::{Canvas, CanvasInput, CanvasMode, Palette};
use sh_geometry::{ApproxMetrics, DiagramGeometry, GeometryStyle};
use sh_model::{
    DiagramDoc, Dialect, Direction, FkGraph, NeighborhoodQuery, QualifiedName, SchemaModel,
    TableLayout,
};

const TABLES: usize = 1000;
const FKS: usize = 1500;
const PER_FILE: usize = 100;

fn name(i: usize) -> String {
    format!("t{i:04}")
}

/// FK targets of table `i`: its "parent" `i / 2` for every table but the
/// first (999), plus `i - 2` for tables 2..=502 (501): 1,500 in total.
fn fk_targets(i: usize) -> Vec<usize> {
    let mut v = Vec::new();
    if i >= 1 {
        v.push(i / 2);
    }
    if (2..=502).contains(&i) {
        v.push(i - 2);
    }
    v
}

fn create_table(i: usize) -> String {
    let mut cols = vec![
        "id INTEGER PRIMARY KEY".to_string(),
        "name TEXT NOT NULL".to_string(),
        "created_at TEXT".to_string(),
    ];
    if i.is_multiple_of(3) {
        cols.push("amount_cents INTEGER NOT NULL DEFAULT 0".to_string());
    }
    for (k, t) in fk_targets(i).into_iter().enumerate() {
        let null = if k == 0 { " NOT NULL" } else { "" };
        cols.push(format!(
            "ref{k}_id INTEGER{null} REFERENCES {} (id)",
            name(t)
        ));
    }
    format!("CREATE TABLE {} (\n  {}\n);\n", name(i), cols.join(",\n  "))
}

/// `(relative path, content)` of every fixture file.
fn fixture_files() -> Vec<(String, String)> {
    let mut files = vec![(
        ".env".to_string(),
        "DATABASE_URL=sqlite:db/large.sqlite3\n".to_string(),
    )];
    for f in 0..TABLES / PER_FILE {
        let mut up = String::from("-- migrate:up\n");
        let mut down = String::from("-- migrate:down\n");
        for i in f * PER_FILE..(f + 1) * PER_FILE {
            up.push_str(&create_table(i));
        }
        for i in (f * PER_FILE..(f + 1) * PER_FILE).rev() {
            down.push_str(&format!("DROP TABLE {};\n", name(i)));
        }
        files.push((
            format!("db/migrations/2024010100{f:02}00_tables_{f:02}.sql"),
            format!("{up}\n{down}"),
        ));
    }
    files
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/large-1000")
}

/// The schema of the fixture, parsed (no database needed).
fn large_schema() -> SchemaModel {
    let sql: String = fixture_files()
        .iter()
        .filter(|(p, _)| p.ends_with(".sql"))
        .map(|(_, c)| c.split("-- migrate:down").next().unwrap().to_string())
        .collect();
    let parsed = sh_ddl::parse_ddl(&sql, Dialect::Sqlite);
    assert!(
        parsed.warnings.is_empty(),
        "{:?}",
        &parsed.warnings[..1.min(parsed.warnings.len())]
    );
    parsed.schema
}

/// Grid layout: 40 columns, 320 × 260 spacing.
fn large_doc(schema: &SchemaModel) -> DiagramDoc {
    let mut d = DiagramDoc::new("dbmate", Some(Dialect::Sqlite));
    for (i, q) in schema.tables.keys().enumerate() {
        d.tables.insert(
            q.clone(),
            TableLayout::at((i % 40) as i32 * 320, (i / 40) as i32 * 260),
        );
    }
    d
}

/// The 3-hop, both-direction neighbourhood query of `seeds`.
fn limit_query(seeds: &BTreeSet<QualifiedName>) -> NeighborhoodQuery {
    NeighborhoodQuery {
        seeds: seeds.clone(),
        hops: 3,
        direction: Direction::Both,
        exclude: BTreeSet::new(),
    }
}

/// The seeds of "a focus at the R4 limit" on the large fixture (U7): no
/// single table there reaches 150 tables within 3 hops (its keys are
/// `i → i/2` and `i → i-2`), so the seed set is the first tables in name
/// order whose combined 3-hop, both-direction neighbourhood reaches
/// `FOCUS_LIMIT`.
fn limit_seeds(schema: &SchemaModel) -> BTreeSet<QualifiedName> {
    let graph = FkGraph::new(schema);
    let mut seeds = BTreeSet::new();
    for q in schema.tables.keys() {
        seeds.insert(q.clone());
        if graph.neighborhood(&limit_query(&seeds)).distance.len()
            >= schemahouse::app::focus::FOCUS_LIMIT
        {
            break;
        }
    }
    seeds
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

fn budget() -> Duration {
    if cfg!(debug_assertions) {
        Duration::from_millis(500)
    } else {
        Duration::from_millis(16)
    }
}

#[test]
fn large_fixture_is_up_to_date() {
    let dir = fixture_dir();
    let regen = std::env::var_os("SCHEMAHOUSE_REGEN_FIXTURES").is_some();
    for (rel, content) in fixture_files() {
        let path = dir.join(&rel);
        if regen {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &content).unwrap();
        }
        let on_disk = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| {
                panic!(
                    "{}: {e} (regenerate with SCHEMAHOUSE_REGEN_FIXTURES=1)",
                    path.display()
                )
            })
            .replace("\r\n", "\n");
        assert_eq!(
            on_disk, content,
            "{rel} is stale (SCHEMAHOUSE_REGEN_FIXTURES=1)"
        );
    }
}

#[test]
fn large_schema_has_1000_tables_and_1500_fks() {
    let s = large_schema();
    assert_eq!(s.tables.len(), TABLES);
    let fks: usize = s.tables.values().map(|t| t.foreign_keys.len()).sum();
    assert_eq!(fks, FKS);
    assert!(s.tables.contains_key(&QualifiedName::new("", "t0999")));
}

#[test]
fn geometry_and_cull_pass_within_frame_budget() {
    let schema = large_schema();
    let doc = large_doc(&schema);
    let style = GeometryStyle::default();
    // Warm up.
    let g = DiagramGeometry::build(&schema, &doc, &ApproxMetrics, &style);
    assert_eq!(g.tables.len(), TABLES);
    assert_eq!(g.edges.len(), FKS);
    let all = schemahouse::canvas::render::to_egui(g.bounds().unwrap());
    let one_to_one = Rect::from_min_size(Pos2::new(3000.0, 2000.0), Vec2::new(1600.0, 1000.0));

    let mut build_cull = Vec::new();
    let mut cull_only = Vec::new();
    for _ in 0..21 {
        let t = Instant::now();
        let g = DiagramGeometry::build(&schema, &doc, &ApproxMetrics, &style);
        let c = cull(&g, all, 0.1);
        std::hint::black_box(&c);
        build_cull.push(t.elapsed());
        assert_eq!(c.tables.len(), TABLES);
        assert_eq!(c.lod, Lod::Minimal);

        let t = Instant::now();
        let c1 = cull(&g, all, 0.1);
        let c2 = cull(&g, one_to_one, 1.0);
        std::hint::black_box((&c1, &c2));
        cull_only.push(t.elapsed());
        assert!(c2.tables.len() < 60 && !c2.tables.is_empty());
        assert_eq!(c2.lod, Lod::Full);
    }
    let m = median(build_cull);
    let mc = median(cull_only);
    println!(
        "canvas_perf: geometry build + cull median {m:?}, cull alone {mc:?} ({} build)",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    );
    assert!(m <= budget(), "build + cull median {m:?} > {:?}", budget());
    assert!(mc <= budget(), "cull median {mc:?}");
}

#[test]
fn full_canvas_frame_at_fit_view_and_one_to_one() {
    let schema = large_schema();
    let doc = large_doc(&schema);
    let ctx = egui::Context::default();
    // The app's fonts, so the timings include real diagram text.
    schemahouse::app::fonts::install(&ctx);
    let palette = Palette::for_theme(ColorTheme::Blueprint, true);
    // A finding marker on every table (schema-lint R9).
    let findings: Vec<sh_lint::Finding> = schema
        .tables
        .keys()
        .map(|q| sh_lint::Finding {
            rule: sh_lint::Rule::NoPrimaryKey,
            table: q.clone(),
            object: sh_model::SuppressionObject::Table,
            message: "Has no primary key.".into(),
            subject: None,
            fix: None,
        })
        .collect();
    let markers = schemahouse::canvas::table_findings(&findings);
    let mut canvas = Canvas::default();
    let input = |i: u64| egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 1000.0))),
        time: Some(i as f64 / 60.0),
        ..Default::default()
    };
    let frame = |canvas: &mut Canvas, i: u64| {
        let t = Instant::now();
        let mut full = ctx.run_ui(input(i), |ui| {
            let out = canvas.ui(
                ui,
                CanvasInput {
                    schema: &schema,
                    doc: &doc,
                    generation: 1,
                    metrics: &ApproxMetrics,
                    palette,
                    highlight: None,
                    preview: None,
                    not_executed: false,
                    read_only: false,
                    scroll_zooms: false,
                    minimap: true,
                    markers: Some(&markers),
                    mode: CanvasMode::Whole,
                    marked: None,
                    outside: None,
                    avoidable: None,
                    changes: None,
                    review: None,
                },
            );
            assert!(out.commands.is_empty());
        });
        let took = t.elapsed();
        full.textures_delta.clear();
        took
    };
    // First frame builds geometry (cached afterwards: generation unchanged).
    frame(&mut canvas, 0);
    let fit: Vec<_> = (1..12).map(|i| frame(&mut canvas, i)).collect();
    canvas.center_on(&QualifiedName::new("", "t0500"));
    // Same zoom, centered elsewhere (exercises center_on + culling).
    let mut z: Vec<Duration> = Vec::new();
    for i in 12..24 {
        z.push(frame(&mut canvas, i));
    }
    let mf = median(fit);
    let mz = median(z);
    println!(
        "canvas_perf: full Canvas::ui frame (paint, no tessellation) fit-view median {mf:?}, centered median {mz:?}"
    );
    let generous = if cfg!(debug_assertions) {
        Duration::from_millis(1500)
    } else {
        Duration::from_millis(50)
    };
    assert!(mf <= generous && mz <= generous, "{mf:?} {mz:?}");
}

/// A whole app frame (toolbar, sidebar table list, canvas, minimap) for the
/// 1,000-table schema with a sidebar search active: what the UI thread does
/// every frame while the developer looks at a large diagram (R14, KTD9).
#[test]
fn full_app_frame_with_search_and_sidebar() {
    use schemahouse::app::state::{Source, Workspace};
    use schemahouse::app::{AppState, Prefs, SchemaHouseApp, Services};
    use sh_project::ScratchSession;
    use std::sync::Arc;

    let rt = tokio::runtime::Runtime::new().unwrap();
    let schema = large_schema();
    let doc = large_doc(&schema);
    let mut services = Services::fake(
        rt.handle().clone(),
        sh_engine::EngineStatus::NotRunning {
            detail: "not needed".into(),
        },
        Arc::new(schemahouse::app::services::RecordingBuildRunner::default()),
    );
    // Measure text with egui's fonts, like the running app.
    services.egui_metrics = true;
    let mut state = AppState::new(services, Prefs::default());
    let mut ws = Workspace::new(Source::Scratch(Box::new(ScratchSession {
        path: PathBuf::from("large.schemahouse.toml"),
        doc: doc.clone(),
    })));
    ws.schema = Some(schema);
    ws.doc = Some(doc);
    state.workspace = Some(ws);
    state.sidebar.search = "t05".into();
    let mut app = SchemaHouseApp::with_state(state);
    assert_eq!(app.state.search_matches().map(|m| m.len()), Some(100));

    let ctx = egui::Context::default();
    let input = |i: u64, events: Vec<egui::Event>| egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 1000.0))),
        time: Some(i as f64 / 60.0),
        events,
        ..Default::default()
    };
    let frame = |app: &mut SchemaHouseApp, i: u64, events: Vec<egui::Event>| {
        let t = Instant::now();
        let mut full = ctx.run_ui(input(i, events), |ui| app.show(ui));
        let took = t.elapsed();
        full.textures_delta.clear();
        took
    };
    // Warm up: geometry, fit view, first layout of the sidebar.
    for i in 0..3 {
        frame(&mut app, i, Vec::new());
    }
    let fit: Vec<_> = (3..24).map(|i| frame(&mut app, i, Vec::new())).collect();
    app.canvas.center_on(&QualifiedName::new("", "t0500"));
    let centered: Vec<_> = (24..45).map(|i| frame(&mut app, i, Vec::new())).collect();
    // Zoom in over the canvas until tables are drawn in full (titles,
    // columns, types: the text-heavy level of detail).
    let over_canvas = Pos2::new(1000.0, 500.0);
    let mut i = 45;
    while app.canvas.view_rect().width() > 1400.0 && i < 200 {
        frame(
            &mut app,
            i,
            vec![
                egui::Event::PointerMoved(over_canvas),
                egui::Event::Zoom(1.25),
            ],
        );
        i += 1;
    }
    let width = app.canvas.view_rect().width();
    assert!(width <= 1400.0, "still zoomed out: view width {width}");
    let detail: Vec<_> = (i..i + 21)
        .map(|i| frame(&mut app, i, vec![egui::Event::PointerMoved(over_canvas)]))
        .collect();
    let mf = median(fit);
    let mc = median(centered);
    let md = median(detail);
    println!(
        "canvas_perf: full app frame (search active, sidebar, minimap; no tessellation) fit-view median {mf:?}, centered median {mc:?}, full-detail median {md:?}"
    );
    let generous = if cfg!(debug_assertions) {
        Duration::from_millis(3000)
    } else {
        Duration::from_millis(50)
    };
    assert!(
        mf <= generous && mc <= generous && md <= generous,
        "{mf:?} {mc:?} {md:?}"
    );
}

/// Focus-views U7, U11 (Success Criteria): a focus at the R4 limit on
/// `fixtures/large-1000` ([`limit_seeds`]) appears within a second. Timed:
/// the graph build (once per schema), the walk, the layered layout of the
/// projection and the subset geometry.
#[test]
fn focus_at_the_limit_appears_within_a_second() {
    use schemahouse::app::canvas_surface::layout_members;
    use schemahouse::app::focus::FOCUS_LIMIT;

    let schema = large_schema();
    let doc = large_doc(&schema);
    let seeds = limit_seeds(&schema);
    let runs: Vec<(Duration, usize)> = (0..5)
        .map(|_| {
            let t = Instant::now();
            let graph = FkGraph::new(&schema);
            let members: BTreeSet<QualifiedName> = graph
                .neighborhood(&limit_query(&seeds))
                .distance
                .into_keys()
                .collect();
            let positions = layout_members(&schema, &doc, &members);
            let p = sh_model::viewpoint::project(&schema, &doc, &positions);
            let g = DiagramGeometry::build(
                &p.schema,
                &p.doc,
                &ApproxMetrics,
                &GeometryStyle::default(),
            );
            assert_eq!(g.tables.len(), members.len());
            (t.elapsed(), members.len())
        })
        .collect();
    let tables = runs[0].1;
    let m = median(runs.into_iter().map(|(d, _)| d).collect());
    println!(
        "canvas_perf: focus at the limit ({} seeds, {tables} tables): median {m:?}",
        seeds.len()
    );
    assert!(tables >= FOCUS_LIMIT);
    let bound = if cfg!(debug_assertions) {
        Duration::from_secs(20)
    } else {
        Duration::from_secs(1)
    };
    assert!(m <= bound, "focus median {m:?} > {bound:?}");
}

/// Focus-views U8 (Success Criteria): path results on
/// `fixtures/large-1000` within 100 ms of picking the second table. Timed:
/// the graph build (once per schema), the search and the chain layout.
#[test]
fn path_results_appear_within_100_ms() {
    use schemahouse::app::canvas_surface::{
        PathSettings, chain_positions, path_search, path_tables,
    };
    use sh_model::PathSearch;

    let schema = large_schema();
    let doc = large_doc(&schema);
    let q = |i: usize| QualifiedName::new("", name(i));
    let settings = PathSettings::new(q(999), q(1));
    let runs: Vec<Duration> = (0..5)
        .map(|_| {
            let t = Instant::now();
            let graph = FkGraph::new(&schema);
            let search = path_search(&graph, &settings);
            assert!(matches!(search, PathSearch::Found { .. }), "{search:?}");
            let tables = path_tables(&settings, &search).unwrap();
            let positions = chain_positions(&schema, &doc, &tables);
            assert_eq!(positions.len(), tables.len());
            t.elapsed()
        })
        .collect();
    let m = median(runs);
    println!("canvas_perf: path t0999 → t0001: median {m:?}");
    let bound = if cfg!(debug_assertions) {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(100)
    };
    assert!(m <= bound, "path median {m:?} > {bound:?}");
}

/// Focus-views U11 (Success Criteria, desktop R14): a frame of the subset
/// canvas showing the focus at the R4 limit, with its marked seeds and
/// "+N" pills, stays within the 16 ms median frame budget, both fitted and
/// at 1:1 zoom (full level of detail).
#[test]
fn subset_canvas_frame_within_frame_budget() {
    use schemahouse::app::canvas_surface::layout_members;
    use schemahouse::app::focus::FOCUS_LIMIT;

    let schema = large_schema();
    let doc = large_doc(&schema);
    let seeds = limit_seeds(&schema);
    let graph = FkGraph::new(&schema);
    let members: BTreeSet<QualifiedName> = graph
        .neighborhood(&limit_query(&seeds))
        .distance
        .into_keys()
        .collect();
    assert!(members.len() >= FOCUS_LIMIT);
    let positions = layout_members(&schema, &doc, &members);
    let p = sh_model::viewpoint::project(&schema, &doc, &positions);
    let outside = graph.outside_counts(&members);
    assert!(outside.values().any(|n| *n > 0), "some pills are drawn");
    let avoidable = BTreeSet::new();

    let ctx = egui::Context::default();
    schemahouse::app::fonts::install(&ctx);
    let palette = Palette::for_theme(ColorTheme::Blueprint, true);
    let mut canvas = Canvas::default();
    let input = |i: u64| egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 1000.0))),
        time: Some(i as f64 / 60.0),
        ..Default::default()
    };
    let frame = |canvas: &mut Canvas, i: u64| {
        let t = Instant::now();
        let mut full = ctx.run_ui(input(i), |ui| {
            let out = canvas.ui(
                ui,
                CanvasInput {
                    schema: &p.schema,
                    doc: &p.doc,
                    generation: 1,
                    metrics: &ApproxMetrics,
                    palette,
                    highlight: None,
                    preview: None,
                    not_executed: false,
                    read_only: false,
                    scroll_zooms: false,
                    minimap: true,
                    markers: None,
                    mode: CanvasMode::Session,
                    marked: Some(&seeds),
                    outside: Some(&outside),
                    avoidable: Some(&avoidable),
                    changes: None,
                    review: None,
                },
            );
            assert!(out.commands.is_empty());
        });
        let took = t.elapsed();
        full.textures_delta.clear();
        took
    };
    // First frames build the geometry and fit the view.
    for i in 0..3 {
        frame(&mut canvas, i);
    }
    assert_eq!(
        canvas.geometry().map(|g| g.tables.len()),
        Some(members.len())
    );
    let fit: Vec<_> = (3..24).map(|i| frame(&mut canvas, i)).collect();
    canvas.reset_zoom();
    canvas.center_on(seeds.first().unwrap());
    for i in 24..27 {
        frame(&mut canvas, i);
    }
    let one: Vec<_> = (27..48).map(|i| frame(&mut canvas, i)).collect();
    let mf = median(fit);
    let mo = median(one);
    println!(
        "canvas_perf: subset canvas frame ({} tables, focus at the limit) fit-view median {mf:?}, 1:1 median {mo:?}",
        members.len()
    );
    assert!(
        mf <= budget() && mo <= budget(),
        "subset frame medians {mf:?} {mo:?} > {:?}",
        budget()
    );
}

/// The schema history timeline of the `sh-ddl` U3 perf test: the 1,000
/// tables created over 200 units, then 100 units mixing `ADD COLUMN`,
/// `ALTER COLUMN` and table renames (300 units).
fn history_units() -> Vec<(String, String)> {
    let per_unit = TABLES / 200;
    let mut units = Vec::new();
    for u in 0..200 {
        let sql: String = (u * per_unit..(u + 1) * per_unit)
            .map(|i| format!("{}\n", create_table(i)))
            .collect();
        units.push((format!("{u:04}_create.sql"), sql));
    }
    for u in 200..300 {
        let t = name((u - 200) * 7);
        let sql = match u % 3 {
            0 => format!("ALTER TABLE {t} ADD COLUMN extra_{u} TEXT;"),
            1 => format!("ALTER TABLE {t} ALTER COLUMN created_at SET NOT NULL;"),
            _ => format!("ALTER TABLE {t} RENAME TO {t}_renamed;"),
        };
        units.push((format!("{u:04}_change.sql"), sql));
    }
    units
}

/// History U6 (Success Criteria): on a 1,000-table, 300-migration timeline,
/// opening history (step view at the last step, divergence, first canvas
/// frame) takes under 1 s once the Migrations tab has loaded, and one step
/// change (fold, step view, canvas geometry and a marked frame) redraws
/// within 200 ms. Timing is asserted for optimized builds.
#[test]
fn history_opens_within_a_second_and_steps_within_200_ms() {
    use schemahouse::app::history::{build_view, divergence};
    use schemahouse::app::state::ProvenanceData;

    let units = history_units();
    // The Migrations tab's provenance job (not timed).
    let data = ProvenanceData::compute(
        units.iter().map(|(n, s)| (n.as_str(), s.as_str())),
        Dialect::PostgreSql,
    );
    assert_eq!(data.provenance.units.len(), 300);
    let last = data.provenance.units.len() - 1;
    let live = data.provenance.state_after(last).schema;
    assert_eq!(live.tables.len(), TABLES);
    let live_doc = large_doc(&live);

    let ctx = egui::Context::default();
    schemahouse::app::fonts::install(&ctx);
    let palette = Palette::for_theme(ColorTheme::Blueprint, true);
    let mut canvas = Canvas::default();
    let mut i = 0u64;
    let mut frame = |canvas: &mut Canvas, view: &schemahouse::app::history::StepView| {
        i += 1;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 1000.0))),
            time: Some(i as f64 / 60.0),
            ..Default::default()
        };
        let mut full = ctx.run_ui(input, |ui| {
            canvas.ui(
                ui,
                CanvasInput {
                    schema: &view.schema,
                    doc: &view.doc,
                    generation: view.generation,
                    metrics: &ApproxMetrics,
                    palette,
                    highlight: None,
                    preview: None,
                    not_executed: true,
                    read_only: true,
                    scroll_zooms: false,
                    minimap: true,
                    markers: None,
                    mode: CanvasMode::Whole,
                    marked: None,
                    outside: None,
                    avoidable: None,
                    changes: Some(view.marks.changes()),
                    review: None,
                },
            );
        });
        full.textures_delta.clear();
    };

    let t = Instant::now();
    let view = build_view(&data, last, &live_doc, 1);
    let d = divergence(&data, &live);
    frame(&mut canvas, &view);
    let open = t.elapsed();
    assert!(d.tables.is_empty(), "{:?}", d.tables);

    let mut steps = Vec::new();
    for step in [299, 298, 250, 210, 199, 100, 0] {
        let t = Instant::now();
        let view = build_view(&data, step, &live_doc, 1);
        frame(&mut canvas, &view);
        steps.push(t.elapsed());
    }
    let slowest = *steps.iter().max().unwrap();
    println!("canvas_perf: history open {open:?}, slowest step change {slowest:?}");
    let (open_bound, step_bound) = if cfg!(debug_assertions) {
        (Duration::from_secs(20), Duration::from_secs(5))
    } else {
        (Duration::from_secs(1), Duration::from_millis(200))
    };
    assert!(open <= open_bound, "open {open:?} > {open_bound:?}");
    assert!(
        slowest <= step_bound,
        "step change {slowest:?} > {step_bound:?}"
    );
}

/// Migration-review U9: a frame of the review canvas on the large fixture
/// with every table changed (an added column glyph, a removed-columns
/// pill and a badge on each) stays within the same frame budget, fitted
/// and at 1:1 zoom (full level of detail).
#[test]
fn review_canvas_frame_with_every_table_changed() {
    use sh_model::{Column, Provenance, Snapshot, SourceKind};
    use sh_review::{BaseLabel, BaseMode, HeadLabel, Review, ReviewHeader, ReviewInput};

    let mut base = large_schema();
    let mut head = base.clone();
    for t in base.tables.values_mut() {
        t.columns.push(Column::new("legacy_note", "text"));
    }
    for t in head.tables.values_mut() {
        t.columns.insert(1, Column::new("review_note", "text"));
    }
    let doc = large_doc(&head);
    let snapshot = |schema| Snapshot {
        provenance: Provenance {
            executed: false,
            source: SourceKind::MigrationReplay,
            dialect: Dialect::Sqlite,
            image_digest: None,
            introspector_version: "sqlite-1".into(),
            context_fingerprint: None,
        },
        built_from: Vec::new(),
        schema,
    };
    let review = Review::new(ReviewInput {
        base: &snapshot(base),
        base_doc: Some(&doc),
        head: &snapshot(head),
        head_doc: &doc,
        explicit_renames: &[],
        header: ReviewHeader {
            base: BaseLabel {
                label: "main".into(),
                commit: "a".repeat(40),
                mode: BaseMode::MergeBase,
                is_head: false,
            },
            head: HeadLabel {
                branch: Some("feature".into()),
                commit: None,
            },
        },
        notices: Vec::new(),
    });
    assert_eq!(review.marks().len(), TABLES, "every table is changed");
    let scene = review.scene();

    let ctx = egui::Context::default();
    schemahouse::app::fonts::install(&ctx);
    let palette = Palette::for_theme(ColorTheme::Blueprint, true);
    let mut canvas = Canvas::default();
    let input = |i: u64| egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 1000.0))),
        time: Some(i as f64 / 60.0),
        ..Default::default()
    };
    let frame = |canvas: &mut Canvas, i: u64| {
        let t = Instant::now();
        let mut full = ctx.run_ui(input(i), |ui| {
            let out = canvas.ui(
                ui,
                CanvasInput {
                    schema: &scene.schema,
                    doc: &scene.doc,
                    generation: 1,
                    metrics: &ApproxMetrics,
                    palette,
                    highlight: None,
                    preview: None,
                    not_executed: false,
                    read_only: true,
                    scroll_zooms: false,
                    minimap: true,
                    markers: None,
                    mode: CanvasMode::Whole,
                    marked: None,
                    outside: None,
                    avoidable: None,
                    changes: None,
                    review: Some(&review),
                },
            );
            assert!(out.commands.is_empty());
        });
        let took = t.elapsed();
        full.textures_delta.clear();
        took
    };
    // First frames build the geometry and the review looks.
    for i in 0..3 {
        frame(&mut canvas, i);
    }
    let look = canvas
        .review_look(&QualifiedName::new("", "t0500"))
        .expect("marked");
    assert_eq!((look.columns.len(), look.badges.len()), (1, 1));
    assert!(look.removed_columns.is_some());
    let fit: Vec<_> = (3..24).map(|i| frame(&mut canvas, i)).collect();
    canvas.reset_zoom();
    canvas.center_on(&QualifiedName::new("", "t0500"));
    for i in 24..27 {
        frame(&mut canvas, i);
    }
    let one: Vec<_> = (27..48).map(|i| frame(&mut canvas, i)).collect();
    let mf = median(fit);
    let mo = median(one);
    println!(
        "canvas_perf: review canvas frame ({TABLES} tables, every one changed) fit-view median {mf:?}, 1:1 median {mo:?}"
    );
    assert!(
        mf <= budget() && mo <= budget(),
        "review frame medians {mf:?} {mo:?} > {:?}",
        budget()
    );
}
