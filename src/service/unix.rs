use std::{
    env, fs, io,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::{
    net::{UnixListener, UnixStream},
    runtime::Builder,
    task::JoinSet,
    time::{Instant, sleep},
};

use super::{
    ipc::{CONNECT_LIMIT, MAX_CLIENTS, exchange, idle_limit, reply_to},
    jobs::Manager,
    protocol::{Action, Reply, Request},
};
use crate::store::{Root, digest, file_digest};

fn uid() -> u32 {
    // SAFETY: geteuid has no arguments or process side effects.
    unsafe { libc::geteuid() }
}

pub(crate) fn current_token_is_elevated() -> Result<bool> {
    Ok(uid() == 0 || uid() != unsafe { libc::getuid() })
}

fn endpoint(root: &Root) -> PathBuf {
    // A short private directory keeps the socket within sockaddr_un's path limit.
    let key = digest(root.path().as_os_str().as_encoded_bytes());
    PathBuf::from(format!("/tmp/cirnet-{}-{key}", uid())).join("service.sock")
}

#[cfg(target_os = "linux")]
fn peer_executable(pid: libc::pid_t) -> Result<(PathBuf, impl FnOnce() -> io::Result<PathBuf>)> {
    let path = PathBuf::from(format!("/proc/{pid}/exe"));
    Ok((path.clone(), move || fs::read_link(path)))
}

#[cfg(target_os = "macos")]
fn peer_executable(pid: libc::pid_t) -> Result<(PathBuf, impl FnOnce() -> io::Result<PathBuf>)> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    ensure!(pid > 0, "Invalid Toolchains peer PID");
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // The kernel writes the authenticated peer's executable path into this buffer.
    let size = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    ensure!(
        size > 0,
        "Cannot inspect Toolchains peer executable: {}",
        io::Error::last_os_error()
    );
    let path = PathBuf::from(OsStr::from_bytes(
        std::ffi::CStr::from_bytes_until_nul(&buffer)?.to_bytes(),
    ));
    let path = Root::local_path(&path)?;
    Ok((path.clone(), move || Ok(path)))
}

fn check_directory(path: &Path) -> Result<()> {
    let info = fs::symlink_metadata(path)?;
    ensure!(
        info.is_dir() && info.uid() == uid() && info.mode() & 0o777 == 0o700,
        "Toolchains socket directory must be private and owned by the current user"
    );
    Ok(())
}

fn check_socket(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(info) => {
            ensure!(
                info.file_type().is_socket() && info.uid() == uid(),
                "Unexpected file at the Toolchains socket endpoint"
            );
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn service_lock(directory: &Path, create: bool) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.join("service.lock"))
}

fn service_lock_is_free(socket: &Path) -> Result<bool> {
    let directory = socket.parent().context("Invalid socket path")?;
    if !directory.try_exists()? {
        return Ok(true);
    }
    check_directory(directory)?;
    let lock = match service_lock(directory, false) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error.into()),
    };
    match lock.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

pub fn serve(root: Root) -> Result<()> {
    ensure!(
        !current_token_is_elevated()?,
        "Run Toolchains as an ordinary user"
    );
    let socket = endpoint(&root);
    let directory = socket.parent().context("Invalid socket path")?;
    match fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    check_directory(directory)?;
    let singleton = service_lock(directory, true)?;
    singleton
        .try_lock()
        .context("Toolchains service already owns this root")?;
    if check_socket(&socket)? {
        fs::remove_file(&socket)?;
    }
    let manager = Manager::open(root)?;
    let result = Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let listener = UnixListener::bind(&socket)?;
            let mut clients = JoinSet::new();
            let idle = idle_limit();
            let mut last_active = Instant::now();
            while !manager.stopping() {
                if !clients.is_empty() || !manager.idle() {
                    last_active = Instant::now();
                }
                if last_active.elapsed() >= idle {
                    break;
                }
                tokio::select! {
                    connection = listener.accept(), if clients.len() < MAX_CLIENTS => {
                        let (stream, _) = connection?;
                        if stream.peer_cred().is_ok_and(|credentials| credentials.uid() == uid()) {
                            clients.spawn(reply_to(stream, Arc::clone(&manager)));
                            last_active = Instant::now();
                        }
                    }
                    _ = clients.join_next(), if !clients.is_empty() => {}
                    _ = sleep(Duration::from_millis(250)) => {}
                }
            }
            drop(listener);
            while clients.join_next().await.is_some() {}
            Ok(())
        });
    if check_socket(&socket)? {
        fs::remove_file(socket)?;
    }
    result
}

