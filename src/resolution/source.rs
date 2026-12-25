use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};

use crate::store::{capture, capture_status};

pub(crate) const MAX_INPUT: usize = 16 * 1024 * 1024;
const MODULE_CONTAINERS: &[&str] = &[
    "apps",
    "crates",
    "desktop",
    "management",
    "modules",
    "native",
    "packages",
    "testing",
    "tools",
];
const MAX_MODULE_DEPTH: usize = 3;
const MAX_MODULE_DIRS: usize = 256;

fn module_input(name: &str, inputs: &[&str]) -> bool {
    let parts: Vec<_> = name.split('/').collect();
    parts.len() >= 2
        && parts.len() <= MAX_MODULE_DEPTH + 1
        && MODULE_CONTAINERS.contains(&parts[0])
        && inputs.contains(parts.last().unwrap())
        && parts[..parts.len() - 1].iter().all(|part| module_dir(part))
        && crate::resolution::registry::safe_relative(Path::new(name))
}

fn module_dir(name: &str) -> bool {
    !name.starts_with('.')
        && !matches!(
            name,
            "node_modules"
                | "target"
                | "build"
                | "dist"
                | "vendor"
                | "third_party"
                | "fixtures"
                | "testdata"
                | "tests"
                | "examples"
                | "docs"
        )
}

pub(crate) struct Source<'a> {
    root: &'a Path,
    commit: Option<Commit>,
}

struct Commit {
    git: PathBuf,
    files: BTreeMap<String, (String, usize)>,
}

impl<'a> Source<'a> {
    pub(crate) fn working_tree(root: &'a Path) -> Self {
        Self { root, commit: None }
    }

    pub(crate) fn committed(
        root: &'a Path,
        git: PathBuf,
        revision: &'a str,
        names: &[&str],
        module_inputs: &[&str],
    ) -> Result<Self> {
        ensure!(
            revision.len() == 40
                && revision
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "Select an exact lowercase Git commit"
        );
        ensure!(
            root.join(".git").exists(),
            "Revision resolution requires a Git worktree root"
        );
        let mut commit = Commit {
            git,
            files: BTreeMap::new(),
        };
        let mut verify = commit.command(root);
        let resolved = capture(
            verify.args(["rev-parse", "--verify", &format!("{revision}^{{commit}}")]),
            128,
        )?;
        ensure!(
            String::from_utf8(resolved)?.trim() == revision,
            "The selected revision is not a local commit"
        );
        let mut list = commit.command(root);
        list.args(["ls-tree", "-r", "-l", "-z", revision, "--"])
            .args(names);
        if !module_inputs.is_empty() {
            list.args(MODULE_CONTAINERS);
        }
        let entries = capture(&mut list, 4 * 1024 * 1024)?;
        for entry in std::str::from_utf8(&entries)?.split_terminator('\0') {
            let (metadata, name) = entry.split_once('\t').context("Invalid Git tree entry")?;
            if !names.contains(&name) && !module_input(name, module_inputs) {
                continue;
            }
            let fields: Vec<_> = metadata.split_whitespace().collect();
            ensure!(
                fields.len() == 4
                    && matches!(fields[0], "100644" | "100755")
                    && fields[1] == "blob",
                "Unsupported committed Toolchains input {name}"
            );
            let size = fields[3].parse::<usize>()?;
            ensure!(
                size <= MAX_INPUT,
                "Committed Toolchains input is too large: {name}"
            );
            commit.files.insert(name.into(), (fields[2].into(), size));
        }
        Ok(Self {
            root,
            commit: Some(commit),
        })
    }

