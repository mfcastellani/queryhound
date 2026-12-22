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
//! Statements are grouped by [`grouping_key`], derived from this canonical
//! form: additionally lowercased outside quotes (and, with
//! [`normalize_literals`](crate::QueryHoundConfig::normalize_literals), with
//! its literals replaced). Both functions are public so you can see how
//! QueryHound will group a statement, for example to write an ignore
//! pattern or to debug a grouping. See
//! [Statement canonicalization and grouping](crate::guide::detection#statement-canonicalization-and-grouping).

/// Produces the canonical form of a SQL statement: the form shown in
/// [`QueryGroup::canonical_statement`](crate::QueryGroup::canonical_statement)
/// and matched against ignore patterns.
///
/// Canonicalization:
///
/// - Trims leading and trailing ASCII whitespace.
/// - Removes `--` line comments and `/* ... */` block comments that appear
///   outside of quoted regions, treating each one as whitespace. Block
///   comments are not nested; an unterminated comment runs to the end of
///   the statement.
/// - Removes trailing semicolons (and any whitespace before them).
/// - Collapses runs of ASCII whitespace outside of quoted regions into a
///   single space.
/// - Preserves quoted regions verbatim, including any whitespace and any
///   comment-like text they contain: single-quoted string literals
///   (`'it''s'`), PostgreSQL escape strings (`E'it\'s'`), PostgreSQL
///   dollar-quoted strings (`$$...$$`, `$fn$...$fn$`), double-quoted
///   identifiers and backtick-quoted identifiers (``` `order` ```, as in
///   MySQL and SQLite).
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
    // ASCII only, like the whitespace collapsing below: trimming more would
    // make canonicalizing twice differ from canonicalizing once.
    let sql = sql.trim_ascii();

    let mut out = String::with_capacity(sql.len());
    let mut pending_space = false;
    // The last character consumed outside a quoted region, to tell where
    // an `E'...'` string or a dollar quote can start.
    let mut previous: Option<char> = None;
    let mut index = 0;

    while let Some(c) = sql[index..].chars().next() {
        if let Some((_, end)) = quoted_region(sql, index, previous) {
            flush_pending_space(&mut out, &mut pending_space);
            out.push_str(&sql[index..end]);
            previous = sql[..end].chars().next_back();
            index = end;
            continue;
        }

        let rest = &sql[index..];
        let comment_end = if rest.starts_with("--") {
            // Line comment: runs up to and including the next newline.
            Some(
                rest.find('\n')
                    .map_or(sql.len(), |offset| index + offset + 1),
            )
        } else {
            // Block comment: runs up to and including the next `*/`,
            // searched after the opening `/*`, so `/*/` does not close it.
            rest.strip_prefix("/*").map(|body| {
                body.find("*/")
                    .map_or(sql.len(), |offset| index + 2 + offset + 2)
            })
        };
        if let Some(end) = comment_end {
            if !out.is_empty() {
                pending_space = true;
            }
            previous = Some(' ');
            index = end;
            continue;
        }

        index += c.len_utf8();
        previous = Some(c);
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
    // All of them, so canonicalizing a canonical statement changes nothing.
    while out.ends_with(';') {
        out.pop();
        out.truncate(out.trim_ascii_end().len());
    }

    out
}

fn flush_pending_space(out: &mut String, pending_space: &mut bool) {
    if *pending_space {
        out.push(' ');
        *pending_space = false;
    }
}

/// What kind of quoted region [`quoted_region`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quoted {
    /// A string literal: `'...'`, `E'...'` or a dollar-quoted `$$...$$`.
    String,
    /// A quoted identifier: `"..."` or `` `...` ``.
    Identifier,
}

