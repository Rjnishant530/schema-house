//! Deterministic, literal Markdown (migration-review plan U6, KTD12).

mod common;

use std::path::PathBuf;

use common::*;
use sh_model::{Column, QualifiedName};
use sh_review::{BaseMode, MARKDOWN_BUDGET, Notice, code_span, display_value, markdown};

// ---------- helpers ----------

fn golden_path(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/markdown")
        .join(file)
}

fn check_golden(file: &str, actual: &str) {
    let path = golden_path(file);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).expect("write golden");
    }
    let expected = std::fs::read_to_string(&path)
        .expect("golden file (run with UPDATE_GOLDEN=1 to create)")
        .replace("\r\n", "\n");
    assert_eq!(actual, expected, "golden mismatch for {file}");
}

/// GitHub-flavoured HTML, with raw HTML passed through so that any that
/// slipped into the Markdown shows up in the output.
fn html(md: &str) -> String {
    let mut o = comrak::Options::default();
    o.extension.autolink = true;
    o.extension.strikethrough = true;
    o.extension.table = true;
    o.extension.tasklist = true;
    o.render.r#unsafe = true;
    comrak::markdown_to_html(md, &o)
}

fn unescape_html(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// The text of every `<code>` element.
fn code_texts(html: &str) -> Vec<String> {
    html.split("<code>")
        .skip(1)
        .map(|rest| unescape_html(&rest[..rest.find("</code>").expect("closed")]))
        .collect()
}

/// Every allowed tag of the rendered Markdown; anything else (links,
/// images, raw HTML) fails.
fn assert_literal(md: &str) -> String {
    let h = html(md);
    for bad in ["<a ", "<a>", "<img", "<b>", "<script", "raw HTML omitted"] {
        assert!(!h.contains(bad), "{bad} in\n{h}\nfrom\n{md}");
    }
    let mut rest = h.as_str();
    while let Some(i) = rest.find('<') {
        let tag_end = rest[i..].find('>').unwrap() + i;
        let tag = rest[i + 1..tag_end].trim_start_matches('/');
        let name = tag.split(' ').next().unwrap();
        assert!(
            ["h2", "h3", "p", "ul", "li", "code", "strong", "em"].contains(&name),
            "unexpected <{tag}> in\n{h}"
        );
        rest = &rest[tag_end + 1..];
    }
    h
}

fn added_table_case(name: QualifiedName) -> Case {
    let base = schema_of(vec![table("a", &[], &[])]);
    let mut head = base.clone();
    head.insert_table(table_in(name, &[], &[]));
    Case::new(base, head)
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn assert_shape(md: &str) {
    assert!(!md.contains('\r'), "LF only");
    assert!(
        md.ends_with('\n') && !md.ends_with("\n\n"),
        "one trailing newline"
    );
}

// ---------- AE1 ----------

/// Covers AE1.
#[test]
fn ae1_same_review_gives_identical_text() {
    let mut c = ae2();
    c.header.base.label = "trunk".into();
    let a = markdown(&c.review());
    let b = markdown(&c.review());
    assert_eq!(a, b);
    assert_shape(&a);
    assert!(a.contains("`trunk`"), "{a}");
    assert!(a.contains("merge-base `a1b2c3d4e5f6`"), "{a}");
    assert!(!a.contains("a1b2c3d4e5f60"), "12-character id only");
    assert!(a.contains("working copy of `feature/audit`"), "{a}");
    let manifest = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
    assert!(!a.replace('\\', "/").contains(&manifest), "no local path");
    assert!(!a.contains("2026") && !a.contains("UTC"), "no timestamp");
    assert_literal(&a);
    check_golden("ae2.md", &a);
}

#[test]
fn tip_and_detached_head_are_named() {
    let mut c = ae2();
    c.header.base.mode = BaseMode::Tip;
    c.header.head.branch = None;
    let md = markdown(&c.review());
    assert!(md.contains("(tip `a1b2c3d4e5f6`)"), "{md}");
    assert!(md.contains("working copy of `ffeeddccbbaa`"), "{md}");
}

// ---------- AE3 ----------

/// Covers AE3.
#[test]
fn ae3_stale_warning_is_the_first_line_after_the_header() {
    let mut c = ae2();
    c.notices = vec![
        Notice::Drift { unbuilt: 1 },
        Notice::Stale {
            missing: 2,
            differing: 0,
            settings_differ: false,
        },
    ];
    let md = markdown(&c.review());
    let head_line = md
        .lines()
        .position(|l| l.contains("**Head:**"))
        .expect("head line");
    let next = md
        .lines()
        .skip(head_line + 1)
        .find(|l| !l.is_empty())
        .unwrap();
    assert!(
        next.contains("Base snapshot is stale: 2 migrations at this commit are not in it"),
        "{md}"
    );
}

#[test]
fn every_notice_renders_in_the_fixed_order() {
    let mut c = ae2();
    c.head.provenance = provenance(false);
    c.head.provenance.introspector_version = "pg-2".into();
    c.notices = vec![
        Notice::Shallow,
        Notice::MultipleMergeBases,
        Notice::BaseUnknownKeys {
            file: "schemahouse.toml".into(),
            message: "schemahouse.toml: unknown key `tables.\"public\".\"a\".shade`".into(),
        },
        Notice::FreshnessNotChecked {
            reason: "db/migrations/*.sql: **not** [read](x)".into(),
        },
        Notice::Drift { unbuilt: 3 },
        Notice::Stale {
            missing: 1,
            differing: 2,
            settings_differ: true,
        },
    ];
    let md = markdown(&c.review());
    assert_literal(&md);
    assert_shape(&md);
    check_golden("warnings.md", &md);
}

// ---------- AE7 and literal rendering ----------

/// Covers AE7.
#[test]
fn ae7_hostile_table_name_renders_literally() {
    let name = "x`](http://evil)|<b>";
    let md = markdown(&added_table_case(qn(name)).review());
    let h = assert_literal(&md);
    let codes = code_texts(&h);
    assert!(
        codes.iter().any(|c| c.contains(name)),
        "{name} not verbatim in a code element: {codes:?}"
    );
}

#[test]
fn hostile_names_render_literally() {
    let cases: &[(&str, &str)] = &[
        ("@org/team", "@org/team"),
        ("#123", "#123"),
        ("www.example.com", "www.example.com"),
        ("https://example.com/x", "https://example.com/x"),
        ("```", "```"),
        ("`edge`", "`edge`"),
        ("new\nline", "new\\u{A}line"),
        ("tab\there", "tab\\u{9}here"),
        ("line\u{2028}sep", "line\\u{2028}sep"),
        ("zero\u{200D}joiner", "zero\\u{200D}joiner"),
        ("tag\u{E0041}char", "tag\\u{E0041}char"),
        ("back\\u0041slash", "back\\u{5C}u0041slash"),
        ("rtl\u{202E}gnol", "rtl\\u{202E}gnol"),
        ("pipe|<lt", "pipe|<lt"),
        ("*star*_under_", "*star*_under_"),
    ];
    for (raw, shown) in cases {
        // Unqualified; `QualifiedName`'s display quotes the name.
        let md = markdown(&added_table_case(QualifiedName::new("", *raw)).review());
        let h = assert_literal(&md);
        let codes = code_texts(&h);
        assert!(
            codes.iter().any(|c| *c == format!("\"{shown}\"")),
            "{raw:?}: {shown:?} not a code element: {codes:?}\n{md}"
        );
        assert!(
            !md.contains('\u{202E}') && !md.contains('\u{200D}'),
            "{raw:?}"
        );
    }
}

#[test]
fn ref_names_and_reasons_render_literally() {
    let mut c = ae2();
    c.header.base.label = "evil\u{202E}fer|<b>".into();
    c.header.head.branch = Some("**bold** [x](http://y) @team".into());
    c.notices = vec![Notice::FreshnessNotChecked {
        reason: "db/migrations/2024_*.sql\u{202E} is <i>odd</i>".into(),
    }];
    let md = markdown(&c.review());
    let h = assert_literal(&md);
    let codes = code_texts(&h);
    assert!(
        codes.contains(&"evil\\u{202E}fer|<b>".to_string()),
        "{codes:?}"
    );
    assert!(codes.contains(&"**bold** [x](http://y) @team".to_string()));
    assert!(codes.contains(&"db/migrations/2024_*.sql\\u{202E} is <i>odd</i>".to_string()));
    assert!(!md.contains('\u{202E}'));
}

#[test]
fn empty_values_render_as_a_fixed_word() {
    let mut c = ae2();
    c.header.base.label = String::new();
    let md = markdown(&c.review());
    assert!(md.contains("**Base:** (empty)"), "{md}");
    assert_eq!(code_span(""), "(empty)");
    assert_eq!(display_value(""), "(empty)");
}

#[test]
fn code_spans_survive_backticks() {
    assert_eq!(code_span("a"), "`a`");
    assert_eq!(code_span("a`b"), "``a`b``");
    assert_eq!(code_span("`"), "`` ` ``");
    assert_eq!(code_span("``x"), "``` ``x ```");
    assert_eq!(code_span(" x "), "`  x  `");
    for v in ["`", "``x", "a``b`", " x ", "x ", "` `"] {
        let h = html(&format!("{}\n", code_span(v)));
        assert_eq!(code_texts(&h), vec![v.to_string()], "{v:?}");
    }
}

#[test]
fn display_value_escapes_without_fences() {
    assert_eq!(display_value("a\u{202E}b"), "a\\u{202E}b");
    assert_eq!(display_value("a\\ub"), "a\\u{5C}ub");
    assert_eq!(display_value("a\\b"), "a\\b");
    assert_eq!(
        display_value("\u{85}\u{2029}\u{FEFF}\u{AD}"),
        "\\u{85}\\u{2029}\\u{FEFF}\\u{AD}"
    );
}

// ---------- budget ----------

/// 400 changed tables with 20 added columns each: about 400,000 characters
/// in full.
fn big_case(column_name: &dyn Fn(usize) -> String) -> Case {
    let base = schema_of(
        (0..400)
            .map(|i| table(&format!("t{i:03}"), &[], &[]))
            .collect(),
    );
    let mut head = base.clone();
    for t in head.tables.values_mut() {
        for k in 0..20 {
            t.columns.push(Column::new(column_name(k), "text"));
        }
    }
    let mut c = Case::new(base, head);
    c.notices = vec![Notice::Drift { unbuilt: 1 }];
    c
}

fn check_budget(c: &Case) {
    let review = c.review();
    let md = markdown(&review);
    assert_shape(&md);
    assert!(utf16_len(&md) <= MARKDOWN_BUDGET, "{}", utf16_len(&md));
    let shown = md.lines().filter(|l| l.starts_with("### ")).count();
    let omitted = 400 - shown;
    assert!(shown > 0 && omitted > 0, "{shown}");
    let last = md.lines().last().unwrap();
    assert_eq!(last, format!("... and {omitted} more tables not shown"));
    assert!(md.contains("400 changed"), "counts cover every table");
    assert!(md.contains("1 migration not built yet"), "warnings kept");
    assert_literal(&md);
}

/// Covers AE7.
#[test]
fn ae7_long_review_stops_within_the_comment_limit() {
    check_budget(&big_case(&|k| {
        format!("a_fairly_long_column_name_number_{k:02}")
    }));
}

#[test]
fn emoji_heavy_review_stays_within_the_limit() {
    check_budget(&big_case(&|k| format!("col_{k:02}_😀😀😀😀😀😀😀😀😀😀")));
}

#[test]
fn a_review_that_fits_has_no_trailer() {
    let md = markdown(&ae2().review());
    assert!(!md.contains("more table"), "{md}");
}

// ---------- no changes and renames ----------

#[test]
fn no_changes_keeps_header_and_warnings() {
    let s = schema_of(vec![table("a", &[], &[])]);
    let mut c = Case::new(s.clone(), s);
    c.notices = vec![Notice::Drift { unbuilt: 1 }];
    let md = markdown(&c.review());
    assert!(md.contains("No schema changes"), "{md}");
    assert!(md.contains("**Base:**") && md.contains("1 migration not built yet"));
    assert!(!md.contains("### "));
    assert_shape(&md);
    check_golden("no_changes.md", &md);
}

#[test]
fn no_changes_with_differing_enums_says_so() {
    let tables = vec![table("a", &[], &[])];
    let base = schema_of(tables.clone());
    let mut head = schema_of(tables);
    head.insert_enum(sh_model::EnumType {
        name: qn("mood"),
        values: vec!["ok".into()],
    });
    let md = markdown(&Case::new(base, head).review());
    let i = md.find("No schema changes").expect("no changes line");
    assert!(md[i..].contains("Not compared"), "{md}");
}

/// Covers R17.
#[test]
fn unticking_a_rename_shows_a_removed_and_an_added_table() {
    let c = ae2();
    let mut r = c.review();
    let before = markdown(&r);
    assert!(before.contains("renamed from `public.users`"), "{before}");
    r.set_rename(&qn("users"), &qn("accounts"), false);
    let after = markdown(&r);
    assert_ne!(before, after);
    assert!(after.contains("`public.users` (removed)"), "{after}");
    assert!(after.contains("`public.accounts` (added)"), "{after}");
    assert!(!after.contains("renamed from"));
    check_golden("ae2_rename_unticked.md", &after);
}
