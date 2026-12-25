# CIRNET Toolchains

`cirnet-toolchains` manages tool downloads, installation, version checks, and development environments for CIRNETLAB repositories.

Toolchains detects the tools a workspace needs, reuses compatible versions, and provides a separate environment for each repository.

## 1. Production platforms and prerequisites

Windows x64 and Ubuntu 26.04 LTS x64 are the officially accepted production platforms. See the [platform support and compatibility notes](docs/en/index.md#production-platforms).

| Platform | Prerequisites |
| --- | --- |
| Windows x64 | Windows PowerShell 5.1 or later. Install Visual Studio 2022 or 2026 C++ Build Tools (MSVC x64) and the Windows SDK if you build from source or compile C++. |
| macOS ARM64 (cross-platform candidate) | Native Apple Silicon and Bash. Source builds use Apple Clang from Xcode or Xcode Command Line Tools. |
| Ubuntu 26.04 LTS x64 | Bash. Install the compiler and system libraries required for source builds. See the [Linux setup guide](docs/en/index.md#automatic-workspace-setup). |

Run setup as a standard user. You can bootstrap without installing Rust first if you have a prebuilt client that you independently verified against its SHA-256 checksum. Project builds still require their own system prerequisites.

Put your CIRNETLAB Git checkouts under a common directory. The following layout shows where the checkouts and testing storage can go.

```text
CIRNETLAB/
├── REPO/
│   ├── cirnet-toolchains/
│   ├── cirnet-cli/
│   ├── cirnet-testing/
│   └── ... (other CIRNETLAB repositories)
└── tools-environment/
```

Directory names and locations can vary. Toolchains verifies the Git origin and worktree of each checkout. It discovers existing checkouts and leaves cloning to you.

## 2. First-time automatic setup

Open a terminal at the root of the `cirnet-toolchains` checkout.

**Windows (PowerShell)**

```powershell
.\Setup.ps1 -Auto
```

**Ubuntu and macOS (Bash)**

```bash
bash ./setup.sh --auto
```

Automatic setup runs in this order.

1. Initialize or reuse the client and background service.
2. Locate the workspace and tool storage. Ask you to select a location when needed.
3. Identify CIRNETLAB Git checkouts and combine requirements from supported manifests, lockfiles, and the tool catalog.
4. Show the plan for you to review and confirm.
5. Provision the required tools, reuse verified packages, and record the environment state for each repository.

Toolchains reports tools outside the catalog, incompatible requirements, and missing system prerequisites for you to resolve. It reads supported manifests in each repository and its eligible modules. Results distinguish unconfigured checkouts, missing tools, and completed jobs. The workspace is fully ready only when all in-scope checkouts are ready.

## 3. Managed tools and storage

| Tier | Tools | Default or preferred storage |
| --- | --- | --- |
| Development | Git, PowerShell, CMake, Rust/Rustup/Cargo, Go, Node.js/npm, Python/pip, and Qt, as required and available in each platform's catalog | User-level development storage |
| Testing and Benchmarking | ESLint, Vitest, Playwright/Chromium, LLVM, cargo-llvm-cov, and cargo-audit | Testing storage in `tools-environment/` |
| System prerequisites | MSVC x64, the Windows SDK, and required Linux system packages | Installed separately by the user, then detected and verified by Toolchains |

Rustup manages Clippy and Rust's LLVM components with the Rust toolchain. Toolchains reuses a compatible Qt SDK when available. If Qt requires an installer, review the license and approve the installation separately. Setup provisions tools according to the reviewed requirements.

- **Windows** uses `%LOCALAPPDATA%\CIRNETLAB\Toolchains` for the client and state by default and `%LOCALAPPDATA%\CIRNETLAB\DevelopmentTools` for development tools.
- **Ubuntu** uses `${XDG_DATA_HOME:-$HOME/.local/share}/cirnetlab/toolchains/linux-x64` for the client, state, and development tools.
- **Testing storage** uses `.cirnet-toolchains` inside the selected `tools-environment` directory, with a `linux-x64` subdirectory on Linux.

Toolchains checks explicit paths first, then saved settings and adjacent directories, and prompts for a selection when needed. To point to an existing `tools-environment` after moving to another machine or drive, pass the paths explicitly.

**Windows workspace on drive E**

```powershell
.\Setup.ps1 -Auto -WorkspaceRoot "E:\ALL_PROJECTS\LUAN_VAN_TOT_NGHIEP\REPO" -TestingRoot "E:\ALL_PROJECTS\LUAN_VAN_TOT_NGHIEP\tools-environment"
```

**Ubuntu workspace in the home directory**

```bash
bash ./setup.sh --auto --workspace-root "$HOME/CIRNETLAB/REPO" --testing-root "$HOME/CIRNETLAB/tools-environment"
```

## 4. Manage the workspace with CIRNET CLI

After bootstrapping, use [CIRNET CLI](https://github.com/cirnetlab/cirnet-cli) (`cnl`) for day-to-day management. If you need to build `cnl`, follow the [CIRNET CLI guide](https://github.com/cirnetlab/cirnet-cli/blob/master/docs/en/commands.md) with a compatible Rust environment. You can then run the executable directly or add it to your PATH.

```text
cnl tools workspace --auto
```

This command repeats workspace discovery, preview, confirmation, and setup. Use it when you add a repository, change tool requirements, or need to update the workspace environment.

| Command | Purpose |
| --- | --- |
| `cnl tools workspace` | Preview workspace tool requirements without installing tools. |
| `cnl tools status` | Check the background service status. |
| `cnl tools inventory` | List detected tools. |
| `cnl tools storage` | Inspect storage locations. |
| `cnl tools diagnose` | Diagnose the client and environment. |
| `cnl tools jobs` | List jobs. |
| `cnl tools job <id>` | Check a job's status. |
| `cnl tools logs <id>` | View a job's logs. |
| `cnl tools cancel <id>` | Request job cancellation. |

For a terminal interface, run `cnl tui` and select **Tools & Environments**.

### Set up and use a repository environment

Replace `<checkout>` with the checkout path and `<fingerprint>` with the fingerprint returned by the preview.

```text
cnl tools resolve --repository <checkout>
cnl tools preview --repository <checkout> setup
cnl tools setup --repository <checkout> --preview-id <fingerprint>
```

If the repository requires Rust, you can run Cargo in the resolved environment.

```text
cnl tools exec --repository <checkout> -- cargo --version
```

Compatible CIRNET CLI build and verification commands accept `--managed-tools`. The repository defines its own build and test procedures. Toolchains supplies the environment without requiring you to add every tool to the global PATH.

## 5. Verify, repair, and work offline

With a compatible client initialized and Git available, preview offline requirements without modifying storage.

```text
cnl tools workspace --offline
```

To set up the workspace using cached packages, run `cnl tools workspace --auto --offline` and confirm the plan. Toolchains reports any missing verified resources that block setup.

To repair a damaged tool, preview the repair and submit it with the returned fingerprint.

```text
cnl tools preview --repository <checkout> repair
cnl tools repair --repository <checkout> --preview-id <fingerprint>
```

For an interrupted job, review its logs and generate a fresh preview of the original operation with the same options. Then run `cnl tools recover <id> --preview-id <fingerprint>`. Generate a new fingerprint after changing configuration or storage.

If a job reports `blocked`, check the missing prerequisites. When a tool such as Qt requires installer or license approval, accept the applicable terms and installation conditions before submitting the reviewed plan with `--allow-installer`. Package integrity checks still apply.

[English guide](docs/en/index.md) · [Vietnamese guide](docs/vi/index.md) · [Changelog](CHANGELOG.md) · [Licensing](LICENSING.md)

[Native CI and release artifacts](docs/en/index.md#native-ci-and-release-artifacts) · [Native CI and release artifacts in Vietnamese](docs/vi/index.md#ci-native-và-gói-phát-hành)
