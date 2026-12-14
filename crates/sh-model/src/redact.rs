//! Credential redaction for any text that can reach the UI or a log.
//!
//! A password inside a Docker error, a database message, a CLI's stderr or
//! an environment dump never surfaces verbatim (R10, Definition of Done).

/// Words that, used as a key (`key=value`, `key: value`), mark the value as secret.
const SECRET_KEYWORDS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "apikey",
    "api_key",
    "api-key",
    "access_key",
    "private_key",
    "credential",
];

const MASK: &str = "***";

/// Replace anything that looks like a credential with `***`.
///
/// Covers URL user-info passwords (`scheme://user:pw@host`), `key=value` /
/// `key: value` pairs whose key contains a secret-ish word (for example
/// `POSTGRES_PASSWORD=x`, `"token": "x"`), and SQL `IDENTIFIED BY x` /
/// `PASSWORD 'x'` clauses. It deliberately over-redacts rather than leaks.
pub fn redact(input: &str) -> String {
    let s = redact_url_userinfo(input);
    let s = redact_key_values(&s);
    redact_sql_passwords(&s)
}

fn redact_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("://") {
        let (head, tail) = rest.split_at(pos + 3);
        out.push_str(head);
        let auth_end = tail
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | '<' | '>' | '`')
            })
            .unwrap_or(tail.len());
        let authority = &tail[..auth_end];
        match authority.rfind('@') {
            Some(at) => {
                let userinfo = &authority[..at];
                match userinfo.find(':') {
                    Some(colon) => {
                        out.push_str(&userinfo[..=colon]);
                        out.push_str(MASK);
                    }
                    None => out.push_str(userinfo),
                }
                out.push_str(&authority[at..]);
            }
            None => out.push_str(authority),
        }
        rest = &tail[auth_end..];
    }
    out.push_str(rest);
    out
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn redact_key_values(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let c = input[i..].chars().next().expect("in bounds");
        if !is_key_char(c) {
            out.push(c);
            i += c.len_utf8();
            continue;
        }
        // Read an identifier-like token.
        let start = i;
        while i < input.len() && is_key_char(bytes[i] as char) && bytes[i].is_ascii() {
            i += 1;
        }
        let token = &input[start..i];
        out.push_str(token);
        let lower = token.to_ascii_lowercase();
        if !SECRET_KEYWORDS.iter().any(|k| lower.contains(k)) {
            continue;
        }
        // Optional closing quote of a JSON key, spaces, then `=` or `:`.
        let mut j = i;
        if j < input.len() && matches!(bytes[j], b'"' | b'\'') {
            j += 1;
        }
        while j < input.len() && matches!(bytes[j], b' ' | b'\t') {
            j += 1;
        }
        if j >= input.len() || !matches!(bytes[j], b'=' | b':') {
            continue;
        }
        j += 1;
        while j < input.len() && matches!(bytes[j], b' ' | b'\t') {
            j += 1;
        }
        if j >= input.len() {
            continue;
        }
        // Value: quoted or bare.
        let (value_start, value_end, after) = if matches!(bytes[j], b'"' | b'\'') {
            let q = bytes[j];
            match input[j + 1..].find(q as char) {
                Some(rel) => (j + 1, j + 1 + rel, j + 1 + rel),
                None => (j + 1, input.len(), input.len()),
            }
        } else {
            let end = input[j..]
                .find(|c: char| c.is_whitespace() || matches!(c, ';' | ',' | '&' | ')' | '}' | ']'))
                .map_or(input.len(), |rel| j + rel);
            (j, end, end)
        };
        if value_end == value_start {
            continue;
        }
        out.push_str(&input[i..value_start]);
        out.push_str(MASK);
        i = after;
    }
    out
}

