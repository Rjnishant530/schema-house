//! Keyboard shortcuts. `Modifiers::COMMAND` is Cmd on macOS and Ctrl
//! elsewhere. The shortcuts themselves are defined in the command registry
//! ([`super::command_registry`]); this module consumes them each frame,
//! before any widget runs, so a focused text field never sees them.

use eframe::egui::{self, KeyboardShortcut};

use super::actions::UiAction;
use super::command_registry::{self, CommandId, PALETTE, shortcut_table};
use super::state::AppState;

/// Consumes the shortcuts pressed this frame and returns their commands, in
/// press order per shortcut (most specific shortcut first).
pub fn collect_commands(ctx: &egui::Context) -> Vec<CommandId> {
    let mut out = Vec::new();
    ctx.input_mut(|i| {
        for (sc, id) in shortcut_table() {
            if i.consume_shortcut(sc) {
                out.push(*id);
                if *sc == PALETTE {
                    // Some platforms also send the letter as text; the
                    // focused field must not receive it.
                    i.events.retain(
                        |e| !matches!(e, egui::Event::Text(t) if t.eq_ignore_ascii_case("k")),
                    );
                }
            }
        }
    });
    out
}

/// Consumes the shortcuts pressed this frame and returns their actions.
/// Shortcuts dispatch whatever the command's availability says: the state
/// machine ignores commands that can't run (Undo with nothing to undo, …).
pub fn collect(ctx: &egui::Context, state: &AppState) -> Vec<UiAction> {
    collect_commands(ctx)
        .into_iter()
        .filter_map(|id| command_registry::command(id).action(state))
        .collect()
}

/// Human-readable shortcut text for menus and tooltips.
pub fn label(ctx: &egui::Context, sc: &KeyboardShortcut) -> String {
    ctx.format_shortcut(sc)
}
