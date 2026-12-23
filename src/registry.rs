use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::store::{Root, digest, file_digest, read_json};

const CATALOG: &str = include_str!("../registry/tools.json");

#[derive(Deserialize)]
struct Catalog {
    schema: u32,
    tools: BTreeMap<String, Tool>,
}

#[derive(Deserialize)]
struct Tool {
    executable: String,
    probe: Vec<String>,
    #[serde(default)]
    depends: Vec<String>,
    legacy: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub existing_root: Option<PathBuf>,
    #[serde(default)]
    pub executables: BTreeMap<String, Vec<PathBuf>>,
    #[cfg(windows)]
    #[serde(default)]
    pub packages: BTreeMap<String, Vec<crate::provision::Package>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Requirement {
    pub minimum: Option<String>,
    pub exact: Option<String>,
    pub node_engine: Option<String>,
}

impl Requirement {
    pub(crate) fn accepts(&self, value: &str) -> bool {
        let Some(version) = version_tuple(value) else {
            return false;
        };
        self.minimum
            .as_deref()
            .is_none_or(|min| version_tuple(min).is_some_and(|min| version >= min))
            && self.exact.as_deref().is_none_or(|exact| value == exact)
            && self
                .node_engine
                .as_deref()
                .is_none_or(|range| node_range(range, version))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Identity {
    pub tool: String,
    pub executable: PathBuf,
    pub version: String,
    pub sha256: String,
    pub source: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Environment {
    pub schema: u32,
    pub repository: PathBuf,
    pub inputs: BTreeMap<String, String>,
    pub tools: Vec<Identity>,
    pub missing: BTreeMap<String, Requirement>,
    pub path_prepend: Vec<PathBuf>,
    pub variables: BTreeMap<String, String>,
    pub fingerprint: String,
}

impl Environment {
    pub fn apply(&self, command: &mut Command) -> Result<()> {
        ensure!(
            self.missing.is_empty(),
            "Environment has unresolved requirements"
        );
        let inherited_path = env::var_os("PATH");
        let paths = self
            .path_prepend
            .iter()
            .cloned()
            .chain(inherited_path.iter().flat_map(env::split_paths));
        command
            .env("PATH", env::join_paths(paths)?)
            .envs(&self.variables);
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Receipt {
    pub schema: u32,
    pub tool: String,
    pub version: String,
    pub executable: PathBuf,
    pub executable_sha256: String,
    pub provider: String,
    pub package_sha256: Option<String>,
}

pub struct Registry {
    root: Root,
    catalog: Catalog,
    pub(crate) config: Config,
}

impl Registry {
    pub fn open(root: Root) -> Result<Self> {
        let catalog: Catalog = serde_json::from_str(CATALOG)?;
        ensure!(catalog.schema == 1, "Unsupported tool catalog");
        let mut config: Config = read_json(&root.path().join("config.json"))?.unwrap_or_default();
        if config.existing_root.is_none() {
            config.existing_root =
                env::var_os("CIRNET_TOOLCHAINS_EXISTING_ROOT").map(PathBuf::from);
        }
        for (id, candidates) in &config.executables {
            ensure!(
                catalog.tools.contains_key(id),
                "Unknown configured tool {id}"
            );
            ensure!(
                candidates.iter().all(|path| path.is_absolute()),
                "Configured executables must be absolute"
            );
        }
        if let Some(path) = &config.existing_root {
            ensure!(path.is_absolute(), "Existing tool storage must be absolute");
        }
        #[cfg(windows)]
        {
            let bundled: BTreeMap<String, Vec<crate::provision::Package>> =
                serde_json::from_str(include_str!("../registry/windows-x64.json"))?;
            for (tool, packages) in bundled {
                config.packages.entry(tool).or_insert(packages);
            }
        }
        #[cfg(windows)]
        for (tool, packages) in &config.packages {
            ensure!(
                catalog.tools.contains_key(tool),
                "Unknown package tool {tool}"
            );
            let mut versions = BTreeSet::new();
            for package in packages {
                package.validate()?;
                ensure!(
                    versions.insert(&package.version),
                    "Duplicate package version for {tool}"
                );
            }
        }
        Ok(Self {
            root,
            catalog,
            config,
        })
    }

    pub fn profiles() -> &'static [&'static str] {
        &[
            "cirnet-cli",
            "cirnet-contracts",
            "cirnet-database",
            "cirnet-embedded-hardware",
            "cirnet-format-project",
            "cirnet-hardware",
            "cirnet-interface",
            "cirnet-nhspice",
            "cirnet-project-manager",
            "cirnet-qpack",
            "cirnet-remote",
            "cirnet-simulator",
            "cirnet-tcq-protocol",
            "cirnet-testing",
            "cirnet-toolchains",
        ]
    }

    pub(crate) fn requirements(
        &self,
        repository: &Path,
    ) -> Result<(BTreeMap<String, Requirement>, BTreeMap<String, String>)> {
        let mut requirements = BTreeMap::<String, Requirement>::new();
        let mut inputs = BTreeMap::new();
        ensure!(
            repository.is_absolute() && repository.is_dir(),
            "Repository directory must be absolute and exist"
        );
        let read = |name: &str, inputs: &mut BTreeMap<String, String>| -> Result<Option<String>> {
            let path = repository.join(name);
            let mut file = match fs::File::open(&path) {
                Ok(file) => file.take(16 * 1024 * 1024 + 1),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let mut text = String::new();
            file.read_to_string(&mut text)?;
            ensure!(
                text.len() <= 16 * 1024 * 1024,
                "Repository input is too large: {name}"
            );
            inputs.insert(name.into(), digest(text.as_bytes()));
            Ok(Some(text))
        };
        if let Some(manifest) = read("Cargo.toml", &mut inputs)? {
            let manifest: toml::Value = toml::from_str(&manifest)?;
            let version = manifest
                .get("package")
                .and_then(|v| v.get("rust-version"))
                .and_then(toml::Value::as_str)
                .or_else(|| {
                    manifest
                        .get("workspace")?
                        .get("package")?
                        .get("rust-version")?
                        .as_str()
                });
            let channel = read("rust-toolchain.toml", &mut inputs)?
                .map(|text| toml::from_str::<toml::Value>(&text))
                .transpose()?
                .and_then(|parsed| {
                    parsed
                        .get("toolchain")?
                        .get("channel")?
                        .as_str()
                        .map(str::to_owned)
                });
            if let Some(channel) = &channel {
                ensure!(
                    version_tuple(channel).is_some()
                        && channel.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
                    "Unsupported Rust channel {channel}"
                );
            }
            requirements.insert("cargo".into(), Requirement::default());
            requirements.insert(
                "rustc".into(),
                Requirement {
                    minimum: version.map(str::to_owned),
                    exact: channel,
                    node_engine: None,
                },
            );
            read("Cargo.lock", &mut inputs)?;
        }
        if let Some(manifest) = read("go.mod", &mut inputs)? {
            let minimum = manifest
                .lines()
                .find_map(|line| line.strip_prefix("go ").map(str::trim));
            let exact = manifest
                .lines()
                .find_map(|line| line.strip_prefix("toolchain go").map(str::trim));
            requirements.insert(
                "go".into(),
                Requirement {
                    minimum: minimum.map(str::to_owned),
                    exact: exact.map(str::to_owned),
                    node_engine: None,
                },
            );
            read("go.sum", &mut inputs)?;
        }
        if let Some(manifest) = read("package.json", &mut inputs)? {
            let parsed: serde_json::Value = serde_json::from_str(&manifest)?;
            requirements.insert(
                "node".into(),
                Requirement {
                    node_engine: parsed["engines"]["node"].as_str().map(str::to_owned),
                    ..Requirement::default()
                },
            );
            for name in ["package-lock.json", "pnpm-lock.yaml", "yarn.lock"] {
                read(name, &mut inputs)?;
            }
        }
        for file in ["CMakeLists.txt", "desktop/CMakeLists.txt"] {
            if let Some(manifest) = read(file, &mut inputs)? {
                let minimum = manifest
                    .lines()
                    .find_map(|line| {
                        line.trim()
                            .strip_prefix("cmake_minimum_required(")?
                            .strip_prefix("VERSION ")?
                            .split([')', ' '])
                            .next()?
                            .split("...")
                            .next()
                    })
                    .map(str::to_owned);
                requirements.insert(
                    "cmake".into(),
                    Requirement {
                        minimum,
                        ..Requirement::default()
                    },
                );
            }
        }
        match repository.file_name().and_then(|name| name.to_str()) {
            Some("cirnet-cli") => {
                read("docs/en/index.md", &mut inputs)?;
                requirements.entry("git".into()).or_default();
                requirements.entry("node".into()).or_default().minimum = Some("26.0".into());
                requirements.entry("pwsh".into()).or_default().minimum = Some("7.4".into());
            }
            Some("cirnet-remote") => {
                read("docs/en/operations/native-candidate.md", &mut inputs)?;
                requirements.entry("git".into()).or_default();
                requirements.entry("cmake".into()).or_default();
                requirements.entry("node".into()).or_default().exact = Some("26.12.1".into());
                requirements.entry("pwsh".into()).or_default().minimum = Some("7.4".into());
            }
            Some("cirnet-testing") => {
                read("en/docs/distribution.md", &mut inputs)?;
                requirements.entry("git".into()).or_default();
                requirements.entry("pwsh".into()).or_default().minimum = Some("7.2".into());
            }
            Some("cirnet-embedded-hardware")
                if repository.join("scripts/check_rtl.py").is_file() =>
            {
                requirements.entry("python".into()).or_default();
                read("scripts/check_rtl.py", &mut inputs)?;
            }
            _ => {}
        }
        ensure!(
            !requirements.is_empty(),
            "No supported build requirements found in {}",
            repository.display()
        );
        for (id, requirement) in requirements.clone() {
            for dependency in &self.catalog.tools[&id].depends {
                requirements
                    .entry(dependency.clone())
                    .or_insert_with(|| requirement.clone());
            }
        }
        Ok((requirements, inputs))
    }

    pub fn inventory(&self) -> BTreeMap<String, Option<Identity>> {
        self.catalog
            .tools
            .keys()
            .map(|id| (id.clone(), self.discover(id, &Requirement::default(), None)))
            .collect()
    }

    pub fn resolve(&self, repo: &Path) -> Result<Environment> {
        let repository = repo.canonicalize().context("Open repository directory")?;
        let (requirements, inputs) = self.requirements(&repository)?;
        let mut tools = Vec::new();
        let mut missing = BTreeMap::new();
        let rustc = requirements
            .get("rustc")
            .and_then(|req| self.discover("rustc", req, None));
        let mut variables = BTreeMap::new();
        for (id, requirement) in requirements {
            let tool = match id.as_str() {
                "rustc" => rustc.clone(),
                "cargo" => rustc
                    .as_ref()
                    .and_then(|rustc| self.discover(&id, &requirement, rustc.executable.parent())),
                _ => self.discover(&id, &requirement, None),
            };
            match tool {
                Some(tool) => {
                    if id == "rustc" {
                        variables.insert(
                            "RUSTC".into(),
                            tool.executable.to_string_lossy().into_owned(),
                        );
                    }
                    if id == "go" {
                        variables.insert("GOTOOLCHAIN".into(), "local".into());
                    }
                    tools.push(tool);
                }
                None => {
                    missing.insert(id, requirement);
                }
            }
        }
        let mut path_prepend = Vec::new();
        // Cargo and rustc must come from the same bin directory and precede other PATH entries.
        for tool in &tools {
            if let Some(parent) = tool.executable.parent()
                && !path_prepend.iter().any(|part| part == parent)
            {
                path_prepend.push(parent.to_path_buf());
            }
        }
        let fingerprint = digest(&serde_json::to_vec(&(
            &repository,
            &inputs,
            &tools,
            &missing,
            &path_prepend,
            &variables,
        ))?);
        Ok(Environment {
            schema: 1,
            repository,
            inputs,
            tools,
            missing,
            path_prepend,
            variables,
            fingerprint,
        })
    }

    pub(crate) fn discover(
        &self,
        id: &str,
        requirement: &Requirement,
        paired_bin: Option<&Path>,
    ) -> Option<Identity> {
        let tool = self.catalog.tools.get(id)?;
        let executable = exe_name(&tool.executable);
        let mut paths = Vec::new();
        if let Some(bin) = paired_bin {
            paths.push((bin.join(&executable), "paired".into(), None));
        } else {
            if let Some(configured) = self.config.executables.get(id) {
                paths.extend(
                    configured
                        .iter()
                        .cloned()
                        .map(|path| (path, "configured".into(), None)),
                );
            }
            let managed = self.root.path().join("packages").join(id);
            for folder in directories(&managed).into_iter().rev() {
                if folder
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("install-"))
                    && let Ok(Some(receipt)) = read_json::<Receipt>(&folder.join("receipt.json"))
                    && receipt.schema == 1
                    && receipt.tool == id
                    && requirement.accepts(&receipt.version)
                    && safe_relative(&receipt.executable)
                {
                    let path = folder.join(&receipt.executable);
                    if path
                        .canonicalize()
                        .ok()
                        .is_some_and(|path| path.starts_with(&folder))
                    {
                        paths.push((path, receipt.provider, Some(receipt.executable_sha256)));
                    }
                }
            }
            if matches!(id, "cargo" | "rustc" | "cargo-clippy") {
                let home = env::var_os("RUSTUP_HOME").map(PathBuf::from).or_else(|| {
                    env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".rustup"))
                });
                let homes = std::iter::once(self.root.path().join("bootstrap").join("rustup"))
                    .chain(home.filter(|home| home.is_absolute()));
                for home in homes {
                    for installed in directories(&home.join("toolchains")).into_iter().rev() {
                        let name = installed.file_name()?.to_string_lossy();
                        if cfg!(windows) && !name.ends_with("-x86_64-pc-windows-msvc") {
                            continue;
                        }
                        paths.push((
                            installed.join("bin").join(&executable),
                            "rustup".into(),
                            None,
                        ));
                    }
                }
            }
            if let Some(root) = &self.config.existing_root {
                let base = root.join(tool.legacy.as_deref().unwrap_or(id));
                for path in std::iter::once(base.clone()).chain(directories(&base)) {
                    paths.push((path.join(&executable), "existing_root".into(), None));
                    paths.push((
                        path.join("bin").join(&executable),
                        "existing_root".into(),
                        None,
                    ));
                }
            }
            if let Some(path) = env::var_os("PATH") {
                paths.extend(
                    env::split_paths(&path)
                        .filter(|dir| dir.is_absolute())
                        .map(|dir| (dir.join(&executable), "path".into(), None)),
                );
            }
        }
        let mut seen = BTreeSet::new();
        paths
            .into_iter()
            .filter_map(|(path, source, expected)| {
                let path = path.canonicalize().ok()?;
                if !path.is_file() || !seen.insert(path.clone()) {
                    return None;
                }
                let sha256 = file_digest(&path).ok()?;
                if expected.is_some_and(|value| value != sha256) {
                    return None;
                }
                let version = self.probe(id, &path).ok()?;
                requirement.accepts(&version).then(|| Identity {
                    tool: id.into(),
                    executable: path,
                    version,
                    sha256,
                    source,
                })
            })
            .reduce(|best, next| {
                if version_tuple(&next.version) > version_tuple(&best.version) {
                    next
                } else {
                    best
                }
            })
    }

    pub(crate) fn probe(&self, id: &str, executable: &Path) -> Result<String> {
        let tool = self.catalog.tools.get(id).context("Unknown tool")?;
        let mut output = tempfile::tempfile()?;
        let mut command = Command::new(executable);
        command
            .env("RUSTUP_AUTO_INSTALL", "0")
            .env("GOTOOLCHAIN", "local")
            .args(&tool.probe)
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output.try_clone()?);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn()?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!("Version probe timed out");
            }
            thread::sleep(Duration::from_millis(10));
        };
        ensure!(status.success(), "Version probe failed");
        use std::io::Seek;
        output.rewind()?;
        let mut text = String::new();
        output.take(8192).read_to_string(&mut text)?;
        text.split_whitespace()
            .map(|word| word.trim_start_matches("go").trim_start_matches('v'))
            .find(|word| version_tuple(word).is_some())
            .map(str::to_owned)
            .context("No version in probe output")
    }
}

