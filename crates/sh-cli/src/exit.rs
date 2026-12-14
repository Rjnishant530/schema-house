//! One outcome type for every subcommand, mapped to the exit codes of KTD12.

/// The process exit code. `GateFailed` is generic ("the gate failed") so a
/// later subcommand (lint findings, a review gate) can reuse it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Success, in sync, or the export was written.
    Success = 0,
    /// The gate failed. For `check`: the diagram is stale.
    GateFailed = 1,
    /// A user or input error: bad flags, a missing, conflicted or
    /// unreadable SchemaHouse file, a refused gate.
    InputError = 2,
    /// The build failed, was cancelled or timed out.
    BuildFailed = 3,
    /// An unexpected internal error, or an output file could not be written.
    Internal = 4,
}

impl Exit {
    pub fn code(self) -> u8 {
        self as u8
    }

    /// Success and a failed gate are results and go to stdout; errors go to
    /// stderr.
    pub fn is_error(self) -> bool {
        !matches!(self, Exit::Success | Exit::GateFailed)
    }
}

/// What a subcommand did: one status line, then details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub exit: Exit,
    pub status: String,
    pub details: Vec<String>,
}

impl Outcome {
    pub fn new(exit: Exit, status: impl Into<String>) -> Self {
        Outcome {
            exit,
            status: status.into(),
            details: Vec::new(),
        }
    }

    pub fn success(status: impl Into<String>) -> Self {
        Self::new(Exit::Success, status)
    }

    pub fn gate_failed(status: impl Into<String>) -> Self {
        Self::new(Exit::GateFailed, status)
    }

    pub fn input_error(status: impl std::fmt::Display) -> Self {
        Self::new(Exit::InputError, format!("error: {status}"))
    }

    pub fn build_failed(status: impl std::fmt::Display) -> Self {
        Self::new(Exit::BuildFailed, format!("build failed: {status}"))
    }

    pub fn internal(status: impl std::fmt::Display) -> Self {
        Self::new(Exit::Internal, format!("error: {status}"))
    }

    pub fn detail(mut self, line: impl Into<String>) -> Self {
        self.details.push(line.into());
        self
    }

    pub fn details(mut self, lines: impl IntoIterator<Item = String>) -> Self {
        self.details.extend(lines);
        self
    }
}
