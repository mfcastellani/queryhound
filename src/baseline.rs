//! Baselines: known probable N+1 queries that should not fail a test.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::report::{QueryReport, QueryViolation};

/// The first line of every file [`Baseline`] writes.
const HEADER: &str = "# queryhound baseline v1\n# One known probable N+1 query per line: <scope name><TAB><grouping key>.\n";

/// A set of known probable N+1 queries, so a test suite can fail only on
/// *new* ones while the old ones are fixed over time.
///
/// Each entry is a scope name and a
/// [`grouping_key`](crate::QueryGroup::grouping_key).
/// [`QueryReport::apply_baseline`] moves every
/// [`RepeatedSelect`](QueryViolation::RepeatedSelect) whose scope and key
/// are in the baseline from [`violations`](QueryReport::violations) to
/// [`baselined`](QueryReport::baselined), so they no longer make the report
/// unclean. Other kinds of violation are never baselined: a query budget
/// is already an explicit, per-scope expectation.
///
/// Baselines are stored as plain text, one entry per line, sorted, so they
/// diff well in code review. Generate one by running your tests with
/// [`append_report`](Self::append_report) instead of asserting; see
/// [Baselines](crate::guide::detection#baselines).
///
/// The grouping key may change between QueryHound releases, so regenerate
/// the baseline after upgrading if known queries start failing again.
///
/// # Examples
///
/// ```
/// use queryhound::Baseline;
///
/// let baseline = Baseline::parse(
///     "list users\tselect * from orders where user_id = $1\n",
/// )
/// .unwrap();
/// assert!(baseline.contains("list users", "select * from orders where user_id = $1"));
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Baseline {
    /// Grouping keys by scope name.
    entries: BTreeMap<String, BTreeSet<String>>,
}

/// An error reading or writing a [`Baseline`].
///
/// Marked `#[non_exhaustive]`: future releases may add new variants.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BaselineError {
    /// The baseline file could not be read or written.
    #[error("cannot access baseline file {}: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// The underlying error.
        source: io::Error,
    },
    /// A line of the baseline text is malformed.
    #[error("invalid baseline line {line}: {message}")]
    Parse {
        /// The 1-based line number.
        line: usize,
        /// What is wrong with it.
        message: String,
    },
}

