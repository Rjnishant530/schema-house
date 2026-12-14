//! `schemahouse-cli`: keeps a SchemaHouse diagram current and exports it,
//! headless (R1-R4). Each subcommand returns one [`exit::Outcome`], printed
//! as plain redacted text and mapped to the exit codes of KTD12.

mod args;
mod build;
mod check;
mod exit;
mod export;
mod open;
mod output;
mod prefs;

use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use sh_pipeline::ExportOptions;
use sh_sources::default_registry;

use args::{Cli, Command};
use build::BuildArgs;
use exit::{Exit, Outcome};
use prefs::CliPrefs;

fn main() -> ExitCode {
    panic::set_hook(Box::new(|info| {
        let _ =
            output::write_redacted(&mut io::stderr(), &format!("error: internal error: {info}"));
    }));
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            let text = e.render().to_string();
            let _ = if e.use_stderr() {
                output::write_redacted(&mut io::stderr(), &text)
            } else {
                output::write_redacted(&mut io::stdout(), &text)
            };
            return ExitCode::from(u8::try_from(e.exit_code()).unwrap_or(Exit::InputError.code()));
        }
    };
    let Ok(outcome) = panic::catch_unwind(AssertUnwindSafe(|| run(cli.command))) else {
        return ExitCode::from(Exit::Internal.code());
    };
    if output::report(&mut io::stdout().lock(), &mut io::stderr().lock(), &outcome).is_err() {
        return ExitCode::from(Exit::Internal.code());
    }
    ExitCode::from(outcome.exit.code())
}

fn run(command: Command) -> Outcome {
    let registry = default_registry();
    match command {
        Command::Check { folder } => check::run(&folder, &registry),
        Command::Build {
            folder,
            dialect,
            allow_image,
            accept_mssql_eula,
            parse_only,
            allow_remote_docker,
            timeout,
        } => {
            let values = CliPrefs::values_from(
                std::env::vars_os()
                    .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
            );
            let prefs = CliPrefs::new(allow_image, values);
            build::run(
                BuildArgs {
                    folder,
                    dialect,
                    accept_mssql_eula,
                    parse_only,
                    allow_remote_docker,
                    timeout: Duration::from_secs(timeout),
                },
                &registry,
                prefs,
            )
        }
        Command::Export {
            folder,
            format,
            output,
            theme,
            scale,
            transparent,
        } => export::run(
            &folder,
            &registry,
            format.into(),
            &output,
            ExportOptions {
                theme: theme.into(),
                scale: scale.into(),
                transparent,
                // The viewer's footer names this package's version (R25).
                version: env!("CARGO_PKG_VERSION").into(),
                ..ExportOptions::default()
            },
        ),
    }
}
