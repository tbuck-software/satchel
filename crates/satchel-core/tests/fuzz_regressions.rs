//! Replays every crash the fuzz targets once found (`fuzz/regressions/`).

use satchel_core::email::calendar::{extract_ics_block, parse_invite};
use satchel_core::email::sanitizer::{sanitize_email_html, sanitizer_invariant_violation};
use std::path::PathBuf;

fn inputs(target: &str) -> Vec<(PathBuf, Vec<u8>)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fuzz/regressions")
        .join(target);
    let mut found: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    found.sort();
    assert!(
        !found.is_empty(),
        "no regression inputs in {}",
        dir.display()
    );
    found
}

#[test]
fn ics_crashes_no_longer_panic() {
    for (path, bytes) in inputs("ics") {
        let input = String::from_utf8_lossy(&bytes);
        let _ = parse_invite(&input);
        if let Some(block) = extract_ics_block(Some(&input), Some(&input)) {
            let _ = parse_invite(&block);
        }
        eprintln!("replayed {}", path.display());
    }
}

/// The sanitizer reads `javas\x17cript:` as a scheme and drops the link; a
/// browser does not (only tab, LF and CR vanish inside a URL), so the plain
/// sanitizer may keep it as a relative reference. Neither is a script URL.
#[test]
fn sanitizer_crashes_no_longer_trip_the_fuzz_invariants() {
    for (path, bytes) in inputs("sanitizer") {
        let input = String::from_utf8_lossy(&bytes);
        assert_eq!(
            sanitizer_invariant_violation(&input),
            None,
            "{}",
            path.display()
        );
        if path
            .file_name()
            .is_some_and(|name| name == "c0-control-in-javascript-scheme.html")
        {
            let email = sanitize_email_html(&input);
            assert!(!email.contains("href"), "{email:?}");
        }
    }
}
