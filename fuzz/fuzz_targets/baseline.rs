//! Parsing a baseline file must never panic, and whatever parses must
//! survive a save/parse round trip unchanged.

#![no_main]

use libfuzzer_sys::fuzz_target;
use queryhound::Baseline;

fuzz_target!(|text: &str| {
    if let Ok(baseline) = Baseline::parse(text) {
        let saved = baseline.to_string();
        let reparsed = Baseline::parse(&saved).expect("a saved baseline parses");
        assert_eq!(reparsed, baseline);
    }
});
