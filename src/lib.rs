#[cfg(not(any(
    all(windows, target_arch = "x86_64", target_env = "msvc"),
    all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"),
    all(target_os = "macos", target_arch = "aarch64"),
)))]
compile_error!("Toolchains requires Windows x64 MSVC, Linux x64 GNU, or macOS ARM64.");

mod client;
mod provisioning;
mod resolution;
mod service;
mod store;

pub use client::client_identity;
#[doc(hidden)]
pub use client::{restore_selected_client, workspace_setup};
#[cfg(windows)]
#[doc(hidden)]
pub use provisioning::provision::{probe_worker, provider_worker};
#[cfg(unix)]
#[doc(hidden)]
pub use provisioning::unix_worker;
#[cfg(target_os = "linux")]
pub use provisioning::unix_worker as linux_worker;
pub use resolution::registry::{Environment, Registry};
pub use service::{
    jobs::preview_request,
    protocol,
    transport::{call, serve},
};
pub use store::Root;

pub(crate) const RUST_HOST: &str = if cfg!(windows) {
    "x86_64-pc-windows-msvc"
} else if cfg!(target_os = "macos") {
    "aarch64-apple-darwin"
} else {
    "x86_64-unknown-linux-gnu"
};

pub(crate) const PLATFORM: &str = if cfg!(windows) {
    "windows-x64"
} else if cfg!(target_os = "macos") {
    "macos-arm64"
} else {
    "linux-x64"
};
