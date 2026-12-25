use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    resolution::registry::{Identity, Requirement, version_order, version_tuple},
    store::{capture, file_digest},
};

fn visual_studio(program_files: &Path, component: Option<&str>) -> Vec<PathBuf> {
    let vswhere = program_files.join("Microsoft Visual Studio/Installer/vswhere.exe");
    let mut probe = Command::new(vswhere);
    probe.args(["-products", "*", "-version", "[17.0,19.0)"]);
    if let Some(component) = component {
        // An older instance may be the only one with the requested toolset.
        probe.args(["-sort", "-requires", component]);
    }
    probe.args(["-property", "installationPath", "-utf8"]);
    let Ok(data) = capture(&mut probe, 16 * 1024) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&data)
        .trim_start_matches('\u{feff}')
        .lines()
        .map(|line| PathBuf::from(line.trim()))
        .filter_map(|path| crate::store::Root::local_path(&path).ok())
        .collect()
}

pub(crate) fn llvm_bins() -> Vec<PathBuf> {
    let Some(program_files) = env::var_os("ProgramFiles(x86)").map(PathBuf::from) else {
        return Vec::new();
    };
    visual_studio(&program_files, None)
        .into_iter()
        .filter_map(|vs| {
            let bin = vs.join("VC/Tools/Llvm/x64/bin");
            (bin.canonicalize().ok().as_ref() == Some(&bin) && bin.is_dir()).then_some(bin)
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct Kit {
    pub tools: BTreeMap<&'static str, Identity>,
    pub paths: Vec<PathBuf>,
    pub variables: BTreeMap<String, String>,
}

impl Kit {
    pub(crate) fn detect(
        msvc: &Requirement,
        sdk: &Requirement,
        qt: Option<&Requirement>,
        existing: Option<&Path>,
        managed: Option<Identity>,
    ) -> Self {
        let mut kit = Self::default();
        let program_files = env::var_os("ProgramFiles(x86)").map(PathBuf::from);
        if let Some(program_files) = &program_files {
            kit.msvc(program_files, msvc);
            kit.sdk(program_files, sdk);
        }
        if let Some(qt) = qt {
            kit.qt(qt, existing, managed);
        }
        kit
    }

    fn msvc(&mut self, program_files: &Path, requirement: &Requirement) {
        for vs in visual_studio(
            program_files,
            Some("Microsoft.VisualStudio.Component.VC.Tools.x86.x64"),
        ) {
            if self.try_msvc(&vs.join("VC"), requirement) {
                return;
            }
        }
    }

    fn try_msvc(&mut self, vc: &Path, requirement: &Requirement) -> bool {
        let preferred =
            fs::read_to_string(vc.join("Auxiliary/Build/Microsoft.VCToolsVersion.default.txt"))
                .ok()
                .map(|version| version.trim().to_owned());
        let mut candidates = version_dirs(&vc.join("Tools/MSVC"));
        candidates.reverse();
        if let Some(index) = candidates
            .iter()
            .position(|(version, _)| Some(version) == preferred.as_ref())
        {
            candidates[..=index].rotate_right(1);
        }
        candidates.into_iter().any(|(version, toolset)| {
            requirement.accepts(&version) && self.select_msvc(vc, &toolset, &version)
        })
    }

    fn select_msvc(&mut self, vc: &Path, toolset: &Path, version: &str) -> bool {
        let bin = toolset.join("bin/Hostx64/x64");
        let cl = bin.join("cl.exe");
        let link = bin.join("link.exe");
        if !toolset.join("include/vcruntime.h").is_file()
            || !toolset.join("lib/x64/libcmt.lib").is_file()
        {
            return false;
        }
        let (Some(cl), Some(link)) = (
            identity("msvc", &cl, version),
            identity("msvc-link", &link, version),
        ) else {
            return false;
        };
        self.tools.insert("msvc", cl);
        self.tools.insert("msvc-link", link);
        if let Some(nmake) = identity("msvc-nmake", &bin.join("nmake.exe"), version) {
            self.tools.insert("msvc-nmake", nmake);
        }
        self.paths.push(bin);
        self.append_path("INCLUDE", toolset.join("include"));
        self.append_path("LIB", toolset.join("lib/x64"));
        self.append_path("LIBPATH", toolset.join("lib/x64"));
        self.set_path("VCINSTALLDIR", vc.to_owned());
        self.set_path("VCToolsInstallDir", toolset.to_owned());
        true
    }

    fn sdk(&mut self, program_files: &Path, requirement: &Requirement) {
        let mut roots = Vec::new();
        if let Some(configured) = env::var_os("WindowsSdkDir")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            roots.push(configured);
        }
        roots.push(program_files.join("Windows Kits/10"));
        for root in roots {
            for (version, include) in version_dirs(&root.join("Include")).into_iter().rev() {
                if !requirement.accepts(&version) {
                    continue;
                }
                let bin = root.join("bin").join(&version).join("x64");
                let lib = root.join("Lib").join(&version);
                if !include.join("um/Windows.h").is_file()
                    || !include.join("ucrt/stdio.h").is_file()
                    || !lib.join("um/x64/kernel32.lib").is_file()
                    || !lib.join("ucrt/x64/ucrt.lib").is_file()
                {
                    continue;
                }
                let (Some(rc), Some(mt)) = (
                    identity("windows-sdk", &bin.join("rc.exe"), &version),
                    identity("windows-sdk-mt", &bin.join("mt.exe"), &version),
                ) else {
                    continue;
                };
                self.tools.insert("windows-sdk", rc);
                self.tools.insert("windows-sdk-mt", mt);
                self.paths.push(bin);
                for part in ["ucrt", "shared", "um", "winrt", "cppwinrt"] {
                    let path = include.join(part);
                    if path.is_dir() {
                        self.append_path("INCLUDE", path);
                    }
                }
                self.append_path("LIB", lib.join("ucrt/x64"));
                self.append_path("LIB", lib.join("um/x64"));
                self.set_path("WindowsSdkDir", root);
                self.variables
                    .insert("WindowsSDKVersion".into(), format!("{version}\\"));
                return;
            }
        }
    }

    fn qt(
        &mut self,
        requirement: &Requirement,
        existing: Option<&Path>,
        managed: Option<Identity>,
    ) {
        let mut candidates: Vec<PathBuf> = managed
            .as_ref()
            .and_then(|tool| tool.executable.parent()?.parent())
            .map(PathBuf::from)
            .into_iter()
            .chain(env::var_os("QTDIR").map(PathBuf::from))
            .collect();
        let roots = existing.map(|p| p.join("qt")).into_iter().chain(
            env::var_os("SystemDrive")
                .map(|drive| PathBuf::from(format!("{}\\Qt", drive.to_string_lossy()))),
        );
        for root in roots {
            for (_, version) in version_dirs(&root).into_iter().rev() {
                candidates.push(version.join("msvc2022_64"));
            }
        }
        for kit in candidates.into_iter().filter(|kit| kit.is_absolute()) {
            let mkspecs = kit.join("mkspecs");
            let Ok(cfg) = fs::read_to_string(mkspecs.join("qconfig.pri")) else {
                continue;
            };
            let value = |key: &str| {
                cfg.lines().find_map(|line| {
                    let (name, value) = line.split_once('=')?;
                    (name.trim() == key).then(|| value.trim())
                })
            };
            if value("QT_ARCH") != Some("x86_64")
                || !mkspecs.join("qmodule.pri").is_file()
                || !kit.join("lib/Qt6Core.lib").is_file()
                || !kit.join("bin/Qt6Core.dll").is_file()
            {
                continue;
            }
            let Some(version) = value("QT_VERSION").filter(|version| requirement.accepts(version))
            else {
                continue;
            };
            let cmake = kit.join("lib/cmake");
            if !["Qt6", "Qt6Widgets", "Qt6Concurrent", "Qt6Test"]
                .iter()
                .all(|component| {
                    cmake
                        .join(component)
                        .join(format!("{component}Config.cmake"))
                        .is_file()
                })
            {
                continue;
            }
            let bin = kit.join("bin");
            let Some(mut tool) = identity("qt", &bin.join("qmake.exe"), version) else {
                continue;
            };
            let deploy = bin.join("windeployqt.exe");
            let Ok(deploy_digest) = file_digest(&deploy) else {
                continue;
            };
            if let Some(selected) = &managed
                && selected.executable == tool.executable
            {
                tool = selected.clone();
            }
            tool.entrypoints.insert(deploy, deploy_digest);
            self.tools.insert("qt", tool);
            self.paths.push(bin);
            self.set_path("Qt6_DIR", cmake.join("Qt6"));
            self.set_path("QTDIR", kit);
            return;
        }
    }

    fn set_path(&mut self, name: &str, path: PathBuf) {
        self.variables
            .insert(name.into(), path.to_string_lossy().into_owned());
    }

    fn append_path(&mut self, name: &str, path: PathBuf) {
        let value = self.variables.entry(name.into()).or_default();
        if !value.is_empty() {
            value.push(';');
        }
        value.push_str(&path.to_string_lossy());
    }
}

fn valid_version(value: &str) -> bool {
    value.bytes().all(|b| b.is_ascii_digit() || b == b'.') && version_tuple(value).is_some()
}

fn version_dirs(path: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<_> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (valid_version(&name) && entry.path().is_dir()).then(|| (name, entry.path()))
        })
        .collect();
    found.sort_by_key(|(version, _)| {
        (
            version_order(version),
            version
                .split('.')
                .nth(3)
                .and_then(|n| n.parse::<u32>().ok()),
        )
    });
    found
}

