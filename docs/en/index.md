# CIRNET Toolchains

[Tiếng Việt](../vi/index.md) · [README](../../README.md)

## Production platforms

Windows x64 and Ubuntu 26.04 LTS x64 are the officially accepted production platforms.

The Linux bootstrap continues to accept Ubuntu 24.04 LTS x64 for compatibility. Production support for Ubuntu 24.04 remains unverified.

## macOS ARM64 candidate

If GitHub confirms that no hosted `macos-26` ARM64 runner acquired the job due to capacity, a separate workflow can retry just that job. The limit is three attempts total, including manual attempts. A started step, a failed test, another failing job or a cancellation without capacity evidence prevents retry. Exhaustion reports `BLOCKED` and leaves native CI failed.

The macOS bootstrap uses system Perl to hash the same sorted source paths, byte counts and CRLF-normalized contents as the Rust build. A mismatched prebuilt client stops activation. Check the reported source digest against `cirnet-toolchains --identity` and use a binary built from the selected checkout.

On Apple Silicon, use a native ARM64 shell and run `bash ./setup.sh --auto`. Source builds require Apple Clang from Xcode or Xcode Command Line Tools. Toolchains discovers Apple developer tools through `xcrun`. The macOS catalog pins Node.js, Go, CMake and Rustup artifacts. Tools without a catalog package require a compatible installation or a reviewed provider.

The default state root is `~/Library/Application Support/CIRNETLAB/Toolchains/macos-arm64`. Set `CIRNET_TOOLCHAINS_ROOT` to override it. Testing tools use `.cirnet-toolchains/macos-arm64` under the selected testing directory. The service authenticates Unix socket peers by UID and checks the executable for the kernel-reported PID. Darwin supervises providers in their process group and signals the group on timeout, cancellation or service interruption. Providers on macOS must keep descendants in the assigned group.

The `macos-26` CI job uses a native ARM64 host and shell and requires neither privileged installation nor a CIRNET Testing checkout. It verifies bootstrap, IPC, workspace setup, repair, update, offline reuse, recovery and managed execution with the pinned CLI. **Cross-Platform CI Verified** requires passing native gates and verified artifacts on all three platforms for the same candidate revisions. Production acceptance is separate and Windows VM and real-world macOS acceptance remain deferred.

## Automatic workspace setup

Run setup from the Toolchains checkout as a standard user.

```powershell
.\Setup.ps1 -Auto
.\Setup.ps1 -Auto -PreviewOnly -Offline
```

```bash
bash ./setup.sh --auto
bash ./setup.sh --auto --preview --offline
```

Automatic setup selects a workspace in this order: an explicit workspace path or `CIRNET_WORKSPACE_ROOT`, the last saved selection, local directories adjacent to the checkout or current directory, then an interactive selection. It verifies each checkout's local Git origin and worktree boundary. The service resolves both the interactive preview and the submitted plan in its own environment. If the workspace changes before submission, review and confirm the refreshed plan. For unattended execution, get the service plan by running Auto without an interactive input stream, then pass its reviewed fingerprint as `-PreviewId` or `--preview-id`. Keep the same repository selection and offline mode. `-PreviewOnly` or `--preview` still produces a read-only local preview without starting the service.

Automatically discovered checkouts without declared or detectable tool requirements are listed as unconfigured and receive no jobs. Auto can provision the configured checkouts while reporting which ones were omitted. An explicitly selected checkout with undeclared requirements still needs a manifest or supported build metadata. Invalid manifests, conflicting requirements and repository identity errors still block readiness. Only declare an empty `tools` object when the repository genuinely requires no tools.

On a standard Windows installation, both bootstrap paths and the service use `%LOCALAPPDATA%\CIRNETLAB\DevelopmentTools\.cirnet-toolchains` for new development packages. The client, job journal and environment locks stay in `Toolchains`; testing packages and caches use the selected `tools-environment\.cirnet-toolchains`. Explicit and saved stores take precedence. Verified packages and Rustup toolchains in the older state store remain eligible for reuse.

Workspace preview, repository setup and managed resolution read the same manifests. Toolchains inspects supported modules up to three directories deep under `apps`, `crates`, `desktop`, `management`, `modules`, `native`, `packages`, `testing` and `tools`. It excludes fixtures, build output, dependencies and separate working-tree checkouts. Verification at a selected commit reads its Git blobs. Toolchains combines compatible requirements and reports conflicting pins. ESLint, Vitest and Playwright declared in a module use that module's reviewed npm lockfile. If more than one module declares the same testing tool, select the owning module separately to preserve lockfile isolation.

