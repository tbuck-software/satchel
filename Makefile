PYTHON ?= python3

.PHONY: nightly stable help check ci-local _wasm-entitlements test-push-device icons dev dev-android dev-ios daily install install-android install-all all _install-android-after-mac release import-daily-data render-fidelity

help:
	@printf '%s\n' \
		'Satchel commands:' \
		'  make nightly  Download, verify, install, and open the latest nightly' \
		'  make stable   Download, verify, install, and open the latest stable release' \
		'  make daily    Build, check, install, and open Satchel Daily.app' \
		'  make install  Build, check, install, and open stable Satchel.app' \
		'  make install-android  Build, check, install, and open Satchel on a connected Android device' \
		'  make install-all  Build, check, install, and open Satchel on macOS and Android' \
		'  make import-daily-data  Copy stable DB/settings into Daily channel' \
		'  make render-fidelity    Render known real-mail cases from the Daily DB and check fidelity' \
		'  make release  Run release checks and build signed/notarized release' \
		'  make dev          Run the desktop app with hot reload' \
		'  make dev-android  Run the Android app with hot reload' \
		'  make dev-ios      Run the iOS app with hot reload' \
		'  make check    Run frontend, Rust, and push-device tests' \
		'  make ci-local Mirror ci.yml: check plus fmt, clippy, migrations, bundle budgets, new advisories (not Windows or gitleaks)' \
		'  make test-push-device    Run push-device tests in a temporary Python environment' \
		'  make icons    Render every app, tray, notification and web icon from public/branding'

check: test-push-device
	pnpm run check

# Mirrors the Linux-runnable parts of ci.yml: fmt, clippy (host and plugin crates),
# release features, migrations, check (tests, smoke, CSP, i18n), bundle budgets,
# advisories added against origin/main (security-audit.yml; needs cargo-audit).
# Not covered: the Windows jobs, secret scanning (gitleaks) and cargo-deny. Plugin components are built and the
# feature-on plugin tests run (check), and GnuPG interop is required (needs a gpg without libgcrypt 1.12.0).
ci-local:
	cargo fmt --all --check
	cargo clippy -p satchel -p satchel-core -p satchel-ipc-manifest --all-targets -- -D warnings
	cargo clippy -p satchel --features plugins --all-targets -- -D warnings
	cargo clippy -p satchel-plugin-sdk -p satchel-plugin-auto-unsubscribe -p satchel-plugin-calendar-sync -p satchel-plugin-github-integration --target wasm32-wasip2 -- -D warnings
	node scripts/check-release-features.mjs
	node scripts/check-migrations.mjs origin/main
	SATCHEL_REQUIRE_GPG=1 $(MAKE) check
	pnpm run bundle:check
	node scripts/advisories.mjs gate --base origin/main
	@if [ "$$(uname -s)" = Darwin ]; then $(MAKE) _wasm-entitlements; fi

# ci.yml runs a plugin under the plugin entitlements on macOS; so does this.
_wasm-entitlements:
	@set -eu; \
	out=$$(mktemp); \
	SATCHEL_REQUIRE_PLUGIN_ARTIFACTS=1 cargo test -p satchel --features plugins --lib --no-run --message-format=json > "$$out"; \
	bin=$$(node scripts/test-binary.mjs "$$out"); \
	codesign --force --sign - --options runtime --timestamp=none --entitlements src-tauri/Entitlements.plugins.plist "$$bin"; \
	SATCHEL_REQUIRE_PLUGIN_ARTIFACTS=1 "$$bin" --exact plugins::runtime::tests::loads_and_runs_a_real_component_through_wasmtime --nocapture; \
	rm -f "$$out"

test-push-device:
	@set -eu; \
	venv=$$(mktemp -d); \
	trap 'rm -rf "$$venv"' EXIT; \
	$(PYTHON) -m venv "$$venv"; \
	"$$venv/bin/python" -m pip --disable-pip-version-check install --quiet \
		--require-hashes --only-binary=:all: -r tooling/push-device/requirements-test.txt; \
	"$$venv/bin/python" -B -m unittest discover -v -s tooling/push-device

icons:
	pnpm run icons

dev:
	pnpm run tauri:dev

dev-android:
	pnpm run tauri:android:dev

dev-ios:
	pnpm run tauri:ios:dev

daily:
	pnpm run install:daily:mac

import-daily-data:
	pnpm run import:daily:data

render-fidelity:
	pnpm run render:fidelity -- --cache-inline-images

install:
	pnpm run install:mac

install-android:
	pnpm run install:android

all: install-all

install-all: _install-android-after-mac

_install-android-after-mac: install
	node ./scripts/install-android.mjs --open

release:
	pnpm run release:mac

nightly:
	pnpm run install:nightly

stable:
	pnpm run install:stable
