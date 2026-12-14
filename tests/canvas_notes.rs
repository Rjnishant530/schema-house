//! Notes: markdown subset and the KTD17 link policy (only http/https/mailto
//! open, after the URL is shown; `file:`, UNC and custom schemes are
//! blocked; images never load).

mod canvas_support;

use canvas_support::*;
use eframe::egui::{Modifiers, Pos2};
use egui_kittest::kittest::Queryable;
use schemahouse::canvas::notes::{self, Block, BlockReason, LinkDecision, link_policy};
use sh_model::Note;

#[test]
fn file_unc_and_custom_schemes_are_blocked() {
    assert_eq!(
        link_policy("file:///etc/passwd"),
        LinkDecision::Blocked(BlockReason::File)
    );
    assert_eq!(
        link_policy("FILE://C:/Windows/win.ini"),
        LinkDecision::Blocked(BlockReason::File)
    );
    for unc in [
        r"\\host\share",
        r"\\host\share\file.txt",
        "//host/share",
        r"https:\\host\x",
        r"C:\Users\x",
    ] {
        assert_eq!(
            link_policy(unc),
            LinkDecision::Blocked(BlockReason::Unc),
            "{unc}"
        );
    }
    for custom in [
        "vscode://file/x",
        "javascript:alert(1)",
        "ms-msdt:/id",
        "smb://host/share",
        "data:text/html,x",
        "ssh://host",
    ] {
        assert_eq!(
            link_policy(custom),
            LinkDecision::Blocked(BlockReason::Scheme),
            "{custom}"
        );
    }
    for bad in [
        "",
        "relative/path",
        "https://",
        "https:/host",
        "http://exa mple.com",
        "mailto:",
        "https://x\u{0}y",
    ] {
        assert_eq!(
            link_policy(bad),
            LinkDecision::Blocked(BlockReason::Malformed),
            "{bad:?}"
        );
    }
    let long = format!("https://example.com/{}", "a".repeat(notes::MAX_URL_LEN));
    assert!(matches!(link_policy(&long), LinkDecision::Blocked(_)));
}

#[test]
fn http_https_mailto_need_confirmation_with_the_url() {
    for ok in [
        "https://example.com/docs?a=1#x",
        "http://example.com",
        "HTTPS://EXAMPLE.COM",
        "mailto:team@example.com",
        "  https://example.com/trimmed  ",
    ] {
        assert_eq!(
            link_policy(ok),
            LinkDecision::Confirm(ok.trim().to_string()),
            "{ok}"
        );
    }
}

#[test]
fn markdown_subset_parses() {
    let md = "# Title\n\nSome **bold** and *it* with `code` and user_id.\n\n- one\n  - nested\n1. first\n\n```\nselect 1;\n```\n---\n[docs](https://example.com) <mailto:a@b.c>";
    let blocks = notes::parse(md);
    assert!(matches!(&blocks[0], Block::Heading { level: 1, .. }));
    let Block::Paragraph(spans) = &blocks[1] else {
        panic!("{blocks:?}")
    };
    assert!(spans.iter().any(|s| s.text == "bold" && s.style.bold));
    assert!(spans.iter().any(|s| s.text == "it" && s.style.italic));
    assert!(spans.iter().any(|s| s.text == "code" && s.style.code));
    assert!(
        spans.iter().any(|s| s.text.contains("user_id")),
        "underscores stay literal"
    );
    assert!(matches!(&blocks[2], Block::ListItem { depth: 0, .. }));
    assert!(matches!(&blocks[3], Block::ListItem { depth: 1, .. }));
    assert!(matches!(&blocks[4], Block::ListItem { marker, .. } if marker == "1."));
    assert_eq!(blocks[5], Block::Code("select 1;".into()));
    assert_eq!(blocks[6], Block::Rule);
    let Block::Paragraph(spans) = &blocks[7] else {
        panic!("{blocks:?}")
    };
    let links: Vec<_> = spans.iter().filter_map(|s| s.link.as_deref()).collect();
    assert_eq!(links, ["https://example.com", "mailto:a@b.c"]);
}

#[test]
fn remote_images_are_never_loaded() {
    let blocks =
        notes::parse("![diagram](https://evil.example/track.png) ![](\\\\host\\share\\x.png)");
    let Block::Paragraph(spans) = &blocks[0] else {
        panic!("{blocks:?}")
    };
    let images: Vec<_> = spans.iter().filter(|s| s.image).collect();
    assert_eq!(images.len(), 2);
    assert_eq!(images[0].text, "[image: diagram]");
    assert_eq!(images[1].text, "[image]");
    // The source is dropped at parse time: nothing in the model could load it.
    for s in spans {
        assert!(s.link.is_none());
        assert!(!s.text.contains("evil.example"));
        assert!(!s.text.contains("share"));
    }
}

fn note_fixture(text: &str) -> Fixture {
    let mut d = doc();
    d.notes.insert(
        "note-1".into(),
        Note {
            x: 0,
            y: 500,
            w: 320,
            h: 120,
            color: None,
            tables: Default::default(),
            text: text.into(),
        },
    );
    Fixture::new(schema(), d)
}

/// Diagram point on the first characters of the note's first line.
const LINK_POINT: Pos2 = Pos2::new(10.0 + 20.0, 500.0 + 8.0 + 8.0);

#[test]
fn clicking_an_https_link_shows_the_url_and_opens_only_after_confirming() {
    let mut h = harness(note_fixture("[open the docs](https://example.com/docs)"));
    click(&mut h, LINK_POINT, Modifiers::NONE);
    h.run_steps(2);
    assert!(
        h.state().opened.is_empty(),
        "nothing opens before confirming"
    );
    h.get_by_label("https://example.com/docs");
    h.get_by_label("Open").click();
    h.run_steps(3);
    assert_eq!(
        h.state().opened,
        vec!["https://example.com/docs".to_string()]
    );
    assert!(h.query_by_label("Open link?").is_none());
}

#[test]
fn cancelling_the_prompt_opens_nothing() {
    let mut h = harness(note_fixture("[open the docs](https://example.com/docs)"));
    click(&mut h, LINK_POINT, Modifiers::NONE);
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    assert!(h.state().opened.is_empty());
}

#[test]
fn clicking_a_file_link_is_blocked_without_an_open_button() {
    for target in ["file:///etc/passwd", r"\\host\share", "vscode://x"] {
        let mut h = harness(note_fixture(&format!("[open the docs]({target})")));
        click(&mut h, LINK_POINT, Modifiers::NONE);
        h.run_steps(2);
        h.get_by_label("Link blocked");
        assert!(h.query_by_label("Open").is_none(), "{target}");
        h.get_by_label("Close").click();
        h.run_steps(3);
        assert!(h.state().opened.is_empty(), "{target}");
    }
}