impl Baseline {
    /// An empty baseline.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses a baseline from the text format [`Display`](fmt::Display)
    /// writes. Empty lines and lines starting with `#` are ignored;
    /// duplicate entries are merged.
    ///
    /// # Errors
    ///
    /// Returns [`BaselineError::Parse`] for a line without a tab separator
    /// or with an invalid escape sequence.
    pub fn parse(text: &str) -> Result<Self, BaselineError> {
        let mut baseline = Self::new();
        for (index, line) in text.lines().enumerate() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parse_error = |message: &str| BaselineError::Parse {
                line: index + 1,
                message: message.to_owned(),
            };
            let (scope_name, grouping_key) = line
                .split_once('\t')
                .ok_or_else(|| parse_error("expected <scope name><TAB><grouping key>"))?;
            let scope_name = unescape(scope_name).ok_or_else(|| parse_error("invalid escape"))?;
            let grouping_key =
                unescape(grouping_key).ok_or_else(|| parse_error("invalid escape"))?;
            baseline.insert(scope_name, grouping_key);
        }
        Ok(baseline)
    }

    /// Reads a baseline file. A file that does not exist is an empty
    /// baseline, so a test suite works before any baseline was generated.
    ///
    /// # Errors
    ///
    /// Returns [`BaselineError::Io`] if the file exists but cannot be read,
    /// or [`BaselineError::Parse`] if it is malformed.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, BaselineError> {
        let path = path.as_ref();
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::new()),
            Err(source) => Err(BaselineError::Io {
                path: path.to_owned(),
                source,
            }),
        }
    }

    /// Writes this baseline to `path`, replacing the file.
    ///
    /// # Errors
    ///
    /// Returns [`BaselineError::Io`] if the file cannot be written.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), BaselineError> {
        let path = path.as_ref();
        fs::write(path, self.to_string()).map_err(|source| BaselineError::Io {
            path: path.to_owned(),
            source,
        })
    }

    /// Appends the report's repeated `SELECT`s, including ones already
    /// [baselined](QueryReport::baselined), to the baseline file at `path`,
    /// creating it if needed.
    ///
    /// Each call is a single append, so tests running in parallel threads
    /// or processes can all call it on the same file; duplicates are
    /// merged when the file is next [loaded](Self::load). Load and
    /// [save](Self::save) it once afterwards to sort and deduplicate it.
    ///
    /// # Errors
    ///
    /// Returns [`BaselineError::Io`] if the file cannot be written.
    pub fn append_report(
        path: impl AsRef<Path>,
        report: &QueryReport,
    ) -> Result<(), BaselineError> {
        let path = path.as_ref();
        let io_error = |source| BaselineError::Io {
            path: path.to_owned(),
            source,
        };
        let mut lines = String::new();
        for (scope_name, grouping_key) in repeated_selects(report) {
            write_entry(&mut lines, scope_name, grouping_key);
        }
        if lines.is_empty() {
            return Ok(());
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(io_error)?;
        if file.metadata().map_err(io_error)?.len() == 0 {
            lines.insert_str(0, HEADER);
        }
        file.write_all(lines.as_bytes()).map_err(io_error)
    }

    /// Adds the report's repeated `SELECT`s, including ones already
    /// [baselined](QueryReport::baselined). Returns how many entries were
    /// new.
    pub fn insert_report(&mut self, report: &QueryReport) -> usize {
        repeated_selects(report)
            .filter(|(scope_name, grouping_key)| self.insert(*scope_name, *grouping_key))
            .count()
    }

    /// Adds one entry. Returns `false` if it was already present.
    pub fn insert(
        &mut self,
        scope_name: impl Into<String>,
        grouping_key: impl Into<String>,
    ) -> bool {
        self.entries
            .entry(scope_name.into())
            .or_default()
            .insert(grouping_key.into())
    }

    /// Whether the baseline knows the statement with this grouping key in
    /// the scope with this name.
    pub fn contains(&self, scope_name: &str, grouping_key: &str) -> bool {
        self.entries
            .get(scope_name)
            .is_some_and(|keys| keys.contains(grouping_key))
    }

    /// The entries, as `(scope name, grouping key)`, sorted.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .flat_map(|(scope, keys)| keys.iter().map(move |key| (scope.as_str(), key.as_str())))
    }

    /// How many entries the baseline has.
    pub fn len(&self) -> usize {
        self.entries.values().map(BTreeSet::len).sum()
    }

    /// Whether the baseline has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Writes the text format [`Baseline::parse`] reads: a comment header,
/// then one sorted entry per line.
impl fmt::Display for Baseline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut text = String::from(HEADER);
        for (scope_name, grouping_key) in self.iter() {
            write_entry(&mut text, scope_name, grouping_key);
        }
        f.write_str(&text)
    }
}

impl QueryReport {
    /// Moves every [`RepeatedSelect`](QueryViolation::RepeatedSelect) that
    /// `baseline` knows about from [`violations`](Self::violations) to
    /// [`baselined`](Self::baselined), so only new probable N+1 queries
    /// make the report unclean.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use queryhound::Baseline;
    /// # async fn run(queryhound: queryhound::QueryHound) -> Result<(), queryhound::BaselineError> {
    /// let baseline = Baseline::load("tests/queryhound-baseline.txt")?;
    ///
    /// let scoped = queryhound.scope("list users").run(async {}).await;
    /// scoped.report.apply_baseline(&baseline).assert_clean();
    /// # Ok(())
    /// # }
    /// ```
    pub fn apply_baseline(mut self, baseline: &Baseline) -> Self {
        let (known, new): (Vec<_>, Vec<_>) =
            self.violations
                .into_iter()
                .partition(|violation| match violation {
                    QueryViolation::RepeatedSelect { grouping_key, .. } => {
                        baseline.contains(&self.scope_name, grouping_key)
                    }
                    _ => false,
                });
        self.violations = new;
        self.baselined.extend(known);
        self
    }
}