After execution, `tools workspace-jobs --preview-id HASH` returns the latest outcomes per repository through the service's aggregate counters. Use the job ID to inspect pending tools and its environment lock. Auto prints the selected executable versions and paths. A workspace with unconfigured, unsupported, blocked or failed checkouts cannot report full readiness even when the other jobs succeed.

When every configured checkout provisions successfully and only automatically discovered unconfigured checkouts remain, Auto exits with code 0. The outcome reports `provisioning_succeeded: true` and `ready: false`. Discovery errors, unsupported requirements, and jobs that fail or do not finish still produce a nonzero exit code.

Resolution checks Node and npm engine constraints, binds bundled tools to a compatible parent, and reports a tool as missing when a required dependency is unresolved. A managed package receipt must contain valid provenance. When the catalog provides an artifact for that version, the receipt must match its provider and checksum. A Verify job checks that the final environment still matches the reviewed executable identities and requirements.

Auto waits up to 45 minutes per job. If that limit is reached, use `cnl tools job ID` to inspect it. A journal write failure interrupts affected jobs and blocks new jobs until journal access is restored and the service is restarted. Recover an interrupted job from a fresh preview. A journal failure never reports an environment as successfully provisioned.

On Windows, reviewed Cargo source builds use the selected MSVC toolchain and pass ordinary local-drive build paths to Cargo. The service contains provider processes and their descendants in a Windows Job Object and distinguishes cancellation, timeout and excess output in its diagnostics.

Setup, Repair and Update check the final executable identities against the reviewed plan. An approved package may replace the selected executable, and compatible bundled tools may follow their reviewed parent distribution. A Cargo source provider stages a snapshot and records its digest, the locked dependency digest, the resolved build environment digest and the resulting executable SHA-256. Older source receipts without this evidence remain on disk and require reviewed repair before managed reuse.

On Windows, Toolchains queries Visual Studio 2022 and 2026 with `vswhere` and checks installations from newest to oldest for a complete x64 MSVC toolset matching the requested version. The compiler and linker must come from the same toolset. Toolchains checks Visual Studio installations reported by `vswhere` for x64 LLVM. It resolves clang, clang-tidy and llvm-cov from a single compatible distribution and checks numeric build revisions. An incomplete distribution cannot satisfy a profile that needs its missing tools. Metadata and version probes run under the Windows Job Object with output and time limits.

Cargo source reuse requires the receipt to match the configured package version, executable path, current source snapshot and reviewed `Cargo.lock`. If a plan installs or repairs Rust before a Cargo source build, Toolchains completes the eligible steps and leaves the source build pending. Review a new per-repository preview after Rust is ready. Successful workspace jobs do not need to be resubmitted.

Setup, Repair and Update can complete an LLVM distribution from a compatible catalog package of the same or a newer version, including its build revision. A lower version is left unselected and missing companion tools remain pending.

On Ubuntu, setup uses `${XDG_DATA_HOME:-$HOME/.local/share}/cirnetlab/toolchains/linux-x64` for the client, service state and development tools. Select an existing `tools-environment` with `--testing-root` or `CIRNET_TOOLCHAINS_TESTING_ROOT`. Setup can reuse the saved or adjacent directory or offer an adjacent default when first run in a terminal. Linux testing artifacts stay in `.cirnet-toolchains/linux-x64` inside that directory. Windows continues using its existing LocalAppData and testing storage layout. Use the platform's explicit storage selection when relocating a retained environment.

On Ubuntu, Toolchains reuses compatible Git, Python and Qt installations. The catalog also includes a pinned upstream Git source build, a relocatable CPython distribution with pip from Astral, and the Qt Company Online Installer for a Linux x64 Qt kit. An approved source build of Git needs make, a C compiler and the Ubuntu curl, OpenSSL, zlib and expat development libraries. Qt needs the system graphics development libraries and may need an existing Qt account session. Approve a source build or licensed installer separately, using the repository plan with `cnl tools setup --preview-id HASH --allow-installer`. Toolchains leaves privileged package installation to the owner. Offline mode can use a verified cached Git archive or a compatible existing Qt kit. Source bootstrap needs a native compiler. Use `--prebuilt FILE --sha256 HASH` for a reviewed executable or its HTTPS artifact.

