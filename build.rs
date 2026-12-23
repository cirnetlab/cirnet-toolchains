use std::{env, fs, io::Write, path::Path};

fn inputs(directory: &Path, files: &mut Vec<String>) {
    for entry in fs::read_dir(directory).expect("Read Toolchains build inputs") {
        let entry = entry.expect("Read build input");
        let kind = entry.file_type().expect("Inspect build input");
        let path = entry.path();
        if kind.is_dir() {
            inputs(&path, files);
        } else if kind.is_file() {
            files.push(path.to_str().expect("UTF-8 build path").replace('\\', "/"));
        }
    }
}

fn main() {
    let mut files = [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "rust-toolchain.toml",
    ]
    .map(str::to_owned)
    .to_vec();
    for directory in ["src", "registry"] {
        println!("cargo:rerun-if-changed={directory}");
        inputs(Path::new(directory), &mut files);
    }
    files.sort_unstable();
    let mut assembled =
        fs::File::create(Path::new(&env::var_os("OUT_DIR").unwrap()).join("source.identity"))
            .expect("Create Toolchains source identity");
    for name in files {
        println!("cargo:rerun-if-changed={name}");
        let text = fs::read_to_string(&name).expect("Read UTF-8 Toolchains build input");
        let text = text.replace("\r\n", "\n");
        writeln!(assembled, "{name}\n{}", text.len()).expect("Write source identity header");
        assembled
            .write_all(text.as_bytes())
            .expect("Write source identity content");
    }
    println!("cargo:rerun-if-env-changed=CIRNET_TOOLCHAINS_BUILD_REVISION");
    if let Ok(revision) = env::var("CIRNET_TOOLCHAINS_BUILD_REVISION") {
        assert!(
            revision.len() == 40
                && revision
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        println!("cargo:rustc-env=CIRNET_TOOLCHAINS_BUILD_REVISION={revision}");
    }
}
