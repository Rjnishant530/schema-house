//! SchemaHouse desktop app.
//!
//! The binary in `main.rs` is a thin launcher; the app and canvas modules live
//! here so root-level integration tests can import them.

pub mod app;
pub mod canvas;