If a saved storage location disappears, automatic setup first looks for an adjacent `tools-environment` whose retained record identifies the previous root. An explicit path or interactive selection can recover another location. Use `-TestingRoot`, `--testing-root` or the corresponding development, managed and existing storage options. Review a fresh fingerprint after a storage change. Read-only previews report inaccessible storage and leave the configuration untouched. Existing generations are reused when their executable and receipt still verify.

Both bootstrap scripts confirm the candidate service's executable and protocol before publishing the client selection. An active queue defers replacement. On Linux the same supervisor runs providers, metadata commands and version probes. It stops and reaps their process trees on cancellation, timeout or unexpected loss of the service control channel, then releases any installation locks it inherited. Provider output is limited to 1 MiB across stdout and stderr. The supervisor rejects oversized output even when the command exits successfully. Toolchains reads committed Git input blobs up to 16 MiB each. Git metadata commands and version probes keep their existing output limits.

## Windows x64 setup

Source bootstrap can run from an ordinary PowerShell session. Setup discovers Visual Studio Build Tools and loads the x64 compiler and SDK environment for the build. To use a specific installed toolset, run Setup from its x64 Native Tools Command Prompt by launching PowerShell from that prompt.

Choose a user-owned local directory for managed clients, package generations, cache, logs and JSON state. The default state root is `%LOCALAPPDATA%\CIRNETLAB\Toolchains`. Set `-ManagedRoot` to an existing local directory such as the team's `tools-environment` and `-ExistingRoot` to discover its existing binaries. New package generations and downloads go under the managed root's `.cirnet-toolchains` directory. Jobs, logs and client binaries remain under the state root. Existing state-root generations and verified cache are still eligible for reuse. Bootstrap can infer the directory from a standard CIRNET checkout layout. Existing source checkouts and installation locations stay available to their owners.

```powershell
$setup = .\Setup.ps1 -Prebuilt $reviewedExe -PrebuiltSha256 $reviewedHash -ExistingRoot $existingTools -ManagedRoot $existingTools
$env:CIRNET_TOOLCHAINS_EXE = $setup.executable
$env:CIRNET_TOOLCHAINS_ROOT = $setup.root
```

A prebuilt executable whose SHA-256 matches the reviewed value can run without Rust or CIRNET CLI. For a source build, run `Setup.ps1` with x64 MSVC Build Tools and the Windows SDK. It reuses the Rust version pinned in [rust-toolchain.toml](../../rust-toolchain.toml). The prebuilt and rustup inputs each accept a local file or an HTTPS URL paired with an independently reviewed SHA-256. For a clean system, use the prebuilt path to initialize the service or supply `-Rustup` and `-RustupSha256` to provision the pinned Rust version and its required components. Source bootstrap needs the Visual Studio x64 C++ Build Tools and Windows SDK. Use the publisher's installer for those system prerequisites when they are absent. Bootstrap sets its isolated Rust and Cargo homes for that installation and leaves global PATH and profile settings untouched. Add `-Offline` for source bootstrap with a compatible Rust installation and cached Cargo dependencies.

## Onboard a repository

Run `Setup.ps1 -Repository <checkout>` from a reviewed Toolchains checkout. Setup reuses the saved storage selection and looks for `tools-environment` next to the repository collection. To select an existing directory on first setup, pass `-ManagedRoot`. Managed packages go under `.cirnet-toolchains` in that directory. The client, service state and job journal stay under the separate Toolchains state root. Pass `-AdditionalTool node,git,pwsh` when the workload needs those tools in addition to the repository profile. Setup returns a job and readiness for each repository.

Provide an independently reviewed release executable with `-Prebuilt`, `-PrebuiltSha256`, and its version in `-PrebuiltVersion` when it differs from the checkout. Setup saves the verified client SHA-256, build source identity and capabilities. A client from another source snapshot needs an explicit upgrade even if the version string is the same. Use `-SourceRevision` to require a build stamped for that exact commit. Setup activates a changed client only after the service accepts an idle replacement. Use `-BuildFromSource` to replace that selection with a build from your reviewed checkout. If a reviewed prebuilt is unavailable, source bootstrap uses the checkout's Rust pin and downloads the [pinned Rustup installer](../../registry/bootstrap.json) when Rust is absent. Install Visual Studio 2022 or 2026 C++ Build Tools and the Windows SDK through the publisher when required. Tools that require separate installer approval or licenses remain owner actions.

