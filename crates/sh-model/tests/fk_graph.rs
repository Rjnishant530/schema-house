//! Foreign-key graph: neighbourhoods, shortest paths and outside counts (focus-views U1).

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use common::{model, qn, table};
use sh_model::fk_graph::{
    Direction, FkGraph, FkPath, Neighborhood, NeighborhoodQuery, PathQuery, PathSearch,
};
use sh_model::{
    DiagramDoc, ForeignKey, PrimaryKey, QualifiedName, SchemaLayout, SchemaModel, Table,
};

fn p(name: &str) -> QualifiedName {
    qn("public", name)
}

fn set(names: &[&str]) -> BTreeSet<QualifiedName> {
    names.iter().map(|n| p(n)).collect()
}

fn fk(cols: &[&str], target: QualifiedName, ref_cols: &[&str]) -> ForeignKey {
    ForeignKey {
        name: None,
        columns: cols.iter().map(|c| c.to_string()).collect(),
        referenced_table: target,
        referenced_columns: ref_cols.iter().map(|c| c.to_string()).collect(),
        on_delete: Default::default(),
        on_update: Default::default(),
    }
}

/// `public.<name>` with an `id` primary key and the given foreign keys
/// (`(column, target)` pairs referencing `target.id`).
fn t(name: &str, refs: &[(&str, &str)]) -> Table {
    let mut cols = vec!["id"];
    cols.extend(refs.iter().map(|(c, _)| *c));
    let mut table = table(name, &cols);
    table.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["id".into()],
    });
    table.foreign_keys = refs
        .iter()
        .map(|(c, to)| fk(&[c], p(to), &["id"]))
        .collect();
    table
}

fn hood(
    graph: &FkGraph,
    seeds: &[&str],
    hops: usize,
    direction: Direction,
    exclude: &[&str],
) -> Neighborhood {
    graph.neighborhood(&NeighborhoodQuery {
        seeds: set(seeds),
        hops,
        direction,
        exclude: set(exclude),
    })
}

fn paths(graph: &FkGraph, from: &str, to: &str, avoid: &[&str], limit: usize) -> PathSearch {
    graph.shortest_paths(&PathQuery {
        from: p(from),
        to: p(to),
        avoid: set(avoid),
        limit,
    })
}

fn names(h: &Neighborhood) -> Vec<String> {
    h.distance.keys().map(|q| q.name.clone()).collect()
}

