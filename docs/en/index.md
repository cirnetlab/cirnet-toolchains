# CIRNET Toolchains

[Tiếng Việt](../vi/index.md) · [README](../../README.md)

## Windows x64 setup

Choose a user-owned local directory for managed clients, package generations, cache, logs and JSON state. The default is `%LOCALAPPDATA%\CIRNETLAB\Toolchains`. Set `-ExistingRoot` to the existing `tools-environment` directory to discover binaries there. Bootstrap can infer the directory from a standard CIRNET checkout layout. Existing source checkouts and installation locations stay available to their owners.

```powershell
$setup = .\Setup.ps1 -Prebuilt $reviewedExe -PrebuiltSha256 $reviewedHash -ExistingRoot $existingTools
$env:CIRNET_TOOLCHAINS_EXE = $setup.executable
$env:CIRNET_TOOLCHAINS_ROOT = $setup.root
```

A prebuilt executable whose SHA-256 matches the reviewed value can run without Rust or CIRNET CLI. For a source build, run `Setup.ps1` with x64 MSVC Build Tools and the Windows SDK. It reuses the Rust version pinned in [rust-toolchain.toml](../../rust-toolchain.toml). If Rust is missing, supply `-Rustup` and `-RustupSha256` for a reviewed local rustup-init executable. Bootstrap sets its isolated Rust and Cargo homes for that installation and leaves global PATH and profile settings untouched. Add `-Offline` for source bootstrap with a compatible Rust installation and cached Cargo dependencies.

## Resolve and provision

Run `cnl tools resolve --repository <checkout>` to see the version, executable path and SHA-256 of each selected tool. Repository manifests supply supported Cargo, Go, Node and CMake constraints. The lock also records the manifest digests, ordered PATH entries and scoped variables. Use `cnl tools preview --repository <checkout> setup` to review steps, and pass the fingerprint to `cnl tools setup --repository <checkout> --preview-id <fingerprint>` to queue them. Jobs outlive CLI clients. Use the reported ID with `cnl tools job`, `logs` or `cancel`.

A stopped, interrupted or failed job leaves its record and logs. Review a new preview of the original operation with the same offline setting and pass that fingerprint to `cnl tools recover <id> --preview-id <fingerprint>`. Existing compatible tools are reused. Successful jobs write their resolved JSON lock under `environments`.

The bundled Windows x64 catalog provisions portable [Node.js 26.12.1](https://nodejs.org/en/blog/release/v26.12.1/) and [Go 1.26.2](https://go.dev/dl/#go1.26.2). The cache uses the reviewed artifact SHA-256 as the filename. Offline portable provisioning requires those verified bytes in `cache`. Managed installs stage and verify the executable before publishing a new generation. Each receipt records package and executable identity. Update and repair retain earlier generations.

Set `existing_root` in `config.json` or set `CIRNET_TOOLCHAINS_EXISTING_ROOT` before starting the service. The optional `executables` map supplies absolute candidate paths by tool ID. The optional `packages` map overrides the bundled entries for each listed tool. Its entries use the [bundled manifest format](../../registry/windows-x64.json). Reviewed local entries may use `official_installer` with an HTTPS artifact and fixed arguments, `winget` with a package ID and exact version, `cargo_source` with an absolute source path, reviewed `Cargo.lock` digest and relative executable, or `manual` with an instruction. The first three require explicit `--allow-installer` approval on the reviewed submission. Configure executable paths for external installs when necessary. Finish publisher operations that require elevation in their owner workflow. Visual Studio, Windows SDK, Qt and the pinned FPGA bundle are owner prerequisites.

## Public client

Run `cirnet-toolchains request [--start]` with one UTF-8 JSON request on standard input and close the input stream. The client emits one JSON response envelope. For example, send `{"version":1,"request":{"action":"status"}}`. A successful response contains `version`, `ok` and `result`. A failed response contains `version`, `ok` and an `error` object with `code` and `message`. The [protocol source](../../src/protocol.rs) defines the complete action and field list.

The transport uses local Named Pipes with a 32-bit little-endian frame length, UTF-8 JSON and a 1 MiB frame limit. Windows access controls bind the endpoint to the service user and reject remote clients. The service runs with standard user privileges and exits after 120 idle seconds by default. Set `CIRNET_TOOLCHAINS_IDLE_SECONDS` before starting it to adjust the timeout. The service serializes installers and can answer status, progress and cancellation while a job runs.
