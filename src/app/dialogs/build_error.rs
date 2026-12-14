//! Classified build failure (R11): which step failed, the migration file and
//! the database's error. The saved diagram is never touched by a failure.

use eframe::egui;
use sh_project::{BuildError, BuildMode};

use super::{modal, parse_only_offered, weak};
use crate::app::actions::UiAction;

/// What the dialog shows (owned; `BuildError` is not `Clone`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildErrorView {
    pub title: String,
    /// The full, redacted message.
    pub message: String,
    /// The migration file the error is attributed to.
    pub file: Option<String>,
    /// The database's own error text (unit failures).
    pub db_message: Option<String>,
    pub offers_parse_only: bool,
    /// The fix is a license checkbox in Settings (SQL Server's EULA).
    pub offers_eula_settings: bool,
}

impl BuildErrorView {
    pub fn new(e: &BuildError, mode: BuildMode) -> Self {
        let title = match e.kind() {
            "unit_failed" => "A migration failed",
            "engine_unavailable" => "Docker is not available",
            "image_unavailable_offline" => "The database image is not available",
            "timeout" => "The build timed out",
            "introspection_failed" => "Reading the schema back failed",
            "extension_not_available" => "A database extension is not available",
            "disk_limit_exceeded" => "The throwaway database ran out of space",
            "adapter" => "The migrations can't be read",
            "unsupported_dialect" => "This database is not supported yet",
            "eula_not_accepted" => "The database license is not accepted",
            "database_cannot_start" => "The database could not start",
            "limits" => "The schema is too large",
            _ => "The build failed",
        }
        .to_string();
        let db_message = match e {
            BuildError::UnitFailed { db_message, .. } => Some(db_message.clone()),
            _ => None,
        };
        BuildErrorView {
            title,
            message: e.to_string(),
            file: e
                .file()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned()),
            db_message,
            offers_parse_only: parse_only_offered(e, mode),
            offers_eula_settings: matches!(e, BuildError::EulaNotAccepted { .. }),
        }
    }
}

pub(super) fn show(ctx: &egui::Context, v: &BuildErrorView) -> (Option<UiAction>, bool) {
    modal(ctx, "build-error", &v.title, 520.0, |ui| {
        if let Some(file) = &v.file {
            ui.label(format!("Migration file: {file}"));
        }
        if let Some(db) = &v.db_message {
            ui.label("Database error:");
            ui.code(db);
        } else {
            ui.label(&v.message);
        }
        ui.add_space(6.0);
        ui.label(weak(
            ui,
            "The diagram and the files on disk were not changed.",
        ));
        if v.offers_parse_only {
            ui.add_space(4.0);
            ui.label(weak(
                ui,
                "Without a database, SchemaHouse can still parse the SQL. The result is marked \"Not executed\".",
            ));
        }
        ui.add_space(10.0);
        let mut out = None;
        ui.horizontal(|ui| {
            if v.offers_eula_settings && ui.button("Open Settings").clicked() {
                out = Some(UiAction::OpenEulaSettings);
            }
            if v.offers_parse_only && ui.button("Show parse-only diagram").clicked() {
                out = Some(UiAction::BuildParseOnly);
            }
            if ui.button("Close").clicked() {
                out = Some(UiAction::CloseDialog);
            }
        });
        out
    })
}
