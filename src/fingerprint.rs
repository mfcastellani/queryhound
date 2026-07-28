//! Deterministic SQL canonicalization used to group structurally equivalent
//! statements together.
//!
//! The canonicalization implemented here is intentionally shallow: it does
//! not parse SQL into an abstract syntax tree, it does not lowercase
//! keywords, and it does not attempt to normalize bind-parameter styles
//! across database backends. It only removes formatting noise (surrounding
//! whitespace, a trailing semicolon, repeated whitespace) while leaving
//! quoted content untouched. This is sufficient to group statements that
//! differ only in how they were formatted by the calling code, which is the
//! dominant source of "duplicate" SELECT statements in N+1 patterns.
//!
//! See the crate-level documentation for the rationale behind this design
//! choice.

/// Produces a canonical form of a SQL statement suitable for use as a
/// grouping key.
///
/// Canonicalization:
///
/// - Trims leading and trailing whitespace.
/// - Removes a single trailing semicolon (and any whitespace before it).
/// - Collapses runs of ASCII whitespace outside of quoted regions into a
///   single space.
/// - Preserves the contents of single-quoted string literals and
///   double-quoted identifiers verbatim, including any whitespace they
///   contain.
///
/// It does **not** lowercase the statement, reorder clauses, strip
/// comments, or replace literal values. Two statements that are
/// semantically equivalent but written with different capitalization,
/// literal values, or comments will produce different canonical forms.
///
/// # Examples
///
/// ```
/// use queryhound::fingerprint::canonicalize;
///
/// let a = canonicalize("SELECT *\nFROM users\nWHERE id = $1;");
/// let b = canonicalize("  SELECT *   FROM users WHERE id = $1  ");
/// assert_eq!(a, b);
/// ```
pub fn canonicalize(sql: &str) -> String {
    let trimmed = sql.trim();
    let without_semicolon = match trimmed.strip_suffix(';') {
        Some(rest) => rest.trim_end(),
        None => trimmed,
    };

    let mut out = String::with_capacity(without_semicolon.len());
    let mut chars = without_semicolon.chars().peekable();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    let mut pending_space = false;

    while let Some(c) = chars.next() {
        if in_single_quote {
            out.push(c);
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    // Escaped quote ('') inside a string literal.
                    out.push(chars.next().expect("peeked char must exist"));
                } else {
                    in_single_quote = false;
                }
            }
            continue;
        }

        if in_double_quote {
            out.push(c);
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    // Escaped quote ("") inside a quoted identifier.
                    out.push(chars.next().expect("peeked char must exist"));
                } else {
                    in_double_quote = false;
                }
            }
            continue;
        }

        if c == '\'' {
            flush_pending_space(&mut out, &mut pending_space);
            in_single_quote = true;
            out.push(c);
            continue;
        }

        if c == '"' {
            flush_pending_space(&mut out, &mut pending_space);
            in_double_quote = true;
            out.push(c);
            continue;
        }

        if c.is_ascii_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }

        flush_pending_space(&mut out, &mut pending_space);
        out.push(c);
    }

    out
}

fn flush_pending_space(out: &mut String, pending_space: &mut bool) {
    if *pending_space {
        out.push(' ');
        *pending_space = false;
    }
}

/// The coarse classification assigned to a canonical statement for the
/// purposes of the repeated-`SELECT` heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatementKind {
    /// The statement is a `SELECT`, or a `WITH ... SELECT` common table
    /// expression that does not appear to contain a data-modifying clause.
    Select,
    /// Everything else, including statements QueryHound could not
    /// confidently classify as read-only.
    NotSelect,
}

/// Classifies a canonical statement as [`StatementKind::Select`] or
/// [`StatementKind::NotSelect`].
///
/// Classification only inspects the statement's leading keyword (after
/// skipping whitespace and SQL comments), plus, for `WITH` statements, a
/// conservative scan for data-modifying keywords. It never lowercases or
/// rewrites the statement. When classification is not reliable (for
/// example, a `WITH` statement that may contain a writable CTE), this
/// function returns [`StatementKind::NotSelect`] so that QueryHound favors
/// false negatives over noisy false positives.
pub(crate) fn classify_statement(canonical: &str) -> StatementKind {
    match first_keyword(canonical) {
        Some(keyword) if keyword.eq_ignore_ascii_case("select") => StatementKind::Select,
        Some(keyword) if keyword.eq_ignore_ascii_case("with") => {
            if contains_top_level_write_keyword(canonical) {
                StatementKind::NotSelect
            } else {
                StatementKind::Select
            }
        }
        _ => StatementKind::NotSelect,
    }
}

