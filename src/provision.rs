use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    },
};
use zip::ZipArchive;

use crate::{
    protocol::{Operation, Profile},
    registry::{
        Environment, Receipt, Registry, Requirement, exe_name, safe_relative, version_tuple,
    },
    store::{Root, digest, file_digest, write_json},
};

const MAX_DOWNLOAD: u64 = 1024 * 1024 * 1024;
const MAX_EXPANDED: u64 = 4 * MAX_DOWNLOAD;
const SOURCE_TIMEOUT: Duration = Duration::from_secs(1800);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Artifact {
    pub url: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Package {
    pub version: String,
    #[serde(rename = "source")]
    provider: Provider,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
enum Provider {
    PortableZip {
        artifact: Artifact,
        executable: PathBuf,
    },
    OfficialInstaller {
        artifact: Artifact,
        arguments: Vec<String>,
    },
    Winget {
        package_id: String,
    },
    CargoSource {
        source: PathBuf,
        lock_sha256: String,
        executable: PathBuf,
    },
    Manual {
        instruction: String,
    },
}

impl Package {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            version_tuple(&self.version).is_some()
                && self
                    .version
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b'.'),
            "Invalid configured package version"
        );
        match &self.provider {
            Provider::PortableZip {
                artifact,
                executable,
            } => {
                validate_artifact(artifact)?;
                validate_executable(executable)?;
            }
            Provider::OfficialInstaller {
                artifact,
                arguments,
            } => {
                validate_artifact(artifact)?;
                ensure!(
                    arguments.len() <= 32 && arguments.iter().all(|arg| arg.len() <= 2048),
                    "Invalid installer arguments"
                );
            }
            Provider::Winget { package_id } => ensure!(
                !package_id.starts_with('-')
                    && !package_id.is_empty()
                    && package_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)),
                "Invalid WinGet package ID"
            ),
            Provider::CargoSource {
                source,
                lock_sha256,
                executable,
            } => {
                ensure!(
                    source.is_absolute() && valid_digest(lock_sha256),
                    "Cargo source requires an absolute path and pinned Cargo.lock"
                );
                validate_executable(executable)?;
            }
            Provider::Manual { instruction } => ensure!(
                !instruction.trim().is_empty(),
                "Manual instruction is empty"
            ),
        }
        Ok(())
    }

    fn matches_version(&self, tool: &str, value: &str) -> bool {
        let actual = if tool == "git" {
            value.split(".windows.").next().unwrap_or(value)
        } else {
            value
        };
        actual == self.version
    }

    fn requires_approval(&self) -> bool {
        matches!(
            self.provider,
            Provider::OfficialInstaller { .. }
                | Provider::Winget { .. }
                | Provider::CargoSource { .. }
        )
    }
}

