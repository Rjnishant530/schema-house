//! KTD7 determinism: identical input -> identical bytes, goldens, and edits
//! touching only the edited block.

mod common;

use std::collections::BTreeMap;

use common::{assert_golden, because, lint_doc, qn, sample_doc, sample_snapshot, viewpoint_doc};
use sh_model::{DiagramDoc, Snapshot, SuppressionKey, TableLayout};

#[test]
fn serializing_twice_is_byte_identical() {
    let doc = sample_doc();
    assert_eq!(doc.to_toml_string(), doc.to_toml_string());
    let snap = sample_snapshot();
    assert_eq!(snap.to_json_string(), snap.to_json_string());
}

#[test]
fn table_insertion_order_does_not_matter() {
    let doc = sample_doc();
    let mut reversed = doc.clone();
    let entries: Vec<_> = doc.tables.clone().into_iter().rev().collect();
    reversed.tables = BTreeMap::new();
    for (k, v) in entries {
        reversed.tables.insert(k, v);
    }
    assert_eq!(doc.to_toml_string(), reversed.to_toml_string());
}

#[test]
fn snapshot_list_order_does_not_matter() {
    let snap = sample_snapshot();
    let mut shuffled = snap.clone();
    for t in shuffled.schema.tables.values_mut() {
        t.foreign_keys.reverse();
        t.check_constraints.reverse();
        t.indexes.reverse();
        t.unique_constraints.reverse();
    }
    shuffled.schema.unrepresented.reverse();
    // Rebuild the table map in reverse insertion order too.
    let tables: Vec<_> = shuffled.schema.tables.clone().into_iter().rev().collect();
    shuffled.schema.tables.clear();
    shuffled.schema.tables.extend(tables);
    assert_eq!(snap.to_json_string(), shuffled.to_json_string());
}

#[test]
fn snapshot_preserves_column_order() {
    let snap = sample_snapshot();
    let back = Snapshot::from_json_str(&snap.to_json_string()).unwrap();
    let cols: Vec<_> = back.schema.tables[&qn("public", "accounts")]
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(cols, ["id", "email", "created_at", "email_lower", "status"]);
}

#[test]
fn diagram_matches_golden() {
    assert_golden("diagram.toml", &sample_doc().to_toml_string());
}

#[test]
fn pasted_ddl_diagram_matches_golden() {
    let mut doc = DiagramDoc::new("pasted-sql", Some(sh_model::Dialect::MySql));
    doc.source.ddl = Some(
        "CREATE TABLE `t` (\n  id INT AUTO_INCREMENT PRIMARY KEY, -- \"quoted\"\n  note TEXT\n);\n"
            .into(),
    );
    doc.tables.insert(qn("", "t"), TableLayout::at(0, 0));
    assert_golden("pasted.schemahouse.toml", &doc.to_toml_string());
}

#[test]
fn snapshot_matches_golden() {
    assert_golden("snapshot.json", &sample_snapshot().to_json_string());
}

#[test]
fn goldens_load_back_equal() {
    let text = std::fs::read_to_string(common::golden_path("diagram.toml")).unwrap();
    assert_eq!(DiagramDoc::from_toml_str(&text).unwrap(), sample_doc());
    let text = std::fs::read_to_string(common::golden_path("snapshot.json")).unwrap();
    let mut expected = sample_snapshot();
    expected.schema.normalize();
    assert_eq!(Snapshot::from_json_str(&text).unwrap(), expected);
}

#[test]
fn output_is_lf_with_single_trailing_newline() {
    for text in [
        sample_doc().to_toml_string(),
        sample_snapshot().to_json_string(),
    ] {
        assert!(!text.contains('\r'));
        assert!(text.ends_with('\n'));
        assert!(!text.ends_with("\n\n"));
    }
}

