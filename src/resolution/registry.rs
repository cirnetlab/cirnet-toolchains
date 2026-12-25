use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    resolution::source::{Source, local_origin},
    store::{Root, capture, digest, file_digest, read_json},
};

const REPOSITORY_INPUTS: &[&str] = &[
    "cirnet-toolchain.json",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "rust-toolchain",
    "go.mod",
    "go.sum",
    "package.json",
    "package-lock.json",
    "pyproject.toml",
    "requirements.txt",
    "requirements-verification.lock",
    "pnpm-lock.yaml",
    "yarn.lock",
    "CMakeLists.txt",
    "Pipfile",
    "uv.lock",
    "poetry.lock",
    "bun.lock",
    "bun.lockb",
    "build.gradle",
    "build.gradle.kts",
    "pom.xml",
    "global.json",
    "docs/en/index.md",
    "docs/en/operations/native-candidate.md",
    "en/docs/distribution.md",
    "scripts/check_rtl.py",
    ".github/workflows/native-interface.yml",
];

const MODULE_INPUTS: &[&str] = &[
    "cirnet-toolchain.json",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "rust-toolchain",
    "go.mod",
    "go.sum",
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "pyproject.toml",
    "requirements.txt",
    "requirements-verification.lock",
    "CMakeLists.txt",
    "Pipfile",
    "uv.lock",
    "poetry.lock",
    "bun.lock",
    "bun.lockb",
    "build.gradle",
    "build.gradle.kts",
    "pom.xml",
    "global.json",
];

const UNSUPPORTED_INPUTS: &[&str] = &[
    "Pipfile",
    "uv.lock",
    "poetry.lock",
    "bun.lock",
    "bun.lockb",
    "build.gradle",
    "build.gradle.kts",
    "pom.xml",
    "global.json",
];

const CATALOG: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/registry/tools.json"));

#[derive(Deserialize)]
struct Catalog {
    schema: u32,
    tools: BTreeMap<String, Tool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Development,
    Testing,
    System,
}

#[derive(Deserialize)]
struct Tool {
    tier: Tier,
    executable: String,
    probe: Vec<String>,
    #[serde(default)]
    depends: Vec<String>,
    legacy: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    pub existing_root: Option<PathBuf>,
    pub managed_root: Option<PathBuf>,
    pub development_root: Option<PathBuf>,
    pub testing_root: Option<PathBuf>,
    #[serde(default)]
    pub executables: BTreeMap<String, Vec<PathBuf>>,
    #[serde(default)]
    pub packages: BTreeMap<String, Vec<crate::provisioning::provision::Package>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Requirement {
    pub minimum: Option<String>,
    pub exact: Option<String>,
    pub node_engine: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    node_engines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python_spec: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolchainManifest {
    schema: u32,
    #[serde(deserialize_with = "unique_tool_constraints")]
    tools: BTreeMap<String, ManifestConstraint>,
}

fn unique_tool_constraints<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, ManifestConstraint>, D::Error> {
    struct Tools;
    impl<'de> serde::de::Visitor<'de> for Tools {
        type Value = BTreeMap<String, ManifestConstraint>;

        fn expecting(&self, output: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            output.write_str("a map of unique tool IDs to constraints")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut tools = BTreeMap::new();
            while let Some((id, constraint)) = map.next_entry::<String, ManifestConstraint>()? {
                if tools.contains_key(&id) {
                    return Err(serde::de::Error::custom(format!(
                        "Duplicate tool requirement {id}"
                    )));
                }
                tools.insert(id, constraint);
            }
            Ok(tools)
        }
    }
    deserializer.deserialize_map(Tools)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestConstraint {
    minimum: Option<String>,
    exact: Option<String>,
}

fn npm_policy(
    manifest: &serde_json::Value,
    mut read: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<(bool, Option<String>)> {
    let npm_lock = read("package-lock.json")?.is_some();
    let declared = &manifest["packageManager"];
    let version = declared
        .as_str()
        .and_then(|manager| manager.strip_prefix("npm@"))
        .map(|version| version.split('+').next().unwrap_or(version).to_owned());
    if !declared.is_null() && version.is_none() {
        return Err(UnsupportedRequirements(
            "Unsupported packageManager in package.json; this Toolchains catalog provides npm"
                .into(),
        )
        .into());
    }
    for (lock, manager) in [("pnpm-lock.yaml", "pnpm"), ("yarn.lock", "Yarn")] {
        if read(lock)?.is_some() {
            if npm_lock || version.is_some() {
                bail!(
                    "Conflicting package-manager inputs: {lock} and npm metadata. Keep the reviewed lockfile for the selected manager."
                );
            }
            return Err(UnsupportedRequirements(format!(
                "{lock} requires {manager}, which this Toolchains catalog does not support."
            ))
            .into());
        }
    }
    Ok((npm_lock, version))
}

pub(crate) struct WorkspaceDiscovery {
    pub repositories: BTreeMap<PathBuf, String>,
    pub skipped: BTreeMap<PathBuf, WorkspaceDiagnostic>,
}

#[derive(Serialize)]
pub(crate) struct WorkspaceDiagnostic {
    pub reason: String,
    pub blocked: bool,
}

#[derive(Debug)]
pub(crate) struct NoToolRequirements(PathBuf);

impl std::fmt::Display for NoToolRequirements {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "No supported build requirements found in {}. Declare tools or an empty tools object in cirnet-toolchain.json.",
            crate::store::display_path(&self.0)
        )
    }
}

impl std::error::Error for NoToolRequirements {}

#[derive(Debug)]
pub(crate) struct UnsupportedRequirements(pub String);

impl std::fmt::Display for UnsupportedRequirements {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for UnsupportedRequirements {}

impl Requirement {
    fn apply_engine(&mut self, tool: &str, engine: &serde_json::Value) -> Result<()> {
        if engine.is_null() {
            return Ok(());
        }
        let range = engine
            .as_str()
            .filter(|range| {
                range.split("||").all(|clause| {
                    !clause.trim().is_empty()
                        && clause
                            .split_whitespace()
                            .all(|part| node_bound(part).is_some())
                })
            })
            .ok_or_else(|| {
                UnsupportedRequirements(format!(
                    "Unsupported package.json engines.{tool} constraint: {engine}"
                ))
            })?;
        if self.node_engine.is_none() {
            self.node_engine = Some(range.into());
        } else if self.node_engine.as_deref() != Some(range)
            && !self.node_engines.iter().any(|previous| previous == range)
        {
            self.node_engines.push(range.into());
        }
        Ok(())
    }

    fn apply_constraint(&mut self, tool: &str, constraint: ManifestConstraint) -> Result<()> {
        for value in [&constraint.minimum, &constraint.exact]
            .into_iter()
            .flatten()
        {
            ensure!(
                version_tuple(value).is_some()
                    && value
                        .split('.')
                        .all(|part| !part.is_empty()
                            && part.bytes().all(|byte| byte.is_ascii_digit())),
                "Invalid version constraint for {tool}: {value}"
            );
        }
        if let Some(exact) = constraint.exact {
            ensure!(
                self.exact.as_ref().is_none_or(|old| *old == exact),
                "Conflicting exact versions for {tool}: {} and {exact}",
                self.exact.as_deref().unwrap_or_default()
            );
            self.exact = Some(exact);
        }
        if constraint.minimum.as_deref().and_then(version_order)
            > self.minimum.as_deref().and_then(version_order)
        {
            self.minimum = constraint.minimum;
        }
        Ok(())
    }

    pub(crate) fn accepts(&self, value: &str) -> bool {
        let Some(version) = version_tuple(value) else {
            return false;
        };
        self.minimum.as_deref().is_none_or(|min| {
            version_order(value)
                .zip(version_order(min))
                .is_some_and(|(actual, minimum)| actual >= minimum)
        }) && self.exact.as_deref().is_none_or(|exact| value == exact)
            && self.node_engine.as_deref().is_none_or(|range| {
                !value.split('+').next().unwrap_or(value).contains('-')
                    && node_range(range, version)
            })
            && self
                .node_engines
                .iter()
                .all(|range| node_range(range, version))
            && self
                .python_spec
                .as_deref()
                .is_none_or(|spec| python_spec_matches(spec, version))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub tool: String,
    pub executable: PathBuf,
    pub version: String,
    pub sha256: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tier: Option<Tier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub entrypoints: BTreeMap<PathBuf, String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Environment {
    pub schema: u32,
    pub repository: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verification: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub additional_tools: BTreeSet<String>,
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
        let mut paths = self.path_prepend.clone();
        #[cfg(windows)]
        if let Some(root) = env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            paths.extend([root.join("System32"), root]);
        }
        #[cfg(unix)]
        paths.extend([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
        #[cfg(target_os = "macos")]
        paths.extend([PathBuf::from("/usr/sbin"), PathBuf::from("/sbin")]);
        command
            .env("PATH", env::join_paths(paths)?)
            .envs(&self.variables);
        for name in [
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC",
            "CARGO_BUILD_RUSTC_WRAPPER",
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
            "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER",
            "NODE_OPTIONS",
            "NODE_PATH",
            "PYTHONHOME",
            "PYTHONPATH",
            "GIT_CONFIG_PARAMETERS",
        ] {
            command.env_remove(name);
        }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_review: Option<crate::provisioning::provision::CargoSourceReview>,
    #[serde(default)]
    pub entrypoints: BTreeMap<PathBuf, String>,
}

impl Receipt {
    fn valid_provenance(&self, packages: &[crate::provisioning::provision::Package]) -> bool {
        if self.provider == "cargo_source" {
            return self.source_review.as_ref().is_some_and(|review| {
                [
                    &review.snapshot_sha256,
                    &review.lock_sha256,
                    &review.environment_sha256,
                ]
                .into_iter()
                .all(|value| crate::provisioning::provision::valid_digest(value))
                    && review.digest().ok().as_ref() == self.package_sha256.as_ref()
                    && packages
                        .iter()
                        .any(|package| package.matches_cargo_receipt(self, review))
            });
        }
        let Some(hash) = self
            .package_sha256
            .as_deref()
            .filter(|hash| crate::provisioning::provision::valid_digest(hash))
        else {
            return false;
        };
        if !matches!(
            self.provider.as_str(),
            "portable_zip" | "official_tar" | "git_source" | "qt_online"
        ) {
            return false;
        }
        let mut reviewed = packages
            .iter()
            .filter_map(|package| package.receipt_artifact(&self.tool, &self.version))
            .peekable();
        reviewed.peek().is_none()
            || reviewed.any(|(provider, digest)| provider == self.provider && hash == digest)
    }
}

pub struct Registry {
    root: Root,
    managed: PathBuf,
    development: PathBuf,
    testing: PathBuf,
    catalog: Catalog,
    pub(crate) config: Config,
    workspace_observations: Option<Mutex<WorkspaceObservations>>,
}

#[derive(Default)]
struct WorkspaceObservations {
    digests: BTreeMap<PathBuf, String>,
    probes: BTreeMap<(String, PathBuf), Result<String, String>>,
}

type RepositoryRequirements = (
    BTreeMap<String, Requirement>,
    BTreeMap<String, String>,
    Option<String>,
);

type ToolVersion = (u64, u64, u64);
type VersionClause<'a> = (&'a str, ToolVersion);

fn python_clauses(spec: &str) -> Option<Vec<VersionClause<'_>>> {
    spec.split(',')
        .map(|clause| {
            let clause = clause.trim();
            let op = [">=", "<=", "==", "!=", ">", "<"]
                .into_iter()
                .find(|op| clause.starts_with(op))?;
            let value = clause.strip_prefix(op)?.trim();
            if value.is_empty()
                || value.split('.').count() > 3
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'.')
            {
                return None;
            }
            Some((op, version_tuple(value)?))
        })
        .collect()
}

fn python_spec_matches(spec: &str, version: ToolVersion) -> bool {
    python_clauses(spec).is_some_and(|clauses| {
        clauses.into_iter().all(|(op, target)| match op {
            ">=" => version >= target,
            "<=" => version <= target,
            "==" => version == target,
            "!=" => version != target,
            ">" => version > target,
            "<" => version < target,
            _ => false,
        })
    })
}

fn repository_id(value: &str) -> Option<String> {
    let lower = value.trim().to_ascii_lowercase();
    let slug = [
        "https://github.com/cirnetlab/",
        "ssh://git@github.com/cirnetlab/",
        "git@github.com:cirnetlab/",
        "github.com/cirnetlab/",
    ]
    .iter()
    .find_map(|prefix| lower.strip_prefix(prefix))?;
    let slug = slug.strip_suffix(".git").unwrap_or(slug);
    if slug == "cirnet-rules" {
        return Some("cirnet-testing".into());
    }
    (!slug.is_empty()
        && slug.len() <= 100
        && !matches!(slug, "." | ".." | ".git")
        && slug.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_.".contains(&byte)
        }))
    .then(|| slug.to_owned())
}

impl Catalog {
    fn order(&self, roots: impl IntoIterator<Item = String>) -> Result<Vec<String>> {
        fn visit(
            catalog: &Catalog,
            id: &str,
            active: &mut BTreeSet<String>,
            visited: &mut BTreeSet<String>,
            result: &mut Vec<String>,
        ) -> Result<()> {
            if visited.contains(id) {
                return Ok(());
            }
            let tool = catalog
                .tools
                .get(id)
                .with_context(|| format!("Unknown tool dependency {id}"))?;
            ensure!(active.insert(id.into()), "Tool dependency cycle at {id}");
            for dependency in &tool.depends {
                visit(catalog, dependency, active, visited, result)?;
            }
            active.remove(id);
            visited.insert(id.into());
            result.push(id.into());
            Ok(())
        }
        let mut order = Vec::new();
        let mut visited = BTreeSet::new();
        let mut active = BTreeSet::new();
        for id in roots {
            visit(self, &id, &mut active, &mut visited, &mut order)?;
        }
        Ok(order)
    }
}

impl Registry {
    pub fn open(root: Root) -> Result<Self> {
        let config = Self::configuration(&root)?;
        Self::with_config(root, config)
    }

