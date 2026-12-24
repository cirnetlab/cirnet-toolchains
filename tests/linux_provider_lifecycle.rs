#![cfg(target_os = "linux")]

use std::{
    fs,
    io::{Read, Seek, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde_json::json;

#[test]
fn provider_control_loss_reaps_a_detached_descendant() -> Result<()> {
    // SAFETY: geteuid makes no changes to the process.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("Run the provider lifecycle fixture as a standard user");
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    let lock_path = directory.path().join("install.lock");
    let lock = fs::File::create(&lock_path)?;
    lock.try_lock()?;
    let fd = lock.as_raw_fd();
    let mut command = supervisor();
    command.arg(fd.to_string());
    // SAFETY: The fixture makes only its own locked descriptor inheritable.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut supervisor = command.spawn()?;
    drop(lock);
    let invocation = json!({
        "program": "/bin/sh",
        "directory": directory.path(),
        "arguments": ["-c", "/usr/bin/setsid /bin/sh -c 'echo $$ > descendant; exec /usr/bin/sleep 20' & wait"],
        "environment": [],
    });
    let mut control = supervisor
        .stdin
        .take()
        .context("Missing fixture control pipe")?;
    writeln!(control, "{invocation}")?;
    let record = directory.path().join("descendant");
    let deadline = Instant::now() + Duration::from_secs(5);
    let descendant = loop {
        if let Ok(pid) = fs::read_to_string(&record)
            && let Ok(pid) = pid.trim().parse::<u32>()
        {
            break pid;
        }
        ensure!(Instant::now() < deadline, "Detached provider did not start");
        thread::sleep(Duration::from_millis(20));
    };
    let next_service = fs::File::options().write(true).open(lock_path)?;
    ensure!(
        matches!(
            next_service.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ),
        "Interrupted provider lost its installation lock during cleanup"
    );
    // EOF is what the supervisor receives when the service is killed.
    drop(control);
    ensure!(
        wait(&mut supervisor)?.success(),
        "Provider supervisor failed"
    );
    next_service.try_lock()?;
    ensure!(
        !Path::new(&format!("/proc/{descendant}")).exists(),
        "Detached provider survived control loss"
    );
    Ok(())
}

#[test]
fn provider_rejects_oversized_output_and_bounds_its_log() -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    let limit = 1024 * 1024;
    for (script, expected_success) in [
        ("head -c 1048576 /dev/zero", true),
        ("head -c 1048576 /dev/zero; printf x >&2", false),
        ("head -c 1048577 /dev/zero; exec /usr/bin/sleep 20", false),
    ] {
        let (status, bytes, report) = capture(directory.path(), script, None)?;
        assert_eq!(status.success(), expected_success, "{report}");
        assert_eq!(bytes.len(), limit);
        if !expected_success {
            assert!(report.contains("exceeded the output limit"), "{report}");
        }
    }
    Ok(())
}

#[test]
fn worker_checks_short_output_and_preserves_metadata_exit_status() -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    let script = "printf 1234; printf x >&2; exit 1";
    let (status, bytes, report) = capture(directory.path(), script, Some((4, false)))?;
    assert!(status.success(), "{report}");
    assert_eq!(bytes, b"1234");
    assert_eq!(report.trim().parse::<i32>()?, 1 << 8);

    let (status, bytes, report) = capture(directory.path(), script, Some((5, true)))?;
    assert!(status.success(), "{report}");
    assert_eq!(bytes, b"1234x");

    let (status, bytes, report) = capture(
        directory.path(),
        "printf 1234; printf x >&2",
        Some((4, true)),
    )?;
    assert!(!status.success());
    assert_eq!(bytes, b"1234");
    assert!(report.contains("exceeded the output limit"), "{report}");
    Ok(())
}

#[test]
fn completed_probe_reaps_detached_children() -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    let (status, bytes, report) = capture(
        directory.path(),
        "/usr/bin/setsid /bin/sh -c 'echo $$ > descendant; exec /usr/bin/sleep 20' &          until test -s descendant; do /usr/bin/sleep 0.01; done; printf done",
        Some((4, true)),
    )?;
    assert!(status.success(), "{report}");
    assert_eq!(bytes, b"done");
    let pid: u32 = fs::read_to_string(directory.path().join("descendant"))?
        .trim()
        .parse()?;
    assert!(!Path::new(&format!("/proc/{pid}")).exists());
    Ok(())
}

fn supervisor() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cirnet-toolchains"));
    command
        .args(["__provider-worker", &std::process::id().to_string()])
        .stdin(Stdio::piped());
    command
}

fn capture(
    directory: &Path,
    script: &str,
    settings: Option<(usize, bool)>,
) -> Result<(ExitStatus, Vec<u8>, String)> {
    let mut output = tempfile::tempfile()?;
    let mut diagnostic = tempfile::tempfile()?;
    let mut child = supervisor()
        .stdout(output.try_clone()?)
        .stderr(diagnostic.try_clone()?)
        .spawn()?;
    let mut invocation = json!({
        "program": "/bin/sh",
        "directory": directory,
        "arguments": ["-c", script],
        "environment": [("PATH", "/usr/bin:/bin")],
    });
    if let Some((output_limit, merge_stderr)) = settings {
        invocation["capture"] =
            json!({ "output_limit": output_limit, "merge_stderr": merge_stderr });
    }
    let mut control = child.stdin.take().context("Missing fixture control pipe")?;
    writeln!(control, "{invocation}")?;
    let status = wait(&mut child)?;
    output.rewind()?;
    diagnostic.rewind()?;
    let mut bytes = Vec::new();
    output.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
    let mut report = String::new();
    diagnostic.take(4096).read_to_string(&mut report)?;
    Ok((status, bytes, report))
}

fn wait(child: &mut Child) -> Result<ExitStatus> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        ensure!(
            Instant::now() < deadline,
            "Provider supervisor did not finish cleanup"
        );
        thread::sleep(Duration::from_millis(20));
    }
}
