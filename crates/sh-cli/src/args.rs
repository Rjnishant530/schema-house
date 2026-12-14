//! The command-line surface (KTD13).

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use sh_export::{PngScale, Theme};
use sh_model::Dialect;
use sh_pipeline::ExportFormat;
use sh_project::DEFAULT_BUILD_TIMEOUT;

/// The largest `build --timeout`: a week.
const MAX_TIMEOUT_SECS: u64 = 7 * 24 * 3600;

const AFTER_HELP: &str = "\
Exit codes: 0 success or in sync, 1 the gate failed (check: the diagram is
stale), 2 user or input error, 3 build failure, 4 internal or write error.

<folder> is the folder that holds schemahouse.toml, the one the SchemaHouse
app opens. The diagram itself is created and arranged in the app; the CLI
keeps it current and exports it.

A copy-paste GitHub Actions workflow that runs `build` and exports the
viewer on every push to the main branch is in docs/cli.md. The viewer holds
the full schema and its comments: do not host it publicly unless the
schema is meant to be public.";

#[derive(Debug, Parser)]
#[command(
    name = "schemahouse-cli",
    version,
    about = "Keep a SchemaHouse diagram current and export it, headless.",
    after_help = AFTER_HELP
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Report whether the committed diagram includes every migration.
    /// Needs no Docker and writes nothing.
    Check {
        /// The folder that holds schemahouse.toml.
        folder: PathBuf,
    },
    /// Bring the committed files up to date with the migrations, as the
    /// app's Run then Apply would. Runs the migrations in the same
    /// sandboxed throwaway database as the app (Docker for server
    /// dialects); writes nothing when the diagram is in sync or the build
    /// fails.
    Build {
        /// The folder that holds schemahouse.toml.
        folder: PathBuf,
        /// The dialect to build with when none is recorded or inferable
        /// (recorded in schemahouse.toml). Must match a recorded one.
        #[arg(long, value_parser = parse_dialect)]
        dialect: Option<Dialect>,
        /// Run the repo's image override only when it is exactly this
        /// image reference.
        #[arg(long, value_name = "IMAGE")]
        allow_image: Option<String>,
        /// Accept the SQL Server EULA (needed to build SQL Server
        /// migrations).
        #[arg(long)]
        accept_mssql_eula: bool,
        /// Parse the migrations without running them. Never replaces a
        /// snapshot built by really running them.
        #[arg(long)]
        parse_only: bool,
        /// Allow a remote Docker endpoint.
        #[arg(long)]
        allow_remote_docker: bool,
        /// The whole build's time limit in seconds (at most a week).
        #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_BUILD_TIMEOUT.as_secs(),
              value_parser = clap::value_parser!(u64).range(1..=MAX_TIMEOUT_SECS))]
        timeout: u64,
    },
    /// Export the committed diagram. Reads only the committed files and
    /// the migrations; never changes a SchemaHouse file.
    Export {
        /// The folder that holds schemahouse.toml.
        folder: PathBuf,
        #[arg(long, value_enum)]
        format: FormatArg,
        /// Where to write the export.
        #[arg(long)]
        output: PathBuf,
        /// SVG and PNG colours.
        #[arg(long, value_enum, default_value_t = ThemeArg::Light)]
        theme: ThemeArg,
        /// PNG scale.
        #[arg(long, value_enum, default_value_t = ScaleArg::X1)]
        scale: ScaleArg,
        /// PNG without a background.
        #[arg(long)]
        transparent: bool,
    },
}

fn parse_dialect(s: &str) -> Result<Dialect, String> {
    s.parse().map_err(|_| {
        let ids: Vec<_> = Dialect::ALL.iter().map(|d| d.id()).collect();
        format!("expected one of {}", ids.join(", "))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FormatArg {
    Html,
    Svg,
    Png,
    Dbml,
    Sql,
}

impl From<FormatArg> for ExportFormat {
    fn from(f: FormatArg) -> Self {
        match f {
            FormatArg::Html => ExportFormat::Html,
            FormatArg::Svg => ExportFormat::Svg,
            FormatArg::Png => ExportFormat::Png,
            FormatArg::Dbml => ExportFormat::Dbml,
            FormatArg::Sql => ExportFormat::Sql,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ThemeArg {
    Light,
    Dark,
}

impl From<ThemeArg> for Theme {
    fn from(t: ThemeArg) -> Self {
        match t {
            ThemeArg::Light => Theme::Light,
            ThemeArg::Dark => Theme::Dark,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ScaleArg {
    #[value(name = "1")]
    X1,
    #[value(name = "2")]
    X2,
    #[value(name = "4")]
    X4,
}

impl From<ScaleArg> for PngScale {
    fn from(s: ScaleArg) -> Self {
        match s {
            ScaleArg::X1 => PngScale::X1,
            ScaleArg::X2 => PngScale::X2,
            ScaleArg::X4 => PngScale::X4,
        }
    }
}