async fn connect(socket: &Path) -> Result<Option<UnixStream>> {
    let directory = socket.parent().context("Invalid socket path")?;
    if !directory.try_exists()? {
        return Ok(None);
    }
    check_directory(directory)?;
    if !check_socket(socket)? {
        return Ok(None);
    }
    match UnixStream::connect(socket).await {
        Ok(stream) => Ok(Some(stream)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error).context("Connect to Toolchains service"),
    }
}

pub fn call(root: &Root, request: &Request, start: bool) -> Result<Reply> {
    ensure!(
        !current_token_is_elevated()?,
        "Run Toolchains as an ordinary user"
    );
    let socket = endpoint(root);
    let executable = env::current_exe()?;
    let expected = file_digest(&executable)?;
    Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let deadline = Instant::now() + CONNECT_LIMIT;
            let mut launched = false;
            let mut replacing = false;
            loop {
                if let Some(mut stream) = connect(&socket).await? {
                    let credentials = stream.peer_cred()?;
                    ensure!(
                        credentials.uid() == uid(),
                        "Unexpected Toolchains service owner"
                    );
                    let pid = credentials.pid().context("Toolchains peer has no PID")?;
                    let (peer, reported_path) = peer_executable(pid)?;
                    let actual = file_digest(&peer)?;
                    if actual == expected || matches!(request.action, Action::Stop {}) {
                        return exchange(&mut stream, request).await;
                    }
                    if matches!(request.action, Action::Status {}) && !start {
                        let mut reply = exchange(&mut stream, request).await?;
                        if let Some(status) = &mut reply.result {
                            status["client_matches_service"] = false.into();
                            status["peer_executable"] = serde_json::to_value(reported_path()?)?;
                            status["peer_sha256"] = actual.into();
                        }
                        return Ok(reply);
                    }
                    if !start {
                        return Ok(Reply::failure(
                            "stale_service",
                            "Start the selected client to replace the running service when idle.",
                        ));
                    }
                    if !replacing {
                        let stopped = exchange(&mut stream, &Request::new(Action::Stop {})).await?;
                        if !stopped.ok {
                            let detail =
                                stopped.error.map(|error| error.message).unwrap_or_default();
                            return Ok(Reply::failure(
                                "stale_service",
                                format!("Replacement was deferred. {detail}"),
                            ));
                        }
                        replacing = true;
                    }
                } else if !start {
                    anyhow::bail!("Toolchains service is not running");
                } else if !launched && service_lock_is_free(&socket)? {
                    Command::new(&executable)
                        .arg("serve")
                        .current_dir(root.path())
                        .process_group(0)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .context("Launch Toolchains service")?;
                    launched = true;
                }
                ensure!(
                    Instant::now() < deadline,
                    "Timed out waiting for the selected Toolchains service"
                );
                sleep(Duration::from_millis(40)).await;
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn endpoint_requires_a_private_directory_and_a_socket() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let runtime = directory.path().join("runtime");
        fs::DirBuilder::new().mode(0o700).create(&runtime)?;
        check_directory(&runtime)?;
        let socket = runtime.join("service.sock");
        assert!(!check_socket(&socket)?);
        fs::write(&socket, [])?;
        assert!(check_socket(&socket).is_err());
        fs::remove_file(&socket)?;
        let _listener = std::os::unix::net::UnixListener::bind(&socket)?;
        assert!(check_socket(&socket)?);
        let alias = directory.path().join("redirect");
        symlink(&runtime, &alias)?;
        assert!(check_directory(&alias).is_err());
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755))?;
        assert!(check_directory(&runtime).is_err());
        Ok(())
    }
}
