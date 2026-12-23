use std::{
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

const MAX_JSON: u64 = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Root(PathBuf);

impl Root {
    pub fn open() -> Result<Self> {
        let path = match env::var_os("CIRNET_TOOLCHAINS_ROOT") {
            Some(path) => PathBuf::from(path),
            None => PathBuf::from(env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is missing")?)
                .join("CIRNETLAB")
                .join("Toolchains"),
        };
        Self::at(&path)
    }

    pub fn at(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "Toolchains root must be absolute");
        #[cfg(windows)]
        ensure!(
            matches!(path.components().next(), Some(std::path::Component::Prefix(prefix))
                if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))),
            "Toolchains root must be on a local drive",
        );
        fs::create_dir_all(path)?;
        Ok(Self(path.canonicalize()?))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut contents = Vec::new();
    file.take(MAX_JSON + 1).read_to_end(&mut contents)?;
    ensure!(
        contents.len() as u64 <= MAX_JSON,
        "JSON file exceeds size limit"
    );
    Ok(Some(
        serde_json::from_slice(&contents).with_context(|| path.display().to_string())?,
    ))
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path
        .parent()
        .context("State file has no parent directory")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    let data = serde_json::to_vec_pretty(value)?;
    ensure!(
        data.len() as u64 <= MAX_JSON,
        "JSON file exceeds size limit"
    );
    file.write_all(&data)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub(crate) fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

pub(crate) fn file_digest(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}
