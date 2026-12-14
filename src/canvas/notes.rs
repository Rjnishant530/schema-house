//! Markdown notes: a small in-house renderer and the link policy (KTD17).
//!
//! Supported subset: `#`/`##`/`###` headings, paragraphs, `-`/`*`/`+` and
//! `1.` lists (indented by two spaces per level), fenced code blocks,
//! `---` rules, and inline `**bold**`, `*italic*`, `` `code` ``,
//! `[text](url)`, `<url>` and `![alt](src)`.
//!
//! Safety (KTD17, risk "markdown note links"):
//! - Only `http`, `https` and `mailto` links can be opened, and only after
//!   the URL was shown in a confirmation prompt ([`LinkPrompt`]).
//!   `file:` links, UNC paths (`\\host\share`, `//host/share`), relative
//!   paths and every other scheme are blocked ([`link_policy`]).
//! - Images are never loaded: `![alt](src)` renders as the text
//!   `[image: alt]` and `src` is dropped at parse time.
//! - Raw HTML is shown as text.

use std::ops::Range;
use std::sync::Arc;

use eframe::egui;
use egui::epaint::text::{CharIndex, LayoutJob, TextFormat};
use egui::text::CCursor;
use egui::{Color32, FontId, Galley, Pos2, Rect, Stroke, Vec2};

use super::egui_metrics::diagram_family;

/// Longest URL the prompt accepts (longer ones are blocked).
pub const MAX_URL_LEN: usize = 2048;

/// What clicking a link does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkDecision {
    /// Allowed scheme: show this URL in a confirmation prompt, open only
    /// after the user confirms.
    Confirm(String),
    /// Never opened.
    Blocked(BlockReason),
}

/// Why a link is blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockReason {
    /// `file:` URL.
    File,
    /// `\\host\share`, `//host/share` or a backslash anywhere.
    Unc,
    /// A scheme other than http, https, mailto.
    Scheme,
    /// No scheme (a relative path), empty, too long, whitespace or control
    /// characters, or an http(s) URL without a host.
    Malformed,
}

impl BlockReason {
    pub fn message(self) -> &'static str {
        match self {
            BlockReason::File => "Links to local files are blocked in notes.",
            BlockReason::Unc => "Links to network shares are blocked in notes.",
            BlockReason::Scheme => "Only http, https and mailto links can be opened from notes.",
            BlockReason::Malformed => "This link is not a valid web or mail address.",
        }
    }
}

/// The KTD17 link policy. Pure, so it is unit tested.
pub fn link_policy(raw: &str) -> LinkDecision {
    let url = raw.trim();
    if url.is_empty()
        || url.len() > MAX_URL_LEN
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return LinkDecision::Blocked(BlockReason::Malformed);
    }
    if url.starts_with("\\\\") || url.starts_with("//") || url.contains('\\') {
        return LinkDecision::Blocked(BlockReason::Unc);
    }
    let Some(colon) = url.find(':') else {
        return LinkDecision::Blocked(BlockReason::Malformed);
    };
    let scheme = &url[..colon];
    let valid_scheme = scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid_scheme {
        // e.g. `C:\x` is caught above; `a/b:c` is a relative path.
        return LinkDecision::Blocked(BlockReason::Malformed);
    }
    let rest = &url[colon + 1..];
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" => {
            let Some(after) = rest.strip_prefix("//") else {
                return LinkDecision::Blocked(BlockReason::Malformed);
            };
            let host_end = after.find(['/', '?', '#']).unwrap_or(after.len());
            let authority = &after[..host_end];
            let host = authority.rsplit('@').next().unwrap_or("");
            if host.is_empty() || host.starts_with(':') {
                return LinkDecision::Blocked(BlockReason::Malformed);
            }
            LinkDecision::Confirm(url.to_string())
        }
        "mailto" => {
            if rest.is_empty() || rest.starts_with('/') {
                return LinkDecision::Blocked(BlockReason::Malformed);
            }
            LinkDecision::Confirm(url.to_string())
        }
        "file" => LinkDecision::Blocked(BlockReason::File),
        _ => LinkDecision::Blocked(BlockReason::Scheme),
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Inline style flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpanStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
}

/// A run of text with one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: SpanStyle,
    /// The raw link target (`[text](url)`), checked by [`link_policy`] on click.
    pub link: Option<String>,
    /// An image placeholder (`![alt](src)`): the source is dropped, nothing loads.
    pub image: bool,
}

impl Span {
    fn plain(text: impl Into<String>, style: SpanStyle) -> Self {
        Span {
            text: text.into(),
            style,
            link: None,
            image: false,
        }
    }
}