## Shared workspace and recovery

```powershell
.\Setup.ps1 -Prebuilt $reviewedExe -PrebuiltSha256 $reviewedHash
$workspace = 'E:\ALL_PROJECTS\LUAN_VAN_TOT_NGHIEP\REPO'
$preview = .\Setup.ps1 -Workspace -WorkspaceRoot $workspace -PreviewOnly
$preview
.\Setup.ps1 -Workspace -WorkspaceRoot $workspace -PreviewId $preview.fingerprint
```

Discovery verifies local Git origins and worktree boundaries, supports renamed and linked worktrees, and reports skipped checkouts. Preview reads metadata without executing project scripts. Review each repository's requirements, blockers and grouped tool versions before running setup with the same selection and offline mode. The service rejects a stale fingerprint and queues a durable job for each valid repository. Compatible jobs reuse verified installs. Separate version pins and npm lockfiles keep their own selections.

Add `cirnet-toolchain.json` to declare additional catalog requirements. Schema 1 accepts a `tools` object with numeric `exact` and `minimum` constraints. Explicit constraints narrow native requirements. Conflicting pins, unknown tools and unsupported package managers require correction. An empty `tools` object permits a checkout with no inferred requirements.

```json
{"schema":1,"tools":{"cmake":{"minimum":"3.30"},"node":{"exact":"26.12.1"},"git":{}}}
```

Use `cnl tools job`, `logs`, `cancel` and `recover` with the returned job IDs. Installers and licenses that require approval remain pending for a separate reviewed submission. Protocol version 1 exposes `workspace_submit` with the same root, repositories and offline setting as `workspace` and the reviewed fingerprint in `preview`. The reply contains counts and job IDs. Query `workspace_jobs` with the fingerprint and optional `after` cursor to find journaled jobs after reconnecting. The `workspace` request accepts a `page` object with `section`, `offset` and `fingerprint`. A large preview returns the first repository page by default. Follow `next_offset` with the same fingerprint and select `repositories`, `skipped` or `tool_groups` for other details.

An explicitly declared tool supersedes that tool's legacy repository default. Native constraints still apply. A checkout using `pnpm-lock.yaml` or `yarn.lock` receives an unsupported-manager diagnostic. Conflicting npm metadata and another manager's lockfile require resolving the conflict before provisioning.

Initialize a compatible client first. Preview uses the saved client and storage without starting the service or writing settings. If Git is missing, run `Setup.ps1 -Repository <directory> -AdditionalTool git` separately or configure an existing Git executable. Add `-Repository` to limit discovery and pass `-Offline` to both commands to use verified cached assets. Configure `-TestingRoot` during initialization to reuse a retained `tools-environment`. Use `-DevelopmentRoot` to select a different development store.

| Tier | Management |
| --- | --- |
| Development | Portable Git, PowerShell, CMake, Go, Node/npm and Python/pip. Rustup provisions exact Rust toolchains. Qt uses the pinned Qt Online Installer and MSVC x64 SDK component. |
| Testing | LLVM, cargo-llvm-cov and cargo-audit in testing storage. Clippy and Rust LLVM components stay with Rustup. Workspace setup discovers ESLint, Vitest and Playwright declared by a checkout with an npm lockfile. Use `-AdditionalTool` to request them for a specific repository. npm packages are isolated by lockfile and Chromium assets are retained in testing storage. |
| System | Detect and validate Visual Studio 2022 or 2026 C++ Build Tools and Windows SDK. Install them separately using the publisher's installer. |

For a project with no supported manifests, run `Setup.ps1 -Repository <path> -AdditionalTool python,pip` and use `cnl tools exec --repository <path> --tool pip -- pip --version`. For interactive reuse, `-AddToUserPath` explicitly appends the resolved Development tool directories from one ready profile to your user PATH. Managed commands continue using their resolved executables.

Qt requires an existing compatible MSVC/SDK and owner approval. Before submitting a reviewed Qt plan with `--allow-installer`, review the Qt license terms and make sure the Qt account is available to the vendor installer. That explicit flag authorizes running the installer with license acceptance. Toolchains verifies the pinned download and Qt publisher signature, and requests only the pinned Qt SDK component. A compatible existing SDK is reused.