    pub(crate) fn for_workspace(root: Root) -> Result<Self> {
        let mut registry = Self::open(root)?;
        // A single scan should observe each executable once. Submission constructs a fresh
        // registry, and workers still verify the plan again before installing.
        registry.workspace_observations = Some(Mutex::new(WorkspaceObservations::default()));
        Ok(registry)
    }

    pub(crate) fn configuration(root: &Root) -> Result<Config> {
        let mut config: Config = read_json(&root.path().join("config.json"))?.unwrap_or_default();
        for (key, setting) in [
            ("CIRNET_TOOLCHAINS_EXISTING_ROOT", &mut config.existing_root),
            ("CIRNET_TOOLCHAINS_MANAGED_ROOT", &mut config.managed_root),
            (
                "CIRNET_TOOLCHAINS_DEVELOPMENT_ROOT",
                &mut config.development_root,
            ),
            ("CIRNET_TOOLCHAINS_TESTING_ROOT", &mut config.testing_root),
        ] {
            if let Some(path) = env::var_os(key).filter(|value| !value.is_empty()) {
                *setting = Some(path.into());
            }
        }
        Ok(config)
    }

    pub(crate) fn discovery(root: Root, mut config: Config) -> Result<Self> {
        for setting in [
            &mut config.existing_root,
            &mut config.managed_root,
            &mut config.development_root,
            &mut config.testing_root,
        ] {
            if setting
                .as_ref()
                .is_some_and(|path| Self::storage_directory(path).is_err())
            {
                *setting = None;
            }
        }
        Self::with_config(root, config)
    }

    pub(crate) fn storage_directory(path: &Path) -> Result<PathBuf> {
        let selected = Root::local_path(path)?;
        fs::read_dir(&selected)
            .with_context(|| format!("Tool storage is inaccessible: {}", path.display()))?;
        Ok(selected)
    }

    pub(crate) fn platform_store(path: &Path) -> PathBuf {
        let path = path.join(".cirnet-toolchains");
        if cfg!(windows) {
            path
        } else {
            path.join(crate::PLATFORM)
        }
    }

