//! `GO` batch splitting for SQL Server scripts, following `sqlcmd`'s rules
//! (<https://learn.microsoft.com/en-us/sql/t-sql/language-elements/sql-server-utilities-statements-go>):
//!
//! - `GO` is a client-side batch separator, not T-SQL. It must stand on its
//!   own line (leading whitespace allowed), may carry a repeat count
//!   (`GO 5`) and may be followed by a `--` comment; nothing else may share
//!   the line.
//! - A `GO` inside a block comment or a multi-line string literal does not
//!   separate batches.
//!
//! The driver keeps `sqlcmd` as the executor (one session per unit, so `SET`
//! options and temp tables carry across batches as they would in production)
//! and only uses the split to label batches: before each batch it inserts a
//! separate `PRINT` batch with a marker, so the last marker on stdout names
//! the batch that failed.

/// One batch of a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    /// The batch text exactly as written, without its `GO` line.
    pub text: String,
    /// 1-based line of the script where the batch starts.
    pub start_line: usize,
    /// The terminating `GO` line as written (`None` for a batch ended by EOF).
    pub go_line: Option<String>,
}

impl Batch {
    /// Whether the batch holds anything besides whitespace and comments.
    pub fn is_blank(&self) -> bool {
        !has_code(&self.text)
    }
}

/// Prefix of the marker printed before each batch.
pub const BATCH_MARKER: &str = "<<schemahouse batch ";

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Code,
    Block(u32),
    Str,
    QuotedIdent,
}

/// Is `line` (outside any comment or string) a `GO` separator line?
fn is_go_line(line: &str) -> bool {
    let t = line.trim();
    let Some(rest) = t.get(..2) else {
        return false;
    };
    if !rest.eq_ignore_ascii_case("go") {
        return false;
    }
    let after = t[2..].trim_start();
    if after.is_empty() || after.starts_with("--") {
        return t.len() == 2 || t[2..].starts_with(char::is_whitespace);
    }
    if !t[2..].starts_with(char::is_whitespace) {
        return false;
    }
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return false;
    }
    let tail = after[digits.len()..].trim_start();
    tail.is_empty() || tail.starts_with("--")
}

/// Advance the lexer state over one line (without its newline).
fn scan_line(line: &str, mut st: State) -> State {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match st {
            State::Code => match b[i] {
                b'-' if b.get(i + 1) == Some(&b'-') => return State::Code,
                b'/' if b.get(i + 1) == Some(&b'*') => {
                    st = State::Block(1);
                    i += 1;
                }
                b'\'' => st = State::Str,
                b'[' => st = State::QuotedIdent,
                _ => {}
            },
            State::Block(depth) => {
                if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    st = if depth == 1 {
                        State::Code
                    } else {
                        State::Block(depth - 1)
                    };
                    i += 1;
                } else if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    st = State::Block(depth + 1);
                    i += 1;
                }
            }
            State::Str => {
                if b[i] == b'\'' {
                    if b.get(i + 1) == Some(&b'\'') {
                        i += 1;
                    } else {
                        st = State::Code;
                    }
                }
            }
            State::QuotedIdent => {
                if b[i] == b']' {
                    if b.get(i + 1) == Some(&b']') {
                        i += 1;
                    } else {
                        st = State::Code;
                    }
                }
            }
        }
        i += 1;
    }
    st
}

/// Split a script into `GO`-separated batches. A trailing batch without a
/// `GO` is kept (sqlcmd runs it at end of input).
pub fn split_batches(script: &str) -> Vec<Batch> {
    let script = sh_model::strip_bom(script);
    let mut batches = Vec::new();
    let mut current = String::new();
    let mut start_line = 1;
    let mut st = State::Code;
    for (idx, raw) in script.split_inclusive('\n').enumerate() {
        let line = raw.trim_end_matches(['\n', '\r']);
        if st == State::Code && is_go_line(line) {
            batches.push(Batch {
                text: std::mem::take(&mut current),
                start_line,
                go_line: Some(line.to_string()),
            });
            start_line = idx + 2;
            continue;
        }
        st = scan_line(line, st);
        current.push_str(raw);
    }
    if !current.is_empty() {
        batches.push(Batch {
            text: current,
            start_line,
            go_line: None,
        });
    }
    batches
}