/// A markdown block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    Paragraph(Vec<Span>),
    /// `marker` is "•" or "3." etc.; `depth` 0-based.
    ListItem {
        marker: String,
        depth: u8,
        spans: Vec<Span>,
    },
    Code(String),
    Rule,
}

/// Parses the supported markdown subset. Never fails.
pub fn parse(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    let mut lines = text.lines().peekable();
    let flush = |para: &mut Vec<&str>, blocks: &mut Vec<Block>| {
        if !para.is_empty() {
            let joined = para.join(" ");
            blocks.push(Block::Paragraph(parse_inline(&joined)));
            para.clear();
        }
    };
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if trimmed.starts_with("```") {
            flush(&mut para, &mut blocks);
            let mut code = Vec::new();
            for l in lines.by_ref() {
                if l.trim_start().starts_with("```") {
                    break;
                }
                code.push(l);
            }
            blocks.push(Block::Code(code.join("\n")));
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut para, &mut blocks);
            continue;
        }
        if let Some((level, rest)) = heading(trimmed) {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Heading {
                level,
                spans: parse_inline(rest),
            });
            continue;
        }
        if is_rule(trimmed) {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Rule);
            continue;
        }
        if let Some((marker, rest)) = list_marker(trimmed) {
            flush(&mut para, &mut blocks);
            blocks.push(Block::ListItem {
                marker,
                depth: u8::try_from((indent / 2).min(6)).unwrap_or(6),
                spans: parse_inline(rest),
            });
            continue;
        }
        para.push(trimmed);
    }
    flush(&mut para, &mut blocks);
    blocks
}

fn heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.is_empty() || rest.starts_with(' ') {
            return Some((hashes as u8, rest.trim()));
        }
    }
    None
}

fn is_rule(line: &str) -> bool {
    let t = line.trim();
    t.len() >= 3
        && (t.chars().all(|c| c == '-')
            || t.chars().all(|c| c == '*')
            || t.chars().all(|c| c == '_'))
}

fn list_marker(line: &str) -> Option<(String, &str)> {
    for m in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(m) {
            return Some(("•".into(), rest));
        }
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if (1..=9).contains(&digits) {
        let rest = &line[digits..];
        if let Some(rest) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some((format!("{}.", &line[..digits]), rest));
        }
    }
    None
}

/// Parses inline markup into spans.
pub fn parse_inline(text: &str) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    let mut style = SpanStyle::default();
    let mut buf = String::new();
    let push = |buf: &mut String, spans: &mut Vec<Span>, style: SpanStyle| {
        if !buf.is_empty() {
            spans.push(Span::plain(std::mem::take(buf), style));
        }
    };
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let c = rest.chars().next().unwrap_or('\0');
        if c == '\\'
            && let Some(next) = rest[1..].chars().next()
            && "\\`*_[]()<>!#".contains(next)
        {
            buf.push(next);
            i += 1 + next.len_utf8();
            continue;
        }
        if c == '`'
            && let Some(end) = rest[1..].find('`')
        {
            push(&mut buf, &mut spans, style);
            let code = &rest[1..1 + end];
            spans.push(Span::plain(
                code,
                SpanStyle {
                    code: true,
                    ..style
                },
            ));
            i += end + 2;
            continue;
        }
        if rest.starts_with("**") && (style.bold || rest[2..].contains("**")) {
            push(&mut buf, &mut spans, style);
            style.bold = !style.bold;
            i += 2;
            continue;
        }
        if c == '*' && (style.italic || rest[1..].contains('*')) {
            push(&mut buf, &mut spans, style);
            style.italic = !style.italic;
            i += 1;
            continue;
        }
        if rest.starts_with("![")
            && let Some((alt, _src, len)) = bracket_link(&rest[1..])
        {
            push(&mut buf, &mut spans, style);
            let label = if alt.trim().is_empty() {
                "[image]".to_string()
            } else {
                format!("[image: {}]", alt.trim())
            };
            spans.push(Span {
                text: label,
                style,
                link: None,
                image: true,
            });
            i += 1 + len;
            continue;
        }
        if c == '['
            && let Some((label, url, len)) = bracket_link(rest)
        {
            push(&mut buf, &mut spans, style);
            let shown = if label.is_empty() { url } else { label };
            spans.push(Span {
                text: shown.to_string(),
                style,
                link: Some(url.to_string()),
                image: false,
            });
            i += len;
            continue;
        }
        if c == '<'
            && let Some(end) = rest.find('>')
        {
            let inner = &rest[1..end];
            let lower = inner.to_ascii_lowercase();
            if !inner.contains(char::is_whitespace)
                && (lower.starts_with("http://")
                    || lower.starts_with("https://")
                    || lower.starts_with("mailto:"))
            {
                push(&mut buf, &mut spans, style);
                spans.push(Span {
                    text: inner.to_string(),
                    style,
                    link: Some(inner.to_string()),
                    image: false,
                });
                i += end + 1;
                continue;
            }
        }
        buf.push(c);
        i += c.len_utf8();
    }
    push(&mut buf, &mut spans, style);
    spans
}

