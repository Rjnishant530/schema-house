// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Thin launcher: logging, tokio runtime, single-instance guard, startup
//! reaper, then eframe (wgpu with a glow fallback, KTD1).

use std::sync::Arc;

use eframe::egui;
use schemahouse::app::prefs::RendererPref;
use schemahouse::app::services::{
    RealAi, SHUTDOWN_BUDGET, SHUTDOWN_DRAIN, SessionBuildRunner, stop_session,
};
use schemahouse::app::{
    APP_TITLE, LaunchSettings, MIN_WINDOW_SIZE, SchemaHouseApp, Services, instance, logging,
};

const ICON_PNG: &[u8] = include_bytes!("../assets/icons/256x256.png");

fn native_options(renderer: eframe::Renderer) -> eframe::NativeOptions {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP_TITLE)
        .with_app_id(APP_TITLE)
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size(MIN_WINDOW_SIZE);
    match eframe::icon_data::from_png_bytes(ICON_PNG) {
        Ok(icon) => viewport = viewport.with_icon(icon),
        Err(e) => tracing::warn!(error = %e, "window icon could not be decoded"),
    }
    eframe::NativeOptions {
        viewport,
        renderer,
        ..Default::default()
    }
}

fn main() -> eframe::Result {
    let data_dir = instance::data_dir();
    let _log_guard = data_dir
        .as_ref()
        .and_then(|d| logging::init(&d.join("logs")));
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "SchemaHouse starting");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("schemahouse-worker")
        .build()
        .expect("failed to start the tokio runtime");
    let session_id = uuid::Uuid::new_v4();
    let launch = data_dir
        .as_deref()
        .map(LaunchSettings::read)
        .unwrap_or_default();

    // Only the primary instance reaps other sessions' containers.
    let _lock = match data_dir.as_deref().map(instance::acquire) {
        Some(Ok(Some(lock))) => {
            instance::spawn_reaper(runtime.handle(), session_id, launch.docker_allow_remote);
            Some(lock)
        }
        Some(Ok(None)) => {
            tracing::info!("another instance is running; skipping the startup reaper");
            None
        }
        Some(Err(e)) => {
            tracing::warn!(error = %e, "instance lock unavailable; skipping the startup reaper");
            None
        }
        None => None,
    };

    let first = match launch.renderer {
        RendererPref::Wgpu => eframe::Renderer::Wgpu,
        RendererPref::Glow => eframe::Renderer::Glow,
    };
    let handle = runtime.handle().clone();
    // Kept here so quitting can stop what they still run (R10).
    let builds = Arc::new(SessionBuildRunner::new(session_id));
    let ai = Arc::new(RealAi::default());
    let run = |renderer: eframe::Renderer| {
        let (handle, builds, ai) = (handle.clone(), builds.clone(), ai.clone());
        eframe::run_native(
            APP_TITLE,
            native_options(renderer),
            Box::new(move |cc| {
                Ok(Box::new(SchemaHouseApp::new(
                    cc,
                    Services::production_with(handle, builds, ai),
                )))
            }),
        )
    };
    let result = match run(first) {
        Err(e) if first == eframe::Renderer::Wgpu => {
            tracing::warn!(error = %e, "wgpu failed to start; falling back to OpenGL (glow)");
            run(eframe::Renderer::Glow)
        }
        other => other,
    };
    if let Err(e) = &result {
        tracing::error!(error = %e, "SchemaHouse exited with an error");
    }
    // The window is gone: cancel AI calls and builds and remove this
    // session's containers while the runtime can still run the removals.
    // The timeout's timer must be created inside the runtime, so build it
    // in the async block rather than as an argument to `block_on`.
    match runtime.block_on(async {
        tokio::time::timeout(SHUTDOWN_BUDGET, stop_session(&builds, &ai, SHUTDOWN_DRAIN)).await
    }) {
        Ok(report) => tracing::info!(?report, "session stopped"),
        Err(_) => tracing::warn!("stopping the session timed out; the next start reaps leftovers"),
    }
    runtime.shutdown_timeout(std::time::Duration::from_secs(5));
    result
}