#[test]
fn moving_one_table_changes_only_its_block() {
    let doc = sample_doc();
    let before = doc.to_toml_string();
    let mut moved = doc.clone();
    let t = moved.tables.get_mut(&qn("public", "orders")).unwrap();
    t.x += 37;
    t.y -= 5;
    let after = moved.to_toml_string();

    let before_lines: Vec<_> = before.lines().collect();
    let after_lines: Vec<_> = after.lines().collect();
    assert_eq!(before_lines.len(), after_lines.len());

    let header = before_lines
        .iter()
        .position(|l| *l == r#"[tables."public"."orders"]"#)
        .unwrap();
    let block_end = before_lines[header..]
        .iter()
        .position(|l| l.is_empty())
        .map_or(before_lines.len(), |p| header + p);
    let changed: Vec<usize> = (0..before_lines.len())
        .filter(|&i| before_lines[i] != after_lines[i])
        .collect();
    assert_eq!(changed.len(), 2, "exactly x and y change: {changed:?}");
    assert!(changed.iter().all(|&i| i > header && i < block_end));
}

// ---- lint settings and suppressions (schema-lint plan U2) ------------------

#[test]
fn lint_diagram_matches_golden_and_loads_back_equal() {
    assert_golden("diagram_lint.toml", &lint_doc().to_toml_string());
    let text = std::fs::read_to_string(common::golden_path("diagram_lint.toml")).unwrap();
    assert_eq!(DiagramDoc::from_toml_str(&text).unwrap(), lint_doc());
}

#[test]
fn suppression_and_rule_insertion_order_does_not_matter() {
    let doc = lint_doc();
    let mut reversed = doc.clone();
    let rules: Vec<_> = doc.lint.disabled_rules.iter().rev().cloned().collect();
    reversed.lint.disabled_rules.clear();
    reversed.lint.disabled_rules.extend(rules);
    for t in reversed.tables.values_mut() {
        let entries: Vec<_> = std::mem::take(&mut t.suppress).into_iter().rev().collect();
        t.suppress.extend(entries);
    }
    assert_eq!(doc.to_toml_string(), reversed.to_toml_string());
}

#[test]
fn lint_blocks_follow_source_and_suppressions_follow_their_table() {
    let mut doc = DiagramDoc::new("dbmate", Some(sh_model::Dialect::PostgreSql));
    doc.lint.disabled_rules.insert("isolated-table".into());
    let mut t = TableLayout::at(120, 40);
    t.color = Some("#4f7".into());
    t.suppress.insert(
        SuppressionKey::index("redundant-index", "idx_b"),
        because(""),
    );
    t.suppress
        .insert(SuppressionKey::table("no-primary-key"), because("Log."));
    t.suppress.insert(
        SuppressionKey::columns("fk-without-index", ["customer_id"]),
        because(""),
    );
    doc.tables.insert(qn("public", "orders"), t);
    doc.tables
        .insert(qn("public", "users"), TableLayout::at(0, 0));
    assert_eq!(
        doc.to_toml_string(),
        r##"format_version = 1

[source]
adapter = "dbmate"
dialect = "postgresql"

[lint.rules."isolated-table"]
enabled = false

[tables."public"."orders"]
x = 120
y = 40
collapsed = false
color = "#4f7"

[[tables."public"."orders".suppress]]
rule = "fk-without-index"
columns = ["customer_id"]
reason = ""

[[tables."public"."orders".suppress]]
rule = "no-primary-key"
reason = "Log."

[[tables."public"."orders".suppress]]
rule = "redundant-index"
index = "idx_b"
reason = ""

[tables."public"."users"]
x = 0
y = 0
collapsed = false
"##
    );
}

// ---- viewpoints (focus-views plan U2, KTD4) --------------------------------

#[test]
fn viewpoint_diagram_matches_golden_and_loads_back_equal() {
    assert_golden("viewpoints.toml", &viewpoint_doc().to_toml_string());
    let text = std::fs::read_to_string(common::golden_path("viewpoints.toml")).unwrap();
    assert_eq!(DiagramDoc::from_toml_str(&text).unwrap(), viewpoint_doc());
}

#[test]
fn viewpoints_come_after_everything_else_and_leave_the_rest_unchanged() {
    let plain = sample_doc().to_toml_string();
    let with = viewpoint_doc().to_toml_string();
    // A document without viewpoints writes exactly what it wrote before
    // viewpoints existed (also pinned by `diagram_matches_golden`), and
    // viewpoints only append.
    assert!(!plain.contains("viewpoint"));
    let tail = with
        .strip_prefix(plain.as_str())
        .expect("viewpoints are appended");
    assert!(tail.starts_with("\n[viewpoints.\"auth-0001\"]\nname = \"Auth\"\nviewpoint = true\n"));
}

#[test]
fn moving_one_member_changes_only_its_x_and_y() {
    let doc = viewpoint_doc();
    let before = doc.to_toml_string();
    let mut moved = doc.clone();
    let m = moved
        .viewpoints
        .get_mut("billing-3f9a")
        .unwrap()
        .tables
        .get_mut(&qn("public", "orders"))
        .unwrap();
    m.x += 5;
    m.y += 5;
    let after = moved.to_toml_string();
    let (b, a): (Vec<_>, Vec<_>) = (before.lines().collect(), after.lines().collect());
    assert_eq!(b.len(), a.len());
    let changed: Vec<usize> = (0..b.len()).filter(|&i| b[i] != a[i]).collect();
    assert_eq!(changed.len(), 2);
    assert!(a[changed[0]].starts_with("x = ") && a[changed[1]].starts_with("y = "));
    assert_eq!(a[changed[1] + 1], "member = true");
}
