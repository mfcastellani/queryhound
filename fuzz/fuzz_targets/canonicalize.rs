//! Canonicalization and grouping must never panic, and must keep their
//! documented guarantees, whatever the statement text.

#![no_main]

use libfuzzer_sys::fuzz_target;
use queryhound::fingerprint::{canonicalize, grouping_key};

fuzz_target!(|sql: &str| {
    let canonical = canonicalize(sql);

    // Canonicalization only removes text, or replaces a comment or a run
    // of whitespace with one space.
    assert!(canonical.len() <= sql.len());
    assert!(!canonical.starts_with(|c: char| c.is_ascii_whitespace()));
    assert!(!canonical.ends_with(|c: char| c.is_ascii_whitespace()));
    // Canonicalizing twice changes nothing, so the canonical statements in
    // reports group exactly like the statements they came from.
    assert_eq!(canonicalize(&canonical), canonical);

    // Without literal normalization, the grouping key only lowercases ASCII
    // letters outside quotes.
    let key = grouping_key(sql, false);
    assert_eq!(key.len(), canonical.len());
    assert!(key.eq_ignore_ascii_case(&canonical));

    // Grouping a statement and grouping its canonical form agree: QueryHound
    // groups by the canonical form.
    assert_eq!(grouping_key(&canonical, false), key);
    assert_eq!(grouping_key(&canonical, true), grouping_key(sql, true));
});