/// Whether `text` holds a character outside comments and whitespace.
fn has_code(text: &str) -> bool {
    let b = text.as_bytes();
    let mut i = 0;
    let mut depth = 0u32;
    while i < b.len() {
        if depth > 0 {
            if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                depth -= 1;
                i += 1;
            } else if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                depth += 1;
                i += 1;
            }
        } else if b[i] == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            depth = 1;
            i += 1;
        } else if !b[i].is_ascii_whitespace() {
            return true;
        }
        i += 1;
    }
    false
}

/// The script actually given to `sqlcmd`: every batch is preceded by its own
/// `PRINT` batch carrying [`BATCH_MARKER`]`<n>>>` (1-based). Batch text and
/// `GO` lines (including repeat counts) are kept verbatim, so line numbers
/// in SQL Server's messages stay relative to the original batch.
pub fn instrument(batches: &[Batch]) -> String {
    let mut out = String::new();
    for (i, b) in batches.iter().enumerate() {
        out.push_str(&format!("PRINT N'{BATCH_MARKER}{}>>'\nGO\n", i + 1));
        out.push_str(&b.text);
        if !b.text.is_empty() && !b.text.ends_with('\n') {
            out.push('\n');
        }
        match &b.go_line {
            Some(go) => {
                out.push_str(go);
                out.push('\n');
            }
            None => out.push_str("GO\n"),
        }
    }
    out
}

/// The last batch marker printed on stdout (1-based batch number).
pub fn last_marker(stdout: &str) -> Option<usize> {
    stdout
        .lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix(BATCH_MARKER)?;
            rest.strip_suffix(">>")?.parse().ok()
        })
        .next_back()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_go_lines_only() {
        let s = "CREATE TABLE a (id int);\nGO\n  go 2 -- twice\nSELECT 'GO';\n/* \nGO\n*/\nSELECT 1\nGOTO x\nGO --done\nSELECT 2";
        let b = split_batches(s);
        assert_eq!(b.len(), 4, "{b:#?}");
        assert_eq!(b[0].text, "CREATE TABLE a (id int);\n");
        assert_eq!(b[0].start_line, 1);
        assert_eq!(b[0].go_line.as_deref(), Some("GO"));
        assert_eq!(b[1].text, "");
        assert_eq!(b[1].go_line.as_deref(), Some("  go 2 -- twice"));
        assert!(b[2].text.contains("/* \nGO\n*/"));
        assert!(b[2].text.contains("GOTO x"));
        assert_eq!(b[2].start_line, 4);
        assert_eq!(b[3].text, "SELECT 2");
        assert_eq!(b[3].go_line, None);
        assert_eq!(b[3].start_line, 11);
    }

    #[test]
    fn go_inside_a_multiline_string_is_text() {
        let b = split_batches("INSERT t VALUES ('a\nGO\nb');\nGO\n");
        assert_eq!(b.len(), 1);
        assert!(b[0].text.contains("'a\nGO\nb'"));
    }

    #[test]
    fn go_like_lines_that_are_not_separators() {
        for l in ["GOX", "GO;", "GO 2 x", "go2", "SELECT 1 GO"] {
            assert!(!is_go_line(l), "{l}");
        }
        for l in ["GO", "go", " Go ", "GO 10", "GO\t-- c", "GO--c"] {
            assert!(is_go_line(l) || l == "GO--c", "{l}");
        }
        assert!(!is_go_line("GO--c"), "sqlcmd needs whitespace after GO");
    }

    #[test]
    fn crlf_and_bom_are_handled() {
        let b = split_batches("\u{feff}SELECT 1\r\nGO\r\nSELECT 2\r\n");
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].text, "SELECT 1\r\n");
        assert_eq!(b[1].start_line, 3);
    }

    #[test]
    fn blank_batches() {
        let b = split_batches("-- only a comment\n/* and\nthis */\nGO\nSELECT 1\n");
        assert!(b[0].is_blank());
        assert!(!b[1].is_blank());
        assert!(!split_batches("SELECT '--'")[0].is_blank());
    }

    #[test]
    fn instrumented_script_marks_each_batch() {
        let b = split_batches("SELECT 1\nGO 3\nSELECT 2");
        let s = instrument(&b);
        assert_eq!(
            s,
            "PRINT N'<<schemahouse batch 1>>'\nGO\nSELECT 1\nGO 3\n\
             PRINT N'<<schemahouse batch 2>>'\nGO\nSELECT 2\nGO\n"
        );
        assert_eq!(
            last_marker("<<schemahouse batch 1>>\n(1 row)\n<<schemahouse batch 2>>\n"),
            Some(2)
        );
        assert_eq!(last_marker("nothing"), None);
    }
}