/// If a quoted region starts at byte `start` of `sql`, returns its kind and
/// the byte index just past its end (the end of `sql` if it is never
/// closed). `previous` is the character before `start`, outside any quoted
/// region.
///
/// Recognized regions:
///
/// - `'...'`, where `''` is an escaped quote;
/// - `E'...'` (PostgreSQL escape strings), where `\` also escapes the next
///   character, so `E'it\'s'` is one string;
/// - `"..."`, where `""` is an escaped quote;
/// - `` `...` ``, where a doubled backtick is an escaped backtick;
/// - `$$...$$` and `$tag$...$tag$` (PostgreSQL dollar quoting), with no
///   escapes at all. A tag cannot start with a digit, so `$1` is a
///   placeholder, not a dollar quote.
///
/// `E'` and `$` only start a region when they don't continue an identifier
/// (`type'`, `foo$bar$`).
fn quoted_region(sql: &str, start: usize, previous: Option<char>) -> Option<(Quoted, usize)> {
    let rest = &sql[start..];
    let continues_identifier = previous.is_some_and(is_identifier_char);
    let end = match rest.chars().next()? {
        '\'' => (Quoted::String, closing_quote_end(rest, 1, '\'', false)),
        '"' => (Quoted::Identifier, closing_quote_end(rest, 1, '"', false)),
        '`' => (Quoted::Identifier, closing_quote_end(rest, 1, '`', false)),
        'e' | 'E' if !continues_identifier && rest[1..].starts_with('\'') => {
            (Quoted::String, closing_quote_end(rest, 2, '\'', true))
        }
        '$' if !continues_identifier => {
            let tag = &rest[..dollar_tag_len(rest)?];
            let end = rest[tag.len()..]
                .find(tag)
                .map_or(rest.len(), |offset| tag.len() + offset + tag.len());
            (Quoted::String, end)
        }
        _ => return None,
    };
    Some((end.0, start + end.1))
}

/// The byte index in `rest` just past the `quote` that closes a region
/// whose content starts at byte `from`, or `rest.len()` if it is never
/// closed. A doubled `quote` is an escaped quote; with `backslash_escapes`,
/// a backslash escapes whatever character follows it.
fn closing_quote_end(rest: &str, from: usize, quote: char, backslash_escapes: bool) -> usize {
    let mut chars = rest[from..].char_indices().peekable();
    while let Some((offset, c)) = chars.next() {
        if backslash_escapes && c == '\\' {
            chars.next();
        } else if c == quote {
            if chars.peek().is_some_and(|&(_, next)| next == quote) {
                chars.next();
            } else {
                return from + offset + c.len_utf8();
            }
        }
    }
    rest.len()
}

/// If `rest` starts with a dollar-quote opening tag (`$$` or `$tag$`),
/// returns its length in bytes, both `$` included.
fn dollar_tag_len(rest: &str) -> Option<usize> {
    for (offset, c) in rest.char_indices().skip(1) {
        if c == '$' {
            return Some(offset + 1);
        }
        let valid = if offset == 1 {
            c.is_alphabetic() || c == '_'
        } else {
            c.is_alphanumeric() || c == '_'
        };
        if !valid {
            return None;
        }
    }
    None
}

/// Derives the key statements are grouped by from a SQL statement: the
/// value of [`QueryGroup::grouping_key`](crate::QueryGroup::grouping_key).
///
/// The statement is first [canonicalized](canonicalize). Then, outside
/// quoted regions, ASCII letters are lowercased, so `SELECT` and `select`
/// share a group. That is safe without a full SQL parser because the scan
/// already knows where quotes are: keywords are case-insensitive, and
/// unquoted identifiers are case-insensitive in PostgreSQL and SQLite.
/// String literals and quoted identifiers (`"..."`, `` `...` ``) are kept
/// verbatim.
///
/// With `normalize_literals` (see
/// [`QueryHoundConfig::normalize_literals`](crate::QueryHoundConfig::normalize_literals)):
///
/// - every string literal (`'...'`, `E'...'`, `$$...$$`) and every numeric
///   literal is replaced by `?`. Digits that are part of an identifier
///   (`t1`) or a placeholder (`$1`) are not literals;
/// - an `IN` list made only of literals and placeholders becomes
///   `in (...)`, whatever its length, so `IN ($1, $2)` and
///   `IN ($1, $2, $3)` share a group.
///
/// The exact key may change between QueryHound releases when grouping
/// improves, so don't store keys across upgrades (a
/// [`Baseline`](crate::Baseline) file may need regenerating).
///
/// # Examples
///
/// ```
/// use queryhound::fingerprint::grouping_key;
///
/// assert_eq!(
///     grouping_key("SELECT * FROM Users WHERE id = $1;", false),
///     "select * from users where id = $1"
/// );
/// assert_eq!(
///     grouping_key("SELECT * FROM users WHERE id IN (1, 2, 3) AND name = 'Ana'", true),
///     "select * from users where id in (...) and name = ?"
/// );
/// ```
pub fn grouping_key(sql: &str, normalize_literals: bool) -> String {
    grouping_key_of_canonical(&canonicalize(sql), normalize_literals)
}

