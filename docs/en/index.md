# CIRNET Toolchains

[Tiếng Việt](../vi/index.md) · [README](../../README.md)

## Windows x64 setup

Choose a user-owned local directory for managed clients, package generations, cache, logs and JSON state. The default state root is `%LOCALAPPDATA%\CIRNETLAB\Toolchains`. Set `-ManagedRoot` to an existing local directory such as the team's `tools-environment` and `-ExistingRoot` to discover its existing binaries. New package generations and downloads go under the managed root's `.cirnet-toolchains` directory. Jobs, logs and client binaries remain under the state root. Existing state-root generations and verified cache are still eligible for reuse. Bootstrap can infer the directory from a standard CIRNET checkout layout. Existing source checkouts and installation locations stay available to their owners.

```powershell
$setup = .\Setup.ps1 -Prebuilt $reviewedExe -PrebuiltSha256 $reviewedHash -ExistingRoot $existingTools -ManagedRoot $existingTools
$env:CIRNET_TOOLCHAINS_EXE = $setup.executable
$env:CIRNET_TOOLCHAINS_ROOT = $setup.root
```

A prebuilt executable whose SHA-256 matches the reviewed value can run without Rust or CIRNET CLI. For a source build, run `Setup.ps1` with x64 MSVC Build Tools and the Windows SDK. It reuses the Rust version pinned in [rust-toolchain.toml](../../rust-toolchain.toml). The prebuilt and rustup inputs each accept a local file or an HTTPS URL paired with an independently reviewed SHA-256. For a clean system, use the prebuilt path to initialize the service or supply `-Rustup` and `-RustupSha256` to provision the pinned Rust version and its required components. Source bootstrap needs the Visual Studio x64 C++ Build Tools and Windows SDK. Use the publisher's installer for those system prerequisites when they are absent. Bootstrap sets its isolated Rust and Cargo homes for that installation and leaves global PATH and profile settings untouched. Add `-Offline` for source bootstrap with a compatible Rust installation and cached Cargo dependencies.

## Resolve and provision

Run `cnl tools resolve --repository <checkout>` to see the version, executable path and SHA-256 of each selected tool. Repository manifests supply supported Cargo, Go, Node and CMake constraints. The lock also records the manifest digests, ordered PATH entries and scoped variables. Use `cnl tools preview --repository <checkout> setup` to review steps, and pass the fingerprint to `cnl tools setup --repository <checkout> --preview-id <fingerprint>` to queue them. Jobs outlive CLI clients. Use the reported ID with `cnl tools job`, `logs` or `cancel`.

A stopped, interrupted or failed job leaves its record and logs. Review a new preview of the original operation with the same offline setting and pass that fingerprint to `cnl tools recover <id> --preview-id <fingerprint>`. Existing compatible tools are reused. Successful jobs write their resolved JSON lock under `environments`.

The bundled Windows x64 catalog provisions portable Node.js with npm, Go, MinGit, PowerShell and CMake from pinned publisher archives. Repository manifests and owner requirements select compatible versions. The resolver checks the selected Rust components, MSVC and SDK files, and the MSVC x64 Qt kit required by the Dashboard profile. The cache uses the reviewed artifact SHA-256 as the filename. Offline portable provisioning requires those verified bytes in `cache`. Managed installs stage and verify the executable before publishing a new generation. Each receipt records package and executable identity. Update and repair retain earlier generations.

Set `existing_root` in `config.json` or set `CIRNET_TOOLCHAINS_EXISTING_ROOT` before starting the service. Set `managed_root` or `CIRNET_TOOLCHAINS_MANAGED_ROOT` to select a separate existing managed directory. Setup can add these settings to an existing configuration while retaining other fields. Stop the service before changing its storage selection. The optional `executables` map supplies absolute candidate paths by tool ID. The optional `packages` map overrides the bundled entries for each listed tool. Its entries use the [bundled manifest format](../../registry/windows-x64.json). Reviewed local entries may use `official_installer` with an HTTPS artifact and fixed arguments, `winget` with a package ID and exact version, `cargo_source` with an absolute source path, reviewed `Cargo.lock` digest and relative executable, or `manual` with an instruction. The first three require explicit `--allow-installer` approval on the reviewed submission. Configure executable paths for external installs when necessary. Finish publisher operations that require elevation in their owner workflow. Visual Studio, Windows SDK, Qt and the pinned FPGA bundle are owner prerequisites.

## Public client

Run `cirnet-toolchains request [--start]` with one UTF-8 JSON request on standard input and close the input stream. The client emits one JSON response envelope. For example, send `{"version":1,"request":{"action":"status"}}`. A successful response contains `version`, `ok` and `result`. A failed response contains `version`, `ok` and an `error` object with `code` and `message`. The [protocol source](../../src/protocol.rs) defines the complete action and field list. `resolve` accepts an optional full lowercase Git commit in `revision` to read committed inputs from the local object store. Callers can set `verification: true` for verification workloads that do not build Testing's Dashboard. Equivalent active submissions with the same repository, operation, fingerprint, offline mode and approval return the same job ID.

The transport uses local Named Pipes with a 32-bit little-endian frame length, UTF-8 JSON and a 1 MiB frame limit. Windows access controls bind the endpoint to the service user and reject remote clients. The service runs with standard user privileges and exits after 120 idle seconds by default. Set `CIRNET_TOOLCHAINS_IDLE_SECONDS` before starting it to adjust the timeout. The service serializes installers and can answer status, progress and cancellation while a job runs.
