//! Narrow pre-parse rewrites for PostgreSQL statements that `pg_dump`
//! emits but `sqlparser` 0.64 can't parse. Each rewrite only removes a
//! clause the model doesn't represent, so the rest of the statement parses
//! and replays normally:
//!
//! - `CREATE MATERIALIZED VIEW ... AS <query> WITH [NO] DATA`: the trailing
//!   `WITH [NO] DATA` (whether the view is populated) is removed.
//! - `... AS IDENTITY ( SEQUENCE NAME <name> ... )` (in `ALTER TABLE ...
//!   ALTER COLUMN ... ADD GENERATED` and column definitions): the
//!   `SEQUENCE NAME <name>` option is removed; the other sequence options
//!   are parsed by `sqlparser`.
//!
//! The statement is tokenized with `sqlparser`'s own tokenizer, so quotes,
//! comments and dollar-quoted strings are never mistaken for keywords, and
//! removed ranges are cut from the original text (everything else is kept
//! byte for byte).

use sqlparser::dialect::Dialect as SqlDialect;
use sqlparser::tokenizer::{Location, Token, TokenWithSpan, Tokenizer};

/// The statement with the unsupported pg_dump clauses removed, or `None`
/// when there is nothing to remove (or the text doesn't tokenize).
pub(crate) fn pg_dump_rewrite(parser_dialect: &dyn SqlDialect, text: &str) -> Option<String> {
    let tokens = Tokenizer::new(parser_dialect, text)
        .with_unescape(false)
        .tokenize_with_location()
        .ok()?;
    // Indexes (into `tokens`) of the significant tokens; comments are
    // whitespace tokens, so they are skipped too.
    let sig: Vec<usize> = (0..tokens.len())
        .filter(|&i| !matches!(tokens[i].token, Token::Whitespace(_) | Token::EOF))
        .collect();
    let is_word = |k: usize, kw: &str| {
        sig.get(k).is_some_and(|&i| {
            matches!(&tokens[i].token, Token::Word(w)
                if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(kw))
        })
    };

    // Ranges of significant-token positions to remove, inclusive.
    let mut cuts: Vec<(usize, usize)> = Vec::new();

    if is_word(0, "CREATE") && is_word(1, "MATERIALIZED") && is_word(2, "VIEW") {
        let mut last = sig.len();
        while last > 0 && tokens[sig[last - 1]].token == Token::SemiColon {
            last -= 1;
        }
        if last >= 3 && is_word(last - 1, "DATA") {
            if is_word(last - 2, "WITH") {
                cuts.push((last - 2, last - 1));
            } else if last >= 4 && is_word(last - 2, "NO") && is_word(last - 3, "WITH") {
                cuts.push((last - 3, last - 1));
            }
        }
    }

    // `AS IDENTITY ( ... SEQUENCE NAME a.b ... )`
    let mut k = 0;
    while k + 2 < sig.len() {
        if !(is_word(k, "AS")
            && is_word(k + 1, "IDENTITY")
            && tokens[sig[k + 2]].token == Token::LParen)
        {
            k += 1;
            continue;
        }
        k += 3;
        let mut depth = 1usize;
        while k < sig.len() && depth > 0 {
            match tokens[sig[k]].token {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                _ => {}
            }
            if depth == 1
                && is_word(k, "SEQUENCE")
                && is_word(k + 1, "NAME")
                && let Some(end) = object_name_end(&tokens, &sig, k + 2)
            {
                cuts.push((k, end));
                k = end;
            }
            k += 1;
        }
    }

    if cuts.is_empty() {
        return None;
    }
    cuts.sort_unstable();
    let offsets = LineStarts::new(text);
    let mut out = String::with_capacity(text.len());
    let mut kept_from = 0;
    for (first, last) in cuts {
        let start = offsets.byte(text, tokens[sig[first]].span.start)?;
        // Cut up to the start of the next token; a space stands in for the
        // removed clause so its neighbours never run together.
        let end = match tokens.get(sig[last] + 1) {
            Some(next) if next.token != Token::EOF => offsets.byte(text, next.span.start)?,
            _ => text.len(),
        };
        if start < kept_from || end < start {
            return None;
        }
        out.push_str(&text[kept_from..start]);
        out.push(' ');
        kept_from = end;
    }
    out.push_str(&text[kept_from..]);
    Some(out)
}