/// `[label](url)` at the start of `s` → (label, url, byte length).
fn bracket_link(s: &str) -> Option<(&str, &str, usize)> {
    let s2 = s.strip_prefix('[')?;
    let close = s2.find("](")?;
    let label = &s2[..close];
    if label.contains('\n') {
        return None;
    }
    let after = &s2[close + 2..];
    let end = after.find(')')?;
    let url = after[..end].trim();
    // Drop an optional title: [x](url "title").
    let url = url.split_whitespace().next().unwrap_or("");
    Some((label, url, 1 + close + 2 + end + 1))
}

// ---------------------------------------------------------------------------
// Layout and painting
// ---------------------------------------------------------------------------

/// Colors for note text.
#[derive(Debug, Clone, Copy)]
pub struct NoteColors {
    pub text: Color32,
    pub strong: Color32,
    pub link: Color32,
    pub code_bg: Color32,
    pub weak: Color32,
}

/// One laid-out block: galley at `offset` (relative to the note's text
/// origin), with the character ranges that are links.
pub struct LaidBlock {
    pub offset: Vec2,
    pub galley: Arc<Galley>,
    pub links: Vec<(Range<usize>, String)>,
    pub code_block: bool,
    pub rule: bool,
}

/// Body font size of notes (diagram units).
pub const NOTE_FONT_SIZE: f32 = 13.0;
const BLOCK_GAP: f32 = 4.0;

fn heading_size(level: u8) -> f32 {
    match level {
        1 => 20.0,
        2 => 17.0,
        _ => 15.0,
    }
}

/// Lays out `blocks` for a text column of `width` diagram units.
pub fn layout(
    ctx: &egui::Context,
    blocks: &[Block],
    width: f32,
    colors: &NoteColors,
) -> Vec<LaidBlock> {
    let width = width.max(8.0);
    let mut out = Vec::new();
    let mut y = 0.0;
    for b in blocks {
        let (job, links, x, code_block, rule) = match b {
            Block::Heading { level, spans } => {
                let (job, links) = spans_job(spans, heading_size(*level), width, colors, true);
                (job, links, 0.0, false, false)
            }
            Block::Paragraph(spans) => {
                let (job, links) = spans_job(spans, NOTE_FONT_SIZE, width, colors, false);
                (job, links, 0.0, false, false)
            }
            Block::ListItem {
                marker,
                depth,
                spans,
            } => {
                let indent = 14.0 * f32::from(*depth);
                let mut with_marker = vec![Span::plain(format!("{marker} "), SpanStyle::default())];
                with_marker.extend(spans.iter().cloned());
                let (job, links) =
                    spans_job(&with_marker, NOTE_FONT_SIZE, width - indent, colors, false);
                (job, links, indent, false, false)
            }
            Block::Code(code) => {
                let mut job = LayoutJob::single_section(
                    code.clone(),
                    TextFormat::simple(FontId::monospace(NOTE_FONT_SIZE - 1.0), colors.text),
                );
                job.wrap.max_width = width - 8.0;
                (job, Vec::new(), 4.0, true, false)
            }
            Block::Rule => {
                let job = LayoutJob::single_section(
                    String::new(),
                    TextFormat::simple(FontId::new(6.0, diagram_family()), colors.weak),
                );
                (job, Vec::new(), 0.0, false, true)
            }
        };
        let galley = ctx.fonts_mut(|f| f.layout_job(job));
        let pad = if code_block { 4.0 } else { 0.0 };
        let offset = Vec2::new(x, y + pad);
        y += galley.size().y + BLOCK_GAP + 2.0 * pad;
        out.push(LaidBlock {
            offset,
            galley,
            links,
            code_block,
            rule,
        });
    }
    out
}

