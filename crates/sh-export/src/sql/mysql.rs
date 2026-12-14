//! MySQL and MariaDB DDL: backtick identifiers, backslash-escaped strings, inline
//! `COMMENT`s, full-text / spatial keys in the table body.

use std::borrow::Cow;

use sh_model::{Column, Dialect, Index, QualifiedName, Table};

use super::{SqlDialect, quote_with};

pub(crate) struct MySql(pub Dialect);

impl MySql {
    /// The `DEFAULT` value of `c` as MySQL SQL.
    ///
    /// Parser-built models hold SQL text (`'draft'`, `0`, `CURRENT_TIMESTAMP`,
    /// `(uuid())`), written as is. A MySQL catalog build holds
    /// `information_schema.COLUMNS.COLUMN_DEFAULT`, which reports string literals
    /// without quotes (`draft`, or nothing for `''`) and expression defaults
    /// without their parentheses (`uuid()`), with `\'` around string literals
    /// inside them. Text that is not already a literal, a parenthesized
    /// expression or a `CURRENT_TIMESTAMP` form is therefore made one: a
    /// function call is wrapped in parentheses, anything else becomes a string.
    fn default_clause<'a>(&self, c: &Column, d: &'a str) -> Cow<'a, str> {
        let t = d.trim();
        if t.is_empty() {
            return Cow::Owned(self.string(d));
        }
        if t.starts_with(['\'', '"', '('])
            || is_bit_or_hex_literal(t)
            || ["NULL", "TRUE", "FALSE"]
                .iter()
                .any(|k| t.eq_ignore_ascii_case(k))
            || is_current_timestamp(t)
            || (is_number(t) && !is_textual_type(&c.data_type))
        {
            return Cow::Borrowed(d);
        }
        if let Some(rest) = t.strip_prefix('_')
            && let Some(at) = rest.find(['\'', '\\'])
            && rest[..at].bytes().all(|b| b.is_ascii_alphanumeric())
            && at > 0
        {
            // A charset-introduced literal (`_utf8mb4'x'` or MySQL's
            // expression print `_utf8mb4\'x\'`).
            return Cow::Owned(format!("({})", self.unescape_expression(t)));
        }
        if is_function_call(t) {
            return Cow::Owned(format!("({})", self.unescape_expression(t)));
        }
        Cow::Owned(self.string(d))
    }

    /// MySQL (not MariaDB) prints an expression default's string literals with
    /// one extra level of backslash escaping (`concat(_utf8mb4\'a\')`); undo it.
    fn unescape_expression<'a>(&self, t: &'a str) -> Cow<'a, str> {
        if self.0 != Dialect::MySql || !t.contains("\\'") {
            return Cow::Borrowed(t);
        }
        let mut out = String::with_capacity(t.len());
        let mut chars = t.chars();
        while let Some(c) = chars.next() {
            match (c, chars.clone().next()) {
                ('\\', Some(n @ ('\'' | '\\'))) => {
                    out.push(n);
                    chars.next();
                }
                _ => out.push(c),
            }
        }
        Cow::Owned(out)
    }
}

/// `b'0101'`, `x'4142'`, `0x4142`, `0b0101`.
fn is_bit_or_hex_literal(t: &str) -> bool {
    let b = t.as_bytes();
    (b.len() >= 3 && matches!(b[0], b'b' | b'B' | b'x' | b'X') && b[1] == b'\'')
        || (b.len() >= 3
            && b[0] == b'0'
            && matches!(b[1], b'x' | b'b')
            && b[2..].iter().all(u8::is_ascii_hexdigit))
}

/// `CURRENT_TIMESTAMP` and its synonyms, optionally with a precision: the only
/// expressions MySQL accepts as a default without parentheses.
fn is_current_timestamp(t: &str) -> bool {
    let (name, args) = match t.split_once('(') {
        Some((name, rest)) => match rest.strip_suffix(')') {
            Some(args) => (name.trim_end(), args.trim()),
            None => return false,
        },
        None => (t, ""),
    };
    ["CURRENT_TIMESTAMP", "NOW", "LOCALTIME", "LOCALTIMESTAMP"]
        .iter()
        .any(|k| name.eq_ignore_ascii_case(k))
        && args.bytes().all(|b| b.is_ascii_digit())
}

