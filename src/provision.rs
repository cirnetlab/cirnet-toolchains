use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use std::{
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::Stdio,
    thread,
    time::Instant,
};
#[cfg(windows)]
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
        Environment, Identity, Receipt, Registry, Requirement, exe_name, safe_relative,
        version_tuple,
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
    OfficialTar {
        artifact: Artifact,
        executable: PathBuf,
        #[serde(
            default = "default_tar_strip",
            skip_serializing_if = "is_default_tar_strip"
        )]
        strip_components: u8,
    },
    GitSource {
        artifact: Artifact,
    },
    QtOnline {
        artifact: Artifact,
        installer_version: String,
        component: String,
    },
    Rustup {
        artifact: Artifact,
        component: Option<String>,
    },
    NpmLock,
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

fn default_tar_strip() -> u8 {
    1
}

fn is_default_tar_strip(value: &u8) -> bool {
    *value == default_tar_strip()
}

impl Package {
    pub(crate) fn workspace_shareable(&self) -> bool {
        matches!(
            self.provider,
            Provider::PortableZip { .. } | Provider::OfficialTar { .. }
        )
    }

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
            Provider::GitSource { artifact } => {
                ensure!(
                    cfg!(target_os = "linux"),
                    "Git source provider requires Linux"
                );
                validate_artifact(artifact)?;
            }
            Provider::PortableZip {
                artifact,
                executable,
            }
            | Provider::OfficialTar {
                artifact,
                executable,
                ..
            } => {
                validate_artifact(artifact)?;
                validate_executable(executable)?;
            }
            Provider::QtOnline {
                artifact,
                installer_version,
                component,
            } => {
                validate_artifact(artifact)?;
                let platform = if cfg!(windows) {
                    "win64_msvc2022_64"
                } else {
                    "linux_gcc_64"
                };
                ensure!(
                    version_tuple(installer_version).is_some()
                        && component
                            == &format!("qt.qt6.{}.{platform}", self.version.replace('.', ""),),
                    "Invalid Qt SDK selection"
                );
            }
            Provider::Rustup {
                artifact,
                component,
            } => {
                validate_artifact(artifact)?;
                ensure!(
                    component.as_deref().is_none_or(|c| matches!(
                        c,
                        "rustfmt" | "clippy" | "rust-src" | "llvm-tools-preview"
                    )),
                    "Unsupported Rustup component"
                );
            }
            Provider::OfficialInstaller {
                artifact,
                arguments,
            } => {
                ensure!(
                    cfg!(windows),
                    "Windows installer is unavailable on this platform"
                );
                validate_artifact(artifact)?;
                ensure!(
                    arguments.len() <= 32 && arguments.iter().all(|arg| arg.len() <= 2048),
                    "Invalid installer arguments"
                );
            }
            Provider::Winget { package_id } => ensure!(
                cfg!(windows)
                    && !package_id.starts_with('-')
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
            Provider::NpmLock => {
                bail!("The npm_lock provider is selected from a repository lockfile")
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

    pub(crate) fn matches_workspace_identity(
        &self,
        tool: &Identity,
        lock: Option<&String>,
    ) -> bool {
        self.matches_version(&tool.tool, &tool.version)
            && match &self.provider {
                Provider::PortableZip { artifact, .. }
                | Provider::OfficialTar { artifact, .. }
                | Provider::GitSource { artifact }
                | Provider::QtOnline { artifact, .. } => {
                    tool.package_sha256.as_ref() == Some(&artifact.sha256)
                }
                Provider::NpmLock => {
                    tool.source == "npm_lock" && tool.package_sha256.as_ref() == lock
                }
                _ => true,
            }
    }

    pub(crate) fn receipt_artifact(
        &self,
        tool: &str,
        version: &str,
    ) -> Option<(&'static str, &str)> {
        if !self.matches_version(tool, version) {
            return None;
        }
        match &self.provider {
            Provider::PortableZip { artifact, .. } => Some(("portable_zip", &artifact.sha256)),
            Provider::OfficialTar { artifact, .. } => Some(("official_tar", &artifact.sha256)),
            Provider::GitSource { artifact } => Some(("git_source", &artifact.sha256)),
            Provider::QtOnline { artifact, .. } => Some(("qt_online", &artifact.sha256)),
            _ => None,
        }
    }

    fn requires_approval(&self) -> bool {
        matches!(
            self.provider,
            Provider::OfficialInstaller { .. }
                | Provider::QtOnline { .. }
                | Provider::Winget { .. }
                | Provider::CargoSource { .. }
                | Provider::GitSource { .. }
        )
    }
}

fn validate_executable(path: &Path) -> Result<()> {
    ensure!(
        safe_relative(path)
            && (!cfg!(windows)
                || path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))),
        "A provider executable must use a safe platform-relative path"
    );
    Ok(())
}