fn spans_job(
    spans: &[Span],
    size: f32,
    width: f32,
    colors: &NoteColors,
    heading: bool,
) -> (LayoutJob, Vec<(Range<usize>, String)>) {
    let mut job = LayoutJob::default();
    job.wrap.max_width = width.max(8.0);
    let mut links = Vec::new();
    let mut chars = 0usize;
    for s in spans {
        let font = if s.style.code {
            FontId::monospace(size - 1.0)
        } else {
            FontId::new(size, diagram_family())
        };
        let mut format = TextFormat::simple(font, colors.text);
        if s.style.bold || heading {
            format.color = colors.strong;
        }
        format.italics = s.style.italic;
        if s.style.code {
            format.background = colors.code_bg;
        }
        if s.image {
            format.color = colors.weak;
            format.italics = true;
        }
        if s.link.is_some() {
            format.color = colors.link;
            format.underline = Stroke::new(1.0, colors.link);
        }
        let n = s.text.chars().count();
        if let Some(url) = &s.link {
            links.push((chars..chars + n, url.clone()));
        }
        chars += n;
        job.append(&s.text, 0.0, format);
    }
    (job, links)
}

/// Total height of laid-out blocks.
pub fn content_height(blocks: &[LaidBlock]) -> f32 {
    blocks
        .last()
        .map_or(0.0, |b| b.offset.y + b.galley.size().y)
}

/// Paints laid-out blocks with their text origin at `origin`.
pub fn paint(painter: &egui::Painter, origin: Pos2, blocks: &[LaidBlock], colors: &NoteColors) {
    for b in blocks {
        let pos = origin + b.offset;
        if b.code_block {
            let r = Rect::from_min_size(pos, b.galley.size()).expand2(Vec2::new(4.0, 3.0));
            painter.rect_filled(r, 3.0, colors.code_bg);
        }
        if b.rule {
            let y = pos.y + 3.0;
            let w = painter.clip_rect().right().min(pos.x + 4000.0);
            painter.line_segment(
                [Pos2::new(pos.x, y), Pos2::new(w, y)],
                Stroke::new(1.0, colors.weak),
            );
            continue;
        }
        painter.galley(pos, b.galley.clone(), colors.text);
    }
}

/// The link under `p` (relative to the text origin), if any.
pub fn link_at(blocks: &[LaidBlock], p: Vec2) -> Option<&str> {
    for b in blocks {
        if b.links.is_empty() {
            continue;
        }
        let local = p - b.offset;
        let size = b.galley.size();
        if local.x < 0.0 || local.y < 0.0 || local.x > size.x || local.y > size.y {
            continue;
        }
        for (range, url) in &b.links {
            for i in range.clone() {
                let a = b.galley.pos_from_cursor(CCursor::new(CharIndex(i)));
                let n = b.galley.pos_from_cursor(CCursor::new(CharIndex(i + 1)));
                let right = if (a.min.y - n.min.y).abs() < 0.5 && n.min.x > a.min.x {
                    n.min.x
                } else {
                    a.min.x + 6.0
                };
                let glyph = Rect::from_min_max(a.min, Pos2::new(right, a.max.y));
                if glyph.contains(local.to_pos2()) {
                    return Some(url);
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Confirmation prompt
// ---------------------------------------------------------------------------

/// A link the user clicked: shown in a modal with its full URL before
/// anything opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkPrompt {
    pub raw: String,
    pub decision: LinkDecision,
}

impl LinkPrompt {
    pub fn new(raw: &str) -> Self {
        LinkPrompt {
            raw: raw.chars().take(MAX_URL_LEN + 1).collect(),
            decision: link_policy(raw),
        }
    }
}

/// Shows the prompt. Returns `true` while it should stay open. Opens the URL
/// (`ctx.open_url`) only when the user presses "Open" on an allowed link.
pub fn show_prompt(ctx: &egui::Context, prompt: &LinkPrompt) -> bool {
    let mut keep = true;
    let modal = egui::Modal::new(egui::Id::unique("sh-note-link-prompt")).show(ctx, |ui| {
        ui.set_max_width(420.0);
        match &prompt.decision {
            LinkDecision::Confirm(url) => {
                ui.heading("Open link?");
                ui.label("This note links to:");
                ui.add(egui::Label::new(egui::RichText::new(url).monospace()).wrap());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Open").clicked() {
                        ctx.open_url(egui::OpenUrl::new_tab(url));
                        keep = false;
                    }
                    if ui.button("Cancel").clicked() {
                        keep = false;
                    }
                });
            }
            LinkDecision::Blocked(reason) => {
                ui.heading("Link blocked");
                ui.label(reason.message());
                let shown: String = prompt.raw.chars().take(300).collect();
                ui.add(egui::Label::new(egui::RichText::new(shown).monospace()).wrap());
                ui.add_space(8.0);
                if ui.button("Close").clicked() {
                    keep = false;
                }
            }
        }
    });
    if modal.should_close() {
        keep = false;
    }
    keep
}
