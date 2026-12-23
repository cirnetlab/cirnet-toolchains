use std::{
    collections::BTreeMap,
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};

use crate::store::capture;

const MAX_INPUT: usize = 16 * 1024 * 1024;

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
        list.args(["ls-tree", "-l", "-z", revision, "--"])
            .args(names);
        let entries = capture(&mut list, 64 * 1024)?;
        for entry in std::str::from_utf8(&entries)?.split_terminator('\0') {
            let (metadata, name) = entry.split_once('\t').context("Invalid Git tree entry")?;
            let fields: Vec<_> = metadata.split_whitespace().collect();
            ensure!(
                fields.len() == 4
                    && matches!(fields[0], "100644" | "100755")
                    && fields[1] == "blob"
                    && names.contains(&name),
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
            let file = match fs::File::open(self.root.join(name)) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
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
}

impl Commit {
    fn command(&self, root: &Path) -> Command {
        let mut command = Command::new(&self.git);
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
}
