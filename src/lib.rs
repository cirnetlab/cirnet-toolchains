pub mod protocol;
mod registry;
mod source;
mod store;
#[cfg(windows)]
mod windows_kit;

#[cfg(windows)]
mod jobs;
#[cfg(windows)]
mod pipe;
#[cfg(windows)]
mod provision;

#[cfg(windows)]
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
        "source_sha256": store::digest(include_bytes!(concat!(env!("OUT_DIR"), "/source.identity"))),
        "revision": option_env!("CIRNET_TOOLCHAINS_BUILD_REVISION"),
        "capabilities": ["workspace_preview", "tiered_storage", "generation_repair"]
    })
}

#[cfg(windows)]
pub use jobs::preview_request;
