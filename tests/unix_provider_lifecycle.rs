#![cfg(unix)]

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
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[cfg(target_os = "linux")]
#[test]
fn provider_control_loss_reaps_a_detached_descendant() -> Result<()> {
    control_loss("/usr/bin/setsid /bin/sh -c 'echo $$ > descendant; exec sleep 20' & wait")
}

#[cfg(target_os = "macos")]
#[test]
fn provider_control_loss_terminates_the_process_group() -> Result<()> {
    control_loss("/bin/sh -c 'echo $$ > descendant; exec sleep 20' & wait")
}

fn control_loss(script: &str) -> Result<()> {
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
        "arguments": ["-c", script],
        "environment": [("PATH", "/usr/bin:/bin")],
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
    assert_process_gone(descendant)?;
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
        ("head -c 1048577 /dev/zero; exec sleep 20", false),
    ] {
        let (status, bytes, report) = capture(directory.path(), script, Some((limit, true)))?;
        assert_eq!(status.success(), expected_success, "{report}");
        assert_eq!(bytes.len(), limit);
        if !expected_success {
            assert!(report.contains("exceeded the output limit"), "{report}");
        }
    }
    Ok(())
}

#[test]
fn committed_input_accepts_sixteen_mib_and_rejects_one_byte_more() -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    let repository = directory.path().join("repository");
    let state = directory.path().join("state");
    fs::create_dir(&repository)?;
    cirnet_toolchains::Root::at(&state)?;
    fs::write(state.join("client.json"), "{}")?;
    let git = |args: &[&str]| -> Result<String> {
        let output = Command::new("/usr/bin/git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&repository)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .output()?;
        ensure!(
            output.status.success(),
            "Git fixture failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    };
    git(&["init", "--quiet", "--object-format=sha1"])?;
    fs::write(
        repository.join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    )?;
    let limit = 16 * 1024 * 1024;
    let mut lock = b"version = 4\n#".to_vec();
    lock.resize(limit, b' ');
    for size in [limit, limit + 1] {
        lock.resize(size, b' ');
        fs::write(repository.join("Cargo.lock"), &lock)?;
        git(&["add", "Cargo.toml", "Cargo.lock"])?;
        git(&["commit", "--quiet", "-m", "Fixture input"])?;
        let revision = git(&["rev-parse", "HEAD"])?;
        let request = json!({
            "version": 1,
            "request": {
                "action": "preview",
                "operation": "verify",
                "offline": true,
                "profile": { "repository": repository, "revision": revision }
            }
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_cirnet-toolchains"))
            .args(["request", "--local-preview"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("CIRNET_TOOLCHAINS_ROOT", &state)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        writeln!(
            child.stdin.take().context("Missing preview input")?,
            "{request}"
        )?;
        let output = child.wait_with_output()?;
        ensure!(output.status.success(), "Preview client failed");
        let reply: Value = serde_json::from_slice(&output.stdout)?;
        if size == limit {
            assert_eq!(reply["ok"], true, "{reply}");
            assert_eq!(
                reply["result"]["environment"]["inputs"]["Cargo.lock"],
                format!("{:x}", Sha256::digest(&lock))
            );
        } else {
            assert_eq!(reply["ok"], false, "{reply}");
            assert!(
                reply["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message
                        .contains("Committed Toolchains input is too large: Cargo.lock")),
                "{reply}"
            );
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
fn completed_probe_terminates_leftover_children() -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }
    let directory = tempfile::tempdir()?;
    let launch = if cfg!(target_os = "linux") {
        "/usr/bin/setsid "
    } else {
        ""
    };
    let script = format!(
        "{launch}/bin/sh -c 'echo $$ > descendant; exec sleep 20' & until test -s descendant; do sleep 0.01; done; printf done"
    );
    let (status, bytes, report) = capture(directory.path(), &script, Some((4, true)))?;
    assert!(status.success(), "{report}");
    assert_eq!(bytes, b"done");
    let pid: u32 = fs::read_to_string(directory.path().join("descendant"))?
        .trim()
        .parse()?;
    assert_process_gone(pid)?;
    Ok(())
}

fn assert_process_gone(pid: u32) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        // Signal zero checks for the presence of this fixture PID without signalling it.
        if unsafe { libc::kill(pid as libc::pid_t, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Provider descendant {pid} survived cleanup"
        );
        thread::sleep(Duration::from_millis(20));
    }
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
