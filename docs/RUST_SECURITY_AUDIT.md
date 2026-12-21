# Rust dependency audit

`scripts/advisories.mjs` runs `cargo audit` on the root and fuzzing lockfiles,
including platform and plugin build dependencies, and `pnpm audit` (moderate and
up) on the frontend. What fails depends on who is asking:

- A pull request that changes dependencies fails only on advisories it adds
  against its base (`gate`, security-audit.yml; `make ci-local` runs it against
  `origin/main`). An advisory published against code already on `main` is a
  warning there, not a failure.
- A release fails on vulnerabilities in what it ships (`release`, release.yml):
  crates in the default-feature graph of a release target (macOS, Linux,
  Windows, Android, iOS) and production npm packages. The `plugins` feature,
  the fuzz workspace and npm dev dependencies do not ship.
- Every Monday and after each dependency change on `main`, `report --issue`
  keeps one open issue labelled `dependency-advisories` current: every
  vulnerability and unsound advisory, where it ships, vendored forks with a
  newer upstream release (`TRACKED_FORKS`), and a comment for each new row.
  The issue closes itself once the list is empty.

The RustSec exceptions in `.cargo/audit.toml` apply in all three. Their review deadlines
(`scripts/check-rust-audit-exceptions.py`) still fail the weekly run and
releases once they lapse. Dependabot security updates open fix PRs for
GitHub's advisories; vendored crates have to be updated by hand.