/// A decimal number literal, optionally signed, with an optional exponent.
fn is_number(t: &str) -> bool {
    let t = t.strip_prefix(['-', '+']).unwrap_or(t);
    let (mantissa, exponent) = match t.find(['e', 'E']) {
        Some(at) => (&t[..at], Some(&t[at + 1..])),
        None => (t, None),
    };
    let digits = mantissa.bytes().filter(u8::is_ascii_digit).count();
    let mantissa_ok = digits > 0
        && mantissa.bytes().filter(|b| *b == b'.').count() <= 1
        && mantissa.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['-', '+']).unwrap_or(e);
        !e.is_empty() && e.bytes().all(|b| b.is_ascii_digit())
    });
    mantissa_ok && exponent_ok
}

/// String, enum/set and temporal types: a bare catalog default of such a column
/// is the literal's text even when it looks like a number (`007`).
fn is_textual_type(data_type: &str) -> bool {
    let base = data_type
        .split(|c: char| c == '(' || c.is_whitespace())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "char"
            | "varchar"
            | "nchar"
            | "nvarchar"
            | "tinytext"
            | "text"
            | "mediumtext"
            | "longtext"
            | "enum"
            | "set"
            | "binary"
            | "varbinary"
            | "date"
            | "datetime"
            | "time"
            | "timestamp"
    )
}

/// `name(...)` (an expression default as MySQL reports it), possibly followed by
/// more expression text (`rand() * 10`).
fn is_function_call(t: &str) -> bool {
    let Some(open) = t.find('(') else {
        return false;
    };
    let name = t[..open].trim_end();
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
        && t.ends_with(')')
}

/// Full-text and spatial indexes are declared as table-body keys.
fn is_body_index(index: &Index) -> bool {
    !index.unique && matches!(index.method.as_deref(), Some("fulltext" | "spatial"))
}

impl SqlDialect for MySql {
    fn dialect(&self) -> Dialect {
        self.0
    }

    fn ident(&self, s: &str) -> String {
        quote_with(s, '`', '`')
    }

    fn max_ident_bytes(&self) -> Option<usize> {
        Some(64)
    }

    fn drop_index(&self, table: &QualifiedName, name: &str) -> String {
        format!(
            "DROP INDEX {} ON {}",
            self.ident(name),
            self.table_name(table)
        )
    }

    fn string(&self, s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('\'');
        for c in s.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '\'' => out.push_str("''"),
                '\0' => out.push_str("\\0"),
                c => out.push(c),
            }
        }
        out.push('\'');
        out
    }

    fn column(&self, _table: &Table, c: &Column, _inline_pk: bool) -> String {
        let mut s = format!("{} {}", self.ident(&c.name), c.data_type);
        if let Some(g) = &c.generated {
            s.push_str(&format!(" GENERATED ALWAYS AS ({g}) STORED"));
        }
        if !c.nullable {
            s.push_str(" NOT NULL");
        }
        if c.generated.is_none()
            && let Some(d) = &c.default
        {
            s.push_str(&format!(" DEFAULT {}", self.default_clause(c, d)));
        }
        // MySQL has a single auto-increment form for every identity kind.
        if c.identity.is_some() {
            s.push_str(" AUTO_INCREMENT");
        }
        if let Some(comment) = &c.comment {
            s.push_str(&format!(" COMMENT {}", self.string(comment)));
        }
        s
    }

    fn index_is_inline(&self, index: &Index) -> bool {
        is_body_index(index)
    }

    fn extra_table_lines(&self, table: &Table) -> Vec<String> {
        table
            .indexes
            .iter()
            .filter(|i| is_body_index(i))
            .map(|i| {
                let kind = if i.method.as_deref() == Some("fulltext") {
                    "FULLTEXT"
                } else {
                    "SPATIAL"
                };
                format!(
                    "{kind} KEY {} ({})",
                    self.ident(&i.name),
                    self.index_columns(table, &i.columns)
                )
            })
            .collect()
    }

    fn table_suffix(&self, table: &Table) -> String {
        match &table.comment {
            Some(c) => format!(" COMMENT={}", self.string(c)),
            None => String::new(),
        }
    }

    fn comments(&self, _table: &Table) -> Vec<String> {
        // Table and column comments are written inline.
        Vec::new()
    }

    fn create_index(&self, table: &Table, index: &Index) -> String {
        let mut s = String::from("CREATE ");
        if index.unique {
            s.push_str("UNIQUE ");
        }
        s.push_str(&format!(
            "INDEX {} ON {} ({})",
            self.ident(&index.name),
            self.table_name(&table.name),
            self.index_columns(table, &index.columns)
        ));
        if let Some(m) = &index.method {
            s.push_str(&format!(" USING {}", m.to_ascii_uppercase()));
        }
        s
    }
}