pub(crate) fn safe_relative(path: &Path) -> bool {
    use std::path::Component;
    path.components().next().is_some()
        && path.components().all(|part| match part {
            Component::Normal(name) => name.to_str().is_some_and(|name| {
                let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
                !name.contains([':', '\\', '/', '<', '>', '"', '|', '?', '*'])
                    && !name.ends_with([' ', '.'])
                    && !matches!(
                        stem.as_str(),
                        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                    )
                    && !stem
                        .strip_prefix("COM")
                        .or_else(|| stem.strip_prefix("LPT"))
                        .is_some_and(|suffix| {
                            suffix.chars().count() == 1
                                && suffix
                                    .chars()
                                    .all(|c| c.is_ascii_digit() || "¹²³".contains(c))
                        })
            }),
            _ => false,
        })
}

pub(crate) fn exe_name(name: &str) -> String {
    format!("{name}{}", env::consts::EXE_SUFFIX)
}

fn directories(root: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

pub(crate) fn version_tuple(value: &str) -> Option<(u64, u64, u64)> {
    let numbers = value.trim().split(['-', '+']).next()?;
    let mut parts = numbers.split('.');
    let version = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next().map_or(Some(0), |s| s.parse().ok())?,
    );
    // Windows Git appends a vendor suffix to an otherwise standard version.
    if let Some(suffix) = parts.next()
        && suffix != "windows"
    {
        return None;
    }
    Some(version)
}