fn identity(tool: &str, path: &Path, version: &str) -> Option<Identity> {
    let executable = path.canonicalize().ok()?;
    if !executable.is_file() {
        return None;
    }
    Some(Identity {
        tool: tool.into(),
        version: version.into(),
        sha256: file_digest(&executable).ok()?,
        executable,
        source: "windows_kit".into(),
        tier: None,
        package_sha256: None,
        entrypoints: BTreeMap::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msvc_requires_a_complete_matching_x64_toolset() {
        let root = tempfile::tempdir().unwrap();
        let vc = root.path().join("VC");
        let toolset = vc.join("Tools/MSVC/14.50.35717");
        for file in [
            "include/vcruntime.h",
            "lib/x64/libcmt.lib",
            "bin/Hostx64/x64/cl.exe",
        ] {
            let path = toolset.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, file).unwrap();
        }
        let mut kit = Kit::default();
        assert!(!kit.try_msvc(&vc, &Requirement::default()));
        fs::write(toolset.join("bin/Hostx64/x64/link.exe"), "link").unwrap();
        let mut pinned = Requirement::default();
        pinned.exact = Some("14.44.35207".into());
        assert!(!kit.try_msvc(&vc, &pinned));
        assert!(kit.tools.is_empty() && kit.paths.is_empty() && kit.variables.is_empty());
        assert!(kit.try_msvc(&vc, &Requirement::default()));
        assert_eq!(kit.tools["msvc"].version, "14.50.35717");
        assert_eq!(kit.tools["msvc-link"].version, "14.50.35717");
    }
}