/// Position (in `sig`) of the last token of a dotted object name starting at
/// `k` (`a`, `a.b`, `"A"."b"`), or `None` when there is no name there.
fn object_name_end(tokens: &[TokenWithSpan], sig: &[usize], mut k: usize) -> Option<usize> {
    let is_name = |k: usize| {
        sig.get(k)
            .is_some_and(|&i| matches!(tokens[i].token, Token::Word(_)))
    };
    if !is_name(k) {
        return None;
    }
    while sig
        .get(k + 1)
        .is_some_and(|&i| tokens[i].token == Token::Period)
        && is_name(k + 2)
    {
        k += 2;
    }
    Some(k)
}

/// Converts tokenizer locations (1-based line, 1-based column counted in
/// characters) to byte offsets.
struct LineStarts(Vec<usize>);

impl LineStarts {
    fn new(text: &str) -> LineStarts {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        LineStarts(starts)
    }

    fn byte(&self, text: &str, loc: Location) -> Option<usize> {
        let line = usize::try_from(loc.line).ok()?.checked_sub(1)?;
        let column = usize::try_from(loc.column).ok()?.checked_sub(1)?;
        let start = *self.0.get(line)?;
        let rest = &text[start..];
        match rest.char_indices().nth(column) {
            Some((at, _)) => Some(start + at),
            None if rest.chars().count() == column => Some(text.len()),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::dialect::PostgreSqlDialect;

    fn rw(sql: &str) -> Option<String> {
        pg_dump_rewrite(&PostgreSqlDialect {}, sql)
    }

    #[test]
    fn strips_with_no_data_and_with_data() {
        assert_eq!(
            rw("CREATE MATERIALIZED VIEW v AS SELECT 1\n  WITH NO DATA;").as_deref(),
            Some("CREATE MATERIALIZED VIEW v AS SELECT 1\n   ;")
        );
        assert_eq!(
            rw("create materialized view v as select 1 with data").as_deref(),
            Some("create materialized view v as select 1  ")
        );
        assert_eq!(rw("CREATE MATERIALIZED VIEW v AS SELECT 1;"), None);
        assert_eq!(rw("CREATE VIEW v AS SELECT 1 WITH NO DATA"), None);
        // `data` as a quoted identifier is not the keyword.
        assert_eq!(
            rw(r#"CREATE MATERIALIZED VIEW v AS SELECT 1 AS "data""#),
            None
        );
    }

    #[test]
    fn strips_sequence_name_from_identity_options() {
        let sql = "ALTER TABLE public.t ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY (\n    SEQUENCE NAME public.\"T_id_seq\"\n    START WITH 1\n);";
        assert_eq!(
            rw(sql).as_deref(),
            Some(
                "ALTER TABLE public.t ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY (\n     \n    START WITH 1\n);"
            )
        );
        assert_eq!(
            rw("ALTER TABLE t ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY (START WITH 1 SEQUENCE NAME s)").as_deref(),
            Some("ALTER TABLE t ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY (START WITH 1  )")
        );
        assert_eq!(
            rw("ALTER TABLE t ALTER COLUMN id ADD GENERATED ALWAYS AS IDENTITY (START WITH 1)"),
            None
        );
        // Inside a string or comment it isn't touched.
        assert_eq!(
            rw("COMMENT ON TABLE t IS 'AS IDENTITY (SEQUENCE NAME s)'"),
            None
        );
    }

    #[test]
    fn multibyte_text_before_the_cut_is_kept() {
        assert_eq!(
            rw("CREATE MATERIALIZED VIEW v AS SELECT 'héllo' AS h WITH NO DATA").as_deref(),
            Some("CREATE MATERIALIZED VIEW v AS SELECT 'héllo' AS h  ")
        );
    }
}