fn validate_executable(path: &Path) -> Result<()> {
    ensure!(
        safe_relative(path)
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
        "A provider executable must be a relative .exe path"
    );
    Ok(())
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_artifact(artifact: &Artifact) -> Result<()> {
    ensure!(
        artifact.url.starts_with("https://")
            && artifact.url.len() <= 2048
            && !artifact
                .url
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
            && artifact.url[8..]
                .split('/')
                .next()
                .is_some_and(|host| !host.is_empty() && !host.contains(['@', '\\'])),
        "Artifact requires an HTTPS URL without credentials"
    );
    ensure!(
        valid_digest(&artifact.sha256),
        "Artifact requires a lowercase SHA-256"
    );
    Ok(())
}

#[derive(Debug, Serialize)]
pub(crate) struct Step {
    pub tool: String,
    pub disposition: &'static str,
    pub package: Option<Package>,
    pub requires_approval: bool,
    pub requirement: Requirement,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_action: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Plan {
    pub environment: Environment,
    pub operation: Operation,
    pub offline: bool,
    pub steps: Vec<Step>,
    pub fingerprint: String,
}

pub(crate) fn preview(
    registry: &Registry,
    profile: &Profile,
    operation: Operation,
    offline: bool,
) -> Result<Plan> {
    let (environment, mut requirements) = registry.resolve_requirements(
        &profile.repository,
        profile.revision.as_deref(),
        profile.verification || operation == Operation::Verify,
        &profile.additional_tools,
    )?;
    let order = registry.tool_order(requirements.keys().cloned())?;
    let mut steps = Vec::new();
    for tool in order {
        let requirement = requirements
            .remove(&tool)
            .context("Tool requirement is absent from the plan")?;
        let node_will_install = steps
            .iter()
            .any(|step: &Step| step.tool == "node" && step.disposition == "install");
        let installed = environment
            .tools
            .iter()
            .find(|identity| identity.tool == tool);
        let package = registry
            .config
            .packages
            .get(&tool)
            .into_iter()
            .flatten()
            .filter(|package| requirement.accepts(&package.version))
            .max_by_key(|package| version_tuple(&package.version))
            .cloned();
        let (mut disposition, mut package) = match (installed, package) {
            (Some(_), _) if operation == Operation::Verify => ("verify", None),
            (None, _) if operation == Operation::Verify => ("missing", None),
            (None, _) if tool == "npm" && node_will_install => ("bundled", None),
            (Some(identity), Some(package))
                if operation == Operation::Update
                    && version_tuple(&package.version) > version_tuple(&identity.version) =>
            {
                ("install", Some(package))
            }
            (Some(identity), Some(package))
                if operation == Operation::Repair
                    && matches!(identity.source.as_str(), "portable_zip" | "cargo_source")
                    && package.matches_version(&tool, &identity.version) =>
            {
                ("install", Some(package))
            }
            (Some(_), _) => ("reuse", None),
            (None, Some(package)) if matches!(package.provider, Provider::Manual { .. }) => {
                ("manual", Some(package))
            }
            (None, Some(package)) => ("install", Some(package)),
            (None, None) => ("manual", None),
        };
        let blocked_by: Vec<_> = registry
            .dependencies(&tool)
            .iter()
            .filter(|dependency| {
                steps.iter().any(|step| {
                    step.tool == **dependency
                        && matches!(step.disposition, "manual" | "missing" | "blocked")
                })
            })
            .cloned()
            .collect();
        if matches!(disposition, "install" | "bundled" | "manual" | "missing")
            && !blocked_by.is_empty()
        {
            disposition = "blocked";
            package = None;
        }
        let owner_action = match (
            disposition,
            package.as_ref().map(|package| &package.provider),
        ) {
            ("manual", Some(Provider::Manual { instruction })) => Some(instruction.clone()),
            ("manual" | "missing", _) => Some(owner_action(&tool).into()),
            _ => None,
        };
        if disposition == "manual" {
            package = None;
        }
        let requires_approval = package.as_ref().is_some_and(Package::requires_approval);
        steps.push(Step {
            tool,
            disposition,
            package,
            requires_approval,
            requirement,
            owner_action,
            blocked_by,
        });
    }
    let fingerprint = digest(&serde_json::to_vec(&(
        &environment.fingerprint,
        registry.managed_path(),
        operation,
        offline,
        &steps,
    ))?);
    Ok(Plan {
        environment,
        operation,
        offline,
        steps,
        fingerprint,
    })
}

fn owner_action(tool: &str) -> &'static str {
    match tool {
        "msvc" => "Install the Visual Studio 2022 x64 C++ Build Tools workload.",
        "windows-sdk" => {
            "Install an x64 Windows SDK with C++ headers, libraries, rc.exe and mt.exe."
        }
        "qt" => {
            "Configure QTDIR for a compatible MSVC x64 Qt kit with Widgets, Concurrent and Test."
        }
        "rustc" | "cargo" => "Install the repository's pinned x64 MSVC Rust toolchain with rustup.",
        "rust-src" | "llvm-tools-preview" | "rustfmt" | "cargo-clippy" => {
            "Install the requested component into the selected Rust toolchain."
        }
        "npm" => "Use a compatible Node.js distribution that includes npm.",
        _ => "Configure a compatible executable or a reviewed package in config.json.",
    }
}

pub(crate) fn execute(
    root: &Root,
    registry: &Registry,
    plan: &Plan,
    allow_installer: bool,
    stop: &AtomicBool,
    log: &mut File,
    progress: impl Fn(usize, usize) -> Result<()>,
) -> Result<(Environment, std::collections::BTreeMap<String, String>)> {
    let mut pending = std::collections::BTreeMap::new();
    for (index, step) in plan.steps.iter().enumerate() {
        checkpoint(stop)?;
        progress(index, plan.steps.len())?;
        writeln!(log, "{} {}", step.disposition, step.tool)?;
        let dependencies: Vec<_> = registry
            .dependencies(&step.tool)
            .iter()
            .filter(|dependency| pending.contains_key(*dependency))
            .cloned()
            .collect();
        let reason = if !dependencies.is_empty() {
            Some(format!("Requires {}", dependencies.join(", ")))
        } else if step.requires_approval && !allow_installer {
            Some("Requires explicit installer or source-build approval".into())
        } else {
            step.owner_action.clone()
        };
        if let Some(reason) = reason {
            writeln!(log, "pending {}: {reason}", step.tool)?;
            pending.insert(step.tool.clone(), reason);
        } else if let Some(package) = &step.package {
            install(root, registry, &step.tool, package, plan.offline, stop, log)?;
        }
    }
    checkpoint(stop)?;
    let resolved = registry.resolve_with(
        &plan.environment.repository,
        plan.environment.revision.as_deref(),
        plan.environment.verification,
        &plan
            .environment
            .additional_tools
            .iter()
            .cloned()
            .collect::<Vec<_>>(),
    )?;
    ensure!(
        plan.environment
            .inputs
            .iter()
            .all(|(name, hash)| resolved.inputs.get(name) == Some(hash)),
        "Repository inputs changed during provisioning"
    );
    for tool in resolved.missing.keys() {
        ensure!(
            pending.contains_key(tool),
            "Provider did not resolve {tool}"
        );
    }
    for step in &plan.steps {
        if let Some(package) = &step.package
            && !pending.contains_key(&step.tool)
        {
            ensure!(
                resolved.tools.iter().any(|tool| tool.tool == step.tool
                    && package.matches_version(&step.tool, &tool.version)),
                "Provider did not make the selected {} {} visible",
                step.tool,
                package.version
            );
        }
    }
    checkpoint(stop)?;
    progress(plan.steps.len(), plan.steps.len())?;
    Ok((resolved, pending))
}

fn install(
    root: &Root,
    registry: &Registry,
    tool: &str,
    package: &Package,
    offline: bool,
    stop: &AtomicBool,
    log: &mut File,
) -> Result<()> {
    let base = registry.managed_path().join("packages").join(tool);
    fs::create_dir_all(&base)?;
    let stage = tempfile::Builder::new()
        .prefix("staging-")
        .tempdir_in(&base)?;
    let (executable, provider, sha256) = match &package.provider {
        Provider::PortableZip {
            artifact,
            executable,
        } => {
            let archive = cache(
                registry.managed_path(),
                root.path(),
                artifact,
                offline,
                stop,
                log,
            )?;
            extract(&archive, stage.path(), stop)?;
            (executable, "portable_zip", Some(artifact.sha256.clone()))
        }
        Provider::CargoSource {
            source,
            lock_sha256,
            executable,
        } => {
            ensure!(
                file_digest(&source.join("Cargo.lock"))? == *lock_sha256,
                "Source Cargo.lock changed"
            );
            let environment = registry.resolve(source)?;
            let cargo = environment
                .tools
                .iter()
                .find(|tool| tool.tool == "cargo")
                .context("Source requires a compatible, installed Rust toolchain")?;
            let mut command = Command::new(&cargo.executable);
            environment.apply(&mut command)?;
            command
                .args(["install", "--locked", "--path"])
                .arg(source)
                .arg("--root")
                .arg(stage.path())
                .current_dir(stage.path())
                .env("CARGO_TARGET_DIR", stage.path().join("target"))
                .env("CARGO_BUILD_BUILD_DIR", stage.path().join("target"));
            if offline {
                command.arg("--offline");
            }
            run(&command, stop, SOURCE_TIMEOUT, log)?;
            fs::remove_dir_all(stage.path().join("target")).or_else(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    Ok(())
                } else {
                    Err(error)
                }
            })?;
            (executable, "cargo_source", None)
        }
        Provider::OfficialInstaller {
            artifact,
            arguments,
        } => {
            let installer = cache(
                registry.managed_path(),
                root.path(),
                artifact,
                offline,
                stop,
                log,
            )?;
            let path = stage.path().join("installer.exe");
            fs::copy(installer, &path)?;
            ensure!(
                file_digest(&path)? == artifact.sha256,
                "Installer bytes changed"
            );
            run(
                Command::new(path).args(arguments).current_dir(stage.path()),
                stop,
                SOURCE_TIMEOUT,
                log,
            )?;
            return Ok(());
        }
        Provider::Winget { package_id } => {
            ensure!(!offline, "WinGet provider is unavailable offline");
            let winget = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is missing")?;
            let winget = PathBuf::from(winget).join("Microsoft/WindowsApps/winget.exe");
            run(
                Command::new(winget)
                    .args([
                        "install",
                        "--id",
                        package_id,
                        "--exact",
                        "--version",
                        &package.version,
                        "--source",
                        "winget",
                        "--scope",
                        "user",
                        "--silent",
                        "--disable-interactivity",
                        "--accept-package-agreements",
                        "--accept-source-agreements",
                    ])
                    .current_dir(stage.path()),
                stop,
                SOURCE_TIMEOUT,
                log,
            )?;
            return Ok(());
        }
        Provider::Manual { .. } => bail!("Manual prerequisites require operator action"),
    };
    checkpoint(stop)?;
    ensure!(
        !stage.path().join("receipt.json").exists(),
        "Archive contains a reserved receipt path"
    );
    let suffix = stage
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("staging-"))
        .context("No staging name")?;
    let generation = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let installed = base.join(format!("install-{generation:016x}-{suffix}"));
    fs::rename(stage.path(), &installed)?;
    // A generation becomes discoverable only after its executable runs at the final path.
    let binary = installed.join(executable);
    ensure!(
        binary.canonicalize()?.starts_with(&installed),
        "Executable escaped its installation directory"
    );
    let found = registry
        .probe(tool, &binary)
        .context("Validate the installed executable at its final path")?;
    ensure!(
        package.matches_version(tool, &found),
        "Expected {} but provider reported {found}",
        package.version
    );
    let mut entrypoints = std::collections::BTreeMap::new();
    if tool == "node" {
        let bin = executable
            .parent()
            .context("Node package has no executable directory")?;
        for descendant in [
            "npm.cmd",
            "node_modules/npm/bin/npm-cli.js",
            "node_modules/npm/package.json",
        ] {
            let relative = bin.join(descendant);
            let path = installed.join(&relative);
            if path.is_file() {
                ensure!(
                    path.canonicalize()?.starts_with(&installed),
                    "Node entry point escaped its package"
                );
                entrypoints.insert(relative, file_digest(&path)?);
            }
        }
    }
    let receipt = Receipt {
        schema: 1,
        tool: tool.into(),
        version: found,
        executable: executable.clone(),
        executable_sha256: file_digest(&binary)?,
        provider: provider.into(),
        package_sha256: sha256,
        entrypoints,
    };
    checkpoint(stop)?;
    write_json(&installed.join("receipt.json"), &receipt)?;
    Ok(())
}