    pub(crate) fn modules(&self, inputs: &[&str]) -> Result<BTreeSet<String>> {
        let mut modules = BTreeSet::new();
        if let Some(commit) = &self.commit {
            modules.extend(
                commit
                    .files
                    .keys()
                    .filter(|name| module_input(name, inputs))
                    .map(|name| name.rsplit_once('/').unwrap().0.to_owned()),
            );
        } else {
            let canonical_root = self.root.canonicalize()?;
            let mut queue: Vec<_> = MODULE_CONTAINERS
                .iter()
                .map(|name| ((*name).to_owned(), 1))
                .collect();
            let mut visited = 0;
            while let Some((directory, depth)) = queue.pop() {
                let path = self.root.join(&directory);
                let metadata = match fs::symlink_metadata(&path) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(error).with_context(|| format!("Inspect module {directory}"));
                    }
                };
                if !metadata.is_dir()
                    || path.canonicalize()? != canonical_root.join(&directory)
                    || fs::symlink_metadata(path.join(".git")).is_ok()
                {
                    continue;
                }
                visited += 1;
                ensure!(
                    visited <= MAX_MODULE_DIRS,
                    "Too many Toolchains module directories"
                );
                if inputs.iter().any(|name| path.join(name).is_file()) {
                    modules.insert(directory.clone());
                }
                if depth < MAX_MODULE_DEPTH {
                    for child in fs::read_dir(path)? {
                        let child = child?;
                        if child.file_type()?.is_dir()
                            && let Some(name) = child.file_name().to_str()
                            && module_dir(name)
                        {
                            ensure!(
                                queue.len() + visited < MAX_MODULE_DIRS,
                                "Too many Toolchains module directories"
                            );
                            queue.push((format!("{directory}/{name}"), depth + 1));
                        }
                    }
                }
            }
        }
        ensure!(
            modules.len() <= MAX_MODULE_DIRS,
            "Too many Toolchains module directories"
        );
        Ok(modules)
    }

    pub(crate) fn read(&self, name: &str) -> Result<Option<String>> {
        let bytes = if let Some(commit) = &self.commit {
            let Some((object, size)) = commit.files.get(name) else {
                return Ok(None);
            };
            let data = capture(
                commit.command(self.root).args(["cat-file", "blob", object]),
                *size,
            )?;
            ensure!(data.len() == *size, "Git blob size changed for {name}");
            data
        } else {
            let path = match self.root.join(name).canonicalize() {
                Ok(path) => path,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            ensure!(
                path.starts_with(self.root.canonicalize()?),
                "Repository input escapes checkout: {name}"
            );
            let file = fs::File::open(path)?;
            ensure!(
                file.metadata()?.is_file(),
                "Repository input is not a file: {name}"
            );
            let mut result = Vec::new();
            file.take((MAX_INPUT + 1) as u64).read_to_end(&mut result)?;
            ensure!(
                result.len() <= MAX_INPUT,
                "Repository input is too large: {name}"
            );
            result
        };
        Ok(Some(
            String::from_utf8(bytes).with_context(|| format!("Read {name}"))?,
        ))
    }

    pub(crate) fn contains(&self, name: &str) -> Result<bool> {
        if let Some(commit) = &self.commit {
            return Ok(commit.files.contains_key(name));
        }
        Ok(self.root.join(name).try_exists()?)
    }
}

impl Commit {
    fn command(&self, root: &Path) -> Command {
        git_command(&self.git, root)
    }
}

pub(crate) fn verify_worktree(git: &Path, root: &Path) -> Result<()> {
    let output = capture(
        git_command(git, root).args(["rev-parse", "--show-toplevel"]),
        32 * 1024,
    )
    .context("Git metadata does not identify a worktree")?;
    let reported = Path::new(std::str::from_utf8(&output)?.trim_end_matches(['\r', '\n']));
    ensure!(
        reported.is_absolute() && reported.canonicalize()? == root,
        "Git metadata points to a different worktree"
    );
    Ok(())
}

pub(crate) fn working_head(git: &Path, root: &Path) -> Result<Option<String>> {
    let (status, bytes) = capture_status(
        git_command(git, root).args(["rev-parse", "--verify", "HEAD"]),
        128,
    )?;
    if status.code() == Some(128) {
        return Ok(None);
    }
    ensure!(status.success(), "Cannot read the checkout's Git HEAD");
    Ok(Some(String::from_utf8(bytes)?.trim().to_owned()))
}

pub(crate) fn local_origin(git: &Path, root: &Path) -> Result<Option<String>> {
    let (status, bytes) = capture_status(
        git_command(git, root).args([
            "config",
            "--local",
            "--no-includes",
            "--get-all",
            "remote.origin.url",
        ]),
        16 * 1024,
    )?;
    if status.code() == Some(1) {
        return Ok(None);
    }
    ensure!(
        status.success(),
        "Cannot read the checkout's local Git origin"
    );
    let text = String::from_utf8(bytes)?;
    let mut urls = text.lines();
    let url = urls.next().context("Empty Git origin")?;
    ensure!(urls.next().is_none(), "Multiple Git origin URLs");
    Ok(Some(url.to_owned()))
}

fn git_command(git: &Path, root: &Path) -> Command {
    let mut command = Command::new(git);
    for (key, _) in env::vars_os().filter(|(key, _)| {
        key.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
    }) {
        command.env_remove(key);
    }
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .stdin(Stdio::null())
        .current_dir(root);
    command
}
