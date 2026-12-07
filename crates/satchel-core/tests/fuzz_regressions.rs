//! Replays every crash the fuzz targets once found (`fuzz/regressions/`).

use satchel_core::email::calendar::{extract_ics_block, parse_invite};
use std::path::PathBuf;

fn inputs(target: &str) -> Vec<(PathBuf, Vec<u8>)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/regressions").join(target);
    let mut found: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    found.sort();
    assert!(!found.is_empty(), "no regression inputs in {}", dir.display());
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