fn extract(archive: &Path, destination: &Path, stop: &AtomicBool) -> Result<()> {
    let mut archive = ZipArchive::new(File::open(archive)?)?;
    ensure!(archive.len() <= 30_000, "Too many archive entries");
    let mut bytes_left = MAX_EXPANDED;
    for index in 0..archive.len() {
        checkpoint(stop)?;
        let mut entry = archive.by_index(index)?;
        let path = entry.enclosed_name().context("Unsafe archive path")?;
        ensure!(
            safe_relative(&path) && !entry.name()?.contains('\\') && !entry.is_symlink(),
            "Unsafe archive entry"
        );
        let target = destination.join(path);
        if entry.is_dir() {
            fs::create_dir_all(target)?;
            continue;
        }
        ensure!(entry.is_file(), "Unsupported archive entry");
        fs::create_dir_all(target.parent().context("Archive entry has no parent")?)?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        let mut buffer = vec![0; 128 * 1024];
        loop {
            checkpoint(stop)?;
            let size = entry.read(&mut buffer)?;
            if size == 0 {
                break;
            }
            bytes_left = bytes_left
                .checked_sub(size as u64)
                .context("Archive expansion exceeds limit")?;
            output.write_all(&buffer[..size])?;
        }
    }
    Ok(())
}