    pub(crate) fn with_config(root: Root, mut config: Config) -> Result<Self> {
        let mut catalog: Catalog = serde_json::from_str(CATALOG)?;
        ensure!(catalog.schema == 1, "Unsupported tool catalog");
        if cfg!(target_os = "linux") {
            catalog.tools.get_mut("qt").unwrap().depends =
                vec!["cmake".into(), "cxx".into(), "qt-system-libs".into()];
            catalog.tools.get_mut("qt").unwrap().executable = "qmake6".into();
            catalog.tools.get_mut("python").unwrap().executable = "python3".into();
            catalog.tools.get_mut("cxx").unwrap().depends = vec!["make".into()];
        }
        #[cfg(target_os = "macos")]
        {
            catalog.tools.get_mut("python").unwrap().executable = "python3".into();
            let compiler = catalog.tools.get_mut("cxx").unwrap();
            compiler.executable = "clang++".into();
            compiler.probe = vec!["--version".into()];
            catalog.tools.get_mut("qt").unwrap().depends = vec!["cmake".into(), "cxx".into()];
            catalog.tools.get_mut("qt").unwrap().executable = "qmake".into();
        }
        catalog.order(catalog.tools.keys().cloned())?;
        if cfg!(unix) && config.existing_root.is_none() {
            config.existing_root = config.testing_root.clone();
        }
        let managed = match config.managed_root.as_deref() {
            Some(path) => Self::platform_store(&Self::storage_directory(path)?),
            None => root.path().to_path_buf(),
        };
        let configured_tier = |path: Option<&Path>| -> Result<PathBuf> {
            Ok(match path {
                Some(path) => Self::platform_store(&Self::storage_directory(path)?),
                None => managed.clone(),
            })
        };
        let development = configured_tier(config.development_root.as_deref())?;
        #[cfg(windows)]
        let development = if config.development_root.is_none() && config.managed_root.is_none() {
            root.default_development_store()?.unwrap_or(development)
        } else {
            development
        };
        let testing = configured_tier(config.testing_root.as_deref())?;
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
            Self::storage_directory(path)?;
        }
        {
            #[cfg(windows)]
            let packages = include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/registry/windows-x64.json"
            ));
            #[cfg(target_os = "linux")]
            let packages = include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/registry/linux-x64.json"
            ));
            #[cfg(target_os = "macos")]
            let packages = include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/registry/macos-arm64.json"
            ));
            let bundled: BTreeMap<String, Vec<crate::provisioning::provision::Package>> =
                serde_json::from_str(packages)?;
            for (tool, packages) in bundled {
                config.packages.entry(tool).or_insert(packages);
            }
        }
        for (tool, packages) in &config.packages {
            ensure!(
                catalog
                    .tools
                    .get(tool)
                    .is_some_and(|tool| tool.tier != Tier::System),
                "Unknown or detection-only package tool {tool}"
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
            managed,
            development,
            testing,
            catalog,
            config,
            workspace_observations: None,
        })
    }

    pub(crate) fn managed_path(&self) -> &Path {
        &self.managed
    }

    pub(crate) fn tier(&self, id: &str) -> Tier {
        self.catalog.tools[id].tier
    }

    pub(crate) fn package_store(&self, id: &str) -> &Path {
        match self.tier(id) {
            Tier::Development => &self.development,
            Tier::Testing => &self.testing,
            Tier::System => &self.managed,
        }
    }

    pub(crate) fn has_generation(
        &self,
        tool: &str,
        version: &str,
        inputs: &BTreeMap<String, String>,
    ) -> bool {
        if Self::web_package(tool).is_some()
            && let Some(root) = self.web_root(inputs, tool)
        {
            return Self::web_generations(&root).any(|path| path.join("node_modules").is_dir());
        }
        let stores = [
            self.package_store(tool),
            self.managed_path(),
            self.root.path(),
        ];
        stores.into_iter().any(|store| {
            directories(&store.join("packages").join(tool))
                .into_iter()
                .any(|path| {
                    read_json::<Receipt>(&path.join("receipt.json"))
                        .ok()
                        .flatten()
                        .is_some_and(|receipt| receipt.tool == tool && receipt.version == version)
                })
        })
    }

    pub(crate) fn stores(&self) -> [&Path; 3] {
        [&self.managed, &self.development, &self.testing]
    }

    pub(crate) fn lock_managed(&self) -> Result<Vec<fs::File>> {
        let mut locks = Vec::new();
        for path in BTreeSet::from(self.stores()) {
            let managed = Root::at(path)?;
            ensure!(
                managed.path() == path,
                "Managed tool storage must not redirect"
            );
            let mut options = fs::OpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NOFOLLOW).mode(0o600);
            }
            let lock = options
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(managed.path().join("install.lock"))?;
            lock.try_lock()
                .context("Another service is provisioning this tool storage")?;
            locks.push(lock);
        }
        Ok(locks)
    }

    pub(crate) fn workspace(
        &self,
        root: &Path,
        repositories: &[PathBuf],
    ) -> Result<WorkspaceDiscovery> {
        let root = Root::local_path(root)?;
        ensure!(root.is_dir(), "Workspace must be a local directory");
        let git = self
            .discover("git", &Requirement::default(), None)
            .context("Workspace discovery needs Git. Provision Git explicitly for an existing local directory with Setup.ps1 -Repository <directory> -AdditionalTool git, or configure an installed Git executable.")?;
        let explicit = !repositories.is_empty();
        let candidates = if explicit {
            repositories
                .iter()
                .map(|path| root.join(path))
                .collect::<Vec<_>>()
        } else {
            fs::read_dir(&root)?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<std::io::Result<Vec<_>>>()?
        };
        ensure!(
            candidates.len() <= 512,
            "Select at most 512 workspace directories"
        );
        let mut result = WorkspaceDiscovery {
            repositories: BTreeMap::new(),
            skipped: BTreeMap::new(),
        };
        for candidate in candidates {
            if !explicit && candidate.is_file() {
                continue;
            }
            let mut blocked = true;
            let inspected = (|| {
                let path = candidate.canonicalize().context("Cannot access checkout")?;
                ensure!(
                    path != root && path.starts_with(&root),
                    "Checkout must be inside the selected workspace"
                );
                if let Err(error) = fs::symlink_metadata(path.join(".git")) {
                    blocked = explicit || error.kind() != std::io::ErrorKind::NotFound;
                    return Err(error).context("No accessible .git metadata");
                }
                crate::resolution::source::verify_worktree(&git.executable, &path)?;
                let origin = local_origin(&git.executable, &path)?
                    .context("Configure the canonical CIRNETLAB Git origin")?;
                let Some(id) = repository_id(&origin) else {
                    blocked = explicit;
                    bail!("Git origin is not a canonical CIRNETLAB repository URL");
                };
                Ok::<_, anyhow::Error>((path, id))
            })();
            match inspected {
                Ok((path, id)) => {
                    result.repositories.insert(path, id);
                }
                Err(error) => {
                    result.skipped.insert(
                        candidate,
                        WorkspaceDiagnostic {
                            reason: format!("{error:#}"),
                            blocked,
                        },
                    );
                }
            }
        }
        Ok(result)
    }

    pub(crate) fn git_available(&self) -> bool {
        self.discover("git", &Requirement::default(), None)
            .is_some()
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

    #[cfg(test)]
    pub(crate) fn requirements(
        &self,
        repository: &Path,
    ) -> Result<(BTreeMap<String, Requirement>, BTreeMap<String, String>)> {
        let (requirements, inputs, _) = self.requirements_for(repository, None, false, &[])?;
        Ok((requirements, inputs))
    }

    fn requirements_for(
        &self,
        repository: &Path,
        revision: Option<&str>,
        verification: bool,
        additional_tools: &[String],
    ) -> Result<RepositoryRequirements> {
        let mut requirements = BTreeMap::<String, Requirement>::new();
        let mut inputs = BTreeMap::new();
        let mut manifest_ids = BTreeSet::new();
        ensure!(
            repository.is_absolute() && repository.is_dir(),
            "Repository directory must be absolute and exist"
        );
        let git = if revision.is_some() || repository.join(".git").exists() {
            self.discover("git", &Requirement::default(), None)
        } else {
            None
        };
        let origin = if let Some(git) = git.as_ref().filter(|_| repository.join(".git").exists()) {
            crate::resolution::source::verify_worktree(&git.executable, repository)?;
            local_origin(&git.executable, repository)?
        } else {
            None
        };
        if revision.is_none()
            && let Some(git) = &git
            && let Some(head) =
                crate::resolution::source::working_head(&git.executable, repository)?
        {
            inputs.insert("git-head".into(), head);
        }
        let source = if let Some(revision) = revision {
            let git = git
                .as_ref()
                .context("Git is required to read the selected commit")?;
            inputs.insert("git-executable-sha256".into(), git.sha256.clone());
            Source::committed(
                repository,
                git.executable.clone(),
                revision,
                REPOSITORY_INPUTS,
                MODULE_INPUTS,
            )?
        } else {
            Source::working_tree(repository)
        };
        let read = |name: &str, inputs: &mut BTreeMap<String, String>| -> Result<Option<String>> {
            let text = source.read(name)?;
            if let Some(value) = &text {
                inputs.insert(name.into(), digest(value.as_bytes()));
            }
            Ok(text)
        };
        let mut modules = source.modules(MODULE_INPUTS)?;
        if verification {
            modules.retain(|module| module != "desktop" && !module.starts_with("desktop/"));
        }
        let mut module_manifests = Vec::new();
        for module in std::iter::once("").chain(modules.iter().map(String::as_str)) {
            let module_path = |name: &str| {
                if module.is_empty() {
                    name.to_owned()
                } else {
                    format!("{module}/{name}")
                }
            };
            let read_module = |name: &str, inputs: &mut BTreeMap<String, String>| {
                read(&module_path(name), inputs)
            };
            for input in UNSUPPORTED_INPUTS {
                let path = module_path(input);
                if source.contains(&path)?
                    && !source.contains(&module_path("cirnet-toolchain.json"))?
                {
                    return Err(UnsupportedRequirements(format!("Unsupported project metadata {path}. Declare the reviewed workload in cirnet-toolchain.json.")).into());
                }
            }
            if !module.is_empty()
                && let Some(text) = read_module("cirnet-toolchain.json", &mut inputs)?
            {
                module_manifests.push((
                    module.to_owned(),
                    serde_json::from_str::<ToolchainManifest>(&text).with_context(|| {
                        format!("Read {}", module_path("cirnet-toolchain.json"))
                    })?,
                ));
            }
            if let Some(manifest) = read_module("Cargo.toml", &mut inputs)? {
                let manifest: toml::Value = toml::from_str(&manifest)?;
                if module.is_empty()
                    && let Some(package) = manifest.get("package")
                {
                    let declared = package
                        .get("repository")
                        .and_then(toml::Value::as_str)
                        .and_then(repository_id);
                    let named = package.get("name").and_then(toml::Value::as_str).and_then(
                        |name| match name {
                            "cirnet-remote-native" => Some("cirnet-remote"),
                            "cirnet-rules" => Some("cirnet-testing"),
                            _ => Self::profiles().iter().copied().find(|id| *id == name),
                        },
                    );
                    manifest_ids.extend(declared);
                    manifest_ids.extend(named.map(str::to_owned));
                }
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
                let toolchain = read_module("rust-toolchain.toml", &mut inputs)?
                    .map(|text| toml::from_str::<toml::Value>(&text))
                    .transpose()?;
                let toolchain = toolchain
                    .as_ref()
                    .and_then(|parsed| parsed.get("toolchain"));
                let channel = match toolchain {
                    Some(spec) => spec
                        .get("channel")
                        .and_then(toml::Value::as_str)
                        .map(str::to_owned),
                    None => read_module("rust-toolchain", &mut inputs)?
                        .map(|text| text.trim().to_owned()),
                };
                if let Some(spec) = toolchain {
                    if let Some(components) = spec.get("components").and_then(toml::Value::as_array)
                    {
                        for component in components {
                            let id = match component.as_str() {
                                Some("clippy") => "cargo-clippy",
                                Some("rustfmt") => "rustfmt",
                                Some("rust-src") => "rust-src",
                                Some("llvm-tools-preview") => "llvm-tools-preview",
                                Some("rustc" | "rust-std" | "cargo") => continue,
                                _ => {
                                    return Err(UnsupportedRequirements(format!(
                                        "Unsupported Rust component {component}"
                                    ))
                                    .into());
                                }
                            };
                            requirements.entry(id.into()).or_default();
                        }
                    }
                    if let Some(targets) = spec.get("targets").and_then(toml::Value::as_array)
                        && !targets
                            .iter()
                            .all(|target| target.as_str() == Some(crate::RUST_HOST))
                    {
                        return Err(UnsupportedRequirements(
                                    "This resolver does not support the requested Rust target on the current platform".into()
                                ).into());
                    }
                }
                if let Some(channel) = &channel {
                    ensure!(
                        version_tuple(channel).is_some()
                            && channel.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
                        "Unsupported Rust channel {channel}"
                    );
                }
                requirements.entry("cargo".into()).or_default();
                requirements
                    .entry("rustc".into())
                    .or_default()
                    .apply_constraint(
                        "rustc",
                        ManifestConstraint {
                            minimum: version.map(str::to_owned),
                            exact: channel,
                        },
                    )?;
                if cfg!(windows) {
                    requirements.entry("msvc".into()).or_default();
                } else {
                    requirements.entry("cxx".into()).or_default();
                }
                read_module("Cargo.lock", &mut inputs)?;
            }
            if let Some(manifest) = read_module("go.mod", &mut inputs)? {
                if module.is_empty() {
                    manifest_ids.extend(
                        manifest
                            .lines()
                            .find_map(|line| line.strip_prefix("module ").and_then(repository_id)),
                    );
                }
                let minimum = manifest
                    .lines()
                    .find_map(|line| line.strip_prefix("go ").map(str::trim));
                let suggested = manifest
                    .lines()
                    .find_map(|line| line.strip_prefix("toolchain go").map(str::trim));
                let minimum = [minimum, suggested]
                    .into_iter()
                    .flatten()
                    .max_by_key(|value| version_order(value));
                requirements
                    .entry("go".into())
                    .or_default()
                    .apply_constraint(
                        "go",
                        ManifestConstraint {
                            minimum: minimum.map(str::to_owned),
                            exact: None,
                        },
                    )?;
                read_module("go.sum", &mut inputs)?;
            }
            if let Some(manifest) = read_module("package.json", &mut inputs)? {
                let parsed: serde_json::Value = serde_json::from_str(&manifest)?;
                if module.is_empty() {
                    manifest_ids.extend(
                        parsed["repository"]["url"]
                            .as_str()
                            .or_else(|| parsed["repository"].as_str())
                            .and_then(repository_id),
                    );
                }
                requirements
                    .entry("node".into())
                    .or_default()
                    .apply_engine("node", &parsed["engines"]["node"])?;
                let (npm_lock, npm) = npm_policy(&parsed, |name| read_module(name, &mut inputs))?;
                if npm_lock
                    || parsed["scripts"].is_object()
                    || npm.is_some()
                    || !parsed["engines"]["npm"].is_null()
                {
                    let requirement = requirements.entry("npm".into()).or_default();
                    requirement.apply_engine("npm", &parsed["engines"]["npm"])?;
                    requirement.apply_constraint(
                        "npm",
                        ManifestConstraint {
                            minimum: None,
                            exact: npm,
                        },
                    )?;
                }
                for (tool, packages) in [
                    ("eslint", &["eslint"][..]),
                    ("vitest", &["vitest"][..]),
                    ("playwright", &["@playwright/test", "playwright"][..]),
                ] {
                    if !packages.iter().any(|package| {
                        ["dependencies", "devDependencies"]
                            .iter()
                            .any(|field| parsed[*field][*package].is_string())
                    }) {
                        continue;
                    }
                    ensure!(
                        npm_lock,
                        "{tool} in {} needs a reviewed package-lock.json",
                        if module.is_empty() {
                            "the repository root"
                        } else {
                            module
                        }
                    );
                    requirements.entry(tool.into()).or_default();
                    let lock = module_path("package-lock.json");
                    let prefix = format!("npm-tool/{tool}/");
                    ensure!(
                        !inputs.keys().any(|key| key.starts_with(&prefix)),
                        "Conflicting npm module lockfiles for {tool}; select a single owner module"
                    );
                    inputs.insert(format!("{prefix}{lock}"), inputs[&lock].clone());
                }
            }
            if let Some(manifest) = read_module("pyproject.toml", &mut inputs)? {
                let manifest: toml::Value = toml::from_str(&manifest)?;
                let spec = manifest
                    .get("project")
                    .and_then(|p| p.get("requires-python"))
                    .and_then(toml::Value::as_str);
                if let Some(spec) = spec {
                    ensure!(
                        python_clauses(spec).is_some(),
                        "Unsupported Python version constraint {spec}"
                    );
                }
                let python = requirements.entry("python".into()).or_default();
                if let Some(spec) = spec {
                    python.python_spec = Some(match &python.python_spec {
                        Some(previous) if previous != spec => format!("{previous},{spec}"),
                        _ => spec.to_owned(),
                    });
                }
                requirements.entry("pip".into()).or_default();
            }
            let requirements_file = read_module("requirements.txt", &mut inputs)?.is_some();
            let verification_lock =
                read_module("requirements-verification.lock", &mut inputs)?.is_some();
            if requirements_file || verification_lock {
                requirements.entry("pip".into()).or_default();
            }
            if let Some(manifest) = read_module("CMakeLists.txt", &mut inputs)? {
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
                if cfg!(windows) {
                    requirements.entry("msvc".into()).or_default();
                } else {
                    requirements.entry("cxx".into()).or_default();
                }
                for line in manifest.lines() {
                    let Some(arguments) = line.trim().strip_prefix("find_package(") else {
                        continue;
                    };
                    let mut arguments = arguments
                        .split([')', '#'])
                        .next()
                        .unwrap_or_default()
                        .split_whitespace();
                    if arguments.next() != Some("Qt6") {
                        continue;
                    }
                    let version = arguments
                        .next()
                        .filter(|value| version_tuple(value).is_some());
                    let exact = version.is_some() && arguments.next() == Some("EXACT");
                    requirements
                        .entry("qt".into())
                        .or_default()
                        .apply_constraint(
                            "qt",
                            ManifestConstraint {
                                minimum: version.filter(|_| !exact).map(str::to_owned),
                                exact: version.filter(|_| exact).map(str::to_owned),
                            },
                        )?;
                }
                let cmake = requirements.entry("cmake".into()).or_default();
                if minimum.as_deref().and_then(version_order)
                    > cmake.minimum.as_deref().and_then(version_order)
                {
                    cmake.minimum = minimum;
                }
            }
        }
        let origin_id = origin.as_deref().and_then(repository_id);
        ensure!(
            manifest_ids.len() <= 1
                && origin_id
                    .as_ref()
                    .is_none_or(|origin| manifest_ids.iter().all(|id| id == origin)),
            "CIRNET repository identity differs between the manifests and local Git origin"
        );
        if let Some(origin) = &origin_id {
            inputs.insert("repository-origin".into(), digest(origin.as_bytes()));
        }
        let id = origin_id.or_else(|| manifest_ids.first().cloned());
        let explicit = read("cirnet-toolchain.json", &mut inputs)?
            .map(|data| {
                serde_json::from_str::<ToolchainManifest>(&data)
                    .context("Read cirnet-toolchain.json")
            })
            .transpose()?;
        let declared = |tool: &str| {
            explicit
                .as_ref()
                .is_some_and(|manifest| manifest.tools.contains_key(tool))
        };
        let mut fallback = |tool: &str, minimum: Option<&str>, exact: Option<&str>| {
            if !declared(tool) {
                let requirement = requirements.entry(tool.into()).or_default();
                if let Some(minimum) = minimum
                    && requirement.minimum.as_deref().and_then(version_order)
                        < version_order(minimum)
                {
                    requirement.minimum = Some(minimum.into());
                }
                if let Some(exact) = exact {
                    requirement.exact.get_or_insert_with(|| exact.into());
                }
            }
        };
        match id.as_deref() {
            Some("cirnet-cli") => {
                if ["git", "node", "npm", "cmake", "pwsh"]
                    .iter()
                    .any(|tool| !declared(tool))
                {
                    read("docs/en/index.md", &mut inputs)?;
                }
                fallback("git", None, None);
                fallback("node", Some("26.0"), None);
                fallback("npm", None, None);
                fallback("cmake", None, None);
                fallback("pwsh", Some("7.4"), None);
            }
            Some("cirnet-remote") => {
                if ["git", "node", "npm", "cmake", "pwsh"]
                    .iter()
                    .any(|tool| !declared(tool))
                {
                    read("docs/en/operations/native-candidate.md", &mut inputs)?;
                }
                fallback("git", None, None);
                fallback("cmake", None, None);
                fallback("node", None, Some("26.12.1"));
                fallback("npm", None, None);
                fallback("pwsh", Some("7.4"), None);
            }
            Some("cirnet-testing") => {
                read("en/docs/distribution.md", &mut inputs)?;
                requirements.entry("git".into()).or_default();
                requirements.entry("pwsh".into()).or_default().minimum = Some("7.2".into());
            }
            Some("cirnet-interface") if !declared("node") => {
                if let Some(workflow) = read(".github/workflows/native-interface.yml", &mut inputs)?
                    && let Some(version) = workflow
                        .lines()
                        .find_map(|line| line.trim().strip_prefix("node-version:").map(str::trim))
                    && version_tuple(version).is_some()
                {
                    fallback("node", None, Some(version));
                }
            }
            Some("cirnet-embedded-hardware")
                if read("scripts/check_rtl.py", &mut inputs)?.is_some() =>
            {
                requirements.entry("python".into()).or_default();
            }
            _ => {}
        }
        let has_manifest = explicit.is_some() || !module_manifests.is_empty();
        for (module, manifest) in explicit
            .map(|manifest| (String::new(), manifest))
            .into_iter()
            .chain(module_manifests)
        {
            if manifest.schema != 1 {
                return Err(UnsupportedRequirements(format!(
                    "Unsupported CIRNET toolchain manifest schema in {module}"
                ))
                .into());
            }
            for (tool, constraint) in manifest.tools {
                if !self.catalog.tools.contains_key(&tool) {
                    return Err(UnsupportedRequirements(format!(
                        "Unsupported tool {tool}; use a Toolchains catalog entry"
                    ))
                    .into());
                }
                let requirement = requirements.entry(tool.clone()).or_default();
                requirement.apply_constraint(&tool, constraint)?;
            }
        }
        if requirements.is_empty() && additional_tools.is_empty() && !has_manifest {
            return Err(NoToolRequirements(repository.to_owned()).into());
        }
        ensure!(
            additional_tools.len() <= 16,
            "Too many additional tool requirements"
        );
        for tool in additional_tools {
            requirements.entry(tool.clone()).or_default();
        }
        for tool in self.tool_order(requirements.keys().cloned())? {
            requirements.entry(tool).or_default();
        }
        if let Some(rustc) = requirements.get("rustc").cloned()
            && let Some(cargo) = requirements.get_mut("cargo")
        {
            cargo.apply_constraint(
                "cargo",
                ManifestConstraint {
                    minimum: rustc.minimum,
                    exact: rustc.exact,
                },
            )?;
        }
        for (tool, requirement) in &requirements {
            if let Some(exact) = &requirement.exact {
                ensure!(
                    requirement.accepts(exact),
                    "Conflicting constraints for {tool} {exact}"
                );
            }
        }
        Ok((requirements, inputs, id))
    }

    pub(crate) fn dependencies(&self, tool: &str) -> &[String] {
        &self.catalog.tools[tool].depends
    }

    pub(crate) fn tool_order(
        &self,
        tools: impl IntoIterator<Item = String>,
    ) -> Result<Vec<String>> {
        self.catalog.order(tools)
    }

    pub(crate) fn tier_inventory(&self, tier: Option<Tier>) -> serde_json::Value {
        let entries: Vec<_> = self.inventory().into_iter().filter_map(|(id, installed)| {
            let selected = self.tier(&id);
            (tier.is_none_or(|tier| selected == tier)).then(|| serde_json::json!({
                "tool": id, "tier": selected, "installed": installed,
                "versions": self.config.packages.get(&id).map(|items| items.iter().map(|p| &p.version).collect::<Vec<_>>()).unwrap_or_default(),
                "storage": (selected != Tier::System).then(|| self.package_store(&id)),
            }))
        }).collect();
        serde_json::json!({"tools": entries, "development_path": self.development, "testing_path": self.testing})
    }

    pub fn inventory(&self) -> BTreeMap<String, Option<Identity>> {
        let default = Requirement::default();
        let rustc = self.discover("rustc", &default, None);
        let node = self.discover("node", &default, None);
        let python = self.discover("python", &default, None);
        let clang = self.discover("clang", &default, None);
        #[cfg(windows)]
        let mut kit = crate::resolution::windows_kit::Kit::detect(
            &default,
            &default,
            Some(&default),
            self.config.existing_root.as_deref(),
            self.discover("qt", &default, None),
        );
        self.catalog
            .tools
            .keys()
            .map(|id| {
                let identity = match id.as_str() {
                    "rustc" => rustc.clone(),
                    "node" => node.clone(),
                    "python" => python.clone(),
                    "clang" => clang.clone(),
                    "clang-tidy" | "llvm-cov" => clang
                        .as_ref()
                        .and_then(|clang| self.llvm_companion(clang, id, &default)),
                    "pip" => python.as_ref().and_then(|tool| self.pip(tool, &default)),
                    "npm" => node.as_ref().and_then(|node| self.npm(node, &default)),
                    "rust-src" | "llvm-tools-preview" => {
                        rustc.as_ref().and_then(|tool| rust_component(id, tool))
                    }
                    #[cfg(windows)]
                    "msvc" | "windows-sdk" | "qt" => kit.tools.remove(id.as_str()),
                    _ => self.discover(id, &default, None),
                };
                (id.clone(), identity)
            })
            .collect()
    }

    pub fn resolve(&self, repo: &Path) -> Result<Environment> {
        self.resolve_for(repo, None, false)
    }

    pub fn resolve_for(
        &self,
        repo: &Path,
        revision: Option<&str>,
        verification: bool,
    ) -> Result<Environment> {
        self.resolve_with(repo, revision, verification, &[])
    }

    pub fn resolve_with(
        &self,
        repo: &Path,
        revision: Option<&str>,
        verification: bool,
        additional_tools: &[String],
    ) -> Result<Environment> {
        Ok(self
            .resolve_requirements(repo, revision, verification, additional_tools)?
            .0)
    }

    pub(crate) fn resolve_requirements(
        &self,
        repo: &Path,
        revision: Option<&str>,
        verification: bool,
        additional_tools: &[String],
    ) -> Result<(Environment, BTreeMap<String, Requirement>)> {
        let repository = repo.canonicalize().context("Open repository directory")?;
        let (requirements, inputs, id) =
            self.requirements_for(&repository, revision, verification, additional_tools)?;
        #[cfg(windows)]
        let mut kit = if ["msvc", "windows-sdk", "qt"]
            .iter()
            .any(|tool| requirements.contains_key(*tool))
        {
            crate::resolution::windows_kit::Kit::detect(
                requirements.get("msvc").unwrap_or(&Requirement::default()),
                requirements
                    .get("windows-sdk")
                    .unwrap_or(&Requirement::default()),
                requirements.get("qt"),
                self.config.existing_root.as_deref(),
                requirements
                    .get("qt")
                    .and_then(|req| self.discover("qt", req, None)),
            )
        } else {
            crate::resolution::windows_kit::Kit::default()
        };
        let mut tools = Vec::new();
        let mut missing = BTreeMap::new();
        let clang = requirements.get("clang").and_then(|req| {
            self.discover_matching("clang", req, None, |clang| {
                ["clang-tidy", "llvm-cov"].into_iter().all(|id| {
                    requirements
                        .get(id)
                        .is_none_or(|req| self.llvm_companion(clang, id, req).is_some())
                })
            })
            .or_else(|| self.discover("clang", req, None))
        });
        let rustc = requirements.get("rustc").and_then(|req| {
            self.discover_matching("rustc", req, None, |rustc| {
                [
                    "cargo",
                    "cargo-clippy",
                    "rustfmt",
                    "rust-src",
                    "llvm-tools-preview",
                ]
                .into_iter()
                .all(|id| {
                    requirements.get(id).is_none_or(|req| match id {
                        "rust-src" | "llvm-tools-preview" => {
                            rust_component(id, rustc).is_some_and(|tool| req.accepts(&tool.version))
                        }
                        _ => self.discover(id, req, rustc.executable.parent()).is_some(),
                    })
                })
            })
            .or_else(|| self.discover("rustc", req, None))
        });
        let node = requirements.get("node").and_then(|req| {
            let npm = requirements.get("npm");
            self.discover_matching("node", req, None, |node| {
                npm.is_none_or(|req| self.npm(node, req).is_some())
            })
            .or_else(|| self.discover("node", req, None))
        });
        let python = requirements
            .get("python")
            .and_then(|req| {
                self.discover_matching("python", req, None, |python| {
                    requirements
                        .get("pip")
                        .is_none_or(|req| self.pip(python, req).is_some())
                })
            })
            .or_else(|| {
                requirements
                    .get("python")
                    .and_then(|req| self.discover("python", req, None))
            });
        let mut variables = BTreeMap::new();
        if self.testing != self.managed
            || self.config.testing_root.is_some()
            || requirements
                .keys()
                .any(|tool| Self::web_package(tool).is_some())
        {
            variables.insert(
                "PLAYWRIGHT_BROWSERS_PATH".into(),
                crate::store::display_path(&self.testing.join("browsers")),
            );
            variables.insert("PLAYWRIGHT_SKIP_BROWSER_GC".into(), "1".into());
            variables.insert(
                "npm_config_cache".into(),
                crate::store::display_path(&self.testing.join("npm-cache")),
            );
        }
        #[cfg(windows)]
        variables.append(&mut kit.variables);
        for id in self.tool_order(requirements.keys().cloned())? {
            let requirement = &requirements[&id];
            if self
                .dependencies(&id)
                .iter()
                .any(|dep| missing.contains_key(dep))
            {
                missing.insert(id, requirement.clone());
                continue;
            }
            let tool = match id.as_str() {
                "rustc" => rustc.clone(),
                "clang" => clang.clone(),
                "clang-tidy" | "llvm-cov" => clang
                    .as_ref()
                    .and_then(|clang| self.llvm_companion(clang, &id, requirement)),
                "cargo" | "cargo-clippy" | "rustfmt" => rustc
                    .as_ref()
                    .and_then(|rustc| self.discover(&id, requirement, rustc.executable.parent())),
                "node" => node.clone(),
                "npm" => node.as_ref().and_then(|node| self.npm(node, requirement)),
                "python" => python.clone(),
                "pip" => python
                    .as_ref()
                    .and_then(|python| self.pip(python, requirement)),
                "eslint" | "playwright" | "vitest" => self
                    .javascript_tool(
                        &repository,
                        revision,
                        &inputs,
                        &id,
                        requirement,
                        node.as_ref(),
                    )
                    .map(|(identity, browsers)| {
                        if let Some(root) = browsers {
                            variables.insert(
                                "PLAYWRIGHT_BROWSERS_PATH".into(),
                                crate::store::display_path(&root),
                            );
                        }
                        identity
                    }),
                "rust-src" | "llvm-tools-preview" => {
                    rustc.as_ref().and_then(|tool| rust_component(&id, tool))
                }
                #[cfg(windows)]
                "msvc" | "windows-sdk" | "qt" => kit.tools.remove(id.as_str()),
                _ => self.discover(&id, requirement, None),
            };
            let tool = tool.filter(|tool| requirement.accepts(&tool.version));
            match tool {
                Some(tool) => {
                    #[cfg(unix)]
                    if id == "qt"
                        && let Some(prefix) = query_qt(&tool.executable, "QT_INSTALL_PREFIX")
                    {
                        variables.insert(
                            "CMAKE_PREFIX_PATH".into(),
                            crate::store::display_path(&prefix),
                        );
                        variables.insert("QTDIR".into(), crate::store::display_path(&prefix));
                    }
                    if id == "rustc" {
                        variables.insert(
                            "RUSTC".into(),
                            tool.executable.to_string_lossy().into_owned(),
                        );
                    }
                    if id == "go" {
                        variables.insert("GOTOOLCHAIN".into(), "local".into());
                    }
                    #[cfg(windows)]
                    if id == "git" {
                        // MinGit may load templates through a path deeper than MAX_PATH.
                        variables.insert("GIT_CONFIG_COUNT".into(), "1".into());
                        variables.insert("GIT_CONFIG_KEY_0".into(), "core.longpaths".into());
                        variables.insert("GIT_CONFIG_VALUE_0".into(), "true".into());
                    }
                    tools.push(tool);
                }
                None => {
                    missing.insert(id, requirement.clone());
                }
            }
        }
        tools.sort_by(|left, right| left.tool.cmp(&right.tool));
        #[cfg(windows)]
        tools.extend(kit.tools.into_values().filter(|tool| {
            (tool.tool.starts_with("msvc-") && !missing.contains_key("msvc"))
                || (tool.tool == "windows-sdk-mt" && !missing.contains_key("windows-sdk"))
        }));
        for tool in &mut tools {
            tool.tier = self
                .catalog
                .tools
                .get(&tool.tool)
                .map(|tool| tool.tier)
                .or(Some(Tier::System));
        }
        let mut path_prepend = Vec::new();
        // Cargo and rustc must come from the same bin directory and precede other PATH entries.
        for tool in &tools {
            if !matches!(tool.tool.as_str(), "rust-src" | "llvm-tools-preview")
                && let Some(parent) = tool.executable.parent()
                && !path_prepend.iter().any(|part| part == parent)
            {
                path_prepend.push(parent.to_path_buf());
            }
        }
        #[cfg(windows)]
        for path in kit.paths {
            if !path_prepend.contains(&path) {
                path_prepend.push(path);
            }
        }
        let additional_tools: BTreeSet<_> = additional_tools.iter().cloned().collect();
        let fingerprint = digest(&serde_json::to_vec(&(
            &repository,
            &id,
            revision,
            verification,
            &additional_tools,
            &inputs,
            &tools,
            &missing,
            &path_prepend,
            &variables,
        ))?);
        Ok((
            Environment {
                schema: 1,
                repository,
                repository_id: id,
                revision: revision.map(str::to_owned),
                verification,
                additional_tools,
                inputs,
                tools,
                missing,
                path_prepend,
                variables,
                fingerprint,
            },
            requirements,
        ))
    }

    pub(crate) fn discover(
        &self,
        id: &str,
        requirement: &Requirement,
        paired_bin: Option<&Path>,
    ) -> Option<Identity> {
        self.discover_matching(id, requirement, paired_bin, |_| true)
    }

    fn discover_matching(
        &self,
        id: &str,
        requirement: &Requirement,
        paired_bin: Option<&Path>,
        select: impl Fn(&Identity) -> bool,
    ) -> Option<Identity> {
        let tool = self.catalog.tools.get(id)?;
        let executable = exe_name(&tool.executable);
        let mut paths = Vec::new();
        let managed_roots = [
            self.managed_path(),
            &self.development,
            &self.testing,
            self.root.path(),
        ]
        .map(|root| root.join("packages"));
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
            let preferred = self.package_store(id);
            let mut seen_roots = BTreeSet::new();
            let candidates = [preferred, self.managed_path(), self.root.path()]
                .into_iter()
                .filter(|path| seen_roots.insert(*path))
                .flat_map(|path| {
                    directories(&path.join("packages").join(id))
                        .into_iter()
                        .rev()
                });
            for folder in candidates {
                if folder
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("install-"))
                    && let Ok(Some(receipt)) = read_json::<Receipt>(&folder.join("receipt.json"))
                    && receipt.schema == 1
                    && receipt.tool == id
                    && requirement.accepts(&receipt.version)
                    && safe_relative(&receipt.executable)
                    && receipt
                        .valid_provenance(self.config.packages.get(id).map_or(&[], Vec::as_slice))
                {
                    let path = folder.join(&receipt.executable);
                    if path
                        .canonicalize()
                        .ok()
                        .is_some_and(|path| path.starts_with(&folder))
                        && receipt.entrypoints.iter().all(|(relative, expected)| {
                            safe_relative(relative)
                                && folder
                                    .join(relative)
                                    .canonicalize()
                                    .ok()
                                    .filter(|path| path.starts_with(&folder))
                                    .and_then(|path| self.observed_digest(&path).ok())
                                    .as_ref()
                                    == Some(expected)
                        })
                    {
                        paths.push((
                            path,
                            receipt.provider,
                            Some((receipt.executable_sha256, receipt.package_sha256)),
                        ));
                    }
                }
            }
            if id == "rustup" {
                let home = env::var_os("CARGO_HOME").map(PathBuf::from).or_else(|| {
                    env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                        .map(|home| PathBuf::from(home).join(".cargo"))
                });
                let bootstrap = self.root.path().join("bootstrap").join("cargo");
                let managed = self.development.join("rust/cargo");
                for home in [
                    managed,
                    self.managed.join("rust/cargo"),
                    self.root.path().join("rust/cargo"),
                    bootstrap,
                ]
                .into_iter()
                .chain(home.filter(|home| home.is_absolute()))
                {
                    paths.push((home.join("bin").join(&executable), "rustup".into(), None));
                }
            }
            if matches!(id, "cargo" | "rustc" | "cargo-clippy" | "rustfmt") {
                let home = env::var_os("RUSTUP_HOME").map(PathBuf::from).or_else(|| {
                    env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                        .map(|home| PathBuf::from(home).join(".rustup"))
                });
                let homes = [
                    self.development.join("rust/rustup"),
                    self.managed.join("rust/rustup"),
                    self.root.path().join("rust/rustup"),
                    self.root.path().join("bootstrap/rustup"),
                ]
                .into_iter()
                .chain(home.filter(|home| home.is_absolute()));
                for home in homes {
                    for installed in directories(&home.join("toolchains")).into_iter().rev() {
                        let name = installed.file_name()?.to_string_lossy();
                        if !name.ends_with(crate::RUST_HOST) {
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
            #[cfg(unix)]
            if id == "qt"
                && let Some(root) = env::var_os("QTDIR")
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
            {
                paths.extend(
                    ["bin/qmake6", "bin/qmake"]
                        .map(|name| (root.join(name), "qt_kit".into(), None)),
                );
            }
            #[cfg(windows)]
            if id == "clang" {
                paths.extend(
                    crate::resolution::windows_kit::llvm_bins()
                        .into_iter()
                        .map(|bin| (bin.join(&executable), "visual_studio_llvm".into(), None)),
                );
            }
            #[cfg(target_os = "macos")]
            if matches!(
                id,
                "clang" | "clang-tidy" | "llvm-cov" | "cxx" | "git" | "make"
            ) && let Some(path) = apple_developer_tool(&executable)
            {
                paths.push((path, "xcode".into(), None));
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
                #[cfg(windows)]
                if source == "visual_studio_llvm"
                    && path.canonicalize().ok().as_ref() != Some(&path)
                {
                    return None;
                }
                let path = path.canonicalize().ok()?;
                if !path.is_file()
                    || (expected.is_none()
                        && managed_roots.iter().any(|root| path.starts_with(root)))
                    || !seen.insert(path.clone())
                {
                    return None;
                }
                let sha256 = self.observed_digest(&path).ok()?;
                if expected.as_ref().is_some_and(|(value, _)| value != &sha256) {
                    return None;
                }
                let version = self.probe(id, &path).ok()?;
                if id == "rustc" && !direct_rust(&path) {
                    return None;
                }
                #[cfg(unix)]
                if id == "qt" && !unix_qt_kit(&path) {
                    return None;
                }
                requirement.accepts(&version).then(|| Identity {
                    tool: id.into(),
                    executable: path,
                    version,
                    sha256,
                    source,
                    tier: Some(tool.tier),
                    package_sha256: expected.and_then(|(_, package)| package),
                    entrypoints: BTreeMap::new(),
                })
            })
            .filter(select)
            .reduce(|best, next| {
                if version_order(&next.version) > version_order(&best.version) {
                    next
                } else {
                    best
                }
            })
    }

    pub(crate) fn web_root(&self, inputs: &BTreeMap<String, String>, id: &str) -> Option<PathBuf> {
        let (manifest, lock) = Self::web_paths(inputs, id)?;
        let key = digest(format!("{}:{}", inputs.get(&manifest)?, inputs.get(&lock)?).as_bytes());
        Some(self.testing.join("web").join(key).join(id))
    }

    fn web_paths(inputs: &BTreeMap<String, String>, id: &str) -> Option<(String, String)> {
        let prefix = format!("npm-tool/{id}/");
        let lock = inputs
            .keys()
            .find_map(|name| name.strip_prefix(&prefix))
            .unwrap_or("package-lock.json");
        let manifest = format!("{}package.json", lock.strip_suffix("package-lock.json")?);
        (inputs.contains_key(&manifest) && inputs.contains_key(lock))
            .then(|| (manifest, lock.into()))
    }

    pub(crate) fn web_lock<'a>(
        inputs: &'a BTreeMap<String, String>,
        id: &str,
    ) -> Option<&'a String> {
        inputs.get(&Self::web_paths(inputs, id)?.1)
    }

    pub(crate) fn web_package(id: &str) -> Option<(&'static str, &'static str)> {
        match id {
            "eslint" => Some(("eslint", "bin/eslint.js")),
            "playwright" => Some(("playwright", "cli.js")),
            "vitest" => Some(("vitest", "vitest.mjs")),
            _ => None,
        }
    }

    pub(crate) fn web_version(
        &self,
        repository: &Path,
        revision: Option<&str>,
        id: &str,
        inputs: &BTreeMap<String, String>,
    ) -> Result<Option<String>> {
        let Some((name, _)) = Self::web_package(id) else {
            return Ok(None);
        };
        let Some((_, lock)) = self.web_inputs(repository, revision, inputs, id)? else {
            return Ok(None);
        };
        let lock: serde_json::Value = serde_json::from_slice(&lock)?;
        Ok(lock["packages"][format!("node_modules/{name}")]["version"]
            .as_str()
            .filter(|v| version_tuple(v).is_some())
            .map(str::to_owned))
    }

    pub(crate) fn web_inputs(
        &self,
        repository: &Path,
        revision: Option<&str>,
        inputs: &BTreeMap<String, String>,
        id: &str,
    ) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        let Some((manifest, lock)) = Self::web_paths(inputs, id) else {
            return Ok(None);
        };
        let source = if let Some(revision) = revision {
            let git = self
                .discover("git", &Requirement::default(), None)
                .context("Git required for committed npm inputs")?;
            Source::committed(
                repository,
                git.executable,
                revision,
                &[&manifest, &lock],
                &[],
            )?
        } else {
            Source::working_tree(repository)
        };
        let read = |name: &str| -> Result<Vec<u8>> {
            let text = source
                .read(name)?
                .context("Package input disappeared")?
                .into_bytes();
            ensure!(
                digest(&text) == inputs[name],
                "Package manifests changed since resolution"
            );
            Ok(text)
        };
        Ok(Some((read(&manifest)?, read(&lock)?)))
    }

    pub(crate) fn web_proof(root: &Path, id: &str) -> Option<BTreeMap<PathBuf, String>> {
        let (name, entry) = Self::web_package(id)?;
        let relative = PathBuf::from("node_modules").join(name);
        [relative.join("package.json"), relative.join(entry)]
            .into_iter()
            .map(|key| {
                let file = root.join(&key).canonicalize().ok()?;
                file.starts_with(root)
                    .then_some((key, file_digest(&file).ok()?))
            })
            .collect()
    }

    pub(crate) fn web_generations(root: &Path) -> impl Iterator<Item = PathBuf> {
        directories(&root.join("generations"))
            .into_iter()
            .rev()
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("install-"))
            })
            .chain(std::iter::once(root.to_owned()))
    }

    fn asset_files(
        root: &Path,
        directory: &Path,
        runtime_log: Option<&Path>,
        entries: &mut BTreeMap<PathBuf, String>,
    ) -> Result<()> {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            ensure!(
                path.canonicalize()? == path,
                "managed asset redirects outside its generation"
            );
            if kind.is_dir() {
                Self::asset_files(root, &path, runtime_log, entries)?;
            } else {
                ensure!(kind.is_file(), "managed assets must be ordinary files");
                if runtime_log == Some(path.as_path()) {
                    continue;
                }
                ensure!(
                    entries.len() < 32_768,
                    "Too many files in managed asset generation"
                );
                entries.insert(path.strip_prefix(root)?.to_owned(), file_digest(&path)?);
            }
        }
        Ok(())
    }

    pub(crate) fn web_tree(root: &Path) -> Result<String> {
        let mut entries = BTreeMap::new();
        Self::asset_files(root, &root.join("node_modules"), None, &mut entries)?;
        Ok(digest(&serde_json::to_vec(&entries)?))
    }

    pub(crate) fn verified_web(root: &Path, id: &str) -> bool {
        let Ok(Some(receipt)) =
            read_json::<BTreeMap<PathBuf, String>>(&root.join("package-proof.json"))
        else {
            return false;
        };
        if Self::web_proof(root, id).as_ref() != Some(&receipt) {
            return false;
        }
        if root
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "generations")
        {
            let recorded = read_json::<String>(&root.join("tree-proof.json"))
                .ok()
                .flatten();
            return recorded.is_some() && Self::web_tree(root).ok() == recorded;
        }
        true
    }

    pub(crate) fn browser_store(&self) -> PathBuf {
        self.testing.join("b")
    }

    pub(crate) fn browser_paths_fit(
        files: &BTreeMap<PathBuf, String>,
        staged: &Path,
        installed: &Path,
    ) -> bool {
        !cfg!(windows)
            || files
                .keys()
                .filter_map(|path| path.strip_prefix(staged).ok())
                .filter(|path| {
                    path.extension().is_some_and(|extension| extension == "exe")
                        || path.file_name().is_some_and(|name| name == "icudtl.dat")
                })
                .all(|path| {
                    crate::store::display_path(&installed.join(path))
                        .encode_utf16()
                        .count()
                        < 260
                })
    }

    pub(crate) fn verified_browser(
        &self,
        generation: &Path,
        modules: &Path,
    ) -> Option<(PathBuf, BTreeMap<PathBuf, String>)> {
        let selected = read_json::<String>(&generation.join("browser-generation.json")).ok()?;
        let root = if let Some(name) = selected {
            if !(name.starts_with("g-") || name.starts_with("install-"))
                || !safe_relative(Path::new(&name))
                || Path::new(&name).components().count() != 1
            {
                return None;
            }
            self.browser_store().join(name)
        } else {
            self.testing.join("browsers")
        };
        if root.canonicalize().ok()? != root {
            return None;
        }
        let actual = Self::browser_files(modules, &root)?;
        if !Self::browser_paths_fit(&actual, &root, &root) {
            return None;
        }
        let recorded =
            read_json::<BTreeMap<PathBuf, String>>(&generation.join("browser-proof.json"))
                .ok()??;
        let expected: BTreeMap<_, _> = actual
            .iter()
            .map(|(path, hash)| {
                let archive_path = path
                    .strip_prefix(modules)
                    .ok()
                    .map(|path| generation.join("node_modules").join(path));
                (archive_path.unwrap_or_else(|| path.clone()), hash.clone())
            })
            .collect();
        retained_browser_proof(&self.testing, &recorded, &expected).then_some((root, actual))
    }

    pub(crate) fn browser_files(modules: &Path, root: &Path) -> Option<BTreeMap<PathBuf, String>> {
        let manifest = modules.join("playwright-core/browsers.json");
        let metadata: serde_json::Value = read_json(&manifest).ok()??;
        let mut proof = BTreeMap::from([(manifest.clone(), file_digest(&manifest).ok()?)]);
        let browsers = if cfg!(windows) {
            [
                (
                    "chromium",
                    &["chrome-win64/chrome.exe", "chrome-win/chrome.exe"][..],
                ),
                (
                    "chromium-headless-shell",
                    &[
                        "chrome-headless-shell-win64/chrome-headless-shell.exe",
                        "chrome-headless-shell-win64/headless_shell.exe",
                    ][..],
                ),
            ]
        } else if cfg!(target_os = "macos") {
            [
                (
                    "chromium",
                    &[
                        "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
                        "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
                    ][..],
                ),
                (
                    "chromium-headless-shell",
                    &["chrome-headless-shell-mac-arm64/chrome-headless-shell"][..],
                ),
            ]
        } else {
            [
                (
                    "chromium",
                    &["chrome-linux64/chrome", "chrome-linux/chrome"][..],
                ),
                (
                    "chromium-headless-shell",
                    &[
                        "chrome-headless-shell-linux64/chrome-headless-shell",
                        "chrome-headless-shell-linux64/headless_shell",
                    ][..],
                ),
            ]
        };
        for (browser, variants) in browsers {
            let revision = metadata["browsers"]
                .as_array()?
                .iter()
                .find(|item| item["name"] == browser)?["revision"]
                .as_str()?;
            if revision.is_empty() || !revision.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let directory = root.join(format!("{}-{revision}", browser.replace('-', "_")));
            if directory.canonicalize().ok()? != directory {
                return None;
            }
            if !directory.join("INSTALLATION_COMPLETE").is_file() {
                return None;
            }
            let path = variants
                .iter()
                .map(|file| directory.join(file))
                .find(|file| file.is_file())?
                .canonicalize()
                .ok()?;
            if !path.starts_with(&directory) {
                return None;
            }
            let mut files = BTreeMap::new();
            // Chromium can write this diagnostic beside its executable at runtime.
            let runtime_log = path.with_file_name("debug.log");
            Self::asset_files(root, &directory, Some(&runtime_log), &mut files).ok()?;
            proof.extend(
                files
                    .into_iter()
                    .map(|(file, hash)| (root.join(file), hash)),
            );
        }
        Some(proof)
    }

    fn javascript_tool(
        &self,
        repository: &Path,
        revision: Option<&str>,
        inputs: &BTreeMap<String, String>,
        id: &str,
        requirement: &Requirement,
        node: Option<&Identity>,
    ) -> Option<(Identity, Option<PathBuf>)> {
        let node = node?;
        let (name, file) = Self::web_package(id)?;
        let expected = self.web_version(repository, revision, id, inputs).ok()??;
        if !requirement.accepts(&expected) {
            return None;
        }
        let shared = self.web_root(inputs, id)?;
        let (manifest, _) = Self::web_paths(inputs, id)?;
        let module = repository.join(Path::new(&manifest).parent()?);
        let roots = Self::web_generations(&shared)
            .filter(|path| Self::verified_web(path, id))
            .chain((revision.is_none() && id != "playwright").then_some(module));
        for root in roots {
            let modules = root.join("node_modules");
            let package = modules.join(name);
            let manifest = package.join("package.json");
            let Some(metadata) = read_json::<serde_json::Value>(&manifest).ok().flatten() else {
                continue;
            };
            if metadata["version"] != expected {
                continue;
            }
            let Ok(entry) = package.join(file).canonicalize() else {
                continue;
            };
            if !entry.starts_with(&package) {
                continue;
            }
            let mut entrypoints = BTreeMap::from([
                (entry.clone(), file_digest(&entry).ok()?),
                (manifest.clone(), file_digest(&manifest).ok()?),
            ]);
            let browsers = if id == "playwright" {
                let Some((root, proof)) = self.verified_browser(&root, &modules) else {
                    continue;
                };
                entrypoints.extend(proof.into_iter().filter(|(path, _)| {
                    matches!(
                        path.file_name().and_then(|name| name.to_str()),
                        Some(
                            "browsers.json"
                                | "chrome.exe"
                                | "chrome-headless-shell.exe"
                                | "headless_shell.exe"
                                | "chrome"
                                | "chrome-headless-shell"
                                | "headless_shell"
                        )
                    )
                }));
                Some(root)
            } else {
                None
            };
            return Some((
                Identity {
                    tool: id.into(),
                    executable: node.executable.clone(),
                    version: expected,
                    sha256: node.sha256.clone(),
                    source: "npm_lock".into(),
                    tier: Some(Tier::Testing),
                    package_sha256: Self::web_lock(inputs, id).cloned(),
                    entrypoints,
                },
                browsers,
            ));
        }
        None
    }

    fn pip(&self, python: &Identity, requirement: &Requirement) -> Option<Identity> {
        let output = capture(
            Command::new(&python.executable).args(["-I", "-m", "pip", "--version"]),
            4096,
        )
        .ok()?;
        let text = std::str::from_utf8(&output)
            .ok()?
            .trim()
            .strip_prefix("pip ")?;
        let (version, module) = text.split_once(" from ")?;
        let path = PathBuf::from(module.rsplit_once(" (python ")?.0)
            .canonicalize()
            .ok()?;
        let distribution = if cfg!(windows) {
            python.executable.parent()?
        } else {
            python.executable.parent()?.parent()?
        };
        if !path.starts_with(distribution) || !requirement.accepts(version) {
            return None;
        }
        let main = path.join("__main__.py");
        let code = path.join("__init__.py");
        Some(Identity {
            tool: "pip".into(),
            executable: python.executable.clone(),
            version: version.into(),
            source: "python_distribution".into(),
            tier: Some(self.tier("pip")),
            sha256: python.sha256.clone(),
            package_sha256: python.package_sha256.clone(),
            entrypoints: BTreeMap::from([
                (main.clone(), file_digest(&main).ok()?),
                (code.clone(), file_digest(&code).ok()?),
            ]),
        })
    }

    fn npm(&self, node: &Identity, requirement: &Requirement) -> Option<Identity> {
        let bin = node.executable.parent()?;
        let wrapper = bin
            .join(if cfg!(windows) { "npm.cmd" } else { "npm" })
            .canonicalize()
            .ok()?;
        #[cfg(unix)]
        if node.package_sha256.is_some()
            && wrapper != bin.parent()?.join("lib/node_modules/npm/bin/npm-cli.js")
        {
            return None;
        }
        let cli = if cfg!(windows) {
            bin.join("node_modules/npm/bin/npm-cli.js")
        } else {
            wrapper.clone()
        };
        let cli = cli.canonicalize().ok()?;
        let bytes = crate::store::capture(
            Command::new(&node.executable)
                .arg(&cli)
                .arg("--version")
                .env_remove("NODE_OPTIONS")
                .env_remove("NODE_PATH"),
            4096,
        )
        .ok()?;
        let version = std::str::from_utf8(&bytes).ok()?.trim();
        requirement.accepts(version).then_some(())?;
        Some(Identity {
            tool: "npm".into(),
            version: version.into(),
            sha256: file_digest(&wrapper).ok()?,
            executable: wrapper,
            source: "node_distribution".into(),
            tier: Some(Tier::Development),
            package_sha256: node.package_sha256.clone(),
            entrypoints: BTreeMap::from([(cli.clone(), file_digest(&cli).ok()?)]),
        })
    }

    fn llvm_companion(
        &self,
        clang: &Identity,
        id: &str,
        requirement: &Requirement,
    ) -> Option<Identity> {
        let executable = clang
            .executable
            .parent()?
            .join(exe_name(id))
            .canonicalize()
            .ok()?;
        if executable.parent()? != clang.executable.parent()? {
            return None;
        }
        let sha256 = self.observed_digest(&executable).ok()?;
        if clang.package_sha256.is_some() {
            let generation = clang.executable.ancestors().find_map(|root| {
                let receipt: Receipt = read_json(&root.join("receipt.json")).ok()??;
                (receipt.tool == "clang").then_some((root, receipt))
            })?;
            let relative = executable.strip_prefix(generation.0).ok()?;
            if generation.1.entrypoints.get(relative) != Some(&sha256) {
                return None;
            }
        }
        let version = self.probe(id, &executable).ok()?;
        if version_order(&clang.version) != version_order(&version)
            || !requirement.accepts(&version)
        {
            return None;
        }
        Some(Identity {
            tool: id.into(),
            executable,
            version,
            sha256,
            source: "llvm_distribution".into(),
            tier: Some(Tier::Testing),
            package_sha256: clang.package_sha256.clone(),
            entrypoints: BTreeMap::new(),
        })
    }

    pub(crate) fn probe(&self, id: &str, executable: &Path) -> Result<String> {
        let Some(observations) = &self.workspace_observations else {
            return self.probe_version(id, executable);
        };
        let key = (id.to_owned(), executable.to_owned());
        let mut observations = observations.lock().unwrap();
        observations
            .probes
            .entry(key)
            .or_insert_with(|| {
                self.probe_version(id, executable)
                    .map_err(|error| format!("{error:#}"))
            })
            .clone()
            .map_err(anyhow::Error::msg)
    }

    fn observed_digest(&self, path: &Path) -> Result<String> {
        let Some(observations) = &self.workspace_observations else {
            return file_digest(path);
        };
        let mut observations = observations.lock().unwrap();
        if let Some(digest) = observations.digests.get(path) {
            return Ok(digest.clone());
        }
        let digest = file_digest(path)?;
        observations.digests.insert(path.to_owned(), digest.clone());
        Ok(digest)
    }

    fn probe_version(&self, id: &str, executable: &Path) -> Result<String> {
        let tool = self.catalog.tools.get(id).context("Unknown tool")?;
        let mut command = Command::new(executable);
        command
            .env_remove("NODE_OPTIONS")
            .env_remove("NODE_PATH")
            .env("RUSTUP_AUTO_INSTALL", "0")
            .env("GOTOOLCHAIN", "local")
            .args(&tool.probe);
        let limit = Duration::from_secs(if id == "pwsh" { 8 } else { 3 });
        let (status, output) = crate::store::capture_timed(&mut command, limit, 8192, true)?;
        ensure!(status.success(), "Version probe failed");
        let text = std::str::from_utf8(&output)?;
        text.split_whitespace()
            .map(|word| word.trim_start_matches("go").trim_start_matches('v'))
            .find(|word| version_tuple(word).is_some())
            .map(str::to_owned)
            .context("No version in probe output")
    }
}

