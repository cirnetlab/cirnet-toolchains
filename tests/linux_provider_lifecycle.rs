#![cfg(target_os = "linux")]

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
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
    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_cirnet-toolchains"))
        .args(["__provider-worker", &std::process::id().to_string()])
        .stdin(Stdio::piped())
        .current_dir(directory.path())
        .spawn()?;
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
    // EOF is what the supervisor receives when the service is killed.
    drop(control);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = supervisor.try_wait()? {
            ensure!(status.success(), "Provider supervisor failed");
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "Provider supervisor did not finish cleanup"
        );
        thread::sleep(Duration::from_millis(20));
    }
    ensure!(
        !Path::new(&format!("/proc/{descendant}")).exists(),
        "Detached provider survived control loss"
    );
    Ok(())
}
