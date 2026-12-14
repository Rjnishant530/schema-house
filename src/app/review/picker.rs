//! The review's base picker (migration review U8, R2, KTD4, KTD5): the
//! repository's branches, remote branches and tags in one filtered list
//! (up to `MAX_REFS`, virtualised), a merge-base / tip toggle and typed
//! input. Typed text is checked against KTD4's allowlist before any git
//! call; a refusal shows its reason inline and keeps focus in the field.
//! Ref names are shown through the KTD12 escaper.

use std::cell::RefCell;
use std::sync::Arc;

use eframe::egui::{self, Align2, RichText};
use sh_project::{BaseChoice, BaseMode, GitReadError, RefInfo, RefKind, TypedRef};
use sh_review::display_value;

use super::super::actions::UiAction;
use super::super::state::AppState;
use super::super::theme;

/// The picker window's title.
pub const TITLE: &str = "Compare schema with";
/// Hint in the filter field.
pub const FILTER_HINT: &str = "Filter, or type a ref or commit id";
/// The merge-base / tip toggle.
pub const MERGE_BASE: &str = "Where this branch left it (merge-base)";
pub const TIP: &str = "Its latest commit (tip)";
/// "Compare" with the typed text.
pub const COMPARE: &str = "Compare";
pub const CANCEL: &str = "Cancel";
/// While the refs are read.
pub const LOADING_REFS: &str = "Reading branches and tags…";
/// No ref matches the filter.
pub const NO_MATCH: &str = "No branch or tag matches. Press Enter to use the typed text.";

/// The refs the picker lists.
#[derive(Debug, Clone)]
pub enum RefList {
    Loading,
    Ready(Arc<Vec<RefInfo>>),
    Failed(String),
}

/// The open picker.
#[derive(Debug, Clone)]
pub struct Picker {
    /// The filter, which is also the typed ref.
    pub query: String,
    pub mode: BaseMode,
    pub refs: RefList,
    /// Why the typed text was refused (KTD4), shown under the field.
    pub typed_error: Option<String>,
    /// Why the picker is the first screen ("No default branch found; choose
    /// a base"), or why the last base failed.
    pub message: Option<String>,
    /// [`Picker::rows`] for the last query and ref list.
    rows_cache: RefCell<RowsCache>,
}

/// The listed rows for one query over one ref list, with the ref list's
/// lowercased short names.
#[derive(Debug, Clone, Default)]
struct RowsCache {
    refs: Option<Arc<Vec<RefInfo>>>,
    lowered: Vec<String>,
    query: String,
    rows: Arc<[PickerRow]>,
}

impl Picker {
    pub fn new(mode: BaseMode, message: Option<String>) -> Self {
        Picker {
            query: String::new(),
            mode,
            refs: RefList::Loading,
            typed_error: None,
            message,
            rows_cache: RefCell::default(),
        }
    }

    /// The listed rows for the current filter, computed once per query and
    /// ref list.
    pub fn rows(&self) -> Arc<[PickerRow]> {
        let RefList::Ready(refs) = &self.refs else {
            return Arc::from([]);
        };
        let mut cache = self.rows_cache.borrow_mut();
        let same_refs = cache.refs.as_ref().is_some_and(|r| Arc::ptr_eq(r, refs));
        if !same_refs {
            cache.refs = Some(refs.clone());
            cache.lowered = lowered_names(refs);
        }
        if !same_refs || cache.query != self.query {
            cache.rows = filtered(refs, &cache.lowered, &self.query).into();
            cache.query.clone_from(&self.query);
        }
        cache.rows.clone()
    }

    /// What Enter (or "Compare") chooses: the only ref the filter leaves, or
    /// one whose short name is the text, else the typed text.
    pub fn enter_choice(&self) -> Option<BaseChoice> {
        let query = self.query.trim();
        if query.is_empty() {
            return None;
        }
        if let RefList::Ready(refs) = &self.refs {
            let listed: Vec<&RefInfo> = self
                .rows()
                .iter()
                .filter_map(|r| match r {
                    PickerRow::Ref(i) => refs.get(*i),
                    PickerRow::Group(_) => None,
                })
                .collect();
            let exact: Vec<&&RefInfo> = listed.iter().filter(|r| r.name.short() == query).collect();
            let pick = match (exact.as_slice(), listed.as_slice()) {
                ([one], _) => Some(**one),
                ([], [only]) => Some(*only),
                _ => None,
            };
            if let Some(r) = pick {
                return Some(BaseChoice::Ref {
                    full_name: r.name.clone(),
                    mode: self.mode,
                });
            }
        }
        Some(BaseChoice::Typed {
            input: query.to_string(),
            mode: self.mode,
        })
    }
}

