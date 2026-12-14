//! Redacted `tracing` logs in the per-user log directory, outside any repo
//! (KTD17). Every formatted line goes through `sh_engine::redact` before it
//! reaches the file (URL passwords, `KEY=secret`, tokens, ...).

use std::io::{self, Write};
use std::path::Path;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;

/// Log files kept (one per day).
pub const MAX_LOG_FILES: usize = 7;

/// Environment variable overriding the log filter (`info` by default).
pub const LOG_ENV: &str = "SCHEMAHOUSE_LOG";

/// Wraps a writer and redacts every buffer written to it. The fmt layer
/// writes one whole event per `write` call.
pub struct RedactingWriter<W> {
    inner: W,
}

impl<W> RedactingWriter<W> {
    pub fn new(inner: W) -> Self {
        RedactingWriter { inner }
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        self.inner.write_all(sh_engine::redact(&text).as_bytes())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Installs the global subscriber writing to `dir/schemahouse.<date>.log`.
/// Keep the returned guard alive until exit (it flushes on drop). Returns
/// `None` (logging off) when the directory can't be used.
pub fn init(dir: &Path) -> Option<WorkerGuard> {
    std::fs::create_dir_all(dir).ok()?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("schemahouse")
        .filename_suffix("log")
        .max_log_files(MAX_LOG_FILES)
        .build(dir)
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(RedactingWriter::new(appender));
    let filter = EnvFilter::try_from_env(LOG_ENV).unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_env_filter(filter)
        .try_init()
        .ok()?;
    Some(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_redacts_credentials() {
        let mut out = Vec::new();
        {
            let mut w = RedactingWriter::new(&mut out);
            w.write_all(b"connecting to postgres://u:secret@h/db\n")
                .unwrap();
        }
        let s = String::from_utf8(out).unwrap();
        assert!(!s.contains("secret"), "{s}");
        assert!(s.contains("postgres://"));
    }
}
