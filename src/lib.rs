pub mod protocol;
mod registry;
mod store;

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