fn direct_rust(path: &Path) -> bool {
    let Some(root) = path.parent().and_then(Path::parent) else {
        return false;
    };
    let platform = root.join("lib/rustlib").join(crate::RUST_HOST);
    directories(&root.join("lib/rustlib")).contains(&platform)
        && fs::read_dir(platform.join("lib"))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .any(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_file())
                    && entry.file_name().to_string_lossy().starts_with("libstd-")
            })
}

fn retained_browser_proof(
    store: &Path,
    recorded: &BTreeMap<PathBuf, String>,
    expected: &BTreeMap<PathBuf, String>,
) -> bool {
    if recorded == expected {
        return true;
    }
    if recorded.len() != expected.len() {
        return false;
    }
    let Some((first, digest)) = expected.first_key_value() else {
        return false;
    };
    let Ok(relative) = first.strip_prefix(store) else {
        return false;
    };
    // A moved store has one old absolute prefix for every browser and npm proof path.
    // Compare the complete rebased set of relative paths and hashes.
    recorded.iter().any(|(path, hash)| {
        if !path.is_absolute() || hash != digest || !path.ends_with(relative) {
            return false;
        }
        let Some(previous) = path.ancestors().nth(relative.components().count()) else {
            return false;
        };
        expected.iter().all(|(path, hash)| {
            path.strip_prefix(store)
                .ok()
                .filter(|relative| safe_relative(relative))
                .is_some_and(|relative| recorded.get(&previous.join(relative)) == Some(hash))
        })
    })
}

