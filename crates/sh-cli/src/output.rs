//! The plain-text reporter (KTD12, R4): no colour, one status line then
//! details, results on stdout and errors on stderr, and every line passed
//! through `sh_model::redact` so no secret is printed. Values from the
//! repository go through [`value`]; every line is also escaped and kept
//! from reading as a CI workflow command, so a hostile name cannot forge
//! output (CWE-150).

use std::borrow::Cow;
use std::io::{self, Write};

use crate::exit::Outcome;

/// A repository-derived value (file name, unit id, path) for one line of
/// output: control and format characters, newlines included, shown as
/// visible `\u{XXXX}` (the KTD12 escaper).
pub fn value(v: &str) -> Cow<'_, str> {
    sh_review::escape_value(v)
}

/// Writes `text` line by line, each redacted, with control and format
/// characters made visible and a leading `::` (a GitHub Actions workflow
/// command) written as `\u{3A}:`.
pub fn write_redacted(out: &mut impl Write, text: &str) -> io::Result<()> {
    for line in text.lines() {
        let redacted = sh_model::redact(line);
        let line = sh_review::escape_controls(&redacted);
        let body = line.trim_start();
        match body.strip_prefix(':').filter(|rest| rest.starts_with(':')) {
            Some(rest) => {
                let indent = &line[..line.len() - body.len()];
                writeln!(out, "{indent}\\u{{3A}}{rest}")?;
            }
            None => writeln!(out, "{line}")?,
        }
    }
    Ok(())
}

/// Prints an outcome: the status line, then each detail indented.
pub fn report(
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    outcome: &Outcome,
) -> io::Result<()> {
    let mut text = outcome.status.clone();
    for d in &outcome.details {
        text.push_str("\n  ");
        text.push_str(d);
    }
    if outcome.exit.is_error() {
        write_redacted(stderr, &text)?;
        stderr.flush()
    } else {
        write_redacted(stdout, &text)?;
        stdout.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::Exit;

    fn render(outcome: &Outcome) -> (String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        report(&mut out, &mut err, outcome).unwrap();
        (
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn results_go_to_stdout_and_errors_to_stderr() {
        let (out, err) = render(&Outcome::gate_failed("stale: x").detail("a.sql"));
        assert_eq!(out, "stale: x\n  a.sql\n");
        assert!(err.is_empty());
        let (out, err) = render(&Outcome::input_error("bad"));
        assert!(out.is_empty());
        assert_eq!(err, "error: bad\n");
    }

    #[test]
    fn every_line_is_redacted() {
        let o = Outcome::new(Exit::BuildFailed, "postgres://u:secret@h/db")
            .detail("DATABASE_URL=postgres://u:secret@h/db")
            .detail("multi\npassword=secret");
        let (_, err) = render(&o);
        assert!(!err.contains("secret"), "{err}");
        assert_eq!(err.lines().count(), 4, "{err}");
    }

    /// No line of `text` is a GitHub Actions workflow command or carries
    /// a terminal escape.
    fn assert_inert(text: &str) {
        assert!(!text.contains('\x1b'), "{text:?}");
        assert!(
            text.lines().all(|l| !l.trim_start().starts_with("::")),
            "{text:?}"
        );
    }

    #[test]
    fn a_hostile_file_name_stays_one_inert_line() {
        let name = "V2__x\n::error::x\x1b[2J.sql";
        let o = Outcome::gate_failed("stale: 1 new migration is not in the diagram")
            .detail(value(name).into_owned());
        let (out, _) = render(&o);
        assert_inert(&out);
        assert_eq!(out.lines().count(), 2, "{out:?}");
        assert!(
            out.contains("V2__x\\u{A}::error::x\\u{1B}[2J.sql"),
            "{out:?}"
        );
    }

    #[test]
    fn control_characters_in_any_line_are_made_visible() {
        let o = Outcome::build_failed("migration V2 failed: \x1b[2Jboom\r::warning::y")
            .detail("db said\n::error::x\n  ::add-mask::z\u{202E}");
        let (_, err) = render(&o);
        assert_inert(&err);
        assert!(!err.contains('\r') && !err.contains('\u{202E}'), "{err:?}");
        assert_eq!(
            err.lines().count(),
            4,
            "the message's own lines stay: {err:?}"
        );
    }

    #[test]
    fn ordinary_values_are_unchanged() {
        assert_eq!(
            value("20240301080500_create_audit_log.sql"),
            "20240301080500_create_audit_log.sql"
        );
        let (out, _) = render(&Outcome::success("built").detail(r"C:\Users\me\db\users.sql"));
        assert_eq!(out, "built\n  C:\\Users\\me\\db\\users.sql\n");
    }

    #[test]
    fn exit_codes_follow_ktd12() {
        let codes: Vec<u8> = [
            Exit::Success,
            Exit::GateFailed,
            Exit::InputError,
            Exit::BuildFailed,
            Exit::Internal,
        ]
        .map(Exit::code)
        .to_vec();
        assert_eq!(codes, [0, 1, 2, 3, 4]);
    }
}