## Resolve and provision

Run `cnl tools resolve --repository <checkout>` to see the version, executable path and SHA-256 of each selected tool. Repository manifests supply supported Cargo, Go, Node and CMake constraints. CIRNET profiles use the canonical local Git origin and manifest identity, so a renamed checkout or linked worktree resolves the same profile. Conflicting canonical identities are rejected. The resolver keeps the repository ID, path and revision as separate fields. The lock also records the manifest digests, ordered PATH entries and scoped variables. Use `cnl tools preview --repository <checkout> setup` to review steps, and pass the fingerprint to `cnl tools setup --repository <checkout> --preview-id <fingerprint>` to queue them. Jobs outlive CLI clients. Use the reported ID with `cnl tools job`, `logs` or `cancel`.

A stopped, interrupted or failed job leaves its record and logs. Review a new preview of the original operation with the same offline setting and pass that fingerprint to `cnl tools recover <id> --preview-id <fingerprint>`. The tool catalog's dependency graph orders provisioning. Cycles and unknown dependencies fail before execution, and a missing owner prerequisite blocks its dependent install. Existing compatible tools are reused. Successful jobs write their resolved JSON lock under `environments`. Repair verifies existing receipts, reuses healthy generations and stages replacements before publishing them. npm can repair from an integrity-checked offline cache. A missing or damaged Chromium generation with no verified replacement requires online repair. Chromium caches carrying only the earlier executable hashes need one online refresh to record the full Chromium and headless shell file trees. Old package generations remain in place.

The bundled Windows x64 catalog provisions portable Node.js with npm, Go, MinGit, PowerShell and CMake from pinned publisher archives. Repository manifests and owner requirements select compatible versions. The resolver checks the selected Rust components, MSVC and SDK files, and the MSVC x64 Qt kit required by the Dashboard profile. The cache uses the reviewed artifact SHA-256 as the filename. Offline portable provisioning requires those verified bytes in `cache`. Managed installs stage and verify the executable before publishing a new generation. Each receipt records the package digest and executable identity. Managed Node installations also bind the npm wrapper, CLI entry point and package metadata. Resolved npm evidence includes the JavaScript entry point digest. Update and repair retain earlier generations.

Set `existing_root` in `config.json` or set `CIRNET_TOOLCHAINS_EXISTING_ROOT` before starting the service. Set `managed_root` or `CIRNET_TOOLCHAINS_MANAGED_ROOT` to select a separate existing managed directory. Setup can add these settings to an existing configuration while retaining other fields. Stop the service before changing its storage selection. The optional `executables` map supplies absolute candidate paths by tool ID. The optional `packages` map overrides the bundled entries for each listed tool. Its entries use the [bundled manifest format](../../registry/windows-x64.json). Reviewed local entries may use `official_installer` with an HTTPS artifact and fixed arguments, `winget` with a package ID and exact version, `cargo_source` with an absolute source path, reviewed `Cargo.lock` digest and relative executable, or `manual` with an instruction. The first three require explicit `--allow-installer` approval on the reviewed submission. Without approval, independent steps still run and the job reports `blocked` with the owner actions and a partial environment lock. Configure executable paths for external installs when necessary. Finish publisher operations that require elevation in their owner workflow. Visual Studio, Windows SDK and the pinned FPGA bundle are owner prerequisites. Qt requires separate installer and license approval unless a compatible kit is already installed.

## Source layout

The Rust crate keeps the executable entry point in `src/main.rs` and the public API exports in `src/lib.rs`.

| Module | Responsibility |
| --- | --- |
| [`client`](../../src/client/mod.rs) | Client identity, bootstrap recovery, and interactive workspace setup. |
| [`resolution`](../../src/resolution/mod.rs) | Repository discovery, tool requirements, catalog resolution, and Windows kit detection. |
| [`provisioning`](../../src/provisioning/mod.rs) | Installation plans, package verification, repair, and provider process supervision. |
| [`service`](../../src/service/mod.rs) | Job lifecycle, IPC protocol and framing, and platform-specific transports. |
| [`store.rs`](../../src/store.rs) | Shared storage paths, state I/O, checksums, and the interface for bounded probes. |

## Public client