#[cfg(target_os = "macos")]
fn apple_developer_tool(executable: &str) -> Option<PathBuf> {
    let mut xcrun = Command::new("/usr/bin/xcrun");
    xcrun.args(["--find", executable]);
    let bytes = capture(&mut xcrun, 8192).ok()?;
    let path = PathBuf::from(std::str::from_utf8(&bytes).ok()?.trim());
    Root::local_path(&path).ok().filter(|path| path.is_file())
}

#[cfg(unix)]
fn unix_qt_kit(qmake: &Path) -> bool {
    unix_qt_files(qmake).is_some()
}

#[cfg(unix)]
pub(crate) fn unix_qt_files(qmake: &Path) -> Option<Vec<PathBuf>> {
    let libs = query_qt(qmake, "QT_INSTALL_LIBS")?;
    ["Qt6Core", "Qt6Widgets", "Qt6Concurrent", "Qt6Test"]
        .iter()
        .flat_map(|module| {
            [
                libs.join("cmake")
                    .join(module)
                    .join(format!("{module}Config.cmake")),
                if cfg!(target_os = "macos") {
                    libs.join(format!("{module}.framework/Versions/A/{module}"))
                } else {
                    libs.join(format!("lib{module}.so.6"))
                },
            ]
        })
        .map(|path| path.canonicalize().ok().filter(|file| file.is_file()))
        .collect()
}

