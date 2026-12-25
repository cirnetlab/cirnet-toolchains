use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

const MAX_JSON: u64 = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Root(PathBuf);

impl Root {
    fn configured() -> Result<PathBuf> {
        Ok(
            match env::var_os("CIRNET_TOOLCHAINS_ROOT").filter(|value| !value.is_empty()) {
                Some(path) => PathBuf::from(path),
                None => default_state_root()?,
            },
        )
    }

    pub fn open() -> Result<Self> {
        Self::at(&Self::configured()?)
    }

    pub(crate) fn existing() -> Result<Self> {
        let path = Self::configured()?;
        ensure!(
            path.join("client.json").is_file(),
            "Initialize Toolchains with Setup.ps1 or setup.sh before previewing"
        );
        #[cfg(unix)]
        validate_state_owner(&path)?;
        Ok(Self(Self::local_path(&path)?))
    }

    pub fn at(path: &Path) -> Result<Self> {
        let path = Self::validate_local(path)?;
        #[cfg(windows)]
        fs::create_dir_all(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)?;
            validate_state_owner(path)?;
        }
        Ok(Self(path.canonicalize()?))
    }

    pub(crate) fn local_path(path: &Path) -> Result<PathBuf> {
        Ok(Self::validate_local(path)?.canonicalize()?)
    }

    fn validate_local(path: &Path) -> Result<&Path> {
        ensure!(path.is_absolute(), "Toolchains root must be absolute");
        #[cfg(windows)]
        ensure!(
            matches!(path.components().next(), Some(std::path::Component::Prefix(prefix))
                if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))),
            "Toolchains root must be on a local drive",
        );
        Ok(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    #[cfg(windows)]
    pub(crate) fn default_development_store(&self) -> Result<Option<PathBuf>> {
        let Ok(default) = default_state_root().and_then(|path| Self::local_path(&path)) else {
            return Ok(None);
        };
        if default != self.0 {
            return Ok(None);
        }
        let development = default.with_file_name("DevelopmentTools");
        let store = development.join(".cirnet-toolchains");
        for path in [&development, &store] {
            if path.try_exists()? {
                ensure!(
                    Self::local_path(path)? == *path && path.is_dir(),
                    "Invalid default Development tool directory: {}. Select an explicit Development root.",
                    path.display()
                );
            }
        }
        Ok(Some(store))
    }
}

#[cfg(unix)]
fn validate_state_owner(path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let info = fs::symlink_metadata(path)?;
    ensure!(
        info.is_dir() && info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o022 == 0,
        "Toolchains state must be owned by the current user and protected from other writers"
    );
    Ok(())
}

#[cfg(windows)]
fn default_state_root() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is missing")?)
            .join("CIRNETLAB/Toolchains"),
    )
}

#[cfg(target_os = "linux")]
fn default_state_root() -> Result<PathBuf> {
    Ok(env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|path| PathBuf::from(path).join(".local/share")))
        .context("Set XDG_DATA_HOME or HOME")?
        .join("cirnetlab/toolchains/linux-x64"))
}

#[cfg(target_os = "macos")]
fn default_state_root() -> Result<PathBuf> {
    Ok(
        PathBuf::from(env::var_os("HOME").context("HOME is missing")?)
            .join("Library/Application Support/CIRNETLAB/Toolchains/macos-arm64"),
    )
}

pub(crate) fn display_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut contents = Vec::new();
    file.take(MAX_JSON + 1).read_to_end(&mut contents)?;
    ensure!(
        contents.len() as u64 <= MAX_JSON,
        "JSON file exceeds size limit"
    );
    Ok(Some(
        serde_json::from_slice(&contents).with_context(|| path.display().to_string())?,
    ))
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path
        .parent()
        .context("State file has no parent directory")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    let data = serde_json::to_vec_pretty(value)?;
    ensure!(
        data.len() as u64 <= MAX_JSON,
        "JSON file exceeds size limit"
    );
    file.write_all(&data)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub(crate) fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

pub(crate) fn capture(command: &mut Command, limit: usize) -> Result<Vec<u8>> {
    let (status, bytes) = capture_status(command, limit)?;
    ensure!(status.success(), "Metadata command failed with {status}");
    Ok(bytes)
}

pub(crate) fn capture_status(
    command: &mut Command,
    limit: usize,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    capture_timed(command, Duration::from_secs(5), limit, false)
}

pub(crate) fn capture_timed(
    command: &mut Command,
    timeout: Duration,
    limit: usize,
    merge_stderr: bool,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    #[cfg(all(windows, not(test)))]
    {
        crate::provisioning::provision::capture_windows(command, timeout, limit, merge_stderr)
    }
    #[cfg(all(unix, not(test)))]
    {
        crate::provisioning::unix_worker::capture(command, timeout, limit, merge_stderr)
    }
    #[cfg(any(not(any(windows, unix)), test))]
    capture_direct(command, timeout, limit, merge_stderr)
}

#[cfg(all(any(windows, unix), not(test)))]
thread_local! {
    static PROBE_STOP: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(any(windows, unix), not(test)))]
pub(crate) fn with_probe_stop<T>(run: impl FnOnce(&std::sync::atomic::AtomicBool) -> T) -> T {
    let stop = PROBE_STOP.with(|slot| slot.borrow().clone());
    run(stop
        .as_deref()
        .unwrap_or(&std::sync::atomic::AtomicBool::new(false)))
}

#[cfg(all(any(windows, unix), not(test)))]
pub(crate) struct ProbeCancellation(Option<std::sync::Arc<std::sync::atomic::AtomicBool>>);

#[cfg(all(any(windows, unix), not(test)))]
impl ProbeCancellation {
    pub(crate) fn bind(stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self(PROBE_STOP.with(|slot| slot.replace(Some(stop))))
    }
}

#[cfg(all(any(windows, unix), not(test)))]
impl Drop for ProbeCancellation {
    fn drop(&mut self) {
        PROBE_STOP.with(|slot| slot.replace(self.0.take()));
    }
}

#[cfg(any(not(any(windows, unix)), test))]
pub(crate) fn capture_direct(
    command: &mut Command,
    timeout: Duration,
    limit: usize,
    merge_stderr: bool,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    use std::{io::Seek, process::Stdio, thread, time::Instant};
    let mut output = tempfile::tempfile()?;
    command
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(if merge_stderr {
            Stdio::from(output.try_clone()?)
        } else {
            Stdio::null()
        });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline || output.metadata()?.len() > limit as u64 {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Metadata command exceeded its time or output limit");
        }
        thread::sleep(Duration::from_millis(10));
    };
    output.rewind()?;
    let mut bytes = Vec::new();
    output.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "Metadata output exceeded its limit");
    Ok((status, bytes))
}

pub(crate) fn file_digest(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
