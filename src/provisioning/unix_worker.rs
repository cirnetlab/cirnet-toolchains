use std::{
    cell::RefCell,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, BufRead, Read, Seek, Write},
    os::fd::{AsRawFd, RawFd},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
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
const OUTPUT_LIMIT: usize = 1024 * 1024;
const CAPTURE_LIMIT: usize = crate::resolution::source::MAX_INPUT;
const IO_POLL: Duration = Duration::from_millis(10);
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

// Preserve non-UTF-8 arguments and paths without changing the worker's text format.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum NativeString {
    Text(String),
    Bytes(Vec<u8>),
}

impl From<&OsStr> for NativeString {
    fn from(value: &OsStr) -> Self {
        match value.to_str() {
            Some(value) => Self::Text(value.to_owned()),
            None => Self::Bytes(value.as_bytes().to_vec()),
        }
    }
}

impl From<NativeString> for OsString {
    fn from(value: NativeString) -> Self {
        match value {
            NativeString::Text(value) => value.into(),
            NativeString::Bytes(value) => Self::from_vec(value),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Invocation {
    program: NativeString,
    directory: NativeString,
    arguments: Vec<NativeString>,
    environment: Vec<(NativeString, Option<NativeString>)>,
    #[serde(default)]
    capture: Option<Capture>,
}

#[derive(Serialize, Deserialize)]
struct Capture {
    output_limit: usize,
    merge_stderr: bool,
}

pub(crate) fn run(
    command: &Command,
    stop: &AtomicBool,
    timeout: Duration,
    log: &mut File,
) -> Result<()> {
    ensure!(
        command.get_current_dir().is_some(),
        "Provider work directory is required"
    );
    let status = execute(command, stop, timeout, OUTPUT_LIMIT, true, log)?;
    ensure!(status.success(), "Provider failed with {status}");
    Ok(())
}

#[cfg(not(test))]
pub(crate) fn capture(
    command: &Command,
    timeout: Duration,
    output_limit: usize,
    merge_stderr: bool,
) -> Result<(ExitStatus, Vec<u8>)> {
    let mut bytes = Vec::new();
    let status = crate::store::with_probe_stop(|stop| {
        execute(
            command,
            stop,
            timeout,
            output_limit,
            merge_stderr,
            &mut bytes,
        )
    })?;
    Ok((status, bytes))
}

fn execute(
    command: &Command,
    stop: &AtomicBool,
    timeout: Duration,
    output_limit: usize,
    merge_stderr: bool,
    log: &mut impl Write,
) -> Result<ExitStatus> {
    crate::provisioning::provision::checkpoint(stop)?;
    let deadline = Instant::now() + timeout;
    let directory = match command.get_current_dir() {
        Some(directory) => directory.to_owned(),
        None => std::env::current_dir()?,
    };
    let invocation = Invocation {
        program: command.get_program().into(),
        directory: directory.as_os_str().into(),
        arguments: command.get_args().map(NativeString::from).collect(),
        environment: command
            .get_envs()
            .map(|(key, value)| (key.into(), value.map(NativeString::from)))
            .collect(),
        capture: Some(Capture {
            output_limit,
            merge_stderr,
        }),
    };
    let mut input = serde_json::to_vec(&invocation)?;
    input.push(b'\n');
    ensure!(
        input.len() < INPUT_LIMIT,
        "Provider invocation exceeds the size limit"
    );

    let mut output = tempfile::tempfile()?;
    let mut diagnostics = tempfile::tempfile()?;
    let mut worker = Command::new(std::env::current_exe()?);
    worker
        .args(["__provider-worker", &std::process::id().to_string()])
        .stdin(Stdio::piped())
        .stdout(output.try_clone()?)
        .stderr(diagnostics.try_clone()?)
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
    let outcome = (|| {
        let mut control = child
            .stdin
            .take()
            .context("Missing provider control pipe")?;
        set_nonblocking(control.as_raw_fd())?;
        let mut pending = input.as_slice();
        loop {
            crate::provisioning::provision::checkpoint(stop)?;
            ensure!(Instant::now() < deadline, "Provider or probe timed out");
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if !pending.is_empty() {
                match control.write(pending) {
                    Ok(written) => pending = &pending[written..],
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::BrokenPipe
                        ) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            thread::sleep(IO_POLL);
        }
    })();
    // The control pipe closes on every path. Wait for the worker to reap descendants
    // and release its installation locks before the caller can finalize the job.
    child.wait()?;
    output.rewind()?;
    let copied = io::copy(&mut (&mut output).take(output_limit as u64), log)?;
    ensure!(
        output.metadata()?.len() == copied,
        "Provider or probe exceeded the output limit"
    );
    let status = outcome?;
    let mut report = String::new();
    diagnostics.rewind()?;
    diagnostics.take(4096).read_to_string(&mut report)?;
    ensure!(
        status.success(),
        "Provider worker failed with {status}: {}",
        report.trim()
    );
    Ok(ExitStatus::from_raw(
        report
            .trim()
            .parse()
            .context("Missing provider or probe exit status")?,
    ))
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: Callers pass a live pipe descriptor owned by the current process.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[doc(hidden)]
pub fn supervise(parent: &str, locks: &[String]) -> Result<()> {
    ensure!(
        !crate::service::transport::current_token_is_elevated()?,
        "Provider workers require an ordinary user"
    );
    let parent: i32 = parent.parse()?;
    // SAFETY: These process APIs read the parent or set the worker as a subreaper.
    if unsafe { libc::getppid() } != parent {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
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
    let program = OsString::from(invocation.program);
    let directory = OsString::from(invocation.directory);
    ensure!(
        Path::new(&program).is_absolute() && Path::new(&directory).is_absolute(),
        "Provider paths must be absolute"
    );
    let output_limit = invocation
        .capture
        .as_ref()
        .map_or(OUTPUT_LIMIT, |capture| capture.output_limit);
    ensure!(
        output_limit <= CAPTURE_LIMIT,
        "Unsupported provider output limit"
    );
    let merge_stderr = invocation
        .capture
        .as_ref()
        .is_none_or(|capture| capture.merge_stderr);
    let (mut reader, writer) = io::pipe()?;
    set_nonblocking(reader.as_raw_fd())?;
    let mut command = Command::new(program);
    command
        .current_dir(directory)
        .args(invocation.arguments.into_iter().map(OsString::from))
        .stdin(Stdio::null())
        .stderr(if merge_stderr {
            Stdio::from(writer.try_clone()?)
        } else {
            Stdio::null()
        })
        .stdout(writer)
        .process_group(0);
    for (name, value) in invocation.environment {
        let name = OsString::from(name);
        if let Some(value) = value {
            command.env(name, OsString::from(value));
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
    // Open the descendant list before spawning. Keep it available during cleanup.
    #[cfg(target_os = "linux")]
    let mut children = File::open(format!("/proc/self/task/{}/children", std::process::id()))
        .context("Open Linux provider descendants")?;
    let mut child = command.spawn()?;
    drop(command);
    let mut output = io::stdout().lock();
    let mut remaining = output_limit;
    let outcome = watch_child(
        &mut child,
        &disconnected,
        &mut reader,
        &mut output,
        &mut remaining,
    );
    #[cfg(target_os = "linux")]
    let signal_group = !matches!(outcome, Ok(ChildOutcome::Exited(_)));
    #[cfg(target_os = "macos")]
    let signal_group = true;
    if signal_group {
        // SAFETY: The leader has not been reaped, so this group still belongs to the worker.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    }
    #[cfg(target_os = "linux")]
    reap_descendants(&mut children)?;
    #[cfg(target_os = "macos")]
    let status = child.wait()?;
    let status = match outcome? {
        ChildOutcome::Disconnected => return Ok(()),
        #[cfg(target_os = "linux")]
        ChildOutcome::Exited(status) => status,
        #[cfg(target_os = "macos")]
        ChildOutcome::Exited => status,
    };
    {
        // The process can exit between the last pipe read and its status check.
        drain_output(&mut reader, &mut output, &mut remaining)?;
        output.flush()?;
        if invocation.capture.is_some() {
            writeln!(io::stderr().lock(), "{}", status.into_raw())?;
        } else {
            ensure!(status.success(), "Provider failed with {status}");
        }
    }
    Ok(())
}

enum ChildOutcome {
    Disconnected,
    #[cfg(target_os = "linux")]
    Exited(ExitStatus),
    #[cfg(target_os = "macos")]
    Exited,
}

fn watch_child(
    child: &mut Child,
    disconnected: &AtomicBool,
    reader: &mut impl Read,
    output: &mut impl Write,
    remaining: &mut usize,
) -> Result<ChildOutcome> {
    loop {
        if disconnected.load(Ordering::Acquire) {
            return Ok(ChildOutcome::Disconnected);
        }
        drain_output(reader, output, remaining)?;
        #[cfg(target_os = "linux")]
        if let Some(status) = child.try_wait()? {
            return Ok(ChildOutcome::Exited(status));
        }
        #[cfg(target_os = "macos")]
        if group_leader_exited(child)? {
            // Unlike try_wait, this leaves the group leader unreaped for cleanup.
            return Ok(ChildOutcome::Exited);
        }
        thread::sleep(IO_POLL);
    }
}

fn drain_output(
    reader: &mut impl Read,
    output: &mut impl Write,
    remaining: &mut usize,
) -> Result<()> {
    let mut buffer = [0; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => {
                let keep = read.min(*remaining);
                output.write_all(&buffer[..keep])?;
                *remaining -= keep;
                ensure!(read == keep, "Provider or probe exceeded the output limit");
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(target_os = "macos")]
fn group_leader_exited(child: &Child) -> io::Result<bool> {
    // WNOWAIT keeps the PID reserved until we signal its process group.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            child.id(),
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if result == 0 {
        return Ok(unsafe { info.si_pid() } != 0);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::Interrupted {
        Ok(false)
    } else {
        Err(error)
    }
}

#[cfg(target_os = "linux")]
fn reap_descendants(children: &mut File) -> Result<()> {
    let mut contents = String::new();
    loop {
        let mut status = 0;
        // SAFETY: Only the supervisor's children can be reaped here.
        let result = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if result > 0 {
            continue;
        }
        if result == -1 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::ECHILD) => return Ok(()),
                Some(libc::EINTR) => continue,
                _ => anyhow::bail!("Could not reap Linux provider descendants: {error}"),
            }
        }
        contents.clear();
        children.rewind()?;
        children.read_to_string(&mut contents)?;
        for pid in contents
            .split_whitespace()
            .filter_map(|word| word.parse::<i32>().ok())
        {
            // SAFETY: A listed descendant remains our child until this thread reaps it.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        thread::sleep(POLL);
    }
}