#[cfg(unix)]
fn query_qt(qmake: &Path, key: &str) -> Option<PathBuf> {
    let output = capture(Command::new(qmake).args(["-query", key]), 8192).ok()?;
    let path = PathBuf::from(std::str::from_utf8(&output).ok()?.trim());
    path.is_absolute().then_some(path)
}

fn rust_component(id: &str, rustc: &Identity) -> Option<Identity> {
    let root = rustc.executable.parent()?.parent()?;
    let component = match id {
        "rust-src" => root.join("lib/rustlib/src/rust/library/core/src/lib.rs"),
        "llvm-tools-preview" => root
            .join("lib/rustlib")
            .join(crate::RUST_HOST)
            .join("bin")
            .join(exe_name("llvm-cov")),
        _ => return None,
    }
    .canonicalize()
    .ok()?;
    Some(Identity {
        tool: id.into(),
        executable: component.clone(),
        version: rustc.version.clone(),
        sha256: file_digest(&component).ok()?,
        source: "rust_component".into(),
        tier: None,
        package_sha256: None,
        entrypoints: BTreeMap::new(),
    })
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

pub(crate) fn version_tuple(value: &str) -> Option<ToolVersion> {
    let numbers = value.trim().split(['-', '+']).next()?;
    let mut parts = numbers.split('.');
    let version = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next().map_or(Some(0), |s| s.parse().ok())?,
    );
    match parts.next() {
        // Windows Git appends a vendor build to an otherwise standard version.
        Some("windows") => {
            parts.next()?.parse::<u64>().ok()?;
        }
        Some(build) => {
            build.parse::<u64>().ok()?;
        }
        None => {}
    }
    parts.next().is_none().then_some(version)
}

