//! Build progress window with Cancel. Not modal: the saved diagram stays
//! usable while a build runs.

use eframe::egui;
use sh_project::{BuildMode, BuildProgress};

use crate::app::actions::UiAction;
use crate::app::state::AppState;

/// Shown while a database runs under CPU emulation (SQL Server / Oracle on
/// Apple silicon).
pub const EMULATED_NOTE: &str =
    "Emulated — slow: this database runs under CPU emulation on this machine.";

/// One line describing a progress step.
pub fn describe(p: Option<&BuildProgress>) -> String {
    match p {
        None => "Starting…".into(),
        Some(BuildProgress::ImageCheck { image }) => format!("Checking image {image}"),
        Some(BuildProgress::Pulling {
            status,
            current,
            total,
            ..
        }) => match (current, total) {
            (Some(c), Some(t)) if *t > 0 => format!(
                "Downloading the database image… {}%",
                (c.saturating_mul(100) / t).clamp(0, 100)
            ),
            _ => format!(
                "Downloading the database image… {}",
                status.as_deref().unwrap_or("")
            ),
        },
        Some(BuildProgress::ContainerStarting) => "Starting a throwaway database…".into(),
        Some(BuildProgress::Ready) => "Database ready".into(),
        Some(BuildProgress::Applying { n, total, unit_id }) => {
            format!("Applying migration {n} of {total}: {unit_id}")
        }
        Some(BuildProgress::Introspecting) => "Reading the schema…".into(),
        Some(BuildProgress::Parsing { .. }) => "Parsing SQL…".into(),
        Some(BuildProgress::Done) => "Finishing…".into(),
    }
}

pub(super) fn show(ctx: &egui::Context, state: &AppState) -> Option<UiAction> {
    let ws = state.workspace.as_ref()?;
    let run = ws.build.running.as_ref()?;
    let mut out = None;
    let title = if run.mode == BuildMode::ParseOnly {
        "Parsing"
    } else {
        "Building the schema"
    };
    egui::Window::new(title)
        .id(egui::Id::unique("sh-build-progress"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(describe(run.progress.as_ref()));
            });
            if run.emulated {
                ui.label(super::weak(ui, EMULATED_NOTE));
            }
            if let Some(BuildProgress::Applying { n, total, .. }) = &run.progress {
                ui.add(egui::ProgressBar::new(*n as f32 / (*total).max(1) as f32));
            }
            if ui.button("Cancel build").clicked() {
                out = Some(UiAction::CancelBuild);
            }
        });
    out
}
