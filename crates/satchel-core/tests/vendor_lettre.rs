//! The vendored lettre fork has to stay accountable to its upstream.
//!
//! `[patch.crates-io]` freezes the SMTP library: `cargo update` does not touch
//! a patched path, and `cargo audit` only reports advisories, not correctness
//! fixes. Address parsing and header encoding are exactly where such fixes land,
//! so something has to notice when upstream moves on.
//!
//! These are the local invariants. The upstream comparison lives in
//! `scripts/advisories.mjs`, which lists a newer release in the weekly
//! dependency-advisories issue.

use std::path::{Path, PathBuf};

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

fn read(relative: &str) -> String {
    let path = repository_root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path:?}: {err}"))
}

/// `version = "…"` from the `[package]` section of the vendored manifest.
fn pinned_version() -> String {
    let manifest = read("vendor/lettre/Cargo.toml");
    manifest
        .lines()
        .skip_while(|line| line.trim() != "[package]")
        .find_map(|line| line.trim().strip_prefix("version = "))
        .map(|value| value.trim().trim_matches('"').to_string())
        .expect("vendored lettre has a version")
}

/// The version `SATCHEL_PATCH.md` claims the fork is based on.
fn documented_version() -> String {
    let patch = read("vendor/lettre/SATCHEL_PATCH.md");
    patch
        .split_whitespace()
        .skip_while(|word| *word != "Lettre")
        .nth(1)
        .map(|word| word.trim_end_matches(['.', ',']).to_string())
        .expect("SATCHEL_PATCH.md names the vendored version")
}

/// The documentation and the manifest have to name the same release, or the
/// record of what was reviewed is worthless.
#[test]
fn the_documented_version_is_the_pinned_one() {
    assert_eq!(
        documented_version(),
        pinned_version(),
        "SATCHEL_PATCH.md and vendor/lettre/Cargo.toml disagree about the version"
    );
}

/// The patch note has to name every file that deviates, so the next diff has
/// something to compare against.
#[test]
fn the_patch_note_records_the_deviating_files() {
    let patch = read("vendor/lettre/SATCHEL_PATCH.md");
    for expected in [
        "src/transport/smtp/client/net.rs",
        "src/transport/smtp/client/async_net.rs",
        "src/transport/smtp/error.rs",
        "Cargo.toml",
        "rustls/rustls-platform-verifier",
    ] {
        assert!(
            patch.contains(expected),
            "SATCHEL_PATCH.md no longer mentions {expected}"
        );
    }
}

/// The fork only takes effect through the patch table; without it the vendor
/// tree is dead weight, and its SMTP changes no longer reach Satchel.
#[test]
fn the_workspace_still_patches_lettre_to_the_vendor_tree() {
    let manifest = read("Cargo.toml");
    assert!(
        manifest.contains(r#"lettre = { path = "vendor/lettre" }"#),
        "[patch.crates-io] no longer points at vendor/lettre"
    );
}