OpenSSL 0.10.81 replaces the old 0.10.73 pin in the core,
and both lockfiles use it. This includes the buffer-sizing fixes through
[GHSA-phqj-4mhp-q6mq](https://github.com/rust-openssl/rust-openssl/security/advisories/GHSA-phqj-4mhp-q6mq).
Serde-with 3.21.0 fixes
[GHSA-7gcf-g7xr-8hxj](https://github.com/jonasbb/serde_with/security/advisories/GHSA-7gcf-g7xr-8hxj).

The obsolete standalone S/MIME harness was removed after the Core split.
Its RSA-OAEP/SHA-256 interoperability regression is covered by
`utils::smime_engine::tests::in_process_reads_rsa_oaep_envelopes` in the normal
Core test suite.

## Temporary exception: RUSTSEC-2023-0071

[`RUSTSEC-2023-0071`](https://rustsec.org/advisories/RUSTSEC-2023-0071.html)
reports a timing side channel in `rsa` 0.9.10 private-key operations. The package
is pulled in by `pgp` for OpenPGP support and by the unused `sqlx-mysql`
dependency. Satchel does use OpenPGP private-key decryption when the user opens
an encrypted message, so this is a real code path. The advisory has
no patched version as of 2026-09-26. Removing `rsa` would remove existing
OpenPGP support.

The reported attack requires an attacker to submit many chosen ciphertexts and
measure private-key operation times over a network. Satchel decrypts cached
mail on the user's device when the user opens it; the sender does not receive
individual decryption timing responses. This limits the remote timing channel,
though it does not prove the implementation safe against a local observer.

The patched release exists: `rsa` 0.10.0 (2026-11-08) moves to `crypto-bigint`
0.7 and the constant-time measures from `draft-irtf-cfrg-rsa-guidance`. It is
not reachable from here. `rsa` 0.10 needs `digest` 0.11, `signature` 3 and
`rand_core` 0.10, while `pgp` 0.21.1 (the latest release, 2026-11-11) still
requires `rsa` ^0.9.10 together with `digest` 0.10 and `signature` 2, and
upstream main is unchanged (rpgp pull request 573, "Adopt RustCrypto new
releases", is open). Moving to `pgp` 0.21 (Dependabot PR 161) therefore does not clear the
advisory; only a `pgp` release built on the new RustCrypto generation does.
Removing `rsa` would remove RSA OpenPGP support, and a patched fork of `pgp`
would take on maintenance for a path the analysis below rates as low risk.

Where `rsa` private-key operations run, checked on 2026-12-07:

- `RpgpEngine::decrypt_with_private_key`, reached through
  `decrypt_message_with_unlocked_keys` (`src-tauri/src/commands/pgp.rs`) when
  a received message is mapped for display and a key is unlocked (RSA PKCS#1
  v1.5 session-key decryption).
- `RpgpEngine::sign_detached` (`src-tauri/src/sync/outbox.rs`) for outgoing
  mail signed with an RSA key.
- Self-certifications made with an RSA primary key: generating an RSA key and
  changing its expiry (`sign_certification` in `utils/pgp_engine.rs`).
- Nothing else. S/MIME uses OpenSSL, and verification, encryption and
  public-key import use public values only.

The Marvin attack needs many chosen ciphertexts and a timing or
padding-validity oracle for each. Here the sender cannot observe decryption:
nothing is decrypted without an unlocked key and a message being displayed,
the outcome is shown only on the user's screen, and no code path sends the
result or its timing back to the sender. A person who replies by hand leaks at
human speed and low volume. Signing and self-certification involve no
attacker-chosen input. A local observer who can time the process is not ruled
out; this analysis does not claim it is. Satchel's default
key type is Ed25519/Curve25519, so the affected path is limited to imported or
explicitly selected RSA keys. The risk is accepted and judged low.

`.cargo/audit.toml` ignores `RUSTSEC-2023-0071`. The audit workflow fails
after 2027-03-31 UTC while the exception remains (extended from 2026-12-31;
the deadline is enforced in `scripts/check-rust-audit-exceptions.py`). Review
earlier when `pgp` publishes a release on `rsa` 0.10 or rpgp pull request 573 merges, then
bump `pgp`, remove the exception only when both lockfile scans (root and `fuzz/`)
pass without it, and rerun the OpenPGP interoperability tests.
`rsa` 0.9 also appears in both lockfiles through `sqlx-mysql` 0.8.6, a
dependency of `sqlx`/`sqlx-macros-core` that no sqlx feature of ours enables
(Satchel uses SQLite only) but that Cargo still records; no feature flag
removes it, so the lockfile scan keeps reporting `rsa` until sqlx drops it.
The weekly workflow still reports other advisories.

## Temporary exception: RUSTSEC-2026-0387

[`RUSTSEC-2026-0387`](https://rustsec.org/advisories/RUSTSEC-2026-0387.html)
reports timing variability in `crypto-bigint` operations intended to be
constant-time. Satchel resolves 0.5.5 through `pgp` 0.20.0, both directly through
`cx448` and through `elliptic-curve` 0.13.8 and its curve/signature crates.
Secret-dependent timing or microarchitectural observations may expose
cryptographic secrets; exploitability depends on the operation, compiler,
CPU and observer. This exception accepts that unresolved risk.

The in-process `RpgpEngine` is the default on desktop and mobile. Its
`decrypt_with_private_key` and `sign_detached` methods in
`crates/satchel-core/src/utils/pgp_engine.rs` accept imported keys, so the
exposure is broader than Satchel's key-generation choices:

- Imported NIST P-256, P-384 and P-521 ECDH keys reach the affected dependency
  during private-key session-key decryption through `p256`, `p384`, `p521`
  and `elliptic-curve`. Outgoing ECDSA signing with P-256 or secp256k1 keys
  reaches it through `p256`, `k256` and `ecdsa`. Satchel selects SHA-256,
  so `pgp` rejects outgoing P-384 and P-521 signatures before signing because
  those require at least 384-bit and 512-bit digests respectively. Importing
  and unlocking those secret keys still reaches their curve arithmetic.
- Imported X448 decryption keys reach `cx448`. Ed448 also uses `cx448` for
  signing and verification, but Satchel's outgoing detached signatures select
  SHA-256, which `pgp` rejects for Ed448 before signing because it requires at
  least a 512-bit hash. Importing/unlocking an Ed448 secret key still constructs
  its public key through `cx448`; this is not a claim that Ed448 secret-key
  arithmetic is unreachable.
- Signature and certificate verification on these curves uses public values.
  Outgoing encryption to NIST ECDH or X448 recipients also uses secret ephemeral
  scalars, even though it does not use the sender's long-term private key.
- Satchel generates Ed25519/Curve25519 keys by default, or RSA when selected.
  The Ed25519 and X25519 arithmetic uses the Dalek crates rather than
  `crypto-bigint`; selecting these defaults does not eliminate the imported-key
  paths. RSA has the separate exception above. The optional GnuPG engine
  delegates signing and decryption to GnuPG instead of these Rust operations.

Private-key decryption runs on cached mail when the user requests it; signing
runs locally while preparing outgoing mail. A remote sender can supply ciphertexts, but Satchel does not return
per-operation decryption timings over the mail transport. This limits that
remote observation channel. It does not establish constant-time execution or
exclude local timing/cache observations, nor does it prove that an observer of
outgoing messages cannot obtain useful aggregate timing information. No
end-to-end exploitability assessment has established these paths safe.

The patched release is `crypto-bigint` 0.7.9 or later (0.7.6 first carried the
fix, but 0.7.6 to 0.7.8 were yanked). As of 2026-12-07, even
`pgp` 0.21.1 still requires `elliptic-curve` ^0.13, whose `crypto-bigint`
requirement cannot select 0.7.6. A `pgp` version bump alone cannot fix the graph,
and forcing a semver-incompatible arithmetic crate is not a safe substitution.
The owner approved this temporary exception to preserve OpenPGP support.

`.cargo/audit.toml` ignores `RUSTSEC-2026-0387` for both lockfile scans.
`scripts/check-rust-audit-exceptions.py` allows it through 2027-03-31 UTC and
fails from 2027-04-01 UTC while it remains configured, using the same deadline
mechanism as the RSA exception. Review when `pgp`, `elliptic-curve` or `cx448`
ships compatible fixes. Remove the ignore and its deadline entry as soon as
both lockfiles can resolve only patched versions, then rerun both audits and
the OpenPGP interoperability tests.

## Temporary exception: RUSTSEC-2026-0620

[`RUSTSEC-2026-0620`](https://rustsec.org/advisories/RUSTSEC-2026-0620.html)
reports wrong scalar multiplication results in the AVX-512 backend of
`curve25519-dalek`, fixed in 5.1.0. Both lockfiles resolve 4.1.3 through
`pgp` 0.20.0 (directly and via `ed25519-dalek` 2 and `x25519-dalek` 2) and
through `spake2` 0.4. As of 2026-12-04, even `pgp` 0.21.1 requires
`curve25519-dalek` ^4.1.3, and `spake2` has only a 0.5 pre-release on 5.x, so
no compatible patched graph exists.

In 4.1.3 the AVX-512 backend is compiled only when the build script detects a
nightly `rustc` (`cfg(nightly)`). Every shipped binary builds with the stable
toolchain pinned in `rust-toolchain.toml`, which selects the unaffected AVX2 or
serial backend. The fuzz workspace builds on nightly and does contain the
affected backend; it is not shipped.

`.cargo/audit.toml` ignores the advisory for both lockfile scans.
`scripts/check-rust-audit-exceptions.py` allows it through 2027-03-31 UTC and
fails earlier if `rust-toolchain.toml` moves to a nightly channel. Remove the
ignore once `pgp` and `spake2` accept `curve25519-dalek` 5.1.

## Remaining audit warnings

The 2026-11-19 scans pass with the temporary exceptions above. The root
lockfile reports twelve warnings and the fuzz lockfile six.

- Both lockfiles contain maintenance advisories for `chrono`, `chrono-tz`,
  `pin-utils`, `zbus_names`, `zvariant` and `zvariant_derive`. The root
  lockfile includes two versions of each of the last three crates.
- The root lockfile also contains the unmaintained `proc-macro-error` and
  the yanked `async-executor` 1.14.0.
- `glib` 0.18.5 has an unsoundness advisory in the Linux GTK stack used by
  Tauri: RUSTSEC-2024-0429, Dependabot GHSA-wrw7-89jp-8q8g, fixed in 0.20.
  `gtk` 0.18 (gtk3-rs, archived) requires `glib` ^0.18, and Tauri 2, wry,
  tao and muda need that GTK 3 stack on Linux, so no compatible fix exists.
  The unsound code is `VariantStrIter`, reached only through
  `Variant::array_iter_str`; Satchel does not depend on `glib` directly, and
  none of the crates between it and Tauri call that method. The Dependabot
  alert is dismissed as tolerable risk; recheck when Tauri moves to GTK 4.

These are upstream dependency paths. Recheck them on each lockfile update and
remove the warnings by updating their parents when compatible releases exist.

## Wasmtime and vendored dependencies

The desktop plugin runtime uses Wasmtime and wasmtime-wasi 48.0.12. This
release fixes RUSTSEC-2026-0691, RUSTSEC-2026-0692 and RUSTSEC-2026-0693
and retains the fixes for RUSTSEC-2026-0587, RUSTSEC-2026-0566,
RUSTSEC-2026-0567, RUSTSEC-2026-0569, RUSTSEC-2026-0571 and
RUSTSEC-2026-0573. Version 36.0.21 still falls
within the affected range for RUSTSEC-2026-0567 and RUSTSEC-2026-0573.
Plugin runtime tests run with built components required.

The plugin compilation cache remains enabled in debug builds only; release
builds compile plugins in memory, because the cache holds native code in a
user-writable folder. Satchel vendors
`wasmtime-internal-cache` 48.0.12 with only its zstd dependency requirement
changed to 0.14.3. The root lockfile now uses zstd 0.14.3, zstd-safe 8.2.0 and
zstd-sys 2.1.2, fixing RUSTSEC-2026-0391, RUSTSEC-2026-0398,
RUSTSEC-2026-0403 and RUSTSEC-2026-0410 and removing the zstd-safe unsoundness
warnings. The vendored crate's version must match the Wasmtime release, or
Cargo drops the patch and falls back to zstd 0.13: re-vendor it with every
Wasmtime bump. The fuzz workspace does not depend on Wasmtime or zstd, so its
lockfile needs no update. See
`vendor/wasmtime-internal-cache/SATCHEL_PATCH.md` for the exact diff and removal
condition.

Both lockfiles use rustls-webpki 0.103.16, webpki-roots 1.0.10 and
webpki-root-certs 1.0.10. These fix RUSTSEC-2026-0382, RUSTSEC-2026-0381
and RUSTSEC-2026-0383 in certificate validation and the bundled trust stores.
The 0.26 webpki-roots compatibility wrapper delegates to the patched 1.0.10
trust store. No additional audit exception is needed.

Satchel also vendors `sqlx-sqlite` 0.8.6 with only its `libsqlite3-sys`
requirement changed to 0.39.1, which bundles SQLite 3.54.1. This fixes
RUSTSEC-2026-0459 (uninitialized page-cache memory when a database is opened
beside a `-wal` of another page size) in both lockfiles. No sqlx release
accepts `libsqlite3-sys` 0.39 yet, sqlx 0.9.0 included. See
`vendor/sqlx-sqlite/SATCHEL_PATCH.md` for the diff and removal condition.

The lettre fork tracks 0.11.24, which fixes the Android verifier build and
includes the upstream SMTP security fixes. The release-drift exception was
retired. A newer release appears in the weekly `dependency-advisories` issue
as a `fork behind upstream` row. See
`vendor/lettre/SATCHEL_PATCH.md` for the remaining local changes.

`cargo deny --locked check licenses sources` checks all platforms and development
dependencies. `deny.toml` allows only the licenses needed by the current tree,
crates.io, and the postroom Git repository with revision pins. First-party crates
declare MIT, matching the root LICENSE. The security workflow runs on hosted Linux runners.

Ammonia 4.2.4 fixes the CSS URL handling advisories through RUSTSEC-2026-0373.
Rustls 0.23.46 fixes RUSTSEC-2026-0346 through RUSTSEC-2026-0349. The updater
uses its Rustls transport without legacy ZIP support: releases ship raw NSIS
and AppImage payloads, with macOS tar support supplied independently. This
removes the unused ZIP 4 extractor affected by RUSTSEC-2026-0367 through
RUSTSEC-2026-0369. No new audit exception is needed.
The existing quinn-proto 0.11.18 fixes RUSTSEC-2026-0338 through RUSTSEC-2026-0342.