/// [`grouping_key`] for a statement that is already canonical.
pub(crate) fn grouping_key_of_canonical(canonical: &str, normalize_literals: bool) -> String {
    let mut out = String::with_capacity(canonical.len());
    // The last character consumed outside a quoted region, to tell a
    // numeric literal (`= 1`) from digits inside an identifier or
    // placeholder, and where a quoted region can start.
    let mut previous: Option<char> = None;
    let mut index = 0;

    while let Some(c) = canonical[index..].chars().next() {
        if let Some((kind, end)) = quoted_region(canonical, index, previous) {
            let region = &canonical[index..end];
            if normalize_literals && kind == Quoted::String {
                out.push('?');
            } else if let Some(escape_string) = region.strip_prefix('E') {
                // The `E` prefix is a keyword-like marker: lowercase it like
                // any other unquoted letter.
                out.push('e');
                out.push_str(escape_string);
            } else {
                out.push_str(region);
            }
            previous = Some('\'');
            index = end;
            continue;
        }

        let after = &canonical[index + c.len_utf8()..];
        let starts_number = c.is_ascii_digit()
            || (c == '.'
                && after
                    .chars()
                    .next()
                    .is_some_and(|next| next.is_ascii_digit()));
        if normalize_literals && starts_number && !previous.is_some_and(is_identifier_char) {
            // Digits, a decimal point, an exponent (with its sign) and hex
            // digits all belong to the one literal.
            let mut last = c;
            let mut end = index + c.len_utf8();
            for next in after.chars() {
                let exponent_sign = matches!(next, '+' | '-') && matches!(last, 'e' | 'E');
                if next.is_ascii_alphanumeric() || next == '.' || next == '_' || exponent_sign {
                    last = next;
                    end += next.len_utf8();
                } else {
                    break;
                }
            }
            out.push('?');
            previous = Some('0');
            index = end;
            continue;
        }

        out.push(c.to_ascii_lowercase());
        previous = Some(c);
        index += c.len_utf8();
    }

    if normalize_literals {
        collapse_in_lists(&out)
    } else {
        out
    }
}

/// Replaces every `in (...)` list made only of `?` literals and
/// placeholders in a normalized grouping key with `in (...)`.
///
/// Runs on a key whose string literals are already `?`, so the only
/// quoted regions left are quoted identifiers, which are skipped.
fn collapse_in_lists(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut previous: Option<char> = None;
    let mut index = 0;

    while let Some(c) = key[index..].chars().next() {
        let rest = &key[index..];
        if c == '"' || c == '`' {
            let end = index + closing_quote_end(rest, 1, c, false);
            out.push_str(&key[index..end]);
            previous = Some(c);
            index = end;
            continue;
        }
        if rest.starts_with("in") && !previous.is_some_and(is_identifier_char) {
            if let Some(list_len) = placeholder_list_len(&rest[2..]) {
                out.push_str("in (...)");
                previous = Some(')');
                index += 2 + list_len;
                continue;
            }
        }
        out.push(c);
        previous = Some(c);
        index += c.len_utf8();
    }

    out
}

