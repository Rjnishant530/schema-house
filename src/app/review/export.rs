//! Review copy and export (migration review U10; R20, R22, R23, KTD13,
//! KTD17).
//!
//! - "Copy Markdown" renders `sh_review::markdown` on a blocking job and
//!   puts the text on the clipboard; "Save Markdown…" writes the same text
//!   to a `.md` file as is (UTF-8, LF, no BOM). Both run on a clone of the
//!   review shown when they were asked for.
//! - "Export image…" is the app's export dialog in its review mode (see
//!   `export_dialog.rs`): SVG or PNG of `sh_review::review_svg` /
//!   `review_png`, scoped to the changed tables and their neighbours (the
//!   default) or the whole diagram, with the dialog's theme, scale,
//!   background and PNG size check. The "changed only" filter never
//!   changes the image (KTD17).
//! - All of them wait for [`ReviewSession::export_block_reason`]: the
//!   comparison shown, its staleness known and the base not moved, so the
//!   stale warning reaches every export (R8).

use std::path::PathBuf;

use super::{ReviewEvent, ReviewSession};
use crate::app::state::AppState;

/// The header's buttons.
pub const COPY_MARKDOWN: &str = "Copy Markdown";
pub const SAVE_MARKDOWN: &str = "Save Markdown…";
pub const EXPORT_IMAGE: &str = "Export image…";
/// The export dialog's review scopes (R23).
pub const SCOPE_CHANGED: &str = "Changed tables and neighbours";
pub const SCOPE_WHOLE: &str = "Whole diagram";
/// The Markdown file's suggested name.
pub const MARKDOWN_FILE: &str = "schema-review.md";

/// A finished copy or save of the Markdown ([`ReviewEvent::Output`]).
#[derive(Debug)]
pub enum Output {
    /// The text for the clipboard.
    Copied(String),
    /// The file written, or why not.
    Saved(Result<PathBuf, String>),
}

impl ReviewSession {
    /// A copy or save of the Markdown is running.
    pub fn output_busy(&self) -> bool {
        self.output_job.is_some()
    }
}

impl AppState {
    /// Why the review can't be copied or exported now, or `None` (also
    /// [`super::NOT_IN_REVIEW`] outside a review).
    pub fn review_output_reason(&self) -> Option<&'static str> {
        match self.review_session() {
            Some(r) => r.export_block_reason(),
            None => Some(super::NOT_IN_REVIEW),
        }
    }

    /// The shown review, when copy and export are allowed; otherwise the
    /// reason is shown as a toast.
    fn review_for_output(&mut self) -> Option<sh_review::Review> {
        if let Some(reason) = self.review_output_reason() {
            self.toast(reason);
            return None;
        }
        self.workspace.as_ref()?.shown_review().cloned()
    }

    /// "Copy Markdown" (R20).
    pub(crate) fn copy_review_markdown(&mut self) {
        let Some(review) = self.review_for_output() else {
            return;
        };
        self.spawn_output(move || Output::Copied(sh_review::markdown(&review)));
    }

    /// "Save Markdown…" (R20): the exact text "Copy Markdown" gives.
    pub(crate) fn save_review_markdown(&mut self) {
        let Some(review) = self.review_for_output() else {
            return;
        };
        let Some(path) =
            self.services
                .dialogs
                .save_file("Save review as Markdown", MARKDOWN_FILE, "md")
        else {
            return;
        };
        self.spawn_output(move || {
            let text = sh_review::markdown(&review);
            Output::Saved(crate::app::export_dialog::write_file(path, text))
        });
    }

    /// Runs `job` off the UI thread as the session's output job (a newer
    /// one replaces it).
    fn spawn_output(&mut self, job: impl FnOnce() -> Output + Send + 'static) {
        let id = self.next_job_id();
        let Some(ws) = self.workspace.as_mut() else {
            return;
        };
        let workspace = ws.id;
        let Some(r) = ws.review.as_deref_mut() else {
            return;
        };
        r.output_job = Some(id);
        self.spawn_review_job(workspace, id, move || ReviewEvent::Output(job()));
    }

    pub(super) fn on_review_output(&mut self, output: Output) {
        match output {
            Output::Copied(text) => self.copy_to_clipboard(text),
            Output::Saved(Ok(path)) => self.toast(format!("Saved {}", path.display())),
            Output::Saved(Err(e)) => self.toast(e),
        }
    }

    /// "Export…": the export dialog, in its review mode during a review
    /// once copy and export are allowed.
    pub(crate) fn open_export(&mut self) {
        if self.in_review() {
            if let Some(reason) = self.review_output_reason() {
                self.toast(reason);
                return;
            }
            self.export.open_review();
            return;
        }
        let subset = !self.surface_is_whole();
        self.export.open(subset);
    }
}