/// `table.col → table.col` per step, joined by ` | `.
fn render(path: &FkPath) -> String {
    path.steps
        .iter()
        .map(|s| {
            let (from, to) = (&s.edge.referencing.name, &s.edge.referenced.name);
            s.joins
                .iter()
                .map(|(a, b)| format!("{from}.{a} → {to}.{b}"))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

fn found(search: PathSearch) -> (Vec<FkPath>, u64) {
    match search {
        PathSearch::Found { paths, total } => (paths, total),
        other => panic!("expected Found, got {other:?}"),
    }
}

/// `users` referenced by 300 tables, `orders → users`, `order_items → orders`
/// and `order_items → t_005` (a second route to one `users` referrer).
fn hub_schema() -> SchemaModel {
    let mut tables = vec![
        t("users", &[]),
        t("orders", &[("user_id", "users")]),
        t("order_items", &[("order_id", "orders"), ("t_id", "t_005")]),
    ];
    for i in 0..300 {
        tables.push(t(&format!("t_{i:03}"), &[("user_id", "users")]));
    }
    model(tables)
}

#[test]
fn ae1_oversized_focus_names_the_hub_and_excluding_it_keeps_other_routes() {
    let graph = FkGraph::new(&hub_schema());
    let h = hood(&graph, &["orders"], 2, Direction::Both, &[]);
    assert!(h.distance.len() > 150, "{}", h.distance.len());
    assert_eq!(h.distance[&p("orders")], 0);
    assert_eq!(h.distance[&p("users")], 1);
    assert_eq!(h.distance[&p("t_123")], 2);
    let top = h.top_contributors(3);
    // 300 referrers; `t_005` goes to `order_items`, which sorts first at hop 1.
    assert_eq!(top[0], (p("users"), 299));
    assert_eq!(top[1], (p("order_items"), 1));
    assert_eq!(h.distance.len(), 303);
    assert!(top.iter().all(|(q, _)| q != &p("orders")), "seeds left out");

    let h = hood(&graph, &["orders"], 2, Direction::Both, &["users"]);
    assert_eq!(names(&h), ["order_items", "orders", "t_005"]);
    assert_eq!(h.distance[&p("t_005")], 2);
    assert!(h.unknown_seeds.is_empty());
}

#[test]
fn introduced_attributes_each_table_to_the_first_table_that_reached_it_in_name_order() {
    // a → c, b → c: both seeds reach c at hop 1; `a` sorts first.
    let graph = FkGraph::new(&model(vec![
        t("a", &[("c_id", "c")]),
        t("b", &[("c_id", "c")]),
        t("c", &[]),
    ]));
    let h = hood(&graph, &["b", "a"], 1, Direction::Both, &[]);
    assert_eq!(h.introduced.get(&p("a")), Some(&set(&["c"])));
    assert_eq!(h.introduced.get(&p("b")), None);
    assert!(h.top_contributors(5).is_empty(), "seeds are left out");
}

#[test]
fn direction_restricts_the_neighbourhood() {
    let graph = FkGraph::new(&model(vec![
        t("users", &[]),
        t("orders", &[("user_id", "users")]),
    ]));
    let out = hood(&graph, &["orders"], 1, Direction::Outgoing, &[]);
    assert_eq!(names(&out), ["orders", "users"]);
    let inc = hood(&graph, &["orders"], 1, Direction::Incoming, &[]);
    assert_eq!(names(&inc), ["orders"]);
    let inc = hood(&graph, &["users"], 1, Direction::Incoming, &[]);
    assert_eq!(names(&inc), ["orders", "users"]);
    let out = hood(&graph, &["users"], 1, Direction::Outgoing, &[]);
    assert_eq!(names(&out), ["users"]);
    assert_eq!(graph.degree(&p("orders"), Direction::Outgoing), 1);
    assert_eq!(graph.degree(&p("orders"), Direction::Incoming), 0);
    assert_eq!(graph.degree(&p("users"), Direction::Both), 1);
}

#[test]
fn hops_bound_the_walk_and_seeds_are_never_excluded() {
    let graph = FkGraph::new(&model(vec![
        t("a", &[("b_id", "b")]),
        t("b", &[("c_id", "c")]),
        t("c", &[("d_id", "d")]),
        t("d", &[]),
    ]));
    assert_eq!(names(&hood(&graph, &["a"], 0, Direction::Both, &[])), ["a"]);
    assert_eq!(
        names(&hood(&graph, &["a"], 2, Direction::Both, &[])),
        ["a", "b", "c"]
    );
    assert_eq!(
        names(&hood(&graph, &["a"], 3, Direction::Both, &["a"])),
        ["a", "b", "c", "d"]
    );
    let h = hood(&graph, &["a", "ghost"], 1, Direction::Both, &["nobody"]);
    assert_eq!(h.unknown_seeds, vec![p("ghost")]);
    assert_eq!(names(&h), ["a", "b"]);
}

#[test]
fn reach_is_the_neighbourhood_without_attribution() {
    let graph = FkGraph::new(&hub_schema());
    for (seeds, hops, direction, exclude) in [
        (&["orders"][..], 2, Direction::Both, &[][..]),
        (&["orders"][..], 2, Direction::Both, &["users"][..]),
        (&["users"][..], 1, Direction::Outgoing, &[][..]),
        (
            &["order_items", "ghost"][..],
            3,
            Direction::Incoming,
            &[][..],
        ),
    ] {
        let query = NeighborhoodQuery {
            seeds: set(seeds),
            hops,
            direction,
            exclude: set(exclude),
        };
        let keys: BTreeSet<QualifiedName> =
            graph.neighborhood(&query).distance.into_keys().collect();
        assert_eq!(graph.reach(&query), keys);
    }
}

#[test]
fn an_edge_names_the_table_at_its_other_end() {
    let graph = FkGraph::new(&model(vec![
        t("users", &[]),
        t("orders", &[("user_id", "users")]),
    ]));
    let edges = graph.edges_of(&p("orders"));
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].other(&p("orders")), &p("users"));
    assert_eq!(edges[0].other(&p("users")), &p("orders"));
}

/// `invoices → orders → customers` and `invoices → accounts → customers`.
fn billing_schema() -> SchemaModel {
    model(vec![
        t("customers", &[]),
        t("orders", &[("customer_id", "customers")]),
        t("accounts", &[("customer_id", "customers")]),
        t(
            "invoices",
            &[("order_id", "orders"), ("account_id", "accounts")],
        ),
    ])
}

#[test]
fn ae2_two_shortest_paths_with_join_columns_and_avoidance() {
    let graph = FkGraph::new(&billing_schema());
    let (found_paths, total) = found(paths(&graph, "invoices", "customers", &[], 10));
    assert_eq!(total, 2);
    let rendered: Vec<String> = found_paths.iter().map(render).collect();
    assert_eq!(
        rendered,
        [
            "invoices.account_id → accounts.id | accounts.customer_id → customers.id",
            "invoices.order_id → orders.id | orders.customer_id → customers.id",
        ]
    );
    assert_eq!(
        found_paths[1].tables,
        [p("invoices"), p("orders"), p("customers")]
    );
    assert!(found_paths[0].steps.iter().all(|s| s.along_key));

    let (only, total) = found(paths(&graph, "invoices", "customers", &["orders"], 10));
    assert_eq!(total, 1);
    assert_eq!(
        only[0].tables,
        [p("invoices"), p("accounts"), p("customers")]
    );

    match paths(&graph, "invoices", "customers", &["orders", "accounts"], 10) {
        PathSearch::NoPath { avoided } => assert_eq!(avoided, vec![p("accounts"), p("orders")]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn paths_walk_keys_against_their_direction() {
    let graph = FkGraph::new(&billing_schema());
    let (found_paths, _) = found(paths(&graph, "customers", "invoices", &[], 10));
    assert_eq!(found_paths.len(), 2);
    let first = &found_paths[0];
    assert_eq!(first.tables, [p("customers"), p("accounts"), p("invoices")]);
    assert!(first.steps.iter().all(|s| !s.along_key));
    assert_eq!(
        render(first),
        "accounts.customer_id → customers.id | invoices.account_id → accounts.id"
    );
}

#[test]
fn ae7_hidden_schema_does_not_hide_a_path() {
    // The graph is built from the schema alone; a doc hiding `audit` has no say.
    let mut events = Table::new(qn("audit", "events"));
    events.columns = vec![sh_model::Column::new("user_id", "int")];
    events.foreign_keys = vec![fk(&["user_id"], p("users"), &["id"])];
    let mut schema = model(vec![t("users", &[]), t("payments", &[("event_id", "x")])]);
    schema.table_mut(&p("payments")).unwrap().foreign_keys =
        vec![fk(&["event_id"], qn("audit", "events"), &["id"])];
    schema.insert_table(events);
    let mut doc = DiagramDoc::new("dbmate", None);
    doc.schemas
        .insert("audit".into(), SchemaLayout { hidden: true });
    assert!(doc.is_hidden(&qn("audit", "events")));

    let graph = FkGraph::new(&schema);
    let (found_paths, _) = found(paths(&graph, "payments", "users", &[], 10));
    assert_eq!(
        found_paths[0].tables,
        [p("payments"), qn("audit", "events"), p("users")]
    );
}

#[test]
fn two_keys_between_one_pair_are_two_paths_with_their_own_columns() {
    let graph = FkGraph::new(&model(vec![
        t("users", &[]),
        t("transfers", &[("from_user", "users"), ("to_user", "users")]),
    ]));
    let (found_paths, total) = found(paths(&graph, "transfers", "users", &[], 10));
    assert_eq!(total, 2);
    let rendered: Vec<String> = found_paths.iter().map(render).collect();
    assert_eq!(
        rendered,
        [
            "transfers.from_user → users.id",
            "transfers.to_user → users.id"
        ]
    );
    assert_ne!(found_paths[0].steps[0].edge, found_paths[1].steps[0].edge);
    assert_eq!(graph.edges_of(&p("users")).len(), 2);
    let counts = graph.outside_counts(&set(&["transfers"]));
    assert_eq!(counts[&p("transfers")], 2, "two relationships");
}

#[test]
fn composite_keys_pair_columns_in_order_and_missing_referenced_columns_use_the_primary_key() {
    let mut target = table("regions", &["country", "code"]);
    target.primary_key = Some(PrimaryKey {
        name: None,
        columns: vec!["country".into(), "code".into()],
    });
    let mut stores = table("stores", &["c", "r", "c2", "r2"]);
    stores.foreign_keys = vec![
        fk(&["c", "r"], p("regions"), &["country", "code"]),
        fk(&["c2", "r2"], p("regions"), &[]),
    ];
    let graph = FkGraph::new(&model(vec![target, stores]));
    let (found_paths, _) = found(paths(&graph, "stores", "regions", &[], 10));
    let joins: Vec<Vec<(String, String)>> = found_paths
        .iter()
        .map(|path| path.steps[0].joins.clone())
        .collect();
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(
        joins,
        [
            vec![pair("c", "country"), pair("r", "code")],
            vec![pair("c2", "country"), pair("r2", "code")],
        ]
    );
}

#[test]
fn self_keys_and_keys_to_missing_tables_are_not_edges() {
    let graph = FkGraph::new(&model(vec![
        t(
            "employees",
            &[("manager_id", "employees"), ("dept_id", "ghost")],
        ),
        t("other", &[]),
    ]));
    assert!(graph.contains(&p("employees")));
    assert!(!graph.contains(&p("ghost")));
    assert!(graph.edges_of(&p("employees")).is_empty());
    assert_eq!(graph.degree(&p("employees"), Direction::Both), 0);
    assert_eq!(
        names(&hood(&graph, &["employees"], 3, Direction::Both, &[])),
        ["employees"]
    );
    assert_eq!(
        graph.outside_counts(&set(&["employees"])),
        BTreeMap::from([(p("employees"), 0)])
    );
    assert!(matches!(
        paths(&graph, "employees", "other", &[], 10),
        PathSearch::NoPath { .. }
    ));
}

#[test]
fn degenerate_path_queries_say_why() {
    let graph = FkGraph::new(&billing_schema());
    assert_eq!(
        paths(&graph, "orders", "orders", &[], 10),
        PathSearch::SameTable
    );
    assert_eq!(
        paths(&graph, "orders", "customers", &["customers"], 10),
        PathSearch::AvoidsEndpoint(p("customers"))
    );
    assert_eq!(
        paths(&graph, "ghost", "customers", &[], 10),
        PathSearch::Unknown(p("ghost"))
    );
    assert_eq!(
        paths(&graph, "orders", "ghost", &[], 10),
        PathSearch::Unknown(p("ghost"))
    );
}

/// `a` and `z` both reference each of `m_00`..`m_{n-1}` — `n` shortest paths.
fn fan_schema(n: usize) -> SchemaModel {
    let mids: Vec<String> = (0..n).map(|i| format!("m_{i:02}")).collect();
    let refs: Vec<(String, &str)> = mids
        .iter()
        .map(|m| (format!("{m}_id"), m.as_str()))
        .collect();
    let refs: Vec<(&str, &str)> = refs.iter().map(|(c, m)| (c.as_str(), *m)).collect();
    let mut tables: Vec<Table> = mids.iter().map(|m| t(m, &[])).collect();
    tables.push(t("a", &refs));
    tables.push(t("z", &refs));
    model(tables)
}

#[test]
fn a_hub_with_many_shortest_paths_returns_the_same_first_ten_and_the_total() {
    let graph = FkGraph::new(&fan_schema(37));
    let (first, total) = found(paths(&graph, "a", "z", &[], 10));
    assert_eq!(total, 37);
    assert_eq!(first.len(), 10);
    let mids: Vec<&str> = first
        .iter()
        .map(|path| path.tables[1].name.as_str())
        .collect();
    assert_eq!(
        mids,
        [
            "m_00", "m_01", "m_02", "m_03", "m_04", "m_05", "m_06", "m_07", "m_08", "m_09"
        ]
    );
    for _ in 0..3 {
        let again = FkGraph::new(&fan_schema(37));
        assert_eq!(found(paths(&again, "a", "z", &[], 10)).0, first);
    }
    let (none, total) = found(paths(&graph, "a", "z", &[], 0));
    assert!(none.is_empty());
    assert_eq!(total, 37);
}

#[test]
fn path_total_saturates_instead_of_overflowing() {
    // 70 layers of 2 tables, each fully joined to the next: 2^70 paths.
    let mut tables = Vec::new();
    for layer in 0..70 {
        for side in ["x", "y"] {
            let refs: Vec<(String, String)> = if layer == 0 {
                Vec::new()
            } else {
                ["x", "y"]
                    .iter()
                    .map(|s| (format!("{s}_id"), format!("l{:02}{s}", layer - 1)))
                    .collect()
            };
            let refs: Vec<(&str, &str)> = refs
                .iter()
                .map(|(c, to)| (c.as_str(), to.as_str()))
                .collect();
            tables.push(t(&format!("l{layer:02}{side}"), &refs));
        }
    }
    let graph = FkGraph::new(&model(tables));
    let (first, total) = found(paths(&graph, "l00x", "l69x", &[], 10));
    assert_eq!(total, u64::MAX);
    assert_eq!(first.len(), 10);
    assert!(first.iter().all(|path| path.steps.len() == 69));
}

/// Referencing table, key, direction and joins of one step.
type StepByContent = (QualifiedName, ForeignKey, bool, Vec<(String, String)>);

/// A path's keys by content, so schemas with different key ordinals compare.
fn by_content(schema: &SchemaModel, path: &FkPath) -> Vec<StepByContent> {
    path.steps
        .iter()
        .map(|s| {
            let key = schema.tables[&s.edge.referencing].foreign_keys[s.edge.fk_index].clone();
            (
                s.edge.referencing.clone(),
                key,
                s.along_key,
                s.joins.clone(),
            )
        })
        .collect()
}

#[test]
fn shuffled_table_and_key_order_gives_identical_results() {
    let forward = billing_schema();
    let mut shuffled = SchemaModel::new();
    for table in forward.tables.values().rev() {
        let mut table = table.clone();
        table.foreign_keys.reverse();
        shuffled.insert_table(table);
    }
    assert_ne!(
        forward.tables[&p("invoices")].foreign_keys,
        shuffled.tables[&p("invoices")].foreign_keys
    );
    let (a, b) = (FkGraph::new(&forward), FkGraph::new(&shuffled));
    for seeds in [&["invoices"][..], &["customers", "orders"]] {
        assert_eq!(
            hood(&a, seeds, 2, Direction::Both, &[]),
            hood(&b, seeds, 2, Direction::Both, &[])
        );
    }
    let (pa, ta) = found(paths(&a, "invoices", "customers", &[], 10));
    let (pb, tb) = found(paths(&b, "invoices", "customers", &[], 10));
    assert_eq!(ta, tb);
    let ca: Vec<_> = pa.iter().map(|x| by_content(&forward, x)).collect();
    let cb: Vec<_> = pb.iter().map(|x| by_content(&shuffled, x)).collect();
    assert_eq!(ca, cb);
    assert_eq!(
        a.outside_counts(&set(&["orders"])),
        b.outside_counts(&set(&["orders"]))
    );
}

#[test]
fn outside_counts_count_each_relationship_to_a_non_member_once_in_both_directions() {
    let graph = FkGraph::new(&model(vec![
        t("users", &[]),
        t("orders", &[("user_id", "users"), ("owner_id", "users")]),
        t("order_items", &[("order_id", "orders")]),
        t("shipments", &[("order_id", "orders")]),
    ]));
    assert_eq!(
        graph.outside_counts(&set(&["orders"])),
        BTreeMap::from([(p("orders"), 4)])
    );
    assert_eq!(
        graph.outside_counts(&set(&["orders", "users", "ghost"])),
        BTreeMap::from([(p("orders"), 2), (p("users"), 0)])
    );
}

#[test]
fn edges_of_lists_both_directions_in_a_fixed_order() {
    let graph = FkGraph::new(&billing_schema());
    let edges: Vec<(String, String)> = graph
        .edges_of(&p("orders"))
        .into_iter()
        .map(|e| (e.referencing.name, e.referenced.name))
        .collect();
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(
        edges,
        [pair("invoices", "orders"), pair("orders", "customers")]
    );
    assert!(graph.edges_of(&p("ghost")).is_empty());
}

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize
    }
}

#[test]
fn build_neighbourhood_and_path_on_1000_tables_1500_keys_is_fast() {
    let mut rng = Lcg(42);
    let names: Vec<String> = (0..1000).map(|i| format!("table_{i:04}")).collect();
    let mut tables: Vec<Table> = names.iter().map(|n| t(n, &[])).collect();
    for k in 0..1500 {
        let (s, target) = (rng.next() % 1000, rng.next() % 1000);
        let column = format!("fk_{k}");
        tables[s]
            .columns
            .push(sh_model::Column::new(&column, "bigint"));
        tables[s]
            .foreign_keys
            .push(fk(&[&column], p(&names[target]), &["id"]));
    }
    let schema = model(tables);

    let start = Instant::now();
    let graph = FkGraph::new(&schema);
    let h = hood(&graph, &["table_0000"], 3, Direction::Both, &[]);
    let search = paths(&graph, "table_0000", "table_0999", &[], 10);
    let elapsed = start.elapsed();
    eprintln!(
        "fk graph 1000 tables / 1500 keys: build + 3-hop focus ({} tables) + path search in {elapsed:?}",
        h.distance.len()
    );
    assert!(h.distance.len() > 1);
    assert!(matches!(
        search,
        PathSearch::Found { .. } | PathSearch::NoPath { .. }
    ));
    assert!(elapsed.as_millis() < 1000, "took {elapsed:?}");
}