/// If `s` starts with an optional space and a parenthesized,
/// comma-separated list of `?`, `?N` or `$N` items, returns the list's
/// length in bytes, closing parenthesis included.
fn placeholder_list_len(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let skip_space = |at: usize| {
        if bytes.get(at) == Some(&b' ') {
            at + 1
        } else {
            at
        }
    };

    let mut at = skip_space(0);
    if bytes.get(at) != Some(&b'(') {
        return None;
    }
    at += 1;
    loop {
        at = skip_space(at);
        match bytes.get(at) {
            Some(b'?' | b'$') => at += 1,
            _ => return None,
        }
        let digits_start = at;
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        if bytes[digits_start - 1] == b'$' && at == digits_start {
            return None;
        }
        at = skip_space(at);
        match bytes.get(at) {
            Some(b',') => at += 1,
            Some(b')') => return Some(at + 1),
            _ => return None,
        }
    }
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

    let mut previous: Option<char> = None;
    let mut index = 0;

    while let Some(c) = sql[index..].chars().next() {
        if let Some((_, end)) = quoted_region(sql, index, previous) {
            previous = Some('\'');
            index = end;
            continue;
        }

        let rest = &sql[index..];
        if rest.starts_with("--") {
            match rest.find('\n') {
                Some(offset) => index += offset + 1,
                None => break,
            }
            previous = Some(' ');
            continue;
        }
        if let Some(body) = rest.strip_prefix("/*") {
            match body.find("*/") {
                Some(offset) => index += 2 + offset + 2,
                None => break,
            }
            previous = Some(' ');
            continue;
        }

        if c.is_ascii_alphabetic() {
            let word_len = rest
                .find(|next: char| !(next.is_ascii_alphanumeric() || next == '_'))
                .unwrap_or(rest.len());
            let word = &rest[..word_len];
            if KEYWORDS
                .iter()
                .any(|keyword| word.eq_ignore_ascii_case(keyword))
            {
                return true;
            }
            previous = word.chars().next_back();
            index += word_len;
            continue;
        }

        previous = Some(c);
        index += c.len_utf8();
    }

    false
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
    fn removes_every_trailing_semicolon_so_canonicalization_is_idempotent() {
        assert_eq!(canonicalize("SELECT 1;;"), "SELECT 1");
        assert_eq!(canonicalize("SELECT 1 ; ; -- done"), "SELECT 1");
        assert_eq!(canonicalize("$;;"), "$");
        // Found by fuzzing: a vertical tab is not ASCII whitespace in Rust,
        // so it must survive trimming like it survives collapsing.
        assert_eq!(canonicalize("1\u{b}/*;"), "1\u{b}");
        for sql in [
            "SELECT 1;;",
            "$;;",
            "SELECT ';' ;",
            "a /* x */ ; ;",
            "1\u{b}/*;",
        ] {
            let canonical = canonicalize(sql);
            assert_eq!(canonicalize(&canonical), canonical, "{sql:?}");
        }
    }

    #[test]
    fn preserves_backtick_quoted_identifiers() {
        assert_eq!(
            canonicalize("SELECT `My  Column` FROM `order` -- note\nWHERE `a``b` = ?"),
            "SELECT `My  Column` FROM `order` WHERE `a``b` = ?"
        );
        assert_eq!(
            canonicalize("SELECT `--not a comment`  FROM t"),
            "SELECT `--not a comment` FROM t"
        );
        assert_eq!(
            grouping_key("SELECT `Name` FROM `Users` WHERE id IN (?, ?)", true),
            "select `Name` from `Users` where id in (...)"
        );
        assert_eq!(
            classify_statement("WITH `delete` AS (SELECT 1) SELECT * FROM `delete`"),
            StatementKind::Select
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
    fn dollar_quoted_strings_are_preserved_verbatim() {
        assert_eq!(
            canonicalize("SELECT $$it's   -- not a comment$$,   $fn$ a  $$ b $fn$ FROM t"),
            "SELECT $$it's   -- not a comment$$, $fn$ a  $$ b $fn$ FROM t"
        );
        assert_eq!(
            canonicalize("SELECT $$never   closed"),
            "SELECT $$never   closed"
        );
    }

    #[test]
    fn placeholders_and_identifiers_with_dollars_are_not_dollar_quotes() {
        assert_eq!(
            canonicalize("SELECT * FROM t WHERE a = $1   AND b = $2"),
            "SELECT * FROM t WHERE a = $1 AND b = $2"
        );
        assert_eq!(
            canonicalize("SELECT foo$bar$   FROM t WHERE c = $name"),
            "SELECT foo$bar$ FROM t WHERE c = $name"
        );
    }

    #[test]
    fn escape_strings_honor_backslash_escapes() {
        assert_eq!(
            canonicalize(r"SELECT E'it\'s   here'   FROM t"),
            r"SELECT E'it\'s   here' FROM t"
        );
        assert_eq!(
            canonicalize(r"SELECT e'\\'   FROM t"),
            r"SELECT e'\\' FROM t",
            "an escaped backslash does not escape the closing quote"
        );
        assert_eq!(
            canonicalize("SELECT type'x'   FROM t"),
            "SELECT type'x' FROM t",
            "an identifier ending in e does not start an escape string"
        );
    }

    #[test]
    fn plain_strings_keep_backslashes_literal() {
        // Standard-conforming strings: a backslash is an ordinary
        // character, so this string ends right after it.
        assert_eq!(
            canonicalize(r"SELECT 'C:\'   ,   'x'"),
            r"SELECT 'C:\' , 'x'"
        );
    }

    #[test]
    fn grouping_key_handles_dollar_quotes_and_escape_strings() {
        assert_eq!(
            grouping_key("SELECT $$A B$$, E'X\\'Y' FROM T", false),
            "select $$A B$$, e'X\\'Y' from t"
        );
        assert_eq!(
            grouping_key("SELECT $$A B$$, E'X\\'Y', $1 FROM T", true),
            "select ?, ?, $1 from t"
        );
    }

    #[test]
    fn grouping_key_collapses_in_lists_when_normalizing() {
        assert_eq!(
            grouping_key("SELECT * FROM t WHERE id IN ($1, $2, $3)", true),
            "select * from t where id in (...)"
        );
        assert_eq!(
            grouping_key("SELECT * FROM t WHERE id IN (?)", true),
            grouping_key("SELECT * FROM t WHERE id in (?,?, ?)", true)
        );
        assert_eq!(
            grouping_key("SELECT * FROM t WHERE id IN (1, 2) AND k IN ('a')", true),
            "select * from t where id in (...) and k in (...)"
        );
        assert_eq!(
            grouping_key("SELECT * FROM t WHERE id IN ($1, $2)", false),
            "select * from t where id in ($1, $2)",
            "only with normalize_literals"
        );
    }

    #[test]
    fn grouping_key_leaves_other_lists_alone() {
        assert_eq!(
            grouping_key("SELECT * FROM t WHERE id IN (SELECT id FROM u)", true),
            "select * from t where id in (select id from u)"
        );
        assert_eq!(
            grouping_key("SELECT * FROM t WHERE (a, b) IN (($1, $2))", true),
            "select * from t where (a, b) in (($1, $2))"
        );
        assert_eq!(
            grouping_key("INSERT INTO t VALUES ($1, $2)", true),
            "insert into t values ($1, $2)"
        );
        assert_eq!(
            grouping_key(r#"SELECT "join (?)", login(?) FROM t"#, true),
            r#"select "join (?)", login(?) from t"#,
            "IN must be a whole word outside quotes"
        );
    }

    #[test]
    fn writable_cte_detection_skips_dollar_quoted_text() {
        let canonical = canonicalize("WITH a AS (SELECT $$delete me$$ AS note) SELECT * FROM a");
        assert_eq!(classify_statement(&canonical), StatementKind::Select);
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
