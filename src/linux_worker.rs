use std::{
    cell::RefCell,
    fs::{self, File},
    io::{self, BufRead, Read, Seek, Write},
    os::fd::{AsRawFd, RawFd},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

const INPUT_LIMIT: usize = 128 * 1024;
const OUTPUT_LIMIT: u64 = 1024 * 1024;
const POLL: Duration = Duration::from_millis(40);

thread_local! {
    static INSTALL_LOCKS: RefCell<Vec<RawFd>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct InstallLocks<'a> {
    _files: &'a [File],
}

pub(crate) fn recovery_lock(root: &crate::Root) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(root.path().join("provider.lock"))?;
    let until = Instant::now() + Duration::from_secs(4);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < until => thread::sleep(POLL),
            Err(error) => {
                return Err(error)
                    .context("An interrupted provider still owns the installation lease");
            }
        }
    }
}

impl<'a> InstallLocks<'a> {
    pub fn borrow(files: &'a [File]) -> Self {
        INSTALL_LOCKS.with(|locks| locks.replace(files.iter().map(AsRawFd::as_raw_fd).collect()));
        Self { _files: files }
    }
}

impl Drop for InstallLocks<'_> {
    fn drop(&mut self) {
        INSTALL_LOCKS.with(|locks| locks.borrow_mut().clear());
    }
}

#[derive(Serialize, Deserialize)]
struct Invocation {
    program: PathBuf,
    directory: PathBuf,
    arguments: Vec<String>,
    environment: Vec<(String, Option<String>)>,
}

pub(crate) fn run(
    command: &Command,
    stop: &AtomicBool,
    limit: Duration,
    log: &mut File,
) -> Result<()> {
    crate::provision::checkpoint(stop)?;
    let text = |value: &std::ffi::OsStr| {
        value
            .to_str()
            .map(str::to_owned)
            .context("Provider inputs must be UTF-8")
    };
    let invocation = Invocation {
        program: command.get_program().into(),
        directory: command
            .get_current_dir()
            .context("Provider work directory is required")?
            .into(),
        arguments: command.get_args().map(text).collect::<Result<_>>()?,
        environment: command
            .get_envs()
            .map(|(key, value)| Ok((text(key)?, value.map(text).transpose()?)))
            .collect::<Result<_>>()?,
    };
    let input = serde_json::to_vec(&invocation)?;
    ensure!(
        input.len() < INPUT_LIMIT,
        "Provider invocation exceeds the size limit"
    );
    let mut output = tempfile::tempfile()?;
    let mut worker = Command::new(std::env::current_exe()?);
    worker
        .args(["__provider-worker", &std::process::id().to_string()])
        .stdin(Stdio::piped())
        .stdout(output.try_clone()?)
        .stderr(output.try_clone()?)
        .process_group(0);
    let locks = INSTALL_LOCKS.with(|locks| locks.borrow().clone());
    worker.args(locks.iter().map(RawFd::to_string));
    // SAFETY: The fork child changes only its own descriptor flags using fcntl.
    // Its supervisor retains the same locked descriptions if the service dies.
    unsafe {
        worker.pre_exec(move || {
            for fd in &locks {
                if libc::fcntl(*fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = worker.spawn()?;
    let mut control = child
        .stdin
        .take()
        .context("Missing provider control pipe")?;
    let result = (|| {
        control.write_all(&input)?;
        control.write_all(b"\n")?;
        let deadline = Instant::now() + limit;
        loop {
            crate::provision::checkpoint(stop)?;
            ensure!(Instant::now() < deadline, "Provider timed out");
            ensure!(
                output.metadata()?.len() <= OUTPUT_LIMIT,
                "Provider exceeded the output limit"
            );
            if let Some(status) = child.try_wait()? {
                ensure!(status.success(), "Provider worker failed with {status}");
                return Ok(());
            }
            thread::sleep(POLL);
        }
    })();
    drop(control);
    child.wait()?;
    output.rewind()?;
    io::copy(&mut output.take(OUTPUT_LIMIT), log)?;
    result
}

#[doc(hidden)]
pub fn supervise(parent: &str, locks: &[String]) -> Result<()> {
    ensure!(
        !crate::pipe::current_token_is_elevated()?,
        "Provider workers require an ordinary user"
    );
    let parent: i32 = parent.parse()?;
    // SAFETY: These process APIs read the parent or set the worker as a subreaper.
    if unsafe { libc::getppid() } != parent {
        return Ok(());
    }
    ensure!(
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } == 0,
        "Could not contain provider descendants"
    );
    for lock in locks {
        let fd: RawFd = lock.parse()?;
        // SAFETY: Inherited install locks remain open only in the supervisor.
        ensure!(
            fd >= 3 && unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
            "Missing inherited installation lock"
        );
    }
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(INPUT_LIMIT as u64)
        .read_until(b'\n', &mut input)?;
    ensure!(
        input.ends_with(b"\n") && input.len() < INPUT_LIMIT,
        "Missing bounded provider invocation"
    );
    let invocation: Invocation = serde_json::from_slice(&input)?;
    ensure!(
        invocation.program.is_absolute() && invocation.directory.is_absolute(),
        "Provider paths must be absolute"
    );
    let mut command = Command::new(invocation.program);
    command
        .current_dir(invocation.directory)
        .args(invocation.arguments)
        .stdin(Stdio::null())
        .process_group(0);
    for (name, value) in invocation.environment {
        if let Some(value) = value {
            command.env(name, value);
        } else {
            command.env_remove(name);
        }
    }
    let disconnected = Arc::new(AtomicBool::new(false));
    let watcher = Arc::clone(&disconnected);
    thread::spawn(move || {
        let _ = io::stdin().read(&mut [0]);
        watcher.store(true, Ordering::Release);
    });
    let children = format!("/proc/self/task/{}/children", std::process::id());
    // Resolve the cleanup mechanism before any provider can start.
    fs::read_to_string(&children).context("Read Linux provider descendants")?;
    let mut child = command.spawn()?;
    let outcome = watch_child(&mut child, &disconnected);
    reap_descendants(&children);
    outcome
}

fn watch_child(child: &mut Child, disconnected: &AtomicBool) -> Result<()> {
    loop {
        if disconnected.load(Ordering::Acquire) {
            // SAFETY: This group is owned by the worker and its leader has not been reaped.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait()?;
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "Provider failed with {status}");
            return Ok(());
        }
        thread::sleep(POLL);
    }
}

fn reap_descendants(children: &str) {
    loop {
        let mut status = 0;
        // SAFETY: Only the supervisor's children can be reaped here.
        let result = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if result > 0 {
            continue;
        }
        if result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD) {
            break;
        }
        if let Ok(contents) = fs::read_to_string(children) {
            for pid in contents
                .split_whitespace()
                .filter_map(|word| word.parse::<i32>().ok())
            {
                // SAFETY: A listed descendant remains our child until this thread reaps it.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
        thread::sleep(POLL);
    }
}
