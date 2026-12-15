# Contributing & Release Operations

Developer setup and architecture guidelines live in [CLAUDE.md](./CLAUDE.md). This document captures release verification and dependency audit procedures for maintainers.

## Local checks

```bash
make check                  # rustfmt, clippy, cargo test, and console typecheck + unit tests
(cd console && npm run e2e) # Playwright browser tests (run `npx playwright install chromium` once)
make app-check              # native Tauri shell fmt, clippy, and unit tests
make docs                   # build the VitePress documentation site (EN + ZH)
```

## Release checks

Version tags (`vX.Y.Z`) run the full Rust, Console, and native-shell test suites plus dependency audits. The release workflow creates a draft GitHub Release, builds the Android APK and macOS DMG/zip artifacts, publishes the crate to crates.io only after native builds succeed, and then publishes the draft release.

- An unsuccessful run leaves the draft release in place for investigation.
- Crate publication and GitHub Release publication are separate operations — verify both before retrying a partially completed release.
- Before tagging, run the packaged-app smoke checklist in [`app/README.md`](./app/README.md) on macOS and Android (first install, upgrade, cold restart, credential storage, offline recovery, certificate re-pin, native Back, keyboard focus, and token revocation). CI builds are not a substitute for device smoke tests.

### macOS signing secrets

Notarized macOS releases use six GitHub Actions secrets:

- `APPLE_CERTIFICATE` (base64 `.p12` Developer ID Application certificate)
- `APPLE_CERTIFICATE_PASSWORD`
- `APPLE_SIGNING_IDENTITY`
- `APPLE_API_ISSUER`
- `APPLE_API_KEY`
- `APPLE_API_KEY_CONTENT` (App Store Connect private key contents)

When all six secrets are set, the workflow builds a Developer ID signed and notarized `.app`, verifies signature + notarization ticket + Gatekeeper assessment, and packages `.dmg` and `.app.zip`. When none are set, it builds ad-hoc signed Apple Silicon artifacts; a partial set fails fast. See the [Tauri macOS signing guide](https://v2.tauri.app/distribute/sign/macos/). Android uses the configured release keystore secrets.

### Branch protection

Require pull requests and passing component + security checks on `main`, prohibit force pushes and branch deletion, and require branches to be up to date before merge.

## Dependency auditing

`.github/workflows/security.yml` runs on every PR, push to `main`, and weekly schedule:

- `cargo audit --deny unsound --deny yanked` against both `Cargo.lock` and `app/src-tauri/Cargo.lock`
- `npm audit --audit-level=moderate` against `console/package-lock.json`

Network failure during audit means the check is incomplete and must be rerun.