/// One row of the list: a group heading or the index of a ref.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerRow {
    Group(RefKind),
    Ref(usize),
}

/// The heading of a group.
pub fn group_label(kind: RefKind) -> &'static str {
    match kind {
        RefKind::Branch => "Branches",
        RefKind::Remote => "Remote branches",
        RefKind::Tag => "Tags",
    }
}

/// The refs whose short name contains `query` (case-insensitive), grouped
/// as branches, remote branches and tags, each group under its heading.
pub fn rows(refs: &[RefInfo], query: &str) -> Vec<PickerRow> {
    filtered(refs, &lowered_names(refs), query)
}

/// Each ref's short name, lowercased.
fn lowered_names(refs: &[RefInfo]) -> Vec<String> {
    refs.iter().map(|r| r.name.short().to_lowercase()).collect()
}

/// [`rows`] with `lowered` from [`lowered_names`], in one pass over the
/// refs.
fn filtered(refs: &[RefInfo], lowered: &[String], query: &str) -> Vec<PickerRow> {
    const KINDS: [RefKind; 3] = [RefKind::Branch, RefKind::Remote, RefKind::Tag];
    let q = query.trim().to_lowercase();
    let mut groups: [Vec<PickerRow>; 3] = Default::default();
    for (i, (r, name)) in refs.iter().zip(lowered).enumerate() {
        if name.contains(&q) {
            let g = match r.kind {
                RefKind::Branch => 0,
                RefKind::Remote => 1,
                RefKind::Tag => 2,
            };
            groups[g].push(PickerRow::Ref(i));
        }
    }
    let mut out = Vec::new();
    for (kind, group) in KINDS.into_iter().zip(groups) {
        if !group.is_empty() {
            out.push(PickerRow::Group(kind));
            out.extend(group);
        }
    }
    out
}

/// Why typed text can't be a base (KTD4), or `None` when it may be
/// resolved. Makes no git call.
pub fn typed_reason(input: &str) -> Option<String> {
    match TypedRef::parse(input.trim()) {
        Ok(_) => None,
        Err(GitReadError::InvalidRef(why)) => Some(format!("Not a ref or commit id: {why}")),
        Err(e) => Some(e.to_string()),
    }
}

/// Height of one list row.
const ROW_HEIGHT: f32 = 24.0;

