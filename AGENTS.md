# CIRNET Toolchains repository work

- Toolchains owns local discovery, resolution, installation providers, the background service and its public client. Product repositories own their build requirements, Remote owns candidate selection, and Testing owns verification profiles and evidence.
- Read the approved local CIRNET Testing rules for Task Continuity, allocated build and test outputs, coding and documentation. Validate the worktree, branch, HEAD, scope and inputs before editing.
- Build with `cargo build --locked` and test with `cargo test --locked`. Use a per-task allocated root for bootstrap, IPC, installation and recovery fixtures.
- Preserve the existing tool storage, user data and process environment. Document changes in both [English](docs/en/index.md) and [Vietnamese](docs/vi/index.md) and update the [changelog](CHANGELOG.md).
- Verify the revised public contract and compatibility before committing or pushing on request.