fn redact_sql_passwords(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        // `identified [with <plugin>] by <value>`
        let value_start = if lower[i..].starts_with("identified")
            && is_word_boundary(bytes, i, "identified".len())
        {
            find_after_by(&lower, i + "identified".len())
        } else if lower[i..].starts_with("password") && is_word_boundary(bytes, i, "password".len())
        {
            // `PASSWORD 'x'` (no `=`/`:` — those are handled as key/values).
            let mut j = i + "password".len();
            while j < input.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            (j > i + "password".len() && j < input.len() && matches!(bytes[j], b'\'' | b'"'))
                .then_some(j)
        } else {
            None
        };
        match value_start {
            Some(vs) => {
                let end = value_end(input, vs);
                out.push_str(&input[i..vs]);
                out.push_str(MASK);
                i = end;
            }
            None => {
                let c = input[i..].chars().next().expect("in bounds");
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    out
}

fn is_word_boundary(bytes: &[u8], start: usize, len: usize) -> bool {
    let before_ok = start == 0 || !(bytes[start - 1] as char).is_ascii_alphanumeric();
    let end = start + len;
    let after_ok = end >= bytes.len() || !(bytes[end] as char).is_ascii_alphanumeric();
    before_ok && after_ok
}

/// After `identified`, accept `by` or `with <word> by` and return the value start.
fn find_after_by(lower: &str, mut j: usize) -> Option<usize> {
    let bytes = lower.as_bytes();
    let skip_ws = |mut k: usize| {
        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
            k += 1;
        }
        k
    };
    j = skip_ws(j);
    if lower[j..].starts_with("with") && is_word_boundary(bytes, j, 4) {
        j = skip_ws(j + 4);
        while j < bytes.len() && !bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        j = skip_ws(j);
    }
    if lower[j..].starts_with("by") && is_word_boundary(bytes, j, 2) {
        let v = skip_ws(j + 2);
        (v < bytes.len()).then_some(v)
    } else {
        None
    }
}

fn value_end(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    if matches!(bytes[start], b'\'' | b'"') {
        let q = bytes[start] as char;
        match input[start + 1..].find(q) {
            Some(rel) => start + 1 + rel + 1,
            None => input.len(),
        }
    } else {
        input[start..]
            .find(|c: char| c.is_whitespace() || c == ';')
            .map_or(input.len(), |rel| start + rel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_url_passwords() {
        assert_eq!(
            redact("connect postgres://u:secret@h/db failed"),
            "connect postgres://u:***@h/db failed"
        );
        assert_eq!(redact("mysql://root@h:3306/x"), "mysql://root@h:3306/x");
        assert_eq!(
            redact("npipe:////./pipe/docker_engine"),
            "npipe:////./pipe/docker_engine"
        );
    }

    #[test]
    fn redacts_key_values() {
        assert_eq!(
            redact("env POSTGRES_PASSWORD=hunter2 PGUSER=x"),
            "env POSTGRES_PASSWORD=*** PGUSER=x"
        );
        assert_eq!(redact(r#"{"token": "abc123"}"#), r#"{"token": "***"}"#);
        assert_eq!(redact("api_key: xyz, other: 1"), "api_key: ***, other: 1");
        assert_eq!(
            redact("MSSQL_SA_PASSWORD='p a ss'"),
            "MSSQL_SA_PASSWORD='***'"
        );
    }

    #[test]
    fn keeps_harmless_text() {
        let msg = "FATAL: password authentication failed for user \"app\"";
        assert_eq!(redact(msg), msg);
        let msg = "ERROR:  relation \"users\" does not exist at character 15";
        assert_eq!(redact(msg), msg);
        assert_eq!(redact("héllo wörld ✓"), "héllo wörld ✓");
    }

    #[test]
    fn redacts_sql_password_clauses() {
        assert_eq!(
            redact("CREATE USER app IDENTIFIED BY tiger;"),
            "CREATE USER app IDENTIFIED BY ***;"
        );
        assert_eq!(
            redact("create user 'a'@'%' identified with mysql_native_password by 'pw'"),
            "create user 'a'@'%' identified with mysql_native_password by ***"
        );
        assert_eq!(
            redact("ALTER ROLE app WITH LOGIN PASSWORD 'tiger'"),
            "ALTER ROLE app WITH LOGIN PASSWORD ***"
        );
    }
}