/// The `(scope name, grouping key)` of every repeated `SELECT` in the
/// report, baselined or not.
fn repeated_selects(report: &QueryReport) -> impl Iterator<Item = (&str, &str)> {
    report
        .violations
        .iter()
        .chain(&report.baselined)
        .filter_map(move |violation| match violation {
            QueryViolation::RepeatedSelect { grouping_key, .. } => {
                Some((report.scope_name.as_str(), grouping_key.as_str()))
            }
            _ => None,
        })
}

fn write_entry(out: &mut String, scope_name: &str, grouping_key: &str) {
    escape_into(out, scope_name);
    out.push('\t');
    escape_into(out, grouping_key);
    out.push('\n');
}

/// Escapes the characters that would break the line format: backslash,
/// tab, newline and carriage return.
fn escape_into(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
}

fn unescape(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match chars.next()? {
            '\\' => '\\',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            _ => return None,
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::tests::{clean_report, repeated};

    fn dirty_report() -> QueryReport {
        let mut report = clean_report();
        report.violations.push(repeated("SELECT 1", 4));
        report.violations.push(repeated("SELECT 2", 5));
        report.violations.push(QueryViolation::QueryBudgetExceeded {
            queries: 9,
            budget: 1,
        });
        report
    }

    #[test]
    fn apply_baseline_moves_only_known_repeated_selects() {
        let mut baseline = Baseline::new();
        baseline.insert("example", "select 1");
        baseline.insert("other scope", "select 2");

        let report = dirty_report().apply_baseline(&baseline);
        assert_eq!(report.baselined, vec![repeated("SELECT 1", 4)]);
        assert_eq!(report.violations.len(), 2, "{:?}", report.violations);
        assert!(!report.is_clean());
    }

    #[test]
    fn a_report_whose_violations_are_all_known_is_clean() {
        let mut report = clean_report();
        report.violations.push(repeated("SELECT 1", 4));
        let mut baseline = Baseline::new();
        assert_eq!(baseline.insert_report(&report), 1);
        assert_eq!(baseline.insert_report(&report), 0, "already known");
        report.apply_baseline(&baseline).assert_clean();
    }

    #[test]
    fn text_round_trips_with_escapes_and_is_sorted() {
        let mut baseline = Baseline::new();
        baseline.insert("zeta", "select 'a\tb\nc\\d'");
        baseline.insert("alpha", "select 1");
        let text = baseline.to_string();
        assert!(text.starts_with("# queryhound baseline v1\n"));
        assert!(text.contains("alpha\tselect 1\nzeta\tselect 'a\\tb\\nc\\\\d'\n"));
        assert_eq!(Baseline::parse(&text).unwrap(), baseline);
    }

    #[test]
    fn parse_ignores_comments_blank_lines_and_duplicates() {
        let baseline =
            Baseline::parse("# comment\n\nscope\tselect 1\r\nscope\tselect 1\n").unwrap();
        assert_eq!(baseline.len(), 1);
        assert_eq!(baseline.iter().next(), Some(("scope", "select 1")));
    }

    #[test]
    fn parse_reports_malformed_lines() {
        match Baseline::parse("# header\nno tab here\n") {
            Err(BaselineError::Parse { line: 2, .. }) => {}
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            Baseline::parse("scope\tbad \\x escape"),
            Err(BaselineError::Parse { line: 1, .. })
        ));
    }

    #[test]
    fn files_can_be_appended_loaded_and_saved() {
        let dir =
            std::env::temp_dir().join(format!("queryhound-baseline-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("baseline.txt");
        let _ = fs::remove_file(&path);

        assert!(
            Baseline::load(&path).unwrap().is_empty(),
            "missing is empty"
        );
        Baseline::append_report(&path, &clean_report()).unwrap();
        assert!(!path.exists(), "nothing to append, no file created");

        Baseline::append_report(&path, &dirty_report()).unwrap();
        Baseline::append_report(&path, &dirty_report()).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("# queryhound baseline v1").count(), 1);

        let baseline = Baseline::load(&path).unwrap();
        assert_eq!(baseline.len(), 2);
        baseline.save(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), baseline.to_string());

        fs::remove_dir_all(&dir).unwrap();
    }
}
