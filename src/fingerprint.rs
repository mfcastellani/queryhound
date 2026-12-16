//! Deterministic SQL canonicalization used to group structurally equivalent
//! statements together.
//!
//! The canonicalization implemented here is intentionally shallow: it does
//! not parse SQL into an abstract syntax tree, it does not lowercase
//! keywords, and it does not attempt to normalize bind-parameter styles
//! across database backends. It only removes formatting noise (surrounding
//! whitespace, comments, a trailing semicolon, repeated whitespace) while
//! leaving quoted content untouched.
//!
//! Statements are grouped by a key derived from this canonical form, which
//! is additionally lowercased outside quotes (and, with
//! [`normalize_literals`](crate::QueryHoundConfig::normalize_literals), has
//! its literals replaced). See
//! [Statement canonicalization and grouping](crate::guide::detection#statement-canonicalization-and-grouping).

/// Produces the canonical form of a SQL statement: the form shown in
/// [`QueryGroup::canonical_statement`](crate::QueryGroup::canonical_statement)
/// and matched against ignore patterns.
///
/// Canonicalization:
///
/// - Trims leading and trailing whitespace.
/// - Removes `--` line comments and `/* ... */` block comments that appear
///   outside of quoted regions, treating each one as whitespace. Block
///   comments are not nested; an unterminated comment runs to the end of
///   the statement.
/// - Removes a single trailing semicolon (and any whitespace before it).
/// - Collapses runs of ASCII whitespace outside of quoted regions into a
///   single space.
/// - Preserves the contents of single-quoted string literals and
///   double-quoted identifiers verbatim, including any whitespace and any
///   comment-like text they contain.
///
/// It does **not** lowercase the statement, reorder clauses, or replace
/// literal values. Two statements that are semantically equivalent but
/// written with different capitalization or literal values will produce
/// different canonical forms.
///
/// # Examples
///
/// ```
/// use queryhound::fingerprint::canonicalize;
///
/// let a = canonicalize("SELECT *\nFROM users\nWHERE id = $1;");
/// let b = canonicalize("  SELECT *   FROM users WHERE id = $1  ");
/// assert_eq!(a, b);
///
/// let c = canonicalize("/* controller=users */ SELECT * FROM users -- list\nWHERE id = $1");
/// assert_eq!(a, c);
/// ```
pub fn canonicalize(sql: &str) -> String {
    let trimmed = sql.trim();

    let mut out = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars().peekable();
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

        if c == '-' && chars.peek() == Some(&'-') {
            // Line comment: runs up to and including the next newline.
            for next in chars.by_ref() {
                if next == '\n' {
                    break;
                }
            }
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }

        if c == '/' && chars.peek() == Some(&'*') {
            // Block comment: runs up to and including the next `*/`. The
            // opening `*` is consumed first, so `/*/` does not close it.
            chars.next();
            let mut previous = None;
            for next in chars.by_ref() {
                if previous == Some('*') && next == '/' {
                    break;
                }
                previous = Some(next);
            }
            if !out.is_empty() {
                pending_space = true;
            }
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

    // Removed only now, after comments, so that a semicolon followed by a
    // trailing comment (`SELECT 1; -- done`) is still recognized as final.
    // `out` never ends in whitespace: a pending space is only flushed
    // before a non-whitespace character.
    if out.ends_with(';') {
        out.pop();
        out.truncate(out.trim_end().len());
    }

    out
}

fn flush_pending_space(out: &mut String, pending_space: &mut bool) {
    if *pending_space {
        out.push(' ');
        *pending_space = false;
    }
}

/// Derives the key statements are grouped by from a statement's
/// [canonical](canonicalize) form.
///
/// Outside quoted regions, ASCII letters are lowercased, so `SELECT` and
/// `select` share a group. That is safe without a full SQL parser because
/// the scan already knows where quotes are: keywords are case-insensitive,
/// and unquoted identifiers are case-insensitive in PostgreSQL and SQLite.
/// Single-quoted string literals and double-quoted identifiers are kept
/// verbatim.
///
/// With `normalize_literals`, every single-quoted string literal and every
/// numeric literal is also replaced by `?`, so statements that interpolate
/// different values into the SQL text share a group. Digits that are part
/// of an identifier (`t1`) or a placeholder (`$1`) are not literals.
///
/// The key is internal: reports show the canonical form, and ignore
/// patterns are matched against the canonical form, never against this key.
pub(crate) fn grouping_key(canonical: &str, normalize_literals: bool) -> String {
    let mut out = String::with_capacity(canonical.len());
    let mut chars = canonical.chars().peekable();
    // The last character consumed outside a literal, to tell a numeric
    // literal (`= 1`) from digits inside an identifier or placeholder.
    let mut previous: Option<char> = None;

    while let Some(c) = chars.next() {
        if c == '\'' {
            if !normalize_literals {
                out.push(c);
            }
            // Copy (or skip) through the closing quote; `''` is an escaped
            // quote inside the literal, not its end.
            while let Some(next) = chars.next() {
                if !normalize_literals {
                    out.push(next);
                }
                if next == '\'' {
                    if chars.peek() == Some(&'\'') {
                        let escaped = chars.next().expect("peeked char must exist");
                        if !normalize_literals {
                            out.push(escaped);
                        }
                    } else {
                        break;
                    }
                }
            }
            if normalize_literals {
                out.push('?');
            }
            previous = Some('\'');
            continue;
        }

        if c == '"' {
            out.push(c);
            while let Some(next) = chars.next() {
                out.push(next);
                if next == '"' {
                    if chars.peek() == Some(&'"') {
                        out.push(chars.next().expect("peeked char must exist"));
                    } else {
                        break;
                    }
                }
            }
            previous = Some('"');
            continue;
        }

        let starts_number = c.is_ascii_digit()
            || (c == '.' && chars.peek().is_some_and(|next| next.is_ascii_digit()));
        if normalize_literals && starts_number && !previous.is_some_and(is_identifier_char) {
            // Digits, a decimal point, an exponent (with its sign) and hex
            // digits all belong to the one literal.
            let mut last = c;
            while let Some(&next) = chars.peek() {
                let exponent_sign = matches!(next, '+' | '-') && matches!(last, 'e' | 'E');
                if next.is_ascii_alphanumeric() || next == '.' || next == '_' || exponent_sign {
                    last = next;
                    chars.next();
                } else {
                    break;
                }
            }
            out.push('?');
            previous = Some('0');
            continue;
        }

        out.push(c.to_ascii_lowercase());
        previous = Some(c);
    }

    out
}

/// Whether `c` can continue an identifier or placeholder (`t1`, `$1`).
fn is_identifier_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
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
    fn strips_line_comments() {
        assert_eq!(canonicalize("SELECT 1 -- trailing   comment"), "SELECT 1");
        assert_eq!(
            canonicalize("-- fetch user\nSELECT * FROM users WHERE id = $1"),
            "SELECT * FROM users WHERE id = $1"
        );
        assert_eq!(
            canonicalize("SELECT *-- columns\nFROM users"),
            "SELECT * FROM users"
        );
    }

    #[test]
    fn strips_block_comments() {
        assert_eq!(
            canonicalize("/* controller=users,action=index */ SELECT * FROM users"),
            "SELECT * FROM users"
        );
        assert_eq!(canonicalize("SELECT/* multi\nline */1"), "SELECT 1");
        assert_eq!(canonicalize("SELECT /*/ still a comment */ 1"), "SELECT 1");
    }

    #[test]
    fn unterminated_comments_run_to_the_end_of_the_statement() {
        assert_eq!(canonicalize("SELECT 1 -- no newline"), "SELECT 1");
        assert_eq!(canonicalize("SELECT 1 /* never closed"), "SELECT 1");
        assert_eq!(canonicalize("-- only a comment"), "");
    }

    #[test]
    fn quotes_inside_comments_do_not_open_a_quoted_region() {
        assert_eq!(
            canonicalize("SELECT 1 -- it's\nFROM   t WHERE a = 'x'"),
            "SELECT 1 FROM t WHERE a = 'x'"
        );
        assert_eq!(canonicalize("SELECT /* \"quoted */   1"), "SELECT 1");
    }

    #[test]
    fn comment_markers_inside_quotes_are_preserved() {
        assert_eq!(
            canonicalize("SELECT '-- not a comment', \"/* nor this */\"  FROM t"),
            "SELECT '-- not a comment', \"/* nor this */\" FROM t"
        );
    }

    #[test]
    fn trailing_semicolon_is_removed_even_when_followed_by_a_comment() {
        assert_eq!(canonicalize("SELECT 1; -- done"), "SELECT 1");
        assert_eq!(canonicalize("SELECT 1 ; /* done */"), "SELECT 1");
    }

    #[test]
    fn statements_differing_only_in_comments_share_a_canonical_form() {
        assert_eq!(
            canonicalize("/* request_id=1 */ SELECT * FROM orders WHERE user_id = $1"),
            canonicalize("/* request_id=2 */ SELECT * FROM orders WHERE user_id = $1")
        );
    }

    #[test]
    fn select_after_a_leading_line_comment_is_classified_as_select() {
        // Regression: the line comment used to survive canonicalization
        // with its newline collapsed into a space, so the classifier
        // treated the whole statement as part of the comment.
        let canonical = canonicalize("-- busca usuário\nSELECT * FROM users WHERE id = $1");
        assert_eq!(classify_statement(&canonical), StatementKind::Select);
    }

    #[test]
    fn writable_cte_behind_a_line_comment_is_classified_as_not_select() {
        // Regression: the write-keyword scan used to stop at the comment,
        // hiding the DELETE and classifying the statement as a SELECT.
        let canonical =
            canonicalize("WITH d AS ( -- remove\n DELETE FROM t RETURNING id) SELECT * FROM d");
        assert_eq!(classify_statement(&canonical), StatementKind::NotSelect);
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
    fn grouping_key_lowercases_outside_quotes_only() {
        assert_eq!(
            grouping_key(
                r#"SELECT "MyCol" FROM Users WHERE Name = 'Ana' AND Id = $1"#,
                false
            ),
            r#"select "MyCol" from users where name = 'Ana' and id = $1"#
        );
        assert_eq!(
            grouping_key("SELECT 'O''Brien' FROM T", false),
            "select 'O''Brien' from t"
        );
    }

    #[test]
    fn grouping_key_normalizes_string_and_numeric_literals() {
        assert_eq!(
            grouping_key(
                "SELECT * FROM t WHERE a = 1 AND b = 'x y' AND c = 'O''Brien' AND d = 2.5",
                true
            ),
            "select * from t where a = ? and b = ? and c = ? and d = ?"
        );
        assert_eq!(
            grouping_key("SELECT 1e-5, .5, 0x1F, 10 LIMIT 20", true),
            "select ?, ?, ?, ? limit ?"
        );
    }

    #[test]
    fn grouping_key_keeps_digits_of_identifiers_and_placeholders() {
        assert_eq!(
            grouping_key(r#"SELECT t1.col_2, "Col 3" FROM t1 WHERE id = $1"#, true),
            r#"select t1.col_2, "Col 3" from t1 where id = $1"#
        );
    }

    #[test]
    fn grouping_key_keeps_operators_next_to_literals() {
        assert_eq!(
            grouping_key("SELECT a-1, b+2, -3 FROM t", true),
            "select a-?, b+?, -? from t"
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