/// Returns the first alphabetic keyword in `sql`, skipping leading
/// whitespace and leading `--` line comments and `/* ... */` block
/// comments.
fn first_keyword(sql: &str) -> Option<&str> {
    let mut rest = sql;

    loop {
        rest = rest.trim_start();

        if let Some(after) = rest.strip_prefix("--") {
            rest = match after.find('\n') {
                Some(idx) => &after[idx + 1..],
                None => "",
            };
            continue;
        }

        if let Some(after) = rest.strip_prefix("/*") {
            rest = match after.find("*/") {
                Some(idx) => &after[idx + 2..],
                None => "",
            };
            continue;
        }

        break;
    }

    let end = rest
        .char_indices()
        .find(|(_, c)| !c.is_ascii_alphabetic())
        .map(|(idx, _)| idx)
        .unwrap_or(rest.len());

    if end == 0 { None } else { Some(&rest[..end]) }
}

/// Conservatively scans `sql` for a top-level occurrence of `INSERT`,
/// `UPDATE`, or `DELETE` as a whole word, skipping over single-quoted
/// string literals, double-quoted identifiers, and comments.
///
/// This is used only to decide whether a `WITH` statement might be a
/// writable common table expression. It intentionally does not track
/// parenthesis nesting: a writable CTE's data-modifying statement is
/// nested inside parentheses, and treating it the same as a top-level
/// statement only makes classification more conservative, which is the
/// desired behavior.
fn contains_top_level_write_keyword(sql: &str) -> bool {
    const KEYWORDS: [&str; 3] = ["insert", "update", "delete"];

    let mut chars = sql.char_indices().peekable();
    let mut in_single_quote = false;
    let mut in_double_quote = false;

    while let Some((idx, c)) = chars.next() {
        if in_single_quote {
            if c == '\'' {
                in_single_quote = false;
            }
            continue;
        }

        if in_double_quote {
            if c == '"' {
                in_double_quote = false;
            }
            continue;
        }

        match c {
            '\'' => in_single_quote = true,
            '"' => in_double_quote = true,
            '-' if sql[idx..].starts_with("--") => match sql[idx..].find('\n') {
                Some(offset) => skip_chars_until(&mut chars, idx + offset),
                None => break,
            },
            '/' if sql[idx..].starts_with("/*") => match sql[idx..].find("*/") {
                Some(offset) => skip_chars_until(&mut chars, idx + offset + 2),
                None => break,
            },
            c if c.is_ascii_alphabetic() => {
                let word_start = idx;
                let mut word_end = idx + c.len_utf8();
                while let Some(&(next_idx, next_c)) = chars.peek() {
                    if next_c.is_ascii_alphanumeric() || next_c == '_' {
                        word_end = next_idx + next_c.len_utf8();
                        chars.next();
                    } else {
                        break;
                    }
                }
                let word = &sql[word_start..word_end];
                if KEYWORDS.iter().any(|kw| word.eq_ignore_ascii_case(kw)) {
                    return true;
                }
            }
            _ => {}
        }
    }

    false
}