fn cache(
    managed: &Path,
    previous: &Path,
    artifact: &Artifact,
    offline: bool,
    stop: &AtomicBool,
    log: &mut File,
) -> Result<PathBuf> {
    let former = previous.join("cache").join(&artifact.sha256);
    if previous != managed
        && former.is_file()
        && fs::metadata(&former)?.len() <= MAX_DOWNLOAD
        && file_digest(&former)? == artifact.sha256
    {
        writeln!(log, "legacy cache hit {}", artifact.sha256)?;
        return Ok(former);
    }
    let folder = managed.join("cache");
    fs::create_dir_all(&folder)?;
    let destination = folder.join(&artifact.sha256);
    if destination.exists() {
        ensure!(
            fs::metadata(&destination)?.len() <= MAX_DOWNLOAD,
            "Cached artifact exceeds size limit"
        );
        if file_digest(&destination)? == artifact.sha256 {
            writeln!(log, "cache hit {}", artifact.sha256)?;
            return Ok(destination);
        }
        ensure!(!offline, "Cached artifact failed integrity verification");
    }
    ensure!(
        !offline,
        "Required artifact is absent from the verified cache"
    );
    let output = tempfile::NamedTempFile::new_in(&folder)?;
    let max = MAX_DOWNLOAD.to_string();
    // Use Windows' HTTPS client with a fixed invocation and disable local curl configuration.
    let curl = PathBuf::from(std::env::var_os("SystemRoot").context("SystemRoot is missing")?)
        .join("System32")
        .join(exe_name("curl"));
    run(
        Command::new(curl)
            .args([
                "-q",
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-filesize",
                &max,
                "--connect-timeout",
                "15",
                "--output",
            ])
            .arg(output.path())
            .arg("--url")
            .arg(&artifact.url)
            .current_dir(&folder),
        stop,
        Duration::from_secs(300),
        log,
    )?;
    ensure!(
        fs::metadata(output.path())?.len() <= MAX_DOWNLOAD,
        "Downloaded artifact exceeds size limit"
    );
    ensure!(
        file_digest(output.path())? == artifact.sha256,
        "Downloaded artifact failed integrity verification"
    );
    checkpoint(stop)?;
    output.as_file().sync_all()?;
    output.persist(&destination)?;
    Ok(destination)
}