pub(crate) fn version_order(value: &str) -> Option<(ToolVersion, u64)> {
    Some((
        version_tuple(value)?,
        value
            .split(['-', '+'])
            .next()?
            .split('.')
            .nth(if value.contains(".windows.") { 4 } else { 3 })
            .and_then(|part| part.parse().ok())
            .unwrap_or(0),
    ))
}

fn node_range(range: &str, version: (u64, u64, u64)) -> bool {
    range.split("||").any(|clause| {
        !clause.trim().is_empty()
            && clause.split_whitespace().all(|part| {
                let Some((op, bound, precision)) = node_bound(part) else {
                    return false;
                };
                let same_prefix = precision == 0
                    || (version.0 == bound.0
                        && (precision == 1 || version.1 == bound.1)
                        && (precision <= 2 || version.2 == bound.2));
                match op {
                    ">=" => version >= bound,
                    ">" => version > bound && !same_prefix,
                    "<=" => version <= bound || same_prefix,
                    "<" => version < bound,
                    "^" => {
                        version >= bound
                            && version.0 == bound.0
                            && (bound.0 != 0 || precision == 1 || version.1 == bound.1)
                            && (bound.0 != 0
                                || bound.1 != 0
                                || precision < 3
                                || version.2 == bound.2)
                    }
                    "~" => {
                        version >= bound
                            && version.0 == bound.0
                            && (precision == 1 || version.1 == bound.1)
                    }
                    "" | "=" => same_prefix,
                    _ => false,
                }
            })
    })
}

