mod ipc;
pub(crate) mod jobs;
pub mod protocol;

#[cfg(windows)]
#[path = "windows.rs"]
pub(crate) mod transport;
#[cfg(unix)]
#[path = "unix.rs"]
pub(crate) mod transport;
