mod ipc;
pub(crate) mod jobs;
pub mod protocol;

#[cfg(windows)]
#[path = "windows.rs"]
pub(crate) mod transport;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
pub(crate) mod transport;