fn node_range(range: &str, version: (u64, u64, u64)) -> bool {
    range.split("||").any(|clause| {
        !clause.trim().is_empty()
            && clause.split_whitespace().all(|part| {
                if part == "*" {
                    return true;
                }
                let raw = part.trim_start_matches(['<', '>', '=', '^', '~']);
                let bound =
                    version_tuple(raw).or_else(|| raw.parse().ok().map(|major| (major, 0, 0)));
                let Some(bound) = bound else {
                    return false;
                };
                match &part[..part.len() - raw.len()] {
                    ">=" => version >= bound,
                    ">" => version > bound,
                    "<=" => version <= bound,
                    "<" => version < bound,
                    "^" => {
                        version >= bound
                            && version.0 == bound.0
                            && (bound.0 != 0 || version.1 == bound.1)
                            && (bound.0 != 0 || bound.1 != 0 || version.2 == bound.2)
                    }
                    "~" => {
                        version >= bound
                            && version.0 == bound.0
                            && (!raw.contains('.') || version.1 == bound.1)
                    }
                    "" | "=" => match raw.matches('.').count() {
                        0 => version.0 == bound.0,
                        1 => version.0 == bound.0 && version.1 == bound.1,
                        _ => version == bound,
                    },
                    _ => false,
                }
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ranges_and_windows_paths() {
        assert!(node_range("^20.19.0 || >=22.12.0", (22, 12, 0)));
        assert!(!node_range("^20.19.0 || >=22.12.0", (21, 0, 0)));
        assert_eq!(version_tuple("2.52.0.windows.1"), Some((2, 52, 0)));
        for path in [
            "../evil",
            "bin/aux.txt",
            "bin/tool.exe:ads",
            "bin/COM¹",
            "bin/file.",
        ] {
            assert!(!safe_relative(Path::new(path)), "{path}");
        }
        assert!(safe_relative(Path::new("bin/tool.exe")));
    }

    #[test]
    fn derives_constraints_from_owner_files() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let registry = Registry::open(Root::at(scratch.path())?)?;
        fs::write(
            scratch.path().join("Cargo.toml"),
            "[package]\nrust-version = '1.90'",
        )?;
        fs::write(
            scratch.path().join("rust-toolchain.toml"),
            "[toolchain]\nchannel = '1.99.1'",
        )?;
        fs::write(scratch.path().join("go.mod"), "module example\ngo 1.26.0\n")?;
        fs::write(
            scratch.path().join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.22)",
        )?;
        let (requirements, inputs) = registry.requirements(scratch.path())?;
        assert_eq!(inputs.len(), 4);
        assert!(requirements["rustc"].accepts("1.99.1"));
        assert!(!requirements["rustc"].accepts("1.99.0"));
        assert!(!requirements["go"].accepts("1.25.9"));
        assert!(requirements["cmake"].accepts("4.0.0"));
        Ok(())
    }
}
