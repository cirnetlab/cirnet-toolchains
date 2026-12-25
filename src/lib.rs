mod client;
mod provisioning;
mod resolution;
mod service;
mod store;

pub use client::client_identity;
#[doc(hidden)]
pub use client::{restore_selected_client, workspace_setup};
#[cfg(target_os = "linux")]
pub use provisioning::linux_worker;
#[cfg(windows)]
#[doc(hidden)]
pub use provisioning::provision::{probe_worker, provider_worker};
pub use resolution::registry::{Environment, Registry};
pub use service::{
    jobs::preview_request,
    protocol,
    transport::{call, serve},
};
pub use store::Root;

pub(crate) const RUST_HOST: &str = if cfg!(windows) {
    "x86_64-pc-windows-msvc"
} else {
    "x86_64-unknown-linux-gnu"
};