fn node_bound(part: &str) -> Option<(&str, ToolVersion, usize)> {
    let raw = part.trim_start_matches(['<', '>', '=', '^', '~']);
    let op = &part[..part.len() - raw.len()];
    let raw = raw.strip_prefix('v').unwrap_or(raw);
    if !matches!(op, "" | "=" | ">" | ">=" | "<" | "<=" | "^" | "~") {
        return None;
    }
    let mut numbers = [0; 3];
    let mut precision = 0;
    let mut wildcard = false;
    for (index, component) in raw.split('.').enumerate() {
        if index >= 3 {
            return None;
        }
        if matches!(component, "*" | "x" | "X") {
            wildcard = true;
        } else {
            if wildcard
                || component.is_empty()
                || !component.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            numbers[index] = component.parse().ok()?;
            precision += 1;
        }
    }
    if precision == 0 && !matches!(op, "" | "=") {
        return None;
    }
    Some((op, (numbers[0], numbers[1], numbers[2]), precision))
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
    fn orders_dependencies_and_rejects_invalid_catalogs() -> Result<()> {
        let mut catalog: Catalog = serde_json::from_str(CATALOG)?;
        assert_eq!(
            catalog.order(["cargo-clippy".into(), "npm".into()])?,
            ["rustc", "cargo", "cargo-clippy", "node", "npm"]
        );
        catalog
            .tools
            .get_mut("rustc")
            .unwrap()
            .depends
            .push("cargo".into());
        assert!(
            catalog
                .order(["cargo".into()])
                .unwrap_err()
                .to_string()
                .contains("cycle")
        );
        catalog.tools.get_mut("rustc").unwrap().depends = vec!["unknown".into()];
        assert!(
            catalog
                .order(["cargo".into()])
                .unwrap_err()
                .to_string()
                .contains("unknown")
        );
        Ok(())
    }

    #[test]
    fn python_constraints_preserve_upper_and_lower_bounds() {
        assert!(python_spec_matches(">=3.13,<3.15,!=3.14.4", (3, 14, 5)));
        assert!(!python_spec_matches(">=3.13,<3.15,!=3.14.4", (3, 14, 4)));
        assert!(!python_spec_matches(">=3.13,<3.15", (3, 15, 0)));
        assert!(python_clauses("not-a-version").is_none());
    }

    #[test]
    fn strict_tool_versions_and_python_version_shapes() {
        assert!(version_tuple("14.44.35207.1").is_some());
        assert!(version_tuple("2.56.0.windows.4").is_some());
        assert!(version_tuple("1.2.3.4.5").is_none());
        assert!(version_tuple("1.2.3.").is_none());
        assert!(python_clauses(">=3.13,<3.15.0.1").is_none());
        assert!(version_order("2.56.0.windows.10") > version_order("2.56.0.windows.9"));
        assert!(version_order("14.44.35207.10") > version_order("14.44.35207.9"));
    }

    #[test]
    fn cargo_source_receipt_requires_complete_matching_provenance() -> Result<()> {
        let mut receipt: Receipt = serde_json::from_value(serde_json::json!({
            "schema":1,"tool":"cargo-audit","version":"99.0.0","executable":"bin/audit.exe",
            "executable_sha256":"a".repeat(64), "provider":"cargo_source"
        }))?;
        assert!(!receipt.valid_provenance(&[]));
        let fixture = tempfile::tempdir()?;
        let source = fixture.path().canonicalize()?;
        let lock = source.join("Cargo.lock");
        fs::write(&lock, "version = 4")?;
        fs::write(source.join("build.rs"), "original source")?;
        let pin = file_digest(&lock)?;
        let proof = crate::provisioning::provision::CargoSourceReview {
            snapshot_sha256: crate::provisioning::provision::cargo_snapshot(&source, None)?,
            lock_sha256: pin.clone(),
            environment_sha256: "c".repeat(64),
        };
        receipt.package_sha256 = Some(proof.digest()?);
        receipt.source_review = Some(proof);
        let package = |pin: &str| -> Result<crate::provisioning::provision::Package> {
            Ok(serde_json::from_value(serde_json::json!({
                "version":"99.0.0",
                "source":{"provider":"cargo_source","source":source,
                    "lock_sha256":pin,"executable":"bin/audit.exe"}
            }))?)
        };
        assert!(receipt.valid_provenance(&[package(&pin)?]));
        assert!(!receipt.valid_provenance(&[package(&"c".repeat(64))?]));
        fs::write(&lock, "version = 4\n# lock changed")?;
        assert!(!receipt.valid_provenance(&[package(&pin)?]));
        fs::write(&lock, "version = 4")?;
        fs::write(source.join("build.rs"), "changed source")?;
        assert!(!receipt.valid_provenance(&[package(&pin)?]));
        receipt.source_review.as_mut().unwrap().lock_sha256 = "d".repeat(64);
        assert!(!receipt.valid_provenance(&[package(&"d".repeat(64))?]));
        Ok(())
    }

    #[test]
    fn npm_engines_apply_per_tool_and_respect_partial_boundaries() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        fs::write(
            scratch.path().join("package.json"),
            r#"{"engines":{"node":">22 <25","npm":"10.x || >=11.2"}} "#,
        )?;
        let registry = Registry::open(Root::at(&scratch.path().join("state"))?)?;
        let (requirements, _) = registry.requirements(scratch.path())?;
        assert!(!requirements["node"].accepts("22.9.1"));
        assert!(requirements["node"].accepts("23.0.0"));
        assert!(requirements["npm"].accepts("10.9.1"));
        assert!(!requirements["npm"].accepts("11.1.9"));
        assert!(!requirements["npm"].accepts("11.2.0-rc.1"));
        Ok(())
    }

    #[test]
    fn accepts_only_canonical_repository_metadata() {
        assert_eq!(
            repository_id("git@github.com:CIRNETLAB/cirnet-cli.git").as_deref(),
            Some("cirnet-cli")
        );
        assert_eq!(
            repository_id("https://github.com/cirnetlab/cirnet-interface").as_deref(),
            Some("cirnet-interface")
        );
        assert_eq!(
            repository_id("ssh://git@github.com/CIRNETLAB/Hardware_Lab.v2.git").as_deref(),
            Some("hardware_lab.v2")
        );
        assert_eq!(
            repository_id("https://github.com/cirnetlab/cirnet-rules.git").as_deref(),
            Some("cirnet-testing")
        );
        for invalid in ["..", "owner%2frepo", "repo?query", "repo#fragment"] {
            assert_eq!(
                repository_id(&format!("https://github.com/cirnetlab/{invalid}")),
                None
            );
        }
        assert_eq!(
            repository_id("https://github.com.example.invalid/cirnetlab/cirnet-cli"),
            None
        );
        assert_eq!(
            repository_id("https://github.com/cirnetlab/cirnet-cli/extra"),
            None
        );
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

    #[test]
    fn declarative_requirements_constrain_inference_and_reject_conflicts() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let registry = Registry::open(Root::at(scratch.path())?)?;
        let manifest = scratch.path().join("cirnet-toolchain.json");
        assert!(registry.requirements(scratch.path()).is_err());
        fs::write(&manifest, r#"{"schema":1,"tools":{}}"#)?;
        assert!(registry.requirements(scratch.path())?.0.is_empty());

        fs::write(
            scratch.path().join("package.json"),
            r#"{"engines":{"node":">=26 <27"},"scripts":{}}"#,
        )?;
        fs::write(
            &manifest,
            r#"{"schema":1,"tools":{"node":{"exact":"26.12.1"},"windows-sdk":{"minimum":"10.0.26100.2"}}}"#,
        )?;
        let (requirements, inputs) = registry.requirements(scratch.path())?;
        assert!(inputs.contains_key("cirnet-toolchain.json"));
        assert!(requirements["node"].accepts("26.12.1"));
        assert!(!requirements["node"].accepts("26.12.2"));
        assert!(!requirements["windows-sdk"].accepts("10.0.26100.1"));
        assert!(requirements.contains_key("npm"));

        for (contents, expected) in [
            (
                r#"{"schema":1,"tools":{"node":{"exact":"24.0.0"}}}"#,
                "Conflicting constraints",
            ),
            (
                r#"{"schema":1,"tools":{"external":{"exact":"1.0.0"}}}"#,
                "Unsupported tool",
            ),
            (
                r#"{"schema":1,"tools":{"node":{"url":"https://example.invalid"}}}"#,
                "Read cirnet-toolchain.json",
            ),
            (
                r#"{"schema":1,"tools":{"node":{"exact":"26.12.1"},"node":{"exact":"24.0.0"}}}"#,
                "Duplicate tool requirement",
            ),
        ] {
            fs::write(&manifest, contents)?;
            let error = registry.requirements(scratch.path()).unwrap_err();
            assert!(format!("{error:#}").contains(expected));
        }
        Ok(())
    }

    #[test]
    fn lockfiles_identify_unsupported_or_conflicting_package_managers() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let registry = Registry::open(Root::at(scratch.path())?)?;
        fs::write(
            scratch.path().join("package.json"),
            r#"{"scripts":{"test":"never run this"}}"#,
        )?;
        for (name, manager) in [("pnpm-lock.yaml", "pnpm"), ("yarn.lock", "Yarn")] {
            let other = scratch.path().join(name);
            fs::write(&other, "lock")?;
            let error = registry.requirements(scratch.path()).unwrap_err();
            assert!(format!("{error:#}").contains(&format!("{name} requires {manager}")));
            let npm = scratch.path().join("package-lock.json");
            fs::write(&npm, "{}")?;
            assert!(
                registry
                    .requirements(scratch.path())
                    .unwrap_err()
                    .to_string()
                    .contains("Conflicting")
            );
            fs::remove_file(npm)?;
            fs::remove_file(other)?;
        }
        fs::write(scratch.path().join("package-lock.json"), "{}")?;
        assert!(registry.requirements(scratch.path())?.0.contains_key("npm"));
        Ok(())
    }

    #[test]
    fn explicit_tools_replace_only_their_legacy_defaults() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let registry = Registry::open(Root::at(scratch.path())?)?;
        fs::write(
            scratch.path().join("Cargo.toml"),
            "[package]\nname='cirnet-remote-native'",
        )?;
        assert!(registry.requirements(scratch.path())?.0["node"].accepts("26.12.1"));
        fs::write(
            scratch.path().join("cirnet-toolchain.json"),
            r#"{"schema":1,"tools":{"node":{"exact":"24.0.0"}}}"#,
        )?;
        let (requirements, _) = registry.requirements(scratch.path())?;
        assert!(requirements["node"].accepts("24.0.0"));
        assert!(!requirements["node"].accepts("26.12.1"));
        assert_eq!(requirements["pwsh"].minimum.as_deref(), Some("7.4"));
        assert!(requirements.contains_key("rustc"));
        Ok(())
    }
}
#[test]
fn retained_browser_proof_requires_a_single_prefix_and_every_hash() {
    let (old, new) = if cfg!(windows) {
        ("C:/old", "C:/new")
    } else {
        ("/old", "/new")
    };
    let old = Path::new(old);
    let new = Path::new(new);
    let browser = "b/g-123/chromium-5/chrome";
    let lock =
        "web/pin/playwright/generations/install-1/node_modules/playwright-core/browsers.json";
    let expected = BTreeMap::from([
        (new.join(browser), "browser".into()),
        (new.join(lock), "lock".into()),
    ]);
    let mut recorded = BTreeMap::from([
        (old.join(browser), "browser".into()),
        (old.join(lock), "lock".into()),
    ]);
    assert!(retained_browser_proof(new, &recorded, &expected));
    recorded.insert(old.join(lock), "wrong".into());
    assert!(!retained_browser_proof(new, &recorded, &expected));
    recorded.remove(&old.join(lock));
    recorded.insert(new.join(lock), "lock".into());
    assert!(!retained_browser_proof(new, &recorded, &expected));
}
#[test]
fn module_requirements_and_lockfiles_are_shared_by_resolution() -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let repo = scratch.path().join("project");
    fs::create_dir_all(repo.join("packages/frontend"))?;
    fs::create_dir_all(repo.join("tools/rust"))?;
    fs::create_dir_all(repo.join("packages/fixtures/untrusted"))?;
    fs::write(
        repo.join("tools/rust/Cargo.toml"),
        "[package]\nname='component'\nrust-version='1.82'\n",
    )?;
    fs::write(
        repo.join("tools/rust/rust-toolchain.toml"),
        "[toolchain]\nchannel='1.90.0'\ncomponents=['clippy','llvm-tools-preview']\n",
    )?;
    fs::write(
        repo.join("tools/rust/requirements-verification.lock"),
        "pytest==9.0.0\n",
    )?;
    fs::write(
        repo.join("packages/frontend/package.json"),
        r#"{"engines":{"node":">=22"},"devDependencies":{"vitest":"3.0.1"}}"#,
    )?;
    fs::write(
        repo.join("packages/frontend/package-lock.json"),
        r#"{"packages":{"node_modules/vitest":{"version":"3.0.1"}}}"#,
    )?;
    fs::write(
        repo.join("packages/fixtures/untrusted/package.json"),
        "ignored",
    )?;
    let registry = Registry::open(Root::at(&scratch.path().join("state"))?)?;
    let (requirements, inputs) = registry.requirements(&repo)?;
    for tool in [
        "cargo",
        "cargo-clippy",
        "llvm-tools-preview",
        "node",
        "npm",
        "python",
        "pip",
        "vitest",
    ] {
        assert!(requirements.contains_key(tool), "missing {tool}");
    }
    assert_eq!(requirements["cargo"].exact.as_deref(), Some("1.90.0"));
    assert!(!requirements["node"].accepts("21.0.0"));
    assert_eq!(
        registry
            .web_version(&repo, None, "vitest", &inputs)?
            .as_deref(),
        Some("3.0.1")
    );
    assert_eq!(
        Registry::web_lock(&inputs, "vitest"),
        inputs.get("packages/frontend/package-lock.json")
    );
    assert!(!inputs.contains_key("packages/fixtures/untrusted/package.json"));
    fs::write(
        repo.join("tools/rust/rust-toolchain.toml"),
        "[toolchain]\nchannel='1.90.0'\n",
    )?;
    fs::write(repo.join("Cargo.toml"), "[package]\nname='root'\n")?;
    fs::write(
        repo.join("rust-toolchain.toml"),
        "[toolchain]\nchannel='1.91.0'\n",
    )?;
    assert!(
        registry
            .requirements(&repo)
            .unwrap_err()
            .to_string()
            .contains("Conflicting exact versions")
    );
    Ok(())
}
