//! Undo/redo command stack over [`DocCommand`]s (KTD9).
//!
//! The undo stack holds inverses (exact `Restore`s), the redo stack holds
//! the forward restores captured while undoing, so undo followed by redo
//! reproduces the document byte for byte. [`History::fence`] clears both
//! stacks: reconcile (Apply of a diff preview), first builds and external
//! reloads are undo fences, because undoing past them would restore layout
//! for tables that no longer exist.
//!
//! Each step remembers the canvas it was made on ([`CanvasTag`]), so the
//! app can switch to that canvas before undoing or redoing it and no edit
//! changes off screen (focus-views KTD10).

use sh_model::DiagramDoc;

use super::commands::DocCommand;

/// Default number of undo steps kept.
pub const DEFAULT_HISTORY_LIMIT: usize = 200;

/// The canvas a history step was made on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CanvasTag {
    /// The whole diagram (every step applied through [`History::apply`]).
    #[default]
    Whole,
    /// The viewpoint with this id.
    Viewpoint(String),
}

#[derive(Debug, Clone)]
struct Entry {
    label: &'static str,
    canvas: CanvasTag,
    command: DocCommand,
}

/// The layout/annotation command stack.
#[derive(Debug, Clone)]
pub struct History {
    undo: Vec<Entry>,
    redo: Vec<Entry>,
    limit: usize,
}

impl Default for History {
    fn default() -> Self {
        History::with_limit(DEFAULT_HISTORY_LIMIT)
    }
}

impl History {
    pub fn with_limit(limit: usize) -> Self {
        History {
            undo: Vec::new(),
            redo: Vec::new(),
            limit: limit.max(1),
        }
    }

    /// Applies `cmd` to `doc` as one undoable step made on the whole
    /// diagram and clears the redo stack.
    pub fn apply(&mut self, cmd: DocCommand, doc: &mut DiagramDoc) {
        self.apply_on(cmd, doc, CanvasTag::Whole);
    }

    /// [`History::apply`] for a step made on `canvas`.
    pub fn apply_on(&mut self, cmd: DocCommand, doc: &mut DiagramDoc, canvas: CanvasTag) {
        let label = cmd.label();
        let inverse = cmd.apply(doc);
        self.undo.push(Entry {
            label,
            canvas,
            command: inverse,
        });
        if self.undo.len() > self.limit {
            let excess = self.undo.len() - self.limit;
            self.undo.drain(..excess);
        }
        self.redo.clear();
    }

    /// Undoes the last step. Returns false when there is nothing to undo.
    pub fn undo(&mut self, doc: &mut DiagramDoc) -> bool {
        let Some(entry) = self.undo.pop() else {
            return false;
        };
        let forward = entry.command.apply(doc);
        self.redo.push(Entry {
            label: entry.label,
            canvas: entry.canvas,
            command: forward,
        });
        true
    }

    /// Redoes the last undone step. Returns false when there is nothing to redo.
    pub fn redo(&mut self, doc: &mut DiagramDoc) -> bool {
        let Some(entry) = self.redo.pop() else {
            return false;
        };
        let inverse = entry.command.apply(doc);
        self.undo.push(Entry {
            label: entry.label,
            canvas: entry.canvas,
            command: inverse,
        });
        true
    }

    /// An undo fence: nothing before this point can be undone or redone.
    pub fn fence(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Label of the step [`History::undo`] would revert.
    pub fn undo_label(&self) -> Option<&'static str> {
        self.undo.last().map(|e| e.label)
    }

    /// Label of the step [`History::redo`] would reapply.
    pub fn redo_label(&self) -> Option<&'static str> {
        self.redo.last().map(|e| e.label)
    }

    /// Canvas of the step [`History::undo`] would revert.
    pub fn undo_canvas(&self) -> Option<&CanvasTag> {
        self.undo.last().map(|e| &e.canvas)
    }

    /// Canvas of the step [`History::redo`] would reapply.
    pub fn redo_canvas(&self) -> Option<&CanvasTag> {
        self.redo.last().map(|e| &e.canvas)
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use sh_model::{QualifiedName, TableLayout};

    use super::*;

    fn qn(n: &str) -> QualifiedName {
        QualifiedName::new("public", n)
    }

    fn doc() -> DiagramDoc {
        let mut d = DiagramDoc::new("dbmate", None);
        d.tables.insert(qn("a"), TableLayout::at(0, 0));
        d.tables.insert(qn("b"), TableLayout::at(300, 0));
        d
    }

    #[test]
    fn drag_color_undo_twice_redo() {
        let mut d = doc();
        let original = d.clone();
        let mut h = History::default();
        h.apply(
            DocCommand::MoveTables {
                moves: vec![(qn("a"), 40, 50)],
            },
            &mut d,
        );
        h.apply(
            DocCommand::SetColor {
                tables: vec![qn("a")],
                color: Some("#336699".into()),
            },
            &mut d,
        );
        let edited = d.clone();
        assert!(h.undo(&mut d));
        assert!(h.undo(&mut d));
        assert_eq!(d, original);
        assert!(!h.undo(&mut d));
        assert!(h.redo(&mut d));
        assert!(h.redo(&mut d));
        assert_eq!(d, edited);
        assert!(!h.redo(&mut d));
    }

    #[test]
    fn arrangement_is_one_step_and_fence_blocks_undo() {
        let mut d = doc();
        let original = d.clone();
        let mut h = History::default();
        let positions: BTreeMap<_, _> = [(qn("a"), (1, 2)), (qn("b"), (3, 4))].into();
        h.apply(
            DocCommand::ApplyArrangement {
                positions,
                areas: Vec::new(),
            },
            &mut d,
        );
        assert_eq!(h.undo_len(), 1);
        assert!(h.undo(&mut d));
        assert_eq!(d, original);
        h.redo(&mut d);
        h.fence();
        assert!(!h.can_undo());
        assert!(!h.can_redo());
        assert!(!h.undo(&mut d));
    }

    #[test]
    fn new_edit_clears_redo_and_limit_trims() {
        let mut d = doc();
        let mut h = History::with_limit(2);
        for i in 0..5 {
            h.apply(
                DocCommand::MoveTables {
                    moves: vec![(qn("a"), i, i)],
                },
                &mut d,
            );
        }
        assert_eq!(h.undo_len(), 2);
        h.undo(&mut d);
        assert!(h.can_redo());
        h.apply(
            DocCommand::SetCollapsed {
                tables: vec![qn("b")],
                collapsed: true,
            },
            &mut d,
        );
        assert!(!h.can_redo());
    }
}
