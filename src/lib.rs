pub mod protocol;
mod registry;
mod source;
mod store;
#[cfg(windows)]
mod windows_kit;
#[doc(hidden)]
pub mod workspace_setup;

mod ipc;
mod jobs;
#[cfg(windows)]
mod pipe;
#[cfg(target_os = "linux")]
#[path = "unix_socket.rs"]
mod pipe;
mod provision;

pub use pipe::{call, serve};
#[cfg(windows)]
#[doc(hidden)]
pub use provision::provider_worker;

pub use registry::{Environment, Registry};
pub use store::Root;

pub fn client_identity() -> serde_json::Value {
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": protocol::VERSION,
        "platform": if cfg!(windows) { "windows-x64" } else { "linux-x64" },
        "source_sha256": store::digest(include_bytes!(concat!(env!("OUT_DIR"), "/source.identity"))),
        "revision": option_env!("CIRNET_TOOLCHAINS_BUILD_REVISION"),
        "capabilities": ["workspace_preview", "tiered_storage", "generation_repair", "automatic_workspace"]
    })
}

pub use jobs::preview_request;

pub(crate) const RUST_HOST: &str = if cfg!(windows) {
    "x86_64-pc-windows-msvc"
} else {
    "x86_64-unknown-linux-gnu"
};
