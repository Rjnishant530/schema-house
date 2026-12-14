//! Trust prompts (R10, KTD17, AE8): "Run migrations from this folder?" and,
//! separately, "Trust this image?" for a repo image override.

use eframe::egui;

use super::{modal, weak};
use crate::app::actions::UiAction;

pub(super) fn folder(ctx: &egui::Context, folder: &str) -> (Option<UiAction>, bool) {
    modal(
        ctx,
        "trust",
        "Run migrations from this folder?",
        460.0,
        |ui| {
            ui.label(weak(ui, folder));
            ui.add_space(6.0);
            ui.label(
                "SchemaHouse runs these migrations in a throwaway database with no network \
             access and no access to your files. Only run migrations from projects you trust.",
            );
            ui.add_space(10.0);
            let mut out = None;
            ui.horizontal(|ui| {
                if ui.button("Run migrations").clicked() {
                    out = Some(UiAction::TrustFolder);
                }
                if ui.button("Don't run").clicked() {
                    out = Some(UiAction::DeclineTrust);
                }
            });
            out
        },
    )
}

pub(super) fn image(ctx: &egui::Context, image: &str) -> (Option<UiAction>, bool) {
    modal(
        ctx,
        "image-trust",
        "Trust this database image?",
        480.0,
        |ui| {
            ui.label(
                "This project's schemahouse.toml asks for a database image other than \
             SchemaHouse's default:",
            );
            ui.add_space(4.0);
            ui.code(image);
            ui.add_space(6.0);
            ui.label(
                "The image runs sandboxed without network access, but its contents come from \
             whoever published it. Trust it for this repository?",
            );
            ui.add_space(10.0);
            let mut out = None;
            ui.horizontal(|ui| {
                if ui.button("Trust image").clicked() {
                    out = Some(UiAction::TrustImage);
                }
                if ui.button("Don't trust").clicked() {
                    out = Some(UiAction::DeclineImageTrust);
                }
            });
            out
        },
    )
}
