# CIRNET Toolchains version 0 changelog

[Changelog index](README.md)

## Unreleased

- Retry an unassigned macOS ARM64 job at most twice when GitHub confirms hosted runner capacity exhaustion.

- Match the Rust source identity during macOS bootstrap without relying on BSD text formatting.

- Add a macOS ARM64 candidate with Apple developer tool discovery, verified bootstrap and catalog inputs, Unix service support, and a native CI lane for pinned CLI integration.

- Group Rust source by client, resolution, provisioning, and service responsibilities while preserving the public API and IPC protocol.

- Establish Windows x64 and Ubuntu 26.04 LTS x64 as the production acceptance platforms. Retain Ubuntu 24.04 LTS x64 bootstrap compatibility with production support unverified.

- Detect Visual Studio 2026 as well as 2022 in Windows bootstrap, CI and managed resolution. Check older installations when the newest lacks a compatible x64 MSVC toolset and verify the compiler/linker pair in the Testing smoke test.

- Handle a Windows S4U preflight that never starts (0x00041303) by testing local logon with the same temporary standard account. Preserve token and exit checks, capture Scheduler events and normalize successful Robocopy codes for Actions.

- Supply the ephemeral account's password in memory for cross-user Windows S4U task registration.

- Pass the temporary local account object when adding it to the Windows Users group during CI preflight.

- Use a temporary local Windows standard account and Task Scheduler S4U/Limited for offline CI. Gate dependency fetch on a real batch-logon preflight and verify the packaged executable against the smoke-test digest.

- Isolate the restricted Windows CI process on a private desktop and verify its token, Cargo environment and exit code before fetching dependencies.

- Run hosted Windows verification with a standard user token, and include worker output when a supervision regression fails.

- Add native Windows x64 and Ubuntu 26.04 LTS x64 GitHub Actions gates, pinned CLI and Testing smoke tests, and checksummed release candidates with verification evidence.

- Allow the Linux bootstrap to run on Ubuntu 26.04 LTS x64 alongside Ubuntu 24.04 LTS x64.
- Read committed Git inputs up to 16 MiB on Linux while retaining the existing provider, Git metadata and version-probe output limits.
- Run Linux metadata and version probes through the provider supervisor. Clean up descendants on cancellation, timeout or service interruption, and reject excess provider output even after a successful command exit.

- Match Cargo source receipts to the current configured source and lockfile. Request a fresh per-repository review when Rust must be provisioned first.
- Repair incomplete LLVM distributions during Update without downgrading the selected compiler.

- Check final tool identities against the reviewed plan and bind Cargo source receipts to staged source, lockfile, build environment and executable digests.
- Order tool versions by numeric build revision, supervise Windows discovery probes, and discover compatible Visual Studio x64 LLVM distributions.

- Use MSVC-compatible build paths for reviewed Cargo source providers on Windows.
- Distinguish provider cancellation, timeouts and output limits. Cover Windows process-tree cleanup with bounded fixtures.

- Enforce companion tool constraints, dependency readiness, reviewed artifact provenance and final verification identities.
- Report journal write failures as interruptions, preserve recovery records and bound Automatic Setup waits.

- Separate the default Windows development store from client state and retain older verified installations.
- Resolve supported nested manifests and npm testing tools through the same workspace, build and verification path.
- Report partial workspace readiness and verified tool paths, including durable outcomes by reviewed fingerprint.
- Return a successful Auto exit when all configured checkouts succeed and only unconfigured checkouts remain.

- Review automatic workspace setup in the service that checks the submitted fingerprint, refresh stale interactive previews, and skip unconfigured auto-discovered checkouts with an explicit diagnostic.
- Reuse tool observations within one workspace review and reuse skipped entries already present in the preview response.

- Initialize MSVC from ordinary PowerShell sessions when the Visual Studio installation path contains spaces.

- Recover retained storage before workspace resolution, defer client activation until the replacement service is ready, and keep Linux installation leases through provider cleanup.
- Recognize canonical CIRNETLAB Git origins independent of repository names and add reviewed Linux Git, CPython and Qt providers.

- Add reviewed automatic workspace setup, Ubuntu x64 Unix socket transport and a platform-specific package catalog and storage namespace.

- Page large workspace previews, return bounded submission responses, and find journaled jobs by workspace fingerprint.
- Let declarative tool entries supersede their legacy defaults and diagnose unsupported pnpm and Yarn lockfiles.

- Review grouped workspace requirements and queue durable repository jobs with a matching workspace fingerprint.
- Read declarative repository tool constraints, report discovery diagnostics and keep SDK and package selections compatible with each checkout.

- Bind bootstrap client selection to source bytes and protocol capabilities, and use read-only workspace and repository previews.
- Repair damaged npm and Chromium assets through verified generations while retaining previous installations and enforcing offline limits.

- Separate development and testing tool storage, provision reviewed providers by tier, and recover retained testing packages from new service state.
- Discover CIRNETLAB workspace checkouts and provision independent repository profiles, including explicit tool requirements for external projects.

- Identify an authenticated background service by executable hash and replace a different build only after its job queue is idle.
- Bind provisioning and recovery to the selected revision, workload and auxiliary tools. Report owner prerequisites with a partial environment lock after completing independent steps.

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
