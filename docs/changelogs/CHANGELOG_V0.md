# CIRNET Toolchains version 0 changelog

[Changelog index](README.md)

## Unreleased

- Provision repository tools from Setup.ps1 and reuse verified client and storage selections.
- Resolve repository profiles from canonical metadata, order installs by dependency, and verify managed npm entry point and package identities.

- Resolve committed repository inputs and check Rust components, Windows SDK, MSVC and Qt readiness.
- Pin additional portable tools, separate managed package storage from service state, and coalesce equivalent active jobs.
- Accept reviewed bootstrap artifacts from a local file or HTTPS with a pinned digest.

## v0.1.0 — Development

Development version for the initial Windows x64 implementation.

### Added

- Add Windows x64 Toolchains bootstrap, registry, environment locks, package receipts and a local per-user background service.
- Add reviewed provisioning previews, isolated portable installs, verified cache, persistent job progress, cancellation and recovery.
- Publish the version 1 JSON client contract for CIRNET CLI and CIRNET Testing.