Run `cirnet-toolchains request [--start]` with one UTF-8 JSON request on standard input and close the input stream. The client emits one JSON response envelope. For example, send `{"version":1,"request":{"action":"status"}}`. A successful response contains `version`, `ok` and `result`. A failed response contains `version`, `ok` and an `error` object with `code` and `message`. The [protocol source](../../src/service/protocol.rs) defines the complete action and field list. `resolve` accepts an optional full lowercase Git commit in `revision` to read committed inputs from the local object store. Callers can set `verification: true` for verification workloads that do not build Testing's Dashboard. `resolve` and the `profile` used by `preview` and `submit` accept the same `revision`, `verification` and `additional_tools` fields. Jobs retain the profile for recovery, which requires a fresh preview fingerprint. Equivalent active submissions with the same repository, operation, fingerprint, offline mode and approval return the same job ID.

Windows uses local Named Pipes restricted to the service user. Ubuntu uses a Unix socket in an owner-only directory and checks the peer UID on both ends. The transport uses a 32-bit little-endian frame length, UTF-8 JSON and a 1 MiB frame limit. The service runs with standard user privileges and exits after 120 idle seconds by default. Set `CIRNET_TOOLCHAINS_IDLE_SECONDS` before starting it to adjust the timeout. The service serializes installers and can answer status, progress and cancellation while a job runs. Status reports the service version, protocol version, executable and SHA-256. The client compares its hash with the authenticated peer executable. A request with `--start` can replace a different build only after its service confirms that it has no active jobs. Requests without `--start` can inspect the mismatch.

## Native CI and release artifacts

The [Native CI workflow](../../.github/workflows/native-ci.yml) runs for pull requests into `master`, pushes to `master` and manual dispatches. It uses GitHub-hosted `windows-2025` (x64 MSVC and Windows SDK) and `ubuntu-26.04` (Ubuntu 26.04 LTS x64, non-root, no effective capabilities). Each job checks its host and Rust target before verification.

The Windows runner creates a temporary standard account in the local Users group. Before fetching dependencies, it probes Task Scheduler with S4U and Limited run level. If the task stays `Ready` with `0x00041303` (never run), CI records available Scheduler events and removes the task. Only if there is no child output or evidence of execution can it probe local logon once with the same account and `Start-Process -Credential`. CI generates fresh passwords in memory. Neither path stores a password in the workflow.

Both paths require the expected SID, a non-admin x64 PowerShell token (batch for S4U, interactive for local logon), a read-only source directory, writable isolated storage and exit code `73`. A failed child or explicit logon denial blocks preflight. CI uses the proven logon method for a single offline verification with isolated Cargo, Rustup, profile and workspace paths. Verification requires exit code `0`. Cleanup removes the tasks, account and any Windows profile.

If the required Ubuntu image cannot be scheduled, the Linux gate is blocked until a native, ephemeral Ubuntu 26.04 LTS x64 runner with Bash, Git, PowerShell, Python, Rustup and a system C compiler is available.

Each job checks formatting, runs locked Clippy with warnings denied, runs the Rust test suite and builds a locked release. The smoke tests use isolated storage, reject an invalid bootstrap checksum and an unsupported protocol, exercise offline workspace submission and stale-review rejection, run Setup, Repair, Update and Verify, and recover an interrupted journal record. The workflow builds the pinned CIRNET CLI and runs the pinned CIRNET Testing managed Rust check against the same release client. The diagnostics artifact includes per-stage results and command output. A failed host check is reported as `BLOCKED` and checks that never started are `NOT_RUN`.

Successful jobs on `master` upload one release artifact per target. Each download contains a ZIP with the executable and license, `verification.json` with source and consumer revisions, environment, executable SHA-256 and verification results, and `SHA256SUMS` covering the ZIP and metadata. The ZIP uses fixed entry modes, order and timestamps derived from the commit. Rebuild from the recorded revision with the pinned Rust toolchain, lockfiles and recorded runner image and SDK. Binary equality across different compiler, SDK or runner versions is outside that reproducibility contract. Use `sha256sum -c SHA256SUMS` on Ubuntu or `Get-FileHash -Algorithm SHA256` on Windows before using the executable with the matching source checkout.

Pull requests run the same checks and upload diagnostics. Only successful jobs on trusted `master` runs save shared caches and upload release candidates. Production acceptance requires both native CI jobs to pass for the same revision on Windows x64 and Ubuntu 26.04 LTS x64.