pub(crate) fn valid_digest(value: &str) -> bool {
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
        let node_will_install = steps.iter().any(|step: &Step| {
            step.tool == "node" && matches!(step.disposition, "install" | "repair")
        });
        let installed = environment
            .tools
            .iter()
            .find(|identity| identity.tool == tool);
        let mut package = registry
            .config
            .packages
            .get(&tool)
            .into_iter()
            .flatten()
            .filter(|package| requirement.accepts(&package.version))
            .max_by_key(|package| crate::registry::version_order(&package.version))
            .cloned()
            .or_else(|| rust_package(&tool, &requirement, &environment, &steps));
        if package.is_none()
            && Registry::web_package(&tool).is_some()
            && let Some(version) = registry
                .web_version(
                    &environment.repository,
                    environment.revision.as_deref(),
                    &tool,
                    &environment.inputs,
                )?
                .filter(|version| requirement.accepts(version))
        {
            package = Some(Package {
                version,
                provider: Provider::NpmLock,
            });
        }
        let (mut disposition, mut package) = match (installed, package) {
            (Some(_), _) if operation == Operation::Verify => ("verify", None),
            (None, _) if operation == Operation::Verify => ("missing", None),
            (None, _) if tool == "npm" && node_will_install => ("bundled", None),
            (None, _)
                if matches!(tool.as_str(), "clang-tidy" | "llvm-cov")
                    && steps.iter().any(|step| {
                        step.tool == "clang" && matches!(step.disposition, "install" | "repair")
                    }) =>
            {
                ("bundled", None)
            }
            (None, _)
                if tool == "cargo"
                    && steps.iter().any(|step| {
                        step.tool == "rustc" && matches!(step.disposition, "install" | "repair")
                    }) =>
            {
                ("bundled", None)
            }
            (None, _)
                if tool == "pip"
                    && steps.iter().any(|step| {
                        step.tool == "python" && matches!(step.disposition, "install" | "repair")
                    }) =>
            {
                ("bundled", None)
            }
            (None, Some(package))
                if offline
                    && matches!(
                        package.provider,
                        Provider::Rustup { .. } | Provider::QtOnline { .. }
                    ) =>
            {
                ("offline", Some(package))
            }
            (Some(identity), Some(package))
                if operation == Operation::Update
                    && crate::registry::version_order(&package.version)
                        > crate::registry::version_order(&identity.version) =>
            {
                ("install", Some(package))
            }
            (Some(identity), Some(package))
                if matches!(operation, Operation::Repair | Operation::Setup)
                    && ((tool == "node" && environment.missing.contains_key("npm"))
                        || (tool == "python" && environment.missing.contains_key("pip"))
                        || (tool == "clang"
                            && ["clang-tidy", "llvm-cov"]
                                .iter()
                                .any(|id| environment.missing.contains_key(*id))))
                    && package.matches_version(&tool, &identity.version) =>
            {
                ("repair", Some(package))
            }
            (Some(_), _) => ("reuse", None),
            (None, Some(package)) if matches!(package.provider, Provider::Manual { .. }) => {
                ("manual", Some(package))
            }
            (None, Some(package))
                if registry.has_generation(&tool, &package.version, &environment.inputs) =>
            {
                ("repair", Some(package))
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
                        && matches!(
                            step.disposition,
                            "manual" | "missing" | "blocked" | "offline"
                        )
                })
            })
            .cloned()
            .collect();
        if matches!(
            disposition,
            "install" | "repair" | "bundled" | "manual" | "missing" | "offline"
        ) && !blocked_by.is_empty()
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
            ("offline", _) => {
                Some("An already installed compatible kit is required in offline mode.".into())
            }
            _ => None,
        };
        if matches!(disposition, "manual" | "offline") {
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
        registry.stores(),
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

fn rust_package(
    tool: &str,
    requirement: &Requirement,
    environment: &Environment,
    steps: &[Step],
) -> Option<Package> {
    let component = match tool {
        "rustc" | "rustup" => None,
        "cargo-clippy" => Some("clippy"),
        "rustfmt" | "rust-src" | "llvm-tools-preview" => Some(tool),
        _ => return None,
    };
    let pin: serde_json::Value = serde_json::from_str(if cfg!(windows) {
        include_str!("../registry/bootstrap.json")
    } else {
        include_str!("../registry/bootstrap-linux-x64.json")
    })
    .ok()?;
    let artifact = Artifact {
        url: pin["rustup"]["url"].as_str()?.into(),
        sha256: pin["rustup"]["sha256"].as_str()?.into(),
    };
    let selected = if tool == "rustup" {
        pin["rustup"]["version"].as_str()?
    } else {
        requirement
            .exact
            .as_deref()
            .or_else(|| {
                environment
                    .tools
                    .iter()
                    .find(|t| t.tool == "rustc")
                    .map(|t| t.version.as_str())
            })
            .or_else(|| {
                steps
                    .iter()
                    .find(|s| s.tool == "rustc")
                    .and_then(|s| s.package.as_ref())
                    .map(|p| p.version.as_str())
            })
            .unwrap_or(pin["rust_version"].as_str()?)
    };
    if tool == "rustc" && !requirement.accepts(selected) {
        return None;
    }
    if selected.split('.').count() != 3
        || !selected.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    Some(Package {
        version: selected.into(),
        provider: Provider::Rustup {
            artifact,
            component: component.map(str::to_owned),
        },
    })
}

fn owner_action(tool: &str) -> &'static str {
    match tool {
        "msvc" => "Install the Visual Studio 2022 x64 C++ Build Tools workload.",
        "windows-sdk" => {
            "Install an x64 Windows SDK with C++ headers, libraries, rc.exe and mt.exe."
        }
        "make" => "Have the owner provision the Ubuntu build tools (build-essential).",
        "cxx" => {
            "Have the owner provision the Ubuntu C++ compiler and development libraries (build-essential)."
        }
        "pkg-config" => {
            "Have the owner provision pkg-config for the selected native development libraries."
        }
        "git" if cfg!(target_os = "linux") => {
            "Select a compatible system Git or review the pinned user-level build. Have the owner provide the compiler, make and Git development libraries."
        }
        "qt-system-libs" => {
            "Have the owner provide the OpenGL, XCB and xkbcommon development packages for the Qt kit."
        }
        "python" | "pip" if cfg!(target_os = "linux") => {
            "Have the owner provision a compatible Python 3 and pip, or configure their verified user-level distribution."
        }
        "qt" if cfg!(target_os = "linux") => {
            "Select an owner-approved Qt 6 development kit, including Widgets, Concurrent and Test. Configure its qmake6 path if needed."
        }
        "qt" => {
            "Configure QTDIR for a compatible MSVC x64 Qt kit with Widgets, Concurrent and Test."
        }
        "pip" => "Use a compatible Python runtime that includes pip.",
        "rustc" | "cargo" => {
            "Install the repository's pinned native x64 Rust toolchain with rustup."
        }
        "rust-src" | "llvm-tools-preview" | "rustfmt" | "cargo-clippy" => {
            "Install the requested component into the selected Rust toolchain."
        }
        "npm" => "Use a compatible Node.js distribution that includes npm.",
        "clang" | "clang-tidy" | "llvm-cov" => {
            "Select a compatible LLVM distribution with the required tools in one bin directory."
        }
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
            if matches!(package.provider, Provider::NpmLock) {
                install_web(
                    registry,
                    &plan.environment,
                    &step.tool,
                    plan.offline,
                    stop,
                    log,
                )?;
            } else {
                install(root, registry, &step.tool, package, plan.offline, stop, log)?;
            }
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
        plan.environment.inputs == resolved.inputs,
        "Repository inputs changed during provisioning"
    );
    if plan.operation == Operation::Verify {
        ensure!(
            plan.environment.fingerprint == resolved.fingerprint,
            "Verified environment changed after review. Review a fresh preview."
        );
    }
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
                resolved.tools.iter().any(|tool| {
                    tool.tool == step.tool
                        && (matches!(
                            package.provider,
                            Provider::Rustup {
                                component: Some(_),
                                ..
                            }
                        ) || package.matches_workspace_identity(
                            tool,
                            Registry::web_lock(&resolved.inputs, &step.tool),
                        ))
                }),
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
    let store = registry.package_store(tool);
    let base = store.join("packages").join(tool);
    fs::create_dir_all(&base)?;
    ensure!(
        base.canonicalize()? == base,
        "Package directory must not redirect"
    );
    let stage = tempfile::Builder::new()
        .prefix("staging-")
        .tempdir_in(&base)?;
    let (executable, provider, sha256): (&Path, &str, Option<String>) = match &package.provider {
        Provider::PortableZip {
            artifact,
            executable,
        } => {
            let archive = cache(store, root.path(), artifact, offline, stop, log)?;
            extract(&archive, stage.path(), stop)?;
            (executable, "portable_zip", Some(artifact.sha256.clone()))
        }
        Provider::GitSource { artifact } => {
            let archive = cache(store, root.path(), artifact, offline, stop, log)?;
            let source = tempfile::tempdir_in(&base)?;
            extract_tar(&archive, source.path(), 1, stop, log)?;
            let mut make = Command::new(system_tool("make")?);
            make.current_dir(source.path())
                .env_remove("MAKEFLAGS")
                .args([
                    "-j2",
                    "RUNTIME_PREFIX=YesPlease",
                    "prefix=/usr",
                    "NO_TCLTK=YesPlease",
                    "NO_GETTEXT=YesPlease",
                    "NO_PERL=YesPlease",
                ])
                .arg(format!("DESTDIR={}", stage.path().display()))
                .arg("install");
            run(&make, stop, SOURCE_TIMEOUT, log)
                .context("Git source build requires make, a C compiler, and the Ubuntu curl, OpenSSL, zlib and expat development libraries")?;
            (
                Path::new("usr/bin/git"),
                "git_source",
                Some(artifact.sha256.clone()),
            )
        }
        Provider::OfficialTar {
            artifact,
            executable,
            strip_components,
        } => {
            let archive = cache(store, root.path(), artifact, offline, stop, log)?;
            extract_tar(&archive, stage.path(), *strip_components, stop, log)?;
            (executable, "official_tar", Some(artifact.sha256.clone()))
        }
        Provider::QtOnline {
            artifact,
            installer_version,
            component,
        } => {
            ensure!(!offline, "Qt Online Installer requires network access");
            let installer = cache(store, root.path(), artifact, false, stop, log)?;
            let exe = stage
                .path()
                .join(exe_name(&format!("qt-online-{installer_version}")));
            fs::copy(installer, &exe)?;
            ensure!(
                file_digest(&exe)? == artifact.sha256,
                "Qt installer bytes changed"
            );
            #[cfg(windows)]
            {
                let powershell = system_tool("WindowsPowerShell/v1.0/powershell.exe")?;
                let verify = "$s=Get-AuthenticodeSignature -LiteralPath $env:CIRNET_QT_INSTALLER; if ($s.Status -ne 'Valid' -or $s.SignerCertificate.Subject -notlike 'CN=The QT Company Oy,*') { exit 1 }";
                run(
                    Command::new(powershell)
                        .current_dir(stage.path())
                        .args(["-NoProfile", "-NonInteractive", "-Command", verify])
                        .env("CIRNET_QT_INSTALLER", &exe),
                    stop,
                    Duration::from_secs(45),
                    log,
                )
                .context("Qt installer Authenticode verification failed")?;
            }
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&exe, fs::Permissions::from_mode(0o700))?;
            }
            let destination = base.join(format!(
                "install-{:016x}",
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
            let mut installer = Command::new(exe);
            installer
                .current_dir(stage.path())
                .arg("--root")
                .arg(&destination)
                .args(["--accept-licenses", "--confirm-command"]);
            #[cfg(target_os = "linux")]
            installer
                .arg("--default-answer")
                .env("QT_QPA_PLATFORM", "offscreen");
            installer.args(["install", component]);
            run(&installer, stop, SOURCE_TIMEOUT, log)?;
            let relative = PathBuf::from(&package.version).join(if cfg!(windows) {
                "msvc2022_64/bin/qmake.exe"
            } else {
                "gcc_64/bin/qmake"
            });
            finish_install(
                registry,
                tool,
                package,
                &destination,
                &relative,
                "qt_online",
                Some(artifact.sha256.clone()),
                stop,
                log,
            )?;
            return Ok(());
        }
        Provider::Rustup {
            artifact,
            component,
        } => {
            return install_rustup(
                root,
                registry,
                tool,
                &package.version,
                artifact,
                component.as_deref(),
                offline,
                stop,
                log,
            );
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
            let target = stage.path().join("target");
            #[cfg(windows)]
            let target = {
                // MSVC cannot link Cargo outputs with a verbatim drive prefix.
                // The staging directory is already validated as a local drive path.
                let path = target
                    .to_str()
                    .context("Cargo build directory must be UTF-8")?;
                Path::new(path.strip_prefix(r"\\?\").unwrap_or(path))
            };
            command
                .args(["install", "--locked", "--path"])
                .arg(source)
                .arg("--root")
                .arg(stage.path())
                .current_dir(stage.path())
                .env("CARGO_TARGET_DIR", target.as_os_str())
                .env("CARGO_BUILD_BUILD_DIR", target.as_os_str());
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
            let installer = cache(store, root.path(), artifact, offline, stop, log)?;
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
        Provider::NpmLock => bail!("Repository-scoped provider requires its environment"),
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
    finish_install(
        registry, tool, package, &installed, executable, provider, sha256, stop, log,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_install(
    registry: &Registry,
    tool: &str,
    package: &Package,
    installed: &Path,
    executable: &Path,
    provider: &str,
    sha256: Option<String>,
    stop: &AtomicBool,
    log: &mut File,
) -> Result<()> {
    // A generation becomes discoverable only after its executable runs at the final path.
    let binary = installed.join(executable);
    ensure!(
        binary.canonicalize()?.starts_with(installed),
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
    if cfg!(windows)
        && tool == "python"
        && !installed
            .join("Lib/site-packages/pip/__main__.py")
            .is_file()
    {
        run(
            Command::new(&binary).current_dir(installed).args([
                "-I",
                "-m",
                "ensurepip",
                "--default-pip",
            ]),
            stop,
            SOURCE_TIMEOUT,
            log,
        )?;
    }
    let mut entrypoints = std::collections::BTreeMap::new();
    if tool == "clang" {
        let bin = executable
            .parent()
            .context("LLVM executable directory is missing")?;
        for id in ["clang-tidy", "llvm-cov"] {
            let path = installed.join(bin).join(exe_name(id));
            if path.is_file() {
                let path = path.canonicalize()?;
                let relative = path
                    .strip_prefix(installed)
                    .context("LLVM entry point escaped its package")?;
                entrypoints.insert(relative.to_owned(), file_digest(&path)?);
            }
        }
    }
    #[cfg(target_os = "linux")]
    if tool == "qt" {
        for file in
            crate::registry::linux_qt_files(&binary).context("Qt kit lacks required modules")?
        {
            let path = file
                .strip_prefix(installed)
                .context("Qt kit resolves outside its generation")?;
            entrypoints.insert(path.to_owned(), file_digest(&file)?);
        }
    }
    if tool == "node" {
        let bin = executable
            .parent()
            .context("Node package has no executable directory")?;
        let descendants = if cfg!(windows) {
            [
                "npm.cmd",
                "node_modules/npm/bin/npm-cli.js",
                "node_modules/npm/package.json",
            ]
        } else {
            [
                "npm",
                "../lib/node_modules/npm/bin/npm-cli.js",
                "../lib/node_modules/npm/package.json",
            ]
        };
        for descendant in descendants {
            let relative = bin.join(descendant);
            let path = installed.join(&relative);
            if path.is_file() {
                let path = path.canonicalize()?;
                ensure!(
                    path.starts_with(installed),
                    "Node entry point escaped its package"
                );
                entrypoints.insert(
                    path.strip_prefix(installed)?.to_owned(),
                    file_digest(&path)?,
                );
            }
        }
    }
    if cfg!(windows) && tool == "python" {
        for name in [
            "Lib/site-packages/pip/__main__.py",
            "Lib/site-packages/pip/__init__.py",
        ] {
            let relative = PathBuf::from(name);
            let path = installed.join(&relative).canonicalize()?;
            ensure!(
                path.starts_with(installed),
                "Bundled pip entry point escaped its package"
            );
            entrypoints.insert(relative, file_digest(&path)?);
        }
    }
    if cfg!(windows) && tool == "qt" {
        let relative = executable.with_file_name("windeployqt.exe");
        let path = installed.join(&relative).canonicalize()?;
        ensure!(
            path.starts_with(installed),
            "Qt deployment tool escaped its package"
        );
        entrypoints.insert(relative, file_digest(&path)?);
    }
    let receipt = Receipt {
        schema: 1,
        tool: tool.into(),
        version: found,
        executable: executable.to_owned(),
        executable_sha256: file_digest(&binary)?,
        provider: provider.into(),
        package_sha256: sha256,
        entrypoints,
    };
    checkpoint(stop)?;
    write_json(&installed.join("receipt.json"), &receipt)?;
    Ok(())
}

fn install_web(
    registry: &Registry,
    selected: &Environment,
    id: &str,
    offline: bool,
    stop: &AtomicBool,
    log: &mut File,
) -> Result<()> {
    let target = registry
        .web_root(&selected.inputs, id)
        .context("npm provisioning requires a package-lock.json")?;
    let environment = registry.resolve_with(
        &selected.repository,
        selected.revision.as_deref(),
        selected.verification,
        &["npm".into()],
    )?;
    let npm = environment
        .tools
        .iter()
        .find(|tool| tool.tool == "npm")
        .context("A resolved npm is required")?;
    let node = environment
        .tools
        .iter()
        .find(|tool| tool.tool == "node")
        .context("A resolved Node is required")?;
    let cli = npm
        .entrypoints
        .keys()
        .find(|path| path.file_name().is_some_and(|name| name == "npm-cli.js"))
        .context("The npm CLI identity is missing")?;
    let (_, lock) = registry
        .web_inputs(
            &selected.repository,
            selected.revision.as_deref(),
            &selected.inputs,
            id,
        )?
        .context("npm package inputs are missing")?;
    let (manifest, lock) = staged_web_lock(id, &lock)?;

    let generations = target.join("generations");
    fs::create_dir_all(&generations)?;
    // Windows CreateProcess requires a short working directory even when the final generation can use a long path.
    let staging = registry.stores()[2].join("stage");
    fs::create_dir_all(&staging)?;
    ensure!(
        generations.canonicalize()? == generations && staging.canonicalize()? == staging,
        "npm storage must not redirect"
    );
    let stage = tempfile::Builder::new()
        .prefix("npm-")
        .tempdir_in(&staging)?;
    let name = generation_name(&stage)?;
    let destination = generations.join(&name);
    fs::write(stage.path().join("package.json"), manifest)?;
    fs::write(stage.path().join("package-lock.json"), lock)?;
    let user_config = stage.path().join("user.npmrc");
    let global_config = stage.path().join("global.npmrc");
    fs::write(&user_config, [])?;
    fs::write(&global_config, [])?;
    let mut command = Command::new(&node.executable);
    command
        .current_dir(stage.path())
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .arg(cli)
        .args([
            "ci",
            "--ignore-scripts",
            "--include=dev",
            "--no-audit",
            "--no-fund",
            "--registry=https://registry.npmjs.org/",
        ])
        .arg("--userconfig")
        .arg(&user_config)
        .arg("--globalconfig")
        .arg(&global_config)
        .arg("--cache")
        .arg(registry.stores()[2].join("npm-cache"));
    if offline {
        command.arg("--offline");
    }
    #[cfg(target_os = "linux")]
    command.arg("--no-bin-links");
    run(&command, stop, SOURCE_TIMEOUT, log)?;
    let proof =
        Registry::web_proof(stage.path(), id).context("Installed npm entry points are missing")?;
    if id == "playwright" {
        let modules = stage.path().join("node_modules");
        let browsers = match Registry::web_generations(&target).find_map(|previous| {
            registry
                .verified_browser(&previous, &modules)
                .map(|(root, _)| root)
        }) {
            Some(root) => root,
            None => {
                ensure!(
                    !offline,
                    "Verified Chromium is unavailable offline. Retain a valid generation or repair online."
                );
                provision_browser(registry, &node.executable, &modules, stop, log)?
            }
        };
        let mut verification = Registry::browser_files(&modules, &browsers)
            .context("Chromium and headless shell were not installed")?;
        let manifest = modules.join("playwright-core/browsers.json");
        let manifest_digest = verification
            .remove(&manifest)
            .context("Browser manifest is absent")?;
        verification.insert(
            destination.join("node_modules/playwright-core/browsers.json"),
            manifest_digest,
        );
        write_json(&stage.path().join("browser-proof.json"), &verification)?;
        if browsers.parent() == Some(registry.browser_store().as_path()) {
            write_json(
                &stage.path().join("browser-generation.json"),
                &browsers
                    .file_name()
                    .and_then(|name| name.to_str())
                    .context("Browser generation name is invalid")?,
            )?;
        }
    }
    write_json(&stage.path().join("package-proof.json"), &proof)?;
    write_json(
        &stage.path().join("tree-proof.json"),
        &Registry::web_tree(stage.path())?,
    )?;
    checkpoint(stop)?;
    fs::rename(stage.path(), &destination).context("Activate verified npm generation")?;
    Ok(())
}

fn generation_name(stage: &tempfile::TempDir) -> Result<String> {
    let suffix = stage
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .context("Invalid staging directory")?;
    Ok(format!(
        "install-{:016x}-{suffix}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ))
}

fn provision_browser(
    registry: &Registry,
    node: &Path,
    modules: &Path,
    stop: &AtomicBool,
    log: &mut File,
) -> Result<PathBuf> {
    let root = registry.browser_store();
    fs::create_dir_all(&root)?;
    ensure!(
        root.canonicalize()? == root,
        "Browser storage must not redirect"
    );
    let stage = tempfile::Builder::new().prefix("s-").tempdir_in(&root)?;
    let mut command = Command::new(node);
    for (name, _) in std::env::vars_os().filter(|(name, _)| {
        name.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("PLAYWRIGHT_")
    }) {
        command.env_remove(name);
    }
    command
        .current_dir(stage.path())
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .env(
            "PLAYWRIGHT_BROWSERS_PATH",
            crate::store::display_path(stage.path()),
        )
        .env("PLAYWRIGHT_SKIP_BROWSER_GC", "1")
        .arg(modules.join("playwright/cli.js"))
        .args(["install", "chromium"]);
    run(&command, stop, Duration::from_secs(300), log)?;
    let files = Registry::browser_files(modules, stage.path())
        .context("Chromium and headless shell were not installed")?;
    let token = stage
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("s-"))
        .context("Invalid browser staging directory")?;
    let destination = root.join(format!("g-{token}"));
    ensure!(
        Registry::browser_paths_fit(&files, stage.path(), &destination),
        "Chromium paths exceed the Windows runtime limit. Choose a shorter TestingRoot and retry."
    );
    checkpoint(stop)?;
    fs::rename(stage.path(), &destination).context("Publish verified browser generation")?;
    Ok(destination)
}

fn staged_web_lock(id: &str, bytes: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let (name, _) = Registry::web_package(id).context("Unknown npm tool")?;
    let metadata: serde_json::Value = serde_json::from_slice(bytes)?;
    let mut packages = metadata["packages"]
        .as_object()
        .context("npm lockfile version 2 or 3 is required")?
        .clone();
    // Exclude owner-local artifacts and preserve the npm registry pins for the tool's graph.
    packages.retain(|path, entry| {
        path.starts_with("node_modules/")
            && entry["link"] != true
            && entry["integrity"]
                .as_str()
                .is_some_and(|hash| hash.starts_with("sha512-"))
            && entry["resolved"]
                .as_str()
                .is_some_and(|url| url.starts_with("https://registry.npmjs.org/"))
    });
    let version = packages
        .get(&format!("node_modules/{name}"))
        .and_then(|item| item["version"].as_str())
        .context("The selected npm tool does not have a reviewed registry and integrity pin")?;
    let manifest = serde_json::json!({"name":"cirnet-toolchains-assets", "version":"0.0.0", "private":true, "dependencies":{name:version}});
    packages.insert(String::new(), manifest.clone());
    let lock = serde_json::json!({"name":"cirnet-toolchains-assets","version":"0.0.0","lockfileVersion":3,"requires":true,"packages":packages});
    Ok((serde_json::to_vec(&manifest)?, serde_json::to_vec(&lock)?))
}

fn system_tool(name: &str) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").context("SystemRoot is missing")?;
        Ok(Root::local_path(&PathBuf::from(root))?
            .join("System32")
            .join(name))
    }
    #[cfg(target_os = "linux")]
    {
        let executable = Path::new("/usr/bin").join(name);
        ensure!(
            executable.is_file(),
            "Missing system prerequisite: {}",
            executable.display()
        );
        Ok(executable)
    }
}

fn extract_tar(
    archive: &Path,
    destination: &Path,
    strip_components: u8,
    stop: &AtomicBool,
    log: &mut File,
) -> Result<()> {
    let mut command = Command::new(system_tool(&exe_name("tar"))?);
    command
        .current_dir(destination)
        .env_remove("TAR_OPTIONS")
        .arg("-xf")
        .arg(archive)
        .arg(format!("--strip-components={strip_components}"))
        .arg("-C")
        .arg(destination);
    #[cfg(target_os = "linux")]
    command.args(["--no-same-owner", "--no-same-permissions"]);
    run(&command, stop, SOURCE_TIMEOUT, log)
}

#[allow(clippy::too_many_arguments)]
fn install_rustup(
    root: &Root,
    registry: &Registry,
    tool: &str,
    version: &str,
    artifact: &Artifact,
    component: Option<&str>,
    offline: bool,
    stop: &AtomicBool,
    log: &mut File,
) -> Result<()> {
    ensure!(
        !offline,
        "Rustup provisioning needs its reviewed online distribution"
    );
    let store = registry.package_store("rustc");
    let cargo_home = store.join("rust/cargo");
    let rustup_home = store.join("rust/rustup");
    fs::create_dir_all(store)?;
    let runner = cargo_home.join("bin").join(exe_name("rustup"));
    let configure = |command: &mut Command| {
        command
            .current_dir(store)
            .env("CARGO_HOME", &cargo_home)
            .env("RUSTUP_HOME", &rustup_home)
            .env("RUSTUP_DIST_SERVER", "https://static.rust-lang.org")
            .env("RUSTUP_UPDATE_ROOT", "https://static.rust-lang.org/rustup")
            .env_remove("RUSTUP_TOOLCHAIN");
    };
    let identity = cargo_home.join("rustup-sha256");
    if !runner.is_file() {
        let cached = cache(store, root.path(), artifact, false, stop, log)?;
        let stage = tempfile::tempdir_in(store)?;
        let installer = stage.path().join(exe_name("rustup-init"));
        fs::copy(cached, &installer)?;
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&installer, fs::Permissions::from_mode(0o700))?;
        }
        ensure!(
            file_digest(&installer)? == artifact.sha256,
            "Rustup installer bytes changed"
        );
        let mut command = Command::new(installer);
        configure(&mut command);
        run(
            command.args([
                "-y",
                "--no-modify-path",
                "--default-host",
                crate::RUST_HOST,
                "--default-toolchain",
                "none",
                "--profile",
                "minimal",
            ]),
            stop,
            SOURCE_TIMEOUT,
            log,
        )?;
    }
    if !identity.is_file() {
        ensure!(
            file_digest(&runner)? == artifact.sha256,
            "Rustup runner differs from the pinned installer"
        );
        fs::write(&identity, &artifact.sha256)?;
    }
    ensure!(
        file_digest(&runner)? == artifact.sha256
            && fs::read_to_string(&identity)? == artifact.sha256,
        "Managed Rustup executable changed"
    );
    ensure!(
        registry.probe("rustup", &runner).is_ok(),
        "Managed Rustup is unavailable"
    );
    if tool == "rustup" {
        return Ok(());
    }
    let target = format!("{version}-{}", crate::RUST_HOST);
    let mut command = Command::new(runner);
    configure(&mut command);
    command.args([
        "toolchain",
        "install",
        &target,
        "--profile",
        "minimal",
        "--no-self-update",
    ]);
    if let Some(component) = component {
        command.args(["--component", component]);
    }
    run(&command, stop, SOURCE_TIMEOUT, log)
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
        && fs::symlink_metadata(&former)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_DOWNLOAD)
        && former.canonicalize().is_ok_and(|path| path == former)
        && file_digest(&former)? == artifact.sha256
    {
        writeln!(log, "legacy cache hit {}", artifact.sha256)?;
        return Ok(former);
    }
    let folder = managed.join("cache");
    fs::create_dir_all(&folder)?;
    ensure!(
        folder.canonicalize()? == folder,
        "Package cache must not redirect"
    );
    let destination = folder.join(&artifact.sha256);
    if destination.exists() {
        let metadata = fs::symlink_metadata(&destination)?;
        ensure!(
            metadata.is_file(),
            "Cached artifact must be an ordinary file"
        );
        if metadata.len() <= MAX_DOWNLOAD && file_digest(&destination)? == artifact.sha256 {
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
    let curl = system_tool(&exe_name("curl"))?;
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

#[cfg(windows)]
struct ProcessJob(HANDLE);

#[cfg(windows)]
impl Drop for ProcessJob {
    fn drop(&mut self) {
        // The handle owns the lifetime of the installer's process tree.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
#[derive(Deserialize, Serialize)]
struct Invocation {
    program: PathBuf,
    arguments: Vec<String>,
    directory: PathBuf,
    environment: Vec<(String, Option<String>)>,
}

#[cfg(windows)]
const MAX_INVOCATION: usize = 128 * 1024;

#[cfg(windows)]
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

#[cfg(windows)]
fn run(command: &Command, stop: &AtomicBool, limit: Duration, log: &mut File) -> Result<()> {
    let mut worker = Command::new(std::env::current_exe()?);
    worker.arg("__provider-worker");
    run_windows_worker(&mut worker, command, stop, limit, log)
}

#[cfg(windows)]
fn run_windows_worker(
    worker: &mut Command,
    command: &Command,
    stop: &AtomicBool,
    limit: Duration,
    log: &mut File,
) -> Result<()> {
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
    let mut child = worker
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
        if stop.load(Ordering::Acquire) {
            break Err(anyhow::anyhow!("Provider cancelled"));
        }
        if Instant::now() >= until {
            break Err(anyhow::anyhow!("Provider timed out"));
        }
        if capture.metadata()?.len() > 1024 * 1024 {
            break Err(anyhow::anyhow!("Provider exceeded the output limit"));
        }
        if let Some(status) = child.try_wait()? {
            break Ok(status);
        }
        thread::sleep(Duration::from_millis(50));
    };
    drop(job);
    if result.is_err() {
        child
            .wait()
            .context("Reap provider worker after termination")?;
    }
    use std::io::Seek;
    (&capture).rewind()?;
    io::copy(&mut capture.take(1024 * 1024), log)?;
    let status = result?;
    ensure!(status.success(), "Provider failed with {status}");
    Ok(())
}

#[cfg(target_os = "linux")]
use crate::linux_worker::run;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    mod windows_worker {
        use super::*;
        use windows_sys::Win32::{
            Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
            System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        };

        const ROLE: &str = "CIRNET_TOOLCHAINS_TEST_WORKER_ROLE";

        fn fixture(role: &str) -> Result<Command> {
            let mut command = Command::new(std::env::current_exe()?);
            command
                .args([
                    "--exact",
                    "provision::tests::windows_worker::fixture_process",
                    "--nocapture",
                ])
                .env(ROLE, role);
            Ok(command)
        }

        fn wait_for_pid(path: &Path) -> Result<u32> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(value) = fs::read_to_string(path)
                    && let Ok(pid) = value.parse()
                {
                    return Ok(pid);
                }
                ensure!(
                    Instant::now() < deadline,
                    "{} did not start",
                    path.display()
                );
                thread::sleep(Duration::from_millis(20));
            }
        }

        fn assert_stopped(pid: u32) -> Result<()> {
            // SAFETY: The fixture owns the PID and the handle is closed once below.
            let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if process.is_null() {
                let error = io::Error::last_os_error();
                ensure!(
                    error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32),
                    "Could not inspect fixture process {pid}: {error}"
                );
                return Ok(());
            }
            let status = unsafe { WaitForSingleObject(process, 3_000) };
            unsafe { CloseHandle(process) };
            ensure!(
                status == WAIT_OBJECT_0,
                "Fixture process {pid} survived cleanup"
            );
            Ok(())
        }

        #[test]
        fn fixture_process() -> Result<()> {
            match std::env::var(ROLE).as_deref() {
                Ok("worker") => provider_worker(),
                Ok("descendant") => {
                    fs::write("descendant.pid", std::process::id().to_string())?;
                    thread::sleep(Duration::from_secs(30));
                    Ok(())
                }
                Ok("provider" | "provider-exits") => {
                    fs::write("provider.pid", std::process::id().to_string())?;
                    let mut descendant = fixture("descendant")?.spawn()?;
                    wait_for_pid(Path::new("descendant.pid"))?;
                    if std::env::var(ROLE).as_deref() == Ok("provider") {
                        descendant.wait()?;
                    }
                    Ok(())
                }
                _ => Ok(()),
            }
        }

        #[test]
        fn provider_timeout_cancellation_and_exit_reap_the_process_tree() -> Result<()> {
            for (role, expected_error) in [
                ("provider", Some("Provider timed out")),
                ("provider", Some("Provider cancelled")),
                ("provider-exits", None),
            ] {
                let dir = tempfile::tempdir()?;
                let mut log = tempfile::tempfile()?;
                let stop = AtomicBool::new(false);
                let mut provider = fixture(role)?;
                provider.current_dir(dir.path());
                let duration = if expected_error == Some("Provider timed out") {
                    Duration::from_secs(4)
                } else {
                    Duration::from_secs(10)
                };
                let start = Instant::now();
                let result = thread::scope(|scope| -> Result<_> {
                    let cancellation = (expected_error == Some("Provider cancelled")).then(|| {
                        scope.spawn(|| -> Result<()> {
                            let observed = wait_for_pid(&dir.path().join("descendant.pid"));
                            stop.store(true, Ordering::Release);
                            observed.map(|_| ())
                        })
                    });
                    let result = run_windows_worker(
                        &mut fixture("worker")?,
                        &provider,
                        &stop,
                        duration,
                        &mut log,
                    );
                    if let Some(cancellation) = cancellation {
                        cancellation.join().expect("Cancel fixture panicked")?;
                    }
                    Ok(result)
                })?;
                match expected_error {
                    Some(expected) => assert_eq!(result.unwrap_err().to_string(), expected),
                    None => result?,
                }
                assert!(start.elapsed() < duration + Duration::from_secs(3));
                for name in ["provider.pid", "descendant.pid"] {
                    assert_stopped(wait_for_pid(&dir.path().join(name))?)?;
                }
            }
            Ok(())
        }
    }

    #[test]
    fn staged_npm_lock_keeps_reviewed_pins_and_excludes_owner_assets() -> Result<()> {
        let lock = serde_json::json!({"packages":{"":{},
            "node_modules/playwright":{"version":"1.58.2", "integrity":"sha512-test", "resolved":"https://registry.npmjs.org/playwright/-/playwright-1.58.2.tgz"},
            "node_modules/@cirnet/contracts":{"resolved":"file:.artifacts/contracts.tgz", "integrity":"sha512-local"}
        }});
        let (manifest, staged) = staged_web_lock("playwright", &serde_json::to_vec(&lock)?)?;
        let manifest: serde_json::Value = serde_json::from_slice(&manifest)?;
        let staged: serde_json::Value = serde_json::from_slice(&staged)?;
        assert_eq!(manifest["dependencies"]["playwright"], "1.58.2");
        assert_eq!(
            staged["packages"]["node_modules/playwright"]["integrity"],
            "sha512-test"
        );
        assert!(staged["packages"]["node_modules/@cirnet/contracts"].is_null());
        assert!(staged_web_lock("vitest", &serde_json::to_vec(&lock)?).is_err());
        Ok(())
    }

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