/// Advances `chars` until it would next yield a byte index `>= target`.
fn skip_chars_until(chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>, target: usize) {
    while let Some(&(idx, _)) = chars.peek() {
        if idx >= target {
            break;
        }
        chars.next();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_leading_and_trailing_whitespace() {
        assert_eq!(canonicalize("   SELECT 1   "), "SELECT 1");
    }

    #[test]
    fn collapses_repeated_spaces() {
        assert_eq!(
            canonicalize("SELECT   *    FROM  users"),
            "SELECT * FROM users"
        );
    }

    #[test]
    fn collapses_tabs_and_newlines() {
        assert_eq!(
            canonicalize("SELECT *\nFROM\tusers\n\nWHERE id = 1"),
            "SELECT * FROM users WHERE id = 1"
        );
    }

    #[test]
    fn removes_trailing_semicolon() {
        assert_eq!(canonicalize("SELECT 1;"), "SELECT 1");
        assert_eq!(canonicalize("SELECT 1 ;"), "SELECT 1");
        assert_eq!(canonicalize("SELECT 1;  "), "SELECT 1");
    }

    #[test]
    fn preserves_postgres_placeholders() {
        assert_eq!(
            canonicalize("SELECT * FROM users WHERE id = $1"),
            "SELECT * FROM users WHERE id = $1"
        );
    }

    #[test]
    fn preserves_quoted_string_contents_with_spaces() {
        assert_eq!(
            canonicalize("SELECT * FROM users WHERE name =   'a  b'"),
            "SELECT * FROM users WHERE name = 'a  b'"
        );
    }

    #[test]
    fn preserves_quoted_identifiers() {
        assert_eq!(
            canonicalize(r#"SELECT "My  Column"   FROM "My Table""#),
            r#"SELECT "My  Column" FROM "My Table""#
        );
    }

    #[test]
    fn handles_escaped_quotes_inside_string_literals() {
        assert_eq!(
            canonicalize("SELECT * FROM users WHERE name = 'O''Brien   Jr'"),
            "SELECT * FROM users WHERE name = 'O''Brien   Jr'"
        );
    }

    #[test]
    fn empty_statement_canonicalizes_to_empty_string() {
        assert_eq!(canonicalize(""), "");
        assert_eq!(canonicalize("   "), "");
        assert_eq!(canonicalize(";"), "");
    }

    #[test]
    fn sql_comments_are_preserved_as_text() {
        // Comments are not stripped during canonicalization; they are
        // treated like any other unquoted text.
        assert_eq!(
            canonicalize("SELECT 1 -- trailing   comment"),
            "SELECT 1 -- trailing comment"
        );
    }

    #[test]
    fn equivalent_formatted_statements_produce_the_same_canonical_form() {
        let a = canonicalize("SELECT *\nFROM users\nWHERE id = $1;");
        let b = canonicalize("  SELECT *   FROM users WHERE id = $1  ");
        assert_eq!(a, b);
    }

    #[test]
    fn statements_that_must_remain_different_do() {
        assert_ne!(
            canonicalize("SELECT * FROM users WHERE id = $1"),
            canonicalize("SELECT * FROM users WHERE id = $2")
        );
        assert_ne!(
            canonicalize("SELECT * FROM users"),
            canonicalize("SELECT * FROM orders")
        );
    }

    #[test]
    fn classifies_plain_select() {
        assert_eq!(
            classify_statement("SELECT * FROM users"),
            StatementKind::Select
        );
    }

    #[test]
    fn classifies_select_case_insensitively() {
        assert_eq!(
            classify_statement("select * from users"),
            StatementKind::Select
        );
        assert_eq!(
            classify_statement("Select * from users"),
            StatementKind::Select
        );
    }

    #[test]
    fn classifies_with_select_as_select() {
        assert_eq!(
            classify_statement("WITH recent AS (SELECT * FROM orders) SELECT * FROM recent"),
            StatementKind::Select
        );
    }

    #[test]
    fn classifies_writable_cte_as_not_select() {
        assert_eq!(
            classify_statement(
                "WITH moved AS (DELETE FROM sessions WHERE expired) SELECT * FROM moved"
            ),
            StatementKind::NotSelect
        );
        assert_eq!(
            classify_statement(
                "WITH ins AS (INSERT INTO logs (msg) VALUES ('x') RETURNING id) SELECT * FROM ins"
            ),
            StatementKind::NotSelect
        );
    }

    #[test]
    fn does_not_false_trigger_on_identifiers_containing_write_keywords() {
        // "updated_at" contains "update" but is not a whole-word match.
        assert_eq!(
            classify_statement(
                "WITH recent AS (SELECT updated_at FROM users) SELECT * FROM recent"
            ),
            StatementKind::Select
        );
    }

    #[test]
    fn classifies_insert_update_delete_as_not_select() {
        assert_eq!(
            classify_statement("INSERT INTO users (name) VALUES ('a')"),
            StatementKind::NotSelect
        );
        assert_eq!(
            classify_statement("UPDATE users SET name = 'a'"),
            StatementKind::NotSelect
        );
        assert_eq!(
            classify_statement("DELETE FROM users"),
            StatementKind::NotSelect
        );
    }

    #[test]
    fn classifies_transaction_control_as_not_select() {
        assert_eq!(classify_statement("BEGIN"), StatementKind::NotSelect);
        assert_eq!(classify_statement("COMMIT"), StatementKind::NotSelect);
        assert_eq!(classify_statement("ROLLBACK"), StatementKind::NotSelect);
    }

    #[test]
    fn ignores_leading_comments_when_classifying() {
        assert_eq!(
            classify_statement("-- fetch users\nSELECT * FROM users"),
            StatementKind::Select
        );
        assert_eq!(
            classify_statement("/* fetch users */ SELECT * FROM users"),
            StatementKind::Select
        );
    }

    #[test]
    fn empty_statement_is_not_select() {
        assert_eq!(classify_statement(""), StatementKind::NotSelect);
    }
}