/// Draws the picker while it is open.
pub fn show(ctx: &egui::Context, state: &AppState) -> Vec<UiAction> {
    let mut out = Vec::new();
    let Some(picker) = state.review_session().and_then(|r| r.picker()) else {
        return out;
    };
    let t = theme::tokens(
        state.prefs.color_theme,
        ctx.global_style().visuals.dark_mode,
    );
    egui::Window::new(TITLE)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_TOP, [0.0, 80.0])
        .default_width(460.0)
        .show(ctx, |ui| {
            ui.set_width(460.0);
            if let Some(m) = &picker.message {
                ui.label(RichText::new(m).color(t.warning));
            }
            let mut query = picker.query.clone();
            let field = ui.add(
                egui::TextEdit::singleline(&mut query)
                    .hint_text(FILTER_HINT)
                    .desired_width(f32::INFINITY),
            );
            if field.changed() {
                out.push(UiAction::SetReviewPickerQuery(query));
            }
            let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if picker.typed_error.is_some() || field.gained_focus() {
                // A refusal keeps focus in the field (KTD4).
                field.request_focus();
            }
            if let Some(e) = &picker.typed_error {
                ui.label(RichText::new(e).color(t.error));
            }
            ui.horizontal(|ui| {
                for (mode, text) in [(BaseMode::MergeBase, MERGE_BASE), (BaseMode::Tip, TIP)] {
                    if ui.radio(picker.mode == mode, text).clicked() && picker.mode != mode {
                        out.push(UiAction::SetReviewBaseMode(mode));
                    }
                }
            });
            ui.separator();
            match &picker.refs {
                RefList::Loading => {
                    ui.label(RichText::new(LOADING_REFS).color(t.muted));
                }
                RefList::Failed(e) => {
                    ui.label(RichText::new(e).color(t.error));
                }
                RefList::Ready(refs) => {
                    let rows = picker.rows();
                    if rows.is_empty() {
                        ui.label(RichText::new(NO_MATCH).color(t.muted));
                    }
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .auto_shrink([false, true])
                        .show_rows(ui, ROW_HEIGHT, rows.len(), |ui, range| {
                            for row in &rows[range] {
                                match row {
                                    PickerRow::Group(kind) => {
                                        ui.label(
                                            RichText::new(group_label(*kind))
                                                .strong()
                                                .color(t.muted),
                                        );
                                    }
                                    PickerRow::Ref(i) => {
                                        let r = &refs[*i];
                                        let text = format!(
                                            "{}  {}",
                                            display_value(r.name.short()),
                                            r.commit.short()
                                        );
                                        if ui.selectable_label(false, text).clicked() {
                                            out.push(UiAction::ChooseReviewBase(BaseChoice::Ref {
                                                full_name: r.name.clone(),
                                                mode: picker.mode,
                                            }));
                                        }
                                    }
                                }
                            }
                        });
                }
            }
            ui.separator();
            ui.horizontal(|ui| {
                let compare =
                    ui.add_enabled(!picker.query.trim().is_empty(), egui::Button::new(COMPARE));
                if (compare.clicked() || entered)
                    && let Some(choice) = picker.enter_choice()
                {
                    out.push(UiAction::ChooseReviewBase(choice));
                }
                if ui.button(CANCEL).clicked() {
                    out.push(UiAction::CloseReviewPicker);
                }
            });
        });
    out
}

#[cfg(test)]
mod tests {
    use sh_project::{FullRefName, Oid};

    use super::*;

    fn info(name: &str, kind: RefKind) -> RefInfo {
        RefInfo {
            name: FullRefName::parse(name).unwrap(),
            kind,
            commit: Oid::parse(&"a".repeat(40)).unwrap(),
        }
    }

    #[test]
    fn rows_are_grouped_and_filtered() {
        let refs = vec![
            info("refs/heads/main", RefKind::Branch),
            info("refs/heads/feature/x", RefKind::Branch),
            info("refs/remotes/origin/main", RefKind::Remote),
            info("refs/tags/v1", RefKind::Tag),
        ];
        assert_eq!(
            rows(&refs, "MAIN"),
            vec![
                PickerRow::Group(RefKind::Branch),
                PickerRow::Ref(0),
                PickerRow::Group(RefKind::Remote),
                PickerRow::Ref(2),
            ]
        );
        assert_eq!(rows(&refs, "").len(), 7);
        assert!(rows(&refs, "nothing").is_empty());
    }

    #[test]
    fn enter_prefers_an_exact_or_only_ref_then_typed_text() {
        let refs = vec![
            info("refs/heads/main", RefKind::Branch),
            info("refs/remotes/origin/main", RefKind::Remote),
        ];
        let mut p = Picker::new(BaseMode::Tip, None);
        p.refs = RefList::Ready(Arc::new(refs));
        p.query = "main".into();
        assert!(matches!(
            p.enter_choice(),
            Some(BaseChoice::Ref { full_name, mode: BaseMode::Tip }) if full_name.as_str() == "refs/heads/main"
        ));
        p.query = "abc123".into();
        assert!(matches!(p.enter_choice(), Some(BaseChoice::Typed { .. })));
        p.query = " ".into();
        assert!(p.enter_choice().is_none());
    }

    #[test]
    fn typed_text_is_checked_without_git() {
        assert!(typed_reason("master^{/add}").is_some());
        assert!(typed_reason("feature/audit").is_none());
        assert!(typed_reason("a1b2c3d").is_none());
    }
}