pub(crate) fn checkpoint(stop: &AtomicBool) -> Result<()> {
    ensure!(!stop.load(Ordering::Acquire), "Job cancellation requested");
    Ok(())
}

struct ProcessJob(HANDLE);

impl Drop for ProcessJob {
    fn drop(&mut self) {
        // The handle owns the lifetime of the installer's process tree.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Invocation {
    program: PathBuf,
    arguments: Vec<String>,
    directory: PathBuf,
    environment: Vec<(String, Option<String>)>,
}

const MAX_INVOCATION: usize = 128 * 1024;

pub fn provider_worker() -> Result<()> {
    ensure!(
        !crate::pipe::current_token_is_elevated()?,
        "Provider workers require a standard user token"
    );
    let mut input = Vec::new();
    io::stdin()
        .take((MAX_INVOCATION + 1) as u64)
        .read_to_end(&mut input)?;
    ensure!(
        input.len() <= MAX_INVOCATION,
        "Provider invocation exceeds the size limit"
    );
    let invocation: Invocation =
        serde_json::from_slice(&input).context("Read provider invocation")?;
    ensure!(
        invocation.program.is_absolute() && invocation.directory.is_absolute(),
        "Provider paths must be absolute"
    );
    let mut command = Command::new(invocation.program);
    command
        .args(invocation.arguments)
        .current_dir(invocation.directory)
        .stdin(Stdio::null());
    for (key, value) in invocation.environment {
        match value {
            Some(value) => {
                command.env(key, value);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    let status = command.status()?;
    ensure!(status.success(), "Provider subprocess failed with {status}");
    Ok(())
}

fn run(command: &Command, stop: &AtomicBool, limit: Duration, log: &mut File) -> Result<()> {
    checkpoint(stop)?;
    let arguments = command
        .get_args()
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .context("Provider arguments must be UTF-8")
        })
        .collect::<Result<Vec<_>>>()?;
    let environment = command
        .get_envs()
        .map(|(key, value)| {
            let key = key
                .to_str()
                .context("Provider environment key must be UTF-8")?;
            let value = value
                .map(|value| {
                    value
                        .to_str()
                        .map(str::to_owned)
                        .context("Provider environment value must be UTF-8")
                })
                .transpose()?;
            Ok((key.to_owned(), value))
        })
        .collect::<Result<Vec<_>>>()?;
    let invocation = Invocation {
        program: command.get_program().into(),
        arguments,
        directory: command
            .get_current_dir()
            .context("Provider work directory is required")?
            .into(),
        environment,
    };
    let invocation = serde_json::to_vec(&invocation)?;
    ensure!(
        invocation.len() <= MAX_INVOCATION,
        "Provider invocation exceeds the size limit"
    );
    let capture = tempfile::tempfile()?;
    // SAFETY: All pointers reference initialized values for the duration of the Win32 calls.
    let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    ensure!(!handle.is_null(), "Unable to create installer job object");
    let job = ProcessJob(handle);
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    ensure!(
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } != 0,
        "Unable to set installer job limits"
    );
    let mut child = Command::new(std::env::current_exe()?)
        .arg("__provider-worker")
        .stdin(Stdio::piped())
        .stdout(capture.try_clone()?)
        .stderr(capture.try_clone()?)
        .creation_flags(0x0800_0000)
        .spawn()?;
    if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle().cast()) } == 0 {
        let error = io::Error::last_os_error();
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context("Unable to contain provider worker");
    }
    // The worker cannot start the provider before assignment to the job.
    child
        .stdin
        .take()
        .context("Provider worker lacks input")?
        .write_all(&invocation)?;
    let until = Instant::now() + limit;
    let result = loop {
        if stop.load(Ordering::Acquire)
            || Instant::now() >= until
            || capture.metadata()?.len() > 1024 * 1024
        {
            drop(job);
            let _ = child.wait();
            bail!("Provider cancelled, timed out or exceeded the output limit");
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(50));
    };
    drop(job);
    use std::io::Seek;
    (&capture).rewind()?;
    io::copy(&mut capture.take(1024 * 1024), log)?;
    ensure!(result.success(), "Provider failed with {result}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_rejects_corruption_and_uses_verified_bytes_offline() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let root = Root::at(scratch.path())?;
        let artifact = Artifact {
            url: "https://example.invalid/package.zip".into(),
            sha256: digest(b"fixture"),
        };
        let path = root.path().join("cache").join(&artifact.sha256);
        fs::create_dir_all(path.parent().unwrap())?;
        let mut log = tempfile::tempfile()?;
        let stop = AtomicBool::new(false);
        fs::write(&path, b"corrupt")?;
        assert!(cache(root.path(), root.path(), &artifact, true, &stop, &mut log).is_err());
        fs::write(&path, b"fixture")?;
        assert_eq!(
            cache(root.path(), root.path(), &artifact, true, &stop, &mut log)?,
            path
        );
        Ok(())
    }
}
